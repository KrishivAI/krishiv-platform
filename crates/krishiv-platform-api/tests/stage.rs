// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The route table's sign-in stage: a restricted session ([`Restricted`]) is `403` with class
//! [`SECOND_FACTOR_REQUIRED`] on a `Needs` route of [`Stage::Full`], reaches a route marked [`RouteEntry::enrol`]
//! with its caller, and counts as no session on a public route. A full session reaches all three with its caller.

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::Response;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, Credential, FrameConfig, Listener, Method, Restricted, RouteEntry,
    RouteTable, SECOND_FACTOR_REQUIRED,
};
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const SELF: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "principal",
};

static FULL: RouteEntry =
    RouteEntry::new(Method::Get, "/api/v1/me/full", SELF, Audit::ReadNotRecorded);
static ENROL: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/me/enrol",
    SELF,
    Audit::ReadNotRecorded,
)
.enrol();
static OPEN: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/auth/open",
    Credential::Public,
    Audit::ReadNotRecorded,
);

/// Lets every caller through: only the stage is under test.
struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

fn caller() -> Caller {
    Caller {
        org_id: Uuid::from_u128(1),
        principal_id: Uuid::from_u128(2),
    }
}

async fn restricted(mut request: Request, next: Next) -> Response {
    request.extensions_mut().insert(caller());
    request.extensions_mut().insert(Restricted);
    next.run(request).await
}

async fn full(mut request: Request, next: Next) -> Response {
    request.extensions_mut().insert(caller());
    next.run(request).await
}

/// Answers whether the handler saw a caller.
async fn sees(request: Request) -> String {
    request.extensions().get::<Caller>().is_some().to_string()
}

fn app(restrict: bool) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(vec![&FULL, &ENROL, &OPEN]).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::<()>::new(table, Listener::Public).access(Arc::new(Allow));
    let router = if restrict {
        router.authenticate(axum::middleware::from_fn(restricted))
    } else {
        router.authenticate(axum::middleware::from_fn(full))
    };
    Ok(router
        .mount(&FULL, sees)?
        .mount(&ENROL, sees)?
        .mount(&OPEN, sees)?
        .finish((), FrameConfig::default())?)
}

async fn get(app: &Router, path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let request = Request::builder()
        .method("GET")
        .uri(path)
        .body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, String::from_utf8(bytes.to_vec())?))
}

#[tokio::test]
async fn a_restricted_session_reaches_only_the_enrol_routes() -> TestResult {
    let app = app(true)?;
    let (status, body) = get(&app, FULL.path).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let body: Value = serde_json::from_str(&body)?;
    assert_eq!(body["error"]["code"], "permission_denied");
    assert_eq!(body["error"]["class"], SECOND_FACTOR_REQUIRED);

    assert_eq!(
        get(&app, ENROL.path).await?,
        (StatusCode::OK, "true".to_owned())
    );
    // A public route sees no session.
    assert_eq!(
        get(&app, OPEN.path).await?,
        (StatusCode::OK, "false".to_owned())
    );
    Ok(())
}

#[tokio::test]
async fn a_full_session_reaches_every_route_with_its_caller() -> TestResult {
    let app = app(false)?;
    for entry in [&FULL, &ENROL, &OPEN] {
        assert_eq!(
            get(&app, entry.path).await?,
            (StatusCode::OK, "true".to_owned()),
            "{}",
            entry.path
        );
    }
    Ok(())
}
