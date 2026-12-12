// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The snapshot file (router.md section 4.3): the last complete table, so that a router copy that restarts
//! while `platformd` is down serves running computes from it (RT11).
//!
//! The file is JSON, `{"format":1,"written_at_ms":<unix ms>,"snapshot":{"version":N,"rows":[...]}}`. It is
//! written to `<path>.tmp`, synced, then renamed over `<path>` and the directory synced, so a reader sees the
//! old file or the new one, never half of one. `format` is the on-disk version: this build reads format 1, the
//! only one so far; a later build reads N and N-1. `written_at_ms` gives the age at start, which counts as
//! time already stale ([`crate::follow::Follower::start`]). It means "last known fresh": the stream writes the
//! file only while it is live, after each change and at least once a minute on heartbeats
//! ([`crate::stream::StreamConfig::stamp_every`]), so a quiet table's file is never hours old.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::table::{Snapshot, Table, TableError};

/// The format this build writes.
pub const FORMAT: u32 = 1;

/// Why the file is not used. The router then starts with no table and waits for the stream.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    /// Reading or writing failed.
    #[error("router snapshot file: {0}")]
    Io(#[from] io::Error),
    /// The file is not the JSON of a snapshot.
    #[error("router snapshot file is not valid: {0}")]
    Parse(#[from] serde_json::Error),
    /// A format this build does not read.
    #[error("router snapshot file format {0} is not read by this build (it reads {FORMAT})")]
    Format(u32),
    /// The table refuses the snapshot.
    #[error(transparent)]
    Table(#[from] TableError),
}

#[derive(Serialize, Deserialize)]
struct OnDisk {
    format: u32,
    written_at_ms: u64,
    snapshot: Snapshot,
}

fn unix_ms(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".tmp");
    PathBuf::from(name)
}

/// Writes `snapshot` to `path` atomically, stamped `now`: the file is synced, renamed over `path`, then the
/// directory holding it is synced (the current directory for a bare file name), so the rename survives a crash.
///
/// # Errors
/// Any I/O error. One before the rename leaves the previous file (or none) at `path`. One from the directory
/// sync comes after the rename: `path` already holds the new file, but whether it survives a crash is not
/// known, so the caller tries the write again as for any other error.
pub fn write(path: &Path, snapshot: &Snapshot, now: SystemTime) -> Result<(), FileError> {
    let on_disk = OnDisk {
        format: FORMAT,
        written_at_ms: unix_ms(now),
        snapshot: snapshot.clone(),
    };
    let bytes = serde_json::to_vec(&on_disk)?;
    let tmp = tmp_path(path);
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    File::open(containing_dir(path))?.sync_all()?;
    Ok(())
}

/// The directory whose entry names `path`: its parent, or the current directory for a bare file name.
fn containing_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// Reads the file at `path`: the table and its age at `now`. `Ok(None)` when there is no file.
///
/// # Errors
/// A file that cannot be read, parsed, is of another format, or whose table is refused.
pub fn read(path: &Path, now: SystemTime) -> Result<Option<(Table, Duration)>, FileError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let on_disk: OnDisk = serde_json::from_slice(&bytes)?;
    if on_disk.format != FORMAT {
        return Err(FileError::Format(on_disk.format));
    }
    let table = Table::from_snapshot(on_disk.snapshot)?;
    // A clock that went back gives age zero; a file from the future is as young as can be.
    let age = Duration::from_millis(unix_ms(now).saturating_sub(on_disk.written_at_ms));
    Ok(Some((table, age)))
}

#[cfg(test)]
mod tests {
    //! Tests of the snapshot file: round trip and age, no file, other formats, broken files, refused tables.

    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]
    use super::*;
    use crate::table::{Row, State, Wake};

    /// A fresh directory under the system's temporary one, removed when dropped.
    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            Self(crate::tests::test_dir("snapfile"))
        }

        fn file(&self) -> PathBuf {
            self.0.join("router-table.json")
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn row(name: &str) -> Row {
        Row {
            name: name.into(),
            org_id: "o".into(),
            workspace_id: "w".into(),
            compute_id: "c".into(),
            state: State::Running,
            start_refusal: None,
            wake: Wake::OnConnect,
            targets: vec![],
            allowlist_ref: None,
            version: 1,
        }
    }

    fn snap() -> Snapshot {
        Snapshot {
            version: 7,
            rows: vec![row("a.k"), row("b.k")],
        }
    }

    #[test]
    fn round_trip_with_age() {
        let dir = Dir::new();
        let t0 = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        write(&dir.file(), &snap(), t0).unwrap();
        assert!(!tmp_path(&dir.file()).exists());
        let (table, age) = read(&dir.file(), t0 + Duration::from_secs(90))
            .unwrap()
            .unwrap();
        assert_eq!(table.snapshot(), snap());
        assert_eq!(age, Duration::from_secs(90));
        // A clock that went back gives age zero.
        let (_, age) = read(&dir.file(), t0 - Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(age, Duration::ZERO);
    }

    #[test]
    fn a_bare_file_name_syncs_the_current_directory() {
        assert_eq!(containing_dir(Path::new("table.json")), Path::new("."));
        assert_eq!(containing_dir(Path::new("d/table.json")), Path::new("d"));
        assert_eq!(containing_dir(Path::new("/table.json")), Path::new("/"));
    }

    #[test]
    fn a_second_write_replaces_the_first() {
        let dir = Dir::new();
        let now = SystemTime::now();
        write(&dir.file(), &snap(), now).unwrap();
        let next = Snapshot {
            version: 8,
            rows: vec![row("c.k")],
        };
        write(&dir.file(), &next, now).unwrap();
        let (table, _) = read(&dir.file(), now).unwrap().unwrap();
        assert_eq!(table.snapshot(), next);
    }

    #[test]
    fn no_file_is_none() {
        let dir = Dir::new();
        assert!(read(&dir.file(), SystemTime::now()).unwrap().is_none());
    }

    #[test]
    fn another_format_is_refused() {
        let dir = Dir::new();
        fs::write(
            dir.file(),
            br#"{"format":2,"written_at_ms":0,"snapshot":{"version":1,"rows":[]}}"#,
        )
        .unwrap();
        let err = read(&dir.file(), SystemTime::now()).unwrap_err();
        assert!(matches!(err, FileError::Format(2)), "{err}");
    }

    #[test]
    fn a_broken_file_is_refused() {
        let dir = Dir::new();
        fs::write(dir.file(), b"\x7b\"format\":1,\"writ").unwrap();
        let err = read(&dir.file(), SystemTime::now()).unwrap_err();
        assert!(matches!(err, FileError::Parse(_)), "{err}");
    }

    #[test]
    fn a_refused_table_is_refused() {
        let dir = Dir::new();
        let bad = Snapshot {
            version: 1,
            rows: vec![row("a.k"), row("a.k")],
        };
        write(&dir.file(), &bad, SystemTime::now()).unwrap();
        let err = read(&dir.file(), SystemTime::now()).unwrap_err();
        assert!(matches!(err, FileError::Table(_)), "{err}");
    }

    #[test]
    fn a_directory_is_an_io_error() {
        let dir = Dir::new();
        let err = read(&dir.0, SystemTime::now()).unwrap_err();
        assert!(matches!(err, FileError::Io(_)), "{err}");
        let err = write(
            &dir.0.join("missing").join("f.json"),
            &snap(),
            SystemTime::now(),
        )
        .unwrap_err();
        assert!(matches!(err, FileError::Io(_)), "{err}");
    }
}
