// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `krishiv-operator stage`: the init container that copies the engine's Secret files into memory volumes at mode
//! `0400`. The engine refuses a `file:` secret that group or others may read, and a Secret volume of a non-root Pod
//! is `root`'s, readable through `fsGroup` only. The copies belong to the uid the engine runs as, since this
//! container runs as it too.
//!
//! The trust material is copied once, when the Pod starts: a rewritten Secret does not reach the engine, so a trust
//! rotation restarts the Pod. The member token lives ten minutes and is rewritten at half that life, so a sidecar
//! (`stage --renew`) copies it again every [`RENEW_EVERY`]. Each copy is written beside its target and renamed over
//! it: the engine reads the old file or the new one, never none or a part.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::pod::paths;

/// The most bytes of one file: the API server's limit on a whole Secret.
pub const MAX_FILE_BYTES: u64 = 1 << 20;

/// How often the sidecar copies the member token again. With the kubelet's own delay in updating a Secret mount it
/// stays far inside the half life the token has left when it is rewritten.
pub const RENEW_EVERY: Duration = Duration::from_secs(10);

/// The resource groups document's file name, in the settings ConfigMap mount and in the `groups` volume.
pub const GROUPS_FILE: &str = "resource-groups.json";

/// The `(Secret mount, memory volume)` directories of the sidecar.
pub const RENEW_DIR: (&str, &str) = (paths::MEMBER_TOKEN_SOURCE, paths::MEMBER_TOKEN);

/// The `(Secret mount, memory volume)` directories of the stage container.
pub const DIRS: [(&str, &str); 2] = [(paths::IDENTITY_SOURCE, paths::IDENTITY), RENEW_DIR];

/// Why a directory was not staged. No variant holds any byte of a file.
#[derive(Debug, thiserror::Error)]
pub enum StageError {
    /// A file or directory could not be read or written.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file or directory.
        path: PathBuf,
        /// The system's error.
        source: io::Error,
    },
    /// A file longer than [`MAX_FILE_BYTES`].
    #[error("{}: longer than {MAX_FILE_BYTES} bytes", .0.display())]
    TooLong(PathBuf),
    /// The Secret mount holds no file.
    #[error("{}: no file to stage", .0.display())]
    Empty(PathBuf),
}

/// Copies every file of the Secret mount `from` into `to`, each mode `0400`.
///
/// A Secret mount holds its files in `..data`, a link the kubelet swaps as one when the Secret changes: it is
/// resolved once, so a certificate and its key are always of the same version. A directory without it is read
/// itself.
///
/// # Errors
/// [`StageError`]: a file that cannot be read or written, one too long, or a mount without files.
pub fn stage(from: &Path, to: &Path) -> Result<(), StageError> {
    let io_at = |path: &Path| {
        let path = path.to_path_buf();
        move |source| StageError::Io { path, source }
    };
    let data = from.join("..data");
    let dir = match fs::canonicalize(&data) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => from.to_path_buf(),
        Err(e) => return Err(io_at(&data)(e)),
    };
    let mut staged = 0_usize;
    for entry in fs::read_dir(&dir).map_err(io_at(&dir))? {
        let entry = entry.map_err(io_at(&dir))?;
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b"..") {
            continue;
        }
        let source = entry.path();
        if !fs::metadata(&source).map_err(io_at(&source))?.is_file() {
            continue;
        }
        let mut bytes = Vec::new();
        fs::File::open(&source)
            .and_then(|f| f.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes))
            .map_err(io_at(&source))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(StageError::TooLong(source));
        }
        let target = to.join(&name);
        staged += 1;
        if fs::read(&target).is_ok_and(|old| old == bytes) {
            continue;
        }
        // A Secret's key cannot start with `..`, so this name is no other file's.
        let mut next = std::ffi::OsString::from("..next.");
        next.push(&name);
        let next = to.join(next);
        // One left by a run that was killed is read-only, so it is removed rather than rewritten.
        match fs::remove_file(&next) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io_at(&next)(e)),
            _ => {}
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o400)
            .open(&next)
            .and_then(|mut f| f.write_all(&bytes))
            .map_err(io_at(&next))?;
        fs::rename(&next, &target).map_err(io_at(&target))?;
    }
    if staged == 0 {
        return Err(StageError::Empty(from.to_path_buf()));
    }
    Ok(())
}

