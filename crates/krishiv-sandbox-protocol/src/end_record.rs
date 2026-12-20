// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The record of the end: a fixed number of bytes the agent sends once, on a pipe to the program that keeps the
//! sandbox's log. It is there for a command that ends while nobody is connected to the agent.

use crate::End;

/// How the sandbox's command ended, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndRecord {
    /// How it ended.
    pub end: End,
    /// When, in milliseconds since 1970-01-01 UTC.
    pub at_ms: i64,
}

impl EndRecord {
    /// The size of a record. Far below what a pipe takes in one piece, so a reader sees all of it or nothing.
    pub const LEN: usize = 16;
    /// The version this crate writes.
    pub const VERSION: u8 = 1;

    /// The record's bytes: the version, the kind of end, two zeros, the exit code or signal (`i32`) and the time
    /// (`i64`), both little-endian.
    #[must_use]
    pub fn encode(self) -> [u8; Self::LEN] {
        let (kind, value) = match self.end {
            End::Unknown => (0, 0),
            End::Exited(code) => (1, code),
            End::Signalled(signal) => (2, signal),
            End::OutOfMemory => (3, 0),
            End::Deadline => (4, 0),
        };
        let mut b = [0; Self::LEN];
        b[0] = Self::VERSION;
        b[1] = kind;
        b[4..8].copy_from_slice(&i32::to_le_bytes(value));
        b[8..].copy_from_slice(&self.at_ms.to_le_bytes());
        b
    }

    /// Reads a record; `None` for one of another version. A kind of end this version does not know is
    /// [`End::Unknown`], which is never a success.
    #[must_use]
    pub fn decode(b: &[u8; Self::LEN]) -> Option<Self> {
        let [version, kind, _, _, v0, v1, v2, v3, t @ ..] = *b;
        if version != Self::VERSION {
            return None;
        }
        let value = i32::from_le_bytes([v0, v1, v2, v3]);
        Some(Self {
            end: match kind {
                1 => End::Exited(value),
                2 => End::Signalled(value),
                3 => End::OutOfMemory,
                4 => End::Deadline,
                _ => End::Unknown,
            },
            at_ms: i64::from_le_bytes(t),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_end_reads_back_as_written() {
        for end in [
            End::Exited(0),
            End::Exited(-1),
            End::Signalled(9),
            End::OutOfMemory,
            End::Deadline,
            End::Unknown,
        ] {
            let record = EndRecord {
                end,
                at_ms: 1_800_000_000_123,
            };
            assert_eq!(EndRecord::decode(&record.encode()), Some(record));
        }
    }

    #[test]
    fn a_later_kind_is_unknown_and_a_later_version_is_not_read() {
        let mut b = EndRecord {
            end: End::Exited(0),
            at_ms: 1,
        }
        .encode();
        b[1] = 200;
        assert_eq!(EndRecord::decode(&b).map(|r| r.end), Some(End::Unknown));
        b[0] = EndRecord::VERSION + 1;
        assert_eq!(EndRecord::decode(&b), None);
    }
}
