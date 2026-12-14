// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Tails the engine's event file from a [`Position`].
//!
//! The engine's JSON-lines sink writes segments `<prefix>.<n>.jsonl` (`n` six digits or more), numbers rising
//! across restarts, and deletes the oldest past its file limit. A position is the segment number (the
//! generation) and the count of whole lines of it already read; a record's id is its generation and its line
//! number from 1. Only lines ending in `\n` are read: the tail of the open segment may be half written. A
//! segment removed before it was read is counted in [`Batch::lost_segments`], never skipped silently.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Where reading stands: the segment and how many of its whole lines were read.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct Position {
    /// The segment number; 0 before any segment was read.
    pub generation: u64,
    /// Whole lines of that segment already read.
    pub line: u64,
}

/// One whole line of the event file, with its id.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Line {
    /// The segment it came from.
    pub generation: u64,
    /// Its line number in the segment, from 1.
    pub line: u64,
    /// The line without its `\n`.
    pub text: String,
}

/// What one call of [`Reader::read`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Batch {
    /// The lines, in file order.
    pub lines: Vec<Line>,
    /// Segments the engine removed before they were read whole.
    pub lost_segments: u64,
}

/// Reads the segments under one prefix.
#[derive(Debug)]
pub struct Reader {
    prefix: PathBuf,
    pos: Position,
    /// The byte offset of `pos` in its segment, when known (saves rescanning from the start).
    offset: Option<u64>,
}

impl Reader {
    /// A reader of `prefix`'s segments that starts after `pos` (the last position accepted).
    #[must_use]
    pub fn new(prefix: PathBuf, pos: Position) -> Self {
        Self {
            prefix,
            pos,
            offset: None,
        }
    }

    /// The position after the last line returned.
    #[must_use]
    pub fn position(&self) -> Position {
        self.pos
    }

    /// Reads up to `max_lines` whole lines after the position, moving to later segments as each ends.
    ///
    /// # Errors
    /// The directory or a segment cannot be read (a segment removed while open is not an error: it is lost).
    pub fn read(&mut self, max_lines: usize) -> io::Result<Batch> {
        let mut batch = Batch::default();
        let segments = segments(&self.prefix)?;
        loop {
            let Some(&current) = segments.iter().find(|&&n| n >= self.pos.generation.max(1)) else {
                return Ok(batch);
            };
            if current != self.pos.generation {
                // Segments between the position and the next on disk are gone. The position's own segment
                // counts only if it was started (generation 0 means nothing was read yet).
                let from = if self.pos.generation == 0 {
                    current
                } else {
                    self.pos.generation + 1
                };
                let skipped_own =
                    u64::from(self.pos.generation != 0 && !segments.contains(&self.pos.generation));
                batch.lost_segments += current.saturating_sub(from) + skipped_own;
                self.pos = Position {
                    generation: current,
                    line: 0,
                };
                self.offset = Some(0);
            }
            let room = max_lines.saturating_sub(batch.lines.len());
            if room == 0 {
                return Ok(batch);
            }
            match self.read_segment(current, room, &mut batch.lines) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    batch.lost_segments += 1;
                    self.advance_past(current, &segments, &mut batch);
                    continue;
                }
                Err(e) => return Err(e),
            }
            if batch.lines.len() >= max_lines {
                return Ok(batch);
            }
            // At the segment's end: move on only when a later segment exists (the engine writes the last).
            match segments.iter().find(|&&n| n > current) {
                Some(&next) => {
                    batch.lost_segments += next - current - 1;
                    self.pos = Position {
                        generation: next,
                        line: 0,
                    };
                    self.offset = Some(0);
                }
                None => return Ok(batch),
            }
        }
    }

    /// Moves past a segment that vanished while being opened, counting any numbers jumped over.
    fn advance_past(&mut self, current: u64, segments: &[u64], batch: &mut Batch) {
        let next = segments
            .iter()
            .find(|&&n| n > current)
            .copied()
            .unwrap_or(current.saturating_add(1));
        batch.lost_segments += next.saturating_sub(current).saturating_sub(1);
        self.pos = Position {
            generation: next,
            line: 0,
        };
        self.offset = Some(0);
    }

    fn read_segment(&mut self, n: u64, room: usize, out: &mut Vec<Line>) -> io::Result<()> {
        let mut file = BufReader::new(File::open(segment_path(&self.prefix, n))?);
        let mut offset = match self.offset {
            Some(o) => {
                file.seek(SeekFrom::Start(o))?;
                o
            }
            None => skip_lines(&mut file, self.pos.line)?,
        };
        let mut buf = Vec::new();
        let mut taken = 0;
        while taken < room {
            buf.clear();
            let got = file.read_until(b'\n', &mut buf)?;
            if got == 0 || buf.last() != Some(&b'\n') {
                break; // end, or a half-written tail: read again later
            }
            buf.pop();
            offset += got as u64;
            self.pos.line += 1;
            out.push(Line {
                generation: n,
                line: self.pos.line,
                text: String::from_utf8_lossy(&buf).into_owned(),
            });
            taken += 1;
        }
        self.offset = Some(offset);
        Ok(())
    }
}

/// Skips `lines` whole lines; returns the byte offset after them. Fewer on disk is an error: the position
/// names lines the segment no longer holds.
fn skip_lines(file: &mut BufReader<File>, lines: u64) -> io::Result<u64> {
    let mut offset = 0u64;
    let mut buf = Vec::new();
    for _ in 0..lines {
        buf.clear();
        let got = file.read_until(b'\n', &mut buf)?;
        if got == 0 || buf.last() != Some(&b'\n') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "event segment is shorter than the position",
            ));
        }
        offset += got as u64;
    }
    Ok(offset)
}

/// The path of segment `n` under `prefix`, as the engine names it.
#[must_use]
pub fn segment_path(prefix: &Path, n: u64) -> PathBuf {
    let mut name = prefix.as_os_str().to_owned();
    name.push(format!(".{n:06}.jsonl"));
    PathBuf::from(name)
}

/// The segment numbers on disk under `prefix`, ascending. A missing directory is no segments yet.
fn segments(prefix: &Path) -> io::Result<Vec<u64>> {
    let (Some(dir), Some(stem)) = (prefix.parent(), prefix.file_name()) else {
        return Ok(Vec::new());
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let head = format!("{}.", stem.to_string_lossy());
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut found = Vec::new();
    for entry in entries {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if let Some(n) = name
            .strip_prefix(&head)
            .and_then(|r| r.strip_suffix(".jsonl"))
            .and_then(|r| r.parse().ok())
        {
            found.push(n);
        }
    }
    found.sort_unstable();
    Ok(found)
}
