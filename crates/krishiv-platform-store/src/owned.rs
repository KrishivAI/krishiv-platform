// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The kinds of object a principal owns (`GET /org/people/{p}/owned` and `:deactivate`'s
//! `reassign_to`): each module registers its owned kinds. A module that keeps an owner column on
//! a workspace table names it here as an [`OwnedKind`] (the `OWNED_KINDS` of the catalog, computes and jobs); `platformd`
//! hands the list to identity, which reads ([`owned`]) and moves ([`reassign`]) every kind through it, so identity
//! depends on no module.
//!
//! **Live rows only** ([`OwnedKind::live`]). A row in the trash is neither listed nor moved: it keeps its owner, and
//! an organization admin still holds `MANAGE` on it after an `UNDROP`. A module that deletes its rows outright has
//! no trash.
//!
//! Each call runs in the caller's transaction with `krishiv.workspace_id` set to the one workspace it names (the
//! tables are workspace tables, read under their row policy).

use sqlx::PgConnection;
use uuid::Uuid;

/// One registered kind: a workspace table with `org_id`, `workspace_id`, `id`, `name`, and the column that holds its
/// owner. Every field is SQL text fixed at compile time, never a caller's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnedKind {
    /// The table.
    pub table: &'static str,
    /// The SQL expression over the table's row that gives the kind word (`'compute'`, or the column `kind`).
    pub kind: &'static str,
    /// The owner column (a principal id).
    pub owner: &'static str,
    /// The `SET` items a change of owner also writes, besides the owner: the version (the `ETag`) and the change
    /// time.
    pub touch: &'static str,
    /// The condition a row meets while it is live: `deleted_at IS NULL`, or `true` for a table with no trash.
    pub live: &'static str,
}

/// One object of a registered kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owned {
    /// Its kind word.
    pub kind: String,
    /// Its id.
    pub id: Uuid,
    /// Its name.
    pub name: String,
}

/// The live objects of every kind in `kinds` that `owner` owns in the workspace `workspace_id`, by kind, then id.
///
/// # Errors
/// The database.
pub async fn owned(
    conn: &mut PgConnection,
    kinds: &[OwnedKind],
    org_id: Uuid,
    workspace_id: Uuid,
    owner: Uuid,
) -> Result<Vec<Owned>, sqlx::Error> {
    let mut found = Vec::new();
    for kind in kinds {
        let statement = format!(
            "SELECT ({kind})::text, id, name FROM {table} \
             WHERE org_id = $1 AND workspace_id = $2 AND {owner} = $3 AND {live}",
            kind = kind.kind,
            table = kind.table,
            owner = kind.owner,
            live = kind.live,
        );
        let rows: Vec<(String, Uuid, String)> = sqlx::query_as(sqlx::AssertSqlSafe(statement))
            .bind(org_id)
            .bind(workspace_id)
            .bind(owner)
            .fetch_all(&mut *conn)
            .await?;
        found.extend(
            rows.into_iter()
                .map(|(kind, id, name)| Owned { kind, id, name }),
        );
    }
    found.sort_by(|a, b| (&a.kind, a.id).cmp(&(&b.kind, b.id)));
    Ok(found)
}

/// Moves every live object of `kinds` in the workspace `workspace_id` from `from` to `to`; the answer is the
/// objects that moved (`RETURNING`, so one made after an earlier [`owned`] read is in it), by kind, then id.
///
/// # Errors
/// The database.
pub async fn reassign(
    conn: &mut PgConnection,
    kinds: &[OwnedKind],
    org_id: Uuid,
    workspace_id: Uuid,
    from: Uuid,
    to: Uuid,
) -> Result<Vec<Owned>, sqlx::Error> {
    let mut moved = Vec::new();
    for kind in kinds {
        let statement = format!(
            "UPDATE {table} SET {owner} = $4, {touch} \
             WHERE org_id = $1 AND workspace_id = $2 AND {owner} = $3 AND {live} \
             RETURNING ({kind})::text, id, name",
            table = kind.table,
            owner = kind.owner,
            touch = kind.touch,
            kind = kind.kind,
            live = kind.live,
        );
        let rows: Vec<(String, Uuid, String)> = sqlx::query_as(sqlx::AssertSqlSafe(statement))
            .bind(org_id)
            .bind(workspace_id)
            .bind(from)
            .bind(to)
            .fetch_all(&mut *conn)
            .await?;
        moved.extend(
            rows.into_iter()
                .map(|(kind, id, name)| Owned { kind, id, name }),
        );
    }
    moved.sort_by(|a, b| (&a.kind, a.id).cmp(&(&b.kind, b.id)));
    Ok(moved)
}
