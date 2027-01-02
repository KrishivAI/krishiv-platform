// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The engine sessions of SQL tasks against the fake engine and a migrated Postgres: a statement is sent once, only a
//! listed error is definite, and a close is confirmed or not.

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use krishiv_platform_api::Caller;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::task_session::{
    Capture, EngineAnswer, EngineSession, OpenAnswer, TaskSession, TaskSessions as _, TaskStatement,
};
use krishiv_platform_computes::start::Outside;
use krishiv_platform_computes::statement_api::{
    ConnectEngine, ConnectSessions, ENGINE_NOT_READ_ONLY, GraphAnswer, GraphText, KEEP_EVERY,
    RUN_AS_NOT_ALLOWED, RefusalRecord, RefusedAgain, RestsOn, RunDecision, StatementAccess,
    TASK_COMPUTE_GONE,
};
use krishiv_platform_engine_client::fake::{self, Fake};
use krishiv_platform_engine_client::proto::{OPERATION_STATE_CANCELLED, OPERATION_STATE_RUNNING};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const INSERT: &str = "INSERT INTO t SELECT 1";

/// The answer to every `RUN` question, and what was asked.
struct Access(Mutex<AccessState>);

struct AccessState {
    answer: Result<RunDecision, ApiError>,
    asked: Vec<(Uuid, Uuid, Uuid, Uuid)>,
    hidden: Vec<(Uuid, Uuid, Uuid, Uuid)>,
    recording: Result<(), ApiError>,
}

impl Access {
    fn answer(&self, answer: Result<RunDecision, ApiError>) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).answer = answer;
    }

    fn asked(&self) -> Vec<(Uuid, Uuid, Uuid, Uuid)> {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.asked.clone()
    }

    fn hidden(&self) -> Vec<(Uuid, Uuid, Uuid, Uuid)> {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.hidden.clone()
    }

    fn recording(&self, recording: Result<(), ApiError>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recording = recording;
    }
}

impl StatementAccess for Access {
    fn name_key(&self, name: &str) -> String {
        name.to_lowercase()
    }

    fn run<'a>(
        &'a self,
        caller: &'a Caller,
        _recorder: &'a Recorder,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .asked
            .push((caller.org_id, caller.principal_id, workspace_id, compute_id));
        let answer = state.answer.clone();
        Box::pin(async move { answer })
    }

    fn run_again<'a>(
        &'a self,
        _owner: &'a krishiv_platform_computes::statements::Owner,
        _compute_id: Uuid,
        _record: RefusalRecord,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>> {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let answer = state.answer.clone();
        Box::pin(async move { answer })
    }

    fn still_rests<'a>(
        &'a self,
        _owner: &'a krishiv_platform_computes::statements::Owner,
        _compute_id: Uuid,
        _rests: &'a RestsOn,
        _record: RefusalRecord,
    ) -> BoxFuture<'a, Result<Option<RefusedAgain>, ApiError>> {
        Box::pin(async { Ok(None) })
    }

    fn record_refusal<'a>(
        &'a self,
        _owner: &'a krishiv_platform_computes::statements::Owner,
        _compute_id: Uuid,
        _reason: &'static str,
        _chain: Option<&'a serde_json::Value>,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async { Ok(()) })
    }

    fn record_hidden<'a>(
        &'a self,
        caller: &'a Caller,
        _recorder: &'a Recorder,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .hidden
            .push((caller.org_id, caller.principal_id, workspace_id, compute_id));
        let recording = state.recording.clone();
        Box::pin(async move { recording })
    }

    fn outside(&self, _org_id: Uuid) -> BoxFuture<'_, Result<Outside, ApiError>> {
        Box::pin(async { Err(ApiError::new(ErrorCode::Unavailable, "down")) })
    }
}

/// A running compute with one member, the fake engine.
struct Lab {
    db: TestDb,
    fake: Fake,
    sessions: ConnectSessions,
    access: Arc<Access>,
    session: TaskSession,
    member: Uuid,
}

