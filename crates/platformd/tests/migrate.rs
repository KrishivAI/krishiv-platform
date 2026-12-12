// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `platformd migrate` (I7, I8): migrates an empty database as the owner, a second run changes nothing, another
//! role is refused, and the binary reads the owner's URL from its file and never prints it.

use std::error::Error;
use std::process::{Command, Output};

use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use platformd::migrate::{OWNER_URL_FILE, run};
use platformd::serve::ServeError;
use sqlx::Connection as _;

type TestResult = Result<(), Box<dyn Error>>;

/// The password the testkit gives every role (test clusters only).
const TEST_PASSWORD: &str = "krishiv-platform-test";

async fn applied(db: &TestDb) -> Result<i64, Box<dyn Error>> {
    let mut conn = sqlx::PgConnection::connect_with(&db.admin_options()).await?;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE success")
        .fetch_one(&mut conn)
        .await?;
    conn.close().await?;
    Ok(n)
}

#[tokio::test]
async fn an_empty_database_is_migrated_once_and_only_by_the_owner() -> TestResult {
    let db = TestDb::empty().await?;

    let refused = run(&db.options(Role::App)).await;
    assert!(
        matches!(&refused, Err(ServeError::Store(e)) if e.to_string().contains("not as krishiv_platform_app")),
        "{refused:?}"
    );

    run(&db.options(Role::Owner)).await?;
    let first = applied(&db).await?;
    assert!(first > 0);
    run(&db.options(Role::Owner)).await?;
    assert_eq!(applied(&db).await?, first);
    db.store.verify().await?;
    Ok(())
}

fn platformd_migrate(url_file: Option<&std::path::Path>) -> Result<Output, Box<dyn Error>> {
    platformd_migrate_with(url_file, &[])
}

fn platformd_migrate_with(
    url_file: Option<&std::path::Path>,
    extra: &[&str],
) -> Result<Output, Box<dyn Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_platformd"));
    command
        .arg("migrate")
        .args(extra)
        .env_remove(OWNER_URL_FILE);
    if let Some(path) = url_file {
        command.env(OWNER_URL_FILE, path);
    }
    Ok(command.output()?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_binary_reads_the_owner_url_file_and_never_prints_the_url() -> TestResult {
    let out = platformd_migrate(None)?;
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8(out.stderr)?.contains(OWNER_URL_FILE));

    let db = TestDb::empty().await?;
    let admin = db.admin_options();
    let url = format!(
        "postgres://{}:{TEST_PASSWORD}@{}:{}/{}",
        Role::Owner.name(),
        admin.get_host(),
        admin.get_port(),
        db.name
    );
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("platformd-migrate-{}", db.name));
    std::fs::create_dir_all(&dir)?;
    let file = dir.join("owner-url");
    std::fs::write(&file, &url)?;

    // Any word after `migrate` is a usage error: exit 2, nothing applied (the one command that writes the schema
    // accepts no `--help` or `--dry-run` it would ignore).
    for extra in [&["--help"][..], &["--dry-run"], &["--check", "x"]] {
        let out = platformd_migrate_with(Some(&file), extra)?;
        let stderr = String::from_utf8(out.stderr)?;
        assert_eq!(out.status.code(), Some(2), "{extra:?}: {stderr}");
        assert!(stderr.contains("platformd migrate: usage"), "{stderr}");
        assert!(out.stdout.is_empty());
    }
    let mut conn = sqlx::PgConnection::connect_with(&db.admin_options()).await?;
    let table: Option<String> = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations')::text")
        .fetch_one(&mut conn)
        .await?;
    conn.close().await?;
    assert_eq!(table, None, "a refused `migrate` applied migrations");

    for _ in 0..2 {
        let out = platformd_migrate(Some(&file))?;
        let stderr = String::from_utf8(out.stderr)?;
        assert_eq!(out.status.code(), Some(0), "{stderr}");
        assert!(out.stdout.is_empty());
    }
    assert!(applied(&db).await? > 0);

    // Another role's URL: refused, the cause on standard error without the URL.
    std::fs::write(&file, url.replace(Role::Owner.name(), Role::App.name()))?;
    let out = platformd_migrate(Some(&file))?;
    let stderr = String::from_utf8(out.stderr)?;
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("platformd migrate: the store"), "{stderr}");
    assert!(!stderr.contains(TEST_PASSWORD), "{stderr}");
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
