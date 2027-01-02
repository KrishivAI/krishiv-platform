// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `docker` sandbox backend.
//!
//! A sandbox is one container on a Docker network of its own, with `krishiv-sandboxd` as its first process. The agent
//! runs as root with three capabilities and starts everything of the customer's as another user; it answers on its
//! address in that network, over TLS with a certificate on both sides. The backend keeps no state: what it needs to
//! know is in the names and labels of the containers and networks, so a new `platformd` finds every sandbox again.
//!
//! Containers have no published port, so `platformd` has to run on the engine's own Linux machine: an engine without
//! root is refused, and the addresses inside Docker Desktop's virtual machine are not reachable. Images have to be
//! there already; the backend never pulls.
//!
//! A sandbox with a way out is on an internal network too, with one other member: the egress proxy, a container
//! that all sandboxes of the install share ([`EgressProxy`]). It lets through what the sandbox's rules allow and
//! forwards the ports of the endpoints inside the cell. What it has to do is kept in its own container.
//!
//! Docker leaves the ports of this machine open to every sandbox, whichever network it is on; only the machine's
//! firewall closes them. With [`DockerConfig::wall_ports`] the backend checks that from a container, when it opens,
//! every 15 minutes and before it makes a sandbox, and makes none while one of the ports can be reached. It never
//! changes the firewall.
//!
//! An install of one person without the proxy has the opposite need: its sandboxes come to this machine's listeners
//! directly. With [`DockerConfig::host_ports`] the backend dials them from a container, when it opens and every 15
//! minutes, and while they are not reached it makes no sandbox and says which firewall command opens them.
//!
//! Docker enforces the processor, memory and process limits everywhere. The only disk a sandbox can write to, besides
//! the mounts it is given, is its own folder, a volume. Docker holds that to the sandbox's disk size when its volumes
//! are on an XFS file system mounted with `pquota`; the backend checks this when it opens. On another file system a
//! sandbox has no disk limit, and under the engine's own runtime a program can take its files out of the limit, so
//! [`SandboxCaps::limits_enforced`] is true only with both the quota and gVisor. The limit is on bytes: nothing limits
//! how many empty files a sandbox makes, and a sandbox made before the quota was there stays without it.

#![forbid(unsafe_code)]

pub mod client;
mod disk;
pub mod doctor;
pub mod engine;
mod gvisor;
mod listeners;
mod mounts;
mod output;
mod ports;
mod proxy;
mod reach;
mod start;
mod wall;

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_backend_common::files;
use krishiv_platform_sandbox_backend::{
    EgressEnforcement, End, Endpoint, Image, ImageKind, InstallId, Listed, Observed, ObservedState,
    Output, OutputPlace, SandboxBackend, SandboxCaps, SandboxError, SandboxRef, SandboxSpec, label,
};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{PlatformId as _, SandboxId};
use krishiv_sandbox_protocol::Sensitive;
use serde_json::{Map, Value};
use tokio::net::TcpStream;
use uuid::Uuid;

pub use crate::reach::{HostPorts, OpenPorts};

use crate::client::BollardEngine;
use crate::disk::Disk;
use crate::engine::{ContainerInfo, ContainerStatus, Engine, EngineError};
use crate::gvisor::Runtime;

/// The name of this backend.
pub const KIND: &str = "docker";

/// Docker's setting for how many networks it can make. Each sandbox takes one.
const POOLS: &str = "default-address-pools";

/// What is half-made for longer than this was left by a create that was cut off.
const LEFT_AFTER: Duration = Duration::from_mins(10);

/// What the names of the containers and networks of the backend's own checks begin with.
const PROBE_PREFIX: &str = "krishiv-sbx-probe-";

/// How long the agent may take to accept a connection on this machine before it counts as not listening yet.
const ACCEPT_LIMIT: Duration = Duration::from_secs(1);

/// How much of the agent's output goes into the error of a sandbox that did not start.
const OUTPUT_LIMIT: usize = 1024;

/// The agent's exit code when the hard deadline ended the sandbox.
const DEADLINE_CODE: i64 = 124;

/// An image, pinned by the digest of its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedImage {
    /// The image's name.
    pub reference: String,
    /// `sha256:` and 64 hex digits.
    pub digest: String,
}

