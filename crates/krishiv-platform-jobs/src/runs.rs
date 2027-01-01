// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The run routes: a manual run (`POST
//! /jobs/{job}:run`), pause and resume (`:pause`, `:resume`: the job's triggers off and on), a run's cancel (`POST
//! /runs/{run}:cancel`), its repair ([`crate::repair`]), and the run reads
//! (`GET /runs`, `GET /runs/{run}`, `/runs/{run}/tasks`, `/runs/{run}/events`).
//!
//! A manual run is inserted `queued` with its root attempts, its first timeline row (`job_run_events`, `run.state`)
//! and its outbox event in the same transaction; Dispatch claims it. Its parameters are the definition's
//! defaults with the request's overrides; an unknown name is refused, and so are more than 64 KiB of them and a run past the
//! job's 50 active ones. The request's `Idempotency-Key` is also put
//! on the run, so a key reused after the middleware's answer expired answers the
//! run it made, not a second one.
//!
//! Who sees a run: the job's owner, a caller with a grant of READ on the job, or one who holds READ on the workspace's
//! jobs (runs outlive their job, so the runs of a deleted job are seen through the workspace's jobs only). A hidden
//! run answers `404` like a missing one. A manual run and a cancel need RUN (the owner holds it); pause and resume need MANAGE.

use std::collections::BTreeMap;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{self, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, QueryParam, page_of, schema};
use krishiv_platform_api::page::{decode, encode, filters_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, HttpError, Method, MountError, RouteEntry,
    TextParam, store_error, time_text,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::Object;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, BackfillId, ErrorCode, JobId, Page, PageSize, PageToken, PlatformId, RunId, VolumeId,
    WorkspaceId,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::api::{Attempt, Job, Run, RunEvent, RunJob, attempt_state_text, run_state_text};
use crate::definition::{JobDefinition, attempt_key_ok};
use crate::jobs::{
    JobFilter, Jobs, KRISHIV_JOB_LIMIT_EXCEEDED, Target, WORKSPACE_USE, after_of, bad_field,
    internal, job_of, object_body, parameters_fit, principal, signed_in, sql_error,
    stored_definition, with_etag, workspace_of,
};
use crate::managed::RUN_OF_THE_USER;
use crate::metrics::RunEnd;
use crate::model::{RunState, TaskKind, TriggerKind, WaitReason};
use crate::new_run::{self, Start};
use crate::outcome;
use crate::record::By;
use crate::repair::REPAIR_RUN;
use crate::scheduler::{ACTIVE, Actor, Holder, event, insert_root_attempts};

/// The class of a run that is missing or hidden.
pub const KRISHIV_JOB_RUN_NOT_FOUND: &str = "KRISHIV_JOB_RUN_NOT_FOUND";

/// The most bytes of an `Idempotency-Key` kept on a run (the middleware refuses longer ones first).
const MAX_KEY_BYTES: usize = 255;

/// Most active runs of a job, however they started; a manual run past it is refused.
pub const MAX_ACTIVE_RUNS: i64 = 50;
/// The key of the advisory lock under which a job's runs are admitted; `$1` is the job.
pub(crate) const ADMISSION: &str = "hashtextextended('jobs.admission:' || $1::text, 0)";

/// `POST /api/v1/w/{ws}/jobs/{job}:run`.
pub static RUN_JOB: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/jobs/{job}:run",
    WORKSPACE_USE,
    Audit::Action("job.run"),
)
.phase(2)
.doc(Doc {
    operation_id: "run_job",
    summary: "Queues a run of the job's current version now (RUN); `parameters` override the definition's \
              defaults by name. Answers `202` with the run. A repeat with the same `Idempotency-Key` answers the run \
              it made: it is refused if it names a parameter value that run does not have, and values it leaves \
              out are not compared. While the first answer is still cached, a repeat must be the same request.",
    request: Some(schema::<RunJob>),
    answers: &[Answer::json(202, "The queued run.", schema::<Run>)],
});

/// `POST /api/v1/w/{ws}/jobs/{job}:pause`.
pub static PAUSE_JOB: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/jobs/{job}:pause",
    WORKSPACE_USE,
    Audit::Action("job.pause"),
)
.phase(2)
.doc(Doc {
    operation_id: "pause_job",
    summary: "Turns the job's triggers off (MANAGE); a manual run still runs. Pausing a paused job changes nothing.",
    request: None,
    answers: &[Answer::json(200, "The job.", schema::<Job>)],
});

/// `POST /api/v1/w/{ws}/jobs/{job}:resume`.
pub static RESUME_JOB: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/jobs/{job}:resume",
    WORKSPACE_USE,
    Audit::Action("job.resume"),
)
.phase(2)
.doc(Doc {
    operation_id: "resume_job",
    summary: "Turns the job's triggers back on (MANAGE). Resuming a job that is not paused changes nothing.",
    request: None,
    answers: &[Answer::json(200, "The job.", schema::<Job>)],
});

/// `POST /api/v1/w/{ws}/runs/{run}:cancel`.
pub static CANCEL_RUN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/runs/{run}:cancel",
    WORKSPACE_USE,
    Audit::Action("run.cancel"),
)
.phase(2)
.doc(Doc {
    operation_id: "cancel_run",
    summary: "Cancels a run (RUN on its job). Tasks that have not started end now; the run is `cancelled` when none \
              runs, else `cancelling` until they have stopped. A run that is over is answered unchanged.",
    request: None,
    answers: &[Answer::json(200, "The run.", schema::<Run>)],
});

