// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A secret by reference: an OIDC provider's `client_secret_ref` names where its client secret is, read at the call
//! that needs it.
//!
//! **The reference is a name in the organization's own namespace.** An organization's admin writes the reference,
//! and in the cloud that admin is a customer, so a reference can never reach the operator's environment or files:
//! `env:NAME` reads the variable `KRISHIV_PLATFORM_OIDC_SECRET_<org>_<NAME>` (`<org>` the organization's uuid in
//! 32 upper-case hex digits), and `file:NAME` reads `<dir>/<org>/<NAME>` under the directory the operator gave
//! [`EnvOrFile::with_files`] (`<org>` the uuid in its hyphenated form), without one trailing newline (`\n` or
//! `\r\n`). `NAME` is 1 to [`MAX_NAME_BYTES`] ASCII letters, digits and `_`. The file must be a regular file whose
//! canonical path stays in the organization's directory (a symlink out of it is refused). Any other text is
//! refused, at create and patch too ([`parse`]): there is no secrets store service yet, and a bare value is never
//! taken as the secret.
//!
//! [`SecretError`]'s text names the reference only once it parsed as one, and never the secret or the variable's
//! value: its reasons are fixed words.

use std::fmt;
use std::fs::OpenOptions;
use std::future::Future;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use krishiv_platform_types::{OrgId, PlatformId, Secret};

/// The longest secret read, in bytes.
pub const MAX_SECRET_BYTES: u64 = 64 * 1024;

/// The longest `NAME` of a reference, in bytes.
pub const MAX_NAME_BYTES: usize = 64;

/// The prefix of every variable an `env:` reference reads.
pub const ENV_PREFIX: &str = "KRISHIV_PLATFORM_OIDC_SECRET_";

/// Why a reference gave no secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecretError {
    /// The text is not an `env:NAME` or `file:NAME` reference. The text itself is not kept: a secret pasted in
    /// place of its reference is the commonest mistake.
    #[error(
        "not a secret reference: the forms are env:NAME and file:NAME, NAME 1 to 64 ASCII letters, digits or _"
    )]
    NotAReference,
    /// The reference names nothing that can be read, or an empty or overlong value.
    #[error("the secret {reference:?} cannot be read: {reason}")]
    Unreadable {
        /// The reference.
        reference: String,
        /// Why, a fixed word.
        reason: &'static str,
    },
}

/// A parsed reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reference<'a> {
    /// `env:NAME`.
    Env(&'a str),
    /// `file:NAME`.
    File(&'a str),
}

/// `reference` as an `env:NAME` or `file:NAME` reference.
///
/// # Errors
/// [`SecretError::NotAReference`] for any other text.
pub fn parse(reference: &str) -> Result<Reference<'_>, SecretError> {
    let (env, name) = if let Some(name) = reference.strip_prefix("env:") {
        (true, name)
    } else if let Some(name) = reference.strip_prefix("file:") {
        (false, name)
    } else {
        return Err(SecretError::NotAReference);
    };
    if name.is_empty()
        || name.len() > MAX_NAME_BYTES
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(SecretError::NotAReference);
    }
    Ok(if env {
        Reference::Env(name)
    } else {
        Reference::File(name)
    })
}

/// What a lookup answers.
pub type SecretFuture<'a> = Pin<Box<dyn Future<Output = Result<Secret, SecretError>> + Send + 'a>>;

/// Reads a secret by its reference, in an organization's namespace. Tests give one of their own.
pub trait SecretSource: Send + Sync + fmt::Debug {
    /// The secret `reference` names for organization `org`.
    fn read<'a>(&'a self, org: OrgId, reference: &'a str) -> SecretFuture<'a>;
}

/// The variable naming the operator's secrets directory for `file:` references ([`EnvOrFile::from_vars`]).
pub const SECRETS_DIR: &str = "KRISHIV_PLATFORM_OIDC_SECRETS_DIR";

/// `env:` and `file:` references, in this process's environment and the operator's secrets directory.
#[derive(Debug, Clone, Default)]
pub struct EnvOrFile {
    files: Option<PathBuf>,
}

