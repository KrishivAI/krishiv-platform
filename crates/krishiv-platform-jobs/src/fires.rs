// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! When schedules fire: `GET /jobs/fires` lists the coming fires of the saved
//! cron triggers, `GET /jobs/fires/preview` the next fires of an expression that is not saved yet (the job editor).
//! Both ask the Trigger loop's evaluator ([`crate::cron`]), so no client evaluates cron.
//!
//! Nothing is stored for either: a fire is computed when asked. The list merges the triggers by fire time, so a page
//! costs one search per trigger and one per fire on it, whatever the range holds.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use axum::Extension;
use axum::extract::{Path, RawQuery};
use axum::response::IntoResponse;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::openapi::{Answer, Doc, QueryParam, schema};
use krishiv_platform_api::page::{decode, encode, filters_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, HttpError, Method, MountError, RouteEntry,
    store_error, time_text,
};
use krishiv_platform_types::{
    ApiError, FieldProblem, JobId, PageSize, PageToken, PlatformId, TriggerId,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row as _;
use uuid::Uuid;

use crate::cron::{CronError, Dst, Fire, Schedule};
use crate::definition::TriggerDefinition;
use crate::jobs::{
    JobFilter, Jobs, WORKSPACE_USE, bad_field, internal, signed_in, sql_error, workspace_of,
};
use crate::model::OverlapPolicy;

/// The range of `GET /jobs/fires` is empty, or longer than [`MAX_RANGE`].
pub const KRISHIV_JOB_FIRES_RANGE_INVALID: &str = "KRISHIV_JOB_FIRES_RANGE_INVALID";

/// The longest range listed: 31 days.
pub const MAX_RANGE: SignedDuration = SignedDuration::from_hours(31 * 24);
/// Most fires of a preview.
pub const MAX_PREVIEW: u32 = 10;
/// The fires of a preview that names no count.
const DEFAULT_PREVIEW: u32 = 5;

/// `GET /api/v1/w/{ws}/jobs/fires`.
pub static LIST_FIRES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/jobs/fires",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["fire_time, oldest first", "id"])
.query(&[
    QueryParam::required("from", "The start of the range (RFC 3339); one in the past counts as now."),
    QueryParam::required("to", "The end of the range (RFC 3339), not in it; at most 31 days after its start."),
    QueryParam::optional("job", "Only this job's fires: its id (`job_…`) or its name."),
])
.doc(Doc {
    operation_id: "list_job_fires",
    summary: "The coming fires of the cron triggers of the jobs the caller may read, from `from` up to but not at `to` \
              (RFC 3339, at most 31 days), oldest first, then by trigger. A `from` in the past counts as now; \
              `from_used` says which was used. `job` keeps one job's. A paused job's fires are listed with `paused`.",
    request: None,
    answers: &[Answer::json(200, "One page of fires.", schema::<FiresPage>)],
});

/// `GET /api/v1/w/{ws}/jobs/fires/preview`.
pub static PREVIEW_FIRES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/jobs/fires/preview",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.query(&[
    QueryParam::required("expression", "The cron expression, five fields."),
    QueryParam::required("time_zone", "The IANA zone its times are in."),
    QueryParam::integer("count", "How many fires.", 1, MAX_PREVIEW, DEFAULT_PREVIEW),
])
.doc(Doc {
    operation_id: "preview_job_fires",
    summary: "The next fires from now of a cron `expression` in a `time_zone`, without saving it: `count` of them \
              (1 to 10, 5 by default). A problem is `400` with the field `expression` or `time_zone`.",
    request: None,
    answers: &[Answer::json(200, "The next fires.", schema::<FiresPreview>)],
});

/// The fire routes' entries, for the public table.
#[must_use]
pub fn fire_entries() -> Vec<&'static RouteEntry> {
    vec![&LIST_FIRES, &PREVIEW_FIRES]
}

