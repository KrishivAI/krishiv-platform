// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The SQL task on a real Postgres with an engine in memory (
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`): the order of ids, calls and commits, take-overs, a lost session, cancels,
//! the timeout and the lease that cannot be renewed.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use krishiv_platform_api::task_session::{
    EngineAnswer, EngineSession, OpenAnswer, SessionFuture, TaskSession, TaskSessions,
    TaskStatement,
};
use krishiv_platform_jobs::dispatch::Claim;
use krishiv_platform_jobs::executor::Executor;
use krishiv_platform_jobs::loops::TaskRunner as _;
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_jobs::reaper::{Gone, Reaper, Taken};
use krishiv_platform_jobs::sql_task::{Left, SqlRunner, SqlTask, Timing};
use krishiv_platform_jobs::sweeper::Sweeper;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use serde_json::{Value, json};
use tokio::sync::Notify;
use uuid::Uuid;

mod common;
#[path = "common/run.rs"]
mod run;

use common::{TestResult, Workspace, assert_counted, exec, texts, uncounted};
use run::{ATTEMPTS, RUN, RUN_EVENTS, after, claim, claim_one, executor, failure, run, sql};

const OTHER: Uuid = Uuid::from_u128(2);
const MEMBER: Uuid = Uuid::from_u128(3);
const STATEMENTS: &str = "SELECT concat_ws(' ', detail->>'statement_index', detail->>'state', detail->>'error_class') \
                          FROM job_run_events WHERE kind = 'task_attempt.statement' ORDER BY seq";
const CLOSED: &str =
    "SELECT (session_closed_at IS NOT NULL)::text FROM task_attempts WHERE attempt = 1";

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
    sessions: Vec<TaskSession>,
    /// The engine's side each close named.
    closes: Vec<Option<EngineSession>>,
    never_closes: bool,
    /// The next open answers only after this is notified.
    open_waits: Option<Arc<Notify>>,
}

#[derive(Default)]
struct Fake {
    engine: Mutex<Engine>,
    /// Lets an open that waits answer.
    go: Arc<Notify>,
}

impl Fake {
    fn lock(&self) -> MutexGuard<'_, Engine> {
        self.engine.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn calls(&self) -> Vec<String> {
        self.lock().calls.clone()
    }
}

/// What the engine calls the session.
fn side(session: &TaskSession) -> EngineSession {
    EngineSession {
        server_id: format!("own-{}", session.session_id),
        member_id: MEMBER,
    }
}

impl TaskSessions for Fake {
    fn open<'a>(&'a self, session: &'a TaskSession) -> SessionFuture<'a, OpenAnswer> {
        Box::pin(async {
            let waits = {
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
                engine.open_waits.take()
            };
            if let Some(go) = waits {
                go.notified().await;
            }
            OpenAnswer::Open(side(session))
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
                if !engine.open.contains(&session.session_id)
                    || session.engine != Some(side(session))
                {
                    engine.calls.push(format!("refused {}", statement.sql));
                    return EngineAnswer::SessionNotOpen;
                }
                let known = engine.ran.get(statement.query_id).cloned();
                let verb = if statement.follow { "follow" } else { "run" };
                let day = statement.parameters.get("day").map_or("", String::as_str);
                engine.calls.push(format!("{verb} {}{day}", statement.sql));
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
                    _ => EngineAnswer::Done,
                };
                let answer = known.unwrap_or(answer);
                engine
                    .ran
                    .insert(statement.query_id.to_owned(), answer.clone());
                if statement.sql == "MUTE" && !statement.follow {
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
            let mut engine = self.lock();
            let known = engine.ran.contains_key(query_id);
            engine.calls.push(format!("cancel {known}"));
        })
    }

    fn close<'a>(&'a self, session: &'a TaskSession) -> SessionFuture<'a, bool> {
        Box::pin(async {
            let mut engine = self.lock();
            engine.calls.push("close".to_owned());
            engine.closes.push(session.engine.clone());
            if engine.never_closes {
                return false;
            }
            engine.open.remove(&session.session_id);
            engine.closed.insert(session.session_id);
            true
        })
    }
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
            Some(Taken::Watch { claim, .. }) => return Ok(claim),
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
    // The engine's side was stored, and the close named it.
    assert_eq!(engine.lock().closes, [Some(side(&session))]);
    let stored = "SELECT concat_ws(' ', engine_server_session_id, engine_member_id) FROM task_attempts \
                  WHERE task_key = 'a'";
    let own = format!("own-{} {MEMBER}", session.session_id);
    assert_eq!(texts(&db, w, stored).await?, [own]);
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

/// The row of an attempt whose first statement was marked, as `q`, in the open `session`.
async fn marked(db: &TestDb, w: Workspace, session: Uuid) -> TestResult {
    let stored = format!(
        "UPDATE task_attempts SET query_ids = '{{q}}', statement_index = 0, \
         engine_server_session_id = 'own-{session}', engine_member_id = '{MEMBER}'"
    );
    exec(db, w, &stored).await?;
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
    marked(&db, w, session).await?;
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

/// The open's answer comes after the take-over: its store is refused by the fence, and no statement follows.
#[tokio::test]
async fn an_open_answered_after_a_take_over_stores_and_sends_nothing() -> TestResult {
    let (db, w) = run(json!([statements("a", &["A"])])).await?;
    let engine = Fake::default();
    engine.lock().open_waits = Some(Arc::clone(&engine.go));
    let a = claim_one(&db).await?;
    // No renewal in between: only the store of the open's answer meets the fence.
    let mut first = task(&db, &engine);
    first.timing.renew_every = Duration::from_secs(30);
    let (left, _) = beside(first.run(&a), async {
        called(&engine, "open").await?;
        let taken = take_over(&db, w).await?;
        engine.go.notify_one();
        Ok(taken)
    })
    .await?;
    assert_eq!(left, Left::TakenOver);
    assert_eq!(engine.calls(), ["open"]);
    let stored = "SELECT (engine_server_session_id IS NULL)::text FROM task_attempts";
    assert_eq!(texts(&db, w, stored).await?, ["true"]);
    Ok(())
}

/// The stored side is replaced by what the new holder's open answers, and the old holder sends nothing.
#[tokio::test]
async fn a_take_over_before_the_first_statement_opens_again() -> TestResult {
    let (db, w) = run(json!([statements("a", &["A"])])).await?;
    let engine = Fake::default();
    engine.lock().open_waits = Some(Arc::clone(&engine.go));
    let a = claim_one(&db).await?;
    let first = task(&db, &engine);
    let (left, taken) = beside(first.run(&a), async {
        called(&engine, "open").await?;
        take_over(&db, w).await
    })
    .await?;
    assert_eq!(left, Left::TakenOver);
    assert_eq!(engine.calls(), ["open"], "the old holder sends nothing");
    exec(
        &db,
        w,
        "UPDATE task_attempts SET engine_server_session_id = 'old', engine_member_id = gen_random_uuid()",
    )
    .await?;
    assert_eq!(other(&db, &engine).run(&taken).await, Left::Ended);
    assert_eq!(engine.calls(), ["open", "open", "run A", "close"]);
    let session = a.engine_session_id.ok_or("no session")?;
    assert_eq!(
        texts(&db, w, "SELECT engine_server_session_id FROM task_attempts").await?,
        [format!("own-{session}")]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["succeeded t"]);
    Ok(())
}

#[tokio::test]
async fn a_take_over_goes_on_at_the_first_statement_with_no_outcome() -> TestResult {
    let (db, w) = run(json!([statements("a", &["A", "B"])])).await?;
    let engine = Fake::default();
    let a = claim_one(&db).await?;
    // The first holder died after the first statement's outcome.
    let session = a.engine_session_id.ok_or("no session")?;
    engine.lock().open.insert(session);
    marked(&db, w, session).await?;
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
        "UPDATE task_attempts SET started_at = clock_timestamp() - interval '59 s'",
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
    assert!(!runner.stop(&owed.holder, &owed.work).await);
    engine.lock().never_closes = false;
    assert!(runner.stop(&owed.holder, &owed.work).await);
    assert_eq!(
        engine.calls()[2..],
        ["cancel true", "close", "cancel true", "close"]
    );
    // Both named the session the statement was sent in.
    let own = owed.work.engine.clone().ok_or("not stored")?;
    assert_eq!(owed.work.open_session, a.engine_session_id);
    assert_eq!(engine.lock().closes, [Some(own.clone()), Some(own)]);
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
