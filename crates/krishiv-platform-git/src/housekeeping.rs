// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the housekeeping loop does for this module: it fails operations that nobody took on and removes old ones.
//!
//! The loop's transaction only finds the workspaces with something to do. Each is written in a transaction of its own
//! under that workspace's row security, and every statement asks the row's state again. A running operation whose
//! lease has lapsed is not for this loop: the person's files have to be put back first.

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use uuid::Uuid;

use crate::common::{at, before};
use crate::operations::fail_queued;

/// How long an operation may wait for its sandbox.
pub const QUEUED: SignedDuration = SignedDuration::from_mins(5);
/// How long an ended operation's row is kept.
pub const ENDED_KEPT: SignedDuration = SignedDuration::from_hours(30 * 24);

/// The most workspaces of one step.
const WORKSPACES: i64 = 100;

/// This module's work, registered by every process that runs the loop.
#[must_use]
pub fn git_work(store: Store) -> Vec<Arc<dyn Work>> {
    vec![Arc::new(AgedOperations::new(store))]
}

/// Fails forgotten operations and removes ended ones, every ten minutes.
#[derive(Debug, Clone)]
pub struct AgedOperations {
    store: Store,
    batch: i64,
}

impl AgedOperations {
    /// The work over `store`, whose app role writes.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store, batch: 500 }
    }

    /// With at most `batch` rows a statement and workspace per step (at least 1).
    #[must_use]
    pub fn batch(mut self, batch: i64) -> Self {
        self.batch = batch.max(1);
        self
    }

    /// Tidies one workspace; true when a batch was full, so there may be more.
    async fn tidy(&self, org: Uuid, workspace: Uuid, now: Timestamp) -> Result<bool, StoreError> {
        let mut tx = self.store.workspace(org, workspace).await?;
        let lost: Vec<Uuid> = sqlx::query_scalar(concat!(
            "SELECT id FROM git_operations WHERE state = 'queued' AND started_at < ",
            at!("$1"),
            " ORDER BY started_at LIMIT $2 FOR UPDATE SKIP LOCKED"
        ))
        .bind(before(now, QUEUED))
        .bind(self.batch)
        .fetch_all(&mut *tx)
        .await?;
        fail_queued(
            &mut tx,
            &lost,
            "KRISHIV_GIT_OPERATION_LOST",
            "The operation did not start. Try again.",
        )
        .await?;
        let ended = sqlx::query(concat!(
            "DELETE FROM git_operations WHERE id IN (SELECT id FROM git_operations \
             WHERE NOT put_back_pending AND ended_at < ",
            at!("$1"),
            // An open merge still reads its pull.
            " AND NOT EXISTS (SELECT 1 FROM git_copies c WHERE c.merge_operation_id = git_operations.id) \
             LIMIT $2 FOR UPDATE SKIP LOCKED)"
        ))
        .bind(before(now, ENDED_KEPT))
        .bind(self.batch)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        let full = u64::try_from(self.batch).unwrap_or(u64::MAX);
        Ok(u64::try_from(lost.len()).unwrap_or(u64::MAX) >= full || ended >= full)
    }
}

impl Work for AgedOperations {
    fn name(&self) -> &'static str {
        "git.aged"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(10)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            // No organization: the read below is over all of them.
            sqlx::query(
                "SELECT set_config('krishiv.org_id', '', true), set_config('krishiv.workspace_id', '', true)",
            )
            .execute(&mut **tx)
            .await?;
            let due: Vec<(Uuid, Uuid)> = sqlx::query_as(concat!(
                "SELECT org_id, workspace_id FROM (\
                 SELECT org_id, workspace_id FROM git_operations WHERE state = 'queued' AND started_at < ",
                at!("$1"),
                " UNION SELECT org_id, workspace_id FROM git_operations WHERE NOT put_back_pending AND ended_at < ",
                at!("$2"),
                // In no fixed order: a workspace whose only old rows are the pulls of open merges stays listed.
                ") due ORDER BY random() LIMIT $3"
            ))
            .bind(before(now, QUEUED))
            .bind(before(now, ENDED_KEPT))
            .bind(WORKSPACES)
            .fetch_all(&mut **tx)
            .await?;
            let mut more = false;
            for (org, workspace) in &due {
                more |= self.tidy(*org, *workspace, now).await?;
            }
            // A full list alone is no reason to go on at once: its rows may be held by somebody else.
            Ok(if more { Step::More } else { Step::Done })
        })
    }
}
