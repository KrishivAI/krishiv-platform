// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd upgrade-check` (T8 K2.1): the computes of every organization with limits 0.1 stored, on the schema
//! before and after the column of confirmed limits, and the binary's output and exit codes.

use std::error::Error;
use std::process::Command;

use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use platformd::serve::{APP_URL_FILE, HOUSEKEEPING_URL_FILE, POSITION_URL_FILE, XORG_URL_FILE};
use platformd::upgrade_check::{ENGINES_MET, NOTHING, list};
use serde_json::{Value, json};
use sqlx::Connection as _;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The password the testkit gives every role (test clusters only).
const TEST_PASSWORD: &str = "krishiv-platform-test";

/// An organization with one workspace; `label` is its endpoint label's letter.
async fn workspace(db: &TestDb, label: char) -> Result<(Uuid, Uuid), Box<dyn Error>> {
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let label = label.to_string().repeat(26);
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((org, ws))
}

/// A compute as 0.1 writes it, without the column of confirmed limits; `name` is one word, `label` its letter.
async fn compute(
    db: &TestDb,
    (org, ws): (Uuid, Uuid),
    name: &str,
    label: char,
    limits: Value,
) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by, idle_timeout, limits) \
         VALUES ($1, $2, $3, $4, $4, $5, 'shared', 'small', 'sql', 'local', '4.1', $6, $6, 600, $7)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .bind(name)
    .bind(label.to_string().repeat(26))
    .bind(Uuid::new_v4())
    .bind(limits)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

async fn admin(db: &TestDb, statement: &'static str) -> TestResult {
    let mut conn = sqlx::PgConnection::connect_with(&db.admin_options()).await?;
    sqlx::query(statement).execute(&mut conn).await?;
    conn.close().await?;
    Ok(())
}

#[tokio::test]
async fn it_lists_the_stored_limits_that_no_admin_confirmed() -> TestResult {
    let db = TestDb::new().await?;
    assert_eq!(list(&db.store, None).await?, format!("{NOTHING}\n"));

    // Two organizations; a compute without a limit, as 0.1 stores it, and a deleted one are not listed.
    let (one, two) = (workspace(&db, 'a').await?, workspace(&db, 'b').await?);
    let none = json!({ "concurrency": null, "memory_per_query_bytes": null, "time_limit_seconds": null,
                       "scan_bytes": null, "result_bytes": null });
    let etl = compute(
        &db,
        one,
        "etl",
        'c',
        json!({ "concurrency": 4, "time_limit_seconds": 600, "scan_bytes": null }),
    )
    .await?;
    let bi = compute(&db, two, "bi", 'd', json!({ "concurrency": 2 })).await?;
    compute(&db, one, "free", 'e', none).await?;
    compute(&db, one, "gone", 'f', json!({ "concurrency": 9 })).await?;
    admin(
        &db,
        "UPDATE computes SET deleted_at = now(), start_refusal = 'deleted' WHERE name = 'gone'",
    )
    .await?;
    // Nor is a registered one: nothing can put its limits in force.
    compute(&db, one, "theirs", 'g', json!({ "concurrency": 3 })).await?;
    admin(
        &db,
        "UPDATE computes SET backend = 'registered', url = 'sc://h:443/;use_ssl=true' WHERE name = 'theirs'",
    )
    .await?;
    let etl_line = |limits: &str| format!("workspace {} compute {etl} \"etl\": {limits}\n", one.1);
    let bi_line = format!("workspace {} compute {bi} \"bi\": concurrency=2\n", two.1);

    let text = list(&db.store, None).await?;
    assert!(
        text.starts_with("computes with stored limits that wait for confirmation: 2\n"),
        "{text}"
    );
    assert!(
        text.contains(&etl_line("concurrency=4 time_limit_seconds=600")),
        "{text}"
    );
    assert!(text.contains(&bi_line), "{text}");
    assert_eq!(text.lines().count(), 4, "{text}");

    // A confirmed limit leaves the list, a confirmation of another value does not count.
    admin(
        &db,
        "UPDATE computes SET limits_confirmed = '{\"concurrency\": 4, \"time_limit_seconds\": 60}' WHERE name = 'etl'",
    )
    .await?;
    admin(
        &db,
        "UPDATE computes SET limits_confirmed = limits WHERE name = 'bi'",
    )
    .await?;
    let text = list(&db.store, None).await?;
    assert!(text.contains(&etl_line("time_limit_seconds=600")), "{text}");
    assert!(!text.contains("\"bi\""), "{text}");

    // 0.1's schema: the column is not there yet, and every stored limit waits.
    admin(&db, "ALTER TABLE computes DROP COLUMN limits_confirmed").await?;
    let text = list(&db.store, None).await?;
    assert!(
        text.contains(&etl_line("concurrency=4 time_limit_seconds=600")),
        "{text}"
    );
    assert!(text.contains(&bi_line), "{text}");
    Ok(())
}

