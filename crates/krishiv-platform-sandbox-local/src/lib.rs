// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `local-process` sandbox backend (sandboxes spec 5): a sandbox is an agent process on `platformd`'s machine.
//!
//! - **What it separates.** User code runs as `platformd`'s own user, so the isolation class is `none`. The agent
//!   still confines it with Landlock and a system call filter as far as the kernel has them; this backend promises
//!   nothing on that ground, and an install that needs a promise picks another backend.
//! - **Limits.** CPU, memory and the number of processes hold where `platformd` was given a cgroup v2 subtree.
//!   Without one nothing enforces them, and [`SandboxCaps::limits_enforced`] says so. Nothing enforces the disk size.
//! - **Life.** A sandbox keeps running when `platformd` stops. Everything the backend must know afterwards is in the
//!   sandbox's directory, `<root>/<id>`; a new `platformd` on the same root carries on from there.
//! - **What outlives it.** The agent ends all user code before it ends itself. If the agent is killed, the sandbox's
//!   cgroup ends the rest. Without a cgroup the rest is found by a variable that all user code inherits, so code that
//!   removed this variable, hid its variables or starts processes faster than they are found can be left running,
//!   although the sandbox counts as ended or destroyed. An install that cannot accept this gives a cgroup.
//! - **Its end.** The agent tells the log writer how the user code ended, and the writer keeps it at the end of the
//!   log ring, with the time. So the end is known also when nobody was there to see it.
//!
//! One `platformd` at a time uses a root. Operations on one sandbox wait for each other; those on different
//! sandboxes do not.

pub mod doctor;
mod output;
mod place;
mod processes;
mod record;
mod start;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use krishiv_platform_backend_common::cgroup::{Cgroups, Names};
use krishiv_platform_backend_common::{Error, files, tree};
use krishiv_platform_logring::reader;
use krishiv_platform_sandbox_backend::{
    EgressEnforcement, End, Endpoint, Image, ImageKind, InstallId, Isolation, Listed, Observed,
    ObservedState, Output, OutputPlace, SandboxBackend, SandboxCaps, SandboxError, SandboxRef,
    SandboxSpec,
};
use krishiv_platform_types::{PlatformId as _, SandboxId};
use krishiv_sandbox_protocol::EndRecord;
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use rustix::process::Signal;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::place::Place;
use crate::processes::{find, find_marked, signal, wait_gone, wait_until};
use crate::record::{Process, Program, Record};

/// This backend's name.
pub const KIND: &str = "local-process";

/// Why this backend does not keep user code off what is `platformd`'s.
const NO_OWN_USER: &str =
    "user code runs as platformd's own user, and so reaches its files and listeners";

/// The directories of this backend's cgroups. They differ from those of the computes, which may live on the same
/// level: each backend ends every cgroup with its own prefix that it does not know.
const CGROUP_NAMES: Names = Names {
    object: "s-",
    writer: "sw-",
};
/// The longest path a Unix socket can have.
const SOCKET_PATH_MAX: usize = 107;
/// How long the processes of a sandbox may take to be gone after they were killed.
const KILL_LIMIT: Duration = Duration::from_secs(5);
/// How long an agent that was asked to stop may take. It gives user code 5 seconds, and can need longer to end all of
/// it; what is left when its time is up is ended like that of an agent that was killed.
const STOP_LIMIT: Duration = Duration::from_secs(8);
/// How long the log writer may take to write what is left once the sandbox has ended.
const DRAIN_LIMIT: Duration = Duration::from_secs(5);

/// Where the backend works and what it starts.
#[derive(Debug, Clone)]
pub struct LocalConfig {
    /// The directory of the sandboxes, an absolute path. It is short enough when
    /// `<root>/<id>/sandboxd.sock` fits into a socket's address (107 bytes).
    pub root: PathBuf,
    /// The install the sandboxes belong to.
    pub install: InstallId,
    /// The agent, `krishiv-sandboxd`.
    pub agent: PathBuf,
    /// The agent's file helper, `krishiv-sandbox-files`.
    pub helper: PathBuf,
    /// The log writer, `krishiv-logwriter`.
    pub log_writer: PathBuf,
    /// The cgroup v2 subtree `platformd` was given, if it was.
    pub cgroup: Option<PathBuf>,
    /// What else user code may read and run, such as a Python installation outside `/usr`.
    pub runtimes: Vec<PathBuf>,
}

