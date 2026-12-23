// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd backup-worker`: takes the backups the schedule, the API and an upgrade ask for, one at a time, and
//! deletes those the schedule no longer keeps.
//!
//! It is a process of its own because of what it holds: the URL of the role that reads every tenant's rows and the
//! key that signs backups. `serve` holds neither. It has no port and takes its requests from the database.
//!
//! Whoever breaks into `serve` can write any row of `backups` and the schedule. So no row deletes a good backup:
//! what a backup is, and when it finished, is read from its signed manifest, and a lower number of backups to keep
//! waits for seven days ([`krishiv_platform_backup::KeepRecord`]). Nor does a flood of backups push a good one out: no
//! regular backup younger than seven days is deleted ([`krishiv_platform_backup::YOUNG`]).

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_backup::{
    BackupError, Facts, Kept, MANIFEST_FORMAT, Manifest, PART_BYTES, Part, Place, Sealer, Vault,
    Why, WorkerKeys, YOUNG, abandoned, expired, own_manifest, put_manifest, read_back, remove,
};
use krishiv_platform_ext::storage::{S3Store, StorageError};
use krishiv_platform_store::AUTHORITY_FINGERPRINT_KEY;
use sqlx::postgres::PgConnectOptions;
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep, timeout};
use uuid::Uuid;

use super::db::{Due, INSTALLATION_ID_KEY, Job, KEYS_FINGERPRINT_KEY, Ledger, Reason, State};
use super::dump::{DumpError, Source};
use super::keep_file::KeepFile;
use super::targets::BackupSettings;
use crate::log_text::{error_text, log_error};
use crate::object_store::ObjectStoreConfig;
use crate::s3_transport::StoreTransport;
use crate::serve::{ServeError, XORG_URL_FILE, database_url, log};
use crate::settings_file::{SETTINGS_FILE, Settings};

/// The file of the worker's keys ([`WorkerKeys`]), made by `backup init`.
pub const KEY_FILE: &str = "KRISHIV_BACKUP_KEY_FILE";
/// The worker's own folder, which no other service can write: how many backups it keeps, as it saw it over time.
pub const STATE_DIR: &str = "KRISHIV_BACKUP_STATE_DIR";
/// How often the worker looks for a request.
const POLL: Duration = Duration::from_secs(5);
/// How often the connection that carries the worker's lock is used while a backup runs.
const PING: Duration = Duration::from_secs(30);
/// The longest a backup may take.
const LIMIT: Duration = Duration::from_hours(24);
/// How often the stores are searched for the files of backups that were never finished.
const SWEEP: Duration = Duration::from_hours(6);
/// What a worker says that has nothing to work with.
pub(super) const NOT_SET_UP: &str =
    "backups are not set up: run `krishiv-host backup init` on the host";
/// Why a worker whose keys were replaced stops: the present kit would not open its backups.
const OLD_KEYS: &str = "the worker's key file is not the one of the present kit: give the worker the key file the last \
     `backup init` made, or run `krishiv-host backup init --replace` on the host";

/// What the worker works with. Its `Debug` shows no URL and no key.
pub struct Worker {
    /// The cross-organization role, for the worker's own rows.
    pub ledger: PgConnectOptions,
    /// The database a backup is made of.
    pub source: Source,
    /// The keys.
    pub keys: Arc<WorkerKeys>,
    /// `[backup]` of the settings file.
    pub settings: BackupSettings,
    /// The settings file's text, kept in each backup. It names files of secrets and holds none.
    pub settings_file: Option<String>,
    /// The install's own object store.
    pub install: Option<ObjectStoreConfig>,
    /// The worker's own folder ([`STATE_DIR`]).
    pub state_dir: PathBuf,
    /// The age before which no regular backup is deleted: [`YOUNG`], but in tests.
    pub min_age: SignedDuration,
}

impl std::fmt::Debug for Worker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Worker")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// A backup that failed: the word for the table, and the words for the log.
#[derive(Debug)]
struct Failed {
    reason: Reason,
    detail: String,
}

