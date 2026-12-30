// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Advice on the size of a workspace's computes, from the last [`WINDOW_DAYS`] full UTC days of their queries. It is
//! made when it is read: nothing is stored, sent or resized.
//!
//! **One step** ([`step`]): to the next available size of the operator's list, up or down.
//! - **Larger**, when on at least [`SHORT_DAYS`] days a query spilled or was aborted out of memory.
//! - **Smaller**, when no query spilled, was aborted out of memory or waited for a slot, and the queries that ran
//!   together on a member would fit [`FULL_PERCENT`] of the smaller size, in memory at every moment and in CPU time in
//!   every minute ([`Load`]).
//!
//! The thresholds are first choices, not measured ones, so the answer has the figures behind each advice.
//!
//! **Which queries count** is Auto's rule (`krishiv_platform_computes::auto_concurrency`): figures count when the
//! engine ended the query and it is no replay of a stored result. An out-of-memory abort always counts.
//!
//! **No advice is not "the size is right"** ([`Facts::usable`]): a compute is left out when its figures are few, partly
//! missing, its own word, of another size, or not of all the work that it ran.

use std::collections::{BTreeMap, HashMap};

use axum::Extension;
use axum::extract::Path;
use axum::response::{IntoResponse, Response};
use futures_util::TryStreamExt;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError, RouteEntry,
    store_cause,
};
use krishiv_platform_store::records::query_rules::{OOM_CLASS, WAITED_NS};
use krishiv_platform_store::records::settings::{Class, period};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{ApiError, ComputeId, Currency, ErrorCode, PlatformId};
use serde::Serialize;
use sqlx::Row;
use uuid::Uuid;

use crate::budgets::{Budgets, workspace_of};
use crate::record::{failed, signed_in};
use crate::watch::{HOUR, SizeStep, Sizes};

/// The full UTC days that are looked at.
const WINDOW_DAYS: i32 = 14;
/// The days on which queries ran short of memory that make a compute too small.
const SHORT_DAYS: i64 = 3;
/// How full the smaller size may get.
const FULL_PERCENT: u128 = 70;
/// The fewest queries with figures, and the fewest days with queries.
const FEWEST_QUERIES: i64 = 100;
const FEWEST_DAYS: i64 = 5;
/// The most queries without figures.
const MISSING_PERCENT: i64 = 5;
/// The most queries of one compute that are read. Above it there is no advice: a sample could miss the peak.
const MOST_QUERIES: i64 = 200_000;
/// The days a saving is given for.
const SAVING_DAYS: u128 = 30;

/// The longest that one statement of the read may take. On 200,000 queries in the window each took about one second.
const STATEMENT_TIMEOUT: &str = "10s";

const MINUTE_US: i64 = 60_000_000;

/// Which way the advised size is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SizeDirection {
    /// The next larger size.
    Larger,
    /// The next smaller size.
    Smaller,
}

/// Why a size is advised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SizeReason {
    /// Queries were aborted out of memory; others may have spilled.
    OutOfMemory,
    /// Queries spilled to disk.
    Spill,
    /// The queries would fit the smaller size.
    LowUse,
}

/// The figures behind an advice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SizeFigures {
    /// The queries with figures that ended in the window.
    pub queries: i64,
    /// The days of the window with queries.
    pub days_with_queries: i64,
    /// The days on which a query spilled or was aborted out of memory.
    pub days_short_of_memory: i64,
    /// The queries that spilled.
    pub spilled_queries: i64,
    /// The queries that were aborted out of memory.
    pub out_of_memory_aborts: i64,
    /// The most memory that queries running together on a member could have used: the sum of their peaks. Only with
    /// the advice to go smaller.
    pub peak_memory_bytes: Option<u64>,
    /// The CPU time of a member's busiest minute, in milliseconds of 60,000 for each core. Only with the advice to go
    /// smaller.
    pub busiest_minute_cpu_ms: Option<u64>,
}

