// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The request and answer bodies of the notebook routes. The doc comments are the descriptions of the API reference.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Asks for the caller's session of a notebook.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateNotebookSession {
    /// The notebook's catalog file id: a rename or move keeps it.
    pub file_id: String,
    /// A compute the caller may use; absent, the last one used for this file, else the workspace's default.
    pub compute: Option<String>,
}

/// Moves a session to another compute.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SwitchNotebookCompute {
    /// The name of a compute the caller may use.
    pub compute: String,
}

/// What a ticket allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TicketRight {
    /// Read the notebook and its outputs.
    Read,
    /// Save the notebook.
    Edit,
    /// Run cells and store their outputs.
    Run,
}

impl TicketRight {
    /// The right as the API writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Edit => "edit",
            Self::Run => "run",
        }
    }
}

/// Asks for a ticket, for a notebook or for a Git copy: exactly one of `file_id` and `git_copy_id`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NotebookTicketRequest {
    /// The notebook's catalog file id: a rename or move keeps it.
    pub file_id: Option<String>,
    /// The caller's own Git copy while it merges, to read the sides of its conflicts: with `read` only.
    pub git_copy_id: Option<String>,
    /// What the ticket is to allow.
    pub right: TicketRight,
    /// With `run`: the kernel the socket is for (the caller's own).
    pub kernel_id: Option<String>,
    /// With `edit`: take editing over from the person holding it.
    pub take_over: Option<bool>,
}

/// A person, as others see them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotebookPerson {
    /// Their id.
    pub id: String,
    /// Their name.
    pub name: String,
}

/// The state of a kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KernelState {
    /// It is being started: `stage` says how far it is.
    Starting,
    /// It takes cells.
    Ready,
    /// It is being started again in the same session.
    Restarting,
    /// It is gone: `reason` says why.
    Stopped,
}

/// How far a starting kernel is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KernelStage {
    /// It waits for room.
    Queued,
    /// Its sandbox is being started.
    Sandbox,
    /// Its environment is being put together.
    Environment,
    /// The kernel's process is starting.
    Kernel,
    /// It connects to the compute.
    Session,
}

/// Why a kernel stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KernelStopped {
    /// Its person stopped it.
    User,
    /// It ran nothing for too long.
    Idle,
    /// It reached the longest life of a kernel.
    Lifetime,
    /// A workspace admin stopped it.
    Admin,
    /// It ended by itself.
    Crash,
}

/// Which stop is coming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KernelStopReason {
    /// It runs nothing.
    Idle,
    /// It reaches the longest life of a kernel.
    Lifetime,
}

/// A kernel of a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Kernel {
    /// Its id.
    pub id: String,
    /// Its language: `python`.
    pub language: String,
    /// Its state.
    pub state: KernelState,
    /// While `starting`: the stage it is in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<KernelStage>,
    /// While `stopped`: why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<KernelStopped>,
    /// While `stopped`: some output never reached the store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outputs_lost: Option<bool>,
    /// Set from 10 minutes before an idle stop, and from an hour before the lifetime ends: the earlier of the two.
    /// While a cell runs only the lifetime applies. True at the read; a later cell moves it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stops_at: Option<String>,
    /// With `stops_at`: which stop it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<KernelStopReason>,
    /// A label for the session's kernels, never an order: the page tells a restarted kernel from the one it knew.
    pub kernel_no: i32,
    /// Since when it is in this state.
    pub since: String,
}

/// A person's session for one notebook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotebookSession {
    /// Its id.
    pub id: String,
    /// The notebook's catalog file id.
    pub file_id: String,
    /// The compute's name. Absent when the compute no longer exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compute: Option<String>,
    /// Its kernels, one for each language: the live one, else the last one stopped.
    pub kernels: Vec<Kernel>,
    /// When it was made.
    pub created_at: String,
}

/// A kernel of the workspace's list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ListedKernel {
    /// The kernel.
    #[serde(flatten)]
    pub kernel: Kernel,
    /// Its session.
    pub session_id: String,
    /// Whose it is.
    pub person: NotebookPerson,
    /// The compute's name. Absent when the compute no longer exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compute: Option<String>,
    /// The notebook's file id. Absent when the caller may not read the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    /// The notebook's path. Absent when the caller may not read the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// The kernels that run in the workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct KernelList {
    /// The kernels that are not stopped, the newest state first; at most 1,000.
    pub kernels: Vec<ListedKernel>,
}

/// A ticket for the notebook paths of the data plane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotebookTicket {
    /// Sent as `Authorization: Bearer` on the notebook paths of the data plane, and as the first message on a kernel
    /// socket; never with the cookie.
    pub ticket: String,
    /// What it allows.
    pub right: TicketRight,
    /// With `edit`: the editing row's generation, to read only. A save after a take over is refused with
    /// `KRISHIV_NOTEBOOK_BEING_EDITED`; a stale `If-Match` with `KRISHIV_NOTEBOOK_CHANGED`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<i64>,
    /// When it ends: 60 seconds after it was made.
    pub expires_at: String,
}

/// Where a take over is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HandoverState {
    /// The person editing may still finish their last save.
    HandingOver,
}

