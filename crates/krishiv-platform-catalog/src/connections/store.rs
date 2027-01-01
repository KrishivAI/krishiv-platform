// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `connections` rows, read and written in the caller's workspace transaction.

use std::collections::BTreeMap;

use krishiv_platform_types::{PersonId, PlatformId, ServicePrincipalId};
use serde::de::DeserializeOwned;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::check::{Checked, Options};
use crate::context::store::{Author, Position, Tenant};

/// The constraint that lets one connection of a workspace read a database by default.
pub const READ_DEFAULT_INDEX: &str = "connections_read_default";

/// One connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionRow {
    /// Its id.
    pub id: Uuid,
    /// Its name as written.
    pub name: String,
    /// The name's key: unique in the workspace.
    pub name_key: String,
    /// Its kind.
    pub kind: String,
    /// The options that were set.
    pub options: Options,
    /// The secrets it signs in with: the id of each, by its slot.
    pub secret_refs: BTreeMap<String, Uuid>,
    /// The principal who owns it.
    pub owner_id: Uuid,
    /// Whether the owner is a person; else a service principal.
    pub owner_is_person: bool,
    /// When it was made.
    pub created_at: String,
    /// Its version.
    pub version: i64,
}

impl ConnectionRow {
    /// Where the connection stands in a list.
    #[must_use]
    pub fn list_position(&self) -> Position {
        Position {
            name_key: self.name_key.clone(),
            id: self.id,
        }
    }

    /// The owner's id, as the API writes it.
    #[must_use]
    pub fn owner(&self) -> String {
        if self.owner_is_person {
            PersonId::from_uuid(self.owner_id).to_string()
        } else {
            ServicePrincipalId::from_uuid(self.owner_id).to_string()
        }
    }
}

macro_rules! columns {
    () => {
        "connections.id, connections.name, connections.name_key, connections.kind, \
         connections.options::text AS options, connections.secret_refs::text AS secret_refs, connections.owner_id, \
         (SELECT p.kind = 'person' FROM principals p \
           WHERE p.org_id = connections.org_id AND p.id = connections.owner_id) AS owner_is_person, \
         to_char(connections.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at, \
         connections.version"
    };
}

fn json<T: DeserializeOwned>(row: &sqlx::postgres::PgRow, column: &str) -> Result<T, sqlx::Error> {
    serde_json::from_str(&row.try_get::<String, _>(column)?)
        .map_err(|e| sqlx::Error::Decode(Box::new(e)))
}

fn connection(row: &sqlx::postgres::PgRow) -> Result<ConnectionRow, sqlx::Error> {
    Ok(ConnectionRow {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        name_key: row.try_get("name_key")?,
        kind: row.try_get("kind")?,
        options: json(row, "options")?,
        secret_refs: json(row, "secret_refs")?,
        owner_id: row.try_get("owner_id")?,
        owner_is_person: row
            .try_get::<Option<bool>, _>("owner_is_person")?
            .unwrap_or(false),
        created_at: row.try_get("created_at")?,
        version: row.try_get("version")?,
    })
}

/// Up to `limit` connections after a place, in the order of their positions.
///
/// # Errors
/// The store failed.
pub async fn list(
    conn: &mut PgConnection,
    tenant: Tenant,
    after: Option<&Position>,
    limit: i64,
) -> Result<Vec<ConnectionRow>, sqlx::Error> {
    let rows = sqlx::query(concat!(
        "SELECT ",
        columns!(),
        " FROM connections \
         WHERE org_id = $4 AND workspace_id = $5 \
           AND ($1::text IS NULL OR name_key COLLATE \"C\" > $1 COLLATE \"C\" \
                OR (name_key COLLATE \"C\" = $1 COLLATE \"C\" AND id > $2)) \
         ORDER BY name_key COLLATE \"C\", id LIMIT $3"
    ))
    .bind(after.map(|p| p.name_key.as_str()))
    .bind(after.map(|p| p.id))
    .bind(limit)
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .fetch_all(&mut *conn)
    .await?;
    rows.iter().map(connection).collect()
}

/// The connection of the id.
///
/// # Errors
/// The store failed.
pub async fn get(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
) -> Result<Option<ConnectionRow>, sqlx::Error> {
    let row = sqlx::query(concat!(
        "SELECT ",
        columns!(),
        " FROM connections WHERE id = $1 AND org_id = $2 AND workspace_id = $3"
    ))
    .bind(id)
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(connection).transpose()
}