impl Failed {
    fn new(reason: Reason, error: &(dyn std::error::Error + 'static)) -> Self {
        Self {
            reason,
            detail: error_text(error),
        }
    }
}

impl From<DumpError> for Failed {
    fn from(error: DumpError) -> Self {
        Self::new(Reason::DumpFailed, &error)
    }
}

impl From<BackupError> for Failed {
    fn from(error: BackupError) -> Self {
        let reason = match &error {
            BackupError::Store(store) => store_reason(store),
            // What was read back is not what was sent.
            BackupError::BadPart { .. } => Reason::TargetRefused,
            _ => Reason::DumpFailed,
        };
        Self::new(reason, &error)
    }
}

/// The table's word for an error of a store.
fn store_reason(error: &StorageError) -> Reason {
    match error {
        StorageError::Refused { status: 507, .. } => Reason::DiskFull,
        StorageError::Refused { code, .. } if code.contains("StorageFull") => Reason::DiskFull,
        StorageError::Refused { status, .. } if *status >= 500 => Reason::TargetUnreachable,
        StorageError::WriteUnknown { source, .. } => match store_reason(source) {
            Reason::DiskFull => Reason::DiskFull,
            _ => Reason::TargetUnreachable,
        },
        StorageError::Io { .. }
        | StorageError::WriteTimeout { .. }
        | StorageError::NoPublicAddress { .. } => Reason::TargetUnreachable,
        _ => Reason::TargetRefused,
    }
}

/// Why there is no manifest to go by.
struct Unsigned {
    /// The store answered that there is none.
    absent: bool,
    detail: String,
}

/// What every backup of this installation says of it.
#[derive(Clone, Debug)]
struct Install {
    id: Uuid,
    authority_fingerprint: String,
}

impl Worker {
    /// From the environment `var` reads.
    ///
    /// # Errors
    /// [`ServeError::Config`] naming the setting that is missing or wrong, never a URL or a key.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, ServeError> {
        let key_file = var(KEY_FILE)
            .filter(|path| !path.is_empty())
            .ok_or_else(|| ServeError::Config(format!("{KEY_FILE} is not set: {NOT_SET_UP}")))?;
        let keys = WorkerKeys::read(Path::new(&key_file))
            .map_err(|e| ServeError::Config(format!("{KEY_FILE}: {e}")))?;
        let settings_file = var(SETTINGS_FILE)
            .filter(|path| !path.is_empty())
            .map(|path| {
                std::fs::read_to_string(&path)
                    .map_err(|e| ServeError::Config(format!("{SETTINGS_FILE}: {e}")))
            })
            .transpose()?;
        let state_dir = var(STATE_DIR)
            .filter(|path| !path.is_empty())
            .ok_or_else(|| ServeError::Config(format!("{STATE_DIR} is not set")))?;
        Ok(Self {
            ledger: database_url(&var, XORG_URL_FILE)?,
            source: Source::from_vars(&var)?,
            keys: Arc::new(keys),
            settings: Settings::from_vars(&var)?.backup,
            settings_file,
            install: ObjectStoreConfig::from_vars(&var)?,
            state_dir: state_dir.into(),
            min_age: YOUNG,
        })
    }

