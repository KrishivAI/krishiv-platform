// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The processes of the sandbox: starting them, hearing that they ended, and ending them.
//!
//! The agent is the sandbox's first process, or asks the kernel to be treated like it (a "subreaper"): a process
//! whose parent ended becomes the agent's child. So "everything in the sandbox" is every descendant of the agent.
//!
//! A look through `/proc` is not the end of it: a process that starts another and ends is gone when the look comes to
//! it, and the new one was not there when the look began. The kernel's own answer is exact: the agent has no child
//! left. A parent's end hands its children over in one step, so as long as anything runs, the agent has a child.
//! [`Registry::kill_all`] goes on until it has that answer.
//!
//! What stays open: without a cgroup nothing forbids new processes while the old ones are ended. Code that starts the
//! next process in a session of its own every time, faster than the agent finds it, can last until [`KILL_LIMIT`] and
//! past the agent's exit. A backend that gives the sandbox a cgroup, a pid namespace or a container does not have
//! this: the group takes no new process, or the kernel ends all with the agent.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use rustix::process::{Pid, PidfdFlags, Signal, WaitOptions};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;

/// How long [`Registry::kill_all`] tries. A process that waits for a broken disk cannot be ended at all.
const KILL_LIMIT: Duration = Duration::from_secs(30);
/// Looks at the agent's own children between two looks through all of `/proc`, which take much longer.
const ROUNDS: u32 = 100;
/// The pause after each of them.
const ROUND: Duration = Duration::from_micros(200);

/// One process as `/proc/<pid>/stat` shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stat {
    pid: i32,
    parent: i32,
    zombie: bool,
    /// When it started, in clock ticks since the boot: with the pid, it names one process for good.
    start: u64,
}

fn stat(pid: i32) -> Option<Stat> {
    parse(
        pid,
        &std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?,
    )
}

fn parse(pid: i32, text: &str) -> Option<Stat> {
    // The second field is the program's name in brackets. The program chooses it, brackets and spaces included.
    let mut fields = text.rsplit_once(')')?.1.split_ascii_whitespace();
    let zombie = matches!(fields.next()?, "Z" | "X");
    let parent = fields.next()?.parse().ok()?;
    let start = fields.nth(17)?.parse().ok()?;
    Some(Stat {
        pid,
        parent,
        zombie,
        start,
    })
}

/// The descendants of `root` that still run.
fn descendants(root: i32) -> Vec<Stat> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut children: BTreeMap<i32, Vec<Stat>> = BTreeMap::new();
    for entry in entries.flatten() {
        let pid = entry.file_name().to_str().and_then(|n| n.parse().ok());
        if let Some(stat) = pid.and_then(stat) {
            children.entry(stat.parent).or_default().push(stat);
        }
    }
    let mut found = Vec::new();
    let mut seen = HashSet::from([root]);
    let mut next = vec![root];
    while let Some(parent) = next.pop() {
        for child in children.remove(&parent).unwrap_or_default() {
            if seen.insert(child.pid) {
                next.push(child.pid);
                if !child.zombie {
                    found.push(child);
                }
            }
        }
    }
    found
}

/// Sends a signal to exactly this process, not to a later one with its number.
fn send(to: Stat, what: Signal) {
    let Some(pid) = Pid::from_raw(to.pid) else {
        return;
    };
    let same = || stat(to.pid).is_some_and(|now| now.start == to.start);
    match rustix::process::pidfd_open(pid, PidfdFlags::empty()) {
        Ok(fd) if same() => {
            let _ = rustix::process::pidfd_send_signal(&fd, what);
        }
        // gVisor has no pidfd. There the moment between the look and the signal stays.
        Err(rustix::io::Errno::NOSYS) if same() => {
            let _ = rustix::process::kill_process(pid, what);
        }
        _ => {}
    }
}

fn own() -> i32 {
    rustix::process::getpid().as_raw_nonzero().get()
}

/// Asks everything in the sandbox to end.
pub(crate) fn terminate_all() {
    for process in descendants(own()) {
        send(process, Signal::TERM);
    }
}

/// Whether anything in the sandbox runs.
pub(crate) fn any() -> bool {
    !descendants(own()).is_empty()
}