/// `GET /api/v1/w/{ws}/runs`.
pub static LIST_RUNS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/runs",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["queued_at, newest first", "id"])
.query(&[
    QueryParam::optional("job", "Only this job's runs: its id (`job_…`) or its name; a deleted job's by its id."),
    QueryParam::optional("backfill", "Only this backfill's runs: `bf_…`."),
])
.text_query(&[
    TextParam {
        name: "state",
        description: "Only runs in this state.",
        values: RunState::TEXTS,
        format: None,
    },
    TextParam {
        name: "trigger",
        description: "Only runs this kind of trigger started.",
        values: TriggerKind::TEXTS,
        format: None,
    },
])
.doc(Doc {
    operation_id: "list_runs",
    summary: "The runs the caller may read, newest first; filters `job` (an id or a name), `state`, `trigger`, `backfill` (a `bf_…` id).",
    request: None,
    answers: &[Answer::json(200, "One page of runs.", page_of::<Run>)],
});

/// `GET /api/v1/w/{ws}/runs/{run}`.
pub static GET_RUN: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/runs/{run}",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_run",
    summary: "One run.",
    request: None,
    answers: &[Answer::json(200, "The run.", schema::<Run>)],
});

/// `GET /api/v1/w/{ws}/runs/{run}/tasks`.
pub static LIST_RUN_TASKS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/runs/{run}/tasks",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["repair_pass", "task_key", "attempt", "id"])
.doc(Doc {
    operation_id: "list_run_tasks",
    summary: "A run's task attempts by repair pass, task and attempt.",
    request: None,
    answers: &[Answer::json(
        200,
        "One page of attempts.",
        page_of::<Attempt>,
    )],
});

/// `GET /api/v1/w/{ws}/runs/{run}/events`.
pub static LIST_RUN_EVENTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/runs/{run}/events",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["seq, oldest first", "id"])
.doc(Doc {
    operation_id: "list_run_events",
    summary: "A run's timeline, oldest first: one row per move of the run or of a task attempt.",
    request: None,
    answers: &[Answer::json(
        200,
        "One page of events.",
        page_of::<RunEvent>,
    )],
});

/// The run routes' entries, for the public table.
#[must_use]
pub fn run_entries() -> Vec<&'static RouteEntry> {
    vec![
        &RUN_JOB,
        &PAUSE_JOB,
        &RESUME_JOB,
        &CANCEL_RUN,
        &REPAIR_RUN,
        &LIST_RUNS,
        &GET_RUN,
        &LIST_RUN_TASKS,
        &LIST_RUN_EVENTS,
    ]
}

/// The runs list's query.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunsQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
    job: Option<String>,
    state: Option<String>,
    trigger: Option<String>,
    backfill: Option<String>,
}

/// A run's sub-list query.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// The columns [`run_of`] reads, over `runs r`, the version `v` (gone with a deleted job) and the actor `p`. The
/// attempts of pass 0 keep the version the run started with; a run without one was never repaired.
const RUN_SELECT: &str = "\
    SELECT r.id, r.job_id, r.job_name, v.number, \
           coalesce((SELECT f.number FROM task_attempts a \
                     JOIN job_versions f ON f.org_id = a.org_id AND f.workspace_id = a.workspace_id \
                                        AND f.id = a.job_version_id \
                     WHERE a.org_id = r.org_id AND a.workspace_id = r.workspace_id AND a.run_id = r.id \
                       AND a.repair_pass = 0 LIMIT 1), v.number) AS first_number, \
           r.state, r.wait_reason, r.trigger_kind, \
           (extract(epoch FROM r.fire_time) * 1000000)::bigint AS fire_us, r.parameters::text AS parameters, \
           r.actor_principal, r.trigger_ref::text AS trigger_ref, p.kind AS actor_kind, p.name AS actor_name, r.repair_pass, \
           (extract(epoch FROM r.queued_at) * 1000000)::bigint AS queued_us, \
           (extract(epoch FROM r.started_at) * 1000000)::bigint AS started_us, \
           (extract(epoch FROM r.ended_at) * 1000000)::bigint AS ended_us \
    FROM runs r \
    LEFT JOIN job_versions v ON v.org_id = r.org_id AND v.workspace_id = r.workspace_id AND v.id = r.job_version_id \
    LEFT JOIN principals p ON p.org_id = r.org_id AND p.id = r.actor_principal";

/// The condition that keeps only the runs of jobs `$1` owns and of the jobs `$2` lists.
pub(crate) const OWN_RUNS: &str =
    "r.job_id IN (SELECT id FROM jobs WHERE owner_principal = $1 OR id = ANY($2))";

/// The columns [`attempt_of`] reads.
pub(crate) const ATTEMPT_COLUMNS: &str = "task_key, task_kind, repair_pass, attempt, state, query_ids, error_class, \
     CASE task_kind WHEN 'run_job' THEN executor_ref END AS child_ref, \
     (extract(epoch FROM started_at) * 1000000)::bigint AS started_us, \
     (extract(epoch FROM ended_at) * 1000000)::bigint AS ended_us";

