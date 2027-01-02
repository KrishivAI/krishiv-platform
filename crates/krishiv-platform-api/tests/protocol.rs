// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A protocol root inside the frame ([`ApiRouter::protocol`]): its router's answers keep their body and get
//! `X-Request-Id` and `Cache-Control: no-store`; an error the frame makes for one of its requests (an unrouted path,
//! a bare `405`, the deadline) takes the protocol's body; the authentication layer runs for it; a cookie never
//! reaches it (so a cookie request is neither origin-checked nor authenticated by its cookie); a path beside the
//! root (`/protos`) is the API's, and so is an ordinary route's answer that carries the protocol's mark. The root's
//! own rules: one segment, once, holding no entry of the listener.

use std::error::Error;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, Credential, FrameConfig, Listener, Method, MountError, Protocol,
    REQUEST_ID, RouteEntry, RouteTable,
};
use krishiv_platform_types::{ApiError, SupportId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

static OPEN: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/auth/open",
    Credential::Public,
    Audit::ReadNotRecorded,
);

/// An entry that only sets its own deadline: an API route in all else.
static WAITS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/auth/waits",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.deadline(Duration::from_millis(1_000));

/// The same with a name in its path, and the route below it, which sets none.
static WAITS_FOR: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/auth/waits-for/{name}",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.deadline(Duration::from_millis(1_000));
static WAITS_BELOW: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/auth/waits-for/{name}/below",
    Credential::Public,
    Audit::ReadNotRecorded,
);

/// The same, with a handler slower than its deadline.
static WAITS_TOO_LONG: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/auth/waits-too-long",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.deadline(Duration::from_millis(1_000));

/// An entry with a templated segment, for the root checks.
static IN_WORKSPACE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/home",
    Credential::Public,
    Audit::ReadNotRecorded,
);

static MARKED: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/auth/marked",
    Credential::Public,
    Audit::ReadNotRecorded,
);

/// The protocol's errors: its own shape, so a test tells it from the API envelope.
fn proto_error(error: &ApiError, support_id: SupportId) -> Response {
    let body = json!({"proto_error": {"status": error.status(), "id": support_id.to_string()}});
    (
        StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        axum::Json(body),
    )
        .into_response()
}

/// Inserts a caller for a request with a bearer header, as the authentication layer does.
async fn bearer(mut request: Request, next: Next) -> Response {
    if request.headers().contains_key(header::AUTHORIZATION) {
        request.extensions_mut().insert(Caller {
            org_id: Uuid::from_u128(1),
            principal_id: Uuid::from_u128(2),
        });
    }
    next.run(request).await
}

/// What the handler saw: a caller, a cookie.
async fn seen(request: Request) -> axum::Json<Value> {
    axum::Json(json!({
        "caller": request.extensions().get::<Caller>().is_some(),
        "cookie": request.headers().contains_key(header::COOKIE),
    }))
}

async fn own_error() -> Response {
    (
        StatusCode::CONFLICT,
        axum::Json(json!({"proto_own": "conflict"})),
    )
        .into_response()
}

/// An ordinary route that marks its own error as a protocol's answer: outside a root the mark counts for nothing.
async fn marked() -> Response {
    let own = (
        StatusCode::FORBIDDEN,
        axum::Json(json!({"proto_own": "forbidden"})),
    )
        .into_response();
    krishiv_platform_http::respond::mark_protocol(own).await
}

/// Answers the frame's support id from the request's extensions, under a header id of its own.
async fn own_id(axum::Extension(id): axum::Extension<SupportId>) -> Response {
    let mut response = axum::Json(json!({"id": id.to_string()})).into_response();
    response
        .headers_mut()
        .insert(REQUEST_ID, HeaderValue::from_static("the-protocols-own-id"));
    response
}

async fn slow() -> &'static str {
    tokio::time::sleep(Duration::from_secs(5)).await;
    "late"
}

async fn patient() -> &'static str {
    tokio::time::sleep(Duration::from_millis(400)).await;
    "in time"
}

