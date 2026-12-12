// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Every answer is counted once, by route template, method and code, and the ops listener's `GET /metrics`
//! ([`serve::ops_router`]) serves what the probe renders of it.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::serve::{self, OpsProbe, ProbeFuture, ops_entries};
use krishiv_platform_api::{
    ApiRouter, Audit, Credential, FrameConfig, Listener, Method, Metrics, Protocol, RouteEntry,
    RouteTable,
};
use krishiv_platform_types::{ApiError, SupportId};
use tower::ServiceExt;

type TestResult = Result<(), Box<dyn std::error::Error>>;

static THING: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/things/{thing}",
    Credential::Public,
    Audit::ReadNotRecorded,
);

static SLOW: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/slow",
    Credential::Public,
    Audit::ReadNotRecorded,
);

async fn thing() -> &'static str {
    "a thing"
}

async fn slow() -> &'static str {
    tokio::time::sleep(Duration::from_secs(60)).await;
    "late"
}

/// Refuses a request that says it has no credential.
async fn authentication(request: Request, next: Next) -> Response {
    if request.headers().contains_key("x-no-credential") {
        StatusCode::UNAUTHORIZED.into_response()
    } else {
        next.run(request).await
    }
}

fn app(metrics: &Arc<Metrics>) -> Result<Router, Box<dyn std::error::Error>> {
    let table = RouteTable::new(vec![&THING, &SLOW]).map_err(|p| format!("{p:?}"))?;
    let config = FrameConfig {
        deadline: Duration::from_millis(200),
        metrics: Arc::clone(metrics),
        ..FrameConfig::default()
    };
    Ok(ApiRouter::<()>::new(table, Listener::Public)
        .authenticate(axum::middleware::from_fn(authentication))
        .mount(&THING, thing)?
        .mount(&SLOW, slow)?
        .finish((), config)?)
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> Result<StatusCode, Box<dyn std::error::Error>> {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    Ok(app
        .clone()
        .oneshot(request.body(Body::empty())?)
        .await?
        .status())
}

/// The requests counted for one series.
fn counted(text: &str, route: &str, method: &str, code: &str) -> Option<String> {
    let series = format!(
        "krishiv_platform_http_requests_total{{route=\"{route}\",method=\"{method}\",code=\"{code}\"}} "
    );
    text.lines()
        .find_map(|line| line.strip_prefix(&series).map(str::to_owned))
}

#[tokio::test]
async fn answers_are_counted_by_template_method_and_code() -> TestResult {
    let metrics = Arc::new(Metrics::new());
    let app = app(&metrics)?;
    let template = "/api/v1/org/things/{thing}";
    for name in ["payroll", "salaries"] {
        let path = format!("/api/v1/org/things/{name}");
        assert_eq!(call(&app, "GET", &path, &[]).await?, StatusCode::OK);
    }
    // A method the path does not take reached the path; a made-up method is `other`.
    let path = "/api/v1/org/things/payroll";
    assert_eq!(
        call(&app, "DELETE", path, &[]).await?,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        call(&app, "BREW", path, &[]).await?,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        call(&app, "GET", "/api/v1/org/nothing/here", &[]).await?,
        StatusCode::NOT_FOUND
    );
    // Refused ahead of routing: no route.
    assert_eq!(
        call(&app, "GET", path, &[("x-no-credential", "1")]).await?,
        StatusCode::UNAUTHORIZED
    );
    // Dropped at the deadline: still its route's.
    assert_eq!(
        call(&app, "GET", "/api/v1/org/slow", &[]).await?,
        StatusCode::SERVICE_UNAVAILABLE
    );

    let text = metrics.render();
    for (route, method, code, count) in [
        (template, "GET", "ok", "2"),
        (template, "DELETE", "invalid_request", "1"),
        (template, "other", "invalid_request", "1"),
        ("unmatched", "GET", "not_found", "1"),
        ("unmatched", "GET", "unauthenticated", "1"),
        ("/api/v1/org/slow", "GET", "unavailable", "1"),
    ] {
        assert_eq!(
            counted(&text, route, method, code).as_deref(),
            Some(count),
            "{route} {method} {code}\n{text}"
        );
    }
    assert!(
        !text.contains("payroll") && !text.contains("BREW"),
        "a caller's text is no label:\n{text}"
    );
    Ok(())
}

fn protocol_error(error: &ApiError, _: SupportId) -> Response {
    StatusCode::from_u16(error.status())
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
        .into_response()
}

#[tokio::test]
async fn a_protocol_roots_answers_are_counted_by_its_template() -> TestResult {
    let metrics = Arc::new(Metrics::new());
    let protocol = Router::new().route("/v1/tables/{table}", axum::routing::get(thing));
    let table = RouteTable::new(vec![&THING]).map_err(|p| format!("{p:?}"))?;
    let app = ApiRouter::<()>::new(table, Listener::Public)
        .mount(&THING, thing)?
        .protocol(Protocol::new("/proto", protocol, protocol_error))?
        .finish(
            (),
            FrameConfig {
                metrics: Arc::clone(&metrics),
                ..FrameConfig::default()
            },
        )?;
    for name in ["payroll", "salaries"] {
        let path = format!("/proto/v1/tables/{name}");
        assert_eq!(call(&app, "GET", &path, &[]).await?, StatusCode::OK);
    }
    // Under the root but routed by nothing: no template.
    assert_eq!(
        call(&app, "GET", "/proto/v1/nothing", &[]).await?,
        StatusCode::NOT_FOUND
    );
    let text = metrics.render();
    assert_eq!(
        counted(&text, "/proto/v1/tables/{table}", "GET", "ok").as_deref(),
        Some("2"),
        "{text}"
    );
    assert_eq!(
        counted(&text, "unmatched", "GET", "not_found").as_deref(),
        Some("1"),
        "{text}"
    );
    assert!(
        !text.contains("payroll"),
        "a caller's text is no label:\n{text}"
    );
    Ok(())
}

/// A probe that renders the program's metrics, as platformd's does.
struct Renders(Arc<Metrics>);

impl OpsProbe for Renders {
    fn ready(&self) -> ProbeFuture<'_, bool> {
        Box::pin(async { true })
    }

    fn metrics(&self) -> ProbeFuture<'_, String> {
        let text = self.0.render();
        Box::pin(async move { text })
    }
}

#[tokio::test]
async fn the_ops_listener_serves_the_metrics() -> TestResult {
    let metrics = Arc::new(Metrics::new());
    let app = app(&metrics)?;
    call(&app, "GET", "/api/v1/org/things/one", &[]).await?;
    let ops = serve::ops_router(
        RouteTable::new(ops_entries()).map_err(|p| format!("{p:?}"))?,
        Arc::new(Renders(Arc::clone(&metrics))),
        FrameConfig {
            metrics: Arc::clone(&metrics),
            ..FrameConfig::default()
        },
    )?;
    let expected = metrics.render();
    let answer = ops
        .oneshot(Request::get(serve::METRICS.path).body(Body::empty())?)
        .await?;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(
        answer.headers().get(header::CONTENT_TYPE),
        Some(&header::HeaderValue::from_static(
            "text/plain; version=0.0.4; charset=utf-8"
        ))
    );
    let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await?;
    assert_eq!(std::str::from_utf8(&body)?, expected);
    // The ops frame counts its own answer after it is written.
    assert_eq!(
        counted(&metrics.render(), "/metrics", "GET", "ok").as_deref(),
        Some("1")
    );
    // The public router serves no metrics.
    assert_eq!(
        call(&app, "GET", serve::METRICS.path, &[]).await?,
        StatusCode::NOT_FOUND
    );
    Ok(())
}
