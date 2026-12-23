// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd backup-worker` against a real Postgres and a real MinIO: what it leaves in the store and in the
//! database when a backup ends well, fails, is stopped, or was left running, and what it deletes.
//!
//! `pg_dump` is a script here: the machine of a test need not have one as new as its server. That a dump of the
//! backup role holds every row is checked where the image is built.

use std::error::Error;
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_backup::{
    BackupError, Kit, Place, Vault as _, WorkerKeys, fetch_manifest, new_keys, open,
};
use krishiv_platform_ext::storage::{BACKUPS_FOLDER, Prefix, S3Store};
use krishiv_platform_ext_tests::minio::{ENDPOINT_VAR, Minio, REGION};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use platformd::backup::db::{INSTALLATION_ID_KEY, KEYS_FINGERPRINT_KEY};
use platformd::backup::dump::Source;
use platformd::backup::targets::{BackupSettings, INSTALL};
use platformd::backup::worker::{Worker, before_upgrade};
use platformd::migrate;
use platformd::object_store::ObjectStoreConfig;
use platformd::s3_transport::StoreTransport;
use platformd::serve::{ServeError, XORG_URL_FILE};
use sqlx::{ConnectOptions as _, PgConnection};
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};
use uuid::{NoContext, Timestamp as UuidTime, Uuid};

type TestResult = Result<(), Box<dyn Error>>;

/// What the script writes as its dump.
const DUMP: &str = "the dump of a test";
/// The longest any step of a test may take.
const PATIENCE: Duration = Duration::from_secs(60);

/// An install with backups set up.
struct Install {
    db: TestDb,
    admin: PgConnection,
    minio: Minio,
    files: tempfile::TempDir,
    id: Uuid,
    kit: Kit,
}

