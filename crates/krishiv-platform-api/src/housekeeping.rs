// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The API frame's work in the one housekeeping loop (TN1-4; API1-1): [`AgedRows`] removes the idempotency keys
//! past 24 hours (an older one is taken over as if absent) and the operations finished more than 7 days ago, in
//! both tables, and the notices 30 days after they were dismissed, or 90 days after they were written if they
//! never were.
//!
//! The loop's transaction is the cross-organization role's, which with no holder set reads every organization
//! and writes nothing. So the removal reads which tenants have aged rows, then deletes each tenant's under that
//! tenant's own settings, through the table's `tenancy` policy, as the outbox's removal does; the settings are
//! cleared again at the end. Each step deletes at most `batch` rows a table and answers [`Step::More`] while a
//! table filled its batch.

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, StoreError};
use uuid::Uuid;

/// How long an idempotency key is kept.
pub const KEY_KEPT: SignedDuration = SignedDuration::from_hours(24);

/// How long a finished operation is kept.
pub const OPERATION_KEPT: SignedDuration = SignedDuration::from_hours(7 * 24);

/// How long a notice is kept after its person dismissed it.
pub const NOTICE_KEPT_DISMISSED: SignedDuration = SignedDuration::from_hours(30 * 24);

/// How long a notice nobody dismissed is kept after it was written.
pub const NOTICE_KEPT: SignedDuration = SignedDuration::from_hours(90 * 24);

/// The frame's work, registered by every process that runs the loop.
#[must_use]
pub fn api_work() -> Vec<Arc<dyn Work>> {
    vec![Arc::new(AgedRows::default())]
}

/// Removes aged idempotency keys, finished operations and old notices, every hour.
#[derive(Debug, Clone, Copy)]
pub struct AgedRows {
    batch: i64,
}

impl Default for AgedRows {
    fn default() -> Self {
        Self { batch: 5_000 }
    }
}

impl AgedRows {
    /// With at most `batch` rows a table removed per step (at least 1).
    #[must_use]
    pub fn batch(mut self, batch: i64) -> Self {
        self.batch = batch.max(1);
        self
    }

    async fn keys(&self, tx: &mut CrossOrgTx, now: Timestamp) -> Result<bool, StoreError> {
        let cutoff = (now - KEY_KEPT).as_microsecond();
        let now = now.as_microsecond();
        // A row whose lease is still live is left: its handler may still commit (it cannot be 24 hours old in
        // practice; the lease is seconds).
        tenant(tx, None, None).await?;
        let orgs = sqlx::query_scalar!(
            "SELECT DISTINCT org_id AS \"org_id!\" FROM idempotency_keys \
             WHERE created_at < to_timestamp($1::bigint / 1000000.0) \
             AND lease_until < to_timestamp($2::bigint / 1000000.0)",
            cutoff,
            now,
        )
        .fetch_all(&mut **tx)
        .await?;
        let mut full = false;
        for org in orgs {
            tenant(tx, Some(org), None).await?;
            let removed = sqlx::query!(
                "DELETE FROM idempotency_keys WHERE (org_id, principal_id, key) IN ( \
                 SELECT org_id, principal_id, key FROM idempotency_keys \
                 WHERE created_at < to_timestamp($1::bigint / 1000000.0) \
                 AND lease_until < to_timestamp($2::bigint / 1000000.0) LIMIT $3)",
                cutoff,
                now,
                self.batch,
            )
            .execute(&mut **tx)
            .await?
            .rows_affected();
            full |= i64::try_from(removed).unwrap_or(i64::MAX) >= self.batch;
        }
        Ok(full)
    }

    async fn org_operations(
        &self,
        tx: &mut CrossOrgTx,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let cutoff = (now - OPERATION_KEPT).as_microsecond();
        tenant(tx, None, None).await?;
        let orgs = sqlx::query_scalar!(
            "SELECT DISTINCT org_id AS \"org_id!\" FROM org_operations \
             WHERE finished_at < to_timestamp($1::bigint / 1000000.0)",
            cutoff,
        )
        .fetch_all(&mut **tx)
        .await?;
        let mut full = false;
        for org in orgs {
            tenant(tx, Some(org), None).await?;
            let removed = sqlx::query!(
                "DELETE FROM org_operations WHERE (org_id, id) IN ( \
                 SELECT org_id, id FROM org_operations \
                 WHERE finished_at < to_timestamp($1::bigint / 1000000.0) LIMIT $2)",
                cutoff,
                self.batch,
            )
            .execute(&mut **tx)
            .await?
            .rows_affected();
            full |= i64::try_from(removed).unwrap_or(i64::MAX) >= self.batch;
        }
        Ok(full)
    }

