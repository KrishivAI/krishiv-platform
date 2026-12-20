// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A `local` member's log writer (`sandboxes.md` "The log writer"), when
//! [`LocalConfig::log_writer`](super::LocalConfig::log_writer) is set.
//!
//! **At start**, before the member: `platformd` makes the ring's directory `<root>/<member>/logs/` with a `mkdir`
//! that fails when it exists (a kept ring is never written by a second writer: such a start fails, and the start
//! after it is a new member), opens one pipe, and starts `krishiv-logwriter <ring dir>` as its own user with the
//! read end as standard input; the writer leaves `platformd`'s session (`setsid`) and creates the segment files.
//! The member gets the write end as both stdout and stderr, and `platformd` keeps no copy of it, so the pipe ends
//! when the member's last process ends; the writer then drains it, writes the clean-end mark and exits. The
//! writer's pid and start time go to `state.json` beside the member's.
//!
//! **In the cgroup form** the writer runs in a cgroup of its own beside the member's, `w-<member>`
//! (`local/cgroup.rs`, the module doc's "The log writer's own cgroup"), made before it starts and entered through
//! the trampoline, so `start` answers only once the writer is in it; a writer whose move failed fails the start.
//!
//! **At the end** (`delete`, after the member's processes are gone): the writer gets [`DRAIN`] to finish, then is
//! ended: in the cgroup form by its cgroup's `cgroup.kill` (whoever started it), which is then removed; without one
//! by `SIGKILL` (a writer this `platformd` started is reaped; an adopted one is signalled only while its pid still
//! has the recorded start time).
//!
//! **A writer gone** before its pipes closed (`sandboxes.md`, "A writer gone before its pipes close"): `observe`
//! of a member alive with its writer gone ends the member ([`LocalBackend::end_if_writer_gone`]); a member found
//! dead with its writer gone and no clean-end mark in the live log segment ([`reader::live_end`]) ended by that
//! loss, **only** when this `platformd` saw it alive since its own start, or the cgroup form
//! (`survives_platformd_restart`) holds and the boot id is the one recorded at the start
//! ([`LocalBackend::lost_with_member`]); else (a reboot, a restart that ended both) it is a plain end. The answer is
//! recorded in `state.json` with the member's end, and `observe` reports it as [`Observed::writer_lost`]
//! (computes' reconcile restarts the member under the writer's own bound).

use std::fs;
use std::io;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::MutexGuard;
use std::time::{Duration, Instant};

use krishiv_platform_logring::reader;
use krishiv_platform_logring::{End, RingKind, make_ring_dir};
use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};

use super::{
    KILL_WAIT, LocalBackend, MemberId, ReadyProbe, StateFile, alive, boot_id, cgroup, foreign,
    invalid, moved_into, proc_stat, same_boot, spawn_error, still_populated, still_running,
    unavailable,
};
#[cfg(doc)]
use crate::backend::Observed;
use crate::backend::{BackendError, WriterLost};

/// The ring's directory under the member's data directory.
pub(super) const RING_DIR: &str = "logs";

/// The writer's own standard error (a refusal or a failed write of its last header), beside the ring.
const ERR_FILE: &str = "logwriter.err";

/// How long `delete` lets the writer drain the ended pipe before it ends it (`sandboxes.md`: the writer's 5 s).
const DRAIN: Duration = Duration::from_secs(5);

/// How often `delete` looks whether the writer has ended.
const DRAIN_POLL: Duration = Duration::from_millis(20);

