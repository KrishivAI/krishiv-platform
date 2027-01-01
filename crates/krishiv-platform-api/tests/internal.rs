// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The internal listeners (API1-5; `api.md` section 6, the authorization test's internal rows): every internal
//! route is called by a caller of each kind there is, and only the kinds its entry lists pass; a caller of a
//! listed kind naming an object that is not its own is refused; a request without a credential is `401`; no
//! internal route answers on the public or the ops listener, nor on the other internal one. Generated over the
//! table's entries, so a route added to the table is called the same way. Then the proofs: internal tokens'
//! claims (a person's workspace token refused), the program socket's peer, and the four listeners on real
//! sockets.

use std::collections::BTreeMap;
use std::error::Error;
use std::io;
use std::sync::Arc;

use axum::Extension;
use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use krishiv_platform_api::internal::{
    BearerTokens, COMPUTE_INTERNAL_AUDIENCE, CallerKind, InternalAuth, InternalCaller,
    InternalClaims, Object, PeerPrograms, Profile, Program, StatementClaim, TokenKind, VerifyToken,
    Workload, every_caller,
};
use krishiv_platform_api::serve::{
    LIVEZ, METRICS, OpsProbe, ProbeFuture, READYZ, bind_unix, ops_entries, ops_router, serve_tcp,
    serve_unix,
};
use krishiv_platform_api::{
    ApiRouter, Audit, FrameConfig, Listener, Method, MountError, RouteEntry, RouteTable,
};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;
use uuid::Uuid;

const COMPUTE: CallerKind = CallerKind::Compute { workload: None };
const METER: CallerKind = CallerKind::Compute {
    workload: Some(Workload::StorageMeter),
};
const SESSION: CallerKind = CallerKind::Sandbox {
    profile: Profile::Session,
    workload: None,
};
const WORKER: CallerKind = CallerKind::Sandbox {
    profile: Profile::Service,
    workload: Some(Workload::SarathiWorker),
};
const REFRESHER: CallerKind = CallerKind::Sandbox {
    profile: Profile::Service,
    workload: Some(Workload::OauthRefresher),
};
const MCP: CallerKind = CallerKind::Program {
    program: Program::Platformd,
    role: Some("platform-mcp"),
};
const ROUTER: CallerKind = CallerKind::Program {
    program: Program::Router,
    role: None,
};
const FILES: CallerKind = CallerKind::Program {
    program: Program::Dataplane,
    role: Some("files"),
};

// Test routes shaped like the specs'; the real ones arrive with their modules.
static INGEST: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/compute/v1/records:ingest",
    Listener::ComputeInternal,
    &[CallerKind::Collector],
    Object::Itself,
    Audit::ReadNotRecorded,
);
static MEMBER: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/compute/v1/members/{member}:heartbeat",
    Listener::ComputeInternal,
    &[COMPUTE, CallerKind::Collector],
    Object::OwnMember { param: "member" },
    Audit::ReadNotRecorded,
);
static METERED: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/compute/v1/w/{ws}/storage-usage",
    Listener::ComputeInternal,
    &[METER],
    Object::OwnWorkspace { param: "ws" },
    Audit::Action("storage_usage.report"),
);
static SECRET: RouteEntry = RouteEntry::internal(
    Method::Get,
    "/internal/compute/v1/sandboxes/{sandbox}/secrets/{name}",
    Listener::ComputeInternal,
    &[SESSION],
    Object::OwnSandbox { param: "sandbox" },
    Audit::AuditedRead("secret.read"),
);
static SARATHI: RouteEntry = RouteEntry::internal(
    Method::Get,
    "/internal/compute/v1/w/{ws}/sarathi/conversations",
    Listener::ComputeInternal,
    &[WORKER],
    Object::OwnWorkspace { param: "ws" },
    Audit::ReadNotRecorded,
);
static OAUTH: RouteEntry = RouteEntry::internal(
    Method::Put,
    "/internal/compute/v1/w/{ws}/connections/{connection}/oauth-token",
    Listener::ComputeInternal,
    &[REFRESHER],
    Object::OwnWorkspace { param: "ws" },
    Audit::Action("connection.oauth_refresh"),
);
static CONVERSATIONS: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/mcp/sarathi/conversations",
    Listener::ProgramInternal,
    &[MCP],
    Object::CheckedByHandler("the principal has an unexpired mcp row and may use Sarathi"),
    Audit::Action("conversation.create"),
);
static ROUTES: RouteEntry = RouteEntry::internal(
    Method::Get,
    "/internal/v1/router/routes",
    Listener::ProgramInternal,
    &[ROUTER],
    Object::Itself,
    Audit::ReadNotRecorded,
);
static FILE_KEYS: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/storage/file-keys",
    Listener::ProgramInternal,
    &[FILES, ROUTER],
    Object::CheckedByHandler("the one object and mode the ticket names"),
    Audit::ReadNotRecorded,
);

