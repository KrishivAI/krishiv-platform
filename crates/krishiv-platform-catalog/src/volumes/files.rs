// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The database side of the files API: the volume a route names, its files by path,
//! one file, and a file's delete. A delete's bytes are the copy worker's step; until it runs, the delete's version
//! row is `pending`.
//!
//! A volume in the trash, a hidden volume and one under a dropped schema or catalog are absent here for
//! everyone, an admin too.

use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::quota::{self, ByteSource};
use crate::volumes::FilePath;
use crate::volumes::copy_loop;
use crate::volumes::handles::{HandleError, folder};

/// The most files one page holds.
pub const MAX_PAGE_SIZE: u16 = 1_000;

/// A volume with the objects above it and their owners: the path its access is decided on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeAt {
    /// The catalog.
    pub catalog_id: Uuid,
    /// Its kind (`managed`, `foreign`, ...): a foreign catalog is a kind of its own in an access path.
    pub catalog_kind: String,
    /// Its owner.
    pub catalog_owner: Uuid,
    /// The schema.
    pub schema_id: Uuid,
    /// Its owner.
    pub schema_owner: Uuid,
    /// The volume.
    pub volume_id: Uuid,
    /// Its owner.
    pub volume_owner: Uuid,
    /// The store location of its folder.
    pub location: String,
}

/// The live, visible volume `volume_id`; `None` when there is none.
///
/// # Errors
/// The database failed.
pub async fn volume_at(
    conn: &mut PgConnection,
    volume_id: Uuid,
) -> Result<Option<VolumeAt>, sqlx::Error> {
    sqlx::query(
        "SELECT c.id AS catalog_id, c.kind AS catalog_kind, c.owner_id AS catalog_owner, \
                s.id AS schema_id, s.owner_id AS schema_owner, \
                o.id AS volume_id, o.owner_id AS volume_owner, v.location \
         FROM volumes v \
         JOIN objects o ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
         JOIN schemas s ON (s.org_id, s.workspace_id, s.id) = (o.org_id, o.workspace_id, o.schema_id) \
         JOIN catalogs c ON (c.org_id, c.workspace_id, c.id) = (s.org_id, s.workspace_id, s.catalog_id) \
         WHERE v.object_id = $1 AND o.state = 'live' AND o.deleted_at IS NULL AND s.deleted_at IS NULL \
           AND c.deleted_at IS NULL AND NOT starts_with(o.name_key, '__') AND NOT starts_with(s.name_key, '__')",
    )
    .bind(volume_id)
    .fetch_optional(conn)
    .await?
    .map(|row| {
        Ok(VolumeAt {
            catalog_id: row.try_get("catalog_id")?,
            catalog_kind: row.try_get("catalog_kind")?,
            catalog_owner: row.try_get("catalog_owner")?,
            schema_id: row.try_get("schema_id")?,
            schema_owner: row.try_get("schema_owner")?,
            volume_id: row.try_get("volume_id")?,
            volume_owner: row.try_get("volume_owner")?,
            location: row.try_get("location")?,
        })
    })
    .transpose()
}

/// A live file with a head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    /// The path in the volume.
    pub path: String,
    /// The file's id, kept across moves.
    pub file_id: Uuid,
    /// Bytes of the head.
    pub size: i64,
    /// The token the next write or delete names.
    pub version_token: Uuid,
    /// The store key of the head's bytes.
    pub head_object: String,
    /// When the current version was made.
    pub modified_at: jiff::Timestamp,
    /// Who wrote the head; `None` for bytes written outside the platform.
    pub modified_by: Option<Uuid>,
}

impl File {
    fn read(row: &PgRow) -> Result<Self, sqlx::Error> {
        let micros: i64 = row.try_get("modified_us")?;
        Ok(Self {
            path: row.try_get("path")?,
            file_id: row.try_get("id")?,
            size: row.try_get("size")?,
            version_token: row.try_get("version_token")?,
            head_object: row.try_get("head_object")?,
            modified_at: jiff::Timestamp::from_microsecond(micros)
                .map_err(|e| sqlx::Error::Decode(e.into()))?,
            modified_by: row.try_get("head_written_by")?,
        })
    }
}

