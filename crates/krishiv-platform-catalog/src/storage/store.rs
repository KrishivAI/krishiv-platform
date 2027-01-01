// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `storage_credentials` and `external_locations` rows, read and written in the caller's workspace transaction.

use krishiv_platform_types::{PersonId, PlatformId, ServicePrincipalId};
use sqlx::PgConnection;
use uuid::Uuid;

use super::check::{CheckedCredential, StorageIdentity};
use crate::context::store::{Author, Position, Tenant};
use crate::location::Location;
use crate::names::Name;

/// The constraint that lets one location of a workspace have an address.
pub const LOCATION_URL_KEY: &str = "external_locations_org_id_workspace_id_url_key";

/// The owner's id, as the API writes it.
fn principal(id: Uuid, is_person: Option<bool>) -> String {
    if is_person.unwrap_or(false) {
        PersonId::from_uuid(id).to_string()
    } else {
        ServicePrincipalId::from_uuid(id).to_string()
    }
}

/// One storage credential.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct CredentialRow {
    /// Its id.
    pub id: Uuid,
    /// Its name as written.
    pub name: String,
    /// The name's key: unique in the workspace.
    pub name_key: String,
    /// Its cloud.
    pub cloud: String,
    /// The identity it names.
    #[sqlx(json)]
    pub identity: StorageIdentity,
    /// The principal who owns it.
    pub owner_id: Uuid,
    /// Whether the owner is a person; else a service principal.
    pub owner_is_person: Option<bool>,
    /// When it was made.
    pub created_at: String,
    /// Its version.
    pub version: i64,
}

impl CredentialRow {
    /// Where it stands in a list.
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
        principal(self.owner_id, self.owner_is_person)
    }
}

/// One external location.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct LocationRow {
    /// Its id.
    pub id: Uuid,
    /// Its name as written.
    pub name: String,
    /// The name's key: unique in the workspace.
    pub name_key: String,
    /// Its address, in its one form.
    pub url: String,
    /// The storage credential that reaches it.
    pub credential_id: Uuid,
    /// The principal who owns that credential.
    pub credential_owner_id: Uuid,
    /// Whether nothing may be written there.
    pub read_only: bool,
    /// The principal who owns it.
    pub owner_id: Uuid,
    /// Whether the owner is a person; else a service principal.
    pub owner_is_person: Option<bool>,
    /// When it was made.
    pub created_at: String,
    /// Its version.
    pub version: i64,
}

impl LocationRow {
    /// Where it stands in a list.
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
        principal(self.owner_id, self.owner_is_person)
    }
}

/// What the writes of a location store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewLocation {
    /// The name and its key.
    pub name: Name,
    /// The address.
    pub url: Location,
    /// The storage credential that reaches it.
    pub credential_id: Uuid,
    /// Whether nothing may be written there.
    pub read_only: bool,
}

macro_rules! credential_columns {
    () => {
        "storage_credentials.id, storage_credentials.name, storage_credentials.name_key, \
         storage_credentials.cloud, storage_credentials.identity, storage_credentials.owner_id, \
         (SELECT p.kind = 'person' FROM principals p \
           WHERE p.org_id = storage_credentials.org_id AND p.id = storage_credentials.owner_id) AS owner_is_person, \
         to_char(storage_credentials.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
           AS created_at, \
         storage_credentials.version"
    };
}

macro_rules! location_columns {
    () => {
        "external_locations.id, external_locations.name, external_locations.name_key, external_locations.url, \
         external_locations.credential_id, \
         (SELECT c.owner_id FROM storage_credentials c \
           WHERE c.org_id = external_locations.org_id AND c.workspace_id = external_locations.workspace_id \
             AND c.id = external_locations.credential_id) AS credential_owner_id, \
         external_locations.read_only, external_locations.owner_id, \
         (SELECT p.kind = 'person' FROM principals p \
           WHERE p.org_id = external_locations.org_id AND p.id = external_locations.owner_id) AS owner_is_person, \
         to_char(external_locations.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') \
           AS created_at, \
         external_locations.version"
    };
}

/// Up to `limit` storage credentials after a place, in the order of their positions.
///
/// # Errors
/// The store failed.
pub async fn credentials(
    conn: &mut PgConnection,
    tenant: Tenant,
    after: Option<&Position>,
    limit: i64,
) -> Result<Vec<CredentialRow>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT ",
        credential_columns!(),
        " FROM storage_credentials \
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
    .await
}

