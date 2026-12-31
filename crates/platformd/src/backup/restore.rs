// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd restore`: a backup made into a new database beside the running one.
//!
//! [`Restorer::prepare`] does all that can fail before anything stops: it reads the backup, loads it, checks it and
//! applies the rules of a restore, so the database it leaves is one a service can start on, and is held. It never
//! touches the running installation's database, but for the time a dry run found a backup good. `krishiv-host restore`
//! makes the empty database before, and stops the services, renames the databases and puts the authority's folder in
//! place ([`put_authority`]) after. When [`Restorer::prepare`] fails, the new database is thrown away.

use std::ffi::OsStr;
use std::fmt;
use std::fs::Permissions;
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use jiff::Timestamp;
use krishiv_platform_backup::{BackupError, Kit, Manifest, Place, fetch_manifest};
use krishiv_platform_ext::storage::S3Store;
use krishiv_platform_identity::authority::{Authority, KEYS_FILE};
use krishiv_platform_store::restore::{self, Changed};
use krishiv_platform_store::{AUTHORITY_FINGERPRINT_KEY, StoreError};
use krishiv_platform_types::{BackupId, PlatformId};
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, PgConnection};
use uuid::Uuid;

use super::db::Ledger;
use super::load::{PG_RESTORE, compare, connect, has_tables, load};
use super::targets::BackupSettings;
use super::worker::database;
use crate::ext::Extensions;
use crate::migrate::OWNER_URL_FILE;
use crate::object_store::ObjectStoreConfig;
use crate::s3_transport::StoreTransport;
use crate::serve::{AUTHORITY_DIR, ServeError, XORG_URL_FILE, database_url};
use crate::settings_file::Settings;

/// What to restore, and where to.
#[derive(Debug, Clone)]
pub struct Wanted {
    /// The backup's id, or its folder.
    pub backup: String,
    /// The empty database, of the owner role.
    pub database: String,
    /// Only look whether the backup can be restored.
    pub dry_run: bool,
    /// Leave API tokens, compute report tokens and OAuth consents as the backup has them.
    pub keep_tokens: bool,
    /// Empty the tables of plug-ins that this binary does not have. Without it a backup with rows in them is refused.
    pub empty_plugins: bool,
}

/// What a restore made, for the admin.
#[derive(Debug)]
pub struct Report {
    /// The backup.
    pub backup: Uuid,
    /// The point the rows are from.
    pub taken_at: Timestamp,
    /// The backup's tables and their rows together.
    pub tables: usize,
    /// See `tables`.
    pub rows: u64,
    /// Whether the kit's keys are not the ones the backups of this machine are made with now.
    pub other_keys: bool,
    /// What was changed after the load; `None` for a dry run.
    pub changed: Option<Vec<Changed>>,
    /// Whether the tokens were kept.
    pub tokens_kept: bool,
    /// The emptied tables of plug-ins that this binary does not have.
    pub emptied: Vec<String>,
}

impl Report {
    fn changed(&self, table: &str) -> u64 {
        self.changed
            .iter()
            .flatten()
            .filter(|changed| changed.table == table)
            .map(|changed| changed.rows)
            .sum()
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "The backup {} is whole: {} tables, {} rows, as of {}.",
            self.backup, self.tables, self.rows, self.taken_at
        )?;
        if self.changed.is_none() {
            if !self.emptied.is_empty() {
                writeln!(
                    f,
                    "With --empty-plugins it is restored without the rows of {}.",
                    self.emptied.join(", ")
                )?;
            }
            return writeln!(f, "This was a dry run: nothing was restored.");
        }
        writeln!(
            f,
            "What was changed since {} is not in it. Members, roles and grants that were removed after that time are \
             back: remove them again.",
            self.taken_at
        )?;
        writeln!(
            f,
            "Passwords and sign-in providers are those of that time too, and agent suspensions, legal holds and trust \
             rules set since are gone. Before the release, change each password that was changed because it leaked, \
             and set the others again."
        )?;
        if self.tokens_kept {
            writeln!(
                f,
                "API tokens, compute report tokens and OAuth consents were kept: one revoked after that time \
                 works again."
            )?;
        } else {
            writeln!(
                f,
                "Suspended: {} API tokens, {} agent credentials, {} compute report tokens, {} OAuth consents. Make new \
                 ones; the old tokens are listed until the hold is released.",
                self.changed("api_tokens"),
                self.changed("agent_credentials"),
                self.changed("compute_report_tokens"),
                self.changed("oauth_consents")
            )?;
        }
        if !self.emptied.is_empty() {
            writeln!(
                f,
                "Emptied, as this program does not have their plug-ins: {}.",
                self.emptied.join(", ")
            )?;
        }
        if self.other_keys {
            writeln!(
                f,
                "This machine makes its backups with other keys than the kit's: run `krishiv-host backup init \
                 --replace` and keep the new kit."
            )?;
        }
        writeln!(
            f,
            "The installation starts held: people sign in, read and query, and nothing is deleted, expired or run on \
             a schedule until `krishiv-host restore release`."
        )
    }
}

