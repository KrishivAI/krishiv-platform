// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `krishiv-collector` program: the collector of one member on `kubernetes`, a native sidecar of the member's
//! pod. It reads its settings from the environment, posts until SIGTERM, then posts what is left and ends.
//!
//! A sidecar is signalled after the member's own containers ended, so the file is whole by then. While ingest is
//! away the program keeps trying until the pod's grace period ends it; the buffer file keeps what was not accepted.

use std::path::PathBuf;
use std::time::Duration;

use tokio::runtime::Runtime;
use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::buffer::{Buffer, DEFAULT_CAPACITY};
use crate::post::{HttpError, HttpPost};
use crate::run::{Collector, DEFAULT_BATCH_LINES, RunError, Step};

/// The member this collector reads for.
pub const MEMBER_ID: &str = "KRISHIV_MEMBER_ID";
/// The folder of the collector's token; the token is in [`TOKEN_FILE`] in it.
pub const TOKEN_DIR: &str = "KRISHIV_COLLECTOR_TOKEN_DIR";
/// The engine's event file: the path its segments start with.
pub const EVENTS: &str = "KRISHIV_COLLECTOR_EVENTS";
/// The buffer file of lines not yet accepted, on a volume that outlives a restart of this container.
pub const BUFFER: &str = "KRISHIV_COLLECTOR_BUFFER";
/// The compute-internal listener, `https://host[:port]`.
pub const INGEST_URL: &str = "KRISHIV_COLLECTOR_INGEST_URL";
/// The PEM file of the certificate authority the listener's certificate chains to.
pub const CA_FILE: &str = "KRISHIV_COLLECTOR_CA_FILE";
/// The token's file name in [`TOKEN_DIR`].
pub const TOKEN_FILE: &str = "token";

/// How long an idle collector waits before it reads the event file again.
const POLL: Duration = Duration::from_millis(500);

/// Why the program ends before every line was accepted.
#[derive(Debug, thiserror::Error)]
pub enum SidecarError {
    /// A variable is not set, or set to nothing.
    #[error("{0} is not set")]
    Unset(&'static str),
    /// The address or the CA file.
    #[error(transparent)]
    Http(#[from] HttpError),
    /// The buffer file or the signal handler.
    #[error("{what}: {source}")]
    Io {
        /// What was being done.
        what: &'static str,
        /// The error.
        source: std::io::Error,
    },
    /// A file error, or ingest refused a batch for good.
    #[error(transparent)]
    Run(#[from] RunError),
}

/// The program's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// [`MEMBER_ID`].
    pub member_id: String,
    /// The token's file.
    pub token_file: PathBuf,
    /// [`EVENTS`].
    pub events: PathBuf,
    /// [`BUFFER`].
    pub buffer: PathBuf,
    /// [`INGEST_URL`].
    pub ingest_url: String,
    /// [`CA_FILE`].
    pub ca_file: PathBuf,
}

impl Settings {
    /// The settings in the variables `var` answers (the environment).
    ///
    /// # Errors
    /// [`SidecarError::Unset`] naming the first missing variable.
    pub fn read(var: impl Fn(&str) -> Option<String>) -> Result<Self, SidecarError> {
        let get = |name: &'static str| {
            var(name)
                .filter(|v| !v.is_empty())
                .ok_or(SidecarError::Unset(name))
        };
        Ok(Self {
            member_id: get(MEMBER_ID)?,
            token_file: PathBuf::from(get(TOKEN_DIR)?).join(TOKEN_FILE),
            events: get(EVENTS)?.into(),
            buffer: get(BUFFER)?.into(),
            ingest_url: get(INGEST_URL)?,
            ca_file: get(CA_FILE)?.into(),
        })
    }
}

/// The runtime [`run`] takes. Posts use `Handle::block_on` outside the runtime, so a worker thread has to drive the
/// sockets and timers: on a current-thread runtime a post never completes.
///
/// # Errors
/// The runtime's build error.
pub fn runtime() -> std::io::Result<Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
}

/// Collects until SIGTERM or SIGINT, then until the final batch is accepted. `say` takes one line about the run
/// for the container's log.
///
/// # Errors
/// [`SidecarError`] when the program cannot start or go on.
pub fn run(settings: &Settings, runtime: &Runtime, say: &dyn Fn(&str)) -> Result<(), SidecarError> {
    let io = |what| move |source| SidecarError::Io { what, source };
    let (mut term, mut int) = {
        let _inside = runtime.enter();
        (
            signal(SignalKind::terminate()).map_err(io("signals"))?,
            signal(SignalKind::interrupt()).map_err(io("signals"))?,
        )
    };
    let post = HttpPost::new(
        &settings.ingest_url,
        &settings.ca_file,
        settings.token_file.clone(),
        runtime.handle().clone(),
    )?;
    let buffer = Buffer::open(settings.buffer.clone(), DEFAULT_CAPACITY).map_err(io("buffer"))?;
    let collector = Collector::new(settings.events.clone(), buffer, post, DEFAULT_BATCH_LINES);
    say(&format!("collecting for member {}", settings.member_id));
    drive(collector, say, |wait, stopping| {
        runtime.block_on(pause(wait, stopping, &mut term, &mut int))
    })
}

/// Waits `wait`; answers whether the program was told to stop. Once stopping, only the time counts.
async fn pause(wait: Duration, stopping: bool, term: &mut Signal, int: &mut Signal) -> bool {
    if stopping {
        tokio::time::sleep(wait).await;
        return true;
    }
    tokio::select! {
        () = tokio::time::sleep(wait) => false,
        _ = term.recv() => true,
        _ = int.recv() => true,
    }
}

/// Steps `collector` until the final batch is accepted. A posted batch is followed by `pause` of nothing, so a
/// stop is seen while the file is still being written.
fn drive(
    mut collector: Collector<HttpPost>,
    say: &dyn Fn(&str),
    mut pause: impl FnMut(Duration, bool) -> bool,
) -> Result<(), SidecarError> {
    let mut stopping = false;
    let mut away = false;
    loop {
        let now = now_us();
        let step = if stopping {
            collector.finish(now)
        } else {
            collector.step(now)
        };
        let step = match step {
            Ok(step) => step,
            // A restart would post the same lines and be refused again, so the program waits to be stopped: a
            // container that keeps restarting would mark the member's pod not ready. Ingest has marked the gap.
            Err(e @ RunError::Refused(_)) => {
                say(&e.to_string());
                while !stopping {
                    stopping = pause(POLL, false);
                }
                return Err(e.into());
            }
            Err(e) => return Err(e.into()),
        };
        let wait = match step {
            Step::Finished => return Ok(()),
            Step::Posted(_) => Duration::ZERO,
            Step::Idle => POLL,
            Step::Retry(delay) => delay,
        };
        // One line when ingest goes away and one when it is back, not one per attempt.
        if let Step::Retry(_) = step {
            if !away {
                say(collector
                    .post_ref()
                    .last_error()
                    .unwrap_or("ingest is away"));
                away = true;
            }
        } else if away && matches!(step, Step::Posted(_)) {
            say("ingest is back");
            away = false;
        }
        stopping = pause(wait, stopping) || stopping;
    }
}

/// Microseconds since the Unix epoch.
fn now_us() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX))
}