/// The advice on one compute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ComputeSizeAdvice {
    /// The compute.
    pub compute_id: String,
    /// Its name.
    pub compute_name: String,
    /// Its size.
    pub size: String,
    /// The size to change to.
    pub advised_size: String,
    /// Whether that is larger or smaller.
    pub direction: SizeDirection,
    /// Why.
    pub reason: SizeReason,
    /// The figures behind it.
    pub figures: SizeFigures,
    /// The number of queries at a time that Auto last lowered the compute to in the window, for want of memory; null
    /// when it did not. A larger size can run more at a time again.
    pub concurrency_lowered_to: Option<i64>,
    /// How long the compute ran in the window, in seconds.
    pub running_seconds: u64,
    /// The most that the smaller size saves in 30 days like the window, in the smallest unit of the currency. A smaller
    /// compute can run longer for the same work. Null without a rate for both sizes, and for a larger size.
    pub saving: Option<u64>,
    /// What the larger size costs more in 30 days with the same running time, in the smallest unit of the currency.
    /// Null without a rate for both sizes, and for a smaller size.
    pub extra_cost: Option<u64>,
}

/// The computes of a workspace that have advice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SizeAdvice {
    /// The first day looked at, in UTC.
    pub from: String,
    /// The last day looked at, in UTC.
    pub to: String,
    /// One item for each compute with advice, by name. A compute that is not here has no advice, which does not say
    /// that its size is right.
    pub items: Vec<ComputeSizeAdvice>,
    /// What the amounts are in, as three capital letters; null when the operator set no currency.
    #[schema(value_type = Option<String>)]
    pub currency: Option<Currency>,
}

/// `GET /api/v1/w/{ws}/usage/size-advice`.
pub static SIZE_ADVICE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/usage/size-advice",
    Credential::Needs {
        verb: "manage",
        resource_kind: "workspace",
    },
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_size_advice",
    summary: "Which computes of a workspace look too small or too large for their queries.",
    request: None,
    answers: &[Answer::json(200, "The advice.", schema::<SizeAdvice>)],
});

/// The module's entries.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&SIZE_ADVICE]
}

/// Mounts [`entries`] on `router`, answered from the store, clock and sizes of `budgets`.
///
/// # Errors
/// [`MountError`] when an entry is not in the router's table or is mounted already.
pub fn mount<S>(router: ApiRouter<S>, budgets: &Budgets) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let budgets = budgets.clone();
    router.mount(
        &SIZE_ADVICE,
        move |who: Option<Extension<Caller>>, Path(ws): Path<String>| async move {
            size_advice(&budgets, who, &ws).await
        },
    )
}

async fn size_advice(
    budgets: &Budgets,
    who: Option<Extension<Caller>>,
    ws: &str,
) -> Result<Response, HttpError> {
    let caller = signed_in(who)?;
    let workspace = workspace_of(ws)?;
    let window = Window::before(budgets.now()).map_err(failed)?;
    let mut tx = budgets
        .store()
        .workspace(caller.org_id, workspace)
        .await
        .map_err(failed)?;
    sqlx::query("SELECT set_config('statement_timeout', $1, true)")
        .bind(STATEMENT_TIMEOUT)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
    let items = advised(&mut tx, &window, budgets.sizes())
        .await
        .map_err(unread)?;
    tx.rollback().await.map_err(failed)?;
    Ok(ApiJson(SizeAdvice {
        from: window.first.to_string(),
        to: window.last.to_string(),
        items,
        currency: budgets.currency,
    })
    .into_response())
}

/// The answer to a read that failed: `503` when the database stopped it at [`STATEMENT_TIMEOUT`].
fn unread(error: StoreError) -> HttpError {
    let late = matches!(&error, StoreError::Database(sqlx::Error::Database(d))
        if d.code().as_deref() == Some("57014"));
    if !late {
        return failed(error);
    }
    HttpError(
        ApiError::new(
            ErrorCode::Unavailable,
            "Reading the queries of the last 14 days took too long.",
        )
        .with_hint("Try again when the database is less busy.")
        .with_cause(store_cause(&error)),
    )
}

/// The days that are looked at, `from_us` to before `to_us` in microseconds since the epoch.
#[derive(Debug, Clone, Copy)]
struct Window {
    first: Date,
    last: Date,
    from_us: i64,
    to_us: i64,
}

impl Window {
    /// The last [`WINDOW_DAYS`] full days before `now`.
    fn before(now: Timestamp) -> Result<Self, StoreError> {
        let refused = |e: jiff::Error| StoreError::Refused(format!("size advice at {now}: {e}"));
        let midnight = |day: Date| {
            day.to_zoned(TimeZone::UTC)
                .map(|z| z.timestamp().as_microsecond())
                .map_err(refused)
        };
        let today = now.to_zoned(TimeZone::UTC).date();
        let first = today.checked_sub(WINDOW_DAYS.days()).map_err(refused)?;
        Ok(Self {
            first,
            last: today.yesterday().map_err(refused)?,
            from_us: midnight(first)?,
            to_us: midnight(today)?,
        })
    }
}