/// What `platformd restore` works with.
pub struct Restorer {
    /// The running installation's database as its owner role.
    pub owner: PgConnectOptions,
    /// The same as the role of the backup list.
    pub xorg: PgConnectOptions,
    /// `pg_restore`.
    pub program: PathBuf,
    /// Where backups go.
    pub settings: BackupSettings,
    /// The installation's own object store.
    pub install: Option<ObjectStoreConfig>,
    /// The authority folder that [`put_authority`] will change, if this machine has one.
    pub authority: Option<PathBuf>,
}

impl fmt::Debug for Restorer {
    /// The rest holds passwords.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Restorer")
            .field("program", &self.program)
            .finish_non_exhaustive()
    }
}

impl Restorer {
    /// Reads the settings from the environment.
    ///
    /// # Errors
    /// [`ServeError::Config`] naming the setting that is missing or wrong.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, ServeError> {
        Ok(Self {
            owner: database_url(&var, OWNER_URL_FILE)?,
            xorg: database_url(&var, XORG_URL_FILE)?,
            program: var(PG_RESTORE)
                .filter(|path| !path.is_empty())
                .unwrap_or_else(|| "pg_restore".to_owned())
                .into(),
            settings: Settings::from_vars(&var)?.backup,
            install: ObjectStoreConfig::from_vars(&var)?,
            authority: authority_folder(&var).ok(),
        })
    }

    /// Loads the backup into the empty database, checks it and, unless this is a dry run, makes it ready to serve,
    /// held.
    ///
    /// # Errors
    /// [`ServeError`] with what is wrong with the kit, the backup or the database. The database is to be thrown away.
    pub async fn prepare(&self, wanted: &Wanted, kit: Kit) -> Result<Report, ServeError> {
        self.prepare_with(wanted, kit, &Extensions::open()).await
    }

    /// [`Restorer::prepare`], with the tables of the plug-ins of `ext`.
    ///
    /// # Errors
    /// As [`Restorer::prepare`].
    pub async fn prepare_with(
        &self,
        wanted: &Wanted,
        kit: Kit,
        ext: &Extensions,
    ) -> Result<Report, ServeError> {
        let place = place(&wanted.backup, &kit)?;
        let kit = Arc::new(kit);
        let (vault, manifest) = self.find(&kit, place).await?;
        fits(&manifest.platform_version, env!("CARGO_PKG_VERSION"))?;
        if manifest.authority_fingerprint != kit.authority_fingerprint() {
            return Err(other_authority());
        }
        let mut conn = connect(&self.owner, &wanted.database).await?;
        if has_tables(&mut conn).await.map_err(database)? {
            return Err(ServeError::Config(format!(
                "the database {} has tables: a backup is only restored into an empty one",
                wanted.database
            )));
        }
        let (taken_at, size) = (manifest.started_at, manifest.size_bytes());
        let version = manifest.platform_version.clone();
        let facts = load(
            &self.owner,
            &wanted.database,
            self.program.clone(),
            vault,
            Arc::clone(&kit),
            manifest,
        )
        .await?;
        compare(&mut conn, &facts.rows).await?;
        self.same_authority(&mut conn, &kit).await?;
        // The kit's own keys are the ones the backup was made with; the running installation may have newer ones.
        let mut report = Report {
            backup: place.backup_id,
            taken_at,
            tables: facts.rows.len(),
            rows: facts.rows.values().sum(),
            other_keys: false,
            changed: None,
            tokens_kept: wanted.keep_tokens,
            emptied: Vec::new(),
        };
        // Also in a dry run: a migration that cannot follow this backup is what it is to find.
        crate::migrate::apply(&self.owner.clone().database(&wanted.database), ext).await?;
        let linked = ext.linked();
        if wanted.empty_plugins {
            report.emptied = restore::empty_unlinked(&mut conn, &linked).await?;
        } else {
            let unlinked = restore::unlinked(&mut conn, &linked).await?;
            if !unlinked.is_empty() {
                // The flag does not help with the rows of a plug-in this binary has.
                let flag = if unlinked.newer.is_empty() {
                    ", or restore with --empty-plugins to go on without those rows"
                } else {
                    ""
                };
                return Err(ServeError::Config(format!("{unlinked}{flag}")));
            }
        }
        if wanted.dry_run {
            self.note_verified(place.backup_id).await;
            return Ok(report);
        }
        report.other_keys = self.machine_has_other_keys(&kit).await;
        let changed = restore::begin_with(
            &mut conn,
            restore::Restored {
                taken_at,
                restored_at: Timestamp::now(),
                keep_tokens: wanted.keep_tokens,
            },
            &linked,
        )
        .await?;
        report.changed = Some(changed);
        let mut ledger = Ledger::connect(&self.xorg.clone().database(&wanted.database))
            .await
            .map_err(database)?;
        // The dump was made while its own backup ran.
        let size = size
            .and_then(|size| i64::try_from(size).ok())
            .unwrap_or(i64::MAX);
        if !ledger
            .restored(place.backup_id, &version, size)
            .await
            .map_err(database)?
        {
            return Err(ServeError::Config(format!(
                "the restored database does not list its own backup {}",
                place.backup_id
            )));
        }
        if let Some(folder) = &self.authority {
            set_aside(folder, place.backup_id)?;
        }
        Ok(report)
    }

    /// The first store with the backup's manifest. The kit names the installation, so a clean machine finds it too.
    async fn find(
        &self,
        kit: &Kit,
        place: Place,
    ) -> Result<(S3Store<StoreTransport>, Manifest), ServeError> {
        let names = self.settings.names(self.install.is_some());
        if names.is_empty() {
            return Err(ServeError::Config(
                "no object store is configured to read backups from".to_owned(),
            ));
        }
        let mut looked = Vec::new();
        for target in names {
            let Some(store) = self
                .settings
                .open(&target.name, self.install.as_ref())
                .await?
            else {
                continue;
            };
            match fetch_manifest(&store, kit, place).await {
                Ok(manifest) => return Ok((store, manifest)),
                Err(e @ (BackupError::NoManifest { .. } | BackupError::Store(_))) => {
                    looked.push(format!("{}: {e}", target.name));
                }
                // The backup is here and is not to be trusted.
                Err(e) => return Err(refused(&e)),
            }
        }
        Err(ServeError::Config(format!(
            "the backup {} is in none of the stores ({})",
            place.backup_id,
            looked.join("; ")
        )))
    }

    /// Checks that the authority in the kit is the one the restored rows belong to: with another, no compute or
    /// member of the installation is trusted and `serve` does not start.
    async fn same_authority(
        &self,
        conn: &mut PgConnection,
        kit: &Arc<Kit>,
    ) -> Result<(), ServeError> {
        let setting = |rows: &[(String, String)], key: &str| {
            rows.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
        };
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT key, value FROM install_settings WHERE key IN ('org_id', $1)")
                .bind(AUTHORITY_FINGERPRINT_KEY)
                .fetch_all(conn)
                .await
                .map_err(database)?;
        let (Some(install), Some(recorded)) = (
            setting(&rows, "org_id"),
            setting(&rows, AUTHORITY_FINGERPRINT_KEY),
        ) else {
            return Err(ServeError::Config(
                "the backup is of an installation that was not set up yet".to_owned(),
            ));
        };
        let kit = Arc::clone(kit);
        tokio::task::spawn_blocking(move || holds(&kit, &install, &recorded))
            .await
            .map_err(|e| ServeError::Config(format!("reading the kit's authority: {e}")))?
    }

    /// Writes to the running installation that the backup can be restored. On a clean machine there is no row.
    async fn note_verified(&self, backup: Uuid) {
        let noted = async {
            let mut ledger = Ledger::connect(&self.xorg).await?;
            ledger.verified(backup).await
        };
        if let Err(e) = noted.await {
            let _ = writeln!(
                std::io::stderr().lock(),
                "platformd restore: the installation does not note that the backup was tried: {e}"
            );
        }
    }

    async fn machine_has_other_keys(&self, kit: &Kit) -> bool {
        let present = async {
            Ledger::connect(&self.xorg)
                .await?
                .setting(super::db::KEYS_FINGERPRINT_KEY)
                .await
        };
        // A clean machine has none, and needs new ones as well: the kit does not hold the worker's.
        present
            .await
            .ok()
            .flatten()
            .is_none_or(|present| present != kit.fingerprint().to_string())
    }
}

