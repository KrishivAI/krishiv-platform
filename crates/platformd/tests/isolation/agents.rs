// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Agents, their credentials and the workspaces they are admitted to.

use axum::http::StatusCode;
use krishiv_platform_types::{PersonId, PlatformId, ServicePrincipalId};
use serde_json::json;
use uuid::Uuid;

use super::{Class, TestResult, error_shape, world};

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    ("/api/v1/org/agents", Class::Org),
    ("/api/v1/org/agents/{agent}", Class::Agent),
    ("/api/v1/org/agents/{agent}/credentials", Class::Agent),
    ("/api/v1/w/{ws}/agents", Class::Workspace),
    ("/api/v1/w/{ws}/agents/{agent}/limits", Class::Agent),
    ("/api/v1/w/{ws}/settings/agents", Class::Workspace),
    (
        "/api/v1/w/{ws}/proposals",
        Class::NotInSuite(
            "proposals, the inbox of agents' changes: this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/proposals/{proposal}",
        Class::NotInSuite(
            "proposals, the inbox of agents' changes: this suite does not mount it yet",
        ),
    ),
];

/// An agent of the other organization, by id: `404` as an absent one, to a read, a change, a transfer, a credential
/// and an admission to the caller's own workspace; and neither side's lists hold the other's agent.
#[tokio::test]
async fn the_other_organizations_agents_are_absent() -> TestResult {
    let w = world().await?;
    let absent = ServicePrincipalId::from_uuid(Uuid::new_v4()).to_string();
    let mut agents = Vec::new();
    for (side, name) in [(&w.a, "Agent of a"), (&w.b, "Agent of b")] {
        agents.push((w.agent(side, name).await?, name));
    }
    let [a, b] = [&agents[0], &agents[1]];
    for (me, mine, theirs) in [(&w.a, a, b), (&w.b, b, a)] {
        let owner = json!({"kind": "person", "id": PersonId::from_uuid(me.admin).to_string()});
        let ws = format!("/api/v1/w/{}/agents", me.ws_id());
        let calls = |id: &str| {
            let one = format!("/api/v1/org/agents/{id}");
            [
                ("GET", one.clone(), None),
                ("GET", format!("{one}/credentials"), None),
                (
                    "POST",
                    format!("{one}:transfer"),
                    Some(json!({"owner": owner})),
                ),
                ("POST", ws.clone(), Some(json!({"agent": id}))),
                ("GET", format!("{ws}/{id}/limits"), None),
                (
                    "PUT",
                    format!("{ws}/{id}/limits"),
                    Some(json!({"limits": {}})),
                ),
                ("DELETE", format!("{ws}/{id}"), None),
            ]
        };
        for ((method, uri, body), (_, none_uri, none_body)) in
            calls(&theirs.0).into_iter().zip(calls(&absent))
        {
            let (status, answer) = w.send(me, method, &uri, body).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
            let (status, none) = w.send(me, method, &none_uri, none_body).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {none_uri}: {none}");
            assert_eq!(error_shape(&answer), error_shape(&none), "{method} {uri}");
        }
        for uri in ["/api/v1/org/agents", &ws] {
            let (status, list) = w.send(me, "GET", uri, None).await?;
            assert_eq!(status, StatusCode::OK, "GET {uri}: {list}");
            let text = list.to_string();
            assert!(text.contains(&mine.0), "GET {uri}: {list}");
            assert!(
                !text.contains(&theirs.0) && !text.contains(theirs.1),
                "GET {uri}: {list}"
            );
        }
    }
    Ok(())
}