/// The agent's own children, the inherited ones and the ended ones too. Nothing where the kernel does not list them.
fn children() -> Vec<Pid> {
    let mut found = Vec::new();
    // An orphan goes to any thread of the agent.
    let threads = std::fs::read_dir("/proc/self/task").into_iter().flatten();
    for thread in threads.flatten() {
        let text = std::fs::read_to_string(thread.path().join("children")).unwrap_or_default();
        let pids = text.split_ascii_whitespace().filter_map(|p| p.parse().ok());
        found.extend(pids.filter_map(Pid::from_raw));
    }
    found
}

/// As long as it lives, the sandbox's cgroup takes no new process: every `fork` in it fails. Best effort, as the
/// group may be read-only to the agent.
struct NoNewProcesses {
    file: PathBuf,
    before: String,
}

impl NoNewProcesses {
    fn begin(cgroup: &Path) -> Option<Self> {
        let file = cgroup.join("pids.max");
        let before = std::fs::read_to_string(&file).ok()?;
        // Another call is at it and puts the old limit back.
        if before.trim() == "0" {
            return None;
        }
        std::fs::write(&file, "0").ok()?;
        Some(Self { file, before })
    }
}

impl Drop for NoNewProcesses {
    /// The agent needs threads of its own until it exits. The registry is closed, so no user code starts again.
    fn drop(&mut self) {
        let _ = std::fs::write(&self.file, self.before.trim());
    }
}

/// What may still be started. It only goes up.
const OPEN: u8 = 0;
/// Nothing: the deadline passed, and everything is being ended.
const CLEARING: u8 = 1;
/// Only what reads the sandbox's files.
const FILES: u8 = 2;
/// Nothing, for good.
const CLOSED: u8 = 3;

type Waiting = HashMap<i32, oneshot::Sender<ExitStatus>>;

/// Collects the children that ended, the ones the agent only inherited too. Whether the agent has no child left.
fn collect(waiting: &mut Waiting) -> bool {
    loop {
        match rustix::process::wait(WaitOptions::NOHANG) {
            Ok(Some((pid, status))) => {
                if let Some(tx) = waiting.remove(&pid.as_raw_nonzero().get()) {
                    // The wait status by its parts: the kernel's layout of it.
                    let raw = status
                        .terminating_signal()
                        .unwrap_or_else(|| status.exit_status().unwrap_or_default() << 8);
                    let _ = tx.send(ExitStatus::from_raw(raw));
                }
            }
            Ok(None) => return false,
            Err(e) => return e == rustix::io::Errno::CHILD,
        }
    }
}

/// The processes the agent started itself and has not yet collected.
#[derive(Debug, Default)]
pub(crate) struct Registry {
    waiting: Mutex<Waiting>,
    /// [`OPEN`], [`CLEARING`], [`FILES`] or [`CLOSED`].
    state: AtomicU8,
    cgroup: Option<PathBuf>,
}

impl Registry {
    /// `cgroup` is the sandbox's, where the agent can see one.
    pub(crate) fn new(cgroup: Option<PathBuf>) -> Self {
        Self {
            cgroup,
            ..Self::default()
        }
    }

    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts a process. From here on [`Self::reap`] collects it, not the [`Child`].
    /// `reads` is a helper that only reads files: it starts after [`Self::open_files`], too.
    pub(crate) fn spawn(
        self: &Arc<Self>,
        command: &mut Command,
        reads: bool,
    ) -> io::Result<(Child, Running)> {
        // Held over the start: when `exec` fails the standard library collects the child itself, and `reap` must not
        // take it first.
        let mut waiting = self.lock();
        let state = self.state.load(Ordering::SeqCst);
        if state != OPEN && !(reads && state == FILES) {
            return Err(io::Error::other("the sandbox is stopping"));
        }
        let child = command.spawn()?;
        let pid = i32::try_from(child.id()).map_err(io::Error::other)?;
        let (tx, rx) = oneshot::channel();
        waiting.insert(pid, tx);
        drop(waiting);
        Ok((
            child,
            Running {
                pid,
                registry: Arc::clone(self),
                ended: rx,
            },
        ))
    }

    /// From here on nothing is started.
    pub(crate) fn close(&self) {
        self.raise(CLOSED);
    }

    /// The deadline: nothing is started, unless [`Self::open_files`] follows.
    pub(crate) fn clear(&self) {
        self.raise(CLEARING);
    }

