// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A handle's commit with its two store reads: (i) the staging key, (ii) the path when no copy is pending, both
//! **before** the commit's transaction (no store call inside one), absence decided by a list of the exact key
//! ([`StorageBackend::stat`]).
//!
//! What read (ii) finds other than the head the platform recorded is **adopted** ([`adopt`]): a key not listed is
//! an outside delete, another `ETag` an outside write. The adoption rechecks, under the file row's lock, what the
//! read compared (`head_object`, `copied_etag`, `version_seq`); when a platform commit or copy moved the row
//! meanwhile it does nothing and the commit goes on, where the token decides.

use krishiv_platform_api::git::{GitFilesError, GitOperations};
use krishiv_platform_ext::storage::{ObjectStat, Prefix, StorageBackend, StorageError};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::volumes::handles::{self, Committed, HandleError, Staged};

/// Why a commit was refused.
#[derive(Debug, thiserror::Error)]
pub enum CommitError {
    /// Read (i) found nothing at the staging key: the upload has not finished, or failed (retryable while the
    /// handle is open).
    #[error("the write handle's upload has not finished")]
    HandleEmpty,
    /// The staged object is larger than the commit allows (an upload's
    /// [`MAX_UPLOAD_BYTES`](krishiv_platform_ext::storage::MAX_UPLOAD_BYTES)); the handle is
    /// still open and the object still staged: the caller ends both.
    #[error("the file is {size} bytes, over the limit of {limit}")]
    TooLarge {
        /// The staged object's size.
        size: u64,
        /// The limit.
        limit: u64,
    },
    /// The handle's refusal ([`HandleError::Changed`] also after an adoption).
    #[error(transparent)]
    Handle(#[from] HandleError),
    /// The Git module's check of a tied handle's operation failed.
    #[error(transparent)]
    Git(#[from] GitFilesError),
    /// The store of objects failed, or a key was not one.
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// The database failed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for CommitError {
    fn from(e: sqlx::Error) -> Self {
        Self::Handle(HandleError::Store(e))
    }
}

impl CommitError {
    /// The error class of the platform API (`None`: a plain `404` or `500`).
    #[must_use]
    pub const fn class(&self) -> Option<&'static str> {
        match self {
            Self::HandleEmpty => Some("KRISHIV_FILE_HANDLE_EMPTY"),
            Self::TooLarge { .. } => Some("KRISHIV_FILE_TOO_LARGE"),
            Self::Handle(e) => e.class(),
            Self::Git(e) => e.class(),
            Self::Storage(_) | Self::Store(_) => None,
        }
    }
}

/// What read (i) found at the staging key, owned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedObject {
    /// The object's `ETag`.
    pub etag: String,
    /// Its size.
    pub size: i64,
    /// Its SHA-256 as the store gives it.
    pub checksum: Option<String>,
}

impl StagedObject {
    /// The form [`handles::commit`] takes.
    #[must_use]
    pub fn as_staged(&self) -> Staged<'_> {
        Staged {
            etag: &self.etag,
            size: self.size,
            checksum: self.checksum.as_deref(),
        }
    }
}

/// The file row as the commit's reads see it, read before them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadRow {
    /// The handle's staging key.
    pub staging_key: String,
    /// The file's store key (the volume's folder and the path).
    pub path_key: String,
    /// `head_object`: the path key when no copy is pending.
    pub head_object: Option<String>,
    /// The `ETag` the platform recorded at the path.
    pub copied_etag: Option<String>,
    /// The file's version number.
    pub version_seq: i64,
}

impl HeadRow {
    /// Whether read (ii) runs: the head is the path itself (no copy pending).
    #[must_use]
    pub fn compares_path(&self) -> bool {
        self.head_object.as_deref() == Some(self.path_key.as_str())
    }
}

/// What read (ii) found at the path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathFind {
    /// The object the platform recorded, or no read was made (a copy pending).
    Unchanged,
    /// The key is not listed: an outside delete.
    OutsideDelete,
    /// Another object: an outside write.
    OutsideWrite(ObjectStat),
}

