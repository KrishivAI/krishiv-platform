// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The system health's parts (OP-1 piece 4, `GET /api/v1/org/system/health`): what `platformd` reads of its own
//! state. [`krishiv_platform_api::system_health`] runs them (single flight, one outstanding read per part, the
//! limits); each part here judges what it read.
//!
//! - [`DatabasePart`]: the app pool's figures, then one connection within [`ACQUIRE_LIMIT`]: `SELECT 1` and the
//!   compatibility row against this binary's [`RELEASE`](crate::serve::RELEASE). `_sqlx_migrations` is not read (no serving role may).
//! - [`StoragePart`]: the storage root is still the folder `serve` started with (device and inode, kept by
//!   [`KeptRoot::at_start`]), owned by this user with mode `0700`, and a probe file can be made, synced and removed
//!   under `<root>/.health/`. It never makes the root ([`crate::managed::StorageRoot::prepare`] would make an empty
//!   folder after a lost mount and say `ok`).
//! - [`SigningKeyPart`]: the issuing certificates' end of the authority already held; it never reads or makes one.
//! - [`CollectorPart`]: `unavailable`, `not_running`: this release starts no one-machine collector, and a part that
//!   said `ok` while nothing collects would be the zero OP-1 forbids.
//! - [`DiskPart`]: the space available to this process under the storage root and the authority folder.
//! - [`BackupPart`](crate::backup::health::BackupPart): in its own module, beside the backup routes.
//!
//! No path, address or error text reaches a report: a `fix` names a setting, a command or a log word.

use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use krishiv_platform_api::health::{HealthState, PartReason, PartReport};
use krishiv_platform_api::system_health::{SystemPart, SystemPartFuture, SystemReading};
use krishiv_platform_store::migrate::{self, Release, SchemaCompat};
use krishiv_platform_store::{PoolFigures, Store, StoreError};
use uuid::Uuid;

use crate::install_authority::{InstallAuthority, RENEW_WARNING};
use crate::log_text::log_error;
use crate::managed::ManagedCommits;

/// The database part's wait for a connection of the app pool.
pub const ACQUIRE_LIMIT: Duration = Duration::from_millis(500);
/// The database part's `statement_timeout` on each of its statements.
const STATEMENT_LIMIT: &str = "500ms";
/// `SELECT 1` this slow or slower is `attention`, `slow`.
pub const SLOW_ANSWER_MS: i64 = 200;
/// Probe files of an earlier read that was cut off, this old or older, are removed before the next probe.
const PROBE_LEFTOVER_AGE: Duration = Duration::from_secs(60);

const GIB: u64 = 1024 * 1024 * 1024;

const FIX_MIGRATE: &str = "run `platformd migrate`";
const FIX_BINARY_OLD: &str = "this `platformd` is older than the schema serves; finish the update";
const FIX_POOL: &str =
    "the app pool is busy or the database is slow: see `platformd`'s log and the database's load";
const FIX_STORAGE: &str = "the folder `KRISHIV_STORAGE_ROOT` names must be a folder `platformd` can write, on the \
                           disk the install chose; see the install guide's storage section";
const FIX_STORAGE_FULL: &str = "free space on the disk that holds `KRISHIV_STORAGE_ROOT`";
const FIX_STORAGE_UNSET: &str =
    "`KRISHIV_STORAGE_ROOT` is unset: Iceberg commits are refused until it names a place";
const FIX_STORAGE_BUCKET: &str = "the object store `KRISHIV_STORAGE_ROOT` is in did not answer: see `platformd`'s log for \
                                  `storage_not_answering` and `table_keys_not_ready`, and check the store, its bucket, \
                                  its key and its STS";
const FIX_AUTHORITY: &str = "see `platformd`'s log for `install_authority_*`";
const FIX_NOT_INSTALLED: &str = "run `platformd init` with `KRISHIV_AUTHORITY_DIR` set; the authority is read at \
                                 its first use after that";
const FIX_COLLECTOR: &str = "nothing to do: this release's `platformd` starts no records collector";
const FIX_STORAGE_REPLACED: &str = "the folder `KRISHIV_STORAGE_ROOT` names is not the one `platformd` started \
                                    with (a lost mount or a moved folder): put it back, or restart `platformd` to \
                                    take the new one";
