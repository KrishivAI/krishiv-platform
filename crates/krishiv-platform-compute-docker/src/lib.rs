// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `docker` compute backend (CM-T13): a member is one container on a local Docker Engine.
//!
//! - **The object**: container `krishiv-<member>` (the name is the idempotency key of `create`), host name the
//!   member id, labels `krishiv.ai/install`, `/org`, `/workspace`, `/compute`, `/member` (`list` selects on the
//!   install label), restart policy `no` (the compute manager restarts), memory and CPU limits from the size
//!   (swap no larger than memory), an empty environment, `init`, every capability dropped and
//!   `no-new-privileges`. Ports [`CONNECT_PORT`] and [`ADMIN_PORT`] are published on the configured address at
//!   ports the engine picks; `observe` reads them back. The backend never pulls: an image that is not on the
//!   engine fails `validate`.
//! - **Trust material**: written by `platformd` to `<root>/<member>/identity/` (directory 0700, files 0600,
//!   each replaced by a rename) and bind-mounted read-only at [`IDENTITY_DIR`]; `update_trust` rewrites the files
//!   in place and sends `SIGHUP`, so the container and its process stay. [`DockerConfig::user`] must be able to
//!   read them.
//! - **Resource groups**: the member's first group document is written once to
//!   `<root>/<member>/groups/` (0700, the file 0600), bind-mounted **writable** at [`GROUPS_DIR`]: the engine
//!   replaces its group file by a new file beside it and a rename, and only a file its own user owns. So
//!   [`DockerConfig::user`] must be the owner of what `platformd` writes. It is the only host directory a member may
//!   write: after the create `platformd` opens nothing in it, and removes it as a tree customer code made.
//! - **Stop**: `SIGTERM` (the engine's drain), then `SIGKILL` once the grace ends, both by the Engine API's kill
//!   call, so no call waits on the engine longer than [`client::CALL_TIMEOUT_SECS`]. One member is one process
//!   lifetime: a container that ended is never started again.
//! - **Start**: a container is started at most once. When the host port the engine picked is taken, the start fails
//!   and the container stays `created`, but a rootless engine (29.1) then runs it on the next start **without any
//!   network**, with no error: its ports never answer. So the container is removed and made again from the spec
//!   `create` kept in `<root>/<member>/container.json` (which goes at the first call that sees the member ran), and
//!   `<root>/<member>/start_tried` names the container a start was tried on, for a `platformd` that takes over in
//!   between. A start the engine did not answer in time is also followed by a new container: the removal is forced,
//!   so a process that began meanwhile ends before it was ever ready. A reference whose container was made again
//!   names the member's container by its name.
//! - **Survival**: containers outlive `platformd` (`survives_platformd_restart`); `ready_at` is kept in
//!   `<root>/<member>/ready_at` (first writer wins) so a new `platformd`, or a second observer, reads the same time.
//! - **Limits**: [`DockerBackend::new`] reads the engine's `/info` once. Without the memory or CPU controller (a
//!   rootless engine whose cgroup controllers are not delegated, or rootless on cgroup v1) `validate` refuses with
//!   `engine_limits_unsupported` and the fix, and a create the engine answers with a warning (a limit it
//!   discarded) is removed and refused: a member never runs with a size the engine does not hold. Processes are
//!   bounded by [`PIDS_LIMIT`] where the engine has the pids controller.
//! - **Logs**: the engine's `local` driver, bounded ([`client::LOG_MAX_SIZE`] times [`client::LOG_MAX_FILES`]).
//!   Nothing reads them yet: the collector's `docker` half (a `platformd` task) is not built, so the capability
//!   `logs` is `false` until it is.
//! - **Half objects**: a create that fails for good removes the member's directory (its private key); the sweep at
//!   [`DockerBackend::new`] removes member directories older than [`HALF_OBJECT_GRACE`] whose container is gone
//!   (as `local`).
//! - **Not bounded here**: the root file system is writable and has no size limit (the engine spills there);
//!   members sit on the engine's default bridge, where (with `icc` on, the default) a member reaches the other
//!   members' published ports and whatever the host listens on at the bridge address. The admin port is published
//!   on loopback when [`DockerConfig::publish_ip`] is a wildcard.
//!
//! Opt-in: the Docker socket is root on the host, and a rootless engine is the recommended one.

pub mod client;
pub mod engine;

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::future::Future;
use std::hash::{BuildHasher as _, Hasher as _};
use std::io::{self, Write as _};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use krishiv_platform_backend_common::tree::remove_tree;
use krishiv_platform_compute_backend::{
    BackendCaps, BackendError, BackendRef, CLIENT_CA_PATH, COMPUTE_INTERNAL_URL, ClientEndpoints,
    ComputeBackend, DRAIN_KEY, EngineArtifact, InstallId, MEMBER_TOKEN_PATH, MemberId, MemberSpec,
    MemberToken, Observed, ObservedState, TrustMaterial, check_client_ca, check_compute_internal,
    drain_setting,
};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::engine::{
    Bind, ContainerInfo, ContainerSpec, ContainerStatus, Created, Engine, EngineError,
    EngineSupport, Publish,
};

/// The backend's kind (`computes.backend`).
pub const KIND: &str = "docker";
/// The member's Spark Connect port inside the container.
pub const CONNECT_PORT: u16 = 15002;
/// The member's admin port (`/readyz`, the identity report) inside the container.
pub const ADMIN_PORT: u16 = 4040;
/// Where the identity directory is mounted inside the container.
pub const IDENTITY_DIR: &str = "/var/run/krishiv/identity";
/// Where the directory of the member's resource-group file is mounted inside the container.
pub const GROUPS_DIR: &str = "/var/run/krishiv/groups";
/// The smallest memory limit the engine accepts.
pub const MIN_MEMORY_BYTES: u64 = 6 << 20;
/// The most processes and threads one member may hold (where the engine has the pids controller).
pub const PIDS_LIMIT: i64 = 4096;
/// How old a member directory with no container must be before the sweep at [`DockerBackend::new`] removes it
/// (as `local`'s half objects): a create in flight is never swept.
pub const HALF_OBJECT_GRACE: Duration = Duration::from_secs(600);

/// The label names.
pub mod labels {
    /// The install's id, on every container: the selector of `list`.
    pub const INSTALL: &str = "krishiv.ai/install";
    /// The organization's id.
    pub const ORG: &str = "krishiv.ai/org";
    /// The workspace's id.
    pub const WORKSPACE: &str = "krishiv.ai/workspace";
    /// The compute's id.
    pub const COMPUTE: &str = "krishiv.ai/compute";
    /// The member's id.
    pub const MEMBER: &str = "krishiv.ai/member";
}