/// Reads the handle's and its file's row (`None`: no such handle of the file, or a deleted file).
///
/// # Errors
/// The database failed.
pub async fn head_row(
    conn: &mut PgConnection,
    file_id: Uuid,
    handle_id: Uuid,
) -> Result<Option<HeadRow>, sqlx::Error> {
    let Some(row) = sqlx::query(
        "SELECT h.staging_key, f.path, f.head_object, f.copied_etag, f.version_seq, v.location \
         FROM file_write_handles h \
         JOIN volume_files f ON (f.org_id, f.workspace_id, f.id) = (h.org_id, h.workspace_id, h.file_id) \
         JOIN volumes v ON (v.org_id, v.workspace_id, v.object_id) = (f.org_id, f.workspace_id, f.volume_id) \
         WHERE h.id = $1 AND h.file_id = $2 AND f.deleted_at IS NULL",
    )
    .bind(handle_id)
    .bind(file_id)
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(None);
    };
    let location: String = row.try_get("location")?;
    let path: String = row.try_get("path")?;
    Ok(Some(HeadRow {
        staging_key: row.try_get("staging_key")?,
        path_key: format!("{}/{path}", location.trim_end_matches('/')),
        head_object: row.try_get("head_object")?,
        copied_etag: row.try_get("copied_etag")?,
        version_seq: row.try_get("version_seq")?,
    }))
}

/// Read (i): what is at the staging key.
///
/// # Errors
/// [`CommitError::HandleEmpty`] when nothing is, or the store failed.
pub async fn read_staged<B: StorageBackend>(
    backend: &B,
    staging_key: &str,
) -> Result<StagedObject, CommitError> {
    let found = backend
        .stat(&Prefix::key(staging_key)?)
        .await?
        .ok_or(CommitError::HandleEmpty)?;
    Ok(StagedObject {
        etag: found.etag,
        // A staging object is never over 5 GB, far below `i64::MAX`.
        size: i64::try_from(found.size).unwrap_or(i64::MAX),
        checksum: found.checksum_sha256,
    })
}

/// Read (ii): what is at the path, compared with the recorded `ETag`; [`PathFind::Unchanged`] without a store
/// call when a copy is pending.
///
/// # Errors
/// The store failed.
pub async fn read_path<B: StorageBackend>(
    backend: &B,
    head: &HeadRow,
) -> Result<PathFind, CommitError> {
    if !head.compares_path() {
        return Ok(PathFind::Unchanged);
    }
    Ok(match backend.stat(&Prefix::key(&head.path_key)?).await? {
        None => PathFind::OutsideDelete,
        Some(found) if head.copied_etag.as_deref() == Some(found.etag.as_str()) => {
            PathFind::Unchanged
        }
        Some(found) => PathFind::OutsideWrite(found),
    })
}

/// Adopts what read (ii) found, in the caller's transaction: whether it did (`false`: the row moved since
/// `head` was read, or the find is [`PathFind::Unchanged`]). The commit that found it answers
/// `KRISHIV_FILE_CHANGED` only when this returns `true`; the caller rolls back on any error.
///
/// # Errors
/// The database failed.
pub async fn adopt(
    conn: &mut PgConnection,
    file_id: Uuid,
    head: &HeadRow,
    find: &PathFind,
) -> Result<bool, sqlx::Error> {
    if *find == PathFind::Unchanged {
        return Ok(false);
    }
    let Some(row) = sqlx::query(
        "SELECT head_object, copied_etag, version_seq FROM volume_files \
         WHERE id = $1 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(file_id)
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(false);
    };
    if row.try_get::<Option<String>, _>("head_object")? != head.head_object
        || row.try_get::<Option<String>, _>("copied_etag")? != head.copied_etag
        || row.try_get::<i64, _>("version_seq")? != head.version_seq
    {
        return Ok(false);
    }
    adopt_as_head(conn, file_id, head.version_seq + 1, &head.path_key, find).await?;
    Ok(true)
}