/// What the window says about one compute.
#[derive(Debug, Clone, Default)]
struct Facts {
    /// Every row, replays of a stored result too.
    rows: i64,
    /// The queries that used the compute, or may have.
    queries: i64,
    /// Those with all figures.
    measured: i64,
    days: i64,
    short_days: i64,
    spilled: i64,
    aborted: i64,
    /// The queries that waited for a slot.
    waited: i64,
    /// A row is the compute's own word.
    self_reported: bool,
    /// A row names no member, and the others name more than one.
    unplaced: bool,
}

impl Facts {
    /// Whether the figures are enough, and whole enough, to say anything.
    fn usable(&self) -> bool {
        !self.self_reported
            && !self.unplaced
            && self.rows <= MOST_QUERIES
            && self.measured >= FEWEST_QUERIES
            && self.days >= FEWEST_DAYS
            && (self.queries - self.measured) * 100 <= self.queries * MISSING_PERCENT
    }

    fn too_small(&self) -> bool {
        self.short_days >= SHORT_DAYS
    }

    /// Whether the compute can be too large, as far as the counts say.
    fn may_be_too_large(&self) -> bool {
        self.short_days == 0 && self.waited == 0
    }
}

/// The next available size of the list from `size`, when it is larger (or smaller) in fact: the list is the operator's,
/// and nothing holds it to an order.
fn step<'a>(steps: &'a [SizeStep], size: &str, direction: SizeDirection) -> Option<&'a SizeStep> {
    let at = steps.iter().position(|s| s.name == size)?;
    let (before, rest) = steps.split_at(at);
    let (now, after) = rest.split_first()?;
    match direction {
        SizeDirection::Larger => after
            .iter()
            .find(|s| s.available)
            .filter(|s| s.memory_bytes > now.memory_bytes && s.cores >= now.cores),
        SizeDirection::Smaller => before
            .iter()
            .rev()
            .find(|s| s.available)
            .filter(|s| s.memory_bytes <= now.memory_bytes && s.cores <= now.cores)
            .filter(|s| (s.memory_bytes, s.cores) != (now.memory_bytes, now.cores)),
    }
}

/// One query's run on a member.
#[derive(Debug, Clone, Copy)]
struct Run {
    started_us: i64,
    ended_us: i64,
    peak_bytes: u64,
    cpu_ns: u64,
}

/// The most that the queries of a member asked of it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Load {
    /// The largest sum of the peaks of queries that ran at the same moment.
    peak_bytes: u128,
    /// The most CPU time in a minute, each query's spread evenly over its run.
    minute_cpu_ns: u128,
}

impl Load {
    /// The load of one member's `runs`, as far as they are in the window.
    fn of(runs: &[Run], window: &Window) -> Self {
        let minutes = usize::try_from((window.to_us - window.from_us) / MINUTE_US).unwrap_or(0);
        // A run of many minutes adds its rate at its first full minute and takes it off after its last one, so the
        // work is one step for each query and one for each minute.
        let mut rate = vec![0_i128; minutes + 1];
        let mut part = vec![0_u128; minutes];
        let mut events = Vec::with_capacity(runs.len() * 2);
        for run in runs {
            // The clock has microseconds: a run that started and ended in the same one still had its peak.
            let end = run.ended_us.max(run.started_us.saturating_add(1));
            let length = u128::from(end.abs_diff(run.started_us));
            let (from, to) = (run.started_us.max(window.from_us), end.min(window.to_us));
            if from >= to {
                continue;
            }
            // At one moment the ends come first: such queries did not run together.
            events.push((to, false, run.peak_bytes));
            events.push((from, true, run.peak_bytes));
            let share =
                |us: i64| (u128::from(run.cpu_ns) * u128::from(us.unsigned_abs())).div_ceil(length);
            let minute = |us: i64| usize::try_from((us - window.from_us) / MINUTE_US).unwrap_or(0);
            let edge = |m: usize| window.from_us + i64::try_from(m).unwrap_or(0) * MINUTE_US;
            let (first, last) = (minute(from), minute(to - 1));
            if first == last {
                part[first] += share(to - from);
                continue;
            }
            part[first] += share(edge(first + 1) - from);
            part[last] += share(to - edge(last));
            let full = i128::try_from(share(MINUTE_US)).unwrap_or(i128::MAX);
            rate[first + 1] += full;
            rate[last] -= full;
        }
        events.sort_unstable();
        let (mut now, mut peak_bytes) = (0_u128, 0);
        for (_, starts, bytes) in events {
            if starts {
                now += u128::from(bytes);
                peak_bytes = peak_bytes.max(now);
            } else {
                now -= u128::from(bytes);
            }
        }
        let (mut running, mut minute_cpu_ns) = (0_i128, 0);
        for (part, rate) in part.into_iter().zip(rate) {
            running += rate;
            minute_cpu_ns = minute_cpu_ns.max(part + running.unsigned_abs());
        }
        Self {
            peak_bytes,
            minute_cpu_ns,
        }
    }

