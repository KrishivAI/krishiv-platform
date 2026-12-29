// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The job that removes the live rows a compute's own reports left behind.
//!
//! A row that a compute reported ends when the compute says so. A compute that stops, is deleted or loses the end of
//! a query never does, and its live rows would count against its limit for ever. So a reported row that has not
//! changed for [`KEPT`] goes. It never moves to the history: nobody knows how the query ended.
//!
//! Only rows with `reported_by = 'compute'`: the platform's own rows end with their attempt.

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, StoreError};
use uuid::Uuid;

/// How long a reported live row stays with no change, as SQL reads it.
pub const KEPT: &str = "24 hours";
/// The most rows of one workspace that one statement deletes.
pub const DELETE_BATCH: i64 = 5_000;
/// The most workspaces of one step.
const WORKSPACES: i64 = 20;

/// `records.report_expire`: every hour, all workspaces.
#[derive(Debug)]
pub struct ReportExpire {
    batch: i64,
}

impl Default for ReportExpire {
    fn default() -> Self {
        Self::with_batch(DELETE_BATCH)
    }
}

impl ReportExpire {
    /// The job with at most `batch` rows of a workspace at once.
    #[must_use]
    pub fn with_batch(batch: i64) -> Self {
        Self { batch }
    }

    async fn step(&self, tx: &mut CrossOrgTx) -> Result<Step, StoreError> {
        // With no holder the role reads every workspace; it deletes only under a holder's settings.
        hold(tx, "", "").await?;
        let found: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT DISTINCT org_id, workspace_id FROM query_live \
             WHERE reported_by = 'compute' AND state <> 'ended' AND updated_at < now() - $1::interval \
             ORDER BY org_id, workspace_id LIMIT $2",
        )
        .bind(KEPT)
        .bind(WORKSPACES)
        .fetch_all(&mut **tx)
        .await?;
        let mut gone = 0;
        for (org, ws) in &found {
            hold(tx, &org.to_string(), &ws.to_string()).await?;
            gone += sqlx::query(
                "DELETE FROM query_live WHERE org_id = $1 AND workspace_id = $2 \
                   AND (compute_id, session_id, query_id) IN ( \
                     SELECT compute_id, session_id, query_id FROM query_live \
                     WHERE org_id = $1 AND workspace_id = $2 AND reported_by = 'compute' AND state <> 'ended' \
                       AND updated_at < now() - $3::interval LIMIT $4) \
                   AND updated_at < now() - $3::interval",
            )
            .bind(org)
            .bind(ws)
            .bind(KEPT)
            .bind(self.batch)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        }
        hold(tx, "", "").await?;
        // Rows found and none deleted: another transaction changed them, so the next run looks again.
        Ok(if gone == 0 { Step::Done } else { Step::More })
    }
}

/// Sets the holder whose rows the transaction may change.
async fn hold(tx: &mut CrossOrgTx, org: &str, ws: &str) -> Result<(), StoreError> {
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

impl Work for ReportExpire {
    fn name(&self) -> &'static str {
        "records.report_expire"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx))
    }
}
