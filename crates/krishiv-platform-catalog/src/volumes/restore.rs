// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A file's restore and undelete: a version's bytes are copied inside the store onto the
//! staging key of a handle no client ever sees, then committed as any write is: a new version and a new token.
//!
//! A **restore** commits onto the live file ([`commit_read::commit_open`]), so an outside write found at the path is
//! adopted and refuses it. An **undelete** gives the deleted row its path back: it waits for the delete's store step,
//! and refuses a path that holds a file, or an object other than the one adopted behind the delete.
//!
//! A `pending` version's bytes are at its staging key, which the copy worker deletes once it has copied them: a copy
//! whose source went is judged again from the version's row, and made from where the row now says.
//!
//! No store call runs inside a transaction (TA1.4). The copies use the backend's own key, as the copy worker's do; the
//! spec's `version_copy` key waits for ST-T15g.

use krishiv_platform_ext::storage::{CopyRequest, Prefix, StorageBackend, StorageError};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::quota;
use crate::volumes::FilePath;
use crate::volumes::commit_read::{self, CommitError, Target};
use crate::volumes::handles::{self, Handle, HandleError, key_at};
use crate::volumes::versions::{self, Lookup, Source, VersionName};

/// How often a copy is made again because its version's bytes had moved.
const MOVES: usize = 3;

/// Why a restore or an undelete was refused.
#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    /// The volume keeps no versions, so no earlier bytes exist.
    #[error("the volume keeps no versions of its files")]
    NotVersioned,
    /// The version was made, and its bytes are no longer held.
    #[error("the version's bytes are no longer held")]
    VersionGone,
    /// The version is larger than one copy inside the store takes.
    #[error("the version is too large to copy")]
    TooLarge,
    /// An undelete named a file that is not deleted.
    #[error("the file is not deleted")]
    NotDeleted,
    /// A delete at the path, or a move away from it, has not reached the store yet: try again in a few seconds.
    #[error("the delete or the move of a file at the path has not finished")]
    Busy,
    /// The commit's refusal, [`HandleError::Absent`] and [`HandleError::Changed`] among them.
    #[error(transparent)]
    Commit(#[from] CommitError),
}

impl From<HandleError> for RestoreError {
    fn from(e: HandleError) -> Self {
        Self::Commit(e.into())
    }
}

impl From<StorageError> for RestoreError {
    fn from(e: StorageError) -> Self {
        Self::Commit(e.into())
    }
}

impl From<StoreError> for RestoreError {
    fn from(e: StoreError) -> Self {
        Self::Commit(e.into())
    }
}

impl From<sqlx::Error> for RestoreError {
    fn from(e: sqlx::Error) -> Self {
        Self::Commit(e.into())
    }
}

impl RestoreError {
    /// The error class of the platform API (`None`: a plain `404` or `500`).
    #[must_use]
    pub const fn class(&self) -> Option<&'static str> {
        match self {
            Self::NotVersioned => Some("KRISHIV_VOLUME_NOT_VERSIONED"),
            Self::VersionGone => Some("KRISHIV_FILE_VERSION_GONE"),
            Self::TooLarge => Some("KRISHIV_FILE_TOO_LARGE_TO_MOVE"),
            Self::NotDeleted => Some("KRISHIV_FILE_NOT_DELETED"),
            Self::Busy => Some("KRISHIV_FILE_BUSY"),
            Self::Commit(e) => e.class(),
        }
    }
}

/// A restore, or with `file_id` an undelete.
#[derive(Debug, Clone)]
pub struct Restore<'a> {
    /// The volume.
    pub volume_id: Uuid,
    /// The file's path in it.
    pub path: &'a FilePath,
    /// The deleted file to bring back; `None` restores the live file at the path.
    pub file_id: Option<Uuid>,
    /// The version whose bytes become the head.
    pub version: &'a VersionName,
    /// The live file's token, or the deleted row's.
    pub if_version: Uuid,
    /// Who writes.
    pub principal_id: Uuid,
}

/// What the first transaction decided.
enum Judged {
    /// The version is the live file's head already: nothing to do.
    Head(Uuid),
    /// The copy to make, its handle cut.
    Copy(Job),
}

