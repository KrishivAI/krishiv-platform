// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Saved queries and dashboards in Postgres: the current document, its version (the `ETag`) and the kept versions.
//!
//! Every call takes a connection inside the store's workspace transaction (row security sees one workspace) and
//! validates the full document before it writes. A save names the version it read (`If-Match`); a stale one is
//! refused before anything is written. Each save keeps a version row, except that a save by the same author within
//! a minute of when their last kept row was first written replaces that row's document: `n` has no gaps
//! and history only grows. The window does not slide: a replace leaves `started_at` alone. A restore always adds a
//! row: replacing the newest would drop the version it undoes.

use std::collections::BTreeMap;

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
    head: &'static str,
    list: &'static str,
    document: &'static str,
    named: &'static str,
    lock_id: &'static str,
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
                "SELECT o.name, o.document::text, o.version, o.created_by, p.kind, p.name, \
                 (extract(epoch FROM o.created_at) * 1000000)::bigint, \
                 (extract(epoch FROM o.updated_at) * 1000000)::bigint FROM ",
                $table,
                " o LEFT JOIN principals p ON p.org_id = o.org_id AND p.id = o.created_by \
                 WHERE o.org_id = $1 AND o.workspace_id = $2 AND o.id = $3 AND o.deleted_at IS NULL"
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
            head: concat!(
                "SELECT o.name, o.created_by, p.kind, p.name, (extract(epoch FROM o.created_at) * 1000000)::bigint, \
                 (extract(epoch FROM o.updated_at) * 1000000)::bigint FROM ",
                $table,
                " o LEFT JOIN principals p ON p.org_id = o.org_id AND p.id = o.created_by \
                 WHERE o.org_id = $1 AND o.workspace_id = $2 AND o.id = $3 AND o.deleted_at IS NULL"
            ),
            list: concat!(
                "SELECT o.id, o.name, o.document ->> 'title', o.version, o.created_by, p.kind, p.name, \
                 (extract(epoch FROM o.created_at) * 1000000)::bigint, \
                 (extract(epoch FROM o.updated_at) * 1000000)::bigint FROM ",
                $table,
                " o LEFT JOIN principals p ON p.org_id = o.org_id AND p.id = o.created_by \
                 WHERE o.org_id = $1 AND o.workspace_id = $2 AND o.deleted_at IS NULL \
                   AND ($3::uuid IS NULL OR o.created_by = $3) AND ($4::text IS NULL OR o.name = $4) \
                   AND ($5::text IS NULL OR o.name COLLATE \"C\" > $5) \
                 ORDER BY o.name COLLATE \"C\" LIMIT $6"
            ),
            document: concat!(
                "SELECT document::text FROM ",
                $table,
                " WHERE id = $1 AND deleted_at IS NULL"
            ),
            named: concat!(
                "SELECT id FROM ",
                $table,
                " WHERE name = $1 AND deleted_at IS NULL"
            ),
            lock_id: concat!(
                "SELECT id FROM ",
                $table,
                " WHERE id = $1 AND deleted_at IS NULL FOR UPDATE"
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

/// Who made a live object and when; times in microseconds since the Unix epoch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    /// Its creator.
    pub created_by: Uuid,
    /// The creator's principal kind; `None` when no principal row is left.
    pub created_by_kind: Option<String>,
    /// The creator's display name, as its kind.
    pub created_by_name: Option<String>,
    /// When it was created.
    pub created_micros: i64,
    /// When it last changed.
    pub updated_micros: i64,
}

/// One object in a list, without its document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListRow {
    /// The object's id.
    pub id: Uuid,
    /// Its name.
    pub name: String,
    /// Its document's title.
    pub title: String,
    /// The current version.
    pub version: u64,
    /// Who made it and when.
    pub head: Head,
}

/// Which objects a list keeps, and where it goes on.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListFilter<'a> {
    /// Only this principal's.
    pub created_by: Option<Uuid>,
    /// Only the one of this name.
    pub name: Option<&'a str>,
    /// Only names after this one.
    pub after: Option<&'a str>,
}