    /// After [`Self::clear`] and [`Self::kill_all`]: what reads files may be started until [`Self::close`]. `false`
    /// when that came first.
    pub(crate) fn open_files(&self) -> bool {
        self.state
            .compare_exchange(CLEARING, FILES, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    fn raise(&self, to: u8) {
        self.state.fetch_max(to, Ordering::SeqCst);
        // A start that did not see it is over once the lock is free. Not for ever: the deadline calls this, and it
        // waits for nobody.
        for _ in 0..100 {
            match self.waiting.try_lock() {
                Err(TryLockError::WouldBlock) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => return,
            }
        }
    }

    /// Whether no user code is started any more.
    pub(crate) fn closed(&self) -> bool {
        self.state.load(Ordering::SeqCst) != OPEN
    }

    /// Whether the deadline is ending everything now.
    pub(crate) fn clearing(&self) -> bool {
        self.state.load(Ordering::SeqCst) == CLEARING
    }

    /// Collects every ended child. Runs as long as the agent.
    pub(crate) async fn reap(&self) -> io::Result<()> {
        let mut children = signal(SignalKind::child())?;
        loop {
            collect(&mut self.lock());
            if children.recv().await.is_none() {
                return Err(io::Error::other("no more signals"));
            }
        }
    }

    /// Ends everything in the sandbox, after [`Self::close`] or [`Self::clear`]. `false` when something is left after [`KILL_LIMIT`].
    ///
    /// It writes no message: the deadline calls it, and user code can have a write to the agent's log wait for ever.
    #[must_use]
    pub(crate) fn kill_all(&self) -> bool {
        let begun = Instant::now();
        let _closed = self.cgroup.as_deref().and_then(NoNewProcesses::begin);
        loop {
            for process in descendants(own()) {
                send(process, Signal::KILL);
            }
            for _ in 0..ROUNDS {
                if self.kill_children() {
                    return true;
                }
                std::thread::sleep(ROUND);
            }
            if begun.elapsed() > KILL_LIMIT {
                return false;
            }
        }
    }

    /// Ends the agent's children with their groups, and collects what ended. Whether no child is left.
    fn kill_children(&self) -> bool {
        // Nobody else may collect a child between the look and the signal: its number would be free for another
        // process. A start that hangs holds the lock; the look through `/proc` ends it.
        let mut waiting = match self.waiting.try_lock() {
            Ok(waiting) => waiting,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        let agent = rustix::process::getpgrp();
        for child in children() {
            // A signal to a group reaches a process that is being started in it, too. The agent's own group is also
            // the launcher's; user code has a session of its own (`enter`) and cannot get into that group.
            if let Ok(group) = rustix::process::getpgid(Some(child))
                && group != agent
            {
                let _ = rustix::process::kill_process_group(group, Signal::KILL);
            }
            let _ = rustix::process::kill_process(child, Signal::KILL);
        }
        collect(&mut waiting)
    }
}

/// A process the agent started. Dropping it ends the process and what it started.
#[derive(Debug)]
pub(crate) struct Running {
    pid: i32,
    registry: Arc<Registry>,
    ended: oneshot::Receiver<ExitStatus>,
}

impl Running {
    /// Waits for the end. May be dropped and called again until it has answered.
    pub(crate) async fn ended(&mut self) -> io::Result<ExitStatus> {
        (&mut self.ended)
            .await
            .map_err(|_| io::Error::other("the end of the process was missed"))
    }

    /// Ends the process, its group and its descendants. Nothing once it was collected: the number may be another's.
    ///
    /// A process that left the group and whose parent ended is not found here. It lives until the sandbox stops.
    pub(crate) fn kill(&self) {
        let waiting = self.registry.lock();
        if !waiting.contains_key(&self.pid) {
            return;
        }
        if let Some(pid) = Pid::from_raw(self.pid) {
            let below = descendants(self.pid);
            // `enter` made it the leader of its group.
            let _ = rustix::process::kill_process_group(pid, Signal::KILL);
            let _ = rustix::process::kill_process(pid, Signal::KILL);
            for process in below {
                send(process, Signal::KILL);
            }
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::{Stat, parse};

    #[test]
    fn a_program_cannot_hide_behind_its_name() {
        let rest = "S 7 41 41 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 987654 1 1";
        let expected = Some(Stat {
            pid: 41,
            parent: 7,
            zombie: false,
            start: 987_654,
        });
        assert_eq!(parse(41, &format!("41 (python3) {rest}")), expected);
        assert_eq!(parse(41, &format!("41 (a) Z 1 (b) {rest}")), expected);
        assert_eq!(parse(41, "41 (cut) S 7"), None);
    }
}
