// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the agent sweeper ends on an engine, over the in-process fake engine.

use std::collections::HashSet;

use krishiv_platform_engine_client::proto::AdminSession;
use krishiv_platform_engine_client::{AdminClient, fake};
use krishiv_platform_telemetry::metrics::Metrics;
use platformd::agent_sessions::end_sessions;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn the_sessions_of_the_named_agents_end_and_no_other() -> TestResult {
    let (fake, address) = fake::serve().await?;
    let client = AdminClient::connect_lazy(&address.to_string(), None)?;
    let session = |id: &str, principal: &str, delegated_by: &str| AdminSession {
        session_id: id.into(),
        principal: principal.into(),
        delegated_by: delegated_by.into(),
        state: "open".into(),
        ..Default::default()
    };
    fake.lock().admin_sessions = vec![
        session("s-1", "agent-1", ""),
        session("s-2", "person", ""),
        session("s-3", "person", "agent-2"),
        session("s-4", "agent-3", ""),
        session("s-5", "agent-1", ""),
    ];
    let agents = HashSet::from(["agent-1".to_owned(), "agent-2".to_owned()]);
    let metrics = Metrics::default();
    end_sessions(&client, &agents, &metrics).await?;
    let left: Vec<String> = client
        .open_sessions()
        .await?
        .into_iter()
        .map(|s| s.session_id)
        .collect();
    assert_eq!(left, ["s-2", "s-4"]);
    let ended = "krishiv_platform_agents_sessions_ended_after_suspend_total 3";
    assert!(metrics.render().contains(ended), "{}", metrics.render());

    // Nothing is left to end: the count stays.
    end_sessions(&client, &agents, &metrics).await?;
    assert!(metrics.render().contains(ended));
    Ok(())
}
