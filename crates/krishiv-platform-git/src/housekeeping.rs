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

/// What a step did in one workspace.
#[derive(Debug, Clone, Copy)]
struct Tidied {
    /// The rows it wrote or removed.
    rows: u64,
    /// Whether a batch was full, so there may be more.
    full: bool,
}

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
    workspaces: i64,
}

impl AgedOperations {
    /// The work over `store`, whose app role writes.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self {
            store,
            batch: 500,
            workspaces: WORKSPACES,
        }
    }

    /// With at most `batch` rows a statement and workspace per step (at least 1).
    #[must_use]
    pub fn batch(mut self, batch: i64) -> Self {
        self.batch = batch.max(1);
        self
    }

    /// With at most `workspaces` workspaces per step (at least 1).
    #[must_use]
    pub fn workspaces(mut self, workspaces: i64) -> Self {
        self.workspaces = workspaces.max(1);
        self
    }

    /// Tidies one workspace.
    async fn tidy(&self, org: Uuid, workspace: Uuid, now: Timestamp) -> Result<Tidied, StoreError> {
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
            " LIMIT $2 FOR UPDATE SKIP LOCKED)"
        ))
        .bind(before(now, ENDED_KEPT))
        .bind(self.batch)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        let full = u64::try_from(self.batch).unwrap_or(u64::MAX);
        let lost = u64::try_from(lost.len()).unwrap_or(u64::MAX);
        Ok(Tidied {
            rows: lost.saturating_add(ended),
            full: lost >= full || ended >= full,
        })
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
                 SELECT org_id, workspace_id, started_at AS since FROM git_operations \
                 WHERE state = 'queued' AND started_at < ",
                at!("$1"),
                " UNION ALL SELECT org_id, workspace_id, ended_at FROM git_operations \
                 WHERE NOT put_back_pending AND ended_at < ",
                at!("$2"),
                ") due GROUP BY org_id, workspace_id ORDER BY min(since), workspace_id LIMIT $3"
            ))
            .bind(before(now, QUEUED))
            .bind(before(now, ENDED_KEPT))
            .bind(self.workspaces)
            .fetch_all(&mut **tx)
            .await?;
            let (mut rows, mut full, mut failed) = (0, false, None);
            for (org, workspace) in &due {
                match self.tidy(*org, *workspace, now).await {
                    Ok(tidied) => {
                        rows += tidied.rows;
                        full |= tidied.full;
                    }
                    // The others still get their turn; the loop logs the first error and tries again soon.
                    Err(e) => failed = failed.or(Some(e)),
                }
            }
            if let Some(e) = failed {
                return Err(e);
            }
            // A full list alone is no reason to go on at once: its rows may be held by somebody else.
            let listed = i64::try_from(due.len()).unwrap_or(i64::MAX);
            Ok(if full || (rows > 0 && listed >= self.workspaces) {
                Step::More
            } else {
                Step::Done
            })
        })
    }
}