/// Who may call the agents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Callers {
    /// The certificate authority of the callers, as PEM.
    pub ca: String,
    /// The name in the certificate of the caller that controls sandboxes. It also opens the data channel of a task
    /// with [`SandboxSpec::manager_files`], and of no other sandbox.
    pub control: String,
    /// The name in the certificate of the caller that reaches the ports of a session, if there is one.
    pub data: Option<String>,
}

/// What an agent proves itself with.
#[derive(Debug, Clone)]
pub struct AgentIdentity {
    /// Its certificate, as PEM.
    pub certificate: String,
    /// The private key of it, as PEM.
    pub key: Sensitive,
}

/// Gives each sandbox's agent its identity: always the same one for the same sandbox.
pub type AgentKeys = Arc<dyn Fn(SandboxId) -> Result<AgentIdentity, String> + Send + Sync>;

/// How the backend is set up.
#[derive(Clone)]
pub struct DockerConfig {
    /// This install. Sandboxes of another one are left alone.
    pub install: InstallId,
    /// The path of `krishiv-sandboxd` in the images.
    pub agent: PathBuf,
    /// The path of `krishiv-sandbox-files` in the images.
    pub helper: PathBuf,
    /// Who may call the agents.
    pub callers: Callers,
    /// The agents' identities.
    pub keys: AgentKeys,
    /// An image with the agent in it, to check gVisor with. Without one, gVisor is not used.
    pub probe_image: Option<PinnedImage>,
    /// The socket of the Docker Engine.
    pub socket: PathBuf,
    /// The egress proxy. Without one a sandbox with a way out may reach every host, and no list of
    /// hosts is enforced. Destroy all sandboxes before taking it away again.
    pub proxy: Option<EgressProxy>,
    /// The TCP ports of this machine that no sandbox may reach, for an install with several people: those of
    /// `platformd` and its roles, and of a database on this machine. While one can be reached, or the check cannot
    /// be made, no sandbox is made. The check needs [`Self::probe_image`] and [`Self::proxy`]. Without ports there
    /// is no check, and [`SandboxCaps::separates_customer_code`] is false.
    pub wall_ports: Vec<u16>,
    /// The listeners of this machine that every sandbox has to reach, for an install of one person. While one is not
    /// reached, no sandbox is made. The check needs [`Self::probe_image`]. With [`Self::proxy`] there is none: the
    /// proxy is what sandboxes reach then.
    pub host_ports: Option<HostPorts>,
}

/// How to run the egress proxy, one container for all sandboxes of the install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressProxy {
    /// Its image, which is on this machine already.
    pub image: PinnedImage,
    /// The proxy's program in that image.
    pub program: PathBuf,
    /// Ranges (`address/prefix`) that are closed for every sandbox, such as this machine's own public
    /// addresses. Private and link-local ones are closed without being listed.
    pub closed: Vec<String>,
}

impl fmt::Debug for DockerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DockerConfig")
            .field("install", &self.install)
            .field("agent", &self.agent)
            .field("helper", &self.helper)
            .field("callers", &self.callers)
            .field("probe_image", &self.probe_image)
            .field("socket", &self.socket)
            .field("proxy", &self.proxy)
            .field("wall_ports", &self.wall_ports)
            .field("host_ports", &self.host_ports)
            .finish_non_exhaustive()
    }
}

/// The `docker` backend.
#[derive(Debug)]
pub struct DockerSandboxes<E: Engine = BollardEngine> {
    inner: Arc<Inner<E>>,
}

impl<E: Engine> Clone for DockerSandboxes<E> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

#[derive(Debug)]
struct Inner<E> {
    engine: E,
    config: DockerConfig,
    runtime: Runtime,
    disk: Disk,
    proxy: Option<proxy::Keeper>,
    /// `None` when no ports are set to check.
    wall: Option<wall::Keeper>,
    /// `None` when no listeners are set, or the proxy is there for them.
    reach: Option<reach::Keeper>,
    /// One lock for each sandbox that something is done to now.
    turns: Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>,
}

impl DockerSandboxes {
    /// Opens the backend on the engine behind the configured socket.
    ///
    /// # Errors
    /// [`SandboxError::Unavailable`] when no engine answers there, or one that cannot run sandboxes.
    pub async fn open(config: DockerConfig) -> Result<Self, SandboxError> {
        let engine = BollardEngine::open(&config.socket)
            .await
            .map_err(|e| engine_error(&e))?;
        Self::with_engine(engine, config).await
    }
}