/// The connection of the id, locked until the transaction ends. Whoever makes something that needs the connection
/// takes a key-share lock of the row, so it waits for this one.
///
/// # Errors
/// The store failed.
pub async fn lock(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
) -> Result<Option<ConnectionRow>, sqlx::Error> {
    let row = sqlx::query(concat!(
        "SELECT ",
        columns!(),
        " FROM connections WHERE id = $1 AND org_id = $2 AND workspace_id = $3 FOR UPDATE OF connections"
    ))
    .bind(id)
    .bind(tenant.org_id).bind(tenant.workspace_id).fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(connection).transpose()
}

/// The connection with this name's key.
///
/// # Errors
/// The store failed.
pub async fn named(
    conn: &mut PgConnection,
    tenant: Tenant,
    name_key: &str,
) -> Result<Option<ConnectionRow>, sqlx::Error> {
    let row = sqlx::query(concat!(
        "SELECT ",
        columns!(),
        " FROM connections WHERE name_key = $1 AND org_id = $2 AND workspace_id = $3"
    ))
    .bind(name_key)
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(connection).transpose()
}

/// Holds off every change of the connection, and its deletion, until the transaction ends. `false` when there is none.
///
/// # Errors
/// The store failed.
pub async fn hold(conn: &mut PgConnection, tenant: Tenant, id: Uuid) -> Result<bool, sqlx::Error> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM connections WHERE id = $1 AND org_id = $2 AND workspace_id = $3 FOR SHARE",
    )
    .bind(id)
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(found.is_some())
}

/// The version of a secret's value that is the current one.
///
/// # Errors
/// The store failed.
pub(super) async fn secret_version(
    conn: &mut PgConnection,
    tenant: Tenant,
    secret: Uuid,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT current_version FROM secrets WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(secret)
    .fetch_optional(&mut *conn)
    .await
}

/// The refs as the column holds them.
fn refs(refs: &BTreeMap<String, Uuid>) -> Result<String, sqlx::Error> {
    serde_json::to_string(refs).map_err(|e| sqlx::Error::Encode(Box::new(e)))
}

fn text(options: &Options) -> Result<String, sqlx::Error> {
    serde_json::to_string(options).map_err(|e| sqlx::Error::Encode(Box::new(e)))
}

/// Makes a connection, owned by its author. The first one to a database is the one that reads it by default.
///
/// # Errors
/// The store failed; a unique violation when the workspace has a connection of that name, or when another first
/// connection to the same database is made at the same time ([`READ_DEFAULT_INDEX`]).
pub async fn insert(
    conn: &mut PgConnection,
    author: Author,
    new: &Checked,
    secret_refs: &BTreeMap<String, Uuid>,
) -> Result<ConnectionRow, sqlx::Error> {
    let row = sqlx::query(concat!(
        "INSERT INTO connections \
           (org_id, workspace_id, id, name, name_key, kind, options, secret_refs, owner_id, created_by, \
            database_identity, read_default) \
         VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6::jsonb, $7::jsonb, $8, $8, $9, \
                 NOT EXISTS (SELECT 1 FROM connections c \
                              WHERE c.org_id = $1 AND c.workspace_id = $2 \
                                AND c.database_identity = $9 AND c.read_default)) \
         RETURNING ",
        columns!()
    ))
    .bind(author.org_id)
    .bind(author.workspace_id)
    .bind(&new.name)
    .bind(&new.name_key)
    .bind(new.manifest.kind)
    .bind(text(&new.options)?)
    .bind(refs(secret_refs)?)
    .bind(author.principal_id)
    .bind(new.manifest.address(&new.options))
    .fetch_one(&mut *conn)
    .await?;
    connection(&row)
}

/// Writes the connection anew, one version later. Its kind and its owner stay. When `moved` is set it names another
/// database now, by its new address, and reads that one by default when no other connection does.
///
/// # Errors
/// As [`insert`].
pub async fn update(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
    new: &Checked,
    secret_refs: &BTreeMap<String, Uuid>,
    moved: bool,
) -> Result<ConnectionRow, sqlx::Error> {
    let identity = moved.then(|| new.manifest.address(&new.options));
    let row = sqlx::query(concat!(
        "UPDATE connections SET name = $2, name_key = $3, options = $4::jsonb, secret_refs = $5::jsonb, \
           database_identity = COALESCE($6, database_identity), \
           read_default = CASE WHEN $6::text IS NULL THEN read_default \
             ELSE NOT EXISTS (SELECT 1 FROM connections c \
                               WHERE c.org_id = $7 AND c.workspace_id = $8 \
                                 AND c.database_identity = $6 AND c.read_default AND c.id <> $1) END, \
           version = version + 1, updated_at = now() \
         WHERE id = $1 AND org_id = $7 AND workspace_id = $8 RETURNING ",
        columns!()
    ))
    .bind(id)
    .bind(&new.name)
    .bind(&new.name_key)
    .bind(text(&new.options)?)
    .bind(refs(secret_refs)?)
    .bind(identity)
    .bind(tenant.org_id).bind(tenant.workspace_id).fetch_one(&mut *conn)
    .await?;
    connection(&row)
}

