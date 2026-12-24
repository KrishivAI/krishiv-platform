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
/// The default of `snapshot_expiry.keep_days`.
const KEEP_DAYS: i32 = 7;

/// The tables owed a run; `$1` is the days a snapshot is kept.
macro_rules! due_tables {
    () => {
        "FROM tables t \
         JOIN objects o ON o.org_id = t.org_id AND o.workspace_id = t.workspace_id AND o.id = t.object_id \
         CROSS JOIN LATERAL (SELECT c.at FROM commit_log c WHERE c.org_id = t.org_id \
                 AND c.workspace_id = t.workspace_id AND c.table_id = t.object_id \
                 ORDER BY c.seq DESC LIMIT 1) newest \
         CROSS JOIN LATERAL (SELECT (hashtextextended(t.object_id::text, 0) % 604800 + 604800) % 604800 AS off) \
                 slot \
         WHERE t.format = 'iceberg' AND t.managed AND o.state = 'live' AND o.deleted_at IS NULL \
           AND NOT EXISTS (SELECT FROM maintenance_runs r WHERE r.org_id = t.org_id \
                 AND r.workspace_id = t.workspace_id AND r.table_id = t.object_id AND r.kind = 'expiry' \
                 AND (r.state IN ('queued', 'held', 'running') \
                      OR (r.state IN ('succeeded', 'skipped') AND NOT r.dry_run \
                          AND newest.at <= r.not_before - make_interval(days => $1))))"
    };
}

/// Queues the due expiry runs, one workspace a step.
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
        let first: Option<(Uuid, Uuid)> = sqlx::query_as(concat!(
            "(SELECT org_id, workspace_id FROM maintenance_runs \
              WHERE state = 'running' AND lease_until <= statement_timestamp() LIMIT 1) \
             UNION ALL (SELECT t.org_id, t.workspace_id ",
            due_tables!(),
            " LIMIT 1) LIMIT 1"
        ))
        .bind(KEEP_DAYS)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((org, workspace)) = first else {
            return Ok(Step::Done);
        };
        let mut own = self.store.workspace(org, workspace).await?;
        let lapsed = runs::requeue_lapsed(&mut own).await?;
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
        // A step that changed nothing (another planner was first) ends the run: asking again could spin.
        Ok(if lapsed + queued == 0 {
            Step::Done
        } else {
            Step::More
        })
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
