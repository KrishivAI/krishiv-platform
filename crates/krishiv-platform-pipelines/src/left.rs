// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Runs whose job run is over and that nothing carries on any more.
//!
//! A job run can end without its task having run: it is cancelled while it waits, or no task runner takes it before
//! its timeout. Its pipeline run would stay as it is, and later requests would join it.

use krishiv_platform_api::store_error;
use krishiv_platform_store::restore;
use krishiv_platform_types::ApiError;
use uuid::Uuid;

use crate::{
    advance::{Ending, Progress, RUN_FAILED},
    checks::sql_error,
    pipelines::Pipelines,
    seams::Queue,
};

/// What [`Pipelines::end_left_runs`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Left {
    /// Runs it ended.
    pub ended: u32,
    /// Job runs whose run it could not carry on, by why; the next pass tries them again.
    pub skipped: Vec<(Uuid, String)>,
}

impl Pipelines {
    /// Ends every run whose job run is over. One that has started is asked to stop and carried one step on, so it ends
    /// after a few passes.
    ///
    /// A run that cannot be ended does not keep the others from it. While the install is held after a restore it ends
    /// none: the engine may be the one another install uses.
    ///
    /// # Errors
    /// The database cannot be asked which runs there are.
    pub async fn end_left_runs(&self) -> Result<Left, ApiError> {
        let mut left = Left::default();
        let Ok(working) = self.working() else {
            return Ok(left);
        };
        let mut tx = self.store.cross_organization().await.map_err(store_error)?;
        if restore::held(&mut tx).await.map_err(store_error)? {
            tx.rollback().await.map_err(store_error)?;
            return Ok(left);
        }
        let open: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "SELECT org_id, workspace_id, job_run_id FROM updates WHERE ended_at IS NULL \
             ORDER BY org_id, workspace_id, queued_at",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)?;
        for (org, ws, job_run) in open {
            match self.end_left(&*working.queue, org, ws, job_run).await {
                Ok(true) => left.ended += 1,
                Ok(false) => {}
                Err(e) => left.skipped.push((job_run, e.message().to_owned())),
            }
        }
        Ok(left)
    }

    /// Whether the run of `job_run` was left and is over now.
    async fn end_left(
        &self,
        queue: &dyn Queue,
        org: Uuid,
        ws: Uuid,
        job_run: Uuid,
    ) -> Result<bool, ApiError> {
        let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
        let end = queue.ended(&mut tx, job_run).await?;
        tx.commit().await.map_err(store_error)?;
        let Some(end) = end else {
            return Ok(false);
        };
        let ending = if end.cancelled {
            Ending::CANCELLED
        } else {
            Ending::failed(
                end.class.as_deref().unwrap_or(RUN_FAILED),
                end.message
                    .as_deref()
                    .unwrap_or("The run's job ended before the run did."),
                true,
            )
        };
        if self.give_up(org, ws, job_run, &ending).await? {
            return Ok(true);
        }
        let progress = self.advance(org, ws, job_run).await?;
        Ok(matches!(progress, Progress::Over { .. }))
    }
}
