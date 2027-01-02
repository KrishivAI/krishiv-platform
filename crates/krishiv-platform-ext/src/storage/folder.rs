// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Key mode `none` on a `file://` root: computes see the root, so a key request gives no key. Listing, delete
//! and copy work on the folder.
//!
//! Keys compare byte for byte, as on S3. On a file system that folds case (macOS's default, ext4 with
//! `casefold`) `…/<vol>/.Staging/x` names the file of `…/<vol>/.staging/x`, while
//! [`Prefix::place`](super::Prefix::place) reads it as [`Place::Other`](super::Place::Other). That opens
//! nothing here (mode `none` hands no key, and a compute sees the whole root anyway), but two keys of one
//! folded name are one file: run the folder store on a case-sensitive file system (nit).
//!
//! **Symbolic links are never followed.** A compute has the root mounted read-write, so it can put a link
//! anywhere under it. Every path below the root is resolved one component at a time from a descriptor of the
//! folder above, each opened with `O_NOFOLLOW`: a link in the middle of a prefix or as its last component
//! fails the call with [`StorageError::Io`] (`ELOOP` or `ENOTDIR`), and a link met while listing is not an
//! object. The root itself is the admin's configuration and is opened as given.
//!
//! A copy writes a temporary file in the target's folder (named [`TEMP_PREFIX`]`...`, which `list` never
//! returns), syncs it, and links it to the target name, which fails when the target exists (the create-only
//! rule); the temporary name is removed on every path, so a failed copy leaves no short object (finding 10).
//! A copy over an existing key ([`TargetCondition::Etag`]) holds the folder (see `folder/lock.rs`, with what
//! holds on a network folder) and hashes the target first: any other object than the named one is left where
//! it is. It then gives the temporary file a [`KEPT_PREFIX`] name, exchanges it with the target
//! (`renameat2(RENAME_EXCHANGE)`) and hashes what came out: the named object is unlinked; any other landed in
//! between and is exchanged back (a reader may see the copy's bytes for that moment). **Nothing that took part
//! in an exchange has a name the sweep removes**: it is unlinked only when it is known to be the named object or
//! this copy's own untouched file, and else stays under its kept name, which `list` shows (once it is
//! [`KEPT_HIDDEN_FOR`] old) and `read` reads. So a wrong guess leaves a file behind and loses nothing. Still
//! open: a write through a descriptor opened before an exchange or a removal, made after the last look at the file;
//! and through a shared writable memory map any such write from the exchange or the removal on, because it may
//! change neither mtime nor ctime, so no look can see it.
//! A crash between the create and the unlink of a temporary file still leaves one, which `list` hides from orphan
//! removal, so housekeeping calls [`FolderBackend::sweep_temp`] to remove those older than [`TEMP_MAX_AGE`]
//! (ST-T4 part 1).

use std::ffi::OsStr;
use std::fs::File;
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rustix::fs::{AtFlags, FileType, Mode, OFlags, RenameFlags};
use rustix::io::Errno;
use sha2::{Digest as _, Sha256};

use super::CopyDeadline;
use super::{
    Copied, CopyRequest, KeyGrant, KeyMode, KeyRequest, ObjectEntry, ObjectStat, PartSpec, PartUrl,
    Prefix, StorageBackend, StorageError, StoredPart, TargetCondition, UploadedPart, check_caller,
    check_put_new, check_put_new_data, check_staged_events, check_upload, within_write_timeout,
};

mod lock;
mod remove;
pub mod scratch;
mod upload;

pub use remove::Removed;

/// The start of a copy's temporary name in the target's folder; `list` skips such names.
pub const TEMP_PREFIX: &str = ".krishiv-copy-";

/// The names of files that took part in an exchange or a removal and were not removed: the sweep leaves them.
/// The dot keeps engines that read a folder from taking their rows.
pub const KEPT_PREFIX: &str = ".krishiv-conflict-";

/// How long `list` hides a [`KEPT_PREFIX`] name, from the time in the name: the copy that made it may still run.
pub const KEPT_HIDDEN_FOR: Duration = Duration::from_secs(10 * 60);

/// How old a copy's temporary file is before [`FolderBackend::sweep_temp`] removes it. A copy in progress
/// writes its file, so the file's modification time stays fresh while bytes move; a day is far past the longest
/// copy. A copy stalled on its source for longer is swept and then fails cleanly at its link (`Io`, no object).
pub const TEMP_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// What one [`FolderBackend::sweep_temp`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sweep {
    /// Temporary files removed (older than [`TEMP_MAX_AGE`]).
    pub removed: u64,
    /// Temporary files kept because they are younger (a copy may still be writing them).
    pub kept: u64,
    /// Folders and names the sweep could not handle and went past (a folder it cannot open or read, a key past
    /// [`MAX_KEY_BYTES`], a name it cannot remove): the rest of the tree is still swept. A name its copy
    /// removed first is counted nowhere.
    pub skipped: u64,
}

/// A folder store.
#[derive(Debug, Clone)]
pub struct FolderBackend {
    root: PathBuf,
}

impl FolderBackend {
    /// A store rooted at `root` (the folder of `krishiv.platform.storage.root`).
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

fn io(key: &str) -> impl FnOnce(std::io::Error) -> StorageError + '_ {
    move |source| StorageError::Io {
        key: key.to_owned(),
        source,
    }
}

fn errno(key: &str) -> impl FnOnce(Errno) -> StorageError + '_ {
    move |e| StorageError::Io {
        key: key.to_owned(),
        source: e.into(),
    }
}

fn exact(prefix: &Prefix) -> Result<(), StorageError> {
    if prefix.is_folder() {
        Err(StorageError::WrongShape {
            prefix: prefix.to_string(),
            expected: "one exact key",
        })
    } else {
        Ok(())
    }
}

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

fn open_root(root: &PathBuf) -> Result<OwnedFd, Errno> {
    rustix::fs::open(
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

/// Makes `root` and its missing parents, each synced in the folder above it.
fn make_root(root: &std::path::Path) -> std::io::Result<()> {
    let missing: Vec<_> = root
        .ancestors()
        .take_while(|p| !p.as_os_str().is_empty() && !p.exists())
        .collect();
    std::fs::create_dir_all(root)?;
    for made in missing {
        File::open(folder_above(made))?.sync_all()?;
    }
    Ok(())
}

/// The folder that holds `path`'s entry: its parent, or `.` for a bare name.
fn folder_above(path: &std::path::Path) -> &std::path::Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => std::path::Path::new("."),
    }
}

/// Syncs the folder that holds `path`'s entry.
fn sync_above(path: &std::path::Path) -> Result<(), Errno> {
    let above = rustix::fs::open(
        folder_above(path),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    rustix::fs::fsync(&above)
}

/// The folder at `parts` under `root`, each component opened without following a link; `create` makes the
/// missing ones. `Ok(None)` when one is missing or is a file, and `create` is false.
fn open_folder(root: &PathBuf, parts: &[&str], create: bool) -> Result<Option<OwnedFd>, Errno> {
    let mut dir = match open_root(root) {
        // A write syncs the root's own entry as it does every folder's below: another process may have just
        // made the root and not synced it yet (`make_root` syncs only for the process that made it).
        Ok(fd) if create => {
            sync_above(root)?;
            fd
        }
        Ok(fd) => fd,
        Err(Errno::NOENT) if !create => return Ok(None),
        Err(Errno::NOENT) => {
            make_root(root).map_err(|e| Errno::from_io_error(&e).unwrap_or(Errno::IO))?;
            open_root(root)?
        }
        Err(e) => return Err(e),
    };
    for part in parts {
        let next = match rustix::fs::openat(&dir, *part, DIR_FLAGS, Mode::empty()) {
            // A write syncs the entry it goes through too: another writer may have made the folder and not
            // synced it yet, and the write must not answer before the folder outlives a power loss.
            Ok(fd) if create => {
                rustix::fs::fsync(&dir)?;
                fd
            }
            Ok(fd) => fd,
            // A name longer than any file's is not there either.
            Err(Errno::NOENT | Errno::NAMETOOLONG) if !create => return Ok(None),
            Err(e @ (Errno::NOTDIR | Errno::LOOP)) if !create => {
                // Under a file there is nothing, as on S3; a link (Linux answers ENOTDIR for it too) stays an
                // error.
                return match file_type(&dir, OsStr::new(part))? {
                    Some((FileType::Symlink, _)) => Err(e),
                    _ => Ok(None),
                };
            }
            Err(Errno::NOENT) => {
                match rustix::fs::mkdirat(&dir, *part, Mode::from_raw_mode(0o755)) {
                    // Synced, so a new folder outlives a power loss with the object in it; also when another
                    // writer just made it, whose own sync may be still to come.
                    Ok(()) | Err(Errno::EXIST) => rustix::fs::fsync(&dir)?,
                    Err(e) => return Err(e),
                }
                rustix::fs::openat(&dir, *part, DIR_FLAGS, Mode::empty())?
            }
            Err(e) => return Err(e),
        };
        dir = next;
    }
    Ok(Some(dir))
}

/// A key's folder components and its last name.
fn split(key: &Prefix) -> (Vec<&str>, &str) {
    let mut parts: Vec<&str> = key.as_str().split('/').collect();
    let name = parts.pop().unwrap_or_default();
    (parts, name)
}

fn file_type(dir: impl AsFd, name: &OsStr) -> Result<Option<(FileType, u64)>, Errno> {
    match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => Ok(Some((
            FileType::from_raw_mode(st.st_mode),
            u64::try_from(st.st_size).unwrap_or(0),
        ))),
        Err(Errno::NOENT) => Ok(None),
        Err(e) => Err(e),
    }
}

/// S3's longest object key, in bytes: no object is deeper, so the walk refuses to go below it (finding 1: a
/// compute with the root mounted controls the depth).
pub const MAX_KEY_BYTES: usize = 1_024;

/// The names in the folder `dir`, read whole so the listing's own descriptor is closed before any sub-folder is
/// opened.
fn names(dir: &OwnedFd) -> Result<Vec<Vec<u8>>, Errno> {
    let mut out = Vec::new();
    for entry in rustix::fs::Dir::read_from(dir)? {
        let name = entry?.file_name().to_bytes().to_vec();
        if name != b"." && name != b".." {
            out.push(name);
        }
    }
    Ok(out)
}