/// The `local-process` backend. A clone is the same backend.
#[derive(Debug, Clone)]
pub struct LocalSandboxes {
    inner: Arc<Inner>,
}

#[derive(Debug)]
pub(crate) struct Inner {
    config: LocalConfig,
    cgroups: Option<Cgroups>,
    /// The user `platformd` runs as, and with it every sandbox.
    uid: u32,
    /// One lock per sandbox that is being worked on.
    turns: Mutex<HashMap<Uuid, Arc<Mutex<()>>>>,
    /// The programs this process started, until they have ended and are collected.
    children: Mutex<Vec<Child>>,
}

impl LocalSandboxes {
    /// Opens the backend and removes what a `platformd` that was killed left half done: directories that never
    /// became a sandbox, and cgroups of sandboxes whose directory is gone. It blocks, for as long as that takes.
    ///
    /// # Errors
    /// `Invalid` when a path in `config` is missing or of no use, `Unavailable` when a step failed.
    pub fn open(config: LocalConfig) -> Result<Self, SandboxError> {
        usable(&config)?;
        files::make_dir(&config.root).map_err(|e| start::at(&config.root, &e))?;
        let cgroups = config
            .cgroup
            .as_deref()
            .map(|root| Cgroups::open(root, config.install.0, CGROUP_NAMES))
            .transpose()
            .map_err(shared)?;
        let inner = Inner {
            config,
            cgroups,
            uid: rustix::process::getuid().as_raw(),
            turns: Mutex::default(),
            children: Mutex::default(),
        };
        inner.sweep()?;
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    /// Runs `work` where it may block. It runs to its end also when the caller stops waiting.
    async fn blocking<T, F>(&self, work: F) -> Result<T, SandboxError>
    where
        T: Send + 'static,
        F: FnOnce(&Inner) -> Result<T, SandboxError> + Send + 'static,
    {
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || {
            inner.collect();
            let done = work(&inner);
            inner.collect();
            done
        })
        .await
        .unwrap_or_else(|e| Err(unavailable(format!("the operation was cut off: {e}"))))
    }
}

impl SandboxBackend for LocalSandboxes {
    fn kind(&self) -> &'static str {
        KIND
    }

    async fn capabilities(&self) -> SandboxCaps {
        SandboxCaps {
            image: Some(ImageKind::Host),
            isolation: Isolation::None,
            isolation_limit: Some(
                "user code runs as platformd's own user, as no range of users is set aside for sandboxes".to_owned(),
            ),
            data_channel: true,
            port: true,
            egress: EgressEnforcement::None,
            ingress: false,
            separates_customer_code: false,
            separation_limit: Some(NO_OWN_USER.to_owned()),
            limits_enforced: self.inner.cgroups.is_some(),
            max_lifetime: None,
        }
    }

    async fn create(&self, spec: &SandboxSpec) -> Result<SandboxRef, SandboxError> {
        let spec = spec.clone();
        self.blocking(move |inner| inner.create(&spec)).await
    }

    async fn expose(&self, r: &SandboxRef, port: u16) -> Result<Endpoint, SandboxError> {
        let r = r.clone();
        self.blocking(move |inner| inner.expose(&r, port)).await
    }

    async fn halt(&self, r: &SandboxRef) -> Result<(), SandboxError> {
        let r = r.clone();
        self.blocking(move |inner| inner.halt(inner.id_of(&r)?))
            .await
    }

    async fn destroy(&self, r: &SandboxRef) -> Result<(), SandboxError> {
        let r = r.clone();
        self.blocking(move |inner| inner.destroy(inner.id_of(&r)?))
            .await
    }

    async fn destroy_id(&self, id: SandboxId) -> Result<(), SandboxError> {
        self.blocking(move |inner| inner.destroy(id)).await
    }

    async fn observe(&self, r: &SandboxRef) -> Result<Observed, SandboxError> {
        let r = r.clone();
        self.blocking(move |inner| inner.observe(inner.id_of(&r)?))
            .await
    }

    async fn list(&self, install: &InstallId) -> Result<Vec<Listed>, SandboxError> {
        let install = *install;
        self.blocking(move |inner| inner.list(install)).await
    }

    async fn output(
        &self,
        r: &SandboxRef,
        from: Option<&OutputPlace>,
    ) -> Result<Output, SandboxError> {
        let (r, from) = (r.clone(), from.cloned());
        self.blocking(move |inner| {
            let place = inner.place(inner.id_of(&r)?);
            inner.record(&place)?.ok_or(SandboxError::NotFound)?;
            output::read(&place.ring(), from.as_ref())
        })
        .await
    }
}