/// A task attempt from a row of [`ATTEMPT_COLUMNS`].
pub(crate) fn attempt_of(r: &PgRow) -> Result<Attempt, ApiError> {
    let get = |e: sqlx::Error| sql_error(e);
    let number = |n: i32| u32::try_from(n).map_err(|_| internal("a stored number is out of range"));
    let task_key: String = r.try_get("task_key").map_err(get)?;
    let repair_pass: i32 = r.try_get("repair_pass").map_err(get)?;
    let attempt: i32 = r.try_get("attempt").map_err(get)?;
    let state: String = r.try_get("state").map_err(get)?;
    let child: Option<String> = r.try_get("child_ref").map_err(get)?;
    Ok(Attempt {
        id: format!("{repair_pass}.{attempt}.{task_key}"),
        task_key,
        task_kind: known(&r.try_get::<String, _>("task_kind").map_err(get)?, |t| {
            TaskKind::parse(t).map(TaskKind::as_str)
        }),
        repair_pass: number(repair_pass)?,
        attempt: number(attempt)?,
        state: attempt_state_text(&state).to_owned(),
        query_ids: r.try_get("query_ids").map_err(get)?,
        child_run_id: child
            .and_then(|c| c.parse().ok())
            .map(|id| RunId::from_uuid(id).to_string()),
        error_class: r.try_get("error_class").map_err(get)?,
        started_at: optional_time(r.try_get("started_us").map_err(get)?)?,
        ended_at: optional_time(r.try_get("ended_us").map_err(get)?)?,
    })
}

fn optional_time(micros: Option<i64>) -> Result<Option<String>, ApiError> {
    micros.map(time_text).transpose()
}

/// `trigger_ref` with the number of its files in place of their paths.
fn numbered(mut referred: crate::api::TriggerRef) -> crate::api::TriggerRef {
    // Files past the named ones, or none named at all, are only in `more`; run ends are not files.
    if referred.runs.is_empty() {
        referred.file_count = referred.files.len() as u64 + referred.more;
        referred.files.clear();
    }
    referred
}

/// A run row's API form, and its queue time (micros) for the cursor.
fn run_of(r: &sqlx::postgres::PgRow) -> Result<(Run, i64), ApiError> {
    let get = |e: sqlx::Error| sql_error(e);
    let id: Uuid = r.try_get("id").map_err(get)?;
    let version = |column: &str| {
        r.try_get::<Option<i32>, _>(column)
            .map_err(get)?
            .map(u32::try_from)
            .transpose()
            .map_err(|_| internal("a stored number is out of range"))
    };
    let state: String = r.try_get("state").map_err(get)?;
    let wait: Option<String> = r.try_get("wait_reason").map_err(get)?;
    let parameters: String = r.try_get("parameters").map_err(get)?;
    let trigger_ref: Option<String> = r.try_get("trigger_ref").map_err(get)?;
    let actor: Option<Uuid> = r.try_get("actor_principal").map_err(get)?;
    let actor_kind: Option<String> = r.try_get("actor_kind").map_err(get)?;
    let actor_name: Option<String> = r.try_get("actor_name").map_err(get)?;
    let repair: i32 = r.try_get("repair_pass").map_err(get)?;
    let queued: i64 = r.try_get("queued_us").map_err(get)?;
    let run = Run {
        id: RunId::from_uuid(id).to_string(),
        job_id: JobId::from_uuid(r.try_get("job_id").map_err(get)?).to_string(),
        job_name: r.try_get("job_name").map_err(get)?,
        job_version: version("number")?,
        first_job_version: version("first_number")?,
        state: run_state_text(&state).to_owned(),
        wait_reason: wait.map(|w| known(&w, |t| WaitReason::parse(t).map(WaitReason::as_str))),
        trigger_kind: known(&r.try_get::<String, _>("trigger_kind").map_err(get)?, |t| {
            TriggerKind::parse(t).map(TriggerKind::as_str)
        }),
        fire_time: optional_time(r.try_get("fire_us").map_err(get)?)?,
        // What a newer release wrote does not fail the list.
        trigger_ref: trigger_ref
            .and_then(|t| serde_json::from_str::<crate::api::TriggerRef>(&t).ok())
            .map(numbered),
        parameters: serde_json::from_str(&parameters).map_err(crate::errors::bad_json(
            "a stored run's parameters do not parse",
        ))?,
        actor: actor.map(|a| principal(a, actor_kind.as_deref(), actor_name)),
        repair_pass: u32::try_from(repair)
            .map_err(|_| internal("a stored number is out of range"))?,
        queued_at: time_text(queued)?,
        started_at: optional_time(r.try_get("started_us").map_err(get)?)?,
        ended_at: optional_time(r.try_get("ended_us").map_err(get)?)?,
        cost: None,
        currency: None,
    };
    Ok((run, queued))
}

/// A stored value as the API answers it: one this release does not know reads as `unknown`.
fn known(text: &str, parse: impl Fn(&str) -> Option<&'static str>) -> String {
    parse(text).unwrap_or("unknown").to_owned()
}

/// The holder of the workspace's rows.
pub(crate) fn holder(caller: &Caller, ws: Uuid) -> Holder {
    Holder {
        org_id: caller.org_id,
        workspace_id: ws,
    }
}

/// The caller, as a run's events name it.
pub(crate) fn actor(caller: &Caller) -> Actor {
    Actor::Principal(caller.principal_id)
}

pub(crate) fn run_not_found(run: &str) -> ApiError {
    ApiError::not_found()
        .with_class(KRISHIV_JOB_RUN_NOT_FOUND, None)
        .with_cause(Cause::new("run ").length_of(run))
}