/// When a schedule fires once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct FireTime {
    /// The instant (RFC 3339, UTC); the run's `fire_time`.
    pub fire_time: String,
    /// The same instant as the trigger's zone reads it, with its offset then.
    pub local_time: String,
    /// `none`; `gap_moved` when the asked local time did not exist and the fire moved to the first valid instant;
    /// `overlap_first` when it existed twice and the fire is the first.
    #[schema(value_type = String)]
    pub dst: Dst,
    /// The local time that did not exist, without an offset; only with `gap_moved`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub asked_local_time: Option<String>,
}

/// One coming fire of a job's trigger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct JobFire {
    /// `job_…`.
    pub job_id: String,
    /// The job's name.
    pub job_name: String,
    /// `trg_…`.
    pub trigger_id: String,
    /// When.
    #[serde(flatten)]
    pub time: FireTime,
    /// The trigger's IANA zone.
    pub time_zone: String,
    /// The job is paused: it fires then only if it is resumed before.
    pub paused: bool,
    /// What the fire does while a run of the job is active: `skip`, `queue` or `replace`.
    #[schema(value_type = String)]
    pub overlap_policy: OverlapPolicy,
}

/// One page of `GET /jobs/fires`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct FiresPage {
    /// The fires.
    pub items: Vec<JobFire>,
    /// Where the listed range starts: the asked `from`, or the time of the first page's request when that was later.
    pub from_used: String,
    /// The token for the next page; absent on the last.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub next_page_token: Option<PageToken>,
}

/// The answer of `GET /jobs/fires/preview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct FiresPreview {
    /// The next fires, soonest first.
    pub items: Vec<FireTime>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FiresQuery {
    from: String,
    to: String,
    job: Option<String>,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewQuery {
    expression: String,
    time_zone: String,
    count: Option<u32>,
}

impl FireTime {
    fn new(schedule: &Schedule, fire: &Fire) -> Result<Self, ApiError> {
        Ok(Self {
            fire_time: time_text(fire.at.as_microsecond())?,
            local_time: schedule.local_text(fire.at),
            dst: fire.dst,
            asked_local_time: fire
                .asked
                .map(|at| at.strftime("%Y-%m-%dT%H:%M:%S").to_string()),
        })
    }
}

/// The range listed, from the query and the request's time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Range {
    from_used: Timestamp,
    to: Timestamp,
}

impl Range {
    /// `first_from` is the `from_used` of the first page, when this is a later one: a calendar that pages slowly keeps
    /// its range.
    fn new(
        from: Timestamp,
        to: Timestamp,
        now: Timestamp,
        first_from: Option<Timestamp>,
    ) -> Result<Self, ApiError> {
        // A page token holds whole microseconds: the range does too, so a later page checks the same one. Fires are
        // on whole seconds, so an end rounded up keeps the same fires in `[from, to)`.
        let whole = |t: Timestamp| {
            let below = t.as_microsecond();
            let part = t.as_nanosecond() > i128::from(below) * 1_000;
            Timestamp::from_microsecond(below.saturating_add(i64::from(part)))
                .map_err(|_| internal("a time is out of range"))
        };
        let from_used = whole(first_from.unwrap_or_else(|| from.max(now)))?;
        let to = whole(to)?;
        let invalid = |problem: &str| {
            bad_field("to", problem).with_class(KRISHIV_JOB_FIRES_RANGE_INVALID, None)
        };
        if to <= from_used {
            return Err(invalid("is after `from`, and in the future"));
        }
        if to.duration_since(from_used) > MAX_RANGE {
            return Err(invalid(
                "is at most 31 days after `from`, or after now when `from` is past",
            ));
        }
        Ok(Self { from_used, to })
    }
}

/// The last item of a page: its fire time (micros), its trigger, and the range's `from_used` (micros).
type Cursor = (i64, Uuid, i64);

fn cursor_of(key: &[Value]) -> Option<Cursor> {
    match key {
        [Value::Number(at), Value::String(id), Value::Number(from)] => {
            Some((at.as_i64()?, id.parse().ok()?, from.as_i64()?))
        }
        _ => None,
    }
}

