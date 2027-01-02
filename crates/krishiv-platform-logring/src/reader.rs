// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The collector's read of a ring (`sandboxes.md`, the log writer: "The collector's read").
//!
//! [`read`] starts at the collector's shipped place ([`Place`]: stream totals) and reads each segment as header,
//! data, header again. It returns whole lines only and keeps the place at the last line end it read, so a line
//! being written is read whole at a later pass. **A segment whose second header read is not the first's
//! generation was overwritten during the read**: what it gave is thrown away, counted, and the read starts again
//! from the place. **A place below the oldest segment's first byte means lines not shipped were overwritten**:
//! the gap is a subtraction of the totals ([`Batch::lost_bytes`], [`Batch::lost_lines`]) and the read starts at
//! that segment's first line, a whole one. The drop counters and end mark come from the live segment's **second**
//! header read only; [`Batch::drops_before`] has the counters of the first one.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

use crate::header::{Header, HeaderError};
use crate::{Closing, DropCounters, End, HEADER_LEN, RingKind, SEGMENT_CAP};

/// The collector's shipped place in a ring's stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Place {
    /// The ring's writer; `None` before the first read.
    pub writer: Option<[u8; 16]>,
    /// Ring bytes shipped (the stream total at the shipped line end).
    pub bytes: u64,
    /// Lines shipped: the line number of the next record is this.
    pub lines: u64,
}

/// One read's result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Batch {
    /// Whole lines from the place on (after any gap), at most the `max` asked.
    pub data: Vec<u8>,
    /// The place after `data`.
    pub next: Place,
    /// Bytes overwritten before they were shipped (the gap before `data`).
    pub lost_bytes: u64,
    /// Lines likewise.
    pub lost_lines: u64,
    /// Segment reads thrown away because the segment changed generation during the read.
    pub overwritten_reads: u64,
    /// The live segment's generation, when it was read.
    pub generation: Option<u64>,
    /// The live segment's drop counters from its second header read, when it was read and the header held.
    pub drops: Option<DropCounters>,
    /// The same counters from its first header read, before any of `data` was read: what they count was dropped in front
    /// of the end of `data`, unless `data` is as long as was asked.
    pub drops_before: Option<DropCounters>,
    /// The live segment's end mark, from the same header.
    pub end: Option<End>,
}

/// Why a ring was not read.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// A file could not be read.
    #[error("reading the ring: {0}")]
    Io(#[from] io::Error),
    /// No segment has a valid header: a writer not started yet.
    #[error("the ring has no segment with a valid header")]
    NotStarted,
    /// The two segments, or the place, name different writers: a ring has one writer in its whole life.
    #[error("the ring's segments or the shipped place name different writers")]
    OtherWriter,
    /// The segment kept changing under the read.
    #[error("the ring changed generation under {0} reads in a row")]
    Busy(u32),
    /// A segment's header has a later format version than this reader knows: refused by name, never read
    /// as an absent segment.
    #[error("a ring segment has header version {0}, newer than this reader's")]
    Version(u8),
    /// `max` is below the kind's longest line, so a whole line might never fit.
    #[error("a read of {max} bytes cannot hold the longest line of {line}")]
    MaxTooSmall {
        /// The `max` asked.
        max: usize,
        /// The kind's longest line.
        line: usize,
    },
}

/// Reads the ring of `kind` in `dir` from `from`, at most `max` data bytes.
///
/// # Errors
/// [`ReadError`]; a segment file that does not exist yet reads as one with no header.
pub fn read(dir: &Path, kind: RingKind, from: &Place, max: usize) -> Result<Batch, ReadError> {
    if max < kind.max_line() {
        return Err(ReadError::MaxTooSmall {
            max,
            line: kind.max_line(),
        });
    }
    // `max` bounds the result; a call never returns more than one segment's payload (its cap plus one line), so the
    // buffer is never sized past that, whatever the caller passed.
    let max = max.min(
        usize::try_from(SEGMENT_CAP)
            .unwrap_or(usize::MAX)
            .saturating_add(kind.max_line()),
    );
    let files = [open(dir, kind, 1)?, open(dir, kind, 2)?];
    let mut out = Batch {
        next: *from,
        ..Batch::default()
    };
    const TRIES: u32 = 8;
    for _ in 0..TRIES {
        match pass(&files, from, max, &mut out)? {
            Pass::Done => return Ok(out),
            Pass::Overwritten => out.overwritten_reads += 1,
            Pass::Sealed => {}
        }
    }
    Err(ReadError::Busy(TRIES))
}

/// The live segment's end mark: the header of the highest generation of the two segments, read once.
///
/// The compute manager's check of a writer that is gone (`sandboxes.md`, "A writer gone before its pipes
/// close"): `Some(End::PipesClosed)` is a writer that ended at the end of its pipes; `None` (no mark, a torn
/// or absent header, no segment at all) is a writer to be read as lost.
///
/// # Errors
/// A segment could not be read, or has a later header version ([`ReadError::Version`], refused by name).
pub fn live_end(dir: &Path, kind: RingKind) -> Result<Option<End>, ReadError> {
    Ok(live_header(dir, kind)?.and_then(|h| h.end))
}

