// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The housekeeping that queues expiry runs (catalog spec section 8.2) and takes back the runs whose lease passed.
//!
//! A live managed Iceberg table gets a run when a commit is not yet covered by one: a run at `R` covers the commits
//! up to `R` less the days a snapshot is kept, so a table that stops changing gets one last run after its newest
//! snapshot is old enough. A run waits for the table's own slot in the week, which spreads the tables over it.

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use uuid::Uuid;

use super::runs;

const NAME: &str = "catalog.maintenance_plan";
const RUNS_A_STEP: i64 = 500;
/// The default of `snapshot_expiry.keep_days` in the open edition and Pro, for a table whose own settings and whose
/// workspace's say nothing.
const KEEP_DAYS: i32 = 7;

/// The tables owed a run; `$1` is the default of the days a snapshot is kept. A run from before the last change of
/// the settings covers nothing: it kept its snapshots by the old ones.
macro_rules! due_tables {
    () => {
        "FROM tables t \
         JOIN objects o ON o.org_id = t.org_id AND o.workspace_id = t.workspace_id AND o.id = t.object_id \
         JOIN workspaces w ON w.org_id = t.org_id AND w.id = t.workspace_id AND w.state = 'active' \
         CROSS JOIN LATERAL (SELECT c.at FROM commit_log c WHERE c.org_id = t.org_id \
                 AND c.workspace_id = t.workspace_id AND c.table_id = t.object_id \
                 ORDER BY c.seq DESC LIMIT 1) newest \
         CROSS JOIN LATERAL (SELECT (hashtextextended(t.object_id::text, 0) % 604800 + 604800) % 604800 AS off) \
                 slot \
         LEFT JOIN maintenance_policies own ON own.org_id = t.org_id AND own.workspace_id = t.workspace_id \
                 AND own.object_id = t.object_id \
         LEFT JOIN maintenance_policies shared ON shared.org_id = t.org_id \
                 AND shared.workspace_id = t.workspace_id AND shared.object_id IS NULL \
         WHERE COALESCE(own.expiry_enabled, shared.expiry_enabled, true) \
           AND t.format = 'iceberg' AND t.managed AND o.state = 'live' AND o.deleted_at IS NULL \
           AND NOT EXISTS (SELECT FROM maintenance_runs r WHERE r.org_id = t.org_id \
                 AND r.workspace_id = t.workspace_id AND r.table_id = t.object_id AND r.kind = 'expiry' \
                 AND (r.state IN ('queued', 'held', 'running') \
                      OR (r.state IN ('succeeded', 'skipped') AND NOT r.dry_run \
                          AND newest.at <= r.not_before - make_interval(days => \
                                  COALESCE(own.expiry_keep_days, shared.expiry_keep_days, $1)) \
                          AND r.not_before >= COALESCE(GREATEST(own.updated_at, shared.updated_at), \
                                                       '-infinity'))))"
    };
}

/// Queues the due expiry runs, workspace by workspace.
#[derive(Debug, Clone)]
pub struct Planner {
    store: Store,
}

impl Planner {
    /// The work on `store`.
    #[must_use]
    pub const fn new(store: Store) -> Self {
        Self { store }
    }

    async fn step(&self, tx: &mut CrossOrgTx) -> Result<Step, StoreError> {
        // The cross-organization role only reads here: each workspace writes its own rows.
        let owed: Vec<(Uuid, Uuid)> = sqlx::query_as(concat!(
            "SELECT org_id, workspace_id FROM maintenance_runs \
              WHERE state = 'running' AND lease_until <= statement_timestamp() \
             UNION SELECT t.org_id, t.workspace_id ",
            due_tables!()
        ))
        .bind(KEEP_DAYS)
        .fetch_all(&mut **tx)
        .await?;
        let mut full = false;
        for (org, workspace) in owed {
            // One workspace's failure must not stop the others.
            match self.plan(org, workspace).await {
                Ok(queued) => full |= queued == RUNS_A_STEP.unsigned_abs(),
                Err(error) => {
                    tracing::warn!(%org, %workspace, %error, "maintenance runs not planned");
                }
            }
        }
        // Only a full batch leaves tables over, and it queued runs, so asking again does not spin.
        Ok(if full { Step::More } else { Step::Done })
    }

    /// Takes back the lapsed runs of one workspace and queues its due tables; returns how many it queued.
    async fn plan(&self, org: Uuid, workspace: Uuid) -> Result<u64, StoreError> {
        let mut own = self.store.workspace(org, workspace).await?;
        runs::requeue_lapsed(&mut own).await?;
        let queued = sqlx::query(concat!(
            "INSERT INTO maintenance_runs (org_id, workspace_id, id, table_id, kind, not_before) \
             SELECT t.org_id, t.workspace_id, gen_random_uuid(), t.object_id, 'expiry', \
                    to_timestamp((ceil((extract(epoch FROM statement_timestamp()) - slot.off) / 604800) * 604800 \
                                  + slot.off)::float8) ",
            due_tables!(),
            " LIMIT $2 ON CONFLICT DO NOTHING"
        ))
        .bind(KEEP_DAYS)
        .bind(RUNS_A_STEP)
        .execute(&mut *own)
        .await?
        .rows_affected();
        own.commit().await?;
        Ok(queued)
    }
}

impl Work for Planner {
    fn name(&self) -> &'static str {
        NAME
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(10)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx))
    }
}

/// The work this module gives the housekeeping loop.
#[must_use]
pub fn maintenance_work(store: &Store) -> Vec<Arc<dyn Work>> {
    vec![Arc::new(Planner::new(store.clone()))]
}
