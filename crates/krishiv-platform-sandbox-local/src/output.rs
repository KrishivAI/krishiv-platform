// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a sandbox printed, read from its log ring. The ring holds the newest part of it, and its writer marks the
//! ring's end when every process that held the output has ended.

use std::path::Path;

use krishiv_platform_logring::reader::{self, Batch, Place, ReadError};
use krishiv_platform_logring::{End, MAX_LOG_LINE, RingKind};
use krishiv_platform_sandbox_backend::{Output, OutputLine, OutputPlace, Pieces, SandboxError};

/// The most one read takes from the ring.
const READ: usize = 2 << 20;

/// The output in `ring` after `from`.
pub(crate) fn read(ring: &Path, from: Option<&OutputPlace>) -> Result<Output, SandboxError> {
    let from = from.map_or(Ok(Place::default()), place_of)?;
    match reader::read(ring, RingKind::Log, &from, READ) {
        Ok(batch) => Ok(cut(&batch)),
        Err(ReadError::NotStarted) => Ok(Output::default()),
        Err(e) => Err(crate::unavailable(format!("the sandbox's output: {e}"))),
    }
}

fn cut(batch: &Batch) -> Output {
    let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let lines = batch.data.split_inclusive(|byte| *byte == b'\n');
    let mut at = Place {
        writer: batch.next.writer,
        bytes: batch.next.bytes - count(batch.data.len()),
        lines: batch.next.lines - count(lines.clone().count()),
    };
    let mut pieces = Pieces::default();
    if batch.lost_bytes > 0 {
        pieces.lose();
    }
    for line in lines {
        let taken = OutputLine {
            at: None,
            text: line.strip_suffix(b"\n").unwrap_or(line).to_vec(),
        };
        if !pieces.push(taken, || place(&at)) {
            break;
        }
        at.bytes += count(line.len());
        at.lines += 1;
    }
    Output {
        pieces: pieces.finish(|| place(&at)),
        // A read that is as full as it can be may have left lines in front of the end mark.
        complete: batch.end == Some(End::PipesClosed)
            && at.bytes == batch.next.bytes
            && batch.data.len() + MAX_LOG_LINE < READ,
    }
}

fn place(at: &Place) -> OutputPlace {
    let writer = u128::from_be_bytes(at.writer.unwrap_or_default());
    OutputPlace(format!("{writer:032x}:{}:{}", at.bytes, at.lines))
}

fn place_of(place: &OutputPlace) -> Result<Place, SandboxError> {
    let parse = || {
        let mut parts = place.0.split(':');
        let writer = u128::from_str_radix(parts.next()?, 16).ok()?;
        let bytes = parts.next()?.parse().ok()?;
        let lines = parts.next()?.parse().ok()?;
        parts.next().is_none().then_some(Place {
            writer: Some(writer.to_be_bytes()),
            bytes,
            lines,
        })
    };
    parse()
        .ok_or_else(|| crate::invalid("the place in the output is not this backend's".to_owned()))
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use krishiv_platform_sandbox_backend::PIECE_LINES;

    use super::*;

    fn batch(data: &[u8], end: Option<End>) -> Batch {
        let lines = data.iter().filter(|byte| **byte == b'\n').count();
        Batch {
            data: data.to_vec(),
            next: Place {
                writer: Some([7; 16]),
                bytes: 100 + data.len() as u64,
                lines: 10 + lines as u64,
            },
            end,
            ..Batch::default()
        }
    }

    #[test]
    fn a_place_is_read_back() {
        let at = Place {
            writer: Some([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]),
            bytes: 9,
            lines: 3,
        };
        assert_eq!(place_of(&place(&at)).unwrap(), at);
        for wrong in ["", "x:1:2", "0:1", "0:1:2:3", "0:-1:2"] {
            let got = place_of(&OutputPlace(wrong.to_owned()));
            assert!(matches!(got, Err(SandboxError::Invalid { .. })), "{wrong}");
        }
    }

    #[test]
    fn lines_come_without_their_end_and_a_piece_knows_its_place() {
        let mut from = batch(b"one\n\ntwo\n", None);
        from.lost_bytes = 1;
        let got = cut(&from);
        assert!(!got.complete);
        assert_eq!(got.pieces.len(), 1, "{got:?}");
        let piece = &got.pieces[0];
        assert!(piece.lost);
        let texts: Vec<&[u8]> = piece.lines.iter().map(|line| &line.text[..]).collect();
        assert_eq!(texts, [&b"one"[..], b"", b"two"]);
        assert_eq!(place_of(&piece.next).unwrap(), from.next);
    }

    #[test]
    fn each_piece_ends_at_its_own_place() {
        let data = b"ab\n".repeat(PIECE_LINES + 1);
        let got = cut(&batch(&data, Some(End::PipesClosed)));
        assert!(got.complete);
        let ends: Vec<(u64, u64)> = got
            .pieces
            .iter()
            .map(|piece| place_of(&piece.next).unwrap())
            .map(|at| (at.bytes, at.lines))
            .collect();
        let first = PIECE_LINES as u64;
        assert_eq!(
            ends,
            [(100 + 3 * first, 10 + first), (103 + 3 * first, 11 + first)]
        );
    }

    #[test]
    fn a_full_read_is_not_the_end() {
        let mut data = vec![b'x'; READ - MAX_LOG_LINE - 1];
        data.push(b'\n');
        assert!(!cut(&batch(&data, Some(End::PipesClosed))).complete);
        assert!(cut(&batch(b"", Some(End::PipesClosed))).complete);
    }

    #[test]
    fn no_ring_is_no_output_yet() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path(), None).unwrap(), Output::default());
    }
}
