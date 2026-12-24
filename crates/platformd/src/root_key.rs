// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The root key of the install's secrets: which files hold it, the start's check, `init`'s first file,
//! `admin root-key add`, and the hourly rotations.
//!
//! [`ROOT_KEY_FILE`] names the current root key's file and [`ROOT_KEY_FILES_OLD`] the ones being replaced. A start
//! that finds no current file, though the database was sealed under one, stops: a new root key would open nothing.
//! Without either variable the install has no secrets store, and everything else works.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_ext::RootKeyRef;
use krishiv_platform_secrets::file_root::{FileRoot, RootFileError, create_root_key_file};
use krishiv_platform_secrets::housekeeping::{Failure, Pass, Rotations};
use krishiv_platform_secrets::{SecretError, Secrets, checked_roots, install_id};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use tokio::sync::{Mutex, Notify};

use crate::init::InitError;
use crate::serve::{START_STEP_TIMEOUT, ServeError, log};

/// The current root key's file; optional (unset or empty: no secrets store).
pub const ROOT_KEY_FILE: &str = "KRISHIV_ROOT_KEY_FILE";
/// The files of the root keys being replaced, separated by `:`; optional, and only with [`ROOT_KEY_FILE`]. One may
/// leave the list once `platformd` logged `root_key_done` for it and was started with the current file since.
pub const ROOT_KEY_FILES_OLD: &str = "KRISHIV_ROOT_KEY_FILES_OLD";

/// What `admin root-key` answers to other words.
pub const USAGE: &str =
    "usage: krishiv admin root-key add <file> (or platformd admin root-key add <file>)";

/// Where the root keys are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootKeyFiles {
    /// The current root key's file.
    pub current: PathBuf,
    /// The files of the ones being replaced.
    pub old: Vec<PathBuf>,
}

impl RootKeyFiles {
    /// Reads [`ROOT_KEY_FILE`] and [`ROOT_KEY_FILES_OLD`]; `None` without a current file.
    ///
    /// # Errors
    /// A message when old files are named without a current one.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, String> {
        let old: Vec<PathBuf> = var(ROOT_KEY_FILES_OLD)
            .map(|list| {
                std::env::split_paths(&OsString::from(list))
                    .filter(|path| !path.as_os_str().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        match var(ROOT_KEY_FILE).filter(|path| !path.is_empty()) {
            Some(current) => Ok(Some(Self {
                current: PathBuf::from(current),
                old,
            })),
            None if old.is_empty() => Ok(None),
            None => Err(format!(
                "{ROOT_KEY_FILES_OLD} is set without {ROOT_KEY_FILE}, the current root key's file"
            )),
        }
    }
}

/// The secrets under the root keys this process read.
struct Held {
    secrets: Arc<Secrets<FileRoot>>,
    old: Vec<RootKeyRef>,
}

/// The install's root keys: read and checked once, then kept for the life of the process.
pub struct RootKeys {
    files: RootKeyFiles,
    store: Store,
    metrics: Arc<Metrics>,
    held: Mutex<Option<Held>>,
    asked: Arc<Notify>,
}

impl std::fmt::Debug for RootKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RootKeys")
            .field("files", &self.files)
            .finish_non_exhaustive()
    }
}

impl RootKeys {
    /// The root keys in `files`; nothing is read yet.
    #[must_use]
    pub fn new(store: Store, files: RootKeyFiles, metrics: Arc<Metrics>) -> Self {
        Self {
            files,
            store,
            metrics,
            held: Mutex::new(None),
            asked: Arc::new(Notify::new()),
        }
    }

    /// The secrets store. The first call that finds the current file reads all of them and checks them against the
    /// database; `None` while there is no file and the database was never sealed under one (before `init`, or an
    /// install from before the secrets store).
    ///
    /// # Errors
    /// [`ServeError::RootKeyMissing`] when the current file is gone, [`ServeError::RootKeyFile`] when a file does
    /// not read, [`ServeError::RootKey`] when a root key is not the one the database was sealed under or the
    /// database fails, [`ServeError::Timeout`] when it does not answer.
    pub async fn secrets(&self) -> Result<Option<Arc<Secrets<FileRoot>>>, ServeError> {
        let mut held = self.held.lock().await;
        if let Some(held) = held.as_ref() {
            return Ok(Some(Arc::clone(&held.secrets)));
        }
        let Some(root) = self.read().await? else {
            return Ok(None);
        };
        let refs: Vec<RootKeyRef> = root.refs().cloned().collect();
        let Some((current, old)) = refs.split_first() else {
            return Ok(None);
        };
        let install = within("the install id read", install_id(&self.store)).await?;
        let secrets = Arc::new(Secrets::new(root, install, self.store.clone()));
        // Only the current one is written when it is new here: an old one the rotations dropped stays dropped.
        within(
            "the root key check",
            secrets.check_roots(std::slice::from_ref(current)),
        )
        .await?;
        log(
            "root_key",
            &format!("{current} from {}", self.files.current.display()),
        );
        *held = Some(Held {
            secrets: Arc::clone(&secrets),
            old: old.to_vec(),
        });
        Ok(Some(secrets))
    }

