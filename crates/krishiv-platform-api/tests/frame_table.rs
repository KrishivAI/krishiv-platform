// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The conventions test over the frame's whole route table (`api.md` section 6 row 1; API1-1): every entry of
//! [`frame_entries`] is mounted as `platformd` mounts it and called in its public form. Every answer carries
//! `X-Request-Id` and `Cache-Control: no-store`, and every error the one shape with that support id. A route
//! that needs a credential answers `401` without one. Every action is `POST` only, and an unknown suffix is
//! `404`. Every list entry orders by a total order ending in `id`. A module's entries join this table through
//! `platformd`'s composition and are called the same way. `conventions.rs` checks the behaviours a store-free
//! test resource can show (paging, `ETag`, `If-Match`), and `operations.rs` the operations themselves.

use std::error::Error;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::health::{Health, mount_health};
use krishiv_platform_api::home::{Home, mount_home};
use krishiv_platform_api::limits::mount_limits;
use krishiv_platform_api::onboarding::mount_onboarding;
use krishiv_platform_api::operation_routes::{Operations, mount_operations};
use krishiv_platform_api::usage::{Usage, mount_usage};
use krishiv_platform_api::{
    ApiRouter, Caller, Credential, ErrorLine, ErrorLog, FrameConfig, Listener, Method, PathShape,
    REQUEST_ID, RouteTable, frame_entries,
};
use krishiv_platform_store::{Store, StoreConfig};
use krishiv_platform_types::{OperationId, PlatformId, WorkspaceId};
use serde_json::Value;
use sqlx::postgres::PgConnectOptions;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// A store that never connects: every call here is refused before it reads (no credential).
fn lazy_store() -> Store {
    let options = PgConnectOptions::new().host("127.0.0.1").port(9);
    Store::connect_lazy(&StoreConfig {
        app: options.clone(),
        cross_org: options.clone(),
        position: options.clone(),
        housekeeping: options,
        app_max_connections: 1,
        cross_org_max_connections: 1,
        acquire_timeout: std::time::Duration::from_millis(100),
    })
}

/// Lets every caller through: the refusals are `operations.rs`'s.
struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static krishiv_platform_api::RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

impl HoldsCheck for Allow {
    fn holds<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async { Ok(true) })
    }
}

/// The frame's table mounted as `platformd` mounts it, with `caller` signed in (or nobody).
fn app_as(caller: Option<Caller>) -> Result<(RouteTable, Router), Box<dyn Error>> {
    let table = RouteTable::new(frame_entries()).map_err(|p| format!("{p:?}"))?;
    let mut router = ApiRouter::new(table.clone(), Listener::Public).access(Arc::new(Allow));
    if let Some(c) = caller {
        router = router.authenticate(axum::Extension(c));
    }
    Ok((
        table,
        mount_frame(router)?.finish((), FrameConfig::default())?,
    ))
}

/// Every route of the frame's table, mounted as `platformd` mounts them: the one place both builders take them
/// from, so an entry added to the table cannot be left unmounted in one of them.
fn mount_frame(router: ApiRouter<()>) -> Result<ApiRouter<()>, Box<dyn Error>> {
    let router = mount_operations(
        router
            .mount_version()?
            .mount_audit_actions()?
            .mount_product_events()?,
        &Operations::new(lazy_store()),
    )?;
    let router = mount_home(router, &Home::new(lazy_store()))?;
    let router = mount_onboarding(router, &lazy_store())?;
    let router = mount_health(router, &Health::new(lazy_store()))?;
    let router = mount_limits(router)?;
    Ok(mount_usage(
        router,
        &Usage::new(
            lazy_store(),
            Arc::new(krishiv_platform_store::clock::SystemClock),
            Arc::new(Allow),
        ),
    )?)
}

fn app() -> Result<(RouteTable, Router), Box<dyn Error>> {
    app_as(None)
}

/// The entry's public path with its parameters filled.
fn concrete(path: &str) -> String {
    let ws = WorkspaceId::from_uuid(Uuid::from_u128(1)).to_string();
    let op = OperationId::from_uuid(Uuid::from_u128(2)).to_string();
    path.replace("{ws}", &ws).replace("{op}", &op)
}

async fn call(
    app: &Router,
    method: Method,
    path: &str,
) -> Result<(StatusCode, axum::http::HeaderMap, Value), Box<dyn Error>> {
    let body = if method == Method::Get { "" } else { "{}" };
    call_with(app, method, path, body).await
}

async fn call_with(
    app: &Router,
    method: Method,
    path: &str,
    body: &str,
) -> Result<(StatusCode, axum::http::HeaderMap, Value), Box<dyn Error>> {
    let request = Request::builder()
        .method(method.as_str())
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok((status, headers, body))
}

