// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A backup made by the worker with a real `pg_dump` and restored by `platformd restore prepare` with a real
//! `pg_restore`, over a real Postgres and a real MinIO.
//!
//! The programs are `KRISHIV_PG_DUMP` and `KRISHIV_PG_RESTORE`, or the ones on the path. They must be at least as new
//! as the server. A machine without them says so and passes; in CI (`CI` is set) that is a failure.

use std::error::Error;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use krishiv_platform_backup::{
    Kit, Place, Vault as _, WorkerKeys, YOUNG, fetch_manifest, new_keys, put_manifest,
};
use krishiv_platform_ext::storage::{BACKUPS_FOLDER, Prefix};
use krishiv_platform_ext_tests::minio::{ENDPOINT_VAR, Minio, REGION};
use krishiv_platform_identity::authority::{Authority, KEYS_FILE};
use krishiv_platform_store::AUTHORITY_FINGERPRINT_KEY;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use platformd::backup::db::{INSTALLATION_ID_KEY, KEYS_FINGERPRINT_KEY};
use platformd::backup::dump::Source;
use platformd::backup::restore::{Report, Restorer, Wanted};
use platformd::backup::targets::{BackupSettings, INSTALL};
use platformd::backup::worker::Worker;
use platformd::object_store::{ObjectStoreConfig, StoreKeys};
use sqlx::PgConnection;
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const PATIENCE: Duration = Duration::from_secs(120);

/// `pg_dump` and `pg_restore`. A machine without them fails these tests: a test that did not run is not one that
/// passed.
fn programs() -> Result<(PathBuf, PathBuf), Box<dyn Error>> {
    let find = |var: &str, name: &str| {
        let program = std::env::var_os(var).map_or_else(|| PathBuf::from(name), PathBuf::from);
        Command::new(&program)
            .arg("--version")
            .output()
            .is_ok_and(|said| said.status.success())
            .then_some(program)
    };
    match (
        find("KRISHIV_PG_DUMP", "pg_dump"),
        find("KRISHIV_PG_RESTORE", "pg_restore"),
    ) {
        (Some(dump), Some(restore)) => Ok((dump, restore)),
        _ => Err(
            "this test needs pg_dump and pg_restore (KRISHIV_PG_DUMP, KRISHIV_PG_RESTORE)".into(),
        ),
    }
}

/// An install of two organizations, with one and two workspaces, and one complete backup.
struct Install {
    db: TestDb,
    admin: PgConnection,
    minio: Minio,
    id: Uuid,
    keys: Arc<WorkerKeys>,
    kit: Vec<u8>,
    backup: Uuid,
    program: PathBuf,
}

impl Install {
    async fn new(programs: (PathBuf, PathBuf)) -> Result<Self, Box<dyn Error>> {
        Self::with(programs, &[]).await
    }