    /// Works until `stop`. A backup that runs then is recorded as interrupted.
    ///
    /// # Errors
    /// [`ServeError::Config`] when backups are not set up; [`ServeError::Store`] when the worker's connection
    /// fails, because it cannot know then whether it is still the only worker.
    pub async fn run(&self, stop: impl Future<Output = ()> + Send) -> Result<(), ServeError> {
        tokio::pin!(stop);
        let mut ledger = Ledger::connect(&self.ledger).await.map_err(database)?;
        let mut told = false;
        while !ledger.lock().await.map_err(database)? {
            if !told {
                log("backup.waiting", "another backup worker is running");
                told = true;
            }
            if stopped(stop.as_mut(), POLL).await {
                return Ok(());
            }
        }
        let install = install(&mut ledger).await?;
        log("backup.ready", "the backup worker takes requests");
        if let Some(job) = ledger.left_running().await.map_err(database)? {
            log("backup.interrupted", &job.id.to_string());
            // It may have been stopped between its manifest and its row.
            match self.settle(&install, &job).await {
                Some(size) => ledger.complete(&job, size).await,
                None => ledger.fail(&job, Reason::Interrupted).await,
            }
            .map_err(database)?;
        }
        let mut keep = KeepFile::open(&self.state_dir);
        let mut swept: Option<Instant> = None;
        loop {
            if swept.is_none_or(|at| at.elapsed() >= SWEEP) {
                // After a restore the rows do not know the backups made since, so none of their files is left over.
                if !ledger.held().await.map_err(database)? {
                    self.complete_late(&mut ledger, &install).await?;
                    self.sweep(&install).await;
                    swept = Some(Instant::now());
                }
            }
            // Asked before every backup: `backup init --replace` may have made new keys since the last one.
            let present = ledger
                .setting(KEYS_FINGERPRINT_KEY)
                .await
                .map_err(database)?;
            if present.as_deref() != Some(self.keys.fingerprint().as_str()) {
                return Err(ServeError::Config(OLD_KEYS.to_owned()));
            }
            keep.observe(ledger.keep().await.map_err(database)?, Timestamp::now());
            if ledger.queue_due(Timestamp::now()).await.map_err(database)? == Due::Unreadable {
                log(
                    "backup.schedule_unreadable",
                    "the backup schedule names no next time; it is tried again in a day",
                );
            }
            let job = ledger
                .claim(env!("CARGO_PKG_VERSION"))
                .await
                .map_err(database)?;
            if let Some(job) = job
                && self
                    .take(&mut ledger, &install, &mut keep, &job, stop.as_mut())
                    .await?
            {
                return Ok(());
            }
            if stopped(stop.as_mut(), POLL).await {
                return Ok(());
            }
        }
    }

