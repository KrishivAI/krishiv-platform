// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Private folders of one file each on this machine, which `platformd` fills and a compute's engine reads: a table
//! load brings its source file over into `…/.load/<operation>/file`.
//!
//! This is not a [`StorageBackend`](crate::storage::StorageBackend): with an object store the files of a load are
//! still on the local disk. The folder is 0700 and its file 0600, both made new, so nothing planted under the name is
//! ever written to or read. No component below the root is followed through a symbolic link, as in the rest of the
//! folder store. Nothing is synced: after a power loss the load that wanted the file is over.

use std::fs::File;
use std::io::{ErrorKind, Write as _};
use std::path::PathBuf;
use std::sync::Arc;

use rustix::fs::{AtFlags, Mode, OFlags};
use rustix::io::Errno;

use super::{DIR_FLAGS, blocking, errno, io, names, open_folder};
use crate::storage::{Prefix, StorageError};

/// The name of a scratch folder's one file.
pub const SCRATCH_FILE: &str = "file";

/// The scratch folders under one local root.
#[derive(Debug, Clone)]
pub struct ScratchFolders {
    root: PathBuf,
}

/// A scratch folder's file, open for writing.
#[derive(Debug)]
pub struct Scratch {
    key: String,
    file: Arc<File>,
}

/// The folders above a scratch folder, and its own name.
fn parts(folder: &Prefix) -> Result<(Vec<&str>, &str), StorageError> {
    let wrong = || StorageError::WrongShape {
        prefix: folder.to_string(),
        expected: "a folder below another",
    };
    if !folder.is_folder() {
        return Err(wrong());
    }
    let mut parts: Vec<&str> = folder
        .as_str()
        .split('/')
        .filter(|c| !c.is_empty())
        .collect();
    let name = parts.pop().ok_or_else(wrong)?;
    if parts.is_empty() {
        return Err(wrong());
    }
    Ok((parts, name))
}

impl ScratchFolders {
    /// The scratch folders under `root`, a folder of this machine.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Where `key` is on this machine, for a reader in another process. It says nothing about what is there.
    #[must_use]
    pub fn path_of(&self, key: &Prefix) -> PathBuf {
        self.root.join(key.as_str())
    }

