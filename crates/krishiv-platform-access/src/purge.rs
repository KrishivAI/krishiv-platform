// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The grants of a purged securable: the purge deletes them in its own transaction, with the securable's row.
//!
//! It is not a `grant_write`: no version is raised, and no `grant.delete` record or event is written. The purge's own
//! record names the object, and nothing can be decided on an object that has no row.

use krishiv_platform_store::StoreError;
use sqlx::PgConnection;
use uuid::Uuid;

/// Deletes the `grants` and `grant_versions` rows of the securable `id` of workspace `workspace`, and those of the
/// paths under it: every row whose `object_id` starts with `<id>/` (a volume's `volume_path` rows, a foreign
/// catalog's `foreign_schema` and `foreign_table` rows). Ids are unique over all kinds, so no kind is asked for and
/// a new one needs no change here.
///
/// "Starts with" is a range in byte order (`0` is the character after `/`), which the indexes `grants_by_object` and
/// `grant_versions_by_object` answer; a purge of many objects would otherwise read the workspace's grants for each.
///
/// Runs under the settings of `org` and `workspace`, in the transaction that deletes the securable's own row.
///
/// # Errors
/// The store failed: the caller's transaction can only roll back.
pub async fn purge_grants(
    conn: &mut PgConnection,
    org: Uuid,
    workspace: Uuid,
    id: Uuid,
) -> Result<(), StoreError> {
    for sql in [
        "DELETE FROM grants WHERE org_id = $1 AND workspace_id = $2 \
           AND (object_id COLLATE \"C\" = $3 \
                OR (object_id COLLATE \"C\" >= $3 || '/' AND object_id COLLATE \"C\" < $3 || '0'))",
        "DELETE FROM grant_versions WHERE org_id = $1 AND workspace_id = $2 \
           AND (object_id COLLATE \"C\" = $3 \
                OR (object_id COLLATE \"C\" >= $3 || '/' AND object_id COLLATE \"C\" < $3 || '0'))",
    ] {
        sqlx::query(sql)
            .bind(org)
            .bind(workspace)
            .bind(id.to_string())
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// How many grants are on the securable `id` itself: not those it inherits, nor those of the paths under it. Read in
/// the caller's transaction of its organization and workspace, for the answer of an `UNDROP`, which brings them back.
///
/// # Errors
/// The store failed.
pub async fn direct_grants(
    conn: &mut PgConnection,
    org: Uuid,
    workspace: Uuid,
    id: Uuid,
) -> Result<i64, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM grants WHERE org_id = $1 AND workspace_id = $2 AND object_id COLLATE \"C\" = $3",
    )
    .bind(org)
    .bind(workspace)
    .bind(id.to_string())
    .fetch_one(conn)
    .await?)
}
