// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`ConnectEngine`] against the engine client's in-process fake Spark Connect server: each engine answer as the
//! statement routes read it. No database.

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use krishiv_platform_api::{TraceContext, trace};
use krishiv_platform_computes::statement_api::{
    ActAs, CancelAnswer, ConnectEngine, ENGINE_NOT_READ_ONLY, ENGINE_NOT_READ_ONLY_MESSAGE,
    ERROR_LOST, EngineReattach, NO_PATH_GRANT_MESSAGE, NOT_BY_NAME, NOT_BY_NAME_MESSAGE, Progress,
    READ_ONLY, READ_ONLY_MESSAGE, READ_ONLY_POSITION_MESSAGE, STATEMENT_GROUPS, StatementEngine,
    StatementSigner, Submission, Submitted, Target, WRITE_GROUPS,
};
use krishiv_platform_computes::statements::{
    End, HeldOperation, OUTCOME_UNKNOWN, Reattach, Reattached,
};
use krishiv_platform_engine_client::SessionMode;
use krishiv_platform_engine_client::fake::{self, Fake};
use krishiv_platform_engine_client::proto::{
    Literal, OPERATION_STATE_SUCCEEDED, OPERATION_STATE_TERMINATING,
};
use krishiv_platform_engine_client::{ParamValue, Parameters};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::SupportId;
use uuid::Uuid;

/// Every operation is kept far more often than any timeout a test sets.
const KEEP: Duration = Duration::from_millis(100);

type TestResult = Result<(), Box<dyn Error>>;

async fn engine() -> Result<(Fake, ConnectEngine, Target), Box<dyn Error>> {
    let (fake, address) = fake::serve().await?;
    let target = Target {
        member_id: Uuid::now_v7(),
        address: address.to_string(),
        principal: Uuid::now_v7(),
        session_id: Uuid::now_v7(),
        operation_id: Uuid::now_v7(),
        mode: SessionMode::Read,
        engine_handle: None,
        act_as: None,
    };
    Ok((fake, ConnectEngine::plain(KEEP), target))
}

fn submission(target: &Target, text: &str) -> Submission {
    Submission {
        target: target.clone(),
        text: text.to_owned(),
        catalog: None,
        schema: None,
        parameters: Default::default(),
        trace: None,
    }
}

#[tokio::test]
async fn a_repeat_attaches_another_text_is_known_and_a_released_one_abandoned() -> TestResult {
    let (fake, engine, target) = engine().await?;
    let s = submission(&target, "SELECT 1");
    assert_eq!(
        engine.submit(&s).await?,
        Submitted::Accepted {
            engine_handle: None
        }
    );
    {
        let st = fake.lock();
        assert_eq!(st.executes.len(), 1);
        assert_eq!(
            st.executes[0].0,
            target.principal.to_string(),
            "the owner is the session's user"
        );
        assert!(st.executes[0].2, "reattachable");
        assert!(
            st.ops.contains_key(&target.operation_id.to_string()),
            "under the row's operation id"
        );
    }
    assert_eq!(
        engine.submit(&s).await?,
        Submitted::Accepted {
            engine_handle: None
        },
        "the same text attaches to its operation"
    );
    assert_eq!(fake.lock().ops.len(), 1);
    let other = submission(&target, "SELECT 2");
    assert_eq!(engine.submit(&other).await?, Submitted::Known);
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.released = true;
    }
    assert_eq!(engine.submit(&s).await?, Submitted::Abandoned);
    Ok(())
}

/// Another attach of the operation ends the first call's stream: the engine has the statement and refused nothing.
#[tokio::test]
async fn a_submit_whose_stream_was_taken_over_is_known() -> TestResult {
    let (fake, engine, target) = engine().await?;
    fake.lock().refuse_text.insert(
        "SELECT 1".to_owned(),
        "INVALID_CURSOR.DISCONNECTED".to_owned(),
    );
    let answer = engine.submit(&submission(&target, "SELECT 1")).await?;
    assert_eq!(answer, Submitted::Known);
    Ok(())
}

