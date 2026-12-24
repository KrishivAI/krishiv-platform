// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The job that fills `usage_hours`: it reads what is
//! known of one member in one hour, shares the hour with [`split`](crate::split) and writes the rows.
//!
//! **Which hours.** Every hour in which a member ran (`compute_intervals`) and that is not final, back to
//! [`KEPT`] before now. The housekeeping loop finds them across organizations; each is split in a transaction of its
//! own workspace as the application role, since the cross-organization role reads no query's content. The lock on the
//! hour's `usage_hour_state` row comes first, so two workers never write one hour at once, and a worker that lost its
//! lease finds the same input and writes nothing.
//!
//! **An hour whose input did not change is not written.** `usage_hour_state.input` holds all that the last split read
//! that can change (`Facts`); whatever the split reads in addition one day must be added there. The input is read
//! before the queries: a record that comes in between is in the rows already, and the next run splits once more.
//!
//! **When an hour is final:** [`SETTLE`] after its end when the member's events were read through it, else [`GIVE_UP`]
//! after its end. The move to final is never skipped, and a final hour is never split again.
//!
//! **Fixed at the first split:** the compute's cost tags and owner team, and the organization's declared keys.
//!
//! **The sums of a day** (`usage_day_sums`) change in the transaction that changes an hour: by the difference between
//! its old and new rows, and the hour's move to final adds all its rows, corrections too, to the final figure. One
//! statement does both, in key order, so that two transactions never wait for each other. A row of correction is
//! added to the day by whoever writes it; a split leaves it out of the difference.
//!
//! **A client's tag value counts under its own name** only when it has a place in the month of the hour
//! ([`cost_tag_values`]); else the row has the key with the value [`OTHER`]. The split also admits the compute's own tags.
//! An hour with such rows keeps the number of [`admissions`](cost_tag_values::admissions) of their keys in its input,
//! so that it is split again when a value got its name since.
//!
//! **One hour that fails holds no other up:** the run goes on, and answers the first failure at its end.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::cost_tag_values::{self, OTHER, Place};
use krishiv_platform_store::cost_tags::{self, Declared, DeclaredKey, Tags};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::job::Runs;
use crate::split::{ByFlag, MemberHour, Party, Query, Running, Share, Span, covered, rate, split};
use crate::write::EVENTS_STREAM;

/// An hour in microseconds.
pub(crate) const HOUR: i64 = 3_600_000_000;
/// How long after its end an hour is final when the member's events were read.
pub const SETTLE: i64 = 2 * HOUR;
/// How long after its end an hour is final whatever is missing.
pub const GIVE_UP: i64 = 48 * HOUR;
/// How long after its end an hour's `usage_hour_state` row lives. An older hour without one is never split.
pub const KEPT: i64 = GIVE_UP + 7 * 24 * HOUR;
/// What is taken off `read_through` and added to both ends of a lost stretch: 90 s for the clocks of the member, the
/// collector and the database, and 30 s for the engine's delay in writing an event.
pub const MARGIN: i64 = 120_000_000;

/// Hours one step asks for.
pub(crate) const BATCH: i64 = 100;
/// A step stops starting new hours after this, well inside the loop's lease of 30 s.
pub(crate) const BUDGET: Duration = Duration::from_secs(10);
/// Rows of one `INSERT`.
const CHUNK: usize = 5_000;

/// One member's hour to split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    /// The organization.
    pub org: Uuid,
    /// The workspace.
    pub workspace: Uuid,
    /// The compute.
    pub compute: Uuid,
    /// The member.
    pub member: Uuid,
    /// The hour's start, in microseconds since the epoch.
    pub hour: i64,
}

/// What became of a member's hour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Its rows were written.
    Written,
    /// Its input is that of the last split; nothing was written, except that the hour may now be final. (An hour that
    /// becomes final with time that is not attributed is always written.)
    Same,
    /// It was final before.
    WasFinal,
}

/// Where a run is, between two steps.
#[derive(Debug, Default)]
struct Run {
    after: Option<Due>,
    failed: Option<StoreError>,
}

/// `records.usage_split`: every 5 minutes, all hours that are not final.
#[derive(Debug)]
pub struct UsageSplit {
    store: Store,
    cores: BTreeMap<String, i32>,
    run: Mutex<Run>,
}

impl UsageSplit {
    /// The job on `store`. `cores` is the cores (all machines together) of each size the operator lists; a size that is
    /// not in it leaves `size_cores` null.
    #[must_use]
    pub fn new(store: Store, cores: BTreeMap<String, i32>) -> Self {
        Self {
            store,
            cores,
            run: Mutex::default(),
        }
    }