static ISSUE: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/program-certificates",
    Listener::ProgramInternal,
    &[CallerKind::Bootstrap],
    Object::Itself,
    Audit::Action("program_certificate.issue"),
);

const INTERNAL: &[&RouteEntry] = &[
    &INGEST,
    &MEMBER,
    &METERED,
    &SECRET,
    &SARATHI,
    &OAUTH,
    &CONVERSATIONS,
    &ROUTES,
    &FILE_KEYS,
    &ISSUE,
];

type TestResult = Result<(), Box<dyn Error>>;

fn table() -> Result<RouteTable, Box<dyn Error>> {
    // The frame's `VERSION` stands for the public listener (its operations routes need a store).
    let mut entries = vec![&krishiv_platform_api::VERSION];
    entries.extend(ops_entries());
    entries.extend(INTERNAL.iter().copied());
    RouteTable::new(entries).map_err(|p| format!("{p:?}").into())
}

const ORG: Uuid = Uuid::from_u128(0x0191_0000_0000_7000_8000_0000_0000_0001);
const WS: Uuid = Uuid::from_u128(0x0191_0000_0000_7000_8000_0000_0000_0002);
const HOLDER: Uuid = Uuid::from_u128(0x0191_0000_0000_7000_8000_0000_0000_0003);
const OTHER: Uuid = Uuid::from_u128(0x0191_0000_0000_7000_8000_0000_0000_0004);

/// Proves the caller named by the header `x-test-caller`: an index into [`every_caller`].
#[derive(Debug)]
struct ByIndex(Vec<InternalCaller>);

impl InternalAuth for ByIndex {
    fn caller(&self, request: &Request) -> Result<InternalCaller, ApiError> {
        request
            .headers()
            .get("x-test-caller")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok())
            .and_then(|i| self.0.get(i).cloned())
            .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated, "No caller."))
    }
}

fn callers() -> Vec<InternalCaller> {
    every_caller(INSTALL, ORG, WS, HOLDER)
}

const INSTALL: Uuid = Uuid::from_u128(0x0191_0000_0000_7000_8000_0000_0000_0009);

/// A caller as the expectations below name it, written from its fields alone (never through `admits`).
fn label(caller: &InternalCaller) -> String {
    match caller {
        InternalCaller::Program(p) => format!("program:{}:{}", p.program.as_str(), p.role),
        InternalCaller::Bootstrap => "bootstrap".to_owned(),
        InternalCaller::Token(t) => {
            let kind = match t.kind {
                TokenKind::Compute => "compute".to_owned(),
                TokenKind::Collector => "collector".to_owned(),
                TokenKind::Sandbox(p) => format!("sandbox:{}", p.as_str()),
                TokenKind::Statement => "statement".to_owned(),
            };
            match t.workload {
                Some(w) => format!("{kind}:{}", w.as_str()),
                None => kind,
            }
        }
    }
}

/// The oracle of the generated test, as literal data: who each test route admits. The loop compares both the
/// answers and `CallerKind::admits` with it, so a check that stops comparing a workload, a role or a profile
/// fails here.
fn expected(entry: &RouteEntry) -> &'static [&'static str] {
    const ROUTER: [&str; 3] = [
        "program:krishiv-router:default",
        "program:krishiv-router:platform-mcp",
        "program:krishiv-router:files",
    ];
    const FILE_KEYS_CALLERS: [&str; 4] = [
        "program:krishiv-dataplane:files",
        "program:krishiv-router:default",
        "program:krishiv-router:platform-mcp",
        "program:krishiv-router:files",
    ];
    match entry.path {
        "/internal/compute/v1/records:ingest" => &["collector"],
        "/internal/compute/v1/members/{member}:heartbeat" => {
            &["compute", "compute:storage-meter", "collector"]
        }
        "/internal/compute/v1/w/{ws}/storage-usage" => &["compute:storage-meter"],
        "/internal/compute/v1/sandboxes/{sandbox}/secrets/{name}" => &["sandbox:session"],
        "/internal/compute/v1/w/{ws}/sarathi/conversations" => &["sandbox:service:sarathi-worker"],
        "/internal/compute/v1/w/{ws}/connections/{connection}/oauth-token" => {
            &["sandbox:service:oauth-refresher"]
        }
        "/internal/v1/mcp/sarathi/conversations" => &["program:platformd:platform-mcp"],
        "/internal/v1/router/routes" => &ROUTER,
        "/internal/v1/storage/file-keys" => &FILE_KEYS_CALLERS,
        "/internal/v1/program-certificates" => &["bootstrap"],
        _ => &[],
    }
}