const FIX_DISK_UNSET: &str =
    "neither `KRISHIV_STORAGE_ROOT` nor `KRISHIV_AUTHORITY_DIR` is set: no folder to read";

pub(crate) fn report(
    name: &str,
    state: HealthState,
    reason: Option<PartReason>,
    fix: Option<&str>,
) -> PartReport {
    let mut report = PartReport::new(name, state);
    report.reason = reason;
    report.fix = fix.map(str::to_owned);
    report
}

fn count(report: &mut PartReport, name: &str, value: impl TryInto<i64>) {
    report
        .counts
        .insert(name.to_owned(), value.try_into().unwrap_or(i64::MAX));
}

// ---------------------------------------------------------------------------------------------------------------
// database

/// The app pool, `SELECT 1` and the compatibility row.
#[derive(Debug, Clone)]
pub struct DatabasePart {
    store: Store,
    release: Release,
}

impl DatabasePart {
    /// Over `store`, judged against the binary's `release`.
    #[must_use]
    pub fn new(store: Store, release: Release) -> Self {
        Self { store, release }
    }
}

/// What the database part read after it had a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatabaseRead {
    /// `SELECT 1`'s time.
    pub answer_ms: i64,
    /// The compatibility row; `None` when it is missing.
    pub compat: Option<SchemaCompat>,
}

/// The database part's report from the pool's figures and what it read (`None`: no connection came in time).
#[must_use]
pub fn database_report(
    figures: PoolFigures,
    read: Option<DatabaseRead>,
    release: Release,
) -> PartReport {
    let mut out = match read {
        None => report(
            "database",
            HealthState::Attention,
            Some(PartReason::PoolFull),
            Some(FIX_POOL),
        ),
        Some(read) => {
            let mut out = match read.compat {
                Some(c) if c.schema_release < release => report(
                    "database",
                    HealthState::Failing,
                    Some(PartReason::MigrationsBehind),
                    Some(FIX_MIGRATE),
                ),
                Some(c) if c.oldest_release > release => report(
                    "database",
                    HealthState::Failing,
                    Some(PartReason::BinaryTooOld),
                    Some(FIX_BINARY_OLD),
                ),
                // No row: `serve` would not have started; a schema made before the row is behind.
                None => report(
                    "database",
                    HealthState::Failing,
                    Some(PartReason::MigrationsBehind),
                    Some(FIX_MIGRATE),
                ),
                // A newer schema that still serves this release is a rolling update.
                Some(_) if read.answer_ms >= SLOW_ANSWER_MS => report(
                    "database",
                    HealthState::Attention,
                    Some(PartReason::Slow),
                    Some(FIX_POOL),
                ),
                Some(_) => report("database", HealthState::Ok, None, None),
            };
            count(&mut out, "answer_ms", read.answer_ms);
            out
        }
    };
    count(&mut out, "app_pool_size", figures.size);
    count(&mut out, "app_pool_idle", figures.idle);
    count(&mut out, "app_pool_max", figures.max);
    out
}

fn timed_out(error: &StoreError) -> bool {
    match error {
        StoreError::Database(sqlx::Error::Database(d)) => d.code().as_deref() == Some("57014"),
        _ => false,
    }
}

async fn read_database(store: &Store, org_id: Uuid) -> Result<Option<DatabaseRead>, StoreError> {
    let Ok(tx) = tokio::time::timeout(ACQUIRE_LIMIT, store.organization(org_id)).await else {
        return Ok(None);
    };
    let mut tx = tx?;
    sqlx::query("SELECT set_config('statement_timeout', $1, true)")
        .bind(STATEMENT_LIMIT)
        .execute(&mut *tx)
        .await?;
    let started = Instant::now();
    sqlx::query("SELECT 1").execute(&mut *tx).await?;
    let answer_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    let compat = migrate::schema_compat(&mut tx).await?;
    // A read transaction: its end changes nothing.
    let _ = tx.rollback().await;
    Ok(Some(DatabaseRead { answer_ms, compat }))
}

