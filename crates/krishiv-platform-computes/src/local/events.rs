// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The event file of a member, until engine need CM-E3 ("The event file"): the engine writes its
//! JSON-lines events into **its own directory**, `<member dir>/events/ev.NNNNNN.jsonl`
//! (`krishiv.events.file.path` = `<member dir>/events/ev`, `maxBytes` [`MAX_BYTES`], `maxFiles` [`MAX_FILES`], so
//! the engine bounds it). A member without a user has its event file in its data directory, which `platformd`
//! reads itself and posts before `delete` removes it ([`DrainEvents`]). A member with a user has it in its own
//! directory, and `platformd` never opens it: the collector reads it through the helper's **`read`**
//! ([`super::launch`]), run as the member's user, which is this module.
//!
//! - `krishiv-launch read --uid <uid> --dir <events dir>` lists the segments, one `<number> <bytes>` line each,
//!   ascending, at most [`LISTED`] (the highest numbers: the engine keeps [`MAX_FILES`]), so a directory filled
//!   with names cannot make the listing large;
//! - `krishiv-launch read --uid <uid> --dir <events dir> --segment <n> [--from <offset>] [--max <bytes>]` streams
//!   at most `max` bytes ([`READ_MAX`] at most) of segment `n` from `offset` on its stdout, a pipe to `platformd`.
//!
//! The directory and the segment are opened with `O_NOFOLLOW` (the segment by `openat` from the directory's
//! descriptor, never by a path through it), and anything but a regular file is refused (a FIFO is opened
//! `O_NONBLOCK`, so it cannot hang the read before its type is seen); a listed name that is a link, a FIFO or a
//! directory is left out. A hard link is a regular file, but the read runs as the member's user, so it reads only
//! what the member could read anyway, never a file of `platformd`'s **.

use std::collections::BTreeMap;
use std::ffi::{CStr, OsStr};
use std::future::Future;
use std::io::{self, Read as _, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;

use crate::backend::MemberId;

/// What `delete` asks before a member's directory goes, so the records still in its event file are posted: only
/// for a member without a user, whose file is in that directory (`platformd` runs the collector).
pub trait DrainEvents: std::fmt::Debug + Send + Sync {
    /// Posts what `member`'s event file in `dir` still holds, as its last batch. `Err` when it could not yet: the
    /// member stays and `delete` answers `Unavailable` with the reason, so it is asked again.
    fn drain<'a>(
        &'a self,
        member: MemberId,
        dir: &'a std::path::Path,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;
}

/// The event file's directory under the member's directory.
pub const DIR: &str = "events";

/// The event file's prefix in [`DIR`]: segment `n` is `ev.<n, at least 6 digits>.jsonl` (the engine's
/// `JsonLinesSink::segment_path`).
pub const STEM: &str = "ev";

/// A member's `krishiv.events.file.maxBytes`.
pub const MAX_BYTES: u64 = 16 << 20;

/// A member's `krishiv.events.file.maxFiles`.
pub const MAX_FILES: u64 = 2;

/// The most segments a listing names *(mine: the engine keeps [`MAX_FILES`]; a few more cover a rotation seen
/// half done and an engine run with other settings before)*.
pub const LISTED: usize = 16;

/// The most bytes one `read` streams *(mine: two segments' worth, so a segment is read whole in one call)*.
pub const READ_MAX: u64 = 2 * MAX_BYTES;

/// The engine's setting keys of the event file, which `platformd` sets for a member with a user and never takes
/// from the member's spec.
pub const PATH_KEY: &str = "krishiv.events.file.path";
/// See [`PATH_KEY`].
pub const MAX_BYTES_KEY: &str = "krishiv.events.file.maxBytes";
/// See [`PATH_KEY`].
pub const MAX_FILES_KEY: &str = "krishiv.events.file.maxFiles";

/// One segment of a listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    /// Its number (the engine counts up from 1 across restarts).
    pub number: u64,
    /// Its size when listed.
    pub bytes: u64,
}

/// The file name of segment `n`.
#[must_use]
pub fn segment_name(n: u64) -> String {
    format!("{STEM}.{n:06}.jsonl")
}

