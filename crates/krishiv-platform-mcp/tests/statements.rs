// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /internal/v1/mcp/statements` through the frame and the caller check, on fake backends: who may call
//! it, the order of its checks, the audit record of every end, and what the role gets back. The real
//! backends' own checks (the `mcp_token_ids` row, `RUN`, ON-E1) have their crates' tests.

use std::error::Error;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::StatusCode;
use krishiv_platform_api::internal::{InternalAuth, InternalCaller, Program, ProgramCaller};
use krishiv_platform_api::{ApiRouter, ErrorLine, FrameConfig, Listener, RouteTable, VERSION};
use krishiv_platform_mcp::activity::{ACTIVITY, write_activity};
use krishiv_platform_mcp::errors::{SECRET_IN_ARGUMENT, STATEMENT_NOT_ALLOWED, TOKEN_NOT_LIVE};
use krishiv_platform_mcp::internal::{
    BackendFuture, ComputeRef, DEFAULT_MAX_ROWS, McpTokenRows, STATEMENTS, StatementAudit,
    StatementBackends, StatementCaps, StatementComputes, StatementOutcome, StatementRecord,
    StatementRows, no_compute, run_statement,
};
use krishiv_platform_mcp::reads::{McpReads, READS, Read, ReadAnswer, ReadRequest, run_read};
use krishiv_platform_mcp::{
    ActivityRequest, ActivityWritten, McpActivity, StatementRequest, StatementText,
};
use krishiv_platform_types::{ApiError, ErrorCode, PrincipalKind, PrincipalRef};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// How long a test waits for a stage before it fails.
const STAGE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Waits until `signal` fires. Fails when `request` ends first (the route stopped before the stage) or when
/// neither happens within [`STAGE_WAIT`].
async fn reached(
    signal: &tokio::sync::Notify,
    request: &mut tokio::task::JoinHandle<bool>,
    stage: &str,
) -> TestResult {
    tokio::select! {
        () = signal.notified() => Ok(()),
        ended = &mut *request => Err(format!("the request ended before {stage}: {ended:?}").into()),
        () = tokio::time::sleep(STAGE_WAIT) => Err(format!("{stage} not reached in {STAGE_WAIT:?}").into()),
    }
}

/// Waits until `signal` fires, at most [`STAGE_WAIT`].
async fn signalled(signal: &tokio::sync::Notify, what: &str) -> TestResult {
    tokio::time::timeout(STAGE_WAIT, signal.notified())
        .await
        .map_err(|_| format!("{what} not signalled in {STAGE_WAIT:?}").into())
}