impl<E: Engine> DockerSandboxes<E> {
    /// Opens the backend on an engine: chooses the runtime and removes what a cut-off create left.
    ///
    /// # Errors
    /// [`SandboxError::Unavailable`] when the engine does not answer, or runs without root.
    pub async fn with_engine(engine: E, config: DockerConfig) -> Result<Self, SandboxError> {
        let info = engine.info().await.map_err(|e| engine_error(&e))?;
        if info.rootless {
            return Err(unavailable(
                "the Docker Engine runs without root, so the addresses of its containers are not reachable",
            ));
        }
        let runtime = gvisor::choose(&engine, &config, &info).await;
        let disk = disk::check(&engine, &config, runtime.isolation).await;
        let proxy = config
            .proxy
            .clone()
            .map(|proxy| proxy::Keeper::new(proxy, config.install.0.to_string()));
        let wall = (!config.wall_ports.is_empty()).then(wall::Keeper::new);
        let reach = config
            .host_ports
            .clone()
            .filter(|_| config.proxy.is_none())
            .map(|host| reach::Keeper::new(host, info.pools));
        let inner = Arc::new(Inner {
            engine,
            config,
            runtime,
            disk,
            proxy,
            wall,
            reach,
            turns: Mutex::default(),
        });
        inner.sweep().await?;
        if inner.proxy.is_some() {
            tokio::spawn(renew(Arc::downgrade(&inner)));
        }
        if inner.wall.is_some() {
            // An open machine is no reason not to open: the sandboxes that run already are still looked after.
            let _ = inner.look_at_wall().await;
            tokio::spawn(watch_wall(Arc::downgrade(&inner)));
        }
        if inner.reach.is_some() {
            inner.look_at_reach().await;
            tokio::spawn(watch_reach(Arc::downgrade(&inner)));
        }
        Ok(Self { inner })
    }

    /// Why [`SandboxCaps::separates_customer_code`] is false, by the last check; `None` when it is true.
    #[must_use]
    pub fn separation_limit(&self) -> Option<String> {
        match &self.inner.wall {
            None => Some("no ports of this machine are set to check its firewall with".to_owned()),
            Some(wall) => wall.last().err().map(|open| open.reason),
        }
    }

    /// Why no sandbox is made for want of a way to this machine's listeners, by the last completed check; `None` when
    /// they are reached, or [`DockerConfig::host_ports`] asks for no check.
    #[must_use]
    pub fn host_limit(&self) -> Option<String> {
        self.inner.reach.as_ref().and_then(reach::Keeper::limit)
    }

    /// Why [`SandboxCaps::limits_enforced`] is false, by the check when the backend opened; `None` when it is true.
    #[must_use]
    pub fn disk_limit(&self) -> Option<String> {
        self.inner.disk.limit.clone()
    }

    /// Runs `work` to its end, also when the caller stops waiting: a half-done create or destroy is never left.
    async fn to_the_end<T, F, W>(&self, work: W) -> Result<T, SandboxError>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, SandboxError>> + Send + 'static,
        W: FnOnce(Arc<Inner<E>>) -> F,
    {
        tokio::spawn(work(Arc::clone(&self.inner)))
            .await
            .map_err(|e| unavailable(format!("the operation did not end: {e}")))?
    }
}

