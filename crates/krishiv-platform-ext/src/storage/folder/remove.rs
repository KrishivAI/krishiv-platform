// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Removing a whole folder of a folder store: what the trash purge does with a dropped table's or volume's files.

use std::ffi::OsStr;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;

use rustix::fs::{AtFlags, FileType, Mode};
use rustix::io::Errno;

use super::{
    DIR_FLAGS, FolderBackend, MAX_KEY_BYTES, Prefix, StorageError, blocking, errno, file_type,
    open_folder, open_root,
};

/// What one [`FolderBackend::remove_folder`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Removed {
    /// Files, links and folders removed.
    pub removed: u64,
    /// The folder is still there: the call reached its limit. Another call goes on where this one stopped.
    pub left: bool,
}

impl FolderBackend {
    /// Removes the folder `prefix` with everything in it, at most `max` names (at least one) in this call. Unlike
    /// the deletes of [`StorageBackend`](super::StorageBackend) it takes what a listing hides too: temporary
    /// files, links (the link itself, never what it points to), names no key can hold and the empty folders.
    /// Every component below the root is opened with `O_NOFOLLOW`. A folder that is not there is removed already,
    /// so a repeat is safe.
    ///
    /// Folder-only, not on `StorageBackend`: no client or compute path reaches it.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for an exact key or the root itself; [`StorageError::Io`] when the root is
    /// missing (a disk that is not mounted holds files this call cannot see), a component is a link, a folder
    /// is deeper than [`MAX_KEY_BYTES`], or the system refuses a removal. What was removed before stays removed.
    pub async fn remove_folder(&self, prefix: &Prefix, max: u64) -> Result<Removed, StorageError> {
        if !prefix.is_folder() || prefix.as_str().split('/').all(str::is_empty) {
            return Err(StorageError::WrongShape {
                prefix: prefix.to_string(),
                expected: "a folder below the root",
            });
        }
        let root = self.root.clone();
        let p = prefix.clone();
        blocking(prefix.as_str(), move || {
            remove_blocking(&root, p.as_str(), max.max(1)).map_err(errno(p.as_str()))
        })
        .await
    }
}

/// The removals one call may still make.
struct Budget {
    left: u64,
    removed: u64,
}

impl Budget {
    /// Removes `name` from `dir`. A name that is gone already is no error, and uses up a removal all the same, so
    /// a folder read up to the budget is never taken for one read whole.
    fn remove(&mut self, dir: &OwnedFd, name: &[u8], flags: AtFlags) -> Result<(), Errno> {
        self.left = self.left.saturating_sub(1);
        match rustix::fs::unlinkat(dir, OsStr::from_bytes(name), flags) {
            Ok(()) => {
                self.removed += 1;
                Ok(())
            }
            Err(Errno::NOENT) => Ok(()),
            Err(e) => Err(e),
        }
    }

    const fn stopped(&self) -> Removed {
        Removed {
            removed: self.removed,
            left: true,
        }
    }
}

/// The folder at `path` below `base`, each component opened without following a link. An empty path opens `base`
/// again: a copy of its descriptor would share its reading position.
fn below(base: &OwnedFd, path: &[Vec<u8>]) -> Result<OwnedFd, Errno> {
    let mut dir = rustix::fs::openat(base, ".", DIR_FLAGS, Mode::empty())?;
    for part in path {
        dir = rustix::fs::openat(&dir, OsStr::from_bytes(part), DIR_FLAGS, Mode::empty())?;
    }
    Ok(dir)
}

/// Removes everything in `dir` that is not a folder, as far as `budget` goes, and answers its folders' names.
fn clear(dir: &OwnedFd, budget: &mut Budget) -> Result<Vec<Vec<u8>>, Errno> {
    let (mut files, mut folders) = (Vec::new(), Vec::new());
    let mut read = 0;
    for entry in rustix::fs::Dir::read_from(dir)? {
        // Each name costs at least one removal, so more of them than the budget would not be reached.
        if read == budget.left {
            break;
        }
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        let kind = match entry.file_type() {
            // Some file systems do not say.
            FileType::Unknown => match file_type(dir, OsStr::from_bytes(name))? {
                Some((kind, _)) => kind,
                None => continue,
            },
            kind => kind,
        };
        read += 1;
        if kind == FileType::Directory {
            folders.push(name.to_vec());
        } else {
            files.push(name.to_vec());
        }
    }
    for name in files {
        budget.remove(dir, &name, AtFlags::empty())?;
    }
    Ok(folders)
}