#[tokio::test]
async fn a_refusal_keeps_class_sqlstate_and_position() -> TestResult {
    let (_fake, engine, target) = engine().await?;
    let Submitted::Refused(f) = engine.submit(&submission(&target, "SELEX 1")).await? else {
        return Err("expected a refusal".into());
    };
    assert_eq!(f.class, "PARSE_SYNTAX_ERROR");
    assert_eq!(
        f.sqlstate.map(|s| s.as_str().to_owned()).as_deref(),
        Some("42601")
    );
    assert_eq!((f.start, f.stop), (Some(0), Some(4)));
    assert_eq!(f.message, "syntax error at 'SELEX'");
    Ok(())
}

#[tokio::test]
async fn no_error_info_or_no_member_is_no_answer() -> TestResult {
    let (_fake, engine, target) = engine().await?;
    assert!(
        engine
            .submit(&submission(&target, "NO INFO"))
            .await
            .is_err()
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let gone = Target {
        address: listener.local_addr()?.to_string(),
        ..target
    };
    drop(listener);
    assert!(engine.progress(&gone, Duration::ZERO).await.is_err());
    assert!(engine.cancel(&gone).await.is_err());
    Ok(())
}

/// The engine's trace of a statement continues the request's: every call of the submit carries it. A statement no
/// request started carries none.
#[tokio::test]
async fn a_submit_carries_the_trace_of_its_request() -> TestResult {
    let (fake, engine, target) = engine().await?;
    let context = TraceContext::root(SupportId::from_bytes([7; 16])?);
    let traced = Submission {
        trace: Some(context),
        schema: Some("sales".to_owned()),
        ..submission(&target, "SELECT 1")
    };
    engine.submit(&traced).await?;
    let sent = Some(context.traceparent_text());
    assert_eq!(
        fake.lock().traces,
        [sent.clone(), sent],
        "the USE and the statement"
    );

    let (fake, engine, target) = self::engine().await?;
    engine.submit(&submission(&target, "SELECT 1")).await?;
    assert_eq!(fake.lock().traces, [None]);
    Ok(())
}

/// A later call on a statement carries the trace of the request that makes it, not of the one that started the
/// statement; a call no request waits for carries none.
#[tokio::test]
async fn a_later_call_carries_the_trace_of_its_own_request() -> TestResult {
    let (fake, engine, target) = engine().await?;
    let started = TraceContext::root(SupportId::from_bytes([7; 16])?);
    let traced = Submission {
        trace: Some(started),
        ..submission(&target, "SELECT 1")
    };
    engine.submit(&traced).await?;

    let later = TraceContext::root(SupportId::from_bytes([8; 16])?);
    fake.lock().all_traces.clear();
    trace::within(later, engine.progress(&target, Duration::ZERO)).await?;
    trace::within(later, engine.cancel(&target)).await?;
    let sent = std::mem::take(&mut fake.lock().all_traces);
    assert!(sent.len() >= 2, "{sent:?}");
    let own = Some(later.traceparent_text());
    assert!(sent.iter().all(|t| *t == own), "{sent:?}");

    engine.release(&target).await;
    let sent = std::mem::take(&mut fake.lock().all_traces);
    assert!(!sent.is_empty());
    assert!(sent.iter().all(Option::is_none), "{sent:?}");
    Ok(())
}

/// Signs a token that spells what it was asked for, or none when `refuse`.
struct Spelling {
    refuse: bool,
}

impl StatementSigner for Spelling {
    fn assertion(
        &self,
        member_id: Uuid,
        principal: Uuid,
        groups: &[&str],
        act_as: ActAs,
    ) -> Option<String> {
        let at = act_as.submitted.duration_since(UNIX_EPOCH).ok()?.as_secs();
        (!self.refuse).then(|| {
            format!(
                "{member_id}.{principal}.{}.{}.{at}",
                groups.join(","),
                act_as.statement_id
            )
        })
    }
}

fn spelled(target: &Target, act_as: ActAs, groups: &[&str]) -> String {
    let at = act_as
        .submitted
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!(
        "{}.{}.{}.{}.{at}",
        target.member_id,
        target.principal,
        groups.join(","),
        act_as.statement_id
    )
}

#[tokio::test]
async fn a_statement_targets_every_call_carries_its_signed_assertion() -> TestResult {
    let (fake, _, target) = engine().await?;
    let engine = ConnectEngine::plain_signing(Arc::new(Spelling { refuse: false }), KEEP);
    let act_as = ActAs {
        statement_id: Uuid::now_v7(),
        submitted: UNIX_EPOCH + Duration::from_secs(1_800_000_000),
    };
    let target = Target {
        act_as: Some(act_as),
        ..target
    };
    let s = Submission {
        catalog: Some("main".to_owned()),
        ..submission(&target, "SELECT 1")
    };
    engine.submit(&s).await?;
    engine.progress(&target, Duration::ZERO).await?;
    let read = spelled(&target, act_as, STATEMENT_GROUPS);
    {
        let st = fake.lock();
        assert!(st.assertions.len() >= 3);
        assert!(
            st.assertions
                .iter()
                .all(|a| a.as_deref() == Some(read.as_str()))
        );
    }
    // Asking whether the member takes writes names the writes group, and its assertion names the same.
    let before = fake.lock().assertions.len();
    let _ = engine.takes_writes(&target).await;
    let write = spelled(&target, act_as, WRITE_GROUPS);
    let st = fake.lock();
    assert!(st.assertions.len() > before);
    assert!(
        st.assertions[before..]
            .iter()
            .all(|a| a.as_deref() == Some(write.as_str()))
    );
    Ok(())
}

/// A session whose id carries a mark of its principal's rights acts with one more group, made from the mark, in every
/// call, and the signed assertion names the same groups as the header.
#[tokio::test]
async fn a_marked_session_acts_with_its_rights_group_in_every_call() -> TestResult {
    let (fake, _, target) = engine().await?;
    let engine = ConnectEngine::plain_signing(Arc::new(Spelling { refuse: false }), KEEP);
    let act_as = ActAs {
        statement_id: Uuid::now_v7(),
        submitted: UNIX_EPOCH + Duration::from_secs(1_800_000_000),
    };
    let session = Uuid::from_u128(0x0190_0000_0000_8000_8000_0000_00ab_01ff);
    let target = Target {
        session_id: session,
        act_as: Some(act_as),
        ..target
    };
    engine.submit(&submission(&target, "RUNNING")).await?;
    engine.progress(&target, Duration::ZERO).await?;
    engine.cancel(&target).await?;
    engine.release(&target).await;
    let rights = "krishiv-platform-rights-00ab01ff";
    let groups: Vec<&str> = STATEMENT_GROUPS.iter().copied().chain([rights]).collect();
    let st = fake.lock();
    assert!(st.identities.len() >= 4, "{:?}", st.identities);
    let who = format!("{}|{}", target.principal, groups.join(","));
    assert!(
        st.identities.iter().all(|i| *i == who),
        "{:?}",
        st.identities
    );
    let signed = spelled(&target, act_as, &groups);
    assert!(
        st.assertions
            .iter()
            .all(|a| a.as_deref() == Some(signed.as_str())),
        "{:?}",
        st.assertions
    );
    Ok(())
}

#[tokio::test]
async fn no_assertion_without_a_statement_or_a_signature() -> TestResult {
    let (fake, _, target) = engine().await?;
    // A member_token member's target: the signer is never asked.
    let signing = ConnectEngine::plain_signing(Arc::new(Spelling { refuse: false }), KEEP);
    signing.submit(&submission(&target, "SELECT 1")).await?;
    // A statement the signer cannot sign for now: the call goes without a token.
    let refusing = ConnectEngine::plain_signing(Arc::new(Spelling { refuse: true }), KEEP);
    let acting = Target {
        operation_id: Uuid::now_v7(),
        act_as: Some(ActAs {
            statement_id: Uuid::now_v7(),
            submitted: SystemTime::now(),
        }),
        ..target.clone()
    };
    refusing.submit(&submission(&acting, "SELECT 1")).await?;
    // An engine with no signer sends none either.
    let unsigned = ConnectEngine::plain(KEEP);
    let other = Target {
        operation_id: Uuid::now_v7(),
        ..acting
    };
    unsigned.submit(&submission(&other, "SELECT 1")).await?;
    let st = fake.lock();
    assert!(st.assertions.len() >= 3);
    assert!(st.assertions.iter().all(Option::is_none));
    Ok(())
}

#[tokio::test]
async fn catalog_and_schema_go_first_as_use() -> TestResult {
    let (fake, engine, target) = engine().await?;
    let s = Submission {
        catalog: Some("main".to_owned()),
        schema: Some("sal`es".to_owned()),
        ..submission(&target, "SELECT 1")
    };
    assert_eq!(
        engine.submit(&s).await?,
        Submitted::Accepted {
            engine_handle: None
        }
    );
    let st = fake.lock();
    assert_eq!(
        st.queries,
        vec!["USE `main`.`sal``es`".to_owned(), "SELECT 1".to_owned()]
    );
    assert!(
        !st.executes[0].2,
        "USE is its own operation, not reattachable"
    );
    Ok(())
}

#[tokio::test]
async fn a_refused_use_has_no_position_in_the_statement() -> TestResult {
    let (_fake, engine, target) = engine().await?;
    let s = Submission {
        schema: Some("refused".to_owned()),
        ..submission(&target, "SELECT 1")
    };
    let Submitted::Refused(f) = engine.submit(&s).await? else {
        return Err("expected a refusal".into());
    };
    assert_eq!(f.class, "PARSE_SYNTAX_ERROR");
    assert_eq!((f.start, f.stop), (None, None));
    Ok(())
}

/// What a read-only session refuses is said in the platform's words, not the engine's.
#[tokio::test]
async fn a_read_only_refusal_has_the_platforms_class_and_words() -> TestResult {
    let (_fake, engine, target) = engine().await?;
    let Submitted::Refused(f) = engine.submit(&submission(&target, "READ PATH")).await? else {
        return Err("expected a refusal".into());
    };
    assert_eq!(
        (f.class.as_str(), f.message.as_str()),
        (READ_ONLY, READ_ONLY_MESSAGE)
    );
    let s = Submission {
        catalog: Some("lake".to_owned()),
        schema: Some("sales".to_owned()),
        ..submission(&target, "SELECT 1")
    };
    let Submitted::Refused(f) = engine.submit(&s).await? else {
        return Err("expected a refusal".into());
    };
    assert_eq!(f.class, "KRISHIV_UNSUPPORTED_FEATURE");
    assert!(f.message.contains("Leave out `schema`"), "{}", f.message);
    // That advice is for the pair: a `schema` alone keeps the engine's words.
    let s = Submission {
        schema: Some("unsupported".to_owned()),
        ..submission(&target, "SELECT 1")
    };
    let Submitted::Refused(f) = engine.submit(&s).await? else {
        return Err("expected a refusal".into());
    };
    assert_eq!(f.class, "KRISHIV_UNSUPPORTED_FEATURE");
    assert!(f.message.contains("declared catalog"), "{}", f.message);
    Ok(())
}

/// A statement that may write runs in a no-paths session under the writes group, and nothing else ever does; what that
/// session refuses is said in the platform's words.
#[tokio::test]
async fn a_writing_statement_names_the_mode_and_the_writes_group_in_every_call() -> TestResult {
    let (fake, engine, read) = engine().await?;
    let target = Target {
        mode: SessionMode::Write,
        ..read.clone()
    };
    assert!(
        engine.takes_writes(&read).await?,
        "whatever mode the target has"
    );
    let sent = engine.submit(&submission(&target, "RUNNING")).await?;
    assert!(matches!(sent, Submitted::Accepted { .. }), "{sent:?}");
    engine.progress(&target, Duration::ZERO).await?;
    engine.cancel(&target).await?;
    engine.release(&target).await;
    {
        let st = fake.lock();
        let writes = format!("{}|{}", target.principal, WRITE_GROUPS.join(","));
        assert!(
            st.identities.iter().all(|i| *i == writes),
            "{:?}",
            st.identities
        );
        assert!(st.read_only.iter().all(Option::is_none));
        assert!(st.no_paths.iter().all(|v| v.as_deref() == Some("true")));
    }
    let path = Target {
        session_id: Uuid::now_v7(),
        operation_id: Uuid::now_v7(),
        ..target
    };
    let Submitted::Refused(f) = engine.submit(&submission(&path, "WRITE PATH")).await? else {
        return Err("expected a refusal".into());
    };
    assert_eq!(
        (f.class.as_str(), f.message.as_str()),
        (NOT_BY_NAME, NOT_BY_NAME_MESSAGE)
    );
    // The engine's text names the server's folder and the principal's id; the person is told what to write instead.
    let own = Target {
        session_id: Uuid::now_v7(),
        operation_id: Uuid::now_v7(),
        ..path
    };
    let Submitted::Refused(f) = engine.submit(&submission(&own, "WRITE OWN FILES")).await? else {
        return Err("expected a refusal".into());
    };
    assert_eq!(
        (f.class.as_str(), f.message.as_str()),
        ("KRISHIV_INSUFFICIENT_PERMISSIONS", NO_PATH_GRANT_MESSAGE)
    );
    Ok(())
}

/// An engine without no-paths sessions, and a member that refuses the writes group, take no writes; a writing
/// statement sent there all the same is refused before its text. No answer is no answer.
#[tokio::test]
async fn a_member_without_writing_sessions_is_told_apart_from_a_silent_one() -> TestResult {
    let (fake, engine, target) = engine().await?;
    fake.lock().without_no_paths = true;
    assert!(!engine.takes_writes(&target).await?);
    let writes = Target {
        mode: SessionMode::Write,
        ..target.clone()
    };
    let Submitted::Refused(f) = engine
        .submit(&submission(&writes, "INSERT INTO t VALUES (1)"))
        .await?
    else {
        return Err("expected a refusal".into());
    };
    assert_eq!(f.class, ENGINE_NOT_READ_ONLY);
    assert!(fake.lock().queries.is_empty());
    {
        let mut st = fake.lock();
        st.without_no_paths = false;
        st.refuse_status = true;
    }
    assert!(!engine.takes_writes(&target).await?);
    let silent = Target {
        address: "127.0.0.1:1".to_owned(),
        ..target
    };
    assert!(engine.takes_writes(&silent).await.is_err());
    Ok(())
}

/// A refused `catalog` or `schema` is told apart from a refused text, which is not sent.
#[tokio::test]
async fn a_read_only_refusal_of_the_catalog_says_to_leave_it_out() -> TestResult {
    let (fake, engine, target) = engine().await?;
    for (catalog, schema) in [
        (Some("readonly"), None),
        (Some("readonly"), Some("sales")),
        (None, Some("readonly")),
    ] {
        let s = Submission {
            catalog: catalog.map(str::to_owned),
            schema: schema.map(str::to_owned),
            ..submission(&target, "SELECT 1")
        };
        let Submitted::Refused(f) = engine.submit(&s).await? else {
            return Err(format!("{catalog:?} {schema:?}: expected a refusal").into());
        };
        assert_eq!(
            (f.class.as_str(), f.message.as_str()),
            (READ_ONLY, READ_ONLY_POSITION_MESSAGE),
            "{catalog:?} {schema:?}"
        );
    }
    assert!(!fake.lock().queries.contains(&"SELECT 1".to_owned()));
    Ok(())
}

/// An engine that does not confirm a read-only session is sent no text, whatever the request; a statement it
/// already had has no answer.
#[tokio::test]
async fn an_engine_without_read_only_sessions_runs_no_statement() -> TestResult {
    let (fake, engine, target) = engine().await?;
    fake.lock().no_read_only = true;
    for (catalog, schema) in [(None, None), (Some("c"), None), (Some("c"), Some("s"))] {
        let s = Submission {
            catalog: catalog.map(str::to_owned),
            schema: schema.map(str::to_owned),
            ..submission(&target, "SELECT 1")
        };
        let Submitted::Refused(f) = engine.submit(&s).await? else {
            return Err("expected a refusal".into());
        };
        assert_eq!(
            (f.class.as_str(), f.message.as_str()),
            (ENGINE_NOT_READ_ONLY, ENGINE_NOT_READ_ONLY_MESSAGE)
        );
    }
    {
        let st = fake.lock();
        assert!(st.queries.is_empty() && st.executes.is_empty() && st.catalogs.is_empty());
    }
    fake.lock().no_read_only = false;
    engine.submit(&submission(&target, "SELECT 1")).await?;
    fake.lock().no_read_only = true;
    assert!(engine.progress(&target, Duration::ZERO).await.is_err());
    Ok(())
}

#[tokio::test]
async fn progress_reads_each_end_and_waits_while_running() -> TestResult {
    let (_fake, engine, target) = engine().await?;
    assert_eq!(
        engine.progress(&target, Duration::ZERO).await?,
        Progress::Unknown
    );
    engine.submit(&submission(&target, "SELECT 1")).await?;
    assert_eq!(
        engine.progress(&target, Duration::ZERO).await?,
        Progress::Succeeded { row_count: None }
    );

    let running = Target {
        operation_id: Uuid::now_v7(),
        ..target.clone()
    };
    engine.submit(&submission(&running, "RUNNING")).await?;
    let started = std::time::Instant::now();
    assert_eq!(
        engine
            .progress(&running, Duration::from_millis(450))
            .await?,
        Progress::Running
    );
    assert!(
        started.elapsed() >= Duration::from_millis(450),
        "it waited its bound"
    );

    let failing = Target {
        operation_id: Uuid::now_v7(),
        ..target
    };
    engine.submit(&submission(&failing, "FAIL LATER")).await?;
    let Progress::Failed(f) = engine.progress(&failing, Duration::ZERO).await? else {
        return Err("expected a failure".into());
    };
    assert_eq!(f.class, "DIVIDE_BY_ZERO");
    assert_eq!(
        f.sqlstate.map(|s| s.as_str().to_owned()).as_deref(),
        Some("22012")
    );
    Ok(())
}

#[tokio::test]
async fn cancel_says_cancelled_ended_or_unknown() -> TestResult {
    let (_fake, engine, target) = engine().await?;
    assert_eq!(engine.cancel(&target).await?, CancelAnswer::Unknown);
    engine.submit(&submission(&target, "RUNNING")).await?;
    assert_eq!(engine.cancel(&target).await?, CancelAnswer::Cancelled);
    assert_eq!(
        engine.progress(&target, Duration::ZERO).await?,
        Progress::Cancelled
    );
    assert_eq!(engine.cancel(&target).await?, CancelAnswer::AlreadyEnded);
    Ok(())
}

#[tokio::test]
async fn a_long_statement_and_its_result_outlive_the_engines_detached_timeout() -> TestResult {
    let (fake, engine, target) = engine().await?;
    fake.lock().detached_timeout = Some(Duration::from_millis(500));
    engine.submit(&submission(&target, "RUNNING")).await?;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        engine.progress(&target, Duration::ZERO).await?,
        Progress::Running
    );
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.state = OPERATION_STATE_SUCCEEDED;
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        engine.progress(&target, Duration::ZERO).await?,
        Progress::Succeeded { row_count: None }
    );
    assert!(!fake.lock().ops[&target.operation_id.to_string()].released);
    Ok(())
}