    /// Takes one claimed backup and records how it ended. `true` when `stop` came first.
    async fn take(
        &self,
        ledger: &mut Ledger,
        install: &Install,
        keep: &mut KeepFile,
        job: &Job,
        mut stop: Pin<&mut (impl Future<Output = ()> + Send)>,
    ) -> Result<bool, ServeError> {
        log("backup.started", &job.id.to_string());
        let ended = {
            let work = timeout(LIMIT, self.back_up(install, job));
            tokio::pin!(work);
            let mut ping = interval(PING);
            ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    ended = &mut work => break Some(ended),
                    () = &mut stop => break None,
                    _ = ping.tick() => ledger.ping().await.map_err(database)?,
                }
            }
        };
        let ended = match ended {
            Some(Ok(Ok(size))) => Ok(size),
            // The manifest may be there although the store did not say so.
            Some(Ok(Err(failed))) => match self.settle(install, job).await {
                Some(size) => Ok(size),
                None => Err((failed.reason, failed.detail)),
            },
            // The last part, or the manifest, may still be on its way: the files wait for the next look at the stores,
            // which finds out whether it is a backup after all.
            Some(Err(_)) => Err((Reason::Timeout, "it took longer than 24 hours".to_owned())),
            None => Err((Reason::Interrupted, "the worker was stopped".to_owned())),
        };
        let (reason, detail) = match ended {
            Ok(size) => {
                ledger.complete(job, size).await.map_err(database)?;
                log("backup.complete", &job.id.to_string());
                if !ledger.held().await.map_err(database)? {
                    self.expire(ledger, install, keep).await?;
                }
                return Ok(false);
            }
            Err(failed) => failed,
        };
        log(
            "backup.failed",
            &format!("{} {}: {detail}", job.id, reason.as_str()),
        );
        ledger.fail(job, reason).await.map_err(database)?;
        Ok(reason == Reason::Interrupted)
    }

    async fn back_up(&self, install: &Install, job: &Job) -> Result<u64, Failed> {
        let store = self.store(&job.target).await.map_err(|detail| Failed {
            reason: Reason::TargetUnreachable,
            detail,
        })?;
        back_up(
            Arc::new(store),
            &self.source,
            Arc::clone(&self.keys),
            Subject {
                place: Place {
                    installation_id: install.id,
                    backup_id: job.id,
                },
                why: job.why,
                started_at: job.started_at,
                authority_fingerprint: install.authority_fingerprint.clone(),
                settings_file: self.settings_file.clone(),
            },
            PART_BYTES,
        )
        .await
    }

    /// The store of `target`, or why there is none.
    async fn store(&self, target: &str) -> Result<S3Store<StoreTransport>, String> {
        match self.settings.open(target, self.install.as_ref()).await {
            Ok(Some(store)) => Ok(store),
            Ok(None) => Err(format!("the settings file has no target `{target}`")),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Finds the failed backups whose manifest reached the store after all. They are complete, and as such they count
    /// and expire like the others; as failed ones their files would stay for ever.
    async fn complete_late(
        &self,
        ledger: &mut Ledger,
        install: &Install,
    ) -> Result<(), ServeError> {
        for backup in ledger.failed_ones().await.map_err(database)? {
            match self.manifest(install, backup.id, &backup.target).await {
                Ok(manifest) => {
                    if let Some(size) = manifest.size_bytes()
                        && ledger
                            .complete_late(&backup, size)
                            .await
                            .map_err(database)?
                    {
                        log("backup.complete", &backup.id.to_string());
                    }
                }
                // As it should be: the backup failed.
                Err(failed) if failed.absent => {}
                Err(failed) => log(
                    "backup.not_counted",
                    &format!("{}: {}", backup.id, failed.detail),
                ),
            }
            ledger.ping().await.map_err(database)?;
        }
        Ok(())
    }

    /// Deletes the backups that are no longer kept: the files first, so a row that is gone has none. Only a backup
    /// with a manifest these keys signed counts, and only such a one is deleted.
    async fn expire(
        &self,
        ledger: &mut Ledger,
        install: &Install,
        keep: &mut KeepFile,
    ) -> Result<(), ServeError> {
        keep.observe(ledger.keep().await.map_err(database)?, Timestamp::now());
        let Some(keep) = keep.in_force() else {
            return Ok(());
        };
        let complete = ledger.complete_ones().await.map_err(database)?;
        let mut kept = Vec::with_capacity(complete.len());
        for backup in &complete {
            match self.manifest(install, backup.id, &backup.target).await {
                Ok(manifest) => kept.push(Kept {
                    id: backup.id,
                    why: manifest.why,
                    finished_at: manifest.finished_at,
                }),
                Err(failed) => log(
                    "backup.not_counted",
                    &format!("{}: {}", backup.id, failed.detail),
                ),
            }
            // Each one asks a store, and nothing on the way may take the connection for dead.
            ledger.ping().await.map_err(database)?;
        }
        let over = expired(
            &kept,
            usize::try_from(keep).unwrap_or(usize::MAX),
            self.min_age,
            Timestamp::now(),
        );
        for backup in complete.iter().filter(|b| over.contains(&b.id)) {
            if self.delete(install, backup.id, &backup.target).await {
                ledger.forget(backup).await.map_err(database)?;
                log("backup.expired", &backup.id.to_string());
            }
        }
        Ok(())
    }

    /// The manifest of the backup `id`, signed by the worker's keys.
    async fn manifest(
        &self,
        install: &Install,
        id: Uuid,
        target: &str,
    ) -> Result<Manifest, Unsigned> {
        let place = Place {
            installation_id: install.id,
            backup_id: id,
        };
        let store = self.store(target).await.map_err(|detail| Unsigned {
            absent: false,
            detail,
        })?;
        own_manifest(&store, &self.keys, place)
            .await
            .map_err(|e| Unsigned {
                absent: matches!(e, BackupError::NoManifest { .. }),
                detail: error_text(&e),
            })
    }

    /// What became of a backup that did not end well: its size when it is one all the same. The files of one without
    /// a manifest are deleted; those of one whose manifest cannot be read or trusted stay.
    async fn settle(&self, install: &Install, job: &Job) -> Option<u64> {
        match self.manifest(install, job.id, &job.target).await {
            Ok(manifest) => manifest.size_bytes(),
            Err(failed) => {
                if failed.absent {
                    self.delete(install, job.id, &job.target).await;
                } else {
                    log(
                        "backup.files_left",
                        &format!("{}: {}", job.id, failed.detail),
                    );
                }
                None
            }
        }
    }

    /// Deletes the files of a backup; `false`, and a line in the log, when some may be left.
    async fn delete(&self, install: &Install, id: Uuid, target: &str) -> bool {
        let place = Place {
            installation_id: install.id,
            backup_id: id,
        };
        match self.store(target).await {
            Ok(store) => match remove(&store, place).await {
                Ok(()) => true,
                Err(e) => {
                    log_error("backup.delete_failed", Some(&id.to_string()), &e);
                    false
                }
            },
            Err(why) => {
                log("backup.delete_failed", &format!("{id}: {why}"));
                false
            }
        }
    }

    /// Deletes, in every store, what backups of this installation left that were never finished.
    async fn sweep(&self, install: &Install) {
        for target in self.settings.names(self.install.is_some()) {
            let store = match self.store(&target.name).await {
                Ok(store) => store,
                Err(why) => {
                    log("backup.sweep_failed", &format!("{}: {why}", target.name));
                    continue;
                }
            };
            if let Err(e) = sweep(&store, install.id, Timestamp::now()).await {
                log_error("backup.sweep_failed", Some(&target.name), &e);
            }
        }
    }
}

pub(super) fn database(error: sqlx::Error) -> ServeError {
    ServeError::Store(error.into())
}

/// Waits for `wait`; `true` when `stop` came first.
async fn stopped(stop: Pin<&mut (impl Future<Output = ()> + Send)>, wait: Duration) -> bool {
    timeout(wait, stop).await.is_ok()
}

async fn install(ledger: &mut Ledger) -> Result<Install, ServeError> {
    let id = ledger
        .setting(INSTALLATION_ID_KEY)
        .await
        .map_err(database)?
        .ok_or_else(|| ServeError::Config(NOT_SET_UP.to_owned()))?;
    let id = Uuid::try_parse(&id)
        .map_err(|_| ServeError::Config(format!("{INSTALLATION_ID_KEY} is not an id")))?;
    let authority_fingerprint = ledger
        .setting(AUTHORITY_FINGERPRINT_KEY)
        .await
        .map_err(database)?
        .unwrap_or_default();
    Ok(Install {
        id,
        authority_fingerprint,
    })
}

async fn sweep<V: Vault>(
    vault: &V,
    installation_id: Uuid,
    now: Timestamp,
) -> Result<(), StorageError> {
    let files = vault
        .list(&Place::installation_folder(installation_id)?)
        .await?;
    // The worker sweeps between two backups, so none is running.
    for backup_id in abandoned(&files, installation_id, None, now) {
        remove(
            vault,
            Place {
                installation_id,
                backup_id,
            },
        )
        .await?;
        log("backup.swept", &backup_id.to_string());
    }
    Ok(())
}

/// What a backup says of itself, besides what the database says.
struct Subject {
    place: Place,
    why: Why,
    started_at: Timestamp,
    authority_fingerprint: String,
    settings_file: Option<String>,
}

/// Makes one backup: the dump goes straight into the store, at most one part of it in memory; then every part is
/// read back, and the manifest makes it a backup. Returns its size. An id that has a manifest is never written to:
/// its row was changed, and the backup is there.
async fn back_up<V: Vault + Send + 'static>(
    vault: Arc<V>,
    source: &Source,
    keys: Arc<WorkerKeys>,
    subject: Subject,
    part_bytes: usize,
) -> Result<u64, Failed> {
    match own_manifest(&*vault, &keys, subject.place).await {
        Err(BackupError::NoManifest { .. }) => {}
        Ok(there) => return Ok(there.size_bytes().unwrap_or(u64::MAX)),
        Err(e) => return Err(e.into()),
    }
    let mut snapshot = source.snapshot().await?;
    let facts = Facts {
        rows: std::mem::take(&mut snapshot.rows),
        settings_file: subject.settings_file,
    };
    let mut dump = source.start(&snapshot)?;
    let mut output = dump.output().ok_or_else(|| Failed {
        reason: Reason::DumpFailed,
        detail: "pg_dump has no output".to_owned(),
    })?;
    let (ended_well, dumped) = oneshot::channel::<()>();
    let sealing = tokio::task::spawn_blocking({
        let (vault, keys, place) = (Arc::clone(&vault), Arc::clone(&keys), subject.place);
        let runtime = Handle::current();
        move || -> Result<Option<Vec<Part>>, BackupError> {
            let mut sealer = Sealer::new(&*vault, place, runtime, &keys, &facts, part_bytes)?;
            sealer.copy(&mut output)?;
            // A pg_dump that fails ends its output as a good one does, so its end is asked for.
            if dumped.blocking_recv().is_err() {
                return Ok(None);
            }
            sealer.finish().map(Some)
        }
    });
    let dump_end = dump.ended().await;
    snapshot.release().await;
    if dump_end.is_ok() {
        // An error means the sealing has failed already; its own answer says why.
        let _ = ended_well.send(());
    } else {
        drop(ended_well);
    }
    let parts = match sealing.await {
        // A store that fails ends pg_dump too, so the store's error is the cause.
        Ok(Err(e)) => return Err(e.into()),
        Ok(Ok(Some(parts))) => parts,
        Ok(Ok(None)) => {
            dump_end?;
            return Err(Failed {
                reason: Reason::DumpFailed,
                detail: "the dump did not end".to_owned(),
            });
        }
        Err(e) => return Err(Failed::new(Reason::DumpFailed, &e)),
    };
    read_back(&*vault, subject.place, &parts).await?;
    let manifest = Manifest {
        format: MANIFEST_FORMAT,
        installation_id: subject.place.installation_id,
        backup_id: subject.place.backup_id,
        why: subject.why,
        platform_version: env!("CARGO_PKG_VERSION").to_owned(),
        schema_release: snapshot.schema_release,
        newest_migration: snapshot.newest_migration,
        postgres_version: snapshot.postgres_version,
        started_at: subject.started_at,
        finished_at: Timestamp::now(),
        keys: keys.fingerprint(),
        authority_fingerprint: subject.authority_fingerprint,
        parts,
    };
    let size = manifest.size_bytes().unwrap_or(u64::MAX);
    put_manifest(&*vault, &keys, &manifest).await?;
    Ok(size)
}