impl<E: Engine> SandboxBackend for DockerSandboxes<E> {
    fn kind(&self) -> &'static str {
        KIND
    }

    async fn capabilities(&self) -> SandboxCaps {
        let separation_limit = self.separation_limit();
        SandboxCaps {
            image: Some(ImageKind::Pinned),
            isolation: self.inner.runtime.isolation,
            isolation_limit: self.inner.runtime.limit.clone(),
            data_channel: true,
            port: true,
            egress: if self.inner.proxy.is_some() {
                EgressEnforcement::Allowlist
            } else {
                EgressEnforcement::None
            },
            ingress: false,
            separates_customer_code: separation_limit.is_none(),
            separation_limit,
            limits_enforced: self.disk_limit().is_none(),
            max_lifetime: None,
        }
    }

    async fn create(&self, spec: &SandboxSpec) -> Result<SandboxRef, SandboxError> {
        self.inner.accept(spec)?;
        let spec = spec.clone();
        self.to_the_end(|inner| async move { inner.create(&spec).await })
            .await
    }

    async fn expose(&self, r: &SandboxRef, port: u16) -> Result<Endpoint, SandboxError> {
        let id = self.inner.id_of(r)?;
        let found = self.inner.find(id).await?.ok_or(SandboxError::NotFound)?;
        if port == 0 {
            return Err(invalid("port 0 is no port"));
        }
        if port == start::AGENT_PORT {
            return Err(invalid(format!("port {port} is the sandbox's own")));
        }
        if found.labels.get(start::INET).is_none_or(|v| v != "true") {
            return Err(invalid(
                "the sandbox has no network, so nothing in it listens",
            ));
        }
        let address = found
            .address_in(&start::name(id))
            .ok_or_else(|| unavailable("the sandbox has no address: it does not run"))?;
        Ok(Endpoint::Tcp(SocketAddr::new(address, port)))
    }

    async fn halt(&self, r: &SandboxRef) -> Result<(), SandboxError> {
        let id = self.inner.id_of(r)?;
        self.to_the_end(move |inner| async move {
            let turn = inner.turn(id);
            let _turn = turn.lock().await;
            if inner.find(id).await?.is_none() {
                return Ok(());
            }
            let killed = inner.engine.kill_container(&start::name(id)).await;
            killed.map_err(|e| engine_error(&e))
        })
        .await
    }

    async fn destroy(&self, r: &SandboxRef) -> Result<(), SandboxError> {
        let id = self.inner.id_of(r)?;
        self.destroy_id(id).await
    }

    async fn destroy_id(&self, id: SandboxId) -> Result<(), SandboxError> {
        self.to_the_end(move |inner| async move {
            let turn = inner.turn(id);
            let _turn = turn.lock().await;
            inner.clear(id).await
        })
        .await
    }

    async fn observe(&self, r: &SandboxRef) -> Result<Observed, SandboxError> {
        let id = self.inner.id_of(r)?;
        self.inner.observe(id).await
    }

    async fn list(&self, install: &InstallId) -> Result<Vec<Listed>, SandboxError> {
        self.inner.list(*install).await
    }

    async fn output(
        &self,
        r: &SandboxRef,
        from: Option<&OutputPlace>,
    ) -> Result<Output, SandboxError> {
        let id = self.inner.id_of(r)?;
        // Looked at before the log is read: a sandbox that ends in between may still print.
        let found = self.inner.find(id).await?.ok_or(SandboxError::NotFound)?;
        if found.status == ContainerStatus::Created {
            return Ok(Output::default());
        }
        let mark = found.labels.get(start::START_MARK).map(String::as_str);
        let (pieces, all) = output::read(&self.inner.engine, &start::name(id), mark, from).await?;
        Ok(Output {
            pieces,
            complete: all && found.status == ContainerStatus::Exited,
        })
    }
}

impl<E: Engine> Inner<E> {
    fn accept(&self, spec: &SandboxSpec) -> Result<(), SandboxError> {
        spec.validate().map_err(|e| invalid(e.to_string()))?;
        if spec.install != self.config.install {
            return Err(invalid("the sandbox belongs to another install"));
        }
        if matches!(spec.image, Image::Host) {
            return Err(invalid("a sandbox in a container needs a pinned image"));
        }
        if spec.local_user.is_some() {
            return Err(invalid(
                "only local-process runs a sandbox as a user of this machine",
            ));
        }
        if self.proxy_of(spec).is_some() {
            proxy::check(spec)?;
        }
        mounts::check(spec, &self.config)
    }

    /// The proxy, for a sandbox with a way out.
    fn proxy_of(&self, spec: &SandboxSpec) -> Option<&proxy::Keeper> {
        self.proxy.as_ref().filter(|_| start::has_inet(spec))
    }

    /// Opens the sandbox's way out through the proxy.
    async fn open_egress(&self, spec: &SandboxSpec, address: IpAddr) -> Result<(), SandboxError> {
        let Some(proxy) = self.proxy_of(spec) else {
            return Ok(());
        };
        let listen = proxy.join(&self.engine, &start::name(spec.id)).await?;
        match proxy::attachment(spec, listen, address) {
            Some(attachment) => {
                proxy
                    .open(&self.engine, &start::key(spec.id), attachment)
                    .await
            }
            None => Ok(()),
        }
    }

