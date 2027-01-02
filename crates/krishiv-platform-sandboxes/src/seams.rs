// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the manager needs of other parts, as traits: the agent in a sandbox, the files of its identity, and the
//! settings of its workspace. The parts come with later changes, and the tests have their own.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::sandboxes::{HomePath, RequestedBy, SandboxKey};
use krishiv_platform_sandbox_backend::{
    AllowedHost, Endpoint, Image, Isolation, KeptOutput, OutputPiece,
};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{OrgId, SandboxId, WorkspaceId};
use krishiv_sandbox_protocol::{Credential, FileName, PutIdentity, Sensitive, Status};

use crate::network::WorkspaceNetwork;
use crate::row::Row;
use crate::store::SessionLimits;

/// The future of a call through a seam.
pub type SeamFuture<'a, T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;

/// Why an agent did not do what it was asked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentError {
    /// It does not take the credential.
    #[error("the agent does not take the credential")]
    NotAllowed,
    /// It is not reached, or it answers with something else than what was asked. The text has no secret.
    #[error("the agent does not answer: {0}")]
    Unavailable(String),
}

/// Opens control channels, and takes files in and out over the data channel.
pub trait Agents: Send + Sync + 'static {
    /// Connects to the agent of `sandbox` at `channel` and shows it `credential`. One try; the manager repeats it.
    fn connect<'a>(
        &'a self,
        channel: &'a Endpoint,
        sandbox: SandboxId,
        credential: Credential,
    ) -> SeamFuture<'a, Box<dyn Agent>, AgentError>;

    /// Writes one file into the home of `sandbox`, over the data channel at `channel`. A control connection was opened
    /// before: the agent wants the credential of that one. One try; the same file may be written again.
    fn put_file<'a>(
        &'a self,
        channel: &'a Endpoint,
        sandbox: SandboxId,
        path: &'a HomePath,
        content: &'a [u8],
    ) -> SeamFuture<'a, (), AgentError>;

    /// Reads one file out of the home of `sandbox`; nothing when it is not there. One larger than `max_size` is an
    /// error.
    fn get_file<'a>(
        &'a self,
        channel: &'a Endpoint,
        sandbox: SandboxId,
        path: &'a HomePath,
        max_size: u64,
    ) -> SeamFuture<'a, Option<Vec<u8>>, AgentError>;
}

/// An open control channel.
pub trait Agent: Send {
    /// Puts and removes files of the identity directory. The first one lets the sandbox's code start.
    fn put_identity(&mut self, files: PutIdentity) -> SeamFuture<'_, (), AgentError>;
    /// Sets the hard limit the agent itself enforces.
    fn set_deadline(&mut self, at: Timestamp) -> SeamFuture<'_, (), AgentError>;
    /// How the sandbox's code is.
    fn status(&mut self) -> SeamFuture<'_, Status, AgentError>;
    /// Ends the code, the hard way after `grace`, and answers how it ended.
    fn stop(&mut self, grace: Duration) -> SeamFuture<'_, Status, AgentError>;
}

/// Why there are no identity files.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdentityError {
    /// The owner has no right to this sandbox any more. The sandbox ends.
    #[error("the owner's access has ended")]
    Refused,
    /// Not decided; ask again. The files a sandbox has are good until they expire. The text has no secret.
    #[error("no identity files now: {0}")]
    Unavailable(String),
}

/// The files that say who a sandbox is. Debug shows their names only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityFiles {
    /// The files to write. Only names of [`FileName::PLATFORM`].
    pub files: BTreeMap<FileName, Sensitive>,
    /// The files to delete, because the sandbox has no right to them now.
    pub remove: Vec<FileName>,
    /// When to make new ones: well before these expire.
    pub renew_at: Timestamp,
}

/// Makes identity files.
pub trait Identities: Send + Sync + 'static {
    /// Whether the owner of `sandbox` may still run it. Asked before the owner's files go in.
    fn check<'a>(&'a self, sandbox: &'a Row) -> SeamFuture<'a, (), IdentityError>;

    /// The files of `sandbox` for now. The owner's access is checked here, every time.
    ///
    /// An ingest gets `trust.pem` and an `endpoints.json` with an empty list at most. The manager gives it no files at
    /// all when there is another one among them. It looks at the names only, not into the files: that the list is
    /// empty is for the maker to keep, and for its tests to cover.
    fn files<'a>(
        &'a self,
        sandbox: &'a Row,
        now: Timestamp,
    ) -> SeamFuture<'a, IdentityFiles, IdentityError>;
}

/// What a workspace has set for its sandboxes.
#[derive(Debug, Clone)]
pub struct WorkspaceSettings {
    /// Its network.
    pub network: WorkspaceNetwork,
    /// The package hosts an admin has listed for the tasks that install packages. Empty unless one has. What stores
    /// them checks each name: one that is no host name fails every task that installs packages.
    pub package_hosts: BTreeSet<AllowedHost>,
    /// Its image. The backend's own without one.
    pub image: Option<Image>,
    /// The least isolation class it accepts. It can raise the install's, never lower it.
    pub min_isolation: Option<Isolation>,
    /// How long a session may idle.
    pub idle_limit: Option<Duration>,
    /// How many sessions may live at once.
    pub limits: SessionLimits,
}

/// The settings are not to be had now.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the workspace's settings are not available: {0}")]
pub struct SettingsUnavailable(pub Cause);

/// Reads the settings of workspaces.
pub trait Settings: Send + Sync + 'static {
    /// The settings a sandbox for `requested_by` starts with.
    fn workspace<'a>(
        &'a self,
        org: OrgId,
        workspace: WorkspaceId,
        requested_by: &'a RequestedBy,
    ) -> SeamFuture<'a, WorkspaceSettings, SettingsUnavailable>;
}

/// A task's file could not be kept.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the file is not kept: {0}")]
pub struct ResultsUnavailable(pub Cause);

/// Keeps the files a task leaves.
pub trait Results: Send + Sync + 'static {
    /// Keeps `content` as `name` of the attempt that `requested_by` names. What is already kept under that name stays:
    /// the manager may ask twice. A write it gave up on may still end later; the name is then not in
    /// `SandboxView::results`, and only those are results.
    fn keep<'a>(
        &'a self,
        sandbox: SandboxKey,
        requested_by: &'a RequestedBy,
        name: &'a FileName,
        content: Vec<u8>,
    ) -> SeamFuture<'a, (), ResultsUnavailable>;

    /// How far the output of `sandbox` is kept in the log of the attempt that `requested_by` names.
    fn output_end<'a>(
        &'a self,
        sandbox: SandboxKey,
        requested_by: &'a RequestedBy,
    ) -> SeamFuture<'a, KeptOutput, ResultsUnavailable>;

    /// Keeps `piece`, the output after `from`, and says how far it is kept then. `None`, with nothing kept, when
    /// the log does not end at `from` any more: [`Self::output_end`] says where it does.
    /// A log that is deleted already takes nothing: it answers as a full one.
    fn append_output<'a>(
        &'a self,
        sandbox: SandboxKey,
        requested_by: &'a RequestedBy,
        from: &'a KeptOutput,
        piece: &'a OutputPiece,
    ) -> SeamFuture<'a, Option<KeptOutput>, ResultsUnavailable>;
}

impl fmt::Debug for dyn Results {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Results")
    }
}

impl fmt::Debug for dyn Agents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Agents")
    }
}

impl fmt::Debug for dyn Identities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Identities")
    }
}

impl fmt::Debug for dyn Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Settings")
    }
}
