// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The member's private key under `compute.local_users` (HQ1-2 4b): the `krishiv-launch key` call writes it as
//! the member's user, mode `0600`, into the member's own directory.
//!
//! **Why not the identity directory.** The engine refuses a private key that group or others may read
//! (`krishiv-session` `secret_ref::check_private`: any `0o077` bit), and the identity directory's files are
//! `platformd`'s, mode `0644`, readable by the member only through its directory's named entry. A `0600` file of
//! `platformd`'s the member cannot read, and `platformd` cannot give a file to another user (no `CAP_CHOWN`), so
//! the key is written by the helper as the member's user: the file is the member's own, `0600`, in the member's
//! directory, which is the only directory the member's user may write.
//!
//! **The write.** The directory is opened without following a link, every step after that is relative to its
//! descriptor, and the key goes to a fixed temporary name ([`TEMP`]) made with `O_EXCL | O_NOFOLLOW`, mode `0600`
//! set explicitly, synced, then renamed over [`NAME`] (a `rename` replaces a link planted there, it never follows
//! it), then the directory is synced. A temporary file left by a helper ended at its bound is removed first (an
//! `unlink` removes a link, never its target). The member's own code can plant or remove files in its directory,
//! but the helper only ever writes as the member's user, so the most it can do is make its own key fail to load.

use std::io::{self, Read, Write as _};
use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::fs::{AtFlags, Mode, OFlags};
use rustix::io::Errno;

/// The key's name in the member's directory.
pub const NAME: &str = "key.pem";

/// The temporary name the key is written under before its `rename`.
pub const TEMP: &str = ".key.pem.new";

/// The most bytes of a key the helper reads (a PEM key is a few KiB; the bound keeps a stuck writer finite).
pub const MAX_BYTES: u64 = 64 * 1024;

/// Reads the key from `input`, at most [`MAX_BYTES`].
///
/// # Errors
/// The read fails, or the key is longer than [`MAX_BYTES`] or empty.
pub fn read_key(input: impl Read) -> io::Result<Vec<u8>> {
    let mut pem = Vec::new();
    input.take(MAX_BYTES + 1).read_to_end(&mut pem)?;
    if u64::try_from(pem.len()).map_or(true, |n| n > MAX_BYTES) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the key is longer than {MAX_BYTES} bytes"),
        ));
    }
    if pem.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the key is empty",
        ));
    }
    Ok(pem)
}

/// Writes `pem` as `<dir>/key.pem`, mode `0600`, by the steps of the module doc.
///
/// # Errors
/// `dir` is a link or not a directory, or a step fails.
pub fn write(dir: &Path, pem: &[u8]) -> io::Result<()> {
    let dirfd: OwnedFd = rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    match rustix::fs::unlinkat(&dirfd, TEMP, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => {}
        Err(e) => return Err(e.into()),
    }
    let file: OwnedFd = rustix::fs::openat(
        &dirfd,
        TEMP,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )?;
    // The umask can only clear bits; set the mode explicitly so it is exactly `0600`.
    rustix::fs::fchmod(&file, Mode::from_raw_mode(0o600))?;
    let mut file = std::fs::File::from(file);
    let written = file.write_all(pem).and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = written {
        let _ = rustix::fs::unlinkat(&dirfd, TEMP, AtFlags::empty());
        return Err(e);
    }
    if let Err(e) = rustix::fs::renameat(&dirfd, TEMP, &dirfd, NAME) {
        // A non-empty directory planted at the name refuses the rename: leave no temporary key behind.
        let _ = rustix::fs::unlinkat(&dirfd, TEMP, AtFlags::empty());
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
            .prefix("krishiv-member-key-")
            .tempdir()
    }

    #[test]
    fn the_key_is_written_0600_and_replaced_whole() -> TestResult {
        let held = scratch()?;
        let dir = held.path().to_path_buf();
        write(&dir, b"KEY one")?;
        assert_eq!(fs::read(dir.join(NAME))?, b"KEY one");
        assert_eq!(
            fs::metadata(dir.join(NAME))?.permissions().mode() & 0o7777,
            0o600
        );
        write(&dir, b"KEY two")?;
        assert_eq!(fs::read(dir.join(NAME))?, b"KEY two");
        assert!(!dir.join(TEMP).exists());
        Ok(())
    }

    #[test]
    fn a_planted_link_is_replaced_never_followed_and_a_left_temp_is_removed() -> TestResult {
        let held = scratch()?;
        let dir = held.path().to_path_buf();
        let target = dir.join("elsewhere");
        fs::write(&target, b"not the member's")?;
        std::os::unix::fs::symlink(&target, dir.join(NAME))?;
        std::os::unix::fs::symlink(&target, dir.join(TEMP))?;
        write(&dir, b"KEY one")?;
        assert_eq!(fs::read(&target)?, b"not the member's");
        assert!(fs::symlink_metadata(dir.join(NAME))?.is_file());
        assert_eq!(fs::read(dir.join(NAME))?, b"KEY one");
        Ok(())
    }

    #[test]
    fn a_refused_rename_leaves_no_temporary_key() -> TestResult {
        let held = scratch()?;
        let dir = held.path().to_path_buf();
        fs::create_dir(dir.join(NAME))?;
        fs::write(dir.join(NAME).join("planted"), b"x")?;
        assert!(write(&dir, b"KEY one").is_err());
        assert!(fs::symlink_metadata(dir.join(TEMP)).is_err());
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
        assert!(write(&link, b"KEY").is_err());
        assert!(!real.join(NAME).exists());
        Ok(())
    }

    #[test]
    fn a_key_over_the_bound_or_empty_is_refused() {
        let big = vec![b'k'; usize::try_from(MAX_BYTES).unwrap_or(usize::MAX) + 1];
        assert!(read_key(&big[..]).is_err());
        assert!(read_key(&b""[..]).is_err());
        assert!(matches!(read_key(&b"KEY"[..]).as_deref(), Ok(b"KEY")));
    }
}