/// The run's `Idempotency-Key`, when the request carries a usable one.
fn idempotency_key(headers: &HeaderMap) -> Option<String> {
    headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .filter(|k| !k.is_empty() && k.len() <= MAX_KEY_BYTES)
        .map(str::to_owned)
}

/// A manual run to insert.
pub(crate) struct ManualRun<'a> {
    /// The job's organization and workspace.
    pub(crate) holder: Holder,
    /// Who the run's first event names.
    pub(crate) actor: Actor,
    pub(crate) job_id: Uuid,
    pub(crate) job_name: &'a str,
    pub(crate) version_id: Uuid,
    pub(crate) actor_principal: Uuid,
    pub(crate) run_as: Uuid,
    pub(crate) parameters: BTreeMap<String, String>,
    pub(crate) key: Option<&'a str>,
}

/// Admits and inserts a manual run of `definition`, with its first event and its root attempts.
pub(crate) async fn create_run(
    tx: &mut TenantTx,
    new: ManualRun<'_>,
    definition: &JobDefinition,
) -> Result<Uuid, ApiError> {
    let (org, ws) = (new.holder.org_id, new.holder.workspace_id);
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT pg_advisory_xact_lock({ADMISSION})"
    )))
    .bind(new.job_id)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    let row = new_run::NewRun {
        org_id: org,
        workspace_id: ws,
        job_id: new.job_id,
        job_name: new.job_name,
        job_version_id: new.version_id,
        run_as: new.run_as,
        parameters: serde_json::to_value(&new.parameters)
            .map_err(crate::errors::bad_json("run parameters do not serialize"))?,
        start: Start::Manual {
            actor: new.actor_principal,
            idempotency_key: new.key,
        },
    };
    let id = new_run::insert(tx, row)
        .await
        .map_err(store_error)?
        .ok_or_else(|| internal("a run started by hand was not inserted"))?;
    // Under the admission lock: two calls, or a call and a fire, do not both take the last place.
    let active: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM runs WHERE job_id = $1 AND state IN {ACTIVE} \
         AND trigger_kind <> 'backfill'"
    )))
    .bind(new.job_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    if active > MAX_ACTIVE_RUNS {
        return Err(ApiError::new(
            ErrorCode::QuotaExceeded,
            "A job has at most 50 active runs.",
        )
        .with_class(KRISHIV_JOB_LIMIT_EXCEEDED, None)
        .with_hint("Wait for a run to end, or cancel one."));
    }
    let detail = json!({
        "state": RunState::Queued.as_str(),
        "trigger_kind": TriggerKind::Manual.as_str(),
    });
    event(tx, &new.holder, new.actor, id, "run.state", detail)
        .await
        .map_err(store_error)?;
    insert_root_attempts(tx, org, ws, id, new.version_id, definition)
        .await
        .map_err(sql_error)?;
    Ok(id)
}

