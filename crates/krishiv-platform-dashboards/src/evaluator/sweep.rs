// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Removes the evaluations older than 30 days and the alerts' events that closed 30 days ago. An alert's newest 1,000
//! evaluations are kept to by each evaluation it records.

use std::fmt;
use std::sync::{Mutex, PoisonError};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use uuid::Uuid;

/// The workspaces of one step.
const PAGE: i64 = 100;

/// The housekeeping work that removes old evaluations and events.
pub struct EvaluationSweep {
    store: Store,
    /// The last workspace of the step before; a new process starts again from the first.
    after: Mutex<(Uuid, Uuid)>,
}

impl fmt::Debug for EvaluationSweep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EvaluationSweep").finish_non_exhaustive()
    }
}

impl EvaluationSweep {
    /// The sweep over `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self {
            store,
            after: Mutex::new((Uuid::nil(), Uuid::nil())),
        }
    }

    fn move_to(&self, at: (Uuid, Uuid)) {
        *self.after.lock().unwrap_or_else(PoisonError::into_inner) = at;
    }
}

impl Work for EvaluationSweep {
    fn name(&self) -> &'static str {
        "dashboards.evaluation_sweep"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(6)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let after = *self.after.lock().unwrap_or_else(PoisonError::into_inner);
            let page: Vec<(Uuid, Uuid)> = sqlx::query_as(
                "SELECT DISTINCT org_id, workspace_id FROM alert_states \
                 WHERE (org_id, workspace_id) > ($1, $2) ORDER BY org_id, workspace_id LIMIT $3",
            )
            .bind(after.0)
            .bind(after.1)
            .bind(PAGE)
            .fetch_all(&mut **tx)
            .await?;
            for &(org, ws) in &page {
                let mut tx = self.store.workspace(org, ws).await?;
                sqlx::query(
                    "DELETE FROM alert_evaluations \
                     WHERE org_id = $1 AND workspace_id = $2 AND ended_at < now() - interval '30 days'",
                )
                .bind(org)
                .bind(ws)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "DELETE FROM alert_events WHERE org_id = $1 AND workspace_id = $2 AND kind = 'chart' \
                       AND resolved_at < now() - interval '30 days'",
                )
                .bind(org)
                .bind(ws)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                self.move_to((org, ws));
            }
            if i64::try_from(page.len()).is_ok_and(|n| n == PAGE) {
                return Ok(Step::More);
            }
            self.move_to((Uuid::nil(), Uuid::nil()));
            Ok(Step::Done)
        })
    }
}
