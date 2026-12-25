// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The removal of old `table_commit_stats` rows. A row is kept 7 days, then one row for each table and hour until
//! it is 90 days old; a table's last 30 rows are always kept. A stream that commits each minute writes 1,440 rows a
//! day, and this leaves 24 of them.
//!
//! The row of an hour is its last data commit (`append`, `overwrite` or `delete`), or its last row when it has none:
//! loads are made of data commits, and an hour is their shortest window, so a compaction or a rollback later in the
//! hour does not remove the only row of a load.
//!
//! A step walks the tables in key order from where the last one ended and ranks one table at a time.
//!
//! The rows of `table_scan_stats`, one for each table and day, are kept 90 days ([`ScanStatsRetention`]).

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::queue::housekeeping::{BoxFuture, Step, Work};
use crate::{CrossOrgTx, StoreError};

/// How long every row is kept.
pub const KEEP_ALL: SignedDuration = SignedDuration::from_hours(7 * 24);
/// How long a row of each hour is kept.
pub const KEEP_HOURLY: SignedDuration = SignedDuration::from_hours(90 * 24);
/// A table's newest rows that stay whatever their age.
pub const KEEP_LAST: i64 = 30;

/// The most tables one step looks at.
const TABLES_A_STEP: usize = 100;

/// A table's key: organization, workspace, table.
type TableKey = (Uuid, Uuid, Uuid);

/// Where a walk of the tables starts: before every key.
const START: TableKey = (Uuid::nil(), Uuid::nil(), Uuid::nil());

/// Removes the rows past their time, at most a batch in a step.
#[derive(Debug)]
pub struct StatsRetention {
    batch: i64,
    /// The last table that has nothing more to remove in this walk.
    after: Mutex<TableKey>,
}

impl Default for StatsRetention {
    fn default() -> Self {
        Self::with_batch(5_000)
    }
}

impl StatsRetention {
    /// A removal whose step deletes at most `batch` rows (at least one).
    #[must_use]
    pub fn with_batch(batch: i64) -> Self {
        Self {
            batch: batch.max(1),
            after: Mutex::new(START),
        }
    }
}

async fn hold(tx: &mut CrossOrgTx, org: &str, workspace: &str) -> Result<(), StoreError> {
    sqlx::query!(
        "SELECT set_config('krishiv.org_id', $1, true) AS org, \
         set_config('krishiv.workspace_id', $2, true) AS workspace",
        org,
        workspace,
    )
    .fetch_one(&mut **tx)
    .await?;
    Ok(())
}

fn before(now: Timestamp, age: SignedDuration) -> i64 {
    now.as_microsecond()
        .saturating_sub(i64::try_from(age.as_micros()).unwrap_or(i64::MAX))
}

impl Work for StatsRetention {
    fn name(&self) -> &'static str {
        "store.table_commit_stats_aged"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let mut after = *self.after.lock().unwrap_or_else(PoisonError::into_inner);
            let mut room = self.batch;
            let mut ended = false;
            let mut workspaces: BTreeMap<(Uuid, Uuid), (Vec<Uuid>, Vec<i64>)> = BTreeMap::new();
            for _ in 0..TABLES_A_STEP {
                // The next key of the primary key's index, not a read of every row.
                let next = sqlx::query!(
                    "SELECT org_id, workspace_id, table_id FROM table_commit_stats \
                     WHERE (org_id, workspace_id, table_id) > ($1, $2, $3) \
                     ORDER BY org_id, workspace_id, table_id LIMIT 1",
                    after.0,
                    after.1,
                    after.2,
                )
                .fetch_optional(&mut **tx)
                .await?;
                let Some(next) = next else {
                    after = START;
                    ended = true;
                    break;
                };
                let seqs = sqlx::query_scalar!(
                    r#"SELECT seq AS "seq!"
                       FROM (SELECT seq, at,
                                    row_number() OVER (ORDER BY seq DESC) AS newest,
                                    row_number() OVER (
                                        PARTITION BY date_trunc('hour', at, 'UTC')
                                        ORDER BY COALESCE(operation IN ('append', 'overwrite', 'delete'), false) DESC,
                                                 seq DESC) AS in_hour
                             FROM table_commit_stats
                             WHERE org_id = $1 AND workspace_id = $2 AND table_id = $3) AS ranked
                       WHERE newest > $4
                         AND (at < to_timestamp($5::bigint / 1000000.0)
                              OR (at < to_timestamp($6::bigint / 1000000.0) AND in_hour > 1))
                       LIMIT $7"#,
                    next.org_id,
                    next.workspace_id,
                    next.table_id,
                    KEEP_LAST,
                    before(now, KEEP_HOURLY),
                    before(now, KEEP_ALL),
                    room,
                )
                .fetch_all(&mut **tx)
                .await?;
                let found = i64::try_from(seqs.len()).unwrap_or(i64::MAX);
                if found > 0 {
                    let keys = workspaces
                        .entry((next.org_id, next.workspace_id))
                        .or_default();
                    keys.0
                        .extend(std::iter::repeat_n(next.table_id, seqs.len()));
                    keys.1.extend(seqs);
                }
                // A table that filled the batch is read again by the next step.
                if found >= room {
                    break;
                }
                room -= found;
                after = (next.org_id, next.workspace_id, next.table_id);
            }
            for ((org, workspace), (tables, seqs)) in &workspaces {
                hold(tx, &org.to_string(), &workspace.to_string()).await?;
                let deleted = sqlx::query!(
                    "DELETE FROM table_commit_stats WHERE (table_id, seq) IN \
                     (SELECT * FROM unnest($1::uuid[], $2::bigint[]))",
                    tables,
                    seqs,
                )
                .execute(&mut **tx)
                .await?
                .rows_affected();
                // This work alone removes these rows, so fewer is a refusal (a policy or a trigger): the step fails
                // instead of one that answers `More` for ever.
                if usize::try_from(deleted).ok() != Some(seqs.len()) {
                    return Err(StoreError::Refused(format!(
                        "table statistics: {deleted} of {} old rows were deleted for workspace {workspace}",
                        seqs.len()
                    )));
                }
            }
            hold(tx, "", "").await?;
            *self.after.lock().unwrap_or_else(PoisonError::into_inner) = after;
            Ok(if ended { Step::Done } else { Step::More })
        })
    }
}

