// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The unpack of `krishiv-operator fetch`: one pass over a
//! zstd-compressed tar stream that hashes, decompresses and unpacks it into a staging directory in `env`, and
//! renames the staging directory into place only when the stream has ended and its sha-256 is `archiveSha256`.
//!
//! - **Streams.** Nothing is held in memory or stored as an archive: the raw bytes are hashed as they are read,
//!   ruzstd decompresses them with a window of at most [`MAX_WINDOW_BYTES`] (the container has 128 MiB), and tar
//!   entries are written as they come.
//! - **Hard counts in this code**, never the volume's limit: file content stops at `unpackedBytes` and entries
//!   (files, directories, links, and the parent directories this code makes) at `fetch_max_entries`. A file that
//!   would pass the byte count is not written at all: [`FetchError::OverSize`].
//! - **An allowance on the decompressed stream**: tar reads a GNU long name, a GNU long link
//!   or a PAX header whole into memory, and skips the data of a directory or link entry, outside both counts. So
//!   every read from the decompressor is charged to an allowance: [`HEADER_ALLOWANCE`] for each step to the next
//!   entry (its extension headers, its header, the previous entry's padding and skipped data), and a regular
//!   file's size for its copy. Past it is [`FetchError::OverSize`]. Memory stays within the allowance and the
//!   work within `unpackedBytes` plus entries times the allowance.
//! - **Entries:** regular files, directories and relative symbolic links that stay inside the staging directory.
//!   Hard links, devices, FIFOs, sparse files, absolute paths, `..` and duplicates are [`FetchError::Invalid`].
//! - **No path goes through a link**: every parent of an entry must be a directory this pass made, checked
//!   with `symlink_metadata` (which never follows), so a link written by one entry is never followed by a later
//!   one. Only this process writes the staging directory, so the check is not raced.
//! - **A link's target** is relative, made of leading `..` components then plain names (no `..` after a name, so
//!   no `l/..` through another link), and its leading `..` never climb above the staging directory.
//! - **An environment already in place is used as it is**: only a hash match renames
//!   into `env/<lock_hash>` and the engine mounts `env` read-only, so one that exists was verified, and a re-run
//!   init container takes it without reading the stream again.
//! - **Only a match is used:** on any failure the staging directory is removed and nothing is renamed, so the
//!   engine container (which never starts after a failed init container) could not see a partial environment.
//!
//! The GET of the short read URL from the compute-internal listener and the binary's `fetch` subcommand come with
//! the operator binary; the exit codes are [`crate::pod::fetch_exit`].

use std::cell::Cell;
use std::collections::HashSet;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use ruzstd::decoding::StreamingDecoder;
use sha2::{Digest, Sha256};
use tar::EntryType;

use crate::pod::fetch_exit;

/// The largest zstd window the fetch decodes (a `zstd --long` archive past it is refused): a quarter of the
/// container's 128 MiB.
pub const MAX_WINDOW_BYTES: u64 = 32 * 1024 * 1024;

/// The most bytes read after the tar's end, decompressed or raw (padding, the frame's checksum); more is refused.
pub const MAX_TAIL_BYTES: u64 = 1024 * 1024;

/// The decompressed bytes allowed for each step to the next entry: its GNU long name, long link and PAX headers,
/// its header, and the padding and skipped data of the entry before it.
pub const HEADER_ALLOWANCE: u64 = 64 * 1024;

/// The staging directory's name in `env`; the environment's own directory is its lock hash.
pub const STAGING: &str = ".staging";

/// The fetch's two hard counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most bytes of file content: `environmentRef.unpackedBytes`.
    pub unpacked_bytes: u64,
    /// The most entries, the parent directories the fetch makes included: `fetch_max_entries`.
    pub max_entries: u64,
}

/// Why a fetch ended without an environment; [`FetchError::exit_code`] is what the init container exits with.
#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    /// The stream's sha-256 is not `archiveSha256`: `EnvironmentMismatch`.
    #[error("the archive's sha-256 is {actual}, not {expected}")]
    Mismatch {
        /// `archiveSha256`.
        expected: String,
        /// What the stream hashed to.
        actual: String,
    },
    /// A count would be passed: `EnvironmentOverSize`.
    #[error("the environment passes its {0}")]
    OverSize(&'static str),
    /// An entry or an input the fetch refuses: `EnvironmentInvalid`.
    #[error("refused: {0}")]
    Invalid(String),
    /// Reading the stream or writing `env` failed: `EnvironmentFetchFailed`.
    #[error("the fetch failed: {0}")]
    Failed(#[from] io::Error),
}

impl FetchError {
    /// The init container's exit code ([`fetch_exit`]; `1` is read back as `EnvironmentFetchFailed`).
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Mismatch { .. } => fetch_exit::MISMATCH,
            Self::OverSize(_) => fetch_exit::OVER_SIZE,
            Self::Invalid(_) => fetch_exit::INVALID,
            Self::Failed(_) => 1,
        }
    }
}

