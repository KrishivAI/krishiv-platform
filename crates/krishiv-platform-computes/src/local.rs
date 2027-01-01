// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `local` backend: a member is a `krishiv server` child process of `platformd`.
//!
//! Two forms, by [`LocalConfig::cgroup`]. **Without a delegated cgroup** (`None`: the compose form, `platformd`
//! inside its container, and a run by hand) it declares `limits_enforced = false` and `survives_platformd_restart =
//! false`; `platformd doctor` warns that the limits are not enforced. **With one** (`Some`: `platformd` under
//! systemd with `Delegate=yes` and `KillMode=process`) each member runs in a cgroup of its own with the size's
//! limits, is ended by `cgroup.kill`, outlives a `platformd` restart and is adopted after it (`local/cgroup.rs`):
//! `limits_enforced = true`, `survives_platformd_restart = true`. Neither form separates customer code yet. **With
//! `compute.local_users`** (`local/users.rs`) a member whose spec has a [`run_as`](MemberSpec::run_as) user is
//! spawned through the `krishiv-launch` helper ([`LocalConfig::local_users`], `local/launch.rs`), which changes to
//! that user and empties the capability sets before the exec (in the cgroup form it also moves itself in, in place
//! of the trampoline); it works in its own directory outside the data directory, reads its trust files from an
//! identity directory beside it, and is signalled and cleaned up through the helper as its user
//! (`local/as_user.rs`); it writes its event file in its own directory, which the collector reads through the
//! helper's `read` as its user (`local/events.rs`). With [`LocalConfig::log_writer`] the member's stdout and stderr
//! are one pipe to its log writer (`local/writer.rs`); without it the member holds descriptors of its two log files.
//! The backend declares `separates_customer_code = true` only with both `compute.local_users` and the log writer.
//!
//! **The object.** A member's object is its directory `<root>/<member>/` (`root` is `<data dir>/computes`): `member.json` (written last
//! by `create`, by `rename`: a directory without it is not an object yet), `identity/` (the trust material, mode `0600` in a `0700`
//! directory, each file replaced by `rename`), `logs/` (the log writer's ring, or the member's two log files), `work/` (its working
//! directory) and `state.json` (pid, process start time, ready and end times). [`list`](ComputeBackend::list) reads the directories, so
//! it answers after a `platformd` restart and for objects created but never started (the orphan sweep). A directory with no readable
//! `member.json` (a `create` or `delete` cut short, a file that no longer parses) is a half object: [`delete`](ComputeBackend::delete)
//! removes it all the same, and [`LocalBackend::new`] removes the ones older than [`HALF_OBJECT_GRACE`].
//!
//! **The reference** (`backend_ref`) holds the member id and its two ports; the pid and its start time are in
//! `state.json`, because [`start`](ComputeBackend::start) cannot change a reference it is handed *(the pid one
//! step away)*. A pid whose start time (`/proc/<pid>/stat` field 22) differs from the recorded one is not ours
//! and is never signalled.
//!
//! **The process.** `<binary> server --host <host> --port <admin> --connect-port <connect> --conf ...`, in a
//! process group of its own, with an empty environment but `PATH` and `HOME`, stdin closed, stdout and stderr one
//! pipe to its log writer (or appended to `logs/`). Stop is `SIGTERM` to the group, then `SIGKILL` after the grace; a trust renewal is
//! `SIGHUP` to the engine alone (its children, Python workers, have no handler and would end). Linux only: the
//! liveness check reads `/proc`.
//!
//! **What the group reaches.** For a member this `platformd` started, the leader's end is seen before it is
//! reaped (`waitid` with `WNOWAIT`), and the group is sent `SIGKILL` then, while the zombie leader still holds
//! the group id: so a child that ignores `SIGTERM`, or outlives a crash of the engine, ends with it. For a member
//! adopted after a `platformd` restart (not our child), the group id cannot be proven ours once its leader is
//! gone, so its leftover children are not signalled: that needs the cgroup form. A process that leaves the group
//! (`setsid`, `setpgid`) escapes both, as it escapes any group. **In the cgroup form** the leader's end, seen for a
//! child or an adopted member, is followed by `cgroup.kill`, and the hard stop and `delete` are `cgroup.kill`
//! too, so every process of the member ends, group or not; an adopted member is ours only while its pid (with its
//! start time) is in its cgroup.
//!
//! **No wall to customer code without `compute.local_users`.** The cleared environment is hygiene (the database
//! URL is not handed down), not a boundary: a member that runs as `platformd`'s user can read
//! `/proc/<platformd>/environ`, `platformd`'s key files and every other member's `identity/`, so its code (Python
//! UDFs) is not separated from them. The backend says so with `separates_customer_code = false`; separating them
//! is `compute.local_users` with the log writer.
//!
//! **One call at a time per member.** Every call is idempotent on the member id and the loop retries, so calls of
//! one member overlap (a router wake, a retry after a timeout, an `observe` during a `stop`): each holds the
//! member's lock across its read, act and write; `stop` and `observe` release it while they wait (between polls,
//! during the probe) and read the state again when they take it back.
//!
//! Readiness and the identity report (engine need CM-E1) come from a [`ReadyProbe`] on the admin port; the
//! production one is [`AdminProbe`] (`local/admin_probe.rs`: admin.v1 `GetReadiness` and `GetVersion` over TLS,
//! the server checked under the member's own name [`server_name`]).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::ops::RangeInclusive;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::Timestamp;
use rustix::io::Errno;
use rustix::process::{
    Pid, Signal, WaitId, WaitIdOptions, kill_process, kill_process_group, waitid,
};
use serde_json::Value;
use tokio::sync::OwnedMutexGuard;
use uuid::Uuid;

use crate::backend::{
    BackendCaps, BackendError, BackendRef, CLIENT_CA_PATH, COMPUTE_INTERNAL_URL, ClientEndpoints,
    ComputeBackend, DRAIN_KEY, EngineArtifact, InstallId, MEMBER_TOKEN_PATH, MemberId, MemberSpec,
    MemberToken, Observed, ObservedState, TrustMaterial, WriterLost, check_client_ca,
    check_compute_internal, drain_setting,
};
use krishiv_platform_backend_common::tree::remove_tree;

mod acl;
pub mod admin_probe;
mod as_user;
mod cgroup;

pub use krishiv_platform_backend_common::cgroup::{SubtreeFault, inspect_subtree};
mod errors;
pub mod events;
mod files;
mod last_output;
pub mod launch;
pub mod own_file;
mod procfs;
mod records;
pub mod users;
mod writer;

pub use admin_probe::{AdminProbe, ProbeTls, server_name};

use errors::{also, foreign, invalid, spawn_error, still_populated, unavailable};

use files::{make_dir, read_object, uuid_field, write_replace};
use own_file::OwnFile;
use procfs::{alive, boot_id, proc_stat, same_boot, still_running};

/// The backend's kind (`computes.backend`).
pub const KIND: &str = "local";

/// How often `stop` looks whether the process has ended.
const STOP_POLL: Duration = Duration::from_millis(50);

/// How often `start` looks whether the member is in its cgroup.
const MOVE_POLL: Duration = Duration::from_millis(5);

/// How long `stop` and `delete` wait for the process to end after `SIGKILL` before they answer
/// [`BackendError::Unavailable`] (a process in uninterruptible sleep).
const KILL_WAIT: Duration = Duration::from_secs(5);
/// How long after a never-ready member's end its output is waited for in its log ring (the writer drains the pipe and
/// writes the end mark), and how often the mark is looked for meanwhile.
const DRAIN_WAIT: Duration = Duration::from_secs(1);
const DRAIN_POLL: Duration = Duration::from_millis(20);

/// How old a half object (a member directory with no readable `member.json`) must be before
/// [`LocalBackend::new`] removes it.
pub const HALF_OBJECT_GRACE: Duration = Duration::from_secs(600);

/// The `PATH` a member starts with.
const MEMBER_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// The engine settings that point the member at its identity directory (engine need CM-E2: TLS reload on SIGHUP).
const TLS_CERT_KEY: &str = "krishiv.server.tls.certFile";
/// See [`TLS_CERT_KEY`].
const TLS_KEY_KEY: &str = "krishiv.server.tls.keyFile";
/// The engine setting that names the member's resource-group file.
const GROUPS_FILE_KEY: &str = "krishiv.workload.resourceGroups.file";

/// The trust files of the identity directory.
const CERT_FILE: &str = "cert.pem";
/// See [`CERT_FILE`].
const KEY_FILE: &str = "key.pem";
/// See [`CERT_FILE`].
const KEYS_FILE: &str = "verification-keys.json";
/// See [`CERT_FILE`]: [`TrustMaterial::client_ca_pem`], whose path replaces [`CLIENT_CA_PATH`] in engine settings.
const CLIENT_CA_FILE: &str = "client-ca.pem";
/// The member's compute-internal token, in the identity directory.
const TOKEN_FILE: &str = "token";

/// The engine's memory pool setting, in bytes. A value above the memory the process can have is ignored by the engine,
/// with a warning, and its default (80% of that memory) is used.
const MEMORY_LIMIT_KEY: &str = "krishiv.memory.limit";

/// The pool of a member of `size` bytes: 80%, the engine's own default share, so a size gives the same pool here as in
/// a cgroup of that size. The rest is for what the process uses outside the pool.
const fn memory_pool(size: u64) -> u64 {
    size / 5 * 4
}

