// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a sandbox printed, read from its log ring. The ring holds the newest part of it, and its writer marks the
//! ring's end when every process that held the output has ended. What the writer could not write, because the disk was
//! full, is not in the ring: the writer counts it, and a count that rose since the place is a loss.
//! Where in between it lies is not known, so it is said behind the lines that were read: by then it has happened.

use std::path::Path;

use krishiv_platform_logring::reader::{self, Batch, Place, ReadError};
use krishiv_platform_logring::{End, MAX_LOG_LINE, RingKind};
use krishiv_platform_sandbox_backend::{Output, OutputLine, OutputPlace, Pieces, SandboxError};

/// The most one read takes from the ring.
const READ: usize = 2 << 20;

/// How far a ring was read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Seen {
    at: Place,
    /// The writer's count of the bytes it could not write, as the last read found it.
    unwritten: u64,
}

/// The output in `ring` after `from`.
pub(crate) fn read(ring: &Path, from: Option<&OutputPlace>) -> Result<Output, SandboxError> {
    let from = from.map_or(Ok(Seen::default()), place_of)?;
    match reader::read(ring, RingKind::Log, &from.at, READ) {
        Ok(batch) => Ok(cut(&batch, from.unwritten)),
        Err(ReadError::NotStarted) => Ok(Output::default()),
        Err(e) => Err(crate::unavailable(format!("the sandbox's output: {e}"))),
    }
}

fn cut(batch: &Batch, unwritten: u64) -> Output {
    let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let lines = batch.data.split_inclusive(|byte| *byte == b'\n');
    // As it was before the lines were read: a later count can be of output behind lines this read did not see.
    let counted = batch
        .drops_before
        .map_or(0, |drops| drops.write_error_bytes);
    let mut seen = Seen {
        at: Place {
            writer: batch.next.writer,
            bytes: batch.next.bytes - count(batch.data.len()),
            lines: batch.next.lines - count(lines.clone().count()),
        },
        unwritten,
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
        if !pieces.push(taken, || place(&seen)) {
            break;
        }
        seen.at.bytes += count(line.len());
        seen.at.lines += 1;
    }
    let all = seen.at.bytes == batch.next.bytes;
    // A read that is as full as it can be may have left lines behind, in front of the loss and of the end mark.
    let to_end = all && batch.data.len() + MAX_LOG_LINE < READ;
    // A loss this answer has no room for, or that may lie behind lines still to be read, is the next one's: its place
    // keeps the old count.
    let said = counted <= unwritten || to_end && pieces.lose_after(|| place(&seen));
    if said {
        seen.unwritten = unwritten.max(counted);
    }
    Output {
        pieces: pieces.finish(|| place(&seen)),
        complete: batch.end == Some(End::PipesClosed) && to_end && said,
    }
}

fn place(Seen { at, unwritten }: &Seen) -> OutputPlace {
    let writer = u128::from_be_bytes(at.writer.unwrap_or_default());
    OutputPlace(format!(
        "{writer:032x}:{}:{}:{unwritten}",
        at.bytes, at.lines
    ))
}