async fn answer(Extension(caller): Extension<InternalCaller>) -> axum::Json<Value> {
    axum::Json(json!({ "caller": format!("{caller:?}") }))
}

fn internal_router(
    listener: Listener,
    auth: Arc<dyn InternalAuth>,
) -> Result<Router, Box<dyn Error>> {
    let table = table()?;
    let mut router = ApiRouter::internal(table.clone(), listener, auth)?;
    for entry in table.on(listener) {
        router = router.mount(entry, answer)?;
    }
    Ok(router.finish((), FrameConfig::default())?)
}

fn public_router() -> Result<Router, Box<dyn Error>> {
    Ok(ApiRouter::new(table()?, Listener::Public)
        .mount_version()?
        .finish((), FrameConfig::default())?)
}

#[derive(Debug)]
struct Probe {
    ready: bool,
}

impl OpsProbe for Probe {
    fn ready(&self) -> ProbeFuture<'_, bool> {
        Box::pin(async move { self.ready })
    }

    fn metrics(&self) -> ProbeFuture<'_, String> {
        Box::pin(async { "krishiv_up 1\n".to_owned() })
    }
}

fn ops(ready: bool) -> Result<Router, Box<dyn Error>> {
    Ok(ops_router(
        table()?,
        Arc::new(Probe { ready }),
        FrameConfig::default(),
    )?)
}

/// The entry's path with every parameter filled: the object's with `own` (the caller's own, or another's), the
/// rest with a plain name.
fn path_of(entry: &RouteEntry, own: bool) -> String {
    let id = if own { HOLDER } else { OTHER };
    let ws = if own { WS } else { OTHER };
    let object_param = entry.object.and_then(Object::param);
    let mut out = String::new();
    let mut rest = entry.path;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let close = rest[open..].find('}').map_or(rest.len(), |c| open + c);
        let name = &rest[open + 1..close];
        let value = match (Some(name) == object_param, entry.object) {
            (true, Some(Object::OwnWorkspace { .. })) => WorkspaceId::from_uuid(ws).to_string(),
            (true, _) => id.to_string(),
            (false, _) => "plain-name".to_owned(),
        };
        out.push_str(&value);
        rest = &rest[(close + 1).min(rest.len())..];
    }
    out.push_str(rest);
    out
}