/// The storage credential of the id.
///
/// # Errors
/// The store failed.
pub async fn credential(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
) -> Result<Option<CredentialRow>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT ",
        credential_columns!(),
        " FROM storage_credentials WHERE id = $1 AND org_id = $2 AND workspace_id = $3"
    ))
    .bind(id)
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .fetch_optional(&mut *conn)
    .await
}

/// The id of the storage credential whose name has the key `name_key`.
///
/// # Errors
/// The store failed.
pub async fn credential_id_of_name(
    conn: &mut PgConnection,
    tenant: Tenant,
    name_key: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM storage_credentials WHERE name_key = $1 AND org_id = $2 AND workspace_id = $3",
    )
    .bind(name_key)
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .fetch_optional(&mut *conn)
    .await
}

/// The storage credential of the id, locked until the transaction ends. A location that is made on it takes a
/// key-share lock of the row, so it waits for this one.
///
/// # Errors
/// The store failed.
pub async fn lock_credential(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
) -> Result<Option<CredentialRow>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT ",
        credential_columns!(),
        " FROM storage_credentials WHERE id = $1 AND org_id = $2 AND workspace_id = $3 FOR UPDATE OF storage_credentials"
    ))
    .bind(id)
    .bind(tenant.org_id).bind(tenant.workspace_id).fetch_optional(&mut *conn)
    .await
}

/// Makes a storage credential, owned by its author.
///
/// # Errors
/// The store failed; a unique violation when the workspace has one of that name.
pub async fn insert_credential(
    conn: &mut PgConnection,
    author: Author,
    new: &CheckedCredential,
) -> Result<CredentialRow, sqlx::Error> {
    sqlx::query_as(concat!(
        "INSERT INTO storage_credentials \
           (org_id, workspace_id, id, name, name_key, cloud, identity, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6, $7, $7) RETURNING ",
        credential_columns!()
    ))
    .bind(author.org_id)
    .bind(author.workspace_id)
    .bind(&new.name.name)
    .bind(&new.name.key)
    .bind(&new.cloud)
    .bind(sqlx::types::Json(&new.identity))
    .bind(author.principal_id)
    .fetch_one(&mut *conn)
    .await
}

/// Writes the storage credential anew, one version later. Its cloud and its owner stay.
///
/// # Errors
/// As [`insert_credential`].
pub async fn update_credential(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
    new: &CheckedCredential,
) -> Result<CredentialRow, sqlx::Error> {
    sqlx::query_as(concat!(
        "UPDATE storage_credentials SET name = $2, name_key = $3, identity = $4, \
           version = version + 1, updated_at = now() \
         WHERE id = $1 AND org_id = $5 AND workspace_id = $6 RETURNING ",
        credential_columns!()
    ))
    .bind(id)
    .bind(&new.name.name)
    .bind(&new.name.key)
    .bind(sqlx::types::Json(&new.identity))
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .fetch_one(&mut *conn)
    .await
}

/// Removes the storage credential.
///
/// # Errors
/// The store failed; a foreign key violation when a location uses it.
pub async fn delete_credential(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM storage_credentials WHERE id = $1 AND org_id = $2 AND workspace_id = $3",
    )
    .bind(id)
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Up to `limit` external locations after a place, in the order of their positions.
///
/// # Errors
/// The store failed.
pub async fn locations(
    conn: &mut PgConnection,
    tenant: Tenant,
    after: Option<&Position>,
    limit: i64,
) -> Result<Vec<LocationRow>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT ",
        location_columns!(),
        " FROM external_locations \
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
    .await
}

/// The external location of the id.
///
/// # Errors
/// The store failed.
pub async fn location(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
) -> Result<Option<LocationRow>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT ",
        location_columns!(),
        " FROM external_locations WHERE id = $1 AND org_id = $2 AND workspace_id = $3"
    ))
    .bind(id)
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .fetch_optional(&mut *conn)
    .await
}

/// The id of the external location whose name has the key `name_key`.
///
/// # Errors
/// The store failed.
pub async fn location_id_of_name(
    conn: &mut PgConnection,
    tenant: Tenant,
    name_key: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM external_locations WHERE name_key = $1 AND org_id = $2 AND workspace_id = $3",
    )
    .bind(name_key)
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .fetch_optional(&mut *conn)
    .await
}

