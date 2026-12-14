// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The Docker Engine API calls the backend makes, as a trait with the backend's own types, so the backend's
//! rules are tested against an in-memory engine and [`crate::client::BollardEngine`] is the only code that
//! speaks to a socket.

use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// What `list` gives: each container's id and labels.
pub type Listed = Vec<(String, BTreeMap<String, String>)>;

/// A bind mount of a host directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bind {
    /// The host path.
    pub source: String,
    /// The path in the container.
    pub target: String,
    /// Mounted read-only.
    pub read_only: bool,
}

/// A container port published on the host, at a port the engine picks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publish {
    /// The container's TCP port.
    pub port: u16,
    /// The host address it is published on.
    pub host_ip: String,
}

/// One container to create.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerSpec {
    /// Its name, unique on the engine: the backend's idempotency key.
    pub name: String,
    /// Its host name inside the container.
    pub hostname: String,
    /// The image reference.
    pub image: String,
    /// The command after the image's entry point.
    pub cmd: Vec<String>,
    /// Its labels.
    pub labels: BTreeMap<String, String>,
    /// The user it runs as (`uid:gid`), the image's own when `None`.
    pub user: Option<String>,
    /// Memory limit in bytes (swap is not allowed beyond it).
    pub memory_bytes: i64,
    /// CPU limit in billionths of a core.
    pub nano_cpus: i64,
    /// The most processes and threads the container may hold, when the engine can bound them.
    pub pids_limit: Option<i64>,
    /// The published ports.
    pub ports: Vec<Publish>,
    /// The bind mounts (a missing source fails the create, it is never made empty).
    pub binds: Vec<Bind>,
}

/// A container's state as the engine reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerStatus {
    /// Created, never started (also while it is removed before any start).
    Created,
    /// Its process runs (also paused, restarting or stopping: the process is not gone).
    Running,
    /// Its process ended (exited or stopped; dead or being removed after it ran).
    Exited,
}

/// What `inspect` reads of a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerInfo {
    /// The engine's id.
    pub id: String,
    /// Its labels.
    pub labels: BTreeMap<String, String>,
    /// Its state.
    pub status: ContainerStatus,
    /// Its main process on the host, while it runs.
    pub pid: Option<i64>,
    /// The exit code, once ended.
    pub exit_code: Option<i64>,
    /// When it ended, once ended.
    pub finished_at: Option<Timestamp>,
    /// The published address of each container port (`ContainerSpec::ports`), while it runs.
    pub ports: BTreeMap<u16, SocketAddr>,
}

/// What `create` answers: the new container's id and the engine's warnings (a limit it discarded, say).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    /// The engine's id.
    pub id: String,
    /// The engine's warnings, empty when it took the body as given.
    pub warnings: Vec<String>,
}

/// Which resource limits the engine can hold (its `/info`), read once when the backend is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per controller, as `/info` reports them"
)]
pub struct EngineSupport {
    /// The memory controller (`MemoryLimit`).
    pub memory: bool,
    /// The CPU quota (`CpuCfsQuota`, which `NanoCpus` needs).
    pub cpu: bool,
    /// The process limit (`PidsLimit`).
    pub pids: bool,
    /// The swap limit (`SwapLimit`), which `MemorySwap` equal to `Memory` needs: without it the engine discards
    /// the swap bound with a warning.
    pub swap: bool,
    /// A rootless engine (`name=rootless` in `SecurityOptions`).
    pub rootless: bool,
}

/// A failed engine call.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    /// No such container or image.
    #[error("not found: {0}")]
    NotFound(String),
    /// The name is taken, or the container is in a state the call does not accept (`409`).
    #[error("conflict: {0}")]
    Conflict(String),
    /// The engine refused the request itself (`400`, a bad image reference, a bad mount): retrying does not help.
    #[error("refused: {0}")]
    Refused(String),
    /// The socket, the engine or a transport failed: a retry may help.
    #[error("unavailable: {0}")]
    Unavailable(String),
}

/// The Docker Engine API, as far as the backend uses it.
pub trait Engine: Send + Sync {
    /// Which limits the engine can hold (`/info`).
    fn support(&self) -> impl Future<Output = Result<EngineSupport, EngineError>> + Send;

    /// Whether the image is present on the engine (the backend never pulls).
    fn image_present(&self, image: &str) -> impl Future<Output = Result<bool, EngineError>> + Send;

    /// Create a container; [`EngineError::Conflict`] when the name is taken.
    fn create(
        &self,
        spec: &ContainerSpec,
    ) -> impl Future<Output = Result<Created, EngineError>> + Send;

    /// Read a container by id or name; `None` when there is none, [`EngineError::Unavailable`] when the answer
    /// names no state the backend knows.
    fn inspect(
        &self,
        container: &str,
    ) -> impl Future<Output = Result<Option<ContainerInfo>, EngineError>> + Send;

    /// Start a created container; starting a running one succeeds.
    fn start(&self, container: &str) -> impl Future<Output = Result<(), EngineError>> + Send;

    /// Send a signal (`SIGTERM`, `SIGKILL`, `SIGHUP`) to the container's main process; [`EngineError::Conflict`]
    /// when it does not run.
    fn kill(
        &self,
        container: &str,
        signal: &str,
    ) -> impl Future<Output = Result<(), EngineError>> + Send;

    /// Remove a container, killing it if it runs, with its anonymous volumes; removing an absent one succeeds.
    fn remove(&self, container: &str) -> impl Future<Output = Result<(), EngineError>> + Send;

    /// The ids and labels of every container, running or not, that carries the label `key=value`.
    fn list(
        &self,
        key: &str,
        value: &str,
    ) -> impl Future<Output = Result<Listed, EngineError>> + Send;
}
