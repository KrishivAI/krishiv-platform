// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a restored database says of files, for the check against the files that are there, and what the check
//! leaves behind: the tables that wait for an admin.
//!
//! The files are not in a backup: they are the ones of today. A table committed to after the backup has versions its
//! row does not know, and a commit made now would leave them out for good without a word. Such a table is marked
//! `reconciling`, so its commits are refused, until an admin accepts the older version ([`accept`]).

use jiff::Timestamp;
use sqlx::{Connection, PgConnection, Row};
use uuid::Uuid;

use super::{force, lift};
use crate::StoreError;

/// The tables read here. The policies are forced on the owner, who reads every organization's rows.
const READ: &str = "tables,volumes,volume_files,objects,schemas,catalogs";

/// A managed table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableFiles {
    /// Its id.
    pub id: Uuid,
    /// `catalog.schema.table`.
    pub name: String,
    /// Its folder.
    pub location: String,
    /// Its current metadata file; `None` before its first commit.
    pub metadata: Option<String>,
    /// That file's number; `None` before its first commit.
    pub version: Option<i64>,
}

/// A managed volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeFolder {
    /// Its id.
    pub id: Uuid,
    /// `catalog.schema.volume`.
    pub name: String,
    /// Its folder's key.
    pub location: String,
}

/// The object a volume's live file is read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeObject {
    /// The volume.
    pub volume: Uuid,
    /// The object's key.
    pub key: String,
    /// Its size as the database knows it.
    pub size: i64,
}

/// Every file and folder the database names, of every organization.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Named {
    /// The managed tables, dropped ones that can be brought back included.
    pub tables: Vec<TableFiles>,
    /// The managed volumes, likewise.
    pub volumes: Vec<VolumeFolder>,
    /// The live files of those volumes.
    pub objects: Vec<VolumeObject>,
}

/// A table whose commits are refused until [`accept`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    /// Its id.
    pub id: Uuid,
    /// `catalog.schema.table`.
    pub name: String,
}

/// Reads every file and folder the database names. `conn` is the owner's.
///
/// # Errors
/// The database refused a statement.
pub async fn named(conn: &mut PgConnection) -> Result<Named, StoreError> {
    let mut tx = conn.begin().await?;
    lift(&mut tx, READ).await?;
    let tables = sqlx::query(
        "SELECT t.object_id, c.name || '.' || s.name || '.' || o.name AS name, t.location, t.metadata_location, \
                t.metadata_version \
         FROM tables t \
         JOIN objects o ON (o.org_id, o.workspace_id, o.id) = (t.org_id, t.workspace_id, t.object_id) \
         JOIN schemas s ON (s.org_id, s.workspace_id, s.id) = (o.org_id, o.workspace_id, o.schema_id) \
         JOIN catalogs c ON (c.org_id, c.workspace_id, c.id) = (s.org_id, s.workspace_id, s.catalog_id) \
         WHERE t.managed ORDER BY t.object_id",
    )
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .map(|row| {
        Ok(TableFiles {
            id: row.try_get("object_id")?,
            name: row.try_get("name")?,
            location: row.try_get("location")?,
            metadata: row.try_get("metadata_location")?,
            version: row.try_get("metadata_version")?,
        })
    })
    .collect::<Result<_, sqlx::Error>>()?;
    let volumes = sqlx::query(
        "SELECT v.object_id, c.name || '.' || s.name || '.' || o.name AS name, v.location \
         FROM volumes v \
         JOIN objects o ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
         JOIN schemas s ON (s.org_id, s.workspace_id, s.id) = (o.org_id, o.workspace_id, o.schema_id) \
         JOIN catalogs c ON (c.org_id, c.workspace_id, c.id) = (s.org_id, s.workspace_id, s.catalog_id) \
         WHERE v.kind = 'managed' ORDER BY v.object_id",
    )
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .map(|row| {
        Ok(VolumeFolder {
            id: row.try_get("object_id")?,
            name: row.try_get("name")?,
            location: row.try_get("location")?,
        })
    })
    .collect::<Result<_, sqlx::Error>>()?;
    let objects = sqlx::query(
        "SELECT f.volume_id, f.head_object, f.size FROM volume_files f \
         JOIN volumes v ON (v.org_id, v.workspace_id, v.object_id) = (f.org_id, f.workspace_id, f.volume_id) \
         WHERE v.kind = 'managed' AND f.deleted_at IS NULL AND f.head_object IS NOT NULL",
    )
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .map(|row| {
        Ok(VolumeObject {
            volume: row.try_get("volume_id")?,
            key: row.try_get("head_object")?,
            size: row.try_get("size")?,
        })
    })
    .collect::<Result<_, sqlx::Error>>()?;
    force(&mut tx, READ).await?;
    tx.commit().await?;
    Ok(Named {
        tables,
        volumes,
        objects,
    })
}

