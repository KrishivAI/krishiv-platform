// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A file's versions that still have bytes, and a path's deleted files.

use std::collections::HashMap;

use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::volumes::FilePath;
use crate::volumes::api::VersionKind;

/// The most versions [`deleted_at`] gives with one deleted file.
pub const MAX_VERSIONS_OF_DELETED: u16 = 100;

/// A version with bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// The row's id, made while the file's row was locked: a later version has a later id.
    pub id: Uuid,
    /// `s<version_seq>`, or `x<store version id>` for an outside write no adoption saw.
    pub name: String,
    /// What made it.
    pub kind: VersionKind,
    /// When it was committed.
    pub committed_at: jiff::Timestamp,
    /// Its bytes, where they were recorded.
    pub size: Option<i64>,
    /// Who wrote it; `None` for bytes written outside the platform.
    pub written_by: Option<Uuid>,
    /// Whether no later write brought bytes: it is the file's head.
    pub head: bool,
}

/// Versions of one file, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Versions {
    /// The versions.
    pub versions: Vec<Version>,
    /// Whether older ones follow the last one.
    pub more: bool,
}

impl Versions {
    fn cut(mut versions: Vec<Version>, limit: u16) -> Self {
        let more = versions.len() > usize::from(limit);
        versions.truncate(usize::from(limit));
        Self { versions, more }
    }
}

/// A deleted file of a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedFile {
    /// The file's id.
    pub file_id: Uuid,
    /// The deleted row's token.
    pub version_token: Uuid,
    /// When it was deleted.
    pub deleted_at: jiff::Timestamp,
    /// Its newest versions, at most [`MAX_VERSIONS_OF_DELETED`].
    pub versions: Versions,
}

/// A page of a path's deleted files, the newest delete first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeletedPage {
    /// The files.
    pub files: Vec<DeletedFile>,
    /// Whether older deletes follow the last one.
    pub more: bool,
}

fn time(row: &PgRow, column: &str) -> Result<jiff::Timestamp, sqlx::Error> {
    jiff::Timestamp::from_microsecond(row.try_get(column)?)
        .map_err(|e| sqlx::Error::Decode(e.into()))
}

fn version(row: &PgRow) -> Result<Version, sqlx::Error> {
    let kind = match row.try_get::<&str, _>("kind")? {
        "outside" => VersionKind::Outside,
        _ => VersionKind::Save,
    };
    Ok(Version {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        kind,
        committed_at: time(row, "committed_us")?,
        size: row.try_get("size")?,
        written_by: row.try_get("created_by")?,
        head: row.try_get("head")?,
    })
}

/// A version's name as a caller gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionName {
    /// `s<version_seq>`.
    Seq(i64),
    /// `x<store version id>`: an outside write no adoption saw.
    Outside(String),
}

/// The name [`VersionName::parse`] reads.
impl std::fmt::Display for VersionName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Seq(seq) => write!(f, "s{seq}"),
            Self::Outside(id) => write!(f, "x{id}"),
        }
    }
}

impl VersionName {
    /// Reads a name [`Version::name`] can be; `None` for any other text.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        if let Some(id) = name.strip_prefix('x') {
            // Postgres text holds no U+0000.
            return (!id.is_empty() && !id.contains('\0')).then(|| Self::Outside(id.to_owned()));
        }
        let digits = name.strip_prefix('s')?;
        let seq: i64 = digits.parse().ok()?;
        (seq > 0 && digits == seq.to_string()).then_some(Self::Seq(seq))
    }
}

/// Where a version's bytes are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// The store key.
    pub key: String,
    /// The store's version id, of a version the path held.
    pub store_version: Option<String>,
    /// The `ETag` the object must have, where another object may stand at the key.
    pub etag: Option<String>,
    /// Its bytes, where they were recorded.
    pub size: Option<i64>,
}

/// What a file has under a version's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// The file never had it.
    Never,
    /// It has no bytes any more, or never had any of its own (a delete, a rename).
    Gone,
    /// Its bytes are held.
    Held {
        /// Where.
        source: Source,
        /// Whether no later write brought bytes: it is the file's head.
        head: bool,
    },
}