/// Where and how members run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalConfig {
    /// The members' directories: `<data dir>/computes`.
    pub root: PathBuf,
    /// The ports members take, two each (Spark Connect, admin).
    pub ports: RangeInclusive<u16>,
    /// The address members bind.
    pub host: IpAddr,
    /// The host name clients reach members at (`client_endpoints`); `None` when they cannot reach them (the compose
    /// form: members listen on the container's loopback), and then no address is given.
    pub advertised_host: Option<String>,
    /// The cgroup v2 directory delegated to `platformd` that members' cgroups are made in (not the one
    /// `platformd` runs in: a cgroup with processes cannot have children with controllers), or `None` for the
    /// form without one (see the module doc).
    pub cgroup: Option<PathBuf>,
    /// `compute.local_users`: where the helper is and where members' own directories go. `None` refuses a
    /// member whose spec has a [`run_as`](MemberSpec::run_as) user.
    pub local_users: Option<LocalUsers>,
    /// The `krishiv-logwriter` binary (`sandboxes.md` "The log writer"; `local/writer.rs`): when set, a
    /// member's stdout and stderr are one pipe to a writer started just before it, whose ring is
    /// `<root>/<member>/logs/`, so the member holds no descriptor of a file. `None` appends them to
    /// `logs/stdout.log` and `logs/stderr.log`.
    pub log_writer: Option<PathBuf>,
}

/// The `local` backend's side of `compute.local_users` (the range itself is the store's and the helper's, read
/// from the root-owned file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalUsers {
    /// The `krishiv-launch` helper ([`launch`]): a member with a user is spawned, signalled and cleaned up
    /// through it.
    pub launch: PathBuf,
    /// The root of the members' own directories, outside the data directory: [`MEMBERS_ROOT`] on an install.
    pub members: PathBuf,
    /// How long a call waits for the helper ([`HELPER_BOUND`] on an install): a helper still running then is
    /// left to finish, its user's next helper call waits for it, and the call fails as unavailable, so a stuck
    /// `clean` returns control to the pass (and its holdback rule) instead of holding the member's claim.
    pub helper_bound: Duration,
}

/// The default [`LocalUsers::helper_bound`].
pub const HELPER_BOUND: Duration = Duration::from_secs(60);

/// Where members with a user have their directories.
pub const MEMBERS_ROOT: &str = "/var/lib/krishiv-computes";

/// What the readiness probe read from a member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    /// The member id the identity report names (CM-E1), when it names one.
    pub member: Option<MemberId>,
}

/// The readiness probe: `Some` when member `member`, whose admin port is at `admin`, is ready (`/readyz`), with
/// its identity report. The member id is what the probe expects (the name its certificate carries), never what it
/// reports: [`Identity::member`] is the report.
pub trait ReadyProbe: Send + Sync {
    /// Probe once.
    fn probe(
        &self,
        admin: SocketAddr,
        member: MemberId,
    ) -> impl Future<Output = Option<Identity>> + Send;
}

/// The `local` backend (see the module doc).
#[derive(Debug)]
pub struct LocalBackend<P> {
    config: LocalConfig,
    install: InstallId,
    probe: P,
    /// The members this `platformd` started, so their exit codes are read and they are reaped.
    children: Mutex<HashMap<MemberId, Child>>,
    /// The log writers this `platformd` started (`local/writer.rs`), so they are reaped.
    writers: Mutex<HashMap<MemberId, Child>>,
    /// The members this `platformd` started or saw alive since its own start: one found dead with its writer
    /// gone is a writer loss (`local/writer.rs`, "A writer gone").
    seen_alive: Mutex<HashSet<MemberId>>,
    /// The members in `writers` whose engine has not been spawned: only such a writer's ring is removed by a
    /// retried start (`abandon_writer`). Once the engine is spawned its ring holds its output and stays, even when
    /// the start then fails.
    unused_writers: Mutex<HashSet<MemberId>>,
    /// With the wall configured ([`Self::walled`]): the members found at the start without a user, or started
    /// without a log writer (made before the settings were); `separates_customer_code` is false until each is
    /// deleted (Fable 11fded480, finding 2).
    unwalled: Mutex<HashSet<MemberId>>,
    /// Held while `create` picks ports, so two members never take the same.
    ports: Mutex<()>,
    /// One lock per member, held across a call's read, act and write (see the module doc).
    locks: Mutex<HashMap<MemberId, Arc<tokio::sync::Mutex<()>>>>,
    /// One lock per user of `compute.local_users`, held by each helper call for as long as the helper runs, even
    /// past a dropped or timed-out call: a later call for the user waits for an earlier helper, so no retried
    /// `delete` succeeds while an earlier `clean` of the user can still run. One entry per user ever used, so
    /// bounded by the configured user range.
    helpers: Mutex<HashMap<u32, Arc<tokio::sync::Mutex<()>>>>,
    /// The half-object sweep of [`LocalBackend::new`].
    start_sweep: Sweep,
    /// The delegated subtree, in the cgroup form.
    cgroups: Option<cgroup::Cgroups>,
    /// The base URL members reach `platformd`'s compute-internal listener at ([`COMPUTE_INTERNAL_URL`];
    /// [`LocalBackend::with_compute_internal`]); `None` refuses a spec that names it.
    compute_internal: Option<String>,
    /// [`LocalBackend::with_events_drain`].
    events_drain: Option<Arc<dyn events::DrainEvents>>,
}

/// A half-object sweep's result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sweep {
    /// The half objects removed.
    pub removed: Vec<MemberId>,
    /// The half objects that could not be removed, with why: the sweep went on without them.
    pub kept: Vec<(MemberId, BackendError)>,
}

/// `member.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MemberFile {
    install: Uuid,
    member: MemberId,
    connect_port: u16,
    admin_port: u16,
    binary: PathBuf,
    args: Vec<String>,
    /// The size's memory bytes and CPU thousandths, for the cgroup's limits; `None` in a file written before
    /// they were kept (the cgroup form refuses to start it).
    limits: Option<(u64, u32)>,
    /// The user of `compute.local_users` the member runs as, through the launch helper; `None` runs it as
    /// `platformd`'s user (and in a file written before it was kept).
    run_as: Option<u32>,
}

/// `state.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StateFile {
    pid: i32,
    start_ticks: u64,
    started_at: Timestamp,
    ready_at: Option<Timestamp>,
    finished_at: Option<Timestamp>,
    code: Option<i32>,
    /// The member's log writer, pid and process start time, when one was started (`local/writer.rs`).
    writer: Option<(i32, u64)>,
    /// The host's boot id at the start (`/proc/sys/kernel/random/boot_id`; `sandboxes.md` "The log writer"): a
    /// member found dead with its writer gone is a writer loss only on the same boot. `None` in a file written
    /// before it was kept, or when it did not read.
    boot_id: Option<String>,
    /// The member ended by its log writer's loss (`local/writer.rs`, "A writer gone"), decided once when its end
    /// is recorded, so every later `observe` answers the same.
    writer_lost: Option<WriterLost>,
}

impl StateFile {
    /// Whether the recorded leader is still the process this record names: of this boot (a record without a boot id,
    /// written before the id was kept, falls back to pid and start ticks alone), same start ticks, not a zombie.
    /// Nothing is signalled or adopted by a record this says no to.
    fn leader_alive(&self) -> bool {
        same_boot(self.boot_id.as_deref()) && alive(self.pid, self.start_ticks)
    }
}

/// Waits until the trampoline of the child at `pid` is in `m`'s cgroup of `cgroups`: `Ok(true)`; `Ok(false)` when
/// it ended first (its write failed, [`cgroup::MOVE_FAILED`]). `what` names the process in the error.
async fn moved_into(
    cgroups: &cgroup::Cgroups,
    m: MemberId,
    pid: Pid,
    what: &str,
) -> Result<bool, BackendError> {
    let mut waited = Duration::ZERO;
    loop {
        if cgroups.contains(m, pid.as_raw_nonzero().get())? {
            return Ok(true);
        }
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        if waitid(WaitId::Pid(pid), options)
            .map_err(|e| unavailable("wait", &e.into()))?
            .is_some()
        {
            return Ok(false);
        }
        if waited >= KILL_WAIT {
            return Err(BackendError::Unavailable {
                reason: format!("{what} {m} was not in its cgroup {KILL_WAIT:?} after its spawn"),
            });
        }
        tokio::time::sleep(MOVE_POLL).await;
        waited += MOVE_POLL;
    }
}

/// The member a reference names, read from the reference alone.
fn ref_member(r: &BackendRef) -> Result<MemberId, BackendError> {
    if r.get("backend").and_then(Value::as_str) != Some(KIND) {
        return Err(foreign("not a local reference"));
    }
    uuid_field(r.as_object(), "member")
        .map(MemberId)
        .map_err(foreign)
}

impl<P: ReadyProbe> LocalBackend<P> {
    /// A backend for `install` with `config`. Removes the half objects older than [`HALF_OBJECT_GRACE`] (see the
    /// module doc).
    ///
    /// # Errors
    /// [`BackendError::Invalid`] when the port range holds fewer than two ports, `/proc` cannot be read (not
    /// Linux) or [`LocalConfig::cgroup`] names a subtree that is not usable (`local/cgroup.rs`);
    /// [`BackendError::Unavailable`] when `root` cannot be read. A directory the sweep cannot remove does not fail
    /// it: it is in [`LocalBackend::start_sweep`]. In the cgroup form the sweep also ends and removes every
    /// member cgroup whose member directory is gone.
    ///
    /// Blocks: the cgroup form's sweep waits up to 5 s for each leftover cgroup to empty, so `platformd` calls
    /// this off the runtime's worker threads (`spawn_blocking`).
    pub fn new(config: LocalConfig, install: InstallId, probe: P) -> Result<Self, BackendError> {
        if config.ports.clone().nth(1).is_none() {
            return Err(invalid("the port range holds fewer than two ports"));
        }
        if proc_stat(i32::try_from(std::process::id()).unwrap_or(0)).is_none() {
            return Err(invalid(
                "/proc cannot be read: the local backend runs on Linux",
            ));
        }
        let cgroups = config
            .cgroup
            .as_deref()
            .map(|root| cgroup::Cgroups::open(root, install.0))
            .transpose()?;
        let mut backend = Self {
            config,
            install,
            probe,
            children: Mutex::new(HashMap::new()),
            writers: Mutex::new(HashMap::new()),
            seen_alive: Mutex::new(HashSet::new()),
            unused_writers: Mutex::new(HashSet::new()),
            unwalled: Mutex::new(HashSet::new()),
            ports: Mutex::new(()),
            locks: Mutex::new(HashMap::new()),
            helpers: Mutex::new(HashMap::new()),
            start_sweep: Sweep::default(),
            cgroups,
            compute_internal: None,
            events_drain: None,
        };
        backend.start_sweep = backend.sweep_half_objects(HALF_OBJECT_GRACE)?;
        backend.sweep_cgroups()?;
        backend.find_unwalled()?;
        Ok(backend)
    }

