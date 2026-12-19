// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The segment header (`sandboxes.md`, the log writer, "The header"): a fixed [`HEADER_LEN`] bytes at the start of
//! each segment file, little-endian, closed by a CRC32C over the bytes before it.
//!
//! | bytes   | field |
//! |---------|-------|
//! | 0..4    | magic `KLRG` |
//! | 4       | format version ([`VERSION`]) |
//! | 5       | ring kind: 0 log, 1 event |
//! | 6       | end mark: 0 none, 1 `pipes_closed` |
//! | 7       | 1 when a note follows at 80, otherwise 0 |
//! | 8..24   | writer id (16 random bytes, one per writer, so one per ring) |
//! | 24..32  | generation (1 for the ring's first segment, raised by one at each segment change) |
//! | 32..40  | total bytes put in the ring whole before this segment's first byte |
//! | 40..48  | total lines (records) likewise |
//! | 48..56  | `write_error_bytes` (cumulative) |
//! | 56..64  | `write_error_records` (cumulative; whole event lines only) |
//! | 64..72  | `oversize_records` (cumulative; event lines over 1 MiB) |
//! | 72..80  | when the pipes closed, in milliseconds since 1970-01-01 UTC; 0 without it |
//! | 80..96  | the note ([`Closing::note`]); zero without one |
//! | 96..124 | zero |
//! | 124..128| CRC32C of bytes 0..124 |
//!
//! A reader of version N refuses a header of a later version; version 1 is the first.

use crate::crc32c::crc32c;
use crate::{Closing, DropCounters, End, NOTE_LEN, RingKind};

/// The header's size in bytes; a segment's data starts here.
pub const HEADER_LEN: u64 = 128;
/// The header format version this crate writes.
pub const VERSION: u8 = 1;

const MAGIC: [u8; 4] = *b"KLRG";
const LEN: usize = 128;
const CRC_AT: usize = 124;
const CLOSED_WORD: usize = 6;
const NOTE_AT: usize = 80;

/// One segment's header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// The ring's kind.
    pub kind: RingKind,
    /// The end mark, set by a writer that exits at the end of its pipes.
    pub end: Option<End>,
    /// When the pipes closed and the note that came with it; only beside an end mark.
    pub closing: Option<Closing>,
    /// The writer's id: a ring has one writer in its whole life.
    pub writer: [u8; 16],
    /// The segment's generation.
    pub generation: u64,
    /// Bytes put in the ring whole before this segment's first data byte.
    pub start_bytes: u64,
    /// Lines (records) put in the ring whole before this segment's first data byte.
    pub start_lines: u64,
    /// The writer's cumulative drop counters when the header was written.
    pub drops: DropCounters,
}

/// Why a header was not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HeaderError {
    /// Fewer than [`HEADER_LEN`] bytes: a segment not yet started, or truncated for its next generation.
    #[error("the segment has no whole header")]
    Short,
    /// The magic is not `KLRG`.
    #[error("the segment does not start with the ring magic")]
    Magic,
    /// A later format version than this reader knows.
    #[error("header version {0} is newer than this reader's {VERSION}")]
    Version(u8),
    /// The checksum does not hold: a header read while the writer rewrote it, or damaged.
    #[error("the header checksum does not hold")]
    Checksum,
    /// A kind or end byte this version does not define.
    #[error("the header has an unknown kind or end byte")]
    Field,
}

impl Header {
    /// The header's bytes.
    #[must_use]
    pub fn encode(&self) -> [u8; LEN] {
        let mut b = [0u8; LEN];
        b[0..4].copy_from_slice(&MAGIC);
        b[4] = VERSION;
        b[5] = match self.kind {
            RingKind::Log => 0,
            RingKind::Event => 1,
        };
        b[6] = match self.end {
            None => 0,
            Some(End::PipesClosed) => 1,
        };
        if let Some(note) = self.closing.and_then(|c| c.note) {
            b[7] = 1;
            b[NOTE_AT..NOTE_AT + NOTE_LEN].copy_from_slice(&note);
        }
        b[8..24].copy_from_slice(&self.writer);
        let words = [
            self.generation,
            self.start_bytes,
            self.start_lines,
            self.drops.write_error_bytes,
            self.drops.write_error_records,
            self.drops.oversize_records,
            // Never negative: the writer takes it from the clock's distance to 1970.
            self.closing.map_or(0, |c| c.at_ms.max(0).cast_unsigned()),
        ];
        for (i, w) in words.iter().enumerate() {
            let at = 24 + 8 * i;
            b[at..at + 8].copy_from_slice(&w.to_le_bytes());
        }
        let crc = crc32c(&b[..CRC_AT]);
        b[CRC_AT..].copy_from_slice(&crc.to_le_bytes());
        b
    }