    /// Removes the sandbox's network, after the proxy has left it.
    async fn remove_network(&self, id: SandboxId) -> Result<(), SandboxError> {
        if let Some(proxy) = &self.proxy {
            proxy.leave(&self.engine, &start::key(id)).await?;
        }
        self.engine
            .remove_network(&start::name(id))
            .await
            .map_err(|e| engine_error(&e))
    }

    async fn create(&self, spec: &SandboxSpec) -> Result<SandboxRef, SandboxError> {
        let turn = self.turn(spec.id);
        let _turn = turn.lock().await;
        if let Some(found) = self.find(spec.id).await? {
            if found.labels.get(label::SPEC_HASH).map(String::as_str) != Some(spec.hash().as_str())
            {
                return Err(SandboxError::SpecMismatch(spec.id));
            }
            match (found.status, found.address_in(&start::name(spec.id))) {
                // A create that was cut off. Its files may hold the first credential of an earlier try.
                (ContainerStatus::Created, _) => {}
                (ContainerStatus::Running, Some(address)) => {
                    self.open_egress(spec, address).await?;
                    return Ok(self.reference(spec.id, Some(address)));
                }
                (ContainerStatus::Running | ContainerStatus::Exited, _) => {
                    return Err(unavailable(
                        "the sandbox ended before its address was known",
                    ));
                }
            }
        }
        self.clear(spec.id).await?;
        self.look_at_wall().await.map_err(|open| {
            if open.pools_used_up {
                engine_error(&EngineError::PoolsUsedUp(open.reason))
            } else {
                unavailable(open.reason)
            }
        })?;
        let Some(reach) = &self.reach else {
            return self.make(spec).await;
        };
        reach
            .pass(&self.engine, &self.config, self.runtime.name.as_deref())
            .await?;
        let checks = reach.checks();
        match self.make(spec).await {
            // The last free network may have been a check's, which gives it back.
            Err(SandboxError::LimitReached { .. }) if reach.ended_since(checks).await => {
                reach
                    .pass(&self.engine, &self.config, self.runtime.name.as_deref())
                    .await?;
                self.make(spec).await
            }
            made => made,
        }
    }

    /// Checks that sandboxes reach this machine's listeners, if that is asked for.
    async fn look_at_reach(&self) {
        if let Some(reach) = &self.reach {
            let runtime = self.runtime.name.as_deref();
            reach.look(&self.engine, &self.config, runtime).await;
        }
    }

    /// Checks that sandboxes do not reach this machine, if that is asked for.
    async fn look_at_wall(&self) -> Result<(), wall::Open> {
        match &self.wall {
            None => Ok(()),
            Some(wall) => {
                let runtime = self.runtime.name.as_deref();
                wall.look(&self.engine, &self.config, runtime).await
            }
        }
    }

    async fn make(&self, spec: &SandboxSpec) -> Result<SandboxRef, SandboxError> {
        let Image::Pinned { reference, digest } = &spec.image else {
            return Err(invalid("a sandbox in a container needs a pinned image"));
        };
        let image = self
            .engine
            .image(reference, digest)
            .await
            .map_err(|e| engine_error(&e))?
            .ok_or_else(|| {
                unavailable(format!(
                    "the image {reference}@{digest} is not in the Docker Engine, which does not pull it by itself"
                ))
            })?;
        // The name is free now. If another program takes it first, the sandbox is that program's: nothing is cleared.
        self.engine
            .create_network(&start::network(spec, self.proxy_of(spec).is_some()))
            .await
            .map_err(|e| engine_error(&e))?;
        let made = self.start(spec, image).await;
        if made.is_err() {
            // The error that counts is the first one. The next create, destroy or start of platformd clears the rest.
            let _ = self.clear(spec.id).await;
        }
        made
    }