/// The smallest text after every text that starts with `prefix`, by bytes: its last character raised by one. `None`
/// when there is none (an empty prefix, or one of only U+10FFFF).
fn past_prefix(prefix: &str) -> Option<String> {
    // UTF-8 orders as its code points do, so the next character is the next text.
    let mut rest = prefix.chars();
    while let Some(last) = rest.next_back() {
        // A range of `char` steps over the surrogates.
        if let Some(next) = (last..=char::MAX).nth(1) {
            let mut past = rest.as_str().to_owned();
            past.push(next);
            return Some(past);
        }
    }
    None
}

/// A page of files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Page {
    /// The files, by the bytes of their paths.
    pub files: Vec<File>,
    /// Whether files follow the last one: the next page starts after its path.
    pub more: bool,
}

/// [`list`]'s question, with `$bound` as a further condition.
///
/// The order is by bytes (`COLLATE "C"`), as a store lists keys, whatever the database's locale. The version row gives
/// the time: `updated_at` also moves when the copy worker touches the file.
macro_rules! list_sql {
    ($bound:literal) => {
        concat!(
            "SELECT f.path, f.id, f.size, f.version_token, f.head_object, f.head_written_by, \
                    (extract(epoch FROM coalesce(n.created_at, f.updated_at)) * 1000000)::bigint AS modified_us \
             FROM volume_files f \
             LEFT JOIN file_versions n ON (n.org_id, n.workspace_id, n.file_id, n.version_seq) \
                                        = (f.org_id, f.workspace_id, f.id, f.version_seq) \
             WHERE f.volume_id = $1 AND f.deleted_at IS NULL AND f.head_object IS NOT NULL \
               AND f.path COLLATE \"C\" >= $2",
            $bound,
            " ORDER BY f.path COLLATE \"C\" LIMIT $3"
        )
    };
}

/// [`list`]'s question when no path ends the list: the volume, the first path, the most rows.
const LIST: &str = list_sql!("");

/// [`list`]'s question under a prefix: as `LIST`, then the path the list ends before. A statement of its own, not
/// an `OR` on a null: in a plan for any values, Postgres makes such an `OR` a filter, and a page reads on past the
/// prefix. Here both bounds are the index's (`volume_files_list_idx`) in every plan.
pub const LIST_BELOW: &str = list_sql!(" AND f.path COLLATE \"C\" < $4");

/// The files of a volume whose path starts with `prefix` (empty: all), by path, after the path `after`; at most
/// `limit` (1 to [`MAX_PAGE_SIZE`]). A file with no committed write is not in it. The caller has found the volume
/// ([`volume_at`]).
///
/// # Errors
/// The database failed.
pub async fn list(
    conn: &mut PgConnection,
    volume_id: Uuid,
    prefix: &str,
    after: Option<&str>,
    limit: u16,
) -> Result<Page, sqlx::Error> {
    let limit = limit.clamp(1, MAX_PAGE_SIZE);
    // `after` and the byte 1 is the smallest path past `after`: Postgres text holds no byte 0.
    let start = after
        .map(|path| format!("{path}\u{1}"))
        .filter(|past| past.as_str() > prefix)
        .unwrap_or_else(|| prefix.to_owned());
    let end = past_prefix(prefix);
    let mut query = sqlx::query(if end.is_some() { LIST_BELOW } else { LIST })
        .bind(volume_id)
        .bind(start)
        .bind(i64::from(limit) + 1);
    if let Some(end) = end {
        query = query.bind(end);
    }
    let rows = query.fetch_all(conn).await?;
    let mut files = rows.iter().map(File::read).collect::<Result<Vec<_>, _>>()?;
    let more = files.len() > usize::from(limit);
    files.truncate(usize::from(limit));
    Ok(Page { files, more })
}

/// One level of a volume: the files directly under a prefix, and the folders below it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Level {
    /// The files with no `/` after the prefix, by the bytes of their paths.
    pub files: Vec<File>,
    /// The folders, each once: the path up to and with the first `/` after the prefix.
    pub folders: Vec<String>,
    /// The last entry of the page (a file's path, or a folder with its `/`) when entries follow it: the next page's
    /// `after`.
    pub next: Option<String>,
}