    /// Reads a header from the first [`HEADER_LEN`] bytes of `b`.
    ///
    /// # Errors
    /// [`HeaderError`] when `b` holds no valid header of a version this reader knows.
    pub fn decode(b: &[u8]) -> Result<Self, HeaderError> {
        let b: &[u8; LEN] = b
            .get(..LEN)
            .and_then(|s| s.try_into().ok())
            .ok_or(HeaderError::Short)?;
        if b[0..4] != MAGIC {
            return Err(HeaderError::Magic);
        }
        if b[4] > VERSION {
            return Err(HeaderError::Version(b[4]));
        }
        let crc = u32::from_le_bytes([b[CRC_AT], b[CRC_AT + 1], b[CRC_AT + 2], b[CRC_AT + 3]]);
        if crc != crc32c(&b[..CRC_AT]) {
            return Err(HeaderError::Checksum);
        }
        let kind = match b[5] {
            0 => RingKind::Log,
            1 => RingKind::Event,
            _ => return Err(HeaderError::Field),
        };
        let end = match b[6] {
            0 => None,
            1 => Some(End::PipesClosed),
            _ => return Err(HeaderError::Field),
        };
        let noted = match b[7] {
            0 => false,
            1 => true,
            _ => return Err(HeaderError::Field),
        };
        let word = |i: usize| {
            let at = 24 + 8 * i;
            let mut w = [0u8; 8];
            w.copy_from_slice(&b[at..at + 8]);
            u64::from_le_bytes(w)
        };
        let mut writer = [0u8; 16];
        writer.copy_from_slice(&b[8..24]);
        let mut note = [0u8; NOTE_LEN];
        note.copy_from_slice(&b[NOTE_AT..NOTE_AT + NOTE_LEN]);
        let closing = (noted || word(CLOSED_WORD) != 0).then(|| Closing {
            at_ms: i64::try_from(word(CLOSED_WORD)).unwrap_or(i64::MAX),
            note: noted.then_some(note),
        });
        Ok(Self {
            kind,
            end,
            closing,
            writer,
            generation: word(0),
            start_bytes: word(1),
            start_lines: word(2),
            drops: DropCounters {
                write_error_bytes: word(3),
                write_error_records: word(4),
                oversize_records: word(5),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Header {
        Header {
            kind: RingKind::Event,
            end: Some(End::PipesClosed),
            closing: Some(Closing {
                at_ms: 1_800_000_000_123,
                note: Some([5; NOTE_LEN]),
            }),
            writer: [7; 16],
            generation: 3,
            start_bytes: 1 << 40,
            start_lines: 12_345,
            drops: DropCounters {
                write_error_bytes: 9,
                write_error_records: 2,
                oversize_records: 1,
            },
        }
    }

    #[test]
    fn a_header_reads_back_as_written() {
        let without_a_note = Closing {
            at_ms: 1,
            note: None,
        };
        for closing in [sample().closing, Some(without_a_note), None] {
            let h = Header {
                closing,
                ..sample()
            };
            assert_eq!(Header::decode(&h.encode()), Ok(h));
        }
    }

    #[test]
    fn a_changed_byte_fails_the_checksum_and_a_short_or_foreign_header_is_refused() {
        for at in [5usize, 8, 30, 70, 100] {
            let mut b = sample().encode();
            b[at] ^= 0x10;
            assert!(Header::decode(&b).is_err(), "byte {at}");
        }
        let b = sample().encode();
        assert_eq!(Header::decode(&b[..127]), Err(HeaderError::Short));
        let mut m = b;
        m[0] = b'X';
        assert_eq!(Header::decode(&m), Err(HeaderError::Magic));
    }

    #[test]
    fn a_later_version_is_refused_by_name() {
        let mut b = sample().encode();
        b[4] = VERSION + 1;
        let crc = crc32c(&b[..CRC_AT]);
        b[CRC_AT..].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(Header::decode(&b), Err(HeaderError::Version(VERSION + 1)));
    }
}
