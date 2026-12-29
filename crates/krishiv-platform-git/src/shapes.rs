// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the Git routes take and answer. The kinds, states and changes marked "open" may gain values: a client shows
//! one it doesn't know as text.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// A new copy of a repository.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateGitCopy {
    /// The repository's `https` address, without a user, a password, a query or a fragment.
    pub repo_url: String,
    /// The branch to check out.
    pub branch: String,
    /// The id of the secret with the Git credential for the repository's host. The caller needs `READ` on it.
    pub secret: String,
    /// The name of the copy's folder in the caller's Git folder; the repository's name when absent.
    #[serde(default)]
    pub folder: Option<String>,
}

/// A commit of the copy's changed files.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitGitCopy {
    /// The commit's message, at most 64 KiB. It is kept in the repository only.
    pub message: String,
    /// The changed files to commit. While merging it must be empty: the commit covers every settled file.
    #[serde(default)]
    pub paths: Vec<String>,
}

/// A change of the copy's branch.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckoutGitBranch {
    /// The branch.
    pub branch: String,
    /// Makes the branch from the current commit.
    #[serde(default)]
    pub create: bool,
}

/// The changed files to bring back to the last commit.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DiscardGitChanges {
    /// The files, each exactly as the copy lists it.
    pub paths: Vec<String>,
}

/// How a conflict is settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GitTake {
    /// The caller's side replaces the file.
    Mine,
    /// The remote's side replaces the file.
    Theirs,
    /// The file stays as the caller edited it.
    Edited,
}

impl GitTake {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::Mine => "mine",
            Self::Theirs => "theirs",
            Self::Edited => "edited",
        }
    }
}

/// The settling of one conflict.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolveGitConflict {
    /// The file, exactly as the conflict lists it.
    pub path: String,
    /// Which side the file takes. A settled conflict may be settled again.
    pub take: GitTake,
}

/// The secret a copy signs in with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct GitSecret {
    /// Its id.
    pub id: String,
    /// Its name.
    pub name: String,
}

/// A file that differs from the last commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GitChange {
    /// Its path in the copy's folder.
    pub path: String,
    /// `added`, `changed` or `deleted` (open).
    pub change: String,
}

/// One side of a conflict: either `absent`, or the other three fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct GitSide {
    /// True when the file doesn't exist on this side.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub absent: Option<bool>,
    /// Its size in bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<i64>,
    /// The SHA-256 of its content, in hex.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Where the data plane serves its content, for a `read` ticket of the copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay_path: Option<String>,
}

/// A file that the caller and the remote both changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct GitConflict {
    /// Its path in the copy's folder.
    pub path: String,
    /// `unsettled`, `mine`, `theirs` or `edited` (open).
    pub state: String,
    /// The caller's side.
    pub mine: GitSide,
    /// The remote's side.
    pub theirs: GitSide,
}

/// A file of the caller that a failed operation had replaced and that was put back under another name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RecoveredGitFile {
    /// The file.
    pub path: String,
    /// Where its earlier content is now.
    pub recovered_path: String,
}

/// Why an operation failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GitOperationError {
    /// A `KRISHIV_GIT_…` class (open).
    pub code: String,
    /// What happened, in words. Never Git's own output.
    pub message: String,
    /// The files it is about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// The files that were put back under another name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recovered: Vec<RecoveredGitFile>,
}

/// One operation on a copy. A copy runs one at a time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct GitOperation {
    /// Its id.
    pub id: String,
    /// `clone`, `status`, `pull`, `commit`, `push`, `checkout`, `discard` or `abort_merge` (open).
    pub kind: String,
    /// `queued`, `running`, `done` or `failed` (open).
    pub state: String,
    /// When it was asked for.
    pub started_at: String,
    /// When it ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    /// While `failed`: why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<GitOperationError>,
}

/// A person's copy of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct GitCopy {
    /// Its id.
    pub id: String,
    /// The repository's address.
    pub repo_url: String,
    /// The branch it is on.
    pub branch: String,
    /// The name of its folder in the caller's Git folder.
    pub folder: String,
    /// The secret it signs in with; absent when the secret is gone or the caller may not read it any more.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<GitSecret>,
    /// The commit it is at; absent before the first clone ends and for an empty repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// Commits the remote doesn't have, as of `status_at`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead: Option<i32>,
    /// Commits of the remote that the copy doesn't have, as of `status_at`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<i32>,
    /// True after a pull that met conflicts, until the merge is committed or aborted.
    pub merging: bool,
    /// The files that differ from the last commit as of `status_at`, at most 1,000.
    pub changes: Vec<GitChange>,
    /// How many files differ.
    pub changes_total: i32,
    /// The conflicts of the merge, by path.
    pub conflicts: Vec<GitConflict>,
    /// When the changes were last read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_at: Option<String>,
    /// The newest operation, ended or not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<GitOperation>,
}

/// A new copy and the clone that fills it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct StartedGitCopy {
    /// The copy's id.
    pub id: String,
    /// The clone.
    pub operation: GitOperation,
}

/// The caller's copies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct GitCopyList {
    /// The copies by folder name, at most 20.
    pub copies: Vec<GitCopy>,
}
