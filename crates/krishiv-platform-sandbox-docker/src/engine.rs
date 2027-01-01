// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the backend asks of a Docker Engine. [`crate::client::BollardEngine`] is the real one; the tests have one in
//! memory, so the backend's rules are checked on any machine.

use std::collections::BTreeMap;
use std::future::Future;
use std::net::IpAddr;
use std::ops::ControlFlow;
use std::path::PathBuf;

use jiff::Timestamp;
use krishiv_platform_types::log::Cause;

/// Why the engine did not do what was asked.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// The object does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// An object of this name exists already, or the object is in another state.
    #[error("conflict: {0}")]
    Conflict(String),
    /// The engine does not accept the request.
    #[error("refused: {0}")]
    Refused(String),
    /// A file is larger than the caller takes.
    #[error("larger than {0} bytes")]
    TooLarge(usize),
    /// Every address pool of the engine is in use, so it makes no more networks.
    #[error("no address pool is free: {0}")]
    PoolsUsedUp(String),
    /// The engine does not answer, or failed.
    #[error("the engine failed: {0}")]
    Unavailable(String),
}

impl EngineError {
    /// What the log says of it: the kind, and of the engine's own text only the length.
    pub(crate) fn cause(&self) -> Cause {
        match self {
            Self::NotFound(text) => Cause::new("not found: ").length_of(text),
            Self::Conflict(text) => Cause::new("conflict: ").length_of(text),
            Self::Refused(text) => Cause::new("refused: ").length_of(text),
            Self::TooLarge(bytes) => Cause::new("larger in bytes than ").number(*bytes),
            Self::PoolsUsedUp(text) => Cause::new("no address pool is free: ").length_of(text),
            Self::Unavailable(text) => Cause::new("the engine failed: ").length_of(text),
        }
    }
}

/// What an engine says about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineInfo {
    /// The names of its runtimes.
    pub runtimes: Vec<String>,
    /// The release of the kernel it runs on.
    pub kernel: String,
    /// Whether it runs without root: its container addresses are then not reachable from this machine.
    pub rootless: bool,
    /// The ranges (`address/prefix`) that it takes networks from, when they are configured.
    pub pools: Vec<String>,
}

/// The network of one sandbox, as it is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkSpec {
    /// Its name.
    pub name: String,
    /// No way out of it, and no way in but from the machine itself.
    pub internal: bool,
    /// A container can be given an address of its own choice in it.
    pub fixed_addresses: bool,
    /// Its labels.
    pub labels: BTreeMap<String, String>,
}

/// A network that exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInfo {
    /// Its name.
    pub name: String,
    /// The machine's own address in it.
    pub gateway: Option<IpAddr>,
    /// Its labels.
    pub labels: BTreeMap<String, String>,
    /// When it was made.
    pub created_at: Option<Timestamp>,
}

/// Something a container sees at a path of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountKind {
    /// A folder or file of the machine.
    Bind(PathBuf),
    /// A named Docker volume.
    Volume(String),
    /// A volume without a name, removed together with the container.
    Anonymous {
        /// The most bytes it may hold. An engine that cannot hold it to that refuses the container.
        size: Option<u64>,
    },
}

/// One mount of a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerMount {
    /// What is mounted.
    pub kind: MountKind,
    /// Where.
    pub target: PathBuf,
    /// Whether the container may only read it.
    pub read_only: bool,
}

/// A name in a container's hosts file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostName {
    /// The name.
    pub name: String,
    /// Where it leads; none means the machine the engine runs on.
    pub address: Option<IpAddr>,
}

/// What a container is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// A sandbox: its agent starts as root, with the few rights it needs to start programs as another user.
    Sandbox,
    /// The egress proxy: an ordinary user with no rights, which the engine starts again when it ends.
    Proxy,
}

/// A container, as it is asked for. What every container of this backend has in common (no capability but three, no
/// new privileges, a read-only root, no health check of the image) is the client's to add: [`crate::client`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerSpec {
    /// Its name.
    pub name: String,
    /// The image, as [`Engine::image`] returned it.
    pub image: String,
    /// The program and its arguments, in place of the image's own.
    pub argv: Vec<String>,
    /// Its labels.
    pub labels: BTreeMap<String, String>,
    /// The runtime, or the engine's default one.
    pub runtime: Option<String>,
    /// The network it joins; none means no network at all.
    pub network: Option<String>,
    /// The names in its hosts file.
    pub host_names: Vec<HostName>,
    /// What it is for, which decides its rights.
    pub purpose: Purpose,
    /// The memory it may use. There is no swap on top.
    pub memory_bytes: u64,
    /// The processor time it may use.
    pub cpu_millis: u32,
    /// The size limit of its `/tmp`, which lives in memory and counts as such.
    pub tmp_bytes: u64,
    /// Its mounts.
    pub mounts: Vec<ContainerMount>,
}

/// Where a container is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerStatus {
    /// Made and never started.
    Created,
    /// Started and not ended.
    Running,
    /// Ended.
    Exited,
}

