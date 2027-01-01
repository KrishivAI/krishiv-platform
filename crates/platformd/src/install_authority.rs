// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The install authority as `serve` keeps it (HQ1-2 (a)): the directory
//! [`crate::serve::AUTHORITY_DIR`] names, the root fingerprint the install keeps (`install_settings` key
//! [`krishiv_platform_store::AUTHORITY_FINGERPRINT_KEY`]), the `install_authority.create` record of `install_audit_records` and
//! `platformd`'s two program certificates from it ([`ProgramCertificates`]). `serve` makes the authority; `platformd init`
//! does not.
//!
//! **When:** the authority names the install, so there is none before `platformd admin init`. `serve` tries at its
//! start; before `init` that finds no install and the authority is made at the **first use after `init`**
//! ([`InstallAuthority::certificates`]), without a restart. Once read, the certificates are kept for the life of the
//! process.
//!
//! **Never a second authority silently** (every running member, anchored at the first, would refuse `platformd`):
//! the install keeps the root certificate's SHA-256 in `install_settings`, which no retention ages out, set once
//! in the same transaction as the record (detail `root_sha256`). When the install keeps a fingerprint, the
//! directory must hold that authority: a missing file stops with `install_authority_missing` (nothing is made: a
//! new authority after a loss is an admin's explicit step, row HQ1-2d), another root with
//! `install_authority_mismatch`. Only with no fingerprint is the authority read or made, and then the fingerprint
//! and the record are written whether or not this call made the file, so a write lost at one start is made at the
//! next. Two first starts at once: the first commit's fingerprint is kept, the other start is refused as a
//! mismatch unless it holds the same file. A record from before the fingerprint was kept (no setting) counts as
//! the fingerprint and is written to the setting at the next start, with a new record.
//!
//! **Expiry:** an authority past an issuing certificate's `notAfter` is refused (`install_authority_expired`); one
//! with less than [`RENEW_WARNING`] left is logged when the authority is read. Hourly housekeeping renews the issuing
//! certificates from the root ([`renewal`]), so `serve` starts with ended ones (or ones that are not valid yet, signed
//! by a clock that was ahead), renews them at once and reads the authority after that; such a root stops it.

pub mod renewal;

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use krishiv_platform_identity::authority::{
    Authority, AuthorityError, CREATE_ACTION, ISSUER_RENEW_LEFT, ManagerCertificate,
    McpCertificate, StatementsCertificate,
};
use krishiv_platform_store::Store;
use krishiv_platform_store::records::audit::{
    AuditRecord, Object as AuditObject, Outcome as RecordOutcome, RecordTable,
};
use krishiv_platform_telemetry::metrics::Metrics;
use tokio::sync::{Mutex, Notify, watch};
use uuid::Uuid;

use crate::serve::{ServeError, log, step};

/// The reason word when the directory holds another authority than the one the install recorded.
pub const MISMATCH: &str = "install_authority_mismatch";
/// Less than this left on an issuing certificate is logged when the authority is read.
pub const RENEW_WARNING: Duration = ISSUER_RENEW_LEFT;

/// The install authority's source: the store, the directory and, once read, the program certificates.
pub struct InstallAuthority {
    store: Store,
    dir: PathBuf,
    certificates: Mutex<Option<ProgramCertificates>>,
    /// The same certificates once held, for a look that never waits on [`Self::certificates`]'s lock (the system
    /// health's `signing_key` part). It is set once and never taken back, as `certificates` is.
    held: OnceLock<ProgramCertificates>,
    /// The install's id, set at the first read of the install's identity.
    install_id: Arc<OnceLock<Uuid>>,
    metrics: Arc<Metrics>,
    /// Told by the housekeeping work that a renewal is asked for.
    asked: Arc<Notify>,
    /// Counts the renewed issuing certificates this process adopted: the program TLS listener rebuilds on a change.
    renewed: watch::Sender<u64>,
    /// Where the root's PEM is written each time the authority is read or made; `None`: nowhere.
    root_file: Option<PathBuf>,
}