impl EnvOrFile {
    /// `env:` references only; a `file:` reference is unreadable.
    #[must_use]
    pub fn env_only() -> Self {
        Self { files: None }
    }

    /// `env:` references, and `file:` references under the directory [`SECRETS_DIR`] names when `var` reads it
    /// (an empty value is unset, so `file:` references are unreadable then).
    #[must_use]
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Self {
        var(SECRETS_DIR)
            .filter(|dir| !dir.is_empty())
            .map_or_else(Self::env_only, Self::with_files)
    }

    /// The directory `file:` references are read under, if any.
    #[must_use]
    pub fn files_dir(&self) -> Option<&std::path::Path> {
        self.files.as_deref()
    }

    /// `env:` references, and `file:` references under `dir` (one directory per organization in it).
    #[must_use]
    pub fn with_files(dir: impl Into<PathBuf>) -> Self {
        Self {
            files: Some(dir.into()),
        }
    }
}

/// The variable `env:NAME` reads for `org`.
#[must_use]
pub fn env_name(org: OrgId, name: &str) -> String {
    format!(
        "{ENV_PREFIX}{}_{name}",
        org.as_uuid().simple().to_string().to_uppercase()
    )
}

/// The variable's text, or a fixed reason: the value of a variable that is not UTF-8 never reaches the reason.
fn env_text(read: Result<String, std::env::VarError>) -> Result<String, &'static str> {
    match read {
        Ok(text) => Ok(text),
        Err(std::env::VarError::NotPresent) => Err("not set"),
        Err(std::env::VarError::NotUnicode(_)) => Err("not UTF-8"),
    }
}

/// The secret in `<dir>/<org>/<name>`, or a fixed reason.
fn read_file(dir: &Path, org: OrgId, name: &str) -> Result<String, &'static str> {
    let own = dir
        .join(org.as_uuid().hyphenated().to_string())
        .canonicalize()
        .map_err(|_| "not found")?;
    let path = own.join(name).canonicalize().map_err(|_| "not found")?;
    if !path.starts_with(&own) || path.parent() != Some(own.as_path()) {
        return Err("outside the organization's directory");
    }
    // One look at the file: the open handle's metadata, not the path's again. Opened non-blocking, so a FIFO
    // answers "not a regular file" instead of waiting for a writer; a regular file reads the same.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
        .open(&path)
        .map_err(|_| "not readable")?;
    if !file.metadata().map_err(|_| "not readable")?.is_file() {
        return Err("not a regular file");
    }
    let mut bytes = Vec::new();
    file.take(MAX_SECRET_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "not readable")?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_SECRET_BYTES {
        return Err("longer than 64 KiB");
    }
    let mut text = String::from_utf8(bytes).map_err(|_| "not UTF-8")?;
    if text.ends_with('\n') {
        text.pop();
        if text.ends_with('\r') {
            text.pop();
        }
    }
    Ok(text)
}

