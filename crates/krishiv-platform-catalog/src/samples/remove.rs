// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Removing what one sample install made (AO1-5: "removing it removes only what it made"): its tables by id, then
//! its schema and its catalog by id, each only while nothing else is in it. A table a person made in `tpch` later
//! keeps the schema and the catalog; an object a person made later under one of the sample's names, after
//! dropping the sample's, has another id and is never touched. Everything goes to the trash as a drop does, with
//! `purge_after` fixed now.
//!
//! The schema and the catalog are each locked `FOR UPDATE` before they are checked for content, as
//! `store::drop_schema` does: a create in them holds their row `FOR SHARE` while it inserts, so the check runs after
//! that create committed and counts it (a single `UPDATE … WHERE NOT EXISTS` would keep its older snapshot).
//! All locks are taken first, in the trash's order (`crate::trash`): the catalog, the schema, the tables by id.
//!
//! A table still `staged` (an install stopped between its stage and its first commit, or by a stopped `platformd`)
//! goes to the trash as it is: its files are only under its own folder, and the purge at `purge_after`, or
//! housekeeping's removal of an expired stage if that comes first, deletes the row and then the folder.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::samples::install::Installed;

/// What a removal dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Removed {
    /// Tables dropped (those already gone are not counted).
    pub tables: u64,
    /// Whether the schema was dropped.
    pub schema: bool,
    /// Whether the catalog was dropped.
    pub catalog: bool,
}

const LOCK_CATALOG: &str =
    "SELECT id FROM catalogs WHERE id = $1 AND deleted_at IS NULL FOR UPDATE";
const LOCK_SCHEMA: &str = "SELECT id FROM schemas WHERE id = $1 AND deleted_at IS NULL FOR UPDATE";

/// Drops `made` in the caller's transaction for the principal `by` (`deleted_by`), `trash_micros` the trash period.
///
/// # Errors
/// The store failed.
pub async fn remove(
    conn: &mut PgConnection,
    made: &Installed,
    by: Uuid,
    trash_micros: i64,
) -> Result<Removed, sqlx::Error> {
    for (lock, id) in [
        (LOCK_CATALOG, made.catalog_id),
        (LOCK_SCHEMA, made.schema_id),
    ] {
        sqlx::query(lock).bind(id).execute(&mut *conn).await?;
    }
    sqlx::query(
        "SELECT id FROM objects WHERE id = ANY($1) AND deleted_at IS NULL ORDER BY id FOR UPDATE",
    )
    .bind(&made.table_ids)
    .execute(&mut *conn)
    .await?;
    let tables = sqlx::query(
        "UPDATE objects SET deleted_at = now(), deleted_by = $3, purge_after = now() + $2 * interval '1 microsecond', \
         updated_at = now(), version = version + 1 WHERE id = ANY($1) AND deleted_at IS NULL",
    )
    .bind(&made.table_ids)
    .bind(trash_micros)
    .bind(by)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    let schema = drop_if_empty(
        conn,
        LOCK_SCHEMA,
        "SELECT EXISTS (SELECT 1 FROM objects WHERE schema_id = $1 AND deleted_at IS NULL)",
        "UPDATE schemas SET deleted_at = now(), deleted_by = $3, purge_after = now() + $2 * interval '1 microsecond', \
         updated_at = now(), version = version + 1 WHERE id = $1",
        made.schema_id,
        by,
        trash_micros,
    )
    .await?;
    let catalog = drop_if_empty(
        conn,
        LOCK_CATALOG,
        "SELECT EXISTS (SELECT 1 FROM schemas WHERE catalog_id = $1 AND deleted_at IS NULL)",
        "UPDATE catalogs SET deleted_at = now(), deleted_by = $3, purge_after = now() + $2 * interval '1 microsecond', \
         updated_at = now(), version = version + 1 WHERE id = $1",
        made.catalog_id,
        by,
        trash_micros,
    )
    .await?;
    Ok(Removed {
        tables,
        schema,
        catalog,
    })
}

/// Locks the live row `id` (`lock`), then drops it (`drop`) unless `occupied` finds something live in it; `true`
/// when it was dropped.
async fn drop_if_empty(
    conn: &mut PgConnection,
    lock: &'static str,
    occupied: &'static str,
    drop: &'static str,
    id: Uuid,
    by: Uuid,
    trash_micros: i64,
) -> Result<bool, sqlx::Error> {
    let live: Option<Uuid> = sqlx::query_scalar(lock)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
    if live.is_none() {
        return Ok(false);
    }
    let occupied: bool = sqlx::query_scalar(occupied)
        .bind(id)
        .fetch_one(&mut *conn)
        .await?;
    if occupied {
        return Ok(false);
    }
    sqlx::query(drop)
        .bind(id)
        .bind(trash_micros)
        .bind(by)
        .execute(&mut *conn)
        .await?;
    Ok(true)
}
