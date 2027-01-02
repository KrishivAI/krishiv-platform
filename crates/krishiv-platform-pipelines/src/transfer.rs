// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Giving a pipeline to another owner.
//!
//! Its runs use the owner's rights, so a deployed pipeline starts none until the new owner has resumed it: nobody's
//! rights are lent by somebody else's call. Until then nobody else deploys it either, and one that was never deployed
//! waits for a deploy by its new owner. The same holds when a deactivated person's pipelines are given to another
//! ([`crate::OWNED_KINDS`]): that waits for nothing, so the runs of the owner before are stopped.

use axum::{
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use krishiv_platform_api::{HttpError, audited::Attempt, idempotency, store_error};
use krishiv_platform_store::{SessionLock, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::{
    api::TransferPipeline,
    asks,
    checks::{bad_field, object_body, principal, principal_uuid, sql_error},
    deploy::subject_of,
    measure::MEASURED_WITHIN,
    pipelines::{Pipelines, Row, Target, Which, by_id, denied, not_by_project, stored},
    record::By,
    routes::TRANSFER,
    runs::RUN_ACTIVE,
    seams::Subject,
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
        let mut held = None;
        let made = self
            .transfer_in(
                attempt.tx(),
                &by,
                ws,
                (pipeline, &to.owner),
                reservation.as_ref(),
                &mut held,
            )
            .await;
        let ended = by.end(attempt, &TRANSFER, target.object(), made).await;
        if let Some(lock) = held {
            lock.release().await;
        }
        Ok(ended?.into_response())
    }

    /// The owner it has already changes nothing and is answered with the pipeline, so a repeat is safe. The deploy lock
    /// is left in `held` until the transfer is committed: a deploy uses the rights of the owner that it began with.
    async fn transfer_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        (pipeline, to): (&str, &str),
        reservation: Option<&idempotency::Reservation>,
        held: &mut Option<SessionLock>,
    ) -> Result<idempotency::StoredAnswer, ApiError> {
        // The owner's row before the pipeline's, as a deactivation takes them.
        let owner = new_owner(tx, ws, to).await?;
        let mut row = self
            .readable(tx, &by.caller, ws, pipeline, Which::LiveLocked)
            .await?;
        // Not its owner either: that would push the pipeline, and what it runs, on somebody else.
        if !self.manages(&by.caller, ws).await? {
            return Err(denied(
                "Giving this pipeline to another owner needs MANAGE on the workspace.",
            ));
        }
        not_by_project(&row)?;
        let Some(owner) = owner else {
            return Err(bad_field(
                "owner",
                "must be an active person of this workspace or an active service principal of the organization",
            ));
        };
        if owner != row.owner {
            *held = Some(self.free_of_deploys(row.id).await?);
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
            if let Some(hint) = self
                .may_write(tx, &subject_of(by.caller.org_id, ws, &row), &row)
                .await?
            {
                return Err(ApiError::new(
                    ErrorCode::Conflict,
                    "An earlier run of this pipeline may still write.",
                )
                .with_class(RUN_ACTIVE, None)
                .with_hint(hint));
            }
            // Its checks read with the owner's rights. Those that nobody measures hold nothing back for ever.
            let measured: bool = sqlx::query_scalar(
                "SELECT NOT EXISTS (SELECT 1 FROM updates WHERE pipeline_id = $1 AND checks_state = 'pending' \
                 AND ended_at > now() - $2 * interval '1 second')",
            )
            .bind(row.id)
            .bind(MEASURED_WITHIN.as_secs_f64())
            .fetch_one(&mut **tx)
            .await
            .map_err(sql_error)?;
            if !measured {
                return Err(ApiError::new(
                    ErrorCode::Conflict,
                    "The checks of this pipeline's last run are still being measured.",
                )
                .with_class(RUN_ACTIVE, None)
                .with_hint("Transfer the pipeline when they are done, at most ten minutes after the end of the run."));
            }
            sqlx::query(
                "UPDATE pipelines SET owner_principal = $2, version = version + 1, updated_at = now(), \
                 owner_unasked = engine_state IS NULL, \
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

    /// Whether an earlier run of the pipeline `row` may still write with somebody's rights, and then what settles it. The
    /// pipeline's next run settles it, but nobody can run the pipeline of an owner who may not act. There it is enough
    /// that whoever the earlier run works for may not act either, or that its compute is stopped.
    async fn may_write(
        &self,
        tx: &mut TenantTx,
        subject: &Subject,
        row: &Row,
    ) -> Result<Option<&'static str>, ApiError> {
        if !asks::blocked(tx, row.id, Uuid::nil()).await? {
            return Ok(None);
        }
        if row.owner_acts {
            return Ok(Some(
                "Stop or restart the compute of that run, run the pipeline once, then transfer it.",
            ));
        }
        let refused = Some("Stop or restart the compute of that run, then transfer the pipeline.");
        let writers = asks::writers(tx, row.id).await?;
        if writers.is_empty() {
            return Ok(None);
        }
        // After a restore, the compute that the database names may be another one than the engine that got the ask.
        if asks::unproven(tx, row.id).await? {
            return Ok(refused);
        }
        for generation in writers {
            let Some(generation) = generation else {
                return Ok(refused);
            };
            if !self.working()?.runs.is_stopped(subject, generation).await? {
                return Ok(refused);
            }
        }
        Ok(None)
    }
}

/// The principal `to` names, held until the transaction ends, when a pipeline of the workspace may run as it. An agent
/// may own none, as no work runs as one.
async fn new_owner(tx: &mut TenantTx, ws: Uuid, to: &str) -> Result<Option<Uuid>, ApiError> {
    let Some(id) = principal_uuid(to) else {
        return Ok(None);
    };
    let kind: Option<String> = sqlx::query_scalar(
        "SELECT kind FROM principals WHERE id = $1 AND state = 'active' AND kind IN ('person', 'service') FOR SHARE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    if kind.as_deref() == Some("person") && !held_member(tx, ws, id).await? {
        return Ok(None);
    }
    // `usr_` of a service principal's id names nobody.
    Ok(kind
        .filter(|kind| principal(id, Some(kind), None).id == to)
        .map(|_| id))
}

/// Whether `person` is a member of the workspace, itself or by a team, held until the transaction ends.
async fn held_member(tx: &mut TenantTx, ws: Uuid, person: Uuid) -> Result<bool, ApiError> {
    // A team's row before its memberships, as its delete takes them. Every change of a team's members takes that row.
    let teams: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM principals WHERE id IN (SELECT member_id FROM workspace_memberships_of($1, $2)) \
         AND id <> $2 ORDER BY id FOR SHARE",
    )
    .bind(ws)
    .bind(person)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    // Read again: who is in a team may have changed while its row was waited for.
    let members: Vec<Uuid> = sqlx::query_scalar(
        "SELECT principal_id FROM workspace_members WHERE workspace_id = $1 \
         AND principal_id IN (SELECT member_id FROM workspace_memberships_of($1, $2)) \
         AND (principal_id = $2 OR principal_id = ANY($3)) ORDER BY principal_id FOR SHARE",
    )
    .bind(ws)
    .bind(person)
    .bind(&teams)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(!members.is_empty())
}
