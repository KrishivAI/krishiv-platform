// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd doctor` (CLI-n): the checks against a real database, the report's words and exit codes, and that
//! nothing of the installation's paths or addresses is in the output.

use std::error::Error;
use std::process::Command;
use std::time::Duration;

use krishiv_platform_store::doctor::DatabaseSchema;
use krishiv_platform_store::install::init_identity;
use krishiv_platform_store::migrate::Release;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::doctor::{Check, CheckFuture, CheckStatus, Finding};
use platformd::compute_loop::{
    LOCAL_CGROUP, LOCAL_ENGINE, LOCAL_ENGINE_ACCESS_CHECK, LOCAL_ENGINE_MEMBER_ID,
    LOCAL_ENGINE_VERSION, LOCAL_PORTS, LOCAL_ROOT,
};
use platformd::doctor::{Found, Line, Report, collect, run};
use platformd::sandbox_docker::{
    DOCKER_AGENT, DOCKER_CONNECT, DOCKER_HELPER, DOCKER_PROBE_IMAGE, DOCKER_PROXY_IMAGE,
    DOCKER_PROXY_PROGRAM, DOCKER_SOCKET,
};
use platformd::serve::{
    APP_URL_FILE, AUTHORITY_DIR, HOUSEKEEPING_URL_FILE, LISTEN_COMPUTE_INTERNAL, POSITION_URL_FILE,
    ServeError, XORG_URL_FILE,
};
use serde_json::{Value, json};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

fn statuses(report: &Report) -> Vec<(&'static str, CheckStatus)> {
    report
        .0
        .iter()
        .map(|l| (l.name, l.finding.status))
        .collect()
}

#[tokio::test]
async fn a_migrated_database_passes_every_check() -> TestResult {
    let db = TestDb::new().await?;
    let report = run(Ok(db.store.clone()), |_| None).await;
    assert_eq!(
        statuses(&report),
        [
            ("database-roles", CheckStatus::Ok),
            ("database-schema", CheckStatus::Ok),
            ("computes", CheckStatus::Ok),
            ("telemetry", CheckStatus::Ok),
        ],
        "{}",
        report.to_text()
    );
    assert_eq!(report.exit_code(), 0);

    // A binary older than the oldest release the schema admits.
    let old = DatabaseSchema {
        store: &db.store,
        release: Release::new(0, 0),
    };
    let report = collect(&[&old], Duration::from_secs(5)).await;
    assert_eq!(report.exit_code(), 3, "{}", report.to_text());
    Ok(())
}

struct Never;

impl Check for Never {
    fn name(&self) -> &'static str {
        "never"
    }

    fn run(&self) -> CheckFuture<'_> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn a_check_that_hangs_is_a_failure() {
    let report = collect(&[&Never], Duration::from_millis(10)).await;
    assert_eq!(statuses(&report), [("never", CheckStatus::Failure)]);
}

#[test]
fn the_worst_status_is_the_exit_code_and_the_words_say_it() -> TestResult {
    let line = |name, finding: Finding| Line {
        name,
        finding: finding.into(),
    };
    let ok = line("a", Finding::ok("fine"));
    let warning = line("b", Finding::warning("old", "renew it"));
    let failure = line("c", Finding::failure("gone", "put it back"));
    assert_eq!(Report(vec![ok.clone()]).exit_code(), 0);
    assert_eq!(Report(vec![warning.clone(), ok.clone()]).exit_code(), 1);
    let all = Report(vec![failure, warning, ok]);
    assert_eq!(all.exit_code(), 3);
    assert_eq!(
        all.to_text(),
        "failure c: gone\n        fix: put it back\n\
         warning b: old\n        fix: renew it\n\
         ok      a: fine\n"
    );
    let parsed: Value = serde_json::from_str(&all.to_json()?)?;
    assert_eq!(parsed["status"], json!("failure"));
    assert_eq!(
        parsed["checks"][1],
        json!({"name": "b", "status": "warning", "reason": "old", "fix": "renew it"})
    );
    assert_eq!(
        parsed["checks"][2],
        json!({"name": "a", "status": "ok", "reason": "fine"})
    );
    Ok(())
}

/// The `computes` line of a `local` backend whose delegated cgroup is `cgroup`.
async fn computes(cgroup: Option<&str>) -> Result<Found, Box<dyn Error>> {
    let var = |name: &str| match name {
        n if n == LOCAL_ENGINE => Some("/srv/someone/engine".to_owned()),
        n if n == LOCAL_ENGINE_VERSION => Some("1".to_owned()),
        n if n == LOCAL_ENGINE_MEMBER_ID => Some("true".to_owned()),
        n if n == LOCAL_PORTS => Some("20000-20001".to_owned()),
        n if n == LOCAL_ROOT => Some("/srv/someone/computes".to_owned()),
        n if n == LOCAL_CGROUP => cgroup.map(str::to_owned),
        n if n == AUTHORITY_DIR => Some("/srv/someone/authority".to_owned()),
        _ => None,
    };
    let report = run(Err(ServeError::Config(String::new())), var).await;
    assert!(
        !report.to_text().contains("someone"),
        "{}",
        report.to_text()
    );
    let line = report.0.into_iter().find(|l| l.name == "computes");
    Ok(line.ok_or("no computes line")?.finding)
}

