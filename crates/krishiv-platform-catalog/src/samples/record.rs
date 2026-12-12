// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The workspace's row of `sample_installs` (store migration `sample_installs`): one a workspace, so a second
//! `samples:install` finds the first one's state and never makes a second copy. The route reads and claims it
//! under a transaction lock of the workspace's install ([`lock`]), so two first clicks at once make one operation;
//! the install's run writes how it ended ([`finish`]), with what it made, which a retry after a failure removes
//! before it installs again ([`crate::samples::remove`]).

use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::samples::install::Installed;

/// The class a failed install records and its operation's error carries.
pub const FAILED_CLASS: &str = "KRISHIV_SAMPLE_INSTALL_FAILED";

/// The class of an install refused or failed because the workspace has another catalog named `samples`.
pub const CATALOG_TAKEN_CLASS: &str = "KRISHIV_SAMPLE_CATALOG_TAKEN";

/// The class of an install that failed because a person's own object inside the sample's catalog holds one of its
/// names: a schema `tpch` the install did not make, or a table of the sample's name in its schema. A `conflict`,
/// as [`CATALOG_TAKEN_CLASS`] is: loading again cannot get past it.
pub const NAME_TAKEN_CLASS: &str = "KRISHIV_SAMPLE_NAME_TAKEN";

/// Where the workspace's install is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Its operation runs.
    Installing,
    /// Done.
    Installed,
    /// Stopped; a new click retries.
    Failed,
}

/// The workspace's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Its state.
    pub state: State,
    /// The operation of the last install.
    pub operation_id: Uuid,
    /// What the install made, as far as it got; `None` before the catalog was made.
    pub made: Option<Installed>,
}

/// Takes the transaction's lock on the workspace's install and reads its row, `None` when there is none.
///
/// The lock is an advisory one on the workspace (no row exists to lock before the first install); it ends with
/// the transaction.
///
/// # Errors
/// The store failed, or the row has a state the migration does not allow.
pub async fn lock(
    conn: &mut PgConnection,
    workspace_id: Uuid,
) -> Result<Option<Record>, sqlx::Error> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('sample_installs:' || $1::text, 0))",
    )
    .bind(workspace_id)
    .execute(&mut *conn)
    .await?;
    let row = sqlx::query(
        "SELECT state, operation_id, catalog_id, schema_id, table_ids FROM sample_installs \
         WHERE workspace_id = $1 FOR UPDATE",
    )
    .bind(workspace_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let state: String = row.try_get("state")?;
    let state = match state.as_str() {
        "installing" => State::Installing,
        "installed" => State::Installed,
        "failed" => State::Failed,
        other => {
            return Err(sqlx::Error::Decode(
                format!("sample_installs.state `{other}`").into(),
            ));
        }
    };
    let catalog_id: Option<Uuid> = row.try_get("catalog_id")?;
    let schema_id: Option<Uuid> = row.try_get("schema_id")?;
    let table_ids: Vec<Uuid> = row.try_get("table_ids")?;
    let made = match (catalog_id, schema_id) {
        (Some(catalog_id), Some(schema_id)) => Some(Installed {
            catalog_id,
            schema_id,
            table_ids,
        }),
        _ => None,
    };
    Ok(Some(Record {
        state,
        operation_id: row.try_get("operation_id")?,
        made,
    }))
}

/// Makes the row `installing` under `operation_id`, started by `created_by`. What an earlier failed install made
/// stays named until its run removes it and ends.
///
/// # Errors
/// The store failed.
pub async fn claim(
    conn: &mut PgConnection,
    org_id: Uuid,
    workspace_id: Uuid,
    operation_id: Uuid,
    created_by: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO sample_installs (org_id, workspace_id, state, operation_id, created_by) \
         VALUES ($1, $2, 'installing', $3, $4) \
         ON CONFLICT (org_id, workspace_id) DO UPDATE SET state = 'installing', \
           operation_id = EXCLUDED.operation_id, created_by = EXCLUDED.created_by, error_class = NULL, \
           finished_at = NULL, updated_at = now()",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(operation_id)
    .bind(created_by)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Names the catalog and the schema the install of `operation_id` made, in the transaction that made them, and
/// clears the tables an earlier install named (its removal ran before this install began). A row that a later
/// click took over, or no row (an install run without one), is left alone.
///
/// # Errors
/// The store failed.
pub async fn made_catalog(
    conn: &mut PgConnection,
    workspace_id: Uuid,
    operation_id: Uuid,
    catalog_id: Uuid,
    schema_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE sample_installs SET catalog_id = $3, schema_id = $4, table_ids = '{}', updated_at = now() \
         WHERE workspace_id = $1 AND operation_id = $2 AND state = 'installing'",
    )
    .bind(workspace_id)
    .bind(operation_id)
    .bind(catalog_id)
    .bind(schema_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Adds `table_id` to the tables the install of `operation_id` made, in the transaction that stages it, so an
/// install stopped at any point (a failed step, or a stopped `platformd`) names every table it may have left.
/// A row that a later click took over, or no row, is left alone.
///
/// # Errors
/// The store failed.
pub async fn made_table(
    conn: &mut PgConnection,
    workspace_id: Uuid,
    operation_id: Uuid,
    table_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE sample_installs SET table_ids = array_append(table_ids, $3), updated_at = now() \
         WHERE workspace_id = $1 AND operation_id = $2 AND state = 'installing' AND NOT ($3 = ANY(table_ids))",
    )
    .bind(workspace_id)
    .bind(operation_id)
    .bind(table_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Ends the install of `operation_id`: `installed` with what it made (`Ok`), or `failed` with the class (`Err`:
/// [`FAILED_CLASS`] or [`CATALOG_TAKEN_CLASS`]), keeping what [`made_catalog`] and [`made_table`] named for the next retry's removal. A row
/// that a later click took over is left alone.
///
/// # Errors
/// The store failed.
pub async fn finish(
    conn: &mut PgConnection,
    workspace_id: Uuid,
    operation_id: Uuid,
    ended: Result<&Installed, &str>,
) -> Result<(), sqlx::Error> {
    let done = match ended {
        Ok(made) => sqlx::query(
            "UPDATE sample_installs SET state = 'installed', error_class = NULL, catalog_id = $3, \
             schema_id = $4, table_ids = $5, finished_at = now(), updated_at = now() \
             WHERE workspace_id = $1 AND operation_id = $2 AND state = 'installing'",
        )
        .bind(workspace_id)
        .bind(operation_id)
        .bind(made.catalog_id)
        .bind(made.schema_id)
        .bind(&made.table_ids),
        Err(class) => sqlx::query(
            "UPDATE sample_installs SET state = 'failed', error_class = $3, finished_at = now(), \
             updated_at = now() WHERE workspace_id = $1 AND operation_id = $2 AND state = 'installing'",
        )
        .bind(workspace_id)
        .bind(operation_id)
        .bind(class),
    };
    done.execute(&mut *conn).await?;
    Ok(())
}

/// Whether one of the tables `made` names is live: an `installed` row counts as installed only then, so a sample
/// whose tables a person dropped is absent again and a click installs it anew (store `onboarding.rs` reads
/// `data_connected` the same way).
///
/// # Errors
/// The store failed.
pub async fn live(conn: &mut PgConnection, made: Option<&Installed>) -> Result<bool, sqlx::Error> {
    let Some(made) = made else {
        return Ok(false);
    };
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM objects WHERE id = ANY($1) AND deleted_at IS NULL)",
    )
    .bind(&made.table_ids)
    .fetch_one(&mut *conn)
    .await
}
