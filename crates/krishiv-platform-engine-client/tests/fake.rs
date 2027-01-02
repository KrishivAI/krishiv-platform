// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The client against the in-process fake engine (`krishiv_platform_engine_client::fake`): what each call sends,
//! and how each engine answer (and each non-answer) comes back.

use std::error::Error;

use krishiv_platform_engine_client::admin::{
    GROUPS_READ_ONLY, INVALID_REQUEST, PRECONDITION_FAILED,
};
use krishiv_platform_engine_client::fake::{self, Fake};
use krishiv_platform_engine_client::load::{Format, LoadStep, Source, preview};
use krishiv_platform_engine_client::proto::{
    AdminSession, ExecutePlanResponse, OPERATION_STATE_CANCELLED, OPERATION_STATE_RUNNING,
    ResourceGroup,
};
use krishiv_platform_engine_client::{
    AdminClient, CLIENT_TYPE, CallError, EngineClient, EngineError, ErrorKept, Ids, OperationState,
    ParamValue, Parameters, Release, SessionMode, Version, is_query,
};
use tokio_stream::StreamExt as _;
use tonic::Code;

type TestResult = Result<(), Box<dyn Error>>;

async fn serve() -> Result<(Fake, EngineClient), Box<dyn Error>> {
    let (fake, address) = fake::serve().await?;
    let client = EngineClient::connect_lazy(&address.to_string(), None)?;
    Ok((fake, client))
}

const IDS: Ids<'static> = Ids {
    session_id: "0193a9a0-0000-7000-8000-000000000001",
    operation_id: "0193a9a0-0000-7000-8000-000000000002",
    user_id: "0193a9a0-0000-7000-8000-0000000000aa",
    groups: &["team a,b", "zürich"],
    rights_group: None,
    mode: SessionMode::Read,
    assertion: None,
    observed: None,
    traceparent: None,
};

async fn ids_of(stream: tonic::codec::Streaming<ExecutePlanResponse>) -> Vec<Result<String, Code>> {
    stream
        .map(|r| r.map(|r| r.response_id).map_err(|s| s.code()))
        .collect::<Vec<_>>()
        .await
}

fn refused(r: Result<impl std::fmt::Debug, CallError>) -> Result<EngineError, Box<dyn Error>> {
    match r {
        Err(CallError::Engine(e)) => Ok(e),
        other => Err(format!("expected an engine error, got {other:?}").into()),
    }
}

/// The engine reads the trace from the call's metadata; a call no request waits for carries none, and a value that is
/// no header value costs the trace, never the statement.
#[tokio::test]
async fn a_submit_carries_the_trace_of_its_request() -> TestResult {
    let (fake, client) = serve().await?;
    let sent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0b1902b7-01";
    for traceparent in [Some(sent), None, Some("not\na header")] {
        let ids = Ids { traceparent, ..IDS };
        drop(client.execute_sql(ids, "SELECT 1", true).await?);
    }
    assert_eq!(fake.lock().traces, [Some(sent.to_owned()), None, None]);
    Ok(())
}

#[tokio::test]
async fn submit_sends_the_ids_the_user_and_reattachable() -> TestResult {
    let (fake, client) = serve().await?;
    let stream = client.execute_sql(IDS, "SELECT 1", true).await?;
    assert_eq!(
        ids_of(stream).await,
        vec![Ok("r1".into()), Ok("r2".into()), Ok("r3".into())]
    );
    let st = fake.lock();
    assert_eq!(
        st.executes,
        vec![(IDS.user_id.to_owned(), Some(CLIENT_TYPE.to_owned()), true)]
    );
    assert!(st.ops.contains_key(IDS.operation_id));
    Ok(())
}