/// Removes the folder `key` below `root`. The way down is an explicit stack of names, and each folder is opened
/// again from the top one: a bounded number of descriptors and no recursion, whatever the depth.
fn remove_blocking(root: &PathBuf, key: &str, max: u64) -> Result<Removed, Errno> {
    drop(open_root(root)?);
    let parts: Vec<&str> = key.split('/').filter(|c| !c.is_empty()).collect();
    let Some((name, above)) = parts.split_last() else {
        return Err(Errno::INVAL);
    };
    let Some(parent) = open_folder(root, above, false)? else {
        return Ok(Removed::default());
    };
    let top = match rustix::fs::openat(&parent, *name, DIR_FLAGS, Mode::empty()) {
        Ok(top) => top,
        Err(Errno::NOENT) => {
            // The call that removed it may have ended before its sync.
            rustix::fs::fsync(&parent)?;
            return Ok(Removed::default());
        }
        Err(e) => return Err(e),
    };
    let mut budget = Budget {
        left: max,
        removed: 0,
    };
    let mut path: Vec<Vec<u8>> = Vec::new();
    let mut pending = vec![clear(&top, &mut budget)?];
    while let Some(folders) = pending.last_mut() {
        if budget.left == 0 {
            return Ok(budget.stopped());
        }
        if let Some(next) = folders.pop() {
            path.push(next);
            if key.len() + path.iter().map(|p| p.len() + 1).sum::<usize>() > MAX_KEY_BYTES {
                return Err(Errno::NAMETOOLONG);
            }
            pending.push(clear(&below(&top, &path)?, &mut budget)?);
            continue;
        }
        pending.pop();
        if let Some(done) = path.pop() {
            budget.remove(&below(&top, &path)?, &done, AtFlags::REMOVEDIR)?;
        }
    }
    if budget.left == 0 {
        return Ok(budget.stopped());
    }
    budget.remove(&parent, name.as_bytes(), AtFlags::REMOVEDIR)?;
    rustix::fs::fsync(&parent)?;
    Ok(Removed {
        removed: budget.removed,
        left: false,
    })
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt as _, symlink};

    use super::super::{TEMP_PREFIX, temp_name};
    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;

    const TABLE: &str = "o/a/w/b/c/d/t/e/";

    struct Scratch {
        dir: PathBuf,
        store: FolderBackend,
    }

    impl Scratch {
        fn new() -> Result<Self, Box<dyn Error>> {
            // A test-only scratch folder, created exclusively (0700, failing on an existing name); no security
            // decision reads it.
            // nosemgrep: rust.lang.security.temp-dir.temp-dir
            let dir = std::env::temp_dir().join(format!("krishiv-remove-{}", temp_name()));
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
            let store = FolderBackend::new(dir.join("root"));
            fs::create_dir_all(dir.join("root").join(TABLE))?;
            Ok(Self { dir, store })
        }

        fn table(&self) -> PathBuf {
            self.dir.join("root").join(TABLE.trim_end_matches('/'))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[tokio::test]
    async fn it_removes_all_a_listing_hides_and_nothing_beside_it() -> TestResult {
        let s = Scratch::new()?;
        let (table, folder) = (s.table(), Prefix::folder(TABLE)?);
        fs::create_dir_all(table.join("data/p=1/deep"))?;
        fs::create_dir_all(table.join("empty"))?;
        fs::write(table.join("data/p=1/deep/f"), b"1")?;
        fs::write(table.join(format!("data/{TEMP_PREFIX}x")), b"1")?;
        fs::write(table.join(OsStr::from_bytes(b"data/\xff\n")), b"1")?;
        fs::create_dir(table.join(OsStr::from_bytes(b"\xfe")))?;
        // Links out of the table, to a folder and to a file: only the links go.
        let outside = s.dir.join("outside");
        fs::create_dir(&outside)?;
        fs::write(outside.join("kept"), b"1")?;
        symlink(&outside, table.join("data/link"))?;
        symlink(outside.join("kept"), table.join("link"))?;
        // A table whose id starts with this one's.
        let sibling = table.with_file_name("e2");
        fs::create_dir(&sibling)?;

        // 5 files and links, 5 folders and the table's own.
        assert_eq!(
            s.store.remove_folder(&folder, 1_000).await?,
            Removed {
                removed: 11,
                left: false
            }
        );
        assert!(!table.exists());
        assert!(sibling.is_dir());
        assert!(outside.join("kept").is_file());
        assert_eq!(
            s.store.remove_folder(&folder, 1_000).await?,
            Removed::default(),
            "a repeat finds nothing"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_small_limit_removes_it_over_many_calls() -> TestResult {
        let s = Scratch::new()?;
        let (table, folder) = (s.table(), Prefix::folder(TABLE)?);
        for d in 0..4 {
            fs::create_dir_all(table.join(format!("d{d}/x")))?;
            for f in 0..5 {
                fs::write(table.join(format!("d{d}/x/f{f}")), b"1")?;
            }
        }
        // 20 files, 8 folders and the table's own.
        for max in [0, 3] {
            let got = s.store.remove_folder(&folder, max).await?;
            assert!(got.left && got.removed <= max.max(1), "{got:?}");
        }
        let (mut calls, mut total) = (0, 0);
        while table.exists() {
            let got = s.store.remove_folder(&folder, 3).await?;
            assert!(got.removed > 0 && got.removed <= 3, "{got:?}");
            assert_eq!(got.left, table.exists());
            total += got.removed;
            calls += 1;
        }
        assert!((8..=11).contains(&calls), "{calls} calls for {total}");
        Ok(())
    }

    #[tokio::test]
    async fn it_refuses_what_is_no_folder_below_the_root() -> TestResult {
        let s = Scratch::new()?;
        let key = Prefix::key(TABLE.trim_end_matches('/'))?;
        assert!(matches!(
            s.store.remove_folder(&key, 10).await,
            Err(StorageError::WrongShape { .. })
        ));
        // A link on the way, or in the folder's own place, is never followed.
        let outside = s.dir.join("outside");
        fs::create_dir_all(outside.join("t"))?;
        symlink(&outside, s.dir.join("root/o/link"))?;
        for through in ["o/link/", "o/link/t/"] {
            assert!(
                matches!(
                    s.store.remove_folder(&Prefix::folder(through)?, 10).await,
                    Err(StorageError::Io { .. })
                ),
                "{through}"
            );
        }
        assert!(outside.join("t").is_dir());
        // A root that is not there says nothing of the files.
        let gone = FolderBackend::new(s.dir.join("not-mounted"));
        assert!(matches!(
            gone.remove_folder(&Prefix::folder(TABLE)?, 10).await,
            Err(StorageError::Io { .. })
        ));
        Ok(())
    }
}
