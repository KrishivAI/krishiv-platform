// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The job that deletes what the usage split no longer needs.
//!
//! | Table | A row goes |
//! |---|---|
//! | `usage_hours` | 35 days after its hour began |
//! | `usage_hour_state` | [`KEPT`] and [`GRACE`] after its hour's end |
//! | `usage_day_sums` | 13 months after its day |
//! | `cost_tag_values` | 35 days after its month's end, with the last hours that can have the value |
//!
//! **Why the grace.** A split picks its hours first and takes them one by one. If the state of a final hour went in
//! between, the split would make it again and add the hour to its day twice.
//!
//! The rows of `usage_late_records` are deleted by [`crate::late`] when they are paid.
//!
//! Workspace by workspace in order of their ids, since the cross-organization role deletes only under a holder's
//! settings, at most [`DELETE_BATCH`] rows of a table at once.

use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, StoreError};
use uuid::Uuid;

use crate::hours::{BATCH, BUDGET, HOUR, KEPT};

/// How much longer than [`KEPT`] an hour's state lives; far more than a split's step lasts.
pub const GRACE: i64 = HOUR;
/// The most rows of one table that one statement deletes.
pub const DELETE_BATCH: i64 = 5_000;

/// The tables, each statement with the holder as `$1` and `$2` and the batch as `$3`; `$4` is the age of a state row.
const DELETES: [&str; 4] = [
    "DELETE FROM usage_hours WHERE org_id = $1 AND workspace_id = $2 AND id IN ( \
         SELECT id FROM usage_hours WHERE org_id = $1 AND workspace_id = $2 AND $4::bigint IS NOT NULL \
           AND hour_start < now() - interval '35 days' ORDER BY hour_start LIMIT $3)",
    "DELETE FROM usage_hour_state WHERE org_id = $1 AND workspace_id = $2 \
       AND (compute_id, member_id, hour_start) IN ( \
         SELECT compute_id, member_id, hour_start FROM usage_hour_state WHERE org_id = $1 AND workspace_id = $2 \
           AND hour_start < now() - $4 * interval '1 microsecond' ORDER BY hour_start LIMIT $3)",
    // These two are small: a day's and a month's rows go together.
    "DELETE FROM usage_day_sums WHERE org_id = $1 AND workspace_id = $2 AND $3::bigint + $4::bigint IS NOT NULL \
       AND day < (now() AT TIME ZONE 'UTC')::date - interval '13 months'",
    "DELETE FROM cost_tag_values WHERE org_id = $1 AND workspace_id = $2 AND $3::bigint + $4::bigint IS NOT NULL \
       AND month + interval '1 month' < (now() AT TIME ZONE 'UTC') - interval '35 days'",
];

/// `records.usage_expire`: every hour, all workspaces.
#[derive(Debug)]
pub struct UsageExpire {
    batch: i64,
    /// The last workspace that is done in this run.
    after: Mutex<(Uuid, Uuid)>,
}

impl Default for UsageExpire {
    fn default() -> Self {
        Self::with_batch(DELETE_BATCH)
    }
}

impl UsageExpire {
    /// The job with at most `batch` rows of a table at once.
    #[must_use]
    pub fn with_batch(batch: i64) -> Self {
        Self {
            batch,
            after: Mutex::default(),
        }
    }

    fn after(&self) -> std::sync::MutexGuard<'_, (Uuid, Uuid)> {
        self.after.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn step(&self, tx: &mut CrossOrgTx) -> Result<Step, StoreError> {
        let (org, workspace) = *self.after();
        hold(tx, "", "").await?;
        let workspaces: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT org_id, id FROM workspaces WHERE (org_id, id) > ($1, $2) ORDER BY org_id, id LIMIT $3",
        )
        .bind(org)
        .bind(workspace)
        .bind(BATCH)
        .fetch_all(&mut **tx)
        .await?;
        if workspaces.is_empty() {
            // The next run starts from the front.
            *self.after() = Default::default();
            return Ok(Step::Done);
        }
        let started = Instant::now();
        for (org, workspace) in workspaces {
            hold(tx, &org.to_string(), &workspace.to_string()).await?;
            let mut more = false;
            for sql in &DELETES[..2] {
                more |= self.delete(tx, sql, org, workspace).await? >= self.batch.unsigned_abs();
            }
            for sql in &DELETES[2..] {
                self.delete(tx, sql, org, workspace).await?;
            }
            if more {
                // The next step goes on with this workspace.
                break;
            }
            *self.after() = (org, workspace);
            if started.elapsed() >= BUDGET {
                break;
            }
        }
        hold(tx, "", "").await?;
        Ok(Step::More)
    }

    async fn delete(
        &self,
        tx: &mut CrossOrgTx,
        sql: &'static str,
        org: Uuid,
        workspace: Uuid,
    ) -> Result<u64, StoreError> {
        let done = sqlx::query(sql)
            .bind(org)
            .bind(workspace)
            .bind(self.batch)
            .bind(HOUR + KEPT + GRACE)
            .execute(&mut **tx)
            .await?;
        Ok(done.rows_affected())
    }
}

/// Sets the transaction's holder; two empty texts are none.
async fn hold(tx: &mut CrossOrgTx, org: &str, workspace: &str) -> Result<(), StoreError> {
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
    )
    .bind(org)
    .bind(workspace)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

impl Work for UsageExpire {
    fn name(&self) -> &'static str {
        "records.usage_expire"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn begin(&self) {
        *self.after() = Default::default();
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx))
    }
}