/// Proves one fixed program caller.
#[derive(Debug)]
struct AsProgram(Program, &'static str);

impl InternalAuth for AsProgram {
    fn caller(&self, _request: &Request) -> Result<InternalCaller, ApiError> {
        Ok(InternalCaller::Program(ProgramCaller {
            program: self.0,
            role: self.1.to_owned(),
            install_id: Uuid::nil(),
        }))
    }
}

/// What the fakes saw and do.
#[derive(Debug, Default)]
struct Fake {
    live: bool,
    compute: Option<&'static str>,
    may_run: bool,
    /// The caller does not see the compute.
    hidden: bool,
    run_error: Option<ApiError>,
    rows: usize,
    bytes_cut: bool,
    /// The time was up before the engine answered: no column, no row.
    nothing_in_time: bool,
    calls: Mutex<Vec<String>>,
    caps: Mutex<Option<StatementCaps>>,
    records: Mutex<Vec<StatementRecord>>,
    /// Signalled after each record is kept: a test waits on it, not on scheduler yields.
    written: tokio::sync::Notify,
}

impl Fake {
    fn ok() -> Self {
        Self {
            live: true,
            compute: Some("cmp_1"),
            may_run: true,
            rows: 2,
            ..Self::default()
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    fn records(&self) -> Vec<StatementRecord> {
        self.records.lock().map(|r| r.clone()).unwrap_or_default()
    }

    fn note(&self, call: &str) {
        if let Ok(mut c) = self.calls.lock() {
            c.push(call.to_owned());
        }
    }
}

impl McpTokenRows for Fake {
    fn live<'a>(&'a self, request: &'a StatementRequest) -> BackendFuture<'a, bool> {
        self.note(&format!("live {}", request.jti));
        Box::pin(async move { Ok(self.live) })
    }
}

impl StatementComputes for Fake {
    fn resolve<'a>(&'a self, _request: &'a StatementRequest) -> BackendFuture<'a, ComputeRef> {
        self.note("resolve");
        Box::pin(async move {
            self.compute
                .map(|id| ComputeRef { id: id.to_owned() })
                .ok_or_else(no_compute)
        })
    }

    fn may_run<'a>(
        &'a self,
        _request: &'a StatementRequest,
        compute: &'a ComputeRef,
    ) -> BackendFuture<'a, ()> {
        self.note(&format!("may_run {}", compute.id));
        Box::pin(async move {
            if self.hidden {
                Err(ApiError::not_found())
            } else if self.may_run {
                Ok(())
            } else {
                Err(ApiError::permission_denied(
                    "No RUN on the compute.",
                    json!([{"check": "grant"}]),
                ))
            }
        })
    }

    fn run<'a>(
        &'a self,
        _request: &'a StatementRequest,
        _compute: &'a ComputeRef,
        caps: StatementCaps,
    ) -> BackendFuture<'a, StatementRows> {
        self.note("run");
        if let Ok(mut c) = self.caps.lock() {
            *c = Some(caps);
        }
        Box::pin(async move {
            if let Some(e) = &self.run_error {
                return Err(e.clone());
            }
            Ok(StatementRows {
                query_id: "q_7".to_owned(),
                columns: if self.nothing_in_time {
                    Vec::new()
                } else {
                    vec!["n".to_owned()]
                },
                rows: (0..self.rows).map(|i| vec![Some(i.to_string())]).collect(),
                more: false,
                bytes_cut: self.bytes_cut,
                timed_out: self.nothing_in_time,
            })
        })
    }
}

impl StatementAudit for Fake {
    fn record(&self, record: StatementRecord) -> BackendFuture<'_, ()> {
        if let Ok(mut r) = self.records.lock() {
            r.push(record);
        }
        self.written.notify_one();
        Box::pin(async { Ok(()) })
    }
}

fn router(fake: &Arc<Fake>, caller: AsProgram) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(vec![&VERSION, &STATEMENTS]).map_err(|p| format!("{p:?}"))?;
    let backends = StatementBackends::new(
        Arc::clone(fake) as Arc<dyn McpTokenRows>,
        Arc::clone(fake) as Arc<dyn StatementComputes>,
        Arc::clone(fake) as Arc<dyn StatementAudit>,
    );
    Ok(
        ApiRouter::internal(table, Listener::ProgramInternal, Arc::new(caller))?
            .mount(&STATEMENTS, run_statement)?
            .finish(backends, FrameConfig::default())?,
    )
}

fn mcp() -> AsProgram {
    AsProgram(Program::Dataplane, "platform-mcp")
}

fn body(sql: &str) -> Value {
    json!({
        "org_id": "org_1",
        "workspace_id": "ws_1",
        "principal": {"kind": "person", "id": "usr_1"},
        "client_id": "cli_1",
        "jti": "jti-1",
        "sql": sql,
    })
}

async fn call(router: Router, body: &Value) -> Result<(StatusCode, Value), Box<dyn Error>> {
    call_at(router, "/internal/v1/mcp/statements", body).await
}

async fn call_at(
    router: Router,
    path: &str,
    body: &Value,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let request = Request::post(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))?;
    let response = router.oneshot(request).await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

fn class(answer: &Value) -> Option<&str> {
    answer.pointer("/error/class").and_then(Value::as_str)
}

fn outcomes(fake: &Fake) -> Vec<StatementOutcome> {
    fake.records().iter().map(|r| r.outcome).collect()
}

/// The backend stopped at the byte limit: the answer says so, for a cut table must not read as a whole one.
#[tokio::test]
async fn rows_cut_at_the_byte_limit_are_named() -> TestResult {
    let fake = Arc::new(Fake {
        bytes_cut: true,
        ..Fake::ok()
    });
    let (status, answer) = call(router(&fake, mcp())?, &body("SELECT n FROM t")).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let text: StatementText = serde_json::from_value(answer)?;
    assert!(
        text.text
            .contains("Cut at 2 rows: the table reached max_bytes"),
        "{}",
        text.text
    );
    Ok(())
}