#[tokio::test]
async fn an_assertion_goes_in_the_act_as_token_and_none_sends_no_token() -> TestResult {
    let (fake, client) = serve().await?;
    drop(client.execute_sql(IDS, "SELECT 1", true).await?);
    let plain = fake.lock().assertions.len();
    let signed = Ids {
        assertion: Some("a.b.c"),
        operation_id: "op-signed",
        ..IDS
    };
    drop(client.execute_sql(signed, "SELECT 1", true).await?);
    let sent = fake.lock().assertions.clone();
    assert!(plain > 0 && sent[..plain].iter().all(Option::is_none));
    assert!(sent.len() > plain && sent[plain..].iter().all(|a| a.as_deref() == Some("a.b.c")));
    Ok(())
}

#[tokio::test]
async fn a_repeat_attaches_another_text_is_refused_and_after_release_abandoned() -> TestResult {
    let (_fake, client) = serve().await?;
    drop(client.execute_sql(IDS, "SELECT 1", true).await?);
    let again = client.execute_sql(IDS, "SELECT 1", true).await?;
    assert_eq!(
        ids_of(again).await,
        vec![Ok("r1".into()), Ok("r2".into()), Ok("r3".into())]
    );
    let again = refused(client.execute_sql(IDS, "SELECT 2", true).await)?;
    assert!(
        again.is("INVALID_HANDLE.OPERATION_ALREADY_EXISTS"),
        "{again:?}"
    );
    assert!(again.is("INVALID_HANDLE"));
    assert!(!again.is("INVALID_HAND"));
    client.release(IDS, Release::All).await?;
    let after = refused(client.execute_sql(IDS, "SELECT 1", true).await)?;
    assert!(after.is("INVALID_HANDLE.OPERATION_ABANDONED"), "{after:?}");
    Ok(())
}

#[tokio::test]
async fn an_engine_error_keeps_class_state_and_id_and_finds_its_position() -> TestResult {
    let (_fake, client) = serve().await?;
    let e = refused(client.execute_sql(IDS, "SELEX 1", true).await)?;
    assert_eq!(e.class.as_deref(), Some("PARSE_SYNTAX_ERROR"));
    assert_eq!(e.sqlstate.as_deref(), Some("42601"));
    assert_eq!(e.error_id.as_deref(), Some("err-1"));
    assert_eq!(e.message, "syntax error at 'SELEX'");
    assert!(
        !format!("{e:?}").contains("SELEX"),
        "the message is never in Debug"
    );
    assert_eq!(
        client.error_details(IDS, "err-1").await?.position,
        Some((0, 4))
    );
    assert_eq!(
        client.error_details(IDS, "other").await?,
        ErrorKept::default()
    );
    Ok(())
}

#[tokio::test]
async fn a_status_without_error_info_is_no_answer() -> TestResult {
    let (_fake, client) = serve().await?;
    match client.execute_sql(IDS, "NO INFO", true).await {
        Err(CallError::NoAnswer(m)) => {
            assert!(m.as_str().contains("Unavailable"), "{}", m.as_str())
        }
        other => return Err(format!("{other:?}").into()),
    }
    Ok(())
}

#[tokio::test]
async fn an_unreachable_member_is_no_answer() -> TestResult {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    drop(listener);
    let client = EngineClient::connect_lazy(&address.to_string(), None)?;
    let answer = client.status(IDS).await;
    assert!(
        matches!(&answer, Err(CallError::NoAnswer(m)) if m.as_str().ends_with("connection: connection refused")),
        "{answer:?}"
    );
    assert!(matches!(
        EngineClient::connect_lazy("bad address with spaces", None),
        Err(CallError::NoAnswer(_))
    ));
    Ok(())
}

#[tokio::test]
async fn status_answers_each_state_and_unknown() -> TestResult {
    let (_fake, client) = serve().await?;
    assert_eq!(client.status(IDS).await?, OperationState::Unknown);
    drop(client.execute_sql(IDS, "SELECT 1", true).await?);
    assert_eq!(client.status(IDS).await?, OperationState::Succeeded);
    let other = Ids {
        operation_id: "0193a9a0-0000-7000-8000-000000000003",
        ..IDS
    };
    drop(client.execute_sql(other, "RUNNING", true).await?);
    assert_eq!(client.status(other).await?, OperationState::Running);
    Ok(())
}

