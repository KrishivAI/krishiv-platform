// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The buffer file and the retry delay: bounded, nothing dropped, the head kept across reopen, compaction and a
//! crash mid-append.

use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use krishiv_platform_collector::buffer::{Buffer, DEFAULT_CAPACITY};
use krishiv_platform_collector::reader::{Line, Position};
use krishiv_platform_collector::retry::Backoff;

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn dir(name: &str) -> std::io::Result<(Dir, PathBuf)> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!(
        "krishiv-collector-buf-{name}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&d)?;
    let file = d.join("collector.buffer");
    Ok((Dir(d), file))
}

fn line(generation: u64, line: u64, text: &str) -> Line {
    Line {
        generation,
        line,
        text: text.to_owned(),
        lost_before: 0,
    }
}

/// `"1 1 {}\n"` is 7 bytes: an entry's size for a two-byte text and one-digit ids.
const ENTRY: u64 = 7;

#[test]
fn push_peek_ack_in_order() -> std::io::Result<()> {
    let (_d, file) = dir("order")?;
    let mut b = Buffer::open(file, DEFAULT_CAPACITY)?;
    assert!(b.is_empty());
    let lines = vec![
        line(1, 1, "{}"),
        line(1, 2, "{}"),
        line(2, 1, "{\"a\":\"b c\"}"),
    ];
    assert_eq!(b.push(&lines)?, 3);
    assert_eq!(b.len(), 3);
    assert_eq!(b.peek(2)?, lines[..2]);
    assert_eq!(b.peek(10)?, lines);
    b.ack(2)?;
    assert_eq!(
        b.acked(),
        Position {
            generation: 1,
            line: 2
        }
    );
    assert_eq!(b.peek(10)?, lines[2..]);
    b.ack(1)?;
    assert!(b.is_empty());
    assert_eq!(b.live_bytes(), 0);
    assert_eq!(b.peek(10)?, vec![]);
    Ok(())
}

#[test]
fn full_refuses_the_rest_until_an_ack() -> std::io::Result<()> {
    let (_d, file) = dir("full")?;
    let mut b = Buffer::open(file, 2 * ENTRY)?;
    let lines = vec![line(1, 1, "{}"), line(1, 2, "{}"), line(1, 3, "{}")];
    assert_eq!(b.push(&lines)?, 2, "the third does not fit");
    assert!(b.is_full());
    assert_eq!(b.push(&lines[2..])?, 0, "full takes nothing more");
    b.ack(1)?;
    assert!(!b.is_full());
    assert_eq!(
        b.push(&lines[2..])?,
        1,
        "the refused line is pushed again, not lost"
    );
    assert_eq!(b.peek(10)?, lines[1..]);
    Ok(())
}

#[test]
fn a_line_larger_than_the_capacity_is_an_error() -> std::io::Result<()> {
    let (_d, file) = dir("huge")?;
    let mut b = Buffer::open(file, 4)?;
    let err = b.push(&[line(1, 1, "{}")]).err().map(|e| e.kind());
    assert_eq!(err, Some(std::io::ErrorKind::InvalidInput));
    Ok(())
}

#[test]
fn lines_must_rise() -> std::io::Result<()> {
    let (_d, file) = dir("rise")?;
    let mut b = Buffer::open(file, DEFAULT_CAPACITY)?;
    b.push(&[line(2, 5, "{}")])?;
    for back in [line(2, 5, "{}"), line(2, 4, "{}"), line(1, 9, "{}")] {
        let err = b.push(&[back]).err().map(|e| e.kind());
        assert_eq!(err, Some(std::io::ErrorKind::InvalidInput));
    }
    assert_eq!(b.len(), 1);
    Ok(())
}

#[test]
fn reopen_keeps_live_entries_and_the_head() -> std::io::Result<()> {
    let (_d, file) = dir("reopen")?;
    let lines = vec![line(3, 1, "{}"), line(3, 2, "{}"), line(4, 1, "{}")];
    {
        let mut b = Buffer::open(file.clone(), DEFAULT_CAPACITY)?;
        b.push(&lines)?;
        b.ack(1)?;
    }
    let mut b = Buffer::open(file, DEFAULT_CAPACITY)?;
    assert_eq!(
        b.acked(),
        Position {
            generation: 3,
            line: 1
        }
    );
    assert_eq!(b.peek(10)?, lines[1..]);
    let err = b.push(&[line(4, 1, "{}")]).err().map(|e| e.kind());
    assert_eq!(
        err,
        Some(std::io::ErrorKind::InvalidInput),
        "the last pushed id survives a reopen"
    );
    Ok(())
}