async fn call(
    router: &Router,
    entry: &RouteEntry,
    path: &str,
    caller: Option<usize>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(entry.method.as_str())
        .uri(path)
        .header("content-type", "application/json");
    if let Some(i) = caller {
        request = request.header("x-test-caller", i.to_string());
    }
    let body = if entry.method == Method::Get {
        Body::empty()
    } else {
        Body::from("{}")
    };
    let response = router
        .clone()
        .oneshot(request.body(body).unwrap_or_default())
        .await
        .unwrap_or_else(|e| match e {});
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn only_the_listed_kinds_pass_every_internal_route() -> TestResult {
    let all = callers();
    let auth: Arc<dyn InternalAuth> = Arc::new(ByIndex(all.clone()));
    let routers = [
        (
            Listener::ProgramInternal,
            internal_router(Listener::ProgramInternal, Arc::clone(&auth))?,
        ),
        (
            Listener::ComputeInternal,
            internal_router(Listener::ComputeInternal, Arc::clone(&auth))?,
        ),
    ];
    let mut calls = 0;
    for entry in table()?.entries().iter().filter(|e| e.object.is_some()) {
        let router = &routers
            .iter()
            .find(|(l, _)| *l == entry.listener)
            .ok_or_else(|| format!("no router for {:?}", entry.listener))?
            .1;
        let own = path_of(entry, true);
        assert!(
            !expected(entry).is_empty(),
            "no expectation for {}",
            entry.path
        );
        // No credential at all.
        let (status, body) = call(router, entry, &own, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{} {own}", entry.method);
        assert_eq!(body["error"]["code"], "unauthenticated");
        for (i, caller) in all.iter().enumerate() {
            let admitted = expected(entry).contains(&label(caller).as_str());
            assert_eq!(
                entry.callers.iter().any(|k| k.admits(caller)),
                admitted,
                "admits disagrees with the expectation: {} {}",
                entry.path,
                label(caller)
            );
            let (status, body) = call(router, entry, &own, Some(i)).await;
            calls += 1;
            if admitted {
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "{} {own} {caller:?}: {body}",
                    entry.method
                );
                assert_eq!(body["caller"], format!("{caller:?}"));
            } else if *caller == InternalCaller::Bootstrap
                || entry.callers.contains(&CallerKind::Bootstrap)
            {
                // A connection without a certificate on a route that needs one, or a certified program on the
                // route for connections without one: neither is proven to be what the route needs.
                assert_eq!(
                    status,
                    StatusCode::UNAUTHORIZED,
                    "{} {own} {caller:?}",
                    entry.method
                );
                assert_eq!(body["error"]["code"], "unauthenticated");
            } else {
                assert_eq!(
                    status,
                    StatusCode::FORBIDDEN,
                    "{} {own} {caller:?}",
                    entry.method
                );
                assert_eq!(body["error"]["code"], "permission_denied");
                // The refusal does not tell the caller which kinds the route admits.
                assert_eq!(body["error"]["chain"], json!([]));
            }
            // A listed kind naming an object that is not its own: hidden means absent.
            if admitted && entry.object.and_then(Object::param).is_some() {
                let other = path_of(entry, false);
                let (status, body) = call(router, entry, &other, Some(i)).await;
                assert_eq!(
                    status,
                    StatusCode::NOT_FOUND,
                    "{} {other} {caller:?}",
                    entry.method
                );
                assert_eq!(body["error"]["code"], "not_found");
            }
        }
    }
    assert_eq!(calls, INTERNAL.len() * all.len());
    Ok(())
}

#[test]
fn every_kind_is_in_the_generated_list_and_each_entry_admits_someone() -> TestResult {
    let all = callers();
    // 4 programs x 3 roles, and the data plane's `relay` and `external`; compute, compute:storage-meter, collector,
    // sandbox:session, sandbox:exec, sandbox:service, sandbox:service:sarathi-worker, sandbox:service:oauth-refresher,
    // sandbox:task, statement; and a connection without a certificate.
    assert_eq!(all.len(), 14 + 10 + 1);
    for entry in INTERNAL {
        for kind in entry.callers {
            assert!(
                all.iter().any(|c| kind.admits(c)),
                "{} is called by nobody of the list",
                kind.label()
            );
        }
    }
    // A `task` sandbox runs a job's own code and calls no internal route.
    let task = all
        .iter()
        .find(|c| matches!(c, InternalCaller::Token(t) if t.kind == TokenKind::Sandbox(Profile::Task)))
        .ok_or("no task sandbox")?;
    for entry in INTERNAL {
        assert!(
            !entry.callers.iter().any(|kind| kind.admits(task)),
            "{} admits a task sandbox",
            entry.path
        );
    }
    // A `statement` token is good at the Iceberg act-as check only, which reads it itself: no table route
    // admits it.
    let statement = all
        .iter()
        .find(|c| matches!(c, InternalCaller::Token(t) if t.kind == TokenKind::Statement))
        .ok_or("no statement token")?;
    for entry in INTERNAL {
        assert!(
            !entry.callers.iter().any(|kind| kind.admits(statement)),
            "{} admits a statement token",
            entry.path
        );
    }
    // Workload routes admit only their workload: the refresher never reaches Sarathi's, a plain `service`
    // sandbox reaches neither ((8)).
    let service = |workload| {
        all.iter()
            .find(|c| {
                matches!(c, InternalCaller::Token(t)
                    if t.kind == TokenKind::Sandbox(Profile::Service) && t.workload == workload)
            })
            .cloned()
            .ok_or_else(|| format!("no service sandbox {workload:?}"))
    };
    assert!(!WORKER.admits(&service(Some(Workload::OauthRefresher))?));
    assert!(!WORKER.admits(&service(None)?));
    assert!(!REFRESHER.admits(&service(Some(Workload::SarathiWorker))?));
    assert!(REFRESHER.admits(&service(Some(Workload::OauthRefresher))?));
    Ok(())
}

#[tokio::test]
async fn no_internal_route_answers_on_another_listener() -> TestResult {
    let all = callers();
    let auth: Arc<dyn InternalAuth> = Arc::new(ByIndex(all.clone()));
    let public = public_router()?;
    let ops = ops(true)?;
    let program = internal_router(Listener::ProgramInternal, Arc::clone(&auth))?;
    let compute = internal_router(Listener::ComputeInternal, Arc::clone(&auth))?;
    for entry in INTERNAL {
        let path = path_of(entry, true);
        let admitted = all
            .iter()
            .position(|c| expected(entry).contains(&label(c).as_str()));
        let other_internal = match entry.listener {
            Listener::ProgramInternal => &compute,
            _ => &program,
        };
        for (name, router) in [
            ("public", &public),
            ("ops", &ops),
            ("other internal", other_internal),
        ] {
            let (status, body) = call(router, entry, &path, admitted).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "{} {path} on {name}",
                entry.method
            );
            assert_eq!(body["error"]["code"], "not_found");
        }
    }
    // And the public and ops routes are not on the internal listeners.
    for entry in [&krishiv_platform_api::VERSION, &LIVEZ, &READYZ, &METRICS] {
        for router in [&program, &compute] {
            let (status, _) = call(router, entry, entry.path, Some(0)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{}", entry.path);
        }
    }
    Ok(())
}

#[test]
fn routers_refuse_the_wrong_listener_and_a_missing_check() -> TestResult {
    let auth: Arc<dyn InternalAuth> = Arc::new(ByIndex(callers()));
    assert_eq!(
        ApiRouter::<()>::internal(table()?, Listener::Public, Arc::clone(&auth)).err(),
        Some(MountError::NotInternal(Listener::Public))
    );
    assert_eq!(
        ApiRouter::<()>::internal(table()?, Listener::Ops, auth).err(),
        Some(MountError::NotInternal(Listener::Ops))
    );
    // An internal entry mounted on a router made without the caller check.
    let unchecked =
        ApiRouter::<()>::new(table()?, Listener::ComputeInternal).mount(&INGEST, answer);
    assert_eq!(
        unchecked.err(),
        Some(MountError::NoCallerCheck(Method::Post, INGEST.path))
    );
    // The public router cannot take an internal entry at all.
    let public = ApiRouter::<()>::new(table()?, Listener::Public).mount(&INGEST, answer);
    assert_eq!(
        public.err(),
        Some(MountError::OtherListener(Method::Post, INGEST.path))
    );
    Ok(())
}

#[tokio::test]
async fn the_ops_listener_answers_its_three_routes() -> TestResult {
    let (status, _) = call(&ops(true)?, &LIVEZ, "/livez", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&ops(true)?, &READYZ, "/readyz", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(&ops(false)?, &READYZ, "/readyz", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "unavailable");
    let response = ops(true)?
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap_or_default(),
        )
        .await
        .unwrap_or_else(|e| match e {});
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "text/plain; version=0.0.4; charset=utf-8"
    );
    assert!(response.headers().contains_key("x-request-id"));
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap_or_default();
    assert_eq!(&bytes[..], b"krishiv_up 1\n");
    // The public API is not on the ops listener.
    let (status, _) = call(
        &ops(true)?,
        &krishiv_platform_api::VERSION,
        "/api/v1/version",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

/// A verifier that takes the token as its claims' JSON (the signature is ID0-1's).
#[derive(Debug)]
struct Plain;

impl VerifyToken for Plain {
    fn verify(&self, token: &str) -> Result<Value, String> {
        if token == "expired" {
            return Err("expired".to_owned());
        }
        serde_json::from_str(token).map_err(|e| e.to_string())
    }
}

fn claims(extra: Value) -> Value {
    let mut base = json!({
        "aud": COMPUTE_INTERNAL_AUDIENCE,
        "iss": "platform",
        "exp": 2_000_000_000_u64,
        "jti": "t1",
        "workspace_id": WS,
        "org_id": ORG,
    });
    if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        for (k, v) in extra {
            base.insert(k.clone(), v.clone());
        }
    }
    base
}

fn token_caller(value: &Value) -> Result<krishiv_platform_api::internal::TokenCaller, String> {
    let claims: InternalClaims =
        serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
    claims.caller().map_err(|e| e.to_string())
}

#[test]
fn internal_token_claims_are_read_against_the_closed_lists() -> TestResult {
    let compute = token_caller(&claims(json!({"kind": "compute", "member_id": HOLDER})));
    assert_eq!(compute.as_ref().map(|c| c.kind), Ok(TokenKind::Compute));
    let meter = token_caller(&claims(
        json!({"kind": "compute", "member_id": HOLDER, "workload": "storage-meter"}),
    ));
    assert_eq!(meter.map(|c| c.workload), Ok(Some(Workload::StorageMeter)));
    let kernel = token_caller(&claims(json!({
        "kind": "sandbox", "sandbox_id": HOLDER, "profile": "session", "person_id": OTHER,
    })));
    assert_eq!(
        kernel.map(|c| (c.kind, c.person_id)),
        Ok((TokenKind::Sandbox(Profile::Session), Some(OTHER)))
    );
    let worker = token_caller(&claims(json!({
        "kind": "sandbox", "sandbox_id": HOLDER, "profile": "service", "workload": "sarathi-worker",
    })));
    assert_eq!(
        worker.map(|c| c.workload),
        Ok(Some(Workload::SarathiWorker))
    );
    let list = token_caller(&claims(json!({
        "aud": [COMPUTE_INTERNAL_AUDIENCE], "kind": "collector", "member_id": HOLDER,
    })));
    assert_eq!(list.map(|c| c.kind), Ok(TokenKind::Collector));
    let statement = token_caller(&claims(json!({
        "kind": "statement", "member_id": HOLDER, "statement_id": OTHER, "principal_id": OTHER,
    })));
    assert_eq!(
        statement.map(|c| (c.kind, c.holder_id, c.statement)),
        Ok((
            TokenKind::Statement,
            HOLDER,
            Some(StatementClaim {
                statement_id: OTHER,
                principal_id: OTHER
            })
        ))
    );

    let refused = [
        // A person's workspace token, which notebook code and a UDF can hold.
        (
            json!({"aud": "krishiv:ws:ws_1", "kind": "compute", "member_id": HOLDER}),
            "audience",
        ),
        (
            json!({"aud": [COMPUTE_INTERNAL_AUDIENCE, "krishiv:ws:ws_1"], "kind": "compute", "member_id": HOLDER}),
            "audience",
        ),
        (
            json!({"kind": "person", "member_id": HOLDER}),
            "not a caller kind",
        ),
        (
            json!({"kind": "sandbox", "sandbox_id": HOLDER}),
            "names its profile",
        ),
        (
            json!({"kind": "sandbox", "sandbox_id": HOLDER, "profile": "batch"}),
            "not a sandbox profile",
        ),
        (
            json!({"kind": "compute", "member_id": HOLDER, "profile": "session"}),
            "only a sandbox",
        ),
        (
            json!({"kind": "compute", "sandbox_id": HOLDER}),
            "never both",
        ),
        (
            json!({"kind": "compute", "member_id": HOLDER, "sandbox_id": HOLDER}),
            "never both",
        ),
        (
            json!({"kind": "sandbox", "member_id": HOLDER, "profile": "exec"}),
            "never both",
        ),
        (
            json!({"kind": "compute", "member_id": HOLDER, "workload": "sarathi-worker"}),
            "never carries",
        ),
        (
            json!({"kind": "collector", "member_id": HOLDER, "workload": "storage-meter"}),
            "never carries",
        ),
        (
            json!({"kind": "sandbox", "sandbox_id": HOLDER, "profile": "exec", "workload": "oauth-refresher"}),
            "never carries",
        ),
        (
            json!({"kind": "sandbox", "sandbox_id": HOLDER, "profile": "service", "workload": "miner"}),
            "not a workload",
        ),
        (
            json!({"kind": "sandbox", "sandbox_id": HOLDER, "profile": "session"}),
            "names its person",
        ),
        (
            json!({"kind": "compute", "member_id": HOLDER, "person_id": OTHER}),
            "names its person",
        ),
        (
            json!({"kind": "compute", "member_id": HOLDER, "endpoints": ["x"]}),
            "is not an internal token's",
        ),
        (
            json!({"kind": "statement", "member_id": HOLDER, "statement_id": OTHER}),
            "names its statement and principal",
        ),
        (
            json!({"kind": "statement", "member_id": HOLDER, "principal_id": OTHER}),
            "names its statement and principal",
        ),
        (
            json!({"kind": "compute", "member_id": HOLDER, "statement_id": OTHER, "principal_id": OTHER}),
            "names its statement and principal",
        ),
        (
            json!({"kind": "collector", "member_id": HOLDER, "principal_id": OTHER}),
            "names its statement and principal",
        ),
        (
            json!({"kind": "statement", "sandbox_id": HOLDER, "statement_id": OTHER, "principal_id": OTHER}),
            "never both",
        ),
        (
            json!({"kind": "statement", "member_id": HOLDER, "profile": "task", "statement_id": OTHER, "principal_id": OTHER}),
            "only a sandbox",
        ),
        (
            json!({"kind": "statement", "member_id": HOLDER, "workload": "storage-meter", "statement_id": OTHER, "principal_id": OTHER}),
            "never carries",
        ),
    ];
    for (extra, why) in refused {
        let found = token_caller(&claims(extra.clone()));
        assert!(
            found.as_ref().is_err_and(|e| e.contains(why)),
            "{extra}: {found:?}, wanted {why}"
        );
    }
    // A claim missing altogether is refused by the shape.
    let mut no_org = claims(json!({"kind": "compute", "member_id": HOLDER}));
    no_org.as_object_mut().map(|o| o.remove("org_id"));
    assert!(token_caller(&no_org).is_err());
    Ok(())
}

#[tokio::test]
async fn bearer_tokens_prove_compute_callers() -> TestResult {
    let auth: Arc<dyn InternalAuth> = Arc::new(BearerTokens::new(Plain));
    let router = internal_router(Listener::ComputeInternal, auth)?;
    let send = |authorization: Option<String>| {
        let router = router.clone();
        async move {
            let mut request = Request::builder()
                .method("POST")
                .uri("/internal/compute/v1/records:ingest")
                .header("content-type", "application/json");
            if let Some(a) = authorization {
                request = request.header("authorization", a);
            }
            let response = router
                .oneshot(request.body(Body::from("{}")).unwrap_or_default())
                .await
                .unwrap_or_else(|e| match e {});
            response.status()
        }
    };
    let collector = claims(json!({"kind": "collector", "member_id": HOLDER})).to_string();
    let compute = claims(json!({"kind": "compute", "member_id": HOLDER})).to_string();
    let person = claims(json!({"aud": "krishiv:ws:x", "kind": "collector", "member_id": HOLDER}))
        .to_string();
    assert_eq!(
        send(Some(format!("Bearer {collector}"))).await,
        StatusCode::OK
    );
    assert_eq!(
        send(Some(format!("bearer {collector}"))).await,
        StatusCode::OK
    );
    // A compute's token is not the collector's: a UDF that reads it does not reach ingest.
    assert_eq!(
        send(Some(format!("Bearer {compute}"))).await,
        StatusCode::FORBIDDEN
    );
    for refused in [
        None,
        Some(format!("Bearer {person}")),
        Some("Bearer expired".to_owned()),
        Some("Bearer ".to_owned()),
        Some(format!("Basic {collector}")),
        Some("Bearer {\"aud\": 1}".to_owned()),
    ] {
        assert_eq!(
            send(refused.clone()).await,
            StatusCode::UNAUTHORIZED,
            "{refused:?}"
        );
    }
    Ok(())
}

fn scratch_dir(name: &str) -> io::Result<std::path::PathBuf> {
    // The system's temporary folder, not the target folder: a socket path is limited to 107 bytes (`SUN_LEN`), and a
    // CI runner's target folder plus a seven-digit process id is over it.
    let dir = std::env::temp_dir().join(format!("krishiv-int-{name}-{}", std::process::id()));
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    // The socket's directory gives others no access (`bind_unix` refuses one that does).
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750))?;
    Ok(dir)
}