#[tokio::test]
async fn a_submit_outlives_a_caller_that_stopped_waiting() -> TestResult {
    let (_fake, engine, target) = engine().await?;
    let s = submission(&target, "SLOW");
    let waited = tokio::time::timeout(Duration::from_millis(150), engine.submit(&s)).await;
    assert!(waited.is_err(), "the caller gave up first");
    tokio::time::sleep(fake::SLOW * 2).await;
    assert_eq!(
        engine.progress(&target, Duration::ZERO).await?,
        Progress::Running
    );
    Ok(())
}

fn held(target: &Target) -> HeldOperation {
    HeldOperation {
        org_id: Uuid::nil(),
        workspace_id: Uuid::nil(),
        id: Uuid::now_v7(),
        one_call: false,
        compute_id: Uuid::nil(),
        member_id: Some(target.member_id),
        address: Some(target.address.clone()),
        act_as_statement: false,
        created_at: jiff::Timestamp::UNIX_EPOCH,
        owner_principal: target.principal,
        session_id: target.session_id,
        operation_id: target.operation_id,
        mode: SessionMode::Read,
        engine_handle: None,
    }
}

#[tokio::test]
async fn the_housekeeping_takes_over_a_dead_replicas_operation() -> TestResult {
    let (fake, replica, target) = engine().await?;
    let row = held(&target);
    // Nothing of it yet: a running row's end is unknown, a pending row's too, and nothing is submitted.
    let follower = EngineReattach::new(
        Arc::new(ConnectEngine::plain(KEEP)),
        TestDb::new().await?.store.clone(),
    );
    assert!(matches!(
        follower.follow(&row).await,
        Some(End::Failed { class, .. }) if class == OUTCOME_UNKNOWN
    ));
    assert!(fake.lock().executes.is_empty());

    // The replica that submitted is gone (it never keeps again): only the follower holds the operation.
    let replica = {
        drop(replica);
        ConnectEngine::plain(Duration::from_secs(3600))
    };
    fake.lock().detached_timeout = Some(Duration::from_millis(800));
    replica.submit(&submission(&target, "RUNNING")).await?;
    assert_eq!(follower.follow(&row).await, None);
    assert_eq!(
        follower.reattach(&row).await,
        Reattached::Running {
            member_id: target.member_id,
            engine_handle: None
        }
    );
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert_eq!(
        follower.follow(&row).await,
        None,
        "kept past the engine's timeout"
    );
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.state = OPERATION_STATE_SUCCEEDED;
    }
    assert_eq!(follower.follow(&row).await, Some(End::Succeeded));
    assert_eq!(
        follower.reattach(&row).await,
        Reattached::Ended(End::Succeeded)
    );
    Ok(())
}