    /// Also runs `more` as the owner before the backup is made.
    async fn with(
        (dump, program): (PathBuf, PathBuf),
        more: &[&'static str],
    ) -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let mut admin = db.connect_admin().await?;
        let id = Uuid::now_v7();
        let org = Uuid::now_v7().to_string();
        let files = tempfile::tempdir()?;
        // Whatever the umask: a folder others can write to is refused.
        std::fs::set_permissions(
            files.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )?;
        let (authority, _) = Authority::load_or_create(files.path(), &org, SystemTime::now())?;
        let root = authority.root_sha256()?;
        let keys = std::fs::read(files.path().join(KEYS_FILE))?;
        let (worker, kit) = new_keys(
            id,
            Timestamp::now(),
            [(KEYS_FILE.to_owned(), keys)],
            root.clone(),
        )?;
        let key_file = files.path().join("worker.key");
        std::fs::write(&key_file, &*worker)?;
        for (key, value) in [
            (INSTALLATION_ID_KEY, id.to_string()),
            (KEYS_FINGERPRINT_KEY, kit.fingerprint().as_str().to_owned()),
            (AUTHORITY_FINGERPRINT_KEY, root),
            ("org_id", org),
        ] {
            sqlx::query("INSERT INTO install_settings (key, value) VALUES ($1, $2)")
                .bind(key)
                .bind(value)
                .execute(&mut admin)
                .await?;
        }
        for (name, workspaces) in [("one", 1), ("two", 2)] {
            let org = Uuid::now_v7();
            sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
                .bind(org)
                .bind(name)
                .execute(&mut admin)
                .await?;
            for _ in 0..workspaces {
                let workspace = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO endpoint_labels (region, label) VALUES ('local', $1::text)",
                )
                .bind(workspace)
                .execute(&mut admin)
                .await?;
                sqlx::query(
                    "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
                     VALUES ($1, $2, $2::text, $2::text, $2::text, 'local')",
                )
                .bind(org)
                .bind(workspace)
                .execute(&mut admin)
                .await?;
            }
        }
        let mut owner = db.connect(Role::Owner).await?;
        for sql in more {
            sqlx::raw_sql(*sql).execute(&mut owner).await?;
        }
        let backup = Uuid::now_v7();
        sqlx::query("INSERT INTO backups (id, target, requested_by) VALUES ($1, 'install', $2)")
            .bind(backup)
            .bind(Uuid::now_v7())
            .execute(&mut admin)
            .await?;
        let mut install = Self {
            db,
            admin,
            minio: Minio::new().await.map_err(|e| -> Box<dyn Error> { e })?,
            id,
            keys: Arc::new(WorkerKeys::read(&key_file)?),
            kit: kit.to_text()?.to_vec(),
            backup,
            program,
        };
        let worker = Worker {
            ledger: install.db.options(Role::CrossOrg),
            source: Source::new(install.db.options(Role::Backup), dump)?,
            keys: Arc::clone(&install.keys),
            settings: BackupSettings::default(),
            settings_file: None,
            install: Some(install.own_store()?),
            state_dir: files.path().to_owned(),
            min_age: YOUNG,
        };
        let (stop, stopped) = oneshot::channel::<()>();
        let running = tokio::spawn(async move {
            worker
                .run(async {
                    let _ = stopped.await;
                })
                .await
        });
        let ended = timeout(PATIENCE, async {
            loop {
                let row: (String, Option<String>) =
                    sqlx::query_as("SELECT state, reason FROM backups WHERE id = $1")
                        .bind(backup)
                        .fetch_one(&mut install.admin)
                        .await?;
                if !matches!(row.0.as_str(), "queued" | "running") {
                    return Ok::<_, sqlx::Error>(row);
                }
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        let _ = stop.send(());
        timeout(PATIENCE, running).await???;
        assert_eq!(ended??, ("complete".to_owned(), None));
        Ok(install)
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
            keys: StoreKeys::Static,
            access_key_id: key.access_key_id.clone(),
            secret_access_key: key.secret_access_key.clone(),
        })
    }

    fn kit(&self) -> Result<Kit, Box<dyn Error>> {
        Ok(Kit::parse(&self.kit)?)
    }

    /// Restores the backup into a new database, which is the second value.
    async fn restore(
        &self,
        kit: Kit,
        dry_run: bool,
    ) -> Result<(Result<Report, String>, TestDb), Box<dyn Error>> {
        self.restore_as(kit, dry_run, false).await
    }

    async fn restore_as(
        &self,
        kit: Kit,
        dry_run: bool,
        empty_plugins: bool,
    ) -> Result<(Result<Report, String>, TestDb), Box<dyn Error>> {
        let new = TestDb::empty().await?;
        let database = new
            .options(Role::Owner)
            .get_database()
            .ok_or("a test's database has a name")?
            .to_owned();
        let restorer = Restorer {
            owner: self.db.options(Role::Owner),
            xorg: self.db.options(Role::CrossOrg),
            program: self.program.clone(),
            settings: BackupSettings::default(),
            install: Some(self.own_store()?),
            authority: None,
        };
        let wanted = Wanted {
            backup: self.backup.to_string(),
            database,
            dry_run,
            keep_tokens: false,
            empty_plugins,
        };
        let done = timeout(PATIENCE, restorer.prepare(&wanted, kit)).await?;
        Ok((done.map_err(|e| e.to_string()), new))
    }

