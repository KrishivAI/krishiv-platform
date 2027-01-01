// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Backfills: one run of a job for each step of a time range. These are the routes; `advance` starts the runs.
//!
//! As with runs, a backfill is read by the job's owner or by a caller who holds READ on the workspace's jobs, and the
//! backfill of a deleted job through the workspace grant only. A hidden backfill answers `404` like a missing one.

mod advance;
mod steps;

pub(crate) use advance::advance;
pub use advance::pass;

use std::collections::{BTreeMap, BTreeSet};

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::audited::{self, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::operation::{self, ResourceRef, Scope};
use krishiv_platform_api::page::{decode, encode, filters_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, HttpError, Method, MountError, RouteEntry,
    store_error, time_text,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{
    ApiError, BackfillId, ErrorCode, JobId, OperationId, Page, PageSize, PageToken, PlatformId,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row as _;
use uuid::Uuid;

use self::advance::timestamp;
use self::steps::{MAX_STEPS, Step, TooMany, boundaries, zone};
use crate::cron::Schedule;
use crate::definition::{JobDefinition, TriggerDefinition};
use crate::jobs::{
    Jobs, KRISHIV_JOB_LIMIT_EXCEEDED, Target, WORKSPACE_USE, after_of, bad_field, internal,
    object_body, parameters_fit, signed_in, sql_error, stored_definition, workspace_of,
};
use crate::metrics::RunEnd;
use crate::outcome;
use crate::record::By;
use crate::runs::{actor, holder};
use crate::scheduler::ACTIVE;

/// `KRISHIV_JOB_BACKFILL_NOT_FOUND`: no backfill of that id the caller may read.
pub const KRISHIV_JOB_BACKFILL_NOT_FOUND: &str = "KRISHIV_JOB_BACKFILL_NOT_FOUND";
/// `KRISHIV_JOB_BACKFILL_TOO_LARGE`: the range gives more steps than one backfill takes.
pub const KRISHIV_JOB_BACKFILL_TOO_LARGE: &str = "KRISHIV_JOB_BACKFILL_TOO_LARGE";
/// The longest list of succeeded step starts a plan answers.
const LISTED_STARTS: usize = 1_000;
/// The most cron fires read to decide which steps already succeeded.
const MAX_FIRES: usize = 100_000;
/// The most backfills of one job that are not over.
const MAX_OPEN: i64 = 5;

/// What `POST /jobs/{job}:backfill` takes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StartBackfill {
    /// The first instant (RFC 3339).
    #[schema(format = DateTime, required = true)]
    pub start: Option<String>,
    /// The instant it stops before (RFC 3339).
    #[schema(format = DateTime, required = true)]
    pub end: Option<String>,
    /// How long one step is: `<n>d`, `<n>h` or `<n>m`, at least a minute. `1d` when absent.
    #[serde(default)]
    #[schema(nullable = false)]
    pub step: Option<String>,
    /// Runs at once, 1 to 50; 2 when absent.
    #[serde(default)]
    #[schema(nullable = false, minimum = 1, maximum = 50)]
    pub max_concurrency: Option<u32>,
    /// Leave out the steps that already succeeded.
    #[serde(default)]
    pub skip_succeeded: bool,
    /// Only say what would start.
    #[serde(default)]
    pub dry_run: bool,
}

/// What a dry run answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct BackfillPlan {
    /// The runs that would start.
    pub runs: usize,
    /// The steps of the range.
    pub steps_total: usize,
    /// Steps that already succeeded and would be left out.
    pub succeeded_steps: usize,
    /// Where they start, the first 1,000.
    #[schema(value_type = Vec<String>, format = DateTime)]
    pub succeeded_step_starts: Vec<String>,
    /// Steps the job's cron would not have fired in; they are not left out.
    #[schema(required = true)]
    pub steps_without_fire: Option<usize>,
    /// `used`, `no_cron` or `skipped_too_many_fires`.
    pub fire_match: &'static str,
    /// How long it may take, when the job has run before.
    #[schema(required = true)]
    pub estimate: Option<BackfillEstimate>,
}

/// A guess at a backfill's duration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct BackfillEstimate {
    /// The median run time times the runs, over the concurrency.
    pub duration_seconds: u64,
    /// The succeeded runs the median comes from.
    pub basis_runs: usize,
}