struct Job {
    handle: Handle,
    source: Source,
    /// The file's store key.
    path_key: String,
    /// The `ETag` of the object adopted behind the delete, which an undelete may replace.
    left: Option<String>,
}

/// Restores a version of the live file at the path, or undeletes `file_id`: the file's id, with the transaction still
/// open so the route stores its answer with the change. Dropped, nothing changes. A restore of the head itself writes
/// nothing.
///
/// # Errors
/// [`HandleError::Absent`] (no such volume, file or version), [`HandleError::Changed`] (another token, or the path has
/// a file or another writer's object), [`HandleError::OverQuota`]; the refusals of [`RestoreError`]; the store or the
/// database failed.
pub async fn restore_open<B: StorageBackend>(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    backend: &B,
    restore: &Restore<'_>,
) -> Result<(TenantTx, Uuid), RestoreError> {
    let mut tx = store.workspace(org_id, workspace_id).await?;
    let job = match judge(&mut tx, restore).await? {
        Judged::Head(file_id) => return Ok((tx, file_id)),
        Judged::Copy(job) => job,
    };
    tx.commit().await?;
    let at = Target {
        org_id,
        workspace_id,
        file_id: job.handle.file_id,
        handle_id: job.handle.id,
    };
    let done = async {
        copy(
            store,
            backend,
            &at,
            restore.version,
            &job.handle.staging_key,
            &job.source,
        )
        .await?;
        if restore.file_id.is_some() {
            undelete(store, backend, &at, &job).await
        } else {
            let (tx, _) = commit_read::commit_open(store, backend, &at, None).await?;
            Ok(tx)
        }
    }
    .await;
    match done {
        Ok(tx) => Ok((tx, at.file_id)),
        Err(e) => {
            // Nobody else holds the handle. Best-effort: the staging sweep removes what this leaves.
            abandon(store, backend, &at, &job.handle.staging_key).await;
            Err(e)
        }
    }
}