/// A saved trigger as the list needs it.
struct Trigger {
    id: Uuid,
    job: JobId,
    job_name: String,
    paused: bool,
    time_zone: String,
    overlap: OverlapPolicy,
    schedule: Schedule,
}

/// The first `n` fires of `triggers` in `range` after `after`, by fire time and then trigger id.
fn merged(
    triggers: &[Trigger],
    range: Range,
    after: Option<(Timestamp, Uuid)>,
    n: usize,
) -> Vec<(usize, Fire)> {
    let just_before = |at: Timestamp| at - SignedDuration::from_nanos(1);
    let mut next = BinaryHeap::with_capacity(triggers.len());
    let push = |next: &mut BinaryHeap<_>, i: usize, fire: Option<Fire>| {
        if let Some(fire) = fire.filter(|f| f.at < range.to) {
            let waiting = (fire.at, triggers[i].id, i);
            next.push(Reverse((waiting, HeapFire(fire))));
        }
    };
    for (i, trigger) in triggers.iter().enumerate() {
        let start = match after {
            None => just_before(range.from_used),
            // At the cursor's own instant, the triggers after the cursor's are still to come.
            Some((at, id)) if trigger.id > id => just_before(at),
            Some((at, _)) => at,
        };
        push(&mut next, i, trigger.schedule.next_after(start));
    }
    let mut fires = Vec::new();
    while fires.len() < n {
        let Some(Reverse(((at, _, i), HeapFire(fire)))) = next.pop() else {
            break;
        };
        fires.push((i, fire));
        push(&mut next, i, triggers[i].schedule.next_after(at));
    }
    fires
}

/// A fire carried beside its heap key, which alone decides the order.
#[derive(Debug)]
struct HeapFire(Fire);