/// Removes the `table_scan_stats` rows of the days past [`KEEP_HOURLY`], at most a batch in a step.
#[derive(Debug, Clone, Copy)]
pub struct ScanStatsRetention {
    batch: i64,
}

impl Default for ScanStatsRetention {
    fn default() -> Self {
        Self::with_batch(5_000)
    }
}

impl ScanStatsRetention {
    /// A removal whose step deletes at most `batch` rows (at least one).
    #[must_use]
    pub fn with_batch(batch: i64) -> Self {
        Self {
            batch: batch.max(1),
        }
    }
}

impl Work for ScanStatsRetention {
    fn name(&self) -> &'static str {
        "store.table_scan_stats_aged"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            // The first day that is kept: whole days, so a day's row stays until its last hour is past the age.
            let limit = before(now, KEEP_HOURLY);
            let old: Vec<(Uuid, Uuid, i64)> = sqlx::query_as(
                "SELECT org_id, workspace_id, count(*) FROM \
                 (SELECT org_id, workspace_id FROM table_scan_stats \
                  WHERE day < (to_timestamp($1::bigint / 1000000.0) AT TIME ZONE 'UTC')::date \
                  ORDER BY org_id, workspace_id LIMIT $2) AS aged \
                 GROUP BY org_id, workspace_id ORDER BY org_id, workspace_id",
            )
            .bind(limit)
            .bind(self.batch)
            .fetch_all(&mut **tx)
            .await?;
            let mut found: i64 = 0;
            for (org, workspace, rows) in old {
                hold(tx, &org.to_string(), &workspace.to_string()).await?;
                let deleted = sqlx::query(
                    "DELETE FROM table_scan_stats WHERE (org_id, workspace_id, table_id, day) IN \
                     (SELECT org_id, workspace_id, table_id, day FROM table_scan_stats \
                      WHERE org_id = $1 AND workspace_id = $2 \
                        AND day < (to_timestamp($3::bigint / 1000000.0) AT TIME ZONE 'UTC')::date \
                      ORDER BY table_id, day LIMIT $4)",
                )
                .bind(org)
                .bind(workspace)
                .bind(limit)
                .bind(rows)
                .execute(&mut **tx)
                .await?
                .rows_affected();
                // As for the commits' rows: fewer is a refusal, not a step to repeat for ever.
                if i64::try_from(deleted).ok() != Some(rows) {
                    return Err(StoreError::Refused(format!(
                        "scan statistics: {deleted} of {rows} old rows were deleted for workspace {workspace}"
                    )));
                }
                found = found.saturating_add(rows);
            }
            hold(tx, "", "").await?;
            Ok(if found < self.batch {
                Step::Done
            } else {
                Step::More
            })
        })
    }
}