/// One HTTP/1.1 request over a stream; the status of its answer.
async fn raw<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    mut stream: S,
    method: &str,
    path: &str,
) -> io::Result<u16> {
    let request = format!(
        "{method} {path} HTTP/1.1\r\nhost: x\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{}}"
    );
    stream.write_all(request.as_bytes()).await?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await?;
    let text = String::from_utf8_lossy(&answer);
    text.split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| io::Error::other(format!("no status in {text:?}")))
}

fn current_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    // The test's own files belong to its user.
    std::fs::metadata(env!("CARGO_TARGET_TMPDIR")).map_or(u32::MAX, |m| m.uid())
}

type Serving = (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<io::Result<()>>,
);

/// Serves the program-internal router on a socket at `path`, its peers proven by `by_uid`.
fn program_socket(
    by_uid: BTreeMap<u32, (Program, String)>,
    path: &std::path::Path,
) -> Result<Serving, Box<dyn Error>> {
    let auth: Arc<dyn InternalAuth> = Arc::new(PeerPrograms::new(Uuid::from_u128(9), by_uid));
    let router = internal_router(Listener::ProgramInternal, auth)?;
    let listener = bind_unix(path, 0o660)?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(serve_unix(listener, router, async {
        let _ = stopped.await;
    }));
    Ok((stop, task))
}

