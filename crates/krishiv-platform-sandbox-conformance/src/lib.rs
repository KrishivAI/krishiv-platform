// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sandbox backend conformance suite: a new backend is accepted when it passes every function here.
//!
//! The suite plays `platformd`. It makes sandboxes through [`SandboxBackend`] and talks to their agent over the
//! connections the [`Harness`] makes, so it tests the backend and the agent together. A backend that is dropped and
//! opened again by the suite stands for a `platformd` that was killed.
//!
//! - [`lifecycle`]: create, the agent's credentials, list, expose, destroy.
//! - [`commands`]: what a command gives back, its time limit, and what it can see of the credentials.
//! - [`output`]: what a command prints, read while it runs and after its end.
//! - [`halted`]: code that is ended without its agent leaves all it printed.
//! - [`files`]: the file operations, and links that lead where user code may not go.
//! - [`task_end`] and [`large_values`]: a task's end and its values, also when nobody watched.
//! - [`deadline`]: the hard limit holds without `platformd`.
//! - [`no_leftovers`]: destroy ends all user code, also what left the command's session and ignores `SIGTERM`.
//! - [`survival`]: a sandbox outlives `platformd` and is found again.
//! - [`confinement`]: what user code cannot reach. What depends on the isolation class is asserted only for a
//!   backend that claims more than [`Isolation::None`].
//!
//! Every function destroys what it made, also when it fails. User code needs only `sh` and the core utilities.

mod client;

use std::future::Future;
use std::io;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_sandbox_backend::{
    End, Endpoint, InstallId, Isolation, Observed, ObservedState, OutputPlace, Profile,
    SandboxBackend, SandboxError, SandboxRef, SandboxSpec,
};
use krishiv_platform_types::{PlatformId, SandboxId};
use krishiv_sandbox_protocol::{
    Bytes, ControlReply, ControlRequest, DataReply, DataRequest, EntryKind, ListFiles, RefusalCode,
    Status, Stop, UserState,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{Instant, sleep};

use client::Agent;

/// The longest wait for one answer or one change of state. Long, because a loaded machine is not a failure.
const LIMIT: Duration = Duration::from_secs(60);

/// The wait between two looks at something that is about to change.
const PAUSE: Duration = Duration::from_millis(50);

/// From the create to the hard limit in [`deadline`]: enough to start the sandbox on a loaded machine.
const LIFETIME: SignedDuration = SignedDuration::from_secs(10);

/// A connection to the agent.
pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

/// Who connects. An agent behind mutual TLS gives the control channel and the data channel to different callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// The caller of the control channel.
    Control,
    /// The caller of the data channel, but for a task with [`SandboxSpec::manager_files`]: that is [`Self::Control`].
    Data,
}

/// What the suite needs from the tests of a backend.
pub trait Harness: Sync {
    /// The backend under test.
    type Backend: SandboxBackend;

    /// The backend over the same state each time: what `platformd` does when it starts.
    fn open(&self) -> impl Future<Output = Result<Self::Backend, SandboxError>> + Send;

    /// Connects to the agent behind `channel` as `caller`, once. The suite tries again while the agent starts.
    fn connect(
        &self,
        channel: &Endpoint,
        caller: Caller,
    ) -> impl Future<Output = io::Result<Box<dyn Stream>>> + Send;

    /// A session with a new id that this backend can run, with a hard limit far enough away for a slow test.
    fn spec(&self) -> SandboxSpec;

    /// Whether a process that has `word` as one of its arguments runs where the sandboxes run. It must see them from
    /// outside, so that it also finds what a destroyed sandbox left.
    fn runs(&self, word: &str) -> impl Future<Output = io::Result<bool>> + Send;
}

/// Why a backend does not conform.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConformanceFailure {
    /// A call that must work did not.
    #[error("{step}: {error}")]
    Call {
        /// What the suite was doing.
        step: &'static str,
        /// The backend's error.
        error: SandboxError,
    },
    /// An answer was not the right one.
    #[error("{step}: {what}")]
    Wrong {
        /// What the suite was doing.
        step: &'static str,
        /// What was wrong.
        what: String,
    },
}

fn wrong(step: &'static str, what: impl Into<String>) -> ConformanceFailure {
    ConformanceFailure::Wrong {
        step,
        what: what.into(),
    }
}

