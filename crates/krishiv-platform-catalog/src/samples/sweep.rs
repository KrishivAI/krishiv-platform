// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sweep of installs a stopped `platformd` left `installing` (AO1-5): their run is gone, so the row would
//! answer every later click with an operation that never ends. Each such row becomes `failed` and its operation
//! `failed` with [`FAILED_CLASS`], in one transaction under the install's lock ([`record::lock`]); the next click
//! then removes what the row names (every object the run made, which it named as it made them) and installs again.
//!
//! It is meant to run once at start, before the route is served, with `idle_micros` 0 (phase 1 runs one
//! `platformd`, so no other process can be running an install then); `platformd serve` calls it so before it
//! mounts the route. With more than one process, a caller passes an idle time longer than one table's copy (a running
//! install touches its row at every table); a run swept by mistake ends with a notice line, as its row and
//! operation are already ended, and what it made is named for the retry's removal. A run whose own ending
//! transaction keeps failing (the route retries it) also leaves its row for this sweep.

use krishiv_platform_api::audited::record_operation_end;
use krishiv_platform_api::new_support_id;
use krishiv_platform_api::operation::{self, Outcome, Scope};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, PlatformId};
use uuid::Uuid;

use crate::samples::record::{self, FAILED_CLASS, State};
use crate::samples::route::failure;

/// Why a sweep stopped. Rows ended before it stay ended.
#[derive(Debug, thiserror::Error)]
pub enum SweepError {
    /// A transaction could not begin or commit.
    #[error("sample sweep: {0}")]
    Transaction(#[from] StoreError),
    /// A query failed.
    #[error("sample sweep: {0}")]
    Store(#[from] sqlx::Error),
    /// An operation could not be ended.
    #[error("sample sweep: an operation: {}", .0.message())]
    Operation(ApiError),
}

/// What a sweep ended.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Swept {
    /// `(workspace, operation)` of each install made `failed`.
    pub installs: Vec<(Uuid, Uuid)>,
}

/// Makes `failed` every install `installing` whose row has not changed for `idle_micros`, with its operation.
///
/// # Errors
/// [`SweepError`] on the first failure.
pub async fn sweep(store: &Store, idle_micros: i64) -> Result<Swept, SweepError> {
    let mut tx = store.cross_organization().await?;
    let stale: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT org_id, workspace_id, operation_id FROM sample_installs \
         WHERE state = 'installing' AND updated_at <= now() - $1 * interval '1 microsecond' \
         ORDER BY org_id, workspace_id",
    )
    .bind(idle_micros)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    let mut swept = Swept::default();
    for (org_id, workspace_id, operation_id) in stale {
        if end(store, org_id, workspace_id, operation_id).await? {
            swept.installs.push((workspace_id, operation_id));
        }
    }
    Ok(swept)
}

/// Ends one install if it is still `installing` under `operation_id`; `false` when a click or its run moved it.
async fn end(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    operation_id: Uuid,
) -> Result<bool, SweepError> {
    let mut tx = store.workspace(org_id, workspace_id).await?;
    let found = record::lock(&mut tx, workspace_id).await?;
    let still =
        found.is_some_and(|r| r.state == State::Installing && r.operation_id == operation_id);
    if !still {
        tx.rollback().await?;
        return Ok(false);
    }
    record::finish(&mut tx, workspace_id, operation_id, Err(FAILED_CLASS)).await?;
    let scope = Scope::Workspace(workspace_id);
    let id = OperationId::from_uuid(operation_id);
    // A finished operation is removed after 7 days; the row outlives it.
    let open = match operation::get(&mut tx, scope, id).await {
        Ok(current) => !current.state.is_finished(),
        Err(e) if e.code() == ErrorCode::NotFound => false,
        Err(e) => return Err(SweepError::Operation(e)),
    };
    if open {
        let support_id = new_support_id().to_string();
        let outcome = Outcome::Failed(failure(FAILED_CLASS, &support_id));
        let ended = operation::finish(&mut tx, scope, id, &outcome)
            .await
            .map_err(SweepError::Operation)?;
        record_operation_end(&mut tx, scope, &ended, &outcome, None)
            .await
            .map_err(SweepError::Operation)?;
    }
    tx.commit().await?;
    Ok(true)
}
