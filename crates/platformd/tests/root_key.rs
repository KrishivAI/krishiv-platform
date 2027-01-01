// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The root key file at a start and at `init`: made once, checked at every start, never replaced by a new one, and
//! the change from one root key to the next.

use std::error::Error;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_outbound::Egress;
use krishiv_platform_secrets::checked_roots;
use krishiv_platform_secrets::file_root::create_root_key_file;
use krishiv_platform_store::roles::Role;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use platformd::root_key::{ROOT_KEY_FILE, RootKeyFiles, RootKeys};
use platformd::serve::{
    APP_URL_FILE, HOUSEKEEPING_URL_FILE, POSITION_URL_FILE, ServeConfig, ServeError, XORG_URL_FILE,
    start,
};
use platformd::settings_file::{JobSettings, MailSettings};
use tokio::sync::oneshot;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The password the testkit gives every role (test clusters only).
const TEST_PASSWORD: &str = "krishiv-platform-test";

fn files(current: &Path, old: &[&Path]) -> RootKeyFiles {
    RootKeyFiles {
        current: current.to_owned(),
        old: old.iter().map(PathBuf::from).collect(),
    }
}

fn config(db: &TestDb, root_key: RootKeyFiles) -> ServeConfig {
    let any = SocketAddr::from(([127, 0, 0, 1], 0));
    ServeConfig {
        app: db.options(Role::App),
        cross_org: db.options(Role::CrossOrg),
        position: db.options(Role::Position),
        housekeeping: db.options(Role::Housekeeping),
        public: any,
        ops: any,
        object_store: None,
        console_dir: None,
        forwarded: None,
        console_url: "https://console.krishiv.test".to_owned(),
        programs_socket: None,
        compute_internal: None,
        authority_dir: None,
        root_key: Some(root_key),
        computes: None,
        router: None,
        external_uid: None,
        storage_root: None,
        samples_dir: None,
        mcp_spool_dir: None,
        sandboxes: None,
        admission: Admission::default(),
        jobs: JobSettings::default(),
        mail: MailSettings::default(),
        compute: Default::default(),
        egress: Egress::default(),
        oidc_secrets: EnvOrFile::env_only(),
        limits: RequestLimits::default(),
        backup: platformd::backup::targets::BackupSettings::default(),
        programs_tls: None,
    }
}

/// Why a start with these files is refused; an error when it is not.
async fn refusal(db: &TestDb, root_key: RootKeyFiles) -> Result<ServeError, Box<dyn Error>> {
    match start(&config(db, root_key)).await {
        Ok(_) => Err("the start went through".into()),
        Err(e) => Ok(e),
    }
}

/// `platformd admin init` over `db` with its root key at `path`.
fn admin_init(
    db: &TestDb,
    dir: &Path,
    path: &Path,
) -> Result<(Option<i32>, String, String), Box<dyn Error>> {
    let admin = db.admin_options();
    let mut command = Command::new(env!("CARGO_BIN_EXE_platformd"));
    command
        .args(["admin", "init"])
        .env_clear()
        .env(ROOT_KEY_FILE, path);
    for (var, role) in [
        (APP_URL_FILE, Role::App),
        (XORG_URL_FILE, Role::CrossOrg),
        (POSITION_URL_FILE, Role::Position),
        (HOUSEKEEPING_URL_FILE, Role::Housekeeping),
    ] {
        let file = dir.join(role.name());
        std::fs::write(
            &file,
            format!(
                "postgres://{}:{TEST_PASSWORD}@{}:{}/{}",
                role.name(),
                admin.get_host(),
                admin.get_port(),
                db.name
            ),
        )?;
        command.env(var, file);
    }
    let out = command.output()?;
    Ok((
        out.status.code(),
        String::from_utf8(out.stdout)?,
        String::from_utf8(out.stderr)?,
    ))
}

async fn count(db: &TestDb, table: &str) -> Result<i64, Box<dyn Error>> {
    Ok(
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
            .fetch_one(&mut db.connect_admin().await?)
            .await?,
    )
}

// The child blocks this thread while the test's own pool stays idle; a worker of its own keeps it simple.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn init_makes_the_file_once_and_the_start_takes_it() -> TestResult {
    let db = TestDb::new().await?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("root.key");
    let (code, stdout, stderr) = admin_init(&db, dir.path(), &path)?;
    assert_eq!(code, Some(0), "{stderr}");
    // The link stays the last line of standard output, so a script that reads it keeps working.
    let link = stdout.lines().last().ok_or("nothing on standard output")?;
    assert!(
        link.trim().starts_with("http") && link.contains("/setup"),
        "{stdout}"
    );
    assert!(!stdout.contains("Back this file up"), "{stdout}");
    assert!(stderr.contains("Back this file up now"), "{stderr}");
    let made = std::fs::read(&path)?;
    let key = std::str::from_utf8(&made)?
        .split_whitespace()
        .last()
        .ok_or("an empty root key file")?;
    assert!(!stdout.contains(key) && !stderr.contains(key));

    drop(start(&config(&db, files(&path, &[]))).await?);
    assert_eq!(checked_roots(&db.store).await?.len(), 1);
    // A second `init` leaves the file alone, and the same install starts again.
    let (code, _, stderr) = admin_init(&db, dir.path(), &path)?;
    assert_eq!(code, Some(0), "{stderr}");
    assert!(!stderr.contains("root key:"), "{stderr}");
    // Not `assert_eq!`: a failure must not print the key.
    assert!(std::fs::read(&path)? == made, "the root key file changed");
    drop(start(&config(&db, files(&path, &[]))).await?);

    // A file that others can read is refused.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444))?;
    let refused = refusal(&db, files(&path, &[])).await?;
    assert!(matches!(refused, ServeError::RootKeyFile(_)), "{refused}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_file_is_never_made_anew_once_the_database_was_sealed() -> TestResult {
    let db = TestDb::new().await?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("root.key");
    let key = create_root_key_file(&path)?;
    drop(start(&config(&db, files(&path, &[]))).await?);
    let away = dir.path().join("away");
    std::fs::rename(&path, &away)?;

    let refused = refusal(&db, files(&path, &[])).await?;
    assert!(
        matches!(&refused, ServeError::RootKeyMissing { sealed_under, .. } if *sealed_under == [key.to_string()]),
        "{refused}"
    );
    let links = count(&db, "setup_links").await?;
    let (code, stdout, stderr) = admin_init(&db, dir.path(), &path)?;
    assert_eq!((code, stdout.as_str()), (Some(1), ""), "{stderr}");
    assert!(stderr.contains(&key.to_string()), "{stderr}");
    assert!(!path.exists());
    assert_eq!(count(&db, "setup_links").await?, links);

    std::fs::rename(&away, &path)?;
    drop(start(&config(&db, files(&path, &[]))).await?);
    Ok(())
}

