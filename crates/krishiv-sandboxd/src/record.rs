// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! Sends the record of the end ([`EndRecord`]), for a launcher that keeps the sandbox's log: it learns how the command
//! ended although nobody was connected then. The pipe is the agent's standard input, which no process of the user
//! code gets: each is started with an input of its own.

use std::os::fd::AsFd;
use std::sync::{Mutex, PoisonError};

use krishiv_sandbox_protocol::{End, EndRecord};
use rustix::fs::{FileType, OFlags};

/// The one record of a sandbox.
#[derive(Debug)]
pub(crate) struct Record {
    /// Whether a record is still to be sent.
    owed: Mutex<bool>,
}

impl Record {
    /// With `on`, standard input has to be the writing end of a pipe.
    pub(crate) fn new(on: bool) -> Result<Self, String> {
        if on {
            check(rustix::stdio::stdin())?;
        }
        Ok(Self {
            owed: Mutex::new(on),
        })
    }

    /// Sends the record, the first time only: what ended first is how the sandbox ended.
    pub(crate) fn send(&self, end: End, at_ms: i64) {
        let mut owed = self.owed.lock().unwrap_or_else(PoisonError::into_inner);
        if !std::mem::take(&mut *owed) {
            return;
        }
        let record = EndRecord { end, at_ms }.encode();
        // It fits into the empty pipe, so this does not wait, and a pipe takes it whole.
        if let Err(e) = rustix::io::write(rustix::stdio::stdin(), &record) {
            eprintln!("krishiv-sandboxd: the record of the end was not sent: {e}");
        }
    }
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
#[expect(clippy::unwrap_used, reason = "test code")]
mod tests {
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
}
