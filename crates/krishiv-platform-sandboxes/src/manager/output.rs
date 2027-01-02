// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The output of a task: read from its backend while it runs and once more after its end, and put into the log of its
//! attempt.
//!
//! Only the manager with the claim on a sandbox does this. How far it came is in the log itself, so a manager that is
//! cut short leaves nothing to clean up: the next one asks the log and goes on. A failure here is logged and never
//! decides the task.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use krishiv_platform_api::sandboxes::RequestedBy;
use krishiv_platform_sandbox_backend::{KeptOutput, SandboxRef};
use krishiv_platform_types::SandboxId;
use krishiv_platform_types::log::Cause;
use tokio::time::{Instant, sleep, timeout};

use super::{Inner, moves_files};
use crate::backend::{AnyBackend, within};
use crate::cause;
use crate::row::{Row, parse_requested_by};
use crate::seams::{Results, ResultsUnavailable};

/// How long one look may take over the output of a running task.
const SHIP_LIMIT: Duration = Duration::from_secs(5);
/// How long the rest of an ended task's output may take. The claim must outlast this and the agent's stop.
const REST_LIMIT: Duration = Duration::from_secs(30);
/// How long the rest is waited for when nothing new comes.
const QUIET: Duration = Duration::from_secs(2);
/// How long the rest is asked for again while the backend or the store of the logs fails.
const FAILING: Duration = Duration::from_secs(10);
/// The time between two reads of the rest.
const READ_EVERY: Duration = Duration::from_millis(200);
/// How long a backend may take for one read.
const READ_LIMIT: Duration = Duration::from_secs(10);
/// The most sandboxes remembered; the log knows the rest.
const REMEMBERED: usize = 10_000;

/// How far the output of the sandboxes is kept, to spare a look at the log.
#[derive(Debug, Default)]
pub(super) struct Shipped(Mutex<HashMap<SandboxId, KeptOutput>>);

impl Shipped {
    fn lock(&self) -> MutexGuard<'_, HashMap<SandboxId, KeptOutput>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn put(&self, id: SandboxId, kept: KeptOutput) {
        let mut all = self.lock();
        if all.len() >= REMEMBERED {
            all.clear();
        }
        all.insert(id, kept);
    }

    pub(super) fn forget(&self, id: SandboxId) {
        self.lock().remove(&id);
    }
}

/// What the output of one task goes through.
struct Way<'a> {
    row: &'a Row,
    sandbox: &'a SandboxRef,
    requested_by: RequestedBy,
    backend: &'a dyn AnyBackend,
    results: &'a dyn Results,
}

/// What one pass did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// It kept something, or has to ask the log again.
    Some,
    /// There was nothing new.
    Nothing,
    /// Nothing comes any more, or the log is full.
    Complete,
}

impl Inner {
    /// Whether the output of `row` is kept: that of a job's task. One that a restore ended belongs to the time after
    /// the backup, and the log its run has now is of the time before.
    pub(super) fn ships(&self, row: &Row) -> bool {
        self.way(row).is_some()
    }

    fn way<'a>(&'a self, row: &'a Row) -> Option<Way<'a>> {
        if row.restored() {
            return None;
        }
        let requested_by = parse_requested_by(&row.requested_by)
            .ok()
            .filter(moves_files)?;
        Some(Way {
            row,
            sandbox: row.sandbox.as_ref()?,
            requested_by,
            backend: self.backend(row.backend.as_deref()?)?.as_ref(),
            results: self.parts.results.as_deref()?,
        })
    }

    /// Keeps what a running task has printed since the last look.
    pub(super) async fn ship(&self, row: &Row) {
        let Some(way) = self.way(row) else {
            return;
        };
        let all = async {
            loop {
                match self.pass(&way).await {
                    Ok(Pass::Some) => {}
                    Ok(Pass::Nothing | Pass::Complete) => return,
                    Err(cause) => {
                        tracing::warn!(sandbox_id = %row.key.id, %cause, "a task's output is not kept now");
                        return;
                    }
                }
            }
        };
        // What is left is for the next look.
        let _ = timeout(SHIP_LIMIT, all).await;
    }

    /// Keeps the rest of an ended task's output.
    pub(super) async fn ship_rest(&self, row: &Row) {
        let Some(way) = self.way(row) else {
            return;
        };
        let all = async {
            let mut heard = Instant::now();
            loop {
                let pass = self.pass(&way).await;
                match pass {
                    Ok(Pass::Complete) => return,
                    Ok(Pass::Some) => {
                        heard = Instant::now();
                        continue;
                    }
                    Ok(Pass::Nothing) if heard.elapsed() < QUIET => {}
                    Err(_) if heard.elapsed() < FAILING => {}
                    Ok(Pass::Nothing) => return,
                    Err(cause) => {
                        tracing::warn!(sandbox_id = %row.key.id, %cause, "the rest of a task's output is not kept");
                        return;
                    }
                }
                sleep(READ_EVERY).await;
            }
        };
        if timeout(REST_LIMIT, all).await.is_err() {
            tracing::warn!(sandbox_id = %row.key.id, "not all of a task's output was kept in time");
        }
    }

    /// One read, and what it gave into the log.
    async fn pass(&self, way: &Way<'_>) -> Result<Pass, Cause> {
        let key = way.row.key;
        let not_kept = |ResultsUnavailable(cause)| cause;
        let known = self.shipped.lock().get(&key.id).cloned();
        let mut kept = match known {
            Some(kept) => kept,
            None => way
                .results
                .output_end(key, &way.requested_by)
                .await
                .map_err(not_kept)?,
        };
        if kept.full {
            self.shipped.put(key.id, kept);
            return Ok(Pass::Complete);
        }
        let call = way.backend.output(way.sandbox, kept.place.as_ref());
        let output = within(READ_LIMIT, call)
            .await
            .map_err(|e| cause::of_backend(&e))?;
        for piece in &output.pieces {
            let next = way
                .results
                .append_output(key, &way.requested_by, &kept, piece)
                .await
                .map_err(not_kept)?;
            let Some(next) = next else {
                self.shipped.forget(key.id);
                return Ok(Pass::Some);
            };
            kept = next;
            self.shipped.put(key.id, kept.clone());
            if kept.full {
                return Ok(Pass::Complete);
            }
        }
        Ok(if output.complete {
            Pass::Complete
        } else if output.pieces.is_empty() {
            Pass::Nothing
        } else {
            Pass::Some
        })
    }
}