    /// The larger of each.
    fn or(self, other: Self) -> Self {
        Self {
            peak_bytes: self.peak_bytes.max(other.peak_bytes),
            minute_cpu_ns: self.minute_cpu_ns.max(other.minute_cpu_ns),
        }
    }

    /// Whether it leaves `size` as empty as the advice wants it.
    fn fits(&self, size: &SizeStep) -> bool {
        let minute_ns = u128::from(size.cores) * 60_000_000_000;
        self.peak_bytes * 100 <= u128::from(size.memory_bytes) * FULL_PERCENT
            && self.minute_cpu_ns * 100 <= minute_ns * FULL_PERCENT
    }
}

/// The difference between the hourly rates `more` and `less` over 30 days like the window, in which the compute ran for
/// `running_us`; `None` when `more` is not the higher one.
fn over_30_days(more: u64, less: u64, running_us: u64) -> Option<u64> {
    let difference = more.checked_sub(less).filter(|d| *d > 0)?;
    let window = u128::from(WINDOW_DAYS.unsigned_abs()) * u128::from(HOUR);
    let amount =
        (u128::from(difference) * u128::from(running_us)).saturating_mul(SAVING_DAYS) / window;
    Some(u64::try_from(amount).unwrap_or(u64::MAX))
}

/// A compute that can have advice.
#[derive(Debug, Clone)]
struct Compute {
    id: Uuid,
    name: String,
    size: String,
    running_us: u64,
    lowered_to: Option<i64>,
}

impl Compute {
    fn advice(
        self,
        facts: &Facts,
        to: &SizeStep,
        load: Option<Load>,
        rates: &BTreeMap<String, u64>,
    ) -> ComputeSizeAdvice {
        let rates = rates.get(&self.size).zip(rates.get(&to.name));
        let (direction, reason, saving, extra_cost) = if load.is_some() {
            let saving = rates.and_then(|(now, new)| over_30_days(*now, *new, self.running_us));
            (SizeDirection::Smaller, SizeReason::LowUse, saving, None)
        } else {
            let reason = if facts.aborted > 0 {
                SizeReason::OutOfMemory
            } else {
                SizeReason::Spill
            };
            let extra = rates.and_then(|(now, new)| over_30_days(*new, *now, self.running_us));
            (SizeDirection::Larger, reason, None, extra)
        };
        let whole = |n: u128| u64::try_from(n).unwrap_or(u64::MAX);
        ComputeSizeAdvice {
            compute_id: ComputeId::from_uuid(self.id).to_string(),
            compute_name: self.name,
            size: self.size,
            advised_size: to.name.clone(),
            direction,
            reason,
            figures: SizeFigures {
                queries: facts.measured,
                days_with_queries: facts.days,
                days_short_of_memory: facts.short_days,
                spilled_queries: facts.spilled,
                out_of_memory_aborts: facts.aborted,
                peak_memory_bytes: load.map(|l| whole(l.peak_bytes)),
                busiest_minute_cpu_ms: load.map(|l| whole(l.minute_cpu_ns.div_ceil(1_000_000))),
            },
            concurrency_lowered_to: self.lowered_to,
            running_seconds: self.running_us / 1_000_000,
            saving,
            extra_cost,
        }
    }
}

