// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Saved queries and dashboards in Postgres: the current document, its version (the `ETag`) and the kept versions.
//!
//! Every call takes a connection inside the store's workspace transaction (row security sees one workspace) and
//! validates the full document before it writes. A save names the version it read (`If-Match`); a stale one is
//! refused before anything is written. Each save keeps a version row, except that a save by the same author within
//! a minute of when their last kept row was first written replaces that row's document: `n` has no gaps
//! and history only grows. The window does not slide: a replace leaves `started_at` alone.

use krishiv_platform_http::IfMatch;
use serde::Serialize;
use serde::de::DeserializeOwned;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::document::{Dashboard, DocumentError};
use crate::saved_query::SavedQuery;

/// The kinds of object this module stores, each in its own table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A row of `saved_queries`.
    SavedQuery,
    /// A row of `dashboards`.
    Dashboard,
}

impl Kind {
    /// The `object_versions.kind` word (and the audit records' prefix).
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::SavedQuery => "saved_query",
            Self::Dashboard => "dashboard",
        }
    }

    fn sql(self) -> &'static Statements {
        match self {
            Self::SavedQuery => &SAVED_QUERIES,
            Self::Dashboard => &DASHBOARDS,
        }
    }
}

/// One kind's statements, written out per table so that no statement is built at run time.
struct Statements {
    insert: &'static str,
    get: &'static str,
    save: &'static str,
    delete: &'static str,
    lock: &'static str,
}

macro_rules! statements {
    ($table:literal) => {
        Statements {
            insert: concat!(
                "INSERT INTO ",
                $table,
                " (org_id, workspace_id, id, name, document, created_by) VALUES ($1, $2, $3, $4, $5::text::jsonb, $6)"
            ),
            get: concat!(
                "SELECT name, document::text, version FROM ",
                $table,
                " WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL"
            ),
            save: concat!(
                "UPDATE ",
                $table,
                " SET document = $4::text::jsonb, version = version + 1, updated_at = statement_timestamp() \
                 WHERE org_id = $1 AND workspace_id = $2 AND id = $3 RETURNING version"
            ),
            delete: concat!(
                "UPDATE ",
                $table,
                " SET deleted_at = statement_timestamp(), version = version + 1, updated_at = statement_timestamp() \
                 WHERE org_id = $1 AND workspace_id = $2 AND id = $3"
            ),
            lock: concat!(
                "SELECT name, version FROM ",
                $table,
                " WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL FOR UPDATE"
            ),
        }
    };
}

static SAVED_QUERIES: Statements = statements!("saved_queries");
static DASHBOARDS: Statements = statements!("dashboards");

/// A document this module stores: its kind and its validation.
pub trait Document: Serialize + DeserializeOwned {
    /// Where it is stored.
    const KIND: Kind;

    /// The document's own check, run before every write.
    ///
    /// # Errors
    /// The first problem found.
    fn check(&self) -> Result<(), DocumentError>;

    /// The saved queries the document reads by name; a write checks that each is live in the workspace.
    fn saved_query_names(&self) -> Vec<&str> {
        Vec::new()
    }
}

impl Document for SavedQuery {
    const KIND: Kind = Kind::SavedQuery;

    fn check(&self) -> Result<(), DocumentError> {
        self.validate()
    }
}

impl Document for Dashboard {
    const KIND: Kind = Kind::Dashboard;

    fn check(&self) -> Result<(), DocumentError> {
        self.validate()
    }

    fn saved_query_names(&self) -> Vec<&str> {
        Dashboard::saved_query_names(self)
    }
}

/// A stored object: its current document and version.
#[derive(Clone, Debug, PartialEq)]
pub struct Stored<D> {
    /// The object's id.
    pub id: Uuid,
    /// The object's name, unique among the workspace's live objects of its kind.
    pub name: String,
    /// The current document.
    pub document: D,
    /// The current version: the `ETag`.
    pub version: u64,
}

/// One kept version of an object.
#[derive(Clone, Debug, PartialEq)]
pub struct VersionRow {
    /// Counts from 1, without gaps.
    pub n: u64,
    /// Who saved it.
    pub author: Uuid,
    /// When, in microseconds since the Unix epoch.
    pub at_micros: i64,
    /// The note given with the save.
    pub note: Option<String>,
}