#[tokio::test]
async fn interrupt_says_whether_it_reached_a_running_operation() -> TestResult {
    let (_fake, client) = serve().await?;
    assert!(!client.interrupt(IDS).await?, "unknown");
    drop(client.execute_sql(IDS, "RUNNING", true).await?);
    assert!(client.interrupt(IDS).await?);
    assert_eq!(client.status(IDS).await?, OperationState::Cancelled);
    assert!(!client.interrupt(IDS).await?, "already ended");
    Ok(())
}

#[tokio::test]
async fn a_cut_stream_resumes_by_reattach_after_the_last_response() -> TestResult {
    let (fake, client) = serve().await?;
    let first = ids_of(client.execute_sql(IDS, "CUT", true).await?).await;
    assert_eq!(first, vec![Ok("r1".into()), Err(Code::Unavailable)]);
    let rest = ids_of(client.reattach(IDS, Some("r1")).await?).await;
    assert_eq!(rest, vec![Ok("r2".into()), Ok("r3".into())]);
    let all = ids_of(client.reattach(IDS, None).await?).await;
    assert_eq!(all.len(), 3);
    client.release(IDS, Release::Until("r2")).await?;
    assert_eq!(fake.lock().reattaches, vec![Some("r1".to_owned()), None]);
    assert_eq!(fake.lock().releases, vec![Some("r2".to_owned())]);
    let gone = refused(client.reattach(IDS, Some("nope")).await)?;
    assert!(gone.is("INVALID_CURSOR"));
    let unknown = Ids {
        operation_id: "0193a9a0-0000-7000-8000-00000000000f",
        ..IDS
    };
    assert!(
        refused(client.reattach(unknown, None).await)?.is("INVALID_HANDLE.OPERATION_NOT_FOUND")
    );
    Ok(())
}

#[tokio::test]
async fn a_response_over_4_mib_is_read() -> TestResult {
    let (_fake, client) = serve().await?;
    let ids = ids_of(client.execute_sql(IDS, "BIG", true).await?).await;
    assert_eq!(ids.len(), 3, "{ids:?}");
    assert!(ids.iter().all(Result::is_ok), "{ids:?}");
    Ok(())
}

#[tokio::test]
async fn a_released_session_frees_its_place_and_an_error_class_comes_by_its_id() -> TestResult {
    let (fake, client) = serve().await?;
    fake.lock().session_limit = Some(1);
    drop(client.execute_sql(IDS, "SELECT 1", true).await?);
    let next = Ids {
        session_id: "0193a9a0-0000-7000-8000-000000000009",
        operation_id: "0193a9a0-0000-7000-8000-00000000000a",
        ..IDS
    };
    let full = refused(client.execute_sql(next, "SELECT 1", true).await)?;
    assert!(full.is("KRISHIV_SESSION_LIMIT"));
    client.release_session(IDS).await?;
    assert!(refused(client.status(IDS).await)?.is("INVALID_HANDLE.SESSION_CLOSED"));
    client.release_session(IDS).await?;
    drop(client.execute_sql(next, "SELECT 1", true).await?);
    let long = refused(
        client
            .execute_sql(
                Ids {
                    operation_id: "0193a9a0-0000-7000-8000-00000000000b",
                    ..next
                },
                "LONG ERROR",
                true,
            )
            .await,
    )?;
    assert_eq!(
        (long.class.as_deref(), long.sqlstate.as_deref()),
        (None, Some("42703"))
    );
    let kept = client
        .error_details(next, long.error_id.as_deref().unwrap_or_default())
        .await?;
    assert_eq!(
        kept.class.as_deref(),
        Some("UNRESOLVED_COLUMN.WITH_SUGGESTION")
    );
    Ok(())
}