/// Walks the folder `start` (key `at`, empty or ending in `/`) with an explicit stack of folder keys, calling
/// `file(folder, key of the folder, name, status)` for every regular file. Each pending folder is reopened from
/// the root, component by component without following a link, so the walk holds a bounded number of
/// descriptors and no recursion whatever the depth; a folder or file key past [`MAX_KEY_BYTES`] is refused
/// (`ENAMETOOLONG`).
///
/// With `skipped` `None` the first folder error ends the walk (a listing is whole or it fails); with
/// `Some(count)` a folder that cannot be opened or read, a name whose status cannot be read and a key past the
/// bound are counted there and the walk goes on (the sweep).
fn walk(
    root: &PathBuf,
    start: OwnedFd,
    at: &str,
    mut skipped: Option<&mut u64>,
    mut file: impl FnMut(&OwnedFd, &str, &str, &rustix::fs::Stat) -> Result<(), Errno>,
) -> Result<(), Errno> {
    let mut fail = |e: Errno| match skipped.as_deref_mut() {
        Some(count) => {
            *count += 1;
            Ok(())
        }
        None => Err(e),
    };
    let mut pending: Vec<(Option<OwnedFd>, String)> = vec![(Some(start), at.to_owned())];
    while let Some((dir, at)) = pending.pop() {
        let dir = match dir {
            Some(dir) => dir,
            None => {
                let parts: Vec<&str> = at.split('/').filter(|p| !p.is_empty()).collect();
                match open_folder(root, &parts, false) {
                    Ok(Some(dir)) => dir,
                    // Removed, or a component replaced by a link, since it was seen: no objects there.
                    Ok(None) | Err(Errno::LOOP | Errno::NOTDIR | Errno::NOENT) => continue,
                    Err(e) => {
                        fail(e)?;
                        continue;
                    }
                }
            }
        };
        let found = match names(&dir) {
            Ok(found) => found,
            Err(e) => {
                fail(e)?;
                continue;
            }
        };
        for name in found {
            let name = OsStr::from_bytes(&name);
            let Some(text) = name.to_str() else { continue };
            let st = match rustix::fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(st) => st,
                Err(Errno::NOENT) => continue,
                Err(e) => {
                    fail(e)?;
                    continue;
                }
            };
            let kind = FileType::from_raw_mode(st.st_mode);
            if kind == FileType::Directory {
                let sub = format!("{at}{text}/");
                if sub.len() > MAX_KEY_BYTES {
                    fail(Errno::NAMETOOLONG)?;
                    continue;
                }
                pending.push((None, sub));
            } else if kind == FileType::RegularFile {
                // The bound is the whole key's, a file's included (nit).
                if at.len() + text.len() > MAX_KEY_BYTES {
                    fail(Errno::NAMETOOLONG)?;
                    continue;
                }
                file(&dir, &at, text, &st)?;
            }
        }
    }
    Ok(())
}

/// Removes the folder `at` (a key ending in `/`) and all that is in it. As in [`walk`], every folder is opened from
/// the root without following a link, with an explicit stack, and one past [`MAX_KEY_BYTES`] is refused.
fn remove_tree(root: &PathBuf, at: &str) -> Result<(), Errno> {
    // A folder comes twice: first to empty it, then, below its sub-folders on the stack, to remove it.
    let mut pending = vec![(at.to_owned(), false)];
    while let Some((at, emptied)) = pending.pop() {
        let mut parts: Vec<&str> = at.split('/').filter(|p| !p.is_empty()).collect();
        if emptied {
            let name = parts.pop().unwrap_or_default();
            if let Some(above) = open_folder(root, &parts, false)? {
                unlink(&above, OsStr::new(name), AtFlags::REMOVEDIR)?;
            }
            continue;
        }
        let Some(dir) = open_folder(root, &parts, false)? else {
            continue;
        };
        pending.push((at.clone(), true));
        for name in names(&dir)? {
            let name = OsStr::from_bytes(&name);
            match file_type(&dir, name)? {
                Some((FileType::Directory, _)) => {
                    let sub = format!("{at}{}/", name.to_str().ok_or(Errno::ILSEQ)?);
                    if sub.len() > MAX_KEY_BYTES {
                        return Err(Errno::NAMETOOLONG);
                    }
                    pending.push((sub, false));
                }
                Some(_) => unlink(&dir, name, AtFlags::empty())?,
                None => {}
            }
        }
    }
    Ok(())
}

/// Removes the entry `name` of `dir`; one that is not there is no error.
fn unlink(dir: &OwnedFd, name: &OsStr, flags: AtFlags) -> Result<(), Errno> {
    match rustix::fs::unlinkat(dir, name, flags) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(e),
    }
}

fn list_blocking(root: &PathBuf, prefix: &Prefix) -> Result<Vec<ObjectEntry>, StorageError> {
    let mut out = Vec::new();
    let err = errno(prefix.as_str());
    if prefix.is_folder() {
        let parts: Vec<&str> = prefix
            .as_str()
            .split('/')
            .filter(|p| !p.is_empty())
            .collect();
        if let Some(dir) = open_folder(root, &parts, false).map_err(err)? {
            walk(root, dir, prefix.as_str(), None, |_, at, name, st| {
                if !hidden(name) {
                    out.push(ObjectEntry {
                        key: format!("{at}{name}"),
                        size: u64::try_from(st.st_size).unwrap_or(0),
                    });
                }
                Ok(())
            })
            .map_err(errno(prefix.as_str()))?;
        }
    } else {
        let (parts, name) = split(prefix);
        // A temporary name is not an object, asked for by its exact key too (nit).
        if !hidden(name)
            && let Some(dir) = open_folder(root, &parts, false).map_err(err)?
            && let Some((FileType::RegularFile, size)) =
                file_type(&dir, OsStr::new(name)).map_err(errno(prefix.as_str()))?
        {
            out.push(ObjectEntry {
                key: prefix.to_string(),
                size,
            });
        }
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(out)
}

/// Whether `list` leaves `name` out: a temporary file, or a kept name young enough that its copy may still run.
fn hidden(name: &str) -> bool {
    if name.starts_with(TEMP_PREFIX) {
        return true;
    }
    let Some(made) = name.strip_prefix(KEPT_PREFIX).and_then(made_at) else {
        return false;
    };
    let age = jiff::Timestamp::now().as_nanosecond().saturating_sub(made);
    let limit = i128::try_from(KEPT_HIDDEN_FOR.as_nanos()).unwrap_or(i128::MAX);
    // A time further ahead than that is not one this store's clock gave.
    age < limit && age > -limit
}

/// The time in the rest of a name as [`unique`] writes it, `<pid>-<nanoseconds>-<count>`, all digits.
fn made_at(rest: &str) -> Option<i128> {
    let parts: Vec<&str> = rest.split('-').collect();
    let digits = |p: &&str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    match parts.as_slice() {
        [_, nanos, _] if parts.iter().all(digits) => nanos.parse().ok(),
        _ => None,
    }
}

/// Says where an object that was not removed is now.
fn warn_kept(key: &str, kept: &str) {
    tracing::warn!(
        key,
        kept,
        "a file that could not be removed or put back safely is kept beside its key"
    );
}

fn delete_blocking(root: &PathBuf, key: &Prefix) -> Result<(), StorageError> {
    let (parts, name) = split(key);
    let Some(dir) = open_folder(root, &parts, false).map_err(errno(key.as_str()))? else {
        return Ok(());
    };
    // `unlinkat` removes a link itself, never what it points at.
    match rustix::fs::unlinkat(&dir, name, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(errno(key.as_str())(e)),
    }
}

/// The `ETag` of the regular file `name` in `dir`; `None` when it is absent or not a regular file (a link is never
/// followed).
fn etag_of(dir: &impl std::os::fd::AsFd, name: &str) -> std::io::Result<Option<String>> {
    match rustix::fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => {
            let mut f = File::from(fd);
            if f.metadata()?.is_file() {
                hash_into(&mut f, std::io::sink()).map(|h| Some(h.etag()))
            } else {
                Ok(None)
            }
        }
        Err(Errno::NOENT | Errno::LOOP) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Removes `key` only while it is the object whose `ETag` is `etag`: the name is renamed to a [`KEPT_PREFIX`] one
/// (one step, so no write lands between the check and the removal), the object there is hashed, and it is unlinked
/// when it is the named one, else renamed back without replacing anything. When a newer object took the name in
/// between, the other one stays under the kept name.
fn delete_match_blocking(
    root: &PathBuf,
    key: &Prefix,
    etag: &str,
    deadline: Option<&CopyDeadline>,
) -> Result<bool, StorageError> {
    let (parts, name) = split(key);
    if name.starts_with(TEMP_PREFIX) {
        return Ok(false);
    }
    let Some(dir) = open_folder(root, &parts, false).map_err(errno(key.as_str()))? else {
        return Ok(false);
    };
    // Held while the name is away, so a copy over it does not find it missing.
    let _held = lock::FolderLock::acquire(&dir, lock::WAIT).map_err(io(key.as_str()))?;
    // A name that holds another object is left untouched: the key never leaves its place (a create-only write
    // cannot take it) and no old-mtime temporary file exists for the sweep. Only a name that matches is moved
    // aside, which closes the window between this check and the removal.
    match etag_of(&dir, name) {
        Ok(Some(found)) if found == etag => {}
        Ok(_) => return Ok(false),
        Err(e) => return Err(io(key.as_str())(e)),
    }
    if let Some(deadline) = deadline {
        deadline.check(key.as_str())?;
    }
    let tomb = kept_name();
    match rustix::fs::renameat_with(&dir, name, &dir, tomb.as_str(), RenameFlags::NOREPLACE) {
        Ok(()) => {}
        Err(Errno::NOENT) => return Ok(false),
        Err(e) => return Err(errno(key.as_str())(e)),
    }
    stop::at(stop::Point::Aside);
    let matches = match steady_digest(&dir, &tomb) {
        Ok(found) => Ok(found.is_some_and(|digest| etag_of_digest(&digest) == etag)),
        // A link is not the named object.
        Err(e) if e.raw_os_error() == Some(Errno::LOOP.raw_os_error()) => Ok(false),
        Err(e) => Err(e),
    };
    if matches!(matches, Ok(true)) {
        match rustix::fs::unlinkat(&dir, tomb.as_str(), AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(e) => return Err(errno(key.as_str())(e)),
        }
        rustix::fs::fsync(&dir).map_err(errno(key.as_str()))?;
    } else {
        // Back under its own name unless another object took it: then it stays under the kept one.
        match rustix::fs::renameat_with(&dir, tomb.as_str(), &dir, name, RenameFlags::NOREPLACE) {
            Ok(()) => {}
            Err(Errno::EXIST) => warn_kept(key.as_str(), &tomb),
            Err(e) => {
                warn_kept(key.as_str(), &tomb);
                return Err(errno(key.as_str())(e));
            }
        }
    }
    matches.map_err(io(key.as_str()))
}

/// Removes the copies' temporary files under `under` (the whole root when `None`) last modified before
/// `cutoff` (seconds since the epoch). A link with a temporary name is not a file and is left alone.
fn sweep_blocking(
    root: &PathBuf,
    under: Option<&Prefix>,
    cutoff: i64,
) -> Result<Sweep, StorageError> {
    let at = under.map_or("", Prefix::as_str);
    let parts: Vec<&str> = at.split('/').filter(|p| !p.is_empty()).collect();
    let Some(dir) = open_folder(root, &parts, false).map_err(errno(at))? else {
        return Ok(Sweep::default());
    };
    let (mut removed, mut kept, mut not_removed, mut walk_skipped) = (0, 0, 0, 0);
    walk(
        root,
        dir,
        at,
        Some(&mut walk_skipped),
        |dir, _, name, st| {
            if !name.starts_with(TEMP_PREFIX) {
                return Ok(());
            }
            if st.st_mtime >= cutoff {
                kept += 1;
                return Ok(());
            }
            match rustix::fs::unlinkat(dir, name, AtFlags::empty()) {
                Ok(()) => removed += 1,
                // Gone since it was seen: its copy finished and removed it (finding 2: not ours to count).
                Err(Errno::NOENT) => {}
                // Swapped for a folder since its status was read (`EISDIR`), or a folder that is not writable:
                // counted, and the sweep goes on (finding 1).
                Err(_) => not_removed += 1,
            }
            Ok(())
        },
    )
    .map_err(errno(at))?;
    Ok(Sweep {
        removed,
        kept,
        skipped: walk_skipped + not_removed,
    })
}

fn temp_name() -> String {
    unique(TEMP_PREFIX)
}

fn kept_name() -> String {
    unique(KEPT_PREFIX)
}

/// `<prefix><pid>-<nanoseconds since the epoch>-<count>`.
fn unique(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = jiff::Timestamp::now().as_nanosecond();
    format!("{prefix}{}-{nanos}-{n}", std::process::id())
}

/// The file at `key`, opened without following a link; `None` when it is not there. The caller checks that it
/// is a regular file.
fn open_file(root: &PathBuf, key: &Prefix) -> Result<Option<File>, StorageError> {
    let (parts, name) = split(key);
    let Some(dir) = open_folder(root, &parts, false).map_err(errno(key.as_str()))? else {
        return Ok(None);
    };
    let file = match rustix::fs::openat(
        &dir,
        name,
        // NONBLOCK: a FIFO put at the source name opens at once (and is refused below) instead of holding a
        // blocking thread until a writer comes; a regular file ignores it.
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT | Errno::NAMETOOLONG) => return Ok(None),
        Err(e) => return Err(errno(key.as_str())(e)),
    };
    Ok(Some(file))
}

fn not_regular(key: &Prefix) -> StorageError {
    io(key.as_str())(std::io::Error::new(
        ErrorKind::InvalidInput,
        "not a regular file",
    ))
}

/// The answer of a write whose name is already made, when what comes after it (`after`) failed.
fn settled(key: &str, after: Result<(), Errno>) -> Result<(), StorageError> {
    after.map_err(|e| StorageError::WriteUnknown {
        key: key.to_owned(),
        source: Box::new(errno(key)(e)),
    })
}

/// Writes a new object at `target`: a temporary file in its folder filled by `fill`, synced, placed at the
/// target's name by [`place`] and removed under its temporary name, then the folder synced, so the name outlives
/// a power loss before a catalog row points at it. A failure after the target name holds the new bytes is
/// [`StorageError::WriteUnknown`]; a target with a temporary name, which `list` and `read` never show, is
/// refused.
fn write_new(
    root: &PathBuf,
    target: &Prefix,
    condition: &TargetCondition,
    deadline: Option<&CopyDeadline>,
    fill: impl FnOnce(&mut File) -> Result<(), StorageError>,
) -> Result<(), StorageError> {
    let (dst_parts, dst_name) = split(target);
    let key = target.as_str();
    if dst_name.starts_with(TEMP_PREFIX) {
        return Err(StorageError::InvalidPrefix {
            prefix: key.to_owned(),
            reason: "a copy's temporary name is not an object's",
        });
    }
    let dst_dir = open_folder(root, &dst_parts, true)
        .map_err(errno(key))?
        .ok_or_else(|| io(key)(ErrorKind::NotFound.into()))?;
    let temp = temp_name();
    let to = rustix::fs::openat(
        &dst_dir,
        temp.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o644),
    )
    .map_err(errno(key))?;
    let mut to = File::from(to);
    let written = fill(&mut to)
        .and_then(|()| to.sync_all().map_err(io(key)))
        .and_then(|()| place(&dst_dir, &temp, dst_name, key, condition, deadline));
    // Gone already when `place` gave it a kept name.
    let removed = match rustix::fs::unlinkat(&dst_dir, temp.as_str(), AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(e),
    };
    written?;
    settled(key, removed.and_then(|()| rustix::fs::fsync(&dst_dir)))
}