/// The rows of `file_versions n` of the file `f` that have bytes ([`with_bytes`]).
macro_rules! held {
    () => {
        "(n.kept AND n.kind IN ('save', 'outside') AND n.state <> 'skipped' \
          AND coalesce(n.version_seq::text, n.store_version_id) IS NOT NULL \
          AND (n.state = 'pending' OR n.versions_key IS NOT NULL \
               OR (n.state = 'copied' AND n.keeper_decided_at IS NULL \
                   AND (n.store_version_id IS NOT NULL \
                        OR (n.store_key, n.copied_etag) = (f.head_object, f.copied_etag)))))"
    };
}

/// Whether the row `file_versions n` is its file's head: no later write brought bytes.
macro_rules! head {
    () => {
        "(NOT EXISTS (SELECT 1 FROM file_versions l \
                      WHERE (l.org_id, l.workspace_id, l.file_id) = (n.org_id, n.workspace_id, n.file_id) \
                        AND l.kind IN ('save', 'outside') AND l.version_seq > n.version_seq) \
          AND n.version_seq IS NOT NULL)"
    };
}

pub(super) use {head, held};

/// Where the bytes of `file_id`'s version `name` are.
///
/// # Errors
/// The database failed.
pub async fn find(
    conn: &mut PgConnection,
    file_id: Uuid,
    name: &VersionName,
) -> Result<Lookup, sqlx::Error> {
    let (seq, outside) = match name {
        VersionName::Seq(seq) => (Some(*seq), None),
        VersionName::Outside(id) => (None, Some(id.as_str())),
    };
    // A version with a number goes by it, also where the store gave it an id.
    let row = sqlx::query(concat!(
        "SELECT n.state, n.store_key, n.store_version_id, n.versions_key, n.copied_etag, n.size, \
                h.staging_key, h.staged_etag, coalesce(",
        held!(),
        ", false) AS held, ",
        head!(),
        " AS head \
         FROM file_versions n \
         JOIN volume_files f ON (f.org_id, f.workspace_id, f.id) = (n.org_id, n.workspace_id, n.file_id) \
         LEFT JOIN file_write_handles h ON (h.org_id, h.workspace_id, h.id) \
                                         = (n.org_id, n.workspace_id, n.handle_id) \
         WHERE n.file_id = $1 \
           AND (n.version_seq = $2 OR (n.version_seq IS NULL AND n.store_version_id = $3))",
    ))
    .bind(file_id)
    .bind(seq)
    .bind(outside)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        // A number the file has given out, whose row is gone.
        let given: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM volume_files WHERE id = $1 AND version_seq >= $2)",
        )
        .bind(file_id)
        .bind(seq)
        .fetch_one(conn)
        .await?;
        return Ok(if given { Lookup::Gone } else { Lookup::Never });
    };
    if !row.try_get::<bool, _>("held")? {
        return Ok(Lookup::Gone);
    }
    let store_version: Option<String> = row.try_get("store_version_id")?;
    let versions_key: Option<String> = row.try_get("versions_key")?;
    let (key, store_version, etag) = if row.try_get::<&str, _>("state")? == "pending" {
        let Some(key) = row.try_get("staging_key")? else {
            return Ok(Lookup::Gone);
        };
        (key, None, row.try_get("staged_etag")?)
    } else if let Some(key) = versions_key {
        (key, None, None)
    } else if store_version.is_some() {
        (row.try_get("store_key")?, store_version, None)
    } else {
        (row.try_get("store_key")?, None, row.try_get("copied_etag")?)
    };
    Ok(Lookup::Held {
        source: Source {
            key,
            store_version,
            etag,
            size: row.try_get("size")?,
        },
        head: row.try_get("head")?,
    })
}