impl Lab {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (fake, address) = fake::serve().await?;
        let (org, ws, id, member) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::now_v7(),
        );
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'taskses')")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', 'taskses', 'local')",
        )
        .bind(org)
        .bind(ws)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = db.store.workspace(org, ws).await?;
        sqlx::query(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
             backend, spark_version, owner_principal, created_by, desired_state) \
             VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', \
             '4.1', $4, $4, 'running')",
        )
        .bind(org)
        .bind(ws)
        .bind(id)
        .bind(Uuid::new_v4())
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
             accepts_new, address) VALUES ($1, $2, $3, $4, 'small', 'running', 'start', true, $5)",
        )
        .bind(org)
        .bind(ws)
        .bind(member)
        .bind(id)
        .bind(address.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let access = Arc::new(Access(Mutex::new(AccessState {
            answer: Ok(RunDecision::Allowed { may_write: true }),
            asked: Vec::new(),
            hidden: Vec::new(),
            recording: Ok(()),
        })));
        Ok(Self {
            sessions: ConnectSessions::new(
                db.store.clone(),
                ConnectEngine::plain(KEEP_EVERY),
                access.clone(),
            ),
            access,
            session: TaskSession {
                org_id: org,
                workspace_id: ws,
                compute_id: id,
                session_id: Uuid::now_v7(),
                engine: None,
                run_as: Uuid::new_v4(),
                tags: BTreeMap::from([("job_id", "j".to_owned()), ("bad", "a,b".to_owned())]),
            },
            db,
            fake,
            member,
        })
    }

    /// With the session open and stored.
    async fn open() -> Result<Self, Box<dyn Error>> {
        let mut lab = Self::new().await?;
        match lab.sessions.open(&lab.session).await {
            OpenAnswer::Open(engine) => lab.session.engine = Some(engine),
            other => return Err(format!("{other:?}").into()),
        }
        Ok(lab)
    }

    async fn run(&self, id: &str, sql: &str, follow: bool) -> EngineAnswer {
        let parameters = BTreeMap::from([("day".to_owned(), "x".to_owned())]);
        let statement = TaskStatement {
            query_id: id,
            sql,
            parameters: &parameters,
            follow,
            capture: None,
        };
        self.sessions.run(&self.session, statement).await
    }

    /// [`Lab::run`] following a query whose rows are to be kept.
    async fn follow_keeping(&self, id: &str, sql: &str) -> EngineAnswer {
        let parameters = BTreeMap::from([("day".to_owned(), "x".to_owned())]);
        let statement = TaskStatement {
            query_id: id,
            sql,
            parameters: &parameters,
            follow: true,
            capture: Some(Capture {
                max_rows: 10,
                max_bytes: 1024,
            }),
        };
        self.sessions.run(&self.session, statement).await
    }

    /// The texts the engine was sent.
    fn sent(&self) -> Vec<String> {
        self.fake.lock().queries.clone()
    }

    async fn set(&self, sql: &'static str) -> TestResult {
        let (org, ws) = (self.session.org_id, self.session.workspace_id);
        let mut tx = self.db.store.workspace(org, ws).await?;
        sqlx::query(sql).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

fn class(answer: EngineAnswer) -> String {
    match answer {
        EngineAnswer::Failed { class, .. } => format!("failed {class}"),
        EngineAnswer::OutcomeUnknown { reason } => {
            format!("unknown {}", reason.unwrap_or_default())
        }
        other => format!("{other:?}"),
    }
}

#[tokio::test]
async fn an_open_session_is_found_again_and_a_statement_is_sent_with_its_parameters_and_tags()
-> TestResult {
    let lab = Lab::open().await?;
    let again = lab.sessions.open(&lab.session).await;
    assert_eq!(
        lab.session.engine.clone().map(OpenAnswer::Open),
        Some(again)
    );
    assert_eq!(lab.run("q1", INSERT, false).await, EngineAnswer::Done);
    assert_eq!(lab.sent(), [INSERT]);
    let st = lab.fake.lock();
    let [sent] = st.relations.as_slice() else {
        return Err(format!("one statement, got {}", st.relations.len()).into());
    };
    let [day] = sent.named_arguments.as_slice() else {
        return Err("one named parameter".into());
    };
    assert_eq!(day.key, "day");
    assert_eq!(
        day.value
            .as_ref()
            .and_then(|e| e.literal.as_ref())
            .and_then(|l| l.string.as_deref()),
        Some("x")
    );
    assert_eq!(st.tags, [["job_id=j"]], "a tag with a comma is left out");
    assert!(st.no_paths.iter().all(|v| v.as_deref() == Some("true")));
    let run_as = lab.session.run_as.to_string();
    assert!(st.identities.iter().all(|i| i.starts_with(&run_as)));
    Ok(())
}

/// Every call of an attempt's session names the rights group of the session's id, so the engine never finds a session
/// opened under other groups.
#[tokio::test]
async fn every_call_of_a_marked_session_names_its_rights_group() -> TestResult {
    let mut lab = Lab::new().await?;
    lab.session.session_id = Uuid::from_u128(0x0190_0000_0000_8000_8000_0000_00ab_01ff);
    let OpenAnswer::Open(engine) = lab.sessions.open(&lab.session).await else {
        return Err("the session did not open".into());
    };
    lab.session.engine = Some(engine);
    assert_eq!(lab.run("q1", INSERT, false).await, EngineAnswer::Done);
    lab.sessions.cancel(&lab.session, "q1").await;
    assert!(lab.sessions.close(&lab.session).await);
    let st = lab.fake.lock();
    assert!(st.identities.len() >= 4, "{:?}", st.identities);
    assert!(
        st.identities
            .iter()
            .all(|i| i.ends_with(",krishiv-platform-rights-00ab01ff")),
        "{:?}",
        st.identities
    );
    Ok(())
}

#[tokio::test]
async fn a_query_runs_in_a_second_call_and_a_follower_finds_that_one() -> TestResult {
    let lab = Lab::open().await?;
    assert_eq!(lab.run("q1", "SELECT 1", false).await, EngineAnswer::Done);
    assert_eq!(lab.sent(), ["SELECT 1", "SELECT 1"]);
    assert_eq!(lab.run("q1", "SELECT 1", true).await, EngineAnswer::Done);
    assert_eq!(lab.sent().len(), 2, "a follower sends nothing");
    Ok(())
}

/// The copy that sent the query ended between the two calls: the follower runs it, since it writes nothing.
#[tokio::test]
async fn a_follower_runs_a_query_that_was_only_analyzed() -> TestResult {
    let lab = Lab::open().await?;
    lab.run("q1", "SELECT 1", false).await;
    lab.fake.lock().ops.retain(|id, _| id == "q1");
    assert_eq!(lab.run("q1", "SELECT 1", true).await, EngineAnswer::Done);
    assert_eq!(lab.sent().len(), 3);
    Ok(())
}

/// Two copies find the query unrun at the same time: both send it under one operation id, and it runs once.
#[tokio::test]
async fn two_copies_that_send_the_query_at_once_share_one_run() -> TestResult {
    let lab = Lab::open().await?;
    lab.run("q1", "SELECT 1", false).await;
    lab.fake.lock().ops.retain(|id, _| id == "q1");
    let (a, b) = tokio::join!(
        lab.run("q1", "SELECT 1", true),
        lab.run("q1", "SELECT 1", true)
    );
    assert_eq!((a, b), (EngineAnswer::Done, EngineAnswer::Done));
    assert_eq!(
        lab.fake.lock().ops.len(),
        2,
        "the statement and one run of the query"
    );
    Ok(())
}

/// The engine dropped the query's run: the failure is definite, and its message does not say that the query failed.
#[tokio::test]
async fn a_query_whose_result_is_out_of_reach_says_so() -> TestResult {
    let lab = Lab::open().await?;
    lab.run("q1", "SELECT 2", false).await;
    {
        let mut st = lab.fake.lock();
        st.ops.retain(|id, _| id == "q1");
        let class = "INVALID_HANDLE.OPERATION_ABANDONED".to_owned();
        st.refuse_text.extend([("SELECT 2".to_owned(), class)]);
    }
    let answer = lab.run("q1", "SELECT 2", true).await;
    assert!(
        matches!(&answer, EngineAnswer::Failed { class, message }
            if class == "INVALID_HANDLE.OPERATION_ABANDONED" && message.contains("its result could not be read")),
        "{answer:?}"
    );
    // Asking for the rows changes nothing: how the query ended is not known, so it is not reported as a success
    // without output.
    assert_eq!(lab.follow_keeping("q1", "SELECT 2").await, answer);
    Ok(())
}

#[tokio::test]
async fn a_lost_answer_is_followed_and_the_statement_never_sent_again() -> TestResult {
    let lab = Lab::open().await?;
    lab.fake.lock().lose_answer.insert(INSERT.to_owned());
    assert_eq!(lab.run("q1", INSERT, false).await, EngineAnswer::Done);
    assert_eq!(lab.sent(), [INSERT]);
    // The engine never had it.
    let answer = class(lab.run("q2", INSERT, true).await);
    assert!(
        answer.starts_with("unknown INVALID_HANDLE.OPERATION_NOT_FOUND"),
        "{answer}"
    );
    assert_eq!(lab.sent(), [INSERT]);
    Ok(())
}

#[tokio::test]
async fn only_a_listed_error_is_definite_and_the_text_is_not_in_its_message() -> TestResult {
    let lab = Lab::open().await?;
    for (id, refusal, expected) in [
        (
            "a",
            "DELTA_CONCURRENT_APPEND",
            "failed DELTA_CONCURRENT_APPEND",
        ),
        ("b", "INTERNAL_ERROR", "unknown INTERNAL_ERROR: refused"),
        ("c", "DIVIDE_BY_ZERO", "unknown DIVIDE_BY_ZERO: refused"),
        (
            "d",
            "OPERATION_CANCELED",
            "unknown OPERATION_CANCELED: refused",
        ),
    ] {
        let refused = (INSERT.to_owned(), refusal.to_owned());
        lab.fake.lock().refuse_text.extend([refused]);
        assert_eq!(class(lab.run(id, INSERT, false).await), expected);
    }
    // A query's own run fails definitely, whatever the class.
    lab.fake.lock().refuse_text.clear();
    lab.run("q", "SELECT 2", false).await;
    {
        let mut st = lab.fake.lock();
        st.ops.retain(|id, _| id == "q");
        let refused = ("SELECT 2".to_owned(), "INTERNAL_ERROR".to_owned());
        st.refuse_text.extend([refused]);
    }
    let answer = class(lab.run("q", "SELECT 2", true).await);
    assert_eq!(answer, "failed INTERNAL_ERROR");
    Ok(())
}

#[tokio::test]
async fn a_restarted_engine_gets_no_statement_and_its_refusal_confirms_the_close() -> TestResult {
    let lab = Lab::open().await?;
    lab.fake.lock().restart();
    for follow in [false, true] {
        let answer = lab.run("q1", INSERT, follow).await;
        assert_eq!(answer, EngineAnswer::SessionNotOpen);
    }
    assert!(lab.sent().is_empty());
    assert!(lab.sessions.close(&lab.session).await);
    Ok(())
}

#[tokio::test]
async fn a_close_is_confirmed_once_and_again_and_ends_the_id() -> TestResult {
    let mut lab = Lab::open().await?;
    assert!(lab.sessions.close(&lab.session).await);
    assert!(lab.sessions.close(&lab.session).await, "closed before");
    let answer = lab.run("q1", INSERT, false).await;
    assert_eq!(answer, EngineAnswer::SessionNotOpen);
    assert!(lab.sent().is_empty());
    lab.session.engine = None;
    assert_eq!(lab.sessions.open(&lab.session).await, OpenAnswer::Gone);
    Ok(())
}

#[tokio::test]
async fn a_close_with_no_stored_side_frees_what_a_lost_open_left() -> TestResult {
    let mut lab = Lab::open().await?;
    lab.session.engine = None;
    assert!(lab.sessions.close(&lab.session).await);
    let id = lab.session.session_id.to_string();
    assert_eq!(lab.fake.lock().released_sessions, [id]);
    let answer = lab.run("q1", INSERT, false).await;
    assert_eq!(answer, EngineAnswer::SessionNotOpen);
    Ok(())
}

#[tokio::test]
async fn silence_confirms_no_close_and_an_ended_member_does() -> TestResult {
    let mut lab = Lab::open().await?;
    lab.set("UPDATE compute_members SET address = '127.0.0.1:1'")
        .await?;
    assert!(!lab.sessions.close(&lab.session).await);
    // Given up for its log writer: the engine may still run.
    lab.set("UPDATE compute_members SET state = 'failed', state_reason = 'log_writer_lost'")
        .await?;
    assert!(!lab.sessions.close(&lab.session).await);
    lab.set("UPDATE compute_members SET address = NULL").await?;
    assert!(!lab.sessions.close(&lab.session).await, "no address");
    lab.set("UPDATE compute_members SET state_reason = 'crashed'")
        .await?;
    assert!(lab.sessions.close(&lab.session).await);
    let answer = lab.run("q1", INSERT, false).await;
    assert_eq!(answer, EngineAnswer::SessionNotOpen);
    lab.session.engine = Some(EngineSession {
        server_id: "s".to_owned(),
        member_id: Uuid::now_v7(),
    });
    assert!(lab.sessions.close(&lab.session).await, "no such member");
    Ok(())
}

#[tokio::test]
async fn an_open_waits_for_a_member_and_ends_with_a_stopped_compute() -> TestResult {
    let lab = Lab::new().await?;
    lab.set("UPDATE compute_members SET accepts_new = false")
        .await?;
    assert_eq!(lab.sessions.open(&lab.session).await, OpenAnswer::NoAnswer);
    lab.set("UPDATE compute_members SET accepts_new = true, address = '127.0.0.1:1'")
        .await?;
    assert_eq!(lab.sessions.open(&lab.session).await, OpenAnswer::NoAnswer);
    lab.set("UPDATE computes SET desired_state = 'stopped'")
        .await?;
    assert_eq!(lab.sessions.open(&lab.session).await, OpenAnswer::Gone);
    assert!(lab.sessions.close(&lab.session).await);
    Ok(())
}

/// A start that waits for its slot keeps `desired_state = 'stopped'`: the open waits for the member, until the start
/// is over.
#[tokio::test]
async fn an_open_waits_for_a_start_that_has_no_slot_yet() -> TestResult {
    let lab = Lab::new().await?;
    lab.set("UPDATE compute_members SET state = 'stopped', accepts_new = false")
        .await?;
    lab.set("UPDATE computes SET desired_state = 'stopped'")
        .await?;
    lab.set(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id, start_cause, start_turn) \
         SELECT org_id, workspace_id, id, 'start', 1 FROM computes",
    )
    .await?;
    assert_eq!(lab.sessions.open(&lab.session).await, OpenAnswer::NoAnswer);
    // A member of the last run that still serves is not the one the start will bring.
    lab.set("UPDATE compute_members SET state = 'running', accepts_new = true")
        .await?;
    assert_eq!(lab.sessions.open(&lab.session).await, OpenAnswer::NoAnswer);
    // The start gets its slot.
    lab.set("UPDATE computes SET desired_state = 'running'")
        .await?;
    assert!(matches!(
        lab.sessions.open(&lab.session).await,
        OpenAnswer::Open(_)
    ));
    Ok(())
}

