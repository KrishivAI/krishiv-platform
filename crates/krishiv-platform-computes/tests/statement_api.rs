// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The temporary statement routes (HQ1-1 slice 2) through the API frame, against a migrated Postgres, with a
//! scripted engine and a fixed access list: run, the repeat's rules, the wait on a start and its `NOT_RUN` end,
//! refusals, the state's follow of an operation, the result page and its refusals, cancel, and that no row data
//! and no engine message is kept.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::alert_statement::{
    AlertStatement, AlertStatements, Progress as AlertProgress,
};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::statement_read::{
    ReadAnswer, ReadOutcome, ReadStatement, StatementReads as _,
};
use krishiv_platform_api::statement_start::{
    StartStatement, StartStatements, StatementStarts as _,
};
use krishiv_platform_api::task_session::{OpenAnswer, TaskSession, TaskSessions as _};
use krishiv_platform_api::{
    ApiRouter, Caller, CallerSession, CallerToken, CapScope, FrameConfig, Listener, RouteEntry,
    RouteTable, TokenCap, TraceContext, trace,
};
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::start::{Outside, ask_stop};
use krishiv_platform_computes::statement_api::{
    self, CancelAnswer, Column, ConnectEngine, ConnectSessions, EngineFailure, KEEP_EVERY,
    NO_COLUMNS, NOT_FINISHED, NoAnswer, PAGE_GONE, Page, PageLimits, PageRead, Progress,
    RefusalRecord, RefusedAgain, RestsOn, ResultTypes, RunDecision, START_GONE, StatementAccess,
    StatementApi, StatementEngine, Submission, Submitted, TOO_LARGE, TYPE_NOT_SHOWN, Target,
};
use krishiv_platform_computes::statements::{
    self, MEMBER_LOST, NOT_RUN, OUTCOME_UNKNOWN, Owner, RESUBMIT_WINDOW, RESULT_LIFE,
    ROW_TOO_LARGE, RUN_REFUSED, Sqlstate, Submitting,
};
use krishiv_platform_engine_client::fake::{self, Fake};
use krishiv_platform_engine_client::load::LoadPlan;
use krishiv_platform_engine_client::{ParamType, ParamValue, Parameters, SessionMode};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::rights_session;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::clock::Clock as _;
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, PlatformId, StatementId, SupportId, TokenId, WorkspaceId,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const CLEAR: Outside = Outside {
    plan: false,
    spending_cap: false,
    quota: false,
    org_certificate_issued: true,
    in_operations_workspace: false,
};

/// What the scripted engine answers, and what it was asked.
#[derive(Default)]
struct Script {
    submits: VecDeque<Submitted>,
    progress: Option<Progress>,
    pages: VecDeque<PageRead>,
    cancel: Option<CancelAnswer>,
    /// A cancel tells the first that it has the target, then waits for the second before it answers.
    hold_cancel: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    /// The first submit waits for this before it answers.
    hold_first: Option<Arc<tokio::sync::Notify>>,
    /// Every submit gets no answer.
    silent_submits: bool,
    /// Whether the member takes sessions that may write; the first `silent_modes` calls get no answer.
    takes_writes: bool,
    silent_modes: u32,
    /// How often it was asked.
    modes_asked: u32,
    /// The question tells the first that it was asked, then waits for the second before it answers.
    hold_mode: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    /// The targets whose progress was asked.
    followed: Vec<Target>,
    /// As a read-only session must: an `INSERT` in a session that only reads is refused.
    refuse_writes_that_only_read: bool,
    submitted: Vec<Submission>,
    cancelled: Vec<Target>,
    /// The trace each cancel was asked in.
    cancel_traces: Vec<Option<TraceContext>>,
    released: Vec<Target>,
    page_cursors: Vec<Option<String>>,
    /// The result types each page read was given.
    page_types: Vec<Option<ResultTypes>>,
}

#[derive(Default)]
struct Engine(Mutex<Script>);

impl Engine {
    fn script(&self) -> std::sync::MutexGuard<'_, Script> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl StatementEngine for Engine {
    fn takes_writes<'a>(&'a self, _target: &'a Target) -> BoxFuture<'a, Result<bool, NoAnswer>> {
        Box::pin(async move {
            let (answer, hold) = {
                let mut script = self.script();
                script.modes_asked += 1;
                if script.silent_modes > 0 {
                    script.silent_modes -= 1;
                    return Err(NoAnswer("no answer".into()));
                }
                (script.takes_writes, script.hold_mode.clone())
            };
            if let Some((asked, answers)) = hold {
                asked.notify_one();
                answers.notified().await;
            }
            Ok(answer)
        })
    }

    fn submit<'a>(&'a self, s: &'a Submission) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        Box::pin(async move {
            let (answer, hold) = {
                let mut script = self.script();
                script.submitted.push(s.clone());
                if script.silent_submits {
                    return Err(NoAnswer("no answer".into()));
                }
                if script.refuse_writes_that_only_read
                    && s.target.mode == SessionMode::Read
                    && s.text.starts_with("INSERT")
                {
                    // A class of this test's engine only: the platform passes the engine's refusal on as it is.
                    return Ok(Submitted::Refused(failure(
                        "TEST_WRITE_IN_READ_ONLY",
                        "read only",
                    )));
                }
                let hold = if script.submitted.len() == 1 {
                    script.hold_first.clone()
                } else {
                    None
                };
                let answer = script.submits.pop_front().unwrap_or(Submitted::Accepted {
                    engine_handle: Some("h1".to_owned()),
                });
                (answer, hold)
            };
            if let Some(hold) = hold {
                hold.notified().await;
            }
            Ok(answer)
        })
    }

    fn submit_load<'a>(
        &'a self,
        _: &'a Target,
        _: LoadPlan,
    ) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        Box::pin(async { Err(NoAnswer("no load is sent here".into())) })
    }

    fn progress<'a>(
        &'a self,
        target: &'a Target,
        _wait: Duration,
    ) -> BoxFuture<'a, Result<Progress, NoAnswer>> {
        Box::pin(async move {
            let mut script = self.script();
            script.followed.push(target.clone());
            script
                .progress
                .clone()
                .ok_or_else(|| NoAnswer("down".into()))
        })
    }

    fn page<'a>(
        &'a self,
        _target: &'a Target,
        cursor: Option<&'a str>,
        types: Option<&'a ResultTypes>,
        _limits: PageLimits,
    ) -> BoxFuture<'a, Result<PageRead, NoAnswer>> {
        Box::pin(async move {
            let mut script = self.script();
            script.page_cursors.push(cursor.map(str::to_owned));
            script.page_types.push(types.cloned());
            script
                .pages
                .pop_front()
                .ok_or_else(|| NoAnswer("down".into()))
        })
    }

    fn release<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.script().released.push(target.clone()) })
    }

    fn cancel<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<CancelAnswer, NoAnswer>> {
        Box::pin(async move {
            let (answer, hold) = {
                let mut script = self.script();
                script.cancelled.push(target.clone());
                script.cancel_traces.push(trace::current());
                (script.cancel, script.hold_cancel.clone())
            };
            if let Some((has_it, answers)) = hold {
                has_it.notify_one();
                answers.notified().await;
            }
            answer.ok_or_else(|| NoAnswer("down".into()))
        })
    }
}

/// The router's access check in front of every route: what it was asked, and a refusal to answer when set.
#[derive(Default)]
struct Gate(Mutex<GateState>);

/// One question to the gate: verb, resource kind, the path's parameters.
type Asked = (&'static str, &'static str, Vec<(String, String)>);

#[derive(Default)]
struct GateState {
    refuse: Option<krishiv_platform_types::ApiError>,
    asked: Vec<Asked>,
}

impl AccessCheck for Gate {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        _entry: &'static RouteEntry,
        params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.asked.push((verb, resource_kind, params.to_vec()));
        let refused = state.refuse.clone();
        Box::pin(async move { refused.map_or(Ok(()), Err) })
    }
}

/// `RUN` by compute: absent means allowed.
#[derive(Default)]
struct Access {
    decisions: Mutex<HashMap<Uuid, RunDecision>>,
    rests: Rests,
}

fn held<T>(of: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    of.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What a request rested on, and whether it still holds: the answer when it ended, and each time it was asked.
#[derive(Default)]
struct Rests {
    ended: Mutex<Option<ErrorCode>>,
    /// The one token that ended; `None`: whatever a request rested on.
    only: Mutex<Option<Uuid>>,
    asked: Mutex<Vec<(RestsOn, RefusalRecord)>>,
}

impl Rests {
    fn still(&self, rests: &RestsOn, record: RefusalRecord) -> Option<RefusedAgain> {
        held(&self.asked).push((rests.clone(), record));
        if let Some(only) = *held(&self.only)
            && rests.token != Some(CallerToken(TokenId::from_uuid(only)))
        {
            return None;
        }
        held(&self.ended).map(|code| RefusedAgain {
            answer: ApiError::new(code, "ended"),
            reason: "ended",
            chain: None,
        })
    }
}

impl Access {
    fn decided(&self, compute_id: Uuid) -> RunDecision {
        held(&self.decisions)
            .get(&compute_id)
            .cloned()
            .unwrap_or(RunDecision::Allowed { may_write: false })
    }

    fn now(&self, compute_id: Uuid, decision: RunDecision) {
        held(&self.decisions).insert(compute_id, decision);
    }
}

impl StatementAccess for Access {
    fn name_key(&self, name: &str) -> String {
        name.to_lowercase()
    }

    fn run<'a>(
        &'a self,
        _caller: &'a Caller,
        _recorder: &'a Recorder,
        _workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>> {
        Box::pin(async move { Ok(self.decided(compute_id)) })
    }

    fn run_again<'a>(
        &'a self,
        _owner: &'a Owner,
        compute_id: Uuid,
        _record: RefusalRecord,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>> {
        Box::pin(async move { Ok(self.decided(compute_id)) })
    }

    fn still_rests<'a>(
        &'a self,
        _owner: &'a Owner,
        _compute_id: Uuid,
        rests: &'a RestsOn,
        record: RefusalRecord,
    ) -> BoxFuture<'a, Result<Option<RefusedAgain>, ApiError>> {
        let ended = self.rests.still(rests, record);
        Box::pin(async move { Ok(ended) })
    }

    fn record_refusal<'a>(
        &'a self,
        _owner: &'a Owner,
        _compute_id: Uuid,
        _reason: &'static str,
        _chain: Option<&'a Value>,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async { Ok(()) })
    }

    fn record_hidden<'a>(
        &'a self,
        _caller: &'a Caller,
        _recorder: &'a Recorder,
        _workspace_id: Uuid,
        _compute_id: Uuid,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async { Ok(()) })
    }

    fn outside(&self, _org_id: Uuid) -> BoxFuture<'_, Result<Outside, ApiError>> {
        Box::pin(async { Ok(CLEAR) })
    }
}

/// One test's world: a database, a compute `etl` (stopped, with its claim row), the routes, the engine.
struct World {
    db: TestDb,
    key: ComputeKey,
    principal: Uuid,
    clock: Arc<ManualClock>,
    engine: Arc<Engine>,
    /// The engine's references with no submit task running.
    engine_refs: usize,
    access: Arc<Access>,
    gate: Arc<Gate>,
    app: Router,
    metrics: Arc<Metrics>,
}

/// The caller from test headers (the authentication layer's stand-in).
fn header_id(request: &Request, name: &str) -> Option<Uuid> {
    request
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<Uuid>().ok())
}

async fn authenticate(mut request: Request, next: Next) -> Response {
    let org = header_id(&request, "x-test-org");
    let principal = header_id(&request, "x-test-principal");
    if let (Some(org_id), Some(principal_id)) = (org, principal) {
        request.extensions_mut().insert(Caller {
            org_id,
            principal_id,
        });
    }
    let scope = request.headers().get("x-test-scope").map(|v| v.as_bytes());
    let scope = match scope {
        Some(b"read") => Some(CapScope::Read),
        Some(b"run") => Some(CapScope::Run),
        Some(b"write") => Some(CapScope::Write),
        _ => None,
    };
    if let Some(scope) = scope {
        request.extensions_mut().insert(TokenCap {
            scope,
            workspaces: Vec::new().into(),
        });
    }
    if let Some(token) = header_id(&request, "x-test-token") {
        let token = CallerToken(TokenId::from_uuid(token));
        request.extensions_mut().insert(token);
    }
    if let Some(session) = header_id(&request, "x-test-session") {
        request.extensions_mut().insert(CallerSession(session));
    }
    next.run(request).await
}

/// A process serving the routes over `api`.
fn replica(
    mut api: StatementApi,
    start_poll: Duration,
    gate: Arc<Gate>,
    denials: Denials,
) -> Result<Router, Box<dyn Error>> {
    api.start_poll = start_poll;
    api.row_poll = Duration::from_millis(20);
    let table = RouteTable::new(statement_api::entries())
        .map_err(|p| format!("the table is valid: {p:?}"))?;
    let app = statement_api::mount(
        ApiRouter::<StatementApi>::new(table, Listener::Public)
            .authenticate(axum::middleware::from_fn(authenticate))
            .access(gate)
            .denials(denials),
    )?
    .finish(api, FrameConfig::default())?;
    Ok(app)
}