/// The number of a segment's file name: `ev.` then ASCII digits (at least 6, as the engine writes them) then
/// `.jsonl`; `None` for any other name.
#[must_use]
pub fn segment_number(name: &OsStr) -> Option<u64> {
    let digits = name
        .as_bytes()
        .strip_prefix(STEM.as_bytes())?
        .strip_prefix(b".")?
        .strip_suffix(b".jsonl")?;
    if digits.len() < 6 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

fn open_dir(dir: &Path) -> io::Result<OwnedFd> {
    Ok(rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

/// The segments in `dir`, ascending, the [`LISTED`] highest; a missing directory lists none (the engine has
/// written no event yet). A name that is not a regular file is left out.
/// Memory is bounded by [`LISTED`]; time is one `statat` per matching name, bounded for a member with a user by
/// the `read` helper's own bound ([`crate::local::LocalUsers::helper_bound`]), at whose end it is ended.
///
/// # Errors
/// The directory is a link or not a directory, or does not list.
pub fn list(dir: &Path) -> io::Result<Vec<Segment>> {
    let fd = match open_dir(dir) {
        Ok(fd) => fd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let listing = rustix::fs::openat(
        &fd,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let mut found = BTreeMap::new();
    for entry in rustix::fs::Dir::new(listing)? {
        let entry = entry?;
        let name: &CStr = entry.file_name();
        let Some(number) = segment_number(OsStr::from_bytes(name.to_bytes())) else {
            continue;
        };
        let st = match rustix::fs::statat(&fd, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => st,
            // Rotated away meanwhile.
            Err(Errno::NOENT) => continue,
            Err(e) => return Err(e.into()),
        };
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
            continue;
        }
        found.insert(number, u64::try_from(st.st_size).unwrap_or(0));
        if found.len() > LISTED {
            found.pop_first();
        }
    }
    Ok(found
        .into_iter()
        .map(|(number, bytes)| Segment { number, bytes })
        .collect())
}

/// Writes [`list`]'s answer as lines of `<number> <bytes>`.
///
/// # Errors
/// As [`list`], or the write.
pub fn write_list(dir: &Path, out: &mut impl Write) -> io::Result<()> {
    for s in list(dir)? {
        writeln!(out, "{} {}", s.number, s.bytes)?;
    }
    out.flush()
}

/// Parses [`write_list`]'s lines.
///
/// # Errors
/// A line that is not two numbers.
pub fn parse_list(text: &str) -> Result<Vec<Segment>, String> {
    text.lines()
        .map(|line| {
            let (n, b) = line
                .split_once(' ')
                .ok_or_else(|| format!("listing line {line:?}"))?;
            Ok(Segment {
                number: n.parse().map_err(|_| format!("listing line {line:?}"))?,
                bytes: b.parse().map_err(|_| format!("listing line {line:?}"))?,
            })
        })
        .collect()
}

/// Copies at most `max` bytes of segment `number` in `dir` from `from` into `out`; returns the bytes copied.
///
/// # Errors
/// `max` is over [`READ_MAX`]; the directory or the segment is a link; the segment is not a regular file (a FIFO,
/// a directory, a device); a read or write failed.
pub fn read(dir: &Path, number: u64, from: u64, max: u64, out: &mut impl Write) -> io::Result<u64> {
    if max > READ_MAX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("--max {max} is over {READ_MAX}"),
        ));
    }
    let at = open_dir(dir)?;
    let name = segment_name(number);
    let fd = rustix::fs::openat(
        &at,
        name.as_str(),
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| match e {
        // `O_NOFOLLOW` on a link.
        Errno::LOOP => io::Error::new(io::ErrorKind::InvalidInput, format!("{name} is a link")),
        e => io::Error::from(e),
    })?;
    let st = rustix::fs::fstat(&fd)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} is not a regular file"),
        ));
    }
    let mut file = std::fs::File::from(fd);
    io::Seek::seek(&mut file, io::SeekFrom::Start(from))?;
    let copied = io::copy(&mut file.take(max), out)?;
    out.flush()?;
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// A scratch directory of its own per test, made with `mkdir` mode 0700, which fails when the name exists:
    /// nobody else can have placed or opened it.
    fn scratch(tag: &str) -> io::Result<std::path::PathBuf> {
        use std::os::unix::fs::DirBuilderExt as _;
        // A test-only scratch directory, created exclusively (0700, failing on an existing name); no security
        // decision reads it.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!("krishiv-events-{tag}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(dir)
    }

    #[test]
    fn segment_names_round_trip_and_only_the_engines_names_count() {
        assert_eq!(segment_name(7), "ev.000007.jsonl");
        assert_eq!(segment_name(1_234_567), "ev.1234567.jsonl");
        for n in [1, 999_999, 1_000_000, u64::MAX] {
            assert_eq!(segment_number(OsStr::new(&segment_name(n))), Some(n));
        }
        for name in [
            "ev.7.jsonl",
            "ev.00000x.jsonl",
            "ev.+00007.jsonl",
            "ev.000007.json",
            "xev.000007.jsonl",
            "ev.000007.jsonl.tmp",
            "ev.99999999999999999999.jsonl",
        ] {
            assert_eq!(segment_number(OsStr::new(name)), None, "{name}");
        }
        assert_eq!(
            segment_number(OsStr::from_bytes(b"ev.\xff00007.jsonl")),
            None
        );
    }

    #[test]
    fn a_listing_names_regular_segments_only_and_reads_back() -> TestResult {
        let d = scratch("list")?;
        assert!(list(&d.join("missing"))?.is_empty());
        fs::write(d.join(segment_name(3)), "abc\n")?;
        fs::write(d.join(segment_name(4)), "de\n")?;
        fs::write(d.join("other.txt"), "x")?;
        std::os::unix::fs::symlink(d.join(segment_name(3)), d.join(segment_name(5)))?;
        fs::create_dir(d.join(segment_name(6)))?;
        rustix::fs::mknodat(
            rustix::fs::CWD,
            d.join(segment_name(7)),
            FileType::Fifo,
            Mode::RUSR | Mode::WUSR,
            0,
        )?;
        let want = [
            Segment {
                number: 3,
                bytes: 4,
            },
            Segment {
                number: 4,
                bytes: 3,
            },
        ];
        assert_eq!(list(&d)?, want);
        let mut out = Vec::new();
        write_list(&d, &mut out)?;
        assert_eq!(String::from_utf8(out.clone())?, "3 4\n4 3\n");
        assert_eq!(parse_list(&String::from_utf8(out)?)?, want);
        assert!(parse_list("3\n").is_err() && parse_list("a 1\n").is_err());
        fs::remove_dir_all(&d)?;
        Ok(())
    }

    #[test]
    fn a_listing_keeps_the_highest_numbers_when_the_directory_is_filled() -> TestResult {
        let d = scratch("many")?;
        for n in 1..=100 {
            fs::write(d.join(segment_name(n)), "")?;
        }
        let got = list(&d)?;
        assert_eq!(got.len(), LISTED);
        assert_eq!(got.first().map(|s| s.number), Some(85));
        assert_eq!(got.last().map(|s| s.number), Some(100));
        fs::remove_dir_all(&d)?;
        Ok(())
    }

    #[test]
    fn a_read_streams_a_window_of_a_regular_segment() -> TestResult {
        let d = scratch("read")?;
        fs::write(d.join(segment_name(2)), "0123456789")?;
        let mut out = Vec::new();
        assert_eq!(read(&d, 2, 3, 4, &mut out)?, 4);
        assert_eq!(out, b"3456");
        out.clear();
        assert_eq!(read(&d, 2, 8, READ_MAX, &mut out)?, 2);
        assert_eq!(out, b"89");
        out.clear();
        assert_eq!(read(&d, 2, 50, 4, &mut out)?, 0);
        assert!(read(&d, 2, 0, READ_MAX + 1, &mut out).is_err());
        assert_eq!(
            read(&d, 9, 0, 1, &mut out).map_err(|e| e.kind()),
            Err(io::ErrorKind::NotFound)
        );
        fs::remove_dir_all(&d)?;
        Ok(())
    }

    #[test]
    fn a_read_refuses_links_fifos_and_directories() -> TestResult {
        let d = scratch("refuse")?;
        let secret = d.join("secret");
        fs::write(&secret, "platformd's")?;
        std::os::unix::fs::symlink(&secret, d.join(segment_name(1)))?;
        rustix::fs::mknodat(
            rustix::fs::CWD,
            d.join(segment_name(2)),
            FileType::Fifo,
            Mode::RUSR | Mode::WUSR,
            0,
        )?;
        fs::create_dir(d.join(segment_name(3)))?;
        let mut out = Vec::new();
        for n in 1..=3 {
            let e = read(&d, n, 0, 64, &mut out).err();
            assert!(e.is_some(), "segment {n} was read");
        }
        assert!(out.is_empty());
        // A linked events directory is refused too.
        let real = d.join("real");
        fs::create_dir(&real)?;
        fs::write(real.join(segment_name(1)), "x")?;
        let linked = d.join("linked");
        std::os::unix::fs::symlink(&real, &linked)?;
        assert!(read(&linked, 1, 0, 64, &mut out).is_err());
        assert!(list(&linked).is_err());
        assert!(out.is_empty());
        fs::remove_dir_all(&d)?;
        Ok(())
    }
}
