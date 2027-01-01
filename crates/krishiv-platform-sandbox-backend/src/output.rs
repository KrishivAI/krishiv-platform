// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a sandbox printed, read in pieces from a place on.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// The longest text of one [`OutputLine`]; a longer line comes as several.
pub const OUTPUT_LINE: usize = 64 << 10;
/// The most text of one [`OutputPiece`].
pub const PIECE_BYTES: usize = 128 << 10;
/// The most lines of one [`OutputPiece`].
pub const PIECE_LINES: usize = 2_000;
/// The most pieces of one [`Output`].
pub const OUTPUT_PIECES: usize = 32;

/// How far a sandbox's output was read. Only the backend that gave it understands it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OutputPlace(pub String);

/// A line a sandbox printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputLine {
    /// When it was printed, for a backend that knows it.
    pub at: Option<Timestamp>,
    /// The line without its end; any bytes.
    pub text: Vec<u8>,
}

/// Lines that are kept together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputPiece {
    /// Output before these lines was dropped before it was read.
    pub lost: bool,
    /// The lines; at most [`PIECE_LINES`] with [`PIECE_BYTES`] of text. None only when output was lost and nothing
    /// came after it yet.
    pub lines: Vec<OutputLine>,
    /// The place after them.
    pub next: OutputPlace,
}

/// The answer of one read; what is after its last piece is for the next one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// At most [`OUTPUT_PIECES`], each with a line or a loss.
    pub pieces: Vec<OutputPiece>,
    /// Nothing comes after these pieces: the sandbox's processes have ended and all they printed was read.
    pub complete: bool,
}

/// How far a sandbox's output is kept in the log it goes to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeptOutput {
    /// The log's length: where the next piece goes.
    pub at: u64,
    /// The place after the last piece kept; `None` before the first.
    pub place: Option<OutputPlace>,
    /// Where the log's newest closing line is, when one is in it: the start of its chunk. Output can come behind it.
    pub closed_at: Option<u64>,
    /// The log takes no more.
    pub full: bool,
}

/// Puts lines together to pieces.
#[derive(Debug, Default)]
pub struct Pieces {
    done: Vec<OutputPiece>,
    lines: Vec<OutputLine>,
    bytes: usize,
    lost: bool,
}

impl Pieces {
    /// Output before the next line was dropped. Without a next line the loss is a piece of its own.
    pub fn lose(&mut self) {
        self.lost = true;
    }

    /// Adds a line. `before` is the place in front of it: a piece that has no room for it ends there. The line is
    /// refused, with `false`, when it would begin a piece too many.
    pub fn push(&mut self, line: OutputLine, before: impl FnOnce() -> OutputPlace) -> bool {
        let full = self.lines.len() == PIECE_LINES || self.bytes + line.text.len() > PIECE_BYTES;
        if full && !self.lines.is_empty() {
            if self.done.len() + 1 == OUTPUT_PIECES {
                return false;
            }
            self.seal(before());
        }
        self.bytes += line.text.len();
        self.lines.push(line);
        true
    }

    /// Output after the lines so far was dropped. They end a piece at `before`, and the loss begins the next one. It is
    /// refused, with `false`, when that would be a piece too many.
    pub fn lose_after(&mut self, before: impl FnOnce() -> OutputPlace) -> bool {
        if !self.lines.is_empty() {
            if self.done.len() + 1 == OUTPUT_PIECES {
                return false;
            }
            self.seal(before());
        }
        self.lost = true;
        true
    }

    fn seal(&mut self, next: OutputPlace) {
        self.bytes = 0;
        self.done.push(OutputPiece {
            lost: std::mem::take(&mut self.lost),
            lines: std::mem::take(&mut self.lines),
            next,
        });
    }

    /// The pieces; `next` is the place after the last line taken.
    #[must_use]
    pub fn finish(mut self, next: impl FnOnce() -> OutputPlace) -> Vec<OutputPiece> {
        if self.lost || !self.lines.is_empty() {
            self.seal(next());
        }
        self.done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(size: usize) -> OutputLine {
        OutputLine {
            at: None,
            text: vec![b'x'; size],
        }
    }

    fn place(n: usize) -> OutputPlace {
        OutputPlace(n.to_string())
    }

    /// The pieces of `count` lines of `size` bytes, and how many lines were taken.
    fn cut(count: usize, size: usize) -> (Vec<(usize, OutputPlace)>, usize) {
        let mut pieces = Pieces::default();
        let taken = (0..count)
            .take_while(|n| pieces.push(line(size), || place(*n)))
            .count();
        let pieces = pieces.finish(|| place(taken));
        let pieces = pieces.into_iter().map(|p| (p.lines.len(), p.next));
        (pieces.collect(), taken)
    }

    #[test]
    fn a_piece_ends_where_the_next_line_has_no_room() {
        assert_eq!(cut(0, 1), (vec![], 0));
        assert_eq!(
            cut(PIECE_LINES + 1, 0),
            (
                vec![
                    (PIECE_LINES, place(PIECE_LINES)),
                    (1, place(PIECE_LINES + 1))
                ],
                PIECE_LINES + 1
            )
        );
        assert_eq!(cut(3, OUTPUT_LINE), (vec![(2, place(2)), (1, place(3))], 3));
    }

    #[test]
    fn a_read_has_a_most_of_pieces() {
        let (pieces, taken) = cut(1_000, OUTPUT_LINE);
        assert_eq!(pieces.len(), OUTPUT_PIECES);
        assert_eq!(taken, 2 * OUTPUT_PIECES);
        assert_eq!(pieces.last(), Some(&(2, place(taken))));
    }

    #[test]
    fn a_loss_is_said_once_in_front_of_the_next_line() {
        let mut pieces = Pieces::default();
        pieces.lose();
        for n in 0..3 {
            assert!(pieces.push(line(OUTPUT_LINE), || place(n)));
        }
        let lost: Vec<bool> = pieces.finish(|| place(3)).iter().map(|p| p.lost).collect();
        assert_eq!(lost, [true, false]);

        let mut pieces = Pieces::default();
        assert!(pieces.push(line(1), || place(0)));
        assert!(pieces.lose_after(|| place(1)));
        let behind = pieces.finish(|| place(2));
        let behind: Vec<_> = behind
            .iter()
            .map(|p| (p.lost, p.lines.len(), &p.next))
            .collect();
        assert_eq!(behind, [(false, 1, &place(1)), (true, 0, &place(2))]);

        let mut pieces = Pieces::default();
        while pieces.push(line(PIECE_BYTES), || place(0)) {}
        assert!(!pieces.lose_after(|| place(1)));
        assert_eq!(pieces.finish(|| place(1)).len(), OUTPUT_PIECES);

        let mut pieces = Pieces::default();
        pieces.lose();
        let alone = pieces.finish(|| place(3));
        assert_eq!(alone.len(), 1);
        assert!(alone[0].lost && alone[0].lines.is_empty());
    }
}