fn place_of(place: &OutputPlace) -> Result<Seen, SandboxError> {
    let parse = || {
        let mut parts = place.0.split(':');
        let writer = u128::from_str_radix(parts.next()?, 16).ok()?;
        let bytes = parts.next()?.parse().ok()?;
        let lines = parts.next()?.parse().ok()?;
        let unwritten = parts.next()?.parse().ok()?;
        parts.next().is_none().then_some(Seen {
            at: Place {
                writer: Some(writer.to_be_bytes()),
                bytes,
                lines,
            },
            unwritten,
        })
    };
    parse()
        .ok_or_else(|| crate::invalid("the place in the output is not this backend's".to_owned()))
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use krishiv_platform_logring::DropCounters;
    use krishiv_platform_sandbox_backend::{OUTPUT_PIECES, PIECE_LINES};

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
        let seen = Seen {
            at: Place {
                writer: Some([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]),
                bytes: 9,
                lines: 3,
            },
            unwritten: 4,
        };
        assert_eq!(place_of(&place(&seen)).unwrap(), seen);
        for wrong in ["", "x:1:2:3", "0:1:2", "0:1:2:3:4", "0:-1:2:3"] {
            let got = place_of(&OutputPlace(wrong.to_owned()));
            assert!(matches!(got, Err(SandboxError::Invalid { .. })), "{wrong}");
        }
    }

    #[test]
    fn lines_come_without_their_end_and_a_piece_knows_its_place() {
        let mut from = batch(b"one\n\ntwo\n", None);
        from.lost_bytes = 1;
        let got = cut(&from, 0);
        assert!(!got.complete);
        assert_eq!(got.pieces.len(), 1, "{got:?}");
        let piece = &got.pieces[0];
        assert!(piece.lost);
        let texts: Vec<&[u8]> = piece.lines.iter().map(|line| &line.text[..]).collect();
        assert_eq!(texts, [&b"one"[..], b"", b"two"]);
        assert_eq!(place_of(&piece.next).unwrap().at, from.next);
    }

    #[test]
    fn output_the_writer_could_not_write_shows_as_a_loss_once() {
        let lost = |got: &Output| -> Vec<(bool, usize, u64)> {
            let pieces = got.pieces.iter();
            pieces
                .map(|piece| {
                    let seen = place_of(&piece.next).unwrap();
                    (piece.lost, piece.lines.len(), seen.unwritten)
                })
                .collect()
        };
        let with = |data: &[u8], bytes: u64| {
            let mut batch = batch(data, None);
            batch.drops_before = Some(DropCounters {
                write_error_bytes: bytes,
                ..DropCounters::default()
            });
            batch
        };
        assert_eq!(lost(&cut(&with(b"one\n", 0), 0)), [(false, 1, 0)]);
        // It lies somewhere up to the end of these lines, so it is said behind them.
        assert_eq!(
            lost(&cut(&with(b"two\n", 5), 0)),
            [(false, 1, 0), (true, 0, 5)]
        );
        // What the ring dropped lies in front of them.
        let mut both = with(b"two\n", 5);
        both.lost_bytes = 1;
        assert_eq!(lost(&cut(&both, 0)), [(true, 1, 0), (true, 0, 5)]);
        assert_eq!(lost(&cut(&with(b"three\n", 5), 5)), [(false, 1, 5)]);
        // Nothing could be written since: the loss is a piece of its own.
        assert_eq!(lost(&cut(&with(b"", 9), 5)), [(true, 0, 9)]);
        // A read without a count keeps the last one.
        assert_eq!(lost(&cut(&batch(b"four\n", None), 9)), [(false, 1, 9)]);
        // Counted while the lines were read: more lines may lie in front of it, so the next answer says it.
        let mut meanwhile = with(b"five\n", 9);
        meanwhile.drops = Some(DropCounters {
            write_error_bytes: 12,
            ..DropCounters::default()
        });
        assert_eq!(lost(&cut(&meanwhile, 9)), [(false, 1, 9)]);
        // An answer without room for it leaves it to the next one, and is not the last.
        let mut full = with(&b"\n".repeat(PIECE_LINES * OUTPUT_PIECES), 5);
        full.end = Some(End::PipesClosed);
        let got = cut(&full, 0);
        assert!(!got.complete && got.pieces.len() == OUTPUT_PIECES);
        assert_eq!(lost(&got).last(), Some(&(false, PIECE_LINES, 0)));
    }

    #[test]
    fn each_piece_ends_at_its_own_place() {
        let data = b"ab\n".repeat(PIECE_LINES + 1);
        let got = cut(&batch(&data, Some(End::PipesClosed)), 0);
        assert!(got.complete);
        let ends: Vec<(u64, u64)> = got
            .pieces
            .iter()
            .map(|piece| place_of(&piece.next).unwrap().at)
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
        let mut full = batch(&data, Some(End::PipesClosed));
        assert!(!cut(&full, 0).complete);
        // A loss is not said before the lines that are still to be read.
        full.drops_before = Some(DropCounters {
            write_error_bytes: 5,
            ..DropCounters::default()
        });
        let got = cut(&full, 0);
        assert!(!got.complete && got.pieces.iter().all(|piece| !piece.lost));
        let last = got.pieces.last().unwrap();
        assert_eq!(place_of(&last.next).unwrap().unwritten, 0);
        assert!(cut(&batch(b"", Some(End::PipesClosed)), 0).complete);
    }

    #[test]
    fn no_ring_is_no_output_yet() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path(), None).unwrap(), Output::default());
    }
}