/// Puts the synced temporary file `temp` at `name` in `dir` under `condition`. [`TargetCondition::Absent`]:
/// a hard link, which fails when the name exists ([`StorageError::AlreadyExists`]). [`TargetCondition::Etag`]:
/// with the folder held, the target is hashed, and one that is not the named object is not touched. The temporary
/// file takes a kept name and is exchanged with the target, and the object that came out is hashed; when it is the
/// named one and did not change meanwhile it is unlinked, else it is exchanged back ([`back`]) and the answer is
/// [`StorageError::TargetChanged`], also when the target is not there or is not a regular file.
fn place(
    dir: &OwnedFd,
    temp: &str,
    name: &str,
    key: &str,
    condition: &TargetCondition,
    deadline: Option<&CopyDeadline>,
) -> Result<(), StorageError> {
    // Directly before the step that writes the name: a run that was dropped leaves this thread running.
    let in_time = || deadline.map_or(Ok(()), |d| d.check(key));
    let TargetCondition::Etag(expected) = condition else {
        in_time()?;
        return rustix::fs::linkat(dir, temp, dir, name, AtFlags::empty()).map_err(|e| match e {
            Errno::EXIST => StorageError::AlreadyExists {
                key: key.to_owned(),
            },
            e => errno(key)(e),
        });
    };
    let changed = || StorageError::TargetChanged {
        key: key.to_owned(),
    };
    let _held = lock::FolderLock::acquire(dir, lock::WAIT).map_err(io(key))?;
    if etag_of(dir, name).map_err(io(key))?.as_ref() != Some(expected) {
        return Err(changed());
    }
    stop::at(stop::Point::Checked);
    // This call's own copy, to know it again on the way back: taken while only its own name has it.
    let ours = Seen::of(dir, temp).map_err(io(key))?;
    let kept = kept_name();
    rustix::fs::renameat_with(dir, temp, dir, kept.as_str(), RenameFlags::NOREPLACE)
        .map_err(errno(key))?;
    let unused = || unlink(dir, OsStr::new(&kept), AtFlags::empty());
    // Under the folder's lock, so no other copy comes between this and the exchange. Without `flock` on a folder a
    // copy of another process can.
    if let Err(late) = in_time() {
        unused().map_err(errno(key))?;
        return Err(late);
    }
    match rustix::fs::renameat_with(dir, kept.as_str(), dir, name, RenameFlags::EXCHANGE) {
        Ok(()) => {}
        Err(e) => {
            // Nothing was exchanged: the file is only this call's copy.
            unused().map_err(errno(key))?;
            return Err(if e == Errno::NOENT {
                changed()
            } else {
                errno(key)(e)
            });
        }
    }
    // What was at the target is now at `kept`: `Ok(false)` for a link or another kind of entry, which is not the
    // named object either, and for a file that changed while it was read.
    let found = match steady_digest(dir, &kept) {
        Ok(found) => Ok(found.is_some_and(|digest| etag_of_digest(&digest) == *expected)),
        Err(e) if e.raw_os_error() == Some(Errno::LOOP.raw_os_error()) => Ok(false),
        Err(e) => Err(e),
    };
    let refusal = match found {
        Ok(true) => return settled(key, unused()),
        Ok(false) => changed(),
        Err(e) => io(key)(e),
    };
    stop::at(stop::Point::Exchanged);
    let back = back(dir, &kept, name, ours)
        .map_err(io(key))
        .and_then(|ours_again| {
            if !ours_again {
                return Err(changed());
            }
            unused().map_err(errno(key))
        });
    if back.is_err() {
        warn_kept(key, &kept);
        // Best effort: the names are there either way.
        let _ = rustix::fs::fsync(dir);
        return back.and(Err(refusal));
    }
    Err(refusal)
}

/// An object under a name: which file it is, and the SHA-256 of a regular file's bytes.
#[derive(Clone, Copy)]
struct Seen {
    file: (u64, u64),
    digest: Option<[u8; 32]>,
}

impl Seen {
    /// Fails when the name cannot be looked at, or is a regular file that cannot be read.
    fn of(dir: &OwnedFd, name: &str) -> std::io::Result<Self> {
        let (file, regular) = Self::identity(dir, name)?;
        let digest = regular.then(|| digest_of(dir, name)).transpose()?;
        Ok(Self { file, digest })
    }

    /// Which file `name` is, and whether it is a regular one; a link is the link.
    fn identity(dir: &OwnedFd, name: &str) -> std::io::Result<((u64, u64), bool)> {
        let st = rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        let regular = FileType::from_raw_mode(st.st_mode) == FileType::RegularFile;
        Ok(((st.st_dev, st.st_ino), regular))
    }

    /// Whether `name` still holds what was seen, unchanged; an error when that cannot be told. A file that cannot
    /// be read is never the same.
    fn is_at(&self, dir: &OwnedFd, name: &str) -> std::io::Result<bool> {
        if Self::identity(dir, name)?.0 != self.file {
            return Ok(false);
        }
        match self.digest {
            Some(digest) => Ok(steady_digest(dir, name)? == Some(digest)),
            None => Ok(true),
        }
    }
}

fn open_to_read(dir: &OwnedFd, name: &str) -> std::io::Result<File> {
    let fd = rustix::fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    Ok(File::from(fd))
}

fn digest_of(dir: &OwnedFd, name: &str) -> std::io::Result<[u8; 32]> {
    hash_into(&mut open_to_read(dir, name)?, std::io::sink()).map(|h| h.digest)
}

/// How often [`steady_digest`] reads a file that changes while it is read.
const STEADY_TRIES: usize = 3;

/// The SHA-256 of the regular file `name`, from a read during which it did not change; `None` when it changed during
/// each of [`STEADY_TRIES`] reads, or is not a regular file. Size, mtime and ctime are compared before and after a
/// read (ctime cannot be set back). A read starts once the file system's clock has left the file's ctime, so that a
/// later write shows in it. A `chmod` changes the ctime alone, and the next read then succeeds.
fn steady_digest(dir: &OwnedFd, name: &str) -> std::io::Result<Option<[u8; 32]>> {
    let mut file = open_to_read(dir, name)?;
    let look = |file: &File| -> std::io::Result<_> {
        let m = file.metadata()?;
        Ok((
            m.is_file(),
            m.len(),
            (m.mtime(), m.mtime_nsec()),
            (m.ctime(), m.ctime_nsec()),
        ))
    };
    for _ in 0..STEADY_TRIES {
        let first = look(&file)?;
        if !first.0 {
            return Ok(None);
        }
        wait_past(first.3);
        // Looked at again: a write during the wait shows here.
        let before = look(&file)?;
        file.rewind()?;
        let digest = hash_into(&mut file, std::io::sink())?.digest;
        stop::at(stop::Point::Hashed);
        if before == first && look(&file)? == before {
            return Ok(Some(digest));
        }
    }
    Ok(None)
}

/// Waits until a write would give a file another ctime than `(seconds, nanoseconds)`: one tick of the file
/// system's clock, which is a second where it keeps no nanoseconds.
fn wait_past((seconds, nanos): (i64, i64)) {
    let tick = if nanos == 0 {
        Duration::from_secs(1)
    } else {
        Duration::from_millis(20)
    };
    let ctime = i128::from(seconds) * 1_000_000_000 + i128::from(nanos);
    let past = jiff::Timestamp::now().as_nanosecond() - ctime;
    // A clock ahead of ours (a file server's) still moves on in one tick.
    let left = u64::try_from((tick.as_nanos().cast_signed() - past).max(0)).unwrap_or(0);
    std::thread::sleep(Duration::from_nanos(left).min(tick));
}