/// How often a stop looks whether the container ended (each look is one inspect call).
const STOP_POLL: Duration = Duration::from_millis(250);
/// How long a stop waits after `SIGKILL`.
const KILL_WAIT: Duration = Duration::from_secs(10);
/// How many containers one `start` tries when the host port the engine picked was taken.
const PORT_TAKEN_TRIES: u32 = 3;
/// The engine settings the backend sets itself (as `local`).
const TLS_CERT_KEY: &str = "krishiv.server.tls.certFile";
/// See [`TLS_CERT_KEY`].
const TLS_KEY_KEY: &str = "krishiv.server.tls.keyFile";
/// See [`TLS_CERT_KEY`].
const GROUPS_FILE_KEY: &str = "krishiv.workload.resourceGroups.file";
/// The resource-group file, in the member's `groups/` (the name as `local`).
const GROUPS_FILE: &str = "resource-groups.json";
/// The trust files of the identity directory (as `local`).
const CERT_FILE: &str = "cert.pem";
/// See [`CERT_FILE`].
const KEY_FILE: &str = "key.pem";
/// See [`CERT_FILE`].
const KEYS_FILE: &str = "verification-keys.json";
/// The member's compute-internal token, in the identity directory; its path in the container replaces
/// [`MEMBER_TOKEN_PATH`] in engine settings.
const TOKEN_FILE: &str = "token";
/// [`TrustMaterial::client_ca_pem`], whose path in the container replaces [`CLIENT_CA_PATH`] in engine settings.
const CLIENT_CA_FILE: &str = "client-ca.pem";
/// The file that keeps when the member was first seen ready.
const READY_FILE: &str = "ready_at";
/// Written in the member directory before a container the engine took with warnings is removed: a retry that
/// finds the container (its removal failed) removes it again instead of adopting it.
const REFUSED_FILE: &str = "refused";
/// The container as `create` asked for it ([`ContainerSpec`]), kept until the member runs: what a start whose host
/// port was taken makes again.
const SPEC_FILE: &str = "container.json";
/// The id of the container a start was tried on, written before the engine's start.
const TRIED_FILE: &str = "start_tried";
/// The suffix of every temporary file name.
const TMP_SUFFIX: &str = ".tmp";
/// A temporary file this old is a crashed writer's.
const LEFTOVER_TMP_AGE: Duration = Duration::from_secs(60);

/// Where and how members run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockerConfig {
    /// The members' directories (`<data dir>/computes-docker`): an absolute path the engine can bind-mount.
    pub root: PathBuf,
    /// The host address the Spark Connect port is published on. The admin port is published on it too, except
    /// that a wildcard (`0.0.0.0`, `::`) publishes the admin port on loopback only: `platformd` probes it from
    /// this host, and nothing else needs it.
    pub publish_ip: IpAddr,
    /// The host name clients reach members at (`client_endpoints`); `None` when no host can be named, and then
    /// `spark_connect` is null. An empty name is refused.
    pub advertised_host: Option<String>,
    /// The user members run as (`uid:gid`): one that can read the identity files, so `platformd`'s own on a
    /// rootful engine and `0:0` (the engine's user) on a rootless one. `None` keeps the image's.
    pub user: Option<String>,
}

/// What the readiness probe read from a member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    /// The member id the identity report names (CM-E1), when it names one.
    pub member: Option<MemberId>,
}

/// The readiness probe: `Some` when the member whose admin port is published at `admin` is ready (`/readyz`), with
/// its identity report.
pub trait ReadyProbe: Send + Sync {
    /// Probe once.
    fn probe(&self, admin: SocketAddr) -> impl Future<Output = Option<Identity>> + Send;
}

/// A sweep's result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sweep {
    /// The member directories removed.
    pub removed: Vec<MemberId>,
    /// The ones that could not be removed, with why: the sweep went on without them.
    pub kept: Vec<(MemberId, BackendError)>,
}

/// The member locks: an entry lives while someone holds or waits for it.
type Locks = Mutex<HashMap<MemberId, Arc<tokio::sync::Mutex<()>>>>;

/// The `docker` backend (see the module doc).
#[derive(Debug)]
pub struct DockerBackend<E, P> {
    config: DockerConfig,
    install: InstallId,
    engine: E,
    probe: P,
    support: EngineSupport,
    start_sweep: Sweep,
    /// One lock per member, so `create`'s look-then-make is not raced by a second `create`.
    locks: Locks,
    /// The base URL a container reaches `platformd`'s compute-internal listener at ([`COMPUTE_INTERNAL_URL`];
    /// [`DockerBackend::with_compute_internal`]); `None` refuses a spec that names it.
    compute_internal: Option<String>,
}

/// A held member lock; dropping it releases the lock and removes the entry when nobody else holds or waits.
struct Held<'a> {
    locks: &'a Locks,
    m: MemberId,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        drop(self.guard.take());
        if let Ok(mut map) = self.locks.lock()
            && map.get(&self.m).is_some_and(|l| Arc::strong_count(l) == 1)
        {
            map.remove(&self.m);
        }
    }
}

fn unavailable(what: &str, e: &io::Error) -> BackendError {
    BackendError::Unavailable {
        reason: format!("{what}: {e}"),
    }
}

fn invalid(reason: impl Into<String>) -> BackendError {
    BackendError::Invalid {
        reason: reason.into(),
    }
}

fn foreign(reason: impl Into<String>) -> BackendError {
    BackendError::ForeignRef {
        reason: reason.into(),
    }
}

/// Whether the engine's start failed because the host port it picked for a published port was taken meanwhile by
/// another process (rootless `PortManager.AddPort`: `bind: address already in use`; docker-proxy: `port is already
/// allocated`). The container stays `created`, and is never started again (see the crate's "Start").
fn port_taken(e: &EngineError) -> bool {
    match e {
        EngineError::Unavailable(reason) | EngineError::Refused(reason) => {
            reason.contains("address already in use")
                || reason.contains("port is already allocated")
        }
        EngineError::NotFound(_) | EngineError::Conflict(_) => false,
    }
}

/// An engine error of a call for member `m`.
fn engine_error(m: MemberId, e: EngineError) -> BackendError {
    match e {
        EngineError::NotFound(_) => BackendError::NotFound(m),
        EngineError::Refused(reason) => BackendError::Invalid { reason },
        EngineError::Conflict(reason) | EngineError::Unavailable(reason) => {
            BackendError::Unavailable { reason }
        }
    }
}

fn make_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