#[tokio::test]
async fn the_computes_check_reads_the_backend_and_its_cgroup() -> TestResult {
    let report = run(Err(ServeError::Config(String::new())), |_| None).await;
    assert_eq!(
        statuses(&report),
        [
            ("database-settings", CheckStatus::Failure),
            ("computes", CheckStatus::Ok),
            ("telemetry", CheckStatus::Ok),
        ]
    );
    let report = run(Err(ServeError::Config(String::new())), |name| {
        (name == LOCAL_ENGINE).then(|| "engine".to_owned())
    })
    .await;
    assert_eq!(statuses(&report)[1], ("computes", CheckStatus::Failure));

    assert_eq!(computes(None).await?.status, CheckStatus::Warning);
    // A complete backend with no authority folder: `serve` would not start.
    let report = run(Err(ServeError::Config(String::new())), |name| match name {
        n if n == LOCAL_ENGINE => Some("/srv/someone/engine".to_owned()),
        n if n == LOCAL_ENGINE_VERSION => Some("1".to_owned()),
        n if n == LOCAL_ENGINE_MEMBER_ID => Some("true".to_owned()),
        n if n == LOCAL_PORTS => Some("20000-20001".to_owned()),
        n if n == LOCAL_ROOT => Some("/srv/someone/computes".to_owned()),
        _ => None,
    })
    .await;
    assert_eq!(statuses(&report)[1], ("computes", CheckStatus::Failure));
    // Not a cgroup: a directory that does not exist.
    let dir = tempfile::tempdir()?;
    let missing = dir.path().join("no-cgroup");
    let finding = computes(missing.to_str()).await?;
    assert_eq!(finding.status, CheckStatus::Failure);
    Ok(())
}

/// `serve` refuses members that are to ask at a listener it does not have, so `doctor` does too.
#[tokio::test]
async fn the_computes_check_wants_the_listener_that_members_ask_at() -> TestResult {
    for (listener, want) in [
        (None, CheckStatus::Failure),
        (Some(""), CheckStatus::Failure),
        // No delegated cgroup: the next thing it says.
        (Some("127.0.0.1:8472"), CheckStatus::Warning),
    ] {
        let report = run(Err(ServeError::Config(String::new())), |name| match name {
            n if n == LOCAL_ENGINE => Some("/srv/someone/engine".to_owned()),
            n if n == LOCAL_ENGINE_VERSION => Some("1".to_owned()),
            n if n == LOCAL_ENGINE_MEMBER_ID => Some("true".to_owned()),
            n if n == LOCAL_ENGINE_ACCESS_CHECK => Some("true".to_owned()),
            n if n == LOCAL_PORTS => Some("20000-20001".to_owned()),
            n if n == LOCAL_ROOT => Some("/srv/someone/computes".to_owned()),
            n if n == AUTHORITY_DIR => Some("/srv/someone/authority".to_owned()),
            n if n == LISTEN_COMPUTE_INTERNAL => listener.map(str::to_owned),
            _ => None,
        })
        .await;
        let found = statuses(&report)[1];
        assert_eq!(found, ("computes", want), "{listener:?}");
        let named = report.to_text().contains("KRISHIV_LISTEN_COMPUTE_INTERNAL");
        assert_eq!(named, want == CheckStatus::Failure, "{listener:?}");
    }
    Ok(())
}

fn doctor(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_platformd"));
    command.arg("doctor").args(args);
    for name in [
        APP_URL_FILE,
        XORG_URL_FILE,
        POSITION_URL_FILE,
        HOUSEKEEPING_URL_FILE,
    ] {
        command.env_remove(name);
    }
    command
}

#[test]
fn the_binary_names_no_path_and_exits_by_the_worst_check() -> TestResult {
    let out = doctor(&["--json"])
        .env(APP_URL_FILE, "/srv/someone/private/app.url")
        .output()?;
    assert_eq!(out.status.code(), Some(3));
    let text = String::from_utf8(out.stdout)?;
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(!text.contains("someone"), "{text}");
    assert!(!String::from_utf8(out.stderr)?.contains("someone"));
    let parsed: Value = serde_json::from_str(text.trim_end())?;
    assert_eq!(parsed["checks"][0]["name"], json!("database-settings"));

    let out = doctor(&["--fix"]).output()?;
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    Ok(())
}

/// Settings of `docker` sandboxes whose Engine socket is not there.
fn docker_without_an_engine(name: &str) -> Option<String> {
    let digest = "reg/sbx@sha256:0000000000000000000000000000000000000000000000000000000000000001";
    let value = match name {
        n if n == DOCKER_SOCKET => "/srv/someone/docker.sock",
        n if n == DOCKER_AGENT => "/srv/someone/krishiv-sandboxd",
        n if n == DOCKER_HELPER => "/srv/someone/krishiv-sandbox-files",
        n if n == DOCKER_PROBE_IMAGE || n == DOCKER_PROXY_IMAGE => digest,
        n if n == DOCKER_PROXY_PROGRAM => "/srv/someone/krishiv-egress-proxy",
        n if n == DOCKER_CONNECT => "10.0.0.5:15002",
        _ => return None,
    };
    Some(value.to_owned())
}

#[tokio::test]
async fn docker_sandboxes_are_checked_once_the_install_has_an_identity() -> TestResult {
    let db = TestDb::new().await?;
    let report = run(Ok(db.store.clone()), docker_without_an_engine).await;
    let found = statuses(&report);
    assert!(
        found.contains(&("sandbox", CheckStatus::Warning)),
        "{}",
        report.to_text()
    );
    assert_eq!(found.last(), Some(&("telemetry", CheckStatus::Ok)));

    let mut tx = db.store.cross_organization().await?;
    init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    tx.commit().await?;
    let report = run(Ok(db.store.clone()), docker_without_an_engine).await;
    let text = report.to_text();
    assert!(
        statuses(&report).contains(&("sandbox.docker.engine", CheckStatus::Failure)),
        "{text}"
    );
    assert!(
        !text.contains("someone") && !text.contains("10.0.0.5"),
        "{text}"
    );
    Ok(())
}
