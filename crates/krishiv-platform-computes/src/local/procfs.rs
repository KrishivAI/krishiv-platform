// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! What the `local` backend reads of a process from `/proc`: its state and start time, whether it is still the
//! recorded one, and the boot id that ties a record to this boot.

use std::fs;
use std::io;

use super::unavailable;
use crate::backend::BackendError;

/// Where the kernel gives the boot id: a fresh one at every boot.
pub(super) const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

/// The host's boot id, or `None` when it does not read (it is then never compared).
pub(super) fn boot_id() -> Option<String> {
    fs::read_to_string(BOOT_ID)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Whether a record of boot `recorded` is of this boot: `false` only when both ids read and differ (a pid and
/// start time of another boot name no process of this one, so nothing is signalled by them).
pub(super) fn same_boot(recorded: Option<&str>) -> bool {
    match (recorded, boot_id()) {
        (Some(then), Some(now)) => then == now,
        _ => true,
    }
}

/// A process's state letter and start time in clock ticks since boot (`/proc/<pid>/stat` fields 3 and 22);
/// `None` when there is no such process.
pub(super) fn proc_stat(pid: i32) -> Option<(char, u64)> {
    parse_stat(&fs::read(format!("/proc/{pid}/stat")).ok()?)
}

/// State and start ticks of a `/proc/<pid>/stat` record. The command name (field 2) is raw bytes in parentheses
/// and may hold spaces, parentheses or bytes that are not UTF-8: only the ASCII fields after the last `)` are
/// read.
pub(super) fn parse_stat(stat: &[u8]) -> Option<(char, u64)> {
    let close = stat.iter().rposition(|&b| b == b')')?;
    let rest = std::str::from_utf8(&stat[close + 1..]).ok()?;
    let mut fields = rest.split_ascii_whitespace();
    let state = fields.next()?.chars().next()?;
    let start = fields.nth(18)?.parse().ok()?;
    Some((state, start))
}

/// Whether the recorded process is alive and still ours: same start time, not a zombie.
pub(super) fn alive(pid: i32, start_ticks: u64) -> bool {
    matches!(proc_stat(pid), Some((state, start)) if start == start_ticks && state != 'Z' && state != 'X')
}

/// [`alive`] that tells a process gone from a status that did not read: `Ok(false)` only when `/proc` says the pid
/// is gone, or names another process or a zombie; any other read failure is an error, never an exit (CodeRabbit
/// A transient failure must not let the caller remove what a live process writes).
pub(super) fn still_running(pid: i32, start_ticks: u64) -> Result<bool, BackendError> {
    match fs::read(format!("/proc/{pid}/stat")) {
        Ok(stat) => match parse_stat(&stat) {
            Some((state, start)) => Ok(start == start_ticks && state != 'Z' && state != 'X'),
            None => Err(BackendError::Unavailable {
                reason: format!("/proc/{pid}/stat did not parse"),
            }),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc_esrch()) => {
            Ok(false)
        }
        Err(e) => Err(unavailable(&format!("/proc/{pid}/stat"), &e)),
    }
}

/// `ESRCH`: a `/proc/<pid>` file read while its process exits.
pub(super) fn libc_esrch() -> i32 {
    rustix::io::Errno::SRCH.raw_os_error()
}