/// Takes `ours` off the target again after [`place`] found another object than the named one, which is at
/// `kept`. One exchange puts that object back; when what comes off is not this call's untouched copy, it is a
/// newer write and one more exchange puts it on the target again. When that one takes off something else than the
/// first object, a still newer write came in, and a last exchange puts it back. `true` only when `kept` holds
/// `ours`, the one thing to unlink. What cannot be read is not exchanged again and is not taken for `ours`.
fn back(dir: &OwnedFd, kept: &str, name: &str, ours: Seen) -> std::io::Result<bool> {
    let exchange = || rustix::fs::renameat_with(dir, kept, dir, name, RenameFlags::EXCHANGE);
    let (first, _) = Seen::identity(dir, kept)?;
    exchange()?;
    stop::at(stop::Point::Returned);
    if ours.is_at(dir, kept)? {
        return Ok(true);
    }
    exchange()?;
    if Seen::identity(dir, kept)?.0 != first {
        exchange()?;
    }
    Ok(false)
}

/// Where a unit test stops a copy over an object, to write the folder at that moment.
mod stop {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(super) enum Point {
        /// The target was found to be the named object; it is not exchanged yet.
        Checked,
        /// Another object came out of the exchange; it is not back yet.
        Exchanged,
        /// The first exchange of the way back is made; what came off the target is not looked at yet.
        Returned,
        /// A file is read through; it is not looked at a second time yet.
        Hashed,
        /// A removal has renamed the object away; it is not read yet.
        Aside,
    }

    #[cfg(not(test))]
    pub(super) fn at(_: Point) {}

    #[cfg(test)]
    type Hook = Box<dyn FnMut(Point)>;

    #[cfg(test)]
    thread_local! {
        /// Of this thread only, so tests that run together do not stop each other's copies.
        static HOOK: std::cell::RefCell<Option<Hook>> = const { std::cell::RefCell::new(None) };
    }

    #[cfg(test)]
    pub(super) fn set(hook: impl FnMut(Point) + 'static) {
        HOOK.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
    }

    #[cfg(test)]
    pub(super) fn at(point: Point) {
        // Taken out while it runs: a copy made by the hook itself does not stop.
        if let Some(mut hook) = HOOK.with(|h| h.borrow_mut().take()) {
            hook(point);
            HOOK.with(|h| *h.borrow_mut() = Some(hook));
        }
    }
}

/// Copies `source` to `target` under `condition`, hashing the bytes as they are read: when `source_etag` is
/// given and the bytes copied are not that object, the copy stops before the target is touched
/// ([`StorageError::SourceChanged`]). Answers the `ETag` of what was written.
fn copy_blocking(
    root: &PathBuf,
    source: &Prefix,
    source_etag: Option<&str>,
    target: &Prefix,
    condition: &TargetCondition,
    deadline: Option<&CopyDeadline>,
) -> Result<String, StorageError> {
    let mut from = open_file(root, source)?.ok_or_else(|| StorageError::SourceGone {
        key: source.to_string(),
    })?;
    if !from.metadata().map_err(io(source.as_str()))?.is_file() {
        return Err(not_regular(source));
    }
    let mut etag = String::new();
    write_new(root, target, condition, deadline, |to| {
        let hashed = hash_into(&mut from, to).map_err(io(target.as_str()))?;
        etag = hashed.etag();
        match source_etag {
            Some(judged) if judged != etag => Err(StorageError::SourceChanged {
                key: source.to_string(),
            }),
            _ => Ok(()),
        }
    })
    .map_err(|e| match e {
        // A copy's failure is the store's, as before its name is made: its caller looks at the target anyway.
        StorageError::WriteUnknown { source, .. } => *source,
        e => e,
    })?;
    Ok(etag)
}

fn read_blocking(root: &PathBuf, key: &Prefix, max: u64) -> Result<Vec<u8>, StorageError> {
    let not_found = || StorageError::NotFound {
        key: key.to_string(),
    };
    // A temporary name is not an object, as in `list`.
    if split(key).1.starts_with(TEMP_PREFIX) {
        return Err(not_found());
    }
    let file = open_file(root, key)?.ok_or_else(not_found)?;
    let kind = file.metadata().map_err(io(key.as_str()))?.file_type();
    if kind.is_dir() {
        // Only a folder has the name: no object does, as on S3.
        return Err(not_found());
    }
    if !kind.is_file() {
        return Err(not_regular(key));
    }
    let mut body = Vec::new();
    // One byte past the bound tells a file that is too large, also one that grows while it is read.
    file.take(max.saturating_add(1))
        .read_to_end(&mut body)
        .map_err(io(key.as_str()))?;
    if u64::try_from(body.len()).unwrap_or(u64::MAX) > max {
        return Err(StorageError::TooLargeToRead {
            key: key.to_string(),
            max,
        });
    }
    Ok(body)
}

/// The SHA-256 of the file at `key`, streamed, when it is at most `max` bytes.
fn sha256_blocking(root: &PathBuf, key: &Prefix, max: u64) -> Result<[u8; 32], StorageError> {
    let not_found = || StorageError::NotFound {
        key: key.to_string(),
    };
    if split(key).1.starts_with(TEMP_PREFIX) {
        return Err(not_found());
    }
    let file = open_file(root, key)?.ok_or_else(not_found)?;
    let kind = file.metadata().map_err(io(key.as_str()))?.file_type();
    if kind.is_dir() {
        return Err(not_found());
    }
    if !kind.is_file() {
        return Err(not_regular(key));
    }
    // One byte past the bound tells a file that is too large, also one that grows while it is read.
    let mut bounded = file.take(max.saturating_add(1));
    let hashed = hash_into(&mut bounded, std::io::sink()).map_err(io(key.as_str()))?;
    if hashed.size > max {
        return Err(StorageError::TooLargeToRead {
            key: key.to_string(),
            max,
        });
    }
    Ok(hashed.digest)
}

/// The `len` bytes from byte `offset` of the file at `key`.
fn read_range_blocking(
    root: &PathBuf,
    key: &Prefix,
    offset: u64,
    len: u64,
) -> Result<Vec<u8>, StorageError> {
    let not_found = || StorageError::NotFound {
        key: key.to_string(),
    };
    if split(key).1.starts_with(TEMP_PREFIX) {
        return Err(not_found());
    }
    let mut file = open_file(root, key)?.ok_or_else(not_found)?;
    let kind = file.metadata().map_err(io(key.as_str()))?.file_type();
    if kind.is_dir() {
        return Err(not_found());
    }
    if !kind.is_file() {
        return Err(not_regular(key));
    }
    let mut body = Vec::new();
    file.seek(SeekFrom::Start(offset))
        .and_then(|_| file.take(len).read_to_end(&mut body))
        .map_err(io(key.as_str()))?;
    if u64::try_from(body.len()).unwrap_or(u64::MAX) != len {
        return Err(StorageError::BadResponse {
            operation: "read",
            key: key.to_string(),
            reason: "the file ends before the range asked for",
        });
    }
    Ok(body)
}

/// What [`StorageBackend::stat`] finds at `key` on a folder store: the file's size and SHA-256, read whole.
fn stat_blocking(root: &PathBuf, key: &Prefix) -> Result<Option<ObjectStat>, StorageError> {
    // A temporary name is not an object, as in `list`.
    if split(key).1.starts_with(TEMP_PREFIX) {
        return Ok(None);
    }
    let Some(mut file) = open_file(root, key)? else {
        return Ok(None);
    };
    let kind = file.metadata().map_err(io(key.as_str()))?.file_type();
    if kind.is_dir() {
        return Ok(None);
    }
    if !kind.is_file() {
        return Err(not_regular(key));
    }
    let hashed = hash_into(&mut file, std::io::sink()).map_err(io(key.as_str()))?;
    Ok(Some(ObjectStat {
        etag: hashed.etag(),
        size: hashed.size,
        checksum_sha256: Some(super::checksum::base64(&hashed.digest)),
        version_id: None,
        metadata: Vec::new(),
    }))
}

/// The SHA-256 and size of the bytes one [`hash_into`] read.
struct Hashed {
    digest: [u8; 32],
    size: u64,
}

impl Hashed {
    /// The folder store's `ETag`: the quoted lower-case hex of the SHA-256.
    fn etag(&self) -> String {
        etag_of_digest(&self.digest)
    }
}

fn etag_of_digest(digest: &[u8; 32]) -> String {
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

/// Reads `from` to its end, hashing every byte and writing it to `to`.
fn hash_into(
    from: &mut impl std::io::Read,
    mut to: impl std::io::Write,
) -> std::io::Result<Hashed> {
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = from.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        to.write_all(&buf[..n])?;
        size = size.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
    }
    Ok(Hashed {
        digest: hasher.finalize().into(),
        size,
    })
}

async fn blocking<T: Send + 'static>(
    key: &str,
    f: impl FnOnce() -> Result<T, StorageError> + Send + 'static,
) -> Result<T, StorageError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| StorageError::Io {
            key: key.to_owned(),
            source: std::io::Error::other(e),
        })?
}

impl FolderBackend {
    /// Writes `body` at the new key `key`, create-only ([`StorageError::AlreadyExists`] when it is there): the
    /// sample install's copy of one bundle file into a catalog table's `data/` (J6-E2), checked by
    /// `check_put_new_data`. Not on [`StorageBackend`], so no client or compute path reaches it; on an S3 root it is
    /// [`S3Store::put_new_data`](super::s3::S3Store::put_new_data). Every component below the root is opened with
    /// `O_NOFOLLOW`, as for [`StorageBackend::put_new`].
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for a key of another shape; the store's errors as [`StorageBackend::put_new`].
    pub async fn put_new_data(&self, key: &Prefix, body: Vec<u8>) -> Result<(), StorageError> {
        check_put_new_data(key)?;
        self.write_once(key, body).await
    }

    /// Writes one batch of product-analytics events at the new key `key`, a file directly under
    /// [`EVENT_STAGING_PREFIX`](crate::EVENT_STAGING_PREFIX), create-only. Not on [`StorageBackend`], so no client
    /// or compute path reaches it.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for a key of another shape; the store's errors as [`StorageBackend::put_new`].
    pub async fn put_staged_events(&self, key: &Prefix, body: Vec<u8>) -> Result<(), StorageError> {
        check_staged_events(key)?;
        self.write_once(key, body).await
    }

    /// Writes one chunk of a task log at the new key `key`, create-only ([`StorageError::AlreadyExists`] when it is
    /// there), as [`S3Store::put_log_chunk`](super::S3Store::put_log_chunk). Not on [`StorageBackend`], so no client
    /// or compute path reaches it.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for a key of another shape; the store's errors as [`StorageBackend::put_new`].
    pub async fn put_log_chunk(&self, key: &Prefix, body: Vec<u8>) -> Result<(), StorageError> {
        super::check_log_chunk(key)?;
        self.write_once(key, body).await
    }