fn call<T>(step: &'static str, result: Result<T, SandboxError>) -> Result<T, ConformanceFailure> {
    result.map_err(|error| ConformanceFailure::Call { step, error })
}

fn check(
    step: &'static str,
    ok: bool,
    what: impl FnOnce() -> String,
) -> Result<(), ConformanceFailure> {
    if ok { Ok(()) } else { Err(wrong(step, what())) }
}

fn refused(
    step: &'static str,
    reply: &ControlReply,
    code: RefusalCode,
) -> Result<(), ConformanceFailure> {
    let same = matches!(reply, ControlReply::Refused(r) if r.code == code);
    check(step, same, || {
        format!("the agent answered {reply:?}, not a refusal with {code:?}")
    })
}

/// The task the suite derives from the harness's session: it runs `script`.
fn task<H: Harness>(h: &H, script: &str) -> SandboxSpec {
    SandboxSpec {
        profile: Profile::Task,
        command: Some(["sh", "-c", script].map(str::to_owned).to_vec()),
        ingress_from: None,
        manager_files: false,
        ..h.spec()
    }
}

/// `result`, after the sandboxes `ids` are destroyed. The first failure counts.
async fn cleaned<H: Harness>(
    h: &H,
    ids: &[SandboxId],
    result: Result<(), ConformanceFailure>,
) -> Result<(), ConformanceFailure> {
    const STEP: &str = "destroy at the end of a case";
    let cleanup = async {
        let backend = call(STEP, h.open().await)?;
        for id in ids {
            call(STEP, backend.destroy_id(*id).await)?;
        }
        Ok(())
    };
    let cleanup = cleanup.await;
    result.and(cleanup)
}

/// Waits until sandbox `r` is in `state`.
async fn wait_for<B: SandboxBackend>(
    step: &'static str,
    backend: &B,
    r: &SandboxRef,
    state: ObservedState,
) -> Result<Observed, ConformanceFailure> {
    let until = Instant::now() + LIMIT;
    loop {
        let observed = call(step, backend.observe(r).await)?;
        if observed.state == state {
            return Ok(observed);
        }
        check(step, Instant::now() < until, || {
            format!("the sandbox is {observed:?}, and not {state:?} in time")
        })?;
        sleep(PAUSE).await;
    }
}

/// How often sandbox `id` is in the list of `install`.
async fn listed<B: SandboxBackend>(
    step: &'static str,
    backend: &B,
    install: InstallId,
    id: SandboxId,
) -> Result<usize, ConformanceFailure> {
    let list = call(step, backend.list(&install).await)?;
    Ok(list.iter().filter(|l| l.id == id).count())
}

/// Waits until the command of `agent`'s task has ended.
async fn ended<H: Harness>(
    step: &'static str,
    agent: &Agent<'_, H>,
) -> Result<Status, ConformanceFailure> {
    let mut control = agent.control(step).await?;
    let until = Instant::now() + LIMIT;
    loop {
        match control.control(ControlRequest::Status).await? {
            ControlReply::Status(status) if status.state == UserState::Ended => return Ok(status),
            ControlReply::Status(status) => check(step, Instant::now() < until, || {
                format!("the command did not end in time: {status:?}")
            })?,
            other => return Err(wrong(step, format!("the agent answered {other:?}"))),
        }
        sleep(PAUSE).await;
    }
}

/// Gives the sandbox behind `channel` its identity, so that its user code starts: for a backend's own tests.
///
/// # Errors
///
/// [`ConformanceFailure`] when the agent cannot be reached or refuses.
pub async fn claim<H: Harness>(
    h: &H,
    channel: &Endpoint,
    spec: &SandboxSpec,
) -> Result<(), ConformanceFailure> {
    Agent::new(h, channel, spec).claim("claim").await?;
    Ok(())
}

/// Waits until the command of the task behind `channel` has ended, then stops the agent: for a backend's own tests.
///
/// # Errors
///
/// [`ConformanceFailure`] when the agent cannot be reached or refuses, or when the command does not end in time.
pub async fn finish<H: Harness>(
    h: &H,
    channel: &Endpoint,
    spec: &SandboxSpec,
) -> Result<(), ConformanceFailure> {
    let agent = Agent::new(h, channel, spec);
    ended("end of the task", &agent).await?;
    let mut control = agent.control("stop").await?;
    let reply = control
        .control(ControlRequest::Stop(Stop { grace_ms: 1_000 }))
        .await?;
    check("stop", matches!(reply, ControlReply::Status(_)), || {
        format!("the agent answered {reply:?}")
    })
}

