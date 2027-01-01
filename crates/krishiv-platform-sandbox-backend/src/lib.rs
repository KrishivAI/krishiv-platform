// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sandbox backend interface: what turns a sandbox row into an isolated place that runs code we did not write.
//!
//! - [`SandboxBackend`] is lifecycle only. A sandbox's content (code, output, files) never passes through it or
//!   through `platformd`: it goes over the data channel of `krishiv-sandboxd` (`krishiv-sandbox-protocol`).
//! - [`SandboxSpec`] is what a backend is given, with [its hash](SandboxSpec::hash), which makes `create` idempotent.
//! - [`SandboxCaps`] is what a backend can enforce, measured where it can be; [`choose`] picks a backend for a
//!   policy and a profile, and refuses rather than take a weaker one.
//!
//! A backend never writes Postgres: it returns [`Observed`] and the sandbox manager writes the state.

mod caps;
mod check;
mod choice;
mod hosts;
mod output;
mod spec;

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;

use jiff::Timestamp;
use krishiv_platform_types::SandboxId;
use serde_json::{Map, Value};

pub use caps::{EgressEnforcement, ImageKind, Isolation, SandboxCaps};
pub use check::{Check, CheckState};
pub use choice::{Candidate, InstallKind, Missing, Need, NoBackend, Policy, Rejected, choose};
pub use hosts::HostListProblem;
pub use krishiv_platform_compute_backend::InstallId;
pub use krishiv_sandbox_protocol::End;
pub use output::{
    KeptOutput, OUTPUT_LINE, OUTPUT_PIECES, Output, OutputLine, OutputPiece, OutputPlace,
    PIECE_BYTES, PIECE_LINES, Pieces,
};
pub use spec::{
    AllowedHost, BootstrapCredential, Egress, Image, InCellEndpoint, IngressRole, IpRange, Mount,
    MountSource, Profile, SandboxSize, SandboxSpec, SpecHash, SpecProblem,
};

/// The labels a backend puts on everything it creates, so the orphan sweep of one install finds its own objects
/// and no other's.
pub mod label {
    /// The install ([`crate::InstallId`]); [`crate::SandboxBackend::list`] selects on it.
    pub const INSTALL: &str = "krishiv.ai/install";
    /// The organization.
    pub const ORG: &str = "krishiv.ai/org";
    /// The workspace.
    pub const WORKSPACE: &str = "krishiv.ai/workspace";
    /// The sandbox.
    pub const SANDBOX: &str = "krishiv.ai/sandbox";
    /// The spec's hash ([`crate::SandboxSpec::hash`]).
    pub const SPEC_HASH: &str = "krishiv.ai/spec-hash";
}

/// Where a listener of a sandbox's agent is reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// A Unix socket on this machine (`local-process`).
    Unix(PathBuf),
    /// An address in the cell.
    Tcp(SocketAddr),
}

/// The backend's handle of a sandbox (`sandboxes.backend_ref` and `sandboxes.channel_endpoint`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxRef {
    /// The backend's own fields (a pid and its start time, a container id). Only the backend that made them reads
    /// them.
    pub fields: Map<String, Value>,
    /// Where the agent listens for both channels. The manager hands it to the role that uses the sandbox.
    pub channel: Endpoint,
}

/// What a backend sees of a sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObservedState {
    /// The backend holds no object for the reference.
    Absent,
    /// Created; the agent does not answer yet.
    Starting,
    /// The agent answers.
    Running,
    /// It has ended, and its object is still there.
    Ended,
}

/// What [`SandboxBackend::observe`] saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observed {
    /// The state.
    pub state: ObservedState,
    /// When it ended, by the backend's own record: the end of the metered interval.
    pub finished_at: Option<Timestamp>,
    /// How the user code ended. `None` on an ended sandbox means nothing recorded it: not that it succeeded.
    pub end: Option<End>,
}

/// One sandbox a backend holds, as [`SandboxBackend::list`] answers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// The sandbox, from its label.
    pub id: SandboxId,
    /// Its handle.
    pub sandbox: SandboxRef,
    /// When the object was made. The sweep leaves one younger than a lease period alone: its row may not be
    /// written yet.
    pub created_at: Timestamp,
}

