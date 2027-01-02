// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What this module asks of the catalog, the computes and the signer. `platformd` implements the traits, so this crate
//! depends on no other module.

use std::future::Future;
use std::pin::Pin;

use jiff::Timestamp;
use krishiv_platform_api::Caller;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::shapes::{NotebookWriter, TicketRight};

/// The answer of a seam.
pub type SeamFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ApiError>> + Send + 'a>>;

/// A file the caller may read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFacts {
    /// The file.
    pub id: Uuid,
    /// The volume that holds it. Rights are decided per volume.
    pub volume: Uuid,
    /// Its path, `/Volumes/<catalog>/<schema>/<volume>/<path>`.
    pub path: String,
    /// Its volume's name, `<catalog>.<schema>.<volume>`. A name may hold `/`, so it is not cut out of the path.
    pub volume_name: String,
    /// Whether the caller may also write it.
    pub may_write: bool,
}

/// The catalog's files.
pub trait Files: Send + Sync + 'static {
    /// Those of `files` that exist and the caller may read, in any order. An id that is missing from the answer is
    /// unknown, deleted or hidden: the caller is never told which.
    fn files<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
        files: &'a [Uuid],
    ) -> SeamFuture<'a, Vec<FileFacts>>;

    /// Voids the file's open write handles that were cut for a generation before `generation`.
    fn void_saves<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        file: Uuid,
        generation: i64,
    ) -> SeamFuture<'a, ()>;

    /// Whether the write handle has not ended: neither saved nor voided. One that only expired has not: a take over
    /// then still waits out its time, since a save that got no URL may be asked for again.
    fn save_open<'a>(&'a self, tx: &'a mut TenantTx, handle: Uuid) -> SeamFuture<'a, bool>;
}

/// A file's current version and where its bytes are read.
#[derive(Clone)]
pub struct ContentsRead {
    /// Reads the bytes with no credentials; `None` from [`Contents::current`].
    pub url: Option<String>,
    /// The `ETag` the object at `url` has, when the catalog records one.
    pub etag: Option<String>,
    /// The path in the volume.
    pub path: String,
    /// The bytes of the version.
    pub size: u64,
    /// The version's token.
    pub version: String,
    /// When it was written (RFC 3339).
    pub modified_at: String,
    /// Who wrote it, when known.
    pub modified_by: Option<NotebookWriter>,
}

/// The URL is a credential, so it is never printed.
impl std::fmt::Debug for ContentsRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContentsRead")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// A save to start.
#[derive(Debug, Clone, Copy)]
pub struct Save<'a> {
    /// The notebook's file, which the caller may write.
    pub file: &'a FileFacts,
    /// The token of the version the save replaces.
    pub base: Uuid,
    /// The generation of the editing row: the handle is voided when the row goes to somebody else.
    pub generation: i64,
    /// How long the handle is good for, in seconds.
    pub seconds: u32,
}

/// A handle of one save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveHandle {
    /// Its id.
    pub id: Uuid,
    /// The one store key its bytes go to.
    pub staging_key: String,
}

/// The bytes a save is to upload.
#[derive(Debug, Clone, Copy)]
pub struct Upload<'a> {
    /// How many.
    pub size: u64,
    /// Their SHA-256, in base64.
    pub checksum_sha256: &'a str,
    /// How long the URL is good for, in seconds.
    pub seconds: u32,
}

/// Where a save's bytes are uploaded.
#[derive(Clone)]
pub struct UploadUrl {
    /// Takes one `PUT` with no credentials.
    pub url: String,
    /// The headers it must carry.
    pub headers: Vec<(String, String)>,
}

/// The URL is a credential, so it is never printed.
impl std::fmt::Debug for UploadUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadUrl").finish_non_exhaustive()
    }
}

/// A file's bytes, as the storage holds them.
pub trait Contents: Send + Sync + 'static {
    /// A URL that reads the file's current bytes for `seconds`, recorded as a download by `caller`. The caller of
    /// this has already checked that `caller` may read `file`; a file that has left `file.volume` since is not found.
    fn read_url<'a>(
        &'a self,
        caller: &'a Caller,
        workspace: Uuid,
        file: &'a FileFacts,
        seconds: u32,
        recorder: &'a Recorder,
    ) -> SeamFuture<'a, ContentsRead>;

    /// The file's current version and path, as [`Contents::read_url`] gives them but with no URL and nothing
    /// recorded. The same rights are the caller's to check.
    fn current<'a>(
        &'a self,
        caller: &'a Caller,
        workspace: Uuid,
        file: &'a FileFacts,
    ) -> SeamFuture<'a, ContentsRead>;

    /// Cuts the handle of a save in `tx`: a stale `base` is `409 KRISHIV_NOTEBOOK_CHANGED`. The head is replaced
    /// without keeping it when this person saved a kept version under a minute ago.
    fn cut_save<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        save: Save<'a>,
    ) -> SeamFuture<'a, SaveHandle>;

    /// A URL that writes the handle's staging object with exactly these bytes. Called with no
    /// transaction open.
    fn upload_url<'a>(
        &'a self,
        caller: &'a Caller,
        workspace: Uuid,
        file: &'a FileFacts,
        handle: &'a SaveHandle,
        upload: Upload<'a>,
    ) -> SeamFuture<'a, UploadUrl>;

    /// Commits the caller's save `handle` of `file`: the new version's token, with the transaction still open for
    /// the record. Only a handle this person was given by [`Contents::cut_save`] is committed.
    fn commit_save<'a>(
        &'a self,
        caller: &'a Caller,
        workspace: Uuid,
        file: &'a FileFacts,
        handle: Uuid,
    ) -> SeamFuture<'a, (TenantTx, Uuid)>;
}