/// The advice on every compute of the transaction's workspace, by name.
async fn advised(
    tx: &mut TenantTx,
    window: &Window,
    sizes: &Sizes,
) -> Result<Vec<ComputeSizeAdvice>, StoreError> {
    // A shorter history would cut the window without a sign.
    let kept = period(tx, Class::History).await?;
    if kept.is_none_or(|p| p.days.is_some_and(|days| days < WINDOW_DAYS)) {
        return Ok(Vec::new());
    }
    let mut computes = computes(tx, window).await?;
    if computes.is_empty() {
        return Ok(Vec::new());
    }
    let facts = facts(tx, window).await?;
    let mut large = Vec::new();
    let mut items = Vec::new();
    computes.retain(|c| facts.get(&c.id).is_some_and(Facts::usable));
    for compute in computes {
        let Some(facts) = facts.get(&compute.id) else {
            continue;
        };
        if facts.too_small() {
            if let Some(to) = step(&sizes.steps, &compute.size, SizeDirection::Larger) {
                items.push(compute.advice(facts, to, None, &sizes.rates));
            }
        } else if facts.may_be_too_large()
            && let Some(to) = step(&sizes.steps, &compute.size, SizeDirection::Smaller)
        {
            large.push((compute, facts, to));
        }
    }
    if !large.is_empty() {
        let ids: Vec<Uuid> = large.iter().map(|(c, ..)| c.id).collect();
        let loads = loads(tx, window, &ids).await?;
        for (compute, facts, to) in large {
            if let Some(load) = loads.get(&compute.id).filter(|l| l.fits(to)) {
                items.push(compute.advice(facts, to, Some(*load), &sizes.rates));
            }
        }
    }
    items.sort_by(|a, b| (&a.compute_name, &a.compute_id).cmp(&(&b.compute_name, &b.compute_id)));
    Ok(items)
}

/// The computes whose work in the window is all in `query_history` and at the size they have now. A registered compute
/// has no size of ours, a job's compute lives for one run, and a pipeline's run writes no query.
async fn computes(tx: &mut TenantTx, window: &Window) -> Result<Vec<Compute>, StoreError> {
    let rows = sqlx::query(
        "SELECT c.id, c.name, c.size, u.running_us, a.to_value AS lowered_to \
         FROM computes c \
         JOIN LATERAL (SELECT least(sum(quantity_us), 9223372036854775807)::bigint AS running_us, \
                              bool_and(compute_size = c.size) AS one_size \
               FROM usage_day_sums WHERE org_id = c.org_id AND workspace_id = c.workspace_id \
                 AND dimension = 'compute' AND value = c.id::text AND quantity_us > 0 \
                 AND day BETWEEN $1::text::date AND $2::text::date) u ON u.one_size \
         LEFT JOIN LATERAL (SELECT from_value, to_value, reason FROM compute_auto_decisions \
               WHERE org_id = c.org_id AND workspace_id = c.workspace_id AND compute_id = c.id \
                 AND knob = 'concurrency' AND decided_at >= timestamptz 'epoch' + $3 * interval '1 microsecond' \
                 AND decided_at < timestamptz 'epoch' + $4 * interval '1 microsecond' \
               ORDER BY decided_at DESC, id DESC LIMIT 1) a \
             ON a.to_value < a.from_value AND a.reason IN ('spill', 'oom') AND c.mode = 'auto' \
         WHERE c.org_id = current_setting('krishiv.org_id')::uuid \
           AND c.workspace_id = current_setting('krishiv.workspace_id')::uuid \
           AND c.deleted_at IS NULL AND c.job_run_id IS NULL AND c.workload IS NULL \
           AND c.backend NOT IN ('registered', 'serverless') \
           AND NOT EXISTS (SELECT 1 FROM updates p \
               WHERE p.org_id = c.org_id AND p.workspace_id = c.workspace_id AND p.compute_id = c.id \
                 AND p.started_at < timestamptz 'epoch' + $4 * interval '1 microsecond' \
                 AND coalesce(p.settled_at, p.ended_at, 'infinity') \
                     >= timestamptz 'epoch' + $3 * interval '1 microsecond')",
    )
    .bind(window.first.to_string())
    .bind(window.last.to_string())
    .bind(window.from_us)
    .bind(window.to_us)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(Compute {
                id: row.try_get("id")?,
                name: row.try_get("name")?,
                size: row.try_get("size")?,
                running_us: row.try_get::<i64, _>("running_us")?.unsigned_abs(),
                lowered_to: row.try_get("lowered_to")?,
            })
        })
        .collect()
}