fn invalid(what: impl Into<String>) -> FetchError {
    FetchError::Invalid(what.into())
}

/// Unpacks the zstd-compressed tar `archive` into `env_dir/<lock_hash>`, which it returns.
///
/// # Errors
/// [`FetchError`]; on every error the staging directory is gone and `env_dir/<lock_hash>` was not made.
pub fn unpack(
    archive: impl Read,
    env_dir: &Path,
    lock_hash: &str,
    archive_sha256: &str,
    limits: Limits,
) -> Result<PathBuf, FetchError> {
    for (name, value) in [("lock hash", lock_hash), ("archiveSha256", archive_sha256)] {
        if !is_sha256_hex(value) {
            return Err(invalid(format!(
                "the {name} is not 64 lowercase hex digits"
            )));
        }
    }
    let target = env_dir.join(lock_hash);
    match fs::symlink_metadata(&target) {
        Ok(m) if m.file_type().is_dir() => return Ok(target),
        Ok(_) => return Err(invalid("the environment's path is not a directory")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let staging = env_dir.join(STAGING);
    remove_staging(&staging)?;
    DirBuilder::new().mode(0o755).create(&staging)?;
    let outcome = unpack_into(archive, &staging, limits).and_then(|actual| {
        if actual == archive_sha256 {
            Ok(())
        } else {
            Err(FetchError::Mismatch {
                expected: archive_sha256.to_owned(),
                actual,
            })
        }
    });
    match outcome.and_then(|()| Ok(fs::rename(&staging, &target)?)) {
        Ok(()) => Ok(target),
        Err(e) => {
            // The first error is the one reported; a failed removal leaves `env`, which no container reads.
            let _ = remove_staging(&staging);
            Err(e)
        }
    }
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn remove_staging(staging: &Path) -> io::Result<()> {
    match fs::remove_dir_all(staging) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Hashes every byte read through it.
struct Hashing<R> {
    inner: R,
    hasher: Sha256,
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }
}

/// Reads from `inner` at most what is `left`, charging each read to it; a read wanted past it sets `spent` and
/// ends the stream, which the caller turns into [`FetchError::OverSize`].
struct Allowance<R> {
    inner: R,
    left: Rc<Cell<u64>>,
    spent: Rc<Cell<bool>>,
}

impl<R: Read> Read for Allowance<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.left.get();
        if buf.is_empty() {
            return Ok(0);
        }
        if left == 0 {
            self.spent.set(true);
            return Ok(0);
        }
        let max = usize::try_from(left).map_or(buf.len(), |l| l.min(buf.len()));
        let n = self.inner.read(&mut buf[..max])?;
        self.left.set(left - n as u64);
        Ok(n)
    }
}

/// Unpacks into `staging` and returns the stream's sha-256 (lowercase hex), read to its end.
fn unpack_into(archive: impl Read, staging: &Path, limits: Limits) -> Result<String, FetchError> {
    // What the decoder may take from the archive: a little over all the stream may decode to, so that blocks that
    // decode to nothing end too.
    let decoded = limits
        .unpacked_bytes
        .saturating_add(limits.max_entries.saturating_mul(HEADER_ALLOWANCE))
        .saturating_add(MAX_TAIL_BYTES);
    let raw_spent = Rc::new(Cell::new(false));
    let hashing = Hashing {
        inner: Allowance {
            inner: archive,
            left: Rc::new(Cell::new(
                decoded
                    .saturating_add(decoded / 8)
                    .saturating_add(MAX_TAIL_BYTES),
            )),
            spent: Rc::clone(&raw_spent),
        },
        hasher: Sha256::new(),
    };
    let decoder = StreamingDecoder::new_with_max_window_size(hashing, MAX_WINDOW_BYTES)
        .map_err(|e| invalid(format!("not a zstd stream the fetch takes: {e}")))?;
    let left = Rc::new(Cell::new(0));
    let spent = Rc::new(Cell::new(false));
    let mut tar = tar::Archive::new(Allowance {
        inner: decoder,
        left: Rc::clone(&left),
        spent: Rc::clone(&spent),
    });
    let mut counts = Counts {
        limits,
        bytes: 0,
        entries: 0,
        dirs: HashSet::new(),
    };
    let walked = walk(&mut tar, staging, &mut counts, &left);
    // An allowance ran out: whatever tar made of the cut stream (an error or an early end), it is over size.
    if raw_spent.get() {
        return Err(FetchError::OverSize("compressed bytes"));
    }
    if spent.get() {
        return Err(FetchError::OverSize("decompressed allowance"));
    }
    walked?;
    let mut decoder = tar.into_inner().inner;
    drain_tail(&mut decoder, "decompressed tail")?;
    let mut hashing = decoder.into_inner();
    drain_tail(&mut hashing, "tail after the zstd frame")?;
    if raw_spent.get() {
        return Err(FetchError::OverSize("compressed bytes"));
    }
    Ok(hashing
        .hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn walk<R: Read>(
    tar: &mut tar::Archive<R>,
    staging: &Path,
    counts: &mut Counts,
    left: &Cell<u64>,
) -> Result<(), FetchError> {
    let mut entries = tar.entries()?;
    loop {
        left.set(HEADER_ALLOWANCE);
        let Some(entry) = entries.next() else {
            return Ok(());
        };
        write_entry(&mut entry?, staging, counts, left)?;
    }
}

fn drain_tail(reader: &mut impl Read, what: &str) -> Result<(), FetchError> {
    let read = io::copy(&mut reader.take(MAX_TAIL_BYTES + 1), &mut io::sink())?;
    if read > MAX_TAIL_BYTES {
        return Err(invalid(format!("a {what} over {MAX_TAIL_BYTES} bytes")));
    }
    Ok(())
}

struct Counts {
    limits: Limits,
    bytes: u64,
    entries: u64,
    /// The directories that had an entry of their own (not only made as a parent).
    dirs: HashSet<PathBuf>,
}

impl Counts {
    fn entry(&mut self) -> Result<(), FetchError> {
        self.entries += 1;
        if self.entries > self.limits.max_entries {
            return Err(FetchError::OverSize("entry count (fetch_max_entries)"));
        }
        Ok(())
    }
}

/// An entry's path as plain names under the staging directory (`.` dropped); `..`, a root or a prefix is refused.
fn names(path: &Path) -> Result<Vec<&std::ffi::OsStr>, FetchError> {
    let mut out = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => out.push(name),
            Component::CurDir => {}
            Component::ParentDir => return Err(invalid(format!("`..` in {}", path.display()))),
            Component::RootDir | Component::Prefix(_) => {
                return Err(invalid(format!("an absolute path {}", path.display())));
            }
        }
    }
    Ok(out)
}

fn write_entry<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    staging: &Path,
    counts: &mut Counts,
    left: &Cell<u64>,
) -> Result<(), FetchError> {
    counts.entry()?;
    let kind = entry.header().entry_type();
    let path = entry.path()?.into_owned();
    let names = names(&path)?;
    let Some((last, parents)) = names.split_last() else {
        // `./`, the archive's own root: the staging directory itself.
        return if kind == EntryType::Directory {
            Ok(())
        } else {
            Err(invalid("an entry with no name that is not a directory"))
        };
    };
    let mut at = staging.to_path_buf();
    for name in parents {
        at.push(name);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => {
                return Err(invalid(format!(
                    "{} goes through a link or a file",
                    path.display()
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                counts.entry()?;
                DirBuilder::new().mode(0o755).create(&at)?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    at.push(last);
    let exists = fs::symlink_metadata(&at);
    match kind {
        EntryType::Directory => match exists {
            Ok(m) if m.file_type().is_dir() && counts.dirs.insert(at.clone()) => Ok(()),
            Ok(_) => Err(invalid(format!("{} is written twice", path.display()))),
            Err(_) => {
                DirBuilder::new().mode(0o755).create(&at)?;
                counts.dirs.insert(at);
                Ok(())
            }
        },
        _ if exists.is_ok() => Err(invalid(format!("{} is written twice", path.display()))),
        EntryType::Regular | EntryType::Continuous => {
            // `size()` is the PAX size when there is one, which is what tar reads.
            let size = entry.size();
            let total = counts.bytes.saturating_add(size);
            if total > counts.limits.unpacked_bytes {
                return Err(FetchError::OverSize("unpackedBytes"));
            }
            let executable = entry.header().mode()? & 0o111 != 0;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(if executable { 0o755 } else { 0o644 })
                .open(&at)?;
            left.set(size);
            let written = io::copy(&mut entry.take(size), &mut file)?;
            if written != size {
                return Err(invalid(format!("{} ends early", path.display())));
            }
            counts.bytes = total;
            Ok(())
        }
        EntryType::Symlink => {
            let target = entry
                .link_name()?
                .ok_or_else(|| invalid(format!("the link {} has no target", path.display())))?;
            check_link_target(&target, parents.len())
                .map_err(|why| invalid(format!("the link {}: {why}", path.display())))?;
            Ok(std::os::unix::fs::symlink(&target, &at)?)
        }
        other => Err(invalid(format!(
            "{} is a {other:?} entry (only files, directories and links)",
            path.display()
        ))),
    }
}

/// A link's target is relative, leading `..` then plain names, and climbs at most `depth` directories (the link's
/// own depth under the staging directory).
fn check_link_target(target: &Path, depth: usize) -> Result<(), &'static str> {
    let mut climbs = 0usize;
    let mut named = false;
    for component in target.components() {
        match component {
            Component::ParentDir if named => return Err("`..` after a name"),
            Component::ParentDir => climbs += 1,
            Component::Normal(_) => named = true,
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return Err("an absolute target"),
        }
    }
    if climbs > depth {
        return Err("the target leaves the environment");
    }
    if !named && climbs == 0 {
        return Err("an empty target");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        clippy::panic,
        reason = "tests: a failed setup step or an unexpected unpack ends the test with its message"
    )]

    use super::*;

    use ruzstd::encoding::{CompressionLevel, compress_to_vec};
    use tar::{Builder, Header};

    const LOCK: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const BIG: Limits = Limits {
        unpacked_bytes: 1 << 20,
        max_entries: 100,
    };

    enum E<'a> {
        File(&'a str, &'a [u8]),
        Dir(&'a str),
        Link(&'a str, &'a str),
        Hard(&'a str, &'a str),
        Fifo(&'a str),
        /// A header of any kind with its data written as it is.
        Raw(EntryType, &'a str, &'a [u8]),
    }

    /// A header whose name is written raw, so `..` and absolute names reach the archive.
    fn header(kind: EntryType, name: &str, size: u64) -> Header {
        let mut h = Header::new_gnu();
        h.set_entry_type(kind);
        h.set_size(size);
        h.set_mode(0o644);
        let raw = &mut h.as_old_mut().name;
        raw[..name.len()].copy_from_slice(name.as_bytes());
        h.set_cksum();
        h
    }

    fn link_header(kind: EntryType, name: &str, target: &str) -> Header {
        let mut h = header(kind, name, 0);
        let raw = &mut h.as_old_mut().linkname;
        raw[..target.len()].copy_from_slice(target.as_bytes());
        h.set_cksum();
        h
    }

    fn archive(entries: &[E<'_>]) -> Vec<u8> {
        let mut b = Builder::new(Vec::new());
        for e in entries {
            let (h, data): (Header, &[u8]) = match *e {
                E::File(n, d) => (header(EntryType::Regular, n, d.len() as u64), d),
                E::Dir(n) => (header(EntryType::Directory, n, 0), &[]),
                E::Link(n, t) => (link_header(EntryType::Symlink, n, t), &[]),
                E::Hard(n, t) => (link_header(EntryType::Link, n, t), &[]),
                E::Fifo(n) => (header(EntryType::Fifo, n, 0), &[]),
                E::Raw(k, n, d) => (header(k, n, d.len() as u64), d),
            };
            b.append(&h, data).expect("append");
        }
        compress_to_vec(&b.into_inner().expect("tar")[..], CompressionLevel::Fastest)
    }

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn run(bytes: &[u8], limits: Limits) -> (tempfile::TempDir, Result<PathBuf, FetchError>) {
        let env = tempfile::tempdir().expect("tempdir");
        let r = unpack(bytes, env.path(), LOCK, &sha(bytes), limits);
        (env, r)
    }

    fn refused(bytes: &[u8], limits: Limits) -> (tempfile::TempDir, FetchError) {
        match run(bytes, limits) {
            (env, Err(e)) => (env, e),
            (_, Ok(p)) => panic!("unpacked to {}", p.display()),
        }
    }

    /// Nothing is left in `env` after a refusal: no staging directory, no environment.
    fn assert_empty(env: &tempfile::TempDir) {
        let left: Vec<_> = fs::read_dir(env.path()).expect("read_dir").collect();
        assert!(left.is_empty(), "left in env: {left:?}");
    }

    #[test]
    fn a_matching_archive_is_renamed_into_place() {
        let bytes = archive(&[
            E::Dir("./"),
            E::File("bin/python", b"#!"),
            E::Dir("lib/"),
            E::File("lib/site/a.py", b"x = 1\n"),
            E::Link("bin/python3", "python"),
            E::Link("lib/site/up", "../../bin/python"),
        ]);
        let (env, r) = run(&bytes, BIG);
        let dir = r.expect("unpacked");
        assert_eq!(dir, env.path().join(LOCK));
        assert_eq!(
            fs::read(dir.join("lib/site/a.py")).expect("a.py"),
            b"x = 1\n"
        );
        assert_eq!(
            fs::read(dir.join("lib/site/up")).expect("through the link"),
            b"#!"
        );
        assert!(fs::symlink_metadata(env.path().join(STAGING)).is_err());
    }

    #[test]
    fn a_hash_mismatch_leaves_no_staging_directory() {
        let bytes = archive(&[E::File("a", b"1")]);
        let env = tempfile::tempdir().expect("tempdir");
        let other = sha(b"something else");
        let e = unpack(&bytes[..], env.path(), LOCK, &other, BIG).expect_err("mismatch");
        assert!(matches!(e, FetchError::Mismatch { .. }), "{e}");
        assert_eq!(e.exit_code(), fetch_exit::MISMATCH);
        assert_empty(&env);
    }

    #[test]
    fn content_past_unpacked_bytes_is_over_size_and_not_written() {
        let bytes = archive(&[E::File("a", &[1; 60]), E::File("b", &[2; 60])]);
        let limits = Limits {
            unpacked_bytes: 100,
            ..BIG
        };
        let (env, e) = refused(&bytes, limits);
        assert!(matches!(e, FetchError::OverSize("unpackedBytes")), "{e}");
        assert_eq!(e.exit_code(), fetch_exit::OVER_SIZE);
        assert_empty(&env);
        // Exactly the count is taken.
        let exact = Limits {
            unpacked_bytes: 120,
            ..BIG
        };
        assert!(run(&bytes, exact).1.is_ok());
    }

    #[test]
    fn entries_past_the_count_are_over_size_and_made_parents_count() {
        let bytes = archive(&[E::File("a", b""), E::File("b", b""), E::File("c", b"")]);
        let two = Limits {
            max_entries: 2,
            ..BIG
        };
        assert!(matches!(refused(&bytes, two).1, FetchError::OverSize(_)));
        // One entry, three made parents: four.
        let deep = archive(&[E::File("x/y/z/f", b"")]);
        let three = Limits {
            max_entries: 3,
            ..BIG
        };
        assert!(matches!(refused(&deep, three).1, FetchError::OverSize(_)));
        let four = Limits {
            max_entries: 4,
            ..BIG
        };
        assert!(run(&deep, four).1.is_ok());
    }

    #[test]
    fn entries_outside_the_directory_are_invalid() {
        for bad in [
            archive(&[E::File("../evil", b"x")]),
            archive(&[E::File("a/../../evil", b"x")]),
            archive(&[E::File("/etc/evil", b"x")]),
            archive(&[E::Link("l", "/etc")]),
            archive(&[E::Link("l", "..")]),
            archive(&[E::Link("d/l", "../../x")]),
            // `l/..` would follow another link: refused whatever `l` is.
            archive(&[E::Link("l", "."), E::Link("m", "l/../x")]),
        ] {
            let (env, e) = refused(&bad, BIG);
            assert!(matches!(e, FetchError::Invalid(_)), "{e}");
            assert_eq!(e.exit_code(), fetch_exit::INVALID);
            assert_empty(&env);
        }
    }

    #[test]
    fn a_path_through_an_earlier_link_is_invalid() {
        // The link's target is inside, but a later entry under it must still not be followed.
        let bytes = archive(&[E::Dir("d/"), E::Link("l", "d"), E::File("l/f", b"x")]);
        let (env, e) = refused(&bytes, BIG);
        assert!(
            matches!(e, FetchError::Invalid(ref w) if w.contains("through a link")),
            "{e}"
        );
        assert_empty(&env);
    }

    #[test]
    fn hard_links_fifos_and_duplicates_are_invalid() {
        for bad in [
            archive(&[E::File("a", b"x"), E::Hard("b", "a")]),
            archive(&[E::Fifo("p")]),
            archive(&[E::File("a", b"x"), E::File("a", b"y")]),
            archive(&[E::File("a", b"x"), E::Dir("a/")]),
        ] {
            let (env, e) = refused(&bad, BIG);
            assert!(matches!(e, FetchError::Invalid(_)), "{e}");
            assert_empty(&env);
        }
    }

    #[test]
    fn bad_inputs_are_refused_before_anything_is_written() {
        let env = tempfile::tempdir().expect("tempdir");
        let bytes = archive(&[E::File("a", b"x")]);
        let hash = sha(&bytes);
        for (lock, sum) in [("../x", hash.as_str()), (LOCK, "ABC")] {
            let e = unpack(&bytes[..], env.path(), lock, sum, BIG).expect_err("refused");
            assert!(matches!(e, FetchError::Invalid(_)), "{e}");
        }
        assert_empty(&env);
        let not_zstd = b"plain bytes, not a zstd frame";
        let e = unpack(&not_zstd[..], env.path(), LOCK, &sha(not_zstd), BIG).expect_err("no zstd");
        assert!(matches!(e, FetchError::Invalid(_)), "{e}");
        assert_empty(&env);
    }

    #[test]
    fn extension_headers_and_skipped_data_past_the_allowance_are_over_size() {
        let big = vec![b'a'; 1 << 20];
        let dir_data = vec![0u8; 10 << 20];
        for bad in [
            // A 1 MiB GNU long name, then the entry it names.
            archive(&[
                E::Raw(EntryType::GNULongName, "././@LongLink", &big),
                E::File("a", b"x"),
            ]),
            archive(&[
                E::Raw(EntryType::GNULongLink, "././@LongLink", &big),
                E::Link("l", "a"),
            ]),
            archive(&[E::Raw(EntryType::XHeader, "pax", &big), E::File("a", b"x")]),
            // A directory entry with 10 MiB of data, skipped on the way to the next entry.
            archive(&[
                E::Raw(EntryType::Directory, "d/", &dir_data),
                E::File("a", b"x"),
            ]),
        ] {
            let (env, e) = refused(&bad, BIG);
            assert!(
                matches!(e, FetchError::OverSize("decompressed allowance")),
                "{e}"
            );
            assert_eq!(e.exit_code(), fetch_exit::OVER_SIZE);
            assert_empty(&env);
        }
    }

    #[test]
    fn a_long_name_within_the_allowance_is_unpacked() {
        // Over tar's 100-byte name field, so it goes as a GNU long name; each part under NAME_MAX.
        let name = format!("{}/{}/f", "d".repeat(200), "e".repeat(200));
        let mut b = Builder::new(Vec::new());
        let mut h = Header::new_gnu();
        h.set_entry_type(EntryType::Regular);
        h.set_size(2);
        h.set_mode(0o644);
        b.append_data(&mut h, &name, &b"hi"[..]).expect("append");
        let bytes = compress_to_vec(&b.into_inner().expect("tar")[..], CompressionLevel::Fastest);
        let (_env, r) = run(&bytes, BIG);
        let dir = r.expect("unpacked");
        assert_eq!(fs::read(dir.join(&name)).expect("long name"), b"hi");
    }

    #[test]
    fn an_environment_in_place_is_used_and_a_file_there_is_invalid() {
        let bytes = archive(&[E::File("a", b"x")]);
        let env = tempfile::tempdir().expect("tempdir");
        fs::create_dir(env.path().join(LOCK)).expect("mkdir");
        // Not read at all: a stream that would mismatch still returns the existing directory.
        let other = sha(b"something else");
        let dir = unpack(&bytes[..], env.path(), LOCK, &other, BIG).expect("in place");
        assert_eq!(dir, env.path().join(LOCK));
        let env = tempfile::tempdir().expect("tempdir");
        fs::write(env.path().join(LOCK), b"").expect("file");
        let e = unpack(&bytes[..], env.path(), LOCK, &sha(&bytes), BIG).expect_err("a file");
        assert!(matches!(e, FetchError::Invalid(_)), "{e}");
    }

    #[test]
    fn link_targets() {
        assert_eq!(check_link_target(Path::new("a/b"), 0), Ok(()));
        assert_eq!(check_link_target(Path::new("../a"), 1), Ok(()));
        assert!(check_link_target(Path::new("../a"), 0).is_err());
        assert!(check_link_target(Path::new("a/../b"), 3).is_err());
        assert!(check_link_target(Path::new("/a"), 3).is_err());
        assert!(check_link_target(Path::new(""), 3).is_err());
    }
}