    async fn start(&self, spec: &SandboxSpec, image: String) -> Result<SandboxRef, SandboxError> {
        let name = start::name(spec.id);
        let gateway = self
            .engine
            .network(&name)
            .await
            .map_err(|e| engine_error(&e))?
            .and_then(|network| network.gateway)
            .ok_or_else(|| unavailable("the sandbox's network has no gateway"))?;
        // Before the sandbox is made: it knows the proxy by this address.
        let proxy = match self.proxy_of(spec) {
            Some(proxy) => Some(proxy.join(&self.engine, &name).await?),
            None => None,
        };
        let identity = (self.config.keys)(spec.id)
            .map_err(|e| unavailable(format!("the agent's key is not made: {e}")))?;
        let start_mark = Uuid::new_v4().simple().to_string();
        let agent = start::agent_config(
            spec,
            &self.config,
            identity,
            gateway,
            proxy.is_some(),
            &start_mark,
        )?;
        let own = start::own_folder(&agent)
            .map_err(|e| unavailable(format!("the sandbox's folder is not packed: {e}")))?;
        self.engine
            .create_container(&start::container(
                spec,
                &self.config,
                image,
                &self.runtime,
                self.disk.sized,
                proxy,
                &start_mark,
            ))
            .await
            .map_err(|e| engine_error(&e))?;
        mounts::check_links(&self.engine, &name, spec, &self.config).await?;
        self.engine
            .upload(&name, start::OWN_FOLDER, own)
            .await
            .map_err(|e| engine_error(&e))?;
        self.engine
            .start(&name)
            .await
            .map_err(|e| engine_error(&e))?;
        let found = self.find(spec.id).await?;
        if let Some(address) = found
            .filter(|found| found.status == ContainerStatus::Running)
            .and_then(|found| found.address_in(&name))
        {
            self.open_egress(spec, address).await?;
            return Ok(self.reference(spec.id, Some(address)));
        }
        let output = self
            .engine
            .output(&name, OUTPUT_LIMIT)
            .await
            .unwrap_or_default();
        Err(unavailable(format!(
            "the sandbox ended at its start: {output}"
        )))
    }

    async fn observe(&self, id: SandboxId) -> Result<Observed, SandboxError> {
        let Some(found) = self.find(id).await? else {
            return Ok(state(ObservedState::Absent));
        };
        match found.status {
            // Half-made: by a create that runs now, or by one that was cut off.
            ContainerStatus::Created if self.turn(id).try_lock().is_err() => {
                Ok(state(ObservedState::Starting))
            }
            ContainerStatus::Created => Ok(state(ObservedState::Ended)),
            ContainerStatus::Running => {
                let listens = match found.address_in(&start::name(id)) {
                    Some(address) => accepts(SocketAddr::new(address, start::AGENT_PORT)).await,
                    None => false,
                };
                Ok(state(if listens {
                    ObservedState::Running
                } else {
                    ObservedState::Starting
                }))
            }
            ContainerStatus::Exited => self.ended(id, &found).await,
        }
    }

    /// How a sandbox ended. The agent's record says it; without one, what the engine saw.
    async fn ended(&self, id: SandboxId, found: &ContainerInfo) -> Result<Observed, SandboxError> {
        let path = start::end_file().display().to_string();
        let archive = self
            .engine
            .download(&start::name(id), &path, start::END_ARCHIVE_LIMIT)
            .await;
        let record = match archive {
            Ok(archive) => archive.as_deref().and_then(start::end_record),
            // No record of the agent's is this large, and the sandbox has ended all the same.
            Err(EngineError::TooLarge(_)) => None,
            Err(e) => return Err(engine_error(&e)),
        };
        let (finished_at, end) = match record {
            Some(record) => (
                Timestamp::from_millisecond(record.at_ms)
                    .ok()
                    .or(found.finished_at),
                record.end,
            ),
            None if found.oom_killed => (found.finished_at, End::OutOfMemory),
            None if found.exit_code == Some(DEADLINE_CODE) => (found.finished_at, End::Deadline),
            None => (found.finished_at, End::Unknown),
        };
        Ok(Observed {
            state: ObservedState::Ended,
            finished_at,
            end: Some(end),
        })
    }