    /// Deletes one run's logs, the folder `o/<org>/w/<ws>/v/<volume>/jobs/<run>/` with all that is in it, as
    /// [`S3Store::remove_run_logs`](super::S3Store::remove_run_logs). A link in it is removed and never followed; a
    /// missing folder is no error. Not on [`StorageBackend`], so no client or compute path reaches it.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for anything but one run's folder; [`StorageError::Io`] when something in it
    /// cannot be deleted.
    pub async fn remove_run_logs(&self, folder: &Prefix) -> Result<(), StorageError> {
        super::check_run_logs(folder)?;
        let (root, at) = (self.root.clone(), folder.to_string());
        blocking(folder.as_str(), move || {
            remove_tree(&root, &at).map_err(errno(&at))
        })
        .await
    }

    /// A create-only write of a key whose shape the caller has checked.
    async fn write_once(&self, key: &Prefix, body: Vec<u8>) -> Result<(), StorageError> {
        within_write_timeout(key, async {
            let root = self.root.clone();
            let k = key.clone();
            blocking(key.as_str(), move || {
                Ok(write_new(&root, &k, &TargetCondition::Absent, None, |to| {
                    to.write_all(&body).map_err(io(k.as_str()))
                }))
            })
            .await
            .map_err(|e| StorageError::WriteUnknown {
                key: key.to_string(),
                source: Box::new(e),
            })?
        })
        .await
    }

    /// Makes the folder `prefix` and its missing parents below the root (the root too, when it is missing), every
    /// component below the root opened with `O_NOFOLLOW` as for [`StorageBackend::put_new`] and each new folder
    /// synced in the one above it; an existing folder is left as it is. A member's `allowedRoots` names its
    /// workspace's managed folder, which its engine refuses at start when it does not exist (J6-E4). Folder-only,
    /// not on [`StorageBackend`].
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for an exact key; [`StorageError::Io`] when a component is a symbolic link or
    /// a file, or cannot be made.
    pub async fn make_folder(&self, prefix: &Prefix) -> Result<(), StorageError> {
        if !prefix.is_folder() {
            return Err(StorageError::WrongShape {
                prefix: prefix.to_string(),
                expected: "a folder",
            });
        }
        let root = self.root.clone();
        let p = prefix.clone();
        blocking(prefix.as_str(), move || {
            let parts: Vec<&str> = p.as_str().split('/').filter(|c| !c.is_empty()).collect();
            open_folder(&root, &parts, true)
                .map(|_| ())
                .map_err(errno(p.as_str()))
        })
        .await
    }
}

impl FolderBackend {
    /// Removes the temporary files that crashed copies left under `under` (the whole root when `None`): those
    /// last modified more than [`TEMP_MAX_AGE`] before `now`. `list` hides them, so orphan removal never
    /// would. Housekeeping's job (ST-T4); the S3 store has no such names (its copy is a multipart upload).
    /// A folder or name it cannot handle is counted in [`Sweep::skipped`] and the rest is still swept.
    ///
    /// The age compares the file's modification time (the file system's clock, the file server's on a network
    /// mount) with the caller's `now`; a day covers any real skew between them, a much shorter age might not.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for an exact key; [`StorageError::Io`] when the folder `under` itself cannot
    /// be opened.
    pub async fn sweep_temp(
        &self,
        under: Option<&Prefix>,
        now: jiff::Timestamp,
    ) -> Result<Sweep, StorageError> {
        if let Some(p) = under
            && !p.is_folder()
        {
            return Err(StorageError::WrongShape {
                prefix: p.to_string(),
                expected: "a folder",
            });
        }
        let age = i64::try_from(TEMP_MAX_AGE.as_secs()).unwrap_or(i64::MAX);
        let cutoff = now.as_second().saturating_sub(age);
        let root = self.root.clone();
        let under = under.cloned();
        let key = under.as_ref().map_or_else(String::new, Prefix::to_string);
        blocking(&key, move || sweep_blocking(&root, under.as_ref(), cutoff)).await
    }
}

impl StorageBackend for FolderBackend {
    fn key_mode(&self) -> KeyMode {
        KeyMode::None
    }

    async fn cut_key(&self, request: &KeyRequest) -> Result<KeyGrant, StorageError> {
        check_caller(request)?;
        Ok(KeyGrant::None)
    }

    async fn list(&self, prefix: &Prefix) -> Result<Vec<ObjectEntry>, StorageError> {
        let root = self.root.clone();
        let p = prefix.clone();
        blocking(prefix.as_str(), move || list_blocking(&root, &p)).await
    }

    async fn read(&self, key: &Prefix, max: u64) -> Result<Vec<u8>, StorageError> {
        exact(key)?;
        let root = self.root.clone();
        let k = key.clone();
        blocking(key.as_str(), move || read_blocking(&root, &k, max)).await
    }

    /// Reads the whole file to give its SHA-256 (a folder keeps no checksum); the `ETag` is that hash's quoted
    /// hex, so two files with the same bytes have the same `ETag`. No version id.
    async fn stat(&self, key: &Prefix) -> Result<Option<ObjectStat>, StorageError> {
        exact(key)?;
        let root = self.root.clone();
        let k = key.clone();
        blocking(key.as_str(), move || stat_blocking(&root, &k)).await
    }

    /// Streams the file through the hash; a file is never held.
    async fn sha256(&self, key: &Prefix, max: u64) -> Result<[u8; 32], StorageError> {
        exact(key)?;
        let root = self.root.clone();
        let k = key.clone();
        blocking(key.as_str(), move || sha256_blocking(&root, &k, max)).await
    }

    /// The `ETag` is not compared: see the trait.
    async fn read_range(
        &self,
        key: &Prefix,
        _etag: &str,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, StorageError> {
        exact(key)?;
        if len == 0 {
            return Ok(Vec::new());
        }
        let root = self.root.clone();
        let k = key.clone();
        blocking(key.as_str(), move || {
            read_range_blocking(&root, &k, offset, len)
        })
        .await
    }

    /// The folder store's `ETag` is the quoted hex of the file's SHA-256.
    fn etag_is_content_sha256(&self) -> bool {
        true
    }

    /// No key is cut in mode `none`; the caller is checked as for one. A write stopped by the timeout may still
    /// finish on its thread.
    async fn put_new(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        body: Vec<u8>,
    ) -> Result<(), StorageError> {
        check_put_new(request, key)?;
        within_write_timeout(key, async {
            self.cut_key(request).await?;
            let root = self.root.clone();
            let k = key.clone();
            // The outer error is the thread's own end, which does not say how far the write came.
            blocking(key.as_str(), move || {
                Ok(write_new(&root, &k, &TargetCondition::Absent, None, |to| {
                    to.write_all(&body).map_err(io(k.as_str()))
                }))
            })
            .await
            .map_err(|e| StorageError::WriteUnknown {
                key: key.to_string(),
                source: Box::new(e),
            })?
        })
        .await
    }

    /// The folder goes too, with anything else in it; a link in it is removed and never followed.
    async fn remove_share(&self, folder: &Prefix) -> Result<(), StorageError> {
        super::check_share_folder(folder)?;
        let (root, at) = (self.root.clone(), folder.to_string());
        blocking(folder.as_str(), move || {
            remove_tree(&root, &at).map_err(errno(&at))
        })
        .await
    }

    async fn delete(&self, key: &Prefix) -> Result<(), StorageError> {
        exact(key)?;
        let root = self.root.clone();
        let k = key.clone();
        blocking(key.as_str(), move || delete_blocking(&root, &k)).await
    }

    /// Removes the file only while it still holds `etag`: see `delete_match_blocking`; a replacement stays.
    async fn delete_match(&self, key: &Prefix, etag: &str) -> Result<bool, StorageError> {
        self.delete_match_by(key, etag, None).await
    }

    async fn delete_match_by(
        &self,
        key: &Prefix,
        etag: &str,
        deadline: Option<&CopyDeadline>,
    ) -> Result<bool, StorageError> {
        exact(key)?;
        let root = self.root.clone();
        let k = key.clone();
        let etag = etag.to_owned();
        let deadline = deadline.cloned();
        blocking(key.as_str(), move || {
            delete_match_blocking(&root, &k, &etag, deadline.as_ref())
        })
        .await
    }

    /// A folder has no store versions and no object metadata: a request naming a source version is
    /// [`StorageError::Unsupported`], and [`CopyRequest::metadata`] is not kept. The `ETag`s are the folder's own
    /// (the quoted hex SHA-256, as in `stat`): a source `ETag` is checked against the bytes copied, a target
    /// `ETag` against the object the copy replaces (see the module doc). Answers the written `ETag`, no version.
    async fn copy_with(&self, request: &CopyRequest) -> Result<Copied, StorageError> {
        let (source, target) = (&request.source, &request.target);
        exact(source)?;
        exact(target)?;
        if request.source_version.is_some() {
            return Err(StorageError::Unsupported {
                what: "a source version",
                key: source.to_string(),
            });
        }
        let root = self.root.clone();
        let (s, t) = (source.clone(), target.clone());
        let (judged, condition) = (
            request.source_etag.clone(),
            request.target_condition.clone(),
        );
        let deadline = request.deadline.clone();
        let etag = blocking(target.as_str(), move || {
            copy_blocking(
                &root,
                &s,
                judged.as_deref(),
                &t,
                &condition,
                deadline.as_ref(),
            )
        })
        .await?;
        Ok(Copied {
            etag: Some(etag),
            version_id: None,
        })
    }

    async fn start_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
    ) -> Result<String, StorageError> {
        check_upload(request, key)?;
        self.cut_key(request).await?;
        let (root, k) = (self.root.clone(), key.clone());
        blocking(key.as_str(), move || upload::start(&root, &k)).await
    }

    async fn part_url(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        _upload_id: &str,
        _part: &PartSpec,
        _expires_secs: u32,
    ) -> Result<PartUrl, StorageError> {
        check_upload(request, key)?;
        Err(StorageError::Unsupported {
            what: "a part URL (a folder has no HTTP endpoint; parts go through put_part)",
            key: key.to_string(),
        })
    }

    async fn put_part(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        part: u16,
        body: Vec<u8>,
    ) -> Result<UploadedPart, StorageError> {
        check_upload(request, key)?;
        self.cut_key(request).await?;
        let (root, k, id) = (self.root.clone(), key.clone(), upload_id.to_owned());
        blocking(key.as_str(), move || {
            upload::put_part(&root, &k, &id, part, &body)
        })
        .await
    }

    async fn list_parts(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<Vec<StoredPart>, StorageError> {
        check_upload(request, key)?;
        self.cut_key(request).await?;
        let (root, k, id) = (self.root.clone(), key.clone(), upload_id.to_owned());
        blocking(key.as_str(), move || upload::list_parts(&root, &k, &id)).await
    }

    async fn complete_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        parts: &[UploadedPart],
    ) -> Result<(), StorageError> {
        check_upload(request, key)?;
        self.cut_key(request).await?;
        let (root, k, id, parts) = (
            self.root.clone(),
            key.clone(),
            upload_id.to_owned(),
            parts.to_vec(),
        );
        blocking(key.as_str(), move || {
            upload::complete(&root, &k, &id, &parts)
        })
        .await
    }

    async fn abort_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<(), StorageError> {
        check_upload(request, key)?;
        self.cut_key(request).await?;
        let (root, k, id) = (self.root.clone(), key.clone(), upload_id.to_owned());
        blocking(key.as_str(), move || upload::abort(&root, &k, &id)).await
    }
}

#[cfg(test)]
mod tests {
    use rustix::fs::FlockOperation;