impl Install {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let mut admin = db.connect_admin().await?;
        let files = tempfile::tempdir()?;
        let id = Uuid::now_v7();
        let (worker, kit) = new_keys(
            id,
            Timestamp::now(),
            [("root.pem".to_owned(), b"root".to_vec())],
            "a fingerprint".to_owned(),
        )?;
        std::fs::write(files.path().join("worker.key"), &*worker)?;
        sqlx::query("INSERT INTO install_settings (key, value) VALUES ($1, $2), ($3, $4)")
            .bind(INSTALLATION_ID_KEY)
            .bind(id.to_string())
            .bind(KEYS_FINGERPRINT_KEY)
            .bind(kit.fingerprint().as_str())
            .execute(&mut admin)
            .await?;
        Ok(Self {
            db,
            admin,
            minio: Minio::new().await.map_err(|e| -> Box<dyn Error> { e })?,
            files,
            id,
            kit,
        })
    }

    /// A worker whose `pg_dump` is `script`.
    fn worker(&self, script: &str) -> Result<Worker, Box<dyn Error>> {
        let program = self
            .files
            .path()
            .join(format!("pg_dump-{}", Uuid::now_v7()));
        std::fs::write(&program, format!("#!/bin/sh\n{script}\n"))?;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700))?;
        Ok(Worker {
            ledger: self.db.options(Role::CrossOrg),
            source: Source::new(self.db.options(Role::Backup), program)?,
            keys: Arc::new(WorkerKeys::read(&self.files.path().join("worker.key"))?),
            settings: BackupSettings::default(),
            settings_file: Some("[backup]\n".to_owned()),
            install: Some(self.own_store()?),
        })
    }

    fn own_store(&self) -> Result<ObjectStoreConfig, Box<dyn Error>> {
        let key = self.minio.root_key();
        Ok(ObjectStoreConfig {
            endpoint: std::env::var(ENDPOINT_VAR)?
                .trim_end_matches('/')
                .to_owned(),
            public_endpoint: None,
            bucket: self.minio.bucket().to_owned(),
            make_bucket: false,
            region: REGION.to_owned(),
            access_key_id: key.access_key_id.clone(),
            secret_access_key: key.secret_access_key.clone(),
        })
    }

    /// The store as the worker sees it.
    fn vault(&self) -> Result<S3Store<StoreTransport>, Box<dyn Error>> {
        BackupSettings::default()
            .store(INSTALL, Some(&self.own_store()?))?
            .ok_or_else(|| "the install has a store".into())
    }

    fn place(&self, backup_id: Uuid) -> Place {
        Place {
            installation_id: self.id,
            backup_id,
        }
    }

    /// How many files the store has of the backup.
    async fn files_of(&self, backup_id: Uuid) -> Result<usize, Box<dyn Error>> {
        Ok(self
            .vault()?
            .list(&self.place(backup_id).folder()?)
            .await?
            .len())
    }

    /// Writes one part of a backup that has no manifest.
    async fn leave_a_part(&self, place: Place) -> TestResult {
        let key = format!(
            "{BACKUPS_FOLDER}/{}/{}/part-00001",
            place.installation_id, place.backup_id
        );
        self.vault()?
            .put_new(&Prefix::key(&key)?, b"a part".to_vec())
            .await?;
        Ok(())
    }

    /// `platformd backup now --upgrade`.
    async fn upgrade_backup(&self) -> Result<Result<Uuid, ServeError>, Box<dyn Error>> {
        let file = self.files.path().join("xorg-url");
        let url = self.db.options(Role::CrossOrg).to_url_lossy();
        std::fs::write(&file, url.as_str())?;
        let file = file.to_string_lossy().into_owned();
        let asked = before_upgrade(|name| (name == XORG_URL_FILE).then(|| file.clone()));
        Ok(timeout(PATIENCE, asked).await?)
    }

    async fn queue(&mut self, trigger: &str) -> Result<Uuid, sqlx::Error> {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO backups (id, trigger, target) VALUES ($1, $2, 'install')")
            .bind(id)
            .bind(trigger)
            .execute(&mut self.admin)
            .await?;
        Ok(id)
    }

    /// The backup's state and reason; `None` when it is not on the list.
    async fn row(&mut self, id: Uuid) -> Result<Option<(String, Option<String>)>, sqlx::Error> {
        sqlx::query_as("SELECT state, reason FROM backups WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut self.admin)
            .await
    }

    /// Waits until the backup is in `state`.
    async fn reaches(&mut self, id: Uuid, state: &str) -> TestResult {
        timeout(PATIENCE, async {
            loop {
                if self.row(id).await?.is_some_and(|(now, _)| now == state) {
                    return Ok(());
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await?
    }

    /// Runs `worker` until the backup is in `state`, then stops it.
    async fn run_until(&mut self, worker: Worker, id: Uuid, state: &str) -> TestResult {
        let (stop, stopped) = oneshot::channel::<()>();
        let running = tokio::spawn(async move {
            worker
                .run(async {
                    let _ = stopped.await;
                })
                .await
        });
        let reached = self.reaches(id, state).await;
        // A worker that ended by itself has the better words for what went wrong.
        let _ = stop.send(());
        timeout(PATIENCE, running).await???;
        reached
    }

    /// The outcomes of `action` in the install's audit list, for the backup.
    async fn audited(&mut self, action: &str, id: Uuid) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT outcome FROM install_audit_records WHERE action = $1 AND object_id = $2 ORDER BY at",
        )
        .bind(action)
        .bind(id.to_string())
        .fetch_all(&mut self.admin)
        .await
    }
}

fn failed(reason: &str) -> Option<(String, Option<String>)> {
    Some(("failed".to_owned(), Some(reason.to_owned())))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_opens_with_the_kit_and_says_what_it_holds() -> TestResult {
    let mut install = Install::new().await?;
    let id = install.queue("schedule").await?;
    let said = install.files.path().join("said");
    let worker = install.worker(&format!(
        "echo \"$@\" > {said}; printf '{DUMP}'",
        said = said.display()
    ))?;
    install.run_until(worker, id, "complete").await?;

    let vault = install.vault()?;
    let manifest = fetch_manifest(&vault, &install.kit, install.place(id)).await?;
    let schedule_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM backup_schedule")
        .fetch_one(&mut install.admin)
        .await?;
    let size: i64 = sqlx::query_scalar("SELECT size_bytes FROM backups WHERE id = $1")
        .bind(id)
        .fetch_one(&mut install.admin)
        .await?;
    assert_eq!(manifest.size_bytes(), u64::try_from(size).ok());
    assert_eq!(schedule_rows, 1);

    let kit = install.kit;
    let runtime = tokio::runtime::Handle::current();
    let (facts, dump) = tokio::task::spawn_blocking(move || {
        let mut opened = open(&vault, runtime, &kit, &manifest)?;
        let mut dump = String::new();
        opened
            .read_to_string(&mut dump)
            .map_err(|e| BackupError::from_stream("reading the test's backup", e))?;
        Ok::<_, BackupError>((opened.facts, dump))
    })
    .await??;
    assert_eq!(dump, DUMP);
    assert_eq!(facts.settings_file.as_deref(), Some("[backup]\n"));
    let counted = serde_json::to_value(&facts.rows)?.to_string();
    assert!(counted.contains("backup_schedule"), "{counted}");

    // Every process of the machine can read the arguments.
    let said = std::fs::read_to_string(said)?;
    assert!(said.contains("--snapshot="), "{said}");
    assert!(!said.contains("krishiv-platform-test"), "{said}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pg_dump_that_fails_leaves_no_file_and_the_next_backup_is_good() -> TestResult {
    let mut install = Install::new().await?;
    let id = install.queue("schedule").await?;
    let worker = install.worker("printf 'half a dump'; echo 'no space' >&2; exit 1")?;
    install.run_until(worker, id, "failed").await?;
    assert_eq!(install.row(id).await?, failed("dump_failed"));
    assert_eq!(install.files_of(id).await?, 0);
    assert_eq!(install.audited("backup.finish", id).await?, ["failed"]);

    let next = install.queue("schedule").await?;
    let worker = install.worker(&format!("printf '{DUMP}'"))?;
    install.run_until(worker, next, "complete").await?;
    assert_eq!(install.audited("backup.finish", next).await?, ["allowed"]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_worker_records_the_backup_as_interrupted() -> TestResult {
    let mut install = Install::new().await?;
    let id = install.queue("schedule").await?;
    let worker = install.worker("printf 'half a dump'; exec /bin/sleep 600")?;
    // `running` is reached before the dump has ended, so the worker is stopped in the middle of it.
    install.run_until(worker, id, "running").await?;
    assert_eq!(install.row(id).await?, failed("interrupted"));
    let found = fetch_manifest(&install.vault()?, &install.kit, install.place(id)).await;
    assert!(
        matches!(found, Err(BackupError::NoManifest { .. })),
        "{found:?}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_a_gone_worker_left_is_named_by_migrate_and_failed_at_the_next_start() -> TestResult
{
    let mut install = Install::new().await?;
    let id = install.queue("schedule").await?;
    sqlx::query("UPDATE backups SET state = 'running', started_at = now() WHERE id = $1")
        .bind(id)
        .execute(&mut install.admin)
        .await?;
    // The migration cannot be made to fail by a dump here, so it fails for another reason; the message is the same.
    sqlx::query("UPDATE _sqlx_migrations SET checksum = '\\x00' WHERE version = (SELECT max(version) FROM _sqlx_migrations)")
        .execute(&mut install.admin)
        .await?;
    let refused = migrate::run(&install.db.options(Role::Owner)).await;
    assert!(
        matches!(&refused, Err(ServeError::Config(e)) if e.contains(&id.to_string())),
        "{refused:?}"
    );

    let worker = install.worker(&format!("printf '{DUMP}'"))?;
    install.run_until(worker, id, "failed").await?;
    assert_eq!(install.row(id).await?, failed("interrupted"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_good_backup_expires_the_oldest_and_never_an_upgrades() -> TestResult {
    let mut install = Install::new().await?;
    sqlx::query("UPDATE backup_schedule SET keep = 1")
        .execute(&mut install.admin)
        .await?;
    let mut ids = Vec::new();
    for trigger in ["upgrade", "schedule", "schedule"] {
        let id = install.queue(trigger).await?;
        let worker = install.worker(&format!("printf '{DUMP}'"))?;
        install.run_until(worker, id, "complete").await?;
        ids.push(id);
    }
    let [upgrade, old, new] = ids[..] else {
        return Err("three backups were made".into());
    };
    assert_eq!(install.row(old).await?, None);
    assert_eq!(install.files_of(old).await?, 0);
    assert_eq!(install.audited("backup.expire", old).await?, ["allowed"]);
    for kept in [upgrade, new] {
        fetch_manifest(&install.vault()?, &install.kit, install.place(kept)).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missed_time_is_made_up_for_by_one_backup() -> TestResult {
    let mut install = Install::new().await?;
    sqlx::query("UPDATE backup_schedule SET enabled = true, next_at = now() - interval '3 days'")
        .execute(&mut install.admin)
        .await?;
    let worker = install.worker(&format!("printf '{DUMP}'"))?;
    let (stop, stopped) = oneshot::channel::<()>();
    let running = tokio::spawn(async move {
        worker
            .run(async {
                let _ = stopped.await;
            })
            .await
    });
    let made = timeout(PATIENCE, async {
        loop {
            let made: Vec<(String, String)> = sqlx::query_as("SELECT trigger, state FROM backups")
                .fetch_all(&mut install.admin)
                .await?;
            if made.iter().any(|(_, state)| state == "complete") {
                return Ok::<_, sqlx::Error>(made);
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let _ = stop.send(());
    timeout(PATIENCE, running).await???;
    assert_eq!(made??, [("schedule".to_owned(), "complete".to_owned())]);
    let ahead: bool = sqlx::query_scalar("SELECT next_at > now() FROM backup_schedule")
        .fetch_one(&mut install.admin)
        .await?;
    assert!(ahead);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_without_an_installation_id_or_of_another_role_says_what_to_do() -> TestResult {
    let mut install = Install::new().await?;
    let mut worker = install.worker("exit 1")?;
    worker.ledger = install.db.options(Role::App);
    let refused = worker.run(std::future::pending()).await;
    assert!(matches!(refused, Err(ServeError::Store(_))), "{refused:?}");

    sqlx::query("DELETE FROM install_settings WHERE key = $1")
        .bind(INSTALLATION_ID_KEY)
        .execute(&mut install.admin)
        .await?;
    let refused = install.worker("exit 1")?.run(std::future::pending()).await;
    assert!(
        matches!(&refused, Err(ServeError::Config(e)) if e.contains("krishiv-host backup init")),
        "{refused:?}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_with_replaced_keys_stops_before_the_next_backup() -> TestResult {
    let mut install = Install::new().await?;
    let worker = install.worker("exit 1")?;
    let running = tokio::spawn(async move { worker.run(std::future::pending()).await });
    // Longer than a few of the worker's rounds: with the present keys it goes on.
    sleep(Duration::from_secs(3)).await;
    assert!(!running.is_finished());
    sqlx::query("UPDATE install_settings SET value = 'new keys' WHERE key = $1")
        .bind(KEYS_FINGERPRINT_KEY)
        .execute(&mut install.admin)
        .await?;
    for refused in [
        timeout(PATIENCE, running).await??,
        install.worker("exit 1")?.run(std::future::pending()).await,
    ] {
        assert!(
            matches!(&refused, Err(ServeError::Config(e)) if e.contains("backup init --replace")),
            "{refused:?}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dump_with_another_roles_url_is_refused() -> TestResult {
    let mut install = Install::new().await?;
    let id = install.queue("schedule").await?;
    let mut worker = install.worker("exit 1")?;
    // The cross-organization role reads under policies, and a dump would leave rows out without an error.
    worker.source = Source::new(install.db.options(Role::CrossOrg), PathBuf::from("true"))?;
    install.run_until(worker, id, "failed").await?;
    assert_eq!(install.row(id).await?, failed("dump_failed"));
    assert_eq!(install.files_of(id).await?, 0);
    Ok(())
}

/// An id made `hours` ago.
fn made_ago(hours: u64) -> Result<Uuid, Box<dyn Error>> {
    let now = u64::try_from(Timestamp::now().as_second())?;
    Ok(Uuid::new_v7(UuidTime::from_unix(
        NoContext,
        now - hours * 3600,
        0,
    )))
}

#[tokio::test(flavor = "multi_thread")]
async fn parts_without_a_manifest_go_after_a_day_and_nobody_elses_do() -> TestResult {
    let mut install = Install::new().await?;
    let (old, recent) = (made_ago(25)?, made_ago(23)?);
    let another = Place {
        installation_id: Uuid::now_v7(),
        backup_id: old,
    };
    for place in [install.place(old), install.place(recent), another] {
        install.leave_a_part(place).await?;
    }
    let id = install.queue("schedule").await?;
    let worker = install.worker(&format!("printf '{DUMP}'"))?;
    install.run_until(worker, id, "complete").await?;
    assert_eq!(install.files_of(old).await?, 0);
    assert_eq!(install.files_of(recent).await?, 1);
    assert_eq!(install.vault()?.list(&another.folder()?).await?.len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upgrade_gets_its_backup_after_the_one_that_was_asked_for_before() -> TestResult {
    let mut install = Install::new().await?;
    let without_a_worker = install.upgrade_backup().await?;
    assert!(
        matches!(&without_a_worker, Err(ServeError::Config(e)) if e.contains("no backup worker is running")),
        "{without_a_worker:?}"
    );

    let before = install.queue("schedule").await?;
    let worker = install.worker(&format!("printf '{DUMP}'"))?;
    let (stop, stopped) = oneshot::channel::<()>();
    let running = tokio::spawn(async move {
        worker
            .run(async {
                let _ = stopped.await;
            })
            .await
    });
    // The worker holds its lock by the time it has taken a backup.
    install.reaches(before, "complete").await?;
    let first_open = install.queue("schedule").await?;
    let made = install.upgrade_backup().await?;
    let _ = stop.send(());
    timeout(PATIENCE, running).await???;
    let id = made?;
    assert_eq!(
        install.row(first_open).await?,
        Some(("complete".to_owned(), None))
    );
    assert_eq!(install.row(id).await?, Some(("complete".to_owned(), None)));
    let trigger: String = sqlx::query_scalar("SELECT trigger FROM backups WHERE id = $1")
        .bind(id)
        .fetch_one(&mut install.admin)
        .await?;
    assert_eq!(trigger, "upgrade");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn while_the_install_is_held_only_an_asked_for_backup_is_made_and_none_goes() -> TestResult {
    let mut install = Install::new().await?;
    let leftover = made_ago(25)?;
    install.leave_a_part(install.place(leftover)).await?;
    sqlx::query(
        "UPDATE backup_schedule SET keep = 1, enabled = true, next_at = now() - interval '1 day'",
    )
    .execute(&mut install.admin)
    .await?;
    install.db.hold(Timestamp::now()).await?;
    let mut ids = Vec::new();
    for _ in 0..2 {
        let id = install.queue("schedule").await?;
        let worker = install.worker(&format!("printf '{DUMP}'"))?;
        install.run_until(worker, id, "complete").await?;
        ids.push(id);
    }
    for id in &ids {
        assert!(install.row(*id).await?.is_some(), "one was expired");
    }
    assert_eq!(install.files_of(leftover).await?, 1);
    let made: i64 = sqlx::query_scalar("SELECT count(*) FROM backups")
        .fetch_one(&mut install.admin)
        .await?;
    assert_eq!(made, 2, "the schedule waits for the release");

    install.db.release(Timestamp::now()).await?;
    let id = install.queue("schedule").await?;
    let worker = install.worker(&format!("printf '{DUMP}'"))?;
    install.run_until(worker, id, "complete").await?;
    assert_eq!(install.files_of(leftover).await?, 0);
    Ok(())
}