/// When the pipes of a finished log ring closed, with the note its writer was sent. `None` for a ring without an end
/// mark (its writer still runs or was lost).
///
/// # Errors
/// As [`live_end`].
pub fn closing(dir: &Path) -> Result<Option<Closing>, ReadError> {
    Ok(live_header(dir, RingKind::Log)?.and_then(|h| h.end.and(h.closing)))
}

fn live_header(dir: &Path, kind: RingKind) -> Result<Option<Header>, ReadError> {
    let files = [open(dir, kind, 1)?, open(dir, kind, 2)?];
    let mut live: Option<Header> = None;
    for f in &files {
        if let Some(h) = header(f.as_ref())?
            && live.is_none_or(|l| h.generation > l.generation)
        {
            live = Some(h);
        }
    }
    Ok(live)
}

enum Pass {
    Done,
    Overwritten,
    /// The live segment gained its end mark during the read: the bytes before the mark may not all have been read,
    /// so the place is read again rather than answered with an end and a short batch.
    Sealed,
}

fn open(dir: &Path, kind: RingKind, generation: u64) -> io::Result<Option<File>> {
    match File::open(dir.join(kind.segment_name(generation))) {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The segment's header; `None` for an absent, unstarted or torn one. A later version is an error.
fn header(file: Option<&File>) -> Result<Option<Header>, ReadError> {
    let Some(f) = file else { return Ok(None) };
    let mut b = [0u8; 128];
    let n = read_full(f, &mut b, 0)?;
    match Header::decode(&b[..n]) {
        Ok(h) => Ok(Some(h)),
        Err(HeaderError::Version(v)) => Err(ReadError::Version(v)),
        Err(_) => Ok(None),
    }
}

/// One attempt; `out` is reset to `from` first so a thrown-away pass leaves nothing behind.
fn pass(
    files: &[Option<File>; 2],
    from: &Place,
    max: usize,
    out: &mut Batch,
) -> Result<Pass, ReadError> {
    out.data.clear();
    out.next = *from;
    out.lost_bytes = 0;
    out.lost_lines = 0;
    out.generation = None;
    out.drops = None;
    out.drops_before = None;
    out.end = None;

    let mut segs: Vec<(usize, Header)> = Vec::with_capacity(2);
    for (i, f) in files.iter().enumerate() {
        if let Some(h) = header(f.as_ref())? {
            segs.push((i, h));
        }
    }
    segs.sort_by_key(|(_, h)| h.generation);
    let Some(&(_, oldest)) = segs.first() else {
        return Err(ReadError::NotStarted);
    };
    if segs.iter().any(|(_, h)| h.writer != oldest.writer)
        || from.writer.is_some_and(|w| w != oldest.writer)
    {
        return Err(ReadError::OtherWriter);
    }
    out.next.writer = Some(oldest.writer);
    let live_generation = segs.last().map_or(oldest.generation, |(_, h)| h.generation);

    // The first segment to read: the newest that starts at or before the place.
    let start = segs
        .iter()
        .rposition(|(_, h)| h.start_bytes <= from.bytes)
        .unwrap_or(0);
    for &(i, first) in &segs[start..] {
        if out.next.bytes < first.start_bytes {
            // Overwritten before shipping, or (a later segment) a gap the writer never filled.
            out.lost_bytes += first.start_bytes - out.next.bytes;
            out.lost_lines += first.start_lines.saturating_sub(out.next.lines);
            out.next.bytes = first.start_bytes;
            out.next.lines = first.start_lines;
        }
        let Some(file) = files[i].as_ref() else {
            continue;
        };
        let room = max - out.data.len();
        let mut buf = vec![0u8; room];
        let n = read_full(
            file,
            &mut buf,
            HEADER_LEN + (out.next.bytes - first.start_bytes),
        )?;
        let second = header(Some(file))?;
        let is_live = first.generation == live_generation;
        match second {
            Some(h) if h.generation == first.generation && h.writer == first.writer => {
                if is_live && first.end.is_none() && h.end.is_some() {
                    return Ok(Pass::Sealed);
                }
                if is_live {
                    out.generation = Some(h.generation);
                    out.drops = Some(h.drops);
                    out.drops_before = Some(first.drops);
                    out.end = h.end;
                }
            }
            _ => return Ok(Pass::Overwritten),
        }
        let whole = buf[..n]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |p| p + 1);
        out.data.extend_from_slice(&buf[..whole]);
        out.next.bytes += whole as u64;
        out.next.lines += buf[..whole].iter().filter(|&&b| b == b'\n').count() as u64;
        // A full read may stop inside the segment: the rest waits for the next call.
        if n == room {
            break;
        }
    }
    Ok(Pass::Done)
}

/// Reads up to `buf.len()` bytes at `at`, stopping only at the end of the file.
fn read_full(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read_at(&mut buf[n..], at + n as u64) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}