    async fn verified(&mut self) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT verified_at IS NOT NULL FROM backups WHERE id = $1")
            .bind(self.backup)
            .fetch_one(&mut self.admin)
            .await
    }
}

/// Section 10, test 3: a backup of this schema is one that this schema's restore accepts.
#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_accepts_a_backup_made_now_and_the_install_notes_it() -> TestResult {
    let programs = programs()?;
    let mut install = Install::new(programs).await?;
    assert!(!install.verified().await?);
    let (done, new) = install.restore(install.kit()?, true).await?;
    let report = done?;
    assert!(report.changed.is_none());
    assert!(report.rows > 0, "{report}");
    assert!(install.verified().await?);
    let held: i64 = sqlx::query_scalar("SELECT count(*) FROM restore_epoch")
        .fetch_one(&mut new.connect_admin().await?)
        .await?;
    assert_eq!(held, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restored_database_is_held_and_lists_its_own_backup_as_complete() -> TestResult {
    let programs = programs()?;
    let mut install = Install::new(programs).await?;
    // Written after the backup: the running installation is not touched, and the new database does not have it.
    sqlx::query("INSERT INTO install_settings (key, value) VALUES ('after', 'x')")
        .execute(&mut install.admin)
        .await?;
    let (done, new) = install.restore(install.kit()?, false).await?;
    let report = done?;
    assert!(!report.other_keys, "{report}");
    assert!(report.to_string().contains("Suspended"), "{report}");

    let mut admin = new.connect_admin().await?;
    let (held, after): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM restore_epoch WHERE released_at IS NULL),
                (SELECT count(*) FROM install_settings WHERE key = 'after')",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!((held, after), (1, 0));
    // Section 10, test 1. `prepare` itself compares the counts of every table; these say that they are not all zero.
    let orgs: Vec<(String, i64)> = sqlx::query_as(
        "SELECT o.name, count(*) FROM organizations o JOIN workspaces w ON w.org_id = o.id
         GROUP BY o.name ORDER BY o.name",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(orgs, [("one".to_owned(), 1), ("two".to_owned(), 2)]);
    let (state, sized): (String, bool) = sqlx::query_as(
        "SELECT state, size_bytes > 0 AND verified_at IS NOT NULL FROM backups WHERE id = $1",
    )
    .bind(install.backup)
    .fetch_one(&mut admin)
    .await?;
    assert_eq!((state.as_str(), sized), ("complete", true));
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM install_audit_records WHERE action = 'backup.restore' AND object_id = $1",
    )
    .bind(install.backup.to_string())
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(audited, 1);
    let live: i64 = sqlx::query_scalar("SELECT count(*) FROM restore_epoch")
        .fetch_one(&mut install.admin)
        .await?;
    assert_eq!(live, 0);
    Ok(())
}

/// A plug-in made the table; this binary does not have it, so it does not know what must end in it.
#[tokio::test(flavor = "multi_thread")]
async fn rows_of_a_plugin_that_is_not_linked_are_refused_or_emptied() -> TestResult {
    const MADE: &[&str] = &[
        "CREATE TABLE ext_abc_keys (org_id uuid NOT NULL, id uuid NOT NULL, PRIMARY KEY (org_id, id)); \
         SELECT tenancy_apply('ext_abc_keys', 'organization'); \
         CREATE TABLE ext_abc_none (LIKE ext_abc_keys INCLUDING ALL, \
                                    FOREIGN KEY (org_id, id) REFERENCES ext_abc_keys); \
         SELECT tenancy_apply('ext_abc_none', 'organization');",
        "ALTER TABLE ext_abc_keys NO FORCE ROW LEVEL SECURITY; \
         INSERT INTO ext_abc_keys VALUES (gen_random_uuid(), gen_random_uuid()); \
         ALTER TABLE ext_abc_keys FORCE ROW LEVEL SECURITY;",
    ];
    let install = Install::with(programs()?, MADE).await?;
    for dry_run in [true, false] {
        let (done, _new) = install.restore(install.kit()?, dry_run).await?;
        let refused = done.err().ok_or("rows without a rule are refused")?;
        assert!(
            refused.contains("(ext_abc_keys)") && refused.contains("--empty-plugins"),
            "{refused}"
        );
    }
    // A dry run finds out whether the tables can be emptied.
    let (done, _new) = install.restore_as(install.kit()?, true, true).await?;
    let report = done?;
    assert_eq!(report.emptied, ["ext_abc_keys"]);
    assert!(
        report
            .to_string()
            .contains("without the rows of ext_abc_keys"),
        "{report}"
    );
    let (done, new) = install.restore_as(install.kit()?, false, true).await?;
    let report = done?;
    assert_eq!(report.emptied, ["ext_abc_keys"]);
    assert!(report.to_string().contains("ext_abc_keys"), "{report}");
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM ext_abc_keys")
        .fetch_one(&mut new.connect_admin().await?)
        .await?;
    assert_eq!(left, 0);
    Ok(())
}

