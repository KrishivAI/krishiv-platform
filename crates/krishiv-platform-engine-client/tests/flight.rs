// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Flight SQL client against its in-process fake: what a query sends and what it takes as an answer.

use std::error::Error;

use krishiv_platform_engine_client::fake::flight::{self, FlightFake};
use krishiv_platform_engine_client::flight::{Named, QueryClient, QueryError};
use krishiv_platform_engine_client::proto::FlightData;
use krishiv_platform_engine_client::{CallError, SessionMode};

type TestResult = Result<(), Box<dyn Error>>;

const WHO: Named<'static> = Named {
    user_id: "0193a9a0-0000-7000-8000-0000000000aa",
    actor: "claude code",
    token_id: "0193a9a0-0000-7000-8000-0000000000bb",
};

async fn serve() -> Result<(FlightFake, QueryClient), Box<dyn Error>> {
    let (fake, address) = flight::serve().await?;
    fake.lock().messages = vec![FlightData {
        data_header: vec![1; 8],
        data_body: vec![2; 8],
    }];
    let client = QueryClient::connect_lazy(&address.to_string(), None)?;
    Ok((fake, client))
}

#[tokio::test]
async fn a_query_names_who_it_is_for_on_every_call_and_returns_an_ipc_stream() -> TestResult {
    let (fake, client) = serve().await?;
    let out = client.query(WHO, "SELECT 1", 1 << 10).await?;
    let mut expected = vec![0xFF, 0xFF, 0xFF, 0xFF, 8, 0, 0, 0];
    expected.extend([1; 8]);
    expected.extend([2; 8]);
    expected.extend([0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]);
    assert_eq!((out.ipc, out.cut), (expected, false));

    let state = fake.lock();
    assert_eq!(state.statements, ["SELECT 1"]);
    let methods: Vec<_> = state.calls.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(methods, ["GetFlightInfo", "DoGet"]);
    for (_, headers) in &state.calls {
        let sent = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        assert_eq!(sent("x-krishiv-act-as-user"), Some(WHO.user_id));
        assert_eq!(sent("x-krishiv-act-as-actor"), Some("claude%20code"));
        assert_eq!(sent("x-krishiv-token-id"), Some(WHO.token_id));
        assert_eq!(sent("x-krishiv-read-only"), Some("true"));
        assert_eq!(sent("x-krishiv-act-as-groups"), None);
        assert_eq!(sent("cookie"), None);
    }
    Ok(())
}

#[tokio::test]
async fn a_result_past_the_bytes_is_cut_at_a_message() -> TestResult {
    let (fake, client) = serve().await?;
    {
        let mut state = fake.lock();
        let again = state.messages.clone();
        state.messages.extend(again);
    }
    // Room for one message of the two.
    let out = client.query(WHO, "SELECT 1", 24).await?;
    let mut expected = vec![0xFF, 0xFF, 0xFF, 0xFF, 8, 0, 0, 0];
    expected.extend([1; 8]);
    expected.extend([2; 8]);
    expected.extend([0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]);
    assert_eq!((out.ipc, out.cut), (expected, true));
    Ok(())
}

#[tokio::test]
async fn an_engine_that_does_not_confirm_read_only_runs_nothing() -> TestResult {
    let (fake, client) = serve().await?;
    fake.lock().no_read_only = true;
    for sql in ["SELECT 1", "SELEX 1"] {
        let answer = client.query(WHO, sql, 1 << 10).await;
        assert_eq!(
            answer,
            Err(CallError::NotConfirmed(SessionMode::Read).into())
        );
    }
    assert!(fake.lock().calls.iter().all(|(m, _)| m != "DoGet"));
    Ok(())
}

#[tokio::test]
async fn a_refusal_and_a_result_past_the_limit_are_errors() -> TestResult {
    let (_fake, client) = serve().await?;
    match client.query(WHO, "SELEX 1", 1 << 10).await {
        Err(QueryError::Call(CallError::Engine(e))) => {
            assert!(format!("{e:?}").contains("PARSE_SYNTAX_ERROR"))
        }
        other => return Err(format!("{other:?}").into()),
    }
    // Not even the schema fits.
    let answer = client.query(WHO, "SELECT 1", 16).await;
    assert_eq!(answer, Err(QueryError::TooLarge));
    Ok(())
}