/// The parameters of a run: the definition's defaults with `overrides`; an unknown name is refused.
pub(crate) fn parameters_of(
    defaults: &BTreeMap<String, String>,
    overrides: BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, ApiError> {
    if let Some(name) = overrides.keys().find(|name| !defaults.contains_key(*name)) {
        return Err(bad_field(
            &format!("parameters.{name}"),
            "is not a parameter of the job",
        ));
    }
    let mut merged = defaults.clone();
    merged.extend(overrides);
    parameters_fit(&merged)?;
    Ok(merged)
}

/// The run `key` already made for the job: answered only to the same caller, asking for values it has.
async fn replayed(
    tx: &mut TenantTx,
    job: Uuid,
    key: &str,
    caller: Uuid,
    asked: &serde_json::Value,
) -> Result<Option<Uuid>, ApiError> {
    let found: Option<(Uuid, bool)> = sqlx::query_as(
        "SELECT id, coalesce(actor_principal = $3, false) AND parameters @> $4 \
         FROM runs WHERE job_id = $1 AND idempotency_key = $2",
    )
    .bind(job)
    .bind(key)
    .bind(caller)
    .bind(asked)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    match found {
        Some((id, true)) => Ok(Some(id)),
        Some((_, false)) => Err(ApiError::new(
            ErrorCode::IdempotencyMismatch,
            "This Idempotency-Key started another run of the job.",
        )
        .with_hint("Send a new key.")),
        None => Ok(None),
    }
}

/// A page's room and whether there is more, from a fetch of `size + 1`.
fn room(size: u32) -> usize {
    usize::try_from(size).unwrap_or(usize::MAX)
}

impl Jobs {
    async fn run_job(
        &self,
        by: By,
        ws: Uuid,
        job: &str,
        key: Option<String>,
        body: &[u8],
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let caller = by.caller;
        let body: RunJob = if body.trim_ascii().is_empty() {
            RunJob::default()
        } else {
            object_body(body, "a run")?
        };
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, job).await?;
        let mut attempt = audited::Attempt::begin(tx)
            .await
            .map_err(|HttpError(e)| e)?;
        let made = self
            .run_in(
                attempt.tx(),
                &by,
                ws,
                job,
                (key.as_deref(), body),
                reservation.as_ref(),
            )
            .await;
        let answer = by.end(attempt, &RUN_JOB, target.object(), made).await?;
        Ok(answer.into_response())
    }

    /// The manual run, in its transaction, with the answer of its `key`.
    async fn run_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        job: &str,
        (key, body): (Option<&str>, RunJob),
        reservation: Option<&idempotency::Reservation>,
    ) -> Result<StoredAnswer, ApiError> {
        let caller = &by.caller;
        let row = self.readable(tx, caller, ws, job, true).await?;
        if !self.may(caller, "run", ws, row.owner, row.id).await? {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "Running this job needs RUN on it.",
            ));
        }
        // Before the replay, which hands them to the database: a NUL is refused there too.
        parameters_fit(&body.parameters)?;
        let asked = serde_json::to_value(&body.parameters)
            .map_err(crate::errors::bad_json("run parameters do not serialize"))?;
        // A key that made a run answers it before the body is checked against today's definition, which may
        // no longer take the same values. The job's row is locked, so no other call makes one meanwhile.
        let made = match key {
            Some(key) => replayed(tx, row.id, key, caller.principal_id, &asked).await?,
            None => None,
        };
        let run_id = if let Some(id) = made {
            id
        } else {
            let definition = stored_definition(&row.definition)?;
            let parameters = parameters_of(&definition.parameters, body.parameters)?;
            let new = ManualRun {
                holder: holder(caller, ws),
                actor: actor(caller),
                job_id: row.id,
                job_name: &row.name,
                version_id: row.version_id,
                actor_principal: caller.principal_id,
                run_as: row.run_as,
                parameters,
                key,
            };
            let id = create_run(tx, new, &definition).await?;
            let run = RunId::from_uuid(id).to_string();
            let trigger = TriggerKind::Manual.as_str();
            let details = [("run_id", run.as_str()), ("trigger", trigger)];
            by.job(tx, &RUN_JOB, (row.id, &row.name), &[], &details)
                .await?;
            id
        };
        let run = self
            .find_run(tx, run_id)
            .await?
            .ok_or_else(|| internal("the run just inserted is not found"))?;
        let location = format!("/api/v1/w/{}/runs/{}", WorkspaceId::from_uuid(ws), run.id);
        let answer = StoredAnswer::new(
            StatusCode::ACCEPTED,
            serde_json::to_value(&run)
                .map_err(crate::errors::bad_json("a run does not serialize"))?,
        )
        .location(location);
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }

    /// The run as a change answers it: with the operator's currency, and without its cost.
    pub(crate) async fn find_run(
        &self,
        tx: &mut TenantTx,
        run: Uuid,
    ) -> Result<Option<Run>, ApiError> {
        let text = format!("{RUN_SELECT} WHERE r.id = $1");
        let found = sqlx::query(sqlx::AssertSqlSafe(text))
            .bind(run)
            .fetch_optional(&mut **tx)
            .await
            .map_err(sql_error)?;
        found
            .as_ref()
            .map(|r| {
                run_of(r).map(|(run, _)| Run {
                    currency: self.currency,
                    ..run
                })
            })
            .transpose()
    }

    /// Pauses (`paused`) or resumes the job: its flag and its triggers, one version up; no change when it is so.
    async fn set_paused(
        &self,
        by: By,
        ws: Uuid,
        job: &str,
        paused: bool,
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, job).await?;
        let entry = if paused { &PAUSE_JOB } else { &RESUME_JOB };
        let mut attempt = audited::Attempt::begin(tx)
            .await
            .map_err(|HttpError(e)| e)?;
        let made = self
            .set_paused_in(
                attempt.tx(),
                &by,
                ws,
                job,
                (paused, entry),
                reservation.as_ref(),
            )
            .await;
        let job = by.end(attempt, entry, target.object(), made).await?;
        Ok(with_etag(job))
    }

    /// The pause or resume, in its transaction.
    async fn set_paused_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        job: &str,
        (paused, entry): (bool, &'static RouteEntry),
        reservation: Option<&idempotency::Reservation>,
    ) -> Result<Job, ApiError> {
        let caller = &by.caller;
        let row = self.readable(tx, caller, ws, job, true).await?;
        if !self.may(caller, "manage", ws, row.owner, row.id).await? {
            let verb = if paused { "Pausing" } else { "Resuming" };
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                format!("{verb} this job needs MANAGE on it."),
            ));
        }
        if row.paused != paused {
            sqlx::query(
                "UPDATE jobs SET paused = $2, version = version + 1, updated_at = now(), \
                                 resumed_at = CASE WHEN $2 THEN resumed_at ELSE now() END \
                 WHERE id = $1",
            )
            .bind(row.id)
            .bind(paused)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
            Self::turn_triggers(tx, row.id, !paused).await?;
            by.job(tx, entry, (row.id, &row.name), &[], &[]).await?;
        }
        let id_text = JobId::from_uuid(row.id).to_string();
        let row = Self::find(tx, &id_text, false)
            .await?
            .ok_or_else(|| internal("the job just changed is not found"))?;
        let job = job_of(&row)?;
        let answer = StoredAnswer::new(
            StatusCode::OK,
            serde_json::to_value(&job)
                .map_err(crate::errors::bad_json("a job does not serialize"))?,
        )
        .etag(format!("\"{}\"", job.version));
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(job)
    }

    async fn cancel_run(
        &self,
        by: By,
        ws: Uuid,
        run: &str,
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let id = run.parse::<RunId>().map_err(|_| run_not_found(run))?;
        let tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let mut attempt = audited::Attempt::begin(tx)
            .await
            .map_err(|HttpError(e)| e)?;
        let made = self
            .cancel_in(
                attempt.tx(),
                &by,
                ws,
                (run, id.as_uuid()),
                reservation.as_ref(),
            )
            .await;
        let id = id.to_string();
        let object = Object {
            kind: "run",
            id: Some(&id),
            name: None,
        };
        let (answer, end) = by.end(attempt, &CANCEL_RUN, object, made).await?;
        if let Some(end) = end {
            end.count(&self.metrics);
        }
        Ok(answer.into_response())
    }

    /// The cancel, in its transaction, with the run's end for the caller to count after the commit.
    async fn cancel_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        (run, id): (&str, Uuid),
        reservation: Option<&idempotency::Reservation>,
    ) -> Result<(StoredAnswer, Option<RunEnd>), ApiError> {
        let caller = &by.caller;
        self.readable_run(tx, caller, ws, run).await?;
        if !self.may_run(tx, caller, ws, id).await? {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "Cancelling this run needs RUN on its job.",
            ));
        }
        let (cancelled, end) = outcome::cancel(tx, &holder(caller, ws), actor(caller), id)
            .await
            .map_err(store_error)?;
        let run = self
            .find_run(tx, id)
            .await?
            .ok_or_else(|| internal("the run just cancelled is not found"))?;
        if cancelled {
            by.run(tx, &CANCEL_RUN, id, &[("job_id", &run.job_id)])
                .await?;
        }
        let answer = StoredAnswer::new(
            StatusCode::OK,
            serde_json::to_value(&run)
                .map_err(crate::errors::bad_json("a run does not serialize"))?,
        );
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok((answer, end))
    }

    async fn list_runs(
        &self,
        caller: Caller,
        ws: Uuid,
        query: &RunsQuery,
        raw: Option<&str>,
    ) -> Result<Page<Run>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let job = query.job.as_deref().map(JobFilter::parse).transpose()?;
        let backfill = query
            .backfill
            .as_deref()
            .map(|text| {
                text.parse::<BackfillId>()
                    .map(|id| id.as_uuid())
                    .map_err(|_| bad_field("backfill", "is a `bf_` id"))
            })
            .transpose()?;
        if let Some(state) = query.state.as_deref()
            && RunState::parse(state).is_none()
        {
            return Err(bad_field("state", "is not a run state"));
        }
        if let Some(trigger) = query.trigger.as_deref()
            && TriggerKind::parse(trigger).is_none()
        {
            return Err(bad_field("trigger", "is not a trigger kind"));
        }
        let filter_text = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            None => None,
            Some(token) => {
                let key = decode(token, &filter_text, now)?;
                Some(after_of(&key).ok_or_else(|| bad_field("page_token", "is not valid"))?)
            }
        };
        let only = self.reach(&caller, "read", ws).await?;
        let mut text = format!("{RUN_SELECT} WHERE {RUN_OF_THE_USER}");
        let mut n = 0;
        let mut next = || {
            n += 1;
            n
        };
        if only.is_some() {
            // `OWN_RUNS` reads `$1` and `$2`.
            next();
            next();
            text.push_str(&format!(" AND {OWN_RUNS}"));
        }
        if job.is_some() {
            let (id, name) = (next(), next());
            text.push_str(&format!(
                " AND r.job_id = coalesce(${id}, (SELECT id FROM jobs WHERE name_key = ${name}))"
            ));
        }
        if query.state.is_some() {
            text.push_str(&format!(" AND r.state = ${}", next()));
        }
        if query.trigger.is_some() {
            text.push_str(&format!(" AND r.trigger_kind = ${}", next()));
        }
        if backfill.is_some() {
            text.push_str(&format!(" AND r.backfill_id = ${}", next()));
        }
        if after.is_some() {
            let (a, b) = (next(), next());
            text.push_str(&format!(
                " AND (r.queued_at, r.id) < (to_timestamp(${a}::bigint / 1000000.0), ${b})"
            ));
        }
        text.push_str(&format!(
            " ORDER BY r.queued_at DESC, r.id DESC LIMIT {}",
            u64::from(size) + 1
        ));
        let mut sql = sqlx::query(sqlx::AssertSqlSafe(text));
        if let Some((me, granted)) = only {
            sql = sql.bind(me).bind(granted);
        }
        if let Some(job) = job {
            sql = sql.bind(job.id).bind(job.name_key);
        }
        if let Some(state) = &query.state {
            sql = sql.bind(state);
        }
        if let Some(trigger) = &query.trigger {
            sql = sql.bind(trigger);
        }
        if let Some(backfill) = backfill {
            sql = sql.bind(backfill);
        }
        if let Some((micros, id)) = after {
            sql = sql.bind(micros).bind(id);
        }
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let rows = sql.fetch_all(&mut *tx).await.map_err(sql_error)?;
        let mut runs = rows.iter().map(run_of).collect::<Result<Vec<_>, _>>()?;
        let more = runs.len() > room(size);
        runs.truncate(room(size));
        self.add_costs(&mut tx, runs.iter_mut().map(|(run, queued)| (run, *queued)))
            .await?;
        tx.rollback().await.map_err(store_error)?;
        let token = runs.last().filter(|_| more).and_then(|(run, queued)| {
            let id = run.id.parse::<RunId>().ok()?;
            Some(encode(
                vec![json!(queued), json!(id.as_uuid().to_string())],
                &filter_text,
                now,
            ))
        });
        let items = runs.into_iter().map(|(run, _)| run).collect();
        Ok(match token {
            Some(token) => Page::with_next(items, token),
            None => Page::last(items),
        })
    }

    /// Whether `caller` has RUN on the job of the run `id`.
    pub(crate) async fn may_run(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        id: Uuid,
    ) -> Result<bool, ApiError> {
        let Some((me, granted)) = self.reach(caller, "run", ws).await? else {
            return Ok(true);
        };
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM runs r \
                            JOIN jobs j ON j.org_id = r.org_id AND j.workspace_id = r.workspace_id AND j.id = r.job_id \
                            WHERE r.org_id = $3 AND r.workspace_id = $4 AND r.id = $1 \
                              AND (j.owner_principal = $2 OR j.id = ANY($5)))",
        )
        .bind(id)
        .bind(me)
        .bind(caller.org_id)
        .bind(ws)
        .bind(granted)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)
    }

    /// The run `{run}` names, if the caller may read it, in `tx`.
    pub(crate) async fn readable_run(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        run: &str,
    ) -> Result<Run, ApiError> {
        let id = run.parse::<RunId>().map_err(|_| run_not_found(run))?;
        let only = self.reach(caller, "read", ws).await?;
        let text = if only.is_some() {
            format!("{RUN_SELECT} WHERE {OWN_RUNS} AND {RUN_OF_THE_USER} AND r.id = $3")
        } else {
            format!("{RUN_SELECT} WHERE {RUN_OF_THE_USER} AND r.id = $1")
        };
        let mut sql = sqlx::query(sqlx::AssertSqlSafe(text));
        if let Some((me, granted)) = only {
            sql = sql.bind(me).bind(granted);
        }
        let found = sql
            .bind(id.as_uuid())
            .fetch_optional(&mut **tx)
            .await
            .map_err(sql_error)?;
        match found {
            Some(r) => run_of(&r).map(|(run, _)| run),
            None => Err(run_not_found(run)),
        }
    }

    async fn get_run(&self, caller: Caller, ws: Uuid, run: &str) -> Result<Run, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let mut found = self.readable_run(&mut tx, &caller, ws, run).await?;
        // A run that is read is one this release parses the time of.
        let queued = found
            .queued_at
            .parse::<jiff::Timestamp>()
            .map_err(|_| internal("a stored time is out of range"))?
            .as_microsecond();
        self.add_costs(&mut tx, std::iter::once((&mut found, queued)))
            .await?;
        let stored: Option<Value> =
            sqlx::query_scalar("SELECT trigger_ref FROM runs WHERE id = $1")
                .bind(
                    found
                        .id
                        .parse::<RunId>()
                        .map_err(|_| internal("a run id does not read"))?
                        .as_uuid(),
                )
                .fetch_one(&mut *tx)
                .await
                .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        // The count is taken again from this read: a file may have joined the queued run since the first one, and the
        // count and the paths must agree.
        found.trigger_ref = stored
            .clone()
            .and_then(|s| serde_json::from_value(s).ok())
            .map(numbered);
        // The paths, for who may read the volume.
        let volume = stored
            .as_ref()
            .and_then(|s| s["volume"].as_str())
            .and_then(|v| v.parse::<VolumeId>().ok());
        if let Some(volume) = volume
            && self.volumes.may_read(&caller, ws, volume.as_uuid()).await?
            && let Some(referred) = found.trigger_ref.as_mut()
        {
            referred.files = stored
                .and_then(|s| serde_json::from_value(s["files"].clone()).ok())
                .unwrap_or_default();
        }
        Ok(found)
    }

    async fn run_tasks(
        &self,
        caller: Caller,
        ws: Uuid,
        run: &str,
        query: &PageQuery,
        raw: Option<&str>,
    ) -> Result<Page<Attempt>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let filter_text = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            None => None,
            Some(token) => match decode(token, &filter_text, now)?.as_slice() {
                [
                    Value::Number(pass),
                    Value::String(task),
                    Value::Number(attempt),
                ] => Some((
                    pass.as_i64().and_then(|n| i32::try_from(n).ok()),
                    task.clone(),
                    attempt.as_i64().and_then(|n| i32::try_from(n).ok()),
                )),
                _ => None,
            }
            .and_then(|(p, t, a)| Some((p?, t, a?)))
            .filter(|(_, task, _)| attempt_key_ok(task))
            .map(Some)
            .ok_or_else(|| bad_field("page_token", "is not valid"))?,
        };
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let found = self.readable_run(&mut tx, &caller, ws, run).await?;
        let id = found
            .id
            .parse::<RunId>()
            .map_err(|_| internal("a run id does not parse"))?
            .as_uuid();
        let (pass, task, attempt) = after.unwrap_or((-1, String::new(), -1));
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {ATTEMPT_COLUMNS} FROM task_attempts \
                 WHERE run_id = $1 AND (repair_pass, task_key, attempt) > ($2, $3, $4) \
                 ORDER BY repair_pass, task_key, attempt LIMIT $5"
        )))
        .bind(id)
        .bind(pass)
        .bind(task)
        .bind(attempt)
        .bind(i64::from(size) + 1)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let mut items = rows.iter().map(attempt_of).collect::<Result<Vec<_>, _>>()?;
        let more = items.len() > room(size);
        items.truncate(room(size));
        let token = items.last().filter(|_| more).map(|last| {
            encode(
                vec![
                    json!(last.repair_pass),
                    json!(last.task_key),
                    json!(last.attempt),
                ],
                &filter_text,
                now,
            )
        });
        Ok(match token {
            Some(token) => Page::with_next(items, token),
            None => Page::last(items),
        })
    }

    async fn run_events(
        &self,
        caller: Caller,
        ws: Uuid,
        run: &str,
        query: &PageQuery,
        raw: Option<&str>,
    ) -> Result<Page<RunEvent>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let filter_text = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            None => 0,
            Some(token) => match decode(token, &filter_text, now)?.as_slice() {
                [Value::Number(n)] => n
                    .as_i64()
                    .ok_or_else(|| bad_field("page_token", "is not valid"))?,
                _ => return Err(bad_field("page_token", "is not valid")),
            },
        };
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let found = self.readable_run(&mut tx, &caller, ws, run).await?;
        let id = found
            .id
            .parse::<RunId>()
            .map_err(|_| internal("a run id does not parse"))?
            .as_uuid();
        let rows = sqlx::query(
            "SELECT seq, kind, detail::text AS detail, (extract(epoch FROM at) * 1000000)::bigint AS at_us \
             FROM job_run_events WHERE run_id = $1 AND seq > $2 ORDER BY seq LIMIT $3",
        )
        .bind(id)
        .bind(after)
        .bind(i64::from(size) + 1)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let mut items = Vec::with_capacity(rows.len());
        for r in &rows {
            let get = |e: sqlx::Error| sql_error(e);
            let seq: i64 = r.try_get("seq").map_err(get)?;
            let detail: String = r.try_get("detail").map_err(get)?;
            items.push(RunEvent {
                id: seq.to_string(),
                seq,
                at: time_text(r.try_get("at_us").map_err(get)?)?,
                kind: r.try_get("kind").map_err(get)?,
                detail: serde_json::from_str(&detail)
                    .map_err(crate::errors::bad_json("a stored run event does not parse"))?,
            });
        }
        let more = items.len() > room(size);
        items.truncate(room(size));
        let token = items
            .last()
            .filter(|_| more)
            .map(|last| encode(vec![json!(last.seq)], &filter_text, now));
        Ok(match token {
            Some(token) => Page::with_next(items, token),
            None => Page::last(items),
        })
    }
}