/// Ends the hold of the running installation. `None` when it is not held.
///
/// # Errors
/// [`ServeError`] when the owner's URL is missing or the database refused.
pub async fn release(
    var: impl Fn(&str) -> Option<String>,
) -> Result<Option<Vec<Changed>>, ServeError> {
    release_with(var, &Extensions::open()).await
}

/// [`release`], with the tables of the plug-ins of `ext`.
///
/// # Errors
/// As [`release`].
pub async fn release_with(
    var: impl Fn(&str) -> Option<String>,
    ext: &Extensions,
) -> Result<Option<Vec<Changed>>, ServeError> {
    let mut conn = database_url(&var, OWNER_URL_FILE)?
        .connect()
        .await
        .map_err(database)?;
    Ok(restore::release_with(&mut conn, Timestamp::now(), &ext.linked()).await?)
}

/// Whether the running installation is held.
///
/// # Errors
/// As [`release`].
pub async fn held(var: impl Fn(&str) -> Option<String>) -> Result<bool, ServeError> {
    let mut conn = database_url(&var, OWNER_URL_FILE)?
        .connect()
        .await
        .map_err(database)?;
    Ok(restore::held(&mut conn).await?)
}

/// Puts the kit's authority in the authority's folder. The one that is there is kept beside it as
/// `keys.json.before-<backup>`, and [`undo_authority`] puts it back. A second run changes nothing.
///
/// # Errors
/// [`ServeError::Config`] naming the file that could not be written.
pub fn put_authority(
    var: impl Fn(&str) -> Option<String>,
    backup: Uuid,
    kit: &Kit,
) -> Result<(), ServeError> {
    let folder = authority_folder(var)?;
    let keys = keys_of(kit)?;
    let file = folder.join(KEYS_FILE);
    let present = match std::fs::read(&file) {
        Ok(present) => Some(zeroize::Zeroizing::new(present)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(at(&file, &e)),
    };
    if present
        .as_ref()
        .is_some_and(|present| present.as_slice() == keys)
    {
        return Ok(());
    }
    if !folder.is_dir() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&folder)
            .map_err(|e| at(&folder, &e))?;
    }
    let before = before(&folder, backup);
    // Never over an older copy: a run that stopped after it was made found the same file.
    if let Some(present) = present
        && !before.exists()
    {
        replace(&before, &present)?;
    }
    replace(&file, keys)
}