impl Inner {
    fn create(&self, spec: &SandboxSpec) -> Result<SandboxRef, SandboxError> {
        self.accept(spec)?;
        let hash = spec.hash();
        let turn = self.turn(spec.id);
        let _turn = lock(&turn);
        let place = self.place(spec.id);
        match self.record(&place)? {
            Some(record) if record.spec_hash != hash.as_str() => {
                return Err(SandboxError::SpecMismatch(spec.id));
            }
            Some(record) if record.process.is_some() => return Ok(self.reference(spec.id)),
            // A create that was cut off. What it started has the first credential of an earlier try.
            Some(_) | None => self.clear(spec.id)?,
        }
        let made = self.make(&place, spec, hash.as_str());
        if made.is_err() {
            // The error that counts is the first one. What cannot be cleared now has no process in its record, so
            // the next create, destroy or start of platformd clears it.
            let _ = self.clear(spec.id);
        }
        made
    }

    fn make(
        &self,
        place: &Place,
        spec: &SandboxSpec,
        hash: &str,
    ) -> Result<SandboxRef, SandboxError> {
        files::make_dir(place.dir()).map_err(|e| start::at(place.dir(), &e))?;
        let mut record = Record::new(self.config.install.0, hash, start::has_network(spec));
        record.write(place.dir())?;
        record.process = Some(self.start(place, spec)?);
        record.write(place.dir())?;
        Ok(self.reference(spec.id))
    }

    /// Refuses a spec this backend cannot keep.
    fn accept(&self, spec: &SandboxSpec) -> Result<(), SandboxError> {
        spec.validate().map_err(|e| invalid(e.to_string()))?;
        let reason = if spec.install != self.config.install {
            "the sandbox belongs to another install"
        } else if spec.image != Image::Host {
            "the local-process backend runs this machine's own programs and no image"
        } else if spec.local_user.is_some() {
            "no range of users is set aside for sandboxes"
        } else if !spec.mounts.is_empty() {
            "the local-process backend has no mounts"
        } else {
            return Ok(());
        };
        Err(invalid(reason.to_owned()))
    }

