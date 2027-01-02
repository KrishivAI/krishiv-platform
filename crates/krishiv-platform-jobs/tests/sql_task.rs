// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The SQL task on a real Postgres with an engine in memory (
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`): the order of ids, calls and commits, take-overs, a lost session, cancels,
//! the timeout, the lease that cannot be renewed, and the live rows of the statements' queries.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use krishiv_platform_api::task_session::{
    Captured, CapturedColumn, EngineAnswer, EngineSession, OpenAnswer, SessionFuture, TaskSession,
    TaskSessions, TaskStatement,
};
use krishiv_platform_jobs::dispatch::Claim;
use krishiv_platform_jobs::executor::Executor;
use krishiv_platform_jobs::loops::TaskRunner as _;
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_jobs::reaper::{Gone, Reaper, Taken};
use krishiv_platform_jobs::sql_task::{Left, SqlRunner, SqlTask, Timing};
use krishiv_platform_jobs::sweeper::Sweeper;
use krishiv_platform_jobs::task_log::{Chunk, LogFuture, LogKey, LogStore, LogStoreError, Wrote};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId as _, ServicePrincipalId};
use serde_json::{Value, json};
use uuid::Uuid;

mod common;
#[expect(dead_code, reason = "helpers shared by the test binaries")]
#[path = "common/logs.rs"]
mod logs;
#[path = "common/run.rs"]
mod run;

use common::{TestResult, Workspace, assert_counted, exec, texts, uncounted};
use logs::MemoryLogs;
use run::{ATTEMPTS, RUN, RUN_EVENTS, after, claim, claim_one, executor, failure, run, sql};

const OTHER: Uuid = Uuid::from_u128(2);
const STATEMENTS: &str = "SELECT concat_ws(' ', detail->>'statement_index', detail->>'state', detail->>'error_class') \
                          FROM job_run_events WHERE kind = 'task_attempt.statement' ORDER BY seq";
const CLOSED: &str = "SELECT (session_closed_at IS NOT NULL)::text FROM task_attempts WHERE attempt = 1 ORDER BY task_key";

/// The text of a statement picks what the engine does: `HANG` runs until it is closed, `FAIL`, `FORGET` (ran, its end is
/// not known) and `RESTART` (the engine loses its sessions); anything else succeeds.
#[derive(Default)]
struct Engine {
    open: HashSet<Uuid>,
    closed: HashSet<Uuid>,
    /// What each query id answered.
    ran: HashMap<String, EngineAnswer>,
    /// Every call, in order.
    calls: Vec<String>,
    /// The next calls that get no answer.
    silent: u32,
    /// Statements that run and whose answer is lost.
    silent_runs: u32,
    sessions: Vec<TaskSession>,
    never_closes: bool,
    cancel_hangs: bool,
    /// The statements whose result was asked for.
    captured: Vec<String>,
}

#[derive(Default)]
struct Fake(Mutex<Engine>);

impl Fake {
    fn lock(&self) -> MutexGuard<'_, Engine> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn calls(&self) -> Vec<String> {
        self.lock().calls.clone()
    }
}

impl TaskSessions for Fake {
    fn open<'a>(&'a self, session: &'a TaskSession) -> SessionFuture<'a, OpenAnswer> {
        Box::pin(async {
            let mut engine = self.lock();
            engine.calls.push("open".to_owned());
            if engine.silent > 0 {
                engine.silent -= 1;
                return OpenAnswer::NoAnswer;
            }
            if engine.closed.contains(&session.session_id) {
                return OpenAnswer::Gone;
            }
            engine.sessions.push(session.clone());
            engine.open.insert(session.session_id);
            OpenAnswer::Open(EngineSession {
                server_id: format!("server-{}", session.session_id),
                member_id: session.session_id,
            })
        })
    }

    fn run<'a>(
        &'a self,
        session: &'a TaskSession,
        statement: TaskStatement<'a>,
    ) -> SessionFuture<'a, EngineAnswer> {
        Box::pin(async move {
            let known = {
                let mut engine = self.lock();
                if !engine.open.contains(&session.session_id) {
                    engine.calls.push(format!("refused {}", statement.sql));
                    return EngineAnswer::SessionNotOpen;
                }
                let known = engine.ran.get(statement.query_id).cloned();
                let verb = if statement.follow { "follow" } else { "run" };
                let day = statement.parameters.get("day").map_or("", String::as_str);
                engine.calls.push(format!("{verb} {}{day}", statement.sql));
                if statement.capture.is_some() {
                    engine.captured.push(statement.sql.to_owned());
                }
                let answer = match statement.sql {
                    "FAIL" => EngineAnswer::Failed {
                        class: "DIVIDE_BY_ZERO".to_owned(),
                        message: "why".to_owned(),
                    },
                    _ if statement.follow => EngineAnswer::OutcomeUnknown { reason: None },
                    "FORGET" => EngineAnswer::OutcomeUnknown {
                        reason: Some("STORAGE_ERROR: why".to_owned()),
                    },
                    "RESTART" => {
                        engine.open.clear();
                        EngineAnswer::SessionNotOpen
                    }
                    "ROWS" if statement.capture.is_some() => {
                        EngineAnswer::Captured(Box::new(Captured {
                            columns: vec![CapturedColumn {
                                name: "n".to_owned(),
                                type_name: "bigint".to_owned(),
                            }],
                            rows: vec![vec![json!("1")]],
                            row_count: 1,
                            bytes: 5,
                            truncated: false,
                        }))
                    }
                    _ if statement.capture.is_some() => {
                        EngineAnswer::NotCaptured("why not".to_owned())
                    }
                    _ => EngineAnswer::Done,
                };
                let answer = known.unwrap_or(answer);
                engine
                    .ran
                    .insert(statement.query_id.to_owned(), answer.clone());
                if statement.sql == "MUTE" && !statement.follow {
                    return EngineAnswer::NoAnswer;
                }
                if engine.silent_runs > 0 {
                    engine.silent_runs -= 1;
                    return EngineAnswer::NoAnswer;
                }
                answer
            };
            if statement.sql == "HANG" {
                std::future::pending::<()>().await;
            }
            known
        })
    }

    fn cancel<'a>(&'a self, _: &'a TaskSession, query_id: &'a str) -> SessionFuture<'a, ()> {
        Box::pin(async move {
            let hangs = {
                let mut engine = self.lock();
                let known = engine.ran.contains_key(query_id);
                engine.calls.push(format!("cancel {known}"));
                engine.cancel_hangs
            };
            if hangs {
                std::future::pending::<()>().await;
            }
        })
    }

    fn close<'a>(&'a self, session: &'a TaskSession) -> SessionFuture<'a, bool> {
        Box::pin(async {
            let mut engine = self.lock();
            engine.calls.push("close".to_owned());
            if engine.never_closes {
                return false;
            }
            engine.open.remove(&session.session_id);
            engine.closed.insert(session.session_id);
            true
        })
    }
}

/// A store that takes the log and refuses the output.
#[derive(Debug, Default)]
struct NoOutput(MemoryLogs);

impl LogStore for NoOutput {
    fn chunks<'a>(&'a self, key: &'a LogKey) -> LogFuture<'a, Vec<Chunk>> {
        self.0.chunks(key)
    }

    fn read<'a>(&'a self, key: &'a LogKey, start: u64) -> LogFuture<'a, Vec<u8>> {
        self.0.read(key, start)
    }

    fn write<'a>(&'a self, key: &'a LogKey, start: u64, body: Vec<u8>) -> LogFuture<'a, Wrote> {
        self.0.write(key, start, body)
    }

    fn write_output<'a>(&'a self, _: &'a LogKey, _: Vec<u8>) -> LogFuture<'a, Wrote> {
        Box::pin(async { Err(LogStoreError("refused".into())) })
    }

    fn read_output<'a>(&'a self, key: &'a LogKey) -> LogFuture<'a, Option<Vec<u8>>> {
        self.0.read_output(key)
    }
}

/// Runs the one task of `run` with `logs`; gives what was stored as its output.
async fn kept(
    task_of: Value,
    logs: &dyn LogStore,
) -> Result<(Option<Value>, Vec<String>, Vec<String>), Box<dyn Error>> {
    let (db, w) = run(json!([task_of])).await?;
    let engine = Fake::default();
    let claim = claim_one(&db).await?;
    let holder = SqlTask {
        logs: Some(logs),
        ..task(&db, &engine)
    };
    assert_eq!(holder.run(&claim).await, Left::Ended);
    let key = LogKey {
        holder: claim.holder,
        attempt: claim.attempt.clone(),
    };
    let stored = logs.read_output(&key).await.map_err(|e| e.0)?;
    let mut stored: Option<Value> = stored.map(|b| serde_json::from_slice(&b)).transpose()?;
    // The object names the principal the attempt ran as.
    if let Some(object) = stored.as_mut().and_then(Value::as_object_mut) {
        let run_as = texts(&db, w, "SELECT run_as_principal::text FROM runs").await?;
        let named = object.remove("run_as");
        assert_eq!(
            named.as_ref().and_then(Value::as_str),
            run_as.first().map(String::as_str)
        );
    }
    let captured = engine.lock().captured.clone();
    Ok((stored, captured, texts(&db, w, ATTEMPTS).await?))
}

fn capturing(statements_of: &[&str]) -> Value {
    let mut task = statements("t", statements_of);
    task["capture_result"] = json!(true);
    task
}

#[tokio::test]
async fn only_the_last_statement_of_a_task_that_asks_has_its_result_kept() -> TestResult {
    let (stored, asked, attempts) = kept(capturing(&["A", "ROWS"]), &MemoryLogs::default()).await?;
    assert_eq!(asked, ["ROWS"]);
    assert_eq!(attempts, ["t 1 succeeded"]);
    assert_eq!(
        stored,
        Some(json!({
            "state": "captured",
            "columns": [{ "name": "n", "type": "bigint" }],
            "rows": [["1"]],
            "row_count": 1,
            "bytes": 5,
            "truncated": false,
        }))
    );

    let (stored, asked, _) = kept(statements("t", &["ROWS"]), &MemoryLogs::default()).await?;
    assert_eq!((stored, asked), (None, Vec::new()));

    let (stored, _, attempts) = kept(capturing(&["A"]), &MemoryLogs::default()).await?;
    assert_eq!(attempts, ["t 1 succeeded"]);
    assert_eq!(
        stored,
        Some(json!({ "state": "unavailable", "reason": "why not" }))
    );
    Ok(())
}

#[tokio::test]
async fn an_output_that_cannot_be_stored_leaves_the_attempt_succeeded() -> TestResult {
    let (stored, _, attempts) = kept(capturing(&["ROWS"]), &NoOutput::default()).await?;
    assert_eq!(stored, None);
    assert_eq!(attempts, ["t 1 succeeded"]);
    Ok(())
}

/// Short times, except the lease: a slow machine must not end a test's hold.
fn timing() -> Timing {
    Timing {
        renew_every: Duration::from_millis(50),
        retry: Duration::from_millis(10),
        ..Timing::default()
    }
}

fn task<'a>(db: &'a TestDb, engine: &'a Fake) -> SqlTask<'a> {
    SqlTask {
        executor: executor(db),
        sessions: engine,
        timing: timing(),
        logs: None,
    }
}

fn statements(key: &str, statements: &[&str]) -> Value {
    json!({ "key": key, "kind": "sql", "statements": statements })
}

/// Waits until the engine was sent `call`.
async fn called(engine: &Fake, call: &str) -> TestResult {
    for _ in 0..1000 {
        if engine.calls().iter().any(|c| c == call) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(format!("no {call}: {:?}", engine.calls()).into())
}

/// The holder's `run` beside what the test does meanwhile. An error of the test's side ends both: alone, the run would go
/// on until the task's timeout.
async fn beside<T>(
    run: impl Future<Output = Left>,
    test: impl Future<Output = Result<T, Box<dyn Error>>>,
) -> Result<(Left, T), Box<dyn Error>> {
    tokio::try_join!(async { Ok(run.await) }, test)
}

/// The one running attempt, taken over by copy 2. A holder that still runs may renew its lease between the lapse and the
/// pass, or hold the row: then it lapses again.
async fn take_over(db: &TestDb, w: Workspace) -> Result<Claim, Box<dyn Error>> {
    for _ in 0..100 {
        exec(
            db,
            w,
            "UPDATE task_attempts SET lease_expires_at = clock_timestamp() - interval '1 s' WHERE state = 'running'",
        )
        .await?;
        let mut pass = Reaper {
            store: &db.store,
            copy: OTHER,
            kinds: &[TaskKind::Sql],
            metrics: uncounted(),
        }
        .pass(10)
        .await;
        match pass.taken.pop() {
            Some(Taken::Watch { claim, .. })
                if pass.search_failed.is_none() && pass.failed.is_empty() =>
            {
                return Ok(claim);
            }
            None if pass.search_failed.is_none() && pass.failed.is_empty() => {}
            other => return Err(format!("{other:?} {pass:?}").into()),
        }
    }
    Err("the holder renewed its lease before each of 100 passes".into())
}

fn runner(db: &TestDb, engine: &Arc<Fake>) -> SqlRunner {
    SqlRunner {
        store: db.store.clone(),
        copy: run::COPY,
        sessions: Arc::clone(engine) as Arc<dyn TaskSessions>,
        timing: timing(),
        metrics: Arc::new(Metrics::new()),
        logs: None,
    }
}

fn other<'a>(db: &'a TestDb, engine: &'a Fake) -> SqlTask<'a> {
    SqlTask {
        executor: Executor {
            store: &db.store,
            copy: OTHER,
            metrics: uncounted(),
        },
        ..task(db, engine)
    }
}

#[tokio::test]
async fn the_statements_run_in_order_in_one_session_that_is_then_closed() -> TestResult {
    let (db, w) = run(json!([
        statements("a", &["A", "B", "C"]),
        after("b", &["a"])
    ]))
    .await?;
    exec(
        &db,
        w,
        r#"UPDATE runs SET parameters = '{"day": " 2026-12-12"}'"#,
    )
    .await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    assert_eq!(task(&db, &engine).run(&a).await, Left::Ended);
    assert_eq!(
        engine.calls(),
        [
            "open",
            "run A 2026-12-12",
            "run B 2026-12-12",
            "run C 2026-12-12",
            "close"
        ]
    );
    assert_eq!(
        texts(&db, w, STATEMENTS).await?,
        ["0 succeeded", "1 succeeded", "2 succeeded"]
    );
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 succeeded", "b 1 pending"]
    );
    assert_eq!(texts(&db, w, CLOSED).await?, ["true", "false"]);
    // Every query id was stored, and the row names the statement started last.
    let stored = "SELECT concat_ws(' ', statement_index, cardinality(query_ids)) FROM task_attempts \
                  WHERE task_key = 'a'";
    assert_eq!(texts(&db, w, stored).await?, ["2 3"]);
    let ids = texts(
        &db,
        w,
        "SELECT unnest(query_ids) FROM task_attempts WHERE task_key = 'a'",
    )
    .await?;
    assert!(ids.iter().all(|id| engine.lock().ran.contains_key(id)));

    let run_as = texts(&db, w, "SELECT run_as_principal::text FROM runs").await?;
    let session = engine.lock().sessions.pop().ok_or("no session")?;
    assert_eq!(vec![session.run_as.to_string()], run_as);
    assert_eq!(Some(session.session_id), a.engine_session_id);
    assert_eq!((session.org_id, session.workspace_id), (w.org, w.ws));
    let tags: Vec<_> = session.tags.keys().copied().collect();
    assert_eq!(
        tags,
        [
            "job_id",
            "job_run_id",
            "task_attempt",
            "task_key",
            "task_repair_pass"
        ]
    );
    assert_eq!(session.tags["task_key"], "a");
    Ok(())
}

#[tokio::test]
async fn a_failed_statement_ends_the_attempt_with_its_class() -> TestResult {
    let (db, w) = run(json!([statements("a", &["A", "FAIL", "C"])])).await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    assert_eq!(task(&db, &engine).run(&a).await, Left::Ended);
    assert_eq!(engine.calls(), ["open", "run A", "run FAIL", "close"]);
    assert_eq!(
        texts(&db, w, STATEMENTS).await?,
        ["0 succeeded", "1 failed DIVIDE_BY_ZERO"]
    );
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 failed DIVIDE_BY_ZERO"]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);
    Ok(())
}

#[tokio::test]
async fn an_open_with_no_answer_is_repeated_and_a_statement_is_only_followed() -> TestResult {
    let (db, w) = run(json!([statements("a", &["A"])])).await?;
    let engine = Fake::default();
    engine.lock().silent = 2;
    let a = claim_one(&db).await?;
    assert_eq!(task(&db, &engine).run(&a).await, Left::Ended);
    assert_eq!(engine.calls(), ["open", "open", "open", "run A", "close"]);
    assert_eq!(texts(&db, w, RUN).await?, ["succeeded t"]);

    // `MUTE` gets no answer to its first call.
    let (db, w) = run(json!([statements("a", &["MUTE"])])).await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    assert_eq!(task(&db, &engine).run(&a).await, Left::Ended);
    assert_eq!(engine.calls(), ["open", "run MUTE", "follow MUTE", "close"]);
    assert_eq!(texts(&db, w, RUN).await?, ["succeeded t"]);

    // A statement that ran and got no answer is asked again under its id.
    let (db, _) = run(json!([statements("a", &["A"])])).await?;
    let engine = Fake::default();
    engine.lock().silent_runs = 1;
    let a = claim_one(&db).await?;
    assert_eq!(task(&db, &engine).run(&a).await, Left::Ended);
    assert_eq!(engine.calls(), ["open", "run A", "follow A", "close"]);
    assert_eq!(engine.lock().ran.len(), 1);
    Ok(())
}

/// A task of `sql` with two retries set.
fn retried(sql: &[&str]) -> Value {
    let mut task = statements("a", sql);
    task["retries"] = json!(2);
    task
}

#[tokio::test]
async fn a_lost_session_is_repeated_for_free_only_before_a_statement_was_sent() -> TestResult {
    let (db, w) = run(json!([statements("a", &["A"])])).await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    let session = a.engine_session_id.ok_or("no session")?;
    engine.lock().closed.insert(session);
    assert_eq!(task(&db, &engine).run(&a).await, Left::Ended);
    let lost = "a 1 lost KRISHIV_JOB_SESSION_LOST";
    assert_eq!(texts(&db, w, ATTEMPTS).await?, [lost, "a 2 pending"]);
    // The close is confirmed, so the repeat is ready, in a session of its own.
    let again = claim_one(&db).await?;
    assert_ne!(again.engine_session_id, a.engine_session_id);

    for sql in [&["RESTART"][..], &["A", "RESTART"]] {
        let (db, w) = run(json!([retried(sql)])).await?;
        let engine = Fake::default();
        let a = claim_one(&db).await?;
        assert_eq!(task(&db, &engine).run(&a).await, Left::Ended);
        let failed = "a 1 failed KRISHIV_JOB_SESSION_LOST";
        assert_eq!(texts(&db, w, ATTEMPTS).await?, [failed], "{sql:?}");
        assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);
    }
    Ok(())
}

#[tokio::test]
async fn a_statement_whose_end_is_not_known_gets_no_retry_and_is_named() -> TestResult {
    let (db, w) = run(json!([retried(&["A", "FORGET"])])).await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    assert_eq!(task(&db, &engine).run(&a).await, Left::Ended);
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 failed KRISHIV_JOB_STATEMENT_OUTCOME_UNKNOWN"]
    );
    assert_eq!(
        texts(&db, w, "SELECT error_message FROM task_attempts").await?,
        [
            "STORAGE_ERROR: why. Statement 2 was sent and its end is not known: it may have taken effect or may still do \
          so, so the task is not tried again by itself"
        ]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);
    Ok(())
}

#[tokio::test]
async fn the_log_has_the_statements_and_why_the_task_failed() -> TestResult {
    let (db, _) = run(json!([statements("a", &["A", "FAIL", "C"])])).await?;
    let (engine, logs) = (Fake::default(), logs::MemoryLogs::default());
    let a = claim_one(&db).await?;
    let task = SqlTask {
        logs: Some(&logs),
        ..task(&db, &engine)
    };
    assert_eq!(task.run(&a).await, Left::Ended);
    let key = LogKey {
        holder: a.holder,
        attempt: a.attempt.clone(),
    };
    let lines = logs
        .text(&key)
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let said: Vec<_> = lines
        .iter()
        .map(|l| {
            let part = |name: &str| l[name].as_str().unwrap_or("-").to_owned();
            format!(
                "{} {} {} | {} | {}",
                part("level"),
                l["statement"],
                part("sql"),
                part("message"),
                part("error_class")
            )
        })
        .collect();
    assert_eq!(
        said,
        [
            "info 1 A | the statement starts | -",
            "info 1 - | the statement finished | -",
            "info 2 FAIL | the statement starts | -",
            "error null - | why | DIVIDE_BY_ZERO",
        ]
    );
    assert!(lines[..3].iter().all(|l| l["query_id"].is_string()));
    Ok(())
}

#[tokio::test]
async fn a_definite_failure_is_retried_once_the_session_is_closed() -> TestResult {
    let mut a = retried(&["A", "FAIL"]);
    a["retry_backoff_seconds"] = json!(0);
    let (db, w) = run(json!([a])).await?;
    let engine = Fake::default();
    engine.lock().never_closes = true;
    let a = claim_one(&db).await?;
    assert_eq!(task(&db, &engine).run(&a).await, Left::Ended);
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 failed DIVIDE_BY_ZERO", "a 2 pending"]
    );
    assert!(claim(&db).await?.is_empty(), "the old session may be open");
    Ok(())
}

/// A copy stored the statement's id and died: whether it was sent is not known, so the next copy never sends it.
#[tokio::test]
async fn a_stored_statement_the_engine_does_not_know_is_not_sent() -> TestResult {
    let (db, w) = run(json!([retried(&["A"])])).await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    let session = a.engine_session_id.ok_or("no session")?;
    engine.lock().open.insert(session);
    exec(
        &db,
        w,
        "UPDATE task_attempts SET query_ids = '{q}', statement_index = 0",
    )
    .await?;
    assert_eq!(task(&db, &engine).run(&a).await, Left::Ended);
    assert_eq!(engine.calls(), ["follow A", "close"]);
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 failed KRISHIV_JOB_STATEMENT_OUTCOME_UNKNOWN"]
    );
    Ok(())
}

#[tokio::test]
async fn a_take_over_follows_the_running_statement_and_the_old_holder_stops() -> TestResult {
    let (db, w) = run(json!([statements("a", &["A", "HANG", "C"])])).await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    let first = task(&db, &engine);
    let (left, taken) = beside(first.run(&a), async {
        called(&engine, "run HANG").await?;
        take_over(&db, w).await
    })
    .await?;
    assert_eq!(left, Left::TakenOver);
    // It cancels and closes nothing: the work is the new holder's.
    assert_eq!(engine.calls(), ["open", "run A", "run HANG"]);

    let second = other(&db, &engine);
    let (left, ()) = beside(second.run(&taken), async {
        called(&engine, "follow HANG").await?;
        exec(&db, w, "UPDATE runs SET cancel_requested_at = now()").await
    })
    .await?;
    assert_eq!(left, Left::Ended);
    assert_eq!(
        engine.calls()[3..],
        ["follow HANG", "cancel true", "close"],
        "no second open, and the first statement is not repeated"
    );
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 cancelled"]);
    assert_eq!(texts(&db, w, STATEMENTS).await?, ["0 succeeded"]);
    Ok(())
}

#[tokio::test]
async fn a_take_over_goes_on_at_the_first_statement_with_no_outcome() -> TestResult {
    let (db, w) = run(json!([statements("a", &["A", "B"])])).await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    // The first holder died after the first statement's outcome.
    if let Some(id) = a.engine_session_id {
        engine.lock().open.insert(id);
    }
    exec(
        &db,
        w,
        "UPDATE task_attempts SET query_ids = '{q}', statement_index = 0",
    )
    .await?;
    exec(
        &db,
        w,
        "INSERT INTO job_run_events (org_id, workspace_id, run_id, seq, kind, detail) \
         SELECT org_id, workspace_id, id, 100, 'task_attempt.statement', \
                '{\"task_key\": \"a\", \"repair_pass\": 0, \"attempt\": 1, \"query_id\": \"q\"}' FROM runs",
    )
    .await?;
    let taken = take_over(&db, w).await?;
    assert_eq!(task(&db, &engine).run(&a).await, Left::TakenOver);
    assert!(engine.calls().is_empty(), "the old holder sends nothing");
    assert_eq!(other(&db, &engine).run(&taken).await, Left::Ended);
    assert_eq!(engine.calls(), ["run B", "close"]);
    assert_eq!(texts(&db, w, RUN).await?, ["succeeded t"]);
    Ok(())
}

#[tokio::test]
async fn a_cancel_stops_the_statement_also_before_the_first_call() -> TestResult {
    let (db, w) = run(json!([statements("a", &["HANG", "B"])])).await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    let running = task(&db, &engine);
    let (left, ()) = beside(running.run(&a), async {
        called(&engine, "run HANG").await?;
        exec(&db, w, "UPDATE runs SET cancel_requested_at = now()").await
    })
    .await?;
    assert_eq!(left, Left::Ended);
    assert_eq!(engine.calls(), ["open", "run HANG", "cancel true", "close"]);
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 cancelled"]);
    assert_eq!(
        texts(&db, w, RUN_EVENTS).await?,
        ["running", "cancelling", "cancelled"]
    );

    let (db, w) = run(json!([sql("a")])).await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    exec(&db, w, "UPDATE runs SET cancel_requested_at = now()").await?;
    assert_eq!(task(&db, &engine).run(&a).await, Left::Ended);
    assert_eq!(engine.calls(), ["close"]);
    assert_eq!(texts(&db, w, CLOSED).await?, ["true"]);
    Ok(())
}

#[tokio::test]
async fn the_timeout_counts_from_the_attempts_start_and_a_running_statement_gets_no_retry()
-> TestResult {
    let mut a = statements("a", &["HANG"]);
    a["timeout_seconds"] = json!(60);
    a["retries"] = json!(1);
    let (db, w) = run(json!([a])).await?;
    let engine = Fake::default();
    engine.lock().never_closes = true;
    let a = claim_one(&db).await?;
    exec(
        &db,
        w,
        "UPDATE task_attempts SET started_at = clock_timestamp() - interval '55 s'",
    )
    .await?;
    assert_eq!(task(&db, &engine).run(&a).await, Left::Ended);
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 timed_out KRISHIV_JOB_TASK_TIMEOUT"]
    );
    assert_eq!(texts(&db, w, CLOSED).await?, ["false"]);
    Ok(())
}

#[tokio::test]
async fn a_copy_that_cannot_renew_in_time_lets_go_and_stops_nothing() -> TestResult {
    let (db, w) = run(json!([statements("a", &["HANG"])])).await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    let mut held = task(&db, &engine);
    held.timing.lease = Duration::from_secs(2);
    let (left, lock) = beside(held.run(&a), async {
        called(&engine, "run HANG").await?;
        // The store stops answering: the attempt's row is locked by someone else.
        let mut tx = db.store.workspace(w.org, w.ws).await?;
        sqlx::query("SELECT 1 FROM task_attempts FOR UPDATE")
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    })
    .await?;
    assert_eq!(left, Left::NotRenewed);
    drop(lock);
    assert_eq!(engine.calls(), ["open", "run HANG"]);
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 running"]);
    // Whoever takes it over ends it.
    let taken = take_over(&db, w).await?;
    let gone = krishiv_platform_jobs::outcome::End::Failed(failure("X"));
    other(&db, &engine).executor.end(&taken, &gone).await?;
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);
    Ok(())
}

#[tokio::test]
async fn the_runner_stops_an_earlier_attempts_query_and_session() -> TestResult {
    let (db, _) = run(json!([statements("a", &["HANG"])])).await?;
    let engine = Arc::new(Fake::default());
    let a = claim_one(&db).await?;
    let running = task(&db, &engine);
    tokio::select! {
        left = running.run(&a) => return Err(format!("{left:?}").into()),
        sent = called(&engine, "run HANG") => sent?,
    }
    let reaper = Reaper {
        store: &db.store,
        copy: run::COPY,
        kinds: &[TaskKind::Sql],
        metrics: uncounted(),
    };
    // The statement was sent, so no retry waits for its close: the close is the Sweeper's.
    assert_eq!(reaper.work_gone(&a, failure("GONE")).await?, Gone::Ended);
    let sweeper = Sweeper {
        store: &db.store,
        kinds: &[TaskKind::Sql],
        metrics: uncounted(),
    };
    let owed = sweeper.owed().await?;
    let [owed] = owed.as_slice() else {
        return Err(format!("{owed:?}").into());
    };
    let runner = runner(&db, &engine);
    engine.lock().never_closes = true;
    let budget = Duration::from_secs(4);
    assert!(!runner.stop(&owed.holder, &owed.work, budget).await);
    engine.lock().never_closes = false;
    assert!(runner.stop(&owed.holder, &owed.work, budget).await);
    // A cancel with no answer, under the limit the Reaper's confirm gives the whole stop: the close is still made.
    engine.lock().cancel_hangs = true;
    let stopped = tokio::time::timeout(budget, runner.stop(&owed.holder, &owed.work, budget)).await;
    assert!(matches!(stopped, Ok(true)), "{stopped:?}");
    assert_eq!(
        engine.calls()[2..],
        [
            "cancel true",
            "close",
            "cancel true",
            "close",
            "cancel true",
            "close"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_runner_counts_the_runs_that_end_and_the_leases_it_loses() -> TestResult {
    const LOST: &str = "krishiv_platform_jobs_leases_lost_total 1";
    let (db, w) = run(json!([statements("a", &["A"])])).await?;
    let engine = Arc::new(Fake::default());
    let old = claim_one(&db).await?;
    let new = take_over(&db, w).await?;
    let first = runner(&db, &engine);
    first.run(&old).await;
    assert_counted(&first.metrics, &[LOST]);

    let second = SqlRunner {
        copy: OTHER,
        ..runner(&db, &engine)
    };
    second.run(&new).await;
    assert_counted(
        &second.metrics,
        &["krishiv_platform_jobs_runs_total{state=\"succeeded\",trigger=\"manual\"} 1"],
    );
    assert!(!second.metrics.render().contains(LOST));
    Ok(())
}

const LIVE: &str =
    "SELECT concat_ws(' ', state, seq, state_seq, ended_by) FROM query_live ORDER BY submitted_at";
const QUERY_EVENTS: &str = "SELECT concat_ws(' ', seq, data->>'state', actor->>'system') FROM outbox \
                            WHERE type = 'query.state' ORDER BY insert_order";
const HISTORY: &str = "SELECT concat_ws(' ', h.state, h.error_class, h.ended_by) FROM query_history h \
                       JOIN query_live l USING (org_id, workspace_id, compute_id, session_id, query_id, ended_at) \
                       ORDER BY l.submitted_at";
/// The compute's one member has a reader, whose events were read through now and no further.
const READER: &str = "INSERT INTO ingest_positions (org_id, compute_id, member_id, stream, position, read_through) \
                      SELECT org_id, compute_id::text, 'm1', 'events', '{}', now() FROM task_attempts LIMIT 1";

/// The queries that a pass of the Sweeper ended.
async fn queries_ended(db: &TestDb) -> Result<usize, Box<dyn Error>> {
    let pass = Sweeper {
        store: &db.store,
        kinds: &[TaskKind::Sql],
        metrics: uncounted(),
    }
    .end_queries()
    .await;
    if pass.search_failed.is_some() || !pass.failed.is_empty() {
        return Err(format!("{pass:?}").into());
    }
    Ok(pass.ended)
}

#[tokio::test]
async fn a_statements_query_is_live_with_its_job_before_the_submit() -> TestResult {
    let (db, w) = run(json!([statements("a", &["HANG"])])).await?;
    exec(
        &db,
        w,
        "INSERT INTO principals (org_id, id, kind, name, name_key) \
         SELECT org_id, run_as_principal, 'service', 'nightly', 'nightly' FROM runs",
    )
    .await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    let first = task(&db, &engine);
    let (_, taken) = beside(first.run(&a), async {
        called(&engine, "run HANG").await?;
        assert_eq!(texts(&db, w, LIVE).await?, ["queued -1 1"]);
        take_over(&db, w).await
    })
    .await?;
    // The copy that takes over follows the same query: no second row and no second event.
    let second = other(&db, &engine);
    let (_, ()) = beside(second.run(&taken), async {
        called(&engine, "follow HANG").await?;
        assert_eq!(texts(&db, w, LIVE).await?, ["queued -1 1"]);
        assert_eq!(
            texts(&db, w, QUERY_EVENTS).await?,
            ["1 queued jobs.executor"]
        );
        assert_eq!(queries_ended(&db).await?, 0, "it still runs");
        exec(&db, w, "UPDATE runs SET cancel_requested_at = now()").await
    })
    .await?;

    // The ids are those of the statement's tags and of the engine's events.
    let session = engine
        .lock()
        .sessions
        .first()
        .cloned()
        .ok_or("no session")?;
    let row = texts(
        &db,
        w,
        "SELECT concat_ws(' ', l.compute_id, l.session_id, l.job_id, l.job_run_id, l.task_key) FROM query_live l \
         JOIN task_attempts a ON l.query_id = a.query_ids[1] AND l.member_id IS NULL",
    )
    .await?;
    let tag = |name: &str| session.tags.get(name).cloned().unwrap_or_default();
    let want = [
        session.compute_id.to_string(),
        session.session_id.to_string(),
        tag("job_id"),
        tag("job_run_id"),
        tag("task_key"),
    ];
    assert_eq!(row, [want.join(" ")]);
    let run_as = ServicePrincipalId::from_uuid(session.run_as);
    assert_eq!(
        texts(
            &db,
            w,
            "SELECT concat_ws(' ', principal_id, principal_name, principal_kind) FROM query_live"
        )
        .await?,
        [format!("{run_as} nightly service")]
    );
    // Without a record of the statement the attempt says how it ended.
    assert_eq!(queries_ended(&db).await?, 1);
    assert_eq!(texts(&db, w, HISTORY).await?, ["cancelled platform"]);
    Ok(())
}

#[tokio::test]
async fn a_statement_that_is_not_submitted_is_no_query() -> TestResult {
    let (db, w) = run(json!([statements("a", &["A"])])).await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    exec(&db, w, "UPDATE runs SET cancel_requested_at = now()").await?;
    assert_eq!(task(&db, &engine).run(&a).await, Left::Ended);
    assert!(texts(&db, w, LIVE).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_query_no_event_told_of_ends_as_its_statement_did() -> TestResult {
    let (db, w) = run(json!([statements("a", &["A", "FAIL"])])).await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    task(&db, &engine).run(&a).await;
    assert_eq!(
        texts(&db, w, LIVE).await?,
        ["queued -1 1", "ended 0 2 platform"],
        "the executor ends the statement the engine failed in its step"
    );
    assert_eq!(queries_ended(&db).await?, 1, "no member has a reader");
    assert_eq!(
        texts(&db, w, LIVE).await?,
        ["ended 0 2 platform", "ended 0 2 platform"]
    );
    assert_eq!(
        texts(&db, w, HISTORY).await?,
        ["finished platform", "failed DIVIDE_BY_ZERO platform"]
    );
    assert_eq!(
        texts(
            &db,
            w,
            "SELECT (e.at = h.ended_at AND h.started_at IS NULL AND h.wall_ns IS NULL AND h.member_id IS NULL \
                     AND h.seq IS NULL AND h.job_run_id IS NOT NULL AND h.submitted_at IS NOT NULL)::text \
             FROM query_history h JOIN job_run_events e ON e.detail->>'query_id' = h.query_id"
        )
        .await?,
        ["true", "true"],
        "the time of the statement's record, and no window"
    );
    let mut events = texts(&db, w, QUERY_EVENTS).await?;
    events.sort();
    assert_eq!(
        events,
        [
            "1 queued jobs.executor",
            "1 queued jobs.executor",
            "2 failed jobs.executor",
            "2 finished jobs.sweeper"
        ]
    );
    assert_eq!(queries_ended(&db).await?, 0, "a repeat");
    Ok(())
}

#[tokio::test]
async fn an_end_waits_for_the_compute_to_be_read_past_it_for_an_hour() -> TestResult {
    let read = [
        "UPDATE ingest_positions SET read_through = now() + interval '3 minutes'",
        "UPDATE ingest_positions SET final_at = now()",
        "UPDATE job_run_events SET at = now() - interval '61 minutes'",
    ];
    for then in read {
        let (db, w) = run(json!([sql("a")])).await?;
        let engine = Fake::default();
        let a = claim_one(&db).await?;
        task(&db, &engine).run(&a).await;
        exec(&db, w, READER).await?;
        assert_eq!(queries_ended(&db).await?, 0, "{then}");
        exec(&db, w, "UPDATE ingest_positions SET read_through = NULL").await?;
        assert_eq!(queries_ended(&db).await?, 0, "{then}");
        exec(&db, w, then).await?;
        assert_eq!(queries_ended(&db).await?, 1, "{then}");
    }
    Ok(())
}

#[tokio::test]
async fn a_query_the_engine_told_of_is_not_the_sweepers() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    task(&db, &engine).run(&a).await;
    exec(&db, w, "UPDATE query_live SET seq = 1").await?;
    assert_eq!(queries_ended(&db).await?, 0);
    assert_eq!(texts(&db, w, LIVE).await?, ["queued 1 1"]);
    Ok(())
}