/// Renames the copy that an earlier, finished restore of the same backup left, so that [`put_authority`] keeps the
/// present authority and an undo does not bring back the older one. It is a private key, so it is not deleted.
///
/// Done while the restore is prepared, although the operator may still say no: `put_authority` runs again when a restore
/// goes on, and could not tell this restore's copy from an older one. `krishiv-host restore` begins none while an earlier
/// one can still be undone, so nothing reads the older copy by then.
fn set_aside(folder: &Path, backup: Uuid) -> Result<(), ServeError> {
    let before = before(folder, backup);
    let mut aside = before.clone().into_os_string();
    aside.push(format!(".{}", Timestamp::now().as_microsecond()));
    match std::fs::rename(&before, &aside) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(at(&before, &e)),
        _ => Ok(()),
    }
}

/// Puts back the authority that [`put_authority`] kept, if it kept one.
///
/// # Errors
/// As [`put_authority`].
pub fn undo_authority(
    var: impl Fn(&str) -> Option<String>,
    backup: Uuid,
) -> Result<(), ServeError> {
    let folder = authority_folder(var)?;
    let before = before(&folder, backup);
    match std::fs::rename(&before, folder.join(KEYS_FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(at(&before, &e)),
        _ => Ok(()),
    }
}

/// Whether the kit's authority opens for the organization `install` and is the `recorded` one. It works on files.
fn holds(kit: &Kit, install: &str, recorded: &str) -> Result<(), ServeError> {
    // `Authority::open` refuses a folder that others may read, and a plain `tempdir` follows the umask.
    let folder = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|e| ServeError::Config(format!("a temporary folder: {e}")))?;
    write_owner_only(&folder.path().join(KEYS_FILE), keys_of(kit)?)?;
    let opened = match Authority::open(folder.path(), install, SystemTime::now()) {
        // `serve` renews it when it starts. It was valid when the kit was made.
        Err(e) if e.is_renewable_issuer() => {
            Authority::open(folder.path(), install, kit.made_at().into())
        }
        opened => opened,
    }?;
    if opened.root_sha256()? == recorded && kit.authority_fingerprint() == recorded {
        Ok(())
    } else {
        Err(other_authority())
    }
}