    /// The base URL members reach the compute-internal listener at (`http://127.0.0.1:<port>`: members run on this
    /// machine), put where an engine setting's value holds [`COMPUTE_INTERNAL_URL`]. It is written into a member's
    /// arguments at `create`: a member adopted after `platformd` restarts with another address keeps the old one
    /// until it is made again.
    #[must_use]
    pub fn with_compute_internal(mut self, url: impl Into<String>) -> Self {
        self.compute_internal = Some(url.into());
        self
    }

    /// Asks `drain` in `delete` before the directory of a member without a user goes.
    #[must_use]
    pub fn with_events_drain(mut self, drain: Arc<dyn events::DrainEvents>) -> Self {
        self.events_drain = Some(drain);
        self
    }

    /// Whether this backend is configured to separate customer code: `compute.local_users` and the log writer.
    fn walled(&self) -> bool {
        self.config.local_users.is_some() && self.config.log_writer.is_some()
    }

    /// The part of [`LocalBackend::new`] that finds members outside the wall (see `unwalled`): with no user, or
    /// with a started process and no writer, or whose `member.json` or `state.json` does not read (a directory with
    /// neither file is skipped).
    fn find_unwalled(&mut self) -> Result<(), BackendError> {
        if !self.walled() {
            return Ok(());
        }
        let entries = match fs::read_dir(&self.config.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(unavailable("members", &e)),
        };
        let mut unwalled = HashSet::new();
        for entry in entries {
            let entry = entry.map_err(|e| unavailable("members", &e))?;
            let Some(m) = entry
                .file_name()
                .to_str()
                .and_then(|n| Uuid::parse_str(n).ok())
                .map(MemberId)
            else {
                continue;
            };
            // Fails closed (Fable 0d526a8dc, nit 1): a member directory whose `member.json` or `state.json` does not
            // read (a damaged object the sweep left, perhaps with a process from before the settings) is outside
            // the wall until it is deleted, as one with no user. A member never started (no `state.json`) has no
            // process yet; it starts with its writer. A directory with neither file is a `create` cut short inside
            // the sweep's grace: it never ran, and a retried `create` completes it, so it is skipped (Fable
            // a79c142af, nit 1).
            let member = self.read_member(m);
            let state = self.read_state(m);
            if matches!((&member, &state), (Ok(None), Ok(None))) {
                continue;
            }
            let no_user = !matches!(member, Ok(Some(file)) if file.run_as.is_some());
            let no_writer = match state {
                Ok(Some(s)) => s.writer.is_none(),
                Ok(None) => false,
                Err(_) => true,
            };
            if no_user || no_writer {
                unwalled.insert(m);
            }
        }
        *self
            .unwalled
            .get_mut()
            .map_err(|_| BackendError::Unavailable {
                reason: "the unwalled member set is poisoned".into(),
            })? = unwalled;
        Ok(())
    }

    /// Forgets `m` in the unwalled set (its object is deleted).
    fn forget_unwalled(&self, m: MemberId) {
        if let Ok(mut unwalled) = self.unwalled.lock() {
            unwalled.remove(&m);
        }
    }

    /// What the sweep at [`LocalBackend::new`] removed and could not remove.
    #[must_use]
    pub fn start_sweep(&self) -> &Sweep {
        &self.start_sweep
    }