/// The adoption's writes once its recheck held ("adopts"): no later save or delete stands behind, so the object
/// found at `key` (a version's `store_key`) becomes the head as version `version_seq`, or the file is deleted
/// with it. Shared by the commit's read (ii) and the copy worker.
pub(crate) async fn adopt_as_head(
    conn: &mut PgConnection,
    file_id: Uuid,
    version_seq: i64,
    key: &str,
    find: &PathFind,
) -> Result<(), sqlx::Error> {
    match find {
        PathFind::Unchanged => {}
        PathFind::OutsideWrite(found) => {
            sqlx::query(
                "UPDATE volume_files SET head_object = $7, copied_etag = $2, copied_version_id = $3, size = $4, \
                        version_token = $5, version_seq = $6, head_written_by = NULL, head_kept = true, \
                        outside_write_at = clock_timestamp(), updated_at = clock_timestamp(), version = version + 1 \
                 WHERE id = $1",
            )
            .bind(file_id)
            .bind(&found.etag)
            .bind(found.version_id.as_deref())
            .bind(i64::try_from(found.size).unwrap_or(i64::MAX))
            .bind(Uuid::new_v4())
            .bind(version_seq)
            .bind(key)
            .execute(&mut *conn)
            .await?;
            insert_version(conn, file_id, version_seq, "outside", key, Some(found)).await?;
        }
        PathFind::OutsideDelete => {
            sqlx::query(
                "UPDATE volume_files SET deleted_at = clock_timestamp(), delete_done = true, copied_etag = NULL, \
                        copied_version_id = NULL, version_token = $2, version_seq = $3, head_written_by = NULL, \
                        outside_write_at = clock_timestamp(), updated_at = clock_timestamp(), version = version + 1 \
                 WHERE id = $1",
            )
            .bind(file_id)
            .bind(Uuid::new_v4())
            .bind(version_seq)
            .execute(&mut *conn)
            .await?;
            insert_version(conn, file_id, version_seq, "delete", key, None).await?;
            // The renames behind it move nothing now. One that has moved its object still clears the old key.
            sqlx::query(
                "UPDATE file_versions SET state = 'skipped', updated_at = clock_timestamp(), version = version + 1 \
                 WHERE file_id = $1 AND kind = 'rename' AND state = 'pending' AND source_etag IS NULL",
            )
            .bind(file_id)
            .execute(&mut *conn)
            .await?;
        }
    }
    Ok(())
}

/// The adoption's `file_versions` row: an `outside` one with the object's `ETag`, version id, checksum and size, or a
/// `delete` one with no object. Both are done (`copied`): the store already holds what they record.
async fn insert_version(
    conn: &mut PgConnection,
    file_id: Uuid,
    version_seq: i64,
    kind: &str,
    store_key: &str,
    found: Option<&ObjectStat>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO file_versions (org_id, workspace_id, id, file_id, version_seq, kind, kept, state, store_key, \
                                    copied_etag, store_version_id, checksum, size) \
         SELECT org_id, workspace_id, $2, id, $3, $4, true, 'copied', $5, $6, $7, $8, $9 \
         FROM volume_files WHERE id = $1",
    )
    .bind(file_id)
    .bind(Uuid::now_v7())
    .bind(version_seq)
    .bind(kind)
    .bind(store_key)
    .bind(found.map(|f| f.etag.as_str()))
    .bind(found.and_then(|f| f.version_id.as_deref()))
    .bind(found.and_then(|f| f.checksum_sha256.as_deref()))
    .bind(found.map(|f| i64::try_from(f.size).unwrap_or(i64::MAX)))
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The whole commit of `catalog.md` : the row read, reads (i) and (ii), an adoption when (ii) found one, then
/// [`handles::commit`] in its own transaction. Each transaction rolls back on its error.
///
/// It checks no size: a route for the plain `:commit` must refuse a handle with an `upload_id` (an upload
/// commits through [`uploads::complete`](crate::volumes::uploads::complete), which holds the 5 GB limit).
///
/// # Errors
/// [`CommitError::HandleEmpty`]; [`HandleError::Absent`] (no such handle of the file);
/// [`HandleError::Changed`] after an adoption or from the commit; the commit's other refusals; the store or the
/// database failed.
pub async fn commit<B: StorageBackend>(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    backend: &B,
    file_id: Uuid,
    handle_id: Uuid,
) -> Result<Committed, CommitError> {
    let at = Target {
        org_id,
        workspace_id,
        file_id,
        handle_id,
    };
    commit_checked(store, backend, &at, None).await
}