#[tokio::test]
async fn the_program_socket_proves_its_peer_by_user() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch_dir("socket")?;
    let path = dir.join("program.sock");
    let me = current_uid();
    let (stop, task) = program_socket(
        BTreeMap::from([(me, (Program::Router, "default".to_owned()))]),
        &path,
    )?;
    let mode = std::fs::metadata(&path).map(|m| m.permissions().mode() & 0o777);
    assert_eq!(mode.ok(), Some(0o660));
    let connect = || tokio::net::UnixStream::connect(&path);
    let ok = raw(connect().await?, "GET", "/internal/v1/router/routes").await;
    assert_eq!(ok.ok(), Some(200));
    // The router role is not the MCP role.
    let denied = raw(
        connect().await?,
        "POST",
        "/internal/v1/mcp/sarathi/conversations",
    )
    .await;
    assert_eq!(denied.ok(), Some(403));
    let _ = stop.send(());
    let _ = task.await;

    // A peer whose user is not a configured program's.
    let (stop, task) = program_socket(
        BTreeMap::from([(me.wrapping_add(1), (Program::Router, "default".to_owned()))]),
        &path,
    )?;
    let refused = raw(connect().await?, "GET", "/internal/v1/router/routes").await;
    assert_eq!(refused.ok(), Some(401));
    let _ = stop.send(());
    let _ = task.await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn the_peer_check_refuses_a_request_without_a_socket_peer() -> TestResult {
    let auth = PeerPrograms::new(Uuid::nil(), BTreeMap::new());
    let request = Request::builder().body(Body::empty()).unwrap_or_default();
    let refused = auth.caller(&request);
    assert_eq!(
        refused.map_err(|e| e.code()).err(),
        Some(ErrorCode::Unauthenticated)
    );
    Ok(())
}