#[tokio::test]
async fn the_housekeeping_reads_failures_without_their_message_and_no_answer_ends_nothing()
-> TestResult {
    let (fake, engine, target) = engine().await?;
    engine.submit(&submission(&target, "FAIL LATER")).await?;
    let follower = EngineReattach::new(Arc::new(engine), TestDb::new().await?.store.clone());
    let row = held(&target);
    let Some(End::Failed {
        class,
        error: Some(detail),
    }) = follower.follow(&row).await
    else {
        return Err("expected a failure".into());
    };
    assert_eq!(class, "DIVIDE_BY_ZERO");
    assert!(detail.to_value().get("message").is_none());

    let nowhere = HeldOperation {
        address: None,
        ..row.clone()
    };
    assert_eq!(follower.follow(&nowhere).await, None);
    assert_eq!(follower.reattach(&nowhere).await, Reattached::Unknown);
    let silent = HeldOperation {
        address: Some("127.0.0.1:1".to_owned()),
        ..row.clone()
    };
    assert_eq!(follower.follow(&silent).await, None);

    follower.release(vec![nowhere, row]);
    for _ in 0..100 {
        if !fake.lock().released_sessions.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        fake.lock().released_sessions,
        vec![target.session_id.to_string()]
    );
    Ok(())
}

