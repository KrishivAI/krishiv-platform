// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The conventions test over the route table (`api.md` section 6 row 1), on one test resource: every action
//! suffix is `POST` only and an unknown one is `404`; every answer has `X-Request-Id` and `Cache-Control:
//! no-store`, and every error the one shape with that support id; a changeable resource's `ETag` is its version
//! field (named by its entry), a stale `If-Match` is `412` and a `GET` with `If-None-Match` of the current `ETag`
//! is a whole `200`, never `304`; an unknown field is `400`; a caller's request id is never adopted; every list
//! pages with a cursor in its entry's total order, and a token used with other filters or after 24 hours is
//! `400`; a name with an encoded `:` reaches its resource. The idempotency rows are `tests/store.rs`'s (they
//! need the store).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::page;
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Credential, ETag, FrameConfig, HttpError, IfMatch,
    Listener, Method, PathShape, REQUEST_ID, RouteEntry, RouteTable, VERSION, VersionField,
};
use krishiv_platform_types::{ApiError, Page, PageSize, PageToken};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tower::ServiceExt;

const MANAGE: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "widget",
};

static LIST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/widgets",
    MANAGE,
    Audit::ReadNotRecorded,
)
.lists(&["name", "id"]);
static CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/widgets",
    MANAGE,
    Audit::Action("widget.create"),
);
static GET: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/widgets/{widget}",
    MANAGE,
    Audit::ReadNotRecorded,
)
.versioned(VersionField::Version);
static UPDATE: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/widgets/{widget}",
    MANAGE,
    Audit::Action("widget.update"),
)
.versioned(VersionField::Version)
.body_limit(256);
static DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/widgets/{widget}",
    MANAGE,
    Audit::Action("widget.delete"),
)
.versioned(VersionField::Version);
static ARCHIVE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/widgets/{widget}:archive",
    MANAGE,
    Audit::Action("widget.archive"),
);
static SWEEP: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/widgets:sweep",
    MANAGE,
    Audit::Action("widget.sweep"),
);
static EXPORT: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/org:export",
    MANAGE,
    Audit::Action("org.export"),
);
static PARTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/widgets/{widget}/parts",
    MANAGE,
    Audit::ReadNotRecorded,
);
static OLD: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/me/old-thing",
    MANAGE,
    Audit::ReadNotRecorded,
)
.deprecated("0.1.0", "2026-12-18", Some("2027-06-01"));
static NEW: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/me/new-thing",
    MANAGE,
    Audit::ReadNotRecorded,
)
.preview();

fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &LIST, &CREATE, &GET, &UPDATE, &DELETE, &ARCHIVE, &SWEEP, &EXPORT, &PARTS, &OLD, &NEW,
        &VERSION,
    ]
}