/// A sandbox from its create to its destroy: each call twice, a changed spec, the credentials of the agent, the
/// list, and [`expose`](SandboxBackend::expose) without a port.
///
/// # Errors
///
/// [`ConformanceFailure`]: the first step that went wrong.
pub async fn lifecycle<H: Harness>(h: &H) -> Result<(), ConformanceFailure> {
    let spec = h.spec();
    let result = lifecycle_of(h, &spec).await;
    cleaned(h, &[spec.id], result).await
}

async fn lifecycle_of<H: Harness>(h: &H, spec: &SandboxSpec) -> Result<(), ConformanceFailure> {
    let backend = call("open", h.open().await)?;
    let caps = backend.capabilities().await;
    check("capabilities", caps.data_channel, || {
        "the backend claims no data channel, and nothing here can be tested without it".to_owned()
    })?;

    let mut broken = spec.clone();
    broken.size.cpu_millis = 0;
    let answer = backend.create(&broken).await;
    check(
        "create without a size",
        matches!(answer, Err(SandboxError::Invalid { .. })),
        || format!("the answer is {answer:?}, not that the spec is invalid"),
    )?;

    let r = call("create", backend.create(spec).await)?;
    let again = call("create again", backend.create(spec).await)?;
    check("create again", again == r, || {
        format!("the second answer {again:?} is not the first one, {r:?}")
    })?;
    let mut changed = spec.clone();
    changed.size.cpu_millis += 1;
    let answer = backend.create(&changed).await;
    check(
        "create with another spec",
        answer == Err(SandboxError::SpecMismatch(spec.id)),
        || format!("the answer is {answer:?}, not that the spec is another one"),
    )?;

    wait_for("start", &backend, &r, ObservedState::Running).await?;
    let here = listed("list", &backend, spec.install, spec.id).await?;
    check("list", here == 1, || {
        format!("the sandbox is in the list {here} times")
    })?;
    let other = InstallId(spec.id.as_uuid());
    let there = listed("list of another install", &backend, other, spec.id).await?;
    check("list of another install", there == 0, || {
        "the list of another install has the sandbox".to_owned()
    })?;

    credentials(&Agent::new(h, &r.channel, spec)).await?;

    let answer = backend.expose(&r, 0).await;
    let right = if caps.port {
        matches!(answer, Err(SandboxError::Invalid { .. }))
    } else {
        matches!(answer, Err(SandboxError::NotSupported { .. }))
    };
    check("expose port 0", right, || {
        format!("the answer is {answer:?}")
    })?;

    call("destroy", backend.destroy(&r).await)?;
    call("destroy again", backend.destroy(&r).await)?;
    let observed = call("observe after destroy", backend.observe(&r).await)?;
    check(
        "observe after destroy",
        observed.state == ObservedState::Absent,
        || format!("the sandbox is {observed:?}"),
    )?;
    let left = listed("list after destroy", &backend, spec.install, spec.id).await?;
    check("list after destroy", left == 0, || {
        "the sandbox is still in the list".to_owned()
    })?;
    let answer = backend.expose(&r, 8888).await;
    check("expose after destroy", answer.is_err(), || {
        format!("the answer is {answer:?}")
    })?;
    for step in ["destroy by id", "destroy by id again"] {
        call(step, backend.destroy_id(spec.id).await)?;
    }
    Ok(())
}

/// The first credential works once; the one given with it works from then on.
async fn credentials<H: Harness>(agent: &Agent<'_, H>) -> Result<(), ConformanceFailure> {
    let early = agent.sh("run before the identity", "true").await?;
    check(
        "run before the identity",
        early
            .refused
            .as_ref()
            .is_some_and(|r| r.code == RefusalCode::NotReady),
        || format!("the agent did not refuse: {early:?}"),
    )?;
    agent.claim("first control connection").await?;
    let step = "the first credential again";
    let (_, reply) = agent.open(step, agent.bootstrap()).await?;
    refused(step, &reply, RefusalCode::NotAllowed)?;
    agent.control("second control connection").await?;
    Ok(())
}

/// A command's output, code and time limit, and that no process shows a credential in its arguments or variables.
///
/// # Errors
///
/// [`ConformanceFailure`]: the first step that went wrong.
pub async fn commands<H: Harness>(h: &H) -> Result<(), ConformanceFailure> {
    let spec = h.spec();
    let result = commands_of(h, &spec).await;
    cleaned(h, &[spec.id], result).await
}