/// The external location of the id, locked until the transaction ends.
///
/// # Errors
/// The store failed.
pub async fn lock_location(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
) -> Result<Option<LocationRow>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT ",
        location_columns!(),
        " FROM external_locations WHERE id = $1 AND org_id = $2 AND workspace_id = $3 FOR UPDATE OF external_locations"
    ))
    .bind(id)
    .bind(tenant.org_id).bind(tenant.workspace_id).fetch_optional(&mut *conn)
    .await
}

/// Makes an external location, owned by its author. The caller has checked that it overlaps no other
/// ([`overlapping`]).
///
/// # Errors
/// The store failed; a unique violation when the workspace has a location of that name or address
/// ([`LOCATION_URL_KEY`]).
pub async fn insert_location(
    conn: &mut PgConnection,
    author: Author,
    new: &NewLocation,
) -> Result<LocationRow, sqlx::Error> {
    sqlx::query_as(concat!(
        "INSERT INTO external_locations \
           (org_id, workspace_id, id, name, name_key, url, credential_id, read_only, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6, $7, $8, $8) RETURNING ",
        location_columns!()
    ))
    .bind(author.org_id)
    .bind(author.workspace_id)
    .bind(&new.name.name)
    .bind(&new.name.key)
    .bind(new.url.as_str())
    .bind(new.credential_id)
    .bind(new.read_only)
    .bind(author.principal_id)
    .fetch_one(&mut *conn)
    .await
}

/// Writes the external location anew, one version later. Its owner stays.
///
/// # Errors
/// As [`insert_location`].
pub async fn update_location(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
    new: &NewLocation,
) -> Result<LocationRow, sqlx::Error> {
    sqlx::query_as(concat!(
        "UPDATE external_locations SET name = $2, name_key = $3, url = $4, credential_id = $5, read_only = $6, \
           version = version + 1, updated_at = now() \
         WHERE id = $1 AND org_id = $7 AND workspace_id = $8 RETURNING ",
        location_columns!()
    ))
    .bind(id)
    .bind(&new.name.name)
    .bind(&new.name.key)
    .bind(new.url.as_str())
    .bind(new.credential_id)
    .bind(new.read_only)
    .bind(tenant.org_id).bind(tenant.workspace_id).fetch_one(&mut *conn)
    .await
}

/// Removes the external location.
///
/// # Errors
/// The store failed.
pub async fn delete_location(
    conn: &mut PgConnection,
    tenant: Tenant,
    id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM external_locations WHERE id = $1 AND org_id = $2 AND workspace_id = $3",
    )
    .bind(id)
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Something that depends on another object, or stands in its way.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Other {
    /// Its id.
    pub id: Uuid,
    /// The principal who owns it.
    pub owner_id: Uuid,
    /// Its name.
    pub name: String,
}

/// The external locations that share files with this address: the same folder, one inside it or one around it. The one
/// of the id `except` is left out.
///
/// # Errors
/// The store failed.
pub async fn overlapping(
    conn: &mut PgConnection,
    tenant: Tenant,
    url: &Location,
    except: Option<Uuid>,
) -> Result<Vec<Other>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, owner_id, name FROM external_locations \
         WHERE org_id = $3 AND workspace_id = $4 \
           AND (starts_with(url || '/', $1 || '/') OR starts_with($1 || '/', url || '/')) \
           AND id IS DISTINCT FROM $2 \
         ORDER BY name_key COLLATE \"C\", id",
    )
    .bind(url.as_str())
    .bind(except)
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .fetch_all(&mut *conn)
    .await
}

/// The external locations that the storage credential reaches, by name.
///
/// # Errors
/// The store failed.
pub async fn locations_of(
    conn: &mut PgConnection,
    tenant: Tenant,
    credential: Uuid,
) -> Result<Vec<Other>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, owner_id, name FROM external_locations WHERE credential_id = $1 AND org_id = $2 AND workspace_id = $3 \
         ORDER BY name_key COLLATE \"C\", id",
    )
    .bind(credential)
    .bind(tenant.org_id).bind(tenant.workspace_id).fetch_all(&mut *conn)
    .await
}

/// The catalogs that keep their files in the external location, by name; those in the trash too, since they can come
/// back.
///
/// # Errors
/// The store failed.
pub async fn catalogs_of(
    conn: &mut PgConnection,
    tenant: Tenant,
    location: Uuid,
) -> Result<Vec<Other>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, owner_id, name FROM catalogs WHERE location_id = $1 AND org_id = $2 AND workspace_id = $3 \
         ORDER BY name_key COLLATE \"C\", id",
    )
    .bind(location)
    .bind(tenant.org_id).bind(tenant.workspace_id).fetch_all(&mut *conn)
    .await
}