/// A temporary name beside `path` that no other writer uses: a task of this process (the counter) or another
/// process, also one in another PID namespace where the PID repeats (the random part, from the standard
/// library's per-process hash keys).
fn temp_beside(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    static SALT: OnceLock<u64> = OnceLock::new();
    let salt = *SALT.get_or_init(|| RandomState::new().build_hasher().finish());
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(
        ".{}.{salt:016x}.{n}{TMP_SUFFIX}",
        std::process::id()
    ));
    path.with_file_name(name)
}

/// Removes the temporary files in `dir` older than [`LEFTOVER_TMP_AGE`]: a crashed writer's (best effort). A
/// writer holds its own temporary name for one write, far shorter than that.
fn remove_leftover_temps(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age >= LEFTOVER_TMP_AGE));
        if old
            && entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.ends_with(TMP_SUFFIX))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Write `bytes` to a new file `path` (0600) and sync it.
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// Sync the directory holding `path`, so a rename or link in it survives a crash.
fn sync_parent(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(dir) => fs::File::open(dir)?.sync_all(),
        None => Ok(()),
    }
}

/// Replace `path` by a rename, so a reader sees the old file or the new one.
fn write_replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = temp_beside(path);
    let written = write_new(&tmp, bytes).and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written?;
    sync_parent(path)
}

/// The member's trust files under `member/identity`, renewed in place; leftover temporaries go, and the member
/// directory's time is renewed.
fn write_trust_files(member: &Path, t: &TrustMaterial) -> Result<(), BackendError> {
    let dir = member.join("identity");
    make_dir(&dir).map_err(|e| unavailable("identity directory", &e))?;
    for (name, bytes) in [
        (CERT_FILE, t.certificate_pem.as_bytes()),
        (KEY_FILE, t.private_key_pem.as_bytes()),
        (KEYS_FILE, t.verification_keys.as_bytes()),
        (CLIENT_CA_FILE, t.client_ca_pem.as_bytes()),
        (TOKEN_FILE, t.member_token.expose().as_bytes()),
    ] {
        write_replace(&dir.join(name), bytes).map_err(|e| unavailable(name, &e))?;
    }
    remove_leftover_temps(&dir);
    remove_leftover_temps(member);
    // The sweep ages a member by its directory's time: a retried create renews it, so a second `platformd`'s
    // sweep (the member lock is this process's only) does not take the directory before the create.
    fs::File::open(member)
        .and_then(|d| d.set_modified(SystemTime::now()))
        .map_err(|e| unavailable("member directory", &e))
}

