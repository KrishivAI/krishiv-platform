// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The setup page over HTTP on a real Postgres (AO1-S; `KRISHIV_PLATFORM_TEST_DATABASE_URL`): the five steps in
//! order, the caller's own records only; hiding and showing the page is the caller's own; the event a step
//! appends carries the page as it then reads; the refusals (no caller 401, a wrong id prefix 404, the access
//! check's 404, a caller with no member row 409).

use std::error::Error;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::onboarding::{announce, mount_onboarding, onboarding_entries};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_store::Store;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode, PersonId, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

async fn fixture() -> Result<(TestDb, Caller, Uuid), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let caller = Caller {
        org_id: Uuid::new_v4(),
        principal_id: Uuid::new_v4(),
    };
    let workspace = Uuid::new_v4();
    let mut tx = db.store.organization(caller.org_id).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(caller.org_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', 'w', 'local')",
    )
    .bind(caller.org_id)
    .bind(workspace)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((db, caller, workspace))
}

/// A decision fixed for the test: allow, or refuse with this error.
struct Decide(Option<ApiError>);

impl AccessCheck for Decide {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static krishiv_platform_api::RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        let refused = self.0.clone();
        Box::pin(async move { refused.map_or(Ok(()), Err) })
    }
}

fn build(caller: Option<Caller>, store: &Store, access: Decide) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(onboarding_entries()).map_err(|p| format!("{p:?}"))?;
    let mut router = ApiRouter::new(table, Listener::Public).access(Arc::new(access));
    if let Some(c) = caller {
        router = router.authenticate(Extension(c));
    }
    Ok(mount_onboarding(router, store)?.finish((), FrameConfig::default())?)
}

/// Sends one request with no body; an answer with no body reads as `null`.
async fn send(
    app: &Router,
    method: &str,
    uri: &str,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())?,
        )
        .await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    if bytes.is_empty() {
        return Ok((status, Value::Null));
    }
    Ok((status, serde_json::from_slice(&bytes)?))
}

fn uri(ws: Uuid) -> String {
    format!("/api/v1/w/{}/onboarding", WorkspaceId::from_uuid(ws))
}

/// Makes `principal` a person and a member of the workspace.
async fn member(store: &Store, (org, ws): (Uuid, Uuid), principal: Uuid) -> TestResult {
    let mut tx = store.organization(org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', $3, $3, $3 || '@example.com', $3 || '@example.com')",
    )
    .bind(org)
    .bind(principal)
    .bind(principal.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(principal)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// An allowed `mcp_token.issue` record of `principal`.
async fn connected(store: &Store, (org, ws): (Uuid, Uuid), principal: Uuid) -> TestResult {
    let mut tx = store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO audit_records (org_id, workspace_id, at, id, source, principal_id, action, outcome) \
         VALUES ($1, $2, clock_timestamp(), gen_random_uuid(), 'platform', $3, 'mcp_token.issue', 'allowed')",
    )
    .bind(org)
    .bind(ws)
    .bind(PersonId::from_uuid(principal).to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

fn done(body: &Value) -> Vec<(&str, bool)> {
    body["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            (
                s["step"].as_str().unwrap_or_default(),
                s["done"].as_bool().unwrap_or_default(),
            )
        })
        .collect()
}

#[tokio::test]
async fn the_five_steps_are_the_callers_own() -> TestResult {
    let (db, caller, ws) = fixture().await?;
    let app = build(Some(caller), &db.store, Decide(None))?;
    let key = (caller.org_id, ws);
    connected(&db.store, key, Uuid::new_v4()).await?;
    let (status, body) = send(&app, "GET", &uri(ws)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["workspace_id"], WorkspaceId::from_uuid(ws).to_string());
    assert_eq!(body["dismissed"], false);
    assert_eq!(
        body["sample"],
        json!({"state": "absent", "operation": null})
    );
    assert_eq!(
        done(&body),
        [
            ("installed", false),
            ("organization", true),
            ("mcp_connected", false),
            ("data_connected", false),
            ("first_query", false),
        ],
        "another person's token turns nothing"
    );
    let step = &body["steps"][2];
    assert_eq!(step["at"], Value::Null);
    assert!(step["from"].as_str().is_some_and(|f| !f.is_empty()));

    connected(&db.store, key, caller.principal_id).await?;
    let (_, body) = send(&app, "GET", &uri(ws)).await?;
    assert_eq!(done(&body)[2], ("mcp_connected", true));
    assert!(body["steps"][2]["at"].is_string(), "{body}");
    Ok(())
}

#[tokio::test]
async fn progress_cannot_be_written() -> TestResult {
    let (db, caller, ws) = fixture().await?;
    let app = build(Some(caller), &db.store, Decide(None))?;
    for method in ["POST", "PUT", "PATCH", "DELETE"] {
        let (status, _) = send(&app, method, &uri(ws)).await?;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method}");
    }
    Ok(())
}