impl SystemPart for DatabasePart {
    fn name(&self) -> &'static str {
        "database"
    }

    /// The acquire bound, then two statements under their `statement_timeout`.
    fn limit(&self) -> Duration {
        Duration::from_millis(1500)
    }

    fn read(&self, org_id: Uuid) -> SystemPartFuture {
        let part = self.clone();
        Box::pin(async move {
            // Taken before the acquire, so they describe the pool the request found.
            let figures = part.store.app_pool_figures();
            match read_database(&part.store, org_id).await {
                Ok(read) => {
                    let schema = read
                        .and_then(|r| r.compat)
                        .map(|c| (c.schema_release.to_string(), c.oldest_release.to_string()));
                    SystemReading {
                        report: database_report(figures, read, part.release),
                        schema,
                    }
                }
                Err(e) if timed_out(&e) => {
                    PartReport::unavailable("database", PartReason::Timeout).into()
                }
                Err(_) => PartReport::unavailable("database", PartReason::Error).into(),
            }
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// storage

/// The storage root as `serve` found it at start: the folder, its device and inode, and this process's user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptRoot {
    folder: PathBuf,
    dev: u64,
    ino: u64,
    uid: u32,
}

impl KeptRoot {
    /// Reads `folder` (already prepared by `serve`) and keeps what identifies it.
    ///
    /// # Errors
    /// The folder cannot be read.
    pub fn at_start(folder: &Path) -> io::Result<Self> {
        let meta = std::fs::symlink_metadata(folder)?;
        Ok(Self {
            folder: folder.to_owned(),
            dev: meta.dev(),
            ino: meta.ino(),
            uid: rustix::process::getuid().as_raw(),
        })
    }

    /// The folder.
    #[must_use]
    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

/// The storage root. A folder: still the started one, writable, a probe file made, synced and removed. A place in
/// the object store: it answers with the install's key (nothing is written).
#[derive(Debug, Clone)]
pub struct StoragePart {
    root: Checked,
}

#[derive(Debug, Clone)]
enum Checked {
    Unset,
    Folder(KeptRoot),
    Bucket(ManagedCommits),
}

impl StoragePart {
    /// Over the folder kept at start; `None`: `KRISHIV_STORAGE_ROOT` is unset.
    #[must_use]
    pub fn new(root: Option<KeptRoot>) -> Self {
        Self {
            root: root.map_or(Checked::Unset, Checked::Folder),
        }
    }

    /// Over a root in the object store, as the commits reach it.
    pub(crate) const fn in_bucket(commits: ManagedCommits) -> Self {
        Self {
            root: Checked::Bucket(commits),
        }
    }
}

/// What is wrong with the storage root, if anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageFault {
    /// Not a folder, or a symbolic link.
    NotAFolder,
    /// Another folder than the started one (gone, another device or inode).
    Replaced,
    /// Not this user's with mode `0700`, or the probe could not be written.
    NotWritable,
    /// The probe met `ENOSPC` or `EDQUOT`.
    Full,
}

/// The storage part's report from what [`check_storage`] found.
#[must_use]
pub fn storage_report(fault: Option<StorageFault>) -> PartReport {
    let (reason, fix) = match fault {
        None => return report("storage", HealthState::Ok, None, None),
        Some(StorageFault::NotAFolder) => (PartReason::NotAFolder, FIX_STORAGE),
        Some(StorageFault::Replaced) => (PartReason::Replaced, FIX_STORAGE_REPLACED),
        Some(StorageFault::NotWritable) => (PartReason::NotWritable, FIX_STORAGE),
        Some(StorageFault::Full) => (PartReason::Full, FIX_STORAGE_FULL),
    };
    report("storage", HealthState::Failing, Some(reason), Some(fix))
}

fn write_fault(e: &io::Error) -> StorageFault {
    match e.raw_os_error() {
        Some(code) if code == errno_nospc() || code == errno_dquot() => StorageFault::Full,
        _ => StorageFault::NotWritable,
    }
}

const fn errno_nospc() -> i32 {
    rustix::io::Errno::NOSPC.raw_os_error()
}

const fn errno_dquot() -> i32 {
    rustix::io::Errno::DQUOT.raw_os_error()
}

/// Checks the kept root on this thread (call it on the blocking pool): identity, owner and mode, then the probe.
#[must_use]
pub fn check_storage(root: &KeptRoot) -> Option<StorageFault> {
    check_identity(root).or_else(|| probe(&root.folder).err().map(|e| write_fault(&e)))
}

/// The part of [`check_storage`] that writes nothing: whether the root is still the folder `serve` started with,
/// with its owner and mode. It passes on a full disk.
#[must_use]
pub fn check_identity(root: &KeptRoot) -> Option<StorageFault> {
    let meta = match std::fs::symlink_metadata(&root.folder) {
        Ok(meta) => meta,
        // Gone: a lost mount whose mount point went too, or a moved folder.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(StorageFault::Replaced),
        Err(_) => return Some(StorageFault::NotWritable),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Some(StorageFault::NotAFolder);
    }
    if meta.dev() != root.dev || meta.ino() != root.ino {
        return Some(StorageFault::Replaced);
    }
    if meta.uid() != root.uid || meta.mode() & 0o777 != 0o700 {
        return Some(StorageFault::NotWritable);
    }
    None
}

/// Makes `<folder>/.health/probe-<uuid>` (create-new), writes and syncs one byte, removes it; removes leftovers
/// of earlier probes first.
fn probe(folder: &Path) -> io::Result<()> {
    let dir = folder.join(".health");
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    remove_leftovers(&dir);
    let path = dir.join(format!("probe-{}", Uuid::new_v4()));
    let written = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        io::Write::write_all(&mut file, b"k")?;
        file.sync_all()
    })();
    let removed = std::fs::remove_file(&path);
    written?;
    removed
}