    async fn list(&self, install: InstallId) -> Result<Vec<Listed>, SandboxError> {
        let mut listed = Vec::new();
        for found in self
            .engine
            .containers(label::INSTALL, &install.0.to_string())
            .await
            .map_err(|e| engine_error(&e))?
        {
            let Some(id) = sandbox_of(&found.labels) else {
                continue;
            };
            if found.status == ContainerStatus::Created {
                continue;
            }
            // The list has no addresses. A container that is gone by now is no sandbox any more.
            let Some(found) = self
                .engine
                .container(&found.name)
                .await
                .map_err(|e| engine_error(&e))?
            else {
                continue;
            };
            listed.push(Listed {
                id,
                sandbox: reference(install, id, found.address_in(&start::name(id))),
                created_at: found.created_at.unwrap_or(Timestamp::UNIX_EPOCH),
            });
        }
        Ok(listed)
    }

    /// The sandbox's container.
    async fn find(&self, id: SandboxId) -> Result<Option<ContainerInfo>, SandboxError> {
        let found = self
            .engine
            .container(&start::name(id))
            .await
            .map_err(|e| engine_error(&e))?;
        if let Some(found) = &found {
            self.own(&found.labels)?;
        }
        Ok(found)
    }

    /// Removes the container with its files, and then the network.
    async fn clear(&self, id: SandboxId) -> Result<(), SandboxError> {
        let name = start::name(id);
        if self.find(id).await?.is_some() {
            self.engine
                .remove_container(&name)
                .await
                .map_err(|e| engine_error(&e))?;
        }
        let network = self
            .engine
            .network(&name)
            .await
            .map_err(|e| engine_error(&e))?;
        if let Some(network) = &network {
            self.own(&network.labels)?;
        }
        // Also without a network: the proxy may still have the sandbox on its list.
        if network.is_some() || self.proxy.is_some() {
            self.remove_network(id).await?;
        }
        Ok(())
    }

    /// Removes the containers and networks that checks which were cut off have left.
    async fn sweep_probes(&self) -> Result<(), EngineError> {
        let install = self.config.install.0.to_string();
        let now = Timestamp::now();
        for found in self.engine.containers(label::INSTALL, &install).await? {
            if found.name.starts_with(PROBE_PREFIX) && is_left(now, found.created_at) {
                self.engine.remove_container(&found.name).await?;
            }
        }
        for found in self.engine.networks(label::INSTALL, &install).await? {
            if found.name.starts_with(PROBE_PREFIX) && is_left(now, found.created_at) {
                self.engine.remove_network(&found.name).await?;
            }
        }
        Ok(())
    }

    /// Removes what creates and checks that were cut off have left.
    async fn sweep(&self) -> Result<(), SandboxError> {
        self.sweep_probes().await.map_err(|e| engine_error(&e))?;
        let install = self.config.install.0.to_string();
        let now = Timestamp::now();
        let containers = self
            .engine
            .containers(label::INSTALL, &install)
            .await
            .map_err(|e| engine_error(&e))?;
        for found in containers {
            let half_made =
                sandbox_of(&found.labels).is_some() && found.status == ContainerStatus::Created;
            if half_made && is_left(now, found.created_at) {
                self.engine
                    .remove_container(&found.name)
                    .await
                    .map_err(|e| engine_error(&e))?;
            }
        }
        let networks = self
            .engine
            .networks(label::INSTALL, &install)
            .await
            .map_err(|e| engine_error(&e))?;
        for network in networks {
            let Some(id) = sandbox_of(&network.labels) else {
                continue;
            };
            if is_left(now, network.created_at) && self.find(id).await?.is_none() {
                self.remove_network(id).await?;
            }
        }
        Ok(())
    }

    fn own(&self, labels: &BTreeMap<String, String>) -> Result<(), SandboxError> {
        if labels.get(label::INSTALL) == Some(&self.config.install.0.to_string()) {
            Ok(())
        } else {
            Err(foreign(
                "the container or network of this name belongs to another install",
            ))
        }
    }

    fn reference(&self, id: SandboxId, address: Option<IpAddr>) -> SandboxRef {
        reference(self.config.install, id, address)
    }

    fn id_of(&self, r: &SandboxRef) -> Result<SandboxId, SandboxError> {
        let install = files::uuid_field(&r.fields, "install").map_err(foreign)?;
        if install != self.config.install.0 {
            return Err(foreign("the sandbox belongs to another install"));
        }
        files::uuid_field(&r.fields, "sandbox")
            .map(SandboxId::from_uuid)
            .map_err(foreign)
    }

