// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The rows of the views: `objects` of the kind `view`, each with its row in `views`. A view shares its name space
//! with the schema's tables (the live-name index), so a name is taken by either.
//!
//! The metadata is in the row (`views.metadata`), and `dialects` and `schema_json` are written from its current version
//! in the same statement. `metadata_location` is a name for the state of the metadata: new with every change, and no
//! file is there.

use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::metadata::{Security, ViewMetadata};
use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::Children;
use crate::iceberg::store::{
    CatalogRow, LIST_ROUND, Page, SchemaRow, Writer, is_unique_violation, lock_live_schema, only,
    paged,
};
use crate::{Name, NameLevel};

/// A live view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewRow {
    /// Its id.
    pub id: Uuid,
    /// Its schema.
    pub schema_id: Uuid,
    /// Its name.
    pub name: String,
    /// Its key, for the order of a list.
    pub name_key: String,
    /// Its owner.
    pub owner_id: Uuid,
}

/// A view's stored state.
#[derive(Debug, Clone, PartialEq)]
pub struct Stored {
    /// Its owner.
    pub owner_id: Uuid,
    /// Whose rights its text runs with.
    pub security: Security,
    /// The name of the metadata's state.
    pub metadata_location: String,
    /// The metadata.
    pub metadata: ViewMetadata,
}

macro_rules! from_views {
    ($columns:literal, $rest:literal) => {
        concat!(
            "SELECT ",
            $columns,
            " FROM objects o JOIN views v ON v.object_id = o.id AND v.org_id = o.org_id \
             AND v.workspace_id = o.workspace_id \
             WHERE o.kind = 'view' AND o.state = 'live' AND o.deleted_at IS NULL ",
            $rest
        )
    };
}

macro_rules! list_views_sql {
    ($only:literal) => {
        concat!(
            from_views!(
                "o.id, o.schema_id, o.name, o.name_key, o.owner_id",
                "AND NOT starts_with(o.name_key, '__') AND o.schema_id = $1 \
                 AND ($2::text IS NULL OR o.name_key COLLATE \"C\" > $2 COLLATE \"C\") "
            ),
            $only,
            " ORDER BY o.name_key COLLATE \"C\" LIMIT $3"
        )
    };
}

const LIST: &str = list_views_sql!("");
const LIST_ONLY: &str = list_views_sql!("AND (o.id = ANY($4) OR o.owner_id = $5)");

fn view_row(row: &PgRow) -> Result<ViewRow, sqlx::Error> {
    Ok(ViewRow {
        id: row.try_get("id")?,
        schema_id: row.try_get("schema_id")?,
        name: row.try_get("name")?,
        name_key: row.try_get("name_key")?,
        owner_id: row.try_get("owner_id")?,
    })
}

/// A page of a schema's views after `after` (a key), filtered by `visible`. Only the rows of `reads` are read.
///
/// # Errors
/// The store failed.
pub async fn list_views(
    conn: &mut PgConnection,
    schema_id: Uuid,
    after: Option<String>,
    size: usize,
    reads: &Children,
    visible: &(dyn Fn(&ViewRow) -> bool + Sync),
) -> Result<Page<ViewRow>, sqlx::Error> {
    if *reads == Children::None {
        return Ok(Page::empty());
    }
    let only = only(reads);
    paged(
        conn,
        schema_id,
        after,
        size,
        visible,
        |v| v.name_key.as_str(),
        move |conn, position| {
            let only = only.clone();
            Box::pin(async move {
                let sql = if only.is_some() { LIST_ONLY } else { LIST };
                let mut query = sqlx::query(sql)
                    .bind(schema_id)
                    .bind(position)
                    .bind(LIST_ROUND);
                if let Some((ids, owner)) = only {
                    query = query.bind(ids).bind(owner);
                }
                let rows = query.fetch_all(&mut *conn).await?;
                rows.iter().map(view_row).collect()
            })
        },
    )
    .await
}

/// The schema's live view of the name.
///
/// # Errors
/// The store failed.
pub async fn find_view(
    conn: &mut PgConnection,
    schema_id: Uuid,
    name: &str,
) -> Result<Option<ViewRow>, sqlx::Error> {
    let Some(name) = Name::lookup(name) else {
        return Ok(None);
    };
    let row = sqlx::query(from_views!(
        "o.id, o.schema_id, o.name, o.name_key, o.owner_id",
        "AND o.schema_id = $1 AND o.name_key = $2"
    ))
    .bind(schema_id)
    .bind(&name.key)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(view_row).transpose()
}