/// The first transaction: the volume, the file and its token, the version's bytes, the quota, then the handle.
async fn judge(conn: &mut PgConnection, restore: &Restore<'_>) -> Result<Judged, RestoreError> {
    let path = restore.path;
    if !path.visible() {
        return Err(HandleError::Absent.into());
    }
    // Locked as in a cut: a drop waits, or makes this find nothing.
    let volume = sqlx::query(
        "SELECT v.location, v.versions FROM volumes v JOIN objects o \
         ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
         WHERE v.object_id = $1 AND o.deleted_at IS NULL FOR SHARE OF o",
    )
    .bind(restore.volume_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(HandleError::Absent)?;
    if !volume.try_get::<bool, _>("versions")? {
        return Err(RestoreError::NotVersioned);
    }
    let file = sqlx::query(
        "SELECT id, version_token, copied_etag, deleted_at IS NOT NULL AS deleted FROM volume_files \
         WHERE volume_id = $1 AND path = $2 AND head_object IS NOT NULL \
           AND CASE WHEN $3::uuid IS NULL THEN deleted_at IS NULL ELSE id = $3 END FOR SHARE",
    )
    .bind(restore.volume_id)
    .bind(path.as_str())
    .bind(restore.file_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(HandleError::Absent)?;
    let file_id: Uuid = file.try_get("id")?;
    if restore.file_id.is_some() && !file.try_get::<bool, _>("deleted")? {
        return Err(RestoreError::NotDeleted);
    }
    if file.try_get::<Uuid, _>("version_token")? != restore.if_version {
        return Err(HandleError::Changed.into());
    }
    if restore.file_id.is_some() {
        let location: String = volume.try_get("location")?;
        free_path(conn, restore, &key_at(&location, path)).await?;
    }
    let source = match versions::find(&mut *conn, file_id, restore.version).await? {
        Lookup::Never => return Err(HandleError::Absent.into()),
        Lookup::Gone => return Err(RestoreError::VersionGone),
        Lookup::Held { head: true, .. } if restore.file_id.is_none() => {
            return Ok(Judged::Head(file_id));
        }
        Lookup::Held { source, .. } => source,
    };
    // A first check, before the copy; the commit's decides.
    if let (Some(size), Some(schema)) = (
        source.size,
        quota::read_of(&mut *conn, restore.volume_id).await?,
    ) {
        schema.admit(size).map_err(HandleError::from)?;
    }
    let location: String = volume.try_get("location")?;
    let handle = handles::cut_copy(
        &mut *conn,
        file_id,
        restore.principal_id,
        restore.if_version,
        &location,
        &source.key,
        false,
    )
    .await?;
    Ok(Judged::Copy(Job {
        handle,
        source,
        path_key: key_at(&location, path),
        left: file.try_get("copied_etag")?,
    }))
}

/// Refuses an undelete while the path has a file, or still holds the object of a file deleted there or moved away.
async fn free_path(
    conn: &mut PgConnection,
    restore: &Restore<'_>,
    path_key: &str,
) -> Result<(), RestoreError> {
    let (live, waiting): (bool, bool) = sqlx::query_as(
        "SELECT coalesce(bool_or(deleted_at IS NULL AND version_seq > 0), false), \
                coalesce(bool_or(deleted_at IS NOT NULL AND NOT delete_done), false) \
                OR EXISTS (SELECT 1 FROM file_versions WHERE state = 'pending' AND kind = 'rename' \
                                                         AND source_key = $3) \
         FROM volume_files WHERE volume_id = $1 AND path = $2",
    )
    .bind(restore.volume_id)
    .bind(restore.path.as_str())
    .bind(path_key)
    .fetch_one(conn)
    .await?;
    if live {
        Err(HandleError::Changed.into())
    } else if waiting {
        Err(RestoreError::Busy)
    } else {
        Ok(())
    }
}

/// Copies the bytes of `version` of the target's file, found at `source`, to the handle's `staging_key`; judged again
/// from the version's row when they moved.
pub(super) async fn copy<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    version: &VersionName,
    staging_key: &str,
    source: &Source,
) -> Result<(), RestoreError> {
    let target = Prefix::key(staging_key)?;
    let mut source = source.clone();
    for _ in 0..MOVES {
        let mut request = CopyRequest::new(Prefix::key(&source.key)?, target.clone());
        request.source_version.clone_from(&source.store_version);
        request.source_etag.clone_from(&source.etag);
        match backend.copy_with(&request).await {
            // Only this call writes the key, so an object there is its copy; the commit's read decides.
            Ok(_) | Err(StorageError::AlreadyExists { .. }) => return Ok(()),
            Err(e) if e.write_is_unknown() => return Ok(()),
            Err(StorageError::TooLargeToCopy { .. }) => return Err(RestoreError::TooLarge),
            Err(StorageError::SourceGone { .. } | StorageError::SourceChanged { .. }) => {}
            Err(e) => return Err(e.into()),
        }
        let mut tx = store.workspace(at.org_id, at.workspace_id).await?;
        let now = versions::find(&mut tx, at.file_id, version).await?;
        tx.commit().await?;
        match now {
            Lookup::Held { source: moved, .. } if moved != source => source = moved,
            _ => return Err(RestoreError::VersionGone),
        }
    }
    Err(RestoreError::VersionGone)
}

/// The undelete's commit: the staged copy, then the path, then the transaction, which stays open.
async fn undelete<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    job: &Job,
) -> Result<TenantTx, RestoreError> {
    let staged = commit_read::read_staged(backend, &job.handle.staging_key).await?;
    let replaces = match backend.stat(&Prefix::key(&job.path_key)?).await? {
        None => false,
        Some(found) if job.left.as_deref() == Some(found.etag.as_str()) => true,
        Some(_) => return Err(HandleError::Changed.into()),
    };
    let mut tx = store.workspace(at.org_id, at.workspace_id).await?;
    handles::commit_undelete(
        &mut tx,
        at.file_id,
        at.handle_id,
        &staged.as_staged(),
        replaces,
    )
    .await?;
    Ok(tx)
}

/// Ends the handle of a copy that will not be committed and removes its staging object; best-effort, as the staging
/// sweep removes what this leaves.
pub(super) async fn abandon<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    staging_key: &str,
) {
    if let Ok(mut tx) = store.workspace(at.org_id, at.workspace_id).await
        && handles::void(&mut tx, at.handle_id).await.is_ok()
        && tx.commit().await.is_ok()
        && let Ok(key) = Prefix::key(staging_key)
    {
        let _: Result<(), StorageError> = backend.delete(&key).await;
    }
}
