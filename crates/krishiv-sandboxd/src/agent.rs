// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The agent: its life, the sandbox's state, and what the two channels may ask of it.
//!
//! The state goes one way: `Waiting` until the identity directory was written once, `Ready` while user code may run,
//! `Ended` after the sandbox's own command. A stop can come in any of them; from then on nothing is started, and the
//! agent exits when the stop was answered. After the deadline of a sandbox whose command had ended, the files it left can
//! still be read for a short time.
//!
//! Everything here runs on one thread. Only the deadline has its own (see [`crate::deadline`]), so that nothing the
//! agent does can hold it up.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use krishiv_sandbox_protocol::{
    AgentConfig, ChannelFrame as _, ControlReply, ControlRequest, Credential, DataReply,
    DataRequest, End, Endpoints, FileName, IdentityFile, Open, OpenData, PutIdentity, Refusal,
    RefusalCode, SandboxLimits, Sensitive, Status, UserState, VERSION,
};
use rustix::process::DumpableBehavior;
use sha2::{Digest as _, Sha256};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::Instant;

use crate::channel::{Reader, Writer, refusal};
use crate::deadline::{Deadline, now_ms};
use crate::listen::{Access, Caller, Connection, Listener};
use crate::processes::{self, Registry, Running};
use crate::record::Record;
use crate::{control, data, enter, files, note, trust};

/// How long a new connection has to send its first frame.
pub(crate) const FIRST_FRAME: Duration = Duration::from_secs(10);
/// How long the other side has to take the last frames.
pub(crate) const LAST_FRAMES: Duration = Duration::from_secs(10);
/// How long the agent reads on after its last frame, so that the caller gets it.
const LINGER: Duration = Duration::from_secs(2);
/// Connections that have not been answered yet, at most. Where user code runs as one of the peers (a sandbox without a
/// user of its own), it can hold all of them by saying nothing, [`FIRST_FRAME`] long each, and so keep the manager
/// out. The deadline does not depend on a connection, and a launcher's kill does not either.
const OPENING: usize = 64;
/// Operations of the data channel at the same time, at most.
const OPERATIONS: usize = 64;
/// What the user code has when the agent itself is told to end with `SIGTERM`.
const TERM_GRACE: Duration = Duration::from_secs(5);
/// How long a stop waits for the command's end to be recorded once everything is dead.
const RECORDED: Duration = Duration::from_secs(5);
/// How long the values of an ended command are waited for, by who asks for them and by a stop.
const VALUES: Duration = Duration::from_secs(5);

const LEFT: &str = "some processes do not end";
const TRUST: &str = "trust.pem";
const ENDPOINTS: &str = "endpoints.json";
/// The variables that point clients at [`TRUST`]: OpenSSL's, `requests`', Node's and gRPC's.
const TRUST_VARIABLES: [&str; 4] = [
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "GRPC_DEFAULT_SSL_ROOTS_FILE_PATH",
];
const VALUES_VARIABLE: &str = "KRISHIV_TASK_VALUES_FILE";
const PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// Runs the agent until a stop. Returns the exit code.
pub(crate) fn run(config: AgentConfig, exe: PathBuf) -> u8 {
    let registry = Arc::new(Registry::new(config.cgroup.clone()));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let served = match runtime {
        Ok(runtime) => runtime.block_on(serve(config, exe, Arc::clone(&registry))),
        Err(e) => Err(format!("the runtime cannot be started: {e}")),
    };
    match served {
        Ok(()) => 0,
        Err(e) => {
            // First of all: user code that still runs has no deadline and no manager any more.
            registry.close();
            let ended = registry.kill_all();
            note(format_args!("{e}"));
            if !ended {
                note(format_args!("{LEFT}"));
            }
            crate::NOT_RUN
        }
    }
}

