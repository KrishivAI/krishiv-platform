// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Write handles ("Ending a handle early"): one write of one file, whose bytes go to a staging object and become the
//! head at the commit, if the commit happens before the handle expires.
//!
//! Every function runs in the caller's workspace transaction and makes no store call: the two reads of a commit
//! (the staging object, the path) are the caller's, before it, and come in as [`Staged`]. **A refusal after the
//! first statement leaves the transaction changed: the caller rolls back on any error**, which also leaves the
//! handle `open` for a retry.
//!
//! Locks: the volume's object `FOR SHARE` (a drop's `UPDATE` waits), then the handle, then the file. Who may
//! write is the caller's gate, not checked here. The quota (`schema_bytes`) and the presence row a notebook's
//! cut reads come with their tables. The commit writes no outbox item yet: no outbox exists, so it comes with
//! the copy worker's caller.

use std::time::Duration;

use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::volumes::path::FilePath;

/// The longest a handle lives; a caller may ask for less.
pub const MAX_LIFETIME: Duration = Duration::from_mins(5);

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
            Self::Absent | Self::Store(_) => None,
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
fn folder(location: &str) -> &str {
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
    let id = Uuid::now_v7();
    let staging_key = format!("{}/.staging/{id}", folder(&location));
    let lifetime = i64::try_from(cut.lifetime.min(cap).as_micros()).unwrap_or(0);
    let expires_at_micros: i64 = sqlx::query_scalar(
        "INSERT INTO file_write_handles (org_id, workspace_id, id, file_id, principal_id, if_version, replace_head, \
                                         staging_key, expires_at, created_by) \
         SELECT org_id, workspace_id, $1, id, $3, $4, $5, $6, clock_timestamp() + $7 * interval '1 microsecond', $3 \
         FROM volume_files WHERE id = $2 \
         RETURNING (extract(epoch FROM expires_at) * 1000000)::bigint",
    )
    .bind(id)
    .bind(file_id)
    .bind(cut.principal_id)
    .bind(token)
    .bind(cut.replace_head)
    .bind(&staging_key)
    .bind(lifetime)
    .fetch_one(&mut *conn)
    .await?;
    Ok(Handle {
        id,
        file_id,
        staging_key,
        expires_at_micros,
    })
}

/// Commits a handle: the staged bytes are the file's head, and its version row waits for the copy worker
/// (`pending`). The expiry is read with `clock_timestamp()` here, so the commit, not the upload, must be in time.
/// The caller rolls back on any error.
///
/// # Errors
/// [`HandleError::Absent`] (no such handle of the file, or its volume was dropped), [`HandleError::Ended`],
/// [`HandleError::ChecksumMissing`], [`HandleError::Changed`] (another write landed since the cut), or the store
/// failed.
pub async fn commit(
    conn: &mut PgConnection,
    file_id: Uuid,
    handle_id: Uuid,
    staged: &Staged<'_>,
) -> Result<Committed, HandleError> {
    // The volume's object first, as in the cut: a drop waits for this commit or makes it find nothing.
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
         RETURNING principal_id, if_version, replace_head, git_operation_id, staging_key",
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
        "SELECT path, version_token, version_seq, head_written_by, head_kept FROM volume_files \
         WHERE id = $1 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(file_id)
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
    let version_seq = file.try_get::<i64, _>("version_seq")? + 1;
    let location: String = found.try_get("location")?;
    let path: String = file.try_get("path")?;
    let store_key = format!("{}/{path}", folder(&location));
    sqlx::query(
        "INSERT INTO file_versions (org_id, workspace_id, id, file_id, version_seq, kind, handle_id, \
                                    git_operation_id, kept, state, store_key, checksum, created_by) \
         SELECT org_id, workspace_id, $2, id, $3, 'save', $4, $5, true, 'pending', $6, $7, $8 \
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
