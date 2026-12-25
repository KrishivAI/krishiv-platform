// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Making a volume (`catalog.md` 5.4): its `objects` and `volumes` rows and the store location its files go under.
//!
//! The location is a key prefix of the install's managed store, ids only, so a rename moves nothing:
//! `o/<org>/w/<ws>/c/<catalog>/v/<volume>/`, `o/<org>/w/<ws>/users/<principal>/v/<volume>/` in a personal schema,
//! and `o/<org>/w/<ws>/v/<volume>/` for the workspace's hidden volumes.
//!
//! Who may call this is decided by the caller: nothing here checks a privilege.

use sqlx::PgConnection;
use uuid::Uuid;

use super::hidden::{WORKSPACE_SCHEMA, WORKSPACE_VOLUMES};
use crate::iceberg::error::IcebergError;
use crate::iceberg::store::{CatalogRow, SchemaRow, Writer, lock_live_schema};
use crate::names::{Name, NameError, NameLevel};

const UNIQUE_VIOLATION: &str = "23505";

/// A volume just made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedVolume {
    /// Its id.
    pub id: Uuid,
    /// Its name.
    pub name: String,
    /// The key prefix of its files.
    pub location: String,
}

/// Why no volume was made.
#[derive(Debug, thiserror::Error)]
pub enum CreateVolumeError {
    /// Only a managed catalog takes a managed volume.
    #[error("catalog {0} takes no new volume")]
    NotManaged(String),
    /// The name is refused.
    #[error(transparent)]
    BadName(#[from] NameError),
    /// The schema was dropped meanwhile, or is not one of the catalog given.
    #[error("schema {0} does not exist")]
    NoSuchSchema(String),
    /// The hidden volumes live only in the `system` catalog's hidden schema.
    #[error("schema {0} takes no hidden volume")]
    NotHiddenSchema(String),
    /// A live volume of the schema has the name. The transaction is aborted.
    #[error("volume {0} already exists")]
    Exists(String),
    /// The database failed.
    #[error(transparent)]
    Store(#[from] sqlx::Error),
}

/// Makes a managed volume in `schema`, a schema of `catalog`, owned by the writer. A table of the same name does
/// not collide: volumes have a name space of their own.
///
/// # Errors
/// [`CreateVolumeError`].
pub async fn create_volume(
    conn: &mut PgConnection,
    writer: Writer,
    catalog: &CatalogRow,
    schema: &SchemaRow,
    name: &str,
    versions: bool,
) -> Result<CreatedVolume, CreateVolumeError> {
    if catalog.kind != "managed" {
        return Err(CreateVolumeError::NotManaged(catalog.name.clone()));
    }
    if schema.catalog_id != catalog.id {
        return Err(CreateVolumeError::NoSuchSchema(schema.name.clone()));
    }
    let name = Name::new(NameLevel::Object, name)?;
    lock(conn, schema).await?;
    let id = Uuid::now_v7();
    let base = format!("o/{}/w/{}", writer.org_id, writer.workspace_id);
    let location = match schema.personal_of {
        Some(person) => format!("{base}/users/{person}/v/{id}/"),
        None => format!("{base}/c/{}/v/{id}/", schema.catalog_id),
    };
    let made = insert_object(conn, writer, schema.id, id, &name.name, &name.key).await;
    match made {
        Ok(()) => {}
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some(UNIQUE_VIOLATION) => {
            return Err(CreateVolumeError::Exists(format!(
                "{}.{}.{}",
                catalog.name, schema.name, name.name
            )));
        }
        Err(e) => return Err(e.into()),
    }
    insert_volume(conn, writer, id, &location, versions).await?;
    Ok(CreatedVolume {
        id,
        name: name.name,
        location,
    })
}

/// Makes those of [`WORKSPACE_VOLUMES`] that `schema`, the hidden schema of the workspace's `system` catalog, does
/// not have yet, and answers the ones it made: a repeat answers none.
///
/// # Errors
/// [`CreateVolumeError::NotHiddenSchema`], [`CreateVolumeError::NoSuchSchema`] or [`CreateVolumeError::Store`].
pub async fn create_workspace_volumes(
    conn: &mut PgConnection,
    writer: Writer,
    schema: &SchemaRow,
) -> Result<Vec<CreatedVolume>, CreateVolumeError> {
    lock(conn, schema).await?;
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM catalogs WHERE id = $1")
        .bind(schema.catalog_id)
        .fetch_optional(&mut *conn)
        .await?;
    if schema.name != WORKSPACE_SCHEMA || kind.as_deref() != Some("system") {
        return Err(CreateVolumeError::NotHiddenSchema(schema.name.clone()));
    }
    Ok(insert_workspace_volumes(conn, writer, schema.id).await?)
}

/// [`create_workspace_volumes`] without its checks: `schema_id` is the hidden schema of the workspace's `system`
/// catalog, which the caller has read or made and holds locked.
pub(crate) async fn insert_workspace_volumes(
    conn: &mut PgConnection,
    writer: Writer,
    schema_id: Uuid,
) -> Result<Vec<CreatedVolume>, sqlx::Error> {
    let mut made = Vec::new();
    for hidden in WORKSPACE_VOLUMES {
        let id = Uuid::now_v7();
        let inserted: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
             created_by) VALUES ($1, $2, $3, $4, 'volume', 'volume', $5, $5, $6, $6) \
             ON CONFLICT (org_id, workspace_id, schema_id, ns_class, name_key) WHERE deleted_at IS NULL \
             DO NOTHING RETURNING id",
        )
        .bind(writer.org_id)
        .bind(writer.workspace_id)
        .bind(id)
        .bind(schema_id)
        .bind(hidden.name)
        .bind(writer.principal)
        .fetch_optional(&mut *conn)
        .await?;
        if inserted.is_none() {
            continue;
        }
        let location = format!("o/{}/w/{}/v/{id}/", writer.org_id, writer.workspace_id);
        insert_volume(conn, writer, id, &location, false).await?;
        made.push(CreatedVolume {
            id,
            name: hidden.name.to_owned(),
            location,
        });
    }
    Ok(made)
}