    /// Makes the scratch folder `folder` (0700; the folders above it too, where missing) with its empty file
    /// [`SCRATCH_FILE`] (0600).
    ///
    /// # Errors
    /// [`StorageError::AlreadyExists`] when the name is there, whatever it is; [`StorageError::WrongShape`] for an
    /// exact key or a folder at the root; [`StorageError::Io`], also for a symbolic link on the way.
    pub async fn create(&self, folder: &Prefix) -> Result<Scratch, StorageError> {
        let root = self.root.clone();
        let folder = folder.clone();
        let key = folder.to_string();
        blocking(&key, move || {
            let key = folder.as_str();
            let (above, name) = parts(&folder)?;
            let above = open_folder(&root, &above, true)
                .map_err(errno(key))?
                .ok_or_else(|| errno(key)(Errno::NOENT))?;
            match rustix::fs::mkdirat(&above, name, Mode::RWXU) {
                Ok(()) => {}
                Err(Errno::EXIST) => {
                    return Err(StorageError::AlreadyExists {
                        key: key.to_owned(),
                    });
                }
                Err(e) => return Err(errno(key)(e)),
            }
            let dir =
                rustix::fs::openat(&above, name, DIR_FLAGS, Mode::empty()).map_err(errno(key))?;
            let file = rustix::fs::openat(
                &dir,
                SCRATCH_FILE,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(errno(key))?;
            Ok(Scratch {
                key: key.to_owned(),
                file: Arc::new(File::from(file)),
            })
        })
        .await
    }

    /// The names in the folder `above`, in no order; none when it is not there. A name that is not UTF-8 comes with
    /// its bad bytes replaced.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] for an exact key; [`StorageError::Io`], also for a symbolic link on the way.
    pub async fn names(&self, above: &Prefix) -> Result<Vec<String>, StorageError> {
        if !above.is_folder() {
            return Err(StorageError::WrongShape {
                prefix: above.to_string(),
                expected: "a folder",
            });
        }
        let root = self.root.clone();
        let above = above.clone();
        let key = above.to_string();
        blocking(&key, move || {
            let key = above.as_str();
            let parts: Vec<&str> = key.split('/').filter(|c| !c.is_empty()).collect();
            let Some(dir) = open_folder(&root, &parts, false).map_err(errno(key))? else {
                return Ok(Vec::new());
            };
            Ok(names(&dir)
                .map_err(errno(key))?
                .iter()
                .map(|name| String::from_utf8_lossy(name).into_owned())
                .collect())
        })
        .await
    }

    /// Removes the scratch folder `folder` and its file; a folder that is not there is no error. Never recursive: a
    /// folder with anything else in it stays, and is an error.
    ///
    /// # Errors
    /// [`StorageError::WrongShape`] as [`Self::create`]; [`StorageError::Io`], also for a symbolic link at the name.
    pub async fn remove(&self, folder: &Prefix) -> Result<(), StorageError> {
        let root = self.root.clone();
        let folder = folder.clone();
        let key = folder.to_string();
        blocking(&key, move || {
            let key = folder.as_str();
            let (above, name) = parts(&folder)?;
            let Some(above) = open_folder(&root, &above, false).map_err(errno(key))? else {
                return Ok(());
            };
            let dir = match rustix::fs::openat(&above, name, DIR_FLAGS, Mode::empty()) {
                Ok(dir) => dir,
                Err(Errno::NOENT) => return Ok(()),
                Err(e) => return Err(errno(key)(e)),
            };
            for gone in [
                rustix::fs::unlinkat(&dir, SCRATCH_FILE, AtFlags::empty()),
                rustix::fs::unlinkat(&above, name, AtFlags::REMOVEDIR),
            ] {
                match gone {
                    Ok(()) | Err(Errno::NOENT) => {}
                    Err(e) => return Err(errno(key)(e)),
                }
            }
            Ok(())
        })
        .await
    }
}

impl Scratch {
    /// The bytes this process may still write on the file's disk.
    ///
    /// # Errors
    /// [`StorageError::Io`].
    pub async fn free(&self) -> Result<u64, StorageError> {
        let file = Arc::clone(&self.file);
        let key = self.key.clone();
        blocking(&self.key, move || {
            let space = rustix::fs::fstatvfs(&*file).map_err(errno(&key))?;
            Ok(space.f_bavail.saturating_mul(space.f_frsize))
        })
        .await
    }

    /// Appends `bytes` to the file.
    ///
    /// # Errors
    /// [`StorageError::Io`]; [`Self::is_full`] tells a full disk.
    pub async fn write(&mut self, bytes: Vec<u8>) -> Result<(), StorageError> {
        let file = Arc::clone(&self.file);
        let key = self.key.clone();
        blocking(&self.key, move || {
            (&*file).write_all(&bytes).map_err(io(&key))
        })
        .await
    }