impl PartialEq for HeapFire {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for HeapFire {}

impl PartialOrd for HeapFire {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapFire {
    fn cmp(&self, _: &Self) -> std::cmp::Ordering {
        std::cmp::Ordering::Equal
    }
}

fn instant(field: &str, text: &str) -> Result<Timestamp, ApiError> {
    text.parse()
        .map_err(|_| bad_field(field, "is an RFC 3339 time with an offset"))
}

/// The answer of a preview at `now`.
fn preview(query: &PreviewQuery, now: Timestamp) -> Result<FiresPreview, ApiError> {
    let count = query.count.unwrap_or(DEFAULT_PREVIEW);
    if !(1..=MAX_PREVIEW).contains(&count) {
        return Err(bad_field("count", "is 1 to 10"));
    }
    let schedule = match Schedule::parse(&query.expression, &query.time_zone) {
        Ok(schedule) => schedule,
        Err(first) => {
            let mut problems = vec![first];
            // Both fields are on the form, so both problems are named at once.
            if problems[0] != CronError::Zone
                && let Err(CronError::Zone) = Schedule::parse("* * * * *", &query.time_zone)
            {
                problems.push(CronError::Zone);
            }
            let details = problems
                .iter()
                .map(|problem| FieldProblem {
                    field: match problem {
                        CronError::Zone => "time_zone",
                        _ => "expression",
                    }
                    .to_owned(),
                    problem: problem.to_string(),
                })
                .collect();
            return Err(ApiError::invalid_fields(
                "The schedule is not valid.",
                details,
            ));
        }
    };
    let mut items = Vec::new();
    let mut at = now;
    for _ in 0..count {
        let Some(fire) = schedule.next_after(at) else {
            break;
        };
        items.push(FireTime::new(&schedule, &fire)?);
        at = fire.at;
    }
    Ok(FiresPreview { items })
}

impl Jobs {
    async fn fires(
        &self,
        caller: Caller,
        ws: Uuid,
        query: &FiresQuery,
        raw: Option<&str>,
        now: Timestamp,
    ) -> Result<FiresPage, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let room = usize::try_from(size).unwrap_or(usize::MAX);
        let job = query.job.as_deref().map(JobFilter::parse).transpose()?;
        let filter_text = filters_of(raw);
        let after = query
            .page_token
            .as_ref()
            .map(|token| {
                let key = decode(token, &filter_text, now)?;
                let invalid = || bad_field("page_token", "is not valid");
                let (at, id, from) = cursor_of(&key).ok_or_else(invalid)?;
                let time = |us| Timestamp::from_microsecond(us).map_err(|_| invalid());
                Ok::<_, ApiError>((time(at)?, id, time(from)?))
            })
            .transpose()?;
        let range = Range::new(
            instant("from", &query.from)?,
            instant("to", &query.to)?,
            now,
            after.map(|(_, _, from)| from),
        )?;
        let only = self.reach(&caller, "read", ws).await?;
        let triggers = self.cron_triggers(&caller, ws, only, job.as_ref()).await?;
        let mut fires = merged(
            &triggers,
            range,
            after.map(|(at, id, _)| (at, id)),
            room.saturating_add(1),
        );
        let more = fires.len() > room;
        fires.truncate(room);
        let next_page_token = fires.last().filter(|_| more).map(|(i, fire)| {
            encode(
                vec![
                    json!(fire.at.as_microsecond()),
                    json!(triggers[*i].id.to_string()),
                    json!(range.from_used.as_microsecond()),
                ],
                &filter_text,
                now,
            )
        });
        let items = fires
            .iter()
            .map(|(i, fire)| {
                let trigger = &triggers[*i];
                Ok(JobFire {
                    job_id: trigger.job.to_string(),
                    job_name: trigger.job_name.clone(),
                    trigger_id: TriggerId::from_uuid(trigger.id).to_string(),
                    time: FireTime::new(&trigger.schedule, fire)?,
                    time_zone: trigger.time_zone.clone(),
                    paused: trigger.paused,
                    overlap_policy: trigger.overlap,
                })
            })
            .collect::<Result<_, ApiError>>()?;
        Ok(FiresPage {
            items,
            from_used: time_text(range.from_used.as_microsecond())?,
            next_page_token,
        })
    }

    /// The cron triggers of the workspace's jobs: those `only`'s id owns or its list names, and those of
    /// `job`, when given. One whose stored
    /// spec this release cannot read is left out, as the Trigger loop cannot fire it either.
    async fn cron_triggers(
        &self,
        caller: &Caller,
        ws: Uuid,
        only: Option<(Uuid, Vec<Uuid>)>,
        job: Option<&JobFilter>,
    ) -> Result<Vec<Trigger>, ApiError> {
        let (me, granted) = only.unzip();
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let rows = sqlx::query(
            "SELECT t.id, t.spec, j.id AS job_id, j.name, j.paused FROM job_triggers t \
             JOIN jobs j ON j.org_id = t.org_id AND j.workspace_id = t.workspace_id AND j.id = t.job_id \
             WHERE t.org_id = $3 AND t.workspace_id = $4 AND t.kind = 'cron' \
               AND ($1::uuid IS NULL OR j.owner_principal = $1 OR j.id = ANY($7)) \
               AND ($2 OR j.id = $5 OR j.name_key = $6)",
        )
        .bind(me)
        .bind(job.is_none())
        .bind(caller.org_id)
        .bind(ws)
        .bind(job.and_then(|job| job.id))
        .bind(job.and_then(|job| job.name_key.as_deref()))
        .bind(granted)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let mut triggers = Vec::with_capacity(rows.len());
        for row in rows {
            let spec: Value = row.try_get("spec").map_err(sql_error)?;
            let Ok(TriggerDefinition::Cron {
                expression,
                time_zone,
                overlap,
            }) = serde_json::from_value(spec)
            else {
                continue;
            };
            let Ok(schedule) = Schedule::parse(&expression, &time_zone) else {
                continue;
            };
            triggers.push(Trigger {
                id: row.try_get("id").map_err(sql_error)?,
                job: JobId::from_uuid(row.try_get("job_id").map_err(sql_error)?),
                job_name: row.try_get("name").map_err(sql_error)?,
                paused: row.try_get("paused").map_err(sql_error)?,
                time_zone,
                overlap,
                schedule,
            });
        }
        Ok(triggers)
    }
}

/// Mounts the fire routes.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_fires<S>(router: ApiRouter<S>, jobs: &Jobs) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let list = jobs.clone();
    router
        .mount(
            &LIST_FIRES,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<FiresQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                list.fires(caller, ws, &query, raw.as_deref(), Timestamp::now())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &PREVIEW_FIRES,
            |caller: Option<Extension<Caller>>,
             Path(ws): Path<String>,
             ApiQuery(query): ApiQuery<PreviewQuery>| async move {
                signed_in(caller).map_err(HttpError)?;
                workspace_of(&ws).map_err(HttpError)?;
                preview(&query, Timestamp::now())
                    .map(|fires| ApiJson(fires).into_response())
                    .map_err(HttpError)
            },
        )
}

