// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The ring writer (`sandboxes.md`, the log writer: "Segments end at a line", "The writer never stops reading its
//! pipes").
//!
//! [`RingWriter::push`] takes bytes as they come off a pipe and never fails: whole lines go to the live segment
//! in one positioned write per push (no `O_APPEND`, so a write lands at the offset given). A write that fails or
//! is short keeps the lines it wrote whole, truncates the segment back to the last line end among them and counts
//! the rest as dropped (`write_error_bytes`; `write_error_records` for event lines), so no part of a line is ever
//! left past the last line end and no later line completes it. The drop counters then reach the collector by a
//! rewrite of the live segment's header in place, same generation, after the next write that succeeds (owed until
//! one does). [`RingWriter::finish`] writes the last header, with the clean-end mark on a log ring.

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::FileExt;
use std::path::Path;

use crate::header::Header;
use crate::{Closing, DropCounters, End, HEADER_LEN, NOTE_LEN, RingKind, SEGMENT_CAP};

/// The two segment files of a ring, by index 0 and 1. A trait so tests can fail writes on purpose.
pub trait SegmentIo {
    /// One positioned write of `buf` at `offset` in segment `seg`: the bytes written, which may be fewer.
    ///
    /// # Errors
    /// The write's error; nothing was written then.
    fn write_at(&mut self, seg: usize, buf: &[u8], offset: u64) -> io::Result<usize>;
    /// Truncates (or extends with zeros) segment `seg` to `len` bytes.
    ///
    /// # Errors
    /// The `ftruncate`'s error.
    fn set_len(&mut self, seg: usize, len: u64) -> io::Result<()>;
}

/// The real segment files, opened read-write without `O_APPEND`.
#[derive(Debug)]
pub struct Files {
    segs: [File; 2],
}

impl Files {
    /// Creates the ring's two segment files in `dir`, each with `O_CREAT | O_EXCL`: a ring has one writer.
    ///
    /// # Errors
    /// `AlreadyExists` when either file exists; any other open error.
    pub fn create(dir: &Path, kind: RingKind) -> io::Result<Self> {
        let open = |generation: u64| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(dir.join(kind.segment_name(generation)))
        };
        Ok(Self {
            segs: [open(1)?, open(2)?],
        })
    }
}

impl SegmentIo for Files {
    fn write_at(&mut self, seg: usize, buf: &[u8], offset: u64) -> io::Result<usize> {
        self.segs[seg & 1].write_at(buf, offset)
    }

    fn set_len(&mut self, seg: usize, len: u64) -> io::Result<()> {
        self.segs[seg & 1].set_len(len)
    }
}

/// What a writer has done so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriterStats {
    /// The live segment's generation.
    pub generation: u64,
    /// Bytes put in the ring whole.
    pub total_bytes: u64,
    /// Lines put in the ring whole.
    pub total_lines: u64,
    /// The drop counters.
    pub drops: DropCounters,
}

/// The one writer of a ring.
#[derive(Debug)]
pub struct RingWriter<S: SegmentIo = Files> {
    io: S,
    kind: RingKind,
    writer: [u8; 16],
    /// Index (0, 1) of the live segment.
    live: usize,
    generation: u64,
    /// Totals at the live segment's first data byte (its header's).
    seg_start_bytes: u64,
    seg_start_lines: u64,
    /// Data bytes in the live segment: its last line end is `HEADER_LEN + data_len`.
    data_len: u64,
    total_bytes: u64,
    total_lines: u64,
    drops: DropCounters,
    /// A drop happened since the live header was last written.
    header_owed: bool,
    /// A failed truncate after a failed write: bytes past the last line end may remain.
    truncate_owed: bool,
    /// The line being read, not yet ended.
    partial: Vec<u8>,
    /// An event line over the limit is being skipped up to its end.
    skipping: bool,
    /// Whole lines waiting for this push's write.
    batch: Vec<u8>,
    batch_lines: u64,
}