async fn serve(config: AgentConfig, exe: PathBuf, registry: Arc<Registry>) -> Result<(), String> {
    let system = |what: &'static str| move |e: rustix::io::Errno| format!("{what}: {e}");
    // User code of the same user must not read the credential out of this process.
    rustix::process::set_dumpable_behavior(DumpableBehavior::NotDumpable)
        .map_err(system("the agent cannot protect its memory"))?;
    // A process whose parent ended becomes the agent's child, so that a stop finds it.
    rustix::process::set_child_subreaper(Some(rustix::process::getpid()))
        .map_err(system("the agent cannot become the parent of orphans"))?;

    let record = Arc::new(Record::new(&config)?);
    let deadline = Deadline::start(
        config.deadline_ms,
        Arc::clone(&registry),
        Arc::clone(&record),
    )
    .map_err(|e| format!("the deadline cannot be watched: {e}"))?;
    let mut term = signal(SignalKind::terminate()).map_err(|e| format!("SIGTERM: {e}"))?;
    let listener = Listener::bind(config.endpoint.clone()).await?;

    let agent = Arc::new(Agent::new(config, exe, registry, deadline, record));
    let opening = Arc::new(Semaphore::new(OPENING));
    let mut stops = agent.stops.subscribe();
    let mut reap = pin!(agent.registry.reap());
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(None) => {}
                Ok(Some(caller)) => {
                    // Too many at once: this one is closed unanswered, and the caller tries again.
                    if let Ok(permit) = Arc::clone(&opening).try_acquire_owned() {
                        tokio::spawn(connection(Arc::clone(&agent), caller, permit));
                    }
                }
                Err(e) => {
                    // Out of descriptors, most likely; it passes when a connection ends.
                    note(format_args!("accepting a connection: {e}"));
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            _ = term.recv() => {
                let pending = agent.pending_stop();
                let agent = Arc::clone(&agent);
                tokio::spawn(async move {
                    agent.stop(TERM_GRACE).await;
                    drop(pending);
                });
            }
            ended = &mut reap => {
                let e = ended.err().map_or_else(String::new, |e| e.to_string());
                return Err(format!("the ends of processes are no longer seen: {e}"));
            }
            _ = stops.wait_for(|s| s.done && s.pending == 0) => return Ok(()),
        }
    }
}

/// One connection, on the channel its first frame belongs to.
async fn connection(agent: Arc<Agent>, caller: Caller, opening: OwnedSemaphorePermit) {
    // One limit for both: a caller who is slow to show who they are has less time for the frame.
    let limit = Instant::now() + FIRST_FRAME;
    let Ok(Some(connection)) = tokio::time::timeout_at(limit, caller.open()).await else {
        return;
    };
    let Connection {
        read,
        write,
        access,
        lingers,
    } = connection;
    let mut reader = Reader::new(read);
    let (writer, mut written) = Writer::start(write);
    match tokio::time::timeout_at(limit, reader.kind()).await {
        Ok(Ok(kind)) if ControlRequest::KINDS.contains(&kind) => {
            if access.control {
                control::serve(&agent, &mut reader, writer, opening).await;
            } else {
                let reply = ControlReply::Refused(wrong_caller());
                let _ = writer.send(&reply).await;
                drop((writer, opening));
            }
        }
        Ok(Ok(kind)) if DataRequest::KINDS.contains(&kind) => {
            if access.data {
                data::serve(&agent, &mut reader, writer, opening, access).await;
            } else {
                let reply = DataReply::Refused(wrong_caller());
                let _ = writer.send(&reply).await;
                drop((writer, opening));
            }
        }
        _ => drop((writer, opening)),
    }
    if tokio::time::timeout(LAST_FRAMES, &mut written)
        .await
        .is_err()
    {
        written.abort();
    } else if lingers {
        let _ = tokio::time::timeout(LINGER, reader.drain()).await;
    }
}

fn wrong_caller() -> Refusal {
    refusal(
        RefusalCode::NotAllowed,
        "the caller's certificate does not open this channel",
    )
}

