// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The small file steps of a backend that keeps its records on disk: a whole-file replace by `rename`, the private directory, and the
//! fields of its JSON records.

use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use jiff::Timestamp;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::{Error, foreign, unavailable};

/// Writes `bytes` to `path` by a temporary file and `rename`, so a reader sees the old or the new file whole.
/// The temporary name is unique per write (process and counter), so two writers never share one.
///
/// # Errors
/// The file system's; the old file is then untouched.
pub fn write_replace(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let tmp = path.with_file_name(format!(".{name}.{}.{n}.tmp", std::process::id()));
    let written = write_tmp(&tmp, bytes, mode).and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        // A failed write (`ENOSPC`) leaves no temporary file behind.
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Writes `bytes` to `tmp` with `mode`, whatever the umask, and syncs it.
///
/// # Errors
/// The file system's.
pub fn write_tmp(tmp: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(tmp)?;
    f.set_permissions(fs::Permissions::from_mode(mode))?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// Makes the directory `path` and its parents, mode 0700; one that is there is kept.
///
/// # Errors
/// The file system's.
pub fn make_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

/// The time in the field `key`; `None` when it is absent or null.
///
/// # Errors
/// The field holds something else.
pub fn ts_field(v: &Map<String, Value>, key: &str) -> Result<Option<Timestamp>, String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => s.parse().map(Some).map_err(|e| format!("{key}: {e}")),
        Some(other) => Err(format!("{key}: not a time: {other}")),
    }
}

/// The port in the field `key`.
///
/// # Errors
/// The field is absent or holds something else.
pub fn u16_field(v: &Map<String, Value>, key: &str) -> Result<u16, String> {
    v.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u16::try_from(n).ok())
        .ok_or_else(|| format!("{key}: not a port"))
}

/// The uuid in the field `key`.
///
/// # Errors
/// The field is absent or holds something else.
pub fn uuid_field(v: &Map<String, Value>, key: &str) -> Result<Uuid, String> {
    v.get(key)
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(|| format!("{key}: not a uuid"))
}

/// The JSON object in the file `path`; `None` when there is no such file.
///
/// # Errors
/// [`Error::Foreign`] when the file holds something else, [`Error::Unavailable`] when it does not read.
pub fn read_object(path: &Path) -> Result<Option<Map<String, Value>>, Error> {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(Value::Object(m)) => Ok(Some(m)),
            Ok(_) => Err(foreign(format!("{}: not an object", path.display()))),
            Err(e) => Err(foreign(format!("{}: {e}", path.display()))),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(unavailable("read", &e)),
    }
}