impl<P: ReadyProbe> LocalBackend<P> {
    /// Makes the member's ring directory, starts its writer and returns the member's stdout and stderr (both the
    /// pipe's write end) with the writer's pid and start time.
    ///
    /// A failure before the writer runs removes the ring directory again, so a retry of a retryable error finds
    /// none. Once the writer runs it is recorded as unused until the caller spawns the engine
    /// ([`Self::writer_used`]): a retried start removes only an unused writer's ring (`abandon_writer`); any other
    /// ring stays and a new start is a new member.
    ///
    /// # Errors
    /// [`BackendError::Invalid`] when the ring directory exists (a start after a failed one) or the writer could
    /// not be moved into its cgroup; `Unavailable` when the directory, the pipe, the cgroup or the writer could
    /// not be made.
    pub(super) async fn spawn_writer(
        &self,
        m: MemberId,
        binary: &Path,
    ) -> Result<(Stdio, Stdio, (i32, u64)), BackendError> {
        let dir = self.dir(m);
        let ring = dir.join(RING_DIR);
        if let Err(e) = make_ring_dir_off_runtime(&ring).await {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(unavailable("log ring directory", &e));
            }
            // This `platformd`'s own writer of a start whose engine never ran, whose rollback did not finish:
            // finished now. Any other ring was a started member's (or is one this process cannot vouch for),
            // including the ring of an engine that was spawned before its start failed.
            if !self.writers()?.contains_key(&m) || !self.unused_writers().contains(&m) {
                return Err(invalid(
                    "the member's log ring exists, so it was started before: a new start is a new member",
                ));
            }
            self.abandon_writer(m).await?;
            make_ring_dir_off_runtime(&ring)
                .await
                .map_err(|e| unavailable("log ring directory", &e))?;
        }
        let made = self.writer_command(m, binary, &dir, &ring).await;
        let (mut command, write) = match made {
            Ok(made) => made,
            Err(e) => {
                // Nothing has run in the ring: it goes, so a retry starts clean. A failed removal leaves the
                // "started before" refusal, which is then the truth for this process.
                let _ = remove_ring_dir_off_runtime(&ring).await;
                return Err(e);
            }
        };
        // The command, and with it `platformd`'s copy of the read end, is dropped at the end of this statement.
        let spawned = command.spawn().map_err(|e| spawn_error(binary, &e));
        drop(command);
        let child = match spawned {
            Ok(child) => child,
            Err(e) => {
                let _ = remove_ring_dir_off_runtime(&ring).await;
                return Err(e);
            }
        };
        // Tracked, and unused, before the first await that a dropped start can cancel: a start dropped while its
        // writer moves into its cgroup leaves the writer in the table, so `delete` reaps it and a retried start
        // ends it and removes its ring (`abandon_writer`) instead of refusing a ring it cannot vouch for.
        let raw = child.id();
        self.writers()?.insert(m, child);
        self.unused_writers().insert(m);
        let pid = i32::try_from(raw).map_err(|_| foreign("pid out of range"))?;
        let writers = self.writer_cgroups();
        if let Some(cgroups) = &writers {
            let moved = match Pid::from_raw(pid) {
                Some(p) => moved_into(cgroups, m, p, "the log writer of member").await,
                None => Err(foreign("pid 0")),
            };
            if !matches!(moved, Ok(true)) {
                // The writer must not outlive this answer untracked; its ring stays, so the member is not started
                // again (a new start is a new member). The reap is bounded and off the thread: a writer that does
                // not end in time stays in the table for `delete`.
                self.kill_failed_writer(m).await?;
                moved?;
                return Err(invalid(format!(
                    "the member's log writer ended before it was seen in its cgroup {} (a failed move exits \
                     {}): see logwriter.err",
                    cgroups.path(m).display(),
                    cgroup::MOVE_FAILED,
                )));
            }
        }
        // A writer gone already (a zombie, or no status) has left the member's pipe with no reader: the start
        // fails here rather than leave it to loss detection. Its ring stays, as above.
        let start_ticks = match proc_stat(pid) {
            Some((state, ticks)) if state != 'Z' && state != 'X' => ticks,
            _ => {
                self.kill_failed_writer(m).await?;
                return Err(invalid(
                    "the member's log writer ended before the member started: see logwriter.err",
                ));
            }
        };
        let out = write.try_clone().map_err(|e| unavailable("log pipe", &e))?;
        Ok((out.into(), write.into(), (pid, start_ticks)))
    }

    /// The writer's command, its stdin the pipe's read end, and the pipe's write end; nothing is spawned.
    async fn writer_command(
        &self,
        m: MemberId,
        binary: &Path,
        dir: &Path,
        ring: &Path,
    ) -> Result<(Command, io::PipeWriter), BackendError> {
        let (read, write) = io::pipe().map_err(|e| unavailable("log pipe", &e))?;
        let err_path = dir.join(ERR_FILE);
        let err = off_runtime(move || {
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(err_path)
        })
        .await
        .map_err(|e| unavailable("log writer's error file", &e))?;
        let mut command = match &self.writer_cgroups() {
            Some(cgroups) => {
                // Left by a start that failed after its writer's spawn: its ring is there, so this start was
                // refused above; kept for a cgroup made by hand.
                if !cgroups.kill_and_wait(m, KILL_WAIT).await? {
                    return Err(still_populated(m));
                }
                cgroups.prepare_writer(m)?;
                cgroups.command(m, binary, &[ring])
            }
            None => {
                let mut c = Command::new(binary);
                c.arg(ring);
                c
            }
        };
        command
            .env_clear()
            .current_dir(dir)
            .stdin(read)
            .stdout(Stdio::null())
            .stderr(err);
        Ok((command, write))
    }

    /// Undoes [`Self::spawn_writer`] for a start whose engine never ran: the writer is ended (its pipe has no
    /// writer left once the caller's copies are dropped, so it drains and exits) and its ring removed, so a retry
    /// makes a new one. An error leaves a writer that did not end in the table, and the next start finishes this.
    /// A writer that ended but whose ring could not be removed leaves the ring with no writer in the table: the next
    /// start refuses it as "started before" for good, the member is then failed and a new start is a new member.
    pub(super) async fn abandon_writer(&self, m: MemberId) -> Result<(), BackendError> {
        self.end_writer(m, None).await?;
        let ring = self.dir(m).join(RING_DIR);
        off_runtime(move || krishiv_platform_backend_common::tree::remove_tree(&ring))
            .await
            .map_err(|e| unavailable("remove an unused log ring", &e))?;
        self.writer_used(m);
        Ok(())
    }

    /// Records that the member's writer is no longer unused: its engine was spawned (or the writer is gone), so
    /// its ring is never removed by a retried start. Never fails, so a caller holding a spawned child cannot lose
    /// it on the way.
    pub(super) fn writer_used(&self, m: MemberId) {
        self.unused_writers().remove(&m);
    }

    /// Records that this `platformd` saw `m` alive (or started it).
    pub(super) fn saw_alive(&self, m: MemberId) {
        if let Ok(mut seen) = self.seen_alive.lock() {
            seen.insert(m);
        }
    }

    /// Forgets `m` in the seen-alive set (its object is deleted).
    pub(super) fn forget_seen(&self, m: MemberId) {
        if let Ok(mut seen) = self.seen_alive.lock() {
            seen.remove(&m);
        }
    }

    /// `Some` when the member's recorded writer is no longer running: a child of this `platformd` is reaped and
    /// its exit status kept (the code, or 128 + the signal that ended it); an adopted one is looked up by its
    /// cgroup, else by its pid and start time (a record of another boot names no process: gone). `None` for a
    /// writer that runs, or a member started without one.
    fn writer_gone(&self, m: MemberId, s: &StateFile) -> Result<Option<WriterLost>, BackendError> {
        let Some((pid, ticks)) = s.writer else {
            return Ok(None);
        };
        {
            let mut writers = self.writers()?;
            if let Some(child) = writers.get_mut(&m) {
                return match child.try_wait().map_err(|e| unavailable("wait", &e))? {
                    None => Ok(None),
                    Some(status) => {
                        writers.remove(&m);
                        let exit_status =
                            status.code().or_else(|| status.signal().map(|n| 128 + n));
                        Ok(Some(WriterLost { exit_status }))
                    }
                };
            }
        }
        let runs = match self.writer_cgroups() {
            Some(cgroups) => cgroups.populated(m)?,
            None => same_boot(s.boot_id.as_deref()) && alive(pid, ticks),
        };
        Ok((!runs).then_some(WriterLost { exit_status: None }))
    }

    /// For a member whose end is being recorded: `Some` when that end is its writer's loss (see the module doc,
    /// "A writer gone"). A ring that does not read has no mark to show, so it reads as lost.
    pub(super) fn lost_with_member(
        &self,
        m: MemberId,
        s: &StateFile,
    ) -> Result<Option<WriterLost>, BackendError> {
        let Some(gone) = self.writer_gone(m, s)? else {
            return Ok(None);
        };
        let ring = self.dir(m).join(RING_DIR);
        if matches!(
            reader::live_end(&ring, RingKind::Log),
            Ok(Some(End::PipesClosed))
        ) {
            return Ok(None);
        }
        let seen = self
            .seen_alive
            .lock()
            .map_err(|_| BackendError::Unavailable {
                reason: "the seen-alive table lock is poisoned".into(),
            })?
            .contains(&m);
        // The same boot, by ids that both read: an unknown one is never taken as the same here.
        let same_boot = s.boot_id.is_some() && s.boot_id == boot_id();
        let together = !(seen || (self.cgroups.is_some() && same_boot));
        Ok((!together).then_some(gone))
    }

    /// For a member alive under the caller's lock: when its writer is gone, records the loss and ends the member
    /// now (`true`, its end recorded in `s`); `false` while the writer runs.
    pub(super) async fn end_if_writer_gone(
        &self,
        m: MemberId,
        s: &mut StateFile,
    ) -> Result<bool, BackendError> {
        let Some(gone) = self.writer_gone(m, s)? else {
            return Ok(false);
        };
        // A status an earlier `observe` recorded stays: a retry after a failed kill finds no child to read it from
        // (Fable 11fded480 nit).
        s.writer_lost = s.writer_lost.or(Some(gone));
        self.write_state(m, s)?;
        self.kill_now(m, s, self.run_as(m)).await?;
        Ok(true)
    }

    /// Reaps the member's writer when it has ended; nothing while it runs.
    pub(super) fn reap_writer(&self, m: MemberId) -> Result<(), BackendError> {
        let mut writers = self.writers()?;
        if let Some(child) = writers.get_mut(&m)
            && let Ok(Some(_)) = child.try_wait()
        {
            writers.remove(&m);
        }
        Ok(())
    }

    /// Waits up to [`DRAIN`] for the member's writer to end (its pipe has ended), then ends it; in the cgroup form
    /// its cgroup is then removed. `recorded` is `state.json`'s pid and start time, for a writer this `platformd`
    /// did not start, of this boot only (the caller drops one of another boot: [`super::same_boot`]).
    pub(super) async fn end_writer(
        &self,
        m: MemberId,
        recorded: Option<(i32, u64)>,
    ) -> Result<(), BackendError> {
        let cgroups = self.writer_cgroups();
        let deadline = Instant::now() + DRAIN;
        loop {
            let running = match self.writers()?.get_mut(&m) {
                Some(child) => child
                    .try_wait()
                    .map_err(|e| unavailable("wait", &e))?
                    .is_none(),
                // Adopted (or its state did not read): its cgroup says whether it runs, else its recorded pid.
                None => match &cgroups {
                    Some(cgroups) => cgroups.populated(m)?,
                    None => match recorded {
                        Some((pid, ticks)) => still_running(pid, ticks)?,
                        None => false,
                    },
                },
            };
            if !running {
                self.writers()?.remove(&m);
                return match &cgroups {
                    Some(cgroups) => remove_writer_cgroup(cgroups, m).await,
                    None => Ok(()),
                };
            }
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(DRAIN_POLL).await;
        }
        // Still running past the drain: something other than the member holds the pipe, or the writer hangs.
        // No wait here is unbounded: a writer that did not drain may sleep uninterruptibly on a disk that
        // hangs, and this holds the member's lock and a runtime worker.
        let child = self.writers()?.remove(&m);
        if let Some(cgroups) = &cgroups {
            if let Err(e) = remove_writer_cgroup(cgroups, m).await {
                // Still populated: the child goes back so the retry finds and reaps it.
                if let Some(child) = child {
                    self.writers()?.insert(m, child);
                }
                return Err(e);
            }
            return match child {
                Some(child) => self.reap_killed_writer(m, child).await,
                None => Ok(()),
            };
        }
        match child {
            Some(mut child) => {
                if let Err(e) = child.kill() {
                    // Back in the table, so the retry this error asks for finds and ends it.
                    self.writers()?.insert(m, child);
                    return Err(unavailable("kill", &e));
                }
                self.reap_killed_writer(m, child).await?;
            }
            None => {
                // Adopted: not our child, so it is waited for by its pid and start time, up to the kill wait,
                // before the directory it writes goes. The signal goes through a pidfd opened before the start
                // time is checked, so a pid reused after the check is never signalled: a pidfd names one process
                // for its whole life. A status or pidfd that does not read is an error, never an exit.
                if let Some((pid, ticks)) = recorded
                    && let Some(p) = Pid::from_raw(pid)
                    && let Some(pidfd) = match pidfd_open(p, PidfdFlags::empty()) {
                        Ok(fd) => Some(fd),
                        Err(Errno::SRCH) => None,
                        Err(e) => return Err(unavailable("pidfd_open", &e.into())),
                    }
                    && still_running(pid, ticks)?
                {
                    let _ = pidfd_send_signal(&pidfd, Signal::KILL);
                    let deadline = Instant::now() + KILL_WAIT;
                    while still_running(pid, ticks)? {
                        if Instant::now() >= deadline {
                            return Err(BackendError::Unavailable {
                                reason: format!(
                                    "the log writer of member {m} had not ended {KILL_WAIT:?} after its kill"
                                ),
                            });
                        }
                        tokio::time::sleep(DRAIN_POLL).await;
                    }
                }
            }
        }
        Ok(())
    }

    /// Reaps a writer that was killed, polling for up to [`KILL_WAIT`]; one still running then goes back in the
    /// table, so the retry this error asks for reaps it.
    async fn reap_killed_writer(&self, m: MemberId, child: Child) -> Result<(), BackendError> {
        self.writers()?.insert(m, child);
        self.reap_tracked_writer(m).await
    }

    /// Ends a writer of a failed start, in the table: it is no longer unused, so its ring stays and the member is
    /// not started again; reaped as [`Self::reap_tracked_writer`].
    async fn kill_failed_writer(&self, m: MemberId) -> Result<(), BackendError> {
        self.writer_used(m);
        if let Some(child) = self.writers()?.get_mut(&m) {
            let _ = child.kill();
        }
        self.reap_tracked_writer(m).await
    }

    /// Waits, up to [`KILL_WAIT`], for the killed writer in the table to end, then reaps it. It stays in the table
    /// while it runs, so a dropped call never leaves it untracked; one that has not ended in time stays there for
    /// `delete`.
    async fn reap_tracked_writer(&self, m: MemberId) -> Result<(), BackendError> {
        let deadline = Instant::now() + KILL_WAIT;
        loop {
            {
                let mut writers = self.writers()?;
                let Some(child) = writers.get_mut(&m) else {
                    return Ok(());
                };
                if child
                    .try_wait()
                    .map_err(|e| unavailable("wait", &e))?
                    .is_some()
                {
                    writers.remove(&m);
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                return Err(BackendError::Unavailable {
                    reason: format!(
                        "the log writer of member {m} had not ended {KILL_WAIT:?} after its kill"
                    ),
                });
            }
            tokio::time::sleep(DRAIN_POLL).await;
        }
    }

    /// The writers' cgroups, in the cgroup form.
    pub(super) fn writer_cgroups(&self) -> Option<cgroup::Cgroups> {
        self.cgroups.as_ref().map(cgroup::Cgroups::writers)
    }

    /// The unused writers' table. A poisoned lock still holds a whole set (each change is one `insert` or
    /// `remove`), so it is used as it is.
    fn unused_writers(&self) -> MutexGuard<'_, std::collections::HashSet<MemberId>> {
        self.unused_writers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn writers(
        &self,
    ) -> Result<MutexGuard<'_, std::collections::HashMap<MemberId, Child>>, BackendError> {
        self.writers.lock().map_err(|_| BackendError::Unavailable {
            reason: "the writer table lock is poisoned".into(),
        })
    }
}

/// `cgroup.kill` on the writer's cgroup, then removes it once it is empty.
async fn remove_writer_cgroup(cgroups: &cgroup::Cgroups, m: MemberId) -> Result<(), BackendError> {
    if !cgroups.kill_and_wait(m, KILL_WAIT).await? {
        return Err(still_populated(m));
    }
    cgroups.remove(m)
}

/// Runs a filesystem call on a blocking thread, so a slow member-data filesystem holds no runtime
/// worker.
async fn off_runtime<T: Send + 'static>(
    f: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| Err(io::Error::other(e)))
}

/// [`make_ring_dir`] off the runtime.
async fn make_ring_dir_off_runtime(ring: &Path) -> io::Result<()> {
    let ring = ring.to_path_buf();
    off_runtime(move || make_ring_dir(&ring)).await
}

/// `rmdir` of a ring directory nothing has run in, off the runtime.
async fn remove_ring_dir_off_runtime(ring: &Path) -> io::Result<()> {
    let ring = ring.to_path_buf();
    off_runtime(move || fs::remove_dir(ring)).await
}