/// Why a store call is refused.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The document fails its check.
    #[error(transparent)]
    Invalid(#[from] DocumentError),
    /// The name is not `[a-z][a-z0-9_]*` of at most 64 characters.
    #[error(
        "'{0}' is not a valid name: use lowercase letters, digits and _, starting with a letter"
    )]
    Name(String),
    /// A live object of the kind already has the name.
    #[error("the name '{0}' is taken")]
    NameTaken(String),
    /// The `If-Match` version is not the current one (`412`).
    #[error("the object changed since it was read")]
    Stale,
    /// The document reads a saved query that the workspace does not have.
    #[error("there is no saved query '{0}'")]
    NoSavedQuery(String),
    /// The note is longer than 500 characters.
    #[error("a version note holds at most 500 characters")]
    Note,
    /// A stored document no longer reads as this crate's shape.
    #[error("a stored document does not read: {0}")]
    Json(#[from] serde_json::Error),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// Most characters in a version note.
pub const MAX_NOTE_CHARS: usize = 500;

/// Creates an object at version 1 with its first kept version.
///
/// # Errors
/// [`StoreError::Invalid`], [`StoreError::Name`], [`StoreError::NameTaken`], [`StoreError::NoSavedQuery`],
/// [`StoreError::Note`] or a database error.
pub async fn create<D: Document + Clone>(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    name: &str,
    document: &D,
    author: Uuid,
    note: Option<&str>,
) -> Result<Stored<D>, StoreError> {
    if crate::document::check_name(name).is_err() {
        return Err(StoreError::Name(name.to_owned()));
    }
    check_note(note)?;
    document.check()?;
    check_references(conn, (org_id, workspace_id), document).await?;
    let json = serde_json::to_string(document)?;
    let id = Uuid::now_v7();
    let inserted = sqlx::query(D::KIND.sql().insert)
        .bind(org_id)
        .bind(workspace_id)
        .bind(id)
        .bind(name)
        .bind(json.as_str())
        .bind(author)
        .execute(&mut *conn)
        .await;
    if let Err(sqlx::Error::Database(e)) = &inserted
        && e.is_unique_violation()
        && e.constraint().is_some_and(|c| c.ends_with("_live_name"))
    {
        return Err(StoreError::NameTaken(name.to_owned()));
    }
    inserted?;
    sqlx::query(
        "INSERT INTO object_versions (org_id, workspace_id, kind, object_id, n, document, author, note) \
         VALUES ($1, $2, $3, $4, 1, $5::text::jsonb, $6, $7)",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(D::KIND.word())
    .bind(id)
    .bind(json.as_str())
    .bind(author)
    .bind(note)
    .execute(&mut *conn)
    .await?;
    Ok(Stored {
        id,
        name: name.to_owned(),
        document: document.clone(),
        version: 1,
    })
}

/// Reads a live object; `None` for an unknown or deleted one.
///
/// # Errors
/// [`StoreError::Json`] for a stored document that no longer reads, or a database error.
pub async fn get<D: Document>(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: Uuid,
) -> Result<Option<Stored<D>>, StoreError> {
    let row: Option<(String, String, i64)> = sqlx::query_as(D::KIND.sql().get)
        .bind(org_id)
        .bind(workspace_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
    row.map(|(name, document, version)| {
        Ok(Stored {
            id,
            name,
            document: serde_json::from_str(&document)?,
            version: version_of(version),
        })
    })
    .transpose()
}

/// Replaces a live object's document under `If-Match` and keeps the version. `None` for an unknown or
/// deleted object.
///
/// # Errors
/// [`StoreError::Invalid`], [`StoreError::Stale`], [`StoreError::NoSavedQuery`], [`StoreError::Note`] or a database
/// error.
pub async fn save<D: Document + Clone>(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: Uuid,
    if_match: &IfMatch,
    document: &D,
    author: Uuid,
    note: Option<&str>,
) -> Result<Option<Stored<D>>, StoreError> {
    check_note(note)?;
    document.check()?;
    let Some((name, version)) = lock_live(conn, D::KIND, (org_id, workspace_id), id).await? else {
        return Ok(None);
    };
    if if_match.check(version).is_err() {
        return Err(StoreError::Stale);
    }
    check_references(conn, (org_id, workspace_id), document).await?;
    let json = serde_json::to_string(document)?;
    let new_version: i64 = sqlx::query_scalar(D::KIND.sql().save)
        .bind(org_id)
        .bind(workspace_id)
        .bind(id)
        .bind(json.as_str())
        .fetch_one(&mut *conn)
        .await?;
    keep_version(
        conn,
        (org_id, workspace_id),
        D::KIND,
        id,
        &json,
        author,
        note,
    )
    .await?;
    Ok(Some(Stored {
        id,
        name,
        document: document.clone(),
        version: version_of(new_version),
    }))
}

/// Soft-deletes a live object under `If-Match`; its versions stay. `false` for an unknown or deleted object.
///
/// # Errors
/// [`StoreError::Stale`] or a database error.
pub async fn delete(
    conn: &mut PgConnection,
    kind: Kind,
    (org_id, workspace_id): (Uuid, Uuid),
    id: Uuid,
    if_match: &IfMatch,
) -> Result<bool, StoreError> {
    let Some((_, version)) = lock_live(conn, kind, (org_id, workspace_id), id).await? else {
        return Ok(false);
    };
    if if_match.check(version).is_err() {
        return Err(StoreError::Stale);
    }
    sqlx::query(kind.sql().delete)
        .bind(org_id)
        .bind(workspace_id)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(true)
}

/// An object's kept versions, newest first, at most `limit`.
///
/// # Errors
/// A database error.
pub async fn versions(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: Uuid,
    limit: u32,
) -> Result<Vec<VersionRow>, StoreError> {
    let rows: Vec<(i64, Uuid, i64, Option<String>)> = sqlx::query_as(
        "SELECT n, author, (extract(epoch FROM at) * 1000000)::bigint, note FROM object_versions \
         WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3 ORDER BY n DESC LIMIT $4",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(id)
    .bind(i64::from(limit))
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(n, author, at_micros, note)| VersionRow {
            n: version_of(n),
            author,
            at_micros,
            note,
        })
        .collect())
}

/// Locks a live object's row; its name and version.
async fn lock_live(
    conn: &mut PgConnection,
    kind: Kind,
    (org_id, workspace_id): (Uuid, Uuid),
    id: Uuid,
) -> Result<Option<(String, u64)>, StoreError> {
    let row: Option<(String, i64)> = sqlx::query_as(kind.sql().lock)
        .bind(org_id)
        .bind(workspace_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row.map(|(name, version)| (name, version_of(version))))
}

/// Keeps a save's version: replaces the author's last row when it is the newest and was first written under a
/// minute ago, otherwise adds row `n + 1`. The object's row lock (taken by the caller) orders concurrent saves; the
/// statements run after it is granted, so they see the previous save's rows and `statement_timestamp()` is later
/// than its stamp.
async fn keep_version(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    kind: Kind,
    id: Uuid,
    json: &str,
    author: Uuid,
    note: Option<&str>,
) -> Result<(), StoreError> {
    let replaced = sqlx::query(
        "UPDATE object_versions v \
         SET document = $4::text::jsonb, at = statement_timestamp(), note = COALESCE($6, v.note) \
         WHERE v.org_id = $1 AND v.workspace_id = $2 AND v.object_id = $3 AND v.author = $5 \
           AND v.started_at > statement_timestamp() - interval '1 minute' \
           AND v.n = (SELECT max(n) FROM object_versions \
                      WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3)",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(id)
    .bind(json)
    .bind(author)
    .bind(note)
    .execute(&mut *conn)
    .await?;
    if replaced.rows_affected() == 0 {
        sqlx::query(
            "INSERT INTO object_versions (org_id, workspace_id, kind, object_id, n, document, author, note) \
             SELECT $1, $2, $3, $4, COALESCE(max(n), 0) + 1, $5::text::jsonb, $6, $7 FROM object_versions \
             WHERE org_id = $1 AND workspace_id = $2 AND object_id = $4",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(kind.word())
        .bind(id)
        .bind(json)
        .bind(author)
        .bind(note)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Refuses a document that reads a saved query the workspace does not have. The rows found are share-locked, so
/// none is deleted before the caller's write commits.
async fn check_references<D: Document>(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    document: &D,
) -> Result<(), StoreError> {
    let names = document.saved_query_names();
    if names.is_empty() {
        return Ok(());
    }
    let found: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM saved_queries \
         WHERE org_id = $1 AND workspace_id = $2 AND name = ANY($3) AND deleted_at IS NULL FOR SHARE",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(&names)
    .fetch_all(&mut *conn)
    .await?;
    match names.iter().find(|n| !found.iter().any(|f| f == *n)) {
        Some(missing) => Err(StoreError::NoSavedQuery((*missing).to_owned())),
        None => Ok(()),
    }
}

fn check_note(note: Option<&str>) -> Result<(), StoreError> {
    if note.is_some_and(|n| n.chars().count() > MAX_NOTE_CHARS) {
        return Err(StoreError::Note);
    }
    Ok(())
}

/// A stored version or `n`, always positive (the tables' checks).
fn version_of(stored: i64) -> u64 {
    u64::try_from(stored).unwrap_or_default()
}