/// Makes the `files` volume (versions on) of the personal schema `schema_id`, which the caller has just made in the
/// same transaction; `writer` is its person.
///
/// # Errors
/// The database failed.
pub(crate) async fn create_personal_files(
    conn: &mut PgConnection,
    writer: Writer,
    schema_id: Uuid,
) -> Result<(), sqlx::Error> {
    let id = Uuid::now_v7();
    let location = format!(
        "o/{}/w/{}/users/{}/v/{id}/",
        writer.org_id, writer.workspace_id, writer.principal
    );
    insert_object(conn, writer, schema_id, id, "files", "files").await?;
    insert_volume(conn, writer, id, &location, true).await
}

async fn lock(conn: &mut PgConnection, schema: &SchemaRow) -> Result<(), CreateVolumeError> {
    lock_live_schema(conn, schema).await.map_err(|e| match e {
        IcebergError::Store(e) => CreateVolumeError::Store(e),
        _ => CreateVolumeError::NoSuchSchema(schema.name.clone()),
    })
}

async fn insert_object(
    conn: &mut PgConnection,
    writer: Writer,
    schema_id: Uuid,
    id: Uuid,
    name: &str,
    name_key: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
         created_by) VALUES ($1, $2, $3, $4, 'volume', 'volume', $5, $6, $7, $7)",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(id)
    .bind(schema_id)
    .bind(name)
    .bind(name_key)
    .bind(writer.principal)
    .execute(conn)
    .await?;
    Ok(())
}

async fn insert_volume(
    conn: &mut PgConnection,
    writer: Writer,
    id: Uuid,
    location: &str,
    versions: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
         VALUES ($1, $2, $3, 'managed', $4, $5, $6)",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(id)
    .bind(location)
    .bind(versions)
    .bind(writer.principal)
    .execute(conn)
    .await?;
    Ok(())
}
