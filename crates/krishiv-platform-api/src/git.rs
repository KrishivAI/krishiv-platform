// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The calls between the Git module and the catalog for a Git working copy (CT-T15g): each side knows the other
//! only through one trait here. [`GitOperations`] is the Git module's side, [`GitFiles`] the catalog's.
//!
//! **Lock order:** a transaction that touches a Git row takes it before any handle or file row. The one exception
//! is the path's record row of a live operation, inserted after a tied cut or delete under the operation's lock row
//! held `FOR SHARE`.

use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_store::TenantTx;
use uuid::Uuid;

/// The future a call of these traits answers with.
pub type GitFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, GitFilesError>> + Send + 'a>>;

/// Why a call was refused.
#[derive(Debug, thiserror::Error)]
pub enum GitFilesError {
    /// The operation is not running with a live lease: a tied cut or delete is refused.
    #[error("the Git operation is lost")]
    OperationLost,
    /// The volume, the file, the version or the handle does not exist.
    #[error("the file or its volume does not exist")]
    Absent,
    /// The path is in a reserved folder, or fails the path check.
    #[error("the path cannot be used")]
    Path,
    /// The file is not the version the caller judged.
    #[error("the file was changed by another write")]
    Changed,
    /// Another write of the same file is in progress.
    #[error("the file is busy")]
    Busy,
    /// The handle is not open, expired, or its operation is lost.
    #[error("the write handle has ended")]
    Ended,
    /// A `take` would pass the schema's quota (a put-back is never checked).
    #[error("the schema's quota is full")]
    OverQuota,
    /// The store or the object store failed.
    #[error("the store failed")]
    Store(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl GitFilesError {
    /// The error class of the platform API (`None`: a plain `404` or `500`).
    #[must_use]
    pub const fn class(&self) -> Option<&'static str> {
        match self {
            Self::OperationLost => Some("KRISHIV_GIT_OPERATION_LOST"),
            Self::Path => Some("KRISHIV_NAME_RESERVED"),
            Self::Changed => Some("KRISHIV_FILE_CHANGED"),
            Self::Busy => Some("KRISHIV_FILE_BUSY"),
            Self::Ended => Some("KRISHIV_FILE_HANDLE_ENDED"),
            Self::Absent | Self::OverQuota | Self::Store(_) => None,
        }
    }
}

/// A version of a file that housekeeping must not remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeldVersion {
    /// The file.
    pub file_id: Uuid,
    /// The version.
    pub version_seq: i64,
}

/// The workspace of a call that runs outside the caller's transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tenant {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
}

/// A working copy whose folder is about to move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyFolder {
    /// The copy.
    pub copy_id: Uuid,
    /// An operation is queued or running, or a lost one has a put-back pending: the folder stays.
    pub busy: bool,
}

/// The Git module's side, implemented by the server's Git module.
pub trait GitOperations: Send + Sync + 'static {
    /// Reads the operation's lock row `FOR SHARE`: whether it is running with a live lease (by
    /// `clock_timestamp()`). The catalog calls it first in a tied cut, delete or commit.
    fn operation_live<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        operation_id: Uuid,
    ) -> GitFuture<'a, bool>;

    /// Takes the lock row `FOR UPDATE` of the working copy whose folder is `folder`, before a move of that folder;
    /// `None` when the folder is no working copy.
    fn copy_folder<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        volume_id: Uuid,
        folder: &'a str,
    ) -> GitFuture<'a, Option<CopyFolder>>;

    /// Records the folder's new path, in the move's transaction.
    fn copy_folder_moved<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        copy_id: Uuid,
        folder: &'a str,
    ) -> GitFuture<'a, ()>;

    /// Whether a working copy lies under `folder` (a move of a folder that holds copies).
    fn has_copy_under<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        volume_id: Uuid,
        folder: &'a str,
    ) -> GitFuture<'a, bool>;

    /// The versions recorded by an operation with a put-back pending: version removal skips them, and keeps a
    /// deleted row that has one.
    fn held_versions<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        volume_id: Uuid,
    ) -> GitFuture<'a, Vec<HeldVersion>>;
}