#[tokio::test]
async fn every_call_acts_for_the_ids_person_and_a_session_is_only_theirs() -> TestResult {
    let (fake, client) = serve().await?;
    drop(client.execute_sql(IDS, "RUNNING", true).await?);
    drop(client.reattach(IDS, None).await?);
    client.release(IDS, Release::Until("r1")).await?;
    client.status(IDS).await?;
    client.interrupt(IDS).await?;
    client.error_details(IDS, "err-1").await?;
    client.release_session(IDS).await?;
    let who = format!("{}|team%20a%2Cb,z%C3%BCrich", IDS.user_id);
    // Eight for seven calls: the plan's confirmation is a call of its own.
    assert_eq!(fake.lock().identities, vec![who; 8]);

    let (_fake, client) = serve().await?;
    drop(client.execute_sql(IDS, "RUNNING", true).await?);
    for other in [
        Ids {
            user_id: "0193a9a0-0000-7000-8000-0000000000bb",
            ..IDS
        },
        Ids { groups: &[], ..IDS },
    ] {
        assert!(refused(client.status(other).await)?.is("INVALID_HANDLE.SESSION_NOT_FOUND"));
    }
    Ok(())
}

/// Every RPC asks for a session that only reads, the one before a plan included.
#[tokio::test]
async fn every_call_asks_for_a_read_only_session() -> TestResult {
    let (fake, client) = serve().await?;
    drop(client.execute_sql(IDS, "RUNNING", true).await?);
    let own = Ids {
        operation_id: "0193a9a0-0000-7000-8000-00000000000c",
        ..IDS
    };
    drop(client.set_current_catalog(own, "c").await?);
    drop(client.reattach(IDS, None).await?);
    client.release(IDS, Release::Until("r1")).await?;
    client.status(IDS).await?;
    client.interrupt(IDS).await?;
    client.error_details(IDS, "err-1").await?;
    client.release_session(IDS).await?;
    let sent = fake.lock().read_only.clone();
    assert_eq!(sent, vec![Some("true".to_owned()); 10]);
    assert_eq!(fake.lock().no_paths, vec![None; 10]);
    Ok(())
}

/// A session that may write asks for no-paths in every call and never for read-only; an engine that does not confirm
/// it is sent no text, though it confirms the session that only reads.
#[tokio::test]
async fn a_writing_session_is_confirmed_or_sent_nothing() -> TestResult {
    let (fake, client) = serve().await?;
    let writes = Ids {
        mode: SessionMode::Write,
        ..IDS
    };
    client.confirm_mode(writes).await?;
    drop(client.execute_sql(writes, "RUNNING", true).await?);
    client.status(writes).await?;
    {
        let mut st = fake.lock();
        assert_eq!(st.no_paths, vec![Some("true".to_owned()); 4]);
        assert_eq!(st.read_only, vec![None; 4]);
        st.without_no_paths = true;
        st.queries.clear();
    }
    for answer in [
        client.confirm_mode(writes).await.err(),
        client
            .execute_sql(writes, "INSERT INTO t VALUES (1)", true)
            .await
            .err(),
        client.status(writes).await.err(),
    ] {
        assert!(
            matches!(answer, Some(CallError::NotConfirmed(SessionMode::Write))),
            "{answer:?}"
        );
    }
    assert!(fake.lock().queries.is_empty());
    client.confirm_mode(IDS).await?;
    Ok(())
}

