// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The job that pays the records that came after an hour was final.
//!
//! **Where they come from.** A trigger on `query_history` puts every ended query that began more than two hours ago in
//! `usage_late_records`, in the transaction that writes its row. Most of them are not late: an hour that is provisional
//! is split with the record in it, and an hour whose last split had the record finds its whole window charged.
//!
//! **What one is worth** in a final hour is [`late`]: the part of its window that no other record was charged for, at
//! most what is left of the hour's `not_attributed`, for time that costs and time that does not apart. The final hour
//! keeps the time it charged in `usage_hour_state.covered`, and each payment adds its window there, so a record that is
//! worked off twice is paid once.
//!
//! **What is written** is a pair that adds up to zero: the query's `late_correction`, and as much less
//! `not_attributed`. Both land in the newest provisional hour of the compute, or of the workspace when the compute has
//! none, with the size, cores, team and tags of the hour they correct. A final hour never changes. Without any
//! provisional hour the record waits; it ends when its hours are older than [`KEPT`].
//!
//! **Locks.** One transaction for each hour of a record: the final hour's row, then the provisional one's. Whoever holds
//! a provisional hour's row waits for no other hour, so there is no circle. Tag values and day sums come after both.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::cost_tag_values::Place;
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::records::counters::RecordsCounters;
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::hours::{
    ADD_CORRECTIONS, BATCH, BUDGET, Due, HOUR, KEPT, Kept, SETTLE, compute_tags, locked, query_row,
    tags,
};
use crate::job::Runs;
use crate::split::{ByFlag, MemberHour, Party, Query, Running, Share, Span, late, merged};

/// A row of `usage_late_records`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    /// The organization.
    pub org: Uuid,
    /// The workspace.
    pub workspace: Uuid,
    /// Its place in the order.
    pub id: i64,
}

/// What became of a record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Paid {
    /// The running time its query got, in microseconds.
    pub micros: i64,
    /// It is kept for the next run: a final hour owes it time, and the workspace has no provisional hour.
    pub waits: bool,
    /// Its whole window is older than [`KEPT`], so nothing was paid. A query that only began before that is not marked:
    /// its first hours were split while it ran, and nothing is left that says otherwise.
    pub too_late: bool,
}

#[derive(Debug, Default)]
struct Run {
    after: i64,
    failed: Option<StoreError>,
}

/// `records.usage_late`: every 5 minutes, all records that may be late.
#[derive(Debug)]
pub struct UsageLate {
    store: Store,
    counters: Arc<RecordsCounters>,
    run: Mutex<Run>,
}

impl UsageLate {
    /// The job on `store`, counting late records into `counters`.
    #[must_use]
    pub fn new(store: Store, counters: Arc<RecordsCounters>) -> Self {
        Self {
            store,
            counters,
            run: Mutex::default(),
        }
    }

    fn run_state(&self) -> std::sync::MutexGuard<'_, Run> {
        self.run.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn step(&self, tx: &mut CrossOrgTx) -> Result<Step, StoreError> {
        let after = self.run_state().after;
        let records = match waiting(tx, after, BATCH).await {
            Ok(records) => records,
            Err(e) => {
                *self.run_state() = Run::default();
                return Err(e);
            }
        };
        let started = Instant::now();
        for record in records {
            let done = self.pay(record).await;
            let mut run = self.run_state();
            if let Err(e) = done {
                run.failed.get_or_insert(e);
            }
            run.after = record.id;
            drop(run);
            if started.elapsed() >= BUDGET {
                break;
            }
        }
        let mut run = self.run_state();
        if run.after != after {
            return Ok(Step::More);
        }
        std::mem::take(&mut *run).failed.map_or(Ok(Step::Done), Err)
    }