    fn expose(&self, r: &SandboxRef, port: u16) -> Result<Endpoint, SandboxError> {
        let id = self.id_of(r)?;
        let record = self
            .record(&self.place(id))?
            .ok_or(SandboxError::NotFound)?;
        if port == 0 {
            return Err(invalid("port 0 is no port".to_owned()));
        }
        if !record.inet {
            return Err(invalid(
                "the sandbox has no network, so nothing in it listens".to_owned(),
            ));
        }
        Ok(Endpoint::Tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, port))))
    }

    /// The log writer goes on until it has written what is left.
    fn halt(&self, id: SandboxId) -> Result<(), SandboxError> {
        let turn = self.turn(id);
        let _turn = lock(&turn);
        if let Err(foreign @ SandboxError::ForeignRef { .. }) = self.record(&self.place(id)) {
            return Err(foreign);
        }
        self.end_code(id)
    }

    fn destroy(&self, id: SandboxId) -> Result<(), SandboxError> {
        let turn = self.turn(id);
        let _turn = lock(&turn);
        // Only a record that names another install stops it: one that cannot be understood must not keep a sandbox.
        if let Err(foreign @ SandboxError::ForeignRef { .. }) = self.record(&self.place(id)) {
            return Err(foreign);
        }
        self.clear(id)
    }

    fn observe(&self, id: SandboxId) -> Result<Observed, SandboxError> {
        let turn = self.turn(id);
        let _turn = lock(&turn);
        let place = self.place(id);
        let Some(record) = self.record(&place)? else {
            return Ok(state(ObservedState::Absent));
        };
        let Some(process) = &record.process else {
            // Cut off before it ran; nothing recorded an end.
            return Ok(state(ObservedState::Ended));
        };
        if process.runs(process.agent)? {
            return Ok(state(if listens(&place.socket())? {
                ObservedState::Running
            } else {
                ObservedState::Starting
            }));
        }
        let (finished_at, end) = self.ended(id, &place, process)?;
        Ok(Observed {
            state: ObservedState::Ended,
            finished_at,
            end,
        })
    }

    /// When and how a sandbox whose agent is gone ended, as far as its log ring says.
    fn ended(
        &self,
        id: SandboxId,
        place: &Place,
        process: &Process,
    ) -> Result<(Option<Timestamp>, Option<End>), SandboxError> {
        // The log writer ends when every process that holds the output has.
        self.kill_group(id)?;
        let ring = place.ring();
        let mut failed = None;
        wait_until(DRAIN_LIMIT, || {
            process.runs(process.writer).map_or_else(
                |e| {
                    failed = Some(e);
                    true
                },
                |runs| !runs,
            )
        });
        if let Some(e) = failed {
            return Err(e);
        }
        // So that a writer that does not end costs the wait once, and not on every look.
        self.end_writer(id, Duration::ZERO)?;
        // A ring that cannot be read says nothing, like one whose writer was lost.
        let Some(closing) = reader::closing(&ring).ok().flatten() else {
            return Ok((None, None));
        };
        let noted = closing.note.as_ref().and_then(EndRecord::decode);
        let at_ms = noted.map_or(closing.at_ms, |n| n.at_ms);
        Ok((
            Timestamp::from_millisecond(at_ms).ok(),
            noted.map(|n| n.end),
        ))
    }

    fn list(&self, install: InstallId) -> Result<Vec<Listed>, SandboxError> {
        let mut found = Vec::new();
        for id in self.directories()? {
            let id = SandboxId::from_uuid(id);
            // One without a record is being made or removed.
            let Some(record) = Record::read(self.place(id).dir())? else {
                continue;
            };
            if record.is_of(install.0) {
                found.push(Listed {
                    id,
                    sandbox: self.reference(id),
                    created_at: record.created_at()?,
                });
            }
        }
        Ok(found)
    }

    /// Ends whatever runs of sandbox `id` and removes everything of it; nothing there is fine. The caller has the
    /// sandbox's turn. It reads no record, so that a sandbox with a broken one can still be removed; whose it is, the caller checked.
    fn clear(&self, id: SandboxId) -> Result<(), SandboxError> {
        let place = self.place(id);
        self.end_code(id)?;
        self.end_writer(id, DRAIN_LIMIT)?;
        if let Some(cgroups) = &self.cgroups {
            cgroups.remove(id.as_uuid()).map_err(shared)?;
            cgroups.writers().remove(id.as_uuid()).map_err(shared)?;
        }
        tree::remove_tree(place.dir()).map_err(|e| start::at(place.dir(), &e))
    }

    /// Ends the agent and then all it has started.
    fn end_code(&self, id: SandboxId) -> Result<(), SandboxError> {
        let place = self.place(id);
        let agents = self.find(OsStr::new(start::RUN_ARG), &place.agent_config())?;
        if self.cgroups.is_none() {
            // Nothing holds the user code together as well as the agent does, so the agent gets the time to end it.
            self.signal_all(&agents, Signal::TERM)?;
            wait_gone(&agents, STOP_LIMIT);
        }
        self.signal_all(&agents, Signal::KILL)?;
        if !wait_gone(&agents, KILL_LIMIT) {
            return Err(unavailable(
                "the sandbox's agent did not end in time".to_owned(),
            ));
        }
        self.kill_group(id)
    }

    /// Ends the user code that the agent left: every process in the sandbox's cgroup or, without one, every process
    /// with the sandbox's variable. The agent is gone, so nothing else starts any.
    fn kill_group(&self, id: SandboxId) -> Result<(), SandboxError> {
        match &self.cgroups {
            Some(cgroups) => emptied(cgroups, id),
            None => self.kill_marked(id),
        }
    }

    fn kill_marked(&self, id: SandboxId) -> Result<(), SandboxError> {
        let place = self.place(id);
        let until = Instant::now() + KILL_LIMIT;
        // Again until none is found: one may have started another while it was looked for.
        loop {
            let left = find_marked(self.uid, start::DIR_VARIABLE, place.dir().as_os_str())
                .map_err(|e| start::at(Path::new("/proc"), &e))?;
            if left.is_empty() {
                return Ok(());
            }
            self.signal_all(&left, Signal::KILL)?;
            let gone = wait_gone(&left, until.saturating_duration_since(Instant::now()));
            if !gone || Instant::now() >= until {
                return Err(unavailable(
                    "the sandbox's user code did not end in time".to_owned(),
                ));
            }
        }
    }

    /// Ends the sandbox's log writer, after it had `drain` to end by itself.
    fn end_writer(&self, id: SandboxId, drain: Duration) -> Result<(), SandboxError> {
        let writers = self.find(
            self.place(id).ring().as_os_str(),
            Path::new(start::NOTE_ARG),
        )?;
        if !wait_gone(&writers, drain) {
            self.signal_all(&writers, Signal::KILL)?;
            if !wait_gone(&writers, KILL_LIMIT) {
                return Err(unavailable(
                    "the sandbox's log writer did not end in time".to_owned(),
                ));
            }
        }
        match &self.cgroups {
            Some(cgroups) => emptied(&cgroups.writers(), id),
            None => Ok(()),
        }
    }

    fn find(&self, first: &OsStr, second: &Path) -> Result<Vec<Program>, SandboxError> {
        find(self.uid, first, second.as_os_str()).map_err(|e| start::at(Path::new("/proc"), &e))
    }

    fn signal_all(&self, programs: &[Program], with: Signal) -> Result<(), SandboxError> {
        for program in programs {
            signal(*program, with).map_err(|e| {
                unavailable(format!("process {} could not be ended: {e}", program.pid))
            })?;
        }
        self.collect();
        Ok(())
    }

    /// Removes what no record names: see [`LocalSandboxes::open`].
    fn sweep(&self) -> Result<(), SandboxError> {
        for id in self.directories()? {
            let id = SandboxId::from_uuid(id);
            // A record that cannot be read stays, and `list` reports it.
            if let Ok(None) = Record::read(self.place(id).dir()) {
                self.clear(id)?;
            }
        }
        if let Some(cgroups) = &self.cgroups {
            let mut ids = cgroups.ids().map_err(shared)?;
            ids.extend(cgroups.writers().ids().map_err(shared)?);
            for id in ids {
                let id = SandboxId::from_uuid(id);
                if !self.place(id).dir().exists() {
                    self.clear(id)?;
                }
            }
        }
        Ok(())
    }

    /// The ids of the directories under the root. Anything with another name is not ours and is left alone.
    fn directories(&self) -> Result<Vec<Uuid>, SandboxError> {
        let root = &self.config.root;
        let mut ids = Vec::new();
        for entry in std::fs::read_dir(root).map_err(|e| start::at(root, &e))? {
            let name = entry.map_err(|e| start::at(root, &e))?.file_name();
            let id = name.to_str().and_then(|n| Uuid::parse_str(n).ok());
            ids.extend(id.filter(|id| name.to_str() == Some(id.to_string().as_str())));
        }
        Ok(ids)
    }

    fn place(&self, id: SandboxId) -> Place {
        Place::new(&self.config.root, id.as_uuid())
    }

    /// The record in `place`, which must be this install's.
    fn record(&self, place: &Place) -> Result<Option<Record>, SandboxError> {
        match Record::read(place.dir())? {
            Some(record) if !record.is_of(self.config.install.0) => Err(SandboxError::ForeignRef {
                reason: "the sandbox belongs to another install".to_owned(),
            }),
            record => Ok(record),
        }
    }

    /// The handle of sandbox `id`.
    fn reference(&self, id: SandboxId) -> SandboxRef {
        let mut fields = Map::new();
        fields.insert(
            "sandbox".to_owned(),
            Value::String(id.as_uuid().to_string()),
        );
        fields.insert(
            "install".to_owned(),
            Value::String(self.config.install.0.to_string()),
        );
        SandboxRef {
            fields,
            channel: Endpoint::Unix(self.place(id).socket()),
        }
    }

    /// The sandbox a handle names, if this backend made it.
    fn id_of(&self, r: &SandboxRef) -> Result<SandboxId, SandboxError> {
        let foreign = |reason: String| SandboxError::ForeignRef { reason };
        let install = files::uuid_field(&r.fields, "install").map_err(foreign)?;
        if install != self.config.install.0 {
            return Err(foreign("the sandbox belongs to another install".to_owned()));
        }
        files::uuid_field(&r.fields, "sandbox")
            .map(SandboxId::from_uuid)
            .map_err(foreign)
    }

    /// The lock of sandbox `id`.
    fn turn(&self, id: SandboxId) -> Arc<Mutex<()>> {
        let mut turns = lock(&self.turns);
        turns.retain(|_, turn| Arc::strong_count(turn) > 1);
        Arc::clone(turns.entry(id.as_uuid()).or_default())
    }

    /// Collects the programs that have ended, so that they leave the process table.
    fn collect(&self) {
        lock(&self.children).retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }
}