/// A load's session asks for no mode, takes the plans of its own step, and never a text: that would read any path.
#[tokio::test]
async fn a_load_session_takes_its_own_plans_and_no_text() -> TestResult {
    let (fake, client) = serve().await?;
    let source = Source {
        path: "/lake/.load/1/file".to_owned(),
        format: Format::Parquet,
    };
    let show = preview(&source, 10);
    let loads = Ids {
        mode: SessionMode::Load(LoadStep::Preview),
        ..IDS
    };
    drop(client.execute_load(loads, show.clone()).await?);
    // The same load again is the same operation.
    drop(client.execute_load(loads, show.clone()).await?);
    client.status(loads).await?;
    let sent = {
        let st = fake.lock();
        assert_eq!(st.loads.len(), 1);
        assert!(st.queries.is_empty());
        assert!(st.read_only.iter().chain(&st.no_paths).all(Option::is_none));
        st.executes.len()
    };

    let appends = Ids {
        mode: SessionMode::Load(LoadStep::Append),
        ..IDS
    };
    let writes = Ids {
        mode: SessionMode::Write,
        ..IDS
    };
    for (what, answer) in [
        ("a text", client.execute_sql(loads, "SELECT 1", true).await),
        (
            "a text to append",
            client.execute_sql(appends, "SELECT 1", true).await,
        ),
        ("a catalog", client.set_current_catalog(loads, "lab").await),
        (
            "another step's plan",
            client.execute_load(appends, show.clone()).await,
        ),
        (
            "a statement that writes",
            client.execute_load(writes, show.clone()).await,
        ),
        (
            "a statement that reads",
            client.execute_load(IDS, show.clone()).await,
        ),
    ] {
        assert!(
            matches!(answer, Err(CallError::OtherSession)),
            "{what} was not refused"
        );
    }
    assert_eq!(fake.lock().executes.len(), sent, "nothing more was sent");
    Ok(())
}

/// An engine that does not know the header (0.3.1) is sent no plan, and no answer of it is used.
#[tokio::test]
async fn an_engine_that_confirms_nothing_gets_no_text_and_no_answer_of_it_is_used() -> TestResult {
    let (fake, client) = serve().await?;
    drop(client.execute_sql(IDS, "RUNNING", true).await?);
    {
        let mut st = fake.lock();
        st.no_read_only = true;
        st.queries.clear();
        st.executes.clear();
    }
    let unconfirmed = |what: &str, e: Option<CallError>| {
        assert!(
            matches!(e, Some(CallError::NotConfirmed(SessionMode::Read))),
            "{what}: {e:?}"
        );
    };
    let new = Ids {
        operation_id: "0193a9a0-0000-7000-8000-00000000000d",
        ..IDS
    };
    unconfirmed(
        "a statement",
        client.execute_sql(new, "SELECT 1", true).await.err(),
    );
    unconfirmed(
        "a refused one",
        client.execute_sql(new, "SELEX 1", true).await.err(),
    );
    unconfirmed(
        "a catalog",
        client.set_current_catalog(new, "c").await.err(),
    );
    {
        let st = fake.lock();
        assert!(st.queries.is_empty() && st.executes.is_empty() && st.catalogs.is_empty());
    }
    unconfirmed("pages", client.reattach(IDS, None).await.err());
    unconfirmed("a status", client.status(IDS).await.err());
    unconfirmed("an interrupt", client.interrupt(IDS).await.err());
    unconfirmed("an engine error", client.reattach(new, None).await.err());
    // A refusal of the caller itself comes before any session: it keeps its class.
    fake.lock().refuse_status = true;
    assert!(refused(client.status(IDS).await)?.refuses_caller());
    assert!(refused(client.execute_sql(new, "SELECT 1", true).await)?.refuses_caller());
    assert!(fake.lock().queries.is_empty());
    Ok(())
}

/// The admin client reads the fake's admin answers: readiness, the member id only from the revision that has the
/// field (below it the field is absent, never an empty id), and busy while an operation runs.
#[tokio::test]
async fn the_admin_calls_read_readiness_the_member_id_by_revision_and_running_queries() -> TestResult
{
    let (fake, address) = fake::serve().await?;
    let admin = AdminClient::connect_lazy(&address.to_string(), None)?;
    fake.lock().admin = fake::Admin {
        revision: 5,
        member_id: "ignored below 6".into(),
        not_ready: true,
        ..fake::Admin::default()
    };
    assert!(!admin.ready().await?);
    assert_eq!(
        admin.version().await?,
        Version {
            version: "0.3.1".into(),
            admin_v1_revision: 5,
            member_id: None,
        }
    );
    fake.lock().admin = fake::Admin {
        revision: 6,
        member_id: String::new(),
        not_ready: false,
        ..fake::Admin::default()
    };
    assert!(admin.ready().await?);
    assert_eq!(admin.version().await?.member_id, Some(String::new()));
    fake.lock().admin.member_id = "m-1".into();
    assert_eq!(admin.version().await?.member_id.as_deref(), Some("m-1"));

    assert!(!admin.busy().await?);
    let client = EngineClient::connect_lazy(&address.to_string(), None)?;
    drop(client.execute_sql(IDS, "RUNNING", true).await?);
    assert!(admin.busy().await?);
    assert!(client.interrupt(IDS).await?);
    assert!(!admin.busy().await?);
    Ok(())
}