/// One level of a volume, as a store lists with the delimiter `/`: files and folders are entries of one byte order,
/// and a page holds at most `limit` (1 to [`MAX_PAGE_SIZE`]) of both together, after the entry `after`. Each entry
/// is one step down the index, so a folder costs the same however many files it holds. The caller has found the
/// volume ([`volume_at`]).
///
/// # Errors
/// The database failed.
pub async fn level(
    conn: &mut PgConnection,
    volume_id: Uuid,
    prefix: &str,
    after: Option<&str>,
    limit: u16,
) -> Result<Level, sqlx::Error> {
    let limit = usize::from(limit.clamp(1, MAX_PAGE_SIZE));
    // The smallest path past an entry: after a folder `a/` that is `a0` (`0` is the byte after `/`), after a file
    // `a` it is `a` and the byte 1. The walk computes the same between its steps.
    let start = after
        .map(|entry| match entry.strip_suffix('/') {
            Some(folder) => format!("{folder}0"),
            None => format!("{entry}\u{1}"),
        })
        .filter(|past| past.as_str() > prefix)
        .unwrap_or_else(|| prefix.to_owned());
    let mut entries: Vec<String> = sqlx::query_scalar(
        "WITH RECURSIVE walk (entry, start, n) AS ( \
             SELECT NULL::text, $3::text, 0 \
             UNION ALL \
             SELECT e.entry, \
                    CASE WHEN right(e.entry, 1) = '/' THEN left(e.entry, -1) || '0' ELSE e.entry || chr(1) END, \
                    w.n + 1 \
             FROM walk w \
             CROSS JOIN LATERAL ( \
                 SELECT f.path FROM volume_files f \
                 WHERE f.volume_id = $1 AND f.deleted_at IS NULL AND f.head_object IS NOT NULL \
                   AND f.path COLLATE \"C\" >= w.start \
                 ORDER BY f.path COLLATE \"C\" LIMIT 1) p \
             CROSS JOIN LATERAL (SELECT substr(p.path, length($2) + 1) AS rest) r \
             CROSS JOIN LATERAL ( \
                 SELECT CASE WHEN strpos(r.rest, '/') = 0 THEN p.path \
                             ELSE $2 || left(r.rest, strpos(r.rest, '/')) END AS entry) e \
             WHERE w.n < $4 AND starts_with(p.path, $2)) \
         SELECT entry FROM walk WHERE n > 0 ORDER BY n",
    )
    .bind(volume_id)
    .bind(prefix)
    .bind(start)
    .bind(i32::try_from(limit + 1).unwrap_or(i32::MAX))
    .fetch_all(&mut *conn)
    .await?;
    let more = entries.len() > limit;
    entries.truncate(limit);
    let next = entries.last().filter(|_| more).cloned();
    let (folders, paths): (Vec<_>, Vec<_>) = entries.into_iter().partition(|e| e.ends_with('/'));
    let rows = sqlx::query(
        "SELECT f.path, f.id, f.size, f.version_token, f.head_object, f.head_written_by, \
                (extract(epoch FROM coalesce(n.created_at, f.updated_at)) * 1000000)::bigint AS modified_us \
         FROM volume_files f \
         LEFT JOIN file_versions n ON (n.org_id, n.workspace_id, n.file_id, n.version_seq) \
                                    = (f.org_id, f.workspace_id, f.id, f.version_seq) \
         WHERE f.volume_id = $1 AND f.deleted_at IS NULL AND f.head_object IS NOT NULL AND f.path = ANY($2) \
         ORDER BY f.path COLLATE \"C\"",
    )
    .bind(volume_id)
    .bind(&paths)
    .fetch_all(conn)
    .await?;
    Ok(Level {
        files: rows.iter().map(File::read).collect::<Result<_, _>>()?,
        folders,
        next,
    })
}

