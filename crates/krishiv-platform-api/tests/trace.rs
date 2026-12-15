// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Every request starts its own trace, whose id is the support id; a caller's ids are checked and kept as
//! attributes, never continued; an error answer to an authenticated request marks its trace kept, within its
//! organization's budget.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Extension, Request};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::trace::{TRACEPARENT, parse_traceparent};
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, ClientIds, Credential, FrameConfig, HttpError, KeptBudget, Listener,
    Method, Protocol, REQUEST_ID, RouteEntry, RouteTable, TraceContext,
};
use krishiv_platform_types::{ApiError, ErrorCode, SupportId};
use tower::ServiceExt;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::Registry;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn std::error::Error>>;

static ECHO: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/echo",
    Credential::Public,
    Audit::ReadNotRecorded,
);

static DENIED: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/org/denied",
    Credential::Public,
    Audit::ReadNotRecorded,
);

/// The ids the handler sees, and the `traceparent` it would send on an outbound call.
async fn echo(
    Extension(client): Extension<ClientIds>,
    Extension(context): Extension<TraceContext>,
) -> String {
    let mut out = HeaderMap::new();
    context.inject(&mut out);
    let sent = out
        .get(TRACEPARENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    format!(
        "{}|{}|{}|{sent}",
        client.client_request_id.unwrap_or_default(),
        client.client_trace_id.unwrap_or_default(),
        client.client_span_id.unwrap_or_default(),
    )
}

async fn denied() -> HttpError {
    ApiError::new(ErrorCode::PermissionDenied, "No.").into()
}

/// `x-org` names the caller's organization; without it the request has no credential.
async fn authentication(mut request: Request, next: Next) -> Response {
    let org = request
        .headers()
        .get("x-org")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<Uuid>().ok());
    match org {
        Some(org_id) => {
            request.extensions_mut().insert(Caller {
                org_id,
                principal_id: Uuid::new_v4(),
            });
            next.run(request).await
        }
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

/// The protocol's own error shape, for the frame's errors under its root.
fn proto_error(error: &ApiError, support_id: SupportId) -> Response {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, format!("proto {support_id}")).into_response()
}

/// A protocol route that answers an error of its own, with a body.
async fn proto_conflict() -> Response {
    (StatusCode::CONFLICT, "proto conflict").into_response()
}

fn app(budget: u32) -> Result<Router, Box<dyn std::error::Error>> {
    let table = RouteTable::new(vec![&ECHO, &DENIED]).map_err(|p| format!("{p:?}"))?;
    let config = FrameConfig {
        kept_budget: Arc::new(KeptBudget::new(budget, Duration::from_secs(60))),
        ..FrameConfig::default()
    };
    Ok(ApiRouter::<()>::new(table, Listener::Public)
        .authenticate(axum::middleware::from_fn(authentication))
        .mount(&ECHO, echo)?
        .mount(&DENIED, denied)?
        .protocol(Protocol::new(
            "/proto",
            Router::new().route("/conflict", axum::routing::get(proto_conflict)),
            proto_error,
        ))?
        .finish((), config)?)
}

/// The fields of every `request` span, by span.
#[derive(Clone, Default)]
struct Spans(Arc<Mutex<HashMap<u64, BTreeMap<String, String>>>>);

struct Fields<'a>(&'a mut BTreeMap<String, String>);

impl Visit for Fields<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

impl<S: tracing::Subscriber> Layer<S> for Spans {
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, _: Context<'_, S>) {
        if attributes.metadata().name() == "request" {
            let mut spans = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let fields = spans.entry(id.into_u64()).or_default();
            attributes.record(&mut Fields(fields));
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _: Context<'_, S>) {
        let mut spans = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(fields) = spans.get_mut(&id.into_u64()) {
            values.record(&mut Fields(fields));
        }
    }
}

