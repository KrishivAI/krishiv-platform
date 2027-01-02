// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The loop that calls the copy worker ([`copy_next_by`]) for every file with a `pending` version.
//!
//! **The work item is the version's own row.** A commit and a delete write their `pending` row in the transaction
//! that makes the change, so the row is there exactly when the change is; a notification on [`CHANNEL`]
//! ([`wake`]) only makes the loop look at once rather than on its tick.
//!
//! **One worker of the install runs it at a time**: it holds the queue's lease on [`TASK`], renewed in short
//! transactions of their own, because a copy of a large object may outlast any transaction. No transaction is open
//! during a store call. A worker that lost its lease stops; what it was doing then may run twice for a moment, which
//! the copy worker's guarded writes allow.
//!
//! **Files run side by side, up to [`WIDTH`]; one file's versions run in order** ([`drain`]). When a new file waits
//! for an older one's delete or move away from its path ([`Step::Blocked`]), that file is run first, then the new one
//! again. No run touches a file that another run of the pass is on, nor one whose write got no answer: that write
//! can still land, so the file is left until the pass has waited it out.
//!
//! **While the install is held after a restore, nothing runs**: a delete, a replace and a move take away bytes that
//! the install from before, which an undo goes back to, still lists. The rows wait, and run after the release.
//!
//! A file that fails waits [`backoff`] before its next try and holds up no other. The waits are kept in memory: a new
//! holder of the lease tries every file at once.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_ext::storage::{CopyDeadline, Moment, StorageBackend};
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::listen::Wakes;
use krishiv_platform_store::queue::{self, Claim, Fenced};
use krishiv_platform_store::{Store, StoreError};
use sqlx::PgConnection;
use tokio::task::{Id, JoinSet};
use uuid::Uuid;

use super::copy_mark::CopyKeys;
use super::copy_worker::{CopyError, Step, copy_next_by};

/// The loop's row in `queue_tasks`.
pub const TASK: &str = "catalog.file_copy";

/// The channel a commit and a delete notify.
pub const CHANNEL: &str = "krishiv_file_copy";

/// The most files run at once.
pub const WIDTH: usize = 8;

/// How many times running a version may move under the worker before its file waits for a later pass.
const MOVES: u32 = 8;

/// The most runs one pass starts, so a busy install's failures are reported and the lease is offered now and then.
const PASS_RUNS: usize = 1000;

/// The claimed row is due again at once: the loop's tick and [`CHANNEL`] say when to look, not the queue's period.
const ALWAYS_DUE: SignedDuration = SignedDuration::from_micros(1);

/// Wakes the loop when `conn`'s transaction commits.
///
/// # Errors
/// The database.
pub async fn wake(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_notify($1, '')")
        .bind(CHANNEL)
        .execute(conn)
        .await?;
    Ok(())
}

/// A file with a `pending` version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DueFile {
    /// Its organization.
    pub org_id: Uuid,
    /// Its workspace.
    pub workspace_id: Uuid,
    /// The file.
    pub file_id: Uuid,
}

/// How a [`drain`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drained {
    /// The file has no `pending` version left.
    Done,
    /// Another writer kept moving it, or the delete it waits for is not done yet: try again later.
    Again,
}

/// Runs every `pending` version of `file`, in order. A file whose delete must clear the path first is run before it
/// (and the file that one waits for before that).
///
/// # Errors
/// The first [`CopyError`] of `file` or of a file it waits for; the version's row stays `pending`.
pub async fn drain<B: StorageBackend>(
    store: &Store,
    backend: &B,
    keys: &CopyKeys,
    file: DueFile,
) -> Result<Drained, CopyError> {
    drain_by(store, backend, keys, file, None).await
}

/// [`drain`] for a caller that holds a lease: see [`copy_next_by`].
///
/// # Errors
/// As [`drain`].
pub async fn drain_by<B: StorageBackend>(
    store: &Store,
    backend: &B,
    keys: &CopyKeys,
    file: DueFile,
    deadline: Option<&CopyDeadline>,
) -> Result<Drained, CopyError> {
    let claims = Claims::default();
    claims.take(file.file_id);
    match drain_among(store, backend, keys, file, deadline, &claims).await? {
        Ran::Drained(drained) => Ok(drained),
        Ran::Parked(_) => Ok(Drained::Again),
    }
}