impl SecretSource for EnvOrFile {
    fn read<'a>(&'a self, org: OrgId, reference: &'a str) -> SecretFuture<'a> {
        Box::pin(async move {
            let unreadable = |reason: &'static str| SecretError::Unreadable {
                reference: reference.to_owned(),
                reason,
            };
            let text = match parse(reference)? {
                Reference::Env(name) => {
                    env_text(std::env::var(env_name(org, name))).map_err(unreadable)?
                }
                Reference::File(name) => {
                    let dir = self
                        .files
                        .clone()
                        .ok_or_else(|| unreadable("no secrets directory"))?;
                    let name = name.to_owned();
                    tokio::task::spawn_blocking(move || read_file(&dir, org, &name))
                        .await
                        .map_err(|_| unreadable("not readable"))?
                        .map_err(unreadable)?
                }
            };
            if text.is_empty() {
                return Err(unreadable("empty"));
            }
            Ok(Secret::new(text))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn org() -> OrgId {
        OrgId::from_uuid(uuid::Uuid::new_v4())
    }

    #[test]
    fn a_variable_that_is_not_utf8_is_a_fixed_reason_without_its_value() {
        use std::os::unix::ffi::OsStringExt as _;
        let read = Err(std::env::VarError::NotUnicode(
            std::ffi::OsString::from_vec(b"s3cret\xff".to_vec()),
        ));
        assert_eq!(env_text(read), Err("not UTF-8"));
        assert_eq!(
            env_text(Err(std::env::VarError::NotPresent)),
            Err("not set")
        );
        assert_eq!(env_text(Ok("v".to_owned())), Ok("v".to_owned()));
    }

    struct Dir(PathBuf);

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A scratch directory of its own per test, made with `mkdir` mode 0700, which fails when the name exists:
    /// nobody else can have placed or opened it.
    fn dir() -> Result<Dir, std::io::Error> {
        use std::os::unix::fs::DirBuilderExt as _;
        // A test-only scratch directory, created exclusively (0700, failing on an existing name); no security
        // decision reads it.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!("krishiv-secret-{}", uuid::Uuid::new_v4()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Dir(dir))
    }

    fn own_dir(dir: &Dir, org: OrgId) -> Result<PathBuf, std::io::Error> {
        let own = dir.0.join(org.as_uuid().hyphenated().to_string());
        std::fs::create_dir_all(&own)?;
        Ok(own)
    }

    #[test]
    fn only_a_name_in_the_two_forms_parses() {
        assert_eq!(parse("env:OKTA_1"), Ok(Reference::Env("OKTA_1")));
        assert_eq!(parse("file:okta"), Ok(Reference::File("okta")));
        let long = format!("env:{}", "A".repeat(MAX_NAME_BYTES + 1));
        for text in [
            "s3cret",
            "env:",
            "file:",
            "vault:x",
            "env:PATH=1",
            "env:A-B",
            "file:/etc/passwd",
            "file:../other/okta",
            "file:a/b",
            "file:.",
            long.as_str(),
        ] {
            assert_eq!(parse(text), Err(SecretError::NotAReference), "{text}");
        }
    }

    #[tokio::test]
    async fn the_secrets_directory_comes_from_its_variable() -> TestResult {
        let dir = dir()?;
        let org = org();
        std::fs::write(own_dir(&dir, org)?.join("okta"), "s3cret")?;
        let named = dir.0.to_string_lossy().into_owned();
        let source = EnvOrFile::from_vars(|name| (name == SECRETS_DIR).then(|| named.clone()));
        assert_eq!(source.read(org, "file:okta").await?.expose(), "s3cret");
        for unset in [None, Some(String::new())] {
            let source = EnvOrFile::from_vars(|_| unset.clone());
            assert!(matches!(
                source.read(org, "file:okta").await,
                Err(SecretError::Unreadable {
                    reason: "no secrets directory",
                    ..
                })
            ));
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_file_reference_is_read_in_the_organization_directory_without_its_newline()
    -> TestResult {
        let dir = dir()?;
        let org = org();
        let own = own_dir(&dir, org)?;
        std::fs::write(own.join("okta"), "s3cret\r\n")?;
        std::fs::write(own.join("empty"), "")?;
        let source = EnvOrFile::with_files(&dir.0);
        assert_eq!(source.read(org, "file:okta").await?.expose(), "s3cret");
        assert!(matches!(
            source.read(org, "file:empty").await,
            Err(SecretError::Unreadable {
                reason: "empty",
                ..
            })
        ));
        // Another organization's file of the same name is not this one's.
        assert!(matches!(
            source.read(self::org(), "file:okta").await,
            Err(SecretError::Unreadable {
                reason: "not found",
                ..
            })
        ));
        // No directory configured: no file reference reads.
        assert!(matches!(
            EnvOrFile::env_only().read(org, "file:okta").await,
            Err(SecretError::Unreadable {
                reason: "no secrets directory",
                ..
            })
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlink_out_a_device_and_an_overlong_file_are_refused() -> TestResult {
        let dir = dir()?;
        let org = org();
        let other = org_dir_of_another(&dir)?;
        let own = own_dir(&dir, org)?;
        std::fs::write(other.join("theirs"), "their-secret")?;
        std::os::unix::fs::symlink(other.join("theirs"), own.join("theirs"))?;
        std::os::unix::fs::symlink("/etc/passwd", own.join("host"))?;
        std::os::unix::fs::symlink("/dev/zero", own.join("zero"))?;
        std::os::unix::fs::symlink(&own, own.join("loop"))?;
        std::fs::write(own.join("big"), vec![b'a'; 64 * 1024 + 1])?;
        std::fs::write(own.join("bin"), [0xff, 0xfe])?;
        let source = EnvOrFile::with_files(&dir.0);
        for (name, reason) in [
            ("theirs", "outside the organization's directory"),
            ("host", "outside the organization's directory"),
            ("zero", "outside the organization's directory"),
            ("loop", "outside the organization's directory"),
            ("big", "longer than 64 KiB"),
            ("bin", "not UTF-8"),
        ] {
            let read = source.read(org, &format!("file:{name}")).await;
            assert_eq!(
                read.map(|s| s.expose().to_owned()),
                Err(SecretError::Unreadable {
                    reference: format!("file:{name}"),
                    reason
                }),
                "{name}"
            );
        }
        Ok(())
    }

    fn org_dir_of_another(dir: &Dir) -> Result<PathBuf, std::io::Error> {
        own_dir(dir, org())
    }

    #[tokio::test]
    async fn a_directory_in_the_organization_directory_is_not_a_regular_file() -> TestResult {
        let dir = dir()?;
        let org = org();
        let own = own_dir(&dir, org)?;
        std::fs::create_dir(own.join("sub"))?;
        let read = EnvOrFile::with_files(&dir.0).read(org, "file:sub").await;
        assert!(matches!(
            read,
            Err(SecretError::Unreadable {
                reason: "not a regular file",
                ..
            })
        ));
        Ok(())
    }

    /// A FIFO is refused without waiting for a writer: the open is non-blocking and the handle's metadata is not a
    /// regular file. Should the open block again, the test opens the writer end after its 5 s wait, so the blocked
    /// read ends and the test fails then, not at nextest's slow timeout.
    #[tokio::test]
    async fn a_fifo_in_the_organization_directory_is_not_a_regular_file_and_does_not_wait()
    -> TestResult {
        let dir = dir()?;
        let org = org();
        let own = own_dir(&dir, org)?;
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            own.join("pipe"),
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )?;
        let Ok(read) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            EnvOrFile::with_files(&dir.0).read(org, "file:pipe"),
        )
        .await
        else {
            // A non-blocking writer open succeeds while a reader waits, and unblocks it.
            let _writer = OpenOptions::new()
                .write(true)
                .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
                .open(own.join("pipe"));
            return Err("the read of a FIFO waited for a writer".into());
        };
        assert!(matches!(
            read,
            Err(SecretError::Unreadable {
                reason: "not a regular file",
                ..
            })
        ));
        Ok(())
    }

    #[tokio::test]
    async fn an_env_reference_reads_only_the_organization_variable_and_errors_hold_no_secret()
    -> TestResult {
        let org = org();
        let source = EnvOrFile::env_only();
        // `PATH` is set in every test process; `env:PATH` reads `KRISHIV_PLATFORM_OIDC_SECRET_<org>_PATH`.
        assert!(matches!(
            source.read(org, "env:PATH").await,
            Err(SecretError::Unreadable {
                reason: "not set",
                ..
            })
        ));
        assert_eq!(
            env_name(org, "OKTA"),
            format!(
                "KRISHIV_PLATFORM_OIDC_SECRET_{}_OKTA",
                org.as_uuid().simple().to_string().to_uppercase()
            )
        );
        for text in [
            "s3cret-pasted-in-place",
            "env:DATABASE_URL=x",
            "file:/proc/self/environ",
        ] {
            let refused = source.read(org, text).await.map(|s| s.expose().to_owned());
            assert_eq!(refused, Err(SecretError::NotAReference));
            let shown = SecretError::NotAReference.to_string();
            assert!(!shown.contains(text), "{shown}");
        }
        Ok(())
    }
}
