// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The pgTAP suite (security CI for 0.1): every file of `tests/pgtap/` is loaded into a fresh migrated database as
//! the superuser and `tap.runtests('tap_tests')` runs its `test_*` functions. **pgTAP missing on the test Postgres
//! is a failure, never a skip** (CI and `CONTRIBUTING.md` install `postgresql-16-pgtap` while building the
//! Postgres image, never into a running server, which the install can upgrade under it).

use std::error::Error;
use std::path::Path;

use sqlx::{AssertSqlSafe, Connection, Executor};

use krishiv_platform_testkit::{TestDb, catalog};

type TestResult = Result<(), Box<dyn Error>>;

/// What one run printed, judged: every line read, every subtest's verdict `ok`, and as many subtests as `test_*`
/// functions.
fn judge(lines: &[String], functions: usize) -> Result<(), String> {
    let failed: Vec<&String> = lines
        .iter()
        .filter(|l| l.trim_start().starts_with("not ok") || l.contains("# Looks like"))
        .collect();
    let subtests = lines
        .iter()
        .filter(|l| l.trim_start().starts_with("# Subtest: "))
        .count();
    let passed = lines
        .iter()
        .filter(|l| l.starts_with("ok ") && !l.starts_with("ok 0"))
        .count();
    let report = lines.join("\n");
    if !failed.is_empty() {
        return Err(format!("pgTAP failures:\n{report}"));
    }
    if subtests != functions || passed != functions {
        return Err(format!(
            "pgTAP ran {subtests} subtests ({passed} passed) for {functions} test functions:\n{report}"
        ));
    }
    Ok(())
}

#[test]
fn judge_reads_failures_and_missing_subtests() {
    let line = |s: &str| s.to_owned();
    let good = [
        line("    # Subtest: tap_tests.test_x()"),
        line("    ok 1 - fine"),
        line("    1..1"),
        line("ok 1 - tap_tests.test_x"),
        line("1..1"),
    ];
    assert_eq!(judge(&good, 1), Ok(()));
    assert!(judge(&good, 2).is_err(), "a test function that did not run");
    let mut bad = good.to_vec();
    bad[1] = line("    not ok 1 - wrong");
    assert!(
        judge(&bad, 1).is_err(),
        "a failed assertion inside a subtest"
    );
    let mut died = good.to_vec();
    died.insert(
        3,
        line("    # Looks like your test died before it could output anything."),
    );
    assert!(judge(&died, 1).is_err(), "a test function that raised");
}

#[tokio::test]
async fn the_pgtap_suite_passes() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let version: Option<String> = sqlx::query_scalar(
        "SELECT default_version FROM pg_available_extensions WHERE name = 'pgtap'",
    )
    .fetch_optional(&mut admin)
    .await?;
    let Some(version) = version else {
        return Err("pgTAP is not installed on the test Postgres: the row-security suite fails rather than \
                    skips (build the Postgres image with `postgresql-16-pgtap`, as CI does)"
            .into());
    };
    // `policies_are`, `policy_roles_are` and `policy_cmd_is` came with 0.98; the suite is written against 1.3.
    assert!(
        version
            .split('.')
            .next()
            .and_then(|m| m.parse::<u32>().ok())
            >= Some(1),
        "pgTAP {version} is older than 1.0"
    );
    admin
        .execute("CREATE SCHEMA tap; CREATE EXTENSION pgtap SCHEMA tap")
        .await?;
    admin
        .execute("SET search_path = public, tap, pg_temp")
        .await?;
    let install_wide: Vec<&str> = catalog::INSTALL_WIDE.iter().map(|e| e.table).collect();
    sqlx::query("SELECT set_config('krishiv_test.install_wide', $1, false)")
        .bind(install_wide.join(","))
        .execute(&mut admin)
        .await?;

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pgtap");
    let mut files: Vec<_> = std::fs::read_dir(&dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<_, _>>()?;
    files.retain(|p| p.extension().is_some_and(|x| x == "sql"));
    files.sort();
    assert!(!files.is_empty(), "no pgTAP file in {}", dir.display());
    for file in &files {
        let text = std::fs::read_to_string(file)?;
        // Test text of this crate, not input.
        sqlx::raw_sql(AssertSqlSafe(text))
            .execute(&mut admin)
            .await
            .map_err(|e| format!("{}: {e}", file.display()))?;
    }
    let functions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = 'tap_tests' AND p.proname LIKE 'test\\_%'",
    )
    .fetch_one(&mut admin)
    .await?;
    let lines: Vec<String> = sqlx::query_scalar("SELECT * FROM tap.runtests('tap_tests'::name)")
        .fetch_all(&mut admin)
        .await?;
    admin.close().await?;
    // Shown with `--nocapture`, and by the harness when the test fails.
    println!("{}", lines.join("\n"));
    assert!(functions >= 4, "the suite lost test functions: {functions}");
    judge(&lines, usize::try_from(functions)?)?;
    Ok(())
}