#[tokio::test]
async fn keeping_never_releases_the_session() -> TestResult {
    let (fake, engine, target) = engine().await?;
    engine.submit(&submission(&target, "RUNNING")).await?;
    assert_eq!(engine.cancel(&target).await?, CancelAnswer::Cancelled);
    // The keep's next turns see the cancelled operation; the row's end may not be written yet.
    tokio::time::sleep(KEEP * 5).await;
    assert!(fake.lock().released_sessions.is_empty());
    assert_eq!(
        engine.progress(&target, Duration::ZERO).await?,
        Progress::Cancelled
    );
    Ok(())
}

#[tokio::test]
async fn a_release_frees_the_session_under_a_cap() -> TestResult {
    let (fake, engine, target) = engine().await?;
    fake.lock().session_limit = Some(1);
    engine.submit(&submission(&target, "SELECT 1")).await?;
    let next = Target {
        session_id: Uuid::now_v7(),
        operation_id: Uuid::now_v7(),
        ..target.clone()
    };
    let Submitted::Refused(f) = engine.submit(&submission(&next, "SELECT 1")).await? else {
        return Err("expected the cap".into());
    };
    assert_eq!(f.class, "KRISHIV_SESSION_LIMIT");
    engine.release(&target).await;
    assert_eq!(
        fake.lock().released_sessions,
        vec![target.session_id.to_string()]
    );
    assert_eq!(
        engine.submit(&submission(&next, "SELECT 1")).await?,
        Submitted::Accepted {
            engine_handle: None
        }
    );
    Ok(())
}