async fn upload(body: axum::body::Bytes) -> axum::Json<Value> {
    axum::Json(json!({"bytes": body.len()}))
}

/// The protocol's routes below its root: the listener nests them under `/proto`.
fn protocol_router() -> Router {
    Router::new()
        .route("/seen", get(seen).post(seen))
        .route("/conflict", get(own_error))
        .route("/own-id", get(own_id))
        .route("/slow", get(slow))
        .route("/post-only", post(seen))
        .route("/upload", post(upload))
}

/// A second root with its own deadline (past the frame's 200 ms) and body limit (2 MiB, past the API's 1 MiB).
fn long_router() -> Router {
    Router::new()
        .route("/patient", get(patient))
        .route("/slow", get(slow))
        .route("/upload", post(upload))
}

fn app() -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(vec![
        &OPEN,
        &MARKED,
        &WAITS,
        &WAITS_TOO_LONG,
        &WAITS_FOR,
        &WAITS_BELOW,
    ])
    .map_err(|p| format!("{p:?}"))?;
    Ok(ApiRouter::<()>::new(table, Listener::Public)
        .authenticate(axum::middleware::from_fn(bearer))
        .mount(&OPEN, seen)?
        .mount(&MARKED, marked)?
        .mount(&WAITS, patient)?
        .mount(&WAITS_FOR, patient)?
        .mount(&WAITS_BELOW, patient)?
        .mount(&WAITS_TOO_LONG, slow)?
        .protocol(Protocol::new("/proto", protocol_router(), proto_error))?
        .protocol(
            Protocol::new("/long", long_router(), proto_error)
                .deadline(Duration::from_secs(2))
                .body_limit(2 * 1024 * 1024),
        )?
        .finish(
            (),
            FrameConfig {
                allowed_origins: vec![HeaderValue::from_static("https://console.test")],
                deadline: Duration::from_millis(200),
                ..FrameConfig::default()
            },
        )?)
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

async fn call(method: &str, uri: &str, extra: &[(&str, &str)]) -> Result<Answer, Box<dyn Error>> {
    send(method, uri, extra, Body::empty()).await
}

async fn send(
    method: &str,
    uri: &str,
    extra: &[(&str, &str)],
    body: Body,
) -> Result<Answer, Box<dyn Error>> {
    let mut request = axum::http::Request::builder().method(method).uri(uri);
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    let response = match app()?.oneshot(request.body(body)?).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok(Answer {
        status,
        headers,
        body,
    })
}

fn request_id(answer: &Answer) -> Result<String, Box<dyn Error>> {
    Ok(answer
        .headers
        .get(REQUEST_ID)
        .ok_or("no X-Request-Id")?
        .to_str()?
        .to_owned())
}

fn own_body_id(answer: &Answer) -> Result<String, Box<dyn Error>> {
    Ok(answer.body["id"]
        .as_str()
        .ok_or("no id in the body")?
        .to_owned())
}

fn no_store(answer: &Answer) -> bool {
    answer
        .headers
        .get(header::CACHE_CONTROL)
        .is_some_and(|v| v == "no-store")
}

#[tokio::test]
async fn an_own_answer_keeps_its_body_and_gets_the_frame_headers() -> TestResult {
    let ok = call("GET", "/proto/seen", &[("authorization", "Bearer t")]).await?;
    assert_eq!(ok.status, StatusCode::OK);
    assert_eq!(ok.body, json!({"caller": true, "cookie": false}));
    assert!(!request_id(&ok)?.is_empty());
    assert!(no_store(&ok));

    let conflict = call("GET", "/proto/conflict", &[]).await?;
    assert_eq!(conflict.status, StatusCode::CONFLICT);
    assert_eq!(conflict.body, json!({"proto_own": "conflict"}));
    assert!(!request_id(&conflict)?.is_empty());
    assert!(no_store(&conflict));

    // The header names the frame's support id, which the protocol reads from the request: an id of its own is
    // replaced.
    let own = call("GET", "/proto/own-id", &[]).await?;
    assert_eq!(request_id(&own)?, own_body_id(&own)?);
    Ok(())
}