    /// Pays one record in each final hour of its window, then deletes it, unless it has to wait.
    ///
    /// # Errors
    /// The database's. The hours before the failure stay paid, and the record is kept.
    pub async fn pay(&self, record: Record) -> Result<Paid, StoreError> {
        let mut paid = Paid::default();
        let mut tx = self.store.workspace(record.org, record.workspace).await?;
        let found = history(&mut tx, record).await?;
        tx.commit().await?;
        if let Some(query) = &found {
            let first = query.window.from - query.window.from.rem_euclid(HOUR);
            let oldest = query.now - KEPT;
            let kept = oldest - oldest.rem_euclid(HOUR);
            paid.too_late = query.window.to <= kept;
            let mut hour = first.max(kept);
            // An hour that cannot be final yet has the record in its split to come.
            while hour < query.window.to && hour + HOUR + SETTLE <= query.now {
                let mut tx = self.store.workspace(record.org, record.workspace).await?;
                match pay_hour(&mut tx, &query.due(record, hour), query).await? {
                    Some(micros) => {
                        if micros > 0 {
                            corrected(&mut tx, record).await?;
                        }
                        tx.commit().await?;
                        paid.micros += micros;
                    }
                    None => {
                        tx.rollback().await?;
                        paid.waits = true;
                    }
                }
                hour += HOUR;
            }
        }
        if !paid.waits {
            let mut tx = self.store.workspace(record.org, record.workspace).await?;
            let gone: Option<bool> = sqlx::query_scalar(
                "DELETE FROM usage_late_records WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
                 RETURNING corrected",
            )
            .bind(record.org)
            .bind(record.workspace)
            .bind(record.id)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            // Once for each record, by whoever deleted it: one that waits is counted when it goes, also when the run
            // that ends it paid nothing more.
            match gone {
                Some(true) => self.counters.late_corrected(),
                Some(false) if paid.too_late => self.counters.late_expired(),
                _ => {}
            }
        }
        Ok(paid)
    }
}