fn authority_folder(var: impl Fn(&str) -> Option<String>) -> Result<PathBuf, ServeError> {
    var(AUTHORITY_DIR)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| ServeError::Config(format!("{AUTHORITY_DIR} is not set")))
}

fn before(folder: &Path, backup: Uuid) -> PathBuf {
    folder.join(format!("{KEYS_FILE}.before-{backup}"))
}

fn keys_of(kit: &Kit) -> Result<&[u8], ServeError> {
    kit.authority()
        .find(|(name, _)| *name == KEYS_FILE)
        .map(|(_, bytes)| bytes)
        .ok_or_else(|| ServeError::Config(format!("the kit has no {KEYS_FILE}")))
}

/// Writes `bytes` to a new file beside `file` and renames it, so that `file` is whole at every moment.
fn replace(file: &Path, bytes: &[u8]) -> Result<(), ServeError> {
    let mut name = file
        .file_name()
        .unwrap_or_else(|| OsStr::new(""))
        .to_owned();
    name.push(".restoring");
    let new = file.with_file_name(name);
    match std::fs::remove_file(&new) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(at(&new, &e)),
        _ => {}
    }
    write_owner_only(&new, bytes)?;
    std::fs::rename(&new, file).map_err(|e| at(file, &e))?;
    let folder = file.parent().unwrap_or(file);
    std::fs::File::open(folder)
        .and_then(|folder| folder.sync_all())
        .map_err(|e| at(folder, &e))
}

fn write_owner_only(file: &Path, bytes: &[u8]) -> Result<(), ServeError> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)
        .and_then(|mut out| {
            out.write_all(bytes)?;
            out.sync_all()
        })
        .map_err(|e| at(file, &e))
}

fn at(path: &Path, error: &std::io::Error) -> ServeError {
    ServeError::Config(format!("{}: {error}", path.display()))
}

fn refused(error: &BackupError) -> ServeError {
    ServeError::Config(error.to_string())
}

fn other_authority() -> ServeError {
    ServeError::Config(
        "the install authority in the kit is not the one of the backup: use the kit that was made after the \
         authority last changed"
            .to_owned(),
    )
}

/// The UUID of an id as the API writes it (`bkp_…`, `tbl_…`) or as a folder of the store and a report do (the UUID).
pub(crate) fn uuid_of<T: PlatformId>(text: &str) -> Option<Uuid> {
    text.parse::<T>()
        .map(|id| id.as_uuid())
        .or_else(|_| Uuid::try_parse(text))
        .ok()
}

/// The backup `named` by its id, or by its folder `…/<installation>/<backup>`.
fn place(named: &str, kit: &Kit) -> Result<Place, ServeError> {
    let wrong = || {
        ServeError::Config(format!(
            "`{named}` is no backup's id and no backup's folder"
        ))
    };
    let mut parts = named.trim_end_matches('/').rsplit('/');
    let backup_id = parts
        .next()
        .and_then(uuid_of::<BackupId>)
        .ok_or_else(wrong)?;
    let installation_id = match parts.next() {
        None => kit.installation_id(),
        Some(id) => Uuid::try_parse(id).map_err(|_| wrong())?,
    };
    if installation_id != kit.installation_id() {
        return Err(refused(&BackupError::OtherInstallation {
            kit: kit.installation_id(),
            backup: installation_id,
        }));
    }
    Ok(Place {
        installation_id,
        backup_id,
    })
}

/// `major.minor` and the patch of a version; what follows a `-` or `+` does not count.
fn version(text: &str) -> Option<((u64, u64), u64)> {
    let mut numbers = text
        .split(['-', '+'])
        .next()?
        .split('.')
        .map(|n| n.parse().ok());
    let found = ((numbers.next()??, numbers.next()??), numbers.next()??);
    numbers.next().is_none().then_some(found)
}

