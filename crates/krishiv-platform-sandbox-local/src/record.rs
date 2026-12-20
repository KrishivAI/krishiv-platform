// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `sandbox.json`: what the backend keeps about a sandbox, in the sandbox's own directory.
//!
//! It is written twice: before anything is started, without a process, and again once the process runs. So a record
//! without a process is a create that was cut off, and a directory without a record never had a process.

use std::io;
use std::path::Path;

use jiff::Timestamp;
use krishiv_platform_backend_common::{files, procfs};
use krishiv_platform_sandbox_backend::SandboxError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::unavailable;

/// The record's file name.
const FILE: &str = "sandbox.json";
/// The shape below. A record with another number is left as it is and reported, never removed.
const VERSION: u16 = 1;

/// One sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record {
    version: u16,
    install: String,
    /// The hash of the spec the sandbox was made from.
    pub(crate) spec_hash: String,
    /// When `create` wrote the first record, in microseconds since 1970-01-01 UTC.
    created_at_us: i64,
    /// Whether the sandbox may open network sockets.
    pub(crate) inet: bool,
    /// The running programs, once they were started.
    pub(crate) process: Option<Process>,
}

/// The agent and the log writer of a sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Process {
    /// The agent.
    pub(crate) agent: Program,
    /// The log writer.
    pub(crate) writer: Program,
    /// The boot they belong to; a process id of another boot names nothing.
    boot_id: Option<String>,
}

/// A process, told apart from a later one with the same id by its start time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Program {
    /// Its process id.
    pub(crate) pid: i32,
    /// Its start time in clock ticks since the boot.
    pub(crate) ticks: u64,
}

impl Process {
    /// The two programs, of this boot.
    pub(crate) fn new(agent: Program, writer: Program) -> Self {
        Self {
            agent,
            writer,
            boot_id: procfs::boot_id(),
        }
    }

    /// Whether one of this process's programs, `program`, still runs.
    pub(crate) fn runs(&self, program: Program) -> Result<bool, SandboxError> {
        if !procfs::same_boot(self.boot_id.as_deref()) {
            return Ok(false);
        }
        procfs::still_running(program.pid, program.ticks).map_err(crate::shared)
    }
}

impl Record {
    /// A sandbox that is about to be started.
    pub(crate) fn new(install: Uuid, spec_hash: &str, inet: bool) -> Self {
        Self {
            version: VERSION,
            install: install.to_string(),
            spec_hash: spec_hash.to_owned(),
            created_at_us: Timestamp::now().as_microsecond(),
            inet,
            process: None,
        }
    }

    /// Whether `install` made it.
    pub(crate) fn is_of(&self, install: Uuid) -> bool {
        self.install == install.to_string()
    }

    /// When it was made.
    pub(crate) fn created_at(&self) -> Result<Timestamp, SandboxError> {
        Timestamp::from_microsecond(self.created_at_us).map_err(|e| {
            unavailable(format!(
                "a sandbox record's creation time is not a time: {e}"
            ))
        })
    }

    /// Writes it into the sandbox's directory, in one step.
    pub(crate) fn write(&self, dir: &Path) -> Result<(), SandboxError> {
        let path = dir.join(FILE);
        let bytes = serde_json::to_vec(self)
            .map_err(|e| unavailable(format!("the sandbox record: {e}")))?;
        files::write_replace(&path, &bytes, 0o600)
            .map_err(|e| unavailable(format!("{}: {e}", path.display())))
    }

    /// Reads the record of the sandbox in `dir`; `None` when there is none.
    ///
    /// # Errors
    /// `Unavailable` for a record that cannot be read or understood: it may be of a sandbox that still runs.
    pub(crate) fn read(dir: &Path) -> Result<Option<Self>, SandboxError> {
        let path = dir.join(FILE);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(unavailable(format!("{}: {e}", path.display()))),
        };
        let record: Self = serde_json::from_slice(&bytes)
            .map_err(|e| unavailable(format!("{}: {e}", path.display())))?;
        if record.version != VERSION {
            return Err(unavailable(format!(
                "{} has version {}; this platformd knows version {VERSION}",
                path.display(),
                record.version
            )));
        }
        Ok(Some(record))
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use super::*;

    #[test]
    fn a_record_is_read_back_and_another_version_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Record::read(dir.path()).unwrap(), None);

        let install = Uuid::from_u128(7);
        let mut record = Record::new(install, "abc", true);
        record.process = Some(Process::new(
            Program { pid: 10, ticks: 20 },
            Program { pid: 11, ticks: 21 },
        ));
        record.write(dir.path()).unwrap();
        assert_eq!(Record::read(dir.path()).unwrap(), Some(record.clone()));
        assert!(record.is_of(install));
        assert!(!record.is_of(Uuid::from_u128(8)));

        record.version = 2;
        record.write(dir.path()).unwrap();
        let refused = Record::read(dir.path()).unwrap_err();
        assert!(refused.is_retryable(), "{refused}");
        std::fs::write(dir.path().join(FILE), b"no json").unwrap();
        Record::read(dir.path()).unwrap_err();
    }

    #[test]
    fn a_process_of_another_boot_does_not_run() {
        let me = i32::try_from(std::process::id()).unwrap();
        let (_, ticks) = procfs::proc_stat(me).unwrap();
        let program = Program { pid: me, ticks };
        let mut process = Process::new(program, program);
        assert!(process.runs(program).unwrap());
        process.boot_id = Some("another boot".to_owned());
        assert!(!process.runs(program).unwrap());
    }
}
