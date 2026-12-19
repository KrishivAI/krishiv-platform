// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The removal of old `table_commit_stats` rows. A row is kept 7 days, then one row for each table and hour until
//! it is 90 days old; a table's last 30 rows are always kept. A stream that commits each minute writes 1,440 rows a
//! day, and this leaves 24 of them.
//!
//! An hour is the shortest window of a load, so this keeps at least one row of every load.

use std::collections::BTreeMap;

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

/// Removes the rows past their time, at most `batch` in a step.
#[derive(Debug, Clone, Copy)]
pub struct StatsRetention {
    /// The most rows of one step.
    pub batch: i64,
}

impl Default for StatsRetention {
    fn default() -> Self {
        Self { batch: 5_000 }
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
            let rows = sqlx::query!(
                r#"SELECT org_id AS "org_id!", workspace_id AS "workspace_id!", table_id AS "table_id!",
                          seq AS "seq!"
                   FROM (SELECT org_id, workspace_id, table_id, seq, at,
                                row_number() OVER (PARTITION BY org_id, workspace_id, table_id
                                                   ORDER BY seq DESC) AS newest,
                                row_number() OVER (PARTITION BY org_id, workspace_id, table_id,
                                                   date_trunc('hour', at, 'UTC') ORDER BY seq DESC) AS in_hour
                         FROM table_commit_stats) AS ranked
                   WHERE newest > $1
                     AND (at < to_timestamp($2::bigint / 1000000.0)
                          OR (at < to_timestamp($3::bigint / 1000000.0) AND in_hour > 1))
                   LIMIT $4"#,
                KEEP_LAST,
                before(now, KEEP_HOURLY),
                before(now, KEEP_ALL),
                self.batch,
            )
            .fetch_all(&mut **tx)
            .await?;
            let more = i64::try_from(rows.len()).is_ok_and(|n| n >= self.batch);
            let mut workspaces: BTreeMap<(Uuid, Uuid), (Vec<Uuid>, Vec<i64>)> = BTreeMap::new();
            for row in rows {
                let keys = workspaces
                    .entry((row.org_id, row.workspace_id))
                    .or_default();
                keys.0.push(row.table_id);
                keys.1.push(row.seq);
            }
            for ((org, workspace), (tables, seqs)) in &workspaces {
                hold(tx, &org.to_string(), &workspace.to_string()).await?;
                sqlx::query!(
                    "DELETE FROM table_commit_stats WHERE (table_id, seq) IN \
                     (SELECT * FROM unnest($1::uuid[], $2::bigint[]))",
                    tables,
                    seqs,
                )
                .execute(&mut **tx)
                .await?;
            }
            hold(tx, "", "").await?;
            Ok(if more { Step::More } else { Step::Done })
        })
    }
}
