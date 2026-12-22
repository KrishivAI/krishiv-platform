// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Write handles ("Ending a handle early"): one write of one file, whose bytes go to a staging object and become the
//! head at the commit, if the commit happens before the handle expires.
//!
//! Every function runs in the caller's workspace transaction and makes no store call: the two reads of a commit
//! (the staging object, the path) are the caller's, before it, and come in as [`Staged`]. **A refusal after the
//! first statement leaves the transaction changed: the caller rolls back on any error**, which also leaves the
//! handle `open` for a retry.
//!
//! Locks: in a commit the volume's schema (its byte total changes), the volume's object `FOR SHARE` (a drop's
//! `UPDATE` waits), then the handle, then the file. Who may write is the caller's gate, not checked here. The
//! presence row a notebook's cut reads comes with its table. The commit's `pending` version row is the copy loop's work
//! item; [`copy_loop::wake`] makes the loop look at once.

use std::time::Duration;

use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::quota::{self, ByteSource, OverQuota};
use crate::volumes::copy_loop;
use crate::volumes::path::FilePath;

/// The longest a handle lives; a caller may ask for less.
pub const MAX_LIFETIME: Duration = Duration::from_mins(5);

/// How long the handle of a copy from a version lives: the copy's and its commit's time.
const COPY_LIFETIME: Duration = Duration::from_mins(15);

/// Why a handle call was refused.
#[derive(Debug, thiserror::Error)]
pub enum HandleError {
    /// The volume, the file or the handle does not exist (or its volume is in the trash).
    #[error("the file or its volume does not exist")]
    Absent,
    /// The path is in `.staging/` or `.versions/` (the hidden folders).
    #[error("the path is in a reserved folder")]
    PathReserved,
    /// The file is not the version the write replaces.
    #[error("the file was changed by another write")]
    Changed,
    /// The handle is not open, or expired: a new handle is needed.
    #[error("the write handle has ended")]
    Ended,
    /// The staged bytes have no SHA-256 on a handle a client filled.
    #[error("the staged bytes have no SHA-256 checksum")]
    ChecksumMissing,
    /// The write would take the volume's personal schema over its limit.
    #[error(transparent)]
    OverQuota(#[from] OverQuota),
    /// The store failed.
    #[error(transparent)]
    Store(#[from] sqlx::Error),
}

impl HandleError {
    /// The error class of the platform API (`None`: a plain `404` or `500`).
    #[must_use]
    pub const fn class(&self) -> Option<&'static str> {
        match self {
            Self::PathReserved => Some("KRISHIV_NAME_RESERVED"),
            Self::Changed => Some("KRISHIV_FILE_CHANGED"),
            Self::Ended => Some("KRISHIV_FILE_HANDLE_ENDED"),
            Self::ChecksumMissing => Some("KRISHIV_FILE_CHECKSUM_MISSING"),
            Self::Absent | Self::OverQuota(_) | Self::Store(_) => None,
        }
    }
}

/// A write to start.
#[derive(Debug, Clone)]
pub struct Cut<'a> {
    /// The volume.
    pub volume_id: Uuid,
    /// The file's path in it.
    pub path: &'a FilePath,
    /// Who writes.
    pub principal_id: Uuid,
    /// The token of the version the write replaces; `None` for a new file.
    pub if_version: Option<Uuid>,
    /// The write replaces the head without keeping it, when the head is the same person's and not a kept
    /// version; else it is an ordinary write that keeps it.
    pub replace_head: bool,
    /// How long the handle is good for, at most [`MAX_LIFETIME`] (an upload's: at most
    /// [`crate::volumes::uploads::UPLOAD_LIFETIME`]).
    pub lifetime: Duration,
}

/// A cut handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handle {
    /// Its id.
    pub id: Uuid,
    /// The file it writes.
    pub file_id: Uuid,
    /// The one store key the bytes go to.
    pub staging_key: String,
    /// When it ends, in microseconds since the epoch.
    pub expires_at_micros: i64,
}

/// What the commit's read (i) found at the staging key.
#[derive(Debug, Clone)]
pub struct Staged<'a> {
    /// The object's `ETag`.
    pub etag: &'a str,
    /// Its size.
    pub size: i64,
    /// Its SHA-256 as the store gives it (a composite for an upload in parts).
    pub checksum: Option<&'a str>,
}

/// A committed write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Committed {
    /// The file.
    pub file_id: Uuid,
    /// Its new token.
    pub version_token: Uuid,
    /// Its new version number.
    pub version_seq: i64,
}