/// `platformd`'s program certificates, all under one authority.
#[derive(Debug, Clone)]
pub struct ProgramCertificates {
    /// Runs statements for users.
    pub statements: Arc<StatementsCertificate>,
    /// Manages members on their admin service.
    pub manager: Arc<ManagerCertificate>,
    /// Runs the MCP data tools: the data plane's certificate, which the member takes for them.
    pub mcp: Arc<McpCertificate>,
}

impl ProgramCertificates {
    /// All of them, issued by `authority`.
    ///
    /// # Errors
    /// [`AuthorityError`] when one cannot be issued.
    pub fn new(authority: Arc<Authority>, now: SystemTime) -> Result<Self, AuthorityError> {
        Ok(Self {
            statements: Arc::new(StatementsCertificate::new(Arc::clone(&authority), now)?),
            manager: Arc::new(ManagerCertificate::new(Arc::clone(&authority), now)?),
            mcp: Arc::new(McpCertificate::new(authority, now)?),
        })
    }

    /// The authority they are under. While `adopt` is half done it is the old one.
    #[must_use]
    pub fn authority(&self) -> Arc<Authority> {
        self.statements.authority()
    }

    /// Moves all to `authority`. The statements certificate goes last: when one fails, [`Self::authority`] is still
    /// the old one and the next renewal run adopts into all again.
    fn adopt(&self, authority: &Arc<Authority>, now: SystemTime) -> Result<(), AuthorityError> {
        self.manager.adopt(Arc::clone(authority), now)?;
        self.mcp.adopt(Arc::clone(authority), now)?;
        self.statements.adopt(Arc::clone(authority), now)
    }
}

/// What the install keeps about its authority.
struct Kept {
    install: String,
    /// The fingerprint in `install_settings`.
    setting: Option<String>,
    /// The setting, else the newest creation record's fingerprint (`Some(None)`: a record without one).
    recorded: Option<Option<String>>,
}

