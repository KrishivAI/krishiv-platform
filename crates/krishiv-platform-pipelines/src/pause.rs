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
use krishiv_platform_api::{HttpError, audited::Attempt, idempotency, store_error};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode, PipelineUpdateId, PlatformId as _};
use sqlx::Row as _;
use uuid::Uuid;

use crate::{
    checks::sql_error,
    deploy::subject_of,
    pipelines::{Pipelines, Row, Target, Which, by_id, denied, stored},
    record::By,
    routes::{PAUSE, RESUME},
    runs::{NOT_DEPLOYED, cancel_waiting},
};

/// The class of a refusal of a run because the pipeline is paused.
pub const PAUSED: &str = "KRISHIV_PIPELINE_PAUSED";
/// The class of a refusal because the pipeline's new owner has not started it yet.
pub const AWAITING_OWNER: &str = "KRISHIV_PIPELINE_AWAITING_OWNER";

/// Refuses a run of a pipeline that is not to run.
pub(crate) fn may_start(row: &Row) -> Result<(), ApiError> {
    if row.waits_for_owner() {
        return Err(awaiting_owner());
    }
    match row.engine_state.as_deref() {
        Some("paused") => Err(
            ApiError::new(ErrorCode::Conflict, "This pipeline is paused.")
                .with_class(PAUSED, None)
                .with_hint("Resume it, then run it."),
        ),
        _ => Ok(()),
    }
}

pub(crate) fn awaiting_owner() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "This pipeline has a new owner, who has not started it yet.",
    )
    .with_class(AWAITING_OWNER, None)
    .with_hint("Its owner resumes it, or deploys it when it was never deployed: it uses the owner's rights.")
}

impl Pipelines {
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
            return Err(
                ApiError::new(ErrorCode::Conflict, "This pipeline is not deployed.")
                    .with_class(NOT_DEPLOYED, None)
                    .with_hint("Deploy it first. A deployed pipeline can be paused and resumed."),
            );
        };
        // Whoever starts it lends it the owner's rights, so only the owner does that. A pause would hide the wait.
        let waits = row.waits_for_owner();
        if waits && (paused || by.caller.principal_id != row.owner) {
            return Err(awaiting_owner());
        }
        let next = if paused { "paused" } else { "active" };
        if state != next || waits {
            let mut cancelled = None;
            // A run that waits since before a change of owner was asked for in the name of the one before.
            if paused || waits {
                let waiting = sqlx::query(
                    "SELECT id, job_run_id FROM updates \
                     WHERE pipeline_id = $1 AND state IN ('queued', 'waiting') FOR UPDATE",
                )
                .bind(row.id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(sql_error)?;
                if let Some(run) = waiting {
                    let id: Uuid = run.try_get("id").map_err(sql_error)?;
                    let job_run: Option<Uuid> = run.try_get("job_run_id").map_err(sql_error)?;
                    let working = self.working()?;
                    cancel_waiting(tx, (by.caller.org_id, ws, id)).await?;
                    let subject = subject_of(by.caller.org_id, ws, &row);
                    if let Some(job_run) = job_run {
                        working
                            .queue
                            .cancel(tx, &by.caller, &subject, job_run)
                            .await?;
                    }
                    cancelled = Some(PipelineUpdateId::from_uuid(id).to_string());
                }
            }
            sqlx::query(
                "UPDATE pipelines SET engine_state = $2, owner_unasked = false, updated_at = now() WHERE id = $1",
            )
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
            let before = if waits { "awaiting_owner" } else { &state };
            let mut details = vec![("before", before)];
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
