// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The hard deadline: a thread of its own that shares nothing with the channels, so a full queue, a slow peer or a
//! fault there cannot hold it up. It goes by the wall clock and looks again every second, because a machine that
//! slept or a corrected clock moves the time under a longer wait.
//!
//! Where the command had ended before the deadline, its files stay readable for [`READABLE`]: the manager looks at a
//! sandbox only now and then, and has yet to learn of that end and to fetch what the command left. Nothing else runs
//! in that time.
//!
//! The thread writes no message: the agent's standard error is also the command's, and user code can fill it or close
//! its other end. The exit code says what happened.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use krishiv_sandbox_protocol::End;

use crate::processes::Registry;
use crate::record::Record;

/// Exit code: the deadline passed, and everything in the sandbox was ended.
pub const DEADLINE: u8 = 124;

/// How long the files of a command that ended before the deadline can be read after it: the manager's pause between two
/// looks, and the time it goes on asking for a file.
const READABLE: Duration = Duration::from_secs(30);

/// Milliseconds since 1970-01-01 UTC.
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(i64::MAX) // a clock before 1970 is wrong: end rather than run without a limit
}

#[derive(Debug)]
pub(crate) struct Deadline {
    at_ms: Mutex<i64>,
    changed: Condvar,
}

impl Deadline {
    /// Starts the thread.
    pub(crate) fn start(
        at_ms: i64,
        registry: Arc<Registry>,
        record: Arc<Record>,
    ) -> std::io::Result<Arc<Self>> {
        let deadline = Arc::new(Self {
            at_ms: Mutex::new(at_ms),
            changed: Condvar::new(),
        });
        let watched = Arc::clone(&deadline);
        std::thread::Builder::new()
            .name("deadline".to_owned())
            .spawn(move || {
                watched.wait();
                registry.clear();
                // What is left after its limit cannot be ended. The launcher ends the cgroup or the container.
                let cleared = registry.kill_all();
                // Without a record the launcher goes by the exit code.
                let _ = record.send(End::Deadline, now_ms());
                let ended_before = record.first().is_some_and(|end| end != End::Deadline);
                // Not when a stop is at it: then the manager has what it wants.
                if cleared && ended_before && registry.open_files() {
                    std::thread::sleep(READABLE);
                    registry.close();
                    let _ = registry.kill_all();
                }
                std::process::exit(i32::from(DEADLINE));
            })?;
        Ok(deadline)
    }

    pub(crate) fn set(&self, at_ms: i64) {
        *self.at_ms.lock().unwrap_or_else(PoisonError::into_inner) = at_ms;
        self.changed.notify_all();
    }

    fn wait(&self) {
        let mut at = self.at_ms.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let left = u64::try_from(at.saturating_sub(now_ms())).unwrap_or(0);
            if left == 0 {
                return;
            }
            let pause = Duration::from_millis(left.min(1000));
            at = self
                .changed
                .wait_timeout(at, pause)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}
