// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The file root: the install's root key in a file only `platformd` can read.
//!
//! The file holds one line, `krishiv-root-key v1 <id> <base64 of 32 bytes>`. Its ref is `file:<id>`. Several files
//! may be configured during a root rotation; one is current. A file whose mode or owner lets anyone else read or
//! change it is refused, with the mode and the rule in the message.

use std::fmt;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use krishiv_platform_ext::{Key32, RootKey, RootKeyError, RootKeyRef, Wrapped};
use rustix::fs::{Mode, OFlags};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::envelope::{self, Encrypted};
use crate::seal::{NONCE_LEN, WRAPPED_KEY_LEN};

const MAGIC: &str = "krishiv-root-key";
const FILE_VERSION: &str = "v1";
const ID_PREFIX: &str = "rk_";
const ID_CHARS: usize = 10;
const ALPHABET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
/// Longer than any well-formed file; the rest of a larger one is not read.
const MAX_FILE_LEN: u64 = 1024;

/// The first byte of a wrapped organization key (an on-disk format: a reader of format N reads N-1).
const WRAPPED_FORMAT: u8 = 1;

/// Why a root key file was not written or not accepted. No variant holds a byte of the key.
#[derive(Debug, thiserror::Error)]
pub enum RootFileError {
    /// The file could not be opened, read or written.
    #[error("root key file {path}: {source}", path = path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// The system's error.
        source: std::io::Error,
    },
    /// Its type, mode or owner is not accepted.
    #[error("root key file {path}: {reason}", path = path.display())]
    Permissions {
        /// The file.
        path: PathBuf,
        /// What it is, and the rule.
        reason: String,
    },
    /// Its content is not one `krishiv-root-key v1` line.
    #[error("root key file {path}: not one line `krishiv-root-key v1 <id> <key>`", path = path.display())]
    Format {
        /// The file.
        path: PathBuf,
    },
    /// Two configured files carry the same id.
    #[error("two root key files have the id {0}")]
    DuplicateId(String),
    /// The operating system's random source failed.
    #[error("the operating system's random source failed")]
    Random,
}

struct FileKey {
    key_ref: RootKeyRef,
    key: Key32,
}

/// The root keys read from files. `Debug` shows their refs only.
pub struct FileRoot {
    current: FileKey,
    others: Vec<FileKey>,
}

