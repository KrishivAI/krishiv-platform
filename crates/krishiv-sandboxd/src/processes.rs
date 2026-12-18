// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The processes of the sandbox: starting them, hearing that they ended, and ending them.
//!
//! The agent is the sandbox's first process, or asks the kernel to be treated like it (a "subreaper"): a process
//! whose parent ended becomes the agent's child. So "everything in the sandbox" is every descendant of the agent.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rustix::process::{Pid, PidfdFlags, Signal, WaitOptions};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;

/// How long [`kill_all`] tries. A process that waits for a broken disk cannot be ended at all.
const KILL_LIMIT: Duration = Duration::from_secs(30);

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

/// Ends everything in the sandbox. It looks again until nothing is left, as a process may start others meanwhile.
pub(crate) fn kill_all() {
    let begun = Instant::now();
    loop {
        let left = descendants(own());
        if left.is_empty() {
            return;
        }
        if begun.elapsed() > KILL_LIMIT {
            eprintln!("krishiv-sandboxd: {} processes do not end", left.len());
            return;
        }
        for process in left {
            send(process, Signal::KILL);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

type Waiting = HashMap<i32, oneshot::Sender<ExitStatus>>;

/// The processes the agent started itself and has not yet collected.
#[derive(Debug, Default)]
pub(crate) struct Registry {
    waiting: Mutex<Waiting>,
    closed: AtomicBool,
}

impl Registry {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts a process. From here on [`Self::reap`] collects it, not the [`Child`].
    pub(crate) fn spawn(self: &Arc<Self>, command: &mut Command) -> io::Result<(Child, Running)> {
        // Held over the start: when `exec` fails the standard library collects the child itself, and `reap` must not
        // take it first.
        let mut waiting = self.lock();
        if self.closed() {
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
        self.closed.store(true, Ordering::SeqCst);
        // A start that did not see it is over once the lock is free. Not for ever: the deadline calls this, and it
        // waits for nobody.
        for _ in 0..100 {
            match self.waiting.try_lock() {
                Err(std::sync::TryLockError::WouldBlock) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => return,
            }
        }
    }

    pub(crate) fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Collects every ended child, the ones the agent only inherited too. Runs as long as the agent.
    pub(crate) async fn reap(&self) -> io::Result<()> {
        let mut children = signal(SignalKind::child())?;
        loop {
            {
                let mut waiting = self.lock();
                while let Ok(Some((pid, status))) = rustix::process::wait(WaitOptions::NOHANG) {
                    if let Some(tx) = waiting.remove(&pid.as_raw_nonzero().get()) {
                        // The wait status by its parts: the kernel's layout of it.
                        let raw = status
                            .terminating_signal()
                            .unwrap_or_else(|| status.exit_status().unwrap_or_default() << 8);
                        let _ = tx.send(ExitStatus::from_raw(raw));
                    }
                }
            }
            if children.recv().await.is_none() {
                return Err(io::Error::other("no more signals"));
            }
        }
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