#[tokio::test]
async fn it_lists_the_computes_set_to_a_version_the_release_does_not_have() -> TestResult {
    let db = TestDb::new().await?;
    let at = workspace(&db, 'a').await?;
    let none = || json!({});
    compute(&db, at, "stays", 'b', none()).await?;
    let old = compute(&db, at, "old", 'c', none()).await?;
    compute(&db, at, "theirs", 'd', none()).await?;
    compute(&db, at, "gone", 'e', none()).await?;
    for statement in [
        "UPDATE computes SET engine_setting = '0.4' WHERE name <> 'stays'",
        "UPDATE computes SET backend = 'registered', url = 'sc://h:443/;use_ssl=true' WHERE name = 'theirs'",
        "UPDATE computes SET deleted_at = now(), start_refusal = 'deleted' WHERE name = 'gone'",
    ] {
        admin(&db, statement).await?;
    }
    assert_eq!(
        list(&db.store, Some("0.4.7")).await?,
        format!("{NOTHING}\n{ENGINES_MET}\n")
    );
    let text = list(&db.store, Some("0.5.1")).await?;
    let line = format!(
        "workspace {} compute {old} \"old\": set to \"0.4\", runs 0.5.1\n",
        at.1
    );
    assert!(text.contains(&line), "{text}");
    assert_eq!(text.lines().count(), 4, "{text}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_binary_prints_the_list_and_refuses_arguments() -> TestResult {
    let db = TestDb::new().await?;
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("platformd-upgrade-check-{}", db.name));
    std::fs::create_dir_all(&dir)?;
    let server = db.admin_options();
    let mut command = Command::new(env!("CARGO_BIN_EXE_platformd"));
    // Nothing of the caller's environment: its compute settings would add lines to the list.
    command.arg("upgrade-check").env_clear();
    for (file, role) in [
        (APP_URL_FILE, Role::App),
        (XORG_URL_FILE, Role::CrossOrg),
        (POSITION_URL_FILE, Role::Position),
        (HOUSEKEEPING_URL_FILE, Role::Housekeeping),
    ] {
        let path = dir.join(role.name());
        std::fs::write(
            &path,
            format!(
                "postgres://{}:{TEST_PASSWORD}@{}:{}/{}",
                role.name(),
                server.get_host(),
                server.get_port(),
                db.name
            ),
        )?;
        command.env(file, path);
    }
    let out = command.output()?;
    assert_eq!(
        (out.status.code(), String::from_utf8(out.stdout)?),
        (Some(0), format!("{NOTHING}\n")),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Without the database files: exit 1, the variable named. An argument: exit 2, nothing read.
    let out = command.env_remove(XORG_URL_FILE).output()?;
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8(out.stderr)?.contains(XORG_URL_FILE));
    let out = command.arg("--json").output()?;
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8(out.stderr)?.contains("upgrade-check: usage"));
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
