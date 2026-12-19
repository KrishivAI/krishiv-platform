// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the housekeeping loop does for this module: it ends sessions nobody uses and removes old rows.
//!
//! The loop's transaction only finds the workspaces with something to do. Each is written in a transaction of its own
//! under that workspace's row security, and every statement asks the row's state again: a session that was used
//! meanwhile stays (a kernel's start takes the session's row and bumps its last use).

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use uuid::Uuid;

use crate::common::{at, before};
use crate::sessions::{ENDED_KEPT, IDLE, record_expired};

/// How long a stopped kernel's row is kept.
pub const KERNEL_KEPT: SignedDuration = SignedDuration::from_hours(30 * 24);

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
pub fn notebook_work(store: Store) -> Vec<Arc<dyn Work>> {
    vec![Arc::new(AgedNotebooks::new(store))]
}

/// Ends idle sessions and removes ended sessions and stopped kernels, every ten minutes.
#[derive(Debug, Clone)]
pub struct AgedNotebooks {
    store: Store,
    batch: i64,
    workspaces: i64,
}

impl AgedNotebooks {
    /// The work over `store`, whose app role writes.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self {
            store,
            batch: 500,
            workspaces: WORKSPACES,
        }
    }

    /// With at most `batch` rows a table and workspace per step (at least 1).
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
        let idle: Vec<Uuid> = sqlx::query_scalar(concat!(
            "UPDATE notebook_sessions SET ended_at = last_used_at + ($3::bigint * interval '1 microsecond'), \
             version = version + 1 WHERE id IN (SELECT s.id FROM notebook_sessions s \
             WHERE s.ended_at IS NULL AND s.last_used_at < ",
            at!("$1"),
            " AND NOT EXISTS (SELECT 1 FROM notebook_kernels k WHERE k.session_id = s.id AND k.state <> 'stopped') \
             ORDER BY s.last_used_at LIMIT $2 FOR UPDATE OF s SKIP LOCKED) RETURNING id"
        ))
        .bind(before(now, IDLE))
        .bind(self.batch)
        .bind(i64::try_from(IDLE.as_micros()).unwrap_or(i64::MAX))
        .fetch_all(&mut *tx)
        .await?;
        for session in &idle {
            record_expired(&mut tx, *session, "idle").await?;
        }
        let sessions = sqlx::query(concat!(
            "DELETE FROM notebook_sessions WHERE id IN (SELECT id FROM notebook_sessions WHERE ended_at < ",
            at!("$1"),
            " LIMIT $2 FOR UPDATE SKIP LOCKED)"
        ))
        .bind(before(now, ENDED_KEPT))
        .bind(self.batch)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let kernels = sqlx::query(concat!(
            "DELETE FROM notebook_kernels WHERE id IN (SELECT id FROM notebook_kernels \
             WHERE state = 'stopped' AND since < ",
            at!("$1"),
            " LIMIT $2 FOR UPDATE SKIP LOCKED)"
        ))
        .bind(before(now, KERNEL_KEPT))
        .bind(self.batch)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        let full = u64::try_from(self.batch).unwrap_or(u64::MAX);
        let idle = u64::try_from(idle.len()).unwrap_or(u64::MAX);
        Ok(Tidied {
            rows: idle.saturating_add(sessions).saturating_add(kernels),
            full: idle >= full || sessions >= full || kernels >= full,
        })
    }
}

impl Work for AgedNotebooks {
    fn name(&self) -> &'static str {
        "notebooks.aged"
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
                 SELECT s.org_id, s.workspace_id, s.last_used_at AS since FROM notebook_sessions s \
                 WHERE s.ended_at IS NULL AND s.last_used_at < ",
                at!("$1"),
                " AND NOT EXISTS (SELECT 1 FROM notebook_kernels k WHERE k.org_id = s.org_id \
                 AND k.workspace_id = s.workspace_id AND k.session_id = s.id AND k.state <> 'stopped') \
                 UNION ALL SELECT org_id, workspace_id, ended_at FROM notebook_sessions WHERE ended_at < ",
                at!("$2"),
                " UNION ALL SELECT org_id, workspace_id, since FROM notebook_kernels WHERE state = 'stopped' AND since < ",
                at!("$3"),
                ") due GROUP BY org_id, workspace_id ORDER BY min(since), workspace_id LIMIT $4"
            ))
            .bind(before(now, IDLE))
            .bind(before(now, ENDED_KEPT))
            .bind(before(now, KERNEL_KEPT))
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