/// [`drain_by`] as one run of a pass, which holds `file` in `claims`. A file it runs on the way is claimed too; one
/// whose write got no answer stays claimed.
async fn drain_among<B: StorageBackend>(
    store: &Store,
    backend: &B,
    keys: &CopyKeys,
    file: DueFile,
    deadline: Option<&CopyDeadline>,
    claims: &Claims,
) -> Result<Ran, CopyError> {
    let mut waiting = vec![file.file_id];
    let ran = steps(store, backend, keys, file, deadline, claims, &mut waiting).await;
    if matches!(&ran, Err(CopyError::Storage(e)) if e.write_is_unknown()) {
        // The last one is the file whose write it was.
        waiting.pop();
    }
    for file in waiting {
        claims.free(file);
    }
    ran
}

/// The steps of [`drain_among`]: `waiting` holds the files it has claimed and not finished, the one it runs last.
async fn steps<B: StorageBackend>(
    store: &Store,
    backend: &B,
    keys: &CopyKeys,
    file: DueFile,
    deadline: Option<&CopyDeadline>,
    claims: &Claims,
    waiting: &mut Vec<Uuid>,
) -> Result<Ran, CopyError> {
    let mut finished = HashSet::new();
    let mut moves = 0;
    while let Some(&next) = waiting.last() {
        let step = copy_next_by(
            store,
            file.org_id,
            file.workspace_id,
            backend,
            keys,
            next,
            deadline,
        )
        .await?;
        match step {
            Step::Idle => {
                waiting.pop();
                claims.free(next);
                finished.insert(next);
            }
            // Only an older delete or move blocks, so `by` is never in `waiting`; checked, so a wrong row cannot spin here.
            Step::Blocked { by, .. } if finished.contains(&by) || waiting.contains(&by) => {
                return Ok(Ran::Drained(Drained::Again));
            }
            Step::Blocked { by, .. } => {
                if !claims.take(by) {
                    return Ok(Ran::Parked(by));
                }
                waiting.push(by);
            }
            Step::Moved(_) => {
                moves += 1;
                if moves == MOVES {
                    return Ok(Ran::Drained(Drained::Again));
                }
            }
            Step::Skipped(_)
            | Step::Copied { .. }
            | Step::Adopted { .. }
            | Step::Deleted { .. }
            | Step::Renamed { .. } => {
                moves = 0;
            }
        }
    }
    Ok(Ran::Drained(Drained::Done))
}

/// The wait after `attempts` failures running: 1 s, doubled each time, at most 5 minutes.
#[must_use]
pub fn backoff(attempts: u32) -> SignedDuration {
    let secs = 1_i64 << attempts.saturating_sub(1).min(9);
    SignedDuration::from_secs(secs.min(300))
}

/// A file's run that did not finish; it is tried again after [`backoff`].
#[derive(Debug)]
pub struct Failure {
    /// The file.
    pub file: DueFile,
    /// How many times running it has not finished.
    pub attempts: u32,
    /// Why; `None` when it was [`Drained::Again`] or its task panicked.
    pub error: Option<CopyError>,
}

/// What one pass did.
#[derive(Debug, Default)]
pub struct CopyPass {
    /// Another worker holds the lease, or the install is held after a restore: nothing was run.
    pub standby: bool,
    /// The lease went to another worker during the pass.
    pub lost: bool,
    /// The pass stopped at its most runs: files are probably left.
    pub more: bool,
    /// Runs that left their file with no `pending` version.
    pub finished: u64,
    /// Runs that did not.
    pub failed: Vec<Failure>,
}

/// Ends a pass's deadline however the pass ends: its runs are dropped with it, but their file work is not.
struct EndsWithPass(CopyDeadline);

