// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The housekeeping that queues expiry runs (catalog spec section 8.2), takes back the runs whose lease passed and
//! removes the ended runs of more than 90 days ago.
//!
//! A live managed Iceberg table gets a run when a commit is not yet covered by one: a run at `R` covers the commits
//! up to `R` less the days a snapshot is kept, so a table that stops changing gets one last run after its newest
//! snapshot is old enough. A run waits for the table's own slot in the week, which spreads the tables over it. A
//! failed run covers nothing: its table is queued again, for its next slot. Neither does a run that left snapshots for
//! a reason that can go away without a commit to the table ([`super::expiry::LOOK_AGAIN`]).

use std::sync::{Arc, Mutex, PoisonError};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use uuid::Uuid;

use super::{DEFAULT_KEEP_DAYS, runs};

const NAME: &str = "catalog.maintenance_plan";
/// The most runs one step queues, and the most it removes, in one workspace.
const RUNS_A_STEP: i64 = 500;
/// The most workspaces one step looks at: the loop's own transaction stays open meanwhile.
const WORKSPACES_A_STEP: i64 = 20;

/// The ended runs `r` to remove. The newest run that covers its table's commits stays, or the table would be queued
/// again without a new commit.
macro_rules! aged_runs {
    () => {
        "FROM maintenance_runs r \
         WHERE r.finished_at < statement_timestamp() - interval '90 days' \
           AND (r.state = 'failed' OR r.dry_run \
                OR EXISTS (SELECT FROM maintenance_runs n WHERE n.org_id = r.org_id \
                    AND n.workspace_id = r.workspace_id AND n.table_id = r.table_id AND n.kind = r.kind \
                    AND n.not_before > r.not_before AND n.state IN ('succeeded', 'skipped') AND NOT n.dry_run))"
    };
}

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
                          AND NOT COALESCE((r.result->>'look_again')::boolean, false) \
                          AND newest.at <= r.not_before - make_interval(days => \
                                  COALESCE(own.expiry_keep_days, shared.expiry_keep_days, $1)) \
                          AND r.not_before >= COALESCE(GREATEST(own.updated_at, shared.updated_at), \
                                                       '-infinity'))))"
    };
}

/// Queues the due expiry runs, workspace by workspace.
#[derive(Debug)]
pub struct Planner {
    store: Store,
    /// The last workspace this walk is done with, by organization and workspace.
    after: Mutex<(Uuid, Uuid)>,
}

impl Planner {
    /// The work on `store`.
    #[must_use]
    pub const fn new(store: Store) -> Self {
        Self {
            store,
            after: Mutex::new((Uuid::nil(), Uuid::nil())),
        }
    }

    async fn step(&self, tx: &mut CrossOrgTx) -> Result<Step, StoreError> {
        let mut after = *self.after.lock().unwrap_or_else(PoisonError::into_inner);
        // The cross-organization role only reads here: each workspace writes its own rows.
        let owed: Vec<(Uuid, Uuid)> = sqlx::query_as(concat!(
            "SELECT org_id, workspace_id FROM ( \
                 SELECT org_id, workspace_id FROM maintenance_runs \
                 WHERE state = 'running' AND lease_until <= statement_timestamp() \
                 UNION SELECT r.org_id, r.workspace_id ",
            aged_runs!(),
            " UNION SELECT t.org_id, t.workspace_id ",
            due_tables!(),
            ") owed WHERE (org_id, workspace_id) > ($2, $3) ORDER BY org_id, workspace_id LIMIT $4"
        ))
        .bind(DEFAULT_KEEP_DAYS)
        .bind(after.0)
        .bind(after.1)
        .bind(WORKSPACES_A_STEP)
        .fetch_all(&mut **tx)
        .await?;
        let mut step = if owed.len() < usize::try_from(WORKSPACES_A_STEP).unwrap_or(usize::MAX) {
            Step::Done
        } else {
            Step::More
        };
        for (org, workspace) in owed {
            match self.plan(org, workspace).await {
                // A full batch leaves rows over: the next step reads this workspace again. The batch changed rows,
                // so asking again does not spin.
                Ok(true) => {
                    step = Step::More;
                    break;
                }
                Ok(false) => {}
                // One workspace's failure must not stop the others.
                Err(error) => {
                    tracing::warn!(
                        org_id = %org,
                        workspace_id = %workspace,
                        cause = %krishiv_platform_api::store_cause(&error),
                        "maintenance runs not planned"
                    );
                }
            }
            after = (org, workspace);
        }
        if step == Step::Done {
            after = (Uuid::nil(), Uuid::nil());
        }
        *self.after.lock().unwrap_or_else(PoisonError::into_inner) = after;
        Ok(step)
    }

    /// Takes back the lapsed runs of one workspace, removes its aged runs and queues its due tables. `true` when a
    /// batch was full, so that more may be left.
    async fn plan(&self, org: Uuid, workspace: Uuid) -> Result<bool, StoreError> {
        let mut own = self.store.workspace(org, workspace).await?;
        runs::requeue_lapsed(&mut own).await?;
        let removed = sqlx::query(concat!(
            "DELETE FROM maintenance_runs d USING (SELECT r.org_id, r.workspace_id, r.id ",
            aged_runs!(),
            " ORDER BY r.finished_at LIMIT $1) aged \
             WHERE d.org_id = aged.org_id AND d.workspace_id = aged.workspace_id AND d.id = aged.id"
        ))
        .bind(RUNS_A_STEP)
        .execute(&mut *own)
        .await?
        .rows_affected();
        let queued = sqlx::query(concat!(
            "INSERT INTO maintenance_runs (org_id, workspace_id, id, table_id, kind, not_before) \
             SELECT t.org_id, t.workspace_id, gen_random_uuid(), t.object_id, 'expiry', \
                    to_timestamp((ceil((extract(epoch FROM statement_timestamp()) - slot.off) / 604800) * 604800 \
                                  + slot.off)::float8) ",
            due_tables!(),
            " ORDER BY newest.at, t.object_id LIMIT $2 ON CONFLICT DO NOTHING"
        ))
        .bind(DEFAULT_KEEP_DAYS)
        .bind(RUNS_A_STEP)
        .execute(&mut *own)
        .await?
        .rows_affected();
        own.commit().await?;
        Ok(removed.max(queued) == RUNS_A_STEP.unsigned_abs())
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