impl Spans {
    /// The fields of the request span whose trace id is `support_id`.
    fn of(&self, support_id: &str) -> Option<BTreeMap<String, String>> {
        let spans = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        spans
            .values()
            .find(|f| f.get("trace_id").map(String::as_str) == Some(support_id))
            .cloned()
    }
}

struct Answer {
    status: StatusCode,
    support_id: String,
    body: String,
}

async fn call(
    app: &Router,
    path: &str,
    headers: &[(&str, &str)],
) -> Result<Answer, Box<dyn std::error::Error>> {
    let mut request = Request::builder().method("GET").uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app.clone().oneshot(request.body(Body::empty())?).await?;
    let status = response.status();
    let support_id = response
        .headers()
        .get(REQUEST_ID)
        .ok_or("no X-Request-Id")?
        .to_str()?
        .to_owned();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16).await?;
    Ok(Answer {
        status,
        support_id,
        body: String::from_utf8(bytes.to_vec())?,
    })
}

const THEIR_TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const THEIR_SPAN: &str = "b7ad6b7169203331";

#[tokio::test]
async fn a_callers_ids_are_kept_beside_our_trace_never_as_it() -> TestResult {
    let spans = Spans::default();
    let _guard = tracing::subscriber::set_default(Registry::default().with(spans.clone()));
    let app = app(100)?;
    let org = Uuid::new_v4().to_string();
    let traceparent = format!("00-{THEIR_TRACE}-{THEIR_SPAN}-01");
    let answer = call(
        &app,
        ECHO.path,
        &[
            ("x-org", &org),
            ("traceparent", &traceparent),
            ("x-request-id", "cli:run-7"),
        ],
    )
    .await?;
    assert_eq!(answer.status, StatusCode::OK);
    assert_ne!(answer.support_id, THEIR_TRACE);
    let parts: Vec<&str> = answer.body.split('|').collect();
    assert_eq!(parts[..3], ["cli:run-7", THEIR_TRACE, THEIR_SPAN]);
    // An outbound call continues our trace, from the request span.
    let sent = parse_traceparent(parts[3]).ok_or("outbound traceparent")?;
    assert_eq!(sent.trace_id, answer.support_id);
    let span = spans.of(&answer.support_id).ok_or("no request span")?;
    assert_eq!(span.get("span_id"), Some(&sent.span_id));
    assert_eq!(span["client_trace_id"], THEIR_TRACE);
    assert_eq!(span["client_span_id"], THEIR_SPAN);
    assert_eq!(span["client_request_id"], "cli:run-7");
    assert!(!span.contains_key("krishiv.kept"), "{span:?}");
    Ok(())
}