impl Drop for EndsWithPass {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// The copy loop of one process.
pub struct CopyLoop<B> {
    store: Store,
    clock: Arc<dyn Clock>,
    backend: Arc<B>,
    keys: Arc<CopyKeys>,
    holder: Uuid,
    lease: SignedDuration,
    tick: Duration,
    /// Files that failed: how many times running, and when the next try is due.
    waits: HashMap<DueFile, (u32, Timestamp)>,
}

impl<B> fmt::Debug for CopyLoop<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CopyLoop")
            .field("holder", &self.holder)
            .field("lease", &self.lease)
            .field("tick", &self.tick)
            .field("waits", &self.waits.len())
            .finish_non_exhaustive()
    }
}

/// How a run ended.
enum Ran {
    Drained(Drained),
    /// The file waits for this one, which another run is on or whose write got no answer.
    Parked(Uuid),
}

/// The files that runs of one pass are on, and those whose write got no answer: no other run touches them.
#[derive(Clone, Default)]
struct Claims(Arc<Mutex<HashSet<Uuid>>>);

impl Claims {
    fn files(&self) -> MutexGuard<'_, HashSet<Uuid>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `file` was free, and is now the caller's.
    fn take(&self, file: Uuid) -> bool {
        self.files().insert(file)
    }

    fn free(&self, file: Uuid) {
        self.files().remove(&file);
    }
}

/// The runs of one pass; dropped, they stop (as a killed process would: the next run finds what they did).
#[derive(Default)]
struct Runs {
    set: JoinSet<Result<Ran, CopyError>>,
    files: HashMap<Id, DueFile>,
}