/// The credential the next control connection must show, as its hash.
#[derive(Clone, Copy)]
enum Held {
    Bootstrap([u8; 32]),
    Control([u8; 32]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Waiting,
    Ready,
    Ended { end: End, at_ms: i64 },
}

#[derive(Clone, Copy, Debug)]
struct State {
    phase: Phase,
    operations: u32,
    last_activity_ms: Option<i64>,
    /// Set by a stop: when what still runs is killed.
    stop_by: Option<Instant>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Stops {
    pending: u32,
    done: bool,
}

/// What is known about the sandbox.
pub(crate) struct Agent {
    config: AgentConfig,
    exe: PathBuf,
    /// The image's trust roots. User code gets them together with the platform's.
    store: String,
    registry: Arc<Registry>,
    deadline: Arc<Deadline>,
    record: Arc<Record>,
    held: Mutex<Held>,
    state: watch::Sender<State>,
    stops: watch::Sender<Stops>,
    /// One change of the identity directory at a time.
    identity: tokio::sync::Mutex<()>,
    /// What `endpoints.json` holds. `None` without the file.
    endpoints: Mutex<Option<Endpoints>>,
    /// What [`Self::values`] answers; `None` until they were read, which is after the command's end is known.
    values: watch::Sender<Option<Result<Vec<u8>, Refusal>>>,
    operations: Arc<Semaphore>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Agent {
    fn new(
        config: AgentConfig,
        exe: PathBuf,
        registry: Arc<Registry>,
        deadline: Arc<Deadline>,
        record: Arc<Record>,
    ) -> Self {
        Self {
            held: Mutex::new(Held::Bootstrap(hash(&config.bootstrap))),
            config,
            exe,
            store: trust::load(),
            registry,
            deadline,
            record,
            state: watch::Sender::new(State {
                phase: Phase::Waiting,
                operations: 0,
                last_activity_ms: None,
                stop_by: None,
            }),
            stops: watch::Sender::default(),
            identity: tokio::sync::Mutex::default(),
            endpoints: Mutex::default(),
            values: watch::Sender::default(),
            operations: Arc::new(Semaphore::new(OPERATIONS)),
        }
    }

    pub(crate) fn config(&self) -> &AgentConfig {
        &self.config
    }

    /// Checks the first frame of a control connection and answers the version to speak. The first valid one replaces
    /// the bootstrap credential for good. Every refusal reads the same: it does not say what was wrong.
    pub(crate) fn admit(&self, open: &Open) -> Result<u16, Refusal> {
        let refused = || {
            refusal(
                RefusalCode::NotAllowed,
                "the credential is not valid for this sandbox",
            )
        };
        let mut held = lock(&self.held);
        let (valid, next) = match (&open.credential, *held) {
            (Credential::Bootstrap { bootstrap, control }, Held::Bootstrap(expected)) => (
                same(&hash(bootstrap), &expected) && !control.expose().is_empty(),
                Held::Control(hash(control)),
            ),
            (Credential::Control(control), Held::Control(expected)) => {
                (same(&hash(control), &expected), *held)
            }
            _ => return Err(refused()),
        };
        if !valid || open.sandbox != self.config.sandbox {
            return Err(refused());
        }
        let version = version(open.version)?;
        *held = next;
        Ok(version)
    }

    /// Checks the first frame of a data connection and answers the version to speak. Who [`Access::proves`] must show
    /// the control credential. One that is shown must be right in any case.
    pub(crate) fn admit_data(&self, open: &OpenData, access: Access) -> Result<u16, Refusal> {
        let valid = match (&open.control, *lock(&self.held)) {
            (Some(control), Held::Control(expected)) => same(&hash(control), &expected),
            (Some(_), Held::Bootstrap(_)) => false,
            (None, _) => !access.proves,
        };
        if !valid || open.sandbox != self.config.sandbox {
            return Err(refusal(
                RefusalCode::NotAllowed,
                "the caller may not open this sandbox's data channel",
            ));
        }
        version(open.version)
    }

    pub(crate) fn set_deadline(&self, at_ms: i64) {
        self.deadline.set(at_ms);
    }

    /// `busy` is what keeps an idle sandbox from being stopped: a command or a file operation runs, or the sandbox's
    /// own command is its work (a task, and not a server that waits for requests).
    pub(crate) fn status(&self) -> Status {
        let state = *self.state.borrow();
        let works = self.config.command.as_ref().is_some_and(|c| c.is_work);
        let (user, end, ended_at_ms) = match state.phase {
            Phase::Waiting => (UserState::Waiting, None, None),
            Phase::Ready => (UserState::Ready, None, None),
            Phase::Ended { end, at_ms } => (UserState::Ended, Some(end), Some(at_ms)),
        };
        Status {
            state: user,
            end,
            ended_at_ms,
            busy: state.operations > 0 || (works && state.phase == Phase::Ready),
            last_activity_ms: state.last_activity_ms,
        }
    }

    /// The values the command left, as they were when it ended. They are read right after the end, and waited for here.
    pub(crate) async fn values(&self) -> Result<Vec<u8>, Refusal> {
        if self.config.values_file.is_none() || self.config.command.is_none() {
            return Err(refusal(
                RefusalCode::NotFound,
                "this sandbox keeps no values",
            ));
        }
        if !matches!(self.state.borrow().phase, Phase::Ended { .. }) {
            return Err(refusal(RefusalCode::NotReady, "the command has not ended"));
        }
        let mut values = self.values.subscribe();
        let read = values.wait_for(Option::is_some);
        let read = match tokio::time::timeout(VALUES, read).await {
            Ok(Ok(read)) => read.clone(),
            _ => None,
        };
        read.unwrap_or_else(|| {
            Err(refusal(
                RefusalCode::NotReady,
                "the values are still being read",
            ))
        })
    }

    /// Replaces files of the identity directory, and starts the command after the first time.
    pub(crate) async fn put_identity(self: &Arc<Self>, put: PutIdentity) -> Result<(), Refusal> {
        let _one = self.identity.lock().await;
        self.not_stopping()?;
        let first = self.state.borrow().phase == Phase::Waiting;
        let put = with_store(&self.store, put, first)?;
        let endpoints = endpoints_of(&put)?;
        let written = files::write_identity(self, put).await;
        if let Some(endpoints) = endpoints {
            *lock(&self.endpoints) = after_write(endpoints, written.is_ok());
        }
        written?;
        if first { self.start() } else { Ok(()) }
    }

    /// Starts the sandbox's own command, if it has one.
    fn start(self: &Arc<Self>) -> Result<(), Refusal> {
        let Some(command) = &self.config.command else {
            self.state.send_modify(|s| s.phase = Phase::Ready);
            return Ok(());
        };
        let mut process = self.user_command(&command.argv, &BTreeMap::new(), None)?;
        // Its output is the agent's: the launcher's log takes both.
        process.stdin(Stdio::null());
        let before = self.memory_kills();
        let (_, running) = self.spawn(&mut process, false)?;
        self.state.send_modify(|s| {
            s.phase = Phase::Ready;
            s.last_activity_ms = Some(now_ms());
        });
        let agent = Arc::clone(self);
        tokio::spawn(async move { agent.watch(running, before).await });
        Ok(())
    }

    /// Waits for the end of the command and records it, then reads the values it left: the end is known at once, however
    /// long the values take.
    async fn watch(self: Arc<Self>, mut running: Running, before: Option<u64>) {
        let end = match running.ended().await {
            Ok(status) => self.end(status, before),
            Err(_) => End::Unknown,
        };
        let at_ms = now_ms();
        if let Err(e) = self.record.send(end, at_ms) {
            note(format_args!("the record of the end was not sent: {e}"));
        }
        self.state
            .send_modify(|s| s.phase = Phase::Ended { end, at_ms });
        if let Some(file) = &self.config.values_file {
            let read = self.left_values(file).await;
            self.values.send_replace(Some(read));
        }
    }

    /// Reads the values the command left.
    async fn left_values(&self, file: &Path) -> Result<Vec<u8>, Refusal> {
        self.not_stopping()?;
        let read = files::values(self, file).await;
        if read.is_ok() || !self.registry.closed() {
            return read;
        }
        // The deadline passed and ended the helper, or refused it: files can be read again once all is ended.
        while self.registry.clearing() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if self.is_stopping() {
            return read;
        }
        files::values(self, file).await
    }

    /// How a process ended. `before` is [`Self::memory_kills`] from before its start.
    pub(crate) fn end(&self, status: ExitStatus, before: Option<u64>) -> End {
        use std::os::unix::process::ExitStatusExt as _;
        match (status.code(), status.signal()) {
            (Some(code), _) => End::Exited(code),
            (None, Some(9)) if self.memory_kills() > before => End::OutOfMemory,
            // Only the deadline closes the registry without a stop.
            (None, Some(9)) if self.registry.closed() && !self.is_stopping() => End::Deadline,
            (None, Some(signal)) => End::Signalled(signal),
            (None, None) => End::Unknown,
        }
    }

    /// How many processes of the sandbox the kernel has killed for memory, when the launcher gave it a cgroup.
    pub(crate) fn memory_kills(&self) -> Option<u64> {
        let file = self.config.cgroup.as_ref()?.join("memory.events");
        let text = std::fs::read_to_string(file).ok()?;
        text.lines()
            .find_map(|l| l.strip_prefix("oom_kill "))
            .and_then(|n| n.trim().parse().ok())
    }

    fn is_stopping(&self) -> bool {
        self.state.borrow().stop_by.is_some()
    }

    fn not_stopping(&self) -> Result<(), Refusal> {
        if self.is_stopping() {
            return Err(stopping());
        }
        Ok(())
    }

    /// Has a stop answered before the agent exits: it exits when a stop is over and no [`PendingStop`] is left.
    pub(crate) fn pending_stop(self: &Arc<Self>) -> PendingStop {
        self.stops.send_modify(|s| s.pending += 1);
        PendingStop(Arc::clone(self))
    }

    /// Ends everything: `SIGTERM`, then `SIGKILL` to what is left after `grace`. A second stop can only shorten it.
    pub(crate) async fn stop(&self, grace: Duration) {
        let by = Instant::now() + grace;
        self.state
            .send_modify(|s| s.stop_by = Some(s.stop_by.map_or(by, |old| old.min(by))));
        self.registry.close();
        processes::terminate_all();
        while processes::any()
            && self
                .state
                .borrow()
                .stop_by
                .is_some_and(|by| Instant::now() < by)
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let registry = Arc::clone(&self.registry);
        let ended = tokio::task::spawn_blocking(move || registry.kill_all()).await;
        if !matches!(ended, Ok(true)) {
            note(format_args!("{LEFT}"));
        }
        if self.config.command.is_some() {
            let mut state = self.state.subscribe();
            let recorded = state.wait_for(|s| s.phase != Phase::Ready);
            let _ = tokio::time::timeout(RECORDED, recorded).await;
        }
        let ended = matches!(self.state.borrow().phase, Phase::Ended { .. });
        if ended && self.config.values_file.is_some() {
            let mut values = self.values.subscribe();
            let _ = tokio::time::timeout(VALUES, values.wait_for(Option::is_some)).await;
        }
    }

    /// Takes a place for one operation of the data channel. It is given back when the returned value is dropped.
    /// `early` is an operation that may come before the identity.
    pub(crate) fn begin(self: &Arc<Self>, early: bool) -> Result<Operation, Refusal> {
        self.not_stopping()?;
        if !early && self.state.borrow().phase == Phase::Waiting {
            return Err(refusal(
                RefusalCode::NotReady,
                "the sandbox has no identity yet",
            ));
        }
        let Ok(permit) = Arc::clone(&self.operations).try_acquire_owned() else {
            return Err(refusal(
                RefusalCode::NotReady,
                "too many operations at once",
            ));
        };
        self.state.send_modify(|s| {
            s.operations += 1;
            s.last_activity_ms = Some(now_ms());
        });
        Ok(Operation {
            agent: Arc::clone(self),
            _permit: permit,
        })
    }

    /// A command as the user code runs: its limits, its variables, its folder. The variables for the trust file and,
    /// with an `endpoints.json`, for the endpoints are the platform's, whatever `env` and the sandbox's own say.
    pub(crate) fn user_command(
        &self,
        argv: &[String],
        env: &BTreeMap<String, String>,
        cwd: Option<&Path>,
    ) -> Result<Command, Refusal> {
        let mut limits = self.config.limits.clone();
        limits.read.push(self.config.identity_dir.clone());
        let cwd = cwd.unwrap_or(&self.config.home);
        let mut command = self.confined(argv, limits, cwd)?;
        command.env(variable("PATH"), PATH);
        command.env(variable("HOME"), &self.config.home);
        for (name, value) in self.config.env.iter().chain(env) {
            command.env(variable(name), value);
        }
        if let Some(file) = &self.config.values_file {
            command.env(variable(VALUES_VARIABLE), file);
        }
        for name in TRUST_VARIABLES {
            command.env(variable(name), self.config.identity_dir.join(TRUST));
        }
        if let Some(endpoints) = &*lock(&self.endpoints) {
            for (name, value) in endpoints.variables() {
                match value {
                    Some(value) => command.env(variable(name), value),
                    None => command.env_remove(variable(name)),
                };
            }
        }
        Ok(command)
    }

    /// A command behind [`crate::enter`], without any variable.
    pub(crate) fn confined<A: AsRef<std::ffi::OsStr>>(
        &self,
        argv: &[A],
        limits: SandboxLimits,
        cwd: &Path,
    ) -> Result<Command, Refusal> {
        let policy = enter::Policy {
            user: self.config.user,
            cwd: cwd.to_owned(),
            limits,
        };
        let policy = serde_json::to_string(&policy).map_err(|_| {
            refusal(
                RefusalCode::Internal,
                "a path of the sandbox's limits is not UTF-8",
            )
        })?;
        let mut command = Command::new(&self.exe);
        command.arg("enter").arg(policy).arg("--").args(argv);
        command.env_clear();
        Ok(command)
    }

    /// Starts a process. `reads` as in [`Registry::spawn`].
    pub(crate) fn spawn(
        &self,
        command: &mut Command,
        reads: bool,
    ) -> Result<(std::process::Child, Running), Refusal> {
        self.registry.spawn(command, reads).map_err(|e| {
            if self.registry.closed() {
                stopping()
            } else if e.kind() == std::io::ErrorKind::ArgumentListTooLong {
                refusal(
                    RefusalCode::Invalid,
                    "the command and its variables are too long",
                )
            } else {
                refusal(
                    RefusalCode::Internal,
                    format!("a process cannot be started: {e}"),
                )
            }
        })
    }
}

/// One stop that still has to answer. See [`Agent::pending_stop`].
pub(crate) struct PendingStop(Arc<Agent>);

impl Drop for PendingStop {
    fn drop(&mut self) {
        self.0.stops.send_modify(|s| {
            s.pending -= 1;
            s.done = true;
        });
    }
}

/// One operation of the data channel that counts as activity. See [`Agent::begin`].
pub(crate) struct Operation {
    agent: Arc<Agent>,
    _permit: OwnedSemaphorePermit,
}

impl Drop for Operation {
    fn drop(&mut self) {
        self.agent.state.send_modify(|s| {
            s.operations -= 1;
            s.last_activity_ms = Some(now_ms());
        });
    }
}

fn stopping() -> Refusal {
    refusal(RefusalCode::Stopping, "the sandbox is stopping")
}

fn variable(name: &str) -> OsString {
    format!("{}{name}", enter::VARIABLE).into()
}

/// The version to speak with a caller that speaks `theirs`.
pub(crate) fn version(theirs: u16) -> Result<u16, Refusal> {
    match theirs.min(VERSION) {
        0 => Err(refusal(
            RefusalCode::Invalid,
            "there is no protocol version 0",
        )),
        version => Ok(version),
    }
}

fn hash(secret: &Sensitive) -> [u8; 32] {
    Sha256::digest(secret.expose()).into()
}

/// Compares two hashes in a time that does not depend on them.
fn same(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0, |d, (a, b)| d | (a ^ b)) == 0
}

/// Puts the image's trust roots before the platform's in `trust.pem`, and has the file written at least once: user
/// code is pointed at this one file. Removing it leaves the image's roots.
fn with_store(store: &str, mut put: PutIdentity, first: bool) -> Result<PutIdentity, Refusal> {
    if put.files.iter().any(|f| put.remove.contains(&f.name)) {
        return Err(refusal(
            RefusalCode::Invalid,
            "a file is both written and removed",
        ));
    }
    let pushed = put.files.iter_mut().find(|f| f.name.as_str() == TRUST);
    let asked = put.remove.len();
    put.remove.retain(|r| r.as_str() != TRUST);
    if let Some(file) = pushed {
        file.content = Sensitive::new(format!("{store}\n{}", file.content.expose()));
    } else if first || put.remove.len() < asked {
        let name: FileName = TRUST
            .parse()
            .map_err(|_| refusal(RefusalCode::Internal, "the trust file has no valid name"))?;
        put.files.push(IdentityFile {
            name,
            content: Sensitive::new(store),
        });
    }
    Ok(put)
}

/// The endpoints after a write that would leave `asked`. A write that failed may have changed the file or not: then no
/// service has an address, which is better than an old one.
fn after_write(asked: Option<Endpoints>, written: bool) -> Option<Endpoints> {
    if written {
        asked
    } else {
        Some(Endpoints::default())
    }
}

/// What `put` makes of the endpoints: `None` when it leaves them, `Some(None)` when it removes the file.
fn endpoints_of(put: &PutIdentity) -> Result<Option<Option<Endpoints>>, Refusal> {
    // The last one: the files are written in order.
    let file = put.files.iter().rfind(|f| f.name.as_str() == ENDPOINTS);
    if let Some(file) = file {
        let endpoints = Endpoints::decode(file.content.expose())
            .map_err(|e| refusal(RefusalCode::Invalid, e.to_string()))?;
        return Ok(Some(Some(endpoints)));
    }
    let removed = put.remove.iter().any(|r| r.as_str() == ENDPOINTS);
    Ok(removed.then_some(None))
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "test code")]

