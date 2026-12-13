// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The two files of a member that must be its own user's under `compute.local_users` (`computes.md` §6.8): the
//! private key ([`OwnFile::Key`], HQ1-2 4b) and the resource-group file ([`OwnFile::Groups`], K2.1). The
//! `krishiv-launch` calls `key` and `groups` write them as the member's user, mode `0600`, into the member's own
//! directory.
//!
//! **Why not the identity directory.** The engine refuses a private key that group or others may read
//! (`krishiv-session` `secret_ref::check_private`: any `0o077` bit), and it replaces its group file only when the
//! file is its own user's and it may write the directory. The identity directory's files are `platformd`'s, mode
//! `0644`, readable by the member only through its directory's named entry. A `0600` file of `platformd`'s the
//! member cannot read, and `platformd` cannot give a file to another user (no `CAP_CHOWN`), so the helper writes
//! both as the member's user, in the only directory that user may write.
//!
//! **The write.** The directory is opened without following a link, every step after that is relative to its
//! descriptor, and the content goes to a fixed temporary name ([`OwnFile::temp`]) made with `O_EXCL | O_NOFOLLOW`,
//! mode `0600` set explicitly, synced, then renamed over [`OwnFile::name`] (a `rename` replaces a link planted
//! there, it never follows it), then the directory is synced. A temporary file left by a helper ended at its bound
//! is removed first (an `unlink` removes a link, never its target). The member's own code can plant or remove files
//! in its directory, but the helper only ever writes as the member's user, so the most it can do is spoil its own
//! files: the key then fails to load, and the group file is only the first value (the compute's pass compares what
//! the running engine holds).

use std::io::{self, Read, Write as _};
use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::fs::{AtFlags, Mode, OFlags};
use rustix::io::Errno;

/// The most bytes of a file the helper reads (a PEM key is a few KiB, a group file less; the bound keeps a stuck
/// writer finite).
pub const MAX_BYTES: u64 = 64 * 1024;

/// A file of the member's own. The names are fixed, so a call of the helper writes nothing but one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnFile {
    /// The private key, `key.pem`.
    Key,
    /// The resource-group file, `resource-groups.json`.
    Groups,
}

impl OwnFile {
    /// Every file.
    pub const ALL: [Self; 2] = [Self::Key, Self::Groups];

    /// Its name in the member's directory.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Key => "key.pem",
            Self::Groups => "resource-groups.json",
        }
    }

    /// The temporary name it is written under before its `rename`.
    #[must_use]
    pub const fn temp(self) -> &'static str {
        match self {
            Self::Key => ".key.pem.new",
            Self::Groups => ".resource-groups.json.new",
        }
    }

    /// The helper's subcommand that writes it.
    #[must_use]
    pub const fn call(self) -> &'static str {
        match self {
            Self::Key => "key",
            Self::Groups => "groups",
        }
    }
}

/// Reads a file from `input`, at most [`MAX_BYTES`].
///
/// # Errors
/// The read fails, or the content is longer than [`MAX_BYTES`] or empty.
pub fn read(input: impl Read) -> io::Result<Vec<u8>> {
    let mut content = Vec::new();
    input.take(MAX_BYTES + 1).read_to_end(&mut content)?;
    if u64::try_from(content.len()).map_or(true, |n| n > MAX_BYTES) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the content is longer than {MAX_BYTES} bytes"),
        ));
    }
    if content.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the content is empty",
        ));
    }
    Ok(content)
}

