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
}

impl AgedNotebooks {
    /// The work over `store`, whose app role writes.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store, batch: 500 }
    }

    /// With at most `batch` rows a table and workspace per step (at least 1).
    #[must_use]
    pub fn batch(mut self, batch: i64) -> Self {
        self.batch = batch.max(1);
        self
    }

    /// Tidies one workspace; true when a batch was full, so there may be more.
    async fn tidy(&self, org: Uuid, workspace: Uuid, now: Timestamp) -> Result<bool, StoreError> {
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
        Ok(u64::try_from(idle.len()).unwrap_or(u64::MAX) >= full
            || sessions >= full
            || kernels >= full)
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
                 SELECT s.org_id, s.workspace_id FROM notebook_sessions s \
                 WHERE s.ended_at IS NULL AND s.last_used_at < ",
                at!("$1"),
                " AND NOT EXISTS (SELECT 1 FROM notebook_kernels k WHERE k.org_id = s.org_id \
                 AND k.workspace_id = s.workspace_id AND k.session_id = s.id AND k.state <> 'stopped') \
                 UNION SELECT org_id, workspace_id FROM notebook_sessions WHERE ended_at < ",
                at!("$2"),
                " UNION SELECT org_id, workspace_id FROM notebook_kernels WHERE state = 'stopped' AND since < ",
                at!("$3"),
                ") due LIMIT $4"
            ))
            .bind(before(now, IDLE))
            .bind(before(now, ENDED_KEPT))
            .bind(before(now, KERNEL_KEPT))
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