    async fn notices(&self, tx: &mut CrossOrgTx, now: Timestamp) -> Result<bool, StoreError> {
        let written = (now - NOTICE_KEPT).as_microsecond();
        let dismissed = (now - NOTICE_KEPT_DISMISSED).as_microsecond();
        tenant(tx, None, None).await?;
        // A union, so each half reads its own index.
        let orgs = sqlx::query_scalar!(
            "SELECT org_id AS \"org_id!\" FROM notices \
             WHERE created_at < to_timestamp($1::bigint / 1000000.0) AND dismissed_at IS NULL \
             UNION \
             SELECT org_id FROM notices WHERE dismissed_at < to_timestamp($2::bigint / 1000000.0)",
            written,
            dismissed,
        )
        .fetch_all(&mut **tx)
        .await?;
        let mut full = false;
        for org in orgs {
            tenant(tx, Some(org), None).await?;
            let removed = sqlx::query!(
                "DELETE FROM notices WHERE (org_id, id) IN ( \
                 SELECT org_id, id FROM notices \
                 WHERE (created_at < to_timestamp($1::bigint / 1000000.0) AND dismissed_at IS NULL) \
                    OR dismissed_at < to_timestamp($2::bigint / 1000000.0) LIMIT $3)",
                written,
                dismissed,
                self.batch,
            )
            .execute(&mut **tx)
            .await?
            .rows_affected();
            full |= i64::try_from(removed).unwrap_or(i64::MAX) >= self.batch;
        }
        Ok(full)
    }

    async fn operations(&self, tx: &mut CrossOrgTx, now: Timestamp) -> Result<bool, StoreError> {
        let cutoff = (now - OPERATION_KEPT).as_microsecond();
        tenant(tx, None, None).await?;
        let tenants = sqlx::query!(
            "SELECT DISTINCT org_id AS \"org_id!\", workspace_id AS \"workspace_id!\" FROM operations \
             WHERE finished_at < to_timestamp($1::bigint / 1000000.0)",
            cutoff,
        )
        .fetch_all(&mut **tx)
        .await?;
        let mut full = false;
        for t in tenants {
            tenant(tx, Some(t.org_id), Some(t.workspace_id)).await?;
            let removed = sqlx::query!(
                "DELETE FROM operations WHERE (org_id, workspace_id, id) IN ( \
                 SELECT org_id, workspace_id, id FROM operations \
                 WHERE finished_at < to_timestamp($1::bigint / 1000000.0) LIMIT $2)",
                cutoff,
                self.batch,
            )
            .execute(&mut **tx)
            .await?
            .rows_affected();
            full |= i64::try_from(removed).unwrap_or(i64::MAX) >= self.batch;
        }
        Ok(full)
    }
}

/// Sets the transaction-local tenancy settings to one tenant; `None` clears them (the role then reads every
/// organization and writes nothing).
async fn tenant(
    tx: &mut CrossOrgTx,
    org: Option<Uuid>,
    workspace: Option<Uuid>,
) -> Result<(), StoreError> {
    sqlx::query!(
        "SELECT set_config('krishiv.org_id', $1, true) AS org, \
         set_config('krishiv.workspace_id', $2, true) AS workspace",
        org.map(|o| o.to_string()).unwrap_or_default(),
        workspace.map(|w| w.to_string()).unwrap_or_default(),
    )
    .fetch_one(&mut **tx)
    .await?;
    Ok(())
}

impl Work for AgedRows {
    fn name(&self) -> &'static str {
        "api.aged_rows"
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
            let keys = self.keys(tx, now).await?;
            let org_operations = self.org_operations(tx, now).await?;
            let operations = self.operations(tx, now).await?;
            let notices = self.notices(tx, now).await?;
            tenant(tx, None, None).await?;
            Ok(if keys || org_operations || operations || notices {
                Step::More
            } else {
                Step::Done
            })
        })
    }
}
