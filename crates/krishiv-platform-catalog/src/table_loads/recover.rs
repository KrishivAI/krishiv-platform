// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The end of loads that a stopped process left open. One process runs a workspace's loads (their files are on its
//! own disk), so at its start every open load is one that nobody runs. That holds with one platform process per
//! database, and only a start with loads turned on ends them: with loads turned off they stay open.

use krishiv_platform_api::new_support_id;
use krishiv_platform_api::operation::{self, Scope};
use krishiv_platform_store::StoreError;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, PlatformId, TableId};
use serde_json::Value;
use uuid::Uuid;

use crate::iceberg::routes::IcebergState;
use crate::iceberg::store;
use crate::table_loads::KIND;
use crate::table_loads::run::{self, Done, STOPPED_CLASS, unknown};
use crate::table_loads::runner::LoadRunner;
use crate::table_loads::table::{self, Loaded, Look, Made, api_error};

/// Why the start's recovery stopped.
#[derive(Debug, thiserror::Error)]
pub enum RecoverError {
    /// A transaction could not begin or commit.
    #[error("table loads: {0}")]
    Transaction(#[from] StoreError),
    /// The query failed.
    #[error("table loads: {0}")]
    Store(#[from] sqlx::Error),
    /// A load could not be looked at or ended.
    #[error("table loads: an operation: {}", .0.message())]
    Operation(ApiError),
}

/// Ends every open load; answers how many. Call it once at the start, before the routes are served.
///
/// # Errors
/// [`RecoverError`]; what is ended by then stays ended, and the next start goes on.
pub async fn recover(state: &IcebergState, runner: &dyn LoadRunner) -> Result<u64, RecoverError> {
    let mut tx = state.store.cross_organization().await?;
    let open: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT org_id, workspace_id, id FROM operations \
         WHERE kind = $1 AND state IN ('pending', 'running') ORDER BY org_id, workspace_id, id",
    )
    .bind(KIND)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut ended = 0;
    for (org_id, workspace_id, id) in open {
        let of = (org_id, workspace_id);
        let submitted = runner
            .was_submitted(org_id, workspace_id, id)
            .await
            .map_err(RecoverError::Operation)?;
        let support_id = new_support_id().to_string();
        let end = judge(state, of, id, submitted, &support_id).await;
        run::end(state, of, id, end, &support_id)
            .await
            .map_err(RecoverError::Operation)?;
        ended += 1;
    }
    Ok(ended)
}

/// The end of a load whose run is gone, from its progress and its table. `submitted`: the engine may have it.
pub(super) async fn judge(
    state: &IcebergState,
    of: (Uuid, Uuid),
    operation_id: Uuid,
    submitted: bool,
    support_id: &str,
) -> Result<Done, ApiError> {
    let mut tx = state
        .store
        .workspace(of.0, of.1)
        .await
        .map_err(|e| api_error(e.into()))?;
    let id = OperationId::from_uuid(operation_id);
    let operation = operation::get(&mut tx, Scope::Workspace(of.1), id).await?;
    tx.rollback().await.map_err(|e| api_error(e.into()))?;
    let progress = operation.progress.unwrap_or_default();
    let Some(table) = progress
        .get("table")
        .and_then(Value::as_str)
        .and_then(|t| t.parse::<TableId>().ok())
        .map(|t| t.as_uuid())
    else {
        return Err(stopped());
    };
    let done = Done {
        table: Some(table),
        rows: None,
    };
    let creating = progress.get("step").and_then(Value::as_str) == Some("create_table");
    let after = if creating {
        // A table the engine may still write to stays, as in the load's own run.
        if !submitted {
            let names = progress
                .get("names")
                .and_then(|n| serde_json::from_value::<[String; 3]>(n.clone()).ok());
            remove_empty(state, of, table, names, support_id).await?;
        }
        Some(0)
    } else {
        progress.get("after_sequence").and_then(Value::as_i64)
    };
    if !submitted {
        return Err(stopped());
    }
    match table::look(state, of, table, &operation_id.to_string(), after).await {
        Look::Here => Ok(done),
        // The engine may still be at it.
        Look::Absent | Look::Unsure => {
            Err(unknown(Cause::new("the platform stopped during the load")))
        }
    }
}

/// Removes the table a `create` made when it is as the create left it, under the `names` the create gave it: one that
/// somebody renamed or moved is theirs now and stays. A create that stopped before its first commit
/// left only a stage, which may have a file nobody recorded: it is left to expire
/// ([`store::STAGE_SECONDS`]), and holds the name until then.
async fn remove_empty(
    state: &IcebergState,
    of: (Uuid, Uuid),
    table: Uuid,
    names: Option<[String; 3]>,
    support_id: &str,
) -> Result<(), ApiError> {
    let Some(metadata) = table::untouched(state, of, table)
        .await
        .map_err(api_error)?
    else {
        return Ok(());
    };
    let mut tx = state
        .store
        .workspace(of.0, of.1)
        .await
        .map_err(|e| api_error(e.into()))?;
    let found = store::committable(&mut tx, table)
        .await
        .map_err(|e| api_error(e.into()))?;
    tx.rollback().await.map_err(|e| api_error(e.into()))?;
    let Some((row, [catalog, schema])) = found else {
        return Ok(());
    };
    let now = [catalog, schema, row.name];
    if names.as_ref() != Some(&now) {
        return Ok(());
    }
    let made = Made {
        table: Loaded {
            id: table,
            names: now,
        },
        metadata,
    };
    match run::drop_made(state, of, &made, support_id).await {
        Some(_) => Ok(()),
        None => Err(left_empty()),
    }
}

/// The end of a create whose empty table could not be removed: the caller has to know that it is there.
fn left_empty() -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "The platform stopped during the load. Nothing was written, but the empty table it made could not be \
         removed. Drop the table before you load the file again.",
    )
    .with_class(STOPPED_CLASS, None)
}

fn stopped() -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "The platform stopped during the load. Nothing was written; load the file again.",
    )
    .with_class(STOPPED_CLASS, None)
}