/// A row that has figures at all: Auto's rule.
const USAGE: &str = "(ended_by IS NOT DISTINCT FROM 'engine' AND NOT result_cache_hit AND wall_ns IS DISTINCT FROM 0)";
/// A row that has every figure that the advice needs.
const MEASURED: &str = "(started_at IS NOT NULL AND peak_memory_bytes IS NOT NULL AND cpu_ns IS NOT NULL \
     AND spill_bytes IS NOT NULL)";

/// The counts of every compute with a query that ended in the window.
async fn facts(tx: &mut TenantTx, window: &Window) -> Result<HashMap<Uuid, Facts>, StoreError> {
    // A query that the engine ended before it started used no slot: a statement that was refused, or cancelled in the
    // queue. One that the platform ended may have run.
    // Only the two constants above are put into the text; every value is bound.
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "WITH q AS ( \
             SELECT compute_id, member_id, (ended_at AT TIME ZONE 'UTC')::date AS day, reported_by, \
                    error_class IS NOT DISTINCT FROM $3 AS aborted, \
                    {USAGE} AND {MEASURED} AS measured, \
                    {USAGE} AND coalesce(spill_bytes, 0) > 0 AS spilled, \
                    ended_by IS DISTINCT FROM 'engine' OR ({USAGE} AND started_at IS NOT NULL) AS ran, \
                    coalesce(queued_ns >= $4, coalesce(started_at, ended_at) - submitted_at \
                        >= $4 / 1000 * interval '1 microsecond', false) AS waited \
             FROM query_history \
             WHERE org_id = current_setting('krishiv.org_id')::uuid \
               AND workspace_id = current_setting('krishiv.workspace_id')::uuid \
               AND ended_at >= timestamptz 'epoch' + $1 * interval '1 microsecond' \
               AND ended_at < timestamptz 'epoch' + $2 * interval '1 microsecond'), \
         d AS ( \
             SELECT compute_id, day, count(*) AS n, \
                    count(*) FILTER (WHERE ran OR aborted) AS queries, \
                    count(*) FILTER (WHERE measured) AS measured, \
                    count(*) FILTER (WHERE spilled) AS spilled, \
                    count(*) FILTER (WHERE aborted) AS aborted, \
                    count(*) FILTER (WHERE waited) AS waited, \
                    bool_or(reported_by <> 'platform') AS self_reported, \
                    bool_or(member_id IS NULL) AS unplaced, \
                    min(member_id) AS one_member, max(member_id) AS other_member \
             FROM q GROUP BY compute_id, day) \
         SELECT compute_id, sum(n)::bigint AS n, sum(queries)::bigint AS queries, \
                sum(measured)::bigint AS measured, sum(spilled)::bigint AS spilled, \
                sum(aborted)::bigint AS aborted, sum(waited)::bigint AS waited, \
                count(*) FILTER (WHERE queries > 0) AS days, \
                count(*) FILTER (WHERE spilled + aborted > 0) AS short_days, \
                bool_or(self_reported) AS self_reported, \
                bool_or(unplaced) AND min(one_member) IS DISTINCT FROM max(other_member) AS unplaced \
         FROM d GROUP BY compute_id",
    )))
    .bind(window.from_us)
    .bind(window.to_us)
    .bind(OOM_CLASS)
    .bind(WAITED_NS)
    .fetch_all(&mut **tx)
    .await?;
    let mut found = HashMap::new();
    for row in rows {
        // A row whose compute id is no UUID belongs to no compute here.
        let Ok(id) = row.try_get::<&str, _>("compute_id")?.parse() else {
            continue;
        };
        let facts = Facts {
            rows: row.try_get("n")?,
            queries: row.try_get("queries")?,
            measured: row.try_get("measured")?,
            days: row.try_get("days")?,
            short_days: row.try_get("short_days")?,
            spilled: row.try_get("spilled")?,
            aborted: row.try_get("aborted")?,
            waited: row.try_get("waited")?,
            self_reported: row.try_get("self_reported")?,
            unplaced: row.try_get("unplaced")?,
        };
        found.insert(id, facts);
    }
    Ok(found)
}