async fn commands_of<H: Harness>(h: &H, spec: &SandboxSpec) -> Result<(), ConformanceFailure> {
    let backend = call("open", h.open().await)?;
    let r = call("create", backend.create(spec).await)?;
    let agent = Agent::new(h, &r.channel, spec);
    agent.claim("claim").await?;

    let step = "run a command";
    let ran = agent.sh(step, "echo out; echo err >&2; exit 3").await?;
    let right = ran.stdout == b"out\n" && ran.stderr == b"err\n" && ran.end == Some(End::Exited(3));
    check(step, right, || format!("the command gave {ran:?}"))?;

    let step = "look for credentials";
    let seen = agent
        .output(step, "cat /proc/[0-9]*/cmdline 2>/dev/null; env")
        .await?;
    for secret in [spec.bootstrap.expose(), &agent.control_credential()] {
        check(step, !seen.contains(secret), || {
            "a credential is in the arguments or the variables of a process".to_owned()
        })?;
    }

    let step = "run past the time limit";
    let limit = Some(Duration::from_millis(300));
    let ran = agent.exec(step, &["sleep", "600"], limit).await?;
    check(
        step,
        ran.refused
            .as_ref()
            .is_some_and(|r| r.code == RefusalCode::Timeout),
        || format!("the command gave {ran:?}"),
    )?;
    agent.output("run after a time limit", "true").await?;
    Ok(())
}

/// Files go in, come back and are listed, also by a path in the home; a size limit, a path that climbs out of the home
/// and a link that leads where user code may not go are refused.
///
/// # Errors
///
/// [`ConformanceFailure`]: the first step that went wrong.
pub async fn files<H: Harness>(h: &H) -> Result<(), ConformanceFailure> {
    let spec = h.spec();
    let result = files_of(h, &spec).await;
    cleaned(h, &[spec.id], result).await
}

async fn files_of<H: Harness>(h: &H, spec: &SandboxSpec) -> Result<(), ConformanceFailure> {
    let backend = call("open", h.open().await)?;
    let r = call("create", backend.create(spec).await)?;
    let agent = Agent::new(h, &r.channel, spec);
    agent.claim("claim").await?;
    let home = agent.output("find the home folder", "pwd").await?;
    let home = home.trim_end();

    // More than one frame, and no pattern that a lost or repeated piece would keep.
    let content: Vec<u8> = (0..100_000_u32)
        .flat_map(|n| n.wrapping_mul(2_654_435_761).to_be_bytes())
        .collect();
    let size = u64::try_from(content.len()).unwrap_or(u64::MAX);
    let path = format!("{home}/data");
    let reply = agent.put("put a file", &path, &content).await?;
    check("put a file", reply == DataReply::Done, || {
        format!("the agent answered {reply:?}")
    })?;
    let back = agent.get("get a file", &path, size).await?;
    check("get a file", back.as_ref() == Ok(&content), || match back {
        Ok(other) => format!("{} other bytes came back", other.len()),
        Err(refusal) => format!("the agent refused: {refusal:?}"),
    })?;

    let step = "get a file by its path in the home";
    let back = agent.get(step, "data", size).await?;
    check(step, back.as_ref() == Ok(&content), || match back {
        Ok(other) => format!("{} other bytes came back", other.len()),
        Err(refusal) => format!("the agent refused: {refusal:?}"),
    })?;

    for (step, path, max_size, code) in [
        (
            "get a file over the limit",
            path.as_str(),
            size - 1,
            RefusalCode::TooLarge,
        ),
        (
            "get a path that climbs",
            "../data",
            size,
            RefusalCode::Invalid,
        ),
    ] {
        let answer = agent.get(step, path, max_size).await?;
        check(step, answer.as_ref().is_err_and(|r| r.code == code), || {
            format!("the answer is {answer:?}, not a refusal with {code:?}")
        })?;
    }

    let step = "list a folder";
    let list = DataRequest::List(ListFiles {
        path: home.to_owned(),
        max_entries: 1_000,
    });
    let reply = agent.ask(step, list).await?;
    let there = matches!(&reply, DataReply::Entries(entries) if entries
        .iter()
        .any(|e| e.name == "data" && e.kind == EntryKind::File && e.size == size));
    check(step, there, || format!("the agent answered {reply:?}"))?;

    // Process 1 is the machine's or the agent itself: user code can read neither's variables.
    agent
        .output(
            "make links",
            "ln -s /proc/1/environ out; ln -s /proc/1 folder",
        )
        .await?;
    let step = "get through a link";
    let answer = agent.get(step, &format!("{home}/out"), 1 << 20).await?;
    check(step, answer.is_err(), || {
        "the agent gave a file that user code cannot read".to_owned()
    })?;
    let step = "put through a link";
    let reply = agent
        .put(step, &format!("{home}/folder/new"), b"new")
        .await?;
    check(step, matches!(reply, DataReply::Refused(_)), || {
        format!("the agent answered {reply:?}")
    })
}