/// Make `path` hold `bytes` unless it exists: whole or not at all (a hard link of a written file), so a reader
/// never sees it half written. `Ok(false)` when it was there.
fn write_once(path: &Path, bytes: &[u8]) -> io::Result<bool> {
    let tmp = temp_beside(path);
    let linked = write_new(&tmp, bytes).and_then(|()| fs::hard_link(&tmp, path));
    let _ = fs::remove_file(&tmp);
    match linked {
        Ok(()) => sync_parent(path).map(|()| true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// The member and container a reference names.
fn ref_parts(r: &BackendRef) -> Result<(MemberId, String), BackendError> {
    if r.get("backend").and_then(Value::as_str) != Some(KIND) {
        return Err(foreign("not a docker reference"));
    }
    let member = r
        .get("member")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(|| foreign("the reference names no member"))?;
    let container = r
        .get("container")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
        .ok_or_else(|| foreign("the reference names no container"))?;
    Ok((MemberId(member), container.to_owned()))
}

fn reference(m: MemberId, container: &str) -> BackendRef {
    let mut o = Map::new();
    o.insert("backend".into(), Value::from(KIND));
    o.insert("member".into(), Value::from(m.0.to_string()));
    o.insert("container".into(), Value::from(container));
    BackendRef::from_object(o)
}

/// The container name of a member.
#[must_use]
pub fn container_name(m: MemberId) -> String {
    format!("krishiv-{m}")
}

impl<E: Engine, P: ReadyProbe> DockerBackend<E, P> {
    /// A backend over `engine` for the install's members: reads which limits the engine holds (`/info`), then
    /// sweeps half objects older than [`HALF_OBJECT_GRACE`] ([`DockerBackend::start_sweep`]).
    ///
    /// # Errors
    /// [`BackendError::Invalid`] when `config.root` is not absolute or the advertised host is empty;
    /// [`BackendError::Unavailable`] when the root cannot be made or read, or the engine does not answer.
    pub async fn new(
        config: DockerConfig,
        install: InstallId,
        engine: E,
        probe: P,
    ) -> Result<Self, BackendError> {
        if !config.root.is_absolute() {
            return Err(invalid(format!(
                "{}: the docker backend's root must be an absolute path",
                config.root.display()
            )));
        }
        if config.advertised_host.as_deref().is_some_and(str::is_empty) {
            return Err(invalid(
                "the docker backend's advertised host is empty: name one, or none",
            ));
        }
        make_dir(&config.root).map_err(|e| unavailable("members' root", &e))?;
        let support = engine.support().await.map_err(|e| match e {
            EngineError::Refused(reason) => BackendError::Invalid { reason },
            EngineError::NotFound(reason)
            | EngineError::Conflict(reason)
            | EngineError::Unavailable(reason) => BackendError::Unavailable { reason },
        })?;
        let mut backend = Self {
            config,
            install,
            engine,
            probe,
            support,
            start_sweep: Sweep::default(),
            locks: Mutex::new(HashMap::new()),
            compute_internal: None,
        };
        backend.start_sweep = backend.sweep_half_objects(HALF_OBJECT_GRACE).await?;
        Ok(backend)
    }

    /// The base URL a container reaches the compute-internal listener at (the host as the container network sees
    /// it, not loopback; while the listener serves plain HTTP on loopback only, a container cannot reach it until
    /// it serves TLS), put where an engine setting's value holds [`COMPUTE_INTERNAL_URL`]. It is written into
    /// the container's command at `create`: a member adopted after `platformd` restarts with another address keeps
    /// the old one until it is made again.
    #[must_use]
    pub fn with_compute_internal(mut self, url: impl Into<String>) -> Self {
        self.compute_internal = Some(url.into());
        self
    }

    /// Which limits the engine holds, as read at [`DockerBackend::new`].
    #[must_use]
    pub fn support(&self) -> EngineSupport {
        self.support
    }

    /// Start the member's `created` container `id` (`None` when a start that was cut short removed it). A container
    /// a start was tried on already is made again first, and so is one whose host port was taken, up to
    /// [`PORT_TAKEN_TRIES`] containers in all: the process never ran in any of them, so the member still has one
    /// lifetime. The tries run back to back: each picks a new ephemeral port, so waiting would not make a clash
    /// less likely. When they run out the error is [`BackendError::Unavailable`] (retryable) whatever the engine's
    /// status was, since a taken port is a passing clash, never a refusal of the member. The caller holds the
    /// member's lock.
    async fn start_created(&self, m: MemberId, id: Option<String>) -> Result<(), BackendError> {
        let mut id = match id {
            Some(id) if self.tried(m)?.as_deref() != Some(id.as_str()) => id,
            used => self.make_again(m, used.as_deref()).await?,
        };
        let mut tries = 1;
        loop {
            write_replace(&self.dir(m).join(TRIED_FILE), id.as_bytes())
                .map_err(|e| unavailable(TRIED_FILE, &e))?;
            match self.engine.start(&id).await {
                Ok(()) => return self.forget_spec(m),
                Err(e) if port_taken(&e) && tries < PORT_TAKEN_TRIES => {
                    tries += 1;
                    id = self.make_again(m, Some(&id)).await?;
                }
                Err(e) if port_taken(&e) => {
                    return Err(BackendError::Unavailable {
                        reason: e.to_string(),
                    });
                }
                Err(e) => return Err(engine_error(m, e)),
            }
        }
    }

    /// Remove the member's container `id` and make it again from the kept spec; the new container's id. A removal
    /// or a create that fails is retryable: [`TRIED_FILE`] still names the old container, so the next start
    /// comes back here.
    async fn make_again(&self, m: MemberId, id: Option<&str>) -> Result<String, BackendError> {
        let kept = self.kept(m, SPEC_FILE)?.ok_or_else(|| {
            invalid("start_failed: the container cannot be started again and its spec was not kept")
        })?;
        let spec: ContainerSpec = serde_json::from_str(&kept)
            .map_err(|e| invalid(format!("start_failed: {SPEC_FILE}: {e}")))?;
        if let Some(id) = id {
            match self.engine.remove(id).await {
                Ok(()) | Err(EngineError::NotFound(_)) => {}
                Err(e) => return Err(engine_error(m, e)),
            }
        }
        match self.engine.create(&spec).await {
            Ok(c) => self.unless_warned(m, c).await,
            Err(EngineError::NotFound(reason)) => Err(invalid(format!("image missing: {reason}"))),
            Err(e) => Err(engine_error(m, e)),
        }
    }

    /// The new container's id; one the engine took with warnings is removed and refused: a warning is a limit or
    /// setting it discarded, and the member never runs like that.
    async fn unless_warned(&self, m: MemberId, c: Created) -> Result<String, BackendError> {
        if c.warnings.is_empty() {
            return Ok(c.id);
        }
        let reason = format!(
            "engine_warning: the engine did not take the member as asked: {}",
            c.warnings.join("; ")
        );
        // Kept (with the container's id) until the container is gone, so a retry that finds it does not adopt it.
        // The removal is tried even when the file cannot be written: only both failing leaves a container a retry
        // would adopt.
        let marked = format!("{}\n{reason}", c.id);
        let _unmarked = write_replace(&self.dir(m).join(REFUSED_FILE), marked.as_bytes());
        Err(self.remove_refused(m, &c.id, reason).await)
    }

    /// A file of the member's directory, `None` when there is none.
    fn kept(&self, m: MemberId, file: &'static str) -> Result<Option<String>, BackendError> {
        match fs::read_to_string(self.dir(m).join(file)) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(unavailable(file, &e)),
        }
    }

    /// The container a start was tried on.
    fn tried(&self, m: MemberId) -> Result<Option<String>, BackendError> {
        self.kept(m, TRIED_FILE)
    }

    /// The member ran: its container is never made again, so a removal by hand ends it.
    fn forget_spec(&self, m: MemberId) -> Result<(), BackendError> {
        match fs::remove_file(self.dir(m).join(SPEC_FILE)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(unavailable(SPEC_FILE, &e)),
        }
    }

    /// What the sweep at [`DockerBackend::new`] removed and could not remove.
    #[must_use]
    pub fn start_sweep(&self) -> &Sweep {
        &self.start_sweep
    }

    /// How many member locks are held or waited for (an entry lives no longer than that).
    #[must_use]
    pub fn member_locks(&self) -> usize {
        self.locks.lock().map_or(0, |g| g.len())
    }

    /// Removes every half object: a member directory under the root, last changed more than `older_than` ago,
    /// whose container (`krishiv-<member>`) the engine does not hold. A directory it cannot remove, or whose
    /// container the engine does not answer for, is kept with the error and the sweep goes on.
    ///
    /// # Errors
    /// [`BackendError::Unavailable`] when the root cannot be read.
    pub async fn sweep_half_objects(&self, older_than: Duration) -> Result<Sweep, BackendError> {
        let entries = match fs::read_dir(&self.config.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Sweep::default()),
            Err(e) => return Err(unavailable("sweep", &e)),
        };
        let mut found = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| unavailable("sweep", &e))?;
            if let Some(m) = entry
                .file_name()
                .to_str()
                .and_then(|n| Uuid::parse_str(n).ok())
                .map(MemberId)
            {
                found.push((m, entry.metadata().and_then(|meta| meta.modified())));
            }
        }
        let mut sweep = Sweep::default();
        for (m, modified) in found {
            let age = match modified {
                Ok(t) => t.elapsed().unwrap_or(Duration::ZERO),
                Err(e) => {
                    sweep.kept.push((m, unavailable("sweep", &e)));
                    continue;
                }
            };
            if age < older_than {
                continue;
            }
            let _held = self.lock(m).await?;
            match self.engine.inspect(&container_name(m)).await {
                Ok(Some(_)) => continue,
                Ok(None) => {}
                // One container the backend cannot read (a state it does not know) is kept, not a failed sweep.
                Err(e) => {
                    sweep.kept.push((m, engine_error(m, e)));
                    continue;
                }
            }
            // Read the time again, as late as possible: another process's create may have renewed it meanwhile
            // (the lock is this process's only, so a write in the few syscalls before the removal stays unseen).
            let renewed = fs::metadata(self.dir(m))
                .and_then(|meta| meta.modified())
                .is_ok_and(|t| t.elapsed().unwrap_or(Duration::ZERO) < older_than);
            if renewed {
                continue;
            }
            match self.remove_member_dir(m).await {
                Ok(()) => sweep.removed.push(m),
                Err(e) => sweep.kept.push((m, e)),
            }
        }
        sweep.removed.sort();
        sweep.kept.sort_by_key(|(m, _)| *m);
        Ok(sweep)
    }

    /// The configuration.
    #[must_use]
    pub fn config(&self) -> &DockerConfig {
        &self.config
    }

    /// The engine.
    #[must_use]
    pub fn engine(&self) -> &E {
        &self.engine
    }

    /// A member's directory.
    #[must_use]
    pub fn dir(&self, m: MemberId) -> PathBuf {
        self.config.root.join(m.to_string())
    }

    /// Serialize this process's calls for member `m`. The lock does not cover a second `platformd` (a restart
    /// that overlaps, a replica): what two processes can race on is kept safe by the engine's unique container
    /// name, the first-writer-wins files and the sweep's age. One window stays: a second process's `create` can
    /// inspect a container between this process's engine create (answered with warnings) and its write of the
    /// refused file, adopt it, and then see it removed by this process; its start then finds no container.
    async fn lock(&self, m: MemberId) -> Result<Held<'_>, BackendError> {
        let lock = self
            .locks
            .lock()
            .map_err(|_| BackendError::Unavailable {
                reason: "the member locks are poisoned".into(),
            })?
            .entry(m)
            .or_default()
            .clone();
        // From here the entry is not removed: this clone keeps its count above one until `Held` drops.
        let mut held = Held {
            locks: &self.locks,
            m,
            guard: None,
        };
        held.guard = Some(lock.lock_owned().await);
        Ok(held)
    }

    /// Removes the member's directory on a blocking worker, also when the member left its `groups/` unreadable
    /// ([`remove_tree`]); one already gone is no error. The caller holds the
    /// member's lock.
    async fn remove_member_dir(&self, m: MemberId) -> Result<(), BackendError> {
        let dir = self.dir(m);
        tokio::task::spawn_blocking(move || remove_tree(&dir))
            .await
            .map_err(|e| unavailable("member directory", &io::Error::other(e)))?
            .map_err(|e| unavailable("member directory", &e))
    }

    /// The member directory of a create that failed for good: nothing names it any more, so its key goes now.
    async fn drop_half_object(&self, m: MemberId) {
        let _ = self.remove_member_dir(m).await;
    }

    /// Whether a container's labels say it is member `m` of this install.
    fn check_labels(
        &self,
        m: MemberId,
        labels: &BTreeMap<String, String>,
    ) -> Result<(), BackendError> {
        if labels.get(labels::INSTALL) != Some(&self.install.0.to_string()) {
            return Err(foreign("the container belongs to another install"));
        }
        if labels.get(labels::MEMBER) != Some(&m.0.to_string()) {
            return Err(foreign("the container is another member's"));
        }
        Ok(())
    }

    /// The container a reference names, `None` when the engine holds none. A reference whose container is gone names
    /// the member's container by its name: a start may have made it again (`start_created`). That costs one
    /// failed inspect by id a call from then on.
    ///
    /// Every call of the backend on a reference reads the container here, so this is also where the member's spec
    /// goes once its container ran, also when the `platformd` that started it ended before it could remove it.
    ///
    /// # Errors
    /// [`BackendError::ForeignRef`] for another backend's reference or another install's or member's container;
    /// the engine's error otherwise.
    pub async fn container(&self, r: &BackendRef) -> Result<Option<ContainerInfo>, BackendError> {
        let (m, id) = ref_parts(r)?;
        for key in [id, container_name(m)] {
            let found = self.engine.inspect(&key).await;
            if let Some(info) = found.map_err(|e| engine_error(m, e))? {
                self.check_labels(m, &info.labels)?;
                if info.status != ContainerStatus::Created {
                    // Best effort: a read answers what it saw, and the next call that sees the member tries again.
                    let _kept = self.forget_spec(m);
                }
                return Ok(Some(info));
            }
        }
        Ok(None)
    }

    fn check_spec(&self, spec: &MemberSpec) -> Result<String, BackendError> {
        let EngineArtifact::Image(image) = &spec.engine else {
            return Err(invalid("the docker backend runs an image, not a binary"));
        };
        if let Some(uid) = spec.run_as {
            return Err(invalid(format!(
                "run_as {uid}: compute.local_users is the local backend's (computes.md 6.8)"
            )));
        }
        if spec.size.memory_bytes < MIN_MEMORY_BYTES
            || i64::try_from(spec.size.memory_bytes).is_err()
        {
            return Err(invalid(format!(
                "size {}: memory {} bytes is outside what the engine accepts",
                spec.size.name, spec.size.memory_bytes
            )));
        }
        if spec.size.cpu_millis == 0 {
            return Err(invalid(format!("size {}: no CPU", spec.size.name)));
        }
        for (key, _) in &spec.engine_config {
            if key.is_empty() || key.contains('=') || key.chars().any(char::is_whitespace) {
                return Err(invalid(format!(
                    "engine setting key {key:?}: empty, or holds `=` or white space"
                )));
            }
        }
        check_client_ca(spec)?;
        check_compute_internal(spec, self.compute_internal.as_deref())?;
        Ok(image.clone())
    }

    fn cmd(&self, spec: &MemberSpec) -> Vec<String> {
        let mut cmd = vec![
            "server".to_owned(),
            "--host".to_owned(),
            "0.0.0.0".to_owned(),
            "--port".to_owned(),
            ADMIN_PORT.to_string(),
            "--connect-port".to_owned(),
            CONNECT_PORT.to_string(),
        ];
        for (key, file) in [(TLS_CERT_KEY, CERT_FILE), (TLS_KEY_KEY, KEY_FILE)] {
            cmd.push("--conf".to_owned());
            cmd.push(format!("{key}={IDENTITY_DIR}/{file}"));
        }
        cmd.push("--conf".to_owned());
        cmd.push(drain_setting());
        // The spec cannot name another file than the one the member was given.
        let own_groups = spec.resource_groups.is_some();
        if own_groups {
            cmd.push("--conf".to_owned());
            cmd.push(format!("{GROUPS_FILE_KEY}={GROUPS_DIR}/{GROUPS_FILE}"));
        }
        let client_ca = format!("{IDENTITY_DIR}/{CLIENT_CA_FILE}");
        let token = format!("{IDENTITY_DIR}/{TOKEN_FILE}");
        for (key, value) in &spec.engine_config {
            if [TLS_CERT_KEY, TLS_KEY_KEY, DRAIN_KEY].contains(&key.as_str())
                || (own_groups && key == GROUPS_FILE_KEY)
            {
                continue;
            }
            let mut value = value
                .replace(CLIENT_CA_PATH, &client_ca)
                .replace(MEMBER_TOKEN_PATH, &token);
            if let Some(url) = &self.compute_internal {
                value = value.replace(COMPUTE_INTERNAL_URL, url);
            }
            cmd.push("--conf".to_owned());
            cmd.push(format!("{key}={value}"));
        }
        cmd
    }

    /// Why a member cannot run on this engine, when it cannot.
    fn limits_refusal(&self) -> Option<String> {
        let missing: Vec<&str> = [
            ("memory", self.support.memory),
            ("cpu", self.support.cpu),
            ("swap", self.support.swap),
        ]
        .into_iter()
        .filter_map(|(name, held)| (!held).then_some(name))
        .collect();
        (!missing.is_empty()).then(|| {
            let fix = if missing == ["swap"] {
                "enable swap accounting (`swapaccount=1`)"
            } else {
                "delegate the cgroup controllers cpu, memory and pids to the engine's user (systemd \
                 `Delegate=`, Docker's rootless guide), or run the engine on cgroup v2 / rootful (cgroup v1 \
                 needs `swapaccount=1` for swap)"
            };
            format!(
                "engine_limits_unsupported: the Docker engine cannot hold a {} limit{}; {fix}; then restart \
                 platformd, which reads the engine's limits once at start",
                missing.join(" or "),
                if self.support.rootless {
                    " (rootless engine)"
                } else {
                    ""
                }
            )
        })
    }

    fn container_spec(&self, spec: &MemberSpec, image: String) -> ContainerSpec {
        let m = spec.member_id;
        let labels = BTreeMap::from([
            (labels::INSTALL.to_owned(), self.install.0.to_string()),
            (labels::ORG.to_owned(), spec.org_id.to_string()),
            (labels::WORKSPACE.to_owned(), spec.workspace_id.to_string()),
            (labels::COMPUTE.to_owned(), spec.compute_id.to_string()),
            (labels::MEMBER.to_owned(), m.0.to_string()),
        ]);
        let connect_ip = self.config.publish_ip;
        let admin_ip = match connect_ip {
            IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::from([127, 0, 0, 1]),
            IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::from([0, 0, 0, 0, 0, 0, 0, 1]),
            ip => ip,
        };
        let mut binds = vec![Bind {
            source: self.dir(m).join("identity").display().to_string(),
            target: IDENTITY_DIR.to_owned(),
            read_only: true,
        }];
        if spec.resource_groups.is_some() {
            binds.push(Bind {
                source: self.dir(m).join("groups").display().to_string(),
                target: GROUPS_DIR.to_owned(),
                read_only: false,
            });
        }
        ContainerSpec {
            name: container_name(m),
            hostname: m.0.to_string(),
            image,
            cmd: self.cmd(spec),
            labels,
            user: self.config.user.clone(),
            memory_bytes: i64::try_from(spec.size.memory_bytes).unwrap_or(i64::MAX),
            nano_cpus: i64::from(spec.size.cpu_millis) * 1_000_000,
            pids_limit: self.support.pids.then_some(PIDS_LIMIT),
            ports: vec![
                Publish {
                    port: CONNECT_PORT,
                    host_ip: connect_ip.to_string(),
                },
                Publish {
                    port: ADMIN_PORT,
                    host_ip: admin_ip.to_string(),
                },
            ],
            binds,
        }
    }

    /// Answer with a container that is there already: a reference, unless a create refused this very container
    /// (its removal failed then), which is removed now. The refused file names the container's id; a file for
    /// another id outlived its container (a removal whose answer was lost, an operator's removal) and is stale:
    /// it is deleted and the container answered, never removed.
    async fn existing(
        &self,
        m: MemberId,
        info: &ContainerInfo,
    ) -> Result<BackendRef, BackendError> {
        self.check_labels(m, &info.labels)?;
        let path = self.dir(m).join(REFUSED_FILE);
        match fs::read_to_string(&path) {
            Ok(kept) => match kept.split_once('\n') {
                Some((id, reason)) if id == info.id => {
                    Err(self.remove_refused(m, &info.id, reason.to_owned()).await)
                }
                _ => match fs::remove_file(&path) {
                    Ok(()) => Ok(reference(m, &info.id)),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(reference(m, &info.id)),
                    Err(e) => Err(unavailable(REFUSED_FILE, &e)),
                },
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(reference(m, &info.id)),
            Err(e) => Err(unavailable(REFUSED_FILE, &e)),
        }
    }

    /// Remove a container a create refused, then its directory, and answer the refusal.
    async fn remove_refused(&self, m: MemberId, id: &str, reason: String) -> BackendError {
        match self.engine.remove(id).await {
            Ok(()) | Err(EngineError::NotFound(_)) => {}
            Err(e) => return engine_error(m, e),
        }
        self.drop_half_object(m).await;
        invalid(reason)
    }

    /// The member's first group document, before its container exists. Never over a file that is there: a container
    /// another `platformd` made meanwhile may have replaced it, and the engine refuses a file edited under it.
    /// The directory, the write and its syncs run on a blocking worker.
    async fn write_groups(&self, m: MemberId, document: &str) -> Result<(), BackendError> {
        let dir = self.dir(m).join("groups");
        let bytes = document.as_bytes().to_vec();
        tokio::task::spawn_blocking(move || {
            make_dir(&dir).map_err(|e| unavailable("groups directory", &e))?;
            write_once(&dir.join(GROUPS_FILE), &bytes)
                .map(|_| ())
                .map_err(|e| unavailable(GROUPS_FILE, &e))
        })
        .await
        .map_err(|e| unavailable("groups directory", &io::Error::other(e)))?
    }

    /// The files, their syncs and the clean-up run on a blocking worker.
    async fn write_trust(&self, m: MemberId, t: &TrustMaterial) -> Result<(), BackendError> {
        let member = self.dir(m);
        let t = t.clone();
        tokio::task::spawn_blocking(move || write_trust_files(&member, &t))
            .await
            .map_err(|e| unavailable("identity directory", &io::Error::other(e)))?
    }

    fn read_ready(&self, m: MemberId) -> Option<Timestamp> {
        fs::read_to_string(self.dir(m).join(READY_FILE))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    /// Keep `now` as the member's ready time unless one is kept already (first writer wins), and answer the kept
    /// one. A time that cannot be written is still answered: the member is ready either way.
    fn keep_ready(&self, m: MemberId, now: Timestamp) -> Timestamp {
        match write_once(&self.dir(m).join(READY_FILE), now.to_string().as_bytes()) {
            Ok(true) | Err(_) => now,
            Ok(false) => self.read_ready(m).unwrap_or(now),
        }
    }

    /// Send `signal` to a running container; one that ended meanwhile is not an error.
    async fn signal(&self, m: MemberId, id: &str, signal: &str) -> Result<(), BackendError> {
        match self.engine.kill(id, signal).await {
            Ok(()) | Err(EngineError::Conflict(_) | EngineError::NotFound(_)) => Ok(()),
            Err(e) => Err(engine_error(m, e)),
        }
    }

    /// Wait up to `limit` for the container to end; `true` once it has (or is gone).
    async fn wait_ended(&self, r: &BackendRef, limit: Duration) -> Result<bool, BackendError> {
        let until = tokio::time::Instant::now() + limit;
        loop {
            match self.container(r).await? {
                Some(i) if i.status == ContainerStatus::Running => {}
                _ => return Ok(true),
            }
            let now = tokio::time::Instant::now();
            if now >= until {
                return Ok(false);
            }
            tokio::time::sleep(STOP_POLL.min(until - now)).await;
        }
    }
}

impl<E: Engine, P: ReadyProbe> ComputeBackend for DockerBackend<E, P> {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            start_stop: true,
            resize_in_place: false,
            queueing: false,
            // The logs are kept (bounded) but nothing reads them until the collector's docker half exists.
            logs: false,
            claim: false,
            survives_platformd_restart: true,
            limits_enforced: self.support.memory && self.support.cpu && self.support.swap,
            separates_customer_code: true,
        }
    }

    async fn validate(&self, spec: &MemberSpec) -> Result<(), BackendError> {
        let image = self.check_spec(spec)?;
        if let Some(reason) = self.limits_refusal() {
            return Err(invalid(reason));
        }
        match self.engine.image_present(&image).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(invalid(format!("image {image} is not on the engine"))),
            Err(e) => Err(engine_error(spec.member_id, e)),
        }
    }

    async fn create(&self, spec: &MemberSpec) -> Result<BackendRef, BackendError> {
        let m = spec.member_id;
        let _held = self.lock(m).await?;
        let name = container_name(m);
        if let Some(info) = self
            .engine
            .inspect(&name)
            .await
            .map_err(|e| engine_error(m, e))?
        {
            return self.existing(m, &info).await;
        }
        let image = self.check_spec(spec)?;
        if let Some(reason) = self.limits_refusal() {
            return Err(invalid(reason));
        }
        self.write_trust(m, &spec.trust).await?;
        if let Some(document) = &spec.resource_groups {
            self.write_groups(m, document).await?;
        }
        let container = self.container_spec(spec, image);
        let kept = serde_json::to_vec(&container)
            .map_err(|e| unavailable(SPEC_FILE, &io::Error::other(e)))?;
        let spec_path = self.dir(m).join(SPEC_FILE);
        tokio::task::spawn_blocking(move || write_replace(&spec_path, &kept))
            .await
            .map_err(|e| unavailable(SPEC_FILE, &io::Error::other(e)))?
            .map_err(|e| unavailable(SPEC_FILE, &e))?;
        let made = self.engine.create(&container).await;
        if let Err(e) = &made
            && !matches!(e, EngineError::Conflict(_) | EngineError::Unavailable(_))
        {
            self.drop_half_object(m).await;
        }
        match made {
            Ok(c) => Ok(reference(m, &self.unless_warned(m, c).await?)),
            // Made by a call this lock did not see (another `platformd`): answer with what is there.
            Err(EngineError::Conflict(_)) => match self
                .engine
                .inspect(&name)
                .await
                .map_err(|e| engine_error(m, e))?
            {
                Some(info) => self.existing(m, &info).await,
                None => Err(BackendError::Unavailable {
                    reason: format!("{name}: the name was taken and is free again"),
                }),
            },
            Err(EngineError::NotFound(reason)) => Err(invalid(format!("image missing: {reason}"))),
            Err(e) => Err(engine_error(m, e)),
        }
    }

    async fn start(&self, r: &BackendRef) -> Result<(), BackendError> {
        let (m, _) = ref_parts(r)?;
        let _held = self.lock(m).await?;
        let Some(info) = self.container(r).await? else {
            // Removed by a start that was cut short before it made the container again; the spec goes once the
            // member runs, so one that ran and lost its container is not found.
            if self.tried(m)?.is_some() && self.kept(m, SPEC_FILE)?.is_some() {
                return self.start_created(m, None).await;
            }
            return Err(BackendError::NotFound(m));
        };
        match info.status {
            // `container` tried this already; here a file that does not go is the start's error.
            ContainerStatus::Running => self.forget_spec(m),
            // One member is one process lifetime: a new start is a new member.
            ContainerStatus::Exited => {
                self.forget_spec(m)?;
                Err(invalid("member_ended"))
            }
            ContainerStatus::Created => self.start_created(m, Some(info.id)).await,
        }
    }

    async fn signal_stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        let (m, _) = ref_parts(r)?;
        match self.container(r).await? {
            None => Err(BackendError::NotFound(m)),
            Some(i) if i.status == ContainerStatus::Running => {
                self.signal(m, &i.id, "SIGTERM").await
            }
            Some(_) => Ok(()),
        }
    }

    async fn stop(&self, r: &BackendRef, grace: Duration) -> Result<(), BackendError> {
        let (m, _) = ref_parts(r)?;
        let id = match self.container(r).await? {
            None => return Err(BackendError::NotFound(m)),
            Some(i) if i.status != ContainerStatus::Running => return Ok(()),
            Some(i) => i.id,
        };
        if !grace.is_zero() {
            self.signal(m, &id, "SIGTERM").await?;
            if self.wait_ended(r, grace).await? {
                return Ok(());
            }
        }
        self.signal(m, &id, "SIGKILL").await?;
        if self.wait_ended(r, KILL_WAIT).await? {
            Ok(())
        } else {
            Err(BackendError::Unavailable {
                reason: format!("member {m}: the container still runs after SIGKILL"),
            })
        }
    }

    async fn delete(&self, r: &BackendRef) -> Result<(), BackendError> {
        let (m, _) = ref_parts(r)?;
        let _held = self.lock(m).await?;
        if let Some(info) = self.container(r).await? {
            self.engine
                .remove(&info.id)
                .await
                .map_err(|e| engine_error(m, e))?;
        }
        self.remove_member_dir(m).await
    }

    async fn delete_member(&self, m: &MemberId) -> Result<(), BackendError> {
        let m = *m;
        // The lock first, then every look: a `create` holds it across its engine call, so a container that call
        // made is seen here, never listed before it existed and then left. Removed under the same lock (not
        // through `delete`, which would take it again).
        let _held = self.lock(m).await?;
        // A container whose `create` answer was lost: by its name, which `create` gives it, and by its labels (a
        // container renamed by hand); a `create` that failed before its container leaves only the directory.
        let mut ids = BTreeSet::new();
        if let Some(info) = self
            .engine
            .inspect(&container_name(m))
            .await
            .map_err(|e| engine_error(m, e))?
            // Another install's container of that name is never ours to remove.
            && self.check_labels(m, &info.labels).is_ok()
        {
            ids.insert(info.id);
        }
        for (found, r) in self.list(&self.install).await? {
            if found == m {
                ids.insert(ref_parts(&r)?.1);
            }
        }
        for id in ids {
            self.engine
                .remove(&id)
                .await
                .map_err(|e| engine_error(m, e))?;
        }
        self.remove_member_dir(m).await
    }

    async fn observe(&self, r: &BackendRef) -> Result<Observed, BackendError> {
        let (m, _) = ref_parts(r)?;
        let mut seen = Observed {
            state: ObservedState::Absent,
            address: None,
            client_endpoints: ClientEndpoints::default(),
            ready_at: None,
            finished_at: None,
            reported_member: None,
            writer_lost: None,
            last_output: None,
        };
        let Some(info) = self.container(r).await? else {
            return Ok(seen);
        };
        seen.ready_at = self.read_ready(m);
        match info.status {
            ContainerStatus::Created => {
                seen.state = ObservedState::Created;
                return Ok(seen);
            }
            ContainerStatus::Exited => {
                seen.state = ObservedState::Exited {
                    code: info.exit_code.and_then(|c| i32::try_from(c).ok()),
                };
                seen.finished_at = info.finished_at;
                return Ok(seen);
            }
            ContainerStatus::Running => {}
        }
        let (Some(connect), Some(admin)) = (
            info.ports.get(&CONNECT_PORT).copied(),
            info.ports.get(&ADMIN_PORT).copied(),
        ) else {
            // Running, but its ports are not published yet.
            seen.state = ObservedState::Starting;
            return Ok(seen);
        };
        seen.address = Some(connect.to_string());
        seen.client_endpoints.spark_connect = self
            .config
            .advertised_host
            .as_ref()
            .map(|host| format!("{host}:{}", connect.port()));
        match self.probe.probe(admin).await {
            Some(id) => {
                if seen.ready_at.is_none() {
                    seen.ready_at = Some(self.keep_ready(m, Timestamp::now()));
                }
                seen.state = ObservedState::Running;
                seen.reported_member = id.member;
            }
            None => seen.state = ObservedState::Starting,
        }
        Ok(seen)
    }

    async fn list(&self, owner: &InstallId) -> Result<Vec<(MemberId, BackendRef)>, BackendError> {
        let found = self
            .engine
            .list(labels::INSTALL, &owner.0.to_string())
            .await
            .map_err(|e| match e {
                EngineError::Refused(reason) => BackendError::Invalid { reason },
                EngineError::NotFound(reason)
                | EngineError::Conflict(reason)
                | EngineError::Unavailable(reason) => BackendError::Unavailable { reason },
            })?;
        Ok(found
            .into_iter()
            .filter_map(|(id, labels)| {
                let m = MemberId(Uuid::parse_str(labels.get(labels::MEMBER)?).ok()?);
                Some((m, reference(m, &id)))
            })
            .collect())
    }

    async fn update_trust(&self, r: &BackendRef, t: &TrustMaterial) -> Result<(), BackendError> {
        let (m, _) = ref_parts(r)?;
        let _held = self.lock(m).await?;
        let Some(info) = self.container(r).await? else {
            return Err(BackendError::NotFound(m));
        };
        self.write_trust(m, t).await?;
        if info.status == ContainerStatus::Running {
            self.signal(m, &info.id, "SIGHUP").await?;
        }
        Ok(())
    }

    async fn renew_token(&self, r: &BackendRef, token: &MemberToken) -> Result<(), BackendError> {
        let (m, _) = ref_parts(r)?;
        let _held = self.lock(m).await?;
        if self.container(r).await?.is_none() {
            return Err(BackendError::NotFound(m));
        }
        let path = self.dir(m).join("identity").join(TOKEN_FILE);
        write_replace(&path, token.expose().as_bytes()).map_err(|e| unavailable(TOKEN_FILE, &e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_names_its_member_and_container() {
        let m = MemberId(Uuid::from_u128(7));
        let r = reference(m, "abc");
        assert_eq!(ref_parts(&r), Ok((m, "abc".to_owned())));
        let mut o = r.as_object().clone();
        o.insert("backend".into(), Value::from("local"));
        assert!(matches!(
            ref_parts(&BackendRef::from_object(o.clone())),
            Err(BackendError::ForeignRef { .. })
        ));
        o.insert("backend".into(), Value::from(KIND));
        o.insert("container".into(), Value::from(""));
        assert!(matches!(
            ref_parts(&BackendRef::from_object(o.clone())),
            Err(BackendError::ForeignRef { .. })
        ));
        o.insert("member".into(), Value::from("not a uuid"));
        assert!(matches!(
            ref_parts(&BackendRef::from_object(o)),
            Err(BackendError::ForeignRef { .. })
        ));
        assert_eq!(container_name(m), format!("krishiv-{m}"));
    }

    #[test]
    fn engine_errors_keep_retry_only_for_unavailable_and_conflict() {
        let m = MemberId(Uuid::from_u128(1));
        assert_eq!(
            engine_error(m, EngineError::NotFound("x".into())),
            BackendError::NotFound(m)
        );
        assert!(!engine_error(m, EngineError::Refused("x".into())).is_retryable());
        assert!(engine_error(m, EngineError::Conflict("x".into())).is_retryable());
        assert!(engine_error(m, EngineError::Unavailable("x".into())).is_retryable());
    }

    #[test]
    fn a_taken_host_port_is_told_from_other_failures() {
        let rootless = "500: driver failed programming external connectivity on endpoint m: \
            (RootlessKit PortManager.AddPort(): listen tcp4 127.0.0.1:32872: bind: address already in use)";
        assert!(port_taken(&EngineError::Unavailable(rootless.into())));
        assert!(port_taken(&EngineError::Unavailable(
            "500: Bind for 127.0.0.1:32872 failed: port is already allocated".into()
        )));
        assert!(port_taken(&EngineError::Refused(
            "400: bind: address already in use".into()
        )));
        assert!(!port_taken(&EngineError::Unavailable("socket gone".into())));
        assert!(!port_taken(&EngineError::Conflict(
            "address already in use".into()
        )));
        assert!(!port_taken(&EngineError::NotFound(
            "address already in use".into()
        )));
    }
}