/// Mounts the run routes.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_runs<S>(router: ApiRouter<S>, jobs: &Jobs) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (run, pause, resume, cancel, repair, list, get, tasks, events) = (
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
        jobs.clone(),
    );
    router
        .mount(
            &RUN_JOB,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, job)): Path<(String, String)>,
                  headers: HeaderMap,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                run.run_job(by, ws, &job, idempotency_key(&headers), &body, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &PAUSE_JOB,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, job)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                pause
                    .set_paused(by, ws, &job, true, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &RESUME_JOB,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, job)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                resume
                    .set_paused(by, ws, &job, false, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &CANCEL_RUN,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, run)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                cancel
                    .cancel_run(by, ws, &run, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &REPAIR_RUN,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, run)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                let by = By::of(caller, recorder).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                repair
                    .repair_run(by, ws, &run, &body, reservation)
                    .await
                    .map_err(HttpError)
            },
        )?
        .mount(
            &LIST_RUNS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<RunsQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                list.list_runs(caller, ws, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &GET_RUN,
            move |caller: Option<Extension<Caller>>, Path((ws, run)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                get.get_run(caller, ws, &run)
                    .await
                    .map(|run| ApiJson(run).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &LIST_RUN_TASKS,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, run)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<PageQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                tasks
                    .run_tasks(caller, ws, &run, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &LIST_RUN_EVENTS,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, run)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<PageQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                events
                    .run_events(caller, ws, &run, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_api::access::capped;
    use krishiv_platform_api::{CapScope, TokenCap};

    #[test]
    fn a_run_token_starts_and_cancels_runs_and_no_more() {
        let cap = TokenCap {
            scope: CapScope::Run,
            workspaces: Vec::new().into(),
        };
        let covered = |entry: &RouteEntry| capped(&cap, entry, "use", "workspace", &[]).is_none();
        assert!(covered(&RUN_JOB) && covered(&CANCEL_RUN));
        assert!(!covered(&REPAIR_RUN) && !covered(&crate::jobs::CREATE_JOB));
    }

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn overrides_replace_defaults_and_an_unknown_name_is_refused() {
        let defaults = map(&[("day", "today"), ("region", "eu")]);
        let merged = parameters_of(&defaults, map(&[("day", "2026-12-01")]));
        assert_eq!(
            merged.ok(),
            Some(map(&[("day", "2026-12-01"), ("region", "eu")]))
        );
        assert!(parameters_of(&defaults, map(&[("days", "1")])).is_err());
    }

    #[test]
    fn a_key_is_kept_only_when_usable() {
        let mut headers = HeaderMap::new();
        assert_eq!(idempotency_key(&headers), None);
        headers.insert(
            "idempotency-key",
            "k-1".parse().unwrap_or_else(|_| unreachable!()),
        );
        assert_eq!(idempotency_key(&headers).as_deref(), Some("k-1"));
        headers.insert(
            "idempotency-key",
            "x".repeat(256).parse().unwrap_or_else(|_| unreachable!()),
        );
        assert_eq!(idempotency_key(&headers), None);
    }
}
