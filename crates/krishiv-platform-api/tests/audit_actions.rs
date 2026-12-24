// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/audit/actions` answers the whole registry without a credential (AU-T4b), and every entry of the
//! frame's table that makes a record names an action of the registry that names its operation (section 5.6 rule
//! 3, over the frame's table; the modules' entries join it through `platformd`'s composition).

use std::error::Error;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use krishiv_platform_api::openapi::Doc;
use krishiv_platform_api::{
    AUDIT_ACTION_LIST, ApiRouter, Audit, Credential, FrameConfig, Listener, Method, RouteEntry,
    RouteTable, frame_entries,
};
use krishiv_platform_types::{AUDIT_ACTIONS, audit_action};
use serde_json::{Value, json};
use tower::ServiceExt;

type TestResult = Result<(), Box<dyn Error>>;

fn app() -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(vec![&AUDIT_ACTION_LIST]).map_err(|p| format!("{p:?}"))?;
    Ok(ApiRouter::new(table, Listener::Public)
        .mount_audit_actions()?
        .finish((), FrameConfig::default())?)
}

async fn get(uri: &str) -> Result<(StatusCode, Option<String>, Value), Box<dyn Error>> {
    let answer = app()?
        .oneshot(Request::get(uri).body(Body::empty())?)
        .await?;
    let status = answer.status();
    let cache = answer
        .headers()
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX).await?;
    Ok((status, cache, serde_json::from_slice(&bytes)?))
}

#[tokio::test]
async fn the_registry_is_answered_whole_without_a_credential() -> TestResult {
    let (status, cache, body) = get("/api/v1/audit/actions").await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache.as_deref(), Some("no-store"));
    let expected: Vec<Value> = AUDIT_ACTIONS
        .iter()
        .map(|a| {
            json!({
                "action": a.action,
                "resource": a.resource(),
                "verb": a.verb(),
                "operations": a.operations,
                "audited_read": a.audited_read,
                "changes": a
                    .changes
                    .iter()
                    .map(|f| json!({"name": f.name, "secret": f.secret}))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    assert_eq!(body, json!({ "actions": expected }));
    // One entry spelled out, so the shape is pinned and not only mirrored.
    let cancel = body["actions"]
        .as_array()
        .and_then(|all| all.iter().find(|a| a["action"] == "operation.cancel"));
    assert_eq!(
        cancel,
        Some(&json!({
            "action": "operation.cancel",
            "resource": "operation",
            "verb": "cancel",
            "operations": ["cancel_operation"],
            "audited_read": false,
            "changes": [{"name": "state", "secret": false}],
        }))
    );
    Ok(())
}

#[tokio::test]
async fn only_the_list_itself_is_outside_the_roots() -> TestResult {
    let (status, _, body) = get("/api/v1/audit/actions/operation.cancel").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
    static OTHER: RouteEntry = RouteEntry::new(
        Method::Get,
        "/api/v1/audit/records",
        Credential::Public,
        Audit::ReadNotRecorded,
    );
    assert!(RouteTable::new(vec![&OTHER]).is_err());
    Ok(())
}

/// What is wrong with an entry's action, if anything.
fn problem(entry: &RouteEntry) -> Option<String> {
    let (action, audited_read) = match entry.makes() {
        Audit::ReadNotRecorded => return None,
        Audit::Action(action) => (action, false),
        Audit::AuditedRead(action) => (action, true),
    };
    let what = format!("{} {}: `{action}`", entry.method, entry.path);
    let Some(registered) = audit_action(action) else {
        return Some(format!("{what} is not in the registry"));
    };
    if registered.audited_read != audited_read {
        return Some(format!("{what}: the registry's `audited_read` differs"));
    }
    match entry.doc {
        Some(doc) if !registered.operations.contains(&doc.operation_id) => Some(format!(
            "{what}: the registry does not name the operation `{}`",
            doc.operation_id
        )),
        _ => None,
    }
}

#[test]
fn every_recorded_entry_of_the_frame_is_in_the_registry() {
    let problems: Vec<String> = frame_entries().into_iter().filter_map(problem).collect();
    assert!(problems.is_empty(), "{problems:#?}");
}

#[test]
fn an_unregistered_action_is_named() {
    let entry = |audit| {
        RouteEntry::new(
            Method::Post,
            "/api/v1/w/{ws}/jobs",
            Credential::Public,
            audit,
        )
    };
    let texts = [
        problem(&entry(Audit::Action("job.nothing"))),
        problem(&entry(Audit::AuditedRead("operation.cancel"))),
        problem(&entry(Audit::Action("operation.cancel"))),
        problem(&entry(Audit::Action("operation.cancel")).doc(Doc {
            operation_id: "stop_operation",
            summary: "Another operation.",
            request: None,
            answers: &[],
        })),
    ];
    assert!(
        texts[0]
            .as_ref()
            .is_some_and(|t| t.contains("`job.nothing` is not in the registry"))
    );
    assert!(
        texts[1]
            .as_ref()
            .is_some_and(|t| t.contains("`audited_read` differs"))
    );
    assert_eq!(texts[2], None);
    assert!(
        texts[3]
            .as_ref()
            .is_some_and(|t| t.contains("does not name the operation `stop_operation`"))
    );
}