#[tokio::test]
async fn a_failure_whose_error_is_gone_is_still_a_failure() -> TestResult {
    let (fake, engine, target) = engine().await?;
    engine.submit(&submission(&target, "FAIL LATER")).await?;
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.released = true;
    }
    let Progress::Failed(f) = engine.progress(&target, Duration::ZERO).await? else {
        return Err("expected a failure".into());
    };
    assert_eq!((f.class.as_str(), f.sqlstate), (ERROR_LOST, None));
    Ok(())
}

#[tokio::test]
async fn an_operation_that_a_cancel_failed_is_cancelled() -> TestResult {
    let (_fake, engine, target) = engine().await?;
    engine
        .submit(&submission(&target, "CANCELLED LATE"))
        .await?;
    assert_eq!(
        engine.progress(&target, Duration::ZERO).await?,
        Progress::Cancelled
    );
    Ok(())
}

#[tokio::test]
async fn a_repeated_cancel_of_a_terminating_operation_is_cancelled() -> TestResult {
    let (fake, engine, target) = engine().await?;
    engine.submit(&submission(&target, "RUNNING")).await?;
    if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
        op.state = OPERATION_STATE_TERMINATING;
    }
    assert_eq!(engine.cancel(&target).await?, CancelAnswer::Cancelled);
    assert_eq!(
        engine.progress(&target, Duration::ZERO).await?,
        Progress::Running
    );
    Ok(())
}