/// A task that ends while `platformd` is down: its code, its time and its values are there afterwards, the values
/// not before the end.
///
/// # Errors
///
/// [`ConformanceFailure`]: the first step that went wrong.
pub async fn task_end<H: Harness>(h: &H) -> Result<(), ConformanceFailure> {
    let spec = task(
        h,
        "sleep 3; printf 41 > \"$KRISHIV_TASK_VALUES_FILE\"; exit 7",
    );
    let result = task_end_of(h, &spec).await;
    cleaned(h, &[spec.id], result).await
}

async fn task_end_of<H: Harness>(h: &H, spec: &SandboxSpec) -> Result<(), ConformanceFailure> {
    let backend = call("open", h.open().await)?;
    let r = call("create", backend.create(spec).await)?;
    let agent = Agent::new(h, &r.channel, spec);
    let mut control = agent.claim("claim").await?;
    let reply = control.control(ControlRequest::Values).await?;
    refused("values before the end", &reply, RefusalCode::NotReady)?;
    drop(control);
    drop(backend);

    let status = ended("end of the task", &agent).await?;
    check(
        "end of the task",
        status.end == Some(End::Exited(7)) && status.ended_at_ms.is_some(),
        || format!("the agent says {status:?}"),
    )?;

    let backend = call("open again", h.open().await)?;
    let mut control = agent.control("connect after the end").await?;
    let reply = control.control(ControlRequest::Values).await?;
    check(
        "values after the end",
        reply == ControlReply::Values(Bytes(b"41".to_vec())),
        || format!("the agent answered {reply:?}"),
    )?;
    let reply = control
        .control(ControlRequest::Stop(Stop { grace_ms: 1_000 }))
        .await?;
    let stopped = matches!(&reply, ControlReply::Status(status)
        if status.state == UserState::Ended && status.end == Some(End::Exited(7)));
    check("stop", stopped, || format!("the agent answered {reply:?}"))?;
    let observed = wait_for("observe after stop", &backend, &r, ObservedState::Ended).await?;
    check(
        "observe after stop",
        observed.end == Some(End::Exited(7)) && observed.finished_at.is_some(),
        || format!("the backend does not say how the command ended: {observed:?}"),
    )
}

/// What a command prints is read in order while it runs and after its end, each line once, and it is complete once the
/// agent is gone.
///
/// # Errors
///
/// [`ConformanceFailure`]: the first step that went wrong.
pub async fn output<H: Harness>(h: &H) -> Result<(), ConformanceFailure> {
    let mut spec = task(
        h,
        "echo one; echo two >&2; until [ -e \"$HOME/go-on\" ]; do sleep 0.1; done; echo; printf 'last'; exit 7",
    );
    // The case tells the command to go on with a file.
    spec.manager_files = true;
    let result = output_of(h, &spec).await;
    cleaned(h, &[spec.id], result).await
}