/// The runs a backfill has made, by where they are.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct BackfillRuns {
    /// Not started yet.
    pub queued: i64,
    /// Started, not over.
    pub running: i64,
    /// Ended well.
    pub succeeded: i64,
    /// Ended badly.
    pub failed: i64,
    /// Cancelled or skipped.
    pub cancelled: i64,
}

/// One backfill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Backfill {
    /// Its id (`bf_...`).
    pub id: String,
    /// The job.
    pub job_id: String,
    /// `creating`, `running`, `stopping`, `stopped`, `finished` or `unknown`.
    pub state: String,
    /// The first instant.
    #[schema(format = DateTime)]
    pub start: String,
    /// The instant it stops before.
    #[schema(format = DateTime)]
    pub end: String,
    /// How long one step is.
    pub step: String,
    /// The zone the steps are cut in.
    pub time_zone: String,
    /// Runs at once.
    pub max_concurrency: i32,
    /// Whether succeeded steps were left out.
    pub skip_succeeded: bool,
    /// How many were.
    pub succeeded_steps: i32,
    /// Its runs.
    pub runs: BackfillRuns,
    /// When it was accepted.
    #[schema(format = DateTime)]
    pub created_at: String,
    /// When its first run was made.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub started_at: Option<String>,
    /// When it ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub ended_at: Option<String>,
    /// The operation that follows it.
    pub operation_id: String,
}

/// What `POST /backfills/{backfill}:cancel` takes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CancelBackfill {
    /// Cancel the running runs too.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ListBackfills {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// `POST /api/v1/w/{ws}/jobs/{job}:backfill`.
pub static BACKFILL_JOB: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/jobs/{job}:backfill",
    WORKSPACE_USE,
    Audit::Action("job.backfill"),
)
.phase(2)
.doc(Doc {
    operation_id: "backfill_job",
    summary: "Starts one run of the job for each step between `start` and `end` (RUN on the job), or with `dry_run` only says what would start.",
    request: Some(schema::<StartBackfill>),
    answers: &[
        Answer::json(200, "What a dry run found", schema::<BackfillPlan>),
        Answer::json(202, "The operation that follows the backfill", schema::<operation::Operation>),
    ],
});

/// `GET /api/v1/w/{ws}/jobs/{job}/backfills`.
pub static LIST_BACKFILLS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/jobs/{job}/backfills",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["created_at, newest first", "id"])
.doc(Doc {
    operation_id: "list_backfills",
    summary: "The job's backfills, newest first.",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of backfills",
        page_of::<Backfill>,
    )],
});

/// `GET /api/v1/w/{ws}/backfills/{backfill}`.
pub static GET_BACKFILL: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/backfills/{backfill}",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_backfill",
    summary: "One backfill.",
    request: None,
    answers: &[Answer::json(200, "The backfill", schema::<Backfill>)],
});

/// `POST /api/v1/w/{ws}/backfills/{backfill}:cancel`.
pub static CANCEL_BACKFILL: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/backfills/{backfill}:cancel",
    WORKSPACE_USE,
    Audit::Action("backfill.cancel"),
)
.phase(2)
.doc(Doc {
    operation_id: "cancel_backfill",
    summary: "Cancels the backfill's queued runs; running ones finish, unless `force`. One that is over is answered unchanged.",
    request: Some(schema::<CancelBackfill>),
    answers: &[Answer::json(200, "The backfill", schema::<Backfill>)],
});

/// The backfill routes, for the public table.
#[must_use]
pub fn backfill_entries() -> Vec<&'static RouteEntry> {
    vec![
        &BACKFILL_JOB,
        &LIST_BACKFILLS,
        &GET_BACKFILL,
        &CANCEL_BACKFILL,
    ]
}