    fn run_state(&self) -> std::sync::MutexGuard<'_, Run> {
        self.run.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn step(&self, tx: &mut CrossOrgTx) -> Result<Step, StoreError> {
        let after = self.run_state().after.clone();
        let hours = match due(tx, after.as_ref(), BATCH).await {
            Ok(hours) => hours,
            Err(e) => {
                *self.run_state() = Run::default();
                return Err(e);
            }
        };
        let started = Instant::now();
        for hour in hours {
            let done = self.split_hour(&hour).await;
            let mut run = self.run_state();
            if let Err(e) = done {
                run.failed.get_or_insert(e);
            }
            run.after = Some(hour);
            drop(run);
            if started.elapsed() >= BUDGET {
                break;
            }
        }
        let mut run = self.run_state();
        if run.after != after {
            return Ok(Step::More);
        }
        // No hour is left: the next run starts from the front.
        std::mem::take(&mut *run).failed.map_or(Ok(Step::Done), Err)
    }

    /// Splits one member's hour in a transaction of its workspace.
    ///
    /// # Errors
    /// The database's; then nothing of the hour was changed.
    pub async fn split_hour(&self, due: &Due) -> Result<Outcome, StoreError> {
        let mut tx = self.store.workspace(due.org, due.workspace).await?;
        let outcome = split_hour(&mut tx, due, &self.cores).await?;
        tx.commit().await?;
        Ok(outcome)
    }
}

impl Work for UsageSplit {
    fn name(&self) -> &'static str {
        "records.usage_split"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(5)
    }

    fn begin(&self) {
        *self.run_state() = Run::default();
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx))
    }
}

/// The next `limit` hours after `after` that are not final, over all organizations, in order of their key.
///
/// # Errors
/// The database's.
pub async fn due(
    tx: &mut CrossOrgTx,
    after: Option<&Due>,
    limit: i64,
) -> Result<Vec<Due>, StoreError> {
    let nil = Uuid::nil();
    let (org, workspace, compute, member, hour) = after.map_or((nil, nil, nil, nil, 0), |d| {
        (d.org, d.workspace, d.compute, d.member, d.hour)
    });
    sqlx::query(
        "SELECT set_config('krishiv.org_id', '', true), set_config('krishiv.workspace_id', '', true)",
    )
    .execute(&mut **tx)
    .await?;
    let rows = sqlx::query(
        "SELECT DISTINCT i.org_id, i.workspace_id, i.compute_id, i.member_id, \
                (extract(epoch FROM h.hour) * 1000000)::bigint AS hour \
         FROM (SELECT now() - $7 * interval '1 microsecond' AS at) oldest, compute_intervals i, \
              generate_series(date_trunc('hour', greatest(i.started_at, oldest.at), 'UTC'), \
                              coalesce(i.stopped_at, now()) - interval '1 microsecond', interval '1 hour') AS h (hour) \
         WHERE coalesce(i.stopped_at, now()) > oldest.at AND h.hour + interval '1 hour' > oldest.at \
           AND h.hour < now() \
           AND (i.org_id, i.workspace_id, i.compute_id, i.member_id, h.hour) \
               > ($1, $2, $3, $4, timestamptz 'epoch' + $5 * interval '1 microsecond') \
           AND NOT EXISTS (SELECT FROM usage_hour_state s \
                           WHERE s.org_id = i.org_id AND s.workspace_id = i.workspace_id \
                             AND s.compute_id = i.compute_id::text AND s.member_id = i.member_id::text \
                             AND s.hour_start = h.hour AND s.state = 'final') \
         ORDER BY 1, 2, 3, 4, 5 LIMIT $6",
    )
    .bind(org)
    .bind(workspace)
    .bind(compute)
    .bind(member)
    .bind(hour)
    .bind(limit)
    .bind(KEPT)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(Due {
                org: row.try_get("org_id")?,
                workspace: row.try_get("workspace_id")?,
                compute: row.try_get("compute_id")?,
                member: row.try_get("member_id")?,
                hour: row.try_get("hour")?,
            })
        })
        .collect()
}

/// The hour's `usage_hour_state` row, locked.
pub(crate) struct Kept {
    now: i64,
    pub(crate) is_final: bool,
    cost_tags: Tags,
    declared: Declared,
    pub(crate) input: Option<Value>,
    /// The hour's `not_attributed` less the corrections written against it.
    pub(crate) left: ByFlag,
    /// The column `covered`.
    pub(crate) covered: Option<Value>,
}

impl Kept {
    /// The keys that had rows of [`OTHER`] at the last split.
    fn other_keys(&self) -> BTreeSet<String> {
        let others = self
            .input
            .as_ref()
            .and_then(|i| i.get("others")?.as_object());
        others
            .into_iter()
            .flatten()
            .map(|(k, _)| k.clone())
            .collect()
    }
}