    /// Removes every half object (a member directory with no readable `member.json`) last changed more than
    /// `older_than` ago, after a `SIGKILL` to its process group if its `state.json` names a process that is still
    /// ours. A directory it cannot remove is kept with the error and the sweep goes on.
    ///
    /// # Errors
    /// [`BackendError::Unavailable`] when `root` cannot be read.
    pub fn sweep_half_objects(&self, older_than: Duration) -> Result<Sweep, BackendError> {
        let entries = match fs::read_dir(&self.config.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Sweep::default()),
            Err(e) => return Err(unavailable("sweep", &e)),
        };
        let mut sweep = Sweep::default();
        for entry in entries {
            let entry = entry.map_err(|e| unavailable("sweep", &e))?;
            let Some(m) = entry
                .file_name()
                .to_str()
                .and_then(|n| Uuid::parse_str(n).ok())
                .map(MemberId)
            else {
                continue;
            };
            if matches!(self.read_member(m), Ok(Some(_))) {
                continue;
            }
            let age = match entry.metadata().and_then(|meta| meta.modified()) {
                Ok(t) => t.elapsed().unwrap_or(Duration::ZERO),
                Err(e) => {
                    sweep.kept.push((m, unavailable("sweep", &e)));
                    continue;
                }
            };
            if age < older_than {
                continue;
            }
            // Without a cgroup, the recorded process group is ended by pid and start time. In the cgroup form
            // nothing is signalled by pid (CS15: a process outside the member's cgroup is never ours):
            // removing the cgroup ends everything in it with `cgroup.kill` and waits for it to be empty.
            let removed = match (&self.cgroups, self.read_state(m)) {
                (None, Ok(Some(s))) => self.signal_blocking(m, &s, Signal::KILL),
                _ => Ok(()),
            }
            .and_then(|()| self.user_marker(m).and_then(|u| self.users(u).map(drop)))
            .and_then(|()| self.remove_cgroup_blocking(m))
            .and_then(|()| self.remove_user_dirs_unrun(m))
            .and_then(|()| remove_dir(&self.dir(m)));
            match removed {
                Ok(()) => {
                    // Its object is gone, so it leaves the unwalled set (Fable a79c142af, nit 2).
                    self.forget_unwalled(m);
                    sweep.removed.push(m);
                }
                Err(e) => sweep.kept.push((m, e)),
            }
        }
        sweep.removed.sort();
        sweep.kept.sort_by_key(|(m, _)| *m);
        Ok(sweep)
    }

    /// The cgroup form's part of [`LocalBackend::new`]'s sweep: a member cgroup at this install's level with no
    /// member directory (removed by hand: `delete` removes the cgroup first) is ended and removed, and so is a log
    /// writer's cgroup with no member directory. Another
    /// install's cgroups sit below its own `i-<install>` and are never looked at.
    fn sweep_cgroups(&mut self) -> Result<(), BackendError> {
        let Some(cgroups) = &self.cgroups else {
            return Ok(());
        };
        for m in cgroups.members()? {
            if self.dir(m).exists() {
                continue;
            }
            match self.remove_cgroup_blocking(m) {
                Ok(()) => self.start_sweep.removed.push(m),
                Err(e) => self.start_sweep.kept.push((m, e)),
            }
        }
        // A log writer's cgroup goes with its member's directory too (`delete` removes it first). A writer left
        // there is ended: the writer of a member that has a directory is kept, as the member is.
        let writers = cgroups.writers();
        for m in writers.members()? {
            if self.dir(m).exists() {
                continue;
            }
            match self.remove_writer_cgroup_blocking(m) {
                Ok(()) => self.start_sweep.removed.push(m),
                Err(e) => self.start_sweep.kept.push((m, e)),
            }
        }
        self.start_sweep.removed.sort();
        self.start_sweep.removed.dedup();
        self.start_sweep.kept.sort_by_key(|(m, _)| *m);
        Ok(())
    }

    /// Ends what is left in the member's cgroup and removes it, then its log writer's (blocking: for the sweeps,
    /// whose objects have no output left to drain). Nothing without one.
    fn remove_cgroup_blocking(&self, m: MemberId) -> Result<(), BackendError> {
        let Some(cgroups) = &self.cgroups else {
            return Ok(());
        };
        if !cgroups.kill_and_wait_blocking(m, KILL_WAIT)? {
            return Err(still_populated(m));
        }
        cgroups.remove(m)?;
        self.remove_writer_cgroup_blocking(m)
    }

    /// Ends what is left in the member's log writer's cgroup and removes it (blocking). Nothing without one.
    fn remove_writer_cgroup_blocking(&self, m: MemberId) -> Result<(), BackendError> {
        let Some(writers) = self.writer_cgroups() else {
            return Ok(());
        };
        if !writers.kill_and_wait_blocking(m, KILL_WAIT)? {
            return Err(still_populated(m));
        }
        writers.remove(m)
    }

    /// Ends what is left in the member's cgroup and removes it. Nothing without one.
    async fn remove_cgroup(&self, m: MemberId) -> Result<(), BackendError> {
        let Some(cgroups) = &self.cgroups else {
            return Ok(());
        };
        if !cgroups.kill_and_wait(m, KILL_WAIT).await? {
            return Err(still_populated(m));
        }
        cgroups.remove(m)
    }

    /// Ends a child of this `platformd` that the state cannot be trusted for: `SIGKILL` to its group, then reaps
    /// it and forgets it. Nothing when the member is not a child here. `user` is the member's user, which the
    /// caller resolved.
    async fn end_child(&self, m: MemberId, user: Option<u32>) -> Result<(), BackendError> {
        if !self.children()?.contains_key(&m) {
            return Ok(());
        }
        if let Some(uid) = user {
            // `platformd` cannot signal another user's process: every process of the member's user ends, and the
            // reap below only follows a helper that did its work (else it could wait for ever). The child stays
            // in the table until then, so a cancelled or failed `end_user` leaves it for the retry to reap.
            self.end_user(uid).await?;
            return self.reap_child(m).await;
        }
        {
            let mut children = self.children()?;
            let Some(child) = children.get_mut(&m) else {
                return Ok(());
            };
            if let Some(pid) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
                // Best effort for the group; the leader is killed and reaped below in any case.
                let _ = kill_process_group(pid, Signal::KILL);
            }
            child.kill().map_err(|e| unavailable("kill", &e))?;
        }
        self.reap_child(m).await
    }

    /// Reaps the member's child, which was killed, polling it in the table for up to [`KILL_WAIT`] (no wait blocks
    /// a runtime worker). The child leaves the table only once reaped, so a caller cancelled at a poll, or the
    /// error for one still running, leaves it for the retry to reap.
    async fn reap_child(&self, m: MemberId) -> Result<(), BackendError> {
        let deadline = std::time::Instant::now() + KILL_WAIT;
        loop {
            {
                let mut children = self.children()?;
                let Some(child) = children.get_mut(&m) else {
                    return Ok(());
                };
                if child
                    .try_wait()
                    .map_err(|e| unavailable("wait", &e))?
                    .is_some()
                {
                    children.remove(&m);
                    return Ok(());
                }
            }
            if std::time::Instant::now() >= deadline {
                return Err(BackendError::Unavailable {
                    reason: format!("member {m} had not ended {KILL_WAIT:?} after its kill"),
                });
            }
            tokio::time::sleep(STOP_POLL).await;
        }
    }

    /// Takes the member's lock (see the module doc).
    async fn lock(&self, m: MemberId) -> Result<OwnedMutexGuard<()>, BackendError> {
        let lock = {
            let mut locks = self.locks.lock().map_err(|_| BackendError::Unavailable {
                reason: "the member lock table is poisoned".into(),
            })?;
            Arc::clone(locks.entry(m).or_default())
        };
        Ok(lock.lock_owned().await)
    }

    /// Drops the member's lock entry after a delete, unless another call holds or waits for it.
    fn forget_lock(&self, m: MemberId, held: OwnedMutexGuard<()>) {
        if let Ok(mut locks) = self.locks.lock() {
            // The table's `Arc` and the guard's: nobody else holds or waits for this lock, and no new caller can
            // clone it while the table is locked.
            if locks.get(&m).is_some_and(|l| Arc::strong_count(l) == 2) {
                locks.remove(&m);
            }
        }
        drop(held);
    }

    /// The configuration.
    #[must_use]
    pub fn config(&self) -> &LocalConfig {
        &self.config
    }

    fn dir(&self, m: MemberId) -> PathBuf {
        self.config.root.join(m.0.to_string())
    }

    /// The member's user, when its member file reads and names one.
    fn run_as(&self, m: MemberId) -> Option<u32> {
        self.read_member(m).ok().flatten().and_then(|f| f.run_as)
    }

    fn read_member(&self, m: MemberId) -> Result<Option<MemberFile>, BackendError> {
        read_object(&self.dir(m).join("member.json"))?
            .map(|o| MemberFile::from_json(&o).map_err(foreign))
            .transpose()
    }

    /// The member file of a reference, checked against it.
    fn resolve(&self, r: &BackendRef) -> Result<Option<MemberFile>, BackendError> {
        let m = ref_member(r)?;
        let Some(file) = self.read_member(m)? else {
            return Ok(None);
        };
        if file.install != self.install.0 {
            return Err(foreign("the member belongs to another install"));
        }
        if file.reference() != *r {
            return Err(foreign("the reference's ports differ from the member's"));
        }
        Ok(Some(file))
    }

    fn read_state(&self, m: MemberId) -> Result<Option<StateFile>, BackendError> {
        read_object(&self.dir(m).join("state.json"))?
            .map(|o| StateFile::from_json(&o).map_err(foreign))
            .transpose()
    }

    fn write_state(&self, m: MemberId, s: &StateFile) -> Result<(), BackendError> {
        write_replace(
            &self.dir(m).join("state.json"),
            s.to_json().to_string().as_bytes(),
            0o600,
        )
        .map_err(|e| unavailable("write state", &e))
    }

    fn children(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<MemberId, Child>>, BackendError> {
        self.children.lock().map_err(|_| BackendError::Unavailable {
            reason: "the child table lock is poisoned".into(),
        })
    }

    /// Whether the member's process runs; records its end in `state.json` the first time it is seen ended. For a
    /// child of this `platformd`, the exit code is read and the child reaped.
    async fn refresh(&self, m: MemberId, s: &mut StateFile) -> Result<bool, BackendError> {
        if s.finished_at.is_some() {
            return Ok(false);
        }
        // The child table is locked for the `waitid` look and the reap only, never across the helper's
        // signal: other members' calls wait on it.
        let leader = {
            let mut children = self.children()?;
            match children.get_mut(&m) {
                Some(child) => {
                    let pid = i32::try_from(child.id())
                        .ok()
                        .and_then(Pid::from_raw)
                        .ok_or_else(|| foreign("pid out of range"))?;
                    let options =
                        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
                    match waitid(WaitId::Pid(pid), options) {
                        Ok(Some(_)) => Leader::Ended(pid),
                        Ok(None) => Leader::Runs,
                        Err(e) => return Err(unavailable("wait", &e.into())),
                    }
                }
                None => Leader::Adopted,
            }
        };
        let exited = match leader {
            Leader::Runs => None,
            Leader::Ended(pid) => {
                // The leader ended and is not reaped (this `platformd` holds its `Child`, under the member's
                // lock): its pid, so the group id, cannot be reused yet. End what is left of the group (best
                // effort: a process that changed its user cannot be signalled, and nothing else here can end it).
                match self.run_as(m) {
                    // As the member's user: the zombie leader keeps its start time.
                    Some(uid) => {
                        let _ = self.signal_as(uid, s, launch::Sig::Kill, true).await;
                    }
                    None => {
                        let _ = kill_process_group(pid, Signal::KILL);
                    }
                }
                if let Some(cgroups) = &self.cgroups {
                    // Best effort as above; `stop`, `delete` and `kill_now` then wait for the cgroup to be empty
                    // (`ended_whole`, `remove_cgroup`).
                    let _ = cgroups.kill(m);
                }
                let mut children = self.children()?;
                match children.get_mut(&m).map(Child::try_wait) {
                    Some(Ok(Some(status))) => {
                        children.remove(&m);
                        Some(status.code())
                    }
                    Some(Ok(None)) | None => None,
                    Some(Err(e)) => return Err(unavailable("wait", &e)),
                }
            }
            Leader::Adopted => {
                let ours = s.leader_alive()
                    && match &self.cgroups {
                        Some(cgroups) => cgroups.contains(m, s.pid)?,
                        None => true,
                    };
                if !ours && let Some(cgroups) = &self.cgroups {
                    // The leader ended (or left its cgroup: not ours, never signalled): end the rest.
                    let _ = cgroups.kill(m);
                }
                (!ours).then_some(None)
            }
        };
        match exited {
            None => Ok(true),
            Some(code) => {
                s.finished_at = Some(Timestamp::now());
                s.code = code;
                if s.writer_lost.is_none() {
                    s.writer_lost = self.lost_with_member(m, s)?;
                }
                self.write_state(m, s)?;
                self.reap_writer(m)?;
                Ok(false)
            }
        }
    }

    /// Signals the member's leader alone (`SIGHUP`: its children have no handler), only when it is still ours;
    /// as the member's user for a member with one.
    async fn signal_leader(
        &self,
        m: MemberId,
        s: &StateFile,
        sig: Signal,
    ) -> Result<(), BackendError> {
        if !s.leader_alive() {
            return Ok(());
        }
        if let Some(uid) = self.run_as(m) {
            return self.signal_as(uid, s, as_sig(sig)?, false).await;
        }
        let pid = Pid::from_raw(s.pid).ok_or_else(|| foreign("pid 0"))?;
        match kill_process(pid, sig) {
            Ok(()) | Err(Errno::SRCH) => Ok(()),
            Err(e) => Err(unavailable("signal", &e.into())),
        }
    }

    /// Signals the member's process group, only when the recorded process is still ours; as the member's user
    /// for a member with one, the helper waited for off the runtime's threads.
    async fn signal(&self, m: MemberId, s: &StateFile, sig: Signal) -> Result<(), BackendError> {
        self.signal_user(self.run_as(m), s, sig).await
    }

    /// [`Self::signal`] for a member whose user the caller resolved.
    async fn signal_user(
        &self,
        user: Option<u32>,
        s: &StateFile,
        sig: Signal,
    ) -> Result<(), BackendError> {
        if !s.leader_alive() {
            return Ok(());
        }
        if let Some(uid) = user {
            return self.signal_as(uid, s, as_sig(sig)?, true).await;
        }
        signal_group(s.pid, sig)
    }

    /// [`Self::signal`] waiting for the helper on this thread: for the synchronous startup sweep only.
    fn signal_blocking(&self, m: MemberId, s: &StateFile, sig: Signal) -> Result<(), BackendError> {
        if !s.leader_alive() {
            return Ok(());
        }
        if let Some(uid) = self.run_as(m) {
            return self.signal_as_blocking(uid, s, as_sig(sig)?, true);
        }
        signal_group(s.pid, sig)
    }

    /// Waits up to `limit` for the process to end, taking the member's lock for each look only, so an `observe`
    /// is not held up by a long grace. A member whose state is gone (deleted meanwhile) has ended.
    async fn wait_ended_polling(&self, m: MemberId, limit: Duration) -> Result<bool, BackendError> {
        let mut waited = Duration::ZERO;
        loop {
            {
                let _held = self.lock(m).await?;
                let Some(mut s) = self.read_state(m)? else {
                    return Ok(true);
                };
                if !self.refresh(m, &mut s).await? {
                    return Ok(true);
                }
            }
            if waited >= limit {
                return Ok(false);
            }
            tokio::time::sleep(STOP_POLL).await;
            waited += STOP_POLL;
        }
    }

    /// Waits up to `limit` for the process to end; the caller holds the member's lock.
    async fn wait_ended(
        &self,
        m: MemberId,
        s: &mut StateFile,
        limit: Duration,
    ) -> Result<bool, BackendError> {
        let mut waited = Duration::ZERO;
        loop {
            if !self.refresh(m, s).await? {
                return Ok(true);
            }
            if waited >= limit {
                return Ok(false);
            }
            tokio::time::sleep(STOP_POLL).await;
            waited += STOP_POLL;
        }
    }

    /// Ends the process now (`SIGKILL` to the group, `cgroup.kill` in the cgroup form), for `stop` past its grace
    /// and for `delete`. In the cgroup form it also waits for the cgroup to be empty. `user` is the member's user,
    /// as the caller resolved it ([`Self::end_child`]).
    async fn kill_now(
        &self,
        m: MemberId,
        s: &mut StateFile,
        user: Option<u32>,
    ) -> Result<(), BackendError> {
        let mut sent = None;
        match &self.cgroups {
            Some(cgroups) => {
                cgroups.kill(m)?;
                // Our own unreaped child that moved itself out of its cgroup is not ended by `cgroup.kill`; its
                // pid cannot be reused while it is unreaped, so its group is safe to signal. A member adopted
                // after a restart that left its cgroup is never signalled. A failed helper here is not an error
                // before the wait: `cgroup.kill` already ended a leader that stayed in the cgroup (Fable
                // 11fded480 F1).
                if self.children()?.contains_key(&m) {
                    sent = self.signal_user(user, s, Signal::KILL).await.err();
                }
            }
            // Without a cgroup a member with a user ends with every process of its user.
            None => match user {
                Some(uid) => self.end_user(uid).await?,
                None => self.signal_user(None, s, Signal::KILL).await?,
            },
        }
        if !self.wait_ended(m, s, KILL_WAIT).await? {
            let helper = sent
                .map(|e| format!(" (its SIGKILL: {e})"))
                .unwrap_or_default();
            return Err(BackendError::Unavailable {
                reason: format!("member {m} did not end {KILL_WAIT:?} after SIGKILL{helper}"),
            });
        }
        match &self.cgroups {
            Some(cgroups) if !cgroups.kill_and_wait(m, KILL_WAIT).await? => Err(still_populated(m)),
            _ => Ok(()),
        }
    }

    /// In the cgroup form, once the leader has ended: `cgroup.kill` and a wait for the cgroup to be empty, so a
    /// `stop` that answers `Ok` leaves nothing of the member running. Nothing without a cgroup.
    async fn cgroup_emptied(&self, m: MemberId) -> Result<(), BackendError> {
        match &self.cgroups {
            Some(cgroups) if !cgroups.kill_and_wait(m, KILL_WAIT).await? => Err(still_populated(m)),
            _ => Ok(()),
        }
    }

    /// Once a member that ran has ended its leader: [`Self::cgroup_emptied`] in the cgroup form; without one, a
    /// member with a user has every process of its user ended (`clean`), since a worker in a process group of its
    /// own outlives the leader's group. Nothing else without a cgroup.
    async fn ended_whole(&self, m: MemberId) -> Result<(), BackendError> {
        if self.cgroups.is_none()
            && let Some(uid) = self.run_as(m)
        {
            return self.end_user(uid).await;
        }
        self.cgroup_emptied(m).await
    }

    /// In the cgroup form, waits (holding the member's lock) until the trampoline of the child at `pid` is in its
    /// cgroup: `Ok(true)`; `Ok(false)` when it ended first (its write failed, [`cgroup::MOVE_FAILED`]). Without a
    /// cgroup, `Ok(true)` at once.
    async fn moved_in(&self, m: MemberId, pid: Pid) -> Result<bool, BackendError> {
        match &self.cgroups {
            Some(cgroups) => moved_into(cgroups, m, pid, "member").await,
            None => Ok(true),
        }
    }

    /// The ports every member of `root` holds.
    fn used_ports(&self) -> Result<BTreeSet<u16>, BackendError> {
        let mut used = BTreeSet::new();
        for (_, file) in self.members()? {
            used.insert(file.connect_port);
            used.insert(file.admin_port);
        }
        Ok(used)
    }

    /// Two free ports of the range: not held by a member and bindable now.
    fn pick_ports(&self) -> Result<(u16, u16), BackendError> {
        let used = self.used_ports()?;
        let mut free = self
            .config
            .ports
            .clone()
            .filter(|p| !used.contains(p))
            .filter(|p| TcpListener::bind((self.config.host, *p)).is_ok());
        match (free.next(), free.next()) {
            (Some(connect), Some(admin)) => Ok((connect, admin)),
            _ => Err(BackendError::Unavailable {
                reason: "port_range_exhausted".into(),
            }),
        }
    }

    /// Every object in `root` with its member file, any install.
    fn members(&self) -> Result<Vec<(MemberId, MemberFile)>, BackendError> {
        let entries = match fs::read_dir(&self.config.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(unavailable("list", &e)),
        };
        let mut out = Vec::new();
        // A half object's ports are not counted: `pick_ports` still binds each port it picks, so one a leftover
        // process holds is not taken.
        for entry in entries {
            let entry = entry.map_err(|e| unavailable("list", &e))?;
            let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|n| Uuid::parse_str(n).ok())
            else {
                continue;
            };
            // A directory without a readable member file is not an object (a create cut short).
            if let Ok(Some(file)) = self.read_member(MemberId(id))
                && file.member.0 == id
            {
                out.push((file.member, file));
            }
        }
        out.sort_by_key(|(m, _)| *m);
        Ok(out)
    }

    /// Writes the trust files: `0600` in `platformd`'s own identity directory, or `0644` in a member's identity
    /// directory under `compute.local_users` (made by `create` with its access list: readable by the member
    /// only through its named entry), whose key is the member's own `0600` file in its directory instead,
    /// written by the helper ([`Self::write_own`]), since the engine refuses a key others may read.
    async fn write_trust(
        &self,
        m: MemberId,
        run_as: Option<u32>,
        t: &TrustMaterial,
    ) -> Result<(), BackendError> {
        let dir = self.identity_dir(m, run_as);
        let users = self.users(run_as)?;
        let mode = if users.is_some() {
            0o644
        } else {
            make_dir(&dir).map_err(|e| unavailable("identity directory", &e))?;
            0o600
        };
        let key = users
            .is_none()
            .then_some((KEY_FILE, t.private_key_pem.as_bytes()));
        for (name, bytes) in [
            (CERT_FILE, t.certificate_pem.as_bytes()),
            (KEYS_FILE, t.verification_keys.as_bytes()),
            (CLIENT_CA_FILE, t.client_ca_pem.as_bytes()),
            (TOKEN_FILE, t.member_token.expose().as_bytes()),
        ]
        .into_iter()
        .chain(key)
        {
            write_replace(&dir.join(name), bytes, mode).map_err(|e| unavailable(name, &e))?;
        }
        if let Some((uid, users)) = users {
            // A member made before the key moved kept a `0644` key here, which its engine never accepted.
            match std::fs::remove_file(dir.join(KEY_FILE)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(unavailable(KEY_FILE, &e)),
            }
            self.write_own(m, uid, users, OwnFile::Key, t.private_key_pem.as_bytes())
                .await?;
        }
        Ok(())
    }

    /// An engine setting's key must be one `--conf key=value` argument that reads back as that key.
    fn check_config(&self, spec: &MemberSpec) -> Result<(), BackendError> {
        for (key, _) in &spec.engine_config {
            if key.is_empty() || key.contains('=') || key.chars().any(char::is_whitespace) {
                return Err(invalid(format!(
                    "engine setting key {key:?}: empty, or holds `=` or white space"
                )));
            }
        }
        check_client_ca(spec)?;
        check_compute_internal(spec, self.compute_internal.as_deref())
    }

    fn args(&self, spec: &MemberSpec, connect: u16, admin: u16) -> Vec<String> {
        let identity = self.identity_dir(spec.member_id, spec.run_as);
        let mut args = vec![
            "server".to_owned(),
            "--host".to_owned(),
            self.config.host.to_string(),
            "--port".to_owned(),
            admin.to_string(),
            "--connect-port".to_owned(),
            connect.to_string(),
        ];
        let tls = [
            (TLS_CERT_KEY, identity.join(CERT_FILE)),
            (
                TLS_KEY_KEY,
                self.key_path(spec.member_id, spec.run_as, &identity.join(KEY_FILE)),
            ),
        ];
        for (key, path) in &tls {
            args.push("--conf".to_owned());
            args.push(format!("{key}={}", path.display()));
        }
        // The member writes its event file, bounded by the engine, in its own directory (with a user) or in its
        // data directory; the spec cannot move it elsewhere. With a user the collector reads it through the
        // helper (`local/events.rs`), else `platformd` reads it itself.
        let events_dir = match (spec.run_as, &self.config.local_users) {
            (Some(_), Some(users)) => Self::member_dir(users, spec.member_id),
            _ => self.dir(spec.member_id),
        }
        .join(events::DIR);
        for setting in [
            format!(
                "{}={}",
                events::PATH_KEY,
                events_dir.join(events::STEM).display()
            ),
            format!("{}={}", events::MAX_BYTES_KEY, events::MAX_BYTES),
            format!("{}={}", events::MAX_FILES_KEY, events::MAX_FILES),
            drain_setting(),
        ] {
            args.push("--conf".to_owned());
            args.push(setting);
        }
        // The engine replaces this file when the compute's limits change; the spec cannot name another one.
        if spec.resource_groups.is_some() {
            let file = self.groups_path(spec.member_id, spec.run_as);
            args.push("--conf".to_owned());
            args.push(format!("{GROUPS_FILE_KEY}={}", file.display()));
        }
        // Without a cgroup nothing tells the engine its size, and its own default is 80% of the machine for every
        // member. With one, the engine reads the cgroup's limit.
        if self.cgroups.is_none()
            && !spec
                .engine_config
                .iter()
                .any(|(k, _)| k == MEMORY_LIMIT_KEY)
        {
            args.push("--conf".to_owned());
            args.push(format!(
                "{MEMORY_LIMIT_KEY}={}",
                memory_pool(spec.size.memory_bytes)
            ));
        }
        let ours = |key: &str| {
            key == TLS_CERT_KEY
                || key == TLS_KEY_KEY
                || (spec.resource_groups.is_some() && key == GROUPS_FILE_KEY)
                || [
                    events::PATH_KEY,
                    events::MAX_BYTES_KEY,
                    events::MAX_FILES_KEY,
                    DRAIN_KEY,
                ]
                .contains(&key)
        };
        let client_ca = identity.join(CLIENT_CA_FILE).display().to_string();
        let token = identity.join(TOKEN_FILE).display().to_string();
        for (key, value) in &spec.engine_config {
            if ours(key) {
                continue;
            }
            let mut value = value
                .replace(CLIENT_CA_PATH, &client_ca)
                .replace(MEMBER_TOKEN_PATH, &token);
            if let Some(url) = &self.compute_internal {
                value = value.replace(COMPUTE_INTERNAL_URL, url);
            }
            args.push("--conf".to_owned());
            args.push(format!("{key}={value}"));
        }
        args
    }

    fn binary(spec: &MemberSpec) -> Result<&Path, BackendError> {
        let EngineArtifact::Binary(path) = &spec.engine else {
            return Err(invalid(
                "the local backend runs an engine binary, not an image",
            ));
        };
        let meta = fs::metadata(path).map_err(|e| invalid(format!("{}: {e}", path.display())))?;
        if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
            return Err(invalid(format!(
                "{}: not an executable file",
                path.display()
            )));
        }
        Ok(path)
    }

    /// The last lines member `m` wrote to stderr, when it ended and was never ready ([`Observed::last_output`]).
    /// With a log writer, the last lines of its log ring (stdout and stderr together): its writer drains the pipe
    /// after the member's end, so within [`DRAIN_WAIT`] of that end the read waits for the ring's end mark first, at
    /// most that long (the first observation of the end is the one the failure keeps).
    async fn start_output(&self, m: MemberId, s: &StateFile) -> Option<String> {
        if s.ready_at.is_some() {
            return None;
        }
        if self.config.log_writer.is_none() {
            let path = self.dir(m).join("logs").join("stderr.log");
            return tokio::task::spawn_blocking(move || last_output::read(&path))
                .await
                .ok()
                .flatten();
        }
        let ring = self.dir(m).join(writer::RING_DIR);
        let just_ended = s
            .finished_at
            .is_none_or(|at| Timestamp::now().duration_since(at).unsigned_abs() < DRAIN_WAIT);
        if just_ended {
            let deadline = std::time::Instant::now() + DRAIN_WAIT;
            while std::time::Instant::now() < deadline && !ring_closed(&ring).await {
                tokio::time::sleep(DRAIN_POLL).await;
            }
        }
        tokio::task::spawn_blocking(move || last_output::read_ring(&ring))
            .await
            .ok()
            .flatten()
    }

    /// The member's pid, while it runs: for the failure tests.
    ///
    /// # Errors
    /// As [`observe`](ComputeBackend::observe).
    pub async fn pid(&self, r: &BackendRef) -> Result<Option<i32>, BackendError> {
        let _held = self.lock(ref_member(r)?).await?;
        let Some(file) = self.resolve(r)? else {
            return Ok(None);
        };
        let Some(mut s) = self.read_state(file.member)? else {
            return Ok(None);
        };
        Ok(self.refresh(file.member, &mut s).await?.then_some(s.pid))
    }

    /// `delete` with member `m`'s lock held; `expect` is the caller's reference, checked against a member file
    /// that reads (`delete_member` has none: the object is named by id).
    async fn delete_held(
        &self,
        m: MemberId,
        expect: Option<&BackendRef>,
        held: OwnedMutexGuard<()>,
    ) -> Result<(), BackendError> {
        // The directory is `root` plus the reference's id, so it is this backend's whether or not its member file
        // still reads: a half object (see the module doc) is removed too.
        let (run_as, half_user) = match self.read_member(m) {
            Ok(Some(file)) => {
                if file.install != self.install.0 {
                    return Err(foreign("the member belongs to another install"));
                }
                if let Some(r) = expect
                    && file.reference() != *r
                {
                    return Err(foreign("the reference's ports differ from the member's"));
                }
                (file.run_as, None)
            }
            Ok(None) | Err(BackendError::ForeignRef { .. }) => {
                let marker = self.user_marker(m)?;
                // A member file that is there but does not read, or a state file: the object was created whole
                // and may have run, so its directory may hold files that only `clean` as its user removes. Its
                // user is the recorded one once its directory's access list still names it. With neither, a
                // `create` was interrupted: its directory can only be empty.
                let dir = self.dir(m);
                let whole = dir.join("member.json").exists() || dir.join("state.json").exists();
                match marker {
                    Some(uid) if whole => (Some(self.recorded_user(m, uid)?), None),
                    _ => (None, marker),
                }
            }
            Err(e) => return Err(e),
        };
        // A member with a user and no helper to end its strays and empty its directory: refused before anything is
        // ended, so the object stays whole and is orphaned with its user held back. A half object that made its
        // user's directories is refused the same way, as the backend cannot see them without the setting (second
        // read); it never ran, so with the setting `rmdir` removes them.
        self.users(run_as.or(half_user))?;
        let (unknown, writer) = match self.read_state(m) {
            Ok(Some(mut s)) => {
                if self.refresh(m, &mut s).await? {
                    self.kill_now(m, &mut s, run_as).await?;
                }
                (false, s.writer.filter(|_| same_boot(s.boot_id.as_deref())))
            }
            Ok(None) => (false, None),
            // In the cgroup form the process is ended by its cgroup below all the same.
            Err(BackendError::ForeignRef { .. }) => (self.cgroups.is_none(), None),
            Err(e) => return Err(e),
        };
        // Still our child although the state did not say so (it does not read): end its group and reap it.
        self.end_child(m, run_as).await?;
        // The cgroup goes before the directory, so a cgroup never outlives its object (the start sweep's rule).
        self.remove_cgroup(m).await?;
        // Without a cgroup a finished member's strays (out of its group) still hold its pipe: every process of
        // its user ends first, so the writer sees the pipe end and drains to the clean-end mark.
        if self.cgroups.is_none()
            && let Some(uid) = run_as
        {
            self.end_user(uid).await?;
        }
        // The member's processes are gone, so its pipe has ended: the writer drains it and exits, or is ended.
        self.end_writer(m, writer).await?;
        self.writer_used(m);
        // The processes are gone, so the event file is whole: its records are posted before it goes.
        let events = self.dir(m).join(events::DIR);
        if run_as.is_none()
            && let Some(drain) = &self.events_drain
            && events.is_dir()
        {
            drain
                .drain(m, &events)
                .await
                .map_err(|reason| BackendError::Unavailable {
                    reason: format!("member {m}: its records are not all posted: {reason}"),
                })?;
        }
        // A member's own directories before its data directory (`local/as_user.rs`, "Order at the end").
        self.remove_user_dirs(m, run_as).await?;
        remove_dir_off_runtime(self.dir(m)).await?;
        self.forget_seen(m);
        self.forget_unwalled(m);
        self.forget_lock(m, held);
        if unknown {
            // The object is gone; the retry this asks for answers `Ok`, and the reason reaches the member's event.
            return Err(BackendError::Unavailable {
                reason: format!(
                    "member {m}: state.json did not read, so its process was unknown and not signalled; the \
                     object is removed"
                ),
            });
        }
        Ok(())
    }
}