/// The sweeper's two calls: every page of the list, only the open sessions, and a session that is already gone is no
/// error.
#[tokio::test]
async fn the_admin_calls_list_every_open_session_and_end_one() -> TestResult {
    let (fake, address) = fake::serve().await?;
    let admin = AdminClient::connect_lazy(&address.to_string(), None)?;
    assert!(admin.open_sessions().await?.is_empty());
    let session = |id: &str, state: &str| AdminSession {
        session_id: id.into(),
        principal: "p-1".into(),
        state: state.into(),
        ..Default::default()
    };
    fake.lock().admin_sessions = vec![
        session("s-1", "open"),
        session("s-2", "closed"),
        session("s-3", "open"),
        session("s-4", "expired"),
        session("s-5", "open"),
    ];
    let ids = |sessions: Vec<AdminSession>| -> Vec<String> {
        sessions.into_iter().map(|s| s.session_id).collect()
    };
    assert_eq!(ids(admin.open_sessions().await?), ["s-1", "s-3", "s-5"]);
    assert!(admin.kill_session("s-3", "r-1").await?);
    assert_eq!(ids(admin.open_sessions().await?), ["s-1", "s-5"]);
    assert!(!admin.kill_session("s-9", "r-2").await?);
    Ok(())
}

/// The cancel of a query stops the one of the session it names. `false` is the engine's own answer that it has none;
/// anything else that is not its answer is no answer.
#[tokio::test]
async fn a_query_is_cancelled_by_its_session_and_id() -> TestResult {
    let (fake, address) = fake::serve().await?;
    let admin = AdminClient::connect_lazy(&address.to_string(), None)?;
    let client = EngineClient::connect_lazy(&address.to_string(), None)?;
    drop(client.execute_sql(IDS, "RUNNING", true).await?);
    let (session, query) = (IDS.session_id, IDS.operation_id);
    let state = || fake.lock().ops.get(query).map(|o| o.state);
    assert!(!admin.cancel_query("another", query).await?);
    assert!(!admin.cancel_query(session, "another").await?);
    assert_eq!(state(), Some(OPERATION_STATE_RUNNING));

    fake.lock().no_cancel_route = true;
    let unserved = admin.cancel_query(session, query).await;
    assert!(
        matches!(unserved, Err(CallError::NoAnswer(_))),
        "{unserved:?}"
    );
    assert_eq!(state(), Some(OPERATION_STATE_RUNNING));
    fake.lock().no_cancel_route = false;

    assert!(admin.cancel_query(session, query).await?);
    assert_eq!(state(), Some(OPERATION_STATE_CANCELLED));
    // It has ended.
    assert!(!admin.cancel_query(session, query).await?);

    let ids = Ids {
        operation_id: "0193a9a0-0000-7000-8000-00000000000e",
        ..IDS
    };
    drop(client.execute_sql(ids, "RUNNING", true).await?);
    fake.lock().cancel_unanswered = true;
    let lost = admin.cancel_query(session, ids.operation_id).await;
    assert!(matches!(lost, Err(CallError::NoAnswer(_))), "{lost:?}");
    Ok(())
}