/// A tied cut.
#[derive(Debug, Clone)]
pub struct TiedCut<'a> {
    /// The operation the write belongs to.
    pub operation_id: Uuid,
    /// The volume.
    pub volume_id: Uuid,
    /// The file's path in it.
    pub path: &'a str,
    /// The copy's owner, who writes.
    pub principal_id: Uuid,
    /// The token of the version the write replaces; `None` for a new file. A tied handle never replaces the head
    /// without keeping it.
    pub if_version: Option<Uuid>,
    /// How long the handle is good for, at most 5 minutes.
    pub lifetime: Duration,
}

/// A tied delete.
#[derive(Debug, Clone)]
pub struct TiedDelete<'a> {
    /// The operation the delete belongs to.
    pub operation_id: Uuid,
    /// The volume.
    pub volume_id: Uuid,
    /// The file's path in it.
    pub path: &'a str,
    /// The token of the version the delete removes.
    pub if_version: Uuid,
    /// The copy's owner, who deletes.
    pub principal_id: Uuid,
}

/// The path's live file as the tied call found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Before {
    /// The file.
    pub file_id: Uuid,
    /// Its version number.
    pub version_seq: i64,
}

/// A cut tied handle. It is committed by [`GitFiles::commit_tied`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TiedHandle {
    /// The handle.
    pub handle_id: Uuid,
    /// The file the handle writes: the path's live file, or the headless file of a new path.
    pub file_id: Uuid,
    /// The one store key the bytes go to.
    pub staging_key: String,
    /// When it ends.
    pub expires_at: Timestamp,
    /// The path's live file before the cut; `None` when there was none. The Git module records it.
    pub before: Option<Before>,
}

/// What made a version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TieKind {
    /// A save by a person or an operation.
    Save,
    /// A write made outside the platform, adopted.
    Outside,
    /// A rename.
    Rename,
    /// A delete: not a version of content.
    Delete,
}

/// A committed write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommittedFile {
    /// The file.
    pub file_id: Uuid,
    /// Its new token.
    pub version_token: Uuid,
    /// Its new version number.
    pub version_seq: i64,
}

/// One version of a file, as the put-back reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TiedVersion {
    /// Its number; `None` for an outside write that no adoption saw.
    pub version_seq: Option<i64>,
    /// What made it.
    pub kind: TieKind,
    /// Whether it is tied to the operation asked about.
    pub tied: bool,
    /// Its commit time.
    pub committed_at: Timestamp,
    /// Its object's key and store version id, when it has an object.
    pub object: Option<(String, Option<String>)>,
}

/// A file's ties to one operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTies {
    /// The row's token.
    pub version_token: Uuid,
    /// When it was deleted.
    pub deleted_at: Option<Timestamp>,
    /// The operation whose tied delete deleted it.
    pub deleted_by_operation: Option<Uuid>,
    /// Every version, in `version_seq` order.
    pub versions: Vec<TiedVersion>,
}

/// A row at a path, live or deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowAt {
    /// The file.
    pub file_id: Uuid,
    /// Its token.
    pub version_token: Uuid,
    /// Whether it is deleted.
    pub deleted: bool,
}

/// A version of a file to copy from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Source {
    /// The file.
    pub file_id: Uuid,
    /// The version.
    pub version_seq: i64,
}

/// One of the four writes of a put-back. Each goes through an untied handle with the copy owner's principal and is
/// not checked against the quota.
#[derive(Debug, Clone)]
pub enum PutBack<'a> {
    /// The file gets the recorded version's content again.
    Restore {
        /// The version to copy, of the file to write.
        from: Source,
        /// The token the Git module judged.
        if_version: Uuid,
    },
    /// The file the operation made is deleted.
    Delete {
        /// Its path.
        path: &'a str,
        /// The token the Git module judged.
        if_version: Uuid,
    },
    /// The file the operation deleted comes back.
    Undelete {
        /// The deleted file.
        file_id: Uuid,
        /// The token the Git module judged; `None`: the path has no live row.
        if_version: Option<Uuid>,
        /// The live file at the path that is the operation's own, deleted first in the same transaction.
        replaces: Option<Uuid>,
    },
    /// The recovery create: a new file at a free path with a deleted file's version.
    Create {
        /// The new path.
        path: &'a str,
        /// The version of a deleted file of the same volume.
        from: Source,
    },
}