/// Nothing came back in time: the caller is told so, and the record does not count as a query that ran.
#[tokio::test]
async fn a_statement_whose_time_ends_before_its_first_rows_is_recorded_as_cancelled() -> TestResult
{
    let fake = Arc::new(Fake {
        rows: 0,
        nothing_in_time: true,
        ..Fake::ok()
    });
    let (status, answer) = call(router(&fake, mcp())?, &body("SELECT n FROM t")).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let text: StatementText = serde_json::from_value(answer)?;
    assert!(text.text.contains("Stopped after"), "{}", text.text);
    assert_eq!(outcomes(&fake), [StatementOutcome::Cancelled]);
    let records = fake.records();
    assert_eq!(records[0].query_id.as_deref(), Some("q_7"));
    assert_eq!(records[0].reason_class, None);
    Ok(())
}

#[tokio::test]
async fn runs_and_records_the_statement() -> TestResult {
    let fake = Arc::new(Fake::ok());
    let (status, answer) = call(router(&fake, mcp())?, &body("SELECT n FROM t")).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let text: StatementText = serde_json::from_value(answer)?;
    assert_eq!(text.text, "2 rows.\nn\n0\n1\n");
    assert_eq!(
        fake.calls(),
        ["live jti-1", "resolve", "may_run cmp_1", "run"]
    );
    let records = fake.records();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.outcome, StatementOutcome::Succeeded);
    assert_eq!(record.compute_id.as_deref(), Some("cmp_1"));
    assert_eq!(record.query_id.as_deref(), Some("q_7"));
    assert_eq!(
        (record.client_id.as_str(), record.jti.as_str()),
        ("cli_1", "jti-1")
    );
    assert_eq!(
        record.principal,
        PrincipalRef {
            kind: PrincipalKind::Person,
            id: "usr_1".to_owned(),
            name: None,
        }
    );
    Ok(())
}