    /// Whether `error` says that the disk, or the user's quota on it, is full.
    #[must_use]
    pub fn is_full(error: &StorageError) -> bool {
        matches!(error, StorageError::Io { source, .. }
            if matches!(source.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::super::temp_name;
    use super::*;

    /// A test's root, removed on drop.
    struct Root(PathBuf);

    impl Root {
        fn new() -> Result<Self, StorageError> {
            // A test-only folder, created exclusively; no security decision reads it.
            // nosemgrep: rust.lang.security.temp-dir.temp-dir
            let dir = std::env::temp_dir().join(format!("krishiv-scratch-{}", temp_name()));
            std::fs::create_dir(&dir).map_err(io("root"))?;
            Ok(Self(dir))
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn mode(path: PathBuf) -> Result<u32, StorageError> {
        let meta = std::fs::symlink_metadata(path).map_err(io("mode"))?;
        Ok(meta.permissions().mode() & 0o7777)
    }

    #[tokio::test]
    async fn a_scratch_folder_is_private_new_and_removed_whole() -> Result<(), StorageError> {
        let root = Root::new()?;
        let scratch = ScratchFolders::new(&root.0);
        let folder = Prefix::folder("w/.load/op/")?;
        assert!(
            scratch
                .names(&Prefix::folder("w/.load/")?)
                .await?
                .is_empty(),
            "nothing yet"
        );
        scratch.remove(&folder).await?;

        let mut file = scratch.create(&folder).await?;
        file.write(b"a,b\n".to_vec()).await?;
        file.write(b"1,2\n".to_vec()).await?;
        assert!(file.free().await? > 0);
        let dir = root.0.join("w/.load/op");
        assert_eq!(
            std::fs::read(dir.join("file")).map_err(io("read"))?,
            b"a,b\n1,2\n"
        );
        assert_eq!(mode(dir.clone())?, 0o700);
        assert_eq!(mode(dir.join("file"))?, 0o600);
        assert!(matches!(
            scratch.create(&folder).await,
            Err(StorageError::AlreadyExists { .. })
        ));
        assert_eq!(scratch.names(&Prefix::folder("w/.load/")?).await?, ["op"]);

        // Something else in it: the folder stays, and says so.
        std::fs::write(dir.join("other"), b"").map_err(io("other"))?;
        assert!(matches!(
            scratch.remove(&folder).await,
            Err(StorageError::Io { .. })
        ));
        std::fs::remove_file(dir.join("other")).map_err(io("other"))?;
        scratch.remove(&folder).await?;
        assert!(!dir.exists());
        Ok(())
    }

    #[tokio::test]
    async fn a_scratch_folder_never_goes_through_a_link() -> Result<(), StorageError> {
        let root = Root::new()?;
        let scratch = ScratchFolders::new(root.0.join("r"));
        let outside = root.0.join("outside");
        std::fs::create_dir_all(&outside).map_err(io("outside"))?;
        std::fs::create_dir_all(root.0.join("r/w/.load")).map_err(io("load"))?;
        std::fs::write(outside.join("file"), b"theirs").map_err(io("theirs"))?;
        symlink(&outside, root.0.join("r/w/.load/op")).map_err(io("link"))?;
        symlink(&outside, root.0.join("r/linked")).map_err(io("link"))?;

        let at_name = Prefix::folder("w/.load/op/")?;
        assert!(matches!(
            scratch.create(&at_name).await,
            Err(StorageError::AlreadyExists { .. })
        ));
        assert!(matches!(
            scratch.remove(&at_name).await,
            Err(StorageError::Io { .. })
        ));
        let on_the_way = Prefix::folder("linked/op/")?;
        assert!(matches!(
            scratch.create(&on_the_way).await,
            Err(StorageError::Io { .. })
        ));
        assert!(matches!(
            scratch.names(&Prefix::folder("linked/")?).await,
            Err(StorageError::Io { .. })
        ));
        assert_eq!(
            std::fs::read(outside.join("file")).map_err(io("theirs"))?,
            b"theirs"
        );
        assert!(
            !outside.join("op").exists(),
            "nothing made through the link"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_scratch_folder_needs_a_folder_above_it() -> Result<(), StorageError> {
        let root = Root::new()?;
        let scratch = ScratchFolders::new(&root.0);
        for wrong in [Prefix::folder("op/")?, Prefix::key("w/op")?] {
            assert!(matches!(
                scratch.create(&wrong).await,
                Err(StorageError::WrongShape { .. })
            ));
            assert!(matches!(
                scratch.remove(&wrong).await,
                Err(StorageError::WrongShape { .. })
            ));
        }
        assert!(matches!(
            scratch.names(&Prefix::key("w")?).await,
            Err(StorageError::WrongShape { .. })
        ));
        Ok(())
    }

    #[test]
    fn a_full_disk_is_told_from_another_failure() {
        for (raw, full) in [
            (Errno::NOSPC, true),
            (Errno::DQUOT, true),
            (Errno::IO, false),
        ] {
            assert_eq!(Scratch::is_full(&errno("k")(raw)), full, "{raw:?}");
        }
    }
}