impl RingWriter<Files> {
    /// Starts the ring in `dir` (made by [`crate::make_ring_dir`]): both segment files created exclusively and the
    /// first segment's header written with generation 1.
    ///
    /// # Errors
    /// The files exist (a second writer), or a create or the first header write failed: a failed start.
    pub fn create(dir: &Path, kind: RingKind) -> io::Result<Self> {
        Self::start(Files::create(dir, kind)?, kind, new_writer_id()?)
    }
}

impl<S: SegmentIo> RingWriter<S> {
    /// Starts a ring over `io`: writes the first segment's header, generation 1.
    ///
    /// # Errors
    /// The header write failed.
    pub fn start(mut io: S, kind: RingKind, writer: [u8; 16]) -> io::Result<Self> {
        let header = Header {
            kind,
            end: None,
            closing: None,
            writer,
            generation: 1,
            start_bytes: 0,
            start_lines: 0,
            drops: DropCounters::default(),
        };
        write_whole(&mut io, 0, &header.encode(), 0)?;
        Ok(Self {
            io,
            kind,
            writer,
            live: 0,
            generation: 1,
            seg_start_bytes: 0,
            seg_start_lines: 0,
            data_len: 0,
            total_bytes: 0,
            total_lines: 0,
            drops: DropCounters::default(),
            header_owed: false,
            truncate_owed: false,
            partial: Vec::new(),
            skipping: false,
            batch: Vec::new(),
            batch_lines: 0,
        })
    }

    /// What the writer has done so far.
    #[must_use]
    pub fn stats(&self) -> WriterStats {
        WriterStats {
            generation: self.generation,
            total_bytes: self.total_bytes,
            total_lines: self.total_lines,
            drops: self.drops,
        }
    }

    /// Takes bytes read from the pipe. Never fails: what cannot be written is dropped and counted.
    pub fn push(&mut self, mut rest: &[u8]) {
        let max = self.kind.max_line();
        while !rest.is_empty() {
            if self.skipping {
                match find_nl(rest) {
                    Some(i) => {
                        self.skipping = false;
                        rest = &rest[i + 1..];
                    }
                    None => break,
                }
                continue;
            }
            // Content bytes the line may still take before its `\n`.
            let room = max - 1 - self.partial.len();
            let window = &rest[..rest.len().min(room + 1)];
            if let Some(i) = find_nl(window) {
                self.partial.extend_from_slice(&rest[..=i]);
                rest = &rest[i + 1..];
                self.end_line();
            } else if rest.len() <= room {
                self.partial.extend_from_slice(rest);
                break;
            } else {
                rest = &rest[room..];
                match self.kind {
                    RingKind::Log => {
                        self.partial.extend_from_slice(&window[..room]);
                        self.partial.push(b'\n');
                        self.end_line();
                    }
                    RingKind::Event => {
                        self.partial.clear();
                        self.skipping = true;
                        self.drops.oversize_records += 1;
                        self.header_owed = true;
                    }
                }
            }
        }
        self.flush();
    }

    /// The pipe ended: writes a line left without its end (with a `\n`), then the live segment's last header,
    /// with the clean-end mark on a log ring.
    ///
    /// # Errors
    /// The last header was not written: the writer is to be read as lost (no mark).
    pub fn finish(self) -> io::Result<WriterStats> {
        self.finish_with(None)
    }

    /// [`Self::finish`], with the note that came on the writer's second pipe.
    ///
    /// # Errors
    /// As [`Self::finish`].
    pub fn finish_with(mut self, note: Option<[u8; NOTE_LEN]>) -> io::Result<WriterStats> {
        let closing = Closing {
            at_ms: now_ms(),
            note,
        };
        if !self.partial.is_empty() {
            self.partial.push(b'\n');
            self.end_line();
        }
        self.flush();
        let (end, closing) = match self.kind {
            RingKind::Log => (Some(End::PipesClosed), Some(closing)),
            RingKind::Event => (None, None),
        };
        let header = self.header(end, closing);
        write_whole(&mut self.io, self.live, &header.encode(), 0)?;
        Ok(self.stats())
    }