    fn turn(&self, id: SandboxId) -> Arc<tokio::sync::Mutex<()>> {
        let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
        turns.retain(|_, turn| Arc::strong_count(turn) > 1);
        Arc::clone(turns.entry(id.as_uuid()).or_default())
    }
}

/// What finds a sandbox again. One that has ended has no address: port 0 leads nowhere.
fn reference(install: InstallId, id: SandboxId, address: Option<IpAddr>) -> SandboxRef {
    let mut fields = Map::new();
    fields.insert("install".to_owned(), Value::String(install.0.to_string()));
    fields.insert(
        "sandbox".to_owned(),
        Value::String(id.as_uuid().to_string()),
    );
    SandboxRef {
        fields,
        channel: Endpoint::Tcp(address.map_or_else(
            || SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
            |address| SocketAddr::new(address, start::AGENT_PORT),
        )),
    }
}

fn sandbox_of(labels: &BTreeMap<String, String>) -> Option<SandboxId> {
    let id = Uuid::parse_str(labels.get(label::SANDBOX)?).ok()?;
    Some(SandboxId::from_uuid(id))
}

/// Confirms the proxy's rules for as long as the backend is there.
async fn renew<E: Engine>(inner: Weak<Inner<E>>) {
    loop {
        tokio::time::sleep(proxy::RENEW).await;
        let Some(inner) = inner.upgrade() else {
            return;
        };
        if let Some(proxy) = &inner.proxy
            && let Err(e) = proxy.renew(&inner.engine).await
        {
            tracing::warn!(cause = %log_cause(&e), "the egress proxy's rules were not confirmed");
        }
    }
}

/// Checks the machine's firewall for as long as the backend is there, also when no sandbox is made.
async fn watch_wall<E: Engine>(inner: Weak<Inner<E>>) {
    loop {
        tokio::time::sleep(wall::EVERY).await;
        let Some(inner) = inner.upgrade() else {
            return;
        };
        if let Err(e) = inner.sweep_probes().await {
            tracing::warn!(cause = %e.cause(), "what earlier checks left was not removed");
        }
        // The result is kept, and a change of it is logged.
        let _ = inner.look_at_wall().await;
    }
}

/// Dials this machine's listeners for as long as they are reached. After a failure each create checks again.
async fn watch_reach<E: Engine>(inner: Weak<Inner<E>>) {
    loop {
        tokio::time::sleep(reach::EVERY).await;
        let Some(inner) = inner.upgrade() else {
            return;
        };
        if let Err(e) = inner.sweep_probes().await {
            tracing::warn!(cause = %e.cause(), "what earlier checks left was not removed");
        }
        if inner.reach.as_ref().is_some_and(reach::Keeper::passes) {
            inner.look_at_reach().await;
        }
    }
}

/// What the log says of a failure: of a text that may hold the engine's own, only the length.
fn log_cause(error: &SandboxError) -> Cause {
    match error {
        SandboxError::Unavailable { reason } => Cause::new("unavailable: ").length_of(reason),
        other => Cause::new("unexpected: ").length_of(&other.to_string()),
    }
}

/// Another platformd may be at work on what is younger.
fn is_left(now: Timestamp, created_at: Option<Timestamp>) -> bool {
    created_at.is_some_and(|at| {
        Duration::try_from(now.duration_since(at)).is_ok_and(|age| age > LEFT_AFTER)
    })
}

async fn accepts(address: SocketAddr) -> bool {
    matches!(
        tokio::time::timeout(ACCEPT_LIMIT, TcpStream::connect(address)).await,
        Ok(Ok(_))
    )
}

fn state(state: ObservedState) -> Observed {
    Observed {
        state,
        finished_at: None,
        end: None,
    }
}

fn invalid(reason: impl Into<String>) -> SandboxError {
    SandboxError::Invalid {
        reason: reason.into(),
    }
}

fn foreign(reason: impl Into<String>) -> SandboxError {
    SandboxError::ForeignRef {
        reason: reason.into(),
    }
}

fn unavailable(reason: impl Into<String>) -> SandboxError {
    SandboxError::Unavailable {
        reason: reason.into(),
    }
}

fn engine_error(e: &EngineError) -> SandboxError {
    match e {
        EngineError::PoolsUsedUp(_) => SandboxError::LimitReached {
            setting: POOLS.to_owned(),
        },
        other => unavailable(format!("the Docker Engine: {other}")),
    }
}
