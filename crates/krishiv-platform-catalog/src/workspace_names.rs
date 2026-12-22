// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog's part of a workspace's name (`catalog.md` section 3.2): the catalog names no workspace takes, and
//! the old names of renamed workspaces (`workspace_old_names`).
//!
//! A renamed workspace's old name is held for it for 90 days: the Iceberg surface answers the old warehouse string
//! with the new name, so no other workspace of the organization may take the old one and be reached by mistake. The
//! workspace itself may take it back.

use krishiv_platform_api::catalog_names::{
    CatalogNames, NamedFuture, WorkspaceMade, WorkspaceNamed,
};
use krishiv_platform_api::store_error;
use krishiv_platform_types::ApiError;
use krishiv_platform_types::names::ResourceNameError;
use sqlx::PgConnection;

use crate::defaults::{self, create_default_catalogs};
use crate::names::reserved_catalog_name;

/// The days an old name is held.
const HELD_DAYS: i32 = 90;

/// The catalog's answer to the workspace routes ([`CatalogNames`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct WorkspaceNames;

impl CatalogNames for WorkspaceNames {
    fn reserved(&self, name_key: &str) -> bool {
        reserved_catalog_name(name_key)
    }

    fn named<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        named: WorkspaceNamed<'a>,
    ) -> NamedFuture<'a> {
        Box::pin(async move {
            match hold(conn, named).await {
                Ok(true) => Ok(()),
                // The message does not say which workspace holds it: the caller may not see that one.
                Ok(false) => {
                    Err(ResourceNameError::Reserved.into_api_error("workspace", "name", named.name))
                }
                Err(e) => Err(failed(e)),
            }
        })
    }

    fn made<'a>(&'a self, conn: &'a mut PgConnection, made: WorkspaceMade<'a>) -> NamedFuture<'a> {
        Box::pin(async move { furnish(conn, made).await.map_err(failed) })
    }
}

/// The default catalogs are the workspace's rows, so the transaction is scoped to it while they are written.
async fn furnish(conn: &mut PgConnection, made: WorkspaceMade<'_>) -> Result<(), sqlx::Error> {
    let before: String =
        sqlx::query_scalar("SELECT coalesce(current_setting('krishiv.workspace_id', true), '')")
            .fetch_one(&mut *conn)
            .await?;
    let scope = "SELECT set_config('krishiv.workspace_id', $1, true)";
    sqlx::query(scope)
        .bind(made.workspace_id.to_string())
        .execute(&mut *conn)
        .await?;
    let workspace = defaults::Workspace {
        org_id: made.org_id,
        workspace_id: made.workspace_id,
        name: made.name,
        owner_id: made.owner_id,
    };
    create_default_catalogs(conn, workspace).await?;
    sqlx::query(scope).bind(before).execute(conn).await?;
    Ok(())
}

fn failed(error: sqlx::Error) -> ApiError {
    store_error(error.into())
}

/// Takes the new name and holds the old one; `false` when the new name is held for another workspace.
async fn hold(conn: &mut PgConnection, named: WorkspaceNamed<'_>) -> Result<bool, sqlx::Error> {
    // Names of one organization are decided one at a time: a create and a restore that run together would each miss
    // the other's uncommitted row and leave a live name held for another workspace. A statement of its own, so the
    // ones below read what committed while this one waited.
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('workspace_names:' || $1::text, 0))",
    )
    .bind(named.org_id)
    .execute(&mut *conn)
    .await?;
    // The organization's past holds go here, so no loop needs a write grant. A row another transaction is deleting
    // is left to that one: waiting for it could deadlock.
    sqlx::query(
        "DELETE FROM workspace_old_names WHERE org_id = $1 AND (renamed_workspace_id, name_key) IN \
         (SELECT renamed_workspace_id, name_key FROM workspace_old_names \
          WHERE org_id = $1 AND until <= now() FOR UPDATE SKIP LOCKED)",
    )
    .bind(named.org_id)
    .execute(&mut *conn)
    .await?;
    let held: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM workspace_old_names \
         WHERE org_id = $1 AND name_key = $2 AND renamed_workspace_id <> $3 AND until > now())",
    )
    .bind(named.org_id)
    .bind(named.new_key)
    .bind(named.workspace_id)
    .fetch_one(&mut *conn)
    .await?;
    if held {
        return Ok(false);
    }
    // Its own old name, taken back.
    sqlx::query(
        "DELETE FROM workspace_old_names \
         WHERE org_id = $1 AND renamed_workspace_id = $2 AND name_key = $3",
    )
    .bind(named.org_id)
    .bind(named.workspace_id)
    .bind(named.new_key)
    .execute(&mut *conn)
    .await?;
    let Some(old_key) = named.old_key.filter(|old| *old != named.new_key) else {
        return Ok(true);
    };
    // A workspace restored under another name may have lost the old one to a live workspace, or to a hold of one,
    // while it was deleted: then the name is that one's.
    sqlx::query(
        "INSERT INTO workspace_old_names (org_id, renamed_workspace_id, name_key, until) \
         SELECT $1, $2, $3, now() + make_interval(days => $4) \
         WHERE NOT EXISTS (SELECT 1 FROM workspaces \
                           WHERE org_id = $1 AND name_key = $3 AND deleted_at IS NULL) \
           AND NOT EXISTS (SELECT 1 FROM workspace_old_names \
                           WHERE org_id = $1 AND name_key = $3 AND renamed_workspace_id <> $2 \
                             AND until > now()) \
         ON CONFLICT (org_id, renamed_workspace_id, name_key) DO UPDATE SET until = excluded.until",
    )
    .bind(named.org_id)
    .bind(named.workspace_id)
    .bind(old_key)
    .bind(HELD_DAYS)
    .execute(&mut *conn)
    .await?;
    Ok(true)
}