/// The workload view's call: page by page in the engine's order, and a token the engine did not write keeps its class.
#[tokio::test]
async fn the_resource_groups_are_listed_a_page_at_a_time() -> TestResult {
    let (fake, address) = fake::serve().await?;
    let admin = AdminClient::connect_lazy(&address.to_string(), None)?;
    fake.lock().resource_groups = ["root", "root.a", "root.b"]
        .map(|id| ResourceGroup {
            group_id: id.into(),
            running: Some(0),
            ..Default::default()
        })
        .into();
    let first = admin.resource_groups_page(0, "").await?;
    let ids = |groups: &[ResourceGroup]| -> Vec<String> {
        groups.iter().map(|g| g.group_id.clone()).collect()
    };
    assert_eq!(ids(&first.groups), ["root", "root.a"]);
    // A counter of 0 is not an absent one.
    assert_eq!(
        (first.groups[0].running, first.groups[0].queued),
        (Some(0), None)
    );
    let last = admin
        .resource_groups_page(0, &first.next_page_token)
        .await?;
    assert_eq!(ids(&last.groups), ["root.b"]);
    assert_eq!(last.next_page_token, "");
    match admin.resource_groups_page(0, "of another member").await {
        Err(CallError::Engine(e)) => assert!(e.is(INVALID_REQUEST), "{e:?}"),
        other => return Err(format!("expected the engine's refusal, got {other:?}").into()),
    }
    Ok(())
}

/// The group document is read and replaced; a refusal keeps its class, which the admin service sends in metadata.
#[tokio::test]
async fn resource_groups_are_replaced_under_the_etag_read() -> TestResult {
    let (fake, address) = fake::serve().await?;
    let admin = AdminClient::connect_lazy(&address.to_string(), None)?;
    let class_of = |answer: Result<String, CallError>| match answer {
        Err(CallError::Engine(e)) => Ok((e.code, e.class, e.sqlstate)),
        other => Err(format!("expected the engine's refusal, got {other:?}")),
    };

    // No group file: an empty document, and a replace says it cannot be written.
    let none = admin.resource_groups().await?;
    assert_eq!((none.document.as_str(), none.file_etag.as_str()), ("", ""));
    assert_eq!(
        class_of(admin.replace_resource_groups("{}", &none.etag, "r-1").await)?,
        (
            Code::FailedPrecondition,
            Some(GROUPS_READ_ONLY.to_owned()),
            Some("55000".to_owned())
        )
    );

    fake.lock().admin.groups = Some("{\"a\":1}".into());
    let first = admin.resource_groups().await?;
    assert_eq!(first.document, "{\"a\":1}");
    assert_eq!(first.file_etag, first.etag);
    let etag = admin
        .replace_resource_groups("{\"a\":2}", &first.etag, "r-2")
        .await?;
    let second = admin.resource_groups().await?;
    assert_eq!(second.document, "{\"a\":2}");
    assert_eq!(second.etag, etag);

    // The first etag is stale now, and nothing changes.
    let stale = admin
        .replace_resource_groups("{\"a\":3}", &first.etag, "r-3")
        .await;
    assert_eq!(class_of(stale)?.1.as_deref(), Some(PRECONDITION_FAILED));
    assert_eq!(admin.resource_groups().await?, second);
    Ok(())
}

/// No server at the address: every admin call is no answer, never an engine error.
#[tokio::test]
async fn an_admin_call_to_nothing_is_no_answer() -> TestResult {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    drop(listener);
    let admin = AdminClient::connect_lazy(&address.to_string(), None)?;
    assert!(matches!(admin.ready().await, Err(CallError::NoAnswer(_))));
    assert!(matches!(admin.version().await, Err(CallError::NoAnswer(_))));
    Ok(())
}