/// A backup is restored by its own minor version, at its patch or a newer one.
fn fits(backup: &str, own: &str) -> Result<(), ServeError> {
    match (version(backup), version(own)) {
        (Some((minor, patch)), Some((own_minor, own_patch)))
            if minor == own_minor && own_patch >= patch =>
        {
            Ok(())
        }
        _ => Err(StoreError::Release(format!(
            "the backup was made by version {backup} and this is {own}: install {backup}, restore, then upgrade"
        ))
        .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_needs_its_own_minor_version_at_its_patch_or_newer() {
        for (backup, own) in [
            ("0.3.1", "0.3.1"),
            ("0.3.1", "0.3.2"),
            ("0.3.0-rc.1", "0.3.0"),
        ] {
            assert!(fits(backup, own).is_ok(), "{backup} by {own}");
        }
        for (backup, own) in [
            ("0.3.2", "0.3.1"),
            ("0.2.9", "0.3.0"),
            ("0.4.0", "0.3.9"),
            ("x", "0.3.0"),
        ] {
            let said = fits(backup, own).err().map(|e| e.to_string());
            assert!(
                said.as_ref()
                    .is_some_and(|said| said.contains(&format!("install {backup}"))),
                "{backup} by {own}: {said:?}"
            );
        }
    }

    #[test]
    fn a_backup_is_named_by_either_form_of_its_id_or_by_its_folder()
    -> Result<(), Box<dyn std::error::Error>> {
        let (installation, backup) = (Uuid::now_v7(), Uuid::now_v7());
        let (_, kit) = krishiv_platform_backup::new_keys(
            installation,
            Timestamp::now(),
            vec![(KEYS_FILE.to_owned(), b"kit".to_vec())],
            "f".to_owned(),
        )?;
        let typed = BackupId::from_uuid(backup).to_string();
        assert!(typed.starts_with("bkp_"), "{typed}");
        for named in [
            backup.to_string(),
            typed.clone(),
            format!("{installation}/{backup}"),
            format!("s3://b/_krishiv_backups/{installation}/{backup}/"),
        ] {
            let found = place(&named, &kit)?;
            assert_eq!(
                (found.installation_id, found.backup_id),
                (installation, backup),
                "{named}"
            );
        }
        let table = typed.replacen("bkp_", "tbl_", 1);
        for named in ["", "bkp_", "x", table.as_str()] {
            assert!(place(named, &kit).is_err(), "{named}");
        }
        assert!(place(&format!("{}/{backup}", Uuid::now_v7()), &kit).is_err());
        Ok(())
    }

    #[test]
    fn the_authority_is_put_in_place_once_and_put_back() -> Result<(), Box<dyn std::error::Error>> {
        let base = tempfile::tempdir()?;
        let folder = base.path().join("authority");
        std::fs::create_dir(&folder)?;
        let file = folder.join(KEYS_FILE);
        std::fs::write(&file, b"present")?;
        let dir = folder.to_str().ok_or("path")?.to_owned();
        let var = |name: &str| (name == AUTHORITY_DIR).then(|| dir.clone());
        let keys = krishiv_platform_backup::new_keys(
            Uuid::new_v4(),
            Timestamp::now(),
            vec![(KEYS_FILE.to_owned(), b"kit".to_vec())],
            "f".to_owned(),
        )?;
        let (backup, kit) = (Uuid::new_v4(), keys.1);
        for _ in 0..2 {
            put_authority(var, backup, &kit)?;
            assert_eq!(std::fs::read(&file)?, b"kit");
            assert_eq!(std::fs::read(before(&folder, backup))?, b"present");
        }
        for _ in 0..2 {
            undo_authority(var, backup)?;
            assert_eq!(std::fs::read(&file)?, b"present");
        }
        assert_eq!(std::fs::read_dir(&folder)?.count(), 1);

        // Restored and released, then new keys, then the same backup again: the undo brings back the new keys.
        put_authority(var, backup, &kit)?;
        std::fs::write(&file, b"newer")?;
        set_aside(&folder, backup)?;
        put_authority(var, backup, &kit)?;
        undo_authority(var, backup)?;
        assert_eq!(std::fs::read(&file)?, b"newer");
        assert_eq!(std::fs::read_dir(&folder)?.count(), 2);
        set_aside(&folder, backup)?;
        Ok(())
    }
}
