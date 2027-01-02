// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The runner of `run_query` and of a view's analysis against a migrated Postgres and a scripted engine: each bound, each refusal, and that every
//! end leaves a closed row, no running operation and no session.

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arrow_array::{Int64Array, RecordBatch};
use arrow_ipc::writer::StreamWriter;
use arrow_schema::{DataType, Field, Schema};
use jiff::Timestamp;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::start::Outside;
use krishiv_platform_computes::statement_api::{
    AgentCall, AgentQuery, CancelAnswer, Column, ENGINE_NOT_READ_ONLY, EngineFailure,
    EngineReattach, McpRefused, McpRows, McpStatement, NoAnswer, Page, PageLimits, PageRead,
    Progress, Queried, READ_ONLY, ReadFor, RefusalRecord, RefusedAgain, RestsOn, ResultTypes,
    RunDecision, StatementAccess, StatementApi, StatementEngine, Submission, Submitted, Target,
    run_read_only,
};
use krishiv_platform_computes::statements::{
    self, HeldOperation, NewStatement, OUTCOME_UNKNOWN, Origin, Owner, RUN_REFUSED, Reattach,
    Sqlstate,
};
use krishiv_platform_engine_client::SessionMode;
use krishiv_platform_engine_client::flight::Named;
use krishiv_platform_engine_client::load::LoadPlan;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::rights_session;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const CLEAR: Outside = Outside {
    plan: false,
    spending_cap: false,
    quota: false,
    org_certificate_issued: true,
    in_operations_workspace: false,
};

/// Long enough for a statement that ends by itself, on a loaded host too.
const AMPLE: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Script {
    /// The submit's answer; `None` is no answer.
    submit: Option<Submitted>,
    /// The submit waits for this before it answers.
    hold: Option<Arc<tokio::sync::Notify>>,
    /// Page reads in order; past the last one a read never answers.
    pages: VecDeque<PageRead>,
    progress: Option<Progress>,
    cancel: Option<CancelAnswer>,
    submitted: Vec<Submission>,
    limits: Vec<PageLimits>,
    cancelled: Vec<Target>,
    released: Vec<Target>,
    /// The answer over Flight SQL; `None` never answers.
    flight: Option<Result<Queried, NoAnswer>>,
    /// The client has no Flight SQL, as `platformd`'s.
    no_flight: bool,
    /// What a Flight SQL read hands over before it answers.
    messages: Vec<Vec<u8>>,
    /// Each Flight SQL call's user, agent, token and text.
    queried: Vec<[String; 4]>,
}

struct Engine(Mutex<Script>);

impl Engine {
    fn script(&self) -> std::sync::MutexGuard<'_, Script> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl StatementEngine for Engine {
    fn agent_query<'a>(
        &'a self,
        _member_id: Uuid,
        _address: &'a str,
        who: Named<'a>,
        sql: &'a str,
        _max_bytes: usize,
        messages: mpsc::Sender<Vec<u8>>,
    ) -> Option<AgentQuery<'a>> {
        if self.script().no_flight {
            return None;
        }
        Some(Box::pin(async move {
            let (answer, sent) = {
                let mut script = self.script();
                script
                    .queried
                    .push([who.user_id, who.actor, who.token_id, sql].map(str::to_owned));
                (script.flight.take(), std::mem::take(&mut script.messages))
            };
            for message in sent {
                if messages.send(message).await.is_err() {
                    break;
                }
            }
            match answer {
                Some(answer) => answer,
                None => std::future::pending().await,
            }
        }))
    }

    fn takes_writes<'a>(&'a self, _: &'a Target) -> BoxFuture<'a, Result<bool, NoAnswer>> {
        Box::pin(async { Ok(false) })
    }

    fn submit<'a>(&'a self, s: &'a Submission) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        Box::pin(async move {
            let (answer, hold) = {
                let mut script = self.script();
                script.submitted.push(s.clone());
                (script.submit.clone(), script.hold.clone())
            };
            if let Some(hold) = hold {
                hold.notified().await;
            }
            answer.ok_or_else(|| NoAnswer("down".into()))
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
        _target: &'a Target,
        _wait: Duration,
    ) -> BoxFuture<'a, Result<Progress, NoAnswer>> {
        Box::pin(async move {
            self.script()
                .progress
                .clone()
                .ok_or_else(|| NoAnswer("down".into()))
        })
    }

    fn page<'a>(
        &'a self,
        _target: &'a Target,
        _cursor: Option<&'a str>,
        _types: Option<&'a ResultTypes>,
        limits: PageLimits,
    ) -> BoxFuture<'a, Result<PageRead, NoAnswer>> {
        Box::pin(async move {
            let next = {
                let mut script = self.script();
                script.limits.push(limits);
                script.pages.pop_front()
            };
            match next {
                Some(page) => Ok(page),
                None => std::future::pending().await,
            }
        })
    }

    fn release<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.script().released.push(target.clone()) })
    }

    fn cancel<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<CancelAnswer, NoAnswer>> {
        Box::pin(async move {
            let mut script = self.script();
            script.cancelled.push(target.clone());
            script.cancel.ok_or_else(|| NoAnswer("down".into()))
        })
    }
}

/// The runner is given a decided statement, so it only asks again, once a member serves: for this.
struct Access {
    decision: Mutex<RunDecision>,
    /// How long it takes to answer.
    slow: Mutex<Duration>,
    /// Who was to record a refusal, for each time it was asked.
    asked: Mutex<Vec<RefusalRecord>>,
    /// The refusals recorded for a caller that did not come: reason and chain.
    recorded: Mutex<Vec<(&'static str, Option<Value>)>>,
    rests: Rests,
}

/// What a request rested on, and whether it still holds: the answer when it ended, and each time it was asked.
#[derive(Default)]
struct Rests {
    ended: Mutex<Option<ErrorCode>>,
    asked: Mutex<Vec<(RestsOn, RefusalRecord)>>,
}

impl Rests {
    fn still(&self, rests: &RestsOn, record: RefusalRecord) -> Option<RefusedAgain> {
        held(&self.asked).push((rests.clone(), record));
        held(&self.ended).map(|code| RefusedAgain {
            answer: ApiError::new(code, "ended"),
            reason: "ended",
            chain: None,
        })
    }
}

fn held<T>(of: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    of.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Access {
    fn now(&self, decision: RunDecision) {
        *held(&self.decision) = decision;
    }
}

impl StatementAccess for Access {
    fn name_key(&self, name: &str) -> String {
        name.to_owned()
    }

    fn run<'a>(
        &'a self,
        _caller: &'a krishiv_platform_api::Caller,
        _recorder: &'a Recorder,
        _workspace_id: Uuid,
        _compute_id: Uuid,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>> {
        Box::pin(async { Err(ApiError::not_found()) })
    }

    fn record_hidden<'a>(
        &'a self,
        _caller: &'a krishiv_platform_api::Caller,
        _recorder: &'a Recorder,
        _workspace_id: Uuid,
        _compute_id: Uuid,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async { Err(ApiError::not_found()) })
    }