    use super::*;

    fn put(files: &[(&str, &str)], remove: &[&str]) -> PutIdentity {
        PutIdentity {
            files: files
                .iter()
                .map(|(name, content)| IdentityFile {
                    name: name.parse().unwrap(),
                    content: Sensitive::new(*content),
                })
                .collect(),
            remove: remove.iter().map(|r| r.parse().unwrap()).collect(),
        }
    }

    /// The agent of a task that leaves values. Its command is not started.
    fn with_values() -> Agent {
        let config = AgentConfig {
            version: VERSION,
            sandbox: "a".into(),
            bootstrap: Sensitive::new("b"),
            endpoint: krishiv_sandbox_protocol::Endpoint::Unix {
                path: "/nowhere/agent.sock".into(),
                peers: Vec::new(),
            },
            identity_dir: "/nowhere/identity".into(),
            home: "/nowhere/home".into(),
            values_file: Some("/nowhere/home/values".into()),
            user: None,
            command: Some(krishiv_sandbox_protocol::SandboxCommand {
                argv: vec!["true".into()],
                is_work: true,
            }),
            env: BTreeMap::new(),
            deadline_ms: now_ms() + 3_600_000,
            limits: SandboxLimits {
                inet: false,
                read: Vec::new(),
                write: Vec::new(),
                landlock: krishiv_sandbox_protocol::Landlock::BestEffort,
            },
            helper: "/nowhere/helper".into(),
            cgroup: None,
            end_on_stdin: false,
            end_file: None,
            start_mark: None,
        };
        let registry = Arc::new(Registry::new(None));
        let record = Arc::new(Record::new(&config).unwrap());
        let deadline = Deadline::start(
            config.deadline_ms,
            Arc::clone(&registry),
            Arc::clone(&record),
        )
        .unwrap();
        Agent::new(config, "/nowhere/exe".into(), registry, deadline, record)
    }