/// Writes `content` as the member's `file` in `dir`, mode `0600`, by the steps of the module doc.
///
/// # Errors
/// `dir` is a link or not a directory, or a step fails.
pub fn write(dir: &Path, file: OwnFile, content: &[u8]) -> io::Result<()> {
    let (name, temp) = (file.name(), file.temp());
    let dirfd: OwnedFd = rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    match rustix::fs::unlinkat(&dirfd, temp, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => {}
        Err(e) => return Err(e.into()),
    }
    let file: OwnedFd = rustix::fs::openat(
        &dirfd,
        temp,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )?;
    // The umask can only clear bits; set the mode explicitly so it is exactly `0600`.
    rustix::fs::fchmod(&file, Mode::from_raw_mode(0o600))?;
    let mut file = std::fs::File::from(file);
    let written = file.write_all(content).and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = written {
        let _ = rustix::fs::unlinkat(&dirfd, temp, AtFlags::empty());
        return Err(e);
    }
    if let Err(e) = rustix::fs::renameat(&dirfd, temp, &dirfd, name) {
        // A non-empty directory planted at the name refuses the rename: leave no temporary file behind.
        let _ = rustix::fs::unlinkat(&dirfd, temp, AtFlags::empty());
        return Err(e.into());
    }
    rustix::fs::fsync(&dirfd)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// A fresh directory of this user only (tempfile's exclusive, unique `mkdir`, mode `0700`), removed when the
    /// guard drops, also when a test returns early.
    fn scratch() -> io::Result<tempfile::TempDir> {
        tempfile::Builder::new()
            .prefix("krishiv-own-file-")
            .tempdir()
    }

    #[test]
    fn a_file_is_written_0600_and_replaced_whole() -> TestResult {
        let held = scratch()?;
        let dir = held.path().to_path_buf();
        write(&dir, OwnFile::Key, b"KEY one")?;
        assert_eq!(fs::read(dir.join(OwnFile::Key.name()))?, b"KEY one");
        assert_eq!(
            fs::metadata(dir.join(OwnFile::Key.name()))?
                .permissions()
                .mode()
                & 0o7777,
            0o600
        );
        write(&dir, OwnFile::Key, b"KEY two")?;
        assert_eq!(fs::read(dir.join(OwnFile::Key.name()))?, b"KEY two");
        assert!(!dir.join(OwnFile::Key.temp()).exists());
        Ok(())
    }

    #[test]
    fn each_file_goes_to_its_own_name() -> TestResult {
        let held = scratch()?;
        let dir = held.path();
        for file in OwnFile::ALL {
            write(dir, file, file.call().as_bytes())?;
        }
        assert_eq!(fs::read(dir.join("key.pem"))?, b"key");
        assert_eq!(fs::read(dir.join("resource-groups.json"))?, b"groups");
        assert_eq!(fs::read_dir(dir)?.count(), 2);
        Ok(())
    }

    #[test]
    fn a_planted_link_is_replaced_never_followed_and_a_left_temp_is_removed() -> TestResult {
        let held = scratch()?;
        let dir = held.path().to_path_buf();
        let target = dir.join("elsewhere");
        fs::write(&target, b"not the member's")?;
        std::os::unix::fs::symlink(&target, dir.join(OwnFile::Key.name()))?;
        std::os::unix::fs::symlink(&target, dir.join(OwnFile::Key.temp()))?;
        write(&dir, OwnFile::Key, b"KEY one")?;
        assert_eq!(fs::read(&target)?, b"not the member's");
        assert!(fs::symlink_metadata(dir.join(OwnFile::Key.name()))?.is_file());
        assert_eq!(fs::read(dir.join(OwnFile::Key.name()))?, b"KEY one");
        Ok(())
    }

    #[test]
    fn a_refused_rename_leaves_no_temporary_file() -> TestResult {
        let held = scratch()?;
        let dir = held.path().to_path_buf();
        fs::create_dir(dir.join(OwnFile::Key.name()))?;
        fs::write(dir.join(OwnFile::Key.name()).join("planted"), b"x")?;
        assert!(write(&dir, OwnFile::Key, b"KEY one").is_err());
        assert!(fs::symlink_metadata(dir.join(OwnFile::Key.temp())).is_err());
        Ok(())
    }

    #[test]
    fn a_directory_that_is_a_link_is_refused() -> TestResult {
        let held = scratch()?;
        let dir = held.path().to_path_buf();
        let real = dir.join("real");
        fs::create_dir(&real)?;
        let link = dir.join("link");
        std::os::unix::fs::symlink(&real, &link)?;
        assert!(write(&link, OwnFile::Key, b"KEY").is_err());
        assert!(!real.join(OwnFile::Key.name()).exists());
        Ok(())
    }

    #[test]
    fn a_file_over_the_bound_or_empty_is_refused() {
        let big = vec![b'k'; usize::try_from(MAX_BYTES).unwrap_or(usize::MAX) + 1];
        assert!(read(&big[..]).is_err());
        assert!(read(&b""[..]).is_err());
        assert!(matches!(read(&b"KEY"[..]).as_deref(), Ok(b"KEY")));
    }
}