/// The folder of a volume, without the trailing `/`.
pub(super) fn folder(location: &str) -> &str {
    location.trim_end_matches('/')
}

/// Cuts a handle. A new path's file row is made here, headless (`version_seq` 0, shown by no list or read): two
/// first writes share it and its token decides between their commits.
///
/// # Errors
/// [`HandleError::PathReserved`], [`HandleError::Absent`] (no live volume, or
/// `if_version` at a path with no file), [`HandleError::Changed`] (`if_version` is not the file's, or a new file's
/// path has one), or the store failed.
pub async fn cut(conn: &mut PgConnection, cut: &Cut<'_>) -> Result<Handle, HandleError> {
    cut_capped(conn, cut, MAX_LIFETIME).await
}

/// [`cut`] with the handle's life capped at `cap` instead of [`MAX_LIFETIME`] (an upload's handle,
/// [`crate::volumes::uploads::UPLOAD_LIFETIME`]).
pub(crate) async fn cut_capped(
    conn: &mut PgConnection,
    cut: &Cut<'_>,
    cap: Duration,
) -> Result<Handle, HandleError> {
    if !cut.path.visible() {
        return Err(HandleError::PathReserved);
    }
    let location: String = sqlx::query_scalar(
        "SELECT v.location FROM volumes v JOIN objects o \
         ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
         WHERE v.object_id = $1 AND o.deleted_at IS NULL FOR SHARE OF o",
    )
    .bind(cut.volume_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(HandleError::Absent)?;
    if cut.if_version.is_none() {
        sqlx::query(
            "INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token, created_by) \
             SELECT org_id, workspace_id, $2, object_id, $3, $4, $5 FROM volumes WHERE object_id = $1 \
             ON CONFLICT (org_id, workspace_id, volume_id, path) WHERE deleted_at IS NULL DO NOTHING",
        )
        .bind(cut.volume_id)
        .bind(Uuid::now_v7())
        .bind(cut.path.as_str())
        .bind(Uuid::new_v4())
        .bind(cut.principal_id)
        .execute(&mut *conn)
        .await?;
    }
    // A headless row is no file to a caller that names a version.
    let file = sqlx::query(
        "SELECT id, version_token, version_seq FROM volume_files \
         WHERE volume_id = $1 AND path = $2 AND deleted_at IS NULL FOR SHARE",
    )
    .bind(cut.volume_id)
    .bind(cut.path.as_str())
    .fetch_optional(&mut *conn)
    .await?;
    let (file_id, token) = match (file, cut.if_version) {
        // Headless: only a first write may take it.
        (Some(f), None) if f.try_get::<i64, _>("version_seq")? == 0 => {
            (f.try_get("id")?, f.try_get("version_token")?)
        }
        (Some(f), Some(want)) if f.try_get::<i64, _>("version_seq")? > 0 => {
            if f.try_get::<Uuid, _>("version_token")? != want {
                return Err(HandleError::Changed);
            }
            (f.try_get("id")?, want)
        }
        (None | Some(_), Some(_)) => return Err(HandleError::Absent),
        // A file is there, or the headless row went between the two statements.
        (None | Some(_), None) => return Err(HandleError::Changed),
    };
    let writes = Writes {
        file_id,
        principal_id: cut.principal_id,
        token,
        replace_head: cut.replace_head,
        source: None,
        put_back: false,
        lifetime: cut.lifetime.min(cap),
    };
    insert(conn, &location, &writes).await
}

/// Cuts the handle of a copy from a version of `file_id`, live or deleted, whose token is `token`: `platformd`
/// fills its staging object from the store key `source`, so its commit takes one with no checksum. The caller has
/// locked the volume and the file. A `put_back` handle (a Git put-back's write, set only by
/// [`crate::volumes::put_back`]) is not checked against the schema's quota; its bytes still count.
pub(super) async fn cut_copy(
    conn: &mut PgConnection,
    file_id: Uuid,
    principal_id: Uuid,
    token: Uuid,
    location: &str,
    source: &str,
    put_back: bool,
) -> Result<Handle, HandleError> {
    let writes = Writes {
        file_id,
        principal_id,
        token,
        replace_head: false,
        source: Some(source),
        put_back,
        lifetime: COPY_LIFETIME,
    };
    insert(conn, location, &writes).await
}

/// [`cut_copy`] for a file not yet at `path`: its row is made headless, as a first write's cut makes it.
/// [`HandleError::Changed`] when the path has a file. The caller has locked the volume.
pub(super) async fn cut_new_copy(
    conn: &mut PgConnection,
    volume_id: Uuid,
    path: &FilePath,
    principal_id: Uuid,
    location: &str,
    source: &str,
    put_back: bool,
) -> Result<Handle, HandleError> {
    if !path.visible() {
        return Err(HandleError::PathReserved);
    }
    sqlx::query(
        "INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token, created_by) \
         SELECT org_id, workspace_id, $2, object_id, $3, $4, $5 FROM volumes WHERE object_id = $1 \
         ON CONFLICT (org_id, workspace_id, volume_id, path) WHERE deleted_at IS NULL DO NOTHING",
    )
    .bind(volume_id)
    .bind(Uuid::now_v7())
    .bind(path.as_str())
    .bind(Uuid::new_v4())
    .bind(principal_id)
    .execute(&mut *conn)
    .await?;
    let (file_id, token, version_seq): (Uuid, Uuid, i64) = sqlx::query_as(
        "SELECT id, version_token, version_seq FROM volume_files \
         WHERE volume_id = $1 AND path = $2 AND deleted_at IS NULL FOR SHARE",
    )
    .bind(volume_id)
    .bind(path.as_str())
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(HandleError::Changed)?;
    if version_seq > 0 {
        return Err(HandleError::Changed);
    }
    let writes = Writes {
        file_id,
        principal_id,
        token,
        replace_head: false,
        source: Some(source),
        put_back,
        lifetime: COPY_LIFETIME,
    };
    insert(conn, location, &writes).await
}

/// A handle's row to write.
struct Writes<'a> {
    file_id: Uuid,
    principal_id: Uuid,
    token: Uuid,
    replace_head: bool,
    source: Option<&'a str>,
    put_back: bool,
    lifetime: Duration,
}