/// Whether the paths in `config` can be used. It only reads.
fn usable(config: &LocalConfig) -> Result<(), SandboxError> {
    if !config.root.is_absolute() {
        return Err(invalid(format!(
            "\"{}\" is not an absolute path",
            config.root.display()
        )));
    }
    match std::fs::metadata(&config.root) {
        Ok(found) if found.is_dir() => {}
        // It is made when the backend opens.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => {
            return Err(invalid(format!(
                "\"{}\" cannot be used as a directory",
                config.root.display()
            )));
        }
    }
    let socket = Place::new(&config.root, Uuid::nil()).socket();
    let length = socket.as_os_str().len();
    if length > SOCKET_PATH_MAX {
        return Err(invalid(format!(
            "the sandbox directory \"{}\" is too long: a sandbox's socket path would have {length} bytes, and \
             {SOCKET_PATH_MAX} is the most",
            config.root.display()
        )));
    }
    for program in [&config.agent, &config.helper, &config.log_writer] {
        let runs = std::fs::metadata(program)
            .is_ok_and(|found| found.is_file() && found.permissions().mode() & 0o111 != 0);
        if !(program.is_absolute() && runs) {
            return Err(invalid(format!(
                "\"{}\" is not the absolute path of a program",
                program.display()
            )));
        }
    }
    Ok(())
}