/// `time` in whole seconds since the epoch.
fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl fmt::Debug for InstallAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstallAuthority")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl InstallAuthority {
    /// The authority in `dir`, not yet read; its end and its failed renewals go to `metrics`.
    #[must_use]
    pub fn new(store: Store, dir: PathBuf, metrics: Arc<Metrics>) -> Self {
        Self {
            store,
            dir,
            certificates: Mutex::new(None),
            held: OnceLock::new(),
            install_id: Arc::new(OnceLock::new()),
            metrics,
            asked: Arc::new(Notify::new()),
            renewed: watch::Sender::new(0),
            root_file: None,
        }
    }

    /// Writes the root's PEM to `root_file` each time the authority is read or made (the router trusts the program
    /// TLS listener with it).
    #[must_use]
    pub fn with_root_file(mut self, root_file: Option<PathBuf>) -> Self {
        self.root_file = root_file;
        self
    }

    /// Changes each time this process adopts renewed issuing certificates.
    pub(crate) fn renewals(&self) -> watch::Receiver<u64> {
        self.renewed.subscribe()
    }

    /// When the held issuing certificates end; `None` while no program certificate is held (before `init`, or
    /// before its first read). Never waits: the system health reads it.
    #[must_use]
    pub fn held_issuers_not_after(&self) -> Option<SystemTime> {
        self.held
            .get()
            .map(|certificates| certificates.authority().issuers_not_after())
    }

    /// The install's id, empty until the authority has been read once after `init`: the program TLS listener checks
    /// certificates against it, and has no server certificate before that.
    pub(crate) fn install_id(&self) -> Arc<OnceLock<Uuid>> {
        Arc::clone(&self.install_id)
    }

    /// The authority's directory.
    pub(crate) fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    /// What the install keeps about its authority; `None` before `init`.
    async fn kept(&self) -> Result<Option<Kept>, ServeError> {
        let Some(identity) =
            step("the install identity read", self.store.install_identity()).await?
        else {
            return Ok(None);
        };
        let setting = step(
            "the install authority fingerprint read",
            self.store.install_authority_fingerprint(),
        )
        .await?;
        let recorded = match &setting {
            Some(fingerprint) => Some(Some(fingerprint.clone())),
            None => {
                step(
                    "the install authority record read",
                    self.store.install_event_fingerprint(CREATE_ACTION),
                )
                .await?
            }
        };
        let _ = self.install_id.set(identity.org_id);
        Ok(Some(Kept {
            install: identity.org_id.to_string(),
            setting,
            recorded,
        }))
    }

    /// The certificate that runs statements for users, as [`Self::certificates`].
    ///
    /// # Errors
    /// As [`Self::certificates`].
    pub async fn statements_certificate(
        &self,
    ) -> Result<Option<Arc<StatementsCertificate>>, ServeError> {
        Ok(self.certificates().await?.map(|held| held.statements))
    }

    /// The certificate that manages members, as [`Self::certificates`].
    ///
    /// # Errors
    /// As [`Self::certificates`].
    pub async fn manager_certificate(&self) -> Result<Option<Arc<ManagerCertificate>>, ServeError> {
        Ok(self.certificates().await?.map(|held| held.manager))
    }

    /// The certificate that runs the MCP data tools, as [`Self::certificates`].
    ///
    /// # Errors
    /// As [`Self::certificates`].
    pub async fn mcp_certificate(&self) -> Result<Option<Arc<McpCertificate>>, ServeError> {
        Ok(self.certificates().await?.map(|held| held.mcp))
    }

    /// `platformd`'s program certificates: read (or made, see the module doc) at the first call after `init`,
    /// then kept. `None` before `init`. A failed call is tried again at the next.
    ///
    /// # Errors
    /// [`ServeError::Authority`] when the authority cannot be made or read, is missing or expired;
    /// [`ServeError::AuthorityMismatch`] when it is not the recorded one; [`ServeError::Store`] or
    /// [`ServeError::Timeout`] when the install read, the record read or the record write fails.
    pub async fn certificates(&self) -> Result<Option<ProgramCertificates>, ServeError> {
        let mut cached = self.certificates.lock().await;
        if let Some(certificates) = &*cached {
            return Ok(Some(certificates.clone()));
        }
        let Some(Kept {
            install,
            setting,
            recorded,
        }) = self.kept().await?
        else {
            log("install_authority", "none before init");
            return Ok(None);
        };
        let authority = match recorded {
            Some(fingerprint) => {
                let authority = blocking(&self.dir, &install, |dir, install| {
                    Authority::open(dir, install, SystemTime::now())
                })
                .await?;
                let found = authority.root_sha256().map_err(ServeError::Authority)?;
                if let Some(recorded) = fingerprint
                    && recorded != found
                {
                    return Err(ServeError::AuthorityMismatch {
                        dir: self.dir.clone(),
                        recorded,
                        found,
                    });
                }
                if setting.is_none() {
                    self.record(&install, &authority).await?;
                }
                log("install_authority", "read");
                authority
            }
            None => {
                let (authority, made) = blocking(&self.dir, &install, |dir, install| {
                    Authority::load_or_create(dir, install, SystemTime::now())
                })
                .await?;
                if made {
                    // Logged before the record: when another start set the install's fingerprint first, the file
                    // this start made is not the install's, and the mismatch below must not read as an old file.
                    log("install_authority", "made");
                }
                match self.record(&install, &authority).await {
                    Err(e @ ServeError::AuthorityMismatch { .. }) if made => {
                        log(
                            "install_authority",
                            "mismatch: the key file this start made is not the install's; replace it with the \
                             install's own key file",
                        );
                        return Err(e);
                    }
                    other => other?,
                }
                if !made {
                    log("install_authority", "recorded");
                }
                authority
            }
        };
        let end = authority.issuers_not_after();
        if end
            .duration_since(SystemTime::now())
            .map_or(true, |left| left < RENEW_WARNING)
        {
            log(
                "install_authority",
                &format!(
                    "expires: a certificate ends at {} (unix seconds); housekeeping renews the issuing ones",
                    unix_seconds(end)
                ),
            );
        }
        self.metrics.install_authority_not_after(unix_seconds(end));
        if let Some(path) = &self.root_file {
            let (path, pem) = (path.clone(), authority.root_pem().to_owned());
            tokio::task::spawn_blocking(move || write_root(&path, &pem).map_err(|e| (path, e)))
                .await
                .map_err(|e| ServeError::Serve(io::Error::other(e)))?
                .map_err(|(path, e)| {
                    ServeError::Serve(io::Error::new(
                        e.kind(),
                        format!("the install root file {}: {e}", path.display()),
                    ))
                })?;
            log("install_authority", "root file written");
        }
        let certificates = ProgramCertificates::new(Arc::new(authority), SystemTime::now())?;
        *cached = Some(certificates.clone());
        // Only the holder of `cached`'s lock sets it, once: a second set cannot happen.
        let _ = self.held.set(certificates.clone());
        Ok(Some(certificates))
    }

    /// The install's fingerprint of `authority` and its `install_authority.create` record, in one transaction.
    ///
    /// # Errors
    /// [`ServeError::AuthorityMismatch`] when the install already keeps another fingerprint (nothing is written).
    async fn record(&self, install: &str, authority: &Authority) -> Result<(), ServeError> {
        let fingerprint = authority.root_sha256().map_err(ServeError::Authority)?;
        let details = [("root_sha256", fingerprint.as_str())];
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Organization,
            CREATE_ACTION,
            RecordOutcome::Allowed,
        );
        record.object = Some(AuditObject {
            kind: "install_authority",
            id: Some(install),
            name: None,
        });
        record.details = &details;
        let kept = step(
            "the install authority record",
            self.store.record_install_authority(&fingerprint, &record),
        )
        .await?;
        if kept == fingerprint {
            Ok(())
        } else {
            Err(ServeError::AuthorityMismatch {
                dir: self.dir.clone(),
                recorded: kept,
                found: fingerprint,
            })
        }
    }
}