/// A start that ended without a slot, and a deleted compute, end the open.
#[tokio::test]
async fn an_open_ends_with_a_start_that_got_no_slot() -> TestResult {
    let lab = Lab::new().await?;
    lab.set("UPDATE compute_members SET state = 'stopped', accepts_new = false")
        .await?;
    lab.set("UPDATE computes SET desired_state = 'stopped'")
        .await?;
    lab.set(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id, start_cause, start_turn) \
         SELECT org_id, workspace_id, id, 'start', 1 FROM computes",
    )
    .await?;
    assert_eq!(lab.sessions.open(&lab.session).await, OpenAnswer::NoAnswer);
    // A person's stop clears the cause at once; the turn stays until the next pass.
    lab.set("UPDATE compute_claims SET start_cause = NULL")
        .await?;
    assert_eq!(lab.sessions.open(&lab.session).await, OpenAnswer::Gone);
    lab.set("UPDATE compute_claims SET start_turn = NULL")
        .await?;
    assert_eq!(lab.sessions.open(&lab.session).await, OpenAnswer::Gone);
    lab.set("UPDATE compute_claims SET start_cause = 'start', start_turn = 2")
        .await?;
    lab.set("UPDATE computes SET deleted_at = now(), start_refusal = 'deleted'")
        .await?;
    assert_eq!(lab.sessions.open(&lab.session).await, OpenAnswer::Gone);
    Ok(())
}