async fn tables(db: &TestDb) -> Result<i64, Box<dyn Error>> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM pg_tables WHERE schemaname = 'public'")
            .fetch_one(&mut db.connect_admin().await?)
            .await?,
    )
}

/// Section 10, test 4: each is refused with its own words, and leaves no rows behind.
#[tokio::test(flavor = "multi_thread")]
async fn a_backup_that_is_not_the_kits_or_was_changed_is_refused() -> TestResult {
    let programs = programs()?;
    let install = Install::new(programs).await?;
    let own = install.kit()?;
    let other = |installation: Uuid| {
        new_keys(
            installation,
            Timestamp::now(),
            [(KEYS_FILE.to_owned(), b"{}".to_vec())],
            own.authority_fingerprint().to_owned(),
        )
        .map(|(_, kit)| kit)
    };
    let mut said = Vec::new();
    for kit in [other(install.id)?, other(Uuid::now_v7())?] {
        let (done, _new) = install.restore(kit, true).await?;
        said.push(done.err().ok_or("another kit is refused")?);
    }

    let vault = BackupSettings::default()
        .store(INSTALL, Some(&install.own_store()?))?
        .ok_or("the install has a store")?;
    let folder = format!("{BACKUPS_FOLDER}/{}/{}", install.id, install.backup);
    for name in ["part-00001", "manifest.json"] {
        let file = Prefix::key(&format!("{folder}/{name}"))?;
        let whole = vault.read(&file, 1 << 30).await?;
        let mut changed = whole.clone();
        let middle = changed.len() / 2;
        *changed.get_mut(middle).ok_or("the file is not empty")? ^= 1;
        vault.delete(&file).await?;
        vault.put_new(&file, changed).await?;
        let (done, new) = install.restore(install.kit()?, true).await?;
        said.push(done.err().ok_or("a changed file is refused")?);
        assert_eq!(tables(&new).await?, 0, "{name}");
        vault.delete(&file).await?;
        vault.put_new(&file, whole).await?;
    }

    // Signed as the worker does, by a release of another minor version.
    let place = Place {
        installation_id: install.id,
        backup_id: install.backup,
    };
    let mut manifest = fetch_manifest(&vault, &own, place).await?;
    manifest.platform_version = "99.0.0".to_owned();
    vault
        .delete(&Prefix::key(&format!("{folder}/manifest.json"))?)
        .await?;
    put_manifest(&vault, &install.keys, &manifest).await?;
    let (done, new) = install.restore(install.kit()?, true).await?;
    let refused = done.err().ok_or("another minor version is refused")?;
    assert!(refused.contains("install 99.0.0"), "{refused}");
    said.push(refused);
    assert_eq!(tables(&new).await?, 0);

    let words = [
        "the backup was made with the keys",
        // The folder of a backup names its installation, so another installation's kit finds none.
        "is in none of the stores",
        "part 1 of the backup is missing or was changed",
        "the backup's manifest was changed or was not signed by this installation",
        "install 99.0.0",
    ];
    assert_eq!(said.len(), words.len());
    for (said, words) in said.iter().zip(words) {
        assert!(said.contains(words), "{words:?} is not in {said:?}");
    }
    Ok(())
}