#[derive(Debug, Clone, Serialize)]
struct Widget {
    id: String,
    workspace: String,
    name: String,
    archived: bool,
    version: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewWidget {
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WidgetPatch {
    name: Option<String>,
}

type Store = Arc<Mutex<BTreeMap<String, Widget>>>;

fn lock(store: &Store) -> Result<std::sync::MutexGuard<'_, BTreeMap<String, Widget>>, HttpError> {
    store.lock().map_err(|_| {
        HttpError(ApiError::new(
            krishiv_platform_types::ErrorCode::Internal,
            "poisoned",
        ))
    })
}

fn found(widget: &Widget) -> Response {
    (ETag(widget.version), ApiJson(widget.clone())).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
    name_prefix: Option<String>,
}

/// The widgets in the entry's order (`name`, then `id`), one page after the token's key.
async fn list(
    State(store): State<Store>,
    Path(ws): Path<String>,
    RawQuery(raw): RawQuery,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<Response, HttpError> {
    let size = usize::try_from(PageSize::new(query.page_size)?.get()).unwrap_or(usize::MAX);
    let filters = page::filters_of(raw.as_deref());
    let now = jiff::Timestamp::now();
    let after = match &query.page_token {
        Some(token) => Some(page::decode(token, &filters, now)?),
        None => None,
    };
    let after: Option<(String, String)> = after.map(|key| {
        let text = |at: usize| {
            key.get(at)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        (text(0), text(1))
    });
    let mut items: Vec<Widget> = lock(&store)?
        .values()
        .filter(|w| w.workspace == ws)
        .filter(|w| {
            query
                .name_prefix
                .as_ref()
                .is_none_or(|p| w.name.starts_with(p.as_str()))
        })
        .filter(|w| {
            after
                .as_ref()
                .is_none_or(|a| (&w.name, &w.id) > (&a.0, &a.1))
        })
        .cloned()
        .collect();
    items.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    let more = items.len() > size;
    items.truncate(size);
    let next = items
        .last()
        .filter(|_| more)
        .map(|w| page::encode(vec![json!(w.name), json!(w.id)], &filters, now));
    let page = match next {
        Some(token) => Page::with_next(items, token),
        None => Page::last(items),
    };
    Ok(ApiJson(page).into_response())
}

async fn create(
    State(store): State<Store>,
    Path(ws): Path<String>,
    ApiJson(new): ApiJson<NewWidget>,
) -> Result<Response, HttpError> {
    let mut store = lock(&store)?;
    let id = format!("wid_{}", store.len() + 1);
    let widget = Widget {
        id: id.clone(),
        workspace: ws.clone(),
        name: new.name,
        archived: false,
        version: 1,
    };
    store.insert(id.clone(), widget.clone());
    let location = HeaderValue::from_str(&format!("/api/v1/w/{ws}/widgets/{id}"))
        .map_err(|_| HttpError(ApiError::not_found()))?;
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        found(&widget),
    )
        .into_response())
}

async fn get(
    State(store): State<Store>,
    Path((ws, id)): Path<(String, String)>,
) -> Result<Response, HttpError> {
    let store = lock(&store)?;
    store
        .get(&id)
        .filter(|w| w.workspace == ws)
        .map(found)
        .ok_or_else(|| HttpError(ApiError::not_found()))
}

async fn update(
    State(store): State<Store>,
    Path((ws, id)): Path<(String, String)>,
    if_match: IfMatch,
    ApiJson(patch): ApiJson<WidgetPatch>,
) -> Result<Response, HttpError> {
    let mut store = lock(&store)?;
    let widget = store
        .get_mut(&id)
        .filter(|w| w.workspace == ws)
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    if_match.check(widget.version)?;
    if let Some(name) = patch.name {
        widget.name = name;
    }
    widget.version += 1;
    Ok(found(widget))
}

async fn delete(
    State(store): State<Store>,
    Path((ws, id)): Path<(String, String)>,
    if_match: IfMatch,
) -> Result<StatusCode, HttpError> {
    let mut store = lock(&store)?;
    let version = store
        .get(&id)
        .filter(|w| w.workspace == ws)
        .map(|w| w.version)
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    if_match.check(version)?;
    store.remove(&id);
    Ok(StatusCode::NO_CONTENT)
}

async fn archive(
    State(store): State<Store>,
    Path((ws, id)): Path<(String, String)>,
) -> Result<Response, HttpError> {
    let mut store = lock(&store)?;
    let widget = store
        .get_mut(&id)
        .filter(|w| w.workspace == ws)
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    widget.archived = true;
    widget.version += 1;
    Ok(found(widget))
}

async fn sweep(Path(ws): Path<String>) -> ApiJson<Value> {
    ApiJson(json!({ "swept": ws }))
}

async fn export() -> ApiJson<Value> {
    ApiJson(json!({ "exported": true }))
}

/// Answers `200` for any widget name, so a `404` on its path comes from the frame, not the handler.
async fn parts(Path((ws, widget)): Path<(String, String)>) -> ApiJson<Value> {
    ApiJson(json!({"ws": ws, "widget": widget}))
}

async fn old() -> ApiJson<Value> {
    ApiJson(json!({}))
}

fn table() -> RouteTable {
    match RouteTable::new(entries()) {
        Ok(table) => table,
        Err(problems) => unreachable!("the test table is valid: {problems:?}"),
    }
}

/// Lets every caller through: the access decision is not what this file tests (`frame_table.rs` and
/// `operations.rs` test that a refusal stops the handler).
struct Allow;

impl krishiv_platform_api::access::AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _caller: &'a krishiv_platform_api::Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> krishiv_platform_api::access::CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

fn app() -> Router {
    let caller = krishiv_platform_api::Caller {
        org_id: uuid::Uuid::from_u128(1),
        principal_id: uuid::Uuid::from_u128(2),
    };
    let built = ApiRouter::new(table(), Listener::Public)
        .authenticate(axum::Extension(caller))
        .access(std::sync::Arc::new(Allow))
        .mount(&LIST, list)
        .and_then(|r| r.mount(&CREATE, create))
        .and_then(|r| r.mount(&GET, get))
        .and_then(|r| r.mount(&UPDATE, update))
        .and_then(|r| r.mount(&DELETE, delete))
        .and_then(|r| r.mount(&ARCHIVE, archive))
        .and_then(|r| r.mount(&SWEEP, sweep))
        .and_then(|r| r.mount(&EXPORT, export))
        .and_then(|r| r.mount(&PARTS, parts))
        .and_then(|r| r.mount(&OLD, old))
        .and_then(|r| r.mount(&NEW, old))
        .and_then(ApiRouter::mount_version)
        .and_then(|r| {
            r.finish(
                Store::default(),
                FrameConfig {
                    allowed_origins: vec![HeaderValue::from_static("https://console.test")],
                    ..FrameConfig::default()
                },
            )
        });
    match built {
        Ok(router) => router,
        Err(error) => unreachable!("the test router mounts: {error}"),
    }
}

struct Answer {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Value,
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    extra: &[(&str, &str)],
) -> Answer {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    let body = match body {
        Some(value) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = match app
        .clone()
        .oneshot(request.body(body).unwrap_or_default())
        .await
    {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap_or_default();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Answer {
        status,
        headers,
        body,
    }
}

/// Every answer has `X-Request-Id` and `Cache-Control: no-store`; an error has the one shape, its support id
/// equal to the header.
fn assert_frame(answer: &Answer, what: &str) {
    assert_eq!(
        answer.headers.get(header::CACHE_CONTROL),
        Some(&HeaderValue::from_static("no-store")),
        "{what}: Cache-Control"
    );
    let request_id = answer
        .headers
        .get(REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    assert!(
        request_id.as_ref().is_some_and(|id| id.len() == 32),
        "{what}: X-Request-Id {request_id:?}"
    );
    if answer.status.is_client_error() || answer.status.is_server_error() {
        let error = &answer.body["error"];
        assert!(error["code"].is_string(), "{what}: {}", answer.body);
        assert!(error["message"].is_string(), "{what}: {}", answer.body);
        assert_eq!(
            error["support_id"].as_str(),
            request_id.as_deref(),
            "{what}: support_id"
        );
        assert_eq!(
            answer.headers.get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/json")),
            "{what}"
        );
    }
}

/// The path of an entry with its parameters filled in.
fn concrete(path: &str, widget: &str) -> String {
    path.replace("{ws}", "main").replace("{widget}", widget)
}

async fn new_widget(app: &Router) -> String {
    let answer = call(
        app,
        "POST",
        "/api/v1/w/main/widgets",
        Some(json!({"name": "a"})),
        &[],
    )
    .await;
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    answer.body["id"].as_str().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn every_action_is_post_only_and_an_unknown_one_is_404() {
    let app = app();
    let widget = new_widget(&app).await;
    for entry in table().entries() {
        let path = concrete(entry.path, &widget);
        match entry.shape() {
            PathShape::Plain => {}
            PathShape::ObjectAction { .. } | PathShape::LiteralAction { .. } => {
                for method in ["GET", "PATCH", "PUT", "DELETE"] {
                    let answer = call(&app, method, &path, None, &[]).await;
                    assert_eq!(
                        answer.status,
                        StatusCode::METHOD_NOT_ALLOWED,
                        "{method} {path}"
                    );
                    assert_frame(&answer, &path);
                }
                let answer = call(&app, "POST", &path, None, &[]).await;
                assert!(answer.status.is_success(), "POST {path}: {}", answer.status);
                assert_frame(&answer, &path);
                let unknown = format!("{}:no-such-verb", &path[..path.rfind(':').unwrap_or(0)]);
                let answer = call(&app, "POST", &unknown, None, &[]).await;
                assert_eq!(answer.status, StatusCode::NOT_FOUND, "{unknown}");
                assert_eq!(answer.body["error"]["code"], "not_found");
                assert_frame(&answer, &unknown);
            }
        }
    }
    // A suffix never reaches the resource's own handler, nor does the inner form name an action.
    for path in [
        format!("/api/v1/w/main/widgets/{widget}:"),
        format!("/api/v1/w/main/widgets/{widget}:get"),
        format!("/api/v1/w/main/widgets/{widget}/-/archive"),
        "/api/v1/w/main/widgets/:archive".to_owned(),
    ] {
        // `DELETE`: an inner form sent by a client is `404`, never the `405` of a known action.
        for method in ["GET", "POST", "DELETE"] {
            let answer = call(&app, method, &path, None, &[]).await;
            assert_eq!(answer.status, StatusCode::NOT_FOUND, "{method} {path}");
            assert_frame(&answer, &path);
        }
    }
}

#[tokio::test]
async fn an_action_handler_sees_its_parameters_without_the_suffix() {
    let app = app();
    let widget = new_widget(&app).await;
    let answer = call(
        &app,
        "POST",
        &format!("/api/v1/w/main/widgets/{widget}:archive?x=1"),
        None,
        &[],
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body["id"], widget.as_str());
    assert_eq!(answer.body["archived"], true);
    let answer = call(&app, "POST", "/api/v1/w/main/widgets:sweep", None, &[]).await;
    assert_eq!(answer.body["swept"], "main");
}

#[tokio::test]
async fn a_versioned_resource_has_its_etag_and_refuses_a_stale_if_match() {
    let app = app();
    let widget = new_widget(&app).await;
    for entry in table()
        .entries()
        .iter()
        .filter(|e| e.version_field.is_some())
    {
        let field = entry
            .version_field
            .map(VersionField::as_str)
            .unwrap_or_default();
        let path = concrete(entry.path, &widget);
        let read = call(&app, "GET", &path, None, &[]).await;
        let version = read.body[field].as_u64().unwrap_or_default();
        assert_eq!(
            read.headers.get(header::ETAG).and_then(|v| v.to_str().ok()),
            Some(format!("\"{version}\"").as_str()),
            "{path}: ETag is `{field}`"
        );
        assert_frame(&read, &path);
        if entry.method == Method::Get {
            // The ETag is for If-Match only: a GET ignores If-None-Match (api.md section 1 item 5).
            let etag = format!("\"{version}\"");
            let again = call(&app, "GET", &path, None, &[("if-none-match", &etag)]).await;
            assert_eq!(again.status, StatusCode::OK, "{path}: never 304");
            assert_eq!(again.body, read.body, "{path}: the whole body");
            assert_frame(&again, &path);
            continue;
        }
        let body = (entry.method == Method::Patch).then(|| json!({}));
        let stale = format!("\"{}\"", version + 7);
        let answer = call(
            &app,
            entry.method.as_str(),
            &path,
            body,
            &[("if-match", &stale)],
        )
        .await;
        assert_eq!(
            answer.status,
            StatusCode::PRECONDITION_FAILED,
            "{} {path}",
            entry.method
        );
        assert_eq!(answer.body["error"]["code"], "conflict");
        assert_frame(&answer, &path);
    }
    // Without If-Match the last write wins; with the current version the write passes.
    let path = format!("/api/v1/w/main/widgets/{widget}");
    let answer = call(&app, "PATCH", &path, Some(json!({"name": "b"})), &[]).await;
    assert_eq!(answer.status, StatusCode::OK);
    let current = answer
        .headers
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let answer = call(
        &app,
        "PATCH",
        &path,
        Some(json!({"name": "c"})),
        &[("if-match", &current)],
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.body["name"], "c");
    let answer = call(&app, "DELETE", &path, None, &[("if-match", "\"x\"")]).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    assert_frame(&answer, &path);
}

#[tokio::test]
async fn unknown_fields_and_bad_bodies_are_400_and_big_ones_413() {
    let app = app();
    let path = "/api/v1/w/main/widgets";
    for body in [
        json!({"name": "a", "colour": "red"}),
        json!({"nme": "a"}),
        json!([1]),
    ] {
        let answer = call(&app, "POST", path, Some(body.clone()), &[]).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(answer.body["error"]["code"], "invalid_request");
        assert_frame(&answer, path);
    }
    let answer = call(&app, "POST", path, None, &[]).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    assert_frame(&answer, path);
    let big = json!({ "name": "x".repeat(krishiv_platform_api::BODY_LIMIT) });
    let answer = call(&app, "POST", path, Some(big), &[]).await;
    assert_eq!(answer.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_frame(&answer, path);
    // A route's own limit: 256 bytes on the widget's `PATCH`, the default on its `POST`.
    let widget = new_widget(&app).await;
    let middling = json!({ "name": "x".repeat(512) });
    let created = call(&app, "POST", path, Some(middling.clone()), &[]).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let one = concrete(UPDATE.path, &widget);
    let answer = call(&app, "PATCH", &one, Some(middling), &[]).await;
    assert_eq!(
        answer.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        answer.body
    );
    assert_frame(&answer, &one);
}

#[tokio::test]
async fn a_preview_route_says_so_on_every_answer() {
    let app = app();
    let preview = call(&app, "GET", NEW.path, None, &[]).await;
    assert_eq!(preview.status, StatusCode::OK);
    assert_eq!(
        preview.headers.get(krishiv_platform_api::STABILITY),
        Some(&HeaderValue::from_static("preview"))
    );
    let stable = call(&app, "GET", OLD.path, None, &[]).await;
    assert_eq!(stable.headers.get(krishiv_platform_api::STABILITY), None);
}

#[tokio::test]
async fn every_answer_has_a_fresh_support_id_and_never_the_callers() {
    let app = app();
    let theirs = "0af7651916cd43dd8448eb211c80319c";
    let first = call(
        &app,
        "GET",
        "/api/v1/nowhere",
        None,
        &[("x-request-id", theirs)],
    )
    .await;
    let second = call(
        &app,
        "GET",
        "/api/v1/version",
        None,
        &[("x-request-id", theirs)],
    )
    .await;
    assert_eq!(first.status, StatusCode::NOT_FOUND);
    assert_eq!(
        first.body["error"]["message"],
        "This does not exist, or you cannot see it."
    );
    assert_frame(&first, "404");
    assert_frame(&second, "version");
    let ids: Vec<_> = [&first, &second]
        .iter()
        .map(|a| a.headers.get(REQUEST_ID).cloned())
        .collect();
    assert_ne!(ids[0], ids[1]);
    assert!(
        ids.iter()
            .all(|id| id.as_ref().and_then(|v| v.to_str().ok()) != Some(theirs))
    );
}

#[tokio::test]
async fn version_lists_the_deprecated_operations() {
    let app = app();
    let answer = call(&app, "GET", "/api/v1/version", None, &[]).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.body["api"], "v1");
    assert_eq!(
        answer.body["deprecated"],
        json!([{"method": "GET", "path": "/api/v1/me/old-thing", "deprecated_since": "0.1.0",
                "sunset_at": "2027-06-01", "preview": false}])
    );
}

#[tokio::test]
async fn a_cookie_session_change_needs_the_console_origin_and_the_header() {
    let app = app();
    let path = "/api/v1/org:export";
    let cookie = ("cookie", "__Host-krishiv_session=s");
    let refused = call(
        &app,
        "POST",
        path,
        None,
        &[
            cookie,
            ("origin", "https://evil.test"),
            ("x-krishiv-csrf", "1"),
        ],
    )
    .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.body["error"]["code"], "permission_denied");
    assert_frame(&refused, path);
    let passed = call(
        &app,
        "POST",
        path,
        None,
        &[
            cookie,
            ("origin", "https://console.test"),
            ("x-krishiv-csrf", "1"),
        ],
    )
    .await;
    assert_eq!(passed.status, StatusCode::OK);
}

#[test]
fn a_handler_cannot_be_mounted_without_an_entry() {
    static STRAY: RouteEntry = RouteEntry::new(
        Method::Get,
        "/api/v1/me/stray",
        MANAGE,
        Audit::ReadNotRecorded,
    );
    let refused = ApiRouter::<Store>::new(table(), Listener::Public)
        .access(std::sync::Arc::new(Allow))
        .mount(&STRAY, old);
    assert!(refused.is_err_and(|e| e.to_string().contains("not an entry")));
    let unmounted = ApiRouter::<Store>::new(table(), Listener::Public)
        .access(std::sync::Arc::new(Allow))
        .mount(&LIST, list)
        .and_then(|r| r.finish(Store::default(), FrameConfig::default()));
    assert!(unmounted.is_err_and(|e| e.to_string().contains("without a handler")));
    let twice = ApiRouter::<Store>::new(table(), Listener::Public)
        .access(std::sync::Arc::new(Allow))
        .mount(&LIST, list)
        .and_then(|r| r.mount(&LIST, list));
    assert!(twice.is_err_and(|e| e.to_string().contains("twice")));
}

#[tokio::test]
async fn a_rewritten_request_never_reaches_an_ordinary_route() {
    let app = app();
    // A widget named `-` is reachable on its ordinary path.
    let direct = call(&app, "GET", "/api/v1/w/ws1/widgets/-/parts", None, &[]).await;
    assert_eq!(direct.status, StatusCode::OK, "{}", direct.body);
    assert_eq!(direct.body["widget"], "-");
    // `widgets:parts` is rewritten to `widgets/-/parts`, which is that path: the mark refuses it.
    let suffix = call(&app, "GET", "/api/v1/w/ws1/widgets:parts", None, &[]).await;
    assert_eq!(suffix.status, StatusCode::NOT_FOUND, "{}", suffix.body);
    assert_frame(&suffix, "GET widgets:parts");
}

#[tokio::test]
async fn a_dot_segment_is_404_and_never_the_parent() {
    let app = app();
    for dots in ["..", ".", "%2E%2E", "%2e%2E", "%2E", ".%2e"] {
        for (method, path) in [
            ("GET", format!("/api/v1/w/ws1/widgets/{dots}")),
            ("GET", format!("/api/v1/w/ws1/widgets/{dots}/parts")),
            ("POST", format!("/api/v1/w/ws1/widgets/{dots}:archive")),
        ] {
            let answer = call(&app, method, &path, None, &[]).await;
            assert_eq!(
                answer.status,
                StatusCode::NOT_FOUND,
                "{path}: {}",
                answer.body
            );
            assert_eq!(answer.body["error"]["code"], "not_found", "{path}");
            assert_frame(&answer, &path);
        }
    }
}

/// What drives one list entry of the table: how to fill its path and make its items. A list entry with no
/// driver fails the test, so a new list is paged here once it is in the table.
fn list_driver(entry: &RouteEntry) -> Option<String> {
    (entry.path == LIST.path).then(|| concrete(entry.path, ""))
}

#[tokio::test]
async fn every_list_pages_in_its_stated_order_and_refuses_a_token_out_of_place() {
    let app = app();
    for entry in table().entries().iter().filter(|e| e.list_order.is_some()) {
        let Some(path) = list_driver(entry) else {
            unreachable!(
                "{} {}: a list without a driver in this test",
                entry.method, entry.path
            );
        };
        // Equal names, so the order needs its last field, the id.
        for name in ["c", "a", "b", "a", "d"] {
            let made = call(&app, "POST", &path, Some(json!({"name": name})), &[]).await;
            assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        }
        let order = entry.list_order.unwrap_or_default();
        let key = |item: &Value| -> Vec<String> {
            order
                .iter()
                .map(|f| item[*f].as_str().unwrap_or_default().to_owned())
                .collect()
        };
        let mut seen: Vec<Value> = Vec::new();
        let mut token: Option<String> = None;
        let mut pages = 0;
        loop {
            let uri = match &token {
                Some(t) => format!("{path}?page_size=2&page_token={t}"),
                None => format!("{path}?page_size=2"),
            };
            let answer = call(&app, "GET", &uri, None, &[]).await;
            assert_frame(&answer, &uri);
            assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
            let items = answer.body["items"].as_array().cloned().unwrap_or_default();
            assert!(items.len() <= 2, "{}", answer.body);
            seen.extend(items);
            pages += 1;
            match answer.body["next_page_token"].as_str() {
                Some(next) => token = Some(next.to_owned()),
                None => break,
            }
            assert!(pages < 10, "{}: the list does not end", entry.path);
        }
        assert_eq!((pages, seen.len()), (3, 5), "{}", entry.path);
        let keys: Vec<Vec<String>> = seen.iter().map(key).collect();
        let mut sorted = keys.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(keys, sorted, "{}: not in the order {order:?}", entry.path);
        // A token is the filters' own: with another filter, or after 24 hours, it is 400 on `page_token`.
        let first = call(&app, "GET", &format!("{path}?page_size=2"), None, &[]).await;
        let token = first.body["next_page_token"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let other = call(
            &app,
            "GET",
            &format!("{path}?page_size=2&name_prefix=a&page_token={token}"),
            None,
            &[],
        )
        .await;
        // The filters of the request it is sent with (none: the paging parameters are not filters), so only its
        // age can refuse it.
        let old = page::encode(
            vec![json!("a"), json!("wid_1")],
            &page::filters_of(None),
            jiff::Timestamp::now() - jiff::SignedDuration::from_hours(25),
        );
        let expired = call(
            &app,
            "GET",
            &format!("{path}?page_token={}", old.as_str()),
            None,
            &[],
        )
        .await;
        for (what, answer, problem) in [
            ("other filters", other, "was issued for other filters"),
            ("expired", expired, "is older than 24 hours"),
        ] {
            assert_frame(&answer, what);
            assert_eq!(
                answer.status,
                StatusCode::BAD_REQUEST,
                "{what}: {}",
                answer.body
            );
            assert_eq!(
                answer.body["error"]["details"][0],
                json!({"field": "page_token", "problem": problem}),
                "{what}: refused for its own reason: {}",
                answer.body
            );
        }
        let too_big = call(&app, "GET", &format!("{path}?page_size=1001"), None, &[]).await;
        assert_eq!(too_big.status, StatusCode::BAD_REQUEST, "{}", too_big.body);
    }
}

#[tokio::test]
async fn a_name_with_an_encoded_colon_reaches_its_resource() {
    // `api.md` section 6 row 1: an encoded `:` is part of the name, never the action separator.
    let app = app();
    let answer = call(&app, "GET", &concrete(PARTS.path, "logs%3A10"), None, &[]).await;
    assert_frame(&answer, "encoded colon");
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body["widget"], json!("logs:10"));
}

#[tokio::test]
async fn a_known_path_with_a_method_it_does_not_have_is_405() {
    let app = app();
    let widget = new_widget(&app).await;
    for entry in table().entries() {
        let path = concrete(entry.path, &widget);
        for method in ["TRACE", "CONNECT", "OPTIONS"] {
            let answer = call(&app, method, &path, None, &[]).await;
            assert_eq!(
                answer.status,
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} {path}"
            );
            assert_eq!(
                answer.body["error"]["code"], "invalid_request",
                "{method} {path}"
            );
            assert_frame(&answer, &path);
        }
    }
}