#[tokio::test]
async fn a_catalog_alone_is_the_catalog_call_and_a_long_errors_class_is_found() -> TestResult {
    let (fake, engine, target) = engine().await?;
    let s = Submission {
        catalog: Some("c".to_owned()),
        ..submission(&target, "LONG ERROR")
    };
    let Submitted::Refused(f) = engine.submit(&s).await? else {
        return Err("expected a refusal".into());
    };
    assert_eq!(f.class, "UNRESOLVED_COLUMN.WITH_SUGGESTION");
    assert_eq!(fake.lock().catalogs, vec!["c".to_owned()]);
    assert_eq!(fake.lock().queries, vec!["LONG ERROR".to_owned()]);
    Ok(())
}

#[tokio::test]
async fn submit_progress_keep_cancel_and_release_act_as_the_owner() -> TestResult {
    let (fake, engine, target) = engine().await?;
    let s = Submission {
        schema: Some("s".to_owned()),
        ..submission(&target, "RUNNING")
    };
    engine.submit(&s).await?;
    engine.progress(&target, Duration::ZERO).await?;
    tokio::time::sleep(KEEP * 3).await;
    engine.cancel(&target).await?;
    engine.release(&target).await;
    let who = format!("{}|{}", target.principal, STATEMENT_GROUPS.join(","));
    let seen = fake.lock().identities.clone();
    assert!(seen.len() >= 7, "{seen:?}");
    assert!(seen.iter().all(|i| *i == who), "{seen:?}");
    Ok(())
}