impl World {
    /// A right of someone in the workspace changes, as every writer of grants and roles raises this.
    async fn rights_change(&self) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        sqlx::query(
            "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) VALUES ($1, $2, 1) \
             ON CONFLICT (org_id, workspace_id) DO UPDATE SET version = workspace_permission_versions.version + 1",
        )
        .bind(self.key.org_id)
        .bind(self.key.workspace_id)
        .execute(&mut admin)
        .await?;
        Ok(())
    }

    /// The session the row names.
    async fn session(&self, id: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = id.parse::<StatementId>()?.as_uuid();
        let mut tx = self
            .db
            .store
            .workspace(self.key.org_id, self.key.workspace_id)
            .await?;
        Ok(
            sqlx::query_scalar("SELECT session_id FROM console_statements WHERE id = $1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?,
        )
    }

    /// The routes of a process started after this one's end.
    fn restart(&mut self) -> TestResult {
        let api = StatementApi::new(
            self.db.store.clone(),
            self.access.clone(),
            self.engine.clone(),
            self.clock.clone(),
        );
        let denials = Denials::new(self.db.store.clone(), self.clock.clone());
        self.app = replica(api, Duration::from_millis(20), self.gate.clone(), denials)?;
        Ok(())
    }

    async fn new(label: &str) -> Result<Self, Box<dyn Error>> {
        Self::polling(label, Duration::from_millis(20)).await
    }

    /// With the submit task's start poll at `start_poll`.
    async fn polling(label: &str, start_poll: Duration) -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let key = compute(&db, label).await?;
        let clock = Arc::new(ManualClock::at(now()?));
        let engine = Arc::new(Engine::default());
        let access = Arc::new(Access::default());
        let gate = Arc::new(Gate::default());
        let api = StatementApi::new(
            db.store.clone(),
            access.clone(),
            engine.clone(),
            clock.clone(),
        );
        let metrics = Arc::clone(&api.metrics);
        let denials = Denials::new(db.store.clone(), clock.clone());
        let app = replica(api, start_poll, gate.clone(), denials)?;
        let engine_refs = Arc::strong_count(&engine);
        Ok(Self {
            db,
            key,
            principal: Uuid::new_v4(),
            clock,
            engine,
            engine_refs,
            access,
            gate,
            app,
            metrics,
        })
    }

    fn ws(&self) -> String {
        WorkspaceId::from_uuid(self.key.workspace_id).to_string()
    }

    async fn call(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
        principal: Option<Uuid>,
        idempotency_key: Option<&str>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-test-org", self.key.org_id.to_string());
        if let Some(p) = principal {
            request = request.header("x-test-principal", p.to_string());
        }
        if let Some(k) = idempotency_key {
            request = request.header("idempotency-key", k);
        }
        let body = match body {
            Some(v) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let response = self.app.clone().oneshot(request.body(body)?).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok((
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    }

    async fn run(
        &self,
        body: Value,
        key: Option<&str>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!("/api/v1/w/{}/statements", self.ws());
        self.call("POST", &uri, Some(body), Some(self.principal), key)
            .await
    }

    async fn state(&self, id: &str, wait: u32) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!(
            "/api/v1/w/{}/statements/{id}?wait_timeout={wait}",
            self.ws()
        );
        self.call("GET", &uri, None, Some(self.principal), None)
            .await
    }

    async fn result(
        &self,
        id: &str,
        token: Option<&str>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let mut uri = format!("/api/v1/w/{}/statements/{id}/result", self.ws());
        if let Some(t) = token {
            uri.push_str("?page_token=");
            uri.push_str(t);
        }
        self.call("GET", &uri, None, Some(self.principal), None)
            .await
    }

    async fn cancel(&self, id: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!("/api/v1/w/{}/statements/{id}:cancel", self.ws());
        self.call("POST", &uri, None, Some(self.principal), None)
            .await
    }

    /// Reads the state until `until` holds, waiting at most 5 s.
    async fn state_until(
        &self,
        id: &str,
        until: impl Fn(&Value) -> bool,
    ) -> Result<Value, Box<dyn Error>> {
        for _ in 0..250 {
            let (status, body) = self.state(id, 0).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
            if until(&body) {
                return Ok(body);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err(format!("statement {id} never reached the state").into())
    }

    /// Waits until every submit task has ended: each holds the engine while it runs.
    async fn tasks_ended(&self) -> TestResult {
        for _ in 0..250 {
            if Arc::strong_count(&self.engine) == self.engine_refs {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err("a submit task never ended".into())
    }

    /// Waits until the engine was given `n` statements.
    async fn submits(&self, n: usize) -> TestResult {
        for _ in 0..250 {
            if self.engine.script().submitted.len() >= n {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err(format!("the engine was not given {n} statements").into())
    }

    /// Runs `SELECT 1` under the key `k`, sent with `header` and its id; the statement's id.
    async fn run_sent_with(&self, sent: Option<(&str, Uuid)>) -> Result<String, Box<dyn Error>> {
        let mut request = Request::post(format!("/api/v1/w/{}/statements", self.ws()))
            .header("x-test-org", self.key.org_id.to_string())
            .header("x-test-principal", self.principal.to_string())
            .header("idempotency-key", "k")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some((name, id)) = sent {
            request = request.header(name, id.to_string());
        }
        let request = request.body(Body::from(select("SELECT 1").to_string()))?;
        let response = self.app.clone().oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        id_of(&serde_json::from_slice(&body)?)
    }

    /// The stored row's columns a test checks: state, member, error class and error object.
    async fn stored(
        &self,
        id: &str,
    ) -> Result<(String, Option<Uuid>, Option<String>, Option<Value>), Box<dyn Error>> {
        let id = id.parse::<StatementId>()?.as_uuid();
        let mut tx = self
            .db
            .store
            .workspace(self.key.org_id, self.key.workspace_id)
            .await?;
        let row: (String, Option<Uuid>, Option<String>, Option<Value>) = sqlx::query_as(
            "SELECT state, member_id, error_class, error FROM console_statements WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row)
    }
}

fn now() -> Result<Timestamp, Box<dyn Error>> {
    Ok(Timestamp::from_microsecond(
        Timestamp::now().as_microsecond(),
    )?)
}

/// An organization with one workspace and one stopped compute named `etl` with its claim row.
async fn compute(db: &TestDb, label: &str) -> Result<ComputeKey, Box<dyn Error>> {
    let (org, ws, id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, 'ETL', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(ComputeKey {
        org_id: org,
        workspace_id: ws,
        compute_id: id,
    })
}

/// The compute asked to run, with a running member taking sessions.
async fn serving(w: &World) -> Result<Uuid, Box<dyn Error>> {
    starting(w).await?;
    member(w, "running").await
}

/// The compute should run, with no member yet: its start got its slot.
async fn starting(w: &World) -> TestResult {
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    sqlx::query("UPDATE computes SET desired_state = 'running' WHERE id = $1")
        .bind(w.key.compute_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn member(w: &World, state: &str) -> Result<Uuid, Box<dyn Error>> {
    member_at(w, state, "127.0.0.1:15003").await
}

async fn member_at(w: &World, state: &str, address: &str) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::now_v7();
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, accepts_new, \
                                      address) \
         VALUES ($1, $2, $3, $4, 'small', $5, 'start', true, $6)",
    )
    .bind(w.key.org_id)
    .bind(w.key.workspace_id)
    .bind(id)
    .bind(w.key.compute_id)
    .bind(state)
    .bind(address)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

async fn set_member_state(w: &World, id: Uuid, state: &str) -> TestResult {
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    sqlx::query("UPDATE compute_members SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(state)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

fn id_of(body: &Value) -> Result<String, Box<dyn Error>> {
    Ok(body["id"].as_str().ok_or("no id")?.to_owned())
}

fn class_of(body: &Value) -> Option<&str> {
    body["error"]["class"].as_str()
}

fn select(text: &str) -> Value {
    json!({"text": text, "compute": "etl", "wait_timeout": 0})
}

fn failure(class: &str, message: &str) -> EngineFailure {
    EngineFailure {
        class: class.to_owned(),
        sqlstate: Sqlstate::new("42703"),
        start: Some(7),
        stop: Some(9),
        message: message.to_owned(),
    }
}

fn page(rows: usize, next: Option<&str>) -> PageRead {
    PageRead::Page(Page {
        columns: vec![Column {
            name: "n".to_owned(),
            type_name: "bigint".to_owned(),
            nullable: false,
        }],
        rows: (0..rows).map(|i| vec![json!(i.to_string())]).collect(),
        next_cursor: next.map(str::to_owned),
        oversized_row: false,
        types: None,
        arrow: Vec::new(),
    })
}

/// The `wait_timeout` of a call that expects a finished statement: a finished one answers at once, so the bound
/// only matters on a loaded host (2 s answered `pending` at load 19); under `WAIT_CAP`.
const SETTLE_WAIT: u32 = 20;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_submits_to_the_serving_member_and_follows_to_the_end() -> TestResult {
    let w = World::new("stmtapirun").await?;
    let member_id = serving(&w).await?;
    w.engine.script().progress = Some(Progress::Succeeded { row_count: Some(3) });

    let (status, body) = w
        .run(
            json!({"text": "SELECT 1", "compute": "ETL", "catalog": "main", "wait_timeout": SETTLE_WAIT}),
            Some("k1"),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = id_of(&body)?;
    assert!(id.starts_with("stmt_"), "{id}");
    assert_eq!(body["state"], "succeeded", "{body}");
    assert_eq!(body["compute"], "ETL", "the name as written");
    assert_eq!(body["row_count"], 3);
    assert!(
        body["started_at"].is_string() && body["finished_at"].is_string(),
        "{body}"
    );

    let submitted = w.engine.script().submitted.clone();
    assert_eq!(submitted.len(), 1);
    assert_eq!(
        submitted[0].target.member_id, member_id,
        "the serving member, by id"
    );
    assert_eq!(submitted[0].target.address, "127.0.0.1:15003");
    assert_eq!(
        submitted[0].target.principal, w.principal,
        "the person, never a program"
    );
    assert_eq!(submitted[0].text, "SELECT 1");
    assert_eq!(submitted[0].catalog.as_deref(), Some("main"));

    let (state, member, class, _) = w.stored(&id).await?;
    assert_eq!(
        (state.as_str(), member, class),
        ("succeeded", Some(member_id), None)
    );
    Ok(())
}

/// A member on the `statement` path is sent the statement it acts for on every call, its submit and each follow; a
/// member on the default path is sent none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_path_member_is_told_the_statement_on_every_call() -> TestResult {
    let w = World::new("stmtapiactas").await?;
    let member_id = serving(&w).await?;
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    sqlx::query("UPDATE compute_members SET act_as_path = 'statement' WHERE id = $1")
        .bind(member_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    w.engine.script().progress = Some(Progress::Succeeded { row_count: Some(1) });

    let (status, body) = w
        .run(
            json!({"text": "SELECT 1", "compute": "ETL", "wait_timeout": SETTLE_WAIT}),
            Some("k1"),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let row = id_of(&body)?.parse::<StatementId>()?.as_uuid();
    let (submitted, followed) = {
        let script = w.engine.script();
        (script.submitted.clone(), script.followed.clone())
    };
    assert_eq!(submitted.len(), 1);
    let act_as = submitted[0]
        .target
        .act_as
        .ok_or("the submit acts for the statement")?;
    assert_eq!(act_as.statement_id, row);
    assert!(!followed.is_empty(), "followed");
    assert!(
        followed.iter().all(|t| t.act_as == Some(act_as)),
        "every follow sends the same statement and time"
    );

    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    sqlx::query("UPDATE compute_members SET act_as_path = 'member_token' WHERE id = $1")
        .bind(member_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, body) = w
        .run(
            json!({"text": "SELECT 2", "compute": "ETL", "wait_timeout": SETTLE_WAIT}),
            Some("k2"),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let last = w
        .engine
        .script()
        .submitted
        .last()
        .cloned()
        .ok_or("submitted")?;
    assert_eq!((last.text.as_str(), last.target.act_as), ("SELECT 2", None));
    Ok(())
}

/// The session may write only for a caller whose statements may, on a member that takes such sessions; every other
/// statement reads, and a caller who may not write is never asked about. A member that gives no answer is asked again
/// before anything is recorded or sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_writes_only_where_its_caller_and_its_member_allow_it() -> TestResult {
    for (n, (may_write, takes_writes, silent, mode, asked)) in [
        (true, true, 0, SessionMode::Write, 1),
        (true, true, 2, SessionMode::Write, 3),
        (true, false, 0, SessionMode::Read, 1),
        (false, true, 0, SessionMode::Read, 0),
    ]
    .into_iter()
    .enumerate()
    {
        let w = World::new(&format!("stmtmode{n}")).await?;
        serving(&w).await?;
        w.access
            .decisions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(w.key.compute_id, RunDecision::Allowed { may_write });
        {
            let mut script = w.engine.script();
            script.progress = Some(Progress::Succeeded { row_count: None });
            script.takes_writes = takes_writes;
            script.silent_modes = silent;
        }
        let (status, body) = w
            .run(
                json!({"text": "INSERT INTO t VALUES (1)", "compute": "ETL", "wait_timeout": SETTLE_WAIT}),
                None,
            )
            .await?;
        assert_eq!(
            (status, &body["state"]),
            (StatusCode::OK, &json!("succeeded")),
            "{n}: {body}"
        );
        let script = w.engine.script();
        let modes: Vec<_> = script.submitted.iter().map(|s| s.target.mode).collect();
        assert_eq!((modes, script.modes_asked), (vec![mode], asked), "{n}");
    }
    Ok(())
}

/// A token's scope caps its statements: only `write` lets one of a caller who may write do so, and the member is not
/// asked about the others. Each scope may run statements, and cancel one that has ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_without_the_scope_write_runs_statements_that_only_read() -> TestResult {
    for (scope, mode, asked) in [
        ("read", SessionMode::Read, 0),
        ("run", SessionMode::Read, 0),
        ("write", SessionMode::Write, 1),
    ] {
        let w = World::new(&format!("stmtscope{scope}")).await?;
        serving(&w).await?;
        w.access
            .decisions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(w.key.compute_id, RunDecision::Allowed { may_write: true });
        {
            let mut script = w.engine.script();
            script.progress = Some(Progress::Succeeded { row_count: None });
            script.takes_writes = true;
        }
        let send = |uri: String, body: Value| {
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("x-test-org", w.key.org_id.to_string())
                .header("x-test-principal", w.principal.to_string())
                .header("x-test-scope", scope)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
        };
        let uri = format!("/api/v1/w/{}/statements", w.ws());
        let run = send(
            uri.clone(),
            json!({"text": "INSERT INTO t VALUES (1)", "compute": "ETL", "wait_timeout": SETTLE_WAIT}),
        )?;
        let response = w.app.clone().oneshot(run).await?;
        assert_eq!(response.status(), StatusCode::OK, "{scope}");
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let body: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(body["state"], json!("succeeded"), "{scope}: {body}");
        {
            let script = w.engine.script();
            let modes: Vec<_> = script.submitted.iter().map(|s| s.target.mode).collect();
            assert_eq!((modes, script.modes_asked), (vec![mode], asked), "{scope}");
        }
        let cancel = send(format!("{uri}/{}:cancel", id_of(&body)?), json!({}))?;
        let response = w.app.clone().oneshot(cancel).await?;
        assert_eq!(response.status(), StatusCode::OK, "{scope}");
    }
    Ok(())
}

/// A request with `read_only` cannot write, whatever its caller may do: the engine refuses it, and the member is not
/// asked whether it takes writes. The same key without the field is another request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_that_only_reads_cannot_write() -> TestResult {
    let w = World::new("stmtreadonly").await?;
    serving(&w).await?;
    w.access
        .decisions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(w.key.compute_id, RunDecision::Allowed { may_write: true });
    {
        let mut script = w.engine.script();
        script.takes_writes = true;
        script.refuse_writes_that_only_read = true;
    }
    let request = |read_only: Value| json!({"text": "INSERT INTO t VALUES (1)", "compute": "ETL", "wait_timeout": SETTLE_WAIT, "read_only": read_only});
    let (status, body) = w.run(request(json!(true)), Some("same")).await?;
    assert_eq!((status, &body["state"]), (StatusCode::OK, &json!("failed")));
    assert_eq!(body["error"]["class"], "TEST_WRITE_IN_READ_ONLY", "{body}");
    {
        let script = w.engine.script();
        let modes: Vec<_> = script.submitted.iter().map(|s| s.target.mode).collect();
        assert_eq!((modes, script.modes_asked), (vec![SessionMode::Read], 0));
    }
    let (status, body) = w.run(request(json!(false)), Some("same")).await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["code"], "idempotency_mismatch");
    // Anything but true or false is refused, not read as false.
    let (status, body) = w.run(request(json!("yes")), None).await?;
    assert!(status.is_client_error(), "{status}: {body}");
    assert_eq!(w.engine.script().submitted.len(), 1);
    Ok(())
}

/// What a token's scope lets a statement do is part of its request: the same key and text sent with a token that may
/// write does not answer the statement that could only read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeat_with_a_token_that_may_write_is_a_mismatch() -> TestResult {
    let w = World::new("stmtscoperep").await?;
    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Running);
    let send = |scope: &str| {
        Request::builder()
            .method("POST")
            .uri(format!("/api/v1/w/{}/statements", w.ws()))
            .header("x-test-org", w.key.org_id.to_string())
            .header("x-test-principal", w.principal.to_string())
            .header("x-test-scope", scope)
            .header("idempotency-key", "same")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(select("SELECT 1").to_string()))
    };
    let mut ids = Vec::new();
    for (scope, status) in [
        ("read", StatusCode::OK),
        ("run", StatusCode::OK),
        ("write", StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let response = w.app.clone().oneshot(send(scope)?).await?;
        let got = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let body: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(got, status, "{scope}: {body}");
        if got == StatusCode::OK {
            ids.push(id_of(&body)?);
        } else {
            assert_eq!(body["error"]["code"], "idempotency_mismatch");
        }
    }
    assert_eq!(ids[0], ids[1], "neither token may write: one statement");
    Ok(())
}

/// A token without the scope `write` cancels an open statement that only reads, and none that may write: neither one that
/// waits for a member nor one that runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_without_the_scope_write_cancels_no_open_statement_that_may_write() -> TestResult {
    for scope in ["read", "run"] {
        let w = World::new(&format!("stmtcancelscope{scope}")).await?;
        w.access
            .decisions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(w.key.compute_id, RunDecision::Allowed { may_write: true });
        {
            let mut script = w.engine.script();
            script.progress = Some(Progress::Running);
            script.cancel = Some(CancelAnswer::Cancelled);
            script.takes_writes = true;
        }
        let send = async |uri: String, scope: &str, body: Value| {
            let request = Request::builder()
                .method("POST")
                .uri(uri)
                .header("x-test-org", w.key.org_id.to_string())
                .header("x-test-principal", w.principal.to_string())
                .header("x-test-scope", scope)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))?;
            let response = w.app.clone().oneshot(request).await?;
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
            Ok::<(StatusCode, Value), Box<dyn Error>>((status, serde_json::from_slice(&bytes)?))
        };
        let uri = format!("/api/v1/w/{}/statements", w.ws());
        let statement = json!({"text": "SELECT 1", "compute": "ETL", "wait_timeout": 0});

        // No member serves yet, so both wait; the one of the token `write` is to get a session that may write.
        let (_, body) = send(uri.clone(), "write", statement.clone()).await?;
        let writing = id_of(&body)?;
        let (_, body) = send(uri.clone(), scope, statement.clone()).await?;
        let reading = id_of(&body)?;
        let refused = async |id: &str| -> TestResult {
            let (status, body) = send(format!("{uri}/{id}:cancel"), scope, json!({})).await?;
            assert_eq!(status, StatusCode::FORBIDDEN, "{scope}: {body}");
            assert_eq!(body["error"]["class"], "KRISHIV_TOKEN_SCOPE", "{scope}");
            Ok(())
        };
        refused(&writing).await?;
        let (status, body) = send(format!("{uri}/{reading}:cancel"), scope, json!({})).await?;
        assert_eq!(
            (status, &body["state"]),
            (StatusCode::OK, &json!("cancelled")),
            "{scope}"
        );

        serving(&w).await?;
        w.state_until(&writing, |b| b["state"] == "running").await?;
        refused(&writing).await?;
        assert!(
            w.engine.script().cancelled.is_empty(),
            "{scope}: the engine is not asked"
        );
        let (_, body) = send(uri.clone(), scope, statement).await?;
        let reading = id_of(&body)?;
        w.state_until(&reading, |b| b["state"] == "running").await?;
        for (id, by) in [(&reading, scope), (&writing, "write")] {
            let (status, body) = send(format!("{uri}/{id}:cancel"), by, json!({})).await?;
            assert_eq!(
                (status, &body["state"]),
                (StatusCode::OK, &json!("cancelled")),
                "{by}"
            );
        }
    }
    Ok(())
}

/// A write whose first answer was lost may have landed, also when the engine does not know it: a repeat with its key
/// never sends it again, and an unknown one stays open, because the first send may still be on its way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeated_write_is_followed_and_never_sent_again() -> TestResult {
    let w = World::new("stmtwriteonce").await?;
    serving(&w).await?;
    w.access
        .decisions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(w.key.compute_id, RunDecision::Allowed { may_write: true });
    {
        let mut script = w.engine.script();
        script.takes_writes = true;
        script.silent_submits = true;
        script.progress = Some(Progress::Unknown);
    }
    let insert = || select("INSERT INTO t VALUES (1)");
    let (_, body) = w.run(insert(), Some("k")).await?;
    let id = id_of(&body)?;
    w.tasks_ended().await?;
    assert_eq!(w.engine.script().submitted.len(), 1);

    w.engine.script().silent_submits = false;
    let (_, body) = w.run(insert(), Some("k")).await?;
    assert_eq!(id_of(&body)?, id);
    w.tasks_ended().await?;
    assert_eq!(
        w.stored(&id).await?.0,
        "pending",
        "it may still be on its way"
    );
    assert_eq!(w.engine.script().submitted.len(), 1, "not sent again");

    w.engine.script().progress = Some(Progress::Succeeded { row_count: None });
    w.run(insert(), Some("k")).await?;
    w.tasks_ended().await?;
    assert_eq!(w.stored(&id).await?.0, "succeeded");
    let script = w.engine.script();
    assert_eq!(script.submitted.len(), 1, "not sent again");
    assert!(script.followed.iter().all(|t| t.mode == SessionMode::Write));
    Ok(())
}

/// A repeat on another member recorded the row first: the submit sends nothing and follows the operation there, in
/// the mode the row has.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_submit_follows_a_row_that_another_member_took_first() -> TestResult {
    let w = World::new("stmtmodeother").await?;
    let first = serving(&w).await?;
    w.access
        .decisions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(w.key.compute_id, RunDecision::Allowed { may_write: true });
    let (asked, answers) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    {
        let mut script = w.engine.script();
        script.progress = Some(Progress::Running);
        script.takes_writes = true;
        script.hold_mode = Some((Arc::clone(&asked), Arc::clone(&answers)));
    }
    let (_, body) = w.run(select("INSERT INTO t VALUES (1)"), Some("k")).await?;
    let id = id_of(&body)?;
    tokio::time::timeout(Duration::from_secs(5), asked.notified()).await?;
    let other = member(&w, "running").await?;
    let owner = Owner {
        org_id: w.key.org_id,
        workspace_id: w.key.workspace_id,
        principal: w.principal,
    };
    let recorded = statements::submitting(
        &w.db.store,
        &owner,
        id.parse::<StatementId>()?.as_uuid(),
        other,
        Uuid::new_v4(),
        SessionMode::Read,
        w.clock.now(),
    )
    .await?;
    assert_eq!(recorded, Submitting::Recorded);
    answers.notify_one();

    w.state_until(&id, |b| b["state"] == "running").await?;
    w.tasks_ended().await?;
    let (_, member_id, ..) = w.stored(&id).await?;
    assert_eq!(member_id, Some(other), "never moved to {first}");
    let script = w.engine.script();
    assert!(script.submitted.is_empty(), "its text was sent to nobody");
    assert!(
        !script.followed.is_empty()
            && script
                .followed
                .iter()
                .all(|t| (t.member_id, t.mode) == (other, SessionMode::Read))
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeat_answers_the_row_and_another_request_is_a_mismatch() -> TestResult {
    let w = World::new("stmtapirep").await?;
    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Running);

    let (_, first) = w.run(select("SELECT 1"), Some("same")).await?;
    let id = id_of(&first)?;
    w.state_until(&id, |b| b["state"] == "running").await?;

    let (status, again) = w.run(select("SELECT 1"), Some("same")).await?;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(id_of(&again)?, id, "the same statement");
    assert_eq!(again["state"], "running", "its current state");

    let (status, other) = w.run(select("SELECT 2"), Some("same")).await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{other}");
    assert_eq!(other["error"]["code"], "idempotency_mismatch");

    let waited = json!({"text": "SELECT 1", "compute": "etl", "wait_timeout": 1});
    let (status, same) = w.run(waited, Some("same")).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "the wait is not part of the request: {same}"
    );
    assert_eq!(id_of(&same)?, id);

    let (_, fresh) = w.run(select("SELECT 1"), None).await?;
    assert_ne!(id_of(&fresh)?, id, "no key: a new statement");
    assert!(
        w.engine.script().submitted.iter().all(|s| {
            krishiv_platform_store::rights_session::mark(s.target.session_id).is_some()
        }),
        "each session carries its owner's rights"
    );
    Ok(())
}

/// The statement runs in a task of its own, after its request may be answered: the submit still has the request's
/// trace, whose id is the support id the caller got.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_submit_has_the_trace_of_its_request() -> TestResult {
    let w = World::new("stmtapitrace").await?;
    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Succeeded { row_count: Some(1) });
    let request = Request::post(format!("/api/v1/w/{}/statements", w.ws()))
        .header("x-test-org", w.key.org_id.to_string())
        .header("x-test-principal", w.principal.to_string())
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(select("SELECT 1").to_string()))?;
    let response = w.app.clone().oneshot(request).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let support_id = response.headers()["x-request-id"].to_str()?.to_owned();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
    let id = id_of(&serde_json::from_slice(&body)?)?;
    w.state_until(&id, |b| b["state"] == "succeeded").await?;

    let submitted = w.engine.script().submitted.clone();
    let trace = submitted[0].trace.ok_or("the submit has no trace")?;
    assert_eq!(trace.trace_id.to_string(), support_id);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parameters_reach_the_submit_and_are_part_of_the_request() -> TestResult {
    let w = World::new("stmtapiparam").await?;
    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Running);

    let with = |day: &str| {
        json!({
            "text": "SELECT * FROM t WHERE d = :day AND id IN (SELECT explode(:ids))",
            "compute": "etl",
            "parameters": {"day": {"value": day, "type": "DATE"}, "ids": [1, 2]},
        })
    };
    let (status, first) = w.run(with("2026-12-01"), Some("p")).await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    let id = id_of(&first)?;
    w.state_until(&id, |b| b["state"] == "running").await?;
    let submitted = w.engine.script().submitted.clone();
    let Parameters::Named(values) = &submitted[0].parameters else {
        return Err(format!("named parameters: {:?}", submitted[0].parameters).into());
    };
    let value = |name: &str| {
        values
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(value("day"), Some(ParamValue::Date(20_788)));
    assert_eq!(
        value("ids"),
        Some(ParamValue::Array {
            element: ParamType::Int,
            values: vec![ParamValue::Int(1), ParamValue::Int(2)],
        })
    );

    // The same request under the key is the same statement; other values under it are another request.
    let (status, again) = w.run(with("2026-12-01"), Some("p")).await?;
    assert_eq!(
        (status, id_of(&again)?),
        (StatusCode::OK, id.clone()),
        "{again}"
    );
    let (status, other) = w.run(with("2026-12-02"), Some("p")).await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{other}");
    assert_eq!(other["error"]["code"], "idempotency_mismatch");

    // Positional values bind `?` in order.
    let (status, body) = w
        .run(
            json!({"text": "SELECT ?, ?", "compute": "etl", "positional_parameters": ["a", null]}),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let positional = w
        .engine
        .script()
        .submitted
        .last()
        .map(|s| s.parameters.clone());
    assert_eq!(
        positional,
        Some(Parameters::Positional(vec![
            ParamValue::String("a".to_owned()),
            ParamValue::Null(ParamType::Void),
        ]))
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_tag_is_kept_and_is_part_of_the_request() -> TestResult {
    let w = World::new("stmtapitag").await?;
    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Running);
    let with = |tag: Value| json!({"text": "SELECT 1", "compute": "etl", "query_tag": tag});

    let (status, first) = w.run(with(json!("nightly")), Some("t")).await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    let mut admin = w.db.connect_admin().await?;
    let kept: Vec<Option<String>> = sqlx::query_scalar("SELECT query_tag FROM console_statements")
        .fetch_all(&mut admin)
        .await?;
    assert_eq!(kept, [Some("nightly".to_owned())]);

    // Under one key the same tag is the same statement, and another tag, or none, is another request.
    let (status, again) = w.run(with(json!("nightly")), Some("t")).await?;
    assert_eq!(
        (status, id_of(&again)?),
        (StatusCode::OK, id_of(&first)?),
        "{again}"
    );
    for tag in [json!("weekly"), Value::Null] {
        let (status, other) = w.run(with(tag), Some("t")).await?;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{other}");
        assert_eq!(other["error"]["code"], "idempotency_mismatch");
    }

    for tag in [String::new(), "x".repeat(129), "a\nb".to_owned()] {
        let (status, body) = w.run(with(json!(tag)), None).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{tag:?}: {body}");
        let message = body["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains("query_tag"), "{body}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refusals_before_any_row() -> TestResult {
    let w = World::new("stmtapiref").await?;
    serving(&w).await?;

    let uri = format!("/api/v1/w/{}/statements", w.ws());
    let (status, _) = w
        .call("POST", &uri, Some(select("SELECT 1")), None, None)
        .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = w
        .run(json!({"text": "SELECT 1", "compute": "nope"}), None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    let (status, body) = w.run(json!({"text": " ", "compute": "etl"}), None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = w
        .run(
            json!({"text": "SELECT :a", "compute": "etl", "parameters": {"a": {"value": "2026-13-01", "type": "DATE"}}}),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("Parameter `a`") && message.contains("not a date"),
        "{body}"
    );
    let (status, body) = w
        .run(
            json!({"text": "SELECT :a", "compute": "etl", "parameters": "a"}),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "an object: {body}");
    let (status, body) = w
        .run(
            json!({"text": "SELECT ?", "compute": "etl", "parameters": [1]}),
            None,
        )
        .await?;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "by position is `positional_parameters`: {body}"
    );
    let (status, body) = w
        .run(
            json!({"text": "SELECT :a", "compute": "etl", "parameters": {"a": 1}, "positional_parameters": [1]}),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("`parameters`") && message.contains("`positional_parameters`"),
        "both fields named: {body}"
    );
    let (status, body) = w
        .run(
            json!({"text": "SELECT 1", "compute": "etl", "wait_timeout": 31}),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = w
        .run(
            json!({"text": "SELECT 1", "compute": "etl", "extra": 1}),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unknown fields: {body}");

    w.access
        .decisions
        .lock()
        .map_err(|e| e.to_string())?
        .insert(w.key.compute_id, RunDecision::Hidden);
    let (status, body) = w.run(select("SELECT 1"), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "hidden means absent: {body}");
    w.access
        .decisions
        .lock()
        .map_err(|e| e.to_string())?
        .insert(
            w.key.compute_id,
            RunDecision::Denied {
                chain: json!(["no RUN"]),
            },
        );
    let (status, body) = w.run(select("SELECT 1"), None).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["chain"], json!(["no RUN"]));

    assert!(
        w.engine.script().submitted.is_empty(),
        "nothing reached the engine"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_routers_check_decides_use_on_the_workspace_before_the_handler() -> TestResult {
    let w = World::new("stmtapigate").await?;
    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Succeeded { row_count: Some(1) });

    let (status, body) = w.run(select("SELECT 1"), None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = id_of(&body)?;
    {
        let state = w
            .gate
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (verb, kind, params) = state.asked.first().ok_or("the gate was asked")?;
        assert_eq!((*verb, *kind), ("use", "workspace"));
        assert!(
            params.iter().any(|(k, v)| k == "ws" && *v == w.ws()),
            "the path's workspace: {params:?}"
        );
    }
    // The submit runs in the statement's own task: wait for it, so the count below is the baseline.
    for _ in 0..250 {
        if !w.engine.script().submitted.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let submitted = w.engine.script().submitted.len();
    assert_eq!(submitted, 1, "the allowed statement was submitted");
    // The task commits `pending` -> `running` after the engine answers: the baseline is that settled row, which
    // nothing moves afterwards (every later call is refused), while a cancel reaching the handler would.
    let mut settled = false;
    for _ in 0..250 {
        if w.stored(&id).await?.0 == "running" {
            settled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(settled, "the allowed statement never reached `running`");

    w.gate
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .refuse = Some(krishiv_platform_types::ApiError::not_found());
    let (status, body) = w.run(select("SELECT 2"), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = w
        .call(
            "GET",
            &format!("/api/v1/w/{}/statements/{id}", w.ws()),
            None,
            Some(w.principal),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = w.result(&id, None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (before, ..) = w.stored(&id).await?;
    let (status, body) = w.cancel(&id).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (after, ..) = w.stored(&id).await?;
    assert_eq!(after, before, "a refused cancel changes nothing");
    assert!(
        w.engine.script().cancelled.is_empty(),
        "a refused cancel never reaches the engine"
    );
    assert_eq!(
        w.engine.script().submitted.len(),
        submitted,
        "a refused request never reaches the engine"
    );
    {
        let state = w
            .gate
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(state.asked.len(), 5, "every route asks: {:?}", state.asked);
        assert!(
            state
                .asked
                .iter()
                .all(|(verb, kind, _)| (*verb, *kind) == ("use", "workspace")),
            "all four routes declare `use` on the workspace: {:?}",
            state.asked
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_on_a_stopped_compute_waits_for_the_start() -> TestResult {
    let w = World::new("stmtapistart").await?;
    w.engine.script().progress = Some(Progress::Running);

    let (status, body) = w.run(select("SELECT 1"), Some("k")).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "pending", "the compute starts: {body}");
    let id = id_of(&body)?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(w.engine.script().submitted.is_empty(), "no member yet");
    let (state, recorded, ..) = w.stored(&id).await?;
    assert_eq!((state.as_str(), recorded), ("pending", None));

    let member_id = serving(&w).await?;
    let body = w.state_until(&id, |b| b["state"] == "running").await?;
    assert!(body["started_at"].is_string(), "{body}");
    assert_eq!(w.engine.script().submitted[0].target.member_id, member_id);
    Ok(())
}

/// A start takes minutes: what the owner may do is read again once a member serves, and a statement that may not run
/// any more is sent to nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_whose_owner_may_not_run_any_more_when_the_compute_serves_did_not_run()
-> TestResult {
    for (label, decision) in [
        (
            "stmtagainno",
            RunDecision::Denied {
                chain: json!([{"missing": "RUN"}]),
            },
        ),
        ("stmtagainhid", RunDecision::Hidden),
    ] {
        let w = World::new(label).await?;
        let (_, body) = w.run(select("SELECT 1"), Some("k")).await?;
        let id = id_of(&body)?;
        assert_eq!(body["state"], "pending", "the compute starts: {body}");
        w.access.now(w.key.compute_id, decision);
        serving(&w).await?;
        let body = w.state_until(&id, |b| b["state"] == "failed").await?;
        assert_eq!(class_of(&body), Some(RUN_REFUSED), "{body}");
        w.tasks_ended().await?;
        let (_, member_id, ..) = w.stored(&id).await?;
        assert_eq!(member_id, None, "{label}");
        assert!(w.engine.script().submitted.is_empty(), "{label}");
    }
    Ok(())
}

/// The API token or the browser session a statement came with is read again too: once it ended, the statement is sent
/// to nobody. A request that names neither rests on nothing to read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_whose_sign_in_ended_while_the_compute_started_did_not_run() -> TestResult {
    let id = Uuid::from_u128(5);
    let (token, session) = (Some(("x-test-token", id)), Some(("x-test-session", id)));
    for (label, sent, ended, state) in [
        ("stmttokend", token, true, "failed"),
        ("stmttoklive", token, false, "running"),
        ("stmtsesend", session, true, "failed"),
        ("stmtseslive", session, false, "running"),
        ("stmttoknone", None, true, "running"),
    ] {
        let w = World::new(label).await?;
        w.engine.script().progress = Some(Progress::Running);
        let statement = w.run_sent_with(sent).await?;
        *held(&w.access.rests.ended) = ended.then_some(ErrorCode::Unauthenticated);
        serving(&w).await?;
        let body = w.state_until(&statement, |b| b["state"] == state).await?;
        let refused = state == "failed";
        assert_eq!(w.engine.script().submitted.is_empty(), refused, "{label}");
        if refused {
            assert_eq!(class_of(&body), Some(RUN_REFUSED), "{body}");
            w.tasks_ended().await?;
        }
        let named = sent.map(|sent| {
            let rests = RestsOn {
                token: (Some(sent) == token).then(|| CallerToken(TokenId::from_uuid(id))),
                session: (Some(sent) == session).then_some(CallerSession(id)),
                ..RestsOn::default()
            };
            (rests, RefusalRecord::Decision)
        });
        let asked = held(&w.access.rests.asked).clone();
        assert_eq!(asked, Vec::from_iter(named), "{label}");
    }
    Ok(())
}

/// While the first request's submit has no answer yet, a repeat whose own token ended neither ends the statement nor
/// sends it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeat_waits_for_the_answer_of_the_first_submit() -> TestResult {
    let (first, repeat) = (Uuid::from_u128(5), Uuid::from_u128(6));
    let w = World::new("stmtrepheld").await?;
    let hold = Arc::new(tokio::sync::Notify::new());
    {
        let mut script = w.engine.script();
        script.hold_first = Some(hold.clone());
        // It has not reached the engine yet.
        script.progress = Some(Progress::Unknown);
    }
    let id = w.run_sent_with(Some(("x-test-token", first))).await?;
    *held(&w.access.rests.only) = Some(repeat);
    *held(&w.access.rests.ended) = Some(ErrorCode::Unauthenticated);
    serving(&w).await?;
    w.submits(1).await?;
    let again = w.run_sent_with(Some(("x-test-token", repeat))).await?;
    assert_eq!(again, id, "one row");
    // Long enough for the repeat's task to have asked, had it not waited.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(w.stored(&id).await?.0, "pending");
    hold.notify_one();
    w.tasks_ended().await?;
    assert_eq!(w.stored(&id).await?.0, "running");
    assert_eq!(w.engine.script().submitted.len(), 1);
    let asked: Vec<_> = {
        let asked = held(&w.access.rests.asked);
        asked.iter().map(|(rests, _)| rests.token).collect()
    };
    assert_eq!(asked, [Some(CallerToken(TokenId::from_uuid(first)))]);
    Ok(())
}

/// A repeat decides and sends nothing for a statement whose first submit had no answer, until the engine says that it
/// does not know it: not while the engine or the store gives no answer, and never for one that may have written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeat_leaves_a_statement_alone_that_the_engine_may_have() -> TestResult {
    let (first, repeat) = (Uuid::from_u128(5), Uuid::from_u128(6));
    for (label, progress, writes, store_fails) in [
        ("stmtrepdown", None, false, false),
        ("stmtrepstore", Some(Progress::Running), false, true),
        ("stmtrepwrote", Some(Progress::Unknown), true, false),
    ] {
        let w = World::new(label).await?;
        w.access
            .now(w.key.compute_id, RunDecision::Allowed { may_write: writes });
        {
            let mut script = w.engine.script();
            script.takes_writes = writes;
            script.silent_submits = true;
            script.progress = progress;
        }
        serving(&w).await?;
        let id = w.run_sent_with(Some(("x-test-token", first))).await?;
        w.submits(1).await?;
        w.tasks_ended().await?;
        let mut admin = w.db.connect_admin().await?;
        if store_fails {
            sqlx::raw_sql(
                "CREATE FUNCTION test_no_run() RETURNS trigger LANGUAGE plpgsql AS \
                   $$ BEGIN RAISE EXCEPTION 'not now'; END $$; \
                 CREATE TRIGGER test_no_run BEFORE UPDATE ON console_statements FOR EACH ROW \
                   WHEN (NEW.state = 'running') EXECUTE FUNCTION test_no_run()",
            )
            .execute(&mut admin)
            .await?;
        }
        *held(&w.access.rests.only) = Some(repeat);
        *held(&w.access.rests.ended) = Some(ErrorCode::Unauthenticated);
        let again = w.run_sent_with(Some(("x-test-token", repeat))).await?;
        assert_eq!(again, id, "{label}: one row");
        if writes {
            w.tasks_ended().await?;
        } else {
            for _ in 0..250 {
                if !w.engine.script().followed.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // Long enough for the repeat's task to have asked about its token, had it gone on.
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        assert!(!w.engine.script().followed.is_empty(), "{label}");
        assert_eq!(w.stored(&id).await?.0, "pending", "{label}");
        if store_fails {
            sqlx::raw_sql("DROP TRIGGER test_no_run ON console_statements")
                .execute(&mut admin)
                .await?;
        }
        if !writes {
            w.engine.script().progress = Some(Progress::Running);
            w.tasks_ended().await?;
            assert_eq!(w.stored(&id).await?.0, "running", "{label}");
        }
        assert_eq!(w.engine.script().submitted.len(), 1, "{label}");
        let asked: Vec<_> = {
            let asked = held(&w.access.rests.asked);
            asked.iter().map(|(rests, _)| rests.token).collect()
        };
        let named = Some(CallerToken(TokenId::from_uuid(first)));
        assert_eq!(asked, [named], "{label}");
    }
    Ok(())
}

/// The end of a refused statement is written again after a store error, and a repeat does not take the row on
/// meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_the_store_did_not_take_is_not_lost_to_a_repeat() -> TestResult {
    let (first, repeat) = (Uuid::from_u128(5), Uuid::from_u128(6));
    let w = World::new("stmtrefstore").await?;
    w.engine.script().progress = Some(Progress::Running);
    let id = w.run_sent_with(Some(("x-test-token", first))).await?;
    let again = w.run_sent_with(Some(("x-test-token", repeat))).await?;
    assert_eq!(again, id, "one row");
    *held(&w.access.rests.only) = Some(first);
    *held(&w.access.rests.ended) = Some(ErrorCode::Unauthenticated);
    let mut admin = w.db.connect_admin().await?;
    sqlx::raw_sql(
        "CREATE FUNCTION test_no_end() RETURNS trigger LANGUAGE plpgsql AS \
           $$ BEGIN RAISE EXCEPTION 'not now'; END $$; \
         CREATE TRIGGER test_no_end BEFORE UPDATE ON console_statements FOR EACH ROW \
           WHEN (NEW.state = 'failed') EXECUTE FUNCTION test_no_end()",
    )
    .execute(&mut admin)
    .await?;
    serving(&w).await?;
    for _ in 0..250 {
        if !held(&w.access.rests.asked).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Long enough for the repeat's task to have asked, had it not waited.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(w.stored(&id).await?.0, "pending");
    sqlx::raw_sql("DROP TRIGGER test_no_end ON console_statements")
        .execute(&mut admin)
        .await?;
    let body = w.state_until(&id, |b| b["state"] == "failed").await?;
    assert_eq!(class_of(&body), Some(RUN_REFUSED), "{body}");
    w.tasks_ended().await?;
    assert!(w.engine.script().submitted.is_empty());
    let asked: Vec<_> = {
        let asked = held(&w.access.rests.asked);
        asked.iter().map(|(rests, _)| rests.token).collect()
    };
    assert_eq!(asked, [Some(CallerToken(TokenId::from_uuid(first)))]);
    Ok(())
}

/// A repeat of the key that came with another token waits for the first request's task, so the statement rests on the
/// first token alone, whichever of the two ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeats_token_does_not_decide_the_first_requests_statement() -> TestResult {
    let (first, repeat) = (Uuid::from_u128(5), Uuid::from_u128(6));
    for (label, ended, state) in [
        ("stmtrepend", repeat, "running"),
        ("stmtfirstend", first, "failed"),
    ] {
        let w = World::new(label).await?;
        w.engine.script().progress = Some(Progress::Running);
        let mut ids = Vec::new();
        for token in [first, repeat] {
            ids.push(w.run_sent_with(Some(("x-test-token", token))).await?);
        }
        assert_eq!(ids[0], ids[1], "{label}: one row");
        *held(&w.access.rests.only) = Some(ended);
        *held(&w.access.rests.ended) = Some(ErrorCode::Unauthenticated);
        serving(&w).await?;
        let body = w.state_until(&ids[0], |b| b["state"] == state).await?;
        let asked: Vec<_> = {
            let asked = held(&w.access.rests.asked);
            asked.iter().map(|(rests, _)| rests.token).collect()
        };
        let named = Some(CallerToken(TokenId::from_uuid(first)));
        assert_eq!(asked.first(), Some(&named), "{label}");
        if state == "failed" {
            assert_eq!(class_of(&body), Some(RUN_REFUSED), "{body}");
            w.tasks_ended().await?;
            assert!(w.engine.script().submitted.is_empty(), "{label}");
            assert_eq!(held(&w.access.rests.asked).len(), 1, "{label}");
        } else {
            assert_eq!(w.engine.script().submitted.len(), 1, "{label}");
        }
    }
    Ok(())
}

/// The right to write is read again too, and one that came meanwhile is not given to a statement asked for without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_writes_only_if_its_owner_still_may_when_the_compute_serves() -> TestResult {
    for (n, (before, after, mode)) in [
        (true, true, SessionMode::Write),
        (true, false, SessionMode::Read),
        (false, true, SessionMode::Read),
    ]
    .into_iter()
    .enumerate()
    {
        let w = World::new(&format!("stmtagainw{n}")).await?;
        {
            let mut script = w.engine.script();
            script.progress = Some(Progress::Running);
            script.takes_writes = true;
        }
        let allowed = |may_write| RunDecision::Allowed { may_write };
        w.access.now(w.key.compute_id, allowed(before));
        let (_, body) = w.run(select("INSERT INTO t VALUES (1)"), Some("k")).await?;
        let id = id_of(&body)?;
        w.access.now(w.key.compute_id, allowed(after));
        serving(&w).await?;
        w.state_until(&id, |b| b["state"] == "running").await?;
        let script = w.engine.script();
        let modes: Vec<_> = script.submitted.iter().map(|s| s.target.mode).collect();
        assert_eq!(modes, [mode], "{n}");
    }
    Ok(())
}

/// The session carries the mark of its owner's rights at the submit, not at the request: the row's own session while
/// they are the same, else a new one, which the row then names for every later call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_is_submitted_in_a_session_of_its_owners_rights_at_that_time() -> TestResult {
    for (label, change) in [("stmtagainsame", false), ("stmtagainnew", true)] {
        let w = World::new(label).await?;
        w.engine.script().progress = Some(Progress::Running);
        let (_, body) = w.run(select("SELECT 1"), Some("k")).await?;
        let id = id_of(&body)?;
        let before = w.session(&id).await?;
        if change {
            w.rights_change().await?;
        }
        serving(&w).await?;
        w.state_until(&id, |b| b["state"] == "running").await?;
        let submitted: Vec<_> = {
            let script = w.engine.script();
            script
                .submitted
                .iter()
                .map(|s| s.target.session_id)
                .collect()
        };
        assert_eq!(submitted, [w.session(&id).await?], "{label}");
        let marks = [before, submitted[0]].map(rights_session::mark);
        assert!(marks.iter().all(Option::is_some), "{label}");
        assert_eq!(marks[0] != marks[1], change, "{label}");
        assert_eq!(before != submitted[0], change, "{label}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_that_outlasts_the_window_ends_not_run() -> TestResult {
    let w = World::new("stmtapinotrun").await?;
    let (_, body) = w.run(select("SELECT 1"), Some("k")).await?;
    let id = id_of(&body)?;
    starting(&w).await?;
    w.clock.advance(RESUBMIT_WINDOW);
    let body = w.state_until(&id, |b| b["state"] == "failed").await?;
    assert_eq!(class_of(&body), Some(NOT_RUN), "{body}");
    assert!(w.engine.script().submitted.is_empty(), "never submitted");

    // A member that comes later never gets it.
    serving(&w).await?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(w.engine.script().submitted.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_still_queued_at_the_windows_end_names_the_queue() -> TestResult {
    let w = World::new("stmtapiqtime").await?;
    let (_, body) = w.run(select("SELECT 1"), Some("k")).await?;
    let id = id_of(&body)?;
    w.clock.advance(RESUBMIT_WINDOW);
    let body = w.state_until(&id, |b| b["state"] == "failed").await?;
    assert_eq!(
        class_of(&body),
        Some("KRISHIV_COMPUTE_START_QUEUE_TIMEOUT"),
        "{body}"
    );
    assert!(body.to_string().contains("safe to run again"), "{body}");
    assert!(w.engine.script().submitted.is_empty(), "never submitted");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_that_lost_its_place_ends_its_statement_with_the_queues_class() -> TestResult {
    for (word, class) in [
        ("timeout", "KRISHIV_COMPUTE_START_QUEUE_TIMEOUT"),
        ("over_share", "KRISHIV_COMPUTE_START_QUEUE_FULL"),
    ] {
        let w = World::new("stmtapiqlost").await?;
        let (_, body) = w.run(select("SELECT 1"), Some("k")).await?;
        let id = id_of(&body)?;
        // As the compute's pass voids it.
        let mut admin = w.db.connect_admin().await?;
        sqlx::query(
            "UPDATE compute_claims SET start_cause = NULL, start_turn = NULL, start_ended_as = $2 \
             WHERE compute_id = $1",
        )
        .bind(w.key.compute_id)
        .bind(word)
        .execute(&mut admin)
        .await?;
        let body = w.state_until(&id, |b| b["state"] == "failed").await?;
        assert_eq!(class_of(&body), Some(class), "{body}");
        assert!(w.engine.script().submitted.is_empty(), "never submitted");
    }
    Ok(())
}

/// 32 other computes of the workspace wait to start, so the queue takes no start of this one (`over_share`).
async fn fill_start_queue(w: &World) -> TestResult {
    let mut admin = w.db.connect_admin().await?;
    sqlx::query(
        "WITH others AS ( \
             INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
                                   backend, spark_version, owner_principal, created_by, desired_state) \
             SELECT c.org_id, c.workspace_id, gen_random_uuid(), 'o' || n, 'o' || n, \
                    repeat('a', 24) || chr(97 + n % 26) || chr(97 + n / 26), c.kind, c.size, \
                    c.profile, c.backend, c.spark_version, c.owner_principal, c.created_by, 'stopped' \
             FROM computes c, generate_series(1, 32) n WHERE c.id = $1 \
             RETURNING org_id, workspace_id, id) \
         INSERT INTO compute_start_queue (org_id, workspace_id, compute_id, class, deadline, org_served, \
                                          workspace_served, queued_at) \
         SELECT org_id, workspace_id, id, 2, now() + interval '1 hour', 0, 0, now() FROM others",
    )
    .bind(w.key.compute_id)
    .execute(&mut admin)
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_past_the_vcpu_quota_does_not_run() -> TestResult {
    let w = World::new("stmtapiquota").await?;
    let mut tx = w.db.store.organization(w.key.org_id).await?;
    sqlx::query(
        "INSERT INTO org_quotas (org_id, id, quota, limit_value, unit) \
         VALUES ($1, $1, 'compute_vcpus', 0, 'vcpus')",
    )
    .bind(w.key.org_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    sqlx::query("UPDATE computes SET size = 'S'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let (_, body) = w.run(select("SELECT 1"), Some("k")).await?;
    assert_eq!(
        body["error"]["class"], "KRISHIV_COMPUTE_QUOTA_EXCEEDED",
        "{body}"
    );
    assert!(w.engine.script().submitted.is_empty(), "never submitted");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_start_queue_answers_429_and_the_row_keeps_its_class() -> TestResult {
    let w = World::new("stmtapiqfull").await?;
    fill_start_queue(&w).await?;
    let (status, body) = w.run(select("SELECT 1"), Some("k")).await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"]["class"], "KRISHIV_COMPUTE_START_QUEUE_FULL");
    assert_eq!(body["error"]["details"]["reason"], "over_share", "{body}");
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("did not run") && message.contains("new Idempotency-Key"),
        "a repeat with this key answers the refusal: {message}"
    );
    assert!(w.metrics.render().contains(
        "krishiv_platform_admission_refused_total{class=\"interactive\",reason=\"over_share\"} 1\n"
    ));

    let (status, body) = w.run(select("SELECT 1"), Some("k")).await?;
    assert_eq!(status, StatusCode::OK, "the stored statement: {body}");
    assert_eq!(
        class_of(&body),
        Some("KRISHIV_COMPUTE_START_QUEUE_FULL"),
        "{body}"
    );
    assert!(
        body.to_string().contains("new Idempotency-Key"),
        "the stored refusal names a new key: {body}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeat_whose_member_is_recorded_is_answered_as_it_is_when_the_queue_is_full()
-> TestResult {
    let w = World::new("stmtapiqmember").await?;
    let serving_member = serving(&w).await?;
    w.engine.script().silent_submits = true;
    let (_, body) = w.run(select("INSERT INTO t VALUES (1)"), Some("k")).await?;
    let id = id_of(&body)?;
    for _ in 0..250 {
        if !w.engine.script().submitted.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (state, recorded, ..) = w.stored(&id).await?;
    assert_eq!(state, "pending");
    assert!(
        recorded.is_some(),
        "the member was recorded before the submit"
    );

    // The compute stopped since and its start finds the queue full.
    set_member_state(&w, serving_member, "stopped").await?;
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    sqlx::query("UPDATE computes SET desired_state = 'stopped' WHERE id = $1")
        .bind(w.key.compute_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    fill_start_queue(&w).await?;

    let (status, body) = w.run(select("INSERT INTO t VALUES (1)"), Some("k")).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "the row as it is, never 429: {body}"
    );
    assert_eq!(body["state"], "pending", "it may have run: {body}");
    let (state, _, class, _) = w.stored(&id).await?;
    assert_eq!((state.as_str(), class), ("pending", None));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_stop_refuses_with_its_class_and_a_repeat_answers_it() -> TestResult {
    let w = World::new("stmtapistop").await?;
    ask_stop(&w.db.store, &w.key, &CLEAR).await?;
    let (status, body) = w.run(select("SELECT 1"), Some("k")).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "not_ready");
    assert_eq!(body["error"]["class"], "KRISHIV_COMPUTE_STOPPED");

    let (status, body) = w.run(select("SELECT 1"), Some("k")).await?;
    assert_eq!(status, StatusCode::OK, "the stored statement: {body}");
    assert_eq!(body["state"], "failed");
    assert_eq!(class_of(&body), Some("KRISHIV_COMPUTE_STOPPED"));
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("did not run"),
        "never reached the compute: {message}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_engine_error_keeps_its_class_and_never_its_message() -> TestResult {
    let mut w = World::new("stmtapierr").await?;
    serving(&w).await?;
    let secret = "column `ssn` = '123-45-6789' not found";
    w.engine
        .script()
        .submits
        .push_back(Submitted::Refused(failure("UNRESOLVED_COLUMN", secret)));
    let (_, body) = w.run(select("SELECT ssn"), Some("k")).await?;
    let id = id_of(&body)?;
    let body = w.state_until(&id, |b| b["state"] == "failed").await?;
    assert_eq!(class_of(&body), Some("UNRESOLVED_COLUMN"));
    assert_eq!(body["error"]["sqlstate"], "42703");
    assert_eq!(body["error"]["position"], json!({"start": 7, "stop": 9}));

    let (_, _, class, error) = w.stored(&id).await?;
    assert_eq!(class.as_deref(), Some("UNRESOLVED_COLUMN"));
    assert_eq!(
        error,
        Some(json!({"sqlstate": "42703", "start": 7, "stop": 9})),
        "no message"
    );

    // This process remembers the message for its own person; nobody else reads the statement.
    assert_eq!(body["error"]["message"], secret);

    // After a restart: while the member holds it, the state answers the engine's message; otherwise the fixed text.
    w.restart()?;
    w.engine.script().progress = Some(Progress::Failed(failure("UNRESOLVED_COLUMN", secret)));
    let (_, body) = w.state(&id, 0).await?;
    assert_eq!(body["error"]["message"], secret);
    w.engine.script().progress = None;
    let (_, body) = w.state(&id, 0).await?;
    assert_ne!(body["error"]["message"], secret);

    let (status, body) = w.result(&id, None).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["class"], "UNRESOLVED_COLUMN");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_cancelled_while_it_is_submitted_is_cancelled() -> TestResult {
    let w = World::new("stmtapicanc").await?;
    serving(&w).await?;
    w.engine
        .script()
        .submits
        .push_back(Submitted::Refused(failure(
            "OPERATION_CANCELED",
            "cancelled",
        )));
    let (_, body) = w.run(select("SELECT n"), Some("k")).await?;
    let id = id_of(&body)?;
    w.state_until(&id, |b| b["state"] == "cancelled").await?;
    let (_, _, class, error) = w.stored(&id).await?;
    assert_eq!((class, error), (None, None));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_that_fails_while_its_pages_are_read_answers_its_failure() -> TestResult {
    let w = World::new("stmtapiended").await?;
    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Running);
    let (_, body) = w.run(select("SELECT n"), Some("k")).await?;
    let id = id_of(&body)?;
    w.state_until(&id, |b| b["state"] == "running").await?;

    // The stream ended with an error while the engine still says it runs: no definite answer yet.
    w.engine
        .script()
        .pages
        .push_back(PageRead::Ended("DIVIDE_BY_ZERO".to_owned()));
    let (status, body) = w.result(&id, None).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(w.stored(&id).await?.0.as_str(), "running");

    // The operation failed: the read settles the row and answers the failure, as a later read does.
    w.engine.script().progress = Some(Progress::Failed(failure("DIVIDE_BY_ZERO", "/ by zero")));
    w.engine
        .script()
        .pages
        .push_back(PageRead::Ended("DIVIDE_BY_ZERO".to_owned()));
    let (status, body) = w.result(&id, Some("c1")).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["class"], "DIVIDE_BY_ZERO");
    let (state, _, class, _) = w.stored(&id).await?;
    assert_eq!(
        (state.as_str(), class.as_deref()),
        ("failed", Some("DIVIDE_BY_ZERO"))
    );
    // The page read did not answer the engine's message, so the session that holds it stays for the state read.
    assert!(
        w.engine.script().released.is_empty(),
        "the failure's session is kept"
    );
    let (status, body) = w.state(&id, 0).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error"]["message"], "/ by zero", "{body}");
    assert_eq!(
        w.engine.script().released.len(),
        1,
        "released once the message is answered"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_result_is_read_page_by_page_from_the_member_and_never_kept() -> TestResult {
    let w = World::new("stmtapipage").await?;
    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Running);
    let (_, body) = w.run(select("SELECT n"), Some("k")).await?;
    let id = id_of(&body)?;
    w.state_until(&id, |b| b["state"] == "running").await?;

    // A running statement's rows are read as they come.
    w.engine.script().pages.push_back(page(1, Some("c1")));
    let (status, body) = w.result(&id, None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["next_page_token"], "c1");
    w.engine.script().page_cursors.clear();
    w.engine.script().page_types.clear();

    w.engine.script().progress = Some(Progress::Succeeded { row_count: None });
    w.state_until(&id, |b| b["state"] == "succeeded").await?;
    // The first page read the result's types: the row keeps them for the later pages.
    let types = ResultTypes::from_value(&json!([{"t": "day_time", "start": 1, "end": 2}]))
        .ok_or("types")?;
    {
        let mut script = w.engine.script();
        let mut first = page(2, Some("c2"));
        if let PageRead::Page(p) = &mut first {
            p.types = Some(types.clone());
        }
        script.pages.push_back(first);
        script.pages.push_back(page(1, None));
    }
    let (status, first) = w.result(&id, None).await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(
        first["columns"],
        json!([{"name": "n", "type": "bigint", "nullable": false}])
    );
    assert_eq!(first["rows"], json!([["0"], ["1"]]));
    assert_eq!(first["next_page_token"], "c2");
    assert_eq!(first["limits"], json!({"rows": 10000, "bytes": 16_777_216}));
    let (_, last) = w.result(&id, Some("c2")).await?;
    assert!(last.get("next_page_token").is_none(), "{last}");
    assert_eq!(
        w.engine.script().page_cursors,
        vec![None, Some("c2".to_owned())]
    );
    assert_eq!(w.engine.script().page_types, vec![None, Some(types)]);

    let (status, body) = w.result(&id, None).await?;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "the engine is down: {body}"
    );

    // A page the compute dropped while the result lives: read forward (409), the statement stays succeeded.
    w.engine.script().pages.push_back(PageRead::PositionGone);
    let (status, body) = w.result(&id, Some("c2")).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["class"], PAGE_GONE);
    assert_eq!(w.stored(&id).await?.0.as_str(), "succeeded");

    // A type the console does not show is a definite answer naming it (422), never 503; the statement stays.
    w.engine.script().pages.push_back(PageRead::NotShown(
        "a result column has the type Union; the page cannot show it".to_owned(),
    ));
    let (status, body) = w.result(&id, Some("c2")).await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["class"], TYPE_NOT_SHOWN);
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("Union"), "{message}");
    assert_eq!(w.stored(&id).await?.0.as_str(), "succeeded");

    // A row over 64 MiB fails the statement with its class.
    w.engine
        .script()
        .pages
        .push_back(PageRead::RowTooLarge { bytes: 70 << 20 });
    let (status, body) = w.result(&id, None).await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["class"], ROW_TOO_LARGE);
    let (state, _, class, _) = w.stored(&id).await?;
    assert_eq!(
        (state.as_str(), class.as_deref()),
        ("failed", Some(ROW_TOO_LARGE))
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expired_gone_and_other_peoples_statements() -> TestResult {
    let w = World::new("stmtapiexp").await?;
    let member_id = serving(&w).await?;
    w.engine.script().progress = Some(Progress::Succeeded { row_count: None });
    let (_, body) = w
        .run(
            json!({"text": "SELECT 1", "compute": "etl", "wait_timeout": SETTLE_WAIT}),
            None,
        )
        .await?;
    let id = id_of(&body)?;
    assert_eq!(body["state"], "succeeded", "{body}");

    let other = format!("/api/v1/w/{}/statements/{id}", w.ws());
    let (status, _) = w
        .call("GET", &other, None, Some(Uuid::new_v4()), None)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "another person's id");
    let (status, _) = w
        .state(&StatementId::from_uuid(Uuid::now_v7()).to_string(), 0)
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = w.state("ws_00000000000000000000000000", 0).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a wrong prefix");

    // The member gone: further pages are gone.
    set_member_state(&w, member_id, "stopped").await?;
    let (status, body) = w.result(&id, None).await?;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["error"]["class"], "KRISHIV_STATEMENT_EXPIRED");

    // Past its life: gone for every route, before the housekeeping removes it.
    w.clock.advance(RESULT_LIFE + SignedDuration::from_secs(10));
    let (status, body) = w.state(&id, 0).await?;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["error"]["code"], "not_found");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_statement_whose_member_is_gone_fails_member_lost() -> TestResult {
    let w = World::new("stmtapilost").await?;
    let member_id = serving(&w).await?;
    w.engine.script().progress = Some(Progress::Running);
    let (_, body) = w.run(select("SELECT 1"), None).await?;
    let id = id_of(&body)?;
    w.state_until(&id, |b| b["state"] == "running").await?;
    set_member_state(&w, member_id, "failed").await?;
    let (_, body) = w.state(&id, 0).await?;
    assert_eq!(body["state"], "failed", "{body}");
    assert_eq!(class_of(&body), Some(MEMBER_LOST));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_known_operation_is_reattached_and_an_abandoned_one_is_unknown() -> TestResult {
    let w = World::new("stmtapiknown").await?;
    serving(&w).await?;
    {
        let mut script = w.engine.script();
        script.submits.push_back(Submitted::Known);
        script.progress = Some(Progress::Running);
    }
    let (_, body) = w.run(select("SELECT 1"), None).await?;
    let id = id_of(&body)?;
    w.state_until(&id, |b| b["state"] == "running").await?;

    w.engine.script().submits.push_back(Submitted::Abandoned);
    let (_, body) = w.run(select("SELECT 2"), None).await?;
    let id = id_of(&body)?;
    let body = w.state_until(&id, |b| b["state"] == "failed").await?;
    assert_eq!(class_of(&body), Some(OUTCOME_UNKNOWN));
    Ok(())
}

/// The cancel runs in a task of its own: the engine is still asked in the cancel's own trace, not in the one of the
/// request that started the statement.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_has_the_trace_of_its_request() -> TestResult {
    let w = World::new("stmtapicanceltrace").await?;
    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Running);
    let (_, body) = w.run(select("SELECT 1"), None).await?;
    let id = id_of(&body)?;
    w.state_until(&id, |b| b["state"] == "running").await?;

    w.engine.script().cancel = Some(CancelAnswer::Cancelled);
    let request = Request::post(format!("/api/v1/w/{}/statements/{id}:cancel", w.ws()))
        .header("x-test-org", w.key.org_id.to_string())
        .header("x-test-principal", w.principal.to_string())
        .body(Body::empty())?;
    let response = w.app.clone().oneshot(request).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let support_id = response.headers()["x-request-id"].to_str()?.to_owned();

    let asked: Vec<_> = (w.engine.script().cancel_traces.iter())
        .map(|t| t.map(|t| t.trace_id.to_string()))
        .collect();
    assert_eq!(asked, [Some(support_id)]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel() -> TestResult {
    let w = World::new("stmtapicancel").await?;
    // A pending statement with no member was never submitted: cancelled at once.
    let (_, body) = w.run(select("SELECT 1"), None).await?;
    let pending = id_of(&body)?;
    let (status, body) = w.cancel(&pending).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "cancelled");
    assert!(w.engine.script().cancelled.is_empty());

    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Running);
    let (_, body) = w.run(select("SELECT 1"), None).await?;
    let running = id_of(&body)?;
    w.state_until(&running, |b| b["state"] == "running").await?;

    let (status, body) = w.cancel(&running).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "no answer: {body}");
    w.engine.script().cancel = Some(CancelAnswer::Cancelled);
    let (status, body) = w.cancel(&running).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "cancelled");
    assert_eq!(w.engine.script().released.len(), 1, "its session is freed");
    let calls = w.engine.script().cancelled.len();
    let (_, body) = w.cancel(&running).await?;
    assert_eq!(
        body["state"], "cancelled",
        "a repeat answers the stored outcome"
    );
    assert_eq!(w.engine.script().cancelled.len(), calls, "and asks nothing");

    let (status, body) = w.result(&running, None).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["class"], "KRISHIV_STATEMENT_CANCELLED");
    Ok(())
}

/// Every audit record of the world's workspace, oldest first: `[action, outcome, reason_class]` with its object's kind and id,
/// its details and its changes.
async fn audit(w: &World) -> Result<Vec<Value>, Box<dyn Error>> {
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT jsonb_build_object('record', jsonb_build_array(action, outcome, reason_class), \
                'principal', principal_id, 'object', jsonb_build_array(object_kind, object_id), \
                'compute', compute_id, 'changes', changes, 'details', details)::text \
         FROM audit_records ORDER BY at",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    rows.iter().map(|r| Ok(serde_json::from_str(r)?)).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_leaves_one_record_when_it_takes_effect() -> TestResult {
    let w = World::new("stmtapicancelaudit").await?;
    // Never submitted: ended here. The second cancel finds it ended and leaves nothing.
    let (_, body) = w.run(select("SELECT 1"), None).await?;
    let pending = id_of(&body)?;
    for _ in 0..2 {
        w.cancel(&pending).await?;
    }
    // Running: a failed record when the engine does not answer, an allowed one when it has the cancel.
    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Running);
    let (_, body) = w.run(select("SELECT 1"), None).await?;
    let running = id_of(&body)?;
    w.state_until(&running, |b| b["state"] == "running").await?;
    let (status, _) = w.cancel(&running).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    w.engine.script().cancel = Some(CancelAnswer::Cancelled);
    for _ in 0..2 {
        let (status, _) = w.cancel(&running).await?;
        assert_eq!(status, StatusCode::OK);
    }

    let all = audit(&w).await?;
    let objects: Vec<_> = all.iter().map(|r| r["object"].clone()).collect();
    assert_eq!(
        objects,
        [
            serde_json::json!(["statement", pending]),
            serde_json::json!(["statement", running]),
            serde_json::json!(["statement", running])
        ],
        "{all:#?}"
    );
    let compute = ComputeId::from_uuid(w.key.compute_id).to_string();
    let ends = [
        serde_json::json!(["query.cancel", "allowed", null]),
        serde_json::json!(["query.cancel", "failed", "unavailable"]),
        serde_json::json!(["query.cancel", "allowed", null]),
    ];
    for (r, end) in all.iter().zip(&ends) {
        assert_eq!(&r["record"], end);
        assert_eq!(r["compute"], compute.as_str());
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_cancel_that_the_engine_has_is_still_recorded() -> TestResult {
    let w = World::new("stmtapicanceldrop").await?;
    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Running);
    let (_, body) = w.run(select("SELECT 1"), None).await?;
    let id = id_of(&body)?;
    w.state_until(&id, |b| b["state"] == "running").await?;
    let (has_it, answers) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    {
        let mut script = w.engine.script();
        script.cancel = Some(CancelAnswer::Cancelled);
        script.hold_cancel = Some((has_it.clone(), answers.clone()));
    }
    // The client goes away once the engine has the cancel: the request's future is dropped.
    tokio::select! {
        answer = w.cancel(&id) => return Err(format!("answered early: {answer:?}").into()),
        () = has_it.notified() => {}
    }
    answers.notify_one();
    let mut all = Vec::new();
    for _ in 0..200 {
        all = audit(&w).await?;
        if !all.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(all.len(), 1, "{all:#?}");
    assert_eq!(all[0]["record"], json!(["query.cancel", "allowed", null]));
    assert_eq!(all[0]["object"], json!(["statement", id]));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_of_an_expired_or_foreign_statement_is_recorded_a_missing_one_is_not() -> TestResult
{
    let w = World::new("stmtapicancelmiss").await?;
    let (_, body) = w.run(select("SELECT 1"), None).await?;
    let id = id_of(&body)?;
    w.cancel(&id).await?;
    let missing = StatementId::from_uuid(Uuid::now_v7()).to_string();
    let mut answers = Vec::new();
    for (id, who) in [(&id, Uuid::new_v4()), (&missing, w.principal)] {
        let path = format!("/api/v1/w/{}/statements/{id}:cancel", w.ws());
        let (status, mut body) = w.call("POST", &path, None, Some(who), None).await?;
        body["error"]["support_id"] = Value::Null;
        answers.push((status, body));
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0].0, StatusCode::NOT_FOUND);
    w.clock.advance(RESULT_LIFE + SignedDuration::from_secs(10));
    let (status, body) = w.cancel(&id).await?;
    assert_eq!(status, StatusCode::GONE, "{body}");

    let all = audit(&w).await?;
    let records: Vec<_> = all.iter().map(|r| &r["record"]).collect();
    assert_eq!(
        records,
        [
            &json!(["query.cancel", "allowed", null]),
            &json!(["query.cancel", "denied", "hidden_object"]),
            &json!(["query.cancel", "failed", "KRISHIV_STATEMENT_EXPIRED"]),
        ]
    );
    assert!(all.iter().all(|r| r["object"] == json!(["statement", id])));
    Ok(())
}

/// A succeeded statement of the world's person, ready for its pages.
async fn succeeded(w: &World) -> Result<String, Box<dyn Error>> {
    serving(w).await?;
    w.engine.script().progress = Some(Progress::Succeeded { row_count: None });
    let (_, body) = w.run(select("SELECT n"), Some("k")).await?;
    let id = id_of(&body)?;
    w.state_until(&id, |b| b["state"] == "succeeded").await?;
    Ok(id)
}

/// `GET …/result?download=<format>` as `who`: the status, the headers, and the body with whether it came whole.
async fn download(
    w: &World,
    id: &str,
    format: &str,
    who: Uuid,
) -> Result<(StatusCode, axum::http::HeaderMap, Vec<u8>, bool), Box<dyn Error>> {
    let request = Request::builder()
        .uri(format!(
            "/api/v1/w/{}/statements/{id}/result?download={format}",
            w.ws()
        ))
        .header("x-test-org", w.key.org_id.to_string())
        .header("x-test-principal", who.to_string());
    let response = w.app.clone().oneshot(request.body(Body::empty())?).await?;
    let (parts, mut body) = response.into_parts();
    let mut bytes = Vec::new();
    let mut whole = true;
    while let Some(frame) =
        std::future::poll_fn(|cx| http_body::Body::poll_frame(std::pin::Pin::new(&mut body), cx))
            .await
    {
        match frame {
            Ok(frame) => bytes.extend(frame.into_data().unwrap_or_default()),
            Err(_) => {
                whole = false;
                break;
            }
        }
    }
    Ok((parts.status, parts.headers, bytes, whole))
}

/// The records of downloads.
async fn downloads(w: &World) -> Result<Vec<Value>, Box<dyn Error>> {
    let mut all = audit(w).await?;
    all.retain(|r| r["record"][0] == "result.download");
    Ok(all)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_csv_download_has_every_page_and_leaves_one_record() -> TestResult {
    let w = World::new("stmtapicsv").await?;
    let id = succeeded(&w).await?;
    {
        let mut script = w.engine.script();
        script.page_cursors.clear();
        script.pages.push_back(page(2, Some("c2")));
        // An empty page in the middle is not the end.
        script.pages.push_back(page(0, Some("c3")));
        script.pages.push_back(page(1, None));
    }
    let (status, headers, body, whole) = download(&w, &id, "csv", w.principal).await?;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert!(whole);
    assert_eq!(String::from_utf8(body)?, "n\r\n0\r\n1\r\n0\r\n");
    assert_eq!(headers[header::CONTENT_TYPE], "text/csv; charset=utf-8");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(headers[header::CONTENT_DISPOSITION], "attachment");
    assert_eq!(
        w.engine.script().page_cursors,
        vec![None, Some("c2".to_owned()), Some("c3".to_owned())]
    );
    let all = downloads(&w).await?;
    assert_eq!(all.len(), 1, "{all:#?}");
    assert_eq!(
        all[0]["record"],
        json!(["result.download", "allowed", null])
    );
    assert_eq!(all[0]["object"], json!(["statement", id]));
    assert_eq!(all[0]["details"], json!({"format": "csv"}));

    // A result without rows is its header.
    w.engine.script().pages.push_back(page(0, None));
    let (status, _, body, whole) = download(&w, &id, "csv", w.principal).await?;
    assert_eq!((status, whole), (StatusCode::OK, true));
    assert_eq!(String::from_utf8(body)?, "n\r\n");
    let all = downloads(&w).await?;
    assert_eq!(all[1]["details"], json!({"format": "csv"}));

    // A page read leaves no record.
    w.engine.script().pages.push_back(page(1, None));
    assert_eq!(w.result(&id, None).await?.0, StatusCode::OK);
    assert_eq!(downloads(&w).await?.len(), 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_parquet_download_has_the_engines_types_and_rows() -> TestResult {
    use arrow_array::cast::AsArray as _;
    use arrow_array::types::Int64Type;
    let w = World::new("stmtapiparquet").await?;
    let id = succeeded(&w).await?;
    let batch = |values: Vec<i64>| {
        arrow_array::RecordBatch::try_from_iter([(
            "n",
            Arc::new(arrow_array::Int64Array::from(values)) as arrow_array::ArrayRef,
        )])
    };
    let with = |read: PageRead, arrow: Vec<arrow_array::RecordBatch>| match read {
        PageRead::Page(p) => PageRead::Page(Page { arrow, ..p }),
        other => other,
    };
    {
        let mut script = w.engine.script();
        script
            .pages
            .push_back(with(page(2, Some("c2")), vec![batch(vec![7, 8])?]));
        script
            .pages
            .push_back(with(page(1, None), vec![batch(vec![9])?]));
    }
    let (status, headers, body, whole) = download(&w, &id, "parquet", w.principal).await?;
    assert_eq!((status, whole), (StatusCode::OK, true));
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "application/vnd.apache.parquet"
    );
    let read = |body: Vec<u8>| -> Result<Vec<i64>, Box<dyn Error>> {
        let mut out = Vec::new();
        for batch in parquet::arrow::arrow_reader::ParquetRecordBatchReader::try_new(
            bytes::Bytes::from(body),
            1024,
        )? {
            out.extend(batch?.column(0).as_primitive::<Int64Type>().values());
        }
        Ok(out)
    };
    assert_eq!(read(body)?, vec![7, 8, 9]);

    // No rows: the schema alone is a whole file.
    w.engine
        .script()
        .pages
        .push_back(with(page(0, None), vec![batch(Vec::new())?]));
    let (status, _, body, whole) = download(&w, &id, "parquet", w.principal).await?;
    assert_eq!((status, whole), (StatusCode::OK, true));
    assert!(read(body)?.is_empty());

    // No columns: Parquet cannot hold it, and an empty CSV can.
    let none = || match page(0, None) {
        PageRead::Page(p) => PageRead::Page(Page {
            columns: Vec::new(),
            ..p
        }),
        other => other,
    };
    w.engine.script().pages.push_back(none());
    let (status, _, body, _) = download(&w, &id, "parquet", w.principal).await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = serde_json::from_slice(&body)?;
    assert_eq!(body["error"]["class"], NO_COLUMNS);
    w.engine.script().pages.push_back(none());
    let (status, _, body, whole) = download(&w, &id, "csv", w.principal).await?;
    assert_eq!((status, whole, body.len()), (StatusCode::OK, true, 0));
    let records: Vec<_> = downloads(&w)
        .await?
        .iter()
        .map(|r| r["record"].clone())
        .collect();
    assert_eq!(
        records,
        [
            json!(["result.download", "allowed", null]),
            json!(["result.download", "allowed", null]),
            json!(["result.download", "failed", NO_COLUMNS]),
            json!(["result.download", "allowed", null]),
        ]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_download_that_cannot_be_finished_is_a_broken_transfer() -> TestResult {
    let w = World::new("stmtapicut").await?;
    let id = succeeded(&w).await?;
    let cut = |times: u32| {
        let text = w.metrics.render();
        let line =
            format!("krishiv_platform_result_download_cut_total{{format=\"csv\"}} {times}\n");
        assert!(text.contains(&line), "{line} in {text}");
    };
    // A later page the compute dropped.
    w.engine.script().pages.push_back(page(2, Some("c2")));
    w.engine.script().pages.push_back(PageRead::PositionGone);
    let (status, _, body, whole) = download(&w, &id, "csv", w.principal).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!whole, "a cut file must not look whole");
    assert_eq!(String::from_utf8(body)?, "n\r\n0\r\n1\r\n");
    cut(1);

    // The workspace's limit, passed on a later page: cut; known at the first page: refused before a byte.
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    sqlx::query(
        "INSERT INTO workspace_settings (org_id, workspace_id, key, value) VALUES ($1, $2, 'results.download_max_rows', '2')",
    )
    .bind(w.key.org_id)
    .bind(w.key.workspace_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    w.engine.script().pages.push_back(page(2, Some("c2")));
    w.engine.script().pages.push_back(page(1, None));
    let (status, _, _, whole) = download(&w, &id, "csv", w.principal).await?;
    assert_eq!((status, whole), (StatusCode::OK, false));
    cut(2);
    w.engine.script().pages.push_back(page(3, None));
    let (status, _, body, _) = download(&w, &id, "csv", w.principal).await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = serde_json::from_slice(&body)?;
    assert_eq!(body["error"]["class"], TOO_LARGE);
    cut(2);
    w.engine.script().pages.push_back(page(2, None));
    let (status, _, _, whole) = download(&w, &id, "csv", w.principal).await?;
    assert_eq!((status, whole), (StatusCode::OK, true), "the limit itself");
    cut(2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_download_after_the_compute_dropped_the_first_page_is_refused() -> TestResult {
    let w = World::new("stmtapidlstart").await?;
    let id = succeeded(&w).await?;
    w.engine.script().pages.push_back(PageRead::PositionGone);
    let (status, _, body, _) = download(&w, &id, "csv", w.principal).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let body: Value = serde_json::from_slice(&body)?;
    assert_eq!(body["error"]["class"], START_GONE);
    let all = downloads(&w).await?;
    let records: Vec<_> = all.iter().map(|r| &r["record"]).collect();
    assert_eq!(records, [&json!(["result.download", "failed", START_GONE])]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_download_is_recorded_and_a_missing_statement_is_not() -> TestResult {
    let w = World::new("stmtapidlrefused").await?;
    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Running);
    let (_, body) = w.run(select("SELECT n"), Some("k")).await?;
    let id = id_of(&body)?;
    let missing = StatementId::from_uuid(Uuid::now_v7()).to_string();
    let class = |body: &[u8]| -> Result<Value, Box<dyn Error>> {
        Ok(serde_json::from_slice::<Value>(body)?["error"]["class"].clone())
    };

    let (status, _, body, _) = download(&w, &id, "csv", w.principal).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(class(&body)?, NOT_FINISHED);
    for (id, who) in [(&id, Uuid::new_v4()), (&missing, w.principal)] {
        let (status, ..) = download(&w, id, "csv", who).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    // Neither a format that is none nor a token beside it is an attempt.
    let (status, ..) = download(&w, &id, "xlsx", w.principal).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, ..) = download(&w, &id, "csv&page_token=c1", w.principal).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    w.engine.script().progress = Some(Progress::Succeeded { row_count: None });
    w.state_until(&id, |b| b["state"] == "succeeded").await?;
    w.clock.advance(RESULT_LIFE + SignedDuration::from_secs(10));
    let (status, _, body, _) = download(&w, &id, "parquet", w.principal).await?;
    assert_eq!(status, StatusCode::GONE);
    assert_eq!(class(&body)?, "KRISHIV_STATEMENT_EXPIRED");

    let all = downloads(&w).await?;
    let records: Vec<_> = all.iter().map(|r| &r["record"]).collect();
    assert_eq!(
        records,
        [
            &json!(["result.download", "failed", NOT_FINISHED]),
            &json!(["result.download", "denied", "hidden_object"]),
            &json!(["result.download", "failed", "KRISHIV_STATEMENT_EXPIRED"]),
        ]
    );
    assert!(all.iter().all(|r| r["object"] == json!(["statement", id])));
    Ok(())
}

/// Desired state of the world's compute.
async fn desired(w: &World) -> Result<String, Box<dyn Error>> {
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    let (d,): (String,) = sqlx::query_as("SELECT CASE WHEN c.desired_state = 'stopped' AND k.start_cause IS NOT NULL AND k.start_turn IS NOT NULL \
             THEN 'queued' ELSE c.desired_state END \
         FROM computes c JOIN compute_claims k ON k.compute_id = c.id WHERE c.id = $1")
        .bind(w.key.compute_id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(d)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeat_whose_submit_had_no_answer_is_never_ended_by_a_gate_refusal() -> TestResult {
    let w = World::new("stmtapinoans").await?;
    serving(&w).await?;
    w.engine.script().silent_submits = true;
    let (_, body) = w.run(select("INSERT INTO t VALUES (1)"), Some("k")).await?;
    let id = id_of(&body)?;
    for _ in 0..250 {
        if !w.engine.script().submitted.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (state, recorded, ..) = w.stored(&id).await?;
    assert_eq!(state, "pending");
    assert!(
        recorded.is_some(),
        "the member was recorded before the submit"
    );

    ask_stop(&w.db.store, &w.key, &CLEAR).await?;
    let (status, body) = w.run(select("INSERT INTO t VALUES (1)"), Some("k")).await?;
    assert_eq!(status, StatusCode::OK, "the row as it is: {body}");
    assert_eq!(body["state"], "pending", "it may have run: {body}");
    let (state, _, class, _) = w.stored(&id).await?;
    assert_eq!((state.as_str(), class), ("pending", None));

    // Its cancel goes to the recorded member (never ended unasked).
    w.engine.script().cancel = Some(CancelAnswer::Cancelled);
    let (_, body) = w.cancel(&id).await?;
    assert_eq!(body["state"], "cancelled", "{body}");
    assert_eq!(
        w.engine.script().cancelled.len(),
        1,
        "the engine had the cancel"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeat_past_the_edge_asks_no_start() -> TestResult {
    // The first run's task polls once an hour, so the row is still `pending` when the repeat comes.
    let w = World::polling("stmtapiedge", Duration::from_secs(3600)).await?;
    let (_, body) = w.run(select("SELECT 1"), Some("k")).await?;
    let id = id_of(&body)?;
    assert_eq!(
        desired(&w).await?,
        "queued",
        "the first run asked the start"
    );
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    // The queued start is over.
    sqlx::query(
        "UPDATE compute_claims SET start_cause = NULL, start_turn = NULL WHERE compute_id = $1",
    )
    .bind(w.key.compute_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    // Inside the window, past its edge (the window less one submit's bound).
    w.clock
        .advance(RESUBMIT_WINDOW - SignedDuration::from_secs(5));
    let (status, body) = w.run(select("SELECT 1"), Some("k")).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(id_of(&body)?, id);
    assert_eq!(
        desired(&w).await?,
        "stopped",
        "no start for a statement that will not be submitted"
    );
    assert!(w.engine.script().submitted.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeats_reattach_is_never_cancelled_by_the_first_submit() -> TestResult {
    let w = World::new("stmtapirace").await?;
    let hold = Arc::new(tokio::sync::Notify::new());
    {
        let mut script = w.engine.script();
        script.hold_first = Some(hold.clone());
        script.submits.push_back(Submitted::Accepted {
            engine_handle: Some("h1".to_owned()),
        });
        script.progress = Some(Progress::Running);
        script.cancel = Some(CancelAnswer::Cancelled);
    }
    // Two runs of one key wait on the start: two tasks, one after the other.
    let (_, first) = w.run(select("SELECT 1"), Some("k")).await?;
    let (_, again) = w.run(select("SELECT 1"), Some("k")).await?;
    let id = id_of(&first)?;
    assert_eq!(id_of(&again)?, id);
    serving(&w).await?;

    // The repeat sends nothing; its reattach makes the row `running`; then the first answers.
    w.state_until(&id, |b| b["state"] == "running").await?;
    assert!(
        Arc::strong_count(&w.engine) > w.engine_refs,
        "the held submit task holds the engine"
    );
    hold.notify_one();
    w.tasks_ended().await?;
    assert_eq!(
        w.engine.script().submitted.len(),
        1,
        "the repeat sent nothing"
    );
    assert!(
        w.engine.script().cancelled.is_empty(),
        "no cancel was asked"
    );
    let (_, body) = w.state(&id, 0).await?;
    assert_eq!(body["state"], "running", "{body}");
    Ok(())
}

/// A cancel can find nothing on the engine while the submit is on its way. Whatever that submit then answers, the
/// operation is cancelled there, and the row stays cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_cancelled_before_the_engine_had_it_is_cancelled_there() -> TestResult {
    let accepted = Submitted::Accepted {
        engine_handle: Some("h1".to_owned()),
    };
    for (label, answer) in [
        ("stmtcanaccept", accepted),
        ("stmtcanknown", Submitted::Known),
    ] {
        let w = World::new(label).await?;
        let hold = Arc::new(tokio::sync::Notify::new());
        {
            let mut script = w.engine.script();
            script.hold_first = Some(hold.clone());
            script.submits.push_back(answer);
            script.progress = Some(Progress::Running);
            script.cancel = Some(CancelAnswer::Unknown);
        }
        serving(&w).await?;
        let (_, body) = w.run(select("SELECT 1"), Some("k")).await?;
        let id = id_of(&body)?;
        w.submits(1).await?;
        w.cancel(&id).await?;
        assert_eq!(w.stored(&id).await?.0, "cancelled", "{label}");
        {
            let mut script = w.engine.script();
            script.cancelled.clear();
            script.released.clear();
            script.cancel = Some(CancelAnswer::Cancelled);
        }
        hold.notify_one();
        w.tasks_ended().await?;
        {
            let script = w.engine.script();
            let operation = script.submitted[0].target.operation_id;
            let asked: Vec<_> = script.cancelled.iter().map(|t| t.operation_id).collect();
            let released: Vec<_> = script.released.iter().map(|t| t.operation_id).collect();
            assert_eq!(asked, [operation], "{label}");
            assert_eq!(released, [operation], "{label}");
        }
        assert_eq!(w.stored(&id).await?.0, "cancelled", "{label}");
    }
    Ok(())
}

/// A submit can answer `Accepted` after the row is settled: a succeeded row's results stay on the engine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_acceptance_never_releases_a_succeeded_rows_results() -> TestResult {
    let w = World::new("stmtapilatewin").await?;
    let hold = Arc::new(tokio::sync::Notify::new());
    {
        let mut script = w.engine.script();
        script.hold_first = Some(hold.clone());
        script.progress = Some(Progress::Succeeded { row_count: Some(1) });
        script.cancel = Some(CancelAnswer::AlreadyEnded);
    }
    // Two runs of one key wait on the start: two tasks, one after the other.
    let (_, first) = w.run(select("SELECT 1"), Some("k")).await?;
    let (_, again) = w.run(select("SELECT 1"), Some("k")).await?;
    let id = id_of(&first)?;
    assert_eq!(id_of(&again)?, id);
    serving(&w).await?;

    // The repeat follows the operation to its end; then the submit answers.
    w.state_until(&id, |b| b["state"] == "succeeded").await?;
    assert!(
        Arc::strong_count(&w.engine) > w.engine_refs,
        "the held submit task holds the engine"
    );
    hold.notify_one();
    w.tasks_ended().await?;
    {
        let mut script = w.engine.script();
        assert_eq!(script.submitted.len(), 1, "the repeat sent nothing");
        assert!(script.released.is_empty(), "the results were released");
        assert!(script.cancelled.is_empty(), "a cancel was asked");
        script.pages.push_back(page(1, None));
    }
    let (status, body) = w.result(&id, None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["rows"], json!([["0"]]));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_submit_answered_after_its_edge_still_decides_the_row() -> TestResult {
    let w = World::new("stmtapilate").await?;
    serving(&w).await?;
    let refusal = || {
        Submitted::Refused(EngineFailure {
            class: "TABLE_OR_VIEW_NOT_FOUND".to_owned(),
            sqlstate: Sqlstate::new("42P01"),
            start: Some(14),
            stop: Some(15),
            message: "no table `t`".to_owned(),
        })
    };
    let hold = Arc::new(tokio::sync::Notify::new());
    {
        let mut script = w.engine.script();
        script.hold_first = Some(hold.clone());
        script.submits.push_back(refusal());
    }
    let (_, body) = w.run(select("SELECT * FROM t"), None).await?;
    let id = id_of(&body)?;
    tokio::time::sleep(statement_api::SUBMIT_CALL + Duration::from_secs(1)).await;
    let (_, body) = w.state(&id, 0).await?;
    assert_eq!(body["state"], "pending", "{body}");
    hold.notify_one();
    let body = w.state_until(&id, |b| b["state"] == "failed").await?;
    assert_eq!(class_of(&body), Some("TABLE_OR_VIEW_NOT_FOUND"));

    // An acceptance late is the row running.
    let hold = Arc::new(tokio::sync::Notify::new());
    {
        let mut script = w.engine.script();
        script.submitted.clear();
        script.hold_first = Some(hold.clone());
        script.progress = Some(Progress::Running);
    }
    let (_, body) = w.run(select("SELECT 2"), None).await?;
    let id = id_of(&body)?;
    tokio::time::sleep(statement_api::SUBMIT_CALL + Duration::from_secs(1)).await;
    hold.notify_one();
    w.state_until(&id, |b| b["state"] == "running").await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_call_that_waits_answers_a_refusals_message() -> TestResult {
    let w = World::new("stmtapimsg").await?;
    serving(&w).await?;
    w.engine
        .script()
        .submits
        .push_back(Submitted::Refused(failure("PARSE_SYNTAX_ERROR", "at 'x'")));
    let mut request = select("SELEX x");
    request["wait_timeout"] = json!(10);
    let (_, body) = w.run(request, Some("k")).await?;
    assert_eq!(body["error"]["message"], "at 'x'", "{body}");
    // The state route answers it too, more than once.
    let id = id_of(&body)?;
    for _ in 0..2 {
        let (_, body) = w.state(&id, 0).await?;
        assert_eq!(body["error"]["message"], "at 'x'", "{body}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_does_not_wait_leaves_the_refusals_message_to_the_state() -> TestResult {
    let w = World::new("stmtapimsgz").await?;
    serving(&w).await?;
    w.engine
        .script()
        .submits
        .push_back(Submitted::Refused(failure("PARSE_SYNTAX_ERROR", "at 'x'")));
    let mut request = select("SELEX x");
    request["wait_timeout"] = json!(0);
    let (_, body) = w.run(request, None).await?;
    let body = w
        .state_until(&id_of(&body)?, |b| b["state"] == "failed")
        .await?;
    assert_eq!(body["error"]["message"], "at 'x'", "{body}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_module_starts_statements_as_the_caller() -> TestResult {
    let w = World::new("stmtapistarts").await?;
    serving(&w).await?;
    let api = StatementApi::new(
        w.db.store.clone(),
        w.access.clone(),
        w.engine.clone(),
        w.clock.clone(),
    );
    let caller = Caller {
        org_id: w.key.org_id,
        principal_id: w.principal,
    };
    let recorder = Recorder::default();
    let request = |compute| StartStatements {
        workspace_id: w.key.workspace_id,
        compute,
        only_running: false,
        recorder: &recorder,
        statements: ["SELECT :a", "SELECT 2"]
            .map(|text| StartStatement {
                text: text.to_owned(),
                parameters: Parameters::Named(vec![("a".to_owned(), ParamValue::BigInt(1))]),
            })
            .to_vec(),
    };
    let started = api.start(&caller, request(Some("etl"))).await?;
    assert_eq!(started.len(), 2);
    w.engine.script().progress = Some(Progress::Succeeded { row_count: Some(1) });
    for id in started {
        // Its caller reads it as a statement of their own.
        w.state_until(&id?.to_string(), |b| b["state"] == "succeeded")
            .await?;
    }
    {
        let script = w.engine.script();
        let mut texts: Vec<_> = script.submitted.iter().map(|s| s.text.as_str()).collect();
        texts.sort_unstable();
        assert_eq!(texts, ["SELECT 2", "SELECT :a"]);
        assert!(
            script.submitted.iter().all(|s| s.parameters
                == Parameters::Named(vec![("a".to_owned(), ParamValue::BigInt(1))]))
        );
    }

    // Absent, hidden and the default that is not there read alike; a denial keeps its chain. Nothing starts.
    let class = |e: ApiError| (e.status(), e.class().map(str::to_owned));
    let absent = (404, Some("KRISHIV_COMPUTE_NOT_FOUND".to_owned()));
    for compute in [Some("nothing"), None] {
        let refused = api.start(&caller, request(compute)).await.map_err(class);
        assert_eq!(refused.err().as_ref(), Some(&absent), "{compute:?}");
    }
    for (decision, answer) in [
        (RunDecision::Hidden, absent.clone()),
        (RunDecision::Denied { chain: json!([]) }, (403, None)),
    ] {
        w.access
            .decisions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(w.key.compute_id, decision);
        let refused = api.start(&caller, request(Some("etl"))).await;
        assert_eq!(refused.map_err(class).err(), Some(answer));
    }
    assert_eq!(w.engine.script().submitted.len(), 2);
    // Started for another module, every statement only reads: a write reaches the engine marked so, and is refused.
    assert!(
        w.engine
            .script()
            .submitted
            .iter()
            .all(|s| s.target.mode == SessionMode::Read)
    );
    w.access
        .decisions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(w.key.compute_id, RunDecision::Allowed { may_write: true });
    {
        let mut script = w.engine.script();
        script.refuse_writes_that_only_read = true;
        // Neither the caller's right nor the member gives it a session that writes.
        script.takes_writes = true;
    }
    let write = StartStatements {
        workspace_id: w.key.workspace_id,
        compute: Some("etl"),
        only_running: false,
        recorder: &recorder,
        statements: vec![StartStatement {
            text: "INSERT INTO t VALUES (1)".to_owned(),
            parameters: Parameters::default(),
        }],
    };
    let started = api.start(&caller, write).await?;
    let id = started.into_iter().next().ok_or("one statement")??;
    let body = w
        .state_until(&id.to_string(), |b| b["state"] == "failed")
        .await?;
    assert_eq!(body["error"]["class"], "TEST_WRITE_IN_READ_ONLY", "{body}");
    assert!(
        w.engine
            .script()
            .submitted
            .last()
            .is_some_and(|s| s.target.mode == SessionMode::Read)
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_compute_refuses_each_statement_started() -> TestResult {
    let w = World::new("stmtapistartstop").await?;
    ask_stop(&w.db.store, &w.key, &CLEAR).await?;
    let api = StatementApi::new(
        w.db.store.clone(),
        w.access.clone(),
        w.engine.clone(),
        w.clock.clone(),
    );
    let caller = Caller {
        org_id: w.key.org_id,
        principal_id: w.principal,
    };
    let recorder = Recorder::default();
    let request = StartStatements {
        workspace_id: w.key.workspace_id,
        compute: Some("etl"),
        only_running: false,
        recorder: &recorder,
        statements: vec![StartStatement {
            text: "SELECT 1".to_owned(),
            parameters: Parameters::None,
        }],
    };
    let started = api.start(&caller, request).await?;
    let classes: Vec<_> = started
        .iter()
        .map(|s| s.as_ref().err().and_then(ApiError::class))
        .collect();
    assert_eq!(classes, [Some("KRISHIV_COMPUTE_STOPPED")]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_only_for_a_running_compute_does_not_start_it() -> TestResult {
    let w = World::new("stmtapionlyrun").await?;
    let api = StatementApi::new(
        w.db.store.clone(),
        w.access.clone(),
        w.engine.clone(),
        w.clock.clone(),
    );
    let caller = Caller {
        org_id: w.key.org_id,
        principal_id: w.principal,
    };
    let recorder = Recorder::default();
    let request = |only_running| StartStatements {
        workspace_id: w.key.workspace_id,
        compute: Some("etl"),
        only_running,
        recorder: &recorder,
        statements: vec![StartStatement {
            text: "SELECT 1".to_owned(),
            parameters: Parameters::None,
        }],
    };
    let class = |started: &[Result<_, ApiError>]| {
        let error = started.first().and_then(|s| s.as_ref().err());
        error.and_then(ApiError::class).map(str::to_owned)
    };
    let not_run = Some("KRISHIV_STATEMENT_NOT_RUN".to_owned());

    let started = api.start(&caller, request(true)).await?;
    assert_eq!(class(&started), not_run);
    assert_eq!(desired(&w).await?, "stopped");
    // Without the flag the same statement asks for the start; one that comes while it waits is still refused.
    let started = api.start(&caller, request(false)).await?;
    assert_eq!(class(&started), None);
    assert_eq!(desired(&w).await?, "queued");
    let started = api.start(&caller, request(true)).await?;
    assert_eq!(class(&started), not_run);

    serving(&w).await?;
    let started = api.start(&caller, request(true)).await?;
    assert_eq!(class(&started), None);
    Ok(())
}

/// Reads `SELECT 1` on `etl` as the world's caller.
async fn read(w: &World, within: Duration) -> Result<ReadAnswer, ApiError> {
    let api = StatementApi::new(
        w.db.store.clone(),
        w.access.clone(),
        w.engine.clone(),
        w.clock.clone(),
    );
    let caller = Caller {
        org_id: w.key.org_id,
        principal_id: w.principal,
    };
    let recorder = Recorder::default();
    let request = ReadStatement {
        workspace_id: w.key.workspace_id,
        compute: Some("etl"),
        recorder: &recorder,
        statement: StartStatement {
            text: "SELECT 1".to_owned(),
            parameters: Parameters::default(),
        },
        within,
    };
    api.read(&caller, request).await
}

/// Longer than any read here takes.
const LONG: Duration = Duration::from_secs(60);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_module_reads_a_statements_rows() -> TestResult {
    let w = World::new("stmtapiread").await?;
    serving(&w).await?;
    w.access
        .decisions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(w.key.compute_id, RunDecision::Allowed { may_write: true });
    {
        let mut script = w.engine.script();
        script.takes_writes = true;
        script.progress = Some(Progress::Succeeded { row_count: None });
        // The first two pages end early, the second with nothing.
        script.pages = [
            page(2, Some("1")),
            page(0, Some("2")),
            page(1, None),
            page(10_000, Some("more")),
        ]
        .into();
    }
    let rows = |answer: ReadAnswer| match answer.outcome {
        ReadOutcome::Rows(rows) => Ok(rows),
        other => Err(format!("{other:?}")),
    };
    let answer = read(&w, LONG).await?;
    // Its caller reads it as a statement of their own.
    let (_, body) = w.state(&answer.statement_id.to_string(), 0).await?;
    assert_eq!(body["state"], "succeeded", "{body}");
    let whole = rows(answer)?;
    assert_eq!((whole.columns, whole.whole), (vec!["n".to_owned()], true));
    assert_eq!(
        whole.rows,
        [vec![json!("0")], vec![json!("1")], vec![json!("0")]]
    );
    // A full page with more behind it is all that is read.
    let cut = rows(read(&w, LONG).await?)?;
    assert_eq!((cut.rows.len(), cut.whole), (10_000, false));
    assert!(w.engine.script().pages.is_empty());

    let script = w.engine.script();
    assert_eq!(script.submitted.len(), 2);
    assert!(
        script
            .submitted
            .iter()
            .all(|s| s.target.mode == SessionMode::Read)
    );
    assert_eq!(script.modes_asked, 0, "the member is not even asked");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_answers_an_engines_error_by_its_class() -> TestResult {
    let w = World::new("stmtapireadfail").await?;
    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Failed(failure("DIVIDE_BY_ZERO", "marker-7319")));
    let answer = read(&w, LONG).await?;
    assert!(!format!("{answer:?}").contains("marker-7319"));
    let class = "DIVIDE_BY_ZERO".to_owned();
    assert_eq!(answer.outcome, ReadOutcome::Failed { class });

    w.access
        .decisions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(w.key.compute_id, RunDecision::Hidden);
    let hidden = read(&w, LONG).await.map_err(|e| e.status());
    assert_eq!(hidden.err(), Some(404));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_past_its_time_is_cancelled() -> TestResult {
    let w = World::new("stmtapireadlate").await?;
    serving(&w).await?;
    {
        let mut script = w.engine.script();
        script.progress = Some(Progress::Running);
        script.cancel = Some(CancelAnswer::Cancelled);
    }
    let asked = TraceContext::root(SupportId::from_bytes([7; 16])?);
    let answer = trace::within(asked, read(&w, Duration::from_secs(2))).await?;
    assert_eq!(answer.outcome, ReadOutcome::TimedOut);
    w.state_until(&answer.statement_id.to_string(), |b| {
        b["state"] == "cancelled"
    })
    .await?;
    assert_eq!(w.engine.script().cancel_traces, [Some(asked)]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_on_a_stopped_compute_is_refused() -> TestResult {
    let w = World::new("stmtapireadstop").await?;
    ask_stop(&w.db.store, &w.key, &CLEAR).await?;
    let refused = read(&w, LONG).await;
    let class = refused.err().and_then(|e| e.class().map(str::to_owned));
    assert_eq!(class.as_deref(), Some("KRISHIV_COMPUTE_STOPPED"));
    Ok(())
}

/// The routes over the engine client and the fake engine, which allows `limit` sessions.
async fn on_fake(label: &str, limit: usize) -> Result<(World, Fake), Box<dyn Error>> {
    let mut w = World::new(label).await?;
    let (fake, address) = fake::serve().await?;
    fake.lock().session_limit = Some(limit);
    let api = StatementApi::new(
        w.db.store.clone(),
        w.access.clone(),
        Arc::new(ConnectEngine::plain(KEEP_EVERY)),
        w.clock.clone(),
    );
    let denials = Denials::new(w.db.store.clone(), w.clock.clone());
    w.app = replica(api, Duration::from_millis(20), w.gate.clone(), denials)?;
    starting(&w).await?;
    member_at(&w, "running", &address.to_string()).await?;
    Ok((w, fake))
}

/// Gives the fake's results rows the console can read: its own batches are not Arrow.
fn readable_rows(fake: &Fake) -> Result<(), Box<dyn Error>> {
    use arrow_array::{ArrayRef, Int64Array, RecordBatch};
    for op in fake.lock().ops.values_mut() {
        for batch in op
            .responses
            .iter_mut()
            .filter_map(|r| r.arrow_batch.as_mut())
        {
            let ids: ArrayRef = Arc::new(Int64Array::from_iter_values(0..batch.row_count));
            let rows = RecordBatch::try_from_iter([("n", ids)])?;
            let mut data = Vec::new();
            let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut data, &rows.schema())?;
            writer.write(&rows)?;
            writer.finish()?;
            drop(writer);
            batch.data = data;
        }
    }
    Ok(())
}

#[tokio::test]
async fn more_statements_than_the_session_cap_run_and_recent_results_are_read_again() -> TestResult
{
    // Room for the 50 results (the running statement's among them), the sessions of two other rows and one job task.
    let (w, fake) = on_fake("stmtapicap", 53).await?;
    // A `lineage` and an `alert` row, the newest of all: they take none of the 50 places.
    for origin in ["lineage", "alert"] {
        let (status, body) = w.run(select("SELECT 1"), Some(origin)).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let other = id_of(&body)?;
        w.state_until(&other, |b| {
            b["state"] != "pending" && b["state"] != "running"
        })
        .await?;
        let mut tx =
            w.db.store
                .workspace(w.key.org_id, w.key.workspace_id)
                .await?;
        sqlx::query(
            "UPDATE console_statements SET origin = $4, expires_at = expires_at + interval '1 day' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        )
        .bind(w.key.org_id)
        .bind(w.key.workspace_id)
        .bind(other.parse::<StatementId>()?.as_uuid())
        .bind(origin)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }
    let mut ids = Vec::new();
    for n in 0..53 {
        let (status, body) = w.run(select("SELECT 1"), Some(&format!("k{n}"))).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let id = id_of(&body)?;
        let body = w
            .state_until(&id, |b| b["state"] != "pending" && b["state"] != "running")
            .await?;
        assert_eq!(body["state"], "succeeded", "statement {n}: {body}");
        readable_rows(&fake)?;
        ids.push(id);
        w.clock.advance(SignedDuration::from_secs(1));
        if n == 50 {
            // The 51st result releases the first one, and only that one.
            assert_eq!(fake.lock().released_sessions.len(), 1);
            let (status, body) = w.result(&ids[0], None).await?;
            assert_eq!(status, StatusCode::GONE, "{body}");
            assert_eq!(class_of(&body), Some("KRISHIV_STATEMENT_EXPIRED"), "{body}");
            assert!(
                body["error"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("Run it again")),
                "{body}"
            );
            for _ in 0..2 {
                let (status, body) = w.result(&ids[1], None).await?;
                assert_eq!(status, StatusCode::OK, "{body}");
            }
        }
    }
    // Read just now, the second result outlives the newer third one.
    let (status, body) = w.result(&ids[1], None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = w.result(&ids[2], None).await?;
    assert_eq!(status, StatusCode::GONE, "{body}");

    // A job task's session is no statement's: it still opens under the cap, and ends with its task.
    let sessions = ConnectSessions::new(
        w.db.store.clone(),
        ConnectEngine::plain(KEEP_EVERY),
        w.access.clone(),
    );
    let task = TaskSession {
        org_id: w.key.org_id,
        workspace_id: w.key.workspace_id,
        compute_id: w.key.compute_id,
        session_id: Uuid::now_v7(),
        engine: None,
        run_as: Uuid::new_v4(),
        tags: BTreeMap::new(),
    };
    let opened = sessions.open(&task).await;
    assert!(matches!(opened, OpenAnswer::Open(_)), "{opened:?}");
    Ok(())
}

/// An alert's statement over the world's compute, its row committed.
async fn alert(w: &World, api: &StatementApi) -> Result<AlertStatement, Box<dyn Error>> {
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    let compute = api
        .compute(&mut tx, w.key.workspace_id, Some("ETL"))
        .await?;
    assert_eq!(compute, Some(w.key.compute_id));
    assert_eq!(
        api.compute(&mut tx, w.key.workspace_id, Some("absent"))
            .await?,
        None
    );
    let statement = AlertStatement {
        id: StatementId::from_uuid(Uuid::now_v7()),
        org_id: w.key.org_id,
        workspace_id: w.key.workspace_id,
        principal: w.principal,
        compute: w.key.compute_id,
        statement: StartStatement {
            text: "SELECT 'marker-4410'".to_owned(),
            parameters: Parameters::default(),
        },
    };
    api.insert(&mut tx, &statement).await?;
    tx.commit().await?;
    Ok(statement)
}

impl World {
    fn alerts(&self) -> StatementApi {
        StatementApi::new(
            self.db.store.clone(),
            self.access.clone(),
            self.engine.clone(),
            self.clock.clone(),
        )
    }

    /// Waits until no task of `api` is left: each holds a clone, so the engine's count is back at `idle`.
    async fn quiet(&self, idle: usize) -> TestResult {
        for _ in 0..500 {
            if Arc::strong_count(&self.engine) <= idle {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err("a detached task did not end".into())
    }

    async fn look(
        &self,
        api: &StatementApi,
        id: StatementId,
    ) -> Result<AlertProgress, Box<dyn Error>> {
        Ok(api.look(self.key.org_id, self.key.workspace_id, id).await?)
    }

    /// Looks until the statement has ended.
    async fn alert_end(
        &self,
        api: &StatementApi,
        id: StatementId,
    ) -> Result<AlertProgress, Box<dyn Error>> {
        for _ in 0..500 {
            match self.look(api, id).await? {
                AlertProgress::Running => tokio::time::sleep(Duration::from_millis(20)).await,
                ended => return Ok(ended),
            }
        }
        Err("the alert's statement did not end".into())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_alerts_statement_runs_to_its_rows_and_no_person_reads_it() -> TestResult {
    let w = World::new("stmtapialert").await?;
    serving(&w).await?;
    let api = w.alerts();
    let idle = Arc::strong_count(&w.engine);
    {
        let mut script = w.engine.script();
        script.progress = Some(Progress::Succeeded { row_count: None });
        script.pages = [page(2, Some("1")), page(1, None)].into();
    }
    let statement = alert(&w, &api).await?;
    let id = statement.id;
    assert_eq!(
        w.look(&api, id).await?,
        AlertProgress::Running,
        "committed, not submitted"
    );
    api.submit(statement);
    let AlertProgress::Rows(rows) = w.alert_end(&api, id).await? else {
        return Err("the alert's statement has no rows".into());
    };
    assert_eq!((rows.columns, rows.whole), (vec!["n".to_owned()], true));
    assert_eq!(rows.rows.len(), 3);
    {
        let script = w.engine.script();
        assert_eq!(script.submitted.len(), 1);
        assert!(
            script
                .submitted
                .iter()
                .all(|s| s.target.mode == SessionMode::Read)
        );
    }

    // Its own principal finds it by no route.
    let text = id.to_string();
    assert_eq!(w.state(&text, 0).await?.0, StatusCode::NOT_FOUND);
    assert_eq!(w.result(&text, None).await?.0, StatusCode::NOT_FOUND);
    assert_eq!(w.cancel(&text).await?.0, StatusCode::NOT_FOUND);

    // The other way round, a person's statement is no alert's.
    let (_, body) = w.run(select("SELECT 1"), None).await?;
    let own: StatementId = id_of(&body)?.parse()?;
    let expired = AlertProgress::Failed {
        class: "KRISHIV_STATEMENT_EXPIRED".to_owned(),
    };
    assert_eq!(w.look(&api, own).await?, expired);
    api.cancel(w.key.org_id, w.key.workspace_id, own).await?;
    assert!(w.engine.script().cancelled.is_empty());

    // Released, it frees its session once, and its rows are read no more.
    let before = w.engine.script().released.len();
    for _ in 0..2 {
        api.release(w.key.org_id, w.key.workspace_id, id);
        api.release(w.key.org_id, w.key.workspace_id, own);
    }
    w.quiet(idle).await?;
    let released: Vec<_> = w.engine.script().released[before..]
        .iter()
        .map(|target| target.session_id)
        .collect();
    let session = w.engine.script().submitted[0].target.session_id;
    assert_eq!(released, [session], "the alert's, and not the person's");
    let marked = |s| krishiv_platform_store::rights_session::mark(s).is_some();
    assert!(
        marked(session),
        "the alert's session carries its owner's rights"
    );
    assert_eq!(w.look(&api, id).await?, expired);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_alerts_row_lives_and_dies_with_the_callers_transaction() -> TestResult {
    let w = World::new("stmtapialerttx").await?;
    let api = w.alerts();
    let idle = Arc::strong_count(&w.engine);
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    let statement = AlertStatement {
        id: StatementId::from_uuid(Uuid::now_v7()),
        org_id: w.key.org_id,
        workspace_id: w.key.workspace_id,
        principal: w.principal,
        compute: w.key.compute_id,
        statement: StartStatement {
            text: "SELECT 1".to_owned(),
            parameters: Parameters::default(),
        },
    };
    api.insert(&mut tx, &statement).await?;
    tx.rollback().await?;
    assert!(matches!(
        w.look(&api, statement.id).await?,
        AlertProgress::Failed { .. }
    ));
    // Nothing is submitted for a row that is not there.
    api.submit(statement);
    w.quiet(idle).await?;
    assert!(w.engine.script().submitted.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_alerts_statement_ends_with_a_class_and_never_the_message() -> TestResult {
    let w = World::new("stmtapialertfail").await?;
    let api = w.alerts();
    // A stopped compute: the gate's refusal.
    ask_stop(&w.db.store, &w.key, &CLEAR).await?;
    let statement = alert(&w, &api).await?;
    let id = statement.id;
    api.submit(statement);
    let stopped = AlertProgress::Failed {
        class: "KRISHIV_COMPUTE_STOPPED".to_owned(),
    };
    assert_eq!(w.alert_end(&api, id).await?, stopped);

    let w = World::new("stmtapialerterr").await?;
    let api = w.alerts();
    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Failed(failure("DIVIDE_BY_ZERO", "marker-7319")));
    let statement = alert(&w, &api).await?;
    let id = statement.id;
    assert!(!format!("{statement:?}").contains("marker-4410"));
    api.submit(statement);
    let failed = AlertProgress::Failed {
        class: "DIVIDE_BY_ZERO".to_owned(),
    };
    assert_eq!(w.alert_end(&api, id).await?, failed);
    // Nor does the query record take it.
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM query_errors WHERE org_id = $1 AND workspace_id = $2",
    )
    .bind(w.key.org_id)
    .bind(w.key.workspace_id)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(kept, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_alerts_statement_never_submitted_ends_not_run() -> TestResult {
    let w = World::new("stmtapialertnotrun").await?;
    let api = w.alerts();
    let statement = alert(&w, &api).await?;
    let id = statement.id;
    // No member serves: the submit asks for the start and waits for it, past the window.
    api.submit(statement);
    let mut asked = false;
    for _ in 0..500 {
        asked = matches!(desired(&w).await?.as_str(), "queued" | "running");
        if asked {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(asked, "the submit asks for the start");
    starting(&w).await?;
    w.clock.advance(RESUBMIT_WINDOW);
    let not_run = AlertProgress::Failed {
        class: NOT_RUN.to_owned(),
    };
    assert_eq!(w.alert_end(&api, id).await?, not_run);
    assert!(w.engine.script().submitted.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_alerts_statement_is_cancelled_without_a_record_of_a_person() -> TestResult {
    let w = World::new("stmtapialertcancel").await?;
    let api = w.alerts();
    let cancelled = AlertProgress::Failed {
        class: "KRISHIV_STATEMENT_CANCELLED".to_owned(),
    };
    let (org, workspace) = (w.key.org_id, w.key.workspace_id);
    // Before its submit.
    let pending = alert(&w, &api).await?.id;
    api.cancel(org, workspace, pending).await?;
    assert_eq!(w.look(&api, pending).await?, cancelled);

    serving(&w).await?;
    w.engine.script().progress = Some(Progress::Running);
    let statement = alert(&w, &api).await?;
    let id = statement.id;
    api.submit(statement);
    for _ in 0..500 {
        if !w.engine.script().submitted.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // No answer from the member: nothing is known, so the evaluator asks again.
    assert!(api.cancel(org, workspace, id).await.is_err());
    assert_eq!(w.look(&api, id).await?, AlertProgress::Running);
    w.engine.script().cancel = Some(CancelAnswer::Cancelled);
    api.cancel(org, workspace, id).await?;
    assert_eq!(w.look(&api, id).await?, cancelled);
    let calls = w.engine.script().cancelled.len();
    api.cancel(org, workspace, id).await?;
    assert_eq!(
        w.engine.script().cancelled.len(),
        calls,
        "a repeat asks nothing"
    );
    assert_eq!(audit(&w).await?, Vec::<Value>::new());
    Ok(())
}