async fn insert(
    conn: &mut PgConnection,
    location: &str,
    writes: &Writes<'_>,
) -> Result<Handle, HandleError> {
    let id = Uuid::now_v7();
    let staging_key = format!("{}/.staging/{id}", folder(location));
    let lifetime = i64::try_from(writes.lifetime.as_micros()).unwrap_or(0);
    let expires_at_micros: i64 = sqlx::query_scalar(
        "INSERT INTO file_write_handles (org_id, workspace_id, id, file_id, principal_id, if_version, replace_head, \
                                         staging_key, expires_at, source_object, put_back, created_by) \
         SELECT org_id, workspace_id, $1, id, $3, $4, $5, $6, clock_timestamp() + $7 * interval '1 microsecond', \
                $8, $9, $3 \
         FROM volume_files WHERE id = $2 \
         RETURNING (extract(epoch FROM expires_at) * 1000000)::bigint",
    )
    .bind(id)
    .bind(writes.file_id)
    .bind(writes.principal_id)
    .bind(writes.token)
    .bind(writes.replace_head)
    .bind(&staging_key)
    .bind(lifetime)
    .bind(writes.source)
    .bind(writes.put_back)
    .fetch_one(conn)
    .await?;
    Ok(Handle {
        id,
        file_id: writes.file_id,
        staging_key,
        expires_at_micros,
    })
}

/// Commits a handle: the staged bytes are the file's head, and its version row waits for the copy
/// worker (`pending`), and its bytes count in the schema's total. The expiry is read with `clock_timestamp()` here, so the commit, not the upload, must be in
/// time. The caller rolls back on any error.
///
/// # Errors
/// [`HandleError::Absent`] (no such handle of the file, or its volume was dropped), [`HandleError::Ended`],
/// [`HandleError::ChecksumMissing`], [`HandleError::Changed`] (another write landed since the cut),
/// [`HandleError::OverQuota`], or the store failed.
pub async fn commit(
    conn: &mut PgConnection,
    file_id: Uuid,
    handle_id: Uuid,
    staged: &Staged<'_>,
) -> Result<Committed, HandleError> {
    commit_onto(conn, file_id, handle_id, staged, Onto::Live).await
}

/// [`commit`] onto a deleted file (undelete): the row is live again at its path, the staged bytes its head.
/// With `replaces`, the object the row says is at the path is the one adopted behind the delete, which the copy worker
/// then replaces; else the path is empty and the worker's copy makes a new object. A path's row that has no file yet (an
/// upload began there) gives way, and that upload's commit finds another write was first.
///
/// # Errors
/// As [`commit`]; [`HandleError::Changed`] also when the path has a file.
pub(super) async fn commit_undelete(
    conn: &mut PgConnection,
    file_id: Uuid,
    handle_id: Uuid,
    staged: &Staged<'_>,
    replaces: bool,
) -> Result<Committed, HandleError> {
    commit_onto(conn, file_id, handle_id, staged, Onto::Deleted { replaces }).await
}

