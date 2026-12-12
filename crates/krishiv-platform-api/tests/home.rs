// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The workspace's home over HTTP on a real Postgres (API1-6; `KRISHIV_PLATFORM_TEST_DATABASE_URL`): an empty
//! workspace is "0 of 3" with no compute; the caller's own records turn steps done and another person's do not;
//! sections add recent items, which come back newest first and cut at ten, and a compute; the refusals (no caller
//! 401, a wrong id prefix 404, the access check's 404).

use std::error::Error;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use jiff::Timestamp;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::home::{
    Home, HomeBody, HomeCompute, HomeSection, RecentItem, RecentKind, SectionFuture, home_entries,
    mount_home,
};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PersonId, PlatformId, WorkspaceId};
use serde_json::Value;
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
struct Decide(Option<krishiv_platform_types::ApiError>);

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

fn build(caller: Option<Caller>, home: &Home, access: Decide) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(home_entries()).map_err(|p| format!("{p:?}"))?;
    let mut router = ApiRouter::new(table, Listener::Public).access(Arc::new(access));
    if let Some(c) = caller {
        router = router.authenticate(Extension(c));
    }
    Ok(mount_home(router, home)?.finish((), FrameConfig::default())?)
}

async fn get(app: &Router, uri: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty())?)
        .await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

fn uri(ws: Uuid) -> String {
    format!("/api/v1/w/{}/home", WorkspaceId::from_uuid(ws))
}

/// An allowed audit record of `principal` in the workspace.
async fn record(
    store: &Store,
    (org, ws): (Uuid, Uuid),
    principal: &str,
    action: &str,
    state: Option<&str>,
) -> TestResult {
    let mut tx = store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO audit_records (org_id, workspace_id, at, id, source, principal_id, action, outcome, details) \
         VALUES ($1, $2, clock_timestamp(), gen_random_uuid(), 'platform', $3, $4, 'allowed', $5::text::jsonb)",
    )
    .bind(org)
    .bind(ws)
    .bind(principal)
    .bind(action)
    .bind(state.map(|s| format!(r#"{{"state": "{s}"}}"#)))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn an_empty_workspace_is_zero_of_three_with_no_compute() -> TestResult {
    let (db, caller, ws) = fixture().await?;
    let app = build(Some(caller), &Home::new(db.store.clone()), Decide(None))?;
    let (status, body) = get(&app, &uri(ws)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        serde_json::json!({
            "workspace_id": WorkspaceId::from_uuid(ws).to_string(),
            "recent": [],
            "failed_runs": [],
            "first_steps": {
                "done": 0,
                "total": 3,
                "steps": [
                    {"step": "mcp_connected", "at": null},
                    {"step": "data_connected", "at": null},
                    {"step": "first_query", "at": null},
                ],
            },
            "compute": null,
        })
    );
    Ok(())
}

#[tokio::test]
async fn the_callers_own_records_turn_steps_done() -> TestResult {
    let (db, caller, ws) = fixture().await?;
    let me = PersonId::from_uuid(caller.principal_id).to_string();
    let other = PersonId::from_uuid(Uuid::new_v4()).to_string();
    let key = (caller.org_id, ws);
    record(&db.store, key, &other, "mcp_token.issue", None).await?;
    record(
        &db.store,
        key,
        &other,
        "mcp_statement.run",
        Some("finished"),
    )
    .await?;
    let app = build(Some(caller), &Home::new(db.store.clone()), Decide(None))?;
    let (_, body) = get(&app, &uri(ws)).await?;
    assert_eq!(body["first_steps"]["done"], 0, "another person's records");

    record(&db.store, key, &me, "mcp_token.issue", None).await?;
    record(&db.store, key, &me, "mcp_statement.run", Some("finished")).await?;
    let (_, body) = get(&app, &uri(ws)).await?;
    assert_eq!(body["first_steps"]["done"], 2);
    let steps = &body["first_steps"]["steps"];
    assert!(
        steps[0]["at"]
            .as_str()
            .is_some_and(|at| at.parse::<Timestamp>().is_ok())
    );
    assert!(steps[1]["at"].is_null(), "no sample or connection yet");
    assert!(steps[2]["at"].is_string());
    Ok(())
}

/// A section that adds `n` queries a second apart, and a compute; it checks it sees the caller and a workspace
/// transaction.
struct Fake {
    n: i64,
    want: Caller,
}

impl HomeSection for Fake {
    fn fill<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        body: &'a mut HomeBody,
    ) -> SectionFuture<'a> {
        Box::pin(async move {
            assert_eq!(*caller, self.want);
            let ws: Option<String> = sqlx::query_scalar(
                "SELECT nullif(current_setting('krishiv.workspace_id', true), '')",
            )
            .fetch_one(&mut **tx)
            .await?;
            assert!(ws.is_some());
            for i in 0..self.n {
                body.recent.push(RecentItem {
                    kind: RecentKind::Query,
                    id: format!("q{i:02}"),
                    state: "succeeded".to_owned(),
                    at: Timestamp::from_second(1_800_000_000 + i).unwrap_or(Timestamp::UNIX_EPOCH),
                });
            }
            body.compute = Some(HomeCompute {
                name: "default".to_owned(),
                state: "stopped".to_owned(),
                size: "small".to_owned(),
                idle_timeout_seconds: Some(1800),
            });
            Ok(())
        })
    }
}

#[tokio::test]
async fn sections_fill_recent_newest_first_cut_at_ten() -> TestResult {
    let (db, caller, ws) = fixture().await?;
    let home = Home::new(db.store.clone()).section(Arc::new(Fake {
        n: 12,
        want: caller,
    }));
    let app = build(Some(caller), &home, Decide(None))?;
    let (status, body) = get(&app, &uri(ws)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids: Vec<&str> = body["recent"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "q11", "q10", "q09", "q08", "q07", "q06", "q05", "q04", "q03", "q02"
        ]
    );
    assert_eq!(body["recent"][0]["kind"], "query");
    assert_eq!(body["recent"][0]["at"], "2027-01-15T08:00:11Z");
    assert_eq!(
        body["compute"],
        serde_json::json!({"name": "default", "state": "stopped", "size": "small", "idle_timeout_seconds": 1800})
    );
    Ok(())
}

#[tokio::test]
async fn refusals() -> TestResult {
    let (db, caller, ws) = fixture().await?;
    let home = Home::new(db.store.clone());
    let anonymous = build(None, &home, Decide(None))?;
    let (status, body) = get(&anonymous, &uri(ws)).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    let app = build(Some(caller), &home, Decide(None))?;
    let (status, body) = get(&app, "/api/v1/w/op_00000000000000000000000000/home").await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    let hidden = build(
        Some(caller),
        &home,
        Decide(Some(krishiv_platform_types::ApiError::not_found())),
    )?;
    let (status, body) = get(&hidden, &uri(ws)).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    Ok(())
}