/// Removes a member's directory; a directory already gone is not an error. A tree customer code made
/// unremovable is given back its permissions, at any depth ([`remove_tree`]).
fn remove_dir(dir: &Path) -> Result<(), BackendError> {
    // `member.json` goes first, so a delete cut short leaves a half object, never a whole one without its files.
    match fs::remove_file(dir.join("member.json")) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(unavailable("delete", &e)),
    }
    remove_tree(dir).map_err(|e| unavailable("delete", &e))
}

/// The file in a member's data directory that names its `compute.local_users` user, written by `create` before
/// the user's directories, so a half object still says it had one.
const USER_MARKER: &str = "user";

/// [`remove_dir`] on a blocking thread, for `delete`: a member running as `platformd`'s user leaves a tree that
/// customer code made, as large as it likes.
async fn remove_dir_off_runtime(dir: PathBuf) -> Result<(), BackendError> {
    tokio::task::spawn_blocking(move || remove_dir(&dir))
        .await
        .map_err(|e| unavailable("delete", &io::Error::other(e)))?
}

/// The helper's name of a signal the backend sends.
fn as_sig(sig: Signal) -> Result<launch::Sig, BackendError> {
    match sig {
        Signal::TERM => Ok(launch::Sig::Term),
        Signal::HUP => Ok(launch::Sig::Hup),
        Signal::KILL => Ok(launch::Sig::Kill),
        other => Err(invalid(format!("no helper form of signal {other:?}"))),
    }
}

