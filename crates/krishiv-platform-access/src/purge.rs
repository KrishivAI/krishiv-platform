// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The grants of a purged securable: the purge deletes them in its own transaction, with the securable's row.
//!
//! It is not a `grant_write`: no version is raised, and no `grant.delete` record or event is written. The purge's own
//! record names the object, and nothing can be decided on an object that has no row.

use std::collections::BTreeMap;

use krishiv_platform_store::StoreError;
use sqlx::PgConnection;
use uuid::Uuid;

/// Deletes the `grants` and `grant_versions` rows of the securable `id` of workspace `workspace`, and those of the
/// paths under it: every row whose `object_id` starts with `<id>/` (a volume's `volume_path` rows, a foreign
/// catalog's `foreign_schema` and `foreign_table` rows), or with `<id>=` (the values of a tag). The tags on the
/// securable go too (its `tag_assignments` rows), and so do the requests for access to it and to the paths under it.
/// Ids are unique over all kinds, so no kind is asked for and a new one needs no change here.
///
/// "Starts with" is a range in byte order (`0` is the character after `/`, `>` the one after `=`), which the indexes
/// `grants_by_object` and `grant_versions_by_object` answer (`tag_assignments_by_object` finds the tags); a purge of
/// many objects would otherwise read the workspace's grants for each.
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
        "DELETE FROM certifications WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3",
        "DELETE FROM grants WHERE org_id = $1 AND workspace_id = $2 \
           AND (object_id COLLATE \"C\" = $3 \
                OR (object_id COLLATE \"C\" >= $3 || '/' AND object_id COLLATE \"C\" < $3 || '0') \
                OR (object_id COLLATE \"C\" >= $3 || '=' AND object_id COLLATE \"C\" < $3 || '>'))",
        "DELETE FROM grant_versions WHERE org_id = $1 AND workspace_id = $2 \
           AND (object_id COLLATE \"C\" = $3 \
                OR (object_id COLLATE \"C\" >= $3 || '/' AND object_id COLLATE \"C\" < $3 || '0') \
                OR (object_id COLLATE \"C\" >= $3 || '=' AND object_id COLLATE \"C\" < $3 || '>'))",
        "DELETE FROM tag_assignments WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3",
        "DELETE FROM access_requests WHERE org_id = $1 AND workspace_id = $2 \
           AND (object_id COLLATE \"C\" = $3 \
                OR (object_id COLLATE \"C\" >= $3 || '/' AND object_id COLLATE \"C\" < $3 || '0') \
                OR (object_id COLLATE \"C\" >= $3 || '=' AND object_id COLLATE \"C\" < $3 || '>'))",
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

/// How many grants are on each of the securables `ids` itself: not those it inherits, nor those of the paths under
/// it. One without a grant is left out. Read in the caller's transaction of its organization and workspace, for the
/// trash's list and the answer of an `UNDROP`, which brings them back.
///
/// # Errors
/// The store failed.
pub async fn direct_grants(
    conn: &mut PgConnection,
    org: Uuid,
    workspace: Uuid,
    ids: &[Uuid],
) -> Result<BTreeMap<Uuid, i64>, StoreError> {
    let words: Vec<String> = ids.iter().map(Uuid::to_string).collect();
    let counts: Vec<(String, i64)> = sqlx::query_as(
        "SELECT object_id, count(*) FROM grants \
         WHERE org_id = $1 AND workspace_id = $2 AND object_id COLLATE \"C\" = ANY($3) GROUP BY object_id",
    )
    .bind(org)
    .bind(workspace)
    .bind(&words)
    .fetch_all(conn)
    .await?;
    Ok(counts
        .into_iter()
        .filter_map(|(id, n)| Some((Uuid::try_parse(&id).ok()?, n)))
        .collect())
}
