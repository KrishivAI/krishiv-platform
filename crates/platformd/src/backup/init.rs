// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd backup init` and `backup kit`: the keys of the install's backups and the kit that opens them (0.3
//! backup design, section 3).
//!
//! Neither writes a file. The two texts go to standard output and `krishiv-host` writes each to its own file: the
//! container has no folder for them, and the kit must not stay on a volume of the machine it is to outlive. What
//! the database keeps is not secret: the installation's id and two fingerprints.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::Timestamp;
use krishiv_platform_backup::{BackupError, Kit, new_keys};
use krishiv_platform_identity::authority::KEYS_FILE;
use krishiv_platform_jobs::cron::Schedule;
use krishiv_platform_store::{Store, StoreConfig};
use krishiv_platform_telemetry::metrics::Metrics;
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, Connection};
use zeroize::Zeroizing;

use super::db::{BackupRole, Ledger, Recorded};
use super::worker::{NOT_SET_UP, database};
use crate::install_authority::InstallAuthority;
use crate::serve::{
    ACQUIRE_TIMEOUT, APP_URL_FILE, AUTHORITY_DIR, ServeError, XORG_URL_FILE, database_url,
};

/// Said of a kit whose keys are no longer the install's.
const REPLACED: &str =
    "the kit is of keys this install has replaced: give the kit made with the present ones";

/// The two texts of a new pair of keys. Each is shown once and kept nowhere here.
pub struct NewKeys {
    /// The worker's key file, one line without its end.
    pub worker: Zeroizing<Vec<u8>>,
    /// The kit's file.
    pub kit: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for NewKeys {
    /// Both fields hold private keys, so neither is shown.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewKeys").finish_non_exhaustive()
    }
}

/// What both commands work with.
struct Host {
    ledger: Ledger,
    /// As `serve` connects: the schedule is the admin's, and the worker's role may not turn it on.
    app: PgConnectOptions,
    /// The authority's folder: file name and contents.
    authority: Vec<(String, Vec<u8>)>,
    authority_fingerprint: String,
}

/// Makes the keys of the backups from now on and records their fingerprint. The first pair also turns the schedule
/// on; a later one leaves it as the admin has it.
///
/// Without `replace` it refuses once a backup exists: a new pair cannot open it, so the change must be asked for by
/// name. Before the first backup a second run is harmless, and is how a set-up that stopped half way is finished.
///
/// # Errors
/// [`ServeError::Config`] with what to do, when the install or its backup role is not ready or the keys would be
/// replaced unasked; else the error of the database or of the install authority.
pub async fn init(
    var: impl Fn(&str) -> Option<String>,
    replace: bool,
) -> Result<NewKeys, ServeError> {
    let mut host = Host::from_vars(var).await?;
    match host.ledger.backup_role().await.map_err(database)? {
        BackupRole::Ready => {}
        BackupRole::Absent => {
            return Err(ServeError::Config(
                "the database has no role krishiv_platform_backup: a database admin runs what `platformd backup role-sql` prints, then gives the role LOGIN and a password".to_owned(),
            ));
        }
        BackupRole::NoLogin => {
            return Err(ServeError::Config(
                "the role krishiv_platform_backup cannot log in: a database admin gives it LOGIN and a password".to_owned(),
            ));
        }
    }
    if !replace && host.ledger.any_complete().await.map_err(database)? {
        return Err(ServeError::Config(
            "this install has backups, and new keys cannot open them: `krishiv-host backup init --replace` makes new keys for the backups from now on; keep the old kit for the old ones".to_owned(),
        ));
    }
    let id = host.ledger.installation_id().await.map_err(database)?;
    let (worker, kit) = new_keys(
        id,
        Timestamp::now(),
        host.authority,
        host.authority_fingerprint,
    )
    .map_err(|e| unusable(&e))?;
    let text = kit.to_text().map_err(|e| unusable(&e))?;
    let first = host
        .ledger
        .recorded_kit()
        .await
        .map_err(database)?
        .is_none();
    if first {
        turn_on(&host.app).await?;
    }
    host.ledger
        .record_kit(&Recorded {
            keys_fingerprint: kit.fingerprint().as_str().to_owned(),
            authority_fingerprint: kit.authority_fingerprint().to_owned(),
        })
        .await
        .map_err(database)?;
    Ok(NewKeys { worker, kit: text })
}