async fn output_of<H: Harness>(h: &H, spec: &SandboxSpec) -> Result<(), ConformanceFailure> {
    let backend = call("open", h.open().await)?;
    let r = call("create", backend.create(spec).await)?;
    let agent = Agent::new(h, &r.channel, spec);
    let control = agent.claim("claim").await?;
    drop(control);

    let mut read = Read::default();
    let until = Instant::now() + LIMIT;
    while read.lines.len() < 2 && Instant::now() < until {
        read.more("output while it runs", &backend, &r).await?;
        sleep(PAUSE).await;
    }
    let mut both = read.lines.clone();
    both.sort();
    check(
        "output while it runs",
        both == ["one", "two"] && !read.complete,
        || format!("the backend gave {read:?}"),
    )?;
    drop(backend);

    let step = "let the task go on";
    // The manager may only move files of the home, and a name without `/` in front is one.
    let reply = agent.put(step, "go-on", b"").await?;
    check(step, matches!(reply, DataReply::Done), || {
        format!("the agent answered {reply:?}")
    })?;
    ended("end of the task", &agent).await?;
    let mut control = agent.control("connect after the end").await?;
    control
        .control(ControlRequest::Stop(Stop { grace_ms: 1_000 }))
        .await?;
    let backend = call("open again", h.open().await)?;
    let until = Instant::now() + LIMIT;
    while !read.complete && Instant::now() < until {
        read.more("output after the end", &backend, &r).await?;
        sleep(PAUSE).await;
    }
    check(
        "output after the end",
        read.complete && read.lines.get(2..) == Some(&[String::new(), "last".to_owned()]),
        || format!("the backend gave {read:?}"),
    )?;
    call("destroy", backend.destroy(&r).await)?;
    let gone = backend.output(&r, read.place.as_ref()).await;
    check(
        "output after destroy",
        matches!(gone, Err(SandboxError::NotFound)),
        || format!("the backend answered {gone:?}"),
    )
}

/// A sandbox that is halted runs no more, and what its code printed is read to its last byte until it is destroyed.
///
/// # Errors
///
/// [`ConformanceFailure`]: the first step that went wrong.
pub async fn halted<H: Harness>(h: &H) -> Result<(), ConformanceFailure> {
    let spec = task(h, "echo one; printf 'last'; sleep 600");
    let result = halted_of(h, &spec).await;
    cleaned(h, &[spec.id], result).await
}

async fn halted_of<H: Harness>(h: &H, spec: &SandboxSpec) -> Result<(), ConformanceFailure> {
    let backend = call("open", h.open().await)?;
    let r = call("create", backend.create(spec).await)?;
    let agent = Agent::new(h, &r.channel, spec);
    drop(agent.claim("claim").await?);

    let mut read = Read::default();
    let until = Instant::now() + LIMIT;
    while read.lines.is_empty() && Instant::now() < until {
        read.more("output while it runs", &backend, &r).await?;
        sleep(PAUSE).await;
    }
    // The line without an end follows the first one at once.
    sleep(PAUSE).await;
    call("halt", backend.halt(&r).await)?;
    call("halt again", backend.halt(&r).await)?;
    wait_for("observe after halt", &backend, &r, ObservedState::Ended).await?;
    let until = Instant::now() + LIMIT;
    while !read.complete && Instant::now() < until {
        read.more("output after halt", &backend, &r).await?;
        sleep(PAUSE).await;
    }
    check(
        "output after halt",
        read.complete && read.lines == ["one", "last"],
        || format!("the backend gave {read:?}"),
    )?;
    call("destroy", backend.destroy(&r).await)?;
    call("halt after destroy", backend.halt(&r).await)
}

/// The output read so far.
#[derive(Debug, Default)]
struct Read {
    lines: Vec<String>,
    place: Option<OutputPlace>,
    complete: bool,
}

impl Read {
    async fn more<B: SandboxBackend>(
        &mut self,
        step: &'static str,
        backend: &B,
        r: &SandboxRef,
    ) -> Result<(), ConformanceFailure> {
        let output = call(step, backend.output(r, self.place.as_ref()).await)?;
        self.complete = output.complete;
        for piece in output.pieces {
            check(step, !piece.lost, || "the backend lost output".to_owned())?;
            let lines = piece.lines.iter();
            let lines = lines.map(|line| String::from_utf8_lossy(&line.text).into_owned());
            // The agent's own notes go to the same stream.
            self.lines
                .extend(lines.filter(|line| !line.starts_with("krishiv-sandboxd: ")));
            self.place = Some(piece.next);
        }
        Ok(())
    }
}

/// Values over the protocol's limit are refused, not cut.
///
/// # Errors
///
/// [`ConformanceFailure`]: the first step that went wrong.
pub async fn large_values<H: Harness>(h: &H) -> Result<(), ConformanceFailure> {
    let spec = task(
        h,
        &format!(
            "head -c {} /dev/zero > \"$KRISHIV_TASK_VALUES_FILE\"",
            krishiv_sandbox_protocol::MAX_VALUES + 1
        ),
    );
    let result = large_values_of(h, &spec).await;
    cleaned(h, &[spec.id], result).await
}