/// The backfill routes.
///
/// # Errors
/// When a route cannot be mounted.
pub fn mount_backfills<S>(router: ApiRouter<S>, jobs: &Jobs) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let j = jobs.clone();
    let router = router.mount(
        &BACKFILL_JOB,
        move |caller: Option<Extension<Caller>>,
              recorder: Recorder,
              Path((ws, job)): Path<(String, String)>,
              _headers: HeaderMap,
              IdempotentRequest(reservation): IdempotentRequest,
              body: Bytes| async move {
            let by = By::of(caller, recorder).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            j.backfill_job(by, ws, &job, reservation, &body)
                .await
                .map_err(HttpError)
        },
    )?;
    let j = jobs.clone();
    let router = router.mount(
        &LIST_BACKFILLS,
        move |caller: Option<Extension<Caller>>,
              Path((ws, job)): Path<(String, String)>,
              RawQuery(raw): RawQuery,
              ApiQuery(query): ApiQuery<ListBackfills>| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            j.list_backfills(&caller, ws, &job, raw.as_deref(), query)
                .await
                .map_err(HttpError)
        },
    )?;
    let j = jobs.clone();
    let router =
        router.mount(
            &GET_BACKFILL,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, backfill)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                j.get_backfill(&caller, ws, &backfill)
                    .await
                    .map_err(HttpError)
            },
        )?;
    let j = jobs.clone();
    router.mount(
        &CANCEL_BACKFILL,
        move |caller: Option<Extension<Caller>>,
              recorder: Recorder,
              Path((ws, backfill)): Path<(String, String)>,
              IdempotentRequest(reservation): IdempotentRequest,
              body: Bytes| async move {
            let by = By::of(caller, recorder).map_err(HttpError)?;
            let ws = workspace_of(&ws).map_err(HttpError)?;
            j.cancel_backfill(by, ws, &backfill, reservation, &body)
                .await
                .map_err(HttpError)
        },
    )
}

/// A request checked and cut into steps.
struct Asked {
    start: Timestamp,
    end: Timestamp,
    step: String,
    max_concurrency: u32,
    skip_succeeded: bool,
    dry_run: bool,
}

fn instant(value: Option<&str>, field: &str) -> Result<Timestamp, ApiError> {
    let value = value.ok_or_else(|| bad_field(field, "is required"))?;
    value
        .parse()
        .map_err(|_| bad_field(field, "is not an RFC 3339 date-time"))
}

fn asked(body: &[u8]) -> Result<Asked, ApiError> {
    let body: StartBackfill = if body.trim_ascii().is_empty() {
        StartBackfill::default()
    } else {
        object_body(body, "a backfill")?
    };
    let start = instant(body.start.as_deref(), "start")?;
    let end = instant(body.end.as_deref(), "end")?;
    for (field, instant) in [("start", start), ("end", end)] {
        if instant.subsec_nanosecond() != 0 {
            return Err(bad_field(field, "must be a whole second"));
        }
    }
    if end <= start {
        return Err(bad_field("end", "must be after `start`"));
    }
    let max_concurrency = body.max_concurrency.unwrap_or(2);
    if !(1..=50).contains(&max_concurrency) {
        return Err(bad_field("max_concurrency", "must be from 1 to 50"));
    }
    Ok(Asked {
        start,
        end,
        step: body.step.unwrap_or_else(|| "1d".to_owned()),
        max_concurrency,
        skip_succeeded: body.skip_succeeded,
        dry_run: body.dry_run,
    })
}

/// Which steps already succeeded.
struct Succeeded {
    steps: Vec<usize>,
    without_fire: Option<usize>,
    fire_match: &'static str,
}

fn cron_of(definition: &JobDefinition) -> Option<(&str, &str)> {
    definition.triggers.iter().find_map(|t| match t {
        TriggerDefinition::Cron {
            expression,
            time_zone,
            ..
        } => Some((expression.as_str(), time_zone.as_str())),
        _ => None,
    })
}

/// The cron fires in `[start, end)`, or nothing when there are more than [`MAX_FIRES`].
fn fires(schedule: &Schedule, start: Timestamp, end: Timestamp) -> Option<Vec<Timestamp>> {
    let mut found = Vec::new();
    // `next_after` is exclusive, and a fire may fall on `start` itself.
    let mut after = start
        .checked_sub(jiff::SignedDuration::from_micros(1))
        .ok()?;
    while let Some(fire) = schedule.next_after(after) {
        if fire.at >= end {
            break;
        }
        if found.len() == MAX_FIRES {
            return None;
        }
        found.push(fire.at);
        after = fire.at;
    }
    Some(found)
}