    #[tokio::test(start_paused = true)]
    async fn the_end_is_known_while_the_values_are_read() {
        let agent = with_values();
        let code = |read: Result<Vec<u8>, Refusal>| read.map_err(|refused| refused.code);
        assert_eq!(code(agent.values().await), Err(RefusalCode::NotReady));
        let (end, at_ms) = (End::Exited(0), now_ms());
        agent
            .state
            .send_modify(|s| s.phase = Phase::Ended { end, at_ms });
        let status = agent.status();
        assert_eq!(
            (status.state, status.end, status.ended_at_ms, status.busy),
            (UserState::Ended, Some(end), Some(at_ms), false)
        );

        // Who asks for them too early waits, and for no longer than a while.
        let asked = Instant::now();
        assert_eq!(code(agent.values().await), Err(RefusalCode::NotReady));
        assert_eq!(asked.elapsed(), VALUES);
        let (values, ()) = tokio::join!(agent.values(), async {
            tokio::time::sleep(VALUES / 2).await;
            agent.values.send_replace(Some(Ok(b"1".to_vec())));
        });
        assert_eq!(code(values), Ok(b"1".to_vec()));
        assert_eq!(code(agent.values().await), Ok(b"1".to_vec()));
    }

    #[test]
    fn the_images_roots_are_always_in_the_trust_file() {
        let both = put(&[("trust.pem", "S\nP")], &[]);
        assert_eq!(
            with_store("S", put(&[("trust.pem", "P")], &[]), false),
            Ok(both)
        );
        let alone = put(&[("token", "t"), ("trust.pem", "S")], &[]);
        assert_eq!(
            with_store("S", put(&[("token", "t")], &[]), true),
            Ok(alone)
        );
        let removed = put(&[("trust.pem", "S")], &["token"]);
        let asked = put(&[], &["trust.pem", "token"]);
        assert_eq!(with_store("S", asked, false), Ok(removed));
        let untouched = put(&[("token", "t")], &[]);
        assert_eq!(with_store("S", untouched.clone(), false), Ok(untouched));
        assert!(with_store("S", put(&[("token", "t")], &["token"]), false).is_err());
    }

    #[test]
    fn a_failed_write_leaves_no_address() {
        assert_eq!(after_write(None, false), Some(Endpoints::default()));
        assert_eq!(after_write(None, true), None);
    }

    #[test]
    fn the_endpoints_change_only_with_their_file() {
        let none = r#"{"version":1,"endpoints":[]}"#;
        let written = endpoints_of(&put(&[("token", "t"), ("endpoints.json", none)], &[]));
        assert_eq!(written, Ok(Some(Some(Endpoints::default()))));
        assert_eq!(endpoints_of(&put(&[("token", "t")], &[])), Ok(None));
        assert_eq!(endpoints_of(&put(&[], &["endpoints.json"])), Ok(Some(None)));
        assert!(endpoints_of(&put(&[("endpoints.json", "{}")], &[])).is_err());
    }

    #[test]
    fn the_older_version_is_spoken() {
        assert_eq!(version(VERSION + 5), Ok(VERSION));
        assert!(version(0).is_err());
    }
}