impl fmt::Debug for FileRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileRoot")
            .field("current", &self.current.key_ref.as_str())
            .field(
                "others",
                &self
                    .others
                    .iter()
                    .map(|k| k.key_ref.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl FileRoot {
    /// Reads the current key's file, and the files of older keys that organization keys may still be wrapped under.
    ///
    /// # Errors
    /// [`RootFileError`] when a file is missing, readable by others, of another format, or listed twice.
    pub fn open(current: &Path, others: &[PathBuf]) -> Result<Self, RootFileError> {
        let current = read_key(current)?;
        let others = others
            .iter()
            .map(|p| read_key(p))
            .collect::<Result<Vec<_>, _>>()?;
        let mut refs: Vec<&str> = std::iter::once(&current)
            .chain(&others)
            .map(|k| k.key_ref.as_str())
            .collect();
        refs.sort_unstable();
        if let Some(pair) = refs.windows(2).find(|w| w[0] == w[1]) {
            return Err(RootFileError::DuplicateId(pair[0].to_owned()));
        }
        Ok(Self { current, others })
    }

    /// The refs of every configured key, the current one first.
    pub fn refs(&self) -> impl Iterator<Item = &RootKeyRef> {
        std::iter::once(&self.current)
            .chain(&self.others)
            .map(|k| &k.key_ref)
    }

    fn key(&self, key_ref: &RootKeyRef) -> Option<&Key32> {
        std::iter::once(&self.current)
            .chain(&self.others)
            .find(|k| k.key_ref.as_str() == key_ref.as_str())
            .map(|k| &k.key)
    }
}

fn not_opened(key_ref: &RootKeyRef) -> RootKeyError {
    RootKeyError::NotOpened {
        key_ref: key_ref.as_str().to_owned(),
    }
}

impl RootKey for FileRoot {
    fn current(&self, _organization: Uuid) -> RootKeyRef {
        self.current.key_ref.clone()
    }

    async fn wrap(
        &self,
        key_ref: &RootKeyRef,
        aad: &[u8],
        key: &Key32,
    ) -> Result<Wrapped, RootKeyError> {
        let root = self.key(key_ref).ok_or_else(|| not_opened(key_ref))?;
        let Encrypted { nonce, ct } =
            envelope::encrypt(root, aad, key.expose()).map_err(|e| RootKeyError::Unavailable {
                key_ref: key_ref.as_str().to_owned(),
                reason: e.to_string(),
            })?;
        let mut out = Vec::with_capacity(1 + NONCE_LEN + ct.len());
        out.push(WRAPPED_FORMAT);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(Wrapped::new(out))
    }

    /// A ref no configured file has is `NotOpened`: this root cannot open that key.
    async fn unwrap(
        &self,
        key_ref: &RootKeyRef,
        aad: &[u8],
        wrapped: &Wrapped,
    ) -> Result<Key32, RootKeyError> {
        self.key(key_ref)
            .and_then(|root| unwrap_with(root, aad, wrapped.as_bytes()))
            .ok_or_else(|| not_opened(key_ref))
    }
}

fn unwrap_with(root: &Key32, aad: &[u8], bytes: &[u8]) -> Option<Key32> {
    let (&format, rest) = bytes.split_first()?;
    let (nonce, ct) = rest.split_first_chunk::<NONCE_LEN>()?;
    if format != WRAPPED_FORMAT || ct.len() != WRAPPED_KEY_LEN {
        return None;
    }
    let key = envelope::decrypt(root, nonce, aad, ct.to_vec())?;
    Key32::from_slice(&key)
}

/// Writes a new root key to `path`, which must not exist, with mode 0400 from the start. Returns its ref.
///
/// # Errors
/// [`RootFileError`] when the file exists or cannot be written.
pub fn create_root_key_file(path: &Path) -> Result<RootKeyRef, RootFileError> {
    let io = |source| RootFileError::Io {
        path: path.to_owned(),
        source,
    };
    let id = random_id()?;
    let key_ref = parse_id(&id).ok_or(RootFileError::Random)?;
    let key = envelope::random_key().map_err(|_| RootFileError::Random)?;
    let mut line = Zeroizing::new(String::with_capacity(128));
    line.push_str(MAGIC);
    line.push(' ');
    line.push_str(FILE_VERSION);
    line.push(' ');
    line.push_str(&id);
    line.push(' ');
    STANDARD.encode_string(key.expose(), &mut line);
    line.push('\n');

    let fd = rustix::fs::open(
        path,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::RUSR,
    )
    .map_err(|e| io(e.into()))?;
    let mut file = std::fs::File::from(fd);
    let written = file
        .write_all(line.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| sync_parent(path));
    if let Err(source) = written {
        // This call created the file (`O_EXCL`), so a half-written one is its own to take away.
        let _ = std::fs::remove_file(path);
        return Err(io(source));
    }
    Ok(key_ref)
}

fn sync_parent(path: &Path) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::File::open(parent)?.sync_all()
}

fn random_id() -> Result<String, RootFileError> {
    let mut id = String::from(ID_PREFIX);
    while id.len() < ID_PREFIX.len() + ID_CHARS {
        let mut byte = [0_u8; 1];
        getrandom::fill(&mut byte).map_err(|_| RootFileError::Random)?;
        // 248 is the largest multiple of 62 in a byte: dropping the rest keeps every character equally likely.
        if byte[0] < 248 {
            id.push(char::from(ALPHABET[usize::from(byte[0]) % ALPHABET.len()]));
        }
    }
    Ok(id)
}

fn parse_id(id: &str) -> Option<RootKeyRef> {
    let chars = id.strip_prefix(ID_PREFIX)?;
    let ok = chars.len() == ID_CHARS && chars.bytes().all(|b| b.is_ascii_alphanumeric());
    ok.then(|| RootKeyRef::parse(&format!("file:{id}")))?
}

fn read_key(path: &Path) -> Result<FileKey, RootFileError> {
    let io = |source| RootFileError::Io {
        path: path.to_owned(),
        source,
    };
    // Symlinks are followed (a mounted Kubernetes secret is one); the checks below are on the opened descriptor, so
    // the file checked is the file read. `NONBLOCK` keeps a named pipe from holding the start.
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY,
        Mode::empty(),
    )
    .map_err(|e| io(e.into()))?;
    let file = std::fs::File::from(fd);
    let meta = file.metadata().map_err(io)?;
    let refused = |reason| RootFileError::Permissions {
        path: path.to_owned(),
        reason,
    };
    if !meta.is_file() {
        return Err(refused("not a regular file".to_owned()));
    }
    let mut groups: Vec<u32> = rustix::process::getgroups()
        .map_err(|e| io(e.into()))?
        .iter()
        .map(|g| g.as_raw())
        .collect();
    groups.push(rustix::process::getegid().as_raw());
    let access = Access {
        mode: meta.mode() & 0o7777,
        uid: meta.uid(),
        gid: meta.gid(),
    };
    check_access(&access, rustix::process::geteuid().as_raw(), &groups).map_err(refused)?;

    let mut text = Zeroizing::new(Vec::with_capacity(1024 + 1));
    file.take(MAX_FILE_LEN).read_to_end(&mut text).map_err(io)?;
    parse_line(&text).ok_or_else(|| RootFileError::Format {
        path: path.to_owned(),
    })
}