/// The folders of a volume on which the principal or a team of it has a grant of `verb` (`read` or `write`) or of
/// `MANAGE`, by the bytes of their paths, each with its closing `/`. A grant is a candidate only: the access decision says what it gives.
///
/// # Errors
/// The database failed.
pub async fn granted_folders(
    conn: &mut PgConnection,
    workspace_id: Uuid,
    volume_id: Uuid,
    principal_id: Uuid,
    verb: &str,
) -> Result<Vec<String>, sqlx::Error> {
    let under = format!("{volume_id}/");
    let objects: Vec<String> = sqlx::query_scalar(
        "SELECT object_id FROM grants \
         WHERE workspace_id = $4 AND object_type = 'volume_path' AND starts_with(object_id, $1) \
           AND verb IN (upper($3), 'MANAGE') \
           AND (grantee_id = $2 \
                OR grantee_id IN (SELECT team_id FROM team_members WHERE principal_id = $2)) \
         GROUP BY object_id ORDER BY object_id COLLATE \"C\"",
    )
    .bind(&under)
    .bind(principal_id)
    .bind(verb)
    .bind(workspace_id)
    .fetch_all(conn)
    .await?;
    Ok(objects
        .into_iter()
        .filter_map(|object| object.strip_prefix(&under).map(str::to_owned))
        .collect())
}

/// [`list`] over `folders` alone: by the bytes of their names, none inside another.
///
/// # Errors
/// The database failed.
pub async fn list_folders(
    conn: &mut PgConnection,
    volume_id: Uuid,
    folders: &[String],
    after: Option<&str>,
    limit: u16,
) -> Result<Page, sqlx::Error> {
    let limit = usize::from(limit.clamp(1, MAX_PAGE_SIZE));
    let mut found = Page::default();
    for folder in folders {
        // A full page still asks each folder left for one file: `more` must be true only when a file follows.
        let room = limit - found.files.len();
        let ask = u16::try_from(room.max(1)).unwrap_or(MAX_PAGE_SIZE);
        let page = list(conn, volume_id, folder, after, ask).await?;
        found.more = page.more || (room == 0 && !page.files.is_empty());
        found.files.extend(page.files.into_iter().take(room));
        if found.more {
            break;
        }
    }
    Ok(found)
}

/// [`level`] at a prefix above `folders` (as [`list_folders`] takes them): every entry is a folder on the way to one
/// of them, and only one that holds a file.
///
/// # Errors
/// The database failed.
pub async fn level_folders(
    conn: &mut PgConnection,
    volume_id: Uuid,
    prefix: &str,
    folders: &[String],
    after: Option<&str>,
    limit: u16,
) -> Result<Level, sqlx::Error> {
    let limit = usize::from(limit.clamp(1, MAX_PAGE_SIZE));
    let mut found = Level::default();
    for folder in folders {
        let rest = folder.strip_prefix(prefix).unwrap_or_default();
        let Some(slash) = rest.find('/') else {
            continue;
        };
        let entry = &folder[..prefix.len() + slash + 1];
        let listed = found.folders.last().is_some_and(|last| last == entry);
        if listed || after.is_some_and(|after| entry <= after) {
            continue;
        }
        if list(conn, volume_id, folder, None, 1)
            .await?
            .files
            .is_empty()
        {
            continue;
        }
        if found.folders.len() == limit {
            found.next = found.folders.last().cloned();
            break;
        }
        found.folders.push(entry.to_owned());
    }
    Ok(found)
}

/// The live file at `path`; `None` when there is none, or the path is in a reserved folder.
///
/// # Errors
/// The database failed.
pub async fn find(
    conn: &mut PgConnection,
    volume_id: Uuid,
    path: &FilePath,
) -> Result<Option<File>, sqlx::Error> {
    if !path.visible() {
        return Ok(None);
    }
    sqlx::query(
        "SELECT f.path, f.id, f.size, f.version_token, f.head_object, f.head_written_by, \
                (extract(epoch FROM coalesce(n.created_at, f.updated_at)) * 1000000)::bigint AS modified_us \
         FROM volume_files f \
         LEFT JOIN file_versions n ON (n.org_id, n.workspace_id, n.file_id, n.version_seq) \
                                    = (f.org_id, f.workspace_id, f.id, f.version_seq) \
         WHERE f.volume_id = $1 AND f.path = $2 AND f.deleted_at IS NULL AND f.head_object IS NOT NULL",
    )
    .bind(volume_id)
    .bind(path.as_str())
    .fetch_optional(conn)
    .await?
    .as_ref()
    .map(File::read)
    .transpose()
}

/// The path of file `file_id`, for a call that names the file by its id; `None` when it is not live.
///
/// # Errors
/// The database failed.
pub async fn path_of(
    conn: &mut PgConnection,
    file_id: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT path FROM volume_files WHERE id = $1 AND deleted_at IS NULL")
        .bind(file_id)
        .fetch_optional(conn)
        .await
}