    fn end_line(&mut self) {
        self.batch.append(&mut self.partial);
        self.batch_lines += 1;
        // The line that reaches the cap is the segment's last: write now, the next line changes segment.
        if self.data_len + self.batch.len() as u64 >= SEGMENT_CAP {
            self.flush();
        }
    }

    fn header(&self, end: Option<End>, closing: Option<Closing>) -> Header {
        Header {
            kind: self.kind,
            end,
            closing,
            writer: self.writer,
            generation: self.generation,
            start_bytes: self.seg_start_bytes,
            start_lines: self.seg_start_lines,
            drops: self.drops,
        }
    }

    fn flush(&mut self) {
        if self.batch.is_empty() {
            return;
        }
        if (self.data_len >= SEGMENT_CAP && !self.change_segment()) || !self.truncate_if_owed() {
            let (bytes, lines) = (self.batch.len() as u64, self.batch_lines);
            self.drop_lines(bytes, lines);
            return;
        }
        let at = HEADER_LEN + self.data_len;
        let mut done = 0usize;
        let failed = loop {
            if done == self.batch.len() {
                break false;
            }
            match self
                .io
                .write_at(self.live, &self.batch[done..], at + done as u64)
            {
                Ok(0) => break true,
                Ok(n) => done += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break true,
            }
        };
        // Lines written whole stay; the rest of the batch is dropped.
        let kept = if failed {
            self.batch[..done]
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(0, |i| i + 1)
        } else {
            done
        };
        let kept_lines = self.batch[..kept].iter().filter(|&&b| b == b'\n').count() as u64;
        self.data_len += kept as u64;
        self.total_bytes += kept as u64;
        self.total_lines += kept_lines;
        if failed {
            if self
                .io
                .set_len(self.live, HEADER_LEN + self.data_len)
                .is_err()
            {
                self.truncate_owed = true;
            }
            let (bytes, lines) = (
                (self.batch.len() - kept) as u64,
                self.batch_lines - kept_lines,
            );
            self.drop_lines(bytes, lines);
        } else {
            self.batch.clear();
            self.batch_lines = 0;
            if self.header_owed {
                let header = self.header(None, None);
                if write_whole(&mut self.io, self.live, &header.encode(), 0).is_ok() {
                    self.header_owed = false;
                }
            }
        }
    }

    fn drop_lines(&mut self, bytes: u64, lines: u64) {
        self.drops.write_error_bytes += bytes;
        if self.kind == RingKind::Event {
            self.drops.write_error_records += lines;
        }
        self.header_owed = true;
        self.batch.clear();
        self.batch_lines = 0;
    }

    fn truncate_if_owed(&mut self) -> bool {
        if self.truncate_owed
            && self
                .io
                .set_len(self.live, HEADER_LEN + self.data_len)
                .is_ok()
        {
            self.truncate_owed = false;
        }
        !self.truncate_owed
    }

    /// Truncates the other segment and writes its header with the next generation. False when either failed: the
    /// live segment stays (full; nothing more is written to it) and the change is tried again at the next write.
    fn change_segment(&mut self) -> bool {
        let next = 1 - self.live;
        let header = Header {
            kind: self.kind,
            end: None,
            closing: None,
            writer: self.writer,
            generation: self.generation + 1,
            start_bytes: self.total_bytes,
            start_lines: self.total_lines,
            drops: self.drops,
        };
        if self.io.set_len(next, 0).is_err()
            || write_whole(&mut self.io, next, &header.encode(), 0).is_err()
        {
            return false;
        }
        self.live = next;
        self.generation += 1;
        self.seg_start_bytes = self.total_bytes;
        self.seg_start_lines = self.total_lines;
        self.data_len = 0;
        self.header_owed = false;
        self.truncate_owed = false;
        true
    }
}

fn find_nl(b: &[u8]) -> Option<usize> {
    b.iter().position(|&c| c == b'\n')
}