impl<B: StorageBackend + 'static> CopyLoop<B> {
    /// The default lease.
    pub const LEASE: SignedDuration = SignedDuration::from_secs(30);
    /// The default tick: the longest a version waits when no notification comes.
    pub const TICK: Duration = Duration::from_secs(5);

    /// A loop over `backend`; `holder` names this worker in the lease (a fresh id per process run).
    #[must_use]
    pub fn new(
        store: Store,
        clock: Arc<dyn Clock>,
        backend: Arc<B>,
        keys: Arc<CopyKeys>,
        holder: Uuid,
    ) -> Self {
        Self {
            store,
            clock,
            backend,
            keys,
            holder,
            lease: Self::LEASE,
            tick: Self::TICK,
            waits: HashMap::new(),
        }
    }

    /// Sets the lease and the tick (tests shorten them). The lease is renewed once a third of it has passed.
    #[must_use]
    pub const fn with_timing(mut self, lease: SignedDuration, tick: Duration) -> Self {
        self.lease = lease;
        self.tick = tick;
        self
    }

    /// Makes the loop's queue row if it is missing. Call it once, before the first pass.
    ///
    /// # Errors
    /// The database.
    pub async fn start(&self) -> Result<(), StoreError> {
        let mut tx = self.store.cross_organization().await?;
        queue::register(&mut tx, TASK, ALWAYS_DUE, self.clock.now()).await?;
        tx.commit().await
    }

    /// Runs every file that is due, [`WIDTH`] at a time, until none is left.
    ///
    /// Where the store can still apply a write after its lease ([`StorageBackend::late_write_window`]), a pass that
    /// takes a lapsed lease over first holds it that long, and one that lost an answer holds it that long before it
    /// frees it.
    ///
    /// # Errors
    /// The database; a file's failure is in the pass instead.
    pub async fn pass(&mut self) -> Result<CopyPass, StoreError> {
        let mut pass = CopyPass::default();
        let mut tx = self.store.cross_organization().await?;
        if krishiv_platform_store::restore::held(&mut tx).await? {
            pass.standby = true;
            return Ok(pass);
        }
        let names = [TASK.to_owned()];
        // A lease that is still written on the row was not freed: its worker stopped or lost it.
        let held_before: Option<bool> = sqlx::query_scalar(
            "SELECT lease_expires_at IS NOT NULL FROM queue_tasks WHERE name = $1 FOR UPDATE",
        )
        .bind(TASK)
        .fetch_optional(&mut *tx)
        .await?;
        let sent = Moment::now();
        let claimed =
            queue::claim(&mut tx, &names, self.holder, self.clock.now(), self.lease).await?;
        tx.commit().await?;
        let Some(claim) = claimed else {
            pass.standby = true;
            return Ok(pass);
        };
        let third = self.lease.unsigned_abs() / 3;
        let every = third.min(self.tick).max(Duration::from_millis(1));
        let deadline = EndsWithPass(CopyDeadline::new(sent, self.lease.unsigned_abs()));
        let window = self.backend.late_write_window();
        if held_before == Some(true) && !self.hold(&claim, &deadline.0, window, every).await? {
            pass.lost = true;
            return Ok(pass);
        }
        let mut unanswered = false;
        let mut renew = tokio::time::interval(every);
        renew.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut runs = Runs::default();
        let claims = Claims::default();
        // A file that waits for a claimed one, by what it waits for.
        let mut parked: HashMap<Uuid, Uuid> = HashMap::new();
        let mut started = 0;
        loop {
            let room = (WIDTH - runs.files.len()).min(PASS_RUNS - started);
            let mut held = claims.files().clone();
            parked.retain(|_, by| held.contains(by));
            held.extend(parked.keys().copied());
            for file in self.due(&runs, &held, room).await? {
                claims.take(file.file_id);
                let (store, backend, keys) =
                    (self.store.clone(), self.backend.clone(), self.keys.clone());
                let (deadline, claims) = (deadline.0.clone(), claims.clone());
                let run = runs.set.spawn(async move {
                    let backend = backend.as_ref();
                    drain_among(&store, backend, &keys, file, Some(&deadline), &claims).await
                });
                runs.files.insert(run.id(), file);
                started += 1;
            }
            if runs.files.is_empty() {
                break;
            }
            tokio::select! {
                Some(ended) = runs.set.join_next_with_id() => {
                    let (id, answer) = match ended {
                        Ok((id, answer)) => (id, Some(answer)),
                        // A panic: the file waits like any other failure.
                        Err(e) => (e.id(), None),
                    };
                    unanswered |= matches!(
                        &answer,
                        Some(Err(CopyError::Storage(e))) if e.write_is_unknown()
                    );
                    if let Some(file) = runs.files.remove(&id) {
                        let answer = match answer {
                            Some(Ok(Ran::Parked(by))) => {
                                parked.insert(file.file_id, by);
                                continue;
                            }
                            Some(Ok(Ran::Drained(drained))) => Some(Ok(drained)),
                            Some(Err(e)) => Some(Err(e)),
                            None => None,
                        };
                        self.ended(file, answer, &mut pass);
                    }
                }
                _ = renew.tick() => {
                    if !self.renew(&claim, &deadline.0).await? {
                        pass.lost = true;
                        return Ok(pass);
                    }
                }
            }
        }
        pass.more = started == PASS_RUNS;
        if unanswered && !self.hold(&claim, &deadline.0, window, every).await? {
            pass.lost = true;
            return Ok(pass);
        }
        let mut tx = self.store.cross_organization().await?;
        pass.lost = !queue::finish(&mut tx, &claim, self.clock.now()).await?;
        tx.commit().await?;
        Ok(pass)
    }

    /// Notes how the run of `file` ended.
    fn ended(
        &mut self,
        file: DueFile,
        answer: Option<Result<Drained, CopyError>>,
        pass: &mut CopyPass,
    ) {
        let error = match answer {
            Some(Ok(Drained::Done)) => {
                self.waits.remove(&file);
                pass.finished += 1;
                return;
            }
            Some(Ok(Drained::Again)) | None => None,
            Some(Err(e)) => Some(e),
        };
        let attempts = self.waits.get(&file).map_or(0, |(n, _)| *n) + 1;
        let mut wait = backoff(attempts);
        if matches!(&error, Some(CopyError::Storage(e)) if e.write_is_unknown()) {
            let window = SignedDuration::try_from(self.backend.late_write_window());
            wait = wait.max(window.unwrap_or(SignedDuration::MAX));
        }
        let next = self.clock.now().checked_add(wait).unwrap_or(Timestamp::MAX);
        self.waits.insert(file, (attempts, next));
        pass.failed.push(Failure {
            file,
            attempts,
            error,
        });
    }

    /// Keeps the lease for `window`, running nothing; `false` when another worker took it.
    async fn hold(
        &self,
        claim: &Claim,
        deadline: &CopyDeadline,
        window: Duration,
        every: Duration,
    ) -> Result<bool, StoreError> {
        let start = tokio::time::Instant::now();
        while let Some(left) = window.checked_sub(start.elapsed()).filter(|d| !d.is_zero()) {
            tokio::time::sleep(left.min(every)).await;
            if !self.renew(claim, deadline).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Renews the lease, and moves `deadline` with it; `false` when another worker has it.
    async fn renew(&self, claim: &Claim, deadline: &CopyDeadline) -> Result<bool, StoreError> {
        let sent = Moment::now();
        let mut tx = self.store.cross_organization().await?;
        let held = queue::fence(&mut tx, claim, self.clock.now(), self.lease).await?;
        if held == Fenced::Lost {
            tx.rollback().await?;
            deadline.end();
            return Ok(false);
        }
        tx.commit().await?;
        deadline.renew(sent, self.lease.unsigned_abs());
        Ok(true)
    }

    /// Up to `room` files with a `pending` version, the longest waiting first, without those that run now, wait
    /// after a failure or are in `held`.
    async fn due(
        &mut self,
        runs: &Runs,
        held: &HashSet<Uuid>,
        room: usize,
    ) -> Result<Vec<DueFile>, StoreError> {
        if room == 0 {
            return Ok(Vec::new());
        }
        let now = self.clock.now();
        let skip: Vec<Uuid> = runs
            .files
            .values()
            .chain(
                self.waits
                    .iter()
                    .filter(|(_, (_, next))| *next > now)
                    .map(|(file, _)| file),
            )
            .map(|file| file.file_id)
            .chain(held.iter().copied())
            .collect();
        let mut tx = self.store.cross_organization().await?;
        let rows: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "SELECT org_id, workspace_id, file_id FROM file_versions \
             WHERE state = 'pending' AND file_id <> ALL($1) \
             GROUP BY org_id, workspace_id, file_id ORDER BY min(created_at), file_id LIMIT $2",
        )
        .bind(&skip)
        .bind(i64::try_from(room).unwrap_or(i64::MAX))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let files: Vec<DueFile> = rows
            .into_iter()
            .map(|(org_id, workspace_id, file_id)| DueFile {
                org_id,
                workspace_id,
                file_id,
            })
            .collect();
        if files.len() < room {
            // Every due file is in `files` or runs now: a failed one that is neither was finished by another run, or
            // is gone.
            let running: HashSet<DueFile> = runs.files.values().copied().collect();
            self.waits.retain(|file, (_, next)| {
                *next > now || files.contains(file) || running.contains(file)
            });
        }
        Ok(files)
    }

    /// Runs passes until `shutdown` resolves: one at once, then one after each wake-up on [`CHANNEL`] or each tick.
    /// `on_pass` sees every pass or its error (the caller logs). A pass that `shutdown` interrupts stops where it is;
    /// its lease lapses, and the next run finds what it did.
    pub async fn run<F>(&mut self, shutdown: impl Future<Output = ()>, mut on_pass: F)
    where
        F: FnMut(Result<CopyPass, StoreError>),
    {
        tokio::pin!(shutdown);
        let tick = self.tick;
        let wakes = Wakes::start(&self.store, CHANNEL, tick).await;
        loop {
            let pass = tokio::select! {
                () = &mut shutdown => return,
                pass = self.pass() => pass,
            };
            let more = pass.as_ref().is_ok_and(|p| p.more);
            on_pass(pass);
            if more {
                continue;
            }
            tokio::select! {
                () = &mut shutdown => return,
                () = tokio::time::sleep(tick) => {}
                () = wakes.notified() => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_doubles_to_five_minutes() {
        let secs: Vec<i64> = [1, 2, 3, 9, 10, 11, u32::MAX]
            .into_iter()
            .map(|n| backoff(n).as_secs())
            .collect();
        assert_eq!(secs, [1, 2, 4, 256, 300, 300, 300]);
    }
}