fn parse_line(text: &[u8]) -> Option<FileKey> {
    let text = std::str::from_utf8(text).ok()?;
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.contains('\n') {
        return None;
    }
    let mut fields = line.split(' ');
    let (magic, version, id, key) = (
        fields.next()?,
        fields.next()?,
        fields.next()?,
        fields.next()?,
    );
    if magic != MAGIC || version != FILE_VERSION || fields.next().is_some() {
        return None;
    }
    let mut bytes = Zeroizing::new(Vec::with_capacity(key.len()));
    STANDARD.decode_vec(key, &mut bytes).ok()?;
    Some(FileKey {
        key_ref: parse_id(id)?,
        key: Key32::from_slice(&bytes)?,
    })
}

struct Access {
    mode: u32,
    uid: u32,
    gid: u32,
}

/// The accepted modes: 0400 and 0600, and 0440 and 0640 when the file's group is one of the process's. The owner is
/// the process's user or root (a mounted secret is root's, readable through the group).
fn check_access(file: &Access, euid: u32, groups: &[u32]) -> Result<(), String> {
    let mode = file.mode;
    if file.uid != euid && file.uid != 0 {
        return Err(format!(
            "owned by user {}: the owner must be user {euid} (the one platformd runs as) or root",
            file.uid
        ));
    }
    match mode {
        0o400 | 0o600 => Ok(()),
        0o440 | 0o640 if groups.contains(&file.gid) => Ok(()),
        0o440 | 0o640 => Err(format!(
            "mode {mode:04o} lets group {} read it, and platformd is not in that group: use 0400",
            file.gid
        )),
        _ => Err(format!(
            "mode {mode:04o}: must be 0400 or 0600, or 0440 or 0640 with a group platformd is in"
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use krishiv_platform_ext_tests::root_key_suite;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[tokio::test]
    async fn the_file_root_passes_the_root_key_suite() -> TestResult {
        // The files are made and read on a blocking thread, as `FileRoot::open` asks of its callers in a runtime.
        let (root, old) = tokio::task::spawn_blocking(two_roots).await??;
        root_key_suite(&root, Uuid::from_u128(7), Some(&old)).await?;
        let unknown = RootKeyRef::parse("file:rk_0000000000").ok_or("ref")?;
        root_key_suite(&root, Uuid::from_u128(7), Some(&unknown)).await?;
        assert_eq!(root.refs().count(), 2);
        Ok(())
    }

    /// A root over two new files, and the second one's reference.
    fn two_roots() -> Result<(FileRoot, RootKeyRef), RootFileError> {
        let dir = tempfile::tempdir().map_err(|source| RootFileError::Io {
            path: std::env::temp_dir(),
            source,
        })?;
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        create_root_key_file(&a)?;
        let old = create_root_key_file(&b)?;
        Ok((FileRoot::open(&a, std::slice::from_ref(&b))?, old))
    }

    #[test]
    fn one_file_twice_is_refused() -> TestResult {
        let dir = tempfile::tempdir()?;
        let a = dir.path().join("a");
        create_root_key_file(&a)?;
        assert!(matches!(
            FileRoot::open(&a, std::slice::from_ref(&a)),
            Err(RootFileError::DuplicateId(_))
        ));
        Ok(())
    }

    #[test]
    fn a_new_file_is_0400_and_is_never_written_over() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("root");
        create_root_key_file(&path)?;
        let before = std::fs::read(&path)?;
        assert_eq!(std::fs::metadata(&path)?.mode() & 0o7777, 0o400);
        assert!(create_root_key_file(&path).is_err());
        assert_eq!(std::fs::read(&path)?, before);
        Ok(())
    }

    #[test]
    fn modes_and_owners() {
        let check = |mode, uid, gid| check_access(&Access { mode, uid, gid }, 1000, &[1000, 27]);
        for mode in 0..=0o7777 {
            let accepted = matches!(mode, 0o400 | 0o600 | 0o440 | 0o640);
            assert_eq!(check(mode, 1000, 27).is_ok(), accepted, "{mode:04o}");
            let owner_only = matches!(mode, 0o400 | 0o600);
            assert_eq!(check(mode, 1000, 99).is_ok(), owner_only, "{mode:04o}");
        }
        assert!(check(0o440, 0, 1000).is_ok(), "root's, through the group");
        assert!(check(0o400, 1001, 1000).is_err(), "another user's");
    }

    #[test]
    fn a_file_others_can_read_is_refused_through_a_symlink_too() -> TestResult {
        let dir = tempfile::tempdir()?;
        let (path, link) = (dir.path().join("root"), dir.path().join("link"));
        create_root_key_file(&path)?;
        std::os::unix::fs::symlink(&path, &link)?;
        FileRoot::open(&link, &[])?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444))?;
        let Err(e) = FileRoot::open(&link, &[]) else {
            return Err("0444 was accepted".into());
        };
        assert!(e.to_string().contains("mode 0444"), "{e}");
        assert!(FileRoot::open(dir.path(), &[]).is_err(), "a directory");
        Ok(())
    }

    #[test]
    fn only_one_well_formed_line_is_read() {
        let key = STANDARD.encode([7; 32]);
        let good = format!("krishiv-root-key v1 rk_abcDEF0123 {key}");
        assert!(parse_line(good.as_bytes()).is_some());
        assert!(parse_line(format!("{good}\n").as_bytes()).is_some());
        for bad in [
            String::new(),
            format!("{good}\n\n"),
            format!("{good} more"),
            good.replace("v1", "v2"),
            good.replace("rk_", "rx_"),
            good.replace("0123", "012"),
            good.replace("0123", "01:3"),
            format!(
                "krishiv-root-key v1 rk_abcDEF0123 {}",
                STANDARD.encode([7; 31])
            ),
        ] {
            assert!(parse_line(bad.as_bytes()).is_none(), "{bad}");
        }
    }

    #[test]
    fn debug_shows_refs_only() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("root");
        let key_ref = create_root_key_file(&path)?;
        let shown = format!("{:?}", FileRoot::open(&path, &[])?);
        assert_eq!(
            shown,
            format!(
                "FileRoot {{ current: \"{}\", others: [] }}",
                key_ref.as_str()
            )
        );
        Ok(())
    }
}