#[tokio::test]
async fn the_platformd_role_may_call_it_and_no_other_program() -> TestResult {
    let fake = Arc::new(Fake::ok());
    let (status, _) = call(
        router(&fake, AsProgram(Program::Platformd, "platform-mcp"))?,
        &body("SELECT 1"),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    for caller in [
        AsProgram(Program::Dataplane, "files"),
        AsProgram(Program::Router, "platform-mcp"),
        AsProgram(Program::Platformd, "default"),
    ] {
        let fake = Arc::new(Fake::ok());
        let (status, _) = call(router(&fake, caller)?, &body("SELECT 1")).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(fake.calls().is_empty() && fake.records().is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn a_jti_without_a_live_row_is_absent_and_leaves_no_record() -> TestResult {
    let fake = Arc::new(Fake {
        live: false,
        ..Fake::ok()
    });
    let (status, answer) = call(router(&fake, mcp())?, &body("SELECT 1")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Marked, so the route's client can tell a dead token from a hidden compute and ask for a new sign-in.
    assert_eq!(class(&answer), Some(TOKEN_NOT_LIVE), "{answer}");
    assert_eq!(fake.calls(), ["live jti-1"]);
    assert!(fake.records().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_secret_is_refused_before_anything_runs() -> TestResult {
    let fake = Arc::new(Fake::ok());
    let sql = "SELECT * FROM read_csv('postgresql://admin:hunter22@db.example.com/x')";
    let (status, answer) = call(router(&fake, mcp())?, &body(sql)).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(class(&answer), Some(SECRET_IN_ARGUMENT));
    assert!(!answer.to_string().contains("hunter22"), "{answer}");
    assert_eq!(fake.calls(), ["live jti-1"]);
    assert_eq!(outcomes(&fake), [StatementOutcome::Refused]);
    Ok(())
}

#[tokio::test]
async fn no_compute_and_no_run_are_refusals_on_the_record() -> TestResult {
    let fake = Arc::new(Fake {
        compute: None,
        ..Fake::ok()
    });
    let (status, answer) = call(router(&fake, mcp())?, &body("SELECT 1")).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(class(&answer), Some("KRISHIV_MCP_NO_COMPUTE"));
    assert_eq!(fake.calls(), ["live jti-1", "resolve"]);
    assert_eq!(outcomes(&fake), [StatementOutcome::Refused]);
    assert_eq!(fake.records()[0].compute_id, None);
    assert_eq!(fake.records()[0].chain, None);

    let fake = Arc::new(Fake {
        may_run: false,
        ..Fake::ok()
    });
    let (status, _) = call(router(&fake, mcp())?, &body("SELECT 1")).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(fake.calls(), ["live jti-1", "resolve", "may_run cmp_1"]);
    assert_eq!(outcomes(&fake), [StatementOutcome::Refused]);
    assert_eq!(fake.records()[0].compute_id.as_deref(), Some("cmp_1"));
    // The decision's chain is in the record of a missing grant, and in no other.
    assert_eq!(fake.records()[0].chain, Some(json!([{"check": "grant"}])));
    Ok(())
}

#[tokio::test]
async fn a_compute_the_caller_does_not_see_is_not_in_the_record() -> TestResult {
    let fake = Arc::new(Fake {
        hidden: true,
        ..Fake::ok()
    });
    let (status, _) = call(router(&fake, mcp())?, &body("SELECT 1")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(fake.calls(), ["live jti-1", "resolve", "may_run cmp_1"]);
    assert_eq!(outcomes(&fake), [StatementOutcome::Refused]);
    assert_eq!(fake.records()[0].compute_id, None);
    assert_eq!(fake.records()[0].chain, None);
    Ok(())
}

#[tokio::test]
async fn engine_refusals_and_failures_are_told_apart() -> TestResult {
    for (error, status, outcome) in [
        (
            ApiError::new(ErrorCode::PermissionDenied, "Read-only session.")
                .with_class(STATEMENT_NOT_ALLOWED, None),
            StatusCode::FORBIDDEN,
            StatementOutcome::Refused,
        ),
        (
            ApiError::new(ErrorCode::RateLimited, "Too many statements.")
                .with_class("KRISHIV_AGENT_LIMIT_EXCEEDED", None),
            StatusCode::TOO_MANY_REQUESTS,
            StatementOutcome::Refused,
        ),
        (
            ApiError::new(ErrorCode::QuotaExceeded, "The scan budget is spent.")
                .with_class("KRISHIV_AGENT_LIMIT_EXCEEDED", None),
            StatusCode::FORBIDDEN,
            StatementOutcome::Refused,
        ),
        (
            ApiError::new(ErrorCode::Unavailable, "The compute is starting.")
                .with_class("KRISHIV_MCP_COMPUTE_STARTING", None),
            StatusCode::SERVICE_UNAVAILABLE,
            StatementOutcome::Failed,
        ),
    ] {
        let fake = Arc::new(Fake {
            run_error: Some(error),
            ..Fake::ok()
        });
        let (got, _) = call(router(&fake, mcp())?, &body("SELECT 1")).await?;
        assert_eq!(got, status);
        assert_eq!(outcomes(&fake), [outcome]);
    }
    Ok(())
}

#[tokio::test]
async fn caps_reach_the_runner_clamped() -> TestResult {
    let fake = Arc::new(Fake::ok());
    let mut request = body("SELECT 1");
    request["max_rows"] = json!(5_000);
    request["max_seconds"] = json!(2.5);
    let (status, _) = call(router(&fake, mcp())?, &request).await?;
    assert_eq!(status, StatusCode::OK);
    let caps = fake.caps.lock().map(|c| *c).ok().flatten();
    assert_eq!(caps.map(|c| c.max_rows), Some(DEFAULT_MAX_ROWS));
    assert_eq!(caps.map(|c| c.max_seconds), Some(2.5));
    Ok(())
}

#[tokio::test]
async fn bad_bodies_are_refused_before_the_token_check() -> TestResult {
    let mut unknown = body("SELECT 1");
    unknown["token"] = json!("eyJ...");
    let mut empty = body("SELECT 1");
    empty["jti"] = json!("");
    let mut seconds = body("SELECT 1");
    seconds["max_seconds"] = json!(0);
    let mut rows = body("SELECT 1");
    rows["max_rows"] = json!(0);
    let mut bytes = body("SELECT 1");
    bytes["max_bytes"] = json!(0);
    for bad in [unknown, empty, seconds, rows, bytes] {
        let fake = Arc::new(Fake::ok());
        let (status, answer) = call(router(&fake, mcp())?, &bad).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad} {answer}");
        assert!(fake.calls().is_empty() && fake.records().is_empty());
    }
    Ok(())
}

/// The role gave up: the handler's future is dropped while the statement runs, and the record says `cancelled`.
#[tokio::test]
async fn a_dropped_call_is_recorded_cancelled() -> TestResult {
    #[derive(Debug)]
    struct Hangs(Arc<Fake>, tokio::sync::Notify);

    impl McpTokenRows for Hangs {
        fn live<'a>(&'a self, request: &'a StatementRequest) -> BackendFuture<'a, bool> {
            self.0.live(request)
        }
    }

    impl StatementComputes for Hangs {
        fn resolve<'a>(&'a self, request: &'a StatementRequest) -> BackendFuture<'a, ComputeRef> {
            self.0.resolve(request)
        }

        fn may_run<'a>(
            &'a self,
            request: &'a StatementRequest,
            compute: &'a ComputeRef,
        ) -> BackendFuture<'a, ()> {
            self.0.may_run(request, compute)
        }

        fn run<'a>(
            &'a self,
            _request: &'a StatementRequest,
            _compute: &'a ComputeRef,
            _caps: StatementCaps,
        ) -> BackendFuture<'a, StatementRows> {
            Box::pin(async move {
                self.1.notify_one();
                std::future::pending().await
            })
        }
    }

    let fake = Arc::new(Fake::ok());
    let hangs = Arc::new(Hangs(Arc::clone(&fake), tokio::sync::Notify::new()));
    let table = RouteTable::new(vec![&VERSION, &STATEMENTS]).map_err(|p| format!("{p:?}"))?;
    let backends = StatementBackends::new(
        Arc::clone(&hangs) as Arc<dyn McpTokenRows>,
        Arc::clone(&hangs) as Arc<dyn StatementComputes>,
        Arc::clone(&fake) as Arc<dyn StatementAudit>,
    );
    let router = ApiRouter::internal(table, Listener::ProgramInternal, Arc::new(mcp()))?
        .mount(&STATEMENTS, run_statement)?
        .finish(backends, FrameConfig::default())?;
    let mut task = tokio::spawn(async move { call(router, &body("SELECT 1")).await.is_ok() });
    reached(&hangs.1, &mut task, "the runner").await?;
    task.abort();
    // The record is written by a detached task: wait for the store's signal.
    signalled(&fake.written, "the record").await?;
    assert_eq!(outcomes(&fake), [StatementOutcome::Cancelled]);
    assert_eq!(fake.records()[0].compute_id.as_deref(), Some("cmp_1"));
    Ok(())
}

/// An audit store that holds each write until released, and may fail it.
#[derive(Debug)]
struct SlowAudit {
    inner: Arc<Fake>,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    fail: bool,
}

impl StatementAudit for SlowAudit {
    fn record(&self, record: StatementRecord) -> BackendFuture<'_, ()> {
        Box::pin(async move {
            self.entered.notify_one();
            self.release.notified().await;
            if self.fail {
                return Err(ApiError::new(ErrorCode::Unavailable, "The store is busy.")
                    .with_cause("pool timed out"));
            }
            self.inner.record(record).await
        })
    }
}

/// The role gives up while the record's write waits on a slow store: the write still ends, once, with the
/// statement's real outcome; a failed write that no answer carries is logged.
#[tokio::test]
async fn a_call_dropped_during_the_record_write_still_writes_it() -> TestResult {
    for fail in [false, true] {
        let fake = Arc::new(Fake::ok());
        let audit = Arc::new(SlowAudit {
            inner: Arc::clone(&fake),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            fail,
        });
        let lines: Arc<Mutex<Vec<ErrorLine>>> = Arc::default();
        let log = Arc::clone(&lines);
        let logged = Arc::new(tokio::sync::Notify::new());
        let log_signal = Arc::clone(&logged);
        let table = RouteTable::new(vec![&VERSION, &STATEMENTS]).map_err(|p| format!("{p:?}"))?;
        let backends = StatementBackends::new(
            Arc::clone(&fake) as Arc<dyn McpTokenRows>,
            Arc::clone(&fake) as Arc<dyn StatementComputes>,
            Arc::clone(&audit) as Arc<dyn StatementAudit>,
        )
        .with_lost_write_log(Arc::new(move |line: &ErrorLine| {
            if let Ok(mut l) = log.lock() {
                l.push(line.clone());
            }
            log_signal.notify_one();
        }));
        let router = ApiRouter::internal(table, Listener::ProgramInternal, Arc::new(mcp()))?
            .mount(&STATEMENTS, run_statement)?
            .finish(backends, FrameConfig::default())?;
        let mut task = tokio::spawn(async move { call(router, &body("SELECT 1")).await.is_ok() });
        reached(&audit.entered, &mut task, "the record write").await?;
        task.abort();
        let _ = task.await;
        audit.release.notify_one();
        // The write ends in a detached task: wait for the store's or the log's signal.
        if fail {
            signalled(&logged, "the lost-write log").await?;
        } else {
            signalled(&fake.written, "the record").await?;
        }
        let lines = lines.lock().map(|l| l.clone()).unwrap_or_default();
        if fail {
            assert!(fake.records().is_empty());
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert_eq!(lines[0].code, "unavailable");
            assert!(
                lines[0]
                    .cause
                    .as_str()
                    .contains("mcp_statement.run record lost (org ")
                    && lines[0].cause.as_str().contains(", jti ")
                    && lines[0].cause.as_str().contains(", query ")
                    && lines[0].cause.as_str().contains("pool timed out"),
                "{}",
                lines[0].cause
            );
        } else {
            assert_eq!(outcomes(&fake), [StatementOutcome::Succeeded]);
            assert_eq!(fake.records()[0].query_id.as_deref(), Some("q_7"));
            assert!(lines.is_empty(), "{lines:?}");
        }
    }
    Ok(())
}

impl McpReads for Fake {
    fn read<'a>(&'a self, request: &'a ReadRequest) -> BackendFuture<'a, ReadAnswer> {
        self.note(&format!("read {} {:?}", request.principal.id, request.read));
        Box::pin(async move {
            let mut answer = ReadAnswer::default();
            answer.result.insert("id".to_owned(), json!("cmp_1"));
            Ok(answer)
        })
    }
}

/// The read route, with its backend or as a process without one mounts it.
fn reads_router(
    fake: &Arc<Fake>,
    caller: AsProgram,
    backend: bool,
) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(vec![&VERSION, &READS]).map_err(|p| format!("{p:?}"))?;
    let mut backends = StatementBackends::new(
        Arc::clone(fake) as Arc<dyn McpTokenRows>,
        Arc::clone(fake) as Arc<dyn StatementComputes>,
        Arc::clone(fake) as Arc<dyn StatementAudit>,
    );
    if backend {
        backends = backends.with_reads(Arc::clone(fake) as Arc<dyn McpReads>);
    }
    Ok(
        ApiRouter::internal(table, Listener::ProgramInternal, Arc::new(caller))?
            .mount(&READS, run_read)?
            .finish(backends, FrameConfig::default())?,
    )
}

const READS_PATH: &str = "/internal/v1/mcp/reads";

fn read_body() -> Value {
    json!({
        "org_id": "org_1",
        "workspace_id": "ws_1",
        "principal": {"kind": "person", "id": "usr_1"},
        "client_id": "cli_1",
        "jti": "jti-1",
        "read": {"tool": "get_compute", "compute": "c1"},
    })
}

#[tokio::test]
async fn a_read_is_answered_after_the_token_is_found_live() -> TestResult {
    let fake = Arc::new(Fake::ok());
    let (status, answer) =
        call_at(reads_router(&fake, mcp(), true)?, READS_PATH, &read_body()).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer, json!({"result": {"id": "cmp_1"}}));
    let read = Read::GetCompute {
        compute: "c1".to_owned(),
    };
    assert_eq!(
        fake.calls(),
        ["live jti-1".to_owned(), format!("read usr_1 {read:?}")]
    );
    // A read runs no statement, so it owes no statement record.
    assert!(fake.records().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_read_with_a_dead_token_reaches_no_data() -> TestResult {
    let fake = Arc::new(Fake {
        live: false,
        ..Fake::ok()
    });
    let (status, answer) =
        call_at(reads_router(&fake, mcp(), true)?, READS_PATH, &read_body()).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(class(&answer), Some(TOKEN_NOT_LIVE), "{answer}");
    assert_eq!(fake.calls(), ["live jti-1"]);
    Ok(())
}

#[tokio::test]
async fn a_read_without_a_backend_or_from_another_program_is_absent() -> TestResult {
    let fake = Arc::new(Fake::ok());
    let (status, answer) =
        call_at(reads_router(&fake, mcp(), false)?, READS_PATH, &read_body()).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_ne!(class(&answer), Some(TOKEN_NOT_LIVE), "{answer}");
    let other = AsProgram(Program::Dataplane, "router");
    let (status, _) = call_at(reads_router(&fake, other, true)?, READS_PATH, &read_body()).await?;
    assert_ne!(status, StatusCode::OK);
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    Ok(())
}

#[tokio::test]
async fn a_bad_read_is_refused_before_the_token_check() -> TestResult {
    let fake = Arc::new(Fake::ok());
    let mut empty = read_body();
    empty["jti"] = json!("");
    let mut extra = read_body();
    extra["sql"] = json!("SELECT 1");
    let mut argument = read_body();
    argument["read"]["workspace"] = json!("ws_2");
    let mut tool = read_body();
    tool["read"] = json!({"tool": "drop_compute", "compute": "c1"});
    for bad in [empty, extra, argument, tool] {
        let (status, answer) = call_at(reads_router(&fake, mcp(), true)?, READS_PATH, &bad).await?;
        assert!(status.is_client_error(), "{bad}: {status} {answer}");
        assert_ne!(status, StatusCode::NOT_FOUND, "{bad}");
    }
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    Ok(())
}

impl McpActivity for Fake {
    fn write<'a>(&'a self, request: &'a ActivityRequest) -> BackendFuture<'a, ActivityWritten> {
        self.note(&format!(
            "activity {} {} {}",
            request.org_id,
            request.workspace_id,
            request.rows.len()
        ));
        let written = request.rows.len() as u64;
        Box::pin(async move { Ok(ActivityWritten { written }) })
    }
}

/// The activity route, with its backend or as a process without one mounts it.
fn activity_router(
    fake: &Arc<Fake>,
    caller: AsProgram,
    backend: bool,
) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(vec![&VERSION, &ACTIVITY]).map_err(|p| format!("{p:?}"))?;
    let mut backends = StatementBackends::new(
        Arc::clone(fake) as Arc<dyn McpTokenRows>,
        Arc::clone(fake) as Arc<dyn StatementComputes>,
        Arc::clone(fake) as Arc<dyn StatementAudit>,
    );
    if backend {
        backends = backends.with_activity(Arc::clone(fake) as Arc<dyn McpActivity>);
    }
    Ok(
        ApiRouter::internal(table, Listener::ProgramInternal, Arc::new(caller))?
            .mount(&ACTIVITY, write_activity)?
            .finish(backends, FrameConfig::default())?,
    )
}

const ACTIVITY_PATH: &str = "/internal/v1/mcp/activity";

fn activity_body() -> Value {
    json!({"org_id": "org_1", "workspace_id": "ws_1", "rows": [{"n": 1}, {"n": 2}]})
}

#[tokio::test]
async fn the_platformd_role_writes_activity_rows() -> TestResult {
    let fake = Arc::new(Fake::ok());
    let router = activity_router(&fake, mcp(), true)?;
    let (status, answer) = call_at(router, ACTIVITY_PATH, &activity_body()).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer, json!({"written": 2}));
    // The calls are over: no token is looked up, so a revoked one still has its calls written.
    assert_eq!(fake.calls(), ["activity org_1 ws_1 2"]);
    Ok(())
}

#[tokio::test]
async fn activity_rows_are_refused_without_a_backend_from_another_program_or_without_an_owner()
-> TestResult {
    let fake = Arc::new(Fake::ok());
    let router = activity_router(&fake, mcp(), false)?;
    let (status, _) = call_at(router, ACTIVITY_PATH, &activity_body()).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let other = AsProgram(Program::Dataplane, "router");
    let router = activity_router(&fake, other, true)?;
    let (status, _) = call_at(router, ACTIVITY_PATH, &activity_body()).await?;
    assert_ne!(status, StatusCode::OK);
    for field in ["org_id", "workspace_id"] {
        let mut bad = activity_body();
        bad[field] = json!("");
        let router = activity_router(&fake, mcp(), true)?;
        let (status, answer) = call_at(router, ACTIVITY_PATH, &bad).await?;
        assert!(status.is_client_error(), "{bad}: {status} {answer}");
    }
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    Ok(())
}