/// Removes the connection.
///
/// # Errors
/// The store failed.
pub async fn delete(conn: &mut PgConnection, tenant: Tenant, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM connections WHERE id = $1 AND org_id = $2 AND workspace_id = $3")
        .bind(id)
        .bind(tenant.org_id)
        .bind(tenant.workspace_id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Whether a replication slot is recorded on the connection (`cdc_slots`).
///
/// # Errors
/// The store failed.
pub async fn has_slots(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM cdc_slots WHERE connection_id = $1 AND org_id = $2 AND workspace_id = $3)",
    )
    .bind(id)
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .fetch_one(&mut *conn)
    .await
}

/// Whether the platform made a replication slot through the connection, and its record is still there.
///
/// # Errors
/// The store failed.
pub async fn has_managed_slots(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM cdc_slots WHERE connection_id = $1 AND org_id = $2 AND workspace_id = $3 \
         AND origin = 'managed')",
    )
    .bind(id)
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .fetch_one(&mut *conn)
    .await
}

/// A foreign catalog.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ForeignCatalog {
    /// Its id.
    pub id: Uuid,
    /// The principal who owns it.
    pub owner_id: Uuid,
    /// Its name.
    pub name: String,
}

/// The foreign catalogs that read through the connection, by name.
///
/// # Errors
/// The store failed.
pub async fn catalogs_of(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
) -> Result<Vec<ForeignCatalog>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, owner_id, name FROM catalogs WHERE connection_id = $1 AND org_id = $2 AND workspace_id = $3 \
         ORDER BY name_key COLLATE \"C\", id",
    )
    .bind(id)
    .bind(tenant.org_id).bind(tenant.workspace_id).fetch_all(&mut *conn)
    .await
}

/// The live `generic` secret of this name, by the keys of its three parts.
///
/// # Errors
/// The store failed.
pub async fn secret_named(
    conn: &mut PgConnection,
    tenant: Tenant,
    [catalog, schema, secret]: [&str; 3],
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT o.id FROM catalogs c \
           JOIN schemas s ON (s.org_id, s.workspace_id, s.catalog_id) = (c.org_id, c.workspace_id, c.id) \
           JOIN objects o ON (o.org_id, o.workspace_id, o.schema_id) = (s.org_id, s.workspace_id, s.id) \
           JOIN secrets x ON (x.org_id, x.workspace_id, x.object_id) = (o.org_id, o.workspace_id, o.id) \
         WHERE c.org_id = $4 AND c.workspace_id = $5 \
           AND c.name_key = $1 AND s.name_key = $2 AND o.name_key = $3 \
           AND c.deleted_at IS NULL AND s.deleted_at IS NULL AND o.deleted_at IS NULL \
           AND o.kind = 'secret' AND o.state = 'live' AND x.secret_kind = 'generic'",
    )
    .bind(catalog)
    .bind(schema)
    .bind(secret)
    .bind(tenant.org_id).bind(tenant.workspace_id).fetch_optional(&mut *conn)
    .await
}

/// The names above and of each secret, as written: catalog, schema, secret.
///
/// # Errors
/// The store failed.
pub async fn secret_names(
    conn: &mut PgConnection,
    tenant: Tenant,
    ids: &[Uuid],
) -> Result<BTreeMap<Uuid, [String; 3]>, sqlx::Error> {
    let rows: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        "SELECT o.id, c.name, s.name, o.name FROM objects o \
           JOIN schemas s ON (s.org_id, s.workspace_id, s.id) = (o.org_id, o.workspace_id, o.schema_id) \
           JOIN catalogs c ON (c.org_id, c.workspace_id, c.id) = (s.org_id, s.workspace_id, s.catalog_id) \
         WHERE o.org_id = $2 AND o.workspace_id = $3 AND o.id = ANY($1) AND o.kind = 'secret'",
    )
    .bind(ids)
    .bind(tenant.org_id).bind(tenant.workspace_id).fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, catalog, schema, secret)| (id, [catalog, schema, secret]))
        .collect())
}