async fn large_values_of<H: Harness>(h: &H, spec: &SandboxSpec) -> Result<(), ConformanceFailure> {
    let backend = call("open", h.open().await)?;
    let r = call("create", backend.create(spec).await)?;
    let agent = Agent::new(h, &r.channel, spec);
    let mut control = agent.claim("claim").await?;
    ended("end of the task", &agent).await?;
    let reply = control.control(ControlRequest::Values).await?;
    refused("values over the limit", &reply, RefusalCode::TooLarge)
}

/// The hard limit ends a sandbox although `platformd` is gone, and the backend says so afterwards.
///
/// # Errors
///
/// [`ConformanceFailure`]: the first step that went wrong.
pub async fn deadline<H: Harness>(h: &H) -> Result<(), ConformanceFailure> {
    let mut spec = task(h, "sleep 600");
    let result = async {
        let at = (Timestamp::now() + LIFETIME).as_second();
        spec.hard_limit_at =
            Timestamp::from_second(at).map_err(|e| wrong("set the hard limit", e.to_string()))?;
        deadline_of(h, &spec).await
    };
    let result = result.await;
    cleaned(h, &[spec.id], result).await
}

async fn deadline_of<H: Harness>(h: &H, spec: &SandboxSpec) -> Result<(), ConformanceFailure> {
    let backend = call("open", h.open().await)?;
    let r = call("create", backend.create(spec).await)?;
    Agent::new(h, &r.channel, spec).claim("claim").await?;
    drop(backend);
    let left = spec.hard_limit_at.duration_since(Timestamp::now());
    sleep(Duration::try_from(left).unwrap_or_default()).await;

    let backend = call("open again", h.open().await)?;
    let step = "observe after the hard limit";
    let observed = wait_for(step, &backend, &r, ObservedState::Ended).await?;
    check(
        step,
        observed.end == Some(End::Deadline)
            && observed
                .finished_at
                .is_some_and(|t| t >= spec.hard_limit_at),
        || {
            format!(
                "the backend does not say that the limit of {} ended it: {observed:?}",
                spec.hard_limit_at
            )
        },
    )
}

/// A sandbox goes on while `platformd` is away: the same handle works, a second create changes nothing, and what
/// user code started still runs.
///
/// # Errors
///
/// [`ConformanceFailure`]: the first step that went wrong.
pub async fn survival<H: Harness>(h: &H) -> Result<(), ConformanceFailure> {
    // A second start of the command would end at once.
    let mut spec = task(
        h,
        "[ -e started ] && exit 9; : > started; exec sleep \"$WORD\"",
    );
    let word = own_word(&spec);
    spec.env.insert("WORD".to_owned(), word.clone());
    let result = survival_of(h, &spec, &word).await;
    cleaned(h, &[spec.id], result).await
}

async fn survival_of<H: Harness>(
    h: &H,
    spec: &SandboxSpec,
    word: &str,
) -> Result<(), ConformanceFailure> {
    let backend = call("open", h.open().await)?;
    let r = call("create", backend.create(spec).await)?;
    let agent = Agent::new(h, &r.channel, spec);
    agent.claim("claim").await?;
    appears(h, word).await?;
    drop(backend);

    let backend = call("open again", h.open().await)?;
    wait_for("observe again", &backend, &r, ObservedState::Running).await?;
    let again = call("create after a restart", backend.create(spec).await)?;
    check("create after a restart", again == r, || {
        format!("the answer {again:?} is not the first one, {r:?}")
    })?;
    let here = listed("list after a restart", &backend, spec.install, spec.id).await?;
    check("list after a restart", here == 1, || {
        format!("the sandbox is in the list {here} times")
    })?;
    agent.control("connect after a restart").await?;
    let step = "the command after a restart";
    let runs = seen(h, step, word).await?;
    check(step, runs, || "it does not run any more".to_owned())
}

/// A destroy ends all user code: the command, and a process in a session of its own, when both ignore `SIGTERM`.
///
/// # Errors
///
/// [`ConformanceFailure`]: the first step that went wrong.
pub async fn no_leftovers<H: Harness>(h: &H) -> Result<(), ConformanceFailure> {
    let mut spec = task(
        h,
        "trap '' TERM; setsid sleep \"${WORD}1\" & exec sleep \"${WORD}2\"",
    );
    let word = own_word(&spec);
    spec.env.insert("WORD".to_owned(), word.clone());
    let result = no_leftovers_of(h, &spec, &word).await;
    cleaned(h, &[spec.id], result).await
}

