// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Finding a sandbox's processes, and ending them.
//!
//! A `platformd` that is killed between a start and the record of it leaves a program that no record names. Its
//! arguments name the sandbox's directory, so it is found there. User code is found by a variable that it inherits.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::thread;
use std::time::{Duration, Instant};

use krishiv_platform_backend_common::procfs;
use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};

use crate::record::Program;

/// How often a wait looks again.
const PAUSE: Duration = Duration::from_millis(20);

/// The running programs of user `uid` that have `first` and `second` as two arguments in a row.
///
/// A program that has ended has no arguments any more, also before its parent has collected it.
pub(crate) fn find(uid: u32, first: &OsStr, second: &OsStr) -> io::Result<Vec<Program>> {
    search(uid, "cmdline", |line| {
        has_pair(line, first.as_bytes(), second.as_bytes())
    })
}

/// The running processes of user `uid` that were started with the variable `name` set to `value`, or with a variable
/// whose name only ends in `name`: the agent's `enter` step holds the user code's variables under longer names.
///
/// What cannot be read is not found: a process can drop the variable for those it starts, and can close its own.
pub(crate) fn find_marked(uid: u32, name: &str, value: &OsStr) -> io::Result<Vec<Program>> {
    let mark = [name.as_bytes(), b"=", value.as_bytes()].concat();
    search(uid, "environ", |variables| has_mark(variables, &mark))
}

/// The running processes of user `uid` whose `/proc/<pid>/<file>` is as `fits` wants it.
fn search(uid: u32, file: &str, fits: impl Fn(&[u8]) -> bool) -> io::Result<Vec<Program>> {
    let mut found = Vec::new();
    for entry in fs::read_dir("/proc")? {
        let name = entry?.file_name();
        let Some(pid) = name.to_str().and_then(|n| n.parse::<i32>().ok()) else {
            continue;
        };
        // The start time first: if the id is given to another process in between, the start time no longer fits.
        let Some((_, ticks)) = procfs::proc_stat(pid) else {
            continue;
        };
        // A process that ends while it is looked at is no error.
        let Ok(content) = fs::read(format!("/proc/{pid}/{file}")) else {
            continue;
        };
        if fits(&content) && runs_as(pid, uid) {
            found.push(Program { pid, ticks });
        }
    }
    Ok(found)
}

/// Whether the NUL-separated arguments `line` hold `first` and, right after it, `second`.
fn has_pair(line: &[u8], first: &[u8], second: &[u8]) -> bool {
    let args: Vec<&[u8]> = line.split(|b| *b == 0).collect();
    args.windows(2)
        .any(|pair| matches!(pair, [a, b] if *a == first && *b == second))
}

/// Whether one of the NUL-separated `variables` ends in `mark`, a name with its value.
fn has_mark(variables: &[u8], mark: &[u8]) -> bool {
    variables.split(|b| *b == 0).any(|v| v.ends_with(mark))
}

/// Whether process `pid` runs as user `uid`. The owner of `/proc/<pid>` does not say it: that is root for the agent,
/// which lets nobody trace it.
fn runs_as(pid: i32, uid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|l| l.strip_prefix("Uid:").map(str::to_owned))
        })
        .and_then(|uids| {
            uids.split_whitespace()
                .next()
                .and_then(|u| u.parse::<u32>().ok())
        })
        == Some(uid)
}

/// Sends `signal` to `program`; one that has ended is fine.
pub(crate) fn signal(program: Program, signal: Signal) -> io::Result<()> {
    let Some(pid) = Pid::from_raw(program.pid) else {
        return Ok(());
    };
    let fd = match pidfd_open(pid, PidfdFlags::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::SRCH) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    // Looked at with the descriptor open, so that the id cannot pass to another process before the signal.
    if !procfs::alive(program.pid, program.ticks) {
        return Ok(());
    }
    match pidfd_send_signal(&fd, signal) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Waits until none of `programs` runs, for at most `limit`; whether that is so.
pub(crate) fn wait_gone(programs: &[Program], limit: Duration) -> bool {
    wait_until(limit, || {
        // One that cannot be looked at still runs.
        !programs
            .iter()
            .any(|p| procfs::still_running(p.pid, p.ticks).unwrap_or(true))
    })
}

/// Looks at `done` until it holds, for at most `limit`; whether it did.
pub(crate) fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if done() {
            return true;
        }
        if start.elapsed() >= limit {
            return false;
        }
        thread::sleep(PAUSE);
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use super::*;

    #[test]
    fn a_program_is_found_by_its_arguments_and_ended() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("agent.json").into_os_string();
        let uid = rustix::process::getuid().as_raw();
        let mut child = std::process::Command::new("sh")
            .args(["-c", "read x", "name", "run"])
            .arg(&mark)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let found = find(uid, OsStr::new("run"), &mark).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            found.first().unwrap().pid,
            i32::try_from(child.id()).unwrap()
        );
        assert!(find(uid, &mark, OsStr::new("run")).unwrap().is_empty());
        assert!(find(uid + 1, OsStr::new("run"), &mark).unwrap().is_empty());

        // A start time that does not fit names another process, which is left alone.
        let other = found.first().map(|p| Program {
            ticks: p.ticks + 1,
            ..*p
        });
        signal(other.unwrap(), Signal::KILL).unwrap();
        assert!(!wait_gone(&found, Duration::ZERO));

        for program in &found {
            signal(*program, Signal::KILL).unwrap();
        }
        // Not collected yet, and still counted as gone.
        assert!(wait_gone(&found, Duration::from_secs(5)));
        assert!(find(uid, OsStr::new("run"), &mark).unwrap().is_empty());
        child.wait().unwrap();
    }

    #[test]
    fn a_process_is_found_by_the_variable_it_inherited() {
        let dir = tempfile::tempdir().unwrap();
        let uid = rustix::process::getuid().as_raw();
        let mut child = std::process::Command::new("sh")
            .args(["-c", "read x"])
            .env("LONGER_MARK", dir.path())
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let found = find_marked(uid, "MARK", dir.path().as_os_str()).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        for program in &found {
            signal(*program, Signal::KILL).unwrap();
        }
        assert!(wait_gone(&found, Duration::from_secs(5)));
        assert!(
            find_marked(uid, "MARK", dir.path().as_os_str())
                .unwrap()
                .is_empty()
        );
        child.wait().unwrap();
    }

    #[test]
    fn a_mark_is_a_whole_value() {
        assert!(has_mark(b"A=1\0MARK=/a/b\0", b"MARK=/a/b"));
        assert!(!has_mark(b"MARK=/a/b/c\0", b"MARK=/a/b"));
        assert!(!has_mark(b"", b"MARK=/a/b"));
    }

    #[test]
    fn two_arguments_count_only_in_a_row() {
        let line = b"agent\0run\0/a/agent.json\0";
        assert!(has_pair(line, b"run", b"/a/agent.json"));
        assert!(!has_pair(line, b"agent", b"/a/agent.json"));
        assert!(!has_pair(line, b"run", b"/a/agent"));
        assert!(!has_pair(b"", b"run", b"x"));
    }
}
