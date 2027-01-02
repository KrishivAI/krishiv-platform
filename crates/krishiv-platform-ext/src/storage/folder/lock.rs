// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One platform writer at a time in a folder, for the writes that look at a name before they change it.
//!
//! Two locks, taken in this order. One in this process, by the folder's device and inode. One between
//! processes, `flock(2)` on the folder's descriptor, which holds on a local file system. A network folder
//! differs: NFS has `flock` as a byte-range lock that needs a descriptor open for writing, which a folder never
//! has (`EBADF`), and other file systems answer `ENOLCK` or `EOPNOTSUPP`. There only the lock in this process
//! holds, and two processes on one root are left with the check on the way back of
//! [`TargetCondition::Etag`](super::TargetCondition::Etag): a newer write is not lost, but the slower copy may
//! answer late. Neither lock stops a compute, which writes the root directly.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rustix::fs::FlockOperation;
use rustix::io::Errno;

/// How long a writer waits for the folder before it fails and is retried later. A holder reads the target twice,
/// so this is past what a file of many gigabytes takes.
pub(super) const WAIT: Duration = Duration::from_secs(60);

thread_local! {
    /// [`WAIT`], unless a unit test of the wait itself set a shorter one for its own thread.
    pub(super) static WAIT_HERE: std::cell::Cell<Duration> = const { std::cell::Cell::new(WAIT) };
}

/// The folders held in this process.
static HELD: Mutex<Option<HashSet<FileId>>> = Mutex::new(None);
static FREED: Condvar = Condvar::new();

fn held() -> MutexGuard<'static, Option<HashSet<FileId>>> {
    // The set is changed by one insert or remove, so it is whole whatever panicked while it was locked.
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The folder's place in this process's set, freed on drop.
struct InProcess(FileId);

impl Drop for InProcess {
    fn drop(&mut self) {
        if let Some(set) = held().as_mut() {
            set.remove(&self.0);
        }
        FREED.notify_all();
    }
}

/// Both locks on one folder, released on drop.
pub(super) struct FolderLock<'a> {
    flocked: Option<BorrowedFd<'a>>,
    _process: InProcess,
}

impl Drop for FolderLock<'_> {
    fn drop(&mut self) {
        // Released before the process's place (a field, dropped after this), so the next writer here finds it
        // free. Closing the descriptor releases it too, so a failure changes nothing.
        if let Some(fd) = self.flocked {
            let _ = rustix::fs::flock(fd, FlockOperation::Unlock);
        }
    }
}

/// A file by its device and number. Systems differ in the integer types of `stat`, so both are widened.
pub(super) type FileId = (i128, i128);

/// [`FileId`] of a `stat`'s `st_dev` and `st_ino`.
pub(super) fn file_id(dev: impl Into<i128>, ino: impl Into<i128>) -> FileId {
    (dev.into(), ino.into())
}

impl<'a> FolderLock<'a> {
    /// Locks the folder `dir`, waiting at most `wait`; [`ErrorKind::WouldBlock`] when it stays held.
    pub(super) fn acquire(dir: &'a OwnedFd, wait: Duration) -> std::io::Result<Self> {
        use std::os::fd::AsFd as _;
        let busy = || {
            std::io::Error::new(
                ErrorKind::WouldBlock,
                "the folder is held by another writer",
            )
        };
        let until = Instant::now() + wait;
        let stat = rustix::fs::fstat(dir)?;
        let id = file_id(stat.st_dev, stat.st_ino);
        let mut set = held();
        while set.get_or_insert_default().contains(&id) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(busy());
            }
            set = FREED
                .wait_timeout(set, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        set.get_or_insert_default().insert(id);
        drop(set);
        let process = InProcess(id);
        // `flock` has no wait with a limit, so it is asked without blocking until the limit.
        let mut pause = Duration::from_millis(1);
        let flocked = loop {
            match rustix::fs::flock(dir, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => break Some(dir.as_fd()),
                Err(Errno::WOULDBLOCK) if Instant::now() < until => {
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(Duration::from_millis(50));
                }
                Err(Errno::WOULDBLOCK) => return Err(busy()),
                Err(Errno::INTR) => {}
                // A network folder without this lock: see the module doc.
                Err(Errno::BADF | Errno::NOLCK | Errno::OPNOTSUPP) => break None,
                Err(e) => return Err(e.into()),
            }
        };
        Ok(Self {
            flocked,
            _process: process,
        })
    }
}