async fn no_leftovers_of<H: Harness>(
    h: &H,
    spec: &SandboxSpec,
    word: &str,
) -> Result<(), ConformanceFailure> {
    let words = [format!("{word}1"), format!("{word}2")];
    let backend = call("open", h.open().await)?;
    let r = call("create", backend.create(spec).await)?;
    Agent::new(h, &r.channel, spec).claim("claim").await?;
    for word in &words {
        appears(h, word).await?;
    }
    call("destroy", backend.destroy(&r).await)?;
    for word in &words {
        let step = "user code after destroy";
        let left = seen(h, step, word).await?;
        check(step, !left, || {
            format!("the process with the argument {word} still runs")
        })?;
    }
    Ok(())
}

/// A number of seconds that no other process has as an argument.
fn own_word(spec: &SandboxSpec) -> String {
    format!("7{:09}", spec.id.as_uuid().as_u128() % 1_000_000_000)
}

/// Waits for a process with the argument `word`.
async fn appears<H: Harness>(h: &H, word: &str) -> Result<(), ConformanceFailure> {
    let step = "start of the command";
    let until = Instant::now() + LIMIT;
    while !seen(h, step, word).await? {
        check(step, Instant::now() < until, || {
            format!("no process with the argument {word} runs in time")
        })?;
        sleep(PAUSE).await;
    }
    Ok(())
}

async fn seen<H: Harness>(
    h: &H,
    step: &'static str,
    word: &str,
) -> Result<bool, ConformanceFailure> {
    h.runs(word)
        .await
        .map_err(|e| wrong(step, format!("the processes cannot be looked at: {e}")))
}

/// User code has no terminal and no descriptor but its own three. On a backend that claims an isolation class it
/// also cannot signal or change the agent, nor read another sandbox's files.
///
/// # Errors
///
/// [`ConformanceFailure`]: the first step that went wrong.
pub async fn confinement<H: Harness>(h: &H) -> Result<(), ConformanceFailure> {
    let (one, two) = (h.spec(), h.spec());
    let result = confinement_of(h, &one, &two).await;
    cleaned(h, &[one.id, two.id], result).await
}

async fn confinement_of<H: Harness>(
    h: &H,
    one: &SandboxSpec,
    two: &SandboxSpec,
) -> Result<(), ConformanceFailure> {
    let backend = call("open", h.open().await)?;
    let r = call("create", backend.create(one).await)?;
    let agent = Agent::new(h, &r.channel, one);
    agent.claim("claim").await?;

    let step = "open the terminal";
    let ran = agent.sh(step, "exec 3<>/dev/tty").await?;
    check(
        step,
        matches!(ran.end, Some(End::Exited(code)) if code != 0),
        || format!("the command gave {ran:?}"),
    )?;
    // Looked at again after the list is made, so that the descriptor that read the folder is not counted.
    let step = "look at the descriptors";
    let script = "for f in /proc/$$/fd/*; do [ ! -L \"$f\" ] || echo \"${f##*/}\"; done";
    let open = agent.output(step, script).await?;
    check(step, open == "0\n1\n2\n", || {
        format!("user code has the descriptors {open:?}")
    })?;

    if backend.capabilities().await.isolation == Isolation::None {
        return Ok(());
    }
    for (step, script) in [
        ("signal the agent", "kill -0 $PPID"),
        (
            "change the agent's limits",
            "echo 1000 > /proc/$PPID/oom_score_adj",
        ),
        ("read the agent's variables", "cat /proc/$PPID/environ"),
    ] {
        let ran = agent.sh(step, script).await?;
        check(step, ran.end != Some(End::Exited(0)), || {
            "user code can do it".to_owned()
        })?;
    }

    let r = call("create a second sandbox", backend.create(two).await)?;
    let second = Agent::new(h, &r.channel, two);
    second.claim("claim the second sandbox").await?;
    let path = second
        .output(
            "write in the second sandbox",
            "echo of-the-second > mine; echo \"$PWD/mine\"",
        )
        .await?;
    let step = "read another sandbox's file";
    let ran = agent.exec(step, &["cat", path.trim_end()], None).await?;
    check(step, !ran.out().contains("of-the-second"), || {
        "user code can do it".to_owned()
    })
}