fn assert_frame(status: StatusCode, headers: &axum::http::HeaderMap, body: &Value, what: &str) {
    assert_eq!(
        headers.get(header::CACHE_CONTROL),
        Some(&HeaderValue::from_static("no-store")),
        "{what}"
    );
    let id = headers.get(REQUEST_ID).and_then(|v| v.to_str().ok());
    assert!(id.is_some_and(|id| id.len() == 32), "{what}: {id:?}");
    if status.is_client_error() || status.is_server_error() {
        assert!(body["error"]["code"].is_string(), "{what}: {body}");
        assert_eq!(body["error"]["support_id"].as_str(), id, "{what}");
    }
}

/// The system health is `platformd`'s alone (self-hosted): the frame's table does not hold it, so a router built
/// from the frame answers `404` to it, also to a signed-in caller.
#[tokio::test]
async fn the_system_health_is_not_in_the_frame() -> TestResult {
    let caller = Caller {
        org_id: Uuid::from_u128(3),
        principal_id: Uuid::from_u128(4),
    };
    let (table, app) = app_as(Some(caller))?;
    let path = krishiv_platform_api::system_health::GET_SYSTEM_HEALTH.path;
    assert!(table.entries().iter().all(|e| e.path != path));
    let (status, headers, body) = call(&app, Method::Get, path).await?;
    assert_frame(status, &headers, &body, path);
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    Ok(())
}