#[tokio::test]
async fn an_open_asks_for_the_run_as_identity_each_time() -> TestResult {
    let lab = Lab::open().await?;
    let s = &lab.session;
    let question = (s.org_id, s.run_as, s.workspace_id, s.compute_id);
    assert_eq!(lab.access.asked(), [question]);
    // Deactivated, or without `RUN`, since the run was placed. An open that another copy repeats asks too.
    let denied = RunDecision::Denied {
        chain: serde_json::json!([]),
    };
    for refused in [RunDecision::Hidden, denied] {
        lab.access.answer(Ok(refused));
        match lab.sessions.open(s).await {
            OpenAnswer::Failed { class, message } => {
                assert_eq!(class, RUN_AS_NOT_ALLOWED);
                assert!(!message.contains(&s.run_as.to_string()));
            }
            other => return Err(format!("{other:?}").into()),
        }
    }
    // A denial is recorded by the decision; a hidden compute by the open, which answers nothing without its record.
    assert_eq!(lab.access.hidden(), [question]);
    lab.access.answer(Ok(RunDecision::Hidden));
    lab.access
        .recording(Err(ApiError::new(ErrorCode::Unavailable, "down")));
    assert_eq!(lab.sessions.open(s).await, OpenAnswer::NoAnswer);
    lab.access
        .answer(Err(ApiError::new(ErrorCode::Unavailable, "down")));
    assert_eq!(lab.sessions.open(s).await, OpenAnswer::NoAnswer);
    assert_eq!(lab.access.asked(), [question; 5]);
    assert!(lab.sent().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_refused_identity_reaches_no_engine() -> TestResult {
    let lab = Lab::new().await?;
    lab.access.answer(Ok(RunDecision::Hidden));
    let answer = lab.sessions.open(&lab.session).await;
    assert!(matches!(answer, OpenAnswer::Failed { .. }), "{answer:?}");
    // Nothing is open under the id, so a run finds none.
    let mut session = lab.session.clone();
    session.engine = Some(EngineSession {
        server_id: "s".to_owned(),
        member_id: lab.member,
    });
    let parameters = BTreeMap::new();
    let statement = TaskStatement {
        query_id: "q1",
        sql: INSERT,
        parameters: &parameters,
        follow: false,
        capture: None,
    };
    let answer = lab.sessions.run(&session, statement).await;
    assert_ne!(answer, EngineAnswer::Done);
    assert!(lab.sent().is_empty());
    Ok(())
}

#[tokio::test]
async fn an_engine_without_the_mode_gets_no_statement() -> TestResult {
    let mut lab = Lab::new().await?;
    lab.fake.lock().without_no_paths = true;
    match lab.sessions.open(&lab.session).await {
        OpenAnswer::Failed { class, .. } => assert_eq!(class, ENGINE_NOT_READ_ONLY),
        other => return Err(format!("{other:?}").into()),
    }
    lab.session.engine = Some(EngineSession {
        server_id: "s".to_owned(),
        member_id: lab.member,
    });
    let answer = class(lab.run("q1", INSERT, false).await);
    assert_eq!(answer, format!("failed {ENGINE_NOT_READ_ONLY}"));
    assert!(lab.sent().is_empty());
    // After it was sent, the same refusal leaves a doubt.
    let answer = class(lab.run("q1", INSERT, true).await);
    assert!(answer.starts_with("unknown "), "{answer}");
    Ok(())
}

/// Nothing is sent before the member answered, so a member out of reach leaves no doubt.
#[tokio::test]
async fn a_statement_waits_for_its_member_and_is_then_sent_once() -> TestResult {
    let lab = Lab::open().await?;
    lab.set("UPDATE compute_members SET backend_ref = jsonb_build_object('a', address), address = '127.0.0.1:1'")
        .await?;
    let (answer, moved) = tokio::join!(lab.run("q1", INSERT, false), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let sent = lab.sent();
        lab.set("UPDATE compute_members SET address = backend_ref->>'a'")
            .await?;
        Ok::<_, Box<dyn Error>>(sent)
    });
    assert!(moved?.is_empty());
    assert_eq!(answer, EngineAnswer::Done);
    assert_eq!(lab.sent(), [INSERT]);
    Ok(())
}

/// The compute ends while a query runs: nothing was written, so a retry may follow.
#[tokio::test]
async fn a_cancel_reaches_both_operations_and_a_query_on_an_ended_member_is_definite() -> TestResult
{
    let lab = Lab::open().await?;
    lab.run("q1", "SELECT 1", false).await;
    {
        let mut st = lab.fake.lock();
        assert_eq!(st.ops.len(), 2);
        for (id, op) in &mut st.ops {
            op.state = OPERATION_STATE_RUNNING;
            if id != "q1" {
                // No end yet: each stream is cut and attached again.
                op.responses.truncate(1);
            }
        }
    }
    let attached = lab.fake.lock().reattaches.len();
    let (answer, ended) = tokio::join!(lab.run("q1", "SELECT 1", true), async {
        // Only once the follower is attached do the cancel and the member's end reach it.
        while lab.fake.lock().reattaches.len() == attached {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        lab.sessions.cancel(&lab.session, "q1").await;
        {
            let st = lab.fake.lock();
            for op in st.ops.values() {
                assert_eq!(op.state, OPERATION_STATE_CANCELLED);
            }
        }
        lab.set("UPDATE compute_members SET state = 'failed', state_reason = 'crashed'")
            .await
    });
    ended?;
    assert_eq!(class(answer), format!("failed {TASK_COMPUTE_GONE}"));
    Ok(())
}

/// Checks a graph of two files in a new session.
async fn check(lab: &Lab) -> GraphAnswer {
    let files = BTreeMap::from([
        (
            "a.sql".to_owned(),
            "CREATE MATERIALIZED VIEW a AS SELECT 1".to_owned(),
        ),
        (
            "b.sql".to_owned(),
            "CREATE MATERIALIZED VIEW b AS SELECT 2".to_owned(),
        ),
    ]);
    let graph = GraphText {
        catalog: Some("main"),
        schema: Some("sales"),
        settings: &BTreeMap::from([("spark.sql.ansi.enabled".to_owned(), "true".to_owned())]),
        storage: "s3://bucket/pipelines/p",
        files: &files,
    };
    lab.sessions.check_graph(&lab.session, graph).await
}

fn events(messages: &[&str]) -> Vec<String> {
    messages.iter().map(|m| (*m).to_owned()).collect()
}

/// How many checks are on record.
async fn records(lab: &Lab) -> Result<i64, Box<dyn std::error::Error>> {
    let (org, ws) = (lab.session.org_id, lab.session.workspace_id);
    let mut tx = lab.db.store.workspace(org, ws).await?;
    let count = sqlx::query_scalar("SELECT count(*) FROM pipeline_checks")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    Ok(count)
}

/// Puts a check on record under this id, for this long.
async fn on_record(lab: &Lab, id: Uuid, seconds: f64) -> TestResult {
    let (org, ws) = (lab.session.org_id, lab.session.workspace_id);
    let mut tx = lab.db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO pipeline_checks (org_id, workspace_id, id, member_id, principal, expires_at) \
         VALUES ($1, $2, $3, $3, $3, now() + make_interval(secs => $4))",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .bind(seconds)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// How many sessions were opened and how many of them are released.
fn sessions(lab: &Lab) -> (usize, usize) {
    let st = lab.fake.lock();
    (st.sessions.len(), st.released_sessions.len())
}

#[tokio::test]
async fn a_graph_is_defined_file_by_file_and_planned_without_a_run() -> TestResult {
    let lab = Lab::new().await?;
    lab.fake.lock().pipeline_events = events(&["Plan: {}", "Run is COMPLETED."]);
    assert_eq!(
        check(&lab).await,
        GraphAnswer::Planned(events(&["Plan: {}"]))
    );
    let commands = lab.fake.lock().pipelines.clone();
    let [create, a, b, start] = commands.as_slice() else {
        return Err(format!("{commands:?}").into());
    };
    let create = create.create_dataflow_graph.clone().unwrap_or_default();
    assert_eq!(create.default_catalog.as_deref(), Some("main"));
    assert_eq!(create.default_database.as_deref(), Some("sales"));
    let settings = [("spark.sql.ansi.enabled".to_owned(), "true".to_owned())];
    assert_eq!(create.sql_conf, settings.into());
    for (command, path) in [(a, "a.sql"), (b, "b.sql")] {
        let file = command
            .define_sql_graph_elements
            .clone()
            .unwrap_or_default();
        assert_eq!(file.dataflow_graph_id.as_deref(), Some("graph-1"));
        assert_eq!(file.sql_file_path.as_deref(), Some(path));
        assert!(file.sql_text.is_some_and(|t| t.starts_with("CREATE")));
    }
    let start = start.start_run.clone().unwrap_or_default();
    assert_eq!(start.dry, Some(true), "a check never starts a run");
    assert_eq!(start.storage.as_deref(), Some("s3://bucket/pipelines/p"));
    assert_eq!(sessions(&lab).1, 1, "the session is closed");
    assert_eq!(records(&lab).await?, 0, "no record is left");
    Ok(())
}

#[tokio::test]
async fn a_refused_file_is_named_and_the_session_closed() -> TestResult {
    let lab = Lab::new().await?;
    lab.fake
        .lock()
        .refuse_pipeline
        .insert("b.sql".to_owned(), "PARSE_SYNTAX_ERROR".to_owned());
    let GraphAnswer::Refused {
        class,
        message,
        file,
    } = check(&lab).await
    else {
        return Err("not refused".into());
    };
    assert_eq!(class, "PARSE_SYNTAX_ERROR");
    assert_eq!(file.as_deref(), Some("b.sql"));
    assert!(!message.contains("== SQL"), "{message}");
    let commands = lab.fake.lock().pipelines.clone();
    assert!(commands.iter().all(|c| c.start_run.is_none()));
    assert_eq!(sessions(&lab).1, 1, "the session is closed");
    assert_eq!(records(&lab).await?, 0, "no record is left");
    Ok(())
}

#[tokio::test]
async fn a_refused_plan_is_no_one_files() -> TestResult {
    let lab = Lab::new().await?;
    {
        let mut st = lab.fake.lock();
        st.pipeline_events = events(&["Plan: {}"]);
        st.refuse_pipeline
            .insert(String::new(), "TABLE_OR_VIEW_NOT_FOUND".to_owned());
    }
    let answer = check(&lab).await;
    assert!(
        matches!(&answer, GraphAnswer::Refused { class, file: None, .. } if class == "TABLE_OR_VIEW_NOT_FOUND"),
        "{answer:?}"
    );
    assert_eq!(sessions(&lab).1, 1, "the session is closed");
    assert_eq!(records(&lab).await?, 0, "no record is left");
    Ok(())
}

#[tokio::test]
async fn a_plan_without_its_end_is_no_answer() -> TestResult {
    for cut in [true, false] {
        let lab = Lab::new().await?;
        {
            let mut st = lab.fake.lock();
            st.pipeline_events = events(&["Plan: {}"]);
            st.cut_pipeline = cut;
        }
        assert_eq!(check(&lab).await, GraphAnswer::NoAnswer, "cut: {cut}");
        assert_eq!(sessions(&lab).1, 1, "the session is closed");
        assert_eq!(records(&lab).await?, 0, "no record is left");
    }
    Ok(())
}

/// Without its record the catalog would refuse the engine every name, so nothing is sent.
#[tokio::test]
async fn a_check_that_cannot_be_recorded_sends_nothing() -> TestResult {
    let lab = Lab::new().await?;
    on_record(&lab, lab.session.session_id, 60.0).await?;
    assert_eq!(check(&lab).await, GraphAnswer::NoAnswer);
    assert!(lab.fake.lock().pipelines.is_empty());
    assert_eq!(sessions(&lab).1, 1, "the session is closed");
    Ok(())
}

#[tokio::test]
async fn a_check_removes_the_records_whose_time_is_over() -> TestResult {
    let lab = Lab::new().await?;
    lab.fake.lock().pipeline_events = events(&["Plan: {}", "Run is COMPLETED."]);
    on_record(&lab, Uuid::now_v7(), -1.0).await?;
    on_record(&lab, Uuid::now_v7(), 60.0).await?;
    assert!(matches!(check(&lab).await, GraphAnswer::Planned(_)));
    assert_eq!(records(&lab).await?, 1, "the other open check stays");
    Ok(())
}

#[tokio::test]
async fn an_identity_that_may_not_run_checks_nothing() -> TestResult {
    let lab = Lab::new().await?;
    lab.access.answer(Ok(RunDecision::Hidden));
    let answer = check(&lab).await;
    assert!(
        matches!(&answer, GraphAnswer::Refused { class, file: None, .. } if class == RUN_AS_NOT_ALLOWED),
        "{answer:?}"
    );
    assert!(lab.fake.lock().pipelines.is_empty());
    assert_eq!(lab.access.hidden().len(), 1);
    Ok(())
}