/// An install with no store for file bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NoContents;

impl Contents for NoContents {
    fn cut_save<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _save: Save<'a>,
    ) -> SeamFuture<'a, SaveHandle> {
        Box::pin(async { Err(no_storage("saved")) })
    }

    fn upload_url<'a>(
        &'a self,
        _caller: &'a Caller,
        _workspace: Uuid,
        _file: &'a FileFacts,
        _handle: &'a SaveHandle,
        _upload: Upload<'a>,
    ) -> SeamFuture<'a, UploadUrl> {
        Box::pin(async { Err(no_storage("saved")) })
    }

    fn commit_save<'a>(
        &'a self,
        _caller: &'a Caller,
        _workspace: Uuid,
        _file: &'a FileFacts,
        _handle: Uuid,
    ) -> SeamFuture<'a, (TenantTx, Uuid)> {
        Box::pin(async { Err(no_storage("saved")) })
    }

    fn read_url<'a>(
        &'a self,
        _caller: &'a Caller,
        _workspace: Uuid,
        _file: &'a FileFacts,
        _seconds: u32,
        _recorder: &'a Recorder,
    ) -> SeamFuture<'a, ContentsRead> {
        Box::pin(async { Err(no_storage("opened")) })
    }

    fn current<'a>(
        &'a self,
        _caller: &'a Caller,
        _workspace: Uuid,
        _file: &'a FileFacts,
    ) -> SeamFuture<'a, ContentsRead> {
        Box::pin(async { Err(no_storage("opened")) })
    }
}

fn no_storage(what: &str) -> ApiError {
    ApiError::new(
        ErrorCode::NotReady,
        format!("This install has no file storage, so notebooks cannot be {what}."),
    )
    .with_hint("Ask the person who runs the install to give it an object store.")
}

/// Which compute is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComputePick<'a> {
    /// The one with this name.
    Name(&'a str),
    /// The one with this id.
    Id(Uuid),
    /// The workspace's default.
    Default,
}

/// A compute the caller may use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputeFacts {
    /// Its id.
    pub id: Uuid,
    /// Its name.
    pub name: String,
}

/// The workspace's computes.
pub trait Computes: Send + Sync + 'static {
    /// The compute, if it exists and the caller may use it. It may open its own transaction, so it is called with
    /// none open.
    fn compute<'a>(
        &'a self,
        caller: &'a Caller,
        workspace: Uuid,
        pick: ComputePick<'a>,
    ) -> SeamFuture<'a, Option<ComputeFacts>>;
}

/// The Git copies.
pub trait GitCopies: Send + Sync + 'static {
    /// Whether the caller's own copy is merging; `None` for another person's copy and for none.
    fn merging<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        copy: Uuid,
    ) -> SeamFuture<'a, Option<bool>>;
}

/// What a ticket is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketSubject {
    /// A notebook, by its file.
    File(Uuid),
    /// The sides of the conflicts of a Git copy.
    GitCopy(Uuid),
}

/// What a ticket says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketClaims {
    /// The organization.
    pub org: Uuid,
    /// The workspace.
    pub workspace: Uuid,
    /// What it is for.
    pub subject: TicketSubject,
    /// Whose ticket it is.
    pub person: Uuid,
    /// What it allows.
    pub right: TicketRight,
    /// The kernel it is for.
    pub kernel: Option<Uuid>,
    /// The editing row's generation, on an `edit` ticket.
    pub generation: Option<i64>,
    /// Whether the caller came with a token and not with the page's cookie.
    pub token: bool,
    /// When it was made, in whole seconds since 1970.
    pub issued_at: i64,
    /// When it ends, in whole seconds since 1970.
    pub expires_at: i64,
}

/// What a presented ticket for a notebook proves. Every right reads; only an `edit` ticket has a generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Presented {
    /// The organization.
    pub org: Uuid,
    /// The workspace.
    pub workspace: Uuid,
    /// The notebook's file.
    pub file: Uuid,
    /// Whose ticket it is.
    pub person: Uuid,
    /// The editing row's generation, on an `edit` ticket: what makes it a ticket to save.
    pub generation: Option<i64>,
    /// A ticket to run code: what may start a kernel.
    pub run: bool,
}

/// Signs and checks tickets.
pub trait TicketMint: Send + Sync + 'static {
    /// The signed ticket.
    ///
    /// # Errors
    /// `503 unavailable` while the installation has no signing key yet.
    fn mint(&self, claims: &TicketClaims) -> Result<String, ApiError>;

    /// The public keys the tickets verify against, as a JSON Web Key Set.
    ///
    /// # Errors
    /// `503 unavailable` while the installation has no signing key yet.
    fn key_set(&self) -> Result<String, ApiError>;

    /// What the ticket proves, if this install signed it, it is for a notebook's file and it has not ended at `now`.
    ///
    /// # Errors
    /// `403 permission_denied` for any other ticket; `503 unavailable` while there is no signing key.
    fn verify(&self, ticket: &str, now: Timestamp) -> Result<Presented, ApiError>;
}