/// `platformd backup now --upgrade`: asks the worker for the backup an upgrade takes first, and waits for its end.
///
/// # Errors
/// [`ServeError::Config`] when no worker runs or the backup failed; [`ServeError::Store`] for the database's.
pub async fn before_upgrade(var: impl Fn(&str) -> Option<String>) -> Result<Uuid, ServeError> {
    let mut ledger = Ledger::connect(&database_url(var, XORG_URL_FILE)?)
        .await
        .map_err(database)?;
    let mut asked = None;
    loop {
        if !ledger.worker_is_there().await.map_err(database)? {
            return Err(ServeError::Config(
                "no backup worker is running, so no backup was taken".to_owned(),
            ));
        }
        match asked {
            // Another backup may be running: it holds the one place there is, and this waits for it.
            None => asked = ledger.queue_upgrade().await.map_err(database)?,
            Some(id) => match ledger.state(id).await.map_err(database)? {
                State::Complete => return Ok(id),
                State::Failed(reason) => {
                    return Err(ServeError::Config(format!(
                        "the backup {id} failed: {reason}; the backup worker's log has the detail"
                    )));
                }
                State::Open => {}
            },
        }
        sleep(Duration::from_secs(1)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(status: u16, code: &str) -> StorageError {
        StorageError::Refused {
            operation: "PutObject",
            key: "k".to_owned(),
            status,
            code: code.to_owned(),
        }
    }

    #[test]
    fn a_store_error_has_the_word_that_tells_the_admin_what_to_do() {
        for (error, word) in [
            (refused(403, "AccessDenied"), "target_refused"),
            (refused(404, "NoSuchBucket"), "target_refused"),
            (refused(503, "SlowDown"), "target_unreachable"),
            (refused(507, ""), "disk_full"),
            (refused(500, "XMinioStorageFull"), "disk_full"),
            (
                StorageError::WriteUnknown {
                    key: "k".to_owned(),
                    source: Box::new(refused(507, "XMinioStorageFull")),
                },
                "disk_full",
            ),
            (
                StorageError::WriteTimeout {
                    key: "k".to_owned(),
                },
                "target_unreachable",
            ),
        ] {
            assert_eq!(store_reason(&error).as_str(), word, "{error}");
        }
    }
}
