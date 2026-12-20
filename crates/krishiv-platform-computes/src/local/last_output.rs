// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The end of a member's output, for the reason of a failed start: its stderr file, or with a log writer the log
//! ring it wrote to (`local/writer.rs`).

use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use krishiv_platform_logring::RingKind;
use krishiv_platform_logring::reader::{self, Place};
use rustix::fs::OFlags;

/// How much of the file's end is read.
const TAIL_BYTES: u64 = 4096;
/// How many lines are kept, the last ones.
const LINES: usize = 3;
/// How long the answer is at most, in characters.
const CHARS: usize = 600;

/// The last [`LINES`] lines with text of the file at `path`, joined by `; `, without control characters and at most
/// [`CHARS`] long. The end is kept, because the newest line is usually the error. `None` when there are none or the
/// file does not read. Follows no link and reads a regular file only.
pub(super) fn read(path: &Path) -> Option<String> {
    let flags = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits();
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(i32::try_from(flags).ok()?)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    file.seek(SeekFrom::Start(meta.len().saturating_sub(TAIL_BYTES)))
        .ok()?;
    let mut tail = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut tail).ok()?;
    last_lines(&tail)
}

/// Bytes asked of one ring read: whole lines up to this, so one of the longest log line always fits.
const RING_READ: usize = 1 << 20;

/// As [`read`], from the log ring in `dir`: the ring is read from its oldest line to its newest and only the last
/// [`TAIL_BYTES`] are kept. A ring holds at most two segments, so this reads at most about 32 MiB, and only for a
/// member that ended before it was ready. `None` when the ring has no lines or does not read.
pub(super) fn read_ring(dir: &Path) -> Option<String> {
    let keep = usize::try_from(TAIL_BYTES).ok()?;
    let mut place = Place::default();
    let mut tail: Vec<u8> = Vec::new();
    loop {
        let batch = reader::read(dir, RingKind::Log, &place, RING_READ).ok()?;
        if batch.data.is_empty() {
            break;
        }
        tail.extend_from_slice(&batch.data);
        let cut = tail.len().saturating_sub(keep);
        tail.drain(..cut);
        place = batch.next;
    }
    last_lines(&tail)
}

/// The last [`LINES`] lines with text of `tail`, as [`read`] gives them.
fn last_lines(tail: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(tail);
    let mut lines: Vec<String> = text
        .lines()
        .rev()
        .map(|l| l.replace(char::is_control, " ").trim().to_owned())
        .filter(|l| !l.is_empty())
        .take(LINES)
        .collect();
    lines.reverse();
    let joined = lines.join("; ");
    let cut = joined.chars().count().saturating_sub(CHARS);
    (!joined.is_empty()).then(|| joined.chars().skip(cut).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_lines_bounded_and_without_control_characters() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("stderr.log");
        assert_eq!(read(&file), None, "no file");
        fs::write(&file, "\n \n")?;
        assert_eq!(read(&file), None, "no text");
        fs::write(&file, "one\ntwo\n\nthree\u{1b}[0m\nfour\n")?;
        assert_eq!(read(&file).as_deref(), Some("two; three [0m; four"));
        fs::write(&file, "x".repeat(10_000))?;
        assert_eq!(read(&file).map(|t| t.len()), Some(CHARS));
        let long = format!("{} first\n{} the error\n", "a".repeat(500), "b".repeat(500));
        fs::write(&file, long)?;
        let text = read(&file).unwrap_or_default();
        assert_eq!(text.chars().count(), CHARS);
        assert!(
            text.contains(" first; b") && text.ends_with("b the error"),
            "{text}"
        );
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&file, &link)?;
        assert_eq!(read(&link), None, "a link is not followed");
        assert_eq!(read(dir.path()), None, "a folder");
        dir.close()
    }

    #[test]
    fn the_last_lines_of_a_ring_across_its_segments() -> std::io::Result<()> {
        use krishiv_platform_logring::writer::RingWriter;

        let dir = tempfile::tempdir()?;
        let ring = dir.path().join("logs");
        krishiv_platform_logring::make_ring_dir(&ring)?;
        assert_eq!(read_ring(&ring), None, "a ring with no segment");
        let mut w = RingWriter::create(&ring, RingKind::Log)?;
        assert_eq!(read_ring(&ring), None, "no lines yet");
        // Past one segment, so the oldest lines were overwritten and the read crosses both.
        let line = format!("{}\n", "x".repeat(4000));
        for _ in 0..(5 << 10) {
            w.push(line.as_bytes());
        }
        w.push(b"one\ntwo\n\nthree\x1b[0m\nkrishiv server: no such config\n");
        w.finish()?;
        assert_eq!(
            read_ring(&ring).as_deref(),
            Some("two; three [0m; krishiv server: no such config")
        );
        dir.close()
    }
}