#[tokio::test]
async fn ids_out_of_form_are_dropped_before_anything_stores_them() -> TestResult {
    let spans = Spans::default();
    let _guard = tracing::subscriber::set_default(Registry::default().with(spans.clone()));
    let app = app(100)?;
    let org = Uuid::new_v4().to_string();
    let long = "a".repeat(129);
    for (traceparent, request_id) in [
        (format!("ff-{THEIR_TRACE}-{THEIR_SPAN}-01"), long.as_str()),
        (format!("00-{}-{THEIR_SPAN}-01", "0".repeat(32)), "a b"),
        (format!("00-{THEIR_TRACE}-{}-01", "0".repeat(16)), "x\"y"),
        ("not a trace".to_owned(), ""),
    ] {
        let answer = call(
            &app,
            ECHO.path,
            &[
                ("x-org", &org),
                ("traceparent", &traceparent),
                ("x-request-id", request_id),
            ],
        )
        .await?;
        assert!(
            answer.body.starts_with("|||00-"),
            "{traceparent}: {}",
            answer.body
        );
        let span = spans.of(&answer.support_id).ok_or("no request span")?;
        for field in ["client_trace_id", "client_span_id", "client_request_id"] {
            assert!(
                !span.contains_key(field),
                "{field} of {traceparent}: {span:?}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn an_authenticated_error_marks_its_trace_kept_within_the_budget() -> TestResult {
    let spans = Spans::default();
    let _guard = tracing::subscriber::set_default(Registry::default().with(spans.clone()));
    let app = app(2)?;
    let org = Uuid::new_v4().to_string();
    let other = Uuid::new_v4().to_string();
    let kept = |answer: &Answer| {
        spans
            .of(&answer.support_id)
            .and_then(|s| s.get("krishiv.kept").cloned())
    };
    let ok = call(&app, ECHO.path, &[("x-org", &org)]).await?;
    assert_eq!(kept(&ok), None, "no error body");
    let unauthenticated = call(&app, DENIED.path, &[]).await?;
    assert_eq!(unauthenticated.status, StatusCode::UNAUTHORIZED);
    assert_eq!(kept(&unauthenticated), None, "no principal");
    let unmatched = call(&app, "/api/v1/nowhere", &[]).await?;
    assert_eq!(kept(&unmatched), None, "no principal");
    for _ in 0..2 {
        let answer = call(&app, DENIED.path, &[("x-org", &org)]).await?;
        assert_eq!(answer.status, StatusCode::FORBIDDEN);
        assert_eq!(kept(&answer).as_deref(), Some("error_body"));
    }
    let not_found = call(&app, "/api/v1/org/nowhere", &[("x-org", &other)]).await?;
    assert_eq!(not_found.status, StatusCode::NOT_FOUND);
    assert_eq!(kept(&not_found).as_deref(), Some("error_body"), "a 4xx too");
    let spent = call(&app, DENIED.path, &[("x-org", &org)]).await?;
    assert_eq!(kept(&spent), None, "budget spent");
    Ok(())
}

#[tokio::test]
async fn the_request_span_lives_whatever_the_log_level() -> TestResult {
    let spans = Spans::default();
    let _guard = tracing::subscriber::set_default(
        Registry::default()
            .with(LevelFilter::ERROR)
            .with(spans.clone()),
    );
    let app = app(100)?;
    let org = Uuid::new_v4().to_string();
    let traceparent = format!("00-{THEIR_TRACE}-{THEIR_SPAN}-01");
    let answer = call(
        &app,
        DENIED.path,
        &[("x-org", &org), ("traceparent", &traceparent)],
    )
    .await?;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    let span = spans
        .of(&answer.support_id)
        .ok_or("no request span at ERROR")?;
    assert_eq!(span["client_trace_id"], THEIR_TRACE);
    assert_eq!(
        span.get("krishiv.kept").map(String::as_str),
        Some("error_body")
    );
    Ok(())
}

/// Under a protocol root the request span and the kept mark apply too: `note_caller` sits over the merged protocol
/// routers, and `finish_in`'s marked branch takes the error code from the status.
#[tokio::test]
async fn a_protocol_roots_error_is_traced_and_kept_like_the_apis() -> TestResult {
    let spans = Spans::default();
    let _guard = tracing::subscriber::set_default(Registry::default().with(spans.clone()));
    let app = app(100)?;
    let org = Uuid::new_v4().to_string();
    let traceparent = format!("00-{THEIR_TRACE}-{THEIR_SPAN}-01");
    let answer = call(
        &app,
        "/proto/conflict",
        &[("x-org", &org), ("traceparent", &traceparent)],
    )
    .await?;
    assert_eq!(answer.status, StatusCode::CONFLICT);
    assert_eq!(answer.body, "proto conflict", "the protocol's own body");
    let span = spans.of(&answer.support_id).ok_or("no request span")?;
    assert_eq!(span["client_trace_id"], THEIR_TRACE);
    assert_eq!(
        span.get("krishiv.kept").map(String::as_str),
        Some("error_body")
    );
    let unauthenticated = call(&app, "/proto/conflict", &[]).await?;
    assert_eq!(unauthenticated.status, StatusCode::UNAUTHORIZED);
    let span = spans
        .of(&unauthenticated.support_id)
        .ok_or("no request span")?;
    assert!(!span.contains_key("krishiv.kept"), "no principal: {span:?}");
    Ok(())
}