/// A deleted file: what an undelete names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deleted {
    /// The file's id.
    pub file_id: Uuid,
    /// The deleted row's new token.
    pub version_token: Uuid,
    /// The delete's version number.
    pub version_seq: i64,
}

/// Deletes the file at `path` when its token is still `if_version`: the path is free at once, the head and
/// the versions stay for an undelete, its size leaves the schema's total, and a `delete` version waits for the copy worker. The delete is done here
/// only when nothing was ever at the path and nothing is on its way. The caller rolls back on any error.
///
/// # Errors
/// [`HandleError::Absent`] (no such volume or file), [`HandleError::Changed`] (another write landed), or the
/// database failed.
pub async fn delete(
    conn: &mut PgConnection,
    volume_id: Uuid,
    path: &FilePath,
    if_version: Uuid,
    principal_id: Uuid,
) -> Result<Deleted, HandleError> {
    if !path.visible() {
        return Err(HandleError::Absent);
    }
    let schema = quota::lock_of(&mut *conn, volume_id)
        .await?
        .ok_or(HandleError::Absent)?;
    // Then the volume's object, as in the cut and the commit: a drop waits for this or makes it find nothing.
    let location: String = sqlx::query_scalar(
        "SELECT v.location FROM volumes v \
         JOIN objects o ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
         WHERE v.object_id = $1 AND o.deleted_at IS NULL FOR SHARE OF o",
    )
    .bind(volume_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(HandleError::Absent)?;
    let file = sqlx::query(
        "SELECT id, version_token, version_seq, size, copied_etag IS NULL AS never_copied FROM volume_files \
         WHERE volume_id = $1 AND path = $2 AND deleted_at IS NULL AND head_object IS NOT NULL FOR UPDATE",
    )
    .bind(volume_id)
    .bind(path.as_str())
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(HandleError::Absent)?;
    if file.try_get::<Uuid, _>("version_token")? != if_version {
        return Err(HandleError::Changed);
    }
    let file_id: Uuid = file.try_get("id")?;
    let version_seq = file.try_get::<i64, _>("version_seq")? + 1;
    let done = file.try_get::<bool, _>("never_copied")?
        && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM file_versions WHERE file_id = $1 AND state = 'pending')",
        )
        .bind(file_id)
        .fetch_one(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO file_versions (org_id, workspace_id, id, file_id, version_seq, kind, kept, state, store_key, \
                                    created_by) \
         SELECT org_id, workspace_id, $2, id, $3, 'delete', false, $4, $5, $6 FROM volume_files WHERE id = $1",
    )
    .bind(file_id)
    .bind(Uuid::now_v7())
    .bind(version_seq)
    .bind(if done { "copied" } else { "pending" })
    .bind(format!("{}/{}", folder(&location), path.as_str()))
    .bind(principal_id)
    .execute(&mut *conn)
    .await?;
    let version_token = Uuid::new_v4();
    sqlx::query(
        "UPDATE volume_files SET deleted_at = clock_timestamp(), delete_done = $2, version_token = $3, \
                version_seq = $4, updated_at = clock_timestamp(), version = version + 1 WHERE id = $1",
    )
    .bind(file_id)
    .bind(done)
    .bind(version_token)
    .bind(version_seq)
    .execute(&mut *conn)
    .await?;
    let size = file.try_get::<Option<i64>, _>("size")?.unwrap_or(0);
    quota::add_bytes(
        &mut *conn,
        schema.schema_id,
        size.saturating_neg(),
        ByteSource::Delete,
    )
    .await?;
    if !done {
        copy_loop::wake(&mut *conn).await?;
    }
    Ok(Deleted {
        file_id,
        version_token,
        version_seq,
    })
}

#[cfg(test)]
mod tests {
    use super::past_prefix;

    #[test]
    fn the_text_past_a_prefix() {
        for (prefix, past) in [
            ("a/", Some("a0")),
            ("a", Some("b")),
            ("y\u{10FFFF}", Some("z")),
            ("\u{D7FF}", Some("\u{E000}")),
            ("\u{7F}", Some("\u{80}")),
            ("", None),
            ("\u{10FFFF}", None),
        ] {
            assert_eq!(past_prefix(prefix).as_deref(), past, "{prefix:?}");
        }
    }
}