#[tokio::test]
async fn a_member_hides_the_page_for_themselves_and_shows_it_again() -> TestResult {
    let (db, caller, ws) = fixture().await?;
    let key = (caller.org_id, ws);
    let other = Caller {
        org_id: caller.org_id,
        principal_id: Uuid::new_v4(),
    };
    member(&db.store, key, caller.principal_id).await?;
    member(&db.store, key, other.principal_id).await?;
    let app = build(Some(caller), &db.store, Decide(None))?;
    let others = build(Some(other), &db.store, Decide(None))?;

    let (status, body) = send(&app, "POST", &format!("{}:dismiss", uri(ws))).await?;
    assert_eq!((status, &body), (StatusCode::NO_CONTENT, &Value::Null));
    assert_eq!(send(&app, "GET", &uri(ws)).await?.1["dismissed"], true);
    assert_eq!(send(&others, "GET", &uri(ws)).await?.1["dismissed"], false);

    let (status, _) = send(&app, "POST", &format!("{}:restore", uri(ws))).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(send(&app, "GET", &uri(ws)).await?.1["dismissed"], false);
    Ok(())
}

#[tokio::test]
async fn a_caller_with_no_member_row_cannot_hide_the_page() -> TestResult {
    let (db, caller, ws) = fixture().await?;
    let app = build(Some(caller), &db.store, Decide(None))?;
    let (status, body) = send(&app, "POST", &format!("{}:dismiss", uri(ws))).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "conflict");
    assert_eq!(send(&app, "GET", &uri(ws)).await?.1["dismissed"], false);
    Ok(())
}

#[tokio::test]
async fn the_event_carries_the_page_as_it_now_reads() -> TestResult {
    let (db, caller, ws) = fixture().await?;
    let key = (caller.org_id, ws);
    connected(&db.store, key, caller.principal_id).await?;
    let mut tx = db.store.workspace(caller.org_id, ws).await?;
    announce(&mut tx, ws, caller.principal_id).await?;
    announce(&mut tx, ws, caller.principal_id).await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(caller.org_id, ws).await?;
    let events: Vec<(String, Uuid, Option<Uuid>, Value)> = sqlx::query_as(
        "SELECT subject_type, subject_id, workspace_id, data FROM outbox \
         WHERE type = 'onboarding.changed' ORDER BY seq",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(events.len(), 2, "two events of one person do not collide");
    let app = build(Some(caller), &db.store, Decide(None))?;
    let (_, page) = send(&app, "GET", &uri(ws)).await?;
    for (kind, subject, workspace, data) in &events {
        assert_eq!(
            (kind.as_str(), *subject, *workspace),
            ("onboarding", caller.principal_id, Some(ws))
        );
        assert_eq!(data, &page);
    }
    Ok(())
}

#[tokio::test]
async fn refusals() -> TestResult {
    let (db, caller, ws) = fixture().await?;
    let paths = [
        ("GET", uri(ws)),
        ("POST", format!("{}:dismiss", uri(ws))),
        ("POST", format!("{}:restore", uri(ws))),
    ];
    let nobody = build(None, &db.store, Decide(None))?;
    let hidden = ApiError::new(ErrorCode::NotFound, "no such workspace");
    let kept_out = build(Some(caller), &db.store, Decide(Some(hidden)))?;
    let app = build(Some(caller), &db.store, Decide(None))?;
    for (method, path) in &paths {
        let (status, _) = send(&nobody, method, path).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
        let (status, _) = send(&kept_out, method, path).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
        let wrong = path.replace("/w/ws_", "/w/usr_");
        assert_ne!(&wrong, path);
        let (status, _) = send(&app, method, &wrong).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {wrong}");
    }
    Ok(())
}
