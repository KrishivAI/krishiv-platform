// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The one-machine collector task (`computes.md` "compute-internal tokens"): on `local` and `docker` the
//! collector is a task of `platformd`, not a sidecar, so it holds no token and posts in process. This module
//! drives one member's [`Collector`]: [`Collector::step`] until the member stops, then [`Collector::finish`]
//! until the final batch is accepted.
//!
//! - Each step reads files, so it runs on the blocking pool; the task itself only waits.
//! - [`Step::Posted`] steps again at once, [`Step::Idle`] waits the poll interval, [`Step::Retry`] the backoff's
//!   delay. A stop signal ends an idle or retry wait early.
//! - After the stop the task posts everything left, retrying as long as ingest is away: nothing is dropped. If
//!   `platformd` itself shuts down meanwhile, the task is aborted; the buffer file keeps what was not accepted and
//!   the next collector of the member resumes from it.
//! - A batch refused for good or a file error ends the task with the error; the caller marks the member.

use std::time::Duration;

use krishiv_platform_collector::run::{Collector, Post, RunError, Step};
use tokio::sync::watch;

/// How long an idle collector waits before it reads the event file again.
pub const DEFAULT_POLL: Duration = Duration::from_millis(500);

/// Why the task ended without the final batch accepted.
#[derive(Debug, thiserror::Error)]
pub enum TaskError {
    /// A file error, or ingest refused a batch for good.
    #[error(transparent)]
    Run(#[from] RunError),
    /// A step panicked on the blocking pool; the collector is lost (its buffer file is not).
    #[error("collector step panicked: {0}")]
    Panicked(String),
}

/// Drives `collector` until the final batch is accepted, then gives it back (its counts and acked position).
///
/// `stop` turns `true` when the member stops; a dropped sender counts as a stop. `poll` is the idle wait.
///
/// # Errors
/// [`TaskError`] when a step fails or panics.
pub async fn run<P>(
    mut collector: Collector<P>,
    poll: Duration,
    mut stop: watch::Receiver<bool>,
) -> Result<Collector<P>, TaskError>
where
    P: Post + Send + 'static,
{
    let mut stopping = false;
    loop {
        stopping = stopping || stop_seen(&stop);
        let (back, step) = step_blocking(collector, stopping).await?;
        collector = back;
        let wait = match step? {
            Step::Finished => return Ok(collector),
            Step::Posted(_) => continue,
            Step::Idle => poll,
            Step::Retry(delay) => delay,
        };
        if stopping {
            tokio::time::sleep(wait).await;
        } else {
            // Ends early on a stop; the timeout's `Err` is the plain end of the wait.
            let _ = tokio::time::timeout(wait, stop.wait_for(|s| *s)).await;
        }
    }
}

/// The member stopped, or the sender is gone.
fn stop_seen(stop: &watch::Receiver<bool>) -> bool {
    *stop.borrow() || stop.has_changed().is_err()
}

async fn step_blocking<P>(
    mut collector: Collector<P>,
    finishing: bool,
) -> Result<(Collector<P>, Result<Step, RunError>), TaskError>
where
    P: Post + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let now = now_us();
        let step = if finishing {
            collector.finish(now)
        } else {
            collector.step(now)
        };
        (collector, step)
    })
    .await
    .map_err(|e| TaskError::Panicked(e.to_string()))
}

/// The machine's clock in microseconds since the epoch (0 before it: nothing then counts as read).
fn now_us() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_micros()).ok())
        .unwrap_or(0)
}