/// A step has succeeded when an earlier backfill run of exactly this step did, or when the job's cron fired in it and
/// every one of those runs succeeded.
async fn succeeded(
    tx: &mut TenantTx,
    job: Uuid,
    definition: &JobDefinition,
    bounds: &[Timestamp],
    start: Timestamp,
    end: Timestamp,
) -> Result<Succeeded, ApiError> {
    let backfilled: BTreeSet<(i64, i64)> = sqlx::query_as(
        "SELECT (extract(epoch FROM step_start) * 1000000)::bigint, \
                (extract(epoch FROM step_end) * 1000000)::bigint \
         FROM runs WHERE job_id = $1 AND backfill_id IS NOT NULL AND state = 'succeeded' \
           AND step_start >= to_timestamp($2::bigint / 1000000.0) \
           AND step_start < to_timestamp($3::bigint / 1000000.0)",
    )
    .bind(job)
    .bind(start.as_microsecond())
    .bind(end.as_microsecond())
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?
    .into_iter()
    .collect();

    let schedule = cron_of(definition)
        .map(|(expression, time_zone)| {
            Schedule::parse(expression, time_zone)
                .map_err(|_| internal("a stored cron trigger does not parse"))
        })
        .transpose()?;
    let (fired, fire_match) = match &schedule {
        None => (None, "no_cron"),
        Some(schedule) => match fires(schedule, start, end) {
            Some(fired) => (Some(fired), "used"),
            None => (None, "skipped_too_many_fires"),
        },
    };
    let good: BTreeSet<i64> = if fired.is_some() {
        sqlx::query_scalar(
            "SELECT (extract(epoch FROM fire_time) * 1000000)::bigint FROM runs \
             WHERE job_id = $1 AND trigger_kind = 'cron' AND state = 'succeeded' \
               AND fire_time >= to_timestamp($2::bigint / 1000000.0) \
               AND fire_time < to_timestamp($3::bigint / 1000000.0)",
        )
        .bind(job)
        .bind(start.as_microsecond())
        .bind(end.as_microsecond())
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?
        .into_iter()
        .collect()
    } else {
        BTreeSet::new()
    };

    let mut steps = Vec::new();
    let mut without_fire = 0;
    let mut next_fire = 0;
    for (i, pair) in bounds.windows(2).enumerate() {
        let &[from, to] = pair else { continue };
        let mut done = backfilled.contains(&(from.as_microsecond(), to.as_microsecond()));
        if let Some(fired) = &fired {
            let inside: Vec<Timestamp> = fired
                .iter()
                .skip(next_fire)
                .take_while(|at| **at < to)
                .copied()
                .collect();
            next_fire += inside.len();
            if inside.is_empty() {
                without_fire += 1;
            } else {
                done |= inside.iter().all(|at| good.contains(&at.as_microsecond()));
            }
        }
        if done {
            steps.push(i);
        }
    }
    Ok(Succeeded {
        steps,
        without_fire: fired.map(|_| without_fire),
        fire_match,
    })
}

async fn estimate(
    tx: &mut TenantTx,
    job: Uuid,
    runs: usize,
    max_concurrency: u32,
) -> Result<Option<BackfillEstimate>, ApiError> {
    let mut seconds: Vec<i64> = sqlx::query_scalar(
        "SELECT extract(epoch FROM ended_at - started_at)::bigint FROM runs \
         WHERE job_id = $1 AND state = 'succeeded' AND started_at IS NOT NULL AND ended_at IS NOT NULL \
         ORDER BY ended_at DESC LIMIT 30",
    )
    .bind(job)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    seconds.sort_unstable();
    let Some(median) = seconds.get(seconds.len() / 2) else {
        return Ok(None);
    };
    let total = u64::try_from(*median)
        .unwrap_or(0)
        .saturating_mul(runs as u64);
    Ok(Some(BackfillEstimate {
        duration_seconds: total.div_ceil(u64::from(max_concurrency)),
        basis_runs: seconds.len(),
    }))
}

/// The columns [`shown`] reads.
const COLUMNS: &str = "b.id, b.job_id, b.state, b.step, b.time_zone, b.max_concurrency, b.skip_succeeded, \
    b.succeeded_steps, b.operation_id, \
    (extract(epoch FROM b.start_at) * 1000000)::bigint AS start_us, \
    (extract(epoch FROM b.end_at) * 1000000)::bigint AS end_us, \
    (extract(epoch FROM b.created_at) * 1000000)::bigint AS created_us, \
    (extract(epoch FROM b.started_at) * 1000000)::bigint AS started_us, \
    (extract(epoch FROM b.ended_at) * 1000000)::bigint AS ended_us";

