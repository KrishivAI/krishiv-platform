// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The day partitions of the records tables (AU-T8): one run makes the missing days (`records_partition_ensure()`), lists
//! the days past every holder's period (`records_partition_candidates()`) and drops them one by one
//! (`records_partition_drop()`), each call its own transaction on the housekeeping role's one connection
//! ([`Store::partition_housekeeping`]). The first `busy` of a table ends that table's drops for the run. The function's 2 s
//! `lock_timeout` bounds the wait for the parent's lock only: once a drop holds it, the unexported check and the row count
//! of the detached day run under it unbounded (a scan of that one day). Registered in the housekeeping loop as
//! [`Partitions`] (`records.partitions`, hourly).

use std::collections::BTreeSet;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};

use super::counters::{RecordsCounters, add};
use crate::queue::housekeeping::{BoxFuture, Step, Work};
use crate::{CrossOrgTx, Store, StoreError};

/// What `records_partition_drop()` answered for one day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropAnswer {
    /// Detached and dropped, with its `records.partition_drop` record.
    Dropped,
    /// Some holder's period, or a legal hold, keeps the day.
    Kept,
    /// A row inside its holder's uncapped period that its export cursor has not taken; nothing changed.
    Unexported,
    /// The lock wait passed the function's `lock_timeout`; nothing changed.
    Busy,
    /// The table has no partition of that day (another run dropped it).
    Absent,
    /// The table is not on `records_partitioned_tables`.
    Unknown,
}

impl DropAnswer {
    fn parse(answer: &str) -> Result<Self, StoreError> {
        Ok(match answer {
            "dropped" => Self::Dropped,
            "kept" => Self::Kept,
            "unexported" => Self::Unexported,
            "busy" => Self::Busy,
            "absent" => Self::Absent,
            "unknown" => Self::Unknown,
            other => {
                return Err(StoreError::Schema(format!(
                    "records_partition_drop answered `{other}`"
                )));
            }
        })
    }
}

/// One candidate day of one table, as `records_partition_candidates()` lists it (`day` as `YYYY-MM-DD`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The listed table.
    pub table: String,
    /// The partition's UTC day.
    pub day: String,
}

/// What one run did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PartitionRun {
    /// Partitions `records_partition_ensure()` made.
    pub made: i32,
    /// Each candidate tried, with its answer, in the candidates' order.
    pub tried: Vec<(Candidate, DropAnswer)>,
    /// `vended_keys`' months that ended a year ago, one answer a drop tried: the last is [`DropAnswer::Absent`] when
    /// none is left and [`DropAnswer::Busy`] when the table's lock was not free.
    pub key_months: Vec<DropAnswer>,
    /// Candidates not tried because their table answered `busy` earlier in the run.
    pub skipped: Vec<Candidate>,
}

/// `records_partition_ensure()`, then `vended_keys_partition_ensure()`, each in a transaction of its own and both
/// called whatever the other answers: the missing day partitions from today − 8 through today + 8, and `vended_keys`'
/// months from last month through two ahead (`storage.md` section 4.4). `platformd` calls it at start, before `/readyz` answers ready, and every run calls it first.
///
/// # Errors
/// The database refused the connection or a call; what the other call made stays.
pub async fn ensure(store: &Store) -> Result<i32, StoreError> {
    let days = ensure_days(store).await;
    let months = ensure_key_months(store).await;
    Ok(days? + months?)
}