    /// Reads the files, or says there is none yet.
    async fn read(&self) -> Result<Option<FileRoot>, ServeError> {
        let files = self.files.clone();
        let read = tokio::task::spawn_blocking(move || {
            if is_absent(&files.current)? {
                return Ok(None);
            }
            FileRoot::open(&files.current, &files.old).map(Some)
        })
        .await
        .map_err(|e| ServeError::Serve(io::Error::other(e)))??;
        if read.is_none() {
            let sealed_under =
                within("the root key checks read", checked_roots(&self.store)).await?;
            if !sealed_under.is_empty() {
                return Err(ServeError::RootKeyMissing {
                    path: self.files.current.clone(),
                    sealed_under,
                });
            }
        }
        Ok(read)
    }

    /// The start's check: [`Self::secrets`], and what to run when there is no root key yet.
    ///
    /// # Errors
    /// As [`Self::secrets`].
    pub async fn check(&self) -> Result<(), ServeError> {
        if self.secrets().await?.is_none() {
            let path = self.files.current.display();
            log(
                "root_key_none",
                &format!(
                    "no root key at {path}: `krishiv admin init` or `krishiv admin root-key add {path}` makes it"
                ),
            );
        }
        Ok(())
    }

    /// The hourly work that asks for a pass of the rotations. It only asks: the pass calls the root key, which
    /// must not happen while the work's connection is held.
    #[must_use]
    pub fn rotation_work(&self) -> Arc<dyn Work> {
        Arc::new(RotationWork {
            asked: Arc::clone(&self.asked),
        })
    }

    /// Runs the asked-for passes until `stop`. A pass dropped half-way is carried on by the next.
    pub async fn keep(&self, stop: impl Future<Output = ()> + Send) {
        let work = async {
            let mut rotations = Rotations::default();
            loop {
                self.asked.notified().await;
                self.rotate(&mut rotations).await;
            }
        };
        tokio::select! {
            () = stop => {}
            () = work => {}
        }
    }

    /// One pass, logged. Never an error: what failed is tried again in an hour.
    async fn rotate(&self, rotations: &mut Rotations) {
        let secrets = match self.secrets().await {
            Ok(Some(secrets)) => secrets,
            Ok(None) => return,
            Err(e) => {
                self.metrics.secret_rotations_failed(1);
                return log("root_key_failed", &e.to_string());
            }
        };
        let old = match self.held.lock().await.as_ref() {
            Some(held) => held.old.clone(),
            None => return,
        };
        let pass = rotations.pass(&secrets, &old).await;
        self.report(&pass);
    }

    fn report(&self, pass: &Pass) {
        for root in &pass.roots_done {
            log(
                "root_key_done",
                &format!(
                    "no secret is under {root} any more: take its file out of {ROOT_KEY_FILES_OLD}"
                ),
            );
        }
        if pass.root_moved + pass.replaced + pass.data_keys_moved + pass.retired > 0 {
            log(
                "secret_rotations",
                &format!(
                    "organization keys: {} moved to the current root key, {} replaced for their age, {} retired; \
                     data keys: {} moved, {} left behind unreadable",
                    pass.root_moved,
                    pass.replaced,
                    pass.retired,
                    pass.data_keys_moved,
                    pass.left_behind
                ),
            );
        }
        for failure in &pass.failures {
            if failure.is_alert() {
                self.metrics.secret_rotations_failed(1);
                log("secret_rotation_failed", &describe(failure));
            } else {
                log("secret_rotation_retried", &describe(failure));
            }
        }
    }
}

/// A failure with what it was about; the error's text holds no key and no value.
fn describe(failure: &Failure) -> String {
    let mut text = String::new();
    let mut part = |name: &str, value: Option<String>| {
        if let Some(value) = value {
            text.push_str(&format!("{name} {value}, "));
        }
    };
    part(
        "organization",
        failure.organization.map(|id| id.to_string()),
    );
    part("workspace", failure.workspace.map(|id| id.to_string()));
    part("from key version", failure.from.map(|v| v.to_string()));
    part("to key version", failure.to.map(|v| v.to_string()));
    part(
        "data keys left behind",
        (failure.left > 0).then(|| failure.left.to_string()),
    );
    text.push_str(&failure.error.to_string());
    text
}

struct RotationWork {
    asked: Arc<Notify>,
}

impl Work for RotationWork {
    fn name(&self) -> &'static str {
        "root_key.rotations"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn run<'a>(
        &'a self,
        _tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            self.asked.notify_one();
            Ok(Step::Done)
        })
    }
}

