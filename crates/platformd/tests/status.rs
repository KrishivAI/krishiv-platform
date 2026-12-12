// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `platformd status --json` (I5): the line from a real ops router and a real store, `setup` as the store has it,
//! and the binary's line and exit codes when the store cannot be read.

use std::error::Error;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::{Arc, Mutex};

use krishiv_platform_api::serve::{OpsProbe, ProbeFuture, ops_entries, ops_router, serve_tcp};
use krishiv_platform_api::{FrameConfig, RouteTable};
use krishiv_platform_store::install::init_identity;
use krishiv_platform_testkit::TestDb;
use platformd::serve::{APP_URL_FILE, LISTEN_OPS, POSITION_URL_FILE, ServeError, XORG_URL_FILE};
use platformd::status::{
    Args, Form, NOT_READY, PLATFORMD_UNREACHABLE, PUBLIC_PORT_NOT_LOOPBACK, Setup, line,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Probe {
    ready: bool,
}

impl OpsProbe for Probe {
    fn ready(&self) -> ProbeFuture<'_, bool> {
        Box::pin(async move { self.ready })
    }

    fn metrics(&self) -> ProbeFuture<'_, String> {
        Box::pin(async { String::new() })
    }
}

async fn ops_listener(ready: bool) -> Result<SocketAddr, Box<dyn Error>> {
    let table = RouteTable::new(ops_entries()).map_err(|p| format!("{p:?}"))?;
    let router = ops_router(table, Arc::new(Probe { ready }), FrameConfig::default())?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(serve_tcp(listener, router, std::future::pending::<()>()));
    Ok(addr)
}

fn compose(host_reasons: Vec<&'static str>) -> Args {
    Args {
        form: Form::Compose,
        host_reasons,
    }
}

#[tokio::test]
async fn the_line_follows_readyz_the_host_and_the_store() -> TestResult {
    let db = TestDb::new().await?;
    let notes = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = notes.clone();
    let note = move |cause: &str| {
        if let Ok(mut n) = sink.lock() {
            n.push(cause.to_owned());
        }
    };
    let ready = ops_listener(true).await?;

    let l = line(&compose(vec![]), Ok(ready), Ok(db.store.clone()), &note).await;
    assert!(l.ready());
    assert_eq!(l.setup, Setup::Pending);

    // `init` alone leaves setup pending; the organization's row makes it done.
    let org = Uuid::new_v4();
    let mut tx = db.store.cross_organization().await?;
    init_identity(&mut tx, org, None, None).await?;
    tx.commit().await?;
    let l = line(&compose(vec![]), Ok(ready), Ok(db.store.clone()), &note).await;
    assert_eq!(l.setup, Setup::Pending);
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let l = line(&compose(vec![]), Ok(ready), Ok(db.store.clone()), &note).await;
    assert_eq!(l.setup, Setup::Done);
    let parsed: Value = serde_json::from_str(&l.to_json())?;
    assert_eq!(parsed["ready"], json!(true));
    assert_eq!(parsed["setup"], json!("done"));
    assert!(parsed.get("reasons").is_none());

    // The host's publish line, then a listener that is not ready, then none.
    let host = compose(vec![PUBLIC_PORT_NOT_LOOPBACK]);
    let l = line(&host, Ok(ready), Ok(db.store.clone()), &note).await;
    assert_eq!(l.reasons, [PUBLIC_PORT_NOT_LOOPBACK]);
    let not_ready = ops_listener(false).await?;
    let l = line(&host, Ok(not_ready), Ok(db.store.clone()), &note).await;
    assert_eq!(l.reasons, [NOT_READY, PUBLIC_PORT_NOT_LOOPBACK]);
    assert!(notes.lock().map_err(|e| e.to_string())?.is_empty());
    let closed = TcpListener::bind("127.0.0.1:0").await?;
    let gone = closed.local_addr()?;
    drop(closed);
    let l = line(&compose(vec![]), Ok(gone), Ok(db.store.clone()), &note).await;
    assert_eq!(l.reasons, [PLATFORMD_UNREACHABLE]);
    assert_eq!(l.setup, Setup::Done);

    // No store: setup unknown, the cause on the side, never in the line.
    let l = line(
        &compose(vec![]),
        Ok(ready),
        Err(ServeError::Config(format!("{APP_URL_FILE} is not set"))),
        &note,
    )
    .await;
    assert!(l.ready());
    assert_eq!(l.setup, Setup::Unknown);
    assert!(!l.to_json().contains(APP_URL_FILE));
    let notes = notes.lock().map_err(|e| e.to_string())?.clone();
    assert!(notes.iter().any(|n| n.contains(APP_URL_FILE)), "{notes:?}");
    Ok(())
}