/// Writes down that the files were checked, and makes the tables `newer` (id and the highest version there) wait.
/// Every check of a hold does so, as a table's files may be put back after the first; a table accepted in this hold is
/// left alone, and so is one whose row has reached that version since the files were read. `false`: nothing is held.
///
/// # Errors
/// The database refused a statement; nothing was changed.
pub async fn checked(
    conn: &mut PgConnection,
    now: Timestamp,
    newer: &[(Uuid, i64)],
) -> Result<bool, StoreError> {
    let mut tx = conn.begin().await?;
    // The row's lock keeps a release out until the tables are marked.
    let held = sqlx::query(
        "UPDATE restore_epoch SET checked_at = coalesce(checked_at, to_timestamp($1::bigint / 1000000.0)) \
         WHERE released_at IS NULL",
    )
    .bind(now.as_microsecond())
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if held && !newer.is_empty() {
        let (ids, highest): (Vec<Uuid>, Vec<i64>) = newer.iter().copied().unzip();
        lift(&mut tx, "tables").await?;
        sqlx::query(
            "UPDATE tables t SET reconciling = true \
             FROM unnest($1::uuid[], $2::bigint[]) AS n (id, highest), restore_epoch e \
             WHERE t.object_id = n.id AND coalesce(t.metadata_version, 0) < n.highest \
               AND e.released_at IS NULL AND n.id <> ALL (e.accepted)",
        )
        .bind(ids)
        .bind(highest)
        .execute(&mut *tx)
        .await?;
        force(&mut tx, "tables").await?;
    }
    tx.commit().await?;
    Ok(held)
}

/// The tables that wait, by name.
///
/// # Errors
/// The database refused a statement.
pub async fn waiting(conn: &mut PgConnection) -> Result<Vec<Waiting>, StoreError> {
    let mut tx = conn.begin().await?;
    lift(&mut tx, READ).await?;
    let waiting = sqlx::query(
        "SELECT t.object_id, c.name || '.' || s.name || '.' || o.name AS name \
         FROM tables t \
         JOIN objects o ON (o.org_id, o.workspace_id, o.id) = (t.org_id, t.workspace_id, t.object_id) \
         JOIN schemas s ON (s.org_id, s.workspace_id, s.id) = (o.org_id, o.workspace_id, o.schema_id) \
         JOIN catalogs c ON (c.org_id, c.workspace_id, c.id) = (s.org_id, s.workspace_id, s.catalog_id) \
         WHERE t.reconciling ORDER BY 2, 1",
    )
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .map(|row| {
        Ok(Waiting {
            id: row.try_get("object_id")?,
            name: row.try_get("name")?,
        })
    })
    .collect::<Result<_, sqlx::Error>>()?;
    force(&mut tx, READ).await?;
    tx.commit().await?;
    Ok(waiting)
}

/// Lets the table `id` take commits again, from the version its row names. The files of the newer versions stay.
/// `false`: no such table waits.
///
/// # Errors
/// The database refused a statement; nothing was changed.
pub async fn accept(conn: &mut PgConnection, id: Uuid) -> Result<bool, StoreError> {
    let mut tx = conn.begin().await?;
    // Locked before the tables, as in `checked` and a release.
    sqlx::query("SELECT 1 FROM restore_epoch WHERE released_at IS NULL FOR UPDATE")
        .execute(&mut *tx)
        .await?;
    lift(&mut tx, "tables").await?;
    let accepted =
        sqlx::query("UPDATE tables SET reconciling = false WHERE object_id = $1 AND reconciling")
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            > 0;
    force(&mut tx, "tables").await?;
    if accepted {
        sqlx::query(
            "UPDATE restore_epoch SET accepted = array_append(accepted, $1) WHERE released_at IS NULL",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(accepted)
}