async fn shown(tx: &mut TenantTx, row: &sqlx::postgres::PgRow) -> Result<Backfill, ApiError> {
    let get = sql_error;
    let id: Uuid = row.try_get("id").map_err(get)?;
    let counts: Vec<(String, i64)> =
        sqlx::query_as("SELECT state, count(*) FROM runs WHERE backfill_id = $1 GROUP BY state")
            .bind(id)
            .fetch_all(&mut **tx)
            .await
            .map_err(sql_error)?;
    let mut runs = BackfillRuns::default();
    for (state, count) in counts {
        let into = match state.as_str() {
            "queued" | "waiting" => &mut runs.queued,
            "running" | "cancelling" => &mut runs.running,
            "succeeded" => &mut runs.succeeded,
            "failed" | "timed_out" => &mut runs.failed,
            _ => &mut runs.cancelled,
        };
        *into += count;
    }
    let time = |column: &str| -> Result<String, ApiError> {
        time_text(timestamp(row, column)?.as_microsecond())
    };
    let optional = |column: &str| -> Result<Option<String>, ApiError> {
        row.try_get::<Option<i64>, _>(column)
            .map_err(get)?
            .map(time_text)
            .transpose()
    };
    Ok(Backfill {
        id: BackfillId::from_uuid(id).to_string(),
        job_id: JobId::from_uuid(row.try_get("job_id").map_err(get)?).to_string(),
        state: row.try_get("state").map_err(get)?,
        start: time("start_us")?,
        end: time("end_us")?,
        step: row.try_get("step").map_err(get)?,
        time_zone: row.try_get("time_zone").map_err(get)?,
        max_concurrency: row.try_get("max_concurrency").map_err(get)?,
        skip_succeeded: row.try_get("skip_succeeded").map_err(get)?,
        succeeded_steps: row.try_get("succeeded_steps").map_err(get)?,
        runs,
        created_at: time("created_us")?,
        started_at: optional("started_us")?,
        ended_at: optional("ended_us")?,
        operation_id: OperationId::from_uuid(row.try_get("operation_id").map_err(get)?).to_string(),
    })
}

async fn read(tx: &mut TenantTx, id: Uuid) -> Result<Option<Backfill>, ApiError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM backfills b WHERE b.id = $1"
    )))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    match row {
        Some(row) => shown(tx, &row).await.map(Some),
        None => Ok(None),
    }
}

fn not_found() -> ApiError {
    ApiError::not_found().with_class(KRISHIV_JOB_BACKFILL_NOT_FOUND, None)
}

fn backfill_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<BackfillId>()
        .map(|id| id.as_uuid())
        .map_err(|_| not_found())
}

