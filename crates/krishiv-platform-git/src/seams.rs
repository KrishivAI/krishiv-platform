// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What this module asks of the others. `platformd` implements the seams; the tests have their own.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use krishiv_platform_api::Caller;
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::ApiError;
use uuid::Uuid;

/// The answer of a seam.
pub type SeamFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ApiError>> + Send + 'a>>;

/// A secret the caller may read. Its value is never here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretFacts {
    /// Its id as the copy's row keeps it.
    pub id: Uuid,
    /// Its id as the routes write it.
    pub public_id: String,
    /// Its name.
    pub name: String,
    /// The host a Git credential is for, with its port when that is not 443; `None` for any other kind of secret.
    pub git_host: Option<String>,
}

/// The secrets and the caller's right `READ` on them.
pub trait Secrets: Send + Sync + 'static {
    /// The secret with this public id, when the caller may read it. An id that is none is `None` too.
    fn named<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
        secret: &'a str,
    ) -> SeamFuture<'a, Option<SecretFacts>>;

    /// Those of `secrets` that the caller may read, in any order.
    fn readable<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
        secrets: &'a [Uuid],
    ) -> SeamFuture<'a, Vec<SecretFacts>>;
}

/// The caller's Git folder in their personal volume.
pub trait Folders: Send + Sync + 'static {
    /// True when no file is under `folder`, a single name in the caller's Git folder.
    fn is_empty<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
        folder: &'a str,
    ) -> SeamFuture<'a, bool>;
}

/// The side of a conflict that a file takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TakenSide<'a> {
    /// The copy.
    pub copy: Uuid,
    /// The pull that met the conflict: its id is in the side's object key.
    pub merge_operation: Uuid,
    /// The conflict's number, in the object key too.
    pub n: i32,
    /// `mine` or `theirs`.
    pub side: &'static str,
    /// True when the file doesn't exist on this side: taking it deletes the file.
    pub absent: bool,
    /// The copy's folder.
    pub folder: &'a str,
    /// The file's path in the folder.
    pub path: &'a str,
}

/// The stored sides of the conflicts.
pub trait Sides: Send + Sync + 'static {
    /// Puts the side in the file's place, as the caller. The copy's row is locked in `tx`; files and write handles
    /// come after it in the lock order.
    fn take<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
        taken: TakenSide<'a>,
    ) -> SeamFuture<'a, ()>;

    /// Has the stored repository and sides of a copy removed, when `tx` commits. The folder's files stay.
    fn forget<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
        copy: Uuid,
    ) -> SeamFuture<'a, ()>;
}

/// What an operation does. The parameters are in no row: they go from the request to the operation's sandbox.
#[derive(Clone, PartialEq, Eq)]
pub enum Work {
    /// Clones the repository into the empty folder.
    Clone,
    /// Reads the changes, and how far the remote is.
    Status,
    /// Fetches and merges the remote's branch.
    Pull,
    /// Commits files.
    Commit {
        /// The message.
        message: String,
        /// The files; empty while merging, for every settled file.
        paths: Vec<String>,
    },
    /// Sends the commits to the remote.
    Push,
    /// Changes the branch.
    Checkout {
        /// The branch.
        branch: String,
        /// Makes it from the current commit.
        create: bool,
    },
    /// Brings files back to the last commit.
    Discard {
        /// The files.
        paths: Vec<String>,
    },
    /// Ends the merge and brings the files back to the commit before the pull.
    AbortMerge,
}

impl Work {
    /// The kind as the operation's row has it.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Clone => "clone",
            Self::Status => "status",
            Self::Pull => "pull",
            Self::Commit { .. } => "commit",
            Self::Push => "push",
            Self::Checkout { .. } => "checkout",
            Self::Discard { .. } => "discard",
            Self::AbortMerge => "abort_merge",
        }
    }
}

/// The kind only: a message and paths are the person's own words.
impl fmt::Debug for Work {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Work").field(&self.kind()).finish()
    }
}

/// A queued operation, for the runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedOperation {
    /// The organization.
    pub org: Uuid,
    /// The workspace.
    pub workspace: Uuid,
    /// The person whose copy it is.
    pub person: Uuid,
    /// The copy.
    pub copy: Uuid,
    /// The operation.
    pub operation: Uuid,
    /// The repository's address.
    pub repo_url: String,
    /// The copy's branch.
    pub branch: String,
    /// The copy's folder.
    pub folder: String,
    /// The secret to sign in with.
    pub secret: Uuid,
    /// What to do.
    pub work: Work,
}

/// Runs the operations in sandboxes of their own.
pub trait Runner: Send + Sync + 'static {
    /// Takes the operation on. Called with no transaction open and after its row is there; an error fails the
    /// operation.
    fn start(&self, queued: QueuedOperation) -> SeamFuture<'_, ()>;
}