/// The file a commit writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Onto {
    Live,
    Deleted { replaces: bool },
}

/// Ends the rows at `paths` that have no file yet (an upload began there): the path is free for a file that comes back
/// or moves in, and that upload's commit finds no file.
pub(super) async fn give_way(
    conn: &mut PgConnection,
    volume_id: Uuid,
    paths: &[&str],
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE volume_files SET deleted_at = clock_timestamp(), delete_done = true, \
                updated_at = clock_timestamp(), version = version + 1 \
         WHERE volume_id = $1 AND path = ANY($2) AND deleted_at IS NULL AND version_seq = 0",
    )
    .bind(volume_id)
    .bind(paths)
    .execute(conn)
    .await?;
    Ok(())
}

/// The store key of `path` in a volume at `location`.
pub(super) fn key_at(location: &str, path: &FilePath) -> String {
    format!("{}/{}", folder(location), path.as_str())
}

/// Whether a write met another live file at its path.
pub(super) fn path_taken(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|d| d.constraint() == Some("volume_files_live_path"))
}

/// Gives a deleted file its path back, for the commit that then writes its head.
async fn revive(conn: &mut PgConnection, file_id: Uuid, replaces: bool) -> Result<(), HandleError> {
    sqlx::query(
        "UPDATE volume_files SET deleted_at = NULL, deleted_by_operation = NULL, delete_done = false, \
                copied_etag = CASE WHEN $2 THEN copied_etag END, \
                copied_version_id = CASE WHEN $2 THEN copied_version_id END WHERE id = $1",
    )
    .bind(file_id)
    .bind(replaces)
    .execute(&mut *conn)
    .await
    .map_err(|e| {
        if path_taken(&e) {
            HandleError::Changed
        } else {
            e.into()
        }
    })?;
    Ok(())
}