/// A put-back or `take` whose object copy and path read are done, to commit in the caller's transaction. Only the
/// catalog that made it reads it.
#[derive(Debug)]
pub struct Prepared(pub Box<dyn Any + Send>);

/// A conflict side to write into the work tree. Checked against the quota like any write of the person's.
#[derive(Debug, Clone)]
pub struct Take<'a> {
    /// The volume of the work tree.
    pub volume_id: Uuid,
    /// The work-tree path.
    pub path: &'a str,
    /// The copy's owner.
    pub principal_id: Uuid,
    /// The side object's key in the hidden volume; `None`: the side deleted the path. A side named here that is not
    /// in the store is refused ([`GitFilesError::Absent`]), never read as a delete.
    pub side_key: Option<&'a str>,
    /// The path's token judged under the `:resolve` lock; `None` for a path with no file.
    pub if_version: Option<Uuid>,
}

/// The catalog's side, implemented by the catalog.
pub trait GitFiles: Send + Sync + 'static {
    /// Cuts a tied handle in the Git module's transaction. The Git module then inserts the path's record row and
    /// commits.
    fn tied_cut<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        git: &'a dyn GitOperations,
        cut: &'a TiedCut<'a>,
    ) -> GitFuture<'a, TiedHandle>;

    /// Deletes a file under the operation's tie, in the Git module's transaction. What the delete found.
    fn tied_delete<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        git: &'a dyn GitOperations,
        delete: &'a TiedDelete<'a>,
    ) -> GitFuture<'a, Before>;

    /// Commits a tied handle whose bytes are at its staging key: [`GitOperations::operation_live`] is asked first,
    /// in the commit's transaction.
    fn commit_tied<'a>(
        &'a self,
        tenant: Tenant,
        git: &'a dyn GitOperations,
        file_id: Uuid,
        handle_id: Uuid,
    ) -> GitFuture<'a, CommittedFile>;

    /// Voids the operation's open handles in one statement, in the Git module's marking transaction; how many.
    fn void_operation<'a>(&'a self, tx: &'a mut TenantTx, operation_id: Uuid)
    -> GitFuture<'a, u64>;

    /// The file's row and every version of it, with each version's tie to `operation_id`.
    fn file_ties<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        file_id: Uuid,
        operation_id: Uuid,
    ) -> GitFuture<'a, FileTies>;

    /// The rows at a path, live and deleted.
    fn rows_at<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        volume_id: Uuid,
        path: &'a str,
    ) -> GitFuture<'a, Vec<RowAt>>;
}

/// The catalog's writes that put a lost operation's files back, and a `take`, implemented by the catalog.
///
/// **One prepared write per transaction:** commit each [`Prepared`] in a transaction of its own. A write that only
/// checks the head locks the file without the schema's quota row, so a second write committed after it in the same
/// transaction would take the two locks in the order opposite to an ordinary save's.
pub trait GitPutBack: Send + Sync + 'static {
    /// Step one of a put-back, outside any transaction of the caller's: the object copy and the path read.
    fn prepare_put_back<'a>(
        &'a self,
        tenant: Tenant,
        volume_id: Uuid,
        principal_id: Uuid,
        write: &'a PutBack<'a>,
    ) -> GitFuture<'a, Prepared>;

    /// Step one of a `take`.
    fn prepare_take<'a>(&'a self, tenant: Tenant, take: &'a Take<'a>) -> GitFuture<'a, Prepared>;

    /// Step two of both, in the caller's transaction. A loser changes nothing.
    fn commit_prepared<'a>(&'a self, tx: &'a mut TenantTx, prepared: Prepared)
    -> GitFuture<'a, ()>;
}
