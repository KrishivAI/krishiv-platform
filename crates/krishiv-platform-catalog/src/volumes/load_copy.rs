// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The source file of a table load, from its volume to the local disk of the compute's engine:
//!
//! 1. [`pin`] copies the version the person previewed to a private key of the operation,
//!    `o/<org>/w/<workspace>/.load/<operation>.pin`. The store does the copy, on the condition that the bytes are still
//!    those of that version, so a write or a delete meanwhile cannot change what is loaded.
//! 2. [`bring_over`] reads the pinned object into the operation's scratch folder, `…/.load/<operation>/file`, and
//!    removes the pin.
//! 3. [`remove`] removes the scratch folder when the load has ended.
//!
//! What a stopped process leaves is [`super::load_sweep`]'s. Both paths are built here from ids alone; nothing a
//! person typed is in them. The caller has checked `READ VOLUME`: nothing here does.

use krishiv_platform_ext::storage::folder::scratch::{SCRATCH_FILE, Scratch, ScratchFolders};
use krishiv_platform_ext::storage::{
    CopyRequest, MAX_UPLOAD_BYTES, Prefix, StorageBackend, StorageError,
};
use krishiv_platform_store::{Store, StoreError};
use sqlx::{PgConnection, Row as _};
use uuid::Uuid;

use super::FilePath;
use super::versions::{self, Lookup, Source, VersionName};

/// How often [`pin`] looks for the version again after its bytes moved to another key.
const MOVES: usize = 3;

/// The bytes of one ranged read.
const CHUNK: u64 = 8 * 1024 * 1024;

/// What a load leaves free on the local disk: the engine and the database write there too.
const RESERVE: u64 = 1024 * 1024 * 1024;

/// The end of a pin's name, after the operation's id.
pub(super) const PIN_END: &str = ".pin";

/// Why a load's source file could not be brought over.
#[derive(Debug, thiserror::Error)]
pub enum LoadCopyError {
    /// No such volume, file or version for this workspace.
    #[error("no such file")]
    Absent,
    /// The file is no longer at the version that was asked for.
    #[error("the file changed; preview it again")]
    Changed,
    /// The volume is on storage of its owner's, which this process does not read.
    #[error("a table is not loaded from an external volume")]
    External,
    /// The file is larger than a load takes.
    #[error("the file is too large to load into a table")]
    TooLarge,
    /// The local disk has no room for the file.
    #[error("the compute's disk has no room for the file")]
    NoSpace,
    /// The storage failed.
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// The database failed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for LoadCopyError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(e.into())
    }
}

impl LoadCopyError {
    /// The error class of the platform API (`None`: a plain `404` or `500`).
    #[must_use]
    pub const fn class(&self) -> Option<&'static str> {
        match self {
            Self::Changed => Some("KRISHIV_FILE_CHANGED"),
            Self::External => Some("KRISHIV_LOAD_SOURCE_EXTERNAL"),
            Self::TooLarge => Some("KRISHIV_FILE_TOO_LARGE_TO_LOAD"),
            Self::NoSpace => Some("KRISHIV_LOAD_NO_SPACE"),
            Self::Absent | Self::Storage(_) | Self::Store(_) => None,
        }
    }
}

/// Whose load it is: every path of it comes from these ids.
#[derive(Debug, Clone, Copy)]
pub struct LoadAt {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The load's operation.
    pub operation_id: Uuid,
}

impl LoadAt {
    /// The scratch folder of the load, below the local root.
    ///
    /// # Errors
    /// None for a real id; the type of [`Prefix::folder`].
    pub fn folder(&self) -> Result<Prefix, StorageError> {
        let above = loads_folder(self.org_id, self.workspace_id)?;
        Prefix::folder(&format!("{above}{}/", self.operation_id))
    }

    /// The load's file, below the local root: what the engine reads.
    ///
    /// # Errors
    /// As [`Self::folder`].
    pub fn file(&self) -> Result<Prefix, StorageError> {
        Prefix::key(&format!("{}{SCRATCH_FILE}", self.folder()?))
    }

    /// The private key of the pinned source, in the volumes' store.
    pub(super) fn pin(&self) -> Result<Prefix, StorageError> {
        let above = loads_folder(self.org_id, self.workspace_id)?;
        Prefix::key(&format!("{above}{}{PIN_END}", self.operation_id))
    }
}

