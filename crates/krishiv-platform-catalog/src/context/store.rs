// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `context_items` rows, read and written in the caller's workspace transaction.

use krishiv_platform_agent::api::ContextDocument;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::check::Checked;

/// One item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRow {
    /// Its id.
    pub id: Uuid,
    /// Its name as written.
    pub name: String,
    /// The name's key: unique for one kind in the workspace.
    pub name_key: String,
    /// What it holds.
    pub document: ContextDocument,
    /// Where it comes from, as its author stated.
    pub source: String,
    /// The tables that it names.
    pub tables: Vec<Uuid>,
    /// Whether it is published; else a draft.
    pub published: bool,
    /// Its version.
    pub version: i64,
}

impl ItemRow {
    /// Where the item stands in a list.
    #[must_use]
    pub fn position(&self) -> Position {
        Position {
            name_key: self.name_key.clone(),
            id: self.id,
        }
    }
}

/// A place in the list of items, which is ordered by name key and then id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    /// The name key.
    pub name_key: String,
    /// The id.
    pub id: Uuid,
}

/// Which items a list reads.
#[derive(Debug, Clone, Default)]
pub struct Filter<'a> {
    /// Only this kind.
    pub kind: Option<&'a str>,
    /// Only items that name this table.
    pub table: Option<Uuid>,
    /// Only published items.
    pub published: bool,
    /// Only items after this place.
    pub after: Option<Position>,
}

macro_rules! columns {
    () => {
        "id, name, name_key, document::text AS document, source, table_ids, state = 'published' AS published, version"
    };
}

fn item(row: &sqlx::postgres::PgRow) -> Result<ItemRow, sqlx::Error> {
    Ok(ItemRow {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        name_key: row.try_get("name_key")?,
        document: serde_json::from_str(&row.try_get::<String, _>("document")?)
            .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
        source: row.try_get("source")?,
        tables: row.try_get("table_ids")?,
        published: row.try_get("published")?,
        version: row.try_get("version")?,
    })
}

/// Up to `limit` items of the filter, in the order of their positions.
///
/// # Errors
/// The store failed.
pub async fn list(
    conn: &mut PgConnection,
    filter: &Filter<'_>,
    limit: i64,
) -> Result<Vec<ItemRow>, sqlx::Error> {
    let rows = sqlx::query(concat!(
        "SELECT ",
        columns!(),
        " FROM context_items \
         WHERE ($1::text IS NULL OR kind = $1) \
           AND ($2::uuid IS NULL OR table_ids @> ARRAY[$2::uuid]) \
           AND (NOT $3 OR state = 'published') \
           AND ($4::text IS NULL OR name_key COLLATE \"C\" > $4 COLLATE \"C\" \
                OR (name_key COLLATE \"C\" = $4 COLLATE \"C\" AND id > $5)) \
         ORDER BY name_key COLLATE \"C\", id LIMIT $6"
    ))
    .bind(filter.kind)
    .bind(filter.table)
    .bind(filter.published)
    .bind(filter.after.as_ref().map(|p| p.name_key.as_str()))
    .bind(filter.after.as_ref().map(|p| p.id))
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    rows.iter().map(item).collect()
}

/// The item of the id, locked until the transaction ends.
///
/// # Errors
/// The store failed.
pub async fn lock(conn: &mut PgConnection, id: Uuid) -> Result<Option<ItemRow>, sqlx::Error> {
    let row = sqlx::query(concat!(
        "SELECT ",
        columns!(),
        " FROM context_items WHERE id = $1 FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(item).transpose()
}

/// The workspace that a query reads or writes. Every query names it, on top of the row-level security of the tables.
#[derive(Debug, Clone, Copy)]
pub struct Tenant {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
}

/// Who makes an item, and where.
#[derive(Debug, Clone, Copy)]
pub struct Author {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The principal.
    pub principal_id: Uuid,
}

/// Makes an item.
///
/// # Errors
/// The store failed; a unique violation when the workspace has an item of that kind and name.
pub async fn insert(
    conn: &mut PgConnection,
    author: Author,
    new: &Checked,
) -> Result<ItemRow, sqlx::Error> {
    let row = sqlx::query(concat!(
        "INSERT INTO context_items \
           (org_id, workspace_id, id, kind, name, name_key, document, source, table_ids, state, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6::jsonb, $7, $8, \
                 CASE WHEN $9 THEN 'published' ELSE 'draft' END, $10) RETURNING ",
        columns!()
    ))
    .bind(author.org_id)
    .bind(author.workspace_id)
    .bind(new.kind)
    .bind(&new.name)
    .bind(&new.name_key)
    .bind(&new.document)
    .bind(&new.source)
    .bind(&new.tables)
    .bind(new.published)
    .bind(author.principal_id)
    .fetch_one(&mut *conn)
    .await?;
    item(&row)
}

/// Writes the whole item `id` anew, one version later. Its kind stays.
///
/// # Errors
/// The store failed; a unique violation when the workspace has another item of that kind and name.
pub async fn update(
    conn: &mut PgConnection,
    id: Uuid,
    new: &Checked,
) -> Result<ItemRow, sqlx::Error> {
    let row = sqlx::query(concat!(
        "UPDATE context_items SET name = $2, name_key = $3, document = $4::jsonb, source = $5, table_ids = $6, \
           state = CASE WHEN $7 THEN 'published' ELSE 'draft' END, version = version + 1, updated_at = now() \
         WHERE id = $1 RETURNING ",
        columns!()
    ))
    .bind(id)
    .bind(&new.name)
    .bind(&new.name_key)
    .bind(&new.document)
    .bind(&new.source)
    .bind(&new.tables)
    .bind(new.published)
    .fetch_one(&mut *conn)
    .await?;
    item(&row)
}

/// Removes the item.
///
/// # Errors
/// The store failed.
pub async fn delete(conn: &mut PgConnection, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM context_items WHERE id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}