/// The job of a backfill, and its name.
async fn job_of(tx: &mut TenantTx, id: Uuid) -> Result<(Uuid, String), ApiError> {
    sqlx::query_as("SELECT job_id, job_name FROM backfills WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?
        .ok_or_else(not_found)
}

impl Jobs {
    async fn backfill_job(
        &self,
        by: By,
        ws: Uuid,
        job: &str,
        reservation: Option<idempotency::Reservation>,
        body: &[u8],
    ) -> Result<Response, ApiError> {
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, job).await?;
        let mut attempt = audited::Attempt::begin(tx)
            .await
            .map_err(|HttpError(e)| e)?;
        let made = self
            .backfill_in(attempt.tx(), &by, ws, job, reservation.as_ref(), body)
            .await;
        let answer = by
            .end(attempt, &BACKFILL_JOB, target.object(), made)
            .await?;
        Ok(answer.into_response())
    }

    async fn backfill_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        job: &str,
        reservation: Option<&idempotency::Reservation>,
        body: &[u8],
    ) -> Result<StoredAnswer, ApiError> {
        let caller = &by.caller;
        let row = self.readable(tx, caller, ws, job, true).await?;
        if !self.may(caller, "run", ws, row.owner, row.id).await? {
            return Err(ApiError::new(
                krishiv_platform_types::ErrorCode::PermissionDenied,
                "Backfilling this job needs RUN on it.",
            ));
        }
        let asked = asked(body)?;
        let definition = stored_definition(&row.definition)?;
        let time_zone_name = cron_of(&definition).map_or("UTC", |(_, z)| z).to_owned();
        let time_zone =
            zone(&time_zone_name).ok_or_else(|| internal("a stored time zone is unknown"))?;
        let step = Step::parse(&asked.step).ok_or_else(|| {
            bad_field(
                "step",
                "is not `<n>d`, `<n>h` or `<n>m` of at least a minute",
            )
        })?;
        let bounds = boundaries(asked.start, asked.end, step, &time_zone).map_err(
            |TooMany::Steps { count }| {
                ApiError::new(
                    ErrorCode::InvalidRequest,
                    format!("The range gives {count} steps; a backfill takes at most {MAX_STEPS}."),
                )
                .with_class(KRISHIV_JOB_BACKFILL_TOO_LARGE, None)
                .with_hint("Use a longer step or a shorter range.")
            },
        )?;
        let steps_total = bounds.len().saturating_sub(1);

        // What the runs get, checked now so that the loop does not meet a set too large for a run.
        let mut parameters: BTreeMap<String, String> = definition.parameters.clone();
        let mut longest = parameters.clone();
        for (name, value) in [
            ("run.date", "0000-00-00"),
            ("run.start", "0000-00-00T00:00:00.000000Z"),
            ("run.end", "0000-00-00T00:00:00.000000Z"),
        ] {
            longest.insert(name.to_owned(), value.to_owned());
        }
        parameters_fit(&longest)?;
        parameters.retain(|name, _| !name.starts_with("run."));

        let found = if asked.skip_succeeded || asked.dry_run {
            Some(succeeded(tx, row.id, &definition, &bounds, asked.start, asked.end).await?)
        } else {
            None
        };
        let skipped: Vec<usize> = match &found {
            Some(found) if asked.skip_succeeded => found.steps.clone(),
            _ => Vec::new(),
        };
        let runs = steps_total - skipped.len();

        if asked.dry_run {
            let found =
                found.ok_or_else(|| internal("a dry run did not look for succeeded steps"))?;
            let plan = BackfillPlan {
                runs,
                steps_total,
                succeeded_steps: found.steps.len(),
                succeeded_step_starts: found
                    .steps
                    .iter()
                    .take(LISTED_STARTS)
                    .filter_map(|i| bounds.get(*i))
                    .map(ToString::to_string)
                    .collect(),
                steps_without_fire: found.without_fire,
                fire_match: found.fire_match,
                estimate: estimate(tx, row.id, runs, asked.max_concurrency).await?,
            };
            let value = serde_json::to_value(plan)
                .map_err(crate::errors::bad_json("a plan is not JSON"))?;
            let answer = StoredAnswer::new(StatusCode::OK, value);
            idempotency::store_answer(tx, reservation, &answer).await?;
            return Ok(answer);
        }

        // The job is locked, so two requests do not both take the last place.
        let open: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM backfills WHERE job_id = $1 AND state IN ('running', 'stopping')",
        )
        .bind(row.id)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
        if open >= MAX_OPEN {
            return Err(ApiError::new(
                ErrorCode::QuotaExceeded,
                "A job has at most 5 backfills that are not over.",
            )
            .with_class(KRISHIV_JOB_LIMIT_EXCEEDED, None)
            .with_hint("Wait for one to end, or cancel one."));
        }

        let id = Uuid::now_v7();
        let backfill_id = BackfillId::from_uuid(id).to_string();
        let operation = operation::create(
            tx,
            caller.org_id,
            Scope::Workspace(ws),
            "job.backfill",
            ResourceRef::of(JobId::from_uuid(row.id)),
            caller.principal_id,
        )
        .await?;
        operation::start(tx, Scope::Workspace(ws), operation.id).await?;
        let as_step =
            |i: &usize| i32::try_from(*i).map_err(|_| internal("a step number is out of range"));
        let skipped: Vec<i32> = skipped.iter().map(as_step).collect::<Result<_, _>>()?;
        sqlx::query(
            "INSERT INTO backfills (org_id, workspace_id, id, job_id, job_name, job_version_id, actor_principal, \
                                    run_as_principal, operation_id, state, start_at, end_at, step, time_zone, \
                                    max_concurrency, skip_succeeded, succeeded_steps, skipped, parameters) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'running', to_timestamp($10::bigint / 1000000.0), \
                     to_timestamp($11::bigint / 1000000.0), $12, $13, $14, $15, $16, $17, $18)",
        )
        .bind(caller.org_id)
        .bind(ws)
        .bind(id)
        .bind(row.id)
        .bind(&row.name)
        .bind(row.version_id)
        .bind(caller.principal_id)
        .bind(row.run_as)
        .bind(operation.id.as_uuid())
        .bind(asked.start.as_microsecond())
        .bind(asked.end.as_microsecond())
        .bind(&asked.step)
        .bind(&time_zone_name)
        .bind(i32::try_from(asked.max_concurrency).map_err(|_| internal("too many runs at once"))?)
        .bind(asked.skip_succeeded)
        .bind(as_step(&skipped.len())?)
        .bind(skipped)
        .bind(json!(parameters))
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        advance(tx, &holder(caller, ws), actor(caller), id).await?;
        by.job(
            tx,
            &BACKFILL_JOB,
            (row.id, &row.name),
            &[],
            &[("backfill_id", backfill_id.as_str())],
        )
        .await?;
        let operation = operation::get(tx, Scope::Workspace(ws), operation.id).await?;
        let location = format!(
            "/api/v1/w/{}/backfills/{backfill_id}",
            krishiv_platform_types::WorkspaceId::from_uuid(ws)
        );
        let value = serde_json::to_value(operation)
            .map_err(crate::errors::bad_json("an operation is not JSON"))?;
        let answer = StoredAnswer::new(StatusCode::ACCEPTED, value).location(location);
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }

    async fn list_backfills(
        &self,
        caller: &Caller,
        ws: Uuid,
        job: &str,
        raw: Option<&str>,
        query: ListBackfills,
    ) -> Result<Response, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let filter_text = filters_of(raw);
        let now = Timestamp::now();
        let after = query
            .page_token
            .map(|token| decode(&token, &filter_text, now))
            .transpose()?
            .map(|values| {
                after_of(&values).ok_or_else(|| bad_field("page_token", "is not one of this list"))
            })
            .transpose()?;
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        // A deleted job's backfills are listed by its id, for who reads every job.
        let deleted: Option<Uuid> = match job.parse::<JobId>() {
            Ok(id) if self.reach(caller, "read", ws).await?.is_none() => sqlx::query_scalar(
                "SELECT job_id FROM backfills WHERE job_id = $1 \
                   AND NOT EXISTS (SELECT 1 FROM jobs WHERE jobs.id = $1) LIMIT 1",
            )
            .bind(id.as_uuid())
            .fetch_optional(&mut *tx)
            .await
            .map_err(sql_error)?,
            _ => None,
        };
        let job_id = match deleted {
            Some(id) => id,
            None => self.readable(&mut tx, caller, ws, job, false).await?.id,
        };
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM backfills b WHERE b.job_id = $1 \
               AND ($2::bigint IS NULL OR (b.created_at, b.id) < (to_timestamp($2::bigint / 1000000.0), $3)) \
             ORDER BY b.created_at DESC, b.id DESC LIMIT $4"
        )))
        .bind(job_id)
        .bind(after.map(|(at, _)| at))
        .bind(after.map(|(_, id)| id))
        .bind(i64::from(size) + 1)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        let size = usize::try_from(size).map_err(|_| internal("a page size is out of range"))?;
        let mut items = Vec::new();
        for row in rows.iter().take(size) {
            items.push(shown(&mut tx, row).await?);
        }
        let page = match rows.get(size.saturating_sub(1)) {
            Some(last) if rows.len() > size => {
                let at: i64 = last.try_get("created_us").map_err(sql_error)?;
                let id: Uuid = last.try_get("id").map_err(sql_error)?;
                let token = encode(vec![json!(at), json!(id.to_string())], &filter_text, now);
                Page::with_next(items, token)
            }
            _ => Page::last(items),
        };
        tx.rollback().await.map_err(store_error)?;
        Ok(ApiJson(page).into_response())
    }

    async fn get_backfill(
        &self,
        caller: &Caller,
        ws: Uuid,
        backfill: &str,
    ) -> Result<Response, ApiError> {
        let id = backfill_of(backfill)?;
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let (job, _) = job_of(&mut tx, id).await?;
        // Who reads every job also reads the backfills of a deleted one.
        let row = Self::find(&mut tx, &JobId::from_uuid(job).to_string(), false).await?;
        let readable = match row {
            Some(row) => self.may(caller, "read", ws, row.owner, row.id).await?,
            None => self.reach(caller, "read", ws).await?.is_none(),
        };
        if !readable {
            return Err(not_found());
        }
        let found = read(&mut tx, id).await?.ok_or_else(not_found)?;
        tx.rollback().await.map_err(store_error)?;
        Ok(ApiJson(found).into_response())
    }

    async fn cancel_backfill(
        &self,
        by: By,
        ws: Uuid,
        backfill: &str,
        reservation: Option<idempotency::Reservation>,
        body: &[u8],
    ) -> Result<Response, ApiError> {
        let id = backfill_of(backfill)?;
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let (job, name) = job_of(&mut tx, id).await?;
        let target = Target::read(&mut tx, &JobId::from_uuid(job).to_string())
            .await?
            .or_deleted(job, name);
        let mut attempt = audited::Attempt::begin(tx)
            .await
            .map_err(|HttpError(e)| e)?;
        let made = self
            .cancel_runs_in(attempt.tx(), &by, ws, id, reservation.as_ref(), body)
            .await;
        let (answer, ends) = match made {
            Ok((answer, ends)) => (Ok(answer), ends),
            Err(error) => (Err(error), Vec::new()),
        };
        let answer = by
            .end(attempt, &CANCEL_BACKFILL, target.object(), answer)
            .await?;
        for end in ends {
            end.count(&self.metrics);
        }
        Ok(answer.into_response())
    }

    async fn cancel_runs_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        id: Uuid,
        reservation: Option<&idempotency::Reservation>,
        body: &[u8],
    ) -> Result<(StoredAnswer, Vec<RunEnd>), ApiError> {
        let caller = &by.caller;
        let (job, name) = job_of(tx, id).await?;
        // A deleted job has no owner and no grants of its own: the workspace grants decide, as for its runs.
        let row = Self::find(tx, &JobId::from_uuid(job).to_string(), false).await?;
        let (may_read, may_run) = match row {
            Some(row) => (
                self.may(caller, "read", ws, row.owner, row.id).await?,
                self.may(caller, "run", ws, row.owner, row.id).await?,
            ),
            None => (
                self.reach(caller, "read", ws).await?.is_none(),
                self.reach(caller, "run", ws).await?.is_none(),
            ),
        };
        if !may_read {
            return Err(not_found());
        }
        if !may_run {
            return Err(ApiError::new(
                krishiv_platform_types::ErrorCode::PermissionDenied,
                "Cancelling this backfill needs RUN on its job.",
            ));
        }
        let body: CancelBackfill = if body.trim_ascii().is_empty() {
            CancelBackfill::default()
        } else {
            object_body(body, "a cancel request")?
        };
        let (state, forced): (String, bool) =
            sqlx::query_as("SELECT state, force FROM backfills WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_one(&mut **tx)
                .await
                .map_err(sql_error)?;
        let mut ends = Vec::new();
        if state == "running" || state == "stopping" {
            sqlx::query(
                "UPDATE backfills SET state = 'stopping', force = force OR $2 WHERE id = $1",
            )
            .bind(id)
            .bind(body.force)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
            let runs: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT id FROM runs WHERE backfill_id = $1 AND state IN {ACTIVE} \
                   AND ($2 OR state IN ('queued', 'waiting')) ORDER BY id"
            )))
            .bind(id)
            .bind(body.force)
            .fetch_all(&mut **tx)
            .await
            .map_err(sql_error)?;
            let holder = holder(caller, ws);
            for run in runs {
                let (_, end) = outcome::cancel(tx, &holder, actor(caller), run)
                    .await
                    .map_err(store_error)?;
                ends.extend(end);
            }
            advance(tx, &holder, actor(caller), id).await?;
            // A repeat changes nothing, unless it adds `force`.
            if state == "running" || (body.force && !forced) {
                let backfill_id = BackfillId::from_uuid(id).to_string();
                by.job(
                    tx,
                    &CANCEL_BACKFILL,
                    (job, &name),
                    &[],
                    &[("backfill_id", backfill_id.as_str())],
                )
                .await?;
            }
        }
        let found = read(tx, id).await?.ok_or_else(not_found)?;
        let value = serde_json::to_value(found)
            .map_err(crate::errors::bad_json("a backfill is not JSON"))?;
        let answer = StoredAnswer::new(StatusCode::OK, value);
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok((answer, ends))
    }
}