/// Turns the schedule on at its next time. Before the keys are recorded: a run that stops in between is repeated as a
/// first one, and until then the worker refuses to start.
async fn turn_on(app: &PgConnectOptions) -> Result<(), ServeError> {
    let mut conn = app.connect().await.map_err(database)?;
    let mut tx = conn.begin().await.map_err(database)?;
    let (cron, timezone): (String, String) =
        sqlx::query_as("SELECT cron, timezone FROM backup_schedule FOR UPDATE")
            .fetch_one(&mut *tx)
            .await
            .map_err(database)?;
    let next = Schedule::parse(&cron, &timezone)
        .map_err(|e| ServeError::Config(format!("the backup schedule: {e}")))?
        .next_after(Timestamp::now())
        .ok_or_else(|| ServeError::Config("the backup schedule has no next time".to_owned()))?;
    sqlx::query(
        "UPDATE backup_schedule SET enabled = true, next_at = $1::text::timestamptz, version = version + 1, \
         updated_at = now() WHERE NOT enabled",
    )
    .bind(next.at.to_string())
    .execute(&mut *tx)
    .await
    .map_err(database)?;
    tx.commit().await.map_err(database)
}

/// The kit `old` with the install authority as it is now. The keys stay the same, so the new kit opens every backup
/// the old one does.
///
/// # Errors
/// [`ServeError::Config`] when `old` is not a kit, or not the one of this install's keys; else as [`init`].
pub async fn kit(
    var: impl Fn(&str) -> Option<String>,
    old: &[u8],
) -> Result<Zeroizing<Vec<u8>>, ServeError> {
    let old = Kit::parse(old).map_err(|e| unusable(&e))?;
    let mut host = Host::from_vars(var).await?;
    let recorded = host
        .ledger
        .recorded_kit()
        .await
        .map_err(database)?
        .ok_or_else(|| ServeError::Config(NOT_SET_UP.to_owned()))?;
    if old.installation_id() != host.ledger.installation_id().await.map_err(database)? {
        return Err(ServeError::Config(
            "the kit is of another install".to_owned(),
        ));
    }
    if old.fingerprint().as_str() != recorded.keys_fingerprint {
        return Err(ServeError::Config(REPLACED.to_owned()));
    }
    let new = old
        .with_authority(Timestamp::now(), host.authority, host.authority_fingerprint)
        .map_err(|e| unusable(&e))?;
    let text = new.to_text().map_err(|e| unusable(&e))?;
    // `init --replace` may have run since the look above: this kit would open none of the later backups.
    let same = host
        .ledger
        .renew_kit(&Recorded {
            authority_fingerprint: new.authority_fingerprint().to_owned(),
            ..recorded
        })
        .await
        .map_err(database)?;
    if same {
        Ok(text)
    } else {
        Err(ServeError::Config(REPLACED.to_owned()))
    }
}

impl Host {
    async fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, ServeError> {
        let dir = var(AUTHORITY_DIR)
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| ServeError::Config(format!("{AUTHORITY_DIR} is not set")))?;
        let app = database_url(&var, APP_URL_FILE)?;
        let cross_org = database_url(&var, XORG_URL_FILE)?;
        let schedule = app.clone();
        let ledger = Ledger::connect(&cross_org).await.map_err(database)?;
        // Lazy: only the first two are opened, as the authority's own reads and writes do.
        let store = Store::connect_lazy(&StoreConfig {
            position: app.clone(),
            housekeeping: app.clone(),
            app,
            cross_org,
            app_max_connections: 1,
            cross_org_max_connections: 1,
            acquire_timeout: ACQUIRE_TIMEOUT,
        });
        let (authority, authority_fingerprint) = authority(store, &dir).await?;
        Ok(Self {
            ledger,
            app: schedule,
            authority,
            authority_fingerprint,
        })
    }
}

/// The authority's files and its fingerprint, after the check `serve` makes: the folder holds the recorded one.
async fn authority(
    store: Store,
    dir: &Path,
) -> Result<(Vec<(String, Vec<u8>)>, String), ServeError> {
    let authority = InstallAuthority::new(store, dir.to_owned(), Arc::new(Metrics::new()));
    let certificate = authority.program_certificate().await?.ok_or_else(|| {
        ServeError::Config(
            "the install has no first admin yet: finish its set-up, then set backups up".to_owned(),
        )
    })?;
    let fingerprint = certificate
        .authority()
        .root_sha256()
        .map_err(|e| ServeError::Config(format!("the install authority: {e}")))?;
    let keys = tokio::fs::read(dir.join(KEYS_FILE))
        .await
        .map_err(|e| ServeError::Config(format!("the install authority's {KEYS_FILE}: {e}")))?;
    Ok((vec![(KEYS_FILE.to_owned(), keys)], fingerprint))
}

fn unusable(error: &BackupError) -> ServeError {
    ServeError::Config(error.to_string())
}