impl Work for UsageLate {
    fn name(&self) -> &'static str {
        "records.usage_late"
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

/// The next `limit` records after the id `after`, over all organizations, in order.
///
/// # Errors
/// The database's.
pub async fn waiting(
    tx: &mut CrossOrgTx,
    after: i64,
    limit: i64,
) -> Result<Vec<Record>, StoreError> {
    sqlx::query(
        "SELECT set_config('krishiv.org_id', '', true), set_config('krishiv.workspace_id', '', true)",
    )
    .execute(&mut **tx)
    .await?;
    let rows: Vec<(Uuid, Uuid, i64)> = sqlx::query_as(
        "SELECT org_id, workspace_id, id FROM usage_late_records WHERE id > $1 ORDER BY id LIMIT $2",
    )
    .bind(after)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?;
    let record = |(org, workspace, id)| Record { org, workspace, id };
    Ok(rows.into_iter().map(record).collect())
}

/// Marks a record that got a correction, in the transaction that wrote it.
async fn corrected(tx: &mut TenantTx, record: Record) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE usage_late_records SET corrected = true WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .bind(record.org)
    .bind(record.workspace)
    .bind(record.id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The record's query.
struct Ended {
    /// The columns that [`query_row`] and [`tags`] read.
    row: PgRow,
    compute: Uuid,
    member: Uuid,
    window: Span,
    now: i64,
}

impl Ended {
    fn due(&self, record: Record, hour: i64) -> Due {
        Due {
            org: record.org,
            workspace: record.workspace,
            compute: self.compute,
            member: self.member,
            hour,
        }
    }
}

/// The history row that `record` names; `None` when it is gone, or is of no member that a compute interval can have.
async fn history(tx: &mut TenantTx, record: Record) -> Result<Option<Ended>, StoreError> {
    let row = sqlx::query(
        "SELECT h.compute_id, h.member_id, h.session_id, h.query_id, \
                (extract(epoch FROM h.started_at) * 1000000)::bigint AS started, \
                (extract(epoch FROM h.ended_at) * 1000000)::bigint AS ended, h.principal_id, h.principal_name, \
                h.principal_kind, h.actor_id, h.actor_name, h.actor_kind, h.job_id, h.job_run_id, h.tags, \
                (extract(epoch FROM clock_timestamp()) * 1000000)::bigint AS now \
         FROM usage_late_records l JOIN query_history h USING (org_id, workspace_id, compute_id, session_id, query_id, \
                                                               ended_at) \
         WHERE l.org_id = $1 AND l.workspace_id = $2 AND l.id = $3 AND h.started_at IS NOT NULL",
    )
    .bind(record.org)
    .bind(record.workspace)
    .bind(record.id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let compute = Uuid::parse_str(row.try_get("compute_id")?);
    let Some(member) = row.try_get::<Option<&str>, _>("member_id")? else {
        return Ok(None);
    };
    let member = Uuid::parse_str(member);
    let (Ok(compute), Ok(member)) = (compute, member) else {
        return Ok(None);
    };
    Ok(Some(Ended {
        compute,
        member,
        window: Span {
            from: row.try_get("started")?,
            to: row.try_get("ended")?,
        },
        now: row.try_get("now")?,
        row,
    }))
}

/// What a late record reads of a final hour's `input`.
#[derive(Deserialize)]
struct Final {
    size: String,
    cores: Option<i32>,
    intervals: Vec<(i64, i64, bool)>,
}

/// The provisional hour that a pair lands in.
struct Landing {
    compute: String,
    compute_name: String,
    member: String,
    hour: i64,
}

/// Pays `query` in one hour. Answers the time it got, `None` when it is owed some and no provisional hour is there.
async fn pay_hour(tx: &mut TenantTx, due: &Due, query: &Ended) -> Result<Option<i64>, StoreError> {
    // An hour without a row had no split yet, or had no running time.
    let Some(kept) = locked(tx, due).await? else {
        return Ok(Some(0));
    };
    let (true, Some(input), Some(covered)) = (kept.is_final, &kept.input, &kept.covered) else {
        return Ok(Some(0));
    };
    let unread = |e: serde_json::Error| {
        StoreError::Refused(format!(
            "a final hour's usage_hour_state does not parse: {e}"
        ))
    };
    let of_hour = Final::deserialize(input).map_err(unread)?;
    let covered = Vec::<(i64, i64)>::deserialize(covered).map_err(unread)?;
    let mut covered: Vec<Span> = covered
        .into_iter()
        .map(|(from, to)| Span { from, to })
        .collect();
    let worth = worth(
        due.hour,
        &of_hour.intervals,
        &covered,
        query.window,
        kept.left,
    );
    if worth == ByFlag::default() {
        return Ok(Some(0));
    }
    let Some(landing) = landing(tx, due).await? else {
        return Ok(None);
    };

    let rows = pair(tx, due, &kept, query, landing.hour, worth).await?;
    let ids = insert(tx, due, &of_hour, &landing, rows).await?;
    sqlx::query(ADD_CORRECTIONS)
        .bind(due.org)
        .bind(due.workspace)
        .bind(ids)
        .bind(landing.hour)
        .execute(&mut **tx)
        .await?;
    covered.push(Span {
        from: query.window.from.max(due.hour),
        to: query.window.to.min(due.hour + HOUR),
    });
    let covered: Vec<_> = merged(covered).iter().map(|s| (s.from, s.to)).collect();
    sqlx::query(
        "UPDATE usage_hour_state SET corrected_us = corrected_us + $6, corrected_free_us = corrected_free_us + $7, \
             covered = $8, updated_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND member_id = $4 \
           AND hour_start = timestamptz 'epoch' + $5 * interval '1 microsecond'",
    )
    .bind(due.org)
    .bind(due.workspace)
    .bind(due.compute.to_string())
    .bind(due.member.to_string())
    .bind(due.hour)
    .bind(worth.billable)
    .bind(worth.not_billable)
    .bind(json!(covered))
    .execute(&mut **tx)
    .await?;
    Ok(Some(worth.billable + worth.not_billable))
}

/// [`late`] for a final hour that kept its charged time as spans.
fn worth(
    hour: i64,
    intervals: &[(i64, i64, bool)],
    covered: &[Span],
    window: Span,
    left: ByFlag,
) -> ByFlag {
    let running: Vec<Running> = intervals
        .iter()
        .map(|&(from, to, billable)| Running {
            span: Span { from, to },
            billable,
        })
        .collect();
    let queries: Vec<Query<'_>> = covered
        .iter()
        .map(|span| Query {
            session: "",
            query: "",
            started: span.from,
            ended: Some(span.to),
            rate: None,
        })
        .collect();
    let known = MemberHour {
        hour: Span {
            from: hour,
            to: hour + HOUR,
        },
        running: &running,
        up_from: hour,
        read_through: None,
        gaps: &[],
        queries: &queries,
    };
    late(&known, window, left)
}

/// The newest provisional hour of the compute, else of the workspace, locked. `None` also when it became final while the
/// lock was waited for; the next run finds another.
async fn landing(tx: &mut TenantTx, due: &Due) -> Result<Option<Landing>, StoreError> {
    let row = sqlx::query(
        "SELECT compute_id, member_id, input ->> 'name' AS name, \
                (extract(epoch FROM hour_start) * 1000000)::bigint AS hour \
         FROM usage_hour_state \
         WHERE org_id = $1 AND workspace_id = $2 AND state = 'provisional' AND input ->> 'name' IS NOT NULL \
         ORDER BY (compute_id = $3) DESC, hour_start DESC, compute_id, member_id LIMIT 1 FOR UPDATE",
    )
    .bind(due.org)
    .bind(due.workspace)
    .bind(due.compute.to_string())
    .fetch_optional(&mut **tx)
    .await?;
    row.map(|row| {
        Ok(Landing {
            compute: row.try_get("compute_id")?,
            compute_name: row.try_get("name")?,
            member: row.try_get("member_id")?,
            hour: row.try_get("hour")?,
        })
    })
    .transpose()
}

/// The rows of the pair, for each flag that has time. The tag values count in the month of the hour `landing`.
async fn pair(
    tx: &mut TenantTx,
    due: &Due,
    kept: &Kept,
    query: &Ended,
    landing: i64,
    worth: ByFlag,
) -> Result<Vec<Value>, StoreError> {
    let place = Place {
        org: due.org,
        workspace: due.workspace,
        at: landing,
    };
    let found = std::slice::from_ref(&query.row);
    let flags = [(true, worth.billable), (false, worth.not_billable)];
    let shares: Vec<Share> = flags
        .into_iter()
        .filter(|(_, micros)| *micros > 0)
        .map(|(billable, micros)| Share {
            party: Party::Query(0),
            billable,
            micros,
            wall_micros: 0,
        })
        .collect();
    let of_query = tags(tx, place, kept, found, &shares).await?.of_query;
    let of_query = of_query.into_values().next().unwrap_or_default();
    let runs = Runs::of(tx, due.org, due.workspace, found).await?;
    let mut rows = Vec::with_capacity(2 * shares.len());
    for share in shares {
        let gets = query_row(&query.row, &runs, &of_query)?;
        let gives = json!({"cost_tags": compute_tags(kept)});
        for (mut row, attribution, micros) in [
            (gets, "late_correction", share.micros),
            (gives, "not_attributed", -share.micros),
        ] {
            if let Some(row) = row.as_object_mut() {
                row.insert("attribution".to_owned(), attribution.into());
                row.insert("billable".to_owned(), share.billable.into());
                row.insert("quantity_us".to_owned(), micros.into());
            }
            rows.push(row);
        }
    }
    Ok(rows)
}

/// Writes the pair and answers its ids.
async fn insert(
    tx: &mut TenantTx,
    due: &Due,
    of_hour: &Final,
    landing: &Landing,
    rows: Vec<Value>,
) -> Result<Vec<Uuid>, StoreError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO usage_hours (org_id, workspace_id, compute_id, compute_name, member_id, hour_start, \
             compute_size, size_cores, owner_team_id, corrects_hour_start, corrects_compute_id, billable, attribution, session_id, query_id, \
             principal_id, principal_name, principal_kind, actor_id, actor_name, actor_kind, job_id, job_run_id, \
             cost_tags, quantity_us) \
         SELECT s.org_id, s.workspace_id, $6, $7, $8, timestamptz 'epoch' + $9 * interval '1 microsecond', $10, $11, \
             s.owner_team_id, s.hour_start, $3, r.billable, r.attribution, r.session_id, r.query_id, r.principal_id, \
             r.principal_name, r.principal_kind, r.actor_id, r.actor_name, r.actor_kind, r.job_id, r.job_run_id, \
             r.cost_tags, r.quantity_us \
         FROM usage_hour_state s, jsonb_to_recordset($12) AS r (billable boolean, attribution text, session_id text, \
             query_id text, principal_id text, principal_name text, principal_kind text, actor_id text, \
             actor_name text, actor_kind text, job_id text, job_run_id text, cost_tags jsonb, quantity_us bigint) \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.compute_id = $3 AND s.member_id = $4 \
           AND s.hour_start = timestamptz 'epoch' + $5 * interval '1 microsecond' \
         RETURNING id",
    )
    .bind(due.org)
    .bind(due.workspace)
    .bind(due.compute.to_string())
    .bind(due.member.to_string())
    .bind(due.hour)
    .bind(&landing.compute)
    .bind(&landing.compute_name)
    .bind(&landing.member)
    .bind(landing.hour)
    .bind(&of_hour.size)
    .bind(of_hour.cores)
    .bind(Value::Array(rows))
    .fetch_all(&mut **tx)
    .await?)
}