/// Editing is being handed over to the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotebookHandover {
    /// Where the take over is.
    pub state: HandoverState,
    /// Ask again after this many milliseconds (500 today).
    pub retry_after_ms: u32,
    /// Who is still editing.
    pub holder: NotebookPerson,
}

/// Who is editing a notebook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotebookPresence {
    /// The notebook's catalog file id.
    pub file_id: String,
    /// Absent when nobody is editing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub holder: Option<NotebookPerson>,
    /// Since when they are editing. Absent when nobody is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
}

/// What the relay asks to do with a notebook's bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotebookFileVerb {
    /// Read the notebook as it is saved.
    Read,
    /// Save the notebook: one upload, then `notebook-files:commit`. Needs an `edit` ticket of the person editing.
    Write,
    /// Ask which version the notebook is and where, after its bytes were read: no URL, and no download recorded.
    Check,
}

/// `POST /internal/v1/kernels:start`.
#[derive(Clone, Deserialize, ToSchema)]
pub struct StartNotebookKernel {
    /// The person's ticket to run the notebook, as the relay was given it.
    pub ticket: String,
    /// The person's session of that notebook.
    pub session_id: String,
}

/// The ticket is a credential, so it is never printed.
impl std::fmt::Debug for StartNotebookKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartNotebookKernel")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

/// `POST /internal/v1/notebook-files:authorize`.
#[derive(Clone, Deserialize, ToSchema)]
pub struct AuthorizeNotebookFile {
    /// The notebook's file.
    pub file_id: String,
    /// What is asked for.
    pub verb: NotebookFileVerb,
    /// The person's ticket for the notebook, as the relay was given it.
    pub ticket: String,
    /// With `write`: the version token of the notebook the save changes.
    #[serde(default)]
    pub base_version: Option<String>,
    /// With `write`: the bytes to be uploaded.
    #[serde(default)]
    pub size: Option<u64>,
    /// With `write`: the SHA-256 of those bytes, in base64.
    #[serde(default)]
    pub checksum_sha256: Option<String>,
}

/// What `notebook-files:authorize` answers: by the verb asked.
#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(untagged)]
pub enum NotebookFileAnswer {
    /// For `read`.
    Read(NotebookFileRead),
    /// For `write`.
    Write(NotebookFileWrite),
}

/// Where a save's bytes are uploaded.
#[derive(Clone, Serialize, ToSchema)]
pub struct NotebookFileWrite {
    /// `PUT` the bytes to it with no credentials, once. Anyone who has it can use it.
    pub url: String,
    /// The headers the `PUT` must carry, as name and value.
    pub headers: Vec<(String, String)>,
    /// Names this save to `notebook-files:commit`.
    pub handle_id: String,
}

/// The URL is a credential, so it is never printed.
impl std::fmt::Debug for NotebookFileWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotebookFileWrite")
            .field("handle_id", &self.handle_id)
            .finish_non_exhaustive()
    }
}

/// `POST /internal/v1/notebook-files:commit`.
#[derive(Clone, Deserialize, ToSchema)]
pub struct CommitNotebookFile {
    /// The notebook's file.
    pub file_id: String,
    /// The `handle_id` of the save.
    pub handle_id: String,
    /// The person's `edit` ticket for the notebook.
    pub ticket: String,
}

/// The ticket is a credential, so it is never printed.
impl std::fmt::Debug for CommitNotebookFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommitNotebookFile")
            .field("file_id", &self.file_id)
            .field("handle_id", &self.handle_id)
            .finish_non_exhaustive()
    }
}

/// The saved notebook's new version.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct NotebookFileCommitted {
    /// The token the next save names as its base.
    pub version: String,
}

/// The ticket is a credential, so it is never printed.
impl std::fmt::Debug for AuthorizeNotebookFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorizeNotebookFile")
            .field("file_id", &self.file_id)
            .field("verb", &self.verb)
            .finish_non_exhaustive()
    }
}

/// Where the notebook's bytes are read.
#[derive(Clone, Serialize, ToSchema)]
pub struct NotebookFileRead {
    /// `GET` it with no credentials. It reads this one file for at most 5 minutes; anyone who has it can use it.
    /// Absent for `check`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The `ETag` the object at `url` has, when the catalog records one: bytes with another are not this version's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// The volume's full name, `<catalog>.<schema>.<volume>`.
    pub volume: String,
    /// The volume's id.
    pub volume_id: String,
    /// The path in the volume.
    pub path: String,
    /// The version's size in bytes.
    pub size: u64,
    /// The version's token: what a save names as its base.
    pub version: String,
    /// When the version was written (RFC 3339).
    pub modified_at: String,
    /// Who wrote the version, when the catalog knows the person and their name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified_by: Option<NotebookWriter>,
}

/// The person who wrote a notebook's version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotebookWriter {
    /// The person's id.
    pub id: String,
    /// The name to show.
    pub name: String,
}

/// The URL is a credential, so it is never printed.
impl std::fmt::Debug for NotebookFileRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotebookFileRead").finish_non_exhaustive()
    }
}

/// The keys notebook tickets verify against (RFC 7517).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NotebookTicketKeys {
    /// Each a P-256 public key: `kid`, `kty`, `crv`, `x`, `y`, `alg` `ES256`, `use` `sig`.
    pub keys: Vec<std::collections::BTreeMap<String, String>>,
}