/// Locks the hour's row, and makes it on the first split with the values that stay fixed from then on.
async fn lock(tx: &mut TenantTx, due: &Due) -> Result<Kept, StoreError> {
    let declared = cost_tags::declared(tx, due.org).await?;
    let keys: Vec<String> = declared.keys.into_iter().map(|k| k.key).collect();
    sqlx::query(
        "INSERT INTO usage_hour_state (org_id, workspace_id, compute_id, member_id, hour_start, declared_keys) \
         VALUES ($1, $2, $3, $4, timestamptz 'epoch' + $5 * interval '1 microsecond', $6) ON CONFLICT DO NOTHING",
    )
    .bind(due.org)
    .bind(due.workspace)
    .bind(due.compute.to_string())
    .bind(due.member.to_string())
    .bind(due.hour)
    .bind(keys)
    .execute(&mut **tx)
    .await?;
    locked(tx, due)
        .await?
        .ok_or(StoreError::Database(sqlx::Error::RowNotFound))
}

/// Locks the hour's row, if there is one.
pub(crate) async fn locked(tx: &mut TenantTx, due: &Due) -> Result<Option<Kept>, StoreError> {
    // `now()` is the transaction's start; the lock may have been waited for, so the clock is read after it.
    let row = sqlx::query(
        "SELECT state, cost_tags, declared_keys, input, covered, not_attributed_us - corrected_us AS left_us, \
                not_attributed_free_us - corrected_free_us AS left_free_us, \
                (extract(epoch FROM clock_timestamp()) * 1000000)::bigint AS now \
         FROM usage_hour_state WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND member_id = $4 \
           AND hour_start = timestamptz 'epoch' + $5 * interval '1 microsecond' FOR UPDATE",
    )
    .bind(due.org)
    .bind(due.workspace)
    .bind(due.compute.to_string())
    .bind(due.member.to_string())
    .bind(due.hour)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let keys: Vec<String> = row.try_get("declared_keys")?;
    Ok(Some(Kept {
        now: row.try_get("now")?,
        is_final: row.try_get::<String, _>("state")? == "final",
        cost_tags: text_tags(&row.try_get("cost_tags")?),
        declared: Declared {
            keys: keys
                .into_iter()
                .map(|key| DeclaredKey {
                    key,
                    description: String::new(),
                })
                .collect(),
            version: 0,
        },
        input: row.try_get("input")?,
        left: ByFlag {
            billable: row.try_get("left_us")?,
            not_billable: row.try_get("left_free_us")?,
        },
        covered: row.try_get("covered")?,
    }))
}

/// The entries of a JSON object whose value is text.
fn text_tags(tags: &Value) -> Tags {
    let entries = tags.as_object().into_iter().flatten();
    entries
        .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
        .collect()
}

/// What an hour's split reads, less the queries themselves, which `history` and `running` stand for.
struct Facts {
    hour: Span,
    intervals: Vec<Running>,
    compute_name: String,
    size: String,
    cores: Option<i32>,
    up_from: i64,
    read_through: Option<i64>,
    gaps: Vec<Span>,
    /// The number of ended queries whose window meets the hour, and the sum of their `insert_order`: a replaced row
    /// has a new one.
    history: (i64, String),
    /// The number of queries that run, and the sum of their starts, then that of their samples' numbers (a newer
    /// sample of a worker has a higher one, a new worker adds at least 1) and the number whose samples are partial: a
    /// change of these splits an open hour again.
    running: (i64, String),
}

impl Facts {
    /// What is compared with the last split's. A late record reads `name`, `size`, `cores` and `intervals` of a final
    /// hour ([`crate::late`]). `others` is the number of admissions of each key that has rows of [`OTHER`].
    fn input(&self, others: &BTreeMap<String, i64>) -> Value {
        // An open interval ends at the present, so its hour is split again while the member runs.
        let intervals: Vec<_> = self
            .intervals
            .iter()
            .map(|i| (i.span.from, i.span.to.min(self.hour.to), i.billable))
            .collect();
        let gaps: Vec<_> = self.gaps.iter().map(|g| (g.from, g.to)).collect();
        json!({
            "intervals": intervals,
            "name": self.compute_name,
            "size": self.size,
            "cores": self.cores,
            "up": self.up_from,
            "read": self.read_through,
            "gaps": gaps,
            "history": self.history,
            "running": self.running,
            "others": others,
        })
    }

    /// The hour with its `queries`, as the split takes it.
    fn known<'a>(&'a self, queries: &'a [Query<'a>]) -> MemberHour<'a> {
        MemberHour {
            hour: self.hour,
            running: &self.intervals,
            up_from: self.up_from,
            read_through: self.read_through,
            gaps: &self.gaps,
            queries,
        }
    }
}