/// Copies the resource groups document from the settings ConfigMap mount `from` into `to`, mode `0600`, when the
/// ConfigMap has one and `to` has none yet. The engine replaces the file at runtime, so a file that is already there
/// (a restarted init container) is never overwritten. Returns whether it copied.
///
/// # Errors
/// [`StageError`]: the document cannot be read or written, or is longer than [`MAX_FILE_BYTES`].
pub fn stage_groups(from: &Path, to: &Path) -> Result<bool, StageError> {
    let io_at = |path: &Path| {
        let path = path.to_path_buf();
        move |source| StageError::Io { path, source }
    };
    let source = from.join(GROUPS_FILE);
    let mut bytes = Vec::new();
    match fs::File::open(&source) {
        Ok(f) => f
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(io_at(&source))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(io_at(&source)(e)),
    };
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(StageError::TooLong(source));
    }
    let target = to.join(GROUPS_FILE);
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&target)
    {
        Ok(mut f) => f.write_all(&bytes).map_err(io_at(&target))?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(io_at(&target)(e)),
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    type Res = Result<(), Box<dyn std::error::Error>>;

    /// A directory laid out as the kubelet mounts a Secret.
    fn secret_mount(files: &[(&str, &str)]) -> Result<tempfile::TempDir, io::Error> {
        let dir = tempfile::tempdir()?;
        let version = dir.path().join("..2026_12_18");
        fs::create_dir(&version)?;
        symlink("..2026_12_18", dir.path().join("..data"))?;
        for (name, body) in files {
            fs::write(version.join(name), body)?;
            symlink(Path::new("..data").join(name), dir.path().join(name))?;
        }
        Ok(dir)
    }

    fn listed(dir: &Path) -> Result<Vec<String>, io::Error> {
        let mut names = fs::read_dir(dir)?
            .map(|e| Ok(e?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<Vec<_>, io::Error>>()?;
        names.sort();
        Ok(names)
    }

    #[test]
    fn the_groups_document_is_copied_once_at_0600_and_a_replaced_file_stays() -> Res {
        let from = secret_mount(&[(GROUPS_FILE, "{\"a\":1}")])?;
        let to = tempfile::tempdir()?;
        assert!(stage_groups(from.path(), to.path())?);
        let path = to.path().join(GROUPS_FILE);
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(&path)?, "{\"a\":1}");
        // The engine replaces it; a second run of the init container leaves its file alone.
        fs::write(&path, "replaced")?;
        assert!(!stage_groups(from.path(), to.path())?);
        assert_eq!(fs::read_to_string(&path)?, "replaced");
        // Without a document nothing is written.
        let none = secret_mount(&[("engine.conf", "x")])?;
        let empty = tempfile::tempdir()?;
        assert!(!stage_groups(none.path(), empty.path())?);
        assert!(listed(empty.path())?.is_empty());
        Ok(())
    }

    #[test]
    fn each_file_is_copied_as_a_file_only_its_owner_reads() -> Res {
        let from = secret_mount(&[("cert.pem", "c"), ("key.pem", "k")])?;
        let to = tempfile::tempdir()?;
        stage(from.path(), to.path())?;
        // A second run replaces the read-only copies.
        stage(from.path(), to.path())?;
        assert_eq!(listed(to.path())?, ["cert.pem", "key.pem"]);
        for (name, body) in [("cert.pem", "c"), ("key.pem", "k")] {
            let path = to.path().join(name);
            let meta = fs::symlink_metadata(&path)?;
            assert!(meta.is_file(), "{name}");
            assert_eq!(meta.permissions().mode() & 0o777, 0o400, "{name}");
            assert_eq!(fs::read_to_string(&path)?, body);
        }
        Ok(())
    }

    #[test]
    fn a_rewritten_secret_replaces_the_copy_whole() -> Res {
        let from = secret_mount(&[("token", "first")])?;
        let to = tempfile::tempdir()?;
        stage(from.path(), to.path())?;
        let mut held = fs::File::open(to.path().join("token"))?;
        // As the kubelet updates a mount: a new version, then `..data` renamed onto it.
        let version = from.path().join("..2026_12_19");
        fs::create_dir(&version)?;
        fs::write(version.join("token"), "second")?;
        symlink("..2026_12_19", from.path().join("..data_tmp"))?;
        fs::rename(from.path().join("..data_tmp"), from.path().join("..data"))?;
        stage(from.path(), to.path())?;
        assert_eq!(fs::read_to_string(to.path().join("token"))?, "second");
        assert_eq!(listed(to.path())?, ["token"]);
        // A reader that had the old file open still reads all of it: the copy was renamed over, not rewritten.
        let mut old = String::new();
        held.read_to_string(&mut old)?;
        assert_eq!(old, "first");
        Ok(())
    }

    #[test]
    fn a_directory_without_data_is_read_itself() -> Res {
        let from = tempfile::tempdir()?;
        fs::write(from.path().join("token"), "t")?;
        let to = tempfile::tempdir()?;
        stage(from.path(), to.path())?;
        assert_eq!(listed(to.path())?, ["token"]);
        Ok(())
    }

    #[test]
    fn an_empty_mount_and_a_file_too_long_are_refused() -> Res {
        let to = tempfile::tempdir()?;
        let empty = secret_mount(&[])?;
        assert!(matches!(
            stage(empty.path(), to.path()),
            Err(StageError::Empty(_))
        ));
        let long = "x".repeat(usize::try_from(MAX_FILE_BYTES)? + 1);
        let from = secret_mount(&[("token", &long)])?;
        assert!(matches!(
            stage(from.path(), to.path()),
            Err(StageError::TooLong(_))
        ));
        assert!(listed(to.path())?.is_empty());
        Ok(())
    }
}