/// The versions of `files` that have bytes, newest first within a file, at most `limit` and one more of each.
///
/// Where a version's bytes are: its staging object while it is `pending`; its `versions_key`; or the
/// path at its store version id, until the version keeper decided to leave it. On a store that keeps no versions the
/// path holds one object, so only the version the file row says was copied there last has it.
///
/// Versions go newest first by row id (a UUID v7 minted in the save's own transaction). `version_seq` cannot be the
/// key: an outside write no adoption saw has none. Hosts whose clocks differ by more than a save's duration may list
/// two saves in the wrong order.
async fn with_bytes(
    conn: &mut PgConnection,
    files: &[Uuid],
    after: Option<Uuid>,
    limit: u16,
) -> Result<HashMap<Uuid, Vec<Version>>, sqlx::Error> {
    let rows = sqlx::query(concat!(
        "SELECT n.* FROM volume_files f CROSS JOIN LATERAL ( \
             SELECT n.file_id, n.id, n.kind, n.size, n.created_by, \
                    coalesce('s' || n.version_seq, 'x' || n.store_version_id) AS name, \
                    (extract(epoch FROM n.created_at) * 1000000)::bigint AS committed_us, ",
        head!(),
        " AS head \
             FROM file_versions n \
             WHERE (n.org_id, n.workspace_id, n.file_id) = (f.org_id, f.workspace_id, f.id) \
               AND ",
        held!(),
        " \
               AND ($2::uuid IS NULL OR n.id < $2) \
             ORDER BY n.id DESC LIMIT $3) n \
         WHERE f.id = ANY($1) ORDER BY n.file_id, n.id DESC",
    ))
    .bind(files)
    .bind(after)
    .bind(i64::from(limit) + 1)
    .fetch_all(conn)
    .await?;
    let mut found: HashMap<Uuid, Vec<Version>> = HashMap::new();
    for row in &rows {
        found
            .entry(row.try_get("file_id")?)
            .or_default()
            .push(version(row)?);
    }
    Ok(found)
}

/// The versions of file `file_id` that have bytes, newest first, older than the version row `after`; at most `limit`.
///
/// # Errors
/// The database failed.
pub async fn list(
    conn: &mut PgConnection,
    file_id: Uuid,
    after: Option<Uuid>,
    limit: u16,
) -> Result<Versions, sqlx::Error> {
    let mut found = with_bytes(conn, &[file_id], after, limit).await?;
    Ok(Versions::cut(
        found.remove(&file_id).unwrap_or_default(),
        limit,
    ))
}

/// The files deleted at `path`, the newest delete first, after the delete at `after` (its time and file id); at most
/// `limit`. A file with no version left is in it, with none; a row that never had a file is not.
///
/// # Errors
/// The database failed.
pub async fn deleted_at(
    conn: &mut PgConnection,
    volume_id: Uuid,
    path: &FilePath,
    after: Option<(jiff::Timestamp, Uuid)>,
    limit: u16,
) -> Result<DeletedPage, sqlx::Error> {
    let mut rows = sqlx::query(
        "SELECT id, version_token, deleted_us FROM ( \
             SELECT id, version_token, (extract(epoch FROM deleted_at) * 1000000)::bigint AS deleted_us \
             FROM volume_files WHERE volume_id = $1 AND path = $2 AND deleted_at IS NOT NULL AND version_seq > 0) f \
         WHERE $3::bigint IS NULL OR (deleted_us, id) < ($3, $4) \
         ORDER BY deleted_us DESC, id DESC LIMIT $5",
    )
    .bind(volume_id)
    .bind(path.as_str())
    .bind(after.map(|(at, _)| at.as_microsecond()))
    .bind(after.map(|(_, id)| id))
    .bind(i64::from(limit) + 1)
    .fetch_all(&mut *conn)
    .await?;
    let more = rows.len() > usize::from(limit);
    rows.truncate(usize::from(limit));
    let ids = rows
        .iter()
        .map(|r| r.try_get("id"))
        .collect::<Result<Vec<Uuid>, _>>()?;
    let mut found = with_bytes(conn, &ids, None, MAX_VERSIONS_OF_DELETED).await?;
    let files = rows
        .iter()
        .zip(ids)
        .map(|(row, file_id)| {
            Ok(DeletedFile {
                file_id,
                version_token: row.try_get("version_token")?,
                deleted_at: time(row, "deleted_us")?,
                versions: Versions::cut(
                    found.remove(&file_id).unwrap_or_default(),
                    MAX_VERSIONS_OF_DELETED,
                ),
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(DeletedPage { files, more })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_read_in_its_one_spelling() {
        assert_eq!(VersionName::parse("s12"), Some(VersionName::Seq(12)));
        assert_eq!(
            VersionName::parse("xabc.1"),
            Some(VersionName::Outside("abc.1".to_owned()))
        );
        for bad in [
            "",
            "s",
            "x",
            "12",
            "s0",
            "s-1",
            "s+1",
            "s01",
            "S1",
            "s1 ",
            "sx",
            "x\0",
            "s9223372036854775808",
        ] {
            assert_eq!(VersionName::parse(bad), None, "{bad:?}");
        }
    }
}
