// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The collectors of the `local` backend's members (`computes.md` "compute-internal tokens"): one
//! [`collect::run`] task per member whose event file is in its data directory (`<root>/<member id>/events/ev`, a
//! member without a user), posting to records ingest in process.
//!
//! - **Found by their directories:** [`EventCollectors::watch`] reads the members' root every [`SCAN`], so a
//!   member started before this `platformd` is collected again, resuming from its buffer file
//!   (`<member dir>/events.buffer`, removed with the directory). Such a member runs as `platformd`'s own user, so
//!   what is in its directory is trusted no less than the member itself.
//! - **The member** is the row of `compute_members`; a directory with no row is a half object and has nothing to
//!   post.
//! - **Before a delete** ([`DrainEvents`]) the task is told the member stopped and awaited for [`DRAIN_WAIT`]:
//!   records ingest is away longer than that, the delete is refused and asked again. A batch refused for good or
//!   a file error is logged and does not hold the delete back.
//! - **After a file error** (the buffer file does not open, or the task ends on one) the member's collector is
//!   started again after [`RETRY_AFTER`], and once more by its delete. A batch refused for good is not retried.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use krishiv_platform_collector::buffer::{Buffer, DEFAULT_CAPACITY};
use krishiv_platform_collector::run::{Collector, DEFAULT_BATCH_LINES, RunError};
use krishiv_platform_computes::backend::MemberId;
use krishiv_platform_computes::local::events::{self, DrainEvents};
use krishiv_platform_records::collect::{self, DEFAULT_POLL, TaskError};
use krishiv_platform_records::serve::{InProcess, IngestService};
use krishiv_platform_records::write::Member;
use krishiv_platform_store::Store;
use tokio::runtime::Handle;
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::log_text::error_text;
use crate::serve::log;

/// How often the members' root is read for new event files.
pub(crate) const SCAN: Duration = Duration::from_secs(1);

/// How long one delete waits for the member's last records.
const DRAIN_WAIT: Duration = Duration::from_secs(10);

/// How long after a file error a member's collector is started again.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// The buffer file in the member's directory.
const BUFFER: &str = "events.buffer";

/// One member's running collector; dropped, it is aborted (its buffer file keeps what was not accepted).
#[derive(Debug)]
struct Task {
    stop: watch::Sender<bool>,
    /// `None` once its end was taken and logged.
    ended: Option<JoinHandle<Result<(), TaskError>>>,
    /// It ended on a file error, so another collector may get further.
    file_error: bool,
}

impl Task {
    /// Waits for the task's end and logs it; returns at once when that was done. Safe to cancel.
    async fn end(&mut self, member: MemberId) {
        if let Some(handle) = &mut self.ended {
            let ended = handle.await;
            self.ended = None;
            self.file_error = matches!(
                ended,
                Ok(Err(TaskError::Run(RunError::Io(_)) | TaskError::Panicked(_))) | Err(_)
            );
            report(member, ended);
        }
    }

    fn is_finished(&self) -> bool {
        self.ended.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        if let Some(ended) = &self.ended {
            ended.abort();
        }
    }
}

#[derive(Debug, Default)]
struct State {
    /// A task stays here until it has ended, so a delete that was cancelled or gave up finds it again.
    running: HashMap<MemberId, Arc<Mutex<Task>>>,
    /// Members with no collector to start again: drained, refused for good, or with no row. Forgotten with
    /// their directory.
    done: HashSet<MemberId>,
    /// When a member's collector last failed on a file, until one starts again.
    failed: HashMap<MemberId, Instant>,
}

impl State {
    /// Takes out the ended tasks: to [`State::failed`] after a file error, else to [`State::done`].
    async fn reap(&mut self) {
        let mut ended = Vec::new();
        for (member, task) in &self.running {
            // A locked task is a delete's, which takes it out itself.
            if let Ok(mut task) = task.try_lock()
                && task.is_finished()
            {
                task.end(*member).await;
                ended.push((*member, task.file_error));
            }
        }
        for (member, file_error) in ended {
            self.running.remove(&member);
            if file_error {
                self.failed.insert(member, Instant::now());
            } else {
                self.done.insert(member);
            }
        }
    }
}

/// The collectors of the members under one root.
#[derive(Debug)]
pub(crate) struct EventCollectors {
    store: Store,
    service: IngestService,
    root: PathBuf,
    drain_wait: Duration,
    retry_after: Duration,
    state: Mutex<State>,
}

impl EventCollectors {
    /// The collectors of the members under `root`, posting to `service`.
    pub(crate) fn new(store: Store, service: IngestService, root: PathBuf) -> Self {
        Self {
            store,
            service,
            root,
            drain_wait: DRAIN_WAIT,
            retry_after: RETRY_AFTER,
            state: Mutex::new(State::default()),
        }
    }

    /// Reads the root every [`SCAN`] for as long as it is polled.
    pub(crate) async fn watch(&self) {
        loop {
            self.scan().await;
            tokio::time::sleep(SCAN).await;
        }
    }