async fn commit_onto(
    conn: &mut PgConnection,
    file_id: Uuid,
    handle_id: Uuid,
    staged: &Staged<'_>,
    onto: Onto,
) -> Result<Committed, HandleError> {
    let volume: Uuid = sqlx::query_scalar("SELECT volume_id FROM volume_files WHERE id = $1")
        .bind(file_id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(HandleError::Absent)?;
    let schema = quota::lock_of(&mut *conn, volume)
        .await?
        .ok_or(HandleError::Absent)?;
    // Then the volume's object, as in the cut: a drop waits for this commit or makes it find nothing.
    let found = sqlx::query(
        "SELECT v.location, h.source_object IS NOT NULL AS copied FROM file_write_handles h \
         JOIN volume_files f ON (f.org_id, f.workspace_id, f.id) = (h.org_id, h.workspace_id, h.file_id) \
         JOIN volumes v ON (v.org_id, v.workspace_id, v.object_id) = (f.org_id, f.workspace_id, f.volume_id) \
         JOIN objects o ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
         WHERE h.id = $1 AND h.file_id = $2 AND o.deleted_at IS NULL FOR SHARE OF o",
    )
    .bind(handle_id)
    .bind(file_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(HandleError::Absent)?;
    let handle = sqlx::query(
        "UPDATE file_write_handles SET state = 'committed', ended_at = clock_timestamp(), staged_etag = $2, \
                size = $3, updated_at = clock_timestamp(), version = version + 1 \
         WHERE id = $1 AND state = 'open' AND expires_at > clock_timestamp() \
         RETURNING principal_id, if_version, replace_head, git_operation_id, staging_key, put_back",
    )
    .bind(handle_id)
    .bind(staged.etag)
    .bind(staged.size)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(HandleError::Ended)?;
    if staged.checksum.is_none() && !found.try_get::<bool, _>("copied")? {
        return Err(HandleError::ChecksumMissing);
    }
    let file = sqlx::query(
        "SELECT path, version_token, version_seq, head_written_by, head_kept, size FROM volume_files \
         WHERE id = $1 AND (deleted_at IS NULL) = $2 FOR UPDATE",
    )
    .bind(file_id)
    .bind(onto == Onto::Live)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(HandleError::Changed)?;
    if file.try_get::<Uuid, _>("version_token")? != handle.try_get::<Uuid, _>("if_version")? {
        return Err(HandleError::Changed);
    }
    let principal: Uuid = handle.try_get("principal_id")?;
    let replace_head: bool = handle.try_get("replace_head")?;
    let replaces = replace_head
        && !file.try_get::<bool, _>("head_kept")?
        && file.try_get::<Option<Uuid>, _>("head_written_by")? == Some(principal);
    // A head replaced without being kept leaves no version behind, so its bytes go with it.
    let replaced = if replaces {
        file.try_get::<Option<i64>, _>("size")?.unwrap_or(0)
    } else {
        0
    };
    let adding = staged.size.saturating_sub(replaced);
    // A put-back gives back what a lost Git operation took: a refusal would leave it pending for ever.
    if !handle.try_get::<bool, _>("put_back")? {
        schema.admit(adding)?;
    }
    if replaces {
        // A rename's or a delete's row brings no bytes: the version before it is the one replaced.
        sqlx::query(
            "UPDATE file_versions SET kept = false, updated_at = clock_timestamp(), version = version + 1 \
             WHERE file_id = $1 AND version_seq = (SELECT max(version_seq) FROM file_versions \
                                                   WHERE file_id = $1 AND kind IN ('save', 'outside'))",
        )
        .bind(file_id)
        .execute(&mut *conn)
        .await?;
    }
    let path: String = file.try_get("path")?;
    if let Onto::Deleted { replaces } = onto {
        give_way(&mut *conn, volume, &[&path]).await?;
        revive(&mut *conn, file_id, replaces).await?;
    }
    let version_seq = file.try_get::<i64, _>("version_seq")? + 1;
    let location: String = found.try_get("location")?;
    let store_key = format!("{}/{path}", folder(&location));
    sqlx::query(
        "INSERT INTO file_versions (org_id, workspace_id, id, file_id, version_seq, kind, handle_id, \
                                    git_operation_id, kept, state, store_key, checksum, created_by, size, \
                                    created_at) \
         SELECT org_id, workspace_id, $2, id, $3, 'save', $4, $5, true, 'pending', $6, $7, $8, $9, \
                clock_timestamp() \
         FROM volume_files WHERE id = $1",
    )
    .bind(file_id)
    .bind(Uuid::now_v7())
    .bind(version_seq)
    .bind(handle_id)
    .bind(handle.try_get::<Option<Uuid>, _>("git_operation_id")?)
    .bind(&store_key)
    .bind(staged.checksum)
    .bind(principal)
    .bind(staged.size)
    .execute(&mut *conn)
    .await?;
    let version_token = Uuid::new_v4();
    sqlx::query(
        "UPDATE volume_files SET head_object = $2, head_written_by = $3, head_kept = $4, size = $5, \
                version_token = $6, version_seq = $7, updated_at = clock_timestamp(), version = version + 1 \
         WHERE id = $1",
    )
    .bind(file_id)
    .bind(handle.try_get::<String, _>("staging_key")?)
    .bind(principal)
    .bind(!replace_head)
    .bind(staged.size)
    .bind(version_token)
    .bind(version_seq)
    .execute(&mut *conn)
    .await?;
    quota::add_bytes(&mut *conn, schema.schema_id, adding, ByteSource::Upload).await?;
    copy_loop::wake(&mut *conn).await?;
    Ok(Committed {
        file_id,
        version_token,
        version_seq,
    })
}

/// Ends a handle early: whether it was still open (`false`: it was committed or void already). The same row lock as
/// the commit's: one of the two wins.
///
/// # Errors
/// The store failed.
pub async fn void(conn: &mut PgConnection, handle_id: Uuid) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE file_write_handles SET state = 'void', ended_at = clock_timestamp(), \
                updated_at = clock_timestamp(), version = version + 1 WHERE id = $1 AND state = 'open'",
    )
    .bind(handle_id)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Ends every open handle of a file from a presence generation before `generation`, in one statement (the move of a
/// notebook to a taker); how many. A handle with no generation is not touched.
///
/// # Errors
/// The store failed.
pub async fn void_older_generations(
    conn: &mut PgConnection,
    file_id: Uuid,
    generation: i64,
) -> Result<u64, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE file_write_handles SET state = 'void', ended_at = clock_timestamp(), \
                updated_at = clock_timestamp(), version = version + 1 \
         WHERE file_id = $1 AND state = 'open' AND presence_generation < $2",
    )
    .bind(file_id)
    .bind(generation)
    .execute(conn)
    .await?;
    Ok(done.rows_affected())
}