/// Makes the current root key's file for `init` when it is configured and absent; `None` when there was nothing to
/// make. An existing file is left as it is, whatever it holds: the start checks it.
///
/// # Errors
/// [`InitError::Failed`] when the settings are wrong, the file cannot be made, or the database was sealed under a
/// root key already, whose file has to come back instead.
pub async fn make_first(
    store: &Store,
    var: impl Fn(&str) -> Option<String>,
) -> Result<Option<String>, InitError> {
    let failed = |e: &dyn std::fmt::Display| InitError::Failed(e.to_string());
    let Some(files) = RootKeyFiles::from_vars(var).map_err(InitError::Failed)? else {
        return Ok(None);
    };
    if !is_absent(&files.current).map_err(|e| failed(&e))? {
        return Ok(None);
    }
    let sealed_under = checked_roots(store).await.map_err(|e| failed(&e))?;
    if !sealed_under.is_empty() {
        return Err(failed(&ServeError::RootKeyMissing {
            path: files.current,
            sealed_under,
        }));
    }
    match create_root_key_file(&files.current) {
        Ok(key) => Ok(Some(made(&key, &files.current))),
        // Another `init` made it since the look above.
        Err(RootFileError::Io { source, .. }) if source.kind() == io::ErrorKind::AlreadyExists => {
            Ok(None)
        }
        Err(e) => Err(failed(&e)),
    }
}

/// `admin root-key add <file>`: makes a root key's file and says how to use it. It changes no setting and no
/// secret; `platformd` moves the organization keys once it runs with the new file.
///
/// # Errors
/// The file exists, or cannot be written; or the answer cannot be.
pub fn add(
    path: &Path,
    files: Option<&RootKeyFiles>,
    out: &mut impl Write,
) -> Result<(), RootFileError> {
    let key = create_root_key_file(path)?;
    let mut text = made(&key, path);
    let old: Vec<String> = files
        .into_iter()
        .flat_map(|files| std::iter::once(&files.current).chain(&files.old))
        .filter(|old| old.as_path() != path)
        .map(|old| old.display().to_string())
        .collect();
    text.push_str(&format!(
        "\nThen set these for platformd and restart it:\n{ROOT_KEY_FILE}={}\n",
        path.display()
    ));
    if !old.is_empty() {
        text.push_str(&format!(
            "{ROOT_KEY_FILES_OLD}={}\nKeep the old file until platformd logs root_key_done for it.\n",
            old.join(":")
        ));
    }
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|source| RootFileError::Io {
            path: path.to_owned(),
            source,
        })
}

fn made(key: &RootKeyRef, path: &Path) -> String {
    format!(
        "root key: {key} in {}\nBack this file up now, apart from the database: without it no stored secret can be \
         read again.",
        path.display()
    )
}

/// Whether nothing is at `path`. A dangling link is something: it is refused when it is read, never written over.
fn is_absent(path: &Path) -> Result<bool, RootFileError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(source) => Err(RootFileError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

async fn within<T>(
    name: &'static str,
    work: impl Future<Output = Result<T, SecretError>>,
) -> Result<T, ServeError> {
    match tokio::time::timeout(START_STEP_TIMEOUT, work).await {
        Ok(done) => Ok(done?),
        Err(_) => Err(ServeError::Timeout(name)),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{ROOT_KEY_FILE, ROOT_KEY_FILES_OLD, RootKeyFiles, add};

    fn read(current: &str, old: &str) -> Result<Option<RootKeyFiles>, String> {
        RootKeyFiles::from_vars(|name| match name {
            ROOT_KEY_FILE => Some(current.to_owned()),
            ROOT_KEY_FILES_OLD => Some(old.to_owned()),
            _ => None,
        })
    }

    #[test]
    fn the_files_come_from_the_two_variables() {
        assert_eq!(RootKeyFiles::from_vars(|_| None), Ok(None));
        assert_eq!(read("", ""), Ok(None));
        assert_eq!(
            read("/k/new", "/k/old:/k/older:"),
            Ok(Some(RootKeyFiles {
                current: PathBuf::from("/k/new"),
                old: vec![PathBuf::from("/k/old"), PathBuf::from("/k/older")],
            }))
        );
        assert!(read("", "/k/old").is_err_and(|e| e.contains(ROOT_KEY_FILE)));
    }

    #[test]
    fn add_makes_a_file_and_names_the_settings() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("root-2");
        let files = RootKeyFiles {
            current: PathBuf::from("/k/root-1"),
            old: Vec::new(),
        };
        let mut out = Vec::new();
        add(&path, Some(&files), &mut out)?;
        let text = String::from_utf8(out)?;
        assert!(text.contains(&format!("\n{ROOT_KEY_FILE}={}\n", path.display())));
        assert!(text.contains(&format!("\n{ROOT_KEY_FILES_OLD}=/k/root-1\n")));
        // The answer names the key, never holds it.
        let held = std::fs::read_to_string(&path)?;
        let key = held.split_whitespace().last().ok_or("an empty file")?;
        assert!(!text.contains(key));
        // A second one of the same name is refused, and the first stays.
        assert!(add(&path, None, &mut Vec::new()).is_err());
        assert_eq!(std::fs::read_to_string(&path)?, held);
        assert!(add(Path::new("/nonexistent/x"), None, &mut Vec::new()).is_err());
        Ok(())
    }
}