/// Reads the facts of `due` as of `now`. `None` when the member has no running time in the hour.
async fn facts(
    tx: &mut TenantTx,
    due: &Due,
    kept: &Kept,
    cores: &BTreeMap<String, i32>,
) -> Result<Option<Facts>, StoreError> {
    let hour = Span {
        from: due.hour,
        to: due.hour + HOUR,
    };
    let rows = sqlx::query(
        "SELECT (extract(epoch FROM started_at) * 1000000)::bigint AS started, \
                (extract(epoch FROM stopped_at) * 1000000)::bigint AS stopped, billable, size, compute_name \
         FROM compute_intervals WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND member_id = $4 \
           AND started_at < timestamptz 'epoch' + $6 * interval '1 microsecond' \
           AND (stopped_at IS NULL OR stopped_at > timestamptz 'epoch' + $5 * interval '1 microsecond') \
         ORDER BY started_at, id",
    )
    .bind(due.org)
    .bind(due.workspace)
    .bind(due.compute)
    .bind(due.member)
    .bind(hour.from)
    .bind(hour.to)
    .fetch_all(&mut **tx)
    .await?;
    let Some(newest) = rows.last() else {
        return Ok(None);
    };
    let size: String = newest.try_get("size")?;
    let compute_name = newest.try_get("compute_name")?;
    let mut intervals = Vec::with_capacity(rows.len());
    for row in &rows {
        let stopped: Option<i64> = row.try_get("stopped")?;
        intervals.push(Running {
            span: Span {
                from: row.try_get("started")?,
                to: stopped.unwrap_or(kept.now),
            },
            billable: row.try_get("billable")?,
        });
    }

    let ready: Option<i64> = sqlx::query_scalar(
        "SELECT (extract(epoch FROM ready_at) * 1000000)::bigint FROM compute_members \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(due.org)
    .bind(due.workspace)
    .bind(due.member)
    .fetch_optional(&mut **tx)
    .await?
    .flatten();
    // The member's row goes with its compute; the hour then keeps what the split before knew.
    let known = kept.input.as_ref().and_then(|i| i.get("up")?.as_i64());
    let first = intervals.first().map_or(hour.from, |i| i.span.from);
    let up_from = ready.or(known).unwrap_or(first);

    let (read_through, gaps) = what_was_read(tx, due, hour).await?;
    Ok(Some(Facts {
        hour,
        intervals,
        compute_name,
        cores: cores.get(&size).copied(),
        size,
        up_from,
        read_through,
        gaps,
        history: count(tx, due, hour, COUNT_HISTORY).await?,
        running: count(tx, due, hour, COUNT_RUNNING).await?,
    }))
}

/// How far the member's events were read, with the margin off and cut to the hour's end, and the lost stretches that
/// begin before that end, with the margin added.
async fn what_was_read(
    tx: &mut TenantTx,
    due: &Due,
    hour: Span,
) -> Result<(Option<i64>, Vec<Span>), StoreError> {
    let position: Option<(Option<i64>, bool)> = sqlx::query_as(
        "SELECT (extract(epoch FROM read_through) * 1000000)::bigint, final_at IS NOT NULL FROM ingest_positions \
         WHERE org_id = $1 AND compute_id = $2 AND member_id = $3 AND stream = $4",
    )
    .bind(due.org)
    .bind(due.compute.to_string())
    .bind(due.member.to_string())
    .bind(EVENTS_STREAM)
    .fetch_optional(&mut **tx)
    .await?;
    let read = match position {
        // After its final batch the member has nothing more to say.
        Some((_, true)) => Some(hour.to),
        Some((read, false)) => read.map(|read| (read - MARGIN).min(hour.to)),
        None => None,
    };
    let lost: Vec<(Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT (extract(epoch FROM lost_from) * 1000000)::bigint, (extract(epoch FROM lost_to) * 1000000)::bigint \
         FROM ingest_gaps WHERE org_id = $1 AND compute_id = $2 AND member_id = $3 AND stream = $4 \
         ORDER BY generation",
    )
    .bind(due.org)
    .bind(due.compute.to_string())
    .bind(due.member.to_string())
    .bind(EVENTS_STREAM)
    .fetch_all(&mut **tx)
    .await?;
    // Open ends: from the member's start, to its end.
    let gaps = lost
        .into_iter()
        .map(|(from, to)| Span {
            from: from.map_or(i64::MIN, |from| from - MARGIN),
            to: to.map_or(i64::MAX, |to| to + MARGIN),
        })
        .filter(|gap| gap.from < hour.to)
        .collect();
    Ok((read, gaps))
}

const COUNT_HISTORY: &str = "SELECT count(*), coalesce(sum(insert_order), 0)::text FROM query_history \
     WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND member_id = $4 \
       AND ended_at > timestamptz 'epoch' + $5 * interval '1 microsecond' \
       AND started_at < timestamptz 'epoch' + $6 * interval '1 microsecond' AND started_at < ended_at";
const COUNT_RUNNING: &str = "SELECT count(*), coalesce(sum(extract(epoch FROM started_at)), 0)::text \
         || '/' || coalesce(sum((SELECT sum((w.value ->> 'seq')::numeric + 1) FROM jsonb_each(progress) w)), 0)::text \
         || '/' || count(*) FILTER (WHERE progress_partial) \
     FROM query_live \
     WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND member_id = $4 AND state <> 'ended' \
       AND $5::bigint IS NOT NULL AND started_at < timestamptz 'epoch' + $6 * interval '1 microsecond'";

async fn count(
    tx: &mut TenantTx,
    due: &Due,
    hour: Span,
    sql: &'static str,
) -> Result<(i64, String), StoreError> {
    Ok(sqlx::query_as(sql)
        .bind(due.org)
        .bind(due.workspace)
        .bind(due.compute.to_string())
        .bind(due.member.to_string())
        .bind(hour.from)
        .bind(hour.to)
        .fetch_one(&mut **tx)
        .await?)
}

/// The queries of [`COUNT_HISTORY`] and [`COUNT_RUNNING`]. A running one has no tags yet: they come with its
/// end. Its CPU time so far is that of all its workers' newest samples, not known when one
/// of them has none or was not kept; its wall time is the longest of theirs. Until the end's exact usage the share is
/// an estimate: workers that ran one after another count as if side by side.
async fn queries(tx: &mut TenantTx, due: &Due, hour: Span) -> Result<Vec<PgRow>, StoreError> {
    Ok(sqlx::query(
        "SELECT session_id, query_id, (extract(epoch FROM started_at) * 1000000)::bigint AS started, \
                (extract(epoch FROM ended_at) * 1000000)::bigint AS ended, cpu_ns, wall_ns, principal_id, \
                principal_name, principal_kind, actor_id, actor_name, actor_kind, job_id, job_run_id, tags \
         FROM query_history \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND member_id = $4 \
           AND ended_at > timestamptz 'epoch' + $5 * interval '1 microsecond' \
           AND started_at < timestamptz 'epoch' + $6 * interval '1 microsecond' AND started_at < ended_at \
         UNION ALL \
         SELECT session_id, query_id, (extract(epoch FROM started_at) * 1000000)::bigint, NULL, used.cpu_ns, used.wall_ns, \
                principal_id, principal_name, principal_kind, actor_id, actor_name, actor_kind, job_id, job_run_id, \
                '{}'::jsonb \
         FROM query_live CROSS JOIN LATERAL ( \
             SELECT CASE WHEN bool_and(w.value ->> 'cpu_ns' IS NOT NULL) AND NOT progress_partial THEN \
                        least(greatest(sum((w.value ->> 'cpu_ns')::numeric), 0), 9223372036854775807)::bigint END AS cpu_ns, \
                    max((w.value ->> 'wall_ns')::bigint) AS wall_ns \
             FROM jsonb_each(progress) w \
         ) used \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND member_id = $4 AND state <> 'ended' \
           AND started_at < timestamptz 'epoch' + $6 * interval '1 microsecond'",
    )
    .bind(due.org)
    .bind(due.workspace)
    .bind(due.compute.to_string())
    .bind(due.member.to_string())
    .bind(hour.from)
    .bind(hour.to)
    .fetch_all(&mut **tx)
    .await?)
}

/// `$9` is the list of rows, each an object of the columns that differ between an hour's rows.
const INSERT: &str = "INSERT INTO usage_hours (org_id, workspace_id, compute_id, member_id, hour_start, compute_name, \
         compute_size, size_cores, owner_team_id, billable, attribution, session_id, query_id, principal_id, \
         principal_name, principal_kind, actor_id, actor_name, actor_kind, job_id, job_run_id, cost_tags, \
         quantity_us, wall_us) \
     SELECT s.org_id, s.workspace_id, s.compute_id, s.member_id, s.hour_start, $6, $7, $8, s.owner_team_id, \
         r.billable, r.attribution, r.session_id, r.query_id, r.principal_id, r.principal_name, r.principal_kind, \
         r.actor_id, r.actor_name, r.actor_kind, r.job_id, r.job_run_id, r.cost_tags, r.quantity_us, r.wall_us \
     FROM usage_hour_state s, jsonb_to_recordset($9) AS r (billable boolean, attribution text, session_id text, \
         query_id text, principal_id text, principal_name text, principal_kind text, actor_id text, \
         actor_name text, actor_kind text, job_id text, job_run_id text, cost_tags jsonb, quantity_us bigint, \
         wall_us bigint) \
     WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.compute_id = $3 AND s.member_id = $4 \
       AND s.hour_start = timestamptz 'epoch' + $5 * interval '1 microsecond'";

/// The time that costs of the rows `$which`, by what a budget can be set on: `own_us` without corrections, `all_us`
/// with them.
macro_rules! sums_of {
    ($which:literal) => {
        concat!("SELECT d.dimension, d.value, u.compute_size, coalesce(u.size_cores, 0) AS size_cores, \
                coalesce(sum(u.quantity_us) FILTER (WHERE u.corrects_hour_start IS NULL), 0)::bigint AS own_us, \
                sum(u.quantity_us)::bigint AS all_us \
         FROM usage_hours u CROSS JOIN LATERAL ( \
             SELECT 'workspace' AS dimension, '' AS value \
             UNION ALL SELECT 'compute', u.compute_id \
             UNION ALL SELECT 'team', u.owner_team_id::text WHERE u.owner_team_id IS NOT NULL \
             UNION ALL SELECT 'job', u.job_id WHERE u.job_id IS NOT NULL \
             UNION ALL SELECT 'tag:' || t.key, t.value FROM jsonb_each_text(u.cost_tags) t \
         ) d \
         WHERE u.org_id = $1 AND u.workspace_id = $2 AND ", $which, " AND u.billable GROUP BY 1, 2, 3, 4")
    };
}
/// [`sums_of`] the hour `$5` of the member `$4` of the compute `$3`.
macro_rules! hour_sums {
    () => {
        sums_of!(
            "u.compute_id = $3 AND u.member_id = $4 \
             AND u.hour_start = timestamptz 'epoch' + $5 * interval '1 microsecond'"
        )
    };
}
/// The end of a statement that adds rows to `usage_day_sums`.
macro_rules! on_day {
    () => {
        " ON CONFLICT (org_id, workspace_id, dimension, value, day, compute_size, size_cores) DO UPDATE \
          SET quantity_us = s.quantity_us + excluded.quantity_us, final_us = s.final_us + excluded.final_us"
    };
}

const HOUR_SUMS: &str = concat!(
    "SELECT coalesce(jsonb_agg(h), '[]'::jsonb) FROM (",
    hour_sums!(),
    ") h"
);
/// `$6` is what [`HOUR_SUMS`] said before the hour's rows changed, `$7` whether the hour becomes final now.
const ADD_TO_DAY: &str = concat!(
    "INSERT INTO usage_day_sums AS s (org_id, workspace_id, dimension, value, day, compute_size, size_cores, \
         quantity_us, final_us) \
     SELECT $1, $2, c.dimension, c.value, \
            ((timestamptz 'epoch' + $5 * interval '1 microsecond') AT TIME ZONE 'UTC')::date, \
            c.compute_size, c.size_cores, sum(c.own_us), sum(c.final_us) \
     FROM (SELECT h.dimension, h.value, h.compute_size, h.size_cores, h.own_us, \
                  CASE WHEN $7 THEN h.all_us ELSE 0 END AS final_us FROM (",
    hour_sums!(),
    ") h \
           UNION ALL \
           SELECT o.dimension, o.value, o.compute_size, o.size_cores, -o.own_us, 0 \
           FROM jsonb_to_recordset($6) AS o (dimension text, value text, compute_size text, size_cores integer, \
                                             own_us bigint)) c \
     GROUP BY c.dimension, c.value, c.compute_size, c.size_cores \
     HAVING sum(c.own_us) <> 0 OR sum(c.final_us) <> 0 \
     ORDER BY c.dimension, c.value, c.compute_size, c.size_cores",
    on_day!()
);
/// Adds the rows of the ids `$3`, all of one hour, to their day. The hour's move to final adds them to the final figure.
pub(crate) const ADD_CORRECTIONS: &str = concat!(
    "INSERT INTO usage_day_sums AS s (org_id, workspace_id, dimension, value, day, compute_size, size_cores, \
         quantity_us, final_us) \
     SELECT $1, $2, h.dimension, h.value, \
            ((timestamptz 'epoch' + $4 * interval '1 microsecond') AT TIME ZONE 'UTC')::date, \
            h.compute_size, h.size_cores, h.all_us, 0 FROM (",
    sums_of!("u.id = ANY ($3)"),
    ") h WHERE h.all_us <> 0 ORDER BY h.dimension, h.value, h.compute_size, h.size_cores",
    on_day!()
);

async fn hour_sums(tx: &mut TenantTx, due: &Due) -> Result<Value, StoreError> {
    Ok(sqlx::query_scalar(HOUR_SUMS)
        .bind(due.org)
        .bind(due.workspace)
        .bind(due.compute.to_string())
        .bind(due.member.to_string())
        .bind(due.hour)
        .fetch_one(&mut **tx)
        .await?)
}

/// Adds to the day what the hour's rows have more or less than `before`, and all of them when it `is_final` now.
async fn add_to_day(
    tx: &mut TenantTx,
    due: &Due,
    before: Value,
    is_final: bool,
) -> Result<(), StoreError> {
    sqlx::query(ADD_TO_DAY)
        .bind(due.org)
        .bind(due.workspace)
        .bind(due.compute.to_string())
        .bind(due.member.to_string())
        .bind(due.hour)
        .bind(before)
        .bind(is_final)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn split_hour(
    tx: &mut TenantTx,
    due: &Due,
    cores: &BTreeMap<String, i32>,
) -> Result<Outcome, StoreError> {
    let kept = lock(tx, due).await?;
    if kept.is_final {
        return Ok(Outcome::WasFinal);
    }
    let facts = facts(tx, due, &kept, cores).await?;
    let end = due.hour + HOUR;
    let read = facts.as_ref().and_then(|f| f.read_through);
    let settled = read.is_some_and(|read| read >= end) && end + SETTLE <= kept.now;
    let is_final = settled || end + GIVE_UP <= kept.now;
    let place = Place {
        org: due.org,
        workspace: due.workspace,
        at: due.hour,
    };
    let others = cost_tag_values::admissions(tx, place, &kept.other_keys()).await?;
    let input = |others| {
        let facts = facts.as_ref();
        facts.map_or_else(|| json!({}), |f| f.input(others))
    };
    // An hour that becomes final with time that is not attributed is split once more, for `covered`.
    let covers = is_final && kept.left != ByFlag::default();
    if kept.input.as_ref() == Some(&input(&others)) && !covers {
        if is_final {
            let before = hour_sums(tx, due).await?;
            finish(tx, due).await?;
            add_to_day(tx, due, before, true).await?;
        }
        return Ok(Outcome::Same);
    }
    let before = hour_sums(tx, due).await?;

    sqlx::query(
        "DELETE FROM usage_hours WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND member_id = $4 \
           AND hour_start = timestamptz 'epoch' + $5 * interval '1 microsecond' AND corrects_hour_start IS NULL",
    )
    .bind(due.org)
    .bind(due.workspace)
    .bind(due.compute.to_string())
    .bind(due.member.to_string())
    .bind(due.hour)
    .execute(&mut **tx)
    .await?;
    let mut unknown = (0, 0);
    let mut others = BTreeMap::new();
    let mut charged = None;
    if let Some(facts) = &facts {
        let found = queries(tx, due, facts.hour).await?;
        let queries = as_queries(&found)?;
        let known = facts.known(&queries);
        let shares = split(&known);
        let tags = tags(tx, place, &kept, &found, &shares).await?;
        let runs = Runs::of(tx, due.org, due.workspace, &found).await?;
        let rows = rows(&kept, (&found, &runs), shares, &tags.of_query)?;
        others = tags.others;
        unknown = rows.not_attributed;
        if is_final && unknown != (0, 0) {
            let spans = covered(&known);
            charged = Some(json!(
                spans.iter().map(|s| (s.from, s.to)).collect::<Vec<_>>()
            ));
        }
        insert(tx, due, facts, &rows.rows).await?;
    }
    sqlx::query(
        "UPDATE usage_hour_state SET input = $6, not_attributed_us = $7, not_attributed_free_us = $8, \
             covered = $9, updated_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND member_id = $4 \
           AND hour_start = timestamptz 'epoch' + $5 * interval '1 microsecond'",
    )
    .bind(due.org)
    .bind(due.workspace)
    .bind(due.compute.to_string())
    .bind(due.member.to_string())
    .bind(due.hour)
    .bind(input(&others))
    .bind(unknown.0)
    .bind(unknown.1)
    .bind(charged)
    .execute(&mut **tx)
    .await?;
    if is_final {
        finish(tx, due).await?;
    }
    add_to_day(tx, due, before, is_final).await?;
    Ok(Outcome::Written)
}

/// An hour's rows, and its `not_attributed` for time that costs and time that does not.
struct Rows {
    rows: Vec<Value>,
    not_attributed: (i64, i64),
}

/// The queries `found`, as the split takes them.
fn as_queries(found: &[PgRow]) -> Result<Vec<Query<'_>>, StoreError> {
    let mut queries = Vec::with_capacity(found.len());
    for row in found {
        queries.push(Query {
            session: row.try_get("session_id")?,
            query: row.try_get("query_id")?,
            started: row.try_get("started")?,
            ended: row.try_get("ended")?,
            rate: rate(row.try_get("cpu_ns")?, row.try_get("wall_ns")?),
        });
    }
    Ok(queries)
}

/// The cost tags of an hour's queries.
pub(crate) struct QueryTags {
    /// By the query's place in the list that was read; only queries with a share.
    pub(crate) of_query: BTreeMap<usize, Tags>,
    /// The keys that have [`OTHER`] in them, with the number of admissions from before the values were looked up.
    others: BTreeMap<String, i64>,
}

/// The tags that the hour's time counts under when it is no query's.
pub(crate) fn compute_tags(kept: &Kept) -> Tags {
    cost_tags::effective(&Tags::new(), &Tags::new(), &kept.cost_tags, &kept.declared)
}

/// The tags each query counts under, the values without a place in the month as [`OTHER`].
pub(crate) async fn tags(
    tx: &mut TenantTx,
    place: Place,
    kept: &Kept,
    found: &[PgRow],
    shares: &[Share],
) -> Result<QueryTags, StoreError> {
    let none = Tags::new();
    let mut of_query = BTreeMap::new();
    let mut client = BTreeSet::new();
    for share in shares {
        let Party::Query(at) = share.party else {
            continue;
        };
        let Some(row) = found.get(at) else { continue };
        let recorded = text_tags(&row.try_get("tags")?);
        let recorded = recorded.iter().map(|(k, v)| (k.as_str(), v.as_str()));
        let session = cost_tags::client_tags(recorded, &kept.declared).tags;
        of_query.insert(
            at,
            cost_tags::effective(&none, &session, &kept.cost_tags, &kept.declared),
        );
        client.extend(session);
    }
    let keys: BTreeSet<String> = client.iter().map(|(key, _)| key.clone()).collect();
    let mut others = cost_tag_values::admissions(tx, place, &keys).await?;
    let named = cost_tag_values::admit(tx, place, &compute_tags(kept), &client).await?;
    let unnamed: BTreeSet<_> = client.difference(&named).cloned().collect();
    for tags in of_query.values_mut() {
        for (key, value) in tags.iter_mut() {
            if unnamed.contains(&(key.clone(), value.clone())) {
                OTHER.clone_into(value);
            }
        }
    }
    others.retain(|key, _| unnamed.iter().any(|(k, _)| k == key));
    Ok(QueryTags { of_query, others })
}

/// The hour's rows for its `shares`.
fn rows(
    kept: &Kept,
    (found, runs): (&[PgRow], &Runs),
    shares: Vec<Share>,
    tags: &BTreeMap<usize, Tags>,
) -> Result<Rows, StoreError> {
    let compute = compute_tags(kept);
    let mut out = Rows {
        rows: Vec::with_capacity(shares.len()),
        not_attributed: (0, 0),
    };
    for share in shares {
        let mut row = match share.party {
            Party::Query(at) => match (found.get(at), tags.get(&at)) {
                (Some(found), Some(tags)) => query_row(found, runs, tags)?,
                // The split answers places of the list it was given.
                _ => continue,
            },
            Party::Idle => json!({"attribution": "idle", "cost_tags": compute}),
            Party::NotAttributed => {
                if share.billable {
                    out.not_attributed.0 = share.micros;
                } else {
                    out.not_attributed.1 = share.micros;
                }
                json!({"attribution": "not_attributed", "cost_tags": compute})
            }
        };
        if let Some(row) = row.as_object_mut() {
            row.insert("billable".to_owned(), share.billable.into());
            row.insert("quantity_us".to_owned(), share.micros.into());
            row.insert("wall_us".to_owned(), share.wall_micros.into());
        }
        out.rows.push(row);
    }
    Ok(out)
}

/// The columns of a query's row that come from its record.
pub(crate) fn query_row(found: &PgRow, runs: &Runs, tags: &Tags) -> Result<Value, StoreError> {
    let text = |column: &str| found.try_get::<Option<String>, _>(column);
    let (job, run) = runs.pays(found)?.unzip();
    Ok(json!({
        "attribution": "query",
        "session_id": text("session_id")?,
        "query_id": text("query_id")?,
        "principal_id": text("principal_id")?,
        "principal_name": text("principal_name")?,
        "principal_kind": text("principal_kind")?,
        "actor_id": text("actor_id")?,
        "actor_name": text("actor_name")?,
        "actor_kind": text("actor_kind")?,
        "job_id": job,
        "job_run_id": run,
        "cost_tags": tags,
    }))
}

async fn insert(
    tx: &mut TenantTx,
    due: &Due,
    facts: &Facts,
    rows: &[Value],
) -> Result<(), StoreError> {
    for chunk in rows.chunks(CHUNK) {
        sqlx::query(INSERT)
            .bind(due.org)
            .bind(due.workspace)
            .bind(due.compute.to_string())
            .bind(due.member.to_string())
            .bind(due.hour)
            .bind(&facts.compute_name)
            .bind(&facts.size)
            .bind(facts.cores)
            .bind(json!(chunk))
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Moves the hour and its rows to final.
async fn finish(tx: &mut TenantTx, due: &Due) -> Result<(), StoreError> {
    for sql in [
        "UPDATE usage_hour_state SET state = 'final', updated_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND member_id = $4 \
           AND hour_start = timestamptz 'epoch' + $5 * interval '1 microsecond'",
        "UPDATE usage_hours SET state = 'final' \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND member_id = $4 \
           AND hour_start = timestamptz 'epoch' + $5 * interval '1 microsecond'",
    ] {
        sqlx::query(sql)
            .bind(due.org)
            .bind(due.workspace)
            .bind(due.compute.to_string())
            .bind(due.member.to_string())
            .bind(due.hour)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