#[test]
fn bind_unix_leaves_a_file_that_is_not_a_socket() -> TestResult {
    let dir = scratch_dir("bind")?;
    let path = dir.join("taken");
    std::fs::write(&path, b"keep")?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let _entered = runtime.enter();
    let found = bind_unix(&path, 0o600).map(|_| ());
    assert_eq!(
        found.map_err(|e| e.kind()),
        Err(io::ErrorKind::AlreadyExists)
    );
    assert_eq!(std::fs::read(&path).ok().as_deref(), Some(&b"keep"[..]));
    // A stale socket of a previous run is replaced; a live one is not taken over.
    let sock = dir.join("stale.sock");
    drop(bind_unix(&sock, 0o600)?);
    let live = bind_unix(&sock, 0o600)?;
    let second = bind_unix(&sock, 0o600).map(|_| ());
    assert_eq!(second.map_err(|e| e.kind()), Err(io::ErrorKind::AddrInUse));
    drop(live);
    // A directory others may enter is refused before anything is bound.
    let open = dir.join("open");
    std::fs::create_dir(&open)?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755))?;
    }
    let refused = bind_unix(&open.join("p.sock"), 0o600).map(|_| ());
    assert_eq!(
        refused.map_err(|e| e.kind()),
        Err(io::ErrorKind::PermissionDenied)
    );
    assert!(!open.join("p.sock").exists());
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn the_public_socket_serves_no_internal_path() -> TestResult {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(serve_tcp(listener, public_router()?, async {
        let _ = stopped.await;
    }));
    let connect = || tokio::net::TcpStream::connect(address);
    let version = raw(connect().await?, "GET", "/api/v1/version").await;
    assert_eq!(version.ok(), Some(200));
    for entry in INTERNAL {
        let status = raw(
            connect().await?,
            entry.method.as_str(),
            &path_of(entry, true),
        )
        .await;
        assert_eq!(status.ok(), Some(404), "{}", entry.path);
    }
    let _ = stop.send(());
    let _ = task.await;
    Ok(())
}