/// The session of a job's attempt: opened without a statement, then named by the engine's own id.
#[tokio::test]
async fn a_call_that_names_the_engines_own_id_reaches_that_session_or_none() -> TestResult {
    let (fake, client) = serve().await?;
    let writes = Ids {
        mode: SessionMode::Write,
        ..IDS
    };
    let own = client.open_session(writes).await?;
    assert_eq!(client.open_session(writes).await?, own, "a repeat finds it");
    assert!(fake.lock().queries.is_empty(), "no statement ran");
    let ids = Ids {
        observed: Some(&own),
        ..writes
    };

    let none = Parameters::None;
    let insert = "INSERT INTO t VALUES (1)";
    let sent = ids_of(client.execute_command(ids, insert, &none, &[]).await?).await;
    assert!(
        !sent.is_empty() && sent.iter().all(Result::is_ok),
        "{sent:?}"
    );
    // A command's operation id is taken once, also with the same text.
    let again = client.execute_command(ids, insert, &none, &[]).await;
    assert!(class(again.err()).starts_with("INVALID_HANDLE.OPERATION_ALREADY_EXISTS"));
    let attached = ids_of(client.reattach(ids, None).await?).await;
    assert_eq!(attached, sent, "the same responses, without an error");

    fake.lock().restart();
    let later = Ids {
        operation_id: "0193a9a0-0000-7000-8000-000000000003",
        ..ids
    };
    let refused = client.execute_command(later, insert, &none, &[]).await;
    assert!(class(refused.err()).starts_with("INVALID_HANDLE.SESSION_"));
    assert!(class(client.status(ids).await.err()).starts_with("INVALID_HANDLE.SESSION_"));
    assert_eq!(fake.lock().queries, [insert], "sent once");
    assert!(fake.lock().sessions.is_empty(), "and opened no session");

    // Another session under the same id is not the one that was opened.
    let next = client.open_session(writes).await?;
    assert_ne!(next, own);
    let changed = client.execute_command(later, insert, &none, &[]).await;
    assert_eq!(class(changed.err()), "INVALID_HANDLE.SESSION_CHANGED");
    Ok(())
}

#[tokio::test]
async fn a_close_answers_the_engines_own_id_once() -> TestResult {
    let (_fake, client) = serve().await?;
    let own = client.open_session(IDS).await?;
    assert_eq!(client.release_session(IDS).await?, Some(own));
    assert_eq!(client.release_session(IDS).await?, None, "it knew none");
    Ok(())
}

#[tokio::test]
async fn a_query_sent_as_a_command_comes_back_to_be_run() -> TestResult {
    let (fake, client) = serve().await?;
    let own = client.open_session(IDS).await?;
    let ids = Ids {
        observed: Some(&own),
        ..IDS
    };
    let parameters = Parameters::Named(vec![(
        "day".to_owned(),
        ParamValue::String("2026-12-19".to_owned()),
    )]);
    let first = |sql: &'static str, ids| {
        let (client, parameters) = (client.clone(), parameters.clone());
        async move {
            let mut stream = client.execute_command(ids, sql, &parameters, &[]).await?;
            let answer = stream.message().await.map_err(CallError::from)?;
            Ok::<_, CallError>(answer.is_some_and(|r| is_query(&r)))
        }
    };
    assert!(first("SELECT :day", ids).await?);
    let run = Ids {
        operation_id: "0193a9a0-0000-7000-8000-000000000003",
        ..ids
    };
    let rows = client
        .execute_query(run, "SELECT :day", &parameters, &[])
        .await?;
    assert_eq!(
        ids_of(rows).await,
        vec![Ok("r1".into()), Ok("r2".into()), Ok("r3".into())]
    );
    let insert = Ids {
        operation_id: "0193a9a0-0000-7000-8000-000000000004",
        ..ids
    };
    assert!(!first("INSERT INTO t VALUES (:day)", insert).await?);
    let named: Vec<_> = fake
        .lock()
        .relations
        .iter()
        .map(|r| r.named_arguments.len())
        .collect();
    assert_eq!(named, [1, 1, 1], "each call bound the parameter");
    Ok(())
}

fn class(error: Option<CallError>) -> String {
    match error {
        Some(CallError::Engine(e)) => e.class.unwrap_or_default(),
        other => format!("{other:?}"),
    }
}