#[tokio::test]
async fn another_root_key_is_refused_also_beside_the_right_file() -> TestResult {
    let db = TestDb::new().await?;
    let dir = tempfile::tempdir()?;
    let (path, other) = (dir.path().join("root.key"), dir.path().join("other.key"));
    create_root_key_file(&path)?;
    let other_key = create_root_key_file(&other)?;
    drop(start(&config(&db, files(&path, &[]))).await?);

    // Another file at the current path: the database's root key is in no configured file.
    let refused = refusal(&db, files(&other, &[])).await?;
    assert!(matches!(refused, ServeError::RootKey(_)), "{refused}");
    // The same id over other bytes: the check does not open.
    let id = std::fs::read_to_string(&path)?
        .split_whitespace()
        .nth(2)
        .ok_or("no id in the root key file")?
        .to_owned();
    let forged = dir.path().join("forged.key");
    let text = std::fs::read_to_string(&other)?;
    let other_id = text.split_whitespace().nth(2).ok_or("no id")?;
    std::fs::write(&forged, text.replace(other_id, &id))?;
    std::fs::set_permissions(&forged, std::fs::Permissions::from_mode(0o400))?;
    for root_key in [files(&forged, &[]), files(&other, &[&forged])] {
        let refused = refusal(&db, root_key).await?.to_string();
        assert!(refused.contains("KRISHIV_ROOT_KEY_MISMATCH"), "{refused}");
    }
    // None of the refused starts recorded its own root key.
    let roots = checked_roots(&db.store).await?;
    assert!(!roots.contains(&other_key.to_string()), "{roots:?}");
    assert_eq!(roots.len(), 1);
    Ok(())
}

#[tokio::test]
async fn without_a_file_the_install_starts_and_takes_one_made_later() -> TestResult {
    let db = TestDb::new().await?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("root.key");
    drop(start(&config(&db, files(&path, &[]))).await?);
    assert!(!path.exists());

    let keys = RootKeys::new(
        db.store.clone(),
        files(&path, &[]),
        Arc::new(Metrics::new()),
    );
    keys.check().await?;
    assert!(keys.secrets().await?.is_none());
    let key = create_root_key_file(&path)?;
    assert!(keys.secrets().await?.is_some());
    assert_eq!(checked_roots(&db.store).await?, [key.to_string()]);
    Ok(())
}

#[tokio::test]
async fn the_hourly_work_moves_the_keys_to_the_new_root_and_drops_the_old_one() -> TestResult {
    let db = TestDb::new().await?;
    let dir = tempfile::tempdir()?;
    let (one, two) = (dir.path().join("root.key"), dir.path().join("root-2.key"));
    let old = create_root_key_file(&one)?;
    let new = create_root_key_file(&two)?;
    let org = Uuid::now_v7();
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
        .bind(org)
        .bind("acme")
        .execute(&mut db.connect_admin().await?)
        .await?;
    let before = RootKeys::new(db.store.clone(), files(&one, &[]), Arc::new(Metrics::new()));
    let secrets = before.secrets().await?.ok_or("no secrets store")?;
    secrets.ensure_active(org).await?;

    let after = Arc::new(RootKeys::new(
        db.store.clone(),
        files(&two, &[&one]),
        Arc::new(Metrics::new()),
    ));
    after.check().await?;
    assert_eq!(checked_roots(&db.store).await?.len(), 2);
    let (stop, stopped) = oneshot::channel::<()>();
    let kept = tokio::spawn({
        let after = Arc::clone(&after);
        async move {
            after
                .keep(async move {
                    let _ = stopped.await;
                })
                .await;
        }
    });
    let work = after.rotation_work();
    let mut tx = db.store.cross_organization().await?;
    work.run(&mut tx, Timestamp::now()).await?;
    drop(tx);
    let moved = async {
        while checked_roots(&db.store).await? != [new.to_string()] {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<(), Box<dyn Error>>(())
    };
    tokio::time::timeout(Duration::from_secs(30), moved).await??;
    let _ = stop.send(());
    kept.await?;

    // The old file may go: the new one alone starts the install and opens the organization's key.
    std::fs::remove_file(&one)?;
    drop(start(&config(&db, files(&two, &[]))).await?);
    let alone = RootKeys::new(db.store.clone(), files(&two, &[]), Arc::new(Metrics::new()));
    let secrets = alone.secrets().await?.ok_or("no secrets store")?;
    secrets.ensure_active(org).await?;
    // A new file in the old one's place does not stand in for the new root key.
    create_root_key_file(&one)?;
    assert!(refusal(&db, files(&one, &[])).await.is_ok());
    assert!(!checked_roots(&db.store).await?.contains(&old.to_string()));
    Ok(())
}