fn write_whole<S: SegmentIo>(
    io: &mut S,
    seg: usize,
    mut buf: &[u8],
    mut at: u64,
) -> io::Result<()> {
    while !buf.is_empty() {
        match io.write_at(seg, buf, at) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                buf = &buf[n..];
                at += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// 16 random bytes from the kernel: the writer's id.
fn new_writer_id() -> io::Result<[u8; 16]> {
    let mut id = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut id)?;
    Ok(id)
}

/// Milliseconds since 1970-01-01 UTC; 0 on a clock before that.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two in-memory segments; writes fail while `fail` is set, after `short` more bytes when that is set.
    #[derive(Debug, Default)]
    struct Mem {
        segs: [Vec<u8>; 2],
        fail: bool,
        short: Option<usize>,
        fail_truncate: bool,
    }

    impl SegmentIo for &mut Mem {
        fn write_at(&mut self, seg: usize, buf: &[u8], offset: u64) -> io::Result<usize> {
            if self.fail {
                if let Some(n) = self.short.take() {
                    let n = n.min(buf.len());
                    put(&mut self.segs[seg], &buf[..n], offset);
                    return Ok(n);
                }
                return Err(io::Error::from_raw_os_error(28)); // ENOSPC
            }
            put(&mut self.segs[seg], buf, offset);
            Ok(buf.len())
        }

        fn set_len(&mut self, seg: usize, len: u64) -> io::Result<()> {
            if self.fail_truncate {
                return Err(io::Error::from_raw_os_error(5));
            }
            self.segs[seg].resize(usize::try_from(len).map_err(io::Error::other)?, 0);
            Ok(())
        }
    }

    fn put(seg: &mut Vec<u8>, buf: &[u8], offset: u64) {
        let at = usize::try_from(offset).unwrap_or(usize::MAX);
        if seg.len() < at + buf.len() {
            seg.resize(at + buf.len(), 0);
        }
        seg[at..at + buf.len()].copy_from_slice(buf);
    }

    fn data(m: &Mem, seg: usize) -> &[u8] {
        &m.segs[seg][128..]
    }

    fn head(m: &Mem, seg: usize) -> io::Result<Header> {
        Header::decode(&m.segs[seg]).map_err(io::Error::other)
    }

    #[test]
    fn whole_lines_are_written_and_a_line_without_its_end_waits() -> io::Result<()> {
        let mut m = Mem::default();
        let mut w = RingWriter::start(&mut m, RingKind::Log, [1; 16])?;
        w.push(b"one\ntw");
        w.push(b"o\nend");
        let s = w.finish()?;
        assert_eq!(s.total_lines, 3);
        assert_eq!(s.total_bytes, 12);
        assert_eq!(data(&m, 0), b"one\ntwo\nend\n");
        assert_eq!(head(&m, 0)?.end, Some(End::PipesClosed));
        Ok(())
    }

    #[test]
    fn a_log_line_over_64_kib_is_cut_and_goes_on_as_a_new_line() -> io::Result<()> {
        let mut m = Mem::default();
        let mut w = RingWriter::start(&mut m, RingKind::Log, [1; 16])?;
        let long = vec![b'x'; 2 * MAX + 10];
        w.push(&long);
        w.push(b"\n");
        let s = w.finish()?;
        assert_eq!(s.total_lines, 3);
        let lines: Vec<usize> = data(&m, 0)
            .split_inclusive(|&b| b == b'\n')
            .map(<[u8]>::len)
            .collect();
        assert_eq!(lines, vec![MAX, MAX, 13]);
        Ok(())
    }

    const MAX: usize = crate::MAX_LOG_LINE;

    #[test]
    fn an_event_line_over_1_mib_is_dropped_whole_and_counted() -> io::Result<()> {
        let mut m = Mem::default();
        let mut w = RingWriter::start(&mut m, RingKind::Event, [1; 16])?;
        w.push(b"{\"a\":1}\n");
        w.push(&vec![b'y'; crate::MAX_EVENT_LINE + 5]);
        w.push(b"yyy\n{\"b\":2}\n");
        // Exactly the limit, its `\n` included, is kept.
        let mut edge = vec![b'z'; crate::MAX_EVENT_LINE - 1];
        edge.push(b'\n');
        w.push(&edge);
        let s = w.finish()?;
        assert_eq!(s.drops.oversize_records, 1);
        assert_eq!(s.total_lines, 3);
        assert!(data(&m, 0).starts_with(b"{\"a\":1}\n{\"b\":2}\nzzz"));
        assert_eq!(head(&m, 0)?.drops.oversize_records, 1);
        Ok(())
    }

    #[test]
    fn a_failed_write_drops_its_lines_counts_them_and_the_header_carries_it_after_the_next_success()
    -> io::Result<()> {
        let mut m = Mem::default();
        let mut w = RingWriter::start(&mut m, RingKind::Event, [1; 16])?;
        w.push(b"a\n");
        w.io.fail = true;
        w.push(b"bb\ncc\n");
        assert_eq!(w.stats().drops.write_error_bytes, 6);
        assert_eq!(w.stats().drops.write_error_records, 2);
        w.io.fail = false;
        w.push(b"d\n");
        let s = w.stats();
        assert_eq!((s.total_lines, s.total_bytes), (2, 4));
        assert_eq!(data(&m, 0), b"a\nd\n");
        assert_eq!(head(&m, 0)?.drops.write_error_records, 2);
        assert_eq!(head(&m, 0)?.generation, 1);
        Ok(())
    }

    #[test]
    fn a_short_write_keeps_the_whole_lines_it_wrote_and_truncates_the_part() -> io::Result<()> {
        let mut m = Mem::default();
        let mut w = RingWriter::start(&mut m, RingKind::Log, [1; 16])?;
        w.io.fail = true;
        w.io.short = Some(7); // "one\ntwo" of "one\ntwo\nthree\n"
        w.push(b"one\ntwo\nthree\n");
        let s = w.stats();
        assert_eq!((s.total_lines, s.total_bytes), (1, 4));
        assert_eq!(s.drops.write_error_bytes, 10);
        assert_eq!(data(&*w.io, 0), b"one\n");
        w.io.fail = false;
        w.push(b"z\n");
        assert_eq!(data(&m, 0), b"one\nz\n");
        Ok(())
    }

    #[test]
    fn a_failed_truncate_holds_writes_until_it_passes() -> io::Result<()> {
        let mut m = Mem::default();
        let mut w = RingWriter::start(&mut m, RingKind::Log, [1; 16])?;
        w.io.fail = true;
        w.io.short = Some(3);
        w.io.fail_truncate = true;
        w.push(b"abcdef\n");
        w.io.fail = false;
        w.push(b"x\n"); // truncate still fails: dropped, never written over a part
        assert_eq!(w.stats().drops.write_error_bytes, 9);
        w.io.fail_truncate = false;
        w.push(b"y\n");
        assert_eq!(data(&m, 0), b"y\n");
        Ok(())
    }

    #[test]
    fn the_segment_changes_after_the_line_that_reaches_the_cap_and_the_next_header_holds_the_totals()
    -> io::Result<()> {
        let mut m = Mem::default();
        let mut w = RingWriter::start(&mut m, RingKind::Log, [1; 16])?;
        let mut line = vec![b'l'; 4095];
        line.push(b'\n');
        let per_segment = usize::try_from(SEGMENT_CAP).map_err(io::Error::other)? / line.len();
        for _ in 0..per_segment {
            w.push(&line);
        }
        assert_eq!(w.stats().generation, 1);
        w.push(b"next\n");
        let h = head(&m, 1)?;
        assert_eq!(h.generation, 2);
        assert_eq!(h.start_bytes, SEGMENT_CAP);
        assert_eq!(h.start_lines, per_segment as u64);
        assert_eq!(data(&m, 1), b"next\n");
        Ok(())
    }
}