/// A statement's parameters go out with its text in the one `SQL` relation, as literals under their names; one
/// without parameters sends none.
#[tokio::test]
async fn parameters_go_out_as_named_literals() -> TestResult {
    let (fake, engine, target) = engine().await?;
    let s = Submission {
        parameters: Parameters::Named(vec![
            ("day".to_owned(), ParamValue::Date(20_788)),
            ("n".to_owned(), ParamValue::BigInt(0)),
        ]),
        ..submission(&target, "SELECT :day, :n")
    };
    engine.submit(&s).await?;
    let other = Target {
        operation_id: Uuid::now_v7(),
        ..target.clone()
    };
    engine.submit(&submission(&other, "SELECT 1")).await?;
    let st = fake.lock();
    let [with, without] = st.relations.as_slice() else {
        return Err(format!("two relations, got {}", st.relations.len()).into());
    };
    assert_eq!(with.query, "SELECT :day, :n");
    let sent: Vec<(&str, Option<Literal>)> = with
        .named_arguments
        .iter()
        .map(|a| {
            let literal = a.value.as_ref().and_then(|e| e.literal.clone());
            (a.key.as_str(), literal)
        })
        .collect();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].0, "day");
    assert_eq!(sent[0].1.as_ref().and_then(|l| l.date), Some(20_788));
    assert_eq!(sent[1].0, "n");
    assert_eq!(
        sent[1].1.as_ref().and_then(|l| l.long),
        Some(0),
        "a zero is sent"
    );
    assert!(with.pos_arguments.is_empty());
    assert!(without.named_arguments.is_empty() && without.pos_arguments.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_housekeeping_cancels_a_statement_past_its_time_limit() -> TestResult {
    let (_fake, engine, target) = engine().await?;
    engine.submit(&submission(&target, "RUNNING")).await?;
    let follower = EngineReattach::new(Arc::new(engine), TestDb::new().await?.store.clone());
    let row = held(&target);
    assert_eq!(follower.follow(&row).await, None);
    // A row with no reachable member is skipped; the call returns at once and cancels in the background.
    let nowhere = HeldOperation {
        address: None,
        ..row.clone()
    };
    follower.cancel(vec![nowhere, row.clone()]);
    for _ in 0..100 {
        if follower.follow(&row).await.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(follower.follow(&row).await, Some(End::EngineCancelled));
    Ok(())
}