    /// Starts a collector for each member with an event file directory and none yet, and logs the ended ones.
    async fn scan(&self) {
        let members = match members(&self.root) {
            Ok(members) => members,
            Err(e) => return log("event_collectors_failed", &error_text(&e)),
        };
        let mut state = self.state.lock().await;
        state.done.retain(|m| members.contains(m));
        state.failed.retain(|m, _| members.contains(m));
        state.reap().await;
        for member in members {
            let paused = state
                .failed
                .get(&member)
                .is_some_and(|at| at.elapsed() < self.retry_after);
            if !paused
                && !state.running.contains_key(&member)
                && !state.done.contains(&member)
                && let Err(reason) = self.start(&mut state, member).await
            {
                log("event_collectors_failed", &reason);
            }
        }
    }

    /// Starts `member`'s collector; a member with no row is noted as done, one whose buffer file does not open as
    /// failed (logged the first time). `Err` (the database) is to be asked again.
    async fn start(&self, state: &mut State, member: MemberId) -> Result<(), String> {
        let Some(known) = self
            .member(member)
            .await
            .map_err(|e| format!("member {member}: {e}"))?
        else {
            state.done.insert(member);
            return Ok(());
        };
        let dir = self.root.join(member.to_string());
        let buffer = dir.join(BUFFER);
        let opened = tokio::task::spawn_blocking(move || Buffer::open(buffer, DEFAULT_CAPACITY))
            .await
            .map_err(|e| format!("member {member}: {e}"))?;
        let buffer = match opened {
            Ok(buffer) => buffer,
            Err(e) => {
                if state.failed.insert(member, Instant::now()).is_none() {
                    log(
                        "event_collectors_failed",
                        &format!("member {member}: its buffer file: {e}"),
                    );
                }
                return Ok(());
            }
        };
        let post = InProcess::new(self.service.clone(), known, Handle::current());
        let collector = Collector::new(
            dir.join(events::DIR).join(events::STEM),
            buffer,
            post,
            DEFAULT_BATCH_LINES,
        );
        let (stop, stopped) = watch::channel(false);
        let ended = tokio::spawn(async move {
            collect::run(collector, DEFAULT_POLL, stopped)
                .await
                .map(|_| ())
        });
        let task = Task {
            stop,
            ended: Some(ended),
            file_error: false,
        };
        state.failed.remove(&member);
        state.running.insert(member, Arc::new(Mutex::new(task)));
        Ok(())
    }

    async fn member(&self, member: MemberId) -> Result<Option<Member>, String> {
        let mut tx = self
            .store
            .cross_organization()
            .await
            .map_err(|e| error_text(&e))?;
        let row: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "SELECT org_id, workspace_id, compute_id FROM compute_members WHERE id = $1",
        )
        .bind(member.0)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| error_text(&e))?;
        tx.commit().await.map_err(|e| error_text(&e))?;
        Ok(row.map(|(org_id, workspace_id, compute_id)| Member {
            org_id,
            workspace_id,
            compute_id: compute_id.to_string(),
            member_id: member.to_string(),
        }))
    }

    /// Posts what is left of `member`'s event file and ends its collector.
    async fn finish(&self, member: MemberId) -> Result<(), String> {
        let task = {
            let mut state = self.state.lock().await;
            state.reap().await;
            // A member that failed on a file gets one more collector here, whatever its pause.
            if !state.running.contains_key(&member) && !state.done.contains(&member) {
                self.start(&mut state, member).await?;
            }
            state.running.get(&member).cloned()
        };
        let Some(task) = task else {
            return Ok(());
        };
        let mut task = task.lock().await;
        // An ended task has no receiver left.
        let _ = task.stop.send(true);
        tokio::time::timeout(self.drain_wait, task.end(member))
            .await
            .map_err(|_| "records ingest has not accepted them yet".to_owned())?;
        drop(task);
        let mut state = self.state.lock().await;
        state.running.remove(&member);
        state.done.insert(member);
        Ok(())
    }
}

impl DrainEvents for EventCollectors {
    fn drain<'a>(
        &'a self,
        member: MemberId,
        _dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(self.finish(member))
    }
}

/// Logs why a collector ended without its last batch accepted.
fn report(member: MemberId, ended: Result<Result<(), TaskError>, tokio::task::JoinError>) {
    let reason = match ended {
        Ok(Ok(())) => return,
        Ok(Err(e)) => error_text(&e),
        Err(e) => error_text(&e),
    };
    log(
        "event_collector_ended",
        &format!("member {member}: {reason}"),
    );
}

/// The members under `root` that have an event file directory; none while there is no root.
fn members(root: &Path) -> std::io::Result<HashSet<MemberId>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(e) => return Err(e),
    };
    let mut members = HashSet::new();
    for entry in entries {
        let entry = entry?;
        let id = entry.file_name().to_str().and_then(|n| n.parse().ok());
        if let Some(id) = id
            && entry.path().join(events::DIR).is_dir()
        {
            members.insert(MemberId(id));
        }
    }
    Ok(members)
}

#[cfg(test)]
mod tests;