#[cfg(test)]
mod tests {
    use krishiv_platform_types::SupportId;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn asked(expression: &str, time_zone: &str, count: Option<u32>) -> PreviewQuery {
        PreviewQuery {
            expression: expression.to_owned(),
            time_zone: time_zone.to_owned(),
            count,
        }
    }

    fn refused(query: &PreviewQuery) -> Result<Value, Box<dyn std::error::Error>> {
        match preview(query, Timestamp::UNIX_EPOCH) {
            Ok(fires) => Err(format!("{fires:?}").into()),
            Err(error) => {
                let body = error.into_envelope(SupportId::from_bytes([1; 16])?).error;
                Ok(serde_json::to_value(body)?)
            }
        }
    }

    #[test]
    fn a_range_is_in_whole_microseconds_so_a_later_page_accepts_it() {
        let time = |t: &str| t.parse::<Timestamp>().ok();
        let range = |first_from| {
            Range::new(
                time("2027-01-01T00:00:00.000000500Z")?,
                time("2027-02-01T00:00:00.000000500Z")?,
                time("2026-12-01T00:00:00Z")?,
                first_from,
            )
            .ok()
        };
        let first = range(None);
        let token =
            first.and_then(|r| Timestamp::from_microsecond(r.from_used.as_microsecond()).ok());
        assert!(token.is_some());
        assert_eq!(range(token), first);
    }

    #[test]
    fn a_preview_follows_daylight_saving() -> TestResult {
        let berlin = asked("30 2 * * *", "Europe/Berlin", Some(2));
        let spring = preview(&berlin, "2027-03-27T12:00:00Z".parse()?)?;
        assert_eq!(
            serde_json::to_value(spring)?["items"],
            json!([
                {"fire_time": "2027-03-28T01:00:00Z", "local_time": "2027-03-28T03:00:00+02:00", "dst": "gap_moved",
                 "asked_local_time": "2027-03-28T02:30:00"},
                {"fire_time": "2027-03-29T00:30:00Z", "local_time": "2027-03-29T02:30:00+02:00", "dst": "none"}
            ])
        );
        let autumn = preview(&berlin, "2026-10-24T12:00:00Z".parse()?)?;
        assert_eq!(autumn.items[0].dst, Dst::OverlapFirst);
        assert_eq!(autumn.items[0].local_time, "2026-10-25T02:30:00+02:00");
        assert_eq!(autumn.items[1].local_time, "2026-10-26T02:30:00+01:00");
        let five = preview(&asked("0 * * * *", "UTC", None), Timestamp::UNIX_EPOCH)?;
        assert_eq!(five.items.len(), 5);
        Ok(())
    }

