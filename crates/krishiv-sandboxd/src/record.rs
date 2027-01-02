// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! Leaves the record of the end ([`EndRecord`]), for a launcher that learns how the command ended although nobody was
//! connected then. It goes to one of two places:
//!
//! - the agent's standard input, the writing end of a pipe of a launcher that keeps the sandbox's log. No process of
//!   the user code gets it: each is started with an input of its own.
//! - a file, for a launcher that looks once the agent is gone.

use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::fs::{FileExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use krishiv_sandbox_protocol::{AgentConfig, End, EndRecord};
use rustix::fs::{FileType, OFlags};

/// The one record of a sandbox.
#[derive(Debug)]
pub(crate) struct Record {
    /// Where a record is still to go.
    owed: Mutex<Option<To>>,
    /// The end that came first, also where no place takes a record.
    first: OnceLock<End>,
}

#[derive(Debug)]
enum To {
    Stdin,
    /// The open file has its full length already, under another name than `path`: user code that fills the disk
    /// cannot keep the record out.
    File {
        open: File,
        made: PathBuf,
        path: PathBuf,
    },
}

impl Record {
    /// Looks whether the place the configuration names can take the record.
    pub(crate) fn new(config: &AgentConfig) -> Result<Self, String> {
        let to = match &config.end_file {
            Some(path) => Some(
                prepare(path).map_err(|e| format!("the file for the record of the end: {e}"))?,
            ),
            None if config.end_on_stdin => {
                check(rustix::stdio::stdin())?;
                Some(To::Stdin)
            }
            None => None,
        };
        Ok(Self {
            owed: Mutex::new(to),
            first: OnceLock::new(),
        })
    }

    /// Sends the record, the first time only: what ended first is how the sandbox ended.
    pub(crate) fn send(&self, end: End, at_ms: i64) -> io::Result<()> {
        let mut owed = self.owed.lock().unwrap_or_else(PoisonError::into_inner);
        self.first.get_or_init(|| end);
        let record = EndRecord { end, at_ms }.encode();
        match owed.take() {
            None => Ok(()),
            // It fits into the empty pipe, so this does not wait, and a pipe takes it whole.
            Some(To::Stdin) => Ok(rustix::io::write(rustix::stdio::stdin(), &record).map(drop)?),
            // Not waiting for the disk: the launcher reads it from the same kernel, and the deadline must not wait.
            Some(To::File { open, made, path }) => {
                open.write_all_at(&record, 0)?;
                std::fs::rename(made, path)
            }
        }
    }

    /// How the sandbox ended, once something did.
    pub(crate) fn first(&self) -> Option<End> {
        self.first.get().copied()
    }
}

fn prepare(path: &Path) -> io::Result<To> {
    let mut made = path.as_os_str().to_owned();
    made.push(".new");
    let made = PathBuf::from(made);
    let open = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&made)?;
    open.write_all_at(&[0; EndRecord::LEN], 0)?;
    Ok(To::File {
        open,
        made,
        path: path.to_owned(),
    })
}

fn check(pipe: impl AsFd) -> Result<(), String> {
    let failed = |e| format!("standard input, for the record of the end: {e}");
    let kind = FileType::from_raw_mode(rustix::fs::fstat(&pipe).map_err(failed)?.st_mode);
    let mode = rustix::fs::fcntl_getfl(&pipe).map_err(failed)? & OFlags::RWMODE;
    if kind != FileType::Fifo || mode != OFlags::WRONLY {
        return Err(
            "standard input is not the writing end of a pipe, for the record of the end".to_owned(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "test code")]

    use super::*;

    #[test]
    fn only_the_writing_end_of_a_pipe_takes_the_record() {
        let (reading, writing) = std::io::pipe().unwrap();
        assert!(check(&writing).is_ok());
        assert!(check(&reading).is_err());
        assert!(
            check(
                std::fs::File::options()
                    .write(true)
                    .open("/dev/null")
                    .unwrap()
            )
            .is_err()
        );
    }

    #[test]
    fn the_file_is_there_once_something_ended_and_keeps_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("end");
        let record = Record {
            owed: Mutex::new(Some(prepare(&path).unwrap())),
            first: OnceLock::new(),
        };
        assert!(!path.exists());
        record.send(End::Exited(3), 5).unwrap();
        record.send(End::Deadline, 6).unwrap();
        assert_eq!(record.first(), Some(End::Exited(3)));
        let read = EndRecord::decode(&std::fs::read(&path).unwrap().try_into().unwrap());
        assert_eq!(
            read,
            Some(EndRecord {
                end: End::Exited(3),
                at_ms: 5
            })
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
