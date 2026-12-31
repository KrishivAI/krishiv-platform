// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Giving a pipeline to another owner.
//!
//! Its runs use the owner's rights, so a deployed pipeline starts none until the new owner has resumed it: nobody's
//! rights are lent by somebody else's call. The same holds when a deactivated person's pipelines are given to another
//! ([`crate::OWNED_KINDS`]).

use axum::{
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use krishiv_platform_api::{HttpError, audited::Attempt, idempotency, store_error};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::{
    api::TransferPipeline,
    checks::{bad_field, object_body, principal, principal_uuid, sql_error},
    pipelines::{Pipelines, Target, Which, by_id, denied, not_by_project, stored},
    record::By,
    routes::TRANSFER,
    runs::RUN_ACTIVE,
};

impl Pipelines {
    /// Gives a pipeline to the owner that `body` names.
    pub(crate) async fn transfer(
        &self,
        by: By,
        ws: Uuid,
        pipeline: &str,
        body: &[u8],
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let to: TransferPipeline = object_body(body, "a new owner")?;
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, pipeline).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = self
            .transfer_in(
                attempt.tx(),
                &by,
                ws,
                pipeline,
                &to.owner,
                reservation.as_ref(),
            )
            .await;
        let answer = by.end(attempt, &TRANSFER, target.object(), made).await?;
        Ok(answer.into_response())
    }

    /// The owner it has already changes nothing and is answered with the pipeline, so a repeat is safe.
    async fn transfer_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        pipeline: &str,
        to: &str,
        reservation: Option<&idempotency::Reservation>,
    ) -> Result<idempotency::StoredAnswer, ApiError> {
        // The owner's row before the pipeline's, as a deactivation takes them.
        let owner = new_owner(tx, ws, to).await?;
        let mut row = self
            .readable(tx, &by.caller, ws, pipeline, Which::LiveLocked)
            .await?;
        // Not its owner either: that would push the pipeline, and what it runs, on somebody else.
        if !self.holds(&by.caller, "manage", ws).await? {
            return Err(denied(
                "Giving this pipeline to another owner needs MANAGE on the workspace.",
            ));
        }
        not_by_project(&row)?;
        let Some(owner) = owner else {
            return Err(bad_field(
                "owner",
                "must be an active person or service principal of this workspace",
            ));
        };
        if owner != row.owner {
            // A run starts under the lock of this row, so none can start before the transfer is committed.
            let runs: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM updates WHERE pipeline_id = $1 AND ended_at IS NULL)",
            )
            .bind(row.id)
            .fetch_one(&mut **tx)
            .await
            .map_err(sql_error)?;
            if runs {
                return Err(ApiError::new(
                    ErrorCode::Conflict,
                    "This pipeline has a run that is not over.",
                )
                .with_class(RUN_ACTIVE, None)
                .with_hint("Stop the run, or wait for its end, then transfer the pipeline."));
            }
            sqlx::query(
                "UPDATE pipelines SET owner_principal = $2, version = version + 1, updated_at = now(), \
                 engine_state = CASE WHEN engine_state IS NOT NULL THEN 'awaiting_owner' END WHERE id = $1",
            )
            .bind(row.id)
            .bind(owner)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
            let before = principal(row.owner, row.owner_kind.as_deref(), None).id;
            let details = [("before", before.as_str()), ("after", to)];
            by.pipeline(tx, &TRANSFER, (row.id, &row.name), &[], &details)
                .await?;
            row = by_id(tx, row.id).await?;
        }
        let answer = stored(StatusCode::OK, &row.answer()?, ws, false)?;
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }
}

/// The principal `to` names, held until the transaction ends, when a pipeline of the workspace may run as it. An agent
/// may own none, as no work runs as one.
async fn new_owner(tx: &mut TenantTx, ws: Uuid, to: &str) -> Result<Option<Uuid>, ApiError> {
    let Some(id) = principal_uuid(to) else {
        return Ok(None);
    };
    let kind: Option<String> = sqlx::query_scalar(
        "SELECT p.kind FROM principals p WHERE p.id = $2 AND p.state = 'active' AND (p.kind = 'service' \
         OR (p.kind = 'person' AND EXISTS (SELECT FROM workspace_memberships_of($1, $2)))) FOR SHARE OF p",
    )
    .bind(ws)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    // `usr_` of a service principal's id names nobody.
    Ok(kind
        .filter(|kind| principal(id, Some(kind), None).id == to)
        .map(|_| id))
}