fn stored(row: &PgRow) -> Result<Option<Stored>, sqlx::Error> {
    let metadata: Option<String> = row.try_get("metadata")?;
    let location: Option<String> = row.try_get("metadata_location")?;
    let (Some(metadata), Some(metadata_location)) = (metadata, location) else {
        return Ok(None);
    };
    let security: String = row.try_get("security")?;
    Ok(Some(Stored {
        owner_id: row.try_get("owner_id")?,
        security: Security::of(&security)
            .ok_or_else(|| sqlx::Error::Decode("an unknown `views.security`".into()))?,
        metadata_location,
        metadata: serde_json::from_str(&metadata).map_err(|e| sqlx::Error::Decode(e.into()))?,
    }))
}

/// The state of the live view `id`; `None` when it is gone, or was not made through these routes and has no metadata.
///
/// # Errors
/// The store failed, or the row is not one this module writes.
pub async fn read_view(conn: &mut PgConnection, id: Uuid) -> Result<Option<Stored>, sqlx::Error> {
    let row = sqlx::query(from_views!(
        "o.owner_id, v.security, v.metadata_location, v.metadata::text AS metadata",
        "AND o.id = $1"
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map_or(Ok(None), stored)
}

/// [`read_view`] with both of its rows locked until the transaction ends, so that changes of one view follow each
/// other and each sees the one before. `None` also when `view` has another name or schema by now: the caller's rights
/// were checked where it was.
/// A grant revoked or a catalog made read-only between that check and the lock is not seen here, as for tables.
///
/// # Errors
/// As [`read_view`].
pub async fn lock_view(
    conn: &mut PgConnection,
    view: &ViewRow,
) -> Result<Option<Stored>, sqlx::Error> {
    let row = sqlx::query(from_views!(
        "o.owner_id, v.security, v.metadata_location, v.metadata::text AS metadata",
        "AND o.id = $1 AND o.schema_id = $2 AND o.name_key = $3 FOR UPDATE"
    ))
    .bind(view.id)
    .bind(view.schema_id)
    .bind(&view.name_key)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map_or(Ok(None), stored)
}

/// The folder of a view under `root`, which ends with `/`: `v/<id>` where a table of the schema has `t/<id>`. Nothing is
/// stored there; the specification asks for a location.
#[must_use]
pub fn view_folder(root: &str, writer: Writer, schema: &SchemaRow, id: Uuid) -> String {
    let base = format!("{root}o/{}/w/{}", writer.org_id, writer.workspace_id);
    match schema.personal_of {
        Some(person) => format!("{base}/users/{person}/v/{id}"),
        None => format!("{base}/c/{}/v/{id}", schema.catalog_id),
    }
}

/// A new name for a state of the metadata of the view in `folder`.
fn new_location(folder: &str) -> String {
    format!("{folder}/metadata/{}.metadata.json", Uuid::now_v7())
}

fn json(value: &impl serde::Serialize) -> Result<String, sqlx::Error> {
    serde_json::to_string(value).map_err(|e| sqlx::Error::Encode(Box::new(e)))
}

/// Makes the view `id` with `metadata`, owned by the writer, and answers it with its metadata's location. A
/// [`IcebergError::ViewExists`] leaves the transaction aborted.
///
/// # Errors
/// [`IcebergError::BadName`]; [`IcebergError::NoSuchNamespace`] when the schema was dropped meanwhile;
/// [`IcebergError::ViewExists`] when a table or a view of the schema has the name; the store failed.
pub async fn insert_view(
    conn: &mut PgConnection,
    writer: Writer,
    schema: &SchemaRow,
    id: Uuid,
    name: &str,
    metadata: &ViewMetadata,
    security: Security,
) -> Result<(ViewRow, String), IcebergError> {
    let name = Name::new(NameLevel::Object, name)?;
    lock_live_schema(conn, schema).await?;
    sqlx::query(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, state, \
         created_by) VALUES ($1, $2, $3, $4, 'view', 'relation', $5, $6, $7, 'live', $7)",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(id)
    .bind(schema.id)
    .bind(&name.name)
    .bind(&name.key)
    .bind(writer.principal)
    .execute(&mut *conn)
    .await
    .map_err(|e| taken(e, schema, &name.name))?;
    let location = new_location(&metadata.location);
    sqlx::query(
        "INSERT INTO views (org_id, workspace_id, object_id, security, dialects, schema_json, metadata, \
         metadata_location, created_by) \
         VALUES ($1, $2, $3, $4, $5::text::jsonb, $6::text::jsonb, $7::text::jsonb, $8, $9)",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(id)
    .bind(security.as_str())
    .bind(json(&metadata.dialects())?)
    .bind(json(&metadata.schema())?)
    .bind(json(metadata)?)
    .bind(&location)
    .bind(writer.principal)
    .execute(&mut *conn)
    .await?;
    let view = ViewRow {
        id,
        schema_id: schema.id,
        name: name.name,
        name_key: name.key,
        owner_id: writer.principal,
    };
    Ok((view, location))
}

fn taken(e: sqlx::Error, schema: &SchemaRow, name: &str) -> IcebergError {
    if is_unique_violation(&e) {
        IcebergError::ViewExists(format!("{}.{name}", schema.name))
    } else {
        e.into()
    }
}

/// Writes the new state of the view `id`, which [`lock_view`] locked, and answers its metadata's new location and the
/// object's new version.
///
/// # Errors
/// The store failed.
pub async fn replace_view(
    conn: &mut PgConnection,
    id: Uuid,
    metadata: &ViewMetadata,
    security: Security,
) -> Result<(String, i64), sqlx::Error> {
    let location = new_location(&metadata.location);
    sqlx::query(
        "UPDATE views SET security = $2, dialects = $3::text::jsonb, schema_json = $4::text::jsonb, \
         metadata = $5::text::jsonb, metadata_location = $6, updated_at = now(), version = version + 1 WHERE object_id = $1",
    )
    .bind(id)
    .bind(security.as_str())
    .bind(json(&metadata.dialects())?)
    .bind(json(&metadata.schema())?)
    .bind(json(metadata)?)
    .bind(&location)
    .execute(&mut *conn)
    .await?;
    let version = sqlx::query_scalar(
        "UPDATE objects SET updated_at = now(), version = version + 1 WHERE id = $1 RETURNING version",
    )
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    Ok((location, version))
}

/// Puts the view in the trash for `trash_micros`, and answers the object's new version.
///
/// # Errors
/// [`IcebergError::ReadOnlyCatalog`] in `system`; [`IcebergError::NoSuchView`] when it was dropped meanwhile; the store
/// failed.
pub async fn drop_view(
    conn: &mut PgConnection,
    writer: Writer,
    catalog: &CatalogRow,
    view: &ViewRow,
    trash_micros: i64,
) -> Result<i64, IcebergError> {
    if catalog.read_only() {
        return Err(IcebergError::ReadOnlyCatalog);
    }
    let version: Option<i64> = sqlx::query_scalar(
        "UPDATE objects SET deleted_at = now(), deleted_by = $3, purge_after = now() + $2 * interval '1 microsecond', \
         updated_at = now(), version = version + 1 WHERE id = $1 AND deleted_at IS NULL RETURNING version",
    )
    .bind(view.id)
    .bind(trash_micros)
    .bind(writer.principal)
    .fetch_optional(&mut *conn)
    .await?;
    version.ok_or_else(|| IcebergError::NoSuchView(view.name.clone()))
}

/// Gives the view the name `to_name` in `to_schema` of the same catalog, and answers the name and the object's new
/// version. A [`IcebergError::ViewExists`] leaves the transaction aborted.
///
/// # Errors
/// [`IcebergError::ReadOnlyCatalog`] in `system`; [`IcebergError::BadName`]; [`IcebergError::NoSuchNamespace`] for a
/// schema of another catalog or one dropped meanwhile; [`IcebergError::NoSuchView`] when the view was dropped
/// meanwhile; [`IcebergError::ViewExists`] when a table or a view has the name; the store failed.
pub async fn rename_view(
    conn: &mut PgConnection,
    catalog: &CatalogRow,
    view: &ViewRow,
    to_schema: &SchemaRow,
    to_name: &str,
) -> Result<(String, i64), IcebergError> {
    if catalog.read_only() {
        return Err(IcebergError::ReadOnlyCatalog);
    }
    if to_schema.catalog_id != catalog.id {
        return Err(IcebergError::NoSuchNamespace(to_schema.name.clone()));
    }
    let name = Name::new(NameLevel::Object, to_name)?;
    lock_live_schema(conn, to_schema).await?;
    let version: Option<i64> = sqlx::query_scalar(
        "UPDATE objects SET schema_id = $2, name = $3, name_key = $4, updated_at = now(), version = version + 1 \
         WHERE id = $1 AND deleted_at IS NULL RETURNING version",
    )
    .bind(view.id)
    .bind(to_schema.id)
    .bind(&name.name)
    .bind(&name.key)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| taken(e, to_schema, &name.name))?;
    match version {
        Some(version) => Ok((name.name, version)),
        None => Err(IcebergError::NoSuchView(view.name.clone())),
    }
}