/// A backend call that failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SandboxError {
    /// The spec cannot run here (the size is too large, the image is missing): retrying does not help.
    #[error("the sandbox cannot run on this backend: {reason}")]
    Invalid {
        /// Why.
        reason: String,
    },
    /// An object for this id exists and was made from another spec. Nothing was changed. The manager never reuses
    /// an id, so this is a bug, not a state to recover from.
    #[error("sandbox {0} exists with another spec")]
    SpecMismatch(SandboxId),
    /// A count limit of the backend (Docker's network pool, the range of local users). `setting` is what an admin
    /// raises.
    #[error("the backend holds no more sandboxes: {setting} is used up")]
    LimitReached {
        /// The setting.
        setting: String,
    },
    /// The backend holds no object for the reference.
    #[error("the backend holds no such sandbox")]
    NotFound,
    /// The backend does not do this.
    #[error("the {backend} backend does not support {operation}")]
    NotSupported {
        /// The backend's kind.
        backend: &'static str,
        /// The call.
        operation: &'static str,
    },
    /// The reference is not one this backend made, or names another process now.
    #[error("the reference is not this backend's object: {reason}")]
    ForeignRef {
        /// Why.
        reason: String,
    },
    /// The backend or its API is not available now.
    #[error("the backend is unavailable: {reason}")]
    Unavailable {
        /// Why.
        reason: String,
    },
    /// A sandbox would not reach the ports of this machine that it needs. Somebody has to change the machine (its
    /// firewall, most often) first.
    #[error("a sandbox does not reach this machine: {reason}")]
    HostUnreachable {
        /// What is closed and what opens it, for the owner of the machine to read.
        reason: String,
    },
}

impl SandboxError {
    /// Whether the manager's loop retries the call.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Unavailable { .. })
    }
}

/// A sandbox backend. Policy, quotas and access checks sit above it.
pub trait SandboxBackend: Send + Sync {
    /// The backend's kind (`sandboxes.backend`).
    fn kind(&self) -> &'static str;

    /// What it can enforce now. Measured where it can be, so the answer can change while `platformd` runs; what
    /// could not be measured is declared absent.
    fn capabilities(&self) -> impl Future<Output = SandboxCaps> + Send;

    /// Make and start the sandbox. A second call with the same id and an equal [`SandboxSpec::hash`] answers the
    /// object that is there; with another hash it is [`SandboxError::SpecMismatch`].
    ///
    /// The hash leaves the bootstrap credential out, so a retry must send the same one: the object that is there
    /// knows only the first. A caller that no longer has it calls [`destroy_id`](Self::destroy_id) instead.
    fn create(
        &self,
        spec: &SandboxSpec,
    ) -> impl Future<Output = Result<SandboxRef, SandboxError>> + Send;

    /// Where the agent's listener for the user code's `port` is reached.
    fn expose(
        &self,
        r: &SandboxRef,
        port: u16,
    ) -> impl Future<Output = Result<Endpoint, SandboxError>> + Send;

    /// End every process of the sandbox and keep what it printed, for [`output`](Self::output) until it is destroyed.
    /// For a sandbox whose agent cannot be asked to end it. `Ok` means its code runs no more, or nothing was there.
    fn halt(&self, r: &SandboxRef) -> impl Future<Output = Result<(), SandboxError>> + Send;

    /// End the sandbox and remove its object. `Ok` means **it has ended**, or nothing was there; a backend that
    /// only asks for the end waits for it here or answers [`SandboxError::Unavailable`].
    fn destroy(&self, r: &SandboxRef) -> impl Future<Output = Result<(), SandboxError>> + Send;

    /// [`destroy`](Self::destroy) for a sandbox whose reference was never stored: a create that failed part way,
    /// or whose answer was lost.
    fn destroy_id(&self, id: SandboxId) -> impl Future<Output = Result<(), SandboxError>> + Send;

    /// What the backend sees of the sandbox.
    fn observe(
        &self,
        r: &SandboxRef,
    ) -> impl Future<Output = Result<Observed, SandboxError>> + Send;

    /// Every sandbox this backend holds for the install, ended ones too, for the orphan sweep.
    fn list(
        &self,
        install: &InstallId,
    ) -> impl Future<Output = Result<Vec<Listed>, SandboxError>> + Send;

    /// What the sandbox's processes printed after `from`, standard output and standard error as one stream; from its
    /// first line without a place. It can be read until the sandbox is destroyed.
    ///
    /// A backend holds the newest part of the output only. What was dropped before it was read shows as
    /// [`OutputPiece::lost`].
    fn output(
        &self,
        r: &SandboxRef,
        from: Option<&OutputPlace>,
    ) -> impl Future<Output = Result<Output, SandboxError>> + Send;
}