fn remove_leftovers(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|age| age >= PROBE_LEFTOVER_AGE);
        if old && entry.file_name().to_string_lossy().starts_with("probe-") {
            // A leftover that will not go is tried again at the next read; the probe still runs.
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

async fn bucket_report(commits: &ManagedCommits) -> PartReport {
    match commits.answers().await {
        Ok(()) => report("storage", HealthState::Ok, None, None),
        Err(e) => {
            log_error("storage_not_answering", None, &e);
            let reason = Some(PartReason::Error);
            report(
                "storage",
                HealthState::Failing,
                reason,
                Some(FIX_STORAGE_BUCKET),
            )
        }
    }
}

impl SystemPart for StoragePart {
    fn name(&self) -> &'static str {
        "storage"
    }

    fn read(&self, _org_id: Uuid) -> SystemPartFuture {
        let root = self.root.clone();
        Box::pin(async move {
            let root = match root {
                Checked::Folder(root) => root,
                Checked::Bucket(commits) => return bucket_report(&commits).await.into(),
                Checked::Unset => {
                    let mut out = PartReport::unavailable("storage", PartReason::NotConfigured);
                    out.fix = Some(FIX_STORAGE_UNSET.to_owned());
                    return out.into();
                }
            };
            match tokio::task::spawn_blocking(move || check_storage(&root)).await {
                Ok(fault) => storage_report(fault).into(),
                Err(_) => PartReport::unavailable("storage", PartReason::Error).into(),
            }
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// signing key

/// The issuing certificates' end of the authority already held.
#[derive(Debug, Clone)]
pub struct SigningKeyPart {
    authority: Option<Arc<InstallAuthority>>,
}

impl SigningKeyPart {
    /// Over `serve`'s authority; `None`: `KRISHIV_AUTHORITY_DIR` is unset.
    #[must_use]
    pub const fn new(authority: Option<Arc<InstallAuthority>>) -> Self {
        Self { authority }
    }
}

/// The signing key part's report from the held issuing certificates' end (`None`: none held) at `now`.
#[must_use]
pub fn signing_key_report(end: Option<SystemTime>, now: SystemTime) -> PartReport {
    let Some(end) = end else {
        let mut out = PartReport::unavailable("signing_key", PartReason::NotInstalled);
        out.fix = Some(FIX_NOT_INSTALLED.to_owned());
        return out;
    };
    let mut out = match end.duration_since(now) {
        Err(_) => report(
            "signing_key",
            HealthState::Failing,
            Some(PartReason::Expired),
            Some(FIX_AUTHORITY),
        ),
        Ok(left) if left < RENEW_WARNING => report(
            "signing_key",
            HealthState::Attention,
            Some(PartReason::RenewalDue),
            Some(FIX_AUTHORITY),
        ),
        Ok(_) => report("signing_key", HealthState::Ok, None, None),
    };
    let left = match end.duration_since(now) {
        Ok(left) => i64::try_from(left.as_secs()).unwrap_or(i64::MAX),
        Err(past) => -i64::try_from(past.duration().as_secs()).unwrap_or(i64::MAX),
    };
    count(&mut out, "seconds_left", left);
    out
}

impl SystemPart for SigningKeyPart {
    fn name(&self) -> &'static str {
        "signing_key"
    }

    fn read(&self, _org_id: Uuid) -> SystemPartFuture {
        let end = self
            .authority
            .as_ref()
            .and_then(|a| a.held_issuers_not_after());
        Box::pin(async move { signing_key_report(end, SystemTime::now()).into() })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// collector

/// `unavailable`, `not_running`: this release starts no one-machine collector.
#[derive(Debug, Clone, Copy, Default)]
pub struct CollectorPart;

impl SystemPart for CollectorPart {
    fn name(&self) -> &'static str {
        "collector"
    }

    fn read(&self, _org_id: Uuid) -> SystemPartFuture {
        let mut out = PartReport::unavailable("collector", PartReason::NotRunning);
        out.fix = Some(FIX_COLLECTOR.to_owned());
        Box::pin(async move { out.into() })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// disk

/// The space available to this process on the file systems of the storage root and the authority folder.
#[derive(Debug, Clone)]
pub struct DiskPart {
    /// Each folder with the setting that names it (`KRISHIV_STORAGE_ROOT`), for the `fix` line.
    folders: Vec<(PathBuf, &'static str)>,
}

impl DiskPart {
    /// Over the folders that are set (the storage root, the authority folder), each with its setting's name.
    #[must_use]
    pub fn new(folders: impl IntoIterator<Item = (PathBuf, &'static str)>) -> Self {
        Self {
            folders: folders.into_iter().collect(),
        }
    }
}

/// One file system's space: what this process may use, and its size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    /// The setting that names the folder on this file system (`KRISHIV_STORAGE_ROOT`).
    pub setting: &'static str,
    /// Bytes available to this process (`f_bavail` × `f_frsize`).
    pub free_bytes: u64,
    /// The file system's size in bytes (`f_blocks` × `f_frsize`).
    pub total_bytes: u64,
}

impl Space {
    fn percent(self) -> u64 {
        if self.total_bytes == 0 {
            return 0;
        }
        u64::try_from(u128::from(self.free_bytes) * 100 / u128::from(self.total_bytes))
            .unwrap_or(100)
    }
}

/// One file system's state: `failing` under 1 GiB, or under 5 % and 5 GiB; `attention` under 15 % and 20 GiB.
fn judge_space(space: Space) -> (HealthState, Option<PartReason>) {
    let (free, percent) = (space.free_bytes, space.percent());
    if free < GIB || (percent < 5 && free < 5 * GIB) {
        (HealthState::Failing, Some(PartReason::VeryLow))
    } else if percent < 15 && free < 20 * GIB {
        (HealthState::Attention, Some(PartReason::Low))
    } else {
        (HealthState::Ok, None)
    }
}

/// The disk part's report from the file systems read (`None` when none is set). **Each file system is judged
/// alone** (`judge_space`) and the worst is reported, with its own figures and its setting in the `fix` line
/// (between two in the same state, the one with less free space). A pair of figures from two disks would describe
/// no real disk.
#[must_use]
pub fn disk_report(spaces: Option<&[Space]>) -> PartReport {
    let Some(spaces) = spaces else {
        let mut out = PartReport::unavailable("disk", PartReason::NotConfigured);
        out.fix = Some(FIX_DISK_UNSET.to_owned());
        return out;
    };
    let Some((space, (state, reason))) = spaces
        .iter()
        .map(|s| (*s, judge_space(*s)))
        .max_by(|(a, (sa, _)), (b, (sb, _))| sa.cmp(sb).then(b.free_bytes.cmp(&a.free_bytes)))
    else {
        return PartReport::unavailable("disk", PartReason::Error);
    };
    let fix = (state != HealthState::Ok).then(|| {
        format!(
            "free space on the disk that holds `{}`; old snapshots go with table maintenance",
            space.setting
        )
    });
    let mut out = report("disk", state, reason, fix.as_deref());
    count(&mut out, "free_bytes", space.free_bytes);
    count(&mut out, "free_percent", space.percent());
    out
}

fn space_of(folder: &Path, setting: &'static str) -> io::Result<Space> {
    let s = rustix::fs::statvfs(folder)?;
    Ok(Space {
        setting,
        free_bytes: s.f_bavail.saturating_mul(s.f_frsize),
        total_bytes: s.f_blocks.saturating_mul(s.f_frsize),
    })
}

impl SystemPart for DiskPart {
    fn name(&self) -> &'static str {
        "disk"
    }

    fn read(&self, _org_id: Uuid) -> SystemPartFuture {
        let folders = self.folders.clone();
        Box::pin(async move {
            if folders.is_empty() {
                return disk_report(None).into();
            }
            let read = tokio::task::spawn_blocking(move || {
                folders
                    .iter()
                    .map(|(f, setting)| space_of(f, setting))
                    .collect::<io::Result<Vec<_>>>()
            })
            .await;
            match read {
                Ok(Ok(spaces)) => disk_report(Some(&spaces)).into(),
                _ => PartReport::unavailable("disk", PartReason::Error).into(),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    const R02: Release = Release::new(0, 2);

    fn figures() -> PoolFigures {
        PoolFigures {
            size: 3,
            idle: 0,
            max: 20,
        }
    }

    fn compat(schema: Release, oldest: Release) -> Option<SchemaCompat> {
        Some(SchemaCompat {
            schema_release: schema,
            oldest_release: oldest,
        })
    }

    fn read(answer_ms: i64, compat: Option<SchemaCompat>) -> Option<DatabaseRead> {
        Some(DatabaseRead { answer_ms, compat })
    }

    #[test]
    fn the_database_states() {
        let ok = database_report(figures(), read(3, compat(R02, R02)), R02);
        assert_eq!(ok.state, HealthState::Ok);
        assert_eq!(
            ok.counts["app_pool_idle"], 0,
            "zero idle alone is no reason"
        );
        assert_eq!(ok.counts["app_pool_max"], 20);
        assert_eq!(ok.counts["answer_ms"], 3);
        let slow = database_report(figures(), read(200, compat(R02, R02)), R02);
        assert_eq!(
            (slow.state, slow.reason),
            (HealthState::Attention, Some(PartReason::Slow))
        );
        let full = database_report(figures(), None, R02);
        assert_eq!(
            (full.state, full.reason),
            (HealthState::Attention, Some(PartReason::PoolFull))
        );
        assert!(!full.counts.contains_key("answer_ms"));
        let behind = database_report(
            figures(),
            read(1, compat(Release::new(0, 1), Release::new(0, 1))),
            R02,
        );
        assert_eq!(
            (behind.state, behind.reason, behind.fix.as_deref()),
            (
                HealthState::Failing,
                Some(PartReason::MigrationsBehind),
                Some(FIX_MIGRATE)
            )
        );
        let old = database_report(
            figures(),
            read(1, compat(Release::new(0, 4), Release::new(0, 3))),
            R02,
        );
        assert_eq!(
            (old.state, old.reason),
            (HealthState::Failing, Some(PartReason::BinaryTooOld))
        );
        // A newer schema that still serves this release: a rolling update.
        let rolling = database_report(figures(), read(1, compat(Release::new(0, 3), R02)), R02);
        assert_eq!(rolling.state, HealthState::Ok);
        let missing = database_report(figures(), read(1, None), R02);
        assert_eq!(missing.reason, Some(PartReason::MigrationsBehind));
    }

    fn root_in(dir: &Path) -> io::Result<KeptRoot> {
        let folder = dir.join("lake-marker-folder");
        std::fs::create_dir(&folder)?;
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))?;
        KeptRoot::at_start(&folder)
    }

    #[test]
    fn a_writable_root_is_ok_and_leaves_no_probe() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = root_in(dir.path())?;
        // A leftover of a read that was cut off goes; a fresh one stays (it may be another read's).
        std::fs::create_dir(root.folder().join(".health"))?;
        let old = root.folder().join(".health/probe-old");
        std::fs::write(&old, b"k")?;
        let file = std::fs::File::options().write(true).open(&old)?;
        file.set_modified(SystemTime::now() - Duration::from_secs(120))?;
        let fresh = root.folder().join(".health/probe-fresh");
        std::fs::write(&fresh, b"k")?;
        assert_eq!(check_storage(&root), None);
        assert!(!old.exists());
        assert!(fresh.exists());
        let left: Vec<_> = std::fs::read_dir(root.folder().join(".health"))?
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(left, vec![std::ffi::OsString::from("probe-fresh")]);
        Ok(())
    }

    #[test]
    fn a_replaced_root_a_link_and_a_wrong_mode_fail() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = root_in(dir.path())?;
        // Same name, another folder (a lost mount, or a moved folder). The old folder is moved, not removed: a
        // file system may give a removed folder's inode to the next one made.
        std::fs::rename(root.folder(), dir.path().join("moved"))?;
        std::fs::create_dir(root.folder())?;
        std::fs::set_permissions(root.folder(), std::fs::Permissions::from_mode(0o700))?;
        assert_eq!(check_storage(&root), Some(StorageFault::Replaced));
        let root = KeptRoot::at_start(root.folder())?;
        std::fs::set_permissions(root.folder(), std::fs::Permissions::from_mode(0o750))?;
        assert_eq!(check_storage(&root), Some(StorageFault::NotWritable));
        std::fs::remove_dir(root.folder())?;
        assert_eq!(check_storage(&root), Some(StorageFault::Replaced));
        std::os::unix::fs::symlink(dir.path(), root.folder())?;
        assert_eq!(check_storage(&root), Some(StorageFault::NotAFolder));
        Ok(())
    }

    #[test]
    fn a_read_only_root_is_not_writable() -> io::Result<()> {
        if rustix::process::geteuid().is_root() {
            // root writes through any mode.
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let root = root_in(dir.path())?;
        std::fs::set_permissions(root.folder(), std::fs::Permissions::from_mode(0o500))?;
        let root = KeptRoot::at_start(root.folder())?;
        assert_eq!(check_storage(&root), Some(StorageFault::NotWritable));
        let out = storage_report(check_storage(&root));
        assert_eq!(out.reason, Some(PartReason::NotWritable));
        std::fs::set_permissions(root.folder(), std::fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    #[test]
    fn a_report_names_no_path() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let root = root_in(dir.path())?;
        std::fs::remove_dir(root.folder())?;
        for out in [
            storage_report(check_storage(&root)),
            storage_report(Some(StorageFault::Full)),
            disk_report(Some(&[Space {
                setting: "KRISHIV_STORAGE_ROOT",
                free_bytes: 1,
                total_bytes: 100,
            }])),
        ] {
            let text = serde_json::to_string(&out)?;
            assert!(!text.contains("lake-marker-folder"), "{text}");
            assert!(!text.contains(&*dir.path().to_string_lossy()), "{text}");
        }
        assert_eq!(
            write_fault(&io::Error::from_raw_os_error(errno_nospc())),
            StorageFault::Full
        );
        assert_eq!(
            write_fault(&io::Error::from_raw_os_error(errno_dquot())),
            StorageFault::Full
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_unset_root_is_not_configured() {
        let out = StoragePart::new(None).read(Uuid::nil()).await.report;
        assert_eq!(
            (out.state, out.reason),
            (HealthState::Unavailable, Some(PartReason::NotConfigured))
        );
        assert!(out.fix.is_some());
        let out = DiskPart::new([]).read(Uuid::nil()).await.report;
        assert_eq!(out.reason, Some(PartReason::NotConfigured));
    }

    #[test]
    fn the_signing_key_states() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let none = signing_key_report(None, now);
        assert_eq!(
            (none.state, none.reason),
            (HealthState::Unavailable, Some(PartReason::NotInstalled))
        );
        let ok = signing_key_report(Some(now + RENEW_WARNING + Duration::from_secs(1)), now);
        assert_eq!(ok.state, HealthState::Ok);
        assert!(ok.counts["seconds_left"] > 0);
        let due = signing_key_report(Some(now + Duration::from_secs(3600)), now);
        assert_eq!(
            (due.state, due.reason),
            (HealthState::Attention, Some(PartReason::RenewalDue))
        );
        let past = signing_key_report(Some(now - Duration::from_secs(10)), now);
        assert_eq!(
            (past.state, past.reason),
            (HealthState::Failing, Some(PartReason::Expired))
        );
        assert_eq!(past.counts["seconds_left"], -10);
    }

    #[tokio::test]
    async fn the_collector_is_not_running() {
        let out = CollectorPart.read(Uuid::nil()).await.report;
        assert_eq!(
            (out.state, out.reason),
            (HealthState::Unavailable, Some(PartReason::NotRunning))
        );
    }

    fn space(free_gib: u64, total_gib: u64) -> Space {
        Space {
            setting: "KRISHIV_STORAGE_ROOT",
            free_bytes: free_gib * GIB,
            total_bytes: total_gib * GIB,
        }
    }

    #[test]
    fn the_disk_states() {
        let state = |s: &[Space]| {
            let out = disk_report(Some(s));
            (out.state, out.reason)
        };
        // 10 TB with 1.4 TB free, and 40 GiB half empty: both fine.
        assert_eq!(state(&[space(1400, 10_000)]).0, HealthState::Ok);
        assert_eq!(state(&[space(20, 40)]).0, HealthState::Ok);
        // Under 1 GiB always fails, whatever the share.
        assert_eq!(
            state(&[Space {
                setting: "KRISHIV_STORAGE_ROOT",
                free_bytes: GIB - 1,
                total_bytes: 2 * GIB
            }]),
            (HealthState::Failing, Some(PartReason::VeryLow))
        );
        // Under 5 % and 5 GiB fails; under 5 % alone does not.
        assert_eq!(
            state(&[space(4, 100)]),
            (HealthState::Failing, Some(PartReason::VeryLow))
        );
        assert_eq!(state(&[space(400, 10_000)]).0, HealthState::Ok);
        // Under 15 % and 20 GiB is attention.
        assert_eq!(
            state(&[space(10, 100)]),
            (HealthState::Attention, Some(PartReason::Low))
        );
        // The worst file system counts, with its own figures.
        let out = disk_report(Some(&[space(1400, 10_000), space(10, 100)]));
        assert_eq!(out.state, HealthState::Attention);
        assert_eq!(out.counts["free_percent"], 10);
        assert_eq!(
            out.counts["free_bytes"],
            i64::try_from(10 * GIB).unwrap_or_default()
        );
    }

    #[test]
    fn two_healthy_disks_are_judged_each_alone() {
        let authority = |free_mib: u64, total_gib: u64| Space {
            setting: "KRISHIV_AUTHORITY_DIR",
            free_bytes: free_mib * 1024 * 1024,
            total_bytes: total_gib * GIB,
        };
        // 10 TiB at 4 % free (about 400 GiB) and 50 GiB with 16 GiB free (32 %): each is fine alone, so the page is.
        let storage = space(400, 10 * 1024);
        let out = disk_report(Some(&[storage, authority(16 * 1024, 50)]));
        assert_eq!(out.state, HealthState::Ok, "{out:?}");
        assert_eq!(out.fix, None);
        // The same storage with 25 GiB holding 4.5 GiB free (18 %): still fine.
        let out = disk_report(Some(&[storage, authority(4608, 25)]));
        assert_eq!(out.state, HealthState::Ok, "{out:?}");
        // The low disk's own figures and its own setting in the fix line.
        let out = disk_report(Some(&[storage, authority(2048, 25)]));
        assert_eq!(
            (out.state, out.reason),
            (HealthState::Attention, Some(PartReason::Low))
        );
        assert_eq!(out.counts["free_percent"], 8);
        assert!(
            out.fix
                .as_deref()
                .is_some_and(|f| f.contains("KRISHIV_AUTHORITY_DIR")),
            "{out:?}"
        );
    }

    #[tokio::test]
    async fn the_disk_of_a_real_folder_is_read() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let out = DiskPart::new([(dir.path().to_owned(), "KRISHIV_STORAGE_ROOT")])
            .read(Uuid::nil())
            .await
            .report;
        assert_ne!(out.state, HealthState::Unavailable);
        assert!(out.counts.contains_key("free_bytes"));
        Ok(())
    }
}