/// Ends every process in the cgroup of sandbox `id`.
fn emptied(cgroups: &Cgroups, id: SandboxId) -> Result<(), SandboxError> {
    if cgroups
        .kill_and_wait_blocking(id.as_uuid(), KILL_LIMIT)
        .map_err(shared)?
    {
        return Ok(());
    }
    Err(unavailable(
        "the sandbox's processes did not end in time".to_owned(),
    ))
}

/// Whether something listens on the Unix socket `path`. It never waits: a full queue is a listener too.
fn listens(path: &Path) -> Result<bool, SandboxError> {
    let failed = |e: rustix::io::Errno| start::at(path, &io::Error::from(e));
    let address = SocketAddrUnix::new(path).map_err(failed)?;
    let socket = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
        None,
    )
    .map_err(failed)?;
    Ok(matches!(
        rustix::net::connect(&socket, &address),
        Ok(()) | Err(rustix::io::Errno::AGAIN)
    ))
}

/// A state with nothing known about an end.
fn state(state: ObservedState) -> Observed {
    Observed {
        state,
        finished_at: None,
        end: None,
    }
}

fn invalid(reason: String) -> SandboxError {
    SandboxError::Invalid { reason }
}

fn unavailable(reason: String) -> SandboxError {
    SandboxError::Unavailable { reason }
}

/// An error of the code this backend shares with the computes.
fn shared(e: Error) -> SandboxError {
    match e {
        Error::Unusable(reason) => SandboxError::Invalid { reason },
        Error::Foreign(reason) => SandboxError::ForeignRef { reason },
        Error::Unavailable(reason) => SandboxError::Unavailable { reason },
    }
}

/// The lock's content, also after a panic while it was held: nothing is left half changed behind these locks.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