/// One kept version of an object.
#[derive(Clone, Debug, PartialEq)]
pub struct VersionRow {
    /// Counts from 1, without gaps.
    pub n: u64,
    /// Who saved it.
    pub author: Uuid,
    /// The author's principal kind; `None` when no principal row is left.
    pub author_kind: Option<String>,
    /// The author's display name, as its kind.
    pub author_name: Option<String>,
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
    /// A project declares the object, at this address: only a deploy changes or deletes it (`409`).
    #[error("a project manages the object as '{0}'")]
    Managed(String),
    /// The document reads a saved query that the workspace does not have, or starts to read one that its author may
    /// not read.
    #[error("there is no saved query '{0}'")]
    NoSavedQuery(String),
    /// The note is longer than 500 characters.
    #[error("a version note holds at most 500 characters, none of them U+0000")]
    Note,
    /// A stored document no longer reads as this crate's shape.
    #[error("a stored document does not read: {0}")]
    Json(#[from] serde_json::Error),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// Who writes a document, and which objects they may read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Author {
    /// The principal.
    pub id: Uuid,
    /// Whether they may read every saved query of the workspace, not only those they made.
    pub reads_all_queries: bool,
    /// Whether they may read every dashboard of the workspace, not only those they made.
    pub reads_all_dashboards: bool,
}

/// A principal alone reads only the objects they made.
impl From<Uuid> for Author {
    fn from(id: Uuid) -> Self {
        Self {
            id,
            reads_all_queries: false,
            reads_all_dashboards: false,
        }
    }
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
    author: impl Into<Author>,
    note: Option<&str>,
) -> Result<Stored<D>, StoreError> {
    check_create(name, note, document)?;
    let author = author.into();
    check_references(conn, (org_id, workspace_id), document, author, &[]).await?;
    let author = author.id;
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
    let read = read(conn, (org_id, workspace_id), id).await?;
    Ok(read.map(|(stored, _)| stored))
}

/// Reads a live object with who made it and when, in one statement, so the parts are of one version; `None` for an
/// unknown or deleted one.
///
/// # Errors
/// As [`get`].
pub async fn read<D: Document>(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: Uuid,
) -> Result<Option<(Stored<D>, Head)>, StoreError> {
    type Row = (
        String,
        String,
        i64,
        Uuid,
        Option<String>,
        Option<String>,
        i64,
        i64,
    );
    let row: Option<Row> = sqlx::query_as(D::KIND.sql().get)
        .bind(org_id)
        .bind(workspace_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
    row.map(
        |(
            name,
            document,
            version,
            created_by,
            created_by_kind,
            created_by_name,
            created_micros,
            updated_micros,
        )| {
            let stored = Stored {
                id,
                name,
                document: serde_json::from_str(&document)?,
                version: version_of(version),
            };
            let head = Head {
                created_by,
                created_by_kind,
                created_by_name,
                created_micros,
                updated_micros,
            };
            Ok((stored, head))
        },
    )
    .transpose()
}

/// The current document of a live object. The transaction's row security limits it to the
/// workspace.
pub(crate) async fn live_document<D: Document>(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<D>, StoreError> {
    let document: Option<String> = sqlx::query_scalar(D::KIND.sql().document)
        .bind(id)
        .fetch_optional(conn)
        .await?;
    Ok(document
        .map(|document| serde_json::from_str(&document))
        .transpose()?)
}

/// The live object named `name`, in the workspace of the transaction's row security.
pub(crate) async fn live_id(
    conn: &mut PgConnection,
    kind: Kind,
    name: &str,
) -> Result<Option<Uuid>, StoreError> {
    Ok(sqlx::query_scalar(kind.sql().named)
        .bind(name)
        .fetch_optional(conn)
        .await?)
}

/// [`lock_live`] in the workspace of the transaction's row security.
pub(crate) async fn lock_by_id(
    conn: &mut PgConnection,
    kind: Kind,
    id: Uuid,
) -> Result<(), StoreError> {
    sqlx::query(kind.sql().lock_id)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Replaces a live object's document under `If-Match` and keeps the version. `None` for an unknown or
/// deleted object.
///
/// # Errors
/// [`StoreError::Invalid`], [`StoreError::Managed`], [`StoreError::Stale`], [`StoreError::NoSavedQuery`], [`StoreError::Note`],
/// [`StoreError::Json`] for a current document that does not read, or a database error.
pub async fn save<D: Document + Clone>(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: Uuid,
    if_match: &IfMatch,
    document: &D,
    author: impl Into<Author>,
    note: Option<&str>,
) -> Result<Option<Stored<D>>, StoreError> {
    write(
        conn,
        (org_id, workspace_id),
        id,
        if_match,
        document,
        (author.into(), note),
        Keep::Fold,
    )
    .await
}

/// As [`save`], for a document of an old version: always a version of its own, so the newest one stays too.
///
/// # Errors
/// As [`save`].
pub async fn restore<D: Document + Clone>(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: Uuid,
    if_match: &IfMatch,
    document: &D,
    author: impl Into<Author>,
    note: Option<&str>,
) -> Result<Option<Stored<D>>, StoreError> {
    write(
        conn,
        (org_id, workspace_id),
        id,
        if_match,
        document,
        (author.into(), note),
        Keep::Add,
    )
    .await
}

/// How a write keeps its version.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keep {
    /// In the author's newest row when that was first written under a minute ago, else in a row of its own.
    Fold,
    /// In a row of its own.
    Add,
}

/// Refuses a change by hand of an object that a project declares. One that a rollback only kept is free to edit.
///
/// The caller holds the object's row lock.
pub(crate) async fn check_unmanaged(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    kind: &str,
    id: Uuid,
) -> Result<(), StoreError> {
    let address: Option<String> = sqlx::query_scalar(
        "SELECT address FROM managed_objects \
         WHERE org_id = $1 AND workspace_id = $2 AND object_kind = $3 AND object_id = $4 AND hold = 'declared'",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(kind)
    .bind(id)
    .fetch_optional(conn)
    .await?;
    match address {
        Some(address) => Err(StoreError::Managed(address)),
        None => Ok(()),
    }
}

async fn write<D: Document + Clone>(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: Uuid,
    if_match: &IfMatch,
    document: &D,
    (author, note): (Author, Option<&str>),
    keep: Keep,
) -> Result<Option<Stored<D>>, StoreError> {
    check_save(note, document)?;
    let Some((name, version)) = lock_live(conn, D::KIND, (org_id, workspace_id), id).await? else {
        return Ok(None);
    };
    check_unmanaged(conn, (org_id, workspace_id), D::KIND.word(), id).await?;
    if if_match.check(version).is_err() {
        return Err(StoreError::Stale);
    }
    // Read under the lock: the document this save replaces. One of a later release does not read, and is not replaced.
    let Some(current) = get::<D>(conn, (org_id, workspace_id), id).await? else {
        return Ok(None);
    };
    let had = current.document.saved_query_names();
    check_references(conn, (org_id, workspace_id), document, author, &had).await?;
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
        D::KIND.word(),
        id,
        &json,
        (author.id, note),
        keep,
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
/// [`StoreError::Managed`], [`StoreError::Stale`] or a database error.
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
    check_unmanaged(conn, (org_id, workspace_id), kind.word(), id).await?;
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

/// The columns of an object's name and [`Head`].
type HeadColumns = (String, Uuid, Option<String>, Option<String>, i64, i64);

/// The name of a live object, who made it and when; `None` for an unknown or deleted one.
///
/// # Errors
/// A database error.
pub async fn head(
    conn: &mut PgConnection,
    kind: Kind,
    (org_id, workspace_id): (Uuid, Uuid),
    id: Uuid,
) -> Result<Option<(String, Head)>, StoreError> {
    let row: Option<HeadColumns> = sqlx::query_as(kind.sql().head)
        .bind(org_id)
        .bind(workspace_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row.map(
        |(name, created_by, created_by_kind, created_by_name, created_micros, updated_micros)| {
            let head = Head {
                created_by,
                created_by_kind,
                created_by_name,
                created_micros,
                updated_micros,
            };
            (name, head)
        },
    ))
}

/// The columns of one [`ListRow`].
type ListColumns = (
    Uuid,
    String,
    Option<String>,
    i64,
    Uuid,
    Option<String>,
    Option<String>,
    i64,
    i64,
);

/// The live objects of a kind in the byte order of their names, at most `limit`.
///
/// # Errors
/// A database error.
pub async fn list(
    conn: &mut PgConnection,
    kind: Kind,
    (org_id, workspace_id): (Uuid, Uuid),
    filter: ListFilter<'_>,
    limit: u32,
) -> Result<Vec<ListRow>, StoreError> {
    let rows: Vec<ListColumns> = sqlx::query_as(kind.sql().list)
        .bind(org_id)
        .bind(workspace_id)
        .bind(filter.created_by)
        .bind(filter.name)
        .bind(filter.after)
        .bind(i64::from(limit))
        .fetch_all(&mut *conn)
        .await?;
    Ok(rows
        .into_iter()
        .map(
            |(
                id,
                name,
                title,
                version,
                created_by,
                created_by_kind,
                created_by_name,
                created_micros,
                updated_micros,
            )| ListRow {
                id,
                name,
                title: title.unwrap_or_default(),
                version: version_of(version),
                head: Head {
                    created_by,
                    created_by_kind,
                    created_by_name,
                    created_micros,
                    updated_micros,
                },
            },
        )
        .collect())
}

/// The columns of one [`VersionRow`].
type VersionColumns = (
    i64,
    Uuid,
    Option<String>,
    Option<String>,
    i64,
    Option<String>,
);

/// The same with the document's text.
type VersionDocumentColumns = (
    i64,
    Uuid,
    Option<String>,
    Option<String>,
    i64,
    Option<String>,
    String,
);

/// An object's kept versions before `before` (all when `None`), newest first, at most `limit`.
///
/// # Errors
/// A database error.
pub async fn versions(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: Uuid,
    before: Option<u64>,
    limit: u32,
) -> Result<Vec<VersionRow>, StoreError> {
    let before = before.map(|n| i64::try_from(n).unwrap_or(i64::MAX));
    let rows: Vec<VersionColumns> = sqlx::query_as(
        "SELECT v.n, v.author, p.kind, p.name, (extract(epoch FROM v.at) * 1000000)::bigint, v.note \
         FROM object_versions v LEFT JOIN principals p ON p.org_id = v.org_id AND p.id = v.author \
         WHERE v.org_id = $1 AND v.workspace_id = $2 AND v.object_id = $3 AND ($4::bigint IS NULL OR v.n < $4) \
         ORDER BY v.n DESC LIMIT $5",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(id)
    .bind(before)
    .bind(i64::from(limit))
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.into_iter().map(version_row).collect())
}

/// One kept version with its document as stored; `None` when the object has no version `n`.
///
/// # Errors
/// [`StoreError::Json`] for a document that is no JSON, or a database error.
pub async fn version(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: Uuid,
    n: u64,
) -> Result<Option<(VersionRow, serde_json::Value)>, StoreError> {
    let Ok(n) = i64::try_from(n) else {
        return Ok(None);
    };
    let row: Option<VersionDocumentColumns> = sqlx::query_as(
        "SELECT v.n, v.author, p.kind, p.name, (extract(epoch FROM v.at) * 1000000)::bigint, v.note, v.document::text \
         FROM object_versions v LEFT JOIN principals p ON p.org_id = v.org_id AND p.id = v.author \
         WHERE v.org_id = $1 AND v.workspace_id = $2 AND v.object_id = $3 AND v.n = $4",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(id)
    .bind(n)
    .fetch_optional(&mut *conn)
    .await?;
    row.map(|(n, author, kind, name, at, note, document)| {
        Ok((
            version_row((n, author, kind, name, at, note)),
            serde_json::from_str(&document)?,
        ))
    })
    .transpose()
}

/// Two kept versions' documents as stored, read in one statement so that no save comes between them: version `from`,
/// and version `to` (the newest when `None`) with its number. `None` when the object lacks either.
///
/// # Errors
/// As [`version`].
pub async fn version_pair(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    id: Uuid,
    from: u64,
    to: Option<u64>,
) -> Result<Option<(serde_json::Value, (u64, serde_json::Value))>, StoreError> {
    let (Ok(from), Ok(to)) = (i64::try_from(from), to.map(i64::try_from).transpose()) else {
        return Ok(None);
    };
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT n, document::text FROM object_versions \
         WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3 \
           AND (n = $4 OR n = COALESCE($5::bigint, (SELECT max(n) FROM object_versions \
                WHERE org_id = $1 AND workspace_id = $2 AND object_id = $3))) \
         ORDER BY n",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(id)
    .bind(from)
    .bind(to)
    .fetch_all(&mut *conn)
    .await?;
    let before = rows.iter().find(|(n, _)| *n == from);
    let after = match to {
        Some(to) => rows.iter().find(|(n, _)| *n == to),
        None => rows.last(),
    };
    let (Some((_, before)), Some((n, after))) = (before, after) else {
        return Ok(None);
    };
    Ok(Some((
        serde_json::from_str(before)?,
        (version_of(*n), serde_json::from_str(after)?),
    )))
}

/// A live saved query found by its name.
#[derive(Debug, Clone, PartialEq)]
pub struct NamedQuery {
    /// Who made it.
    pub created_by: Uuid,
    /// The current document.
    pub document: SavedQuery,
}

/// The live saved queries among `names`, by name.
///
/// # Errors
/// [`StoreError::Json`] for a stored document that no longer reads, or a database error.
pub async fn saved_queries_named(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    names: &[&str],
) -> Result<BTreeMap<String, NamedQuery>, StoreError> {
    if names.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows: Vec<(String, Uuid, String)> = sqlx::query_as(
        "SELECT name, created_by, document::text FROM saved_queries \
         WHERE org_id = $1 AND workspace_id = $2 AND name = ANY($3) AND deleted_at IS NULL",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(names)
    .fetch_all(&mut *conn)
    .await?;
    rows.into_iter()
        .map(|(name, created_by, document)| {
            let document = serde_json::from_str(&document)?;
            Ok((
                name,
                NamedQuery {
                    created_by,
                    document,
                },
            ))
        })
        .collect()
}

fn version_row(
    (n, author, author_kind, author_name, at_micros, note): VersionColumns,
) -> VersionRow {
    VersionRow {
        n: version_of(n),
        author,
        author_kind,
        author_name,
        at_micros,
        note,
    }
}

/// Locks a live object's row until the transaction ends; its name and version. What is read after it is what a save
/// in the same transaction replaces.
///
/// # Errors
/// A database error.
pub async fn lock_live(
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
pub(crate) async fn keep_version(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    kind: &str,
    id: Uuid,
    json: &str,
    (author, note): (Uuid, Option<&str>),
    keep: Keep,
) -> Result<(), StoreError> {
    let replaced = match keep {
        Keep::Add => 0,
        Keep::Fold => sqlx::query(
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
        .await?
        .rows_affected(),
    };
    if replaced == 0 {
        sqlx::query(
            "INSERT INTO object_versions (org_id, workspace_id, kind, object_id, n, document, author, note) \
             SELECT $1, $2, $3, $4, COALESCE(max(n), 0) + 1, $5::text::jsonb, $6, $7 FROM object_versions \
             WHERE org_id = $1 AND workspace_id = $2 AND object_id = $4",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(kind)
        .bind(id)
        .bind(json)
        .bind(author)
        .bind(note)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Refuses a document that reads a saved query the workspace does not have, or starts to read one its author may
/// not read: `had` are the names the document it replaces already reads. One statement and one answer for both, so
/// that the first name refused does not tell which it was. The rows found are share-locked, so none is deleted
/// before the caller's write commits.
async fn check_references<D: Document>(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    document: &D,
    author: Author,
    had: &[&str],
) -> Result<(), StoreError> {
    let names = document.saved_query_names();
    if names.is_empty() {
        return Ok(());
    }
    let found: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT name, created_by FROM saved_queries \
         WHERE org_id = $1 AND workspace_id = $2 AND name = ANY($3) AND deleted_at IS NULL FOR SHARE",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(&names)
    .fetch_all(&mut *conn)
    .await?;
    let readable = |name: &str| {
        found.iter().any(|(live, created_by)| {
            live == name
                && (author.reads_all_queries || *created_by == author.id || had.contains(&name))
        })
    };
    match names.iter().find(|name| !readable(name)) {
        Some(refused) => Err(StoreError::NoSavedQuery((*refused).to_owned())),
        None => Ok(()),
    }
}

pub(crate) fn check_note(note: Option<&str>) -> Result<(), StoreError> {
    if note.is_some_and(|n| n.contains('\0') || n.chars().count() > MAX_NOTE_CHARS) {
        return Err(StoreError::Note);
    }
    Ok(())
}

/// What [`create`] refuses before it asks the database anything.
///
/// # Errors
/// [`StoreError::Name`], [`StoreError::Note`], [`StoreError::Invalid`] or [`StoreError::Json`].
pub fn check_create<D: Document>(
    name: &str,
    note: Option<&str>,
    document: &D,
) -> Result<(), StoreError> {
    if crate::document::check_name(name).is_err() {
        return Err(StoreError::Name(name.to_owned()));
    }
    check_save(note, document)
}

/// What [`save`] and [`restore`] refuse before they ask the database anything.
///
/// # Errors
/// [`StoreError::Note`], [`StoreError::Invalid`] or [`StoreError::Json`].
pub fn check_save<D: Document>(note: Option<&str>, document: &D) -> Result<(), StoreError> {
    check_note(note)?;
    document.check()?;
    if holds_nul(&serde_json::to_value(document)?) {
        return Err(DocumentError::Nul.into());
    }
    Ok(())
}

/// Whether a text of `value`, a key included, holds U+0000: JSON can carry it and Postgres cannot store it.
pub(crate) fn holds_nul(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(text) => text.contains('\0'),
        serde_json::Value::Array(items) => items.iter().any(holds_nul),
        serde_json::Value::Object(fields) => fields
            .iter()
            .any(|(key, value)| key.contains('\0') || holds_nul(value)),
        _ => false,
    }
}

/// A stored version or `n`, always positive (the tables' checks).
pub(crate) fn version_of(stored: i64) -> u64 {
    u64::try_from(stored).unwrap_or_default()
}
