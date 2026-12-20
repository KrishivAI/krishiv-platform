// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The log writer's rings ("The log writer").
//!
//! A **ring** is two segment files in one directory, `<prefix>.0` and `<prefix>.1` (`log.*` for a log ring,
//! `events.*` for a member's event ring after CM-E3). Each segment is a [`header::Header`] of [`HEADER_LEN`] bytes
//! and then whole lines. The writer changes segment only after a line end once the live segment holds
//! [`SEGMENT_CAP`] data bytes: it truncates the other segment, writes its header with the next generation and goes
//! on there. **So a ring never holds more than `2 × (HEADER_LEN + SEGMENT_CAP + one line)` bytes**, whatever is
//! printed and however long nobody reads. A log line with no end within [`MAX_LOG_LINE`] bytes is cut there with
//! a `\n`; an event line longer than [`MAX_EVENT_LINE`] is dropped whole and counted.
//!
//! - [`writer::RingWriter`]: one per ring in its whole life ([`make_ring_dir`] refuses an existing directory and
//!   the segment files are created exclusively). A failed or short write drops the lines it held, counts them,
//!   truncates back to the last line end and never stops reading.
//! - [`reader::read`]: the collector's read: header, data, header again; whole lines only; a segment whose
//!   generation changed under the read is thrown away and counted as overwritten.
//! - [`cli::main`]: the `krishiv-logwriter` process the launch step starts (its binary is computes'); it reads
//!   standard input into a ring and writes the clean-end mark when the pipe ends.

pub mod cli;
pub mod header;
pub mod reader;
pub mod writer;

mod crc32c;

use std::io;
use std::path::Path;

pub use header::HEADER_LEN;

/// The data bytes a segment holds before the writer changes to the other one: 16 MiB.
pub const SEGMENT_CAP: u64 = 16 << 20;
/// The longest log line, its `\n` included: 64 KiB. A longer one is cut here.
pub const MAX_LOG_LINE: usize = 64 << 10;
/// The longest event record, its `\n` included: 1 MiB. A longer one is dropped whole.
pub const MAX_EVENT_LINE: usize = 1 << 20;

/// What a ring holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingKind {
    /// Output lines of a member or sandbox; files `log.0`, `log.1`.
    Log,
    /// A member's event records, one JSON line each; files `events.0`, `events.1`.
    Event,
}

impl RingKind {
    /// The segment files' name prefix.
    #[must_use]
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Log => "log",
            Self::Event => "events",
        }
    }

    /// The longest line this kind keeps, its `\n` included.
    #[must_use]
    pub const fn max_line(self) -> usize {
        match self {
            Self::Log => MAX_LOG_LINE,
            Self::Event => MAX_EVENT_LINE,
        }
    }

    /// The segment file of `generation` (1 is the first): generations alternate between `.0` and `.1`.
    #[must_use]
    pub fn segment_name(self, generation: u64) -> String {
        format!("{}.{}", self.prefix(), generation.wrapping_sub(1) % 2)
    }
}

/// How a writer ended, as its live log segment's header says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// It read its pipes to their end and wrote everything it could (`ended: pipes_closed`).
    PipesClosed,
}

/// The size of a [`Closing`] note.
pub const NOTE_LEN: usize = 16;

/// What a writer adds to its end mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Closing {
    /// When the pipes closed, in milliseconds since 1970-01-01 UTC.
    pub at_ms: i64,
    /// The record that came on the writer's second pipe (`--note-on-stdout`): how the work in a sandbox ended, as its
    /// agent wrote it. The writer keeps the bytes and does not read them; `None` when none came.
    pub note: Option<[u8; NOTE_LEN]>,
}

/// The writer's cumulative drop counters, carried in every header it writes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DropCounters {
    /// Bytes read from the pipe and dropped on a failed write (`ENOSPC`, `EIO`).
    pub write_error_bytes: u64,
    /// Whole event lines among them (an event ring only).
    pub write_error_records: u64,
    /// Event lines over [`MAX_EVENT_LINE`], dropped whole.
    pub oversize_records: u64,
}

impl DropCounters {
    /// The increase from `shipped` to `self`, or `None` when any counter is lower (a header from an older pass
    /// or from another writer: the collector never ships a decrease and leaves it to the next pass).
    #[must_use]
    pub fn increase_since(&self, shipped: &Self) -> Option<Self> {
        Some(Self {
            write_error_bytes: self
                .write_error_bytes
                .checked_sub(shipped.write_error_bytes)?,
            write_error_records: self
                .write_error_records
                .checked_sub(shipped.write_error_records)?,
            oversize_records: self
                .oversize_records
                .checked_sub(shipped.oversize_records)?,
        })
    }
}

/// Makes a ring's directory with a `mkdir` that fails when it exists, so a kept directory is never written by a
/// second writer; the parent must exist. A launch that gets `AlreadyExists` is a failed start, never a reuse.
///
/// # Errors
/// The `mkdir`'s error, `AlreadyExists` included.
pub fn make_ring_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generations_alternate_between_the_two_files() {
        assert_eq!(RingKind::Log.segment_name(1), "log.0");
        assert_eq!(RingKind::Log.segment_name(2), "log.1");
        assert_eq!(RingKind::Log.segment_name(3), "log.0");
        assert_eq!(RingKind::Event.segment_name(4), "events.1");
    }

    #[test]
    fn a_counter_below_the_shipped_one_is_no_increase() {
        let a = DropCounters {
            write_error_bytes: 10,
            write_error_records: 1,
            oversize_records: 0,
        };
        let b = DropCounters {
            write_error_bytes: 15,
            write_error_records: 1,
            oversize_records: 2,
        };
        assert_eq!(
            b.increase_since(&a),
            Some(DropCounters {
                write_error_bytes: 5,
                write_error_records: 0,
                oversize_records: 2,
            })
        );
        assert_eq!(a.increase_since(&b), None);
    }
}