    use super::*;
    use crate::storage::{AccessMode, Caller};

    /// `make_folder` makes a workspace's folder and its parents, leaves an existing one, refuses an exact key, and
    /// never goes through a symbolic link or a file below the root.
    #[tokio::test]
    async fn make_folder_makes_the_folder_and_never_follows_a_link() -> Result<(), StorageError> {
        // A test-only scratch folder, created exclusively (0700, failing on an existing name); no security
        // decision reads it.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!("krishiv-mkfolder-{}", temp_name()));
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
            .create(&dir)
            .map_err(io("root"))?;
        let store = FolderBackend::new(dir.join("root"));
        let ws = Prefix::folder("o/a/w/b/")?;
        store.make_folder(&ws).await?;
        assert!(dir.join("root/o/a/w/b").is_dir(), "made, the root too");
        store.make_folder(&ws).await?;
        assert!(
            dir.join("root/o/a/w/b").is_dir(),
            "an existing folder stays"
        );
        assert!(matches!(
            store.make_folder(&Prefix::key("o/a/w/c")?).await,
            Err(StorageError::WrongShape { .. })
        ));
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).map_err(io("outside"))?;
        std::os::unix::fs::symlink(&outside, dir.join("root/o/a/w/link")).map_err(io("link"))?;
        assert!(matches!(
            store.make_folder(&Prefix::folder("o/a/w/link/x/")?).await,
            Err(StorageError::Io { .. })
        ));
        assert!(!outside.join("x").exists(), "nothing made through the link");
        std::fs::write(dir.join("root/o/a/w/file"), b"").map_err(io("file"))?;
        assert!(matches!(
            store.make_folder(&Prefix::folder("o/a/w/file/")?).await,
            Err(StorageError::Io { .. })
        ));
        std::fs::remove_dir_all(&dir).map_err(io("cleanup"))?;
        Ok(())
    }

    /// A failure after the name is made leaves the write unknown, not refused.
    #[test]
    fn a_failure_after_the_link_is_unknown() {
        let got = settled("t/k", Err(Errno::IO));
        assert!(
            matches!(&got, Err(e @ StorageError::WriteUnknown { .. }) if e.write_is_unknown()),
            "{got:?}"
        );
        assert!(settled("t/k", Ok(())).is_ok());
    }

    /// A folder store over `o/a/w/b/v/v1/`, with `x` holding "last 14" and two staged versions of it.
    struct Volume {
        root: PathBuf,
        target: Prefix,
    }

    impl Volume {
        fn new() -> Result<Self, StorageError> {
            // A test-only scratch folder, created exclusively (0700); no security decision reads it.
            // nosemgrep: rust.lang.security.temp-dir.temp-dir
            let root = std::env::temp_dir().join(format!("krishiv-copy-over-{}", temp_name()));
            std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
                .create(&root)
                .map_err(io("root"))?;
            std::fs::create_dir_all(root.join("o/a/w/b/v/v1/.staging")).map_err(io("root"))?;
            let volume = Self {
                target: Prefix::key("o/a/w/b/v/v1/x")?,
                root,
            };
            for (name, bytes) in [
                ("x", "last 14"),
                (".staging/first", "first"),
                (".staging/second", "last 15"),
            ] {
                std::fs::write(volume.folder().join(name), bytes).map_err(io(name))?;
            }
            Ok(volume)
        }

        fn folder(&self) -> PathBuf {
            self.root.join("o/a/w/b/v/v1")
        }

        /// The copy of the staged version `name` over `x`, expecting `x` to hold `expected`.
        fn copy(&self, name: &str, expected: &str) -> Result<String, StorageError> {
            let source = Prefix::key(&format!("o/a/w/b/v/v1/.staging/{name}"))?;
            let expected =
                hash_into(&mut expected.as_bytes(), std::io::sink()).map_err(io(name))?;
            let condition = TargetCondition::Etag(expected.etag());
            copy_blocking(&self.root, &source, None, &self.target, &condition, None)
        }

        fn x(&self) -> String {
            std::fs::read_to_string(self.folder().join("x")).unwrap_or_default()
        }

        /// Gives the kept files back their read permission.
        fn readable(&self) {
            use std::os::unix::fs::PermissionsExt as _;
            for e in std::fs::read_dir(self.folder())
                .into_iter()
                .flatten()
                .flatten()
            {
                if e.file_type().is_ok_and(|t| t.is_file()) {
                    let mode = std::fs::Permissions::from_mode(0o644);
                    assert!(std::fs::set_permissions(e.path(), mode).is_ok());
                }
            }
        }

        /// What the kept names hold. No temporary name is left behind: the sweep would take it.
        fn kept(&self) -> Vec<String> {
            let names: Vec<_> = std::fs::read_dir(self.folder())
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
                .collect();
            assert!(!names.iter().any(|(n, _)| n.starts_with(TEMP_PREFIX)));
            let mut kept: Vec<String> = names
                .into_iter()
                .filter(|(n, _)| n.starts_with(KEPT_PREFIX))
                .filter_map(|(_, path)| std::fs::read_to_string(path).ok())
                .collect();
            kept.sort();
            kept
        }
    }

    impl Drop for Volume {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// A compute's write by rename: a new file takes the name.
    fn outside_write(folder: &std::path::Path, bytes: &str) {
        let staged = folder.join("outside");
        let renamed = std::fs::write(&staged, bytes)
            .and_then(|()| std::fs::rename(&staged, folder.join("x")));
        assert!(renamed.is_ok(), "{renamed:?}");
    }

    fn changed(got: &Result<String, StorageError>) -> bool {
        matches!(got, Err(StorageError::TargetChanged { .. }))
    }

    /// A second worker's late copy of a version already copied never takes the path, so the newer version a
    /// first worker copies meanwhile cannot be taken off it and removed with the late copy's temporary file.
    #[test]
    fn a_late_second_copy_does_not_lose_the_newer_version() -> Result<(), StorageError> {
        let v = std::rc::Rc::new(Volume::new()?);
        v.copy("first", "last 14")?;
        let during = std::rc::Rc::clone(&v);
        let ran = std::rc::Rc::new(std::cell::Cell::new(false));
        let mark = std::rc::Rc::clone(&ran);
        stop::set(move |point| {
            if point == stop::Point::Exchanged {
                mark.set(true);
                let newer = during.copy("second", "first");
                assert!(newer.is_ok(), "{newer:?}");
            }
        });
        assert!(changed(&v.copy("first", "last 14")));
        if !ran.get() {
            v.copy("second", "first")?;
        }
        assert_eq!(v.x(), "last 15");
        assert_eq!(v.kept(), Vec::<String>::new());
        Ok(())
    }

    /// An outside write that lands while a copy is taking back an older outside write stays on the path, whether
    /// it was renamed there or written into the copy's file, and the older one is kept, not removed.
    #[test]
    fn a_write_that_lands_before_the_way_back_stays() -> Result<(), StorageError> {
        for in_place in [false, true] {
            let v = Volume::new()?;
            let folder = v.folder();
            stop::set(move |point| match point {
                stop::Point::Checked => outside_write(&folder, "outside 1"),
                stop::Point::Exchanged if in_place => {
                    assert!(std::fs::write(folder.join("x"), "outside two").is_ok());
                }
                stop::Point::Exchanged => outside_write(&folder, "outside two"),
                _ => {}
            });
            assert!(changed(&v.copy("first", "last 14")), "{in_place}");
            assert_eq!(v.x(), "outside two", "{in_place}");
            assert_eq!(v.kept(), ["outside 1"], "{in_place}");
        }
        Ok(())
    }

    /// A third write between the two exchanges of the way back: there is no third exchange, and it is kept.
    #[test]
    fn a_write_between_the_two_exchanges_back_is_kept() -> Result<(), StorageError> {
        let v = Volume::new()?;
        let folder = v.folder();
        let exchanges = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = std::rc::Rc::clone(&exchanges);
        stop::set(move |point| match point {
            stop::Point::Checked => outside_write(&folder, "outside 1"),
            stop::Point::Exchanged => outside_write(&folder, "outside two"),
            stop::Point::Returned => {
                seen.set(seen.get() + 1);
                outside_write(&folder, "outside three");
            }
            _ => {}
        });
        assert!(changed(&v.copy("first", "last 14")));
        assert_eq!(exchanges.get(), 1);
        assert_eq!(v.x(), "outside three");
        assert_eq!(v.kept(), ["outside two"]);
        Ok(())
    }

    /// A write into the copy's file that leaves its length and modification time as they were is still seen.
    #[test]
    fn a_write_in_place_that_keeps_length_and_time_stays() -> Result<(), StorageError> {
        let v = Volume::new()?;
        let folder = v.folder();
        stop::set(move |point| match point {
            stop::Point::Checked => outside_write(&folder, "outside 1"),
            stop::Point::Exchanged => {
                let path = folder.join("x");
                let written = std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .and_then(|time| {
                        std::fs::write(&path, "FIRST")?;
                        std::fs::File::options()
                            .write(true)
                            .open(&path)?
                            .set_modified(time)
                    });
                assert!(written.is_ok(), "{written:?}");
            }
            _ => {}
        });
        assert!(changed(&v.copy("first", "last 14")));
        assert_eq!(v.x(), "FIRST");
        assert_eq!(v.kept(), ["outside 1"]);
        Ok(())
    }

    /// Takes every permission off `path` and says whether this user can still read it (root can).
    fn unreadable(path: &std::path::Path) -> bool {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::Permissions::from_mode(0o000);
        assert!(std::fs::set_permissions(path, mode).is_ok());
        std::fs::File::open(path).is_ok()
    }

    /// An outside write that cannot be read when it is to go back: a write over it in place is never taken for it,
    /// nothing is exchanged twice, and the newer bytes are kept.
    #[test]
    fn a_write_over_an_unreadable_file_is_kept() -> Result<(), StorageError> {
        for in_place in [false, true] {
            let v = Volume::new()?;
            let folder = v.folder();
            let read_anyway = std::rc::Rc::new(std::cell::Cell::new(false));
            let mark = std::rc::Rc::clone(&read_anyway);
            stop::set(move |point| match point {
                stop::Point::Checked => outside_write(&folder, "outside 1"),
                stop::Point::Exchanged => {
                    let x = folder.join("x");
                    if in_place {
                        assert!(std::fs::write(&x, "newer 2").is_ok());
                    }
                    mark.set(unreadable(&x));
                }
                _ => {}
            });
            let got = v.copy("first", "last 14");
            if read_anyway.get() {
                // Root reads any file: the newer write is seen as one, and this user's own copy as its own.
                assert!(changed(&got), "{got:?}");
                let (x, kept): (&str, &[&str]) = if in_place {
                    ("newer 2", &["outside 1"])
                } else {
                    ("outside 1", &[])
                };
                assert_eq!((v.x().as_str(), v.kept()), (x, owned(kept)), "{in_place}");
            } else {
                assert!(matches!(got, Err(StorageError::Io { .. })), "{got:?}");
                assert_eq!(v.x(), "outside 1", "{in_place}");
                v.readable();
                let newer = if in_place { "newer 2" } else { "first" };
                assert_eq!(v.kept(), owned(&[newer]), "{in_place}");
            }
        }
        Ok(())
    }

    fn owned(names: &[&str]) -> Vec<String> {
        names.iter().map(|&n| n.to_owned()).collect()
    }

    /// A write into part of a file that is already read through is seen: the file is not taken for unchanged, and
    /// nothing is unlinked. Both looks that lead to an unlink: the object that came out, and this call's own copy.
    #[test]
    fn a_write_while_a_file_is_read_is_seen() -> Result<(), StorageError> {
        for own_copy in [false, true] {
            let v = Volume::new()?;
            let folder = v.folder();
            let returned = std::rc::Rc::new(std::cell::Cell::new(false));
            let exchanged = std::rc::Rc::clone(&returned);
            let mut written = false;
            stop::set(move |point| match point {
                stop::Point::Checked if own_copy => outside_write(&folder, "outside 1"),
                stop::Point::Returned => exchanged.set(true),
                // The object that came out, or (after the exchange back) this call's copy.
                stop::Point::Hashed if !written && exchanged.get() == own_copy => {
                    written = true;
                    let kept = std::fs::read_dir(&folder).ok().and_then(|mut all| {
                        all.find_map(|e| {
                            let path = e.ok()?.path();
                            let name = path.file_name()?.to_string_lossy().into_owned();
                            name.starts_with(KEPT_PREFIX).then_some(path)
                        })
                    });
                    let done = kept.map(|path| std::fs::write(path, "LATE!"));
                    assert!(matches!(done, Some(Ok(()))), "{done:?}");
                }
                _ => {}
            });
            assert!(changed(&v.copy("first", "last 14")), "{own_copy}");
            if own_copy {
                assert_eq!(v.x(), "LATE!");
                assert_eq!(v.kept(), ["outside 1"]);
            } else {
                assert_eq!(v.x(), "LATE!");
                assert_eq!(v.kept(), Vec::<String>::new());
            }
        }
        Ok(())
    }

    /// A kept file is not the sweep's, and `list` shows it once the copy that made it cannot still run.
    #[tokio::test]
    async fn a_kept_file_is_listed_and_outlives_the_sweep() -> Result<(), StorageError> {
        let v = Volume::new()?;
        let folder = v.folder();
        let backend = FolderBackend::new(&v.root);
        let young = kept_name();
        let old = format!("{KEPT_PREFIX}1-1000-0");
        for name in [&young, &old] {
            std::fs::write(folder.join(name), "kept").map_err(io("kept"))?;
        }
        let later = jiff::Timestamp::now()
            .checked_add(jiff::SignedDuration::from_hours(24 * 30))
            .map_err(|_| io("later")(ErrorKind::InvalidInput.into()))?;
        backend.sweep_temp(None, later).await?;
        assert!(folder.join(&young).exists() && folder.join(&old).exists());
        let listed: Vec<String> = backend
            .list(&Prefix::folder("o/a/w/b/v/v1/")?)
            .await?
            .into_iter()
            .map(|e| e.key)
            .collect();
        assert!(
            listed.contains(&format!("o/a/w/b/v/v1/{old}")),
            "{listed:?}"
        );
        assert!(
            !listed.contains(&format!("o/a/w/b/v/v1/{young}")),
            "{listed:?}"
        );
        let key = Prefix::key(&format!("o/a/w/b/v/v1/{old}"))?;
        assert_eq!(backend.read(&key, 10).await?, b"kept");
        Ok(())
    }

    /// Changes the mode of the kept file: its ctime moves and its bytes do not.
    fn chmod_kept(folder: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt as _;
        let done = std::fs::read_dir(folder).ok().and_then(|mut all| {
            all.find_map(|e| {
                let path = e.ok()?.path();
                let name = path.file_name()?.to_string_lossy().into_owned();
                let mode = std::fs::Permissions::from_mode(0o600);
                name.starts_with(KEPT_PREFIX)
                    .then(|| std::fs::set_permissions(path, mode))
            })
        });
        assert!(matches!(done, Some(Ok(()))), "{done:?}");
    }

    /// A `chmod` while the old object is hashed changes no byte: the copy and the removal still happen.
    #[test]
    fn a_chmod_during_the_hash_stops_neither_a_copy_nor_a_removal() -> Result<(), StorageError> {
        let etag = hash_into(&mut &b"last 14"[..], std::io::sink())
            .map_err(io("hash"))?
            .etag();
        for removal in [false, true] {
            let v = Volume::new()?;
            let folder = v.folder();
            let mut first = true;
            stop::set(move |point| {
                if point == stop::Point::Hashed && std::mem::take(&mut first) {
                    chmod_kept(&folder);
                }
            });
            if removal {
                assert!(delete_match_blocking(&v.root, &v.target, &etag, None)?);
                assert_eq!(v.x(), "");
            } else {
                v.copy("first", "last 14")?;
                assert_eq!(v.x(), "first");
            }
            assert_eq!(v.kept(), Vec::<String>::new());
        }
        Ok(())
    }

    /// A user's file that only looks like a kept name, or names a time far ahead, is listed.
    #[test]
    fn only_a_young_name_of_the_stores_own_form_is_hidden() {
        assert!(hidden(&kept_name()));
        for name in [
            "report-9999999999999999999-1",
            "1-9999999999999999999999-1",
            "x-1-y",
        ] {
            assert!(!hidden(&format!("{KEPT_PREFIX}{name}")), "{name}");
        }
        let now = jiff::Timestamp::now().as_nanosecond();
        assert!(!hidden(&format!("{KEPT_PREFIX}report-{now}-1")));
    }

    /// A removal that finds another object once the name is away puts it back, or keeps it when the name is taken;
    /// one that changes while it is read is not removed either.
    #[test]
    fn a_removal_keeps_what_it_does_not_name() -> Result<(), StorageError> {
        let etag = hash_into(&mut &b"last 14"[..], std::io::sink())
            .map_err(io("hash"))?
            .etag();
        for taken in [false, true] {
            let v = Volume::new()?;
            let folder = v.folder();
            let mut first = true;
            stop::set(move |point| {
                if point == stop::Point::Aside && std::mem::take(&mut first) {
                    let aside = std::fs::read_dir(&folder).ok().and_then(|mut all| {
                        all.find_map(|e| {
                            let path = e.ok()?.path();
                            let name = path.file_name()?.to_string_lossy().into_owned();
                            name.starts_with(KEPT_PREFIX).then_some(path)
                        })
                    });
                    let done = aside.map(|path| std::fs::write(path, "outside 1"));
                    assert!(matches!(done, Some(Ok(()))), "{done:?}");
                    if taken {
                        outside_write(&folder, "outside two");
                    }
                }
            });
            assert!(!delete_match_blocking(&v.root, &v.target, &etag, None)?);
            if taken {
                assert_eq!(v.x(), "outside two");
                assert_eq!(v.kept(), ["outside 1"]);
            } else {
                assert_eq!(v.x(), "outside 1");
                assert_eq!(v.kept(), Vec::<String>::new());
            }
        }
        Ok(())
    }

    /// Whether this file system has `flock` on a folder (see `lock.rs`).
    fn flocks(folder: &std::path::Path) -> bool {
        std::fs::File::open(folder)
            .is_ok_and(|f| rustix::fs::flock(&f, FlockOperation::NonBlockingLockExclusive).is_ok())
    }

    /// Once the caller's time has passed, nothing is written or removed: over an object, on a new key, and a
    /// removal.
    #[test]
    fn nothing_is_written_past_the_deadline() -> Result<(), StorageError> {
        use crate::storage::Moment;

        let v = Volume::new()?;
        let over = TargetCondition::Etag(
            hash_into(&mut &b"last 14"[..], std::io::sink())
                .map_err(io("hash"))?
                .etag(),
        );
        let source = Prefix::key("o/a/w/b/v/v1/.staging/first")?;
        let new = Prefix::key("o/a/w/b/v/v1/y")?;
        let ended = CopyDeadline::new(Moment::now(), std::time::Duration::from_secs(60));
        ended.end();
        ended.renew(Moment::now(), std::time::Duration::from_secs(60));
        let passed = CopyDeadline::new(Moment::now(), std::time::Duration::ZERO);
        let expired = |e| matches!(e, Some(StorageError::Expired { .. }));
        for deadline in [&ended, &passed] {
            let got = copy_blocking(&v.root, &source, None, &v.target, &over, Some(deadline));
            assert!(expired(got.err()));
            let got = copy_blocking(
                &v.root,
                &source,
                None,
                &new,
                &TargetCondition::Absent,
                Some(deadline),
            );
            assert!(expired(got.err()));
            let etag = hash_into(&mut &b"last 14"[..], std::io::sink())
                .map_err(io("hash"))?
                .etag();
            let got = delete_match_blocking(&v.root, &v.target, &etag, Some(deadline));
            assert!(expired(got.err()));
        }
        assert_eq!(v.x(), "last 14");
        assert!(!v.folder().join("y").exists());
        assert!(v.kept().is_empty());
        Ok(())
    }

    /// With nothing newer, the outside write that came out of the exchange goes back and no file is left.
    #[test]
    fn an_outside_write_caught_by_the_exchange_goes_back() -> Result<(), StorageError> {
        let v = Volume::new()?;
        let folder = v.folder();
        stop::set(move |point| {
            if point == stop::Point::Checked {
                outside_write(&folder, "outside 1");
            }
        });
        assert!(changed(&v.copy("first", "last 14")));
        assert_eq!(v.x(), "outside 1");
        assert_eq!(v.kept(), Vec::<String>::new());
        Ok(())
    }

    /// The folder is held from the check to the exchange, and a holder elsewhere (another process has its own
    /// open descriptor, as here) makes a copy fail after its wait with the path untouched.
    #[test]
    fn one_writer_at_a_time_in_a_folder() -> Result<(), StorageError> {
        let v = Volume::new()?;
        let folder = v.folder();
        // Without `flock` on a folder only the lock in this process holds, which the tests above use.
        if !flocks(&folder) {
            return Ok(());
        }
        stop::set(move |point| {
            if point == stop::Point::Checked {
                let other = std::fs::File::open(&folder).map(OwnedFd::from);
                assert!(other.is_ok(), "{other:?}");
                if let Ok(other) = other {
                    let held = rustix::fs::flock(&other, FlockOperation::NonBlockingLockExclusive);
                    assert_eq!(held, Err(Errno::WOULDBLOCK));
                    let held = lock::FolderLock::acquire(&other, Duration::ZERO).map(|_| ());
                    assert_eq!(held.map_err(|e| e.kind()), Err(ErrorKind::WouldBlock));
                }
            }
        });
        v.copy("first", "last 14")?;
        let other = std::fs::File::open(v.folder()).map_err(io("folder"))?;
        rustix::fs::flock(&other, FlockOperation::LockExclusive).map_err(errno("folder"))?;
        let got = v.copy("second", "first");
        assert!(
            matches!(&got, Err(StorageError::Io { source, .. }) if source.to_string().contains("held")),
            "{got:?}"
        );
        assert_eq!((v.x().as_str(), v.kept().len()), ("first", 0));
        drop(other);
        v.copy("second", "first")?;
        assert_eq!(v.x(), "last 15");
        Ok(())
    }

    /// A conditional delete removes the file it names, and leaves a different file where it was.
    #[tokio::test]
    async fn delete_match_removes_only_the_file_with_that_etag() -> Result<(), StorageError> {
        // A test-only scratch folder, created exclusively (0700); no security decision reads it.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!("krishiv-data-{}", temp_name()));
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
            .create(&dir)
            .map_err(io("root"))?;
        let store = FolderBackend::new(dir.clone());
        let key = Prefix::key("o/a/w/b/c/c1/t/t1/data/part-1.parquet")?;
        store.put_new_data(&key, b"one".to_vec()).await?;
        let one = store.stat(&key).await?.map(|s| s.etag).unwrap_or_default();
        store.delete(&key).await?;
        store.put_new_data(&key, b"two".to_vec()).await?;
        assert!(!store.delete_match(&key, &one).await?);
        assert_eq!(store.read(&key, 16).await?, b"two");
        let two = store.stat(&key).await?.map(|s| s.etag).unwrap_or_default();
        assert!(store.delete_match(&key, &two).await?);
        assert!(store.stat(&key).await?.is_none());
        assert!(!store.delete_match(&key, &two).await?);
        std::fs::remove_dir_all(&dir).map_err(io("root"))?;
        Ok(())
    }

    /// The sample install's data write: one create-only file under a catalog table's `data/`, nothing else, and
    /// never through a symbolic link below the root.
    #[tokio::test]
    async fn put_new_data_writes_only_a_tables_data_file_once() -> Result<(), StorageError> {
        // A test-only scratch folder, created exclusively (0700, failing on an existing name); no security
        // decision reads it.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!("krishiv-data-{}", temp_name()));
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
            .create(&dir)
            .map_err(io("root"))?;
        let store = FolderBackend::new(dir.clone());
        let key = Prefix::key("o/a/w/b/c/c1/t/t1/data/part-0.parquet")?;
        store.put_new_data(&key, b"PAR1".to_vec()).await?;
        assert_eq!(store.read(&key, 16).await?, b"PAR1");
        assert!(matches!(
            store.put_new_data(&key, b"x".to_vec()).await,
            Err(StorageError::AlreadyExists { .. })
        ));
        assert_eq!(store.read(&key, 16).await?, b"PAR1");
        for refused in [
            "o/a/w/b/c/c1/t/t1/metadata/v1.json",
            "o/a/w/b/c/c1/t/t1/data/x/y.parquet",
            "o/a/w/b/c/c1/t/t1/data/.tmp",
            "o/a/w/b/users/p/t/t1/data/a.parquet",
            "o/a/w/b/v/v1/.staging/h",
            "x/a/w/b/c/c1/t/t1/data/a.parquet",
        ] {
            let k = Prefix::key(refused)?;
            assert!(
                matches!(
                    store.put_new_data(&k, Vec::new()).await,
                    Err(StorageError::WrongShape { .. })
                ),
                "{refused}"
            );
        }
        let folder = Prefix::folder("o/a/w/b/c/c1/t/t1/data/")?;
        assert!(store.put_new_data(&folder, Vec::new()).await.is_err());
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).map_err(io("outside"))?;
        std::os::unix::fs::symlink(&outside, dir.join("o/a/w/link")).map_err(io("link"))?;
        let through = Prefix::key("o/a/w/link/c/c1/t/t1/data/a.parquet")?;
        assert!(store.put_new_data(&through, b"x".to_vec()).await.is_err());
        assert!(
            std::fs::read_dir(&outside)
                .map_err(io("outside"))?
                .next()
                .is_none()
        );
        std::fs::remove_dir_all(&dir).map_err(io("root"))?;
        Ok(())
    }

    #[tokio::test]
    async fn put_log_chunk_writes_only_a_task_logs_chunk_once() -> Result<(), StorageError> {
        // A test-only scratch folder, created exclusively (0700, failing on an existing name); no security
        // decision reads it.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!("krishiv-log-{}", temp_name()));
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
            .create(&dir)
            .map_err(io("root"))?;
        let store = FolderBackend::new(dir.clone());
        let key = Prefix::key("o/a/w/b/v/v1/jobs/r1/load/0-1/0000000000000000")?;
        store.put_log_chunk(&key, b"{}\n".to_vec()).await?;
        assert!(matches!(
            store.put_log_chunk(&key, b"x".to_vec()).await,
            Err(StorageError::AlreadyExists { .. })
        ));
        assert_eq!(store.read(&key, 16).await?, b"{}\n");
        for refused in [
            "o/a/w/b/v/v1/jobs/r1/load/0000000000000000",
            "o/a/w/b/v/v1/jobs/r1/load/0-1/x/0000000000000000",
            "o/a/w/b/v/v1/files/r1/load/0-1/0000000000000000",
            "o/a/w/b/c/c1/jobs/r1/load/0-1/0000000000000000",
            "x/a/w/b/v/v1/jobs/r1/load/0-1/0000000000000000",
        ] {
            let k = Prefix::key(refused)?;
            assert!(
                matches!(
                    store.put_log_chunk(&k, Vec::new()).await,
                    Err(StorageError::WrongShape { .. })
                ),
                "{refused}"
            );
        }
        std::fs::remove_dir_all(&dir).map_err(io("root"))?;
        Ok(())
    }

    /// A share's pages are written once, read back whole, and removed with their folder; no other share is touched.
    #[tokio::test]
    async fn a_share_is_written_once_read_and_removed() -> Result<(), StorageError> {
        // A test-only scratch folder, created exclusively (0700, failing on an existing name).
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!("krishiv-share-{}", temp_name()));
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
            .create(&dir)
            .map_err(io("root"))?;
        let store = FolderBackend::new(dir.clone());
        let request = |share: &str, mode| -> Result<KeyRequest, StorageError> {
            Ok(KeyRequest {
                org_id: "a".to_owned(),
                workspace_id: "b".to_owned(),
                principal_id: "p".to_owned(),
                object_id: share.to_owned(),
                prefix: Prefix::folder(&format!("o/a/w/b/v/v1/shares/{share}"))?,
                mode,
                caller: Caller::ResultShare,
                member_id: None,
                support_id: "s".to_owned(),
            })
        };
        let page = |share: &str| Prefix::key(&format!("o/a/w/b/v/v1/shares/{share}/page-0.json"));
        for share in ["s1", "s2"] {
            let write = request(share, AccessMode::ShareWrite)?;
            store
                .put_new(&write, &page(share)?, b"[1]".to_vec())
                .await?;
            assert!(matches!(
                store.put_new(&write, &page(share)?, b"[2]".to_vec()).await,
                Err(StorageError::AlreadyExists { .. })
            ));
        }
        let read = request("s1", AccessMode::ShareRead)?;
        assert_eq!(store.read_share(&read, &page("s1")?, 9).await?, b"[1]");
        assert!(matches!(
            store.read_share(&read, &page("s2")?, 9).await,
            Err(StorageError::OutsideKey { .. })
        ));
        let shares = Prefix::folder("o/a/w/b/v/v1/shares")?;
        assert!(matches!(
            store.remove_share(&shares).await,
            Err(StorageError::WrongShape { .. })
        ));
        for _ in 0..2 {
            store.remove_share(&read.prefix).await?;
        }
        assert!(!dir.join("o/a/w/b/v/v1/shares/s1").exists());
        assert!(dir.join("o/a/w/b/v/v1/shares/s2/page-0.json").exists());
        std::fs::remove_dir_all(&dir).map_err(io("root"))?;
        Ok(())
    }

    /// The removal of a run's logs takes that run's folder whole, follows no link, and takes no other folder.
    #[tokio::test]
    async fn remove_run_logs_takes_one_runs_folder_only() -> Result<(), StorageError> {
        // A test-only scratch folder, created exclusively (0700, failing on an existing name).
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!("krishiv-unlog-{}", temp_name()));
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
            .create(&dir)
            .map_err(io("root"))?;
        let store = FolderBackend::new(dir.clone());
        let jobs = "o/a/w/b/v/v1/jobs";
        for chunk in [
            "r1/load/0-1/0",
            "r1/load/0-2/0",
            "r1/send/0-1/0",
            "r2/load/0-1/0",
        ] {
            let key = Prefix::key(&format!("{jobs}/{chunk}"))?;
            store.put_log_chunk(&key, b"{}\n".to_vec()).await?;
        }
        let run = dir.join(jobs).join("r1");
        std::fs::write(run.join(format!("load/{TEMP_PREFIX}x")), b"half").map_err(io("temp"))?;
        std::os::unix::fs::symlink(dir.join(jobs).join("r2"), run.join("link"))
            .map_err(io("link"))?;

        for refused in [
            "o/a/w/b/v/v1/jobs/",
            "o/a/w/b/v/v1/",
            "o/a/w/b/v/v1/files/r1/",
            "o/a/w/b/c/c1/jobs/r1/",
            "o/a/w/b/v/v1/jobs/r1/load/",
        ] {
            assert!(
                matches!(
                    store.remove_run_logs(&Prefix::folder(refused)?).await,
                    Err(StorageError::WrongShape { .. })
                ),
                "{refused}"
            );
        }
        assert!(matches!(
            store
                .remove_run_logs(&Prefix::key("o/a/w/b/v/v1/jobs/r1")?)
                .await,
            Err(StorageError::WrongShape { .. })
        ));
        assert!(run.join("load/0-1/0").exists());

        let folder = Prefix::folder("o/a/w/b/v/v1/jobs/r1/")?;
        store.remove_run_logs(&folder).await?;
        assert!(!run.exists());
        assert!(dir.join(jobs).join("r2/load/0-1/0").exists());
        store.remove_run_logs(&folder).await?;
        std::fs::remove_dir_all(&dir).map_err(io("root"))?;
        Ok(())
    }

    /// The staging write of product-analytics events: one create-only file in the staging folder, nothing else.
    #[tokio::test]
    async fn put_staged_events_writes_only_a_staging_file_once() -> Result<(), StorageError> {
        // A test-only scratch folder, created exclusively (0700, failing on an existing name).
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!("krishiv-staged-{}", temp_name()));
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
            .create(&dir)
            .map_err(io("root"))?;
        let store = FolderBackend::new(dir.clone());
        let key = Prefix::key("system/product_events/_staging/a.ndjson")?;
        store.put_staged_events(&key, b"{}\n".to_vec()).await?;
        assert_eq!(store.read(&key, 16).await?, b"{}\n");
        assert!(matches!(
            store.put_staged_events(&key, b"x".to_vec()).await,
            Err(StorageError::AlreadyExists { .. })
        ));
        for refused in [
            "system/product_events/a.ndjson",
            "system/product_events/_staging/d/a.ndjson",
            "system/product_events/_staging/.tmp",
            "o/a/system/product_events/_staging/a.ndjson",
            "o/a/w/b/c/c1/t/t1/data/a.parquet",
        ] {
            let k = Prefix::key(refused)?;
            assert!(
                matches!(
                    store.put_staged_events(&k, Vec::new()).await,
                    Err(StorageError::WrongShape { .. })
                ),
                "{refused}"
            );
        }
        std::fs::remove_dir_all(&dir).map_err(io("root"))?;
        Ok(())
    }

    #[test]
    fn temp_names_differ_and_carry_the_prefix() {
        let (a, b) = (temp_name(), temp_name());
        assert_ne!(a, b);
        assert!(a.starts_with(TEMP_PREFIX));
    }
}