/// The folder of a workspace's loads, in the volumes' store and below the local root alike.
pub(super) fn loads_folder(org_id: Uuid, workspace_id: Uuid) -> Result<Prefix, StorageError> {
    Prefix::folder(&format!("o/{org_id}/w/{workspace_id}/.load/"))
}

/// The file a load reads.
#[derive(Debug, Clone, Copy)]
pub struct LoadSource<'a> {
    /// The volume.
    pub volume_id: Uuid,
    /// The file's path in it.
    pub path: &'a FilePath,
    /// The version the person previewed.
    pub version: &'a VersionName,
}

/// A load's source at its private key: nothing changes these bytes any more.
#[derive(Debug, Clone)]
pub struct Pinned {
    key: Prefix,
    etag: String,
    /// Its size in bytes.
    pub size: u64,
}

/// Copies the source version to the load's private key.
///
/// # Errors
/// [`LoadCopyError`]; the pin may be there after one, and [`super::load_sweep`] removes it.
pub async fn pin<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &LoadAt,
    load: &LoadSource<'_>,
) -> Result<Pinned, LoadCopyError> {
    let key = at.pin()?;
    let mut last: Option<Source> = None;
    for _ in 0..MOVES {
        let mut tx = store.workspace(at.org_id, at.workspace_id).await?;
        let source = judge(&mut tx, load).await?;
        tx.commit().await?;
        // The store said that these bytes are gone, and the records still name them.
        if last.as_ref() == Some(&source) {
            return Err(LoadCopyError::Changed);
        }
        let mut request = CopyRequest::new(Prefix::key(&source.key)?, key.clone());
        request.source_version.clone_from(&source.store_version);
        request.source_etag.clone_from(&source.etag);
        match backend.copy_with(&request).await {
            // The key is this operation's alone: what is there is this copy, whose answer was lost.
            Ok(_) | Err(StorageError::AlreadyExists { .. }) => return pinned(backend, key).await,
            Err(e) if e.write_is_unknown() => return pinned(backend, key).await,
            Err(StorageError::TooLargeToCopy { .. }) => return Err(LoadCopyError::TooLarge),
            Err(StorageError::SourceGone { .. } | StorageError::SourceChanged { .. }) => {
                last = Some(source);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(LoadCopyError::Changed)
}

/// The object at the private key.
async fn pinned<B: StorageBackend>(backend: &B, key: Prefix) -> Result<Pinned, LoadCopyError> {
    let Some(stat) = backend.stat(&key).await? else {
        return Err(StorageError::NotFound {
            key: key.to_string(),
        }
        .into());
    };
    Ok(Pinned {
        key,
        etag: stat.etag,
        size: stat.size,
    })
}

/// Where the bytes of the asked version are, when it is still the live file's head.
async fn judge(conn: &mut PgConnection, load: &LoadSource<'_>) -> Result<Source, LoadCopyError> {
    if !load.path.visible() {
        return Err(LoadCopyError::Absent);
    }
    let external: bool = sqlx::query_scalar(
        "SELECT v.kind = 'external' FROM volumes v JOIN objects o \
         ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
         WHERE v.object_id = $1 AND o.deleted_at IS NULL FOR SHARE OF o",
    )
    .bind(load.volume_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(LoadCopyError::Absent)?;
    if external {
        return Err(LoadCopyError::External);
    }
    let file_id: Uuid = sqlx::query(
        "SELECT id FROM volume_files \
         WHERE volume_id = $1 AND path = $2 AND head_object IS NOT NULL AND deleted_at IS NULL FOR SHARE",
    )
    .bind(load.volume_id)
    .bind(load.path.as_str())
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(LoadCopyError::Absent)?
    .try_get("id")?;
    match versions::find(&mut *conn, file_id, load.version).await? {
        Lookup::Never => Err(LoadCopyError::Absent),
        Lookup::Held { source, head: true } => Ok(source),
        Lookup::Gone | Lookup::Held { .. } => Err(LoadCopyError::Changed),
    }
}

/// Reads the pinned source into the load's scratch folder, and removes the pin whatever the outcome. After an error
/// the scratch folder is gone too, as far as the disk allows.
///
/// # Errors
/// [`LoadCopyError::TooLarge`] and [`LoadCopyError::NoSpace`] before a byte is read, `NoSpace` also when the disk fills
/// up meanwhile; [`LoadCopyError::Storage`].
pub async fn bring_over<B: StorageBackend>(
    backend: &B,
    scratch: &ScratchFolders,
    at: &LoadAt,
    pinned: &Pinned,
) -> Result<(), LoadCopyError> {
    let done = copy_down(backend, scratch, at, pinned).await;
    // Best effort: the sweep removes a pin that stays.
    let _ = backend.delete(&pinned.key).await;
    done
}

async fn copy_down<B: StorageBackend>(
    backend: &B,
    scratch: &ScratchFolders,
    at: &LoadAt,
    pinned: &Pinned,
) -> Result<(), LoadCopyError> {
    if pinned.size > MAX_UPLOAD_BYTES {
        return Err(LoadCopyError::TooLarge);
    }
    let folder = at.folder()?;
    // Not removed when it is there already: it is not this call's.
    let mut file = scratch.create(&folder).await?;
    let done = fill(backend, &mut file, pinned).await;
    if done.is_err() {
        // Best effort, as above.
        let _ = scratch.remove(&folder).await;
    }
    done
}

async fn fill<B: StorageBackend>(
    backend: &B,
    file: &mut Scratch,
    pinned: &Pinned,
) -> Result<(), LoadCopyError> {
    if !fits(pinned.size, file.free().await?) {
        return Err(LoadCopyError::NoSpace);
    }
    let mut at = 0;
    while at < pinned.size {
        let len = CHUNK.min(pinned.size - at);
        let bytes = backend
            .read_range(&pinned.key, &pinned.etag, at, len)
            .await?;
        file.write(bytes).await.map_err(|e| {
            if Scratch::is_full(&e) {
                LoadCopyError::NoSpace
            } else {
                e.into()
            }
        })?;
        at += len;
    }
    Ok(())
}

/// Whether a file of `size` bytes goes on a disk with `free` bytes, and leaves [`RESERVE`].
const fn fits(size: u64, free: u64) -> bool {
    size.saturating_add(RESERVE) <= free
}

/// Removes the load's scratch folder; one that is not there is no error.
///
/// # Errors
/// [`StorageError::Io`]; [`super::load_sweep`] tries again.
pub async fn remove(scratch: &ScratchFolders, at: &LoadAt) -> Result<(), StorageError> {
    scratch.remove(&at.folder()?).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_paths_are_the_ids_and_nothing_else() -> Result<(), StorageError> {
        let at = LoadAt {
            org_id: Uuid::from_u128(1),
            workspace_id: Uuid::from_u128(2),
            operation_id: Uuid::from_u128(3),
        };
        let above = "o/00000000-0000-0000-0000-000000000001/w/00000000-0000-0000-0000-000000000002/.load/\
                     00000000-0000-0000-0000-000000000003";
        assert_eq!(at.folder()?.as_str(), format!("{above}/"));
        assert_eq!(at.file()?.as_str(), format!("{above}/file"));
        assert_eq!(at.pin()?.as_str(), format!("{above}.pin"));
        Ok(())
    }

    #[test]
    fn a_load_leaves_a_reserve_on_the_disk() {
        assert!(fits(10, RESERVE + 10));
        assert!(!fits(11, RESERVE + 10));
        assert!(!fits(0, RESERVE - 1));
        assert!(!fits(u64::MAX, u64::MAX - 1));
    }

    #[test]
    fn a_refusal_the_person_can_act_on_has_a_class() {
        for (error, class) in [
            (LoadCopyError::Absent, None),
            (LoadCopyError::Changed, Some("KRISHIV_FILE_CHANGED")),
            (
                LoadCopyError::External,
                Some("KRISHIV_LOAD_SOURCE_EXTERNAL"),
            ),
            (
                LoadCopyError::TooLarge,
                Some("KRISHIV_FILE_TOO_LARGE_TO_LOAD"),
            ),
            (LoadCopyError::NoSpace, Some("KRISHIV_LOAD_NO_SPACE")),
            (LoadCopyError::from(sqlx::Error::RowNotFound), None),
        ] {
            assert_eq!(error.class(), class, "{error}");
        }
    }
}