/// The largest load on a member of each of `computes`. A compute is left out when a query of the window still runs, or
/// ended after the window without figures, short of memory or after a wait for a slot.
async fn loads(
    tx: &mut TenantTx,
    window: &Window,
    computes: &[Uuid],
) -> Result<HashMap<Uuid, Load>, StoreError> {
    let ids: Vec<String> = computes.iter().map(Uuid::to_string).collect();
    let running: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT compute_id FROM query_live \
         WHERE org_id = current_setting('krishiv.org_id')::uuid \
           AND workspace_id = current_setting('krishiv.workspace_id')::uuid AND compute_id = ANY($1) \
           AND state = 'running' AND started_at < timestamptz 'epoch' + $2 * interval '1 microsecond'",
    )
    .bind(&ids)
    .bind(window.to_us)
    .fetch_all(&mut **tx)
    .await?;
    let ids: Vec<String> = ids.into_iter().filter(|id| !running.contains(id)).collect();
    // By compute, so that the runs of one compute at a time are held here. As above, only constants are in the text.
    let sql = format!(
        "SELECT compute_id, member_id, (extract(epoch FROM started_at) * 1000000)::bigint AS started_us, \
                (extract(epoch FROM ended_at) * 1000000)::bigint AS ended_us, cpu_ns, peak_memory_bytes, \
                {USAGE} AND {MEASURED} AS measured, \
                ended_at >= timestamptz 'epoch' + $2 * interval '1 microsecond' \
                    AND (reported_by <> 'platform' OR error_class IS NOT DISTINCT FROM $4 \
                         OR coalesce(spill_bytes, 0) > 0 OR NOT ({USAGE} AND {MEASURED}) \
                         OR coalesce(queued_ns >= $5, started_at - submitted_at \
                             >= $5 / 1000 * interval '1 microsecond', false)) AS unfit \
         FROM query_history \
         WHERE org_id = current_setting('krishiv.org_id')::uuid \
           AND workspace_id = current_setting('krishiv.workspace_id')::uuid AND compute_id = ANY($3) \
           AND ended_at >= timestamptz 'epoch' + $1 * interval '1 microsecond' \
           AND started_at < timestamptz 'epoch' + $2 * interval '1 microsecond' \
           AND NOT result_cache_hit AND wall_ns IS DISTINCT FROM 0 \
         ORDER BY compute_id",
    );
    let mut rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(window.from_us)
        .bind(window.to_us)
        .bind(&ids)
        .bind(OOM_CLASS)
        .bind(WAITED_NS)
        .fetch(&mut **tx);
    let mut loads = HashMap::new();
    let mut held = Held::default();
    while let Some(row) = rows.try_next().await? {
        let compute: &str = row.try_get("compute_id")?;
        if held.compute != compute {
            let done = std::mem::replace(&mut held, Held::new(compute));
            loads.extend(done.load(window));
        }
        if row.try_get("unfit")? {
            held.unfit = true;
        } else if row.try_get("measured")? {
            let figure = |name| row.try_get::<i64, _>(name).map(|n| n.max(0).unsigned_abs());
            let run = Run {
                started_us: row.try_get("started_us")?,
                ended_us: row.try_get("ended_us")?,
                peak_bytes: figure("peak_memory_bytes")?,
                cpu_ns: figure("cpu_ns")?,
            };
            held.members
                .entry(row.try_get("member_id")?)
                .or_default()
                .push(run);
        }
    }
    loads.extend(held.load(window));
    Ok(loads)
}

/// The runs of the compute that is being read.
#[derive(Debug, Default)]
struct Held {
    compute: String,
    unfit: bool,
    members: HashMap<Option<String>, Vec<Run>>,
}

impl Held {
    fn new(compute: &str) -> Self {
        Self {
            compute: compute.to_owned(),
            ..Self::default()
        }
    }

    fn load(mut self, window: &Window) -> Option<(Uuid, Load)> {
        let id = self.compute.parse().ok().filter(|_| !self.unfit)?;
        // Runs without a member are added to those of every member, so the load can only come out too high.
        if let Some(unplaced) = self.members.remove(&None) {
            if self.members.is_empty() {
                self.members.insert(None, unplaced);
            } else {
                for runs in self.members.values_mut() {
                    runs.extend_from_slice(&unplaced);
                }
            }
        }
        let load = self
            .members
            .values()
            .map(|runs| Load::of(runs, window))
            .fold(Load::default(), Load::or);
        Some((id, load))
    }
}

#[cfg(test)]
mod tests;