/// A container that exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerInfo {
    /// Its name.
    pub name: String,
    /// Its labels.
    pub labels: BTreeMap<String, String>,
    /// When it was made.
    pub created_at: Option<Timestamp>,
    /// Where it is in its life.
    pub status: ContainerStatus,
    /// The exit code of its first process, once it ended.
    pub exit_code: Option<i64>,
    /// Whether the kernel ended it for its memory.
    pub oom_killed: bool,
    /// When it ended.
    pub finished_at: Option<Timestamp>,
    /// Its address in each of its networks, by the network's name, while it runs.
    pub addresses: BTreeMap<String, IpAddr>,
}

impl ContainerInfo {
    /// Its address in `network`, while it runs.
    #[must_use]
    pub fn address_in(&self, network: &str) -> Option<IpAddr> {
        self.addresses.get(network).copied()
    }
}

/// What lies at a path of a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    /// Nothing.
    Missing,
    /// A symbolic link.
    Link,
    /// Anything else.
    Other,
}

/// A Docker Engine.
pub trait Engine: Send + Sync + 'static {
    /// What it says about itself.
    fn info(&self) -> impl Future<Output = Result<EngineInfo, EngineError>> + Send;

    /// The name under which the engine holds exactly the image with `digest`, or `None`. It never pulls.
    fn image(
        &self,
        reference: &str,
        digest: &str,
    ) -> impl Future<Output = Result<Option<String>, EngineError>> + Send;

    /// Makes a network.
    fn create_network(
        &self,
        spec: &NetworkSpec,
    ) -> impl Future<Output = Result<(), EngineError>> + Send;

    /// The network of that name.
    fn network(
        &self,
        name: &str,
    ) -> impl Future<Output = Result<Option<NetworkInfo>, EngineError>> + Send;

    /// The networks that have the label `key=value`.
    fn networks(
        &self,
        key: &str,
        value: &str,
    ) -> impl Future<Output = Result<Vec<NetworkInfo>, EngineError>> + Send;

    /// Puts a container into one more network, at this address. The network was made with
    /// [`NetworkSpec::fixed_addresses`]; [`EngineError::NotFound`] if it does not exist, also for a container that does
    /// not run.
    fn connect(
        &self,
        network: &str,
        container: &str,
        address: IpAddr,
    ) -> impl Future<Output = Result<(), EngineError>> + Send;

    /// Takes a container out of a network; that either does not exist, or that it is not in it, is fine.
    fn disconnect(
        &self,
        network: &str,
        container: &str,
    ) -> impl Future<Output = Result<(), EngineError>> + Send;

    /// Removes a network; one that does not exist is fine.
    fn remove_network(&self, name: &str) -> impl Future<Output = Result<(), EngineError>> + Send;

    /// Makes a container and does not start it.
    fn create_container(
        &self,
        spec: &ContainerSpec,
    ) -> impl Future<Output = Result<(), EngineError>> + Send;

    /// Starts a container.
    fn start(&self, name: &str) -> impl Future<Output = Result<(), EngineError>> + Send;

    /// The container of that name.
    fn container(
        &self,
        name: &str,
    ) -> impl Future<Output = Result<Option<ContainerInfo>, EngineError>> + Send;

    /// The containers that have the label `key=value`, ended ones too. Exit code, end and address are left out.
    fn containers(
        &self,
        key: &str,
        value: &str,
    ) -> impl Future<Output = Result<Vec<ContainerInfo>, EngineError>> + Send;

    /// Ends a container at once and keeps it; one that does not run or exist is fine.
    fn kill_container(&self, name: &str) -> impl Future<Output = Result<(), EngineError>> + Send;

    /// Ends and removes a container with its volumes that have no name; one that does not exist is fine.
    fn remove_container(&self, name: &str) -> impl Future<Output = Result<(), EngineError>> + Send;

    /// What lies at `path` in a container. The last part of the path is not followed.
    fn path(
        &self,
        name: &str,
        path: &str,
    ) -> impl Future<Output = Result<PathKind, EngineError>> + Send;

    /// Unpacks a tar archive into the folder `path` of a container.
    fn upload(
        &self,
        name: &str,
        path: &str,
        archive: Vec<u8>,
    ) -> impl Future<Output = Result<(), EngineError>> + Send;

    /// The tar archive of `path` in a container, or `None` when nothing lies there. What a sandbox wrote is
    /// not trusted: after `limit` bytes the reading stops with [`EngineError::TooLarge`].
    fn download(
        &self,
        name: &str,
        path: &str,
        limit: usize,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, EngineError>> + Send;

    /// The last lines a container wrote, at most `limit` bytes.
    fn output(
        &self,
        name: &str,
        limit: usize,
    ) -> impl Future<Output = Result<String, EngineError>> + Send;

    /// Gives `take` what a container wrote since the second `since`, one entry at a time and in order, until it has
    /// had enough. An entry is a line, or a part of a long one, with its time in RFC 3339 and a space in front.
    fn log(
        &self,
        name: &str,
        since: i32,
        take: &mut (dyn FnMut(&[u8]) -> ControlFlow<()> + Send),
    ) -> impl Future<Output = Result<(), EngineError>> + Send;
}
