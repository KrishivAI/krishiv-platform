// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The segment reader: whole lines only, positions across segments and restarts, removed segments counted.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use krishiv_platform_collector::reader::{Position, Reader, segment_path};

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
        "krishiv-collector-{name}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&d)?;
    let prefix = d.join("events");
    Ok((Dir(d), prefix))
}

fn append(prefix: &Path, n: u64, text: &str) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(segment_path(prefix, n))?
        .write_all(text.as_bytes())
}

/// Each line as (generation, line, text).
type Ids = Vec<(u64, u64, String)>;

fn ids(r: &mut Reader, max: usize) -> std::io::Result<(Ids, u64)> {
    let b = r.read(max)?;
    Ok((
        b.lines
            .into_iter()
            .map(|l| (l.generation, l.line, l.text))
            .collect(),
        b.lost_segments,
    ))
}

#[test]
fn no_directory_and_no_segments_read_nothing() -> std::io::Result<()> {
    let mut r = Reader::new(
        std::env::temp_dir().join("krishiv-collector-absent-dir/x/events"),
        Position::default(),
    );
    assert_eq!(ids(&mut r, 10)?, (vec![], 0));
    let (_d, prefix) = dir("empty")?;
    assert_eq!(
        ids(&mut Reader::new(prefix, Position::default()), 10)?,
        (vec![], 0)
    );
    Ok(())
}

#[test]
fn a_half_written_tail_waits_for_its_newline() -> std::io::Result<()> {
    let (_d, prefix) = dir("tail")?;
    append(&prefix, 1, "a\nb\nhal")?;
    let mut r = Reader::new(prefix.clone(), Position::default());
    assert_eq!(
        ids(&mut r, 10)?,
        (vec![(1, 1, "a".into()), (1, 2, "b".into())], 0)
    );
    assert_eq!(ids(&mut r, 10)?, (vec![], 0));
    append(&prefix, 1, "f\n")?;
    assert_eq!(ids(&mut r, 10)?, (vec![(1, 3, "half".into())], 0));
    assert_eq!(
        r.position(),
        Position {
            generation: 1,
            line: 3
        }
    );
    Ok(())
}

#[test]
fn reads_across_segments_with_a_limit_and_resumes_from_a_position() -> std::io::Result<()> {
    let (_d, prefix) = dir("segments")?;
    append(&prefix, 1, "a\nb\n")?;
    append(&prefix, 2, "c\n")?;
    append(&prefix, 3, "d\ne\n")?;
    let mut r = Reader::new(prefix.clone(), Position::default());
    assert_eq!(
        ids(&mut r, 3)?,
        (
            vec![(1, 1, "a".into()), (1, 2, "b".into()), (2, 1, "c".into())],
            0
        )
    );
    assert_eq!(
        ids(&mut r, 10)?,
        (vec![(3, 1, "d".into()), (3, 2, "e".into())], 0)
    );
    // A restart from an accepted position rescans to it and goes on.
    let mut again = Reader::new(
        prefix,
        Position {
            generation: 3,
            line: 1,
        },
    );
    assert_eq!(ids(&mut again, 10)?, (vec![(3, 2, "e".into())], 0));
    Ok(())
}

#[test]
fn removed_segments_are_counted_lost() -> std::io::Result<()> {
    let (_d, prefix) = dir("lost")?;
    append(&prefix, 5, "x\n")?;
    append(&prefix, 8, "y\n")?;
    // The position's own segment (2) and 3, 4 are gone; 6, 7 between 5 and 8 too.
    let mut r = Reader::new(
        prefix.clone(),
        Position {
            generation: 2,
            line: 4,
        },
    );
    assert_eq!(
        ids(&mut r, 10)?,
        (vec![(5, 1, "x".into()), (8, 1, "y".into())], 5)
    );
    // A first start (generation 0) loses nothing before the first segment.
    let mut fresh = Reader::new(prefix, Position::default());
    assert_eq!(ids(&mut fresh, 1)?, (vec![(5, 1, "x".into())], 0));
    Ok(())
}

#[test]
fn a_position_past_the_segment_end_is_an_error() -> std::io::Result<()> {
    let (_d, prefix) = dir("short")?;
    append(&prefix, 1, "a\n")?;
    let err = Reader::new(
        prefix,
        Position {
            generation: 1,
            line: 3,
        },
    )
    .read(10)
    .err();
    assert_eq!(err.map(|e| e.kind()), Some(std::io::ErrorKind::InvalidData));
    Ok(())
}

#[test]
fn other_files_in_the_directory_are_not_segments() -> std::io::Result<()> {
    let (_d, prefix) = dir("others")?;
    append(&prefix, 1, "a\n")?;
    std::fs::write(prefix.with_file_name("events.x.jsonl"), "no\n")?;
    std::fs::write(prefix.with_file_name("other.000002.jsonl"), "no\n")?;
    assert_eq!(
        ids(&mut Reader::new(prefix, Position::default()), 10)?,
        (vec![(1, 1, "a".into())], 0)
    );
    Ok(())
}