/// What [`LocalBackend::refresh`] saw of the member's leader under the child table's lock.
enum Leader {
    /// A child of this `platformd` that still runs.
    Runs,
    /// A child of this `platformd` that ended and is not reaped yet: its pid.
    Ended(Pid),
    /// Not a child of this `platformd`: read by its recorded pid and start time.
    Adopted,
}

/// `SIGKILL`/`SIGTERM`/... to the process group of `pid`, or to the leader alone when it left its group.
fn signal_group(pid: i32, sig: Signal) -> Result<(), BackendError> {
    let pid = Pid::from_raw(pid).ok_or_else(|| foreign("pid 0"))?;
    match kill_process_group(pid, sig) {
        Ok(()) => Ok(()),
        // The group is gone (`ESRCH` once it is empty) but the leader may not be (it left the group): signal the
        // leader alone; a leader gone too is no error.
        Err(_) => match kill_process(pid, sig) {
            Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
            Err(e) => Err(unavailable("signal", &e.into())),
        },
    }
}

impl<P: ReadyProbe> ComputeBackend for LocalBackend<P> {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            start_stop: true,
            resize_in_place: false,
            queueing: false,
            logs: true,
            claim: false,
            survives_platformd_restart: self.cgroups.is_some(),
            limits_enforced: self.cgroups.is_some(),
            // A member with a user reaches nothing of `platformd`'s by name: its output is a pipe to its log
            // writer, its event file is read through the `read` helper as its user. A member made before the
            // settings were runs as `platformd`'s user or writes its own files: the wall holds only once
            // none is left (Fable 11fded480, finding 2).
            separates_customer_code: self.walled()
                && self.unwalled.lock().is_ok_and(|u| u.is_empty()),
        }
    }

    async fn validate(&self, spec: &MemberSpec) -> Result<(), BackendError> {
        self.check_config(spec)?;
        Self::binary(spec).map(|_| ())
    }

    async fn create(&self, spec: &MemberSpec) -> Result<BackendRef, BackendError> {
        let _held = self.lock(spec.member_id).await?;
        // A backend that declares the wall runs no member as `platformd`'s user (Fable 11fded480, finding 2).
        if self.walled() && spec.run_as.is_none() {
            return Err(invalid(format!(
                "member {}: compute.local_users is set, so every member runs as a user of its own; this spec \
                 names none",
                spec.member_id
            )));
        }
        if let Some(file) = self.read_member(spec.member_id)? {
            if file.install != self.install.0 {
                return Err(foreign("the member belongs to another install"));
            }
            // A create whose answer was lost left the object with its user; a retry with another user (the install
            // set or dropped `compute.local_users` in between) would record a user the member does not run as. The
            // object stays as it is; a new start is a new member.
            if file.run_as != spec.run_as {
                return Err(invalid(format!(
                    "member {}: its object was created as user {:?}, not {:?} (compute.local_users changed \
                     since): a new start is a new member",
                    spec.member_id, file.run_as, spec.run_as
                )));
            }
            return Ok(file.reference());
        }
        self.check_config(spec)?;
        let binary = Self::binary(spec)?.to_path_buf();
        let users = self.users(spec.run_as)?;
        let dir = self.dir(spec.member_id);
        // A member with a user works in its own directory outside the data directory (`local/as_user.rs`).
        // `logs/` is made by `start`: with a log writer it is the ring's directory, made by a `mkdir` that fails
        // when it exists (`local/writer.rs`).
        let subs: &[&str] = if users.is_some() {
            &[]
        } else {
            &["work", "home", events::DIR]
        };
        make_dir(&dir).map_err(|e| unavailable("member directory", &e))?;
        for sub in subs {
            make_dir(&dir.join(sub)).map_err(|e| unavailable("member directory", &e))?;
        }
        if let Some((uid, users)) = users {
            // Before the directories that name the user: a half object (no `member.json`) still says it had one.
            write_replace(&dir.join(USER_MARKER), uid.to_string().as_bytes(), 0o600)
                .map_err(|e| unavailable("write member", &e))?;
            self.make_user_dirs(spec.member_id, uid, users)?;
        }
        self.write_trust(spec.member_id, spec.run_as, &spec.trust)
            .await?;
        if let Some(document) = &spec.resource_groups {
            self.write_groups(spec.member_id, spec.run_as, document)
                .await?;
        }
        // From the pick to `member.json`, which `used_ports` reads, so two creates never pick one port; taken
        // after the trust files, whose key write awaits the helper. Weighed: a create that then finds no free
        // port leaves a half object (directories, user marker, trust files, key), which the half-object sweep
        // and a retry of the create both remove; picking first would hold a std lock across the helper's await.
        let _ports = self.ports.lock().map_err(|_| BackendError::Unavailable {
            reason: "the port lock is poisoned".into(),
        })?;
        let (connect_port, admin_port) = self.pick_ports()?;
        let file = MemberFile {
            install: self.install.0,
            member: spec.member_id,
            connect_port,
            admin_port,
            binary,
            args: self.args(spec, connect_port, admin_port),
            limits: Some((spec.size.memory_bytes, spec.size.cpu_millis)),
            run_as: spec.run_as,
        };
        write_replace(
            &dir.join("member.json"),
            file.to_json().to_string().as_bytes(),
            0o600,
        )
        .map_err(|e| unavailable("write member", &e))?;
        Ok(file.reference())
    }

    async fn start(&self, r: &BackendRef) -> Result<(), BackendError> {
        let _held = self.lock(ref_member(r)?).await?;
        let Some(file) = self.resolve(r)? else {
            return Err(BackendError::NotFound(ref_member(r)?));
        };
        let m = file.member;
        if let Some(mut s) = self.read_state(m)? {
            return if self.refresh(m, &mut s).await? {
                Ok(())
            } else {
                // One member is one process lifetime: a new start is a new member.
                Err(invalid("member_ended"))
            };
        }
        let dir = self.dir(m);
        let log = |name: &str| {
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(dir.join("logs").join(name))
                .map_err(|e| unavailable("log file", &e))
        };
        let users = self.users(file.run_as)?;
        let helper = users.map(|(uid, u)| (uid, &u.launch));
        let (home, work) = match users {
            Some((_, u)) => (Self::member_dir(u, m), Self::member_dir(u, m)),
            None => (dir.join("home"), dir.join("work")),
        };
        // The checks that can still refuse the start come before the log writer, whose ring would make a retry
        // answer "started before" instead of the reason.
        let cgroup_form = match &self.cgroups {
            Some(cgroups) => {
                let Some(limits) = file.limits else {
                    return Err(invalid(
                        "the member was created without its size, so its cgroup has no limits: delete it",
                    ));
                };
                // A process left by a start whose state was not written (it was ended, but maybe not all of it).
                if !cgroups.kill_and_wait(m, KILL_WAIT).await? {
                    return Err(still_populated(m));
                }
                Some((cgroups, limits))
            }
            None => None,
        };
        // A child of an earlier start that failed after its spawn and could not be ended then (no log writer, so
        // the retry was not refused) is ended and reaped now: `insert` below would drop it unreaped.
        self.end_child(m, file.run_as).await?;
        // The member's output: one pipe to its log writer, or the two log files.
        let (stdout, stderr, writer) = match &self.config.log_writer {
            Some(log_writer) => {
                let (stdout, stderr, writer) = self.spawn_writer(m, log_writer).await?;
                (stdout, stderr, Some(writer))
            }
            None => {
                make_dir(&dir.join("logs")).map_err(|e| unavailable("member directory", &e))?;
                (log("stdout.log")?.into(), log("stderr.log")?.into(), None)
            }
        };
        // Up to the engine's spawn nothing has run as the member: a failure ends the writer and removes its ring
        // (`abandon_writer`), so a retryable error leaves the member startable.
        let spawned = (|| -> Result<Child, BackendError> {
            let mut command = match cgroup_form {
                Some((cgroups, (memory_bytes, cpu_millis))) => {
                    cgroups.prepare(m, memory_bytes, cpu_millis)?;
                    match helper {
                        // The helper moves itself in, as the trampoline does.
                        Some((uid, helper)) => launch::Run {
                            uid,
                            cgroup_procs: Some(cgroups.path(m).join("cgroup.procs")),
                            program: file.binary.clone(),
                            args: file.args.iter().map(Into::into).collect(),
                        }
                        .command(helper),
                        None => cgroups.command(m, &file.binary, &file.args),
                    }
                }
                None => match helper {
                    Some((uid, helper)) => launch::Run {
                        uid,
                        cgroup_procs: None,
                        program: file.binary.clone(),
                        args: file.args.iter().map(Into::into).collect(),
                    }
                    .command(helper),
                    None => {
                        let mut c = Command::new(&file.binary);
                        c.args(&file.args);
                        c
                    }
                },
            };
            let child = command
                .env_clear()
                .env("PATH", MEMBER_PATH)
                .env("HOME", home)
                .current_dir(work)
                .stdin(Stdio::null())
                .stdout(stdout)
                .stderr(stderr)
                .process_group(0)
                .spawn()
                .map_err(|e| spawn_error(&file.binary, &e))?;
            // The command holds `platformd`'s copies of the pipe's write end: the writer sees the pipe's end only
            // once the member's processes alone hold it.
            drop(command);
            Ok(child)
        })();
        let child = match spawned {
            Ok(child) => {
                // The engine runs as the member from here: its writer's ring is never removed by a retry.
                self.writer_used(m);
                child
            }
            Err(e) => {
                // The spawn's reason is the start's answer; a failed rollback is added to it, not put in its place.
                if writer.is_some()
                    && let Err(rollback) = self.abandon_writer(m).await
                {
                    return Err(also(e, &rollback));
                }
                return Err(e);
            }
        };
        let pid = i32::try_from(child.id()).map_err(|_| foreign("pid out of range"))?;
        let started_at = Timestamp::now();
        let start_ticks = proc_stat(pid).map(|(_, t)| t);
        self.children()?.insert(m, child);
        let moved = match Pid::from_raw(pid) {
            Some(p) => self.moved_in(m, p).await,
            None => Err(foreign("pid 0")),
        };
        let moved = match moved {
            Ok(moved) => moved,
            Err(e) => {
                // Not recorded (as below): the process must not outlive this answer untracked.
                self.end_child(m, file.run_as).await?;
                return Err(e);
            }
        };
        let start_ticks = start_ticks.filter(|_| moved);
        // `Ok(Some(code))`: recorded as ended, with the exit code when it was read.
        let recorded = match start_ticks {
            // Ended before its start time could be read, or before the move could be seen: record it as ended.
            None => {
                let mut s = StateFile {
                    pid,
                    start_ticks: 0,
                    started_at,
                    ready_at: None,
                    finished_at: None,
                    code: None,
                    writer,
                    boot_id: boot_id(),
                    writer_lost: None,
                };
                self.refresh(m, &mut s)
                    .await
                    .and_then(|_| {
                        s.finished_at.get_or_insert(started_at);
                        self.write_state(m, &s)
                    })
                    .map(|()| Some(s.code))
            }
            Some(start_ticks) => self
                .write_state(
                    m,
                    &StateFile {
                        pid,
                        start_ticks,
                        started_at,
                        ready_at: None,
                        finished_at: None,
                        code: None,
                        writer,
                        boot_id: boot_id(),
                        writer_lost: None,
                    },
                )
                .map(|()| {
                    self.saw_alive(m);
                    None
                }),
        };
        if recorded.is_err() {
            // Not recorded, so a retry would find no `state.json` and spawn again: the process must not outlive
            // this answer untracked. Its engine ran, so its writer's ring stays: a retry is refused as started
            // before.
            self.end_child(m, file.run_as).await?;
        }
        match recorded? {
            // An exited task leaves `cgroup.procs` at once, so an engine that ended within the move's first look
            // is not seen moved: only the trampoline's own code is a failed move. Any other early end is an
            // ordinary one, as without a cgroup: `observe` reports it as exited.
            Some(Some(code)) if cgroup::failed_move(moved, code) => {
                // Recorded as ended, so a retry answers `member_ended` too; the shell's message is in the log.
                Err(invalid(format!(
                    "the member could not be moved into its cgroup {} (exit {code}): see {}",
                    self.cgroups
                        .as_ref()
                        .map_or_else(String::new, |c| c.path(m).display().to_string()),
                    if self.config.log_writer.is_some() {
                        "the member's stderr in its log"
                    } else {
                        "logs/stderr.log"
                    },
                )))
            }
            _ => Ok(()),
        }
    }

    async fn signal_stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        let m = ref_member(r)?;
        let _held = self.lock(m).await?;
        if self.resolve(r)?.is_none() {
            return Err(BackendError::NotFound(m));
        }
        let Some(mut s) = self.read_state(m)? else {
            return Ok(());
        };
        if !self.refresh(m, &mut s).await? {
            return Ok(());
        }
        self.signal(m, &s, Signal::TERM).await
    }

    async fn stop(&self, r: &BackendRef, grace: Duration) -> Result<(), BackendError> {
        let m = ref_member(r)?;
        {
            let _held = self.lock(m).await?;
            if self.resolve(r)?.is_none() {
                return Err(BackendError::NotFound(m));
            }
            let Some(mut s) = self.read_state(m)? else {
                return self.cgroup_emptied(m).await;
            };
            if !self.refresh(m, &mut s).await? {
                return self.ended_whole(m).await;
            }
            // A graceful stop that cannot be sent (a helper that failed or ran out of its bound) is the hard stop
            // at once, never an error before it: `cgroup.kill`, or `clean` without a cgroup, so a member can never
            // make itself unstoppable by stopping its signal helper (Fable 11fded480 F1). This is also the drain's
            // kill (`stop` with no grace).
            if let Err(term) = self.signal(m, &s, Signal::TERM).await {
                return self
                    .kill_now(m, &mut s, self.run_as(m))
                    .await
                    .map_err(|kill| BackendError::Unavailable {
                        reason: format!(
                            "member {m}: SIGTERM failed ({term}), then the hard stop: {kill}"
                        ),
                    });
            }
        }
        let ended = self.wait_ended_polling(m, grace).await?;
        let _held = self.lock(m).await?;
        if ended {
            return self.ended_whole(m).await;
        }
        let Some(mut s) = self.read_state(m)? else {
            return self.cgroup_emptied(m).await;
        };
        if !self.refresh(m, &mut s).await? {
            return self.ended_whole(m).await;
        }
        self.kill_now(m, &mut s, self.run_as(m)).await
    }

    async fn delete(&self, r: &BackendRef) -> Result<(), BackendError> {
        let m = ref_member(r)?;
        let held = self.lock(m).await?;
        self.delete_held(m, Some(r), held).await
    }

    async fn delete_member(&self, m: &MemberId) -> Result<(), BackendError> {
        // A whole object (a `create` whose answer was lost) or a half object, by id: what the directory holds is
        // read under the same lock as the teardown, so a `create` that finishes meanwhile is not taken for a
        // foreign object.
        let held = self.lock(*m).await?;
        self.delete_held(*m, None, held).await
    }

    async fn observe(&self, r: &BackendRef) -> Result<Observed, BackendError> {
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
        let m = ref_member(r)?;
        let file = {
            let _held = self.lock(m).await?;
            let Some(file) = self.resolve(r)? else {
                return Ok(seen);
            };
            let Some(mut s) = self.read_state(m)? else {
                seen.state = ObservedState::Created;
                return Ok(seen);
            };
            if !self.refresh(m, &mut s).await? {
                seen.state = ObservedState::Exited { code: s.code };
                seen.ready_at = s.ready_at;
                seen.finished_at = s.finished_at;
                seen.writer_lost = s.writer_lost;
                seen.last_output = self.start_output(m, &s).await;
                return Ok(seen);
            }
            self.saw_alive(m);
            seen.ready_at = s.ready_at;
            file
        };
        seen.address = Some(SocketAddr::new(self.config.host, file.connect_port).to_string());
        seen.client_endpoints.spark_connect = self
            .config
            .advertised_host
            .as_ref()
            .map(|host| format!("{host}:{}", file.connect_port));
        // The probe runs without the lock; the state is read again under it before anything is written, so an
        // end another call recorded meanwhile is kept.
        let id = self
            .probe
            .probe(SocketAddr::new(self.config.host, file.admin_port), m)
            .await;
        let _held = self.lock(m).await?;
        let Some(mut s) = self.read_state(m)? else {
            seen.state = ObservedState::Absent;
            seen.address = None;
            seen.client_endpoints = ClientEndpoints::default();
            return Ok(seen);
        };
        // Alive with its writer gone: ended by that loss (`local/writer.rs`, "A writer gone").
        let ended = !self.refresh(m, &mut s).await? || self.end_if_writer_gone(m, &mut s).await?;
        if ended {
            seen.state = ObservedState::Exited { code: s.code };
            seen.address = None;
            seen.client_endpoints = ClientEndpoints::default();
            seen.ready_at = s.ready_at;
            seen.finished_at = s.finished_at;
            seen.writer_lost = s.writer_lost;
            seen.last_output = self.start_output(m, &s).await;
            return Ok(seen);
        }
        match id {
            Some(id) => {
                if s.ready_at.is_none() {
                    s.ready_at = Some(Timestamp::now());
                    self.write_state(m, &s)?;
                }
                seen.state = ObservedState::Running;
                seen.reported_member = id.member;
            }
            None => seen.state = ObservedState::Starting,
        }
        seen.ready_at = s.ready_at;
        Ok(seen)
    }

    async fn list(&self, owner: &InstallId) -> Result<Vec<(MemberId, BackendRef)>, BackendError> {
        Ok(self
            .members()?
            .into_iter()
            .filter(|(_, f)| f.install == owner.0)
            .map(|(m, f)| (m, f.reference()))
            .collect())
    }

    async fn update_trust(&self, r: &BackendRef, t: &TrustMaterial) -> Result<(), BackendError> {
        let _held = self.lock(ref_member(r)?).await?;
        let Some(file) = self.resolve(r)? else {
            return Err(BackendError::NotFound(ref_member(r)?));
        };
        let m = file.member;
        self.write_trust(m, file.run_as, t).await?;
        if let Some(mut s) = self.read_state(m)?
            && self.refresh(m, &mut s).await?
        {
            // The engine alone: its children (Python workers) have no handler, and `SIGHUP` would end them.
            self.signal_leader(m, &s, Signal::HUP).await?;
        }
        Ok(())
    }

    async fn renew_token(&self, r: &BackendRef, token: &MemberToken) -> Result<(), BackendError> {
        let _held = self.lock(ref_member(r)?).await?;
        let Some(file) = self.resolve(r)? else {
            return Err(BackendError::NotFound(ref_member(r)?));
        };
        let path = self.identity_dir(file.member, file.run_as).join(TOKEN_FILE);
        let mode = if self.users(file.run_as)?.is_some() {
            0o644
        } else {
            0o600
        };
        write_replace(&path, token.expose().as_bytes(), mode)
            .map_err(|e| unavailable(TOKEN_FILE, &e))
    }
}

/// Whether the log ring in `ring` has its writer's end mark (`local/writer.rs`): all the member's output is in it.
async fn ring_closed(ring: &Path) -> bool {
    let ring = ring.to_path_buf();
    tokio::task::spawn_blocking(move || {
        matches!(
            krishiv_platform_logring::reader::live_end(
                &ring,
                krishiv_platform_logring::RingKind::Log
            ),
            Ok(Some(_))
        )
    })
    .await
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    mod unit;
}