/// The handle a commit is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The file.
    pub file_id: Uuid,
    /// The handle.
    pub handle_id: Uuid,
}

/// [`commit`] that refuses a staged object over `max_size` bytes after read (i), before any write.
///
/// # Errors
/// As [`commit`]; [`CommitError::TooLarge`].
pub async fn commit_checked<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    max_size: Option<u64>,
) -> Result<Committed, CommitError> {
    let (tx, committed) = commit_open(store, backend, at, max_size).await?;
    tx.commit().await?;
    Ok(committed)
}

/// [`commit_checked`] with its last transaction still open, so a route stores its answer with the change; dropped,
/// nothing is committed and the handle stays open.
///
/// # Errors
/// As [`commit_checked`].
pub async fn commit_open<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    max_size: Option<u64>,
) -> Result<(TenantTx, Committed), CommitError> {
    commit_with(store, backend, at, max_size, None).await
}

/// The reads of a commit before its transaction: read (i) of the staging key, refused over `max_size` bytes, then
/// read (ii) of the path, whose outside write or delete is adopted in a transaction of its own and refuses the
/// commit ([`HandleError::Changed`]). What read (i) found.
///
/// # Errors
/// As [`commit_checked`].
pub(super) async fn reads<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    max_size: Option<u64>,
) -> Result<StagedObject, CommitError> {
    let mut tx = store.workspace(at.org_id, at.workspace_id).await?;
    let head = head_row(&mut tx, at.file_id, at.handle_id)
        .await?
        .ok_or(HandleError::Absent)?;
    tx.commit().await?;
    let staged = read_staged(backend, &head.staging_key).await?;
    let size = u64::try_from(staged.size).unwrap_or(0);
    if let Some(limit) = max_size
        && size > limit
    {
        return Err(CommitError::TooLarge { size, limit });
    }
    let find = read_path(backend, &head).await?;
    if find != PathFind::Unchanged {
        let mut tx = store.workspace(at.org_id, at.workspace_id).await?;
        let adopted = adopt(&mut tx, at.file_id, &head, &find).await?;
        tx.commit().await?;
        if adopted {
            return Err(HandleError::Changed.into());
        }
    }
    Ok(staged)
}

/// [`commit_open`] that may commit a handle tied to a Git operation, when `git` says the operation lives. With no
/// `git`, a tied handle has ended.
pub(super) async fn commit_with<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    max_size: Option<u64>,
    git: Option<&dyn GitOperations>,
) -> Result<(TenantTx, Committed), CommitError> {
    let Target {
        org_id,
        workspace_id,
        file_id,
        handle_id,
    } = *at;
    let staged = reads(store, backend, at, max_size).await?;
    let mut tx = store.workspace(org_id, workspace_id).await?;
    // The Git row is read first: no transaction takes one after a handle or a file row.
    let tied: Option<Uuid> = sqlx::query_scalar::<_, Option<Uuid>>(
        "SELECT git_operation_id FROM file_write_handles WHERE id = $1 AND file_id = $2",
    )
    .bind(handle_id)
    .bind(file_id)
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
    if let Some(operation) = tied {
        let live = match git {
            Some(git) => git.operation_live(&mut tx, operation).await?,
            None => false,
        };
        if !live {
            return Err(HandleError::Ended.into());
        }
    }
    let committed = handles::commit(&mut tx, file_id, handle_id, &staged.as_staged()).await?;
    Ok((tx, committed))
}