    #[test]
    fn a_preview_names_each_bad_field_in_the_evaluators_words() -> TestResult {
        for (expression, zone, want) in [
            ("0 25 * * *", "UTC", json!(["expression"])),
            ("0 2 * * *", "Mars/Olympus", json!(["time_zone"])),
            ("0 2 30 2 *", "UTC", json!(["expression"])),
            ("nope", "Mars/Olympus", json!(["expression", "time_zone"])),
        ] {
            let body = refused(&asked(expression, zone, None))?;
            let fields: Vec<&Value> = body["details"]
                .as_array()
                .ok_or("no details")?
                .iter()
                .map(|d| &d["field"])
                .collect();
            assert_eq!(json!(fields), want, "{body}");
        }
        let never = refused(&asked("0 2 30 2 *", "UTC", None))?;
        assert_eq!(
            never["details"][0]["problem"],
            CronError::NeverFires.to_string()
        );
        for count in [0, 11] {
            let body = refused(&asked("0 2 * * *", "UTC", Some(count)))?;
            assert_eq!(body["details"][0]["field"], "count");
        }
        Ok(())
    }

    #[test]
    fn the_range_is_clamped_to_now_and_bounded_from_there() -> TestResult {
        let now: Timestamp = "2026-12-12T10:00:00Z".parse()?;
        let day = SignedDuration::from_hours(24);
        // A week view from before today: from now, and 31 days count from there.
        let past = Range::new(now - day * 20, now + day * 31, now, None)?;
        assert_eq!(past.from_used, now);
        assert_eq!(
            Range::new(now + day, now + day * 2, now, None)?.from_used,
            now + day
        );
        // A later page, asked two minutes on, keeps the first page's start.
        let later = now + SignedDuration::from_mins(2);
        assert_eq!(
            Range::new(now - day, now + day * 31, later, Some(now))?.from_used,
            now
        );
        for (from, to) in [
            (now, now + day * 31 + SignedDuration::from_secs(1)),
            (now - day * 2, now - day),
            (now + day, now + day),
        ] {
            let error = Range::new(from, to, now, None)
                .err()
                .ok_or("a bad range passed")?;
            assert_eq!(error.class(), Some(KRISHIV_JOB_FIRES_RANGE_INVALID));
            assert_eq!(error.status(), 400);
        }
        Ok(())
    }

    #[test]
    fn pages_join_without_a_gap_or_a_repeat_at_one_instant() -> TestResult {
        let trigger = |n: u128, expression: &str| -> Result<Trigger, CronError> {
            Ok(Trigger {
                id: Uuid::from_u128(n),
                job: JobId::from_uuid(Uuid::nil()),
                job_name: String::new(),
                paused: false,
                time_zone: "UTC".to_owned(),
                overlap: OverlapPolicy::Skip,
                schedule: Schedule::parse(expression, "UTC")?,
            })
        };
        // Out of id order, and all due at each full hour.
        let triggers = [
            trigger(3, "0 * * * *")?,
            trigger(1, "*/30 * * * *")?,
            trigger(2, "0 * * * *")?,
        ];
        let range = Range {
            from_used: "2026-12-12T10:00:00Z".parse()?,
            to: "2026-12-12T12:00:00Z".parse()?,
        };
        let all = merged(&triggers, range, None, 100);
        let key = |(i, f): &(usize, Fire)| (f.at, triggers[*i].id);
        let keys: Vec<_> = all.iter().map(key).collect();
        // The start is in the range and the end is not: 3 + 1 + 3 + 1.
        assert_eq!(keys.len(), 8);
        assert_eq!(keys[0].0, range.from_used);
        assert!(keys.is_sorted());
        for size in 1..8 {
            let (mut paged, mut after) = (Vec::new(), None);
            loop {
                let page = merged(&triggers, range, after, size);
                after = page.last().map(key);
                if page.is_empty() {
                    break;
                }
                paged.extend(page.iter().map(key));
            }
            assert_eq!(paged, keys, "pages of {size}");
        }
        Ok(())
    }
}