#[tokio::test]
async fn the_frames_errors_under_the_root_take_the_protocols_body() -> TestResult {
    for (method, uri, status) in [
        ("GET", "/proto/nothing-here", StatusCode::NOT_FOUND),
        ("GET", "/proto", StatusCode::NOT_FOUND),
        ("DELETE", "/proto/post-only", StatusCode::METHOD_NOT_ALLOWED),
        ("GET", "/proto/slow", StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let answer = call(method, uri, &[]).await?;
        assert_eq!(answer.status, status, "{method} {uri}: {}", answer.body);
        assert_eq!(
            answer.body["proto_error"]["status"],
            status.as_u16(),
            "{method} {uri}: {}",
            answer.body
        );
        assert_eq!(
            answer.body["proto_error"]["id"],
            request_id(&answer)?,
            "{method} {uri}"
        );
        assert_eq!(
            answer.headers.get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/json")),
            "{method} {uri}"
        );
        assert!(no_store(&answer), "{method} {uri}");
    }
    Ok(())
}

#[tokio::test]
async fn a_root_with_its_own_deadline_outlasts_the_frames() -> TestResult {
    // 400 ms: past the frame's 200 ms, inside `/long`'s 2 s.
    let in_time = call("GET", "/long/patient", &[]).await?;
    assert_eq!(in_time.status, StatusCode::OK);
    assert!(!request_id(&in_time)?.is_empty());
    // Its own deadline still ends a request, in the protocol's body.
    let late = call("GET", "/long/slow", &[]).await?;
    assert_eq!(late.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(late.body["proto_error"]["status"], 503, "{}", late.body);
    Ok(())
}

#[tokio::test]
async fn a_root_with_its_own_body_limit_takes_a_larger_body() -> TestResult {
    let large = || Body::from(vec![b'x'; 3 * 512 * 1024]);
    // 1.5 MiB: past the API's 1 MiB, inside `/long`'s 2 MiB.
    let taken = send("POST", "/long/upload", &[], large()).await?;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.body);
    assert_eq!(taken.body, json!({"bytes": 3 * 512 * 1024}));
    let refused = send("POST", "/proto/upload", &[], large()).await?;
    assert_eq!(refused.status, StatusCode::PAYLOAD_TOO_LARGE);
    Ok(())
}

#[tokio::test]
async fn a_path_beside_the_root_is_the_apis() -> TestResult {
    let answer = call("GET", "/protos/seen", &[]).await?;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert_eq!(answer.body["error"]["code"], "not_found", "{}", answer.body);
    assert!(answer.body.get("proto_error").is_none());
    Ok(())
}

#[tokio::test]
async fn a_marked_answer_outside_a_root_is_written_in_the_apis_envelope() -> TestResult {
    let answer = call("GET", "/api/v1/auth/marked", &[]).await?;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(
        answer.body["error"]["code"], "permission_denied",
        "{}",
        answer.body
    );
    assert_eq!(
        answer.body["error"]["support_id"],
        request_id(&answer)?,
        "{}",
        answer.body
    );
    assert!(answer.body.get("proto_own").is_none(), "{}", answer.body);
    assert!(no_store(&answer));
    Ok(())
}

#[tokio::test]
async fn a_cookie_never_reaches_the_root() -> TestResult {
    // A cross-site `POST` with only a cookie: on the API it is the origin check's `403`; under the root the cookie
    // is dropped first, so the handler runs without a credential (the protocol answers its own `401`).
    let api = call(
        "POST",
        "/api/v1/auth/open",
        &[("cookie", "krishiv_session=s")],
    )
    .await?;
    assert_eq!(api.status, StatusCode::FORBIDDEN, "{}", api.body);
    let proto = call("POST", "/proto/seen", &[("cookie", "krishiv_session=s")]).await?;
    assert_eq!(proto.status, StatusCode::OK, "{}", proto.body);
    assert_eq!(proto.body, json!({"caller": false, "cookie": false}));
    // A bearer request keeps its credential and loses the cookie riding along.
    let both = call(
        "POST",
        "/proto/seen",
        &[
            ("cookie", "krishiv_session=s"),
            ("authorization", "Bearer t"),
        ],
    )
    .await?;
    assert_eq!(both.body, json!({"caller": true, "cookie": false}));
    Ok(())
}

#[tokio::test]
async fn a_root_must_be_free_literal_segments() -> TestResult {
    let table = || RouteTable::new(vec![&OPEN]).map_err(|p| format!("{p:?}"));
    for root in [
        "/", "proto", "/a/", "/a//b", "/a/{x}", "/a/b:c", "/{x}", "/api", "/api/v1",
    ] {
        let refused = ApiRouter::<()>::new(table()?, Listener::Public).protocol(Protocol::new(
            root,
            Router::new(),
            proto_error,
        ));
        assert_eq!(
            refused.err(),
            Some(MountError::ProtocolRoot(root)),
            "{root}"
        );
    }
    let twice = ApiRouter::<()>::new(table()?, Listener::Public)
        .protocol(Protocol::new("/proto", Router::new(), proto_error))?
        .protocol(Protocol::new("/proto", Router::new(), proto_error));
    assert_eq!(twice.err(), Some(MountError::ProtocolRoot("/proto")));
    // Nested roots, either order, and a root under a templated entry.
    for (first, second) in [("/a", "/a/b"), ("/a/b", "/a")] {
        let nested = ApiRouter::<()>::new(table()?, Listener::Public)
            .protocol(Protocol::new(first, Router::new(), proto_error))?
            .protocol(Protocol::new(second, Router::new(), proto_error));
        assert_eq!(
            nested.err(),
            Some(MountError::ProtocolRoot(second)),
            "{first} then {second}"
        );
    }
    let templated = RouteTable::new(vec![&OPEN, &IN_WORKSPACE]).map_err(|p| format!("{p:?}"))?;
    for root in ["/api/v1/w/main", "/api/v1/w/main/home", "/api/v1/w"] {
        let refused = ApiRouter::<()>::new(templated.clone(), Listener::Public)
            .protocol(Protocol::new(root, Router::new(), proto_error));
        assert_eq!(
            refused.err(),
            Some(MountError::ProtocolRoot(root)),
            "{root}"
        );
    }
    // Siblings are not nested.
    ApiRouter::<()>::new(table()?, Listener::Public)
        .protocol(Protocol::new("/a/b", Router::new(), proto_error))?
        .protocol(Protocol::new("/a/c", Router::new(), proto_error))?;
    // Several literal segments (the compute-internal listener's `/internal/compute/v1/iceberg`, J6-E4).
    ApiRouter::<()>::new(table()?, Listener::Public).protocol(Protocol::new(
        "/a/b",
        Router::new(),
        proto_error,
    ))?;
    // `/apix` holds no entry: `/api/v1/...` is not below it.
    ApiRouter::<()>::new(table()?, Listener::Public).protocol(Protocol::new(
        "/apix",
        Router::new(),
        proto_error,
    ))?;
    Ok(())
}

/// A route that only sets its deadline is an API route in all else: the envelope, not a protocol's body.
#[tokio::test]
async fn a_route_with_its_own_deadline_keeps_the_envelope() -> TestResult {
    // 400 ms: past the frame's 200 ms, inside the route's second.
    let in_time = call("GET", "/api/v1/auth/waits", &[]).await?;
    assert_eq!(in_time.status, StatusCode::OK);
    let in_time = call("GET", "/api/v1/auth/waits-for/one", &[]).await?;
    assert_eq!(in_time.status, StatusCode::OK);
    let below = call("GET", "/api/v1/auth/waits-for/one/below", &[]).await?;
    assert_eq!(below.status, StatusCode::SERVICE_UNAVAILABLE);
    let late = call("GET", "/api/v1/auth/waits-too-long", &[]).await?;
    assert_eq!(late.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(late.body["error"]["code"], "unavailable", "{}", late.body);
    assert_eq!(
        late.body["error"]["support_id"],
        request_id(&late)?.as_str()
    );
    Ok(())
}