#[test]
fn a_loss_is_kept_with_its_line_and_old_entries_are_read() -> std::io::Result<()> {
    let (_d, file) = dir("loss")?;
    // The form of a collector from before the number: no loss.
    std::fs::write(&file, "1 1 {}\n")?;
    let after_loss = Line {
        lost_before: 12,
        ..line(14, 1, "{}")
    };
    Buffer::open(file.clone(), DEFAULT_CAPACITY)?.push(std::slice::from_ref(&after_loss))?;
    assert_eq!(std::fs::read_to_string(&file)?, "1 1 {}\n14+12 1 {}\n");
    let b = Buffer::open(file.clone(), DEFAULT_CAPACITY)?;
    assert_eq!(b.peek(10)?, [line(1, 1, "{}"), after_loss]);
    std::fs::write(&file, "1+x 1 {}\n")?;
    let err = Buffer::open(file, DEFAULT_CAPACITY).err().map(|e| e.kind());
    assert_eq!(err, Some(std::io::ErrorKind::InvalidData));
    Ok(())
}

#[test]
fn a_part_line_from_a_crash_is_cut_off() -> std::io::Result<()> {
    let (_d, file) = dir("crash")?;
    {
        let mut b = Buffer::open(file.clone(), DEFAULT_CAPACITY)?;
        b.push(&[line(1, 1, "{}")])?;
    }
    std::fs::OpenOptions::new()
        .append(true)
        .open(&file)?
        .write_all(b"1 2 {\"half")?;
    let mut b = Buffer::open(file.clone(), DEFAULT_CAPACITY)?;
    assert_eq!(b.len(), 1);
    assert_eq!(std::fs::metadata(&file)?.len(), ENTRY);
    b.push(&[line(1, 2, "{}")])?;
    assert_eq!(b.peek(10)?, vec![line(1, 1, "{}"), line(1, 2, "{}")]);
    Ok(())
}

#[test]
fn compaction_moves_entries_and_keeps_the_head() -> std::io::Result<()> {
    let (_d, file) = dir("compact")?;
    let mut b = Buffer::open(file.clone(), 3 * ENTRY)?;
    b.push(&[line(1, 1, "{}"), line(1, 2, "{}"), line(1, 3, "{}")])?;
    b.ack(2)?;
    // One live entry at offset 2 * ENTRY; two more need the file compacted to fit in 3 * ENTRY.
    assert_eq!(b.push(&[line(1, 4, "{}"), line(1, 5, "{}")])?, 2);
    assert_eq!(std::fs::metadata(&file)?.len(), 3 * ENTRY);
    let want = vec![line(1, 3, "{}"), line(1, 4, "{}"), line(1, 5, "{}")];
    assert_eq!(b.peek(10)?, want);
    drop(b);
    let b = Buffer::open(file, 3 * ENTRY)?;
    assert_eq!(
        b.peek(10)?,
        want,
        "the head id is right in the compacted file"
    );
    Ok(())
}

#[test]
fn a_crash_after_compaction_before_any_head_store_misreads_nothing() -> std::io::Result<()> {
    // The head holds an id: an entry file without the acked ones (as after a compaction) opens the same.
    let (_d, file) = dir("compact-crash")?;
    {
        let mut b = Buffer::open(file.clone(), DEFAULT_CAPACITY)?;
        b.push(&[line(1, 1, "{}"), line(1, 2, "{}")])?;
        b.ack(1)?;
    }
    std::fs::write(&file, "1 2 {}\n")?;
    let b = Buffer::open(file, DEFAULT_CAPACITY)?;
    assert_eq!(b.peek(10)?, vec![line(1, 2, "{}")]);
    Ok(())
}

#[test]
fn bad_entries_and_head_are_invalid_data() -> std::io::Result<()> {
    let (_d, file) = dir("bad")?;
    std::fs::write(&file, "x 1 {}\n")?;
    let err = Buffer::open(file.clone(), DEFAULT_CAPACITY)
        .err()
        .map(|e| e.kind());
    assert_eq!(err, Some(std::io::ErrorKind::InvalidData));
    std::fs::write(&file, "")?;
    let mut head = file.clone().into_os_string();
    head.push(".head");
    std::fs::write(&head, "12")?;
    let err = Buffer::open(file, DEFAULT_CAPACITY).err().map(|e| e.kind());
    assert_eq!(err, Some(std::io::ErrorKind::InvalidData));
    Ok(())
}

#[test]
fn ack_of_more_than_live_is_an_error() -> std::io::Result<()> {
    let (_d, file) = dir("over-ack")?;
    let mut b = Buffer::open(file, DEFAULT_CAPACITY)?;
    b.push(&[line(1, 1, "{}")])?;
    b.ack(0)?;
    let err = b.ack(2).err().map(|e| e.kind());
    assert_eq!(err, Some(std::io::ErrorKind::InvalidInput));
    assert_eq!(b.len(), 1);
    Ok(())
}

#[test]
fn backoff_doubles_to_sixty_and_resets() {
    let mut b = Backoff::default();
    let secs: Vec<u64> = (0..9).map(|_| b.failed().as_secs()).collect();
    assert_eq!(secs, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
    b.succeeded();
    assert_eq!(b.failed(), Duration::from_secs(1));
}