/// The binary's stdout and exit code with `KRISHIV_LISTEN_OPS` at `ops` and no database file.
fn run(args: &[&str], ops: SocketAddr) -> Result<(String, Option<i32>), Box<dyn Error>> {
    let out = Command::new(env!("CARGO_BIN_EXE_platformd"))
        .arg("status")
        .args(args)
        .env(LISTEN_OPS, ops.to_string())
        .env_remove(APP_URL_FILE)
        .env_remove(XORG_URL_FILE)
        .env_remove(POSITION_URL_FILE)
        .output()?;
    Ok((String::from_utf8(out.stdout)?, out.status.code()))
}

// The child blocks this thread while the listener answers it: the listener needs a worker of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_binary_prints_one_line_and_exits_by_readiness() -> TestResult {
    let ready = ops_listener(true).await?;
    let (out, code) = run(&["--json", "--form", "compose"], ready)?;
    assert_eq!(code, Some(0), "{out}");
    assert_eq!(out.lines().count(), 1, "{out}");
    let parsed: Value = serde_json::from_str(out.trim_end())?;
    assert_eq!(parsed["form"], json!("compose"));
    assert_eq!(parsed["setup"], json!("unknown"));
    assert_eq!(parsed["version"], json!(env!("CARGO_PKG_VERSION")));
    assert_eq!(parsed["telemetry"], json!("off"));

    let host = [
        "--json",
        "--form",
        "binary",
        "--host-reason",
        PUBLIC_PORT_NOT_LOOPBACK,
    ];
    let (out, code) = run(&host, ready)?;
    assert_eq!(code, Some(1), "{out}");
    let parsed: Value = serde_json::from_str(out.trim_end())?;
    assert_eq!(parsed["reasons"], json!([PUBLIC_PORT_NOT_LOOPBACK]));

    let (out, code) = run(&["--form", "compose"], ready)?;
    assert_eq!((out.as_str(), code), ("", Some(2)));
    Ok(())
}

/// The host script's fallback line (printed when `platformd` does not answer) has the keys, in order, and values of
/// the line `platformd status --json` would print for an unreachable compose install: one shape for I5's readers.
#[test]
fn the_host_script_fallback_line_matches_the_status_line() -> TestResult {
    let script = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/install/krishiv"
    ))?;
    let printf = script
        .lines()
        .find(|l| l.contains(PLATFORMD_UNREACHABLE) && l.trim_start().starts_with("printf '"))
        .ok_or("no fallback printf in deploy/install/krishiv")?;
    let format = printf
        .trim_start()
        .strip_prefix("printf '")
        .and_then(|l| l.split_once("\\n'"))
        .map(|(f, _)| f)
        .ok_or("fallback printf has an unexpected form")?;
    let fallback = format.replacen("%s", env!("CARGO_PKG_VERSION"), 1);
    let expected = platformd::status::StatusLine {
        version: env!("CARGO_PKG_VERSION"),
        form: Form::Compose,
        reasons: vec![PLATFORMD_UNREACHABLE],
        setup: Setup::Unknown,
    }
    .to_json();
    assert_eq!(fallback, expected);
    Ok(())
}
