// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The lease of a continuous pipeline: at most one supervisor carries it on.
//!
//! Each claim raises the epoch, and every write about the pipeline's run checks the owner, the epoch and that the
//! lease did not expire, so a supervisor that was replaced writes nothing. The lease protects what this database
//! says. What the engine's run may commit is protected by the pipeline's writer token, which a claim does not touch:
//! a supervisor that finds the run at work takes it over as it is.

use krishiv_platform_api::store_error;
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::{ApiError, OrgId, PlatformId as _, WorkspaceId};
use sqlx::Row as _;
use uuid::Uuid;

use crate::{checks::sql_error, seams::PipelineLease};

/// How long a lease lasts from its claim or its last renewal.
pub(crate) const LASTS_SECS: f64 = 30.0;

/// Claims the lease of `pipeline` for `owner`, unless another supervisor holds it.
pub(crate) async fn claim(
    store: &Store,
    (org, ws, pipeline): (OrgId, WorkspaceId, Uuid),
    owner: Uuid,
) -> Result<Option<PipelineLease>, ApiError> {
    let mut tx = store
        .workspace(org.as_uuid(), ws.as_uuid())
        .await
        .map_err(store_error)?;
    // The pipeline's row first, as in every step: the new row's foreign key would lock it after the lease.
    let there = sqlx::query("SELECT 1 FROM pipelines WHERE id = $1 FOR UPDATE")
        .bind(pipeline)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?;
    if there.is_none() {
        return Ok(None);
    }
    sqlx::query(
        "INSERT INTO pipeline_leases (org_id, workspace_id, pipeline_id) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
    )
    .bind(org.as_uuid())
    .bind(ws.as_uuid())
    .bind(pipeline)
    .execute(&mut *tx)
    .await
    .map_err(sql_error)?;
    let epoch: Option<i64> = sqlx::query_scalar(
        "UPDATE pipeline_leases SET lease_owner = $2, lease_epoch = lease_epoch + 1, \
         lease_expires_at = clock_timestamp() + make_interval(secs => $3) WHERE pipeline_id = $1 \
         AND (lease_expires_at IS NULL OR lease_expires_at <= clock_timestamp()) RETURNING lease_epoch",
    )
    .bind(pipeline)
    .bind(owner)
    .bind(LASTS_SECS)
    .fetch_optional(&mut *tx)
    .await
    .map_err(sql_error)?;
    tx.commit().await.map_err(store_error)?;
    Ok(epoch.map(|epoch| PipelineLease {
        org,
        ws,
        pipeline,
        owner,
        epoch,
    }))
}

/// Makes `lease` last longer. `false` when it expired or another supervisor has it: it cannot be had back.
///
/// It holds only the lease's row, so a step that waits for the engine does not keep it from being renewed.
pub(crate) async fn renew(store: &Store, lease: &PipelineLease) -> Result<bool, ApiError> {
    let mut tx = store
        .workspace(lease.org.as_uuid(), lease.ws.as_uuid())
        .await
        .map_err(store_error)?;
    let done = sqlx::query(
        "UPDATE pipeline_leases SET lease_expires_at = clock_timestamp() + make_interval(secs => $4) \
         WHERE pipeline_id = $1 AND lease_owner = $2 AND lease_epoch = $3 AND lease_expires_at > clock_timestamp()",
    )
    .bind(lease.pipeline)
    .bind(lease.owner)
    .bind(lease.epoch)
    .bind(LASTS_SECS)
    .execute(&mut *tx)
    .await
    .map_err(sql_error)?;
    tx.commit().await.map_err(store_error)?;
    Ok(done.rows_affected() == 1)
}

/// Lets go of `lease`, so that the pipeline can be claimed at once. Nothing where another supervisor has it.
pub(crate) async fn release(store: &Store, lease: &PipelineLease) -> Result<(), ApiError> {
    let mut tx = store
        .workspace(lease.org.as_uuid(), lease.ws.as_uuid())
        .await
        .map_err(store_error)?;
    sqlx::query(
        "UPDATE pipeline_leases SET lease_owner = NULL, lease_expires_at = NULL \
         WHERE pipeline_id = $1 AND lease_owner = $2 AND lease_epoch = $3",
    )
    .bind(lease.pipeline)
    .bind(lease.owner)
    .bind(lease.epoch)
    .execute(&mut *tx)
    .await
    .map_err(sql_error)?;
    tx.commit().await.map_err(store_error)
}

/// Holds the row of `lease` until `tx` ends and says whether it is still in force. `tx` holds the pipeline already.
pub(crate) async fn held(tx: &mut TenantTx, lease: &PipelineLease) -> Result<bool, ApiError> {
    // Two statements: the clock is read after the wait for the row, not before.
    let row = sqlx::query(
        "SELECT lease_owner, lease_epoch FROM pipeline_leases WHERE pipeline_id = $1 FOR UPDATE",
    )
    .bind(lease.pipeline)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    let Some(row) = row else { return Ok(false) };
    let owner: Option<Uuid> = row.try_get("lease_owner").map_err(sql_error)?;
    let epoch: i64 = row.try_get("lease_epoch").map_err(sql_error)?;
    if owner != Some(lease.owner) || epoch != lease.epoch {
        return Ok(false);
    }
    sqlx::query_scalar(
        "SELECT lease_expires_at > clock_timestamp() FROM pipeline_leases WHERE pipeline_id = $1",
    )
    .bind(lease.pipeline)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)
}