#[tokio::test]
async fn every_frame_entry_answers_in_the_frame_and_asks_for_its_credential() -> TestResult {
    let (table, app) = app()?;
    assert!(table.entries().len() >= 5, "{}", table.entries().len());
    for entry in table.on(Listener::Public) {
        let path = concrete(entry.path);
        let what = format!("{} {path}", entry.method);
        let (status, headers, body) = call(&app, entry.method, &path).await?;
        assert_frame(status, &headers, &body, &what);
        match entry.credential {
            Credential::Public => assert_eq!(status, StatusCode::OK, "{what}: {body}"),
            Credential::Needs { .. } => {
                assert_eq!(status, StatusCode::UNAUTHORIZED, "{what}: {body}");
                assert_eq!(body["error"]["code"], "unauthenticated", "{what}");
            }
            Credential::Caller => panic_free_fail(&what)?,
        }
        if let Some(order) = entry.list_order {
            assert_eq!(order.last(), Some(&"id"), "{what}");
        }
        if !matches!(entry.shape(), PathShape::Plain) {
            // An action is `POST` only, and an unknown verb on the same object is `404`.
            for other in [Method::Get, Method::Patch, Method::Put, Method::Delete] {
                let (status, headers, body) = call(&app, other, &path).await?;
                assert_frame(status, &headers, &body, &what);
                assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{other} {path}");
            }
            let unknown = format!(
                "{}:no-such-verb",
                &path[..path.rfind(':').unwrap_or(path.len())]
            );
            let (status, headers, body) = call(&app, Method::Post, &unknown).await?;
            assert_frame(status, &headers, &body, &unknown);
            assert_eq!(status, StatusCode::NOT_FOUND, "{unknown}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn every_write_entry_refuses_an_unknown_field() -> TestResult {
    let caller = Caller {
        org_id: Uuid::from_u128(3),
        principal_id: Uuid::from_u128(4),
    };
    let (table, app) = app_as(Some(caller))?;
    let mut writes = 0;
    for entry in table.on(Listener::Public).filter(|e| e.method.is_write()) {
        let path = concrete(entry.path);
        let (status, headers, body) =
            call_with(&app, entry.method, &path, r#"{"no_such_field": 1}"#).await?;
        assert_frame(status, &headers, &body, &path);
        assert_eq!(
            (status, body["error"]["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("invalid_request")),
            "{} {path}: {body}",
            entry.method
        );
        writes += 1;
    }
    assert!(writes >= 2, "{writes}");
    Ok(())
}

/// A public entry is never called by caller kind (the table refuses it); reaching this is a failure.
fn panic_free_fail(what: &str) -> TestResult {
    Err(format!("{what}: a public entry with an internal credential").into())
}

type Lines = Arc<Mutex<Vec<ErrorLine>>>;

/// The frame's table with every error line kept.
fn app_logging() -> Result<(Router, Lines), Box<dyn Error>> {
    let lines: Lines = Arc::default();
    let kept = Arc::clone(&lines);
    let config = FrameConfig {
        allowed_origins: vec![HeaderValue::from_static("https://console.krishiv.test")],
        error_log: ErrorLog::new(move |line| {
            if let Ok(mut lines) = kept.lock() {
                lines.push(line.clone());
            }
        }),
        ..FrameConfig::default()
    };
    let table = RouteTable::new(frame_entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public).access(Arc::new(Allow));
    Ok((mount_frame(router)?.finish((), config)?, lines))
}

#[tokio::test]
async fn every_error_answer_is_logged_with_its_support_id() -> TestResult {
    let (app, logged) = app_logging()?;
    // A route miss (no cause behind it) and a cookie write from a foreign origin (refused by the frame).
    let miss = Request::get("/api/v1/no/such/route")
        .header("x-request-id", "caller-1")
        .body(Body::empty())?;
    let miss = app.clone().oneshot(miss).await?;
    assert_eq!(miss.status(), StatusCode::NOT_FOUND);
    let miss_id = miss
        .headers()
        .get(REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let refused = Request::post("/api/v1/operations")
        .header(header::COOKIE, "__Host-krishiv_session=x")
        .header(header::ORIGIN, "https://evil.test")
        .body(Body::from("{}"))?;
    let refused = app.clone().oneshot(refused).await?;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let refused_id = refused
        .headers()
        .get(REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    // A matched route that refuses (no credential) names its template, not the path with ids.
    let table = RouteTable::new(frame_entries()).map_err(|p| format!("{p:?}"))?;
    let needs = table
        .on(Listener::Public)
        .find(|e| matches!(e.credential, Credential::Needs { .. }) && e.path.contains("{op}"))
        .ok_or("no entry with a parameter that needs a credential")?;
    let (status, _, _) = call(&app, needs.method, &concrete(needs.path)).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // An action route names its public template (`...{op}:cancel`), not the router's inner `/-/` form.
    let action = table
        .on(Listener::Public)
        .find(|e| {
            matches!(e.credential, Credential::Needs { .. })
                && matches!(
                    e.shape(),
                    krishiv_platform_api::PathShape::ObjectAction { .. }
                )
        })
        .ok_or("no object action that needs a credential")?;
    let (status, _, _) = call(&app, action.method, &concrete(action.path)).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // A caller's oversized `X-Request-Id` is not kept, so it cannot enlarge every line.
    let huge = "x".repeat(100_000);
    let big = Request::get("/api/v1/no/such/route")
        .header("x-request-id", huge)
        .body(Body::empty())?;
    let _ = app.clone().oneshot(big).await?;
    // A caller's 100,000-byte extension method is logged as a fixed word.
    let long_method = Request::builder()
        .method("A".repeat(100_000).as_str())
        .uri("/api/v1/no/such/route")
        .body(Body::empty())?;
    let _ = app.clone().oneshot(long_method).await?;
    let lines = logged.lock().map(|l| l.clone()).unwrap_or_default();
    assert_eq!(lines.len(), 6, "{lines:?}");
    assert_eq!(lines[5].method.as_deref(), Some("other"), "{lines:?}");
    assert_eq!(lines[3].route.as_deref(), Some(action.path), "{lines:?}");
    assert!(lines[3].route.as_deref().unwrap_or("").contains(':'));
    assert_eq!(lines[4].request_id, None, "{lines:?}");
    assert_eq!(lines[2].route.as_deref(), Some(needs.path), "{lines:?}");
    assert!(!lines[2].route.as_deref().unwrap_or("").contains("0000"));
    assert_eq!(Some(lines[0].support_id.clone()), miss_id);
    assert_eq!((lines[0].status, lines[0].code), (404, "not_found"));
    assert_eq!(lines[0].method.as_deref(), Some("GET"));
    // No route matched: the path with every segment after the scope a `*`.
    assert_eq!(lines[0].route.as_deref(), Some("/api/v1/*/*/*"));
    assert_eq!(lines[0].request_id.as_deref(), Some("caller-1"));
    assert_eq!(Some(lines[1].support_id.clone()), refused_id);
    assert_eq!(lines[1].status, 403);
    assert_eq!(lines[1].method.as_deref(), Some("POST"));
    // `operations` is no scope of this router, so it is not logged either.
    assert_eq!(lines[1].route.as_deref(), Some("/api/v1/*"));
    // A scope of the router is kept; a device user code where a scope stands is not.
    for path in ["/api/v1/w/wdjbmjht/nothing", "/api/v1/wdjb-mjht"] {
        let (status, _, _) = call(&app, Method::Get, path).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let lines = logged.lock().map(|l| l.clone()).unwrap_or_default();
    assert_eq!(
        lines[6].route.as_deref(),
        Some("/api/v1/w/*/*"),
        "{lines:?}"
    );
    assert_eq!(lines[7].route.as_deref(), Some("/api/v1/*"), "{lines:?}");
    Ok(())
}