/// Writes `pem` to `path` whole or not at all: a file beside it, mode 0444 and synced, renamed over `path`.
///
/// # Errors
/// The file's create, write, sync or rename.
pub(crate) fn write_root(path: &Path, pem: &str) -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(name);
    temp_name.push(".tmp");
    let temp = path.with_file_name(temp_name);
    // A file left by a stopped write is read-only: it is removed, not opened.
    match std::fs::remove_file(&temp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o444)
        .open(&temp)?;
    file.write_all(pem.as_bytes())?;
    file.set_permissions(std::fs::Permissions::from_mode(0o444))?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temp, path)
}

/// Runs a file step of the authority off the async threads.
async fn blocking<T: Send + 'static>(
    dir: &Path,
    install: &str,
    work: impl FnOnce(&Path, &str) -> Result<T, AuthorityError> + Send + 'static,
) -> Result<T, ServeError> {
    let (dir, install) = (dir.to_path_buf(), install.to_owned());
    tokio::task::spawn_blocking(move || work(&dir, &install))
        .await
        .map_err(|e| ServeError::Serve(io::Error::other(e)))?
        .map_err(ServeError::Authority)
}

#[cfg(test)]
mod tests {
    use krishiv_platform_computes::statement_api::{STATEMENT_GROUPS, WRITE_GROUPS};
    use krishiv_platform_identity::authority::{STATEMENTS_GROUP, WRITES_GROUP};

    #[test]
    fn the_program_impersonates_the_group_the_statement_path_sends() {
        assert_eq!(STATEMENT_GROUPS, [STATEMENTS_GROUP]);
        assert_eq!(WRITE_GROUPS, [WRITES_GROUP]);
    }
}