async fn ensure_days(store: &Store) -> Result<i32, StoreError> {
    let mut tx = store.partition_housekeeping().await?;
    let made = sqlx::query_scalar!(r#"SELECT records_partition_ensure() AS "made!""#)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(made)
}

async fn ensure_key_months(store: &Store) -> Result<i32, StoreError> {
    let mut tx = store.partition_housekeeping().await?;
    let made = sqlx::query_scalar!(r#"SELECT vended_keys_partition_ensure() AS "made!""#)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(made)
}

/// One run: ensure, the candidates, then a drop of each in the candidates' order, then of `vended_keys`' old months,
/// one transaction a call.
///
/// # Errors
/// The database refused the connection or a call; the drops already committed stay.
pub async fn run(store: &Store) -> Result<PartitionRun, StoreError> {
    let mut tx = store.cross_organization().await?;
    let held = crate::restore::held(&mut tx).await?;
    tx.rollback().await?;
    run_while(store, held).await
}

/// As [`run`]; `held` is whether the install is held after a restore. Then days are made and none is dropped.
async fn run_while(store: &Store, held: bool) -> Result<PartitionRun, StoreError> {
    let made = ensure(store).await?;
    if held {
        return Ok(PartitionRun {
            made,
            ..PartitionRun::default()
        });
    }
    let mut tx = store.partition_housekeeping().await?;
    let candidates: Vec<Candidate> = sqlx::query!(
        r#"SELECT tbl AS "tbl!", day::text AS "day!" FROM records_partition_candidates()"#
    )
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|r| Candidate {
        table: r.tbl,
        day: r.day,
    })
    .collect();
    tx.commit().await?;
    let mut report = PartitionRun {
        made,
        ..PartitionRun::default()
    };
    let mut busy: BTreeSet<String> = BTreeSet::new();
    for candidate in candidates {
        if busy.contains(&candidate.table) {
            report.skipped.push(candidate);
            continue;
        }
        let answer = drop_day(store, &candidate).await?;
        if answer == DropAnswer::Busy {
            busy.insert(candidate.table.clone());
        }
        report.tried.push((candidate, answer));
    }
    loop {
        let answer = drop_key_month(store).await?;
        report.key_months.push(answer);
        if answer != DropAnswer::Dropped {
            return Ok(report);
        }
    }
}

/// `vended_keys_partition_drop()` in its own transaction: the oldest month of `vended_keys` that ended a year ago or
/// longer, dropped with its record ([`DropAnswer::Absent`]: none is due). A month with a key of an
/// organization under a legal hold is left out until the hold is lifted.
///
/// # Errors
/// The database refused the connection or the call, or the function answered a word this crate does not know.
pub async fn drop_key_month(store: &Store) -> Result<DropAnswer, StoreError> {
    let mut tx = store.partition_housekeeping().await?;
    let answer = sqlx::query_scalar!(r#"SELECT vended_keys_partition_drop() AS "answer!""#)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    DropAnswer::parse(&answer)
}

/// `records_partition_drop(table, day)` in its own transaction.
///
/// # Errors
/// The database refused the connection or the call, or the function answered a word this crate does not know.
pub async fn drop_day(store: &Store, candidate: &Candidate) -> Result<DropAnswer, StoreError> {
    let mut tx = store.partition_housekeeping().await?;
    let answer = sqlx::query_scalar!(
        r#"SELECT records_partition_drop($1, $2::text::date) AS "answer!""#,
        candidate.table,
        candidate.day,
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    DropAnswer::parse(&answer)
}

/// Every hour, [`run`]. Its calls go through the housekeeping role's own connection, not the loop's fenced
/// transaction (a cross-organization one, which may not execute the partition functions): a run that lost its
/// claim may still drop a day, which is safe, since a second run's drop of the same day answers `absent`.
/// Its `busy` and `unexported` answers are counted per table into `counters`.
#[derive(Debug, Clone)]
pub struct Partitions {
    store: Store,
    counters: Arc<RecordsCounters>,
}

impl Partitions {
    /// The work, making its calls through `store` and counting into `counters`.
    #[must_use]
    pub fn new(store: Store, counters: Arc<RecordsCounters>) -> Self {
        Self { store, counters }
    }
}

/// A partitioned table's name as a label value: the tables this crate knows, else `other`.
fn table_label(table: &str) -> &'static str {
    super::retention::RETENTION_TABLES
        .iter()
        .map(|t| t.name)
        .chain(["install_audit_records"])
        .find(|t| *t == table)
        .unwrap_or("other")
}

impl Work for Partitions {
    fn name(&self) -> &'static str {
        "records.partitions"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn runs_while_held(&self) -> bool {
        true
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            // In the loop's transaction: a second one would take another connection of the same pool.
            let held = crate::restore::held(tx).await?;
            let report = run_while(&self.store, held).await?;
            self.counters.with(|c| {
                for (candidate, answer) in &report.tried {
                    let map = match answer {
                        DropAnswer::Busy => &mut c.partition_busy,
                        DropAnswer::Unexported => &mut c.partition_unexported,
                        _ => continue,
                    };
                    add(map, table_label(&candidate.table), 1);
                }
                if report.key_months.contains(&DropAnswer::Busy) {
                    add(&mut c.partition_busy, "vended_keys", 1);
                }
            });
            Ok(Step::Done)
        })
    }
}