    fn run_again<'a>(
        &'a self,
        _owner: &'a Owner,
        _compute_id: Uuid,
        record: RefusalRecord,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>> {
        held(&self.asked).push(record);
        let (decision, slow) = (held(&self.decision).clone(), *held(&self.slow));
        Box::pin(async move {
            tokio::time::sleep(slow).await;
            Ok(decision)
        })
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
        reason: &'static str,
        chain: Option<&'a Value>,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        held(&self.recorded).push((reason, chain.cloned()));
        Box::pin(async { Ok(()) })
    }

    fn outside(&self, _org_id: Uuid) -> BoxFuture<'_, Result<Outside, ApiError>> {
        Box::pin(async { Err(ApiError::not_found()) })
    }
}

/// The call each statement of an agent answers.
fn call() -> AgentCall {
    AgentCall {
        jti: "j1".to_owned(),
        client_id: "cli_1".to_owned(),
        tool: "run_query",
    }
}

struct World {
    db: TestDb,
    key: ComputeKey,
    api: StatementApi,
    engine: Arc<Engine>,
    access: Arc<Access>,
}

/// A row as its end left it.
type Row = (String, Option<String>, Option<Uuid>);

impl World {
    /// A stopped compute and an engine that takes every statement and every cancel.
    async fn new(label: &str) -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let key = compute(&db, label).await?;
        let engine = Arc::new(Engine(Mutex::new(Script {
            submit: Some(Submitted::Accepted {
                engine_handle: Some("h1".to_owned()),
            }),
            cancel: Some(CancelAnswer::Cancelled),
            ..Script::default()
        })));
        let clock = Arc::new(ManualClock::at(Timestamp::from_microsecond(
            Timestamp::now().as_microsecond(),
        )?));
        let access = Arc::new(Access {
            decision: Mutex::new(RunDecision::Allowed { may_write: false }),
            slow: Mutex::default(),
            asked: Mutex::default(),
            recorded: Mutex::default(),
            rests: Rests::default(),
        });
        let mut api = StatementApi::new(db.store.clone(), access.clone(), engine.clone(), clock);
        api.start_poll = Duration::from_millis(20);
        Ok(Self {
            db,
            key,
            api,
            engine,
            access,
        })
    }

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

    /// With a member that takes sessions.
    async fn serving(label: &str, pages: Vec<PageRead>) -> Result<Self, Box<dyn Error>> {
        let w = Self::new(label).await?;
        w.member().await?;
        w.engine.script().pages = pages.into();
        Ok(w)
    }

    /// The compute should run: its start got its slot.
    async fn starting(&self) -> TestResult {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org_id, self.key.workspace_id)
            .await?;
        sqlx::query("UPDATE computes SET desired_state = 'running' WHERE id = $1")
            .bind(self.key.compute_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn member(&self) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::now_v7();
        let mut tx = self
            .db
            .store
            .workspace(self.key.org_id, self.key.workspace_id)
            .await?;
        sqlx::query(
            "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
                                          accepts_new, address) \
             VALUES ($1, $2, $3, $4, 'small', 'running', 'start', true, '127.0.0.1:15003')",
        )
        .bind(self.key.org_id)
        .bind(self.key.workspace_id)
        .bind(id)
        .bind(self.key.compute_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    fn statement(&self, max_rows: u32, max_bytes: u64, time: Duration) -> McpStatement {
        McpStatement {
            org_id: self.key.org_id,
            workspace_id: self.key.workspace_id,
            principal: Uuid::new_v4(),
            read_for: ReadFor::Tool {
                call: call(),
                actor: None,
            },
            compute_id: self.key.compute_id,
            text: "SELECT n FROM t".to_owned(),
            outside: CLEAR,
            max_rows,
            max_bytes,
            time,
        }
    }

    /// A person's agent's `run_query`, which goes over Flight SQL.
    fn agents(&self, max_rows: u32, max_bytes: u64, time: Duration) -> McpStatement {
        McpStatement {
            read_for: ReadFor::Tool {
                call: call(),
                actor: Some("cli_1".to_owned()),
            },
            ..self.statement(max_rows, max_bytes, time)
        }
    }

    async fn run(&self, statement: McpStatement) -> Result<McpRows, McpRefused> {
        run_read_only(&self.api, statement).await
    }

    /// The session the one row names.
    async fn session(&self) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org_id, self.key.workspace_id)
            .await?;
        Ok(
            sqlx::query_scalar("SELECT session_id FROM console_statements WHERE origin = 'mcp'")
                .fetch_one(&mut *tx)
                .await?,
        )
    }

    async fn row(&self) -> Result<Option<Row>, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org_id, self.key.workspace_id)
            .await?;
        Ok(sqlx::query_as(
            "SELECT state, error_class, member_id FROM console_statements WHERE origin IN ('mcp', 'lineage')",
        )
        .fetch_optional(&mut *tx)
        .await?)
    }

    /// Waits until the work behind the answer is done: the one row has ended and, when a statement was submitted,
    /// its session is released.
    async fn closed(&self) -> Result<Row, Box<dyn Error>> {
        for _ in 0..500 {
            let released = {
                let script = self.engine.script();
                script.released.len() == script.submitted.len()
            };
            if released
                && let Some(row) = self.row().await?
                && row.0 != "pending"
                && row.0 != "running"
            {
                return Ok(row);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err(format!("not closed: {:?}", self.row().await?).into())
    }

    /// Waits until the session of the one submitted statement is released, the last step of every end.
    async fn released(&self) -> TestResult {
        for _ in 0..500 {
            if !self.engine.script().released.is_empty() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err("the session was never released".into())
    }

    /// Waits until the engine was asked `count` times for rows.
    async fn reading(&self, count: usize) -> TestResult {
        for _ in 0..500 {
            if self.engine.script().limits.len() >= count {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err("the rows were never asked for".into())
    }

    /// How many rows of calls are still open.
    async fn open_rows(&self) -> Result<i64, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org_id, self.key.workspace_id)
            .await?;
        Ok(sqlx::query_scalar(
            "SELECT count(*) FROM console_statements \
             WHERE origin = 'mcp' AND state IN ('pending', 'running')",
        )
        .fetch_one(&mut *tx)
        .await?)
    }

    fn cancels(&self) -> usize {
        self.engine.script().cancelled.len()
    }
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

fn failure(class: &str) -> EngineFailure {
    EngineFailure {
        class: class.to_owned(),
        sqlstate: Sqlstate::new("42703"),
        start: None,
        stop: None,
        message: "refused".to_owned(),
    }
}

/// Rows `from..to` of one column `n`.
fn page(from: usize, to: usize, next: Option<&str>) -> Page {
    Page {
        columns: vec![Column {
            name: "n".to_owned(),
            type_name: "bigint".to_owned(),
            nullable: true,
        }],
        rows: (from..to).map(|i| vec![json!(i.to_string())]).collect(),
        next_cursor: next.map(str::to_owned),
        oversized_row: false,
        types: None,
        arrow: Vec::new(),
    }
}

fn texts(rows: &McpRows) -> Vec<Option<&str>> {
    rows.rows.iter().flatten().map(Option::as_deref).collect()
}

#[tokio::test]
async fn a_result_is_read_to_its_end_and_its_session_released() -> TestResult {
    let last = Page {
        rows: vec![vec![json!("2")], vec![Value::Null], vec![json!(true)]],
        ..page(0, 0, None)
    };
    let w = World::serving(
        "mcp1",
        vec![PageRead::Page(page(0, 2, Some("c1"))), PageRead::Page(last)],
    )
    .await?;
    let rows = w
        .run(w.statement(10, 1_000, AMPLE))
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(rows.columns, ["n"]);
    assert_eq!(
        texts(&rows),
        [Some("0"), Some("1"), Some("2"), None, Some("true")]
    );
    assert!(!rows.more && !rows.bytes_cut && !rows.timed_out);

    let (state, class, member) = w.closed().await?;
    assert_eq!((state.as_str(), class), ("succeeded", None));
    assert!(member.is_some());
    assert_eq!(w.cancels(), 0, "an ended statement needs no cancel");
    let script = w.engine.script();
    let target = &script.submitted.first().ok_or("not submitted")?.target;
    let released = script.released.first().ok_or("not released")?;
    assert_eq!(
        (released.session_id, released.operation_id),
        (target.session_id, target.operation_id)
    );
    // The second read is asked for what is left of both bounds.
    let asked: Vec<_> = script.limits.iter().map(|l| (l.rows, l.bytes)).collect();
    assert_eq!(asked, [(11, 1_000), (9, 1_000 - 2 * 5)]);
    drop(script);
    Ok(())
}

#[tokio::test]
async fn the_row_cap_cuts_the_result_and_stops_the_statement() -> TestResult {
    let w = World::serving("mcp2", vec![PageRead::Page(page(0, 3, Some("c1")))]).await?;
    let rows = w
        .run(w.statement(2, 1_000, AMPLE))
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(texts(&rows), [Some("0"), Some("1")]);
    assert!(rows.more && !rows.timed_out);
    assert_eq!(w.closed().await?.0, "cancelled");
    assert_eq!(w.cancels(), 1);
    Ok(())
}

#[tokio::test]
async fn a_cut_result_of_a_statement_that_had_ended_is_recorded_as_the_engine_says() -> TestResult {
    for (label, progress, state, class) in [
        (
            "mcp3a",
            Some(Progress::Succeeded { row_count: None }),
            "succeeded",
            None,
        ),
        (
            "mcp3b",
            Some(Progress::Failed(failure("DIVIDE_BY_ZERO"))),
            "failed",
            Some("DIVIDE_BY_ZERO"),
        ),
        ("mcp3c", Some(Progress::Cancelled), "cancelled", None),
        // Neither an answer that says no end nor a missing one is a success.
        (
            "mcp3d",
            Some(Progress::Running),
            "failed",
            Some(OUTCOME_UNKNOWN),
        ),
        ("mcp3e", None, "failed", Some(OUTCOME_UNKNOWN)),
    ] {
        let w = World::serving(label, vec![PageRead::Page(page(0, 2, None))]).await?;
        w.engine.script().cancel = Some(CancelAnswer::AlreadyEnded);
        w.engine.script().progress = progress;
        let rows = w
            .run(w.statement(1, 1_000, AMPLE))
            .await
            .map_err(|e| format!("{label}: {e:?}"))?;
        assert!(rows.more, "{label}");
        let (was, said, _) = w.closed().await?;
        assert_eq!((was.as_str(), said.as_deref()), (state, class), "{label}");
    }
    Ok(())
}

#[tokio::test]
async fn the_byte_cap_keeps_the_rows_before_it() -> TestResult {
    let oversized = Page {
        oversized_row: true,
        ..page(0, 1, Some("c1"))
    };
    for (label, pages, read) in [
        ("mcp4a", vec![PageRead::Page(oversized)], 1),
        (
            "mcp4b",
            vec![
                PageRead::Page(page(0, 2, Some("c1"))),
                PageRead::RowTooLarge { bytes: 900 },
            ],
            2,
        ),
    ] {
        let w = World::serving(label, pages).await?;
        let rows = w
            .run(w.statement(10, 100, AMPLE))
            .await
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(rows.rows.len(), read);
        assert!(rows.bytes_cut && !rows.more && !rows.timed_out);
        assert_eq!(w.closed().await?.0, "cancelled");
    }
    Ok(())
}

#[tokio::test]
async fn the_time_cap_answers_the_rows_read_so_far() -> TestResult {
    let w = World::serving("mcp5", vec![PageRead::Page(page(0, 2, Some("c1")))]).await?;
    let time = Duration::from_secs(2);
    let began = Instant::now();
    let rows = w
        .run(w.statement(10, 1_000, time))
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert!(began.elapsed() >= time);
    assert!(rows.timed_out && !rows.more);
    assert_eq!(texts(&rows), [Some("0"), Some("1")]);
    assert_eq!(w.closed().await?.0, "cancelled");
    assert_eq!(w.cancels(), 1);
    // The engine is told the time that is left, so it answers with what it has.
    assert!(w.engine.script().limits.iter().all(|l| l.wait <= time));
    Ok(())
}

#[tokio::test]
async fn each_refusal_of_the_engine_is_told_apart_and_closes_the_row() -> TestResult {
    for (label, class) in [
        ("mcp6a", ENGINE_NOT_READ_ONLY),
        ("mcp6b", READ_ONLY),
        ("mcp6c", "UNRESOLVED_COLUMN"),
        // An administrator's kill is not the person's cancel.
        ("mcp6d", "KRISHIV_QUERY_KILLED"),
    ] {
        let w = World::serving(label, Vec::new()).await?;
        w.engine.script().submit = Some(Submitted::Refused(failure(class)));
        let refused = w
            .run(w.statement(10, 1_000, AMPLE))
            .await
            .err()
            .ok_or("it ran")?;
        let told = match &refused {
            McpRefused::NotReadOnly => ENGINE_NOT_READ_ONLY,
            McpRefused::NotAllowed(f) if f.class == READ_ONLY => READ_ONLY,
            McpRefused::Engine(f) => f.class.as_str(),
            other => return Err(format!("{class}: {other:?}").into()),
        };
        assert_eq!(told, class);
        let (state, stored, _) = w.closed().await?;
        assert_eq!((state.as_str(), stored.as_deref()), ("failed", Some(class)));
        assert!(
            w.engine.script().limits.is_empty(),
            "no rows were asked for"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_failed_check_keeps_the_class_and_nothing_else_the_engine_said() -> TestResult {
    let quoting = |class: &str| EngineFailure {
        message: "Cannot cast 'alice@example.com' to INT".to_owned(),
        start: Some(7),
        stop: Some(9),
        ..failure(class)
    };
    // Refused at the submit, while the result is read, found only by the closing steps, and an ordinary read.
    for (label, check) in [
        ("chk1", true),
        ("chk2", true),
        ("chk3", true),
        ("chk4", false),
    ] {
        let class = "CAST_INVALID_INPUT";
        // `chk3` reads no more than one row of a result that had already failed.
        let pages = if label == "chk3" {
            vec![PageRead::Page(page(0, 2, None))]
        } else {
            vec![
                PageRead::Page(page(0, 2, Some("c1"))),
                PageRead::Ended(class.to_owned()),
            ]
        };
        let w = World::serving(label, pages).await?;
        match label {
            "chk2" => w.engine.script().progress = Some(Progress::Failed(quoting(class))),
            "chk3" => {
                let mut script = w.engine.script();
                script.cancel = Some(CancelAnswer::AlreadyEnded);
                script.progress = Some(Progress::Failed(quoting(class)));
            }
            _ => w.engine.script().submit = Some(Submitted::Refused(quoting(class))),
        }
        let max_rows = if label == "chk3" { 1 } else { 10 };
        let mut statement = w.statement(max_rows, 1_000, AMPLE);
        if check {
            statement.read_for = ReadFor::Check;
            // A check starts no compute, so this one is already asked to run.
            let mut tx =
                w.db.store
                    .workspace(w.key.org_id, w.key.workspace_id)
                    .await?;
            sqlx::query(
                "UPDATE computes SET desired_state = 'running' \
                 WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            )
            .bind(w.key.org_id)
            .bind(w.key.workspace_id)
            .bind(w.key.compute_id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        match w.run(statement).await {
            Err(McpRefused::Engine(told)) => {
                assert_eq!(told.message.is_empty(), check, "{label}");
                assert_eq!(told.sqlstate.is_none(), check, "{label}");
            }
            answer => assert!(label == "chk3" && answer.is_ok(), "{label}: {answer:?}"),
        }
        for _ in 0..500 {
            if !w.engine.script().released.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut tx =
            w.db.store
                .workspace(w.key.org_id, w.key.workspace_id)
                .await?;
        let (stored_class, error): (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT error_class, error::text FROM console_statements \
                 WHERE org_id = $1 AND workspace_id = $2",
        )
        .bind(w.key.org_id)
        .bind(w.key.workspace_id)
        .fetch_one(&mut *tx)
        .await?;
        assert_eq!(stored_class.as_deref(), Some(class), "{label}");
        assert_eq!(error.is_none(), check, "{label}: {error:?}");
        // Nor does the query record take a check's message.
        let kept: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM query_errors WHERE org_id = $1 AND workspace_id = $2",
        )
        .bind(w.key.org_id)
        .bind(w.key.workspace_id)
        .fetch_one(&mut *tx)
        .await?;
        assert_eq!(kept == 0, check, "{label}: {kept}");
        let (id, principal): (Uuid, Uuid) = sqlx::query_as(
            "SELECT id, owner_principal FROM console_statements \
             WHERE org_id = $1 AND workspace_id = $2",
        )
        .bind(w.key.org_id)
        .bind(w.key.workspace_id)
        .fetch_one(&mut *tx)
        .await?;
        let owner = Owner {
            org_id: w.key.org_id,
            workspace_id: w.key.workspace_id,
            principal,
        };
        let row = statements::get(&w.db.store, &owner, id).await?;
        assert!(row.is_some(), "{label}: the row reads back");
    }
    Ok(())
}

#[tokio::test]
async fn a_statement_that_fails_while_it_is_read_answers_its_own_failure() -> TestResult {
    let w = World::serving(
        "mcp7",
        vec![
            PageRead::Page(page(0, 2, Some("c1"))),
            PageRead::Ended("DIVIDE_BY_ZERO".to_owned()),
        ],
    )
    .await?;
    w.engine.script().progress = Some(Progress::Failed(failure("DIVIDE_BY_ZERO")));
    let refused = w.run(w.statement(10, 1_000, AMPLE)).await;
    assert!(
        matches!(&refused, Err(McpRefused::Engine(f)) if f.class == "DIVIDE_BY_ZERO"),
        "{refused:?}"
    );
    let (state, class, _) = w.closed().await?;
    assert_eq!(
        (state.as_str(), class.as_deref()),
        ("failed", Some("DIVIDE_BY_ZERO"))
    );
    Ok(())
}

#[tokio::test]
async fn a_statement_cancelled_while_it_is_read_is_recorded_as_cancelled() -> TestResult {
    let w = World::serving(
        "mcp7c",
        vec![
            PageRead::Page(page(0, 2, Some("c1"))),
            PageRead::Ended("OPERATION_CANCELED".to_owned()),
        ],
    )
    .await?;
    w.engine.script().progress = Some(Progress::Cancelled);
    let refused = w.run(w.statement(10, 1_000, AMPLE)).await;
    assert!(
        matches!(&refused, Err(McpRefused::Engine(f)) if f.class == "OPERATION_CANCELED"),
        "{refused:?}"
    );
    let (state, class, _) = w.closed().await?;
    assert_eq!((state.as_str(), class.as_deref()), ("cancelled", None));
    Ok(())
}

#[tokio::test]
async fn a_statement_cancelled_while_it_is_submitted_is_recorded_as_cancelled() -> TestResult {
    let w = World::serving("mcp7d", Vec::new()).await?;
    w.engine.script().submit = Some(Submitted::Refused(failure("OPERATION_CANCELED")));
    let refused = w.run(w.statement(10, 1_000, AMPLE)).await;
    assert!(
        matches!(&refused, Err(McpRefused::Engine(f)) if f.class == "OPERATION_CANCELED"),
        "{refused:?}"
    );
    let (state, class, _) = w.closed().await?;
    assert_eq!((state.as_str(), class.as_deref()), ("cancelled", None));
    Ok(())
}

#[tokio::test]
async fn no_answer_to_the_submit_is_an_unknown_outcome_and_is_cancelled() -> TestResult {
    let w = World::serving("mcp8", Vec::new()).await?;
    w.engine.script().submit = None;
    let refused = w.run(w.statement(10, 1_000, AMPLE)).await;
    assert!(
        matches!(refused, Err(McpRefused::NoAnswer(_))),
        "{refused:?}"
    );
    let (state, class, _) = w.closed().await?;
    assert_eq!(
        (state.as_str(), class.as_deref()),
        ("failed", Some(OUTCOME_UNKNOWN))
    );
    assert_eq!(w.cancels(), 1, "it may have reached the engine");
    Ok(())
}

#[tokio::test]
async fn a_client_that_hangs_up_stops_its_statement() -> TestResult {
    let w = World::serving("mcp9", Vec::new()).await?;
    tokio::select! {
        answered = w.run(w.statement(10, 1_000, Duration::from_mins(5))) => {
            return Err(format!("answered: {answered:?}").into());
        }
        reading = w.reading(1) => reading?,
    }
    // The call is dropped here; its time is far from over.
    assert_eq!(w.closed().await?.0, "cancelled");
    assert_eq!(w.cancels(), 1);
    Ok(())
}

#[tokio::test]
async fn a_submit_slower_than_the_time_is_followed_to_its_end_and_cleaned_up() -> TestResult {
    let w = World::serving("mcp10", Vec::new()).await?;
    let hold = Arc::new(tokio::sync::Notify::new());
    w.engine.script().hold = Some(hold.clone());
    let rows = w
        .run(w.statement(10, 1_000, Duration::from_secs(2)))
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert!(rows.timed_out && rows.rows.is_empty());
    assert_eq!(w.engine.script().submitted.len(), 1);
    // The engine has no session to free before its submit is over, and the row does not say that it ended.
    assert!(w.engine.script().released.is_empty());
    assert_eq!(w.row().await?.ok_or("no row")?.0, "pending");
    hold.notify_one();
    assert_eq!(w.closed().await?.0, "cancelled");
    assert_eq!(w.cancels(), 1);
    assert!(w.engine.script().limits.is_empty());
    Ok(())
}

/// The statement may still run, so the row says nothing else: the housekeeping finds it open, and stops it.
#[tokio::test]
async fn a_cancel_without_an_answer_leaves_the_row_open() -> TestResult {
    // Stopped while its rows were read, and stopped before its submit was over.
    for (label, slow_submit, open) in [("mcp14", false, "running"), ("mcp15", true, "pending")] {
        let w = World::serving(label, Vec::new()).await?;
        let hold = Arc::new(tokio::sync::Notify::new());
        {
            let mut script = w.engine.script();
            script.cancel = None;
            script.hold = slow_submit.then(|| hold.clone());
        }
        let rows = w
            .run(w.statement(10, 1_000, Duration::from_secs(2)))
            .await
            .map_err(|e| format!("{label}: {e:?}"))?;
        assert!(rows.timed_out, "{label}");
        hold.notify_one();
        w.released().await?;
        assert_eq!(w.cancels(), 1, "{label}");
        let (state, class, member) = w.row().await?.ok_or("no row")?;
        assert_eq!((state.as_str(), class), (open, None), "{label}");
        assert!(member.is_some(), "{label}");
    }
    Ok(())
}

#[tokio::test]
async fn a_start_slower_than_the_time_never_submits_the_statement() -> TestResult {
    let w = World::new("mcp11").await?;
    let refused = w
        .run(w.statement(10, 1_000, Duration::from_millis(300)))
        .await;
    assert!(matches!(refused, Err(McpRefused::Starting)), "{refused:?}");
    let (state, _, member) = w.closed().await?;
    assert_eq!((state.as_str(), member), ("not_started", None));

    // The start goes on, and the compute that comes up gets nothing.
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    let (desired, cause): (String, Option<String>) = sqlx::query_as(
        "SELECT c.desired_state, k.start_cause FROM computes c \
         JOIN compute_claims k ON (k.org_id, k.workspace_id, k.compute_id) = (c.org_id, c.workspace_id, c.id) \
         WHERE c.id = $1",
    )
    .bind(w.key.compute_id)
    .fetch_one(&mut *tx)
    .await?;
    drop(tx);
    // The start waits for its slot in the queue: it is asked (the cause is the statement) and the pass admits it.
    assert_eq!(
        (desired.as_str(), cause.as_deref()),
        ("stopped", Some("statement"))
    );
    w.member().await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(w.engine.script().submitted.is_empty());
    Ok(())
}

/// The statement of an agent goes as every other where the client has no Flight SQL: in a session with the mark of the
/// person's rights, which is what makes the engine ask the catalog again once they change.
#[tokio::test]
async fn an_agents_statement_without_flight_sql_carries_the_persons_rights() -> TestResult {
    let w = World::serving("mcpf20", vec![PageRead::Page(page(0, 2, None))]).await?;
    w.engine.script().no_flight = true;
    let rows = w
        .run(w.agents(10, 1_000, AMPLE))
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(rows.rows.len(), 2);
    assert_eq!(w.closed().await?.0, "succeeded");
    let script = w.engine.script();
    assert!(script.queried.is_empty());
    let targets: Vec<_> = script.submitted.iter().map(|s| &s.target).collect();
    assert_eq!(targets.len(), 1);
    assert!(rights_session::mark(targets[0].session_id).is_some());
    assert_eq!(targets[0].mode, SessionMode::Read);
    Ok(())
}

/// Runs `statement` on a stopped compute; once its row is there, `meanwhile` happens and then a member serves.
async fn after_a_wait(
    w: &World,
    statement: McpStatement,
    meanwhile: impl Future<Output = TestResult>,
) -> Result<Result<McpRows, McpRefused>, Box<dyn Error>> {
    let serve = async {
        for _ in 0..500 {
            if w.row().await?.is_some() {
                meanwhile.await?;
                w.starting().await?;
                w.member().await?;
                return Ok::<_, Box<dyn Error>>(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err("no row".into())
    };
    let (answered, served) = tokio::join!(w.run(statement), serve);
    served?;
    Ok(answered)
}

/// What the person may do is read again once a member serves: a statement that may not run any more is sent to nobody.
#[tokio::test]
async fn a_statement_that_may_not_run_any_more_when_the_compute_serves_did_not_run() -> TestResult {
    for (label, decision, code) in [
        (
            "mcp20",
            RunDecision::Denied { chain: json!([]) },
            ErrorCode::PermissionDenied,
        ),
        ("mcp21", RunDecision::Hidden, ErrorCode::NotFound),
    ] {
        let w = World::new(label).await?;
        let taken = async {
            w.access.now(decision);
            Ok(())
        };
        let answered = after_a_wait(&w, w.agents(10, 1_000, AMPLE), taken).await?;
        let Err(McpRefused::Api(refused)) = answered else {
            return Err(format!("{label}: {answered:?}").into());
        };
        assert_eq!(refused.code(), code, "{label}");
        let (state, class, member) = w.closed().await?;
        assert_eq!(
            (state.as_str(), class.as_deref(), member),
            ("failed", Some(RUN_REFUSED), None),
            "{label}"
        );
        let script = w.engine.script();
        assert!(script.submitted.is_empty() && script.queried.is_empty());
        // The tool call's own record says so, so the decision writes none.
        assert_eq!(*held(&w.access.asked), [RefusalRecord::Caller], "{label}");
        assert!(held(&w.access.recorded).is_empty(), "{label}");
    }
    Ok(())
}

/// The agent's token and the workspace's agent settings are read again too: a call they end is sent to nobody, one they
/// still allow runs.
#[tokio::test]
async fn an_agents_call_that_ended_while_the_compute_started_did_not_run() -> TestResult {
    let named = RestsOn {
        agent: Some(call()),
        ..RestsOn::default()
    };
    for (label, ended) in [("mcp27", Some(ErrorCode::NotFound)), ("mcp28", None)] {
        let w = World::new(label).await?;
        let meanwhile = async {
            *held(&w.access.rests.ended) = ended;
            Ok(())
        };
        let answered = after_a_wait(&w, w.agents(10, 1_000, AMPLE), meanwhile).await?;
        assert_eq!(
            *held(&w.access.rests.asked),
            [(named.clone(), RefusalRecord::Caller)],
            "{label}"
        );
        let Some(code) = ended else {
            assert!(!w.engine.script().queried.is_empty(), "{answered:?}");
            continue;
        };
        let Err(McpRefused::Api(refused)) = answered else {
            return Err(format!("{label}: {answered:?}").into());
        };
        assert_eq!(refused.code(), code);
        let (state, class, member) = w.closed().await?;
        assert_eq!(
            (state.as_str(), class.as_deref(), member),
            ("failed", Some(RUN_REFUSED), None)
        );
        let script = w.engine.script();
        assert!(script.submitted.is_empty() && script.queried.is_empty());
    }
    Ok(())
}

/// A client that hung up before it had its refusal: the call's record says cancelled, so the refusal is recorded as it
/// was decided, though the right is back by then. The client goes while the rights are read, or with the refusal sent
/// and not read.
#[tokio::test]
async fn a_refusal_that_no_client_received_is_recorded_as_it_was_decided() -> TestResult {
    let chain = json!([{"missing": "RUN"}]);
    let denied = RunDecision::Denied {
        chain: chain.clone(),
    };
    for (label, sent, decision, reason, chain) in [
        ("mcp26", false, denied, "permission_denied", Some(chain)),
        ("mcp29", true, RunDecision::Hidden, "hidden_object", None),
    ] {
        let w = World::serving(label, Vec::new()).await?;
        w.access.now(decision);
        *held(&w.access.slow) = Duration::from_millis(500);
        let asked = async {
            while held(&w.access.asked).is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let mut call = Box::pin(w.run(w.statement(10, 1_000, AMPLE)));
        tokio::select! {
            answered = &mut call => {
                return Err(format!("{label}: answered: {answered:?}").into());
            }
            () = asked => {}
        }
        w.access.now(RunDecision::Allowed { may_write: false });
        if sent {
            // The call is there and not polled: the answer waits in its channel.
            w.closed().await?;
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(held(&w.access.recorded).is_empty(), "{label}");
        }
        drop(call);
        let recorded = async {
            while held(&w.access.recorded).is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(AMPLE, recorded).await?;
        let (state, class, member) = w.closed().await?;
        assert_eq!(
            (state.as_str(), class.as_deref(), member),
            ("failed", Some(RUN_REFUSED), None),
            "{label}"
        );
        assert_eq!(*held(&w.access.recorded), [(reason, chain)], "{label}");
        assert_eq!(*held(&w.access.asked), [RefusalRecord::Caller], "{label}");
        let script = w.engine.script();
        assert!(script.submitted.is_empty() && script.queried.is_empty());
    }
    Ok(())
}

/// The time that runs out, or the client that hangs up, while the rights are read again: nothing is sent.
#[tokio::test]
async fn a_statement_that_is_over_when_its_rights_are_read_did_not_run() -> TestResult {
    let w = World::serving("mcp24", Vec::new()).await?;
    *held(&w.access.slow) = Duration::from_millis(2_500);
    let refused = w.run(w.statement(10, 1_000, Duration::from_secs(2))).await;
    assert!(matches!(refused, Err(McpRefused::Starting)), "{refused:?}");
    let (state, _, member) = w.closed().await?;
    assert_eq!((state.as_str(), member), ("not_started", None));

    let gone = World::serving("mcp25", Vec::new()).await?;
    *held(&gone.access.slow) = Duration::from_millis(500);
    let asked = async {
        while held(&gone.access.asked).is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        answered = gone.run(gone.statement(10, 1_000, AMPLE)) => {
            return Err(format!("answered: {answered:?}").into());
        }
        () = asked => {}
    }
    let (state, _, member) = gone.closed().await?;
    assert_eq!((state.as_str(), member), ("not_started", None));

    for w in [w, gone] {
        assert_eq!(held(&w.access.asked).len(), 1, "the renewal was reached");
        let script = w.engine.script();
        assert!(script.submitted.is_empty() && script.queried.is_empty());
    }
    Ok(())
}

/// The same while the member is recorded: that write can wait for the row past the statement's time.
#[tokio::test]
async fn a_statement_that_is_over_when_its_member_is_recorded_did_not_run() -> TestResult {
    for (label, time, hangs_up) in [
        ("mcp41", Duration::from_secs(5), false),
        ("mcp42", AMPLE, true),
    ] {
        let w = World::serving(label, Vec::new()).await?;
        *held(&w.access.slow) = Duration::from_secs(2);
        let locked = async {
            while held(&w.access.asked).is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let mut admin = w.db.connect_admin().await?;
            sqlx::raw_sql("BEGIN; SELECT 1 FROM console_statements FOR UPDATE")
                .execute(&mut admin)
                .await?;
            // The renewal has answered by then, and the time of the first case is up.
            let held_for = if hangs_up { 3_000 } else { 5_500 };
            tokio::time::sleep(Duration::from_millis(held_for)).await;
            Ok::<_, Box<dyn Error>>(admin)
        };
        let commit = async |mut admin: sqlx::PgConnection| {
            sqlx::raw_sql("COMMIT").execute(&mut admin).await?;
            Ok::<_, Box<dyn Error>>(())
        };
        let running = w.run(w.statement(10, 1_000, time));
        if hangs_up {
            let admin = tokio::select! {
                answered = running => {
                    return Err(format!("{label} answered: {answered:?}").into());
                }
                admin = locked => admin?,
            };
            commit(admin).await?;
        } else {
            let (refused, released) = tokio::join!(running, async { commit(locked.await?).await });
            released?;
            assert!(matches!(refused, Err(McpRefused::Starting)), "{refused:?}");
        }
        let (state, _, member) = w.closed().await?;
        assert_eq!(state, "not_started", "{label}");
        assert!(member.is_some(), "{label}: the write was reached");
        let script = w.engine.script();
        assert!(script.submitted.is_empty() && script.queried.is_empty());
    }
    Ok(())
}

/// A right that changed during the wait gives the session another mark than the row was written with.
#[tokio::test]
async fn a_statement_that_waited_is_submitted_with_the_rights_of_that_time() -> TestResult {
    for (label, change) in [("mcp22", false), ("mcp23", true)] {
        let w = World::new(label).await?;
        w.engine.script().pages = vec![PageRead::Page(page(0, 1, None))].into();
        let first = Mutex::new(Uuid::nil());
        let meanwhile = async {
            let session = w.session().await?;
            *first
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = session;
            if change {
                w.rights_change().await?;
            }
            Ok(())
        };
        let statement = w.statement(10, 1_000, AMPLE);
        after_a_wait(&w, statement, meanwhile)
            .await?
            .map_err(|e| format!("{label}: {e:?}"))?;
        w.closed().await?;
        let before = *first
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stored = w.session().await?;
        let script = w.engine.script();
        let sent: Vec<_> = script
            .submitted
            .iter()
            .map(|s| s.target.session_id)
            .collect();
        assert_eq!(sent, [stored], "{label}");
        let marks = [before, stored].map(rights_session::mark);
        assert!(marks.iter().all(Option::is_some), "{label}");
        assert_eq!(marks[0] != marks[1], change, "{label}");
    }
    Ok(())
}

#[tokio::test]
async fn a_client_that_hangs_up_during_the_start_leaves_nothing_to_run() -> TestResult {
    let w = World::new("mcp12").await?;
    let pending = async {
        for _ in 0..500 {
            if w.row().await?.is_some() {
                return Ok::<_, Box<dyn Error>>(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err("no row".into())
    };
    tokio::select! {
        answered = w.run(w.statement(10, 1_000, Duration::from_mins(5))) => {
            return Err(format!("answered: {answered:?}").into());
        }
        pending = pending => pending?,
    }
    assert_eq!(w.closed().await?.0, "not_started");
    w.member().await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(w.engine.script().submitted.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_start_gates_refusal_ends_the_row_and_runs_nothing() -> TestResult {
    let w = World::new("mcp13").await?;
    let mut statement = w.statement(10, 1_000, AMPLE);
    statement.outside.spending_cap = true;
    let refused = w.run(statement).await;
    assert!(matches!(refused, Err(McpRefused::Api(_))), "{refused:?}");
    let (state, class, member) = w.closed().await?;
    assert_eq!((state.as_str(), member), ("failed", None));
    assert!(class.is_some());
    assert!(w.engine.script().submitted.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_principal_has_four_calls_at_once_and_the_next_one_runs_nothing() -> TestResult {
    const LONG: Duration = Duration::from_mins(5);
    let w = World::serving("mcp14", Vec::new()).await?;
    let mine = w.statement(10, 1_000, LONG);
    let four = async {
        tokio::join!(
            w.run(mine.clone()),
            w.run(mine.clone()),
            w.run(mine.clone()),
            w.run(mine.clone()),
        )
    };
    let checks = async {
        w.reading(4).await?;
        let refused = match w.run(mine.clone()).await {
            Err(McpRefused::Api(refused)) => refused,
            other => return Err(format!("the fifth call: {other:?}").into()),
        };
        assert_eq!(refused.status(), 429);
        assert_eq!(refused.class(), Some("KRISHIV_AGENT_LIMIT_EXCEEDED"));
        assert_eq!(w.engine.script().submitted.len(), 4);
        assert_eq!(w.open_rows().await?, 4);

        // The limit is each principal's own.
        tokio::select! {
            answered = w.run(w.statement(10, 1_000, LONG)) => {
                Err(format!("another principal's call: {answered:?}").into())
            }
            reading = w.reading(5) => reading,
        }
    };
    tokio::select! {
        answered = four => return Err(format!("answered: {answered:?}").into()),
        checked = checks => checked?,
    }

    // All of them hung up: once their rows are closed, the principal may call again.
    for _ in 0..500 {
        if w.open_rows().await? == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(w.open_rows().await?, 0);
    tokio::select! {
        answered = w.run(mine.clone()) => Err(format!("answered: {answered:?}").into()),
        reading = w.reading(6) => reading,
    }
}

/// An analysis of a view in `Main`.`Sales`.
fn analysis(w: &World) -> McpStatement {
    McpStatement {
        read_for: ReadFor::Lineage {
            catalog: "Main".to_owned(),
            schema: "Sales".to_owned(),
        },
        ..w.statement(1, 1 << 20, AMPLE)
    }
}

/// What a person asked of the compute.
async fn asked(w: &World) -> Result<String, Box<dyn Error>> {
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    Ok(
        sqlx::query_scalar("SELECT desired_state FROM computes WHERE id = $1")
            .bind(w.key.compute_id)
            .fetch_one(&mut *tx)
            .await?,
    )
}

#[tokio::test]
async fn an_analysis_never_starts_a_compute() -> TestResult {
    let w = World::new("lineagestop").await?;
    let refused = w.run(analysis(&w)).await;
    assert!(
        matches!(refused, Err(McpRefused::NotServing)),
        "{refused:?}"
    );
    assert_eq!(asked(&w).await?, "stopped");
    assert_eq!(
        w.closed().await?,
        ("not_started".to_owned(), None, None),
        "the row is not left open"
    );
    assert!(w.engine.script().submitted.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_analysis_runs_on_a_serving_compute_in_the_views_schema() -> TestResult {
    let w = World::serving("lineagerun", vec![PageRead::Page(page(0, 1, None))]).await?;
    let mut tx =
        w.db.store
            .workspace(w.key.org_id, w.key.workspace_id)
            .await?;
    sqlx::query("UPDATE computes SET desired_state = 'running' WHERE id = $1")
        .bind(w.key.compute_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let statement = analysis(&w);
    let owner = statement.principal;
    let rows = w.run(statement).await.map_err(|e| format!("{e:?}"))?;
    assert_eq!(rows.rows.len(), 1);
    assert_eq!(w.closed().await?.0, "succeeded");
    let script = w.engine.script();
    let [submitted] = script.submitted.as_slice() else {
        return Err("one submit".into());
    };
    assert_eq!(submitted.catalog.as_deref(), Some("Main"));
    assert_eq!(submitted.schema.as_deref(), Some("Sales"));
    assert_eq!(submitted.target.principal, owner);
    Ok(())
}

/// One column `n` holding `0..rows` for each of `batches`, as the messages of the engine's stream.
fn messages(batches: &[i64]) -> Result<Vec<Vec<u8>>, Box<dyn Error>> {
    let schema = Arc::new(Schema::new(vec![Field::new("n", DataType::Int64, true)]));
    let mut writer = StreamWriter::try_new(Vec::new(), &schema)?;
    let mut messages = vec![writer.get_ref().clone()];
    for rows in batches {
        let sent = writer.get_ref().len();
        let column = Int64Array::from((0..*rows).collect::<Vec<_>>());
        writer.write(&RecordBatch::try_new(
            schema.clone(),
            vec![Arc::new(column)],
        )?)?;
        messages.push(writer.get_ref()[sent..].to_vec());
    }
    Ok(messages)
}

#[tokio::test]
async fn a_persons_agent_reads_over_flight_sql_within_the_bounds() -> TestResult {
    for (label, max_rows, max_bytes, cut, read, more, bytes_cut) in [
        ("mcpf1", 10, 1_000, false, 3, false, false),
        ("mcpf2", 2, 1_000, false, 2, true, false),
        ("mcpf3", 10, 2 * 5, false, 2, false, true),
        ("mcpf4", 10, 1_000, true, 3, false, true),
    ] {
        let w = World::serving(label, Vec::new()).await?;
        {
            let mut script = w.engine.script();
            script.messages = messages(&[2, 1])?;
            script.flight = Some(Ok(Queried::Rows { cut }));
        }
        let statement = w.agents(max_rows, max_bytes, AMPLE);
        let user = statement.principal.to_string();
        let rows = w.run(statement).await.map_err(|e| format!("{e:?}"))?;
        assert_eq!(rows.columns, ["n"]);
        assert_eq!(rows.rows.len(), read, "{label}");
        assert_eq!((rows.more, rows.bytes_cut), (more, bytes_cut), "{label}");
        assert!(!rows.timed_out);

        let (state, class, member) = w.closed().await?;
        assert_eq!((state.as_str(), class), ("succeeded", None));
        assert!(member.is_some());
        let script = w.engine.script();
        assert_eq!(script.queried, [[&user, "cli_1", "j1", "SELECT n FROM t"]]);
        assert!(script.submitted.is_empty() && script.cancelled.is_empty());
    }
    Ok(())
}

/// The engine sends some rows and then nothing more.
#[tokio::test]
async fn a_flight_sql_read_that_stalls_keeps_the_rows_it_has() -> TestResult {
    for (label, max_rows, time, more, timed_out, ended) in [
        // The rows asked for are there: the answer waits for nothing else.
        ("mcpf9", 2, AMPLE, true, false, "succeeded"),
        (
            "mcpf10",
            10,
            Duration::from_secs(2),
            false,
            true,
            "cancelled",
        ),
    ] {
        let w = World::serving(label, Vec::new()).await?;
        w.engine.script().messages = messages(&[2, 2])?;
        let started = Instant::now();
        let rows = w
            .run(w.agents(max_rows, 1_000, time))
            .await
            .map_err(|e| format!("{e:?}"))?;
        assert!(started.elapsed() < AMPLE, "{label}");
        assert_eq!(
            u32::try_from(rows.rows.len()).ok(),
            Some(max_rows.min(4)),
            "{label}"
        );
        assert_eq!((rows.more, rows.timed_out), (more, timed_out), "{label}");
        let (state, class, _) = w.closed().await?;
        assert_eq!((state.as_str(), class), (ended, None), "{label}");
    }
    Ok(())
}

#[tokio::test]
async fn each_end_of_a_flight_sql_read_closes_its_row() -> TestResult {
    for (label, answer, ended) in [
        (
            "mcpf5",
            Some(Ok(Queried::Refused(failure("UNRESOLVED_COLUMN")))),
            ("failed", Some("UNRESOLVED_COLUMN")),
        ),
        (
            "mcpf6",
            Some(Err(NoAnswer("down".into()))),
            ("failed", Some(OUTCOME_UNKNOWN)),
        ),
        ("mcpf7", Some(Ok(Queried::TooLarge)), ("cancelled", None)),
        // No answer at all: the call's time ends it.
        ("mcpf8", None, ("cancelled", None)),
    ] {
        let w = World::serving(label, Vec::new()).await?;
        let silent = answer.is_none();
        w.engine.script().flight = answer;
        let time = if silent {
            Duration::from_secs(2)
        } else {
            AMPLE
        };
        match w.run(w.agents(10, 1_000, time)).await {
            Ok(rows) => {
                assert_eq!(
                    (rows.timed_out, rows.bytes_cut),
                    (silent, !silent),
                    "{label}"
                );
                assert!(rows.rows.is_empty());
            }
            Err(McpRefused::Engine(f)) => assert_eq!(Some(f.class.as_str()), ended.1),
            Err(McpRefused::NoAnswer(_)) => assert_eq!(label, "mcpf6"),
            Err(other) => return Err(format!("{label}: {other:?}").into()),
        }
        let (state, class, _) = w.closed().await?;
        assert_eq!((state.as_str(), class.as_deref()), ended, "{label}");
    }
    Ok(())
}

#[tokio::test]
async fn a_failure_the_housekeeping_reads_first_keeps_the_engines_message() -> TestResult {
    let w = World::new("mcp9h").await?;
    let member = w.member().await?;
    w.engine.script().progress = Some(Progress::Failed(failure("DIVIDE_BY_ZERO")));
    let owner = Owner {
        org_id: w.key.org_id,
        workspace_id: w.key.workspace_id,
        principal: Uuid::new_v4(),
    };
    let follower = EngineReattach::new(w.engine.clone(), w.db.store.clone());
    let now = Timestamp::from_microsecond(Timestamp::now().as_microsecond())?;
    for (key, reattaches) in [("followed", false), ("reattached", true)] {
        let new = NewStatement {
            id: Uuid::now_v7(),
            origin: Origin::Console,
            compute_id: w.key.compute_id,
            session_id: Uuid::new_v4(),
            operation_id: Uuid::new_v4(),
            idempotency_key: key.to_owned(),
            request_hash: [1; 32],
            query_tag: None,
            may_write: false,
            created_at: now,
        };
        statements::insert(&w.db.store, &owner, &new).await?;
        statements::submitting(
            &w.db.store,
            &owner,
            new.id,
            member,
            new.session_id,
            SessionMode::Read,
            now,
        )
        .await?;
        let held = HeldOperation {
            org_id: owner.org_id,
            workspace_id: owner.workspace_id,
            id: new.id,
            one_call: false,
            compute_id: new.compute_id,
            member_id: Some(member),
            address: Some("127.0.0.1:15003".to_owned()),
            act_as_statement: false,
            created_at: now,
            owner_principal: owner.principal,
            session_id: new.session_id,
            operation_id: new.operation_id,
            mode: SessionMode::Read,
            engine_handle: None,
        };
        if reattaches {
            follower.reattach(&held).await;
        } else {
            follower.follow(&held).await;
        }
        let mut tx =
            w.db.store
                .workspace(owner.org_id, owner.workspace_id)
                .await?;
        let message: String =
            sqlx::query_scalar("SELECT error_message FROM query_errors WHERE query_id = $1")
                .bind(new.operation_id.to_string())
                .fetch_one(&mut *tx)
                .await?;
        assert_eq!(message, "refused", "{key}");
    }
    Ok(())
}
