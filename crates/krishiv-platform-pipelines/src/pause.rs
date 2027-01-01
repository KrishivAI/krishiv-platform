// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Pausing a pipeline and letting it run again.
//!
//! A paused pipeline starts no run, whoever or whatever asks. The run under way goes to its end; the one that waits is
//! cancelled, so that a resume starts nothing by itself.

use axum::{
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use krishiv_platform_api::{Caller, HttpError, audited::Attempt, idempotency, store_error};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode, PipelineUpdateId, PlatformId as _};
use uuid::Uuid;

use crate::{
    checks::sql_error,
    copies::CopyRow,
    deploy::subject_of,
    pipelines::{Pipelines, Row, Target, Which, by_id, denied, stored},
    record::By,
    routes::{PAUSE, RESUME},
    runs::{NOT_DEPLOYED, cancel_waiting},
    seams::Subject,
};

/// The class of a refusal of a run because the pipeline is paused.
pub const PAUSED: &str = "KRISHIV_PIPELINE_PAUSED";
/// The class of a refusal because the pipeline's new owner has not started it yet.
pub const AWAITING_OWNER: &str = "KRISHIV_PIPELINE_AWAITING_OWNER";

/// Refuses a run of a pipeline that is not to run.
pub(crate) fn may_start(row: &Row) -> Result<(), ApiError> {
    if row.copy.as_ref().is_some_and(CopyRow::is_over) {
        return Err(
            ApiError::new(ErrorCode::Conflict, "This copy is past its end date.")
                .with_hint("Extend it with `:extend`, then run it."),
        );
    }
    match row.engine_state.as_deref() {
        Some("paused") => Err(
            ApiError::new(ErrorCode::Conflict, "This pipeline is paused.")
                .with_class(PAUSED, None)
                .with_hint("Resume it, then run it."),
        ),
        Some("awaiting_owner") => Err(awaiting_owner()),
        _ => Ok(()),
    }
}

fn not_deployed() -> ApiError {
    ApiError::new(ErrorCode::Conflict, "This pipeline is not deployed.")
        .with_class(NOT_DEPLOYED, None)
        .with_hint("Deploy it first. A deployed pipeline can be paused and resumed.")
}

/// Whether the pipeline has a deployed version. A copy that came back paused has none until its next deploy. A deploy that
/// diverged before its last step was never live.
async fn has_version(tx: &mut TenantTx, pipeline: Uuid) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pipeline_versions WHERE pipeline_id = $1 \
         AND (state = 'live' OR (state = 'diverged' AND deploy_step = 5)))",
    )
    .bind(pipeline)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)
}

fn awaiting_owner() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "This pipeline has a new owner, who has not started it yet.",
    )
    .with_class(AWAITING_OWNER, None)
    .with_hint("Its owner resumes it: its runs use the owner's rights.")
}

impl Pipelines {
    /// Cancels the run of `subject` that has not started, with its job run, and answers which one that was. The
    /// pipeline's row is held.
    pub(crate) async fn cancel_unstarted(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        subject: &Subject,
    ) -> Result<Option<Uuid>, ApiError> {
        let waiting: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
            "SELECT id, job_run_id FROM updates \
             WHERE pipeline_id = $1 AND state IN ('queued', 'waiting') FOR UPDATE",
        )
        .bind(subject.pipeline_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
        let Some((id, job_run)) = waiting else {
            return Ok(None);
        };
        let working = self.working()?;
        cancel_waiting(tx, id).await?;
        if let Some(job_run) = job_run {
            working.queue.cancel(tx, caller, subject, job_run).await?;
        }
        Ok(Some(id))
    }

    /// Pauses a pipeline, or lets a paused one run again.
    pub(crate) async fn set_paused(
        &self,
        by: By,
        ws: Uuid,
        pipeline: &str,
        paused: bool,
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, pipeline).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = self
            .set_paused_in(
                attempt.tx(),
                &by,
                ws,
                pipeline,
                paused,
                reservation.as_ref(),
            )
            .await;
        let entry = if paused { &PAUSE } else { &RESUME };
        let answer = by.end(attempt, entry, target.object(), made).await?;
        Ok(answer.into_response())
    }

    /// A call that finds the state it asks for changes nothing and answers with the pipeline, so a repeat is safe.
    async fn set_paused_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        pipeline: &str,
        paused: bool,
        reservation: Option<&idempotency::Reservation>,
    ) -> Result<idempotency::StoredAnswer, ApiError> {
        let mut row = self
            .readable(tx, &by.caller, ws, pipeline, Which::LiveLocked)
            .await?;
        if !self.may(&by.caller, "write", ws, row.owner).await? {
            return Err(denied(if paused {
                "Pausing this pipeline needs the right to change it."
            } else {
                "Resuming this pipeline needs the right to change it."
            }));
        }
        let Some(state) = row.engine_state.clone() else {
            return Err(not_deployed());
        };
        // Whoever starts it lends it the owner's rights, so only the owner does that. A pause would hide the wait.
        if state == "awaiting_owner" && (paused || by.caller.principal_id != row.owner) {
            return Err(awaiting_owner());
        }
        let next = if paused { "paused" } else { "active" };
        if state != next {
            if !paused && !has_version(tx, row.id).await? {
                return Err(not_deployed());
            }
            let mut cancelled = None;
            if paused {
                let subject = subject_of(by.caller.org_id, ws, &row);
                cancelled = self
                    .cancel_unstarted(tx, &by.caller, &subject)
                    .await?
                    .map(|id| PipelineUpdateId::from_uuid(id).to_string());
            }
            sqlx::query("UPDATE pipelines SET engine_state = $2, updated_at = now() WHERE id = $1")
                .bind(row.id)
                .bind(next)
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
            if !paused {
                // A person's start: what failed before no longer counts.
                sqlx::query(
            "UPDATE pipeline_leases SET failed_class = NULL, failed_at = NULL, restarts = '{}', \
             failures_from = clock_timestamp() WHERE pipeline_id = $1",
        )
        .bind(row.id)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
            }
            let mut details = vec![("before", state.as_str())];
            if let Some(cancelled) = &cancelled {
                details.push(("cancelled", cancelled));
            }
            let entry = if paused { &PAUSE } else { &RESUME };
            by.pipeline(tx, entry, (row.id, &row.name), &[], &details)
                .await?;
            row = by_id(tx, row.id).await?;
        }
        let answer = stored(StatusCode::OK, &row.answer()?, ws, false)?;
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }
}
