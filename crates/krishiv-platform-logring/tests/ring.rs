// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The ring over real files: the size bound, the collector's read (whole lines, overwrite gap, end mark) and the
//! second writer's refusal (the binary's own test is computes', which builds it).

use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use krishiv_platform_logring::header::Header;
use krishiv_platform_logring::reader::{self, Place};
use krishiv_platform_logring::writer::RingWriter;
use krishiv_platform_logring::{
    End, HEADER_LEN, MAX_LOG_LINE, NOTE_LEN, RingKind, SEGMENT_CAP, make_ring_dir,
};

type Res = Result<(), Box<dyn std::error::Error>>;

const MAX_READ: usize = 4 << 20;

/// A fresh parent directory; the ring directory itself is `<parent>/ring`, made by the test.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> io::Result<Self> {
        let dir = std::env::temp_dir().join(format!(
            "krishiv-logring-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn ring(&self) -> PathBuf {
        self.0.join("ring")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn numbered(i: u64, width: usize) -> Vec<u8> {
    let mut line = format!("{i:0width$}").into_bytes();
    line.push(b'\n');
    line
}

/// Reads from `place` until a read returns nothing more.
fn drain(dir: &Path, place: &mut Place) -> Result<(Vec<u8>, u64, u64), reader::ReadError> {
    let (mut all, mut lost_bytes, mut lost_lines) = (Vec::new(), 0, 0);
    loop {
        let b = reader::read(dir, RingKind::Log, place, MAX_READ)?;
        lost_bytes += b.lost_bytes;
        lost_lines += b.lost_lines;
        let done = b.data.is_empty();
        all.extend_from_slice(&b.data);
        *place = b.next;
        if done {
            return Ok((all, lost_bytes, lost_lines));
        }
    }
}

#[test]
fn ten_times_the_cap_printed_leaves_at_most_two_segments_and_two_lines_on_disk() -> Res {
    let s = Scratch::new("bound")?;
    make_ring_dir(&s.ring())?;
    let mut w = RingWriter::create(&s.ring(), RingKind::Log)?;
    // Lines of an odd length, and one over the cut, so segment ends never fall on the cap exactly.
    let line = vec![b'a'; 1000];
    let mut written = 0u64;
    while written < 10 * SEGMENT_CAP {
        w.push(&line);
        w.push(b"\n");
        written += 1001;
    }
    w.push(&vec![b'b'; 3 * MAX_LOG_LINE]);
    let stats = w.finish()?;
    assert!(stats.generation >= 10, "generation {}", stats.generation);
    // No rotation leaves an archived segment: the ring's directory holds the two segments alone.
    let mut names = fs::read_dir(s.ring())?
        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    assert_eq!(names, ["log.0", "log.1"]);
    let bound = HEADER_LEN + SEGMENT_CAP + MAX_LOG_LINE as u64;
    for name in ["log.0", "log.1"] {
        let len = fs::metadata(s.ring().join(name))?.len();
        assert!(len <= bound, "{name} is {len} bytes, over {bound}");
    }
    Ok(())
}

#[test]
fn a_read_with_no_limit_is_bounded_by_the_segment_not_the_argument() -> Res {
    let s = Scratch::new("nolimit")?;
    make_ring_dir(&s.ring())?;
    let mut w = RingWriter::create(&s.ring(), RingKind::Log)?;
    w.push(b"one\n");
    w.finish()?;
    let b = reader::read(&s.ring(), RingKind::Log, &Place::default(), usize::MAX)?;
    assert_eq!(b.data, b"one\n");
    Ok(())
}

#[test]
fn a_reader_that_keeps_up_gets_every_line_once_in_order_across_segment_changes() -> Res {
    let s = Scratch::new("keep-up")?;
    make_ring_dir(&s.ring())?;
    let mut w = RingWriter::create(&s.ring(), RingKind::Log)?;
    let mut place = Place::default();
    let (mut expected, mut got) = (Vec::new(), Vec::new());
    for i in 0..300_000u64 {
        let line = numbered(i, 120);
        w.push(&line);
        expected.extend_from_slice(&line);
        if i % 10_000 == 0 {
            let (data, lost, _) = drain(&s.ring(), &mut place)?;
            assert_eq!(lost, 0);
            got.extend_from_slice(&data);
        }
    }
    let stats = w.finish()?;
    let (data, lost, _) = drain(&s.ring(), &mut place)?;
    assert_eq!(lost, 0);
    got.extend_from_slice(&data);
    assert!(stats.generation >= 3);
    assert_eq!(got.len(), expected.len());
    assert!(
        got == expected,
        "the shipped stream differs from the written one"
    );
    assert_eq!(
        (place.bytes, place.lines),
        (stats.total_bytes, stats.total_lines)
    );
    Ok(())
}

#[test]
fn a_reader_left_behind_gets_the_gap_by_subtraction_and_resumes_at_a_whole_line() -> Res {
    let s = Scratch::new("gap")?;
    make_ring_dir(&s.ring())?;
    let mut w = RingWriter::create(&s.ring(), RingKind::Log)?;
    let mut i = 0u64;
    while w.stats().total_bytes < 3 * SEGMENT_CAP + 100 {
        w.push(&numbered(i, 99));
        i += 1;
    }
    let stats = w.finish()?;
    let mut place = Place::default();
    let (data, lost_bytes, lost_lines) = drain(&s.ring(), &mut place)?;
    // Every line is 100 bytes, so the first line shipped is number `lost_lines`.
    assert_eq!(lost_bytes, lost_lines * 100);
    assert_eq!(&data[..100], numbered(lost_lines, 99).as_slice());
    assert_eq!(lost_bytes + data.len() as u64, stats.total_bytes);
    assert_eq!(place.lines, stats.total_lines);
    Ok(())
}

#[test]
fn a_line_being_written_is_not_shipped_until_its_end_and_the_end_mark_is_read() -> Res {
    let s = Scratch::new("partial")?;
    make_ring_dir(&s.ring())?;
    let mut w = RingWriter::create(&s.ring(), RingKind::Log)?;
    w.push(b"one\ntwo\n");
    // A write in progress: bytes past the last line end with no `\n` yet.
    let seg = OpenOptions::new()
        .write(true)
        .open(s.ring().join("log.0"))?;
    seg.write_at(b"par", HEADER_LEN + 8)?;
    let b = reader::read(&s.ring(), RingKind::Log, &Place::default(), MAX_READ)?;
    assert_eq!(b.data, b"one\ntwo\n");
    assert_eq!((b.next.bytes, b.next.lines), (8, 2));
    assert_eq!(b.end, None);
    w.push(b"three\n");
    w.finish()?;
    let b = reader::read(&s.ring(), RingKind::Log, &b.next, MAX_READ)?;
    assert_eq!(b.data, b"three\n");
    assert_eq!(b.end, Some(End::PipesClosed));
    assert_eq!(b.generation, Some(1));
    Ok(())
}

#[test]
fn a_kept_directory_or_segment_is_never_written_by_a_second_writer() -> Res {
    let s = Scratch::new("second")?;
    make_ring_dir(&s.ring())?;
    assert_eq!(
        make_ring_dir(&s.ring()).map_err(|e| e.kind()),
        Err(io::ErrorKind::AlreadyExists)
    );
    let w = RingWriter::create(&s.ring(), RingKind::Log)?;
    w.finish()?;
    let again = RingWriter::create(&s.ring(), RingKind::Log)
        .map(|_| ())
        .map_err(|e| e.kind());
    assert_eq!(again, Err(io::ErrorKind::AlreadyExists));
    let other = reader::read(
        &s.ring(),
        RingKind::Log,
        &Place {
            writer: Some([0; 16]),
            ..Place::default()
        },
        MAX_READ,
    );
    assert!(matches!(other, Err(reader::ReadError::OtherWriter)));
    Ok(())
}

#[test]
fn a_segment_of_a_later_header_version_is_refused_by_name_not_read_as_absent() -> Res {
    let s = Scratch::new("version")?;
    make_ring_dir(&s.ring())?;
    let mut w = RingWriter::create(&s.ring(), RingKind::Log)?;
    w.push(b"one\n");
    w.finish()?;
    // Byte 4 of the header is the format version.
    let seg = OpenOptions::new()
        .write(true)
        .open(s.ring().join("log.0"))?;
    seg.write_at(&[u8::MAX], 4)?;
    let b = reader::read(&s.ring(), RingKind::Log, &Place::default(), MAX_READ);
    assert!(matches!(b, Err(reader::ReadError::Version(u8::MAX))));
    Ok(())
}

#[test]
fn the_live_end_is_the_mark_of_a_finished_writer_and_none_for_a_writer_gone_without_it() -> Res {
    // No segment at all: a writer that never started its ring is read as lost.
    let s = Scratch::new("live-end")?;
    make_ring_dir(&s.ring())?;
    assert_eq!(reader::live_end(&s.ring(), RingKind::Log)?, None);
    // A writer that went away mid-stream, past two segment changes, wrote no mark.
    let mut w = RingWriter::create(&s.ring(), RingKind::Log)?;
    let line = numbered(0, 4095);
    let mut generation = 0;
    while generation < 3 {
        w.push(&line);
        generation = w.stats().generation;
    }
    drop(w);
    assert_eq!(reader::live_end(&s.ring(), RingKind::Log)?, None);
    // A writer that ended at the end of its pipes after segment changes: the mark is the live segment's.
    let t = Scratch::new("live-end-finished")?;
    make_ring_dir(&t.ring())?;
    let mut w = RingWriter::create(&t.ring(), RingKind::Log)?;
    while w.stats().generation < 3 {
        w.push(&line);
    }
    w.finish()?;
    assert_eq!(
        reader::live_end(&t.ring(), RingKind::Log)?,
        Some(End::PipesClosed)
    );
    Ok(())
}

#[test]
fn the_live_end_reads_the_highest_generation_not_an_older_segment_with_a_mark() -> Res {
    let s = Scratch::new("live-end-older")?;
    make_ring_dir(&s.ring())?;
    let mut w = RingWriter::create(&s.ring(), RingKind::Log)?;
    w.push(b"one\n");
    w.finish()?;
    // Generation 2 started in the other segment with no mark yet: the mark in generation 1 is not the live one.
    let mut b = [0u8; 128];
    let n = fs::File::open(s.ring().join("log.0"))?.read_at(&mut b, 0)?;
    let mut h = Header::decode(&b[..n])?;
    (h.generation, h.end) = (2, None);
    let next = OpenOptions::new()
        .write(true)
        .open(s.ring().join("log.1"))?;
    next.write_at(&h.encode(), 0)?;
    assert_eq!(reader::live_end(&s.ring(), RingKind::Log)?, None);
    // A later header version in either segment is refused by name.
    next.write_at(&[u8::MAX], 4)?;
    assert!(matches!(
        reader::live_end(&s.ring(), RingKind::Log),
        Err(reader::ReadError::Version(u8::MAX))
    ));
    Ok(())
}

#[test]
fn the_note_and_the_closing_time_come_back_and_only_from_a_finished_ring() -> Res {
    for note in [None, Some([7u8; NOTE_LEN])] {
        let s = Scratch::new(if note.is_some() { "noted" } else { "not-noted" })?;
        make_ring_dir(&s.ring())?;
        let mut w = RingWriter::create(&s.ring(), RingKind::Log)?;
        assert_eq!(reader::closing(&s.ring())?, None);
        w.push(b"one line\n");
        w.finish_with(note)?;
        let closing = reader::closing(&s.ring())?.ok_or("no closing in a finished ring")?;
        assert_eq!(closing.note, note);
        assert!(closing.at_ms > 1_700_000_000_000, "{}", closing.at_ms);
    }
    Ok(())
}
