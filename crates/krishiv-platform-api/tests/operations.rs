// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The operations resource over HTTP on a real Postgres (API1-1; `KRISHIV_PLATFORM_TEST_DATABASE_URL`): the
//! answer's shape; a wait that ends on the move's commit (woken by `LISTEN`, not the tick) and one that ends
//! before the request deadline; the refusals (`wait_seconds` past 30, an unknown query field, a wrong id prefix,
//! an operation of another organization or workspace, no caller); cancel by the kind's rule: pending is
//! cancelled, running and ended are `409 not_ready`, a kind without a rule is `409 conflict`.

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::FromRequestParts as _;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{IDEMPOTENCY_KEY, IDEMPOTENCY_REPLAYED, Idempotency};
use krishiv_platform_api::operation::{self, CancelRule, Outcome, ResourceRef, Scope};
use krishiv_platform_api::operation_routes::{
    CANCEL_WORKSPACE_OPERATION, Operations, mount_operations, operation_entries,
};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, HttpError, Listener, RouteTable};
use krishiv_platform_store::Store;
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, OrgId, PlatformId, WorkspaceId};
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Fixture {
    db: TestDb,
    caller: Caller,
    workspace: Uuid,
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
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
    Ok(Fixture {
        db,
        caller,
        workspace,
    })
}

/// A decision fixed for the test: allow, or refuse with this error, on every route.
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

fn build(
    caller: Option<Caller>,
    operations: &Operations,
    config: FrameConfig,
) -> Result<Router, Box<dyn Error>> {
    build_with(caller, operations, config, Decide(None), None)
}

fn build_with(
    caller: Option<Caller>,
    operations: &Operations,
    config: FrameConfig,
    access: Decide,
    keys: Option<Idempotency>,
) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(operation_entries()).map_err(|p| format!("{p:?}"))?;
    let mut router = ApiRouter::new(table, Listener::Public).access(Arc::new(access));
    if let Some(c) = caller {
        router = router.authenticate(Extension(c));
    }
    if let Some(k) = keys {
        router = router.idempotency(k);
    }
    Ok(mount_operations(router, operations)?.finish((), config)?)
}

/// Makes a `pending` operation of `kind` in `scope`.
async fn make(
    store: &Store,
    caller: Caller,
    scope: Scope,
    kind: &str,
) -> Result<OperationId, Box<dyn Error>> {
    let mut tx = match scope {
        Scope::Workspace(ws) => store.workspace(caller.org_id, ws).await?,
        Scope::Organization => store.organization(caller.org_id).await?,
    };
    let op = operation::create(
        &mut tx,
        caller.org_id,
        scope,
        kind,
        ResourceRef::of(OrgId::from_uuid(caller.org_id)),
        caller.principal_id,
    )
    .await?;
    tx.commit().await?;
    Ok(op.id)
}

async fn moved(
    store: &Store,
    caller: Caller,
    scope: Scope,
    id: OperationId,
    end: Option<Outcome>,
) -> TestResult {
    let mut tx = match scope {
        Scope::Workspace(ws) => store.workspace(caller.org_id, ws).await?,
        Scope::Organization => store.organization(caller.org_id).await?,
    };
    match end {
        None => operation::start(&mut tx, scope, id).await?,
        Some(outcome) => operation::finish(&mut tx, scope, id, &outcome).await?,
    };
    tx.commit().await?;
    Ok(())
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let (status, _, value) = send_with(app, method, uri, None, "").await?;
    Ok((status, value))
}

/// As [`send`], with an `Idempotency-Key` and a body; also whether the answer was a replay.
async fn send_with(
    app: &Router,
    method: &str,
    uri: &str,
    key: Option<&str>,
    body: &str,
) -> Result<(StatusCode, bool, Value), Box<dyn Error>> {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(k) = key {
        request = request.header(IDEMPOTENCY_KEY, k);
    }
    let request = request.body(Body::from(body.to_owned()))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let replayed = response.headers().get(IDEMPOTENCY_REPLAYED).is_some();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok((status, replayed, value))
}

/// Waits until `ops` has made `n` reads (a waiting `GET` has begun its wait).
async fn reads_reach(ops: &Operations, n: u64) -> TestResult {
    let until = Instant::now() + Duration::from_secs(10);
    while ops.reads() < n {
        if Instant::now() > until {
            return Err(format!("{} reads, wanted {n}", ops.reads()).into());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

fn ws_path(ws: Uuid, op: OperationId, suffix: &str) -> String {
    format!(
        "/api/v1/w/{}/operations/{op}{suffix}",
        WorkspaceId::from_uuid(ws)
    )
}

#[tokio::test]
async fn an_operation_answers_in_its_shape_and_refuses_what_is_not_its_own() -> TestResult {
    let f = fixture().await?;
    let ops = Operations::new(f.db.store.clone());
    let app = build(Some(f.caller), &ops, FrameConfig::default())?;
    let ws = Scope::Workspace(f.workspace);
    let id = make(&f.db.store, f.caller, ws, "test.work").await?;
    let (status, body) = send(&app, "GET", &ws_path(f.workspace, id, "")).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], id.to_string());
    assert_eq!(body["state"], "pending");
    assert_eq!(body["kind"], "test.work");
    let org = make(&f.db.store, f.caller, Scope::Organization, "test.org").await?;
    let (status, body) = send(&app, "GET", &format!("/api/v1/org/operations/{org}")).await?;
    assert_eq!(
        (status, body["id"].clone()),
        (StatusCode::OK, Value::from(org.to_string()))
    );
    // The organization's operation is not a workspace's, nor the other way round.
    let (status, _) = send(&app, "GET", &ws_path(f.workspace, org, "")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(&app, "GET", &format!("/api/v1/org/operations/{id}")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Another workspace's id, another organization's caller.
    let (status, _) = send(&app, "GET", &ws_path(Uuid::new_v4(), id, "")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let stranger = Caller {
        org_id: Uuid::new_v4(),
        principal_id: f.caller.principal_id,
    };
    let theirs = app_for(stranger, &ops)?;
    let (status, _) = send(&theirs, "GET", &ws_path(f.workspace, id, "")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(&theirs, "POST", &ws_path(f.workspace, id, ":cancel")).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Refusals of the request itself.
    for (uri, want, code) in [
        (
            ws_path(f.workspace, id, "?wait_seconds=31"),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            ws_path(f.workspace, id, "?wait=1"),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            format!(
                "/api/v1/w/{}/operations/job_00000000000000000000000000",
                WorkspaceId::from_uuid(f.workspace)
            ),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            format!("/api/v1/w/default/operations/{id}"),
            StatusCode::NOT_FOUND,
            "not_found",
        ),
    ] {
        let (status, body) = send(&app, "GET", &uri).await?;
        assert_eq!(
            (status, body["error"]["code"].as_str()),
            (want, Some(code)),
            "{uri}"
        );
    }
    let anonymous = build(None, &ops, FrameConfig::default())?;
    let (status, body) = send(&anonymous, "GET", &ws_path(f.workspace, id, "")).await?;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("unauthenticated"))
    );
    Ok(())
}

fn app_for(caller: Caller, ops: &Operations) -> Result<Router, Box<dyn Error>> {
    build(Some(caller), ops, FrameConfig::default())
}

#[tokio::test]
async fn a_wait_ends_when_the_move_commits() -> TestResult {
    let f = fixture().await?;
    let ops = Operations::new(f.db.store.clone()).listen().await;
    let app = build(Some(f.caller), &ops, FrameConfig::default())?;
    let ws = Scope::Workspace(f.workspace);
    let id = make(&f.db.store, f.caller, ws, "test.work").await?;
    let waiting = {
        let app = app.clone();
        let uri = ws_path(f.workspace, id, "?wait_seconds=20");
        tokio::spawn(async move { send(&app, "GET", &uri).await.map_err(|e| e.to_string()) })
    };
    // The first read has happened, so the wait has begun: then end the operation.
    reads_reach(&ops, 1).await?;
    let ended = Instant::now();
    moved(
        &f.db.store,
        f.caller,
        ws,
        id,
        Some(Outcome::Succeeded(None)),
    )
    .await?;
    let (status, body) = waiting.await??;
    assert_eq!(
        (status, body["state"].as_str()),
        (StatusCode::OK, Some("succeeded")),
        "{body}"
    );
    // Woken by the notification, well before the fallback tick of 5 seconds.
    assert!(
        ended.elapsed() < Duration::from_secs(4),
        "{:?}",
        ended.elapsed()
    );
    // An ended operation answers at once, whatever the wait.
    let started = Instant::now();
    let (_, body) = send(&app, "GET", &ws_path(f.workspace, id, "?wait_seconds=30")).await?;
    assert_eq!(body["state"], "succeeded");
    assert!(started.elapsed() < Duration::from_secs(2));
    Ok(())
}

#[tokio::test]
async fn a_wait_stops_before_the_request_deadline() -> TestResult {
    let f = fixture().await?;
    let config = FrameConfig {
        deadline: Duration::from_secs(4),
        ..FrameConfig::default()
    };
    // Without a listener the wait re-reads on its tick, and still stops 2 seconds before the 4-second deadline.
    let ops = Operations::new(f.db.store.clone()).deadline(config.deadline);
    let app = build(Some(f.caller), &ops, config)?;
    let id = make(&f.db.store, f.caller, Scope::Organization, "test.org").await?;
    let started = Instant::now();
    let (status, body) = send(
        &app,
        "GET",
        &format!("/api/v1/org/operations/{id}?wait_seconds=30"),
    )
    .await?;
    let took = started.elapsed();
    assert_eq!(
        (status, body["state"].as_str()),
        (StatusCode::OK, Some("pending")),
        "{body}"
    );
    assert!(
        took >= Duration::from_millis(1900) && took < Duration::from_secs(4),
        "{took:?}"
    );
    Ok(())
}

#[tokio::test]
async fn cancel_follows_the_kind_s_rule() -> TestResult {
    let f = fixture().await?;
    let ops = Operations::new(f.db.store.clone())
        .kind("test.cancellable", CancelRule::WhilePending)
        .kind("test.never", CancelRule::Never);
    let app = build(Some(f.caller), &ops, FrameConfig::default())?;
    let ws = Scope::Workspace(f.workspace);
    let pending = make(&f.db.store, f.caller, ws, "test.cancellable").await?;
    let (status, body) = send(&app, "POST", &ws_path(f.workspace, pending, ":cancel")).await?;
    assert_eq!(
        (status, body["state"].as_str()),
        (StatusCode::OK, Some("cancelled")),
        "{body}"
    );
    assert!(body["finished_at"].is_string());
    // Cancelled once: a second cancel without a key answers the cancelled operation.
    let (status, body) = send(&app, "POST", &ws_path(f.workspace, pending, ":cancel")).await?;
    assert_eq!(
        (status, body["state"].as_str()),
        (StatusCode::OK, Some("cancelled"))
    );
    // A finished one that was not cancelled is `409 not_ready`.
    let done = make(&f.db.store, f.caller, ws, "test.cancellable").await?;
    moved(
        &f.db.store,
        f.caller,
        ws,
        done,
        Some(Outcome::Succeeded(None)),
    )
    .await?;
    let (status, body) = send(&app, "POST", &ws_path(f.workspace, done, ":cancel")).await?;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("not_ready"))
    );
    // A body with a field is refused, and nothing moves.
    let fielded = make(&f.db.store, f.caller, ws, "test.cancellable").await?;
    for body in [r#"{"force": true}"#, "[]", "x"] {
        let (status, _, answer) = send_with(
            &app,
            "POST",
            &ws_path(f.workspace, fielded, ":cancel"),
            None,
            body,
        )
        .await?;
        assert_eq!(
            (status, answer["error"]["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("invalid_request")),
            "{body}"
        );
    }
    let (status, _, answer) = send_with(
        &app,
        "POST",
        &ws_path(f.workspace, fielded, ":cancel"),
        None,
        "{}",
    )
    .await?;
    assert_eq!(
        (status, answer["state"].as_str()),
        (StatusCode::OK, Some("cancelled"))
    );
    let running = make(&f.db.store, f.caller, ws, "test.cancellable").await?;
    moved(&f.db.store, f.caller, ws, running, None).await?;
    let (status, body) = send(&app, "POST", &ws_path(f.workspace, running, ":cancel")).await?;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("not_ready"))
    );
    for kind in ["test.never", "test.unregistered"] {
        let id = make(&f.db.store, f.caller, ws, kind).await?;
        let (status, body) = send(&app, "POST", &ws_path(f.workspace, id, ":cancel")).await?;
        assert_eq!(
            (status, body["error"]["code"].as_str()),
            (StatusCode::CONFLICT, Some("conflict")),
            "{kind}"
        );
        let (_, body) = send(&app, "GET", &ws_path(f.workspace, id, "")).await?;
        assert_eq!(body["state"], "pending", "{kind}");
    }
    // The organization's root has the same action.
    let org = make(
        &f.db.store,
        f.caller,
        Scope::Organization,
        "test.cancellable",
    )
    .await?;
    let (status, body) = send(
        &app,
        "POST",
        &format!("/api/v1/org/operations/{org}:cancel"),
    )
    .await?;
    assert_eq!(
        (status, body["state"].as_str()),
        (StatusCode::OK, Some("cancelled"))
    );
    let (status, _) = send(
        &app,
        "POST",
        &format!(
            "/api/v1/org/operations/{}:cancel",
            OperationId::from_uuid(Uuid::new_v4())
        ),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // `GET` on the action, `POST` on the resource: the frame's answers.
    let (status, _) = send(&app, "GET", &ws_path(f.workspace, pending, ":cancel")).await?;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    Ok(())
}

/// A second organization with a workspace, for the removal's "one tenant at a time".
async fn second_tenant(db: &TestDb) -> Result<(Caller, Uuid), Box<dyn Error>> {
    let caller = Caller {
        org_id: Uuid::new_v4(),
        principal_id: Uuid::new_v4(),
    };
    let workspace = Uuid::new_v4();
    let mut tx = db.store.organization(caller.org_id).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'p', 'p')")
        .bind(caller.org_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'v')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'v', 'v', 'v', 'local')",
    )
    .bind(caller.org_id)
    .bind(workspace)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((caller, workspace))
}

/// Two keys of the caller: one aged, one fresh.
async fn keys(store: &Store, caller: Caller) -> TestResult {
    let mut tx = store.organization(caller.org_id).await?;
    for key in ["aged", "fresh"] {
        sqlx::query(
            "INSERT INTO idempotency_keys (org_id, principal_id, key, request_hash, state, reservation_id, \
             lease_until, status, answer) VALUES ($1, $2, $3, sha256('x'), 'done', $4, now(), 200, '{}')",
        )
        .bind(caller.org_id)
        .bind(caller.principal_id)
        .bind(key)
        .bind(Uuid::new_v4())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Four notices of a person of the caller's organization, named by their subject for what the test ages.
async fn notices(store: &Store, caller: Caller) -> TestResult {
    let mut tx = store.organization(caller.org_id).await?;
    let person = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'n', 'n', 'n@example.com', 'n@example.com')",
    )
    .bind(caller.org_id)
    .bind(person)
    .execute(&mut *tx)
    .await?;
    for subject in ["old", "dismissed_long_ago", "dismissed", "unread"] {
        sqlx::query(
            "INSERT INTO notices (org_id, id, principal_id, kind, subject_kind, subject_id) \
             VALUES ($1, $2, $3, 'share.received', 'table', $4)",
        )
        .bind(caller.org_id)
        .bind(Uuid::new_v4())
        .bind(person)
        .bind(subject)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn housekeeping_removes_aged_keys_operations_and_notices_in_every_tenant() -> TestResult {
    use std::sync::Arc;

    use jiff::Timestamp;
    use krishiv_platform_api::housekeeping::{AgedRows, api_work};
    use krishiv_platform_store::queue::housekeeping::Housekeeping;
    use krishiv_platform_testkit::ManualClock;

    let f = fixture().await?;
    let (other, other_ws) = second_tenant(&f.db).await?;
    let store = &f.db.store;
    let mut made = Vec::new();
    for (caller, ws) in [(f.caller, f.workspace), (other, other_ws)] {
        keys(store, caller).await?;
        notices(store, caller).await?;
        for scope in [Scope::Workspace(ws), Scope::Organization] {
            // An old finished one, a new finished one, an old pending one.
            for _ in 0..3 {
                made.push((
                    scope,
                    caller,
                    make(store, caller, scope, "test.work").await?,
                ));
            }
            let ids: Vec<_> = made.iter().rev().take(3).map(|(_, _, id)| *id).collect();
            moved(store, caller, scope, ids[0], Some(Outcome::Succeeded(None))).await?;
            moved(store, caller, scope, ids[1], Some(Outcome::Cancelled)).await?;
        }
    }
    // Age the rows: the keys named `aged` by 25 hours, every operation by 8 days, then the second of each
    // three back to a day ago.
    let mut admin = f.db.connect_admin().await?;
    for statement in [
        "UPDATE idempotency_keys SET created_at = now() - interval '25 hours', \
         lease_until = now() - interval '25 hours' WHERE key = 'aged'",
        "UPDATE operations SET created_at = created_at - interval '8 days', \
         finished_at = finished_at - interval '8 days'",
        "UPDATE org_operations SET created_at = created_at - interval '8 days', \
         finished_at = finished_at - interval '8 days'",
        "UPDATE operations SET finished_at = now() - interval '1 day' WHERE state = 'cancelled'",
        "UPDATE org_operations SET finished_at = now() - interval '1 day' WHERE state = 'cancelled'",
        // Written 89 days ago, but for `old` and `dismissed` (91); dismissed 31 and 29 days ago.
        "UPDATE notices SET created_at = now() - interval '89 days'",
        "UPDATE notices SET created_at = now() - interval '91 days' WHERE subject_id IN ('old', 'dismissed')",
        "UPDATE notices SET dismissed_at = now() - interval '31 days' WHERE subject_id = 'dismissed_long_ago'",
        "UPDATE notices SET dismissed_at = now() - interval '29 days' WHERE subject_id = 'dismissed'",
    ] {
        sqlx::query(statement).execute(&mut admin).await?;
    }
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let mut hk = Housekeeping::new(store.clone(), clock, Uuid::new_v4());
    assert_eq!(api_work().len(), 1);
    // A batch of one: every table takes several steps.
    hk.register(Arc::new(AgedRows::default().batch(1)))?;
    hk.start().await?;
    let report = hk.pass().await?;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.finished, ["api.aged_rows"]);
    let count = |sql: &'static str| sqlx::query_scalar::<_, String>(sql);
    let left_keys = count("SELECT string_agg(key, ',' ORDER BY key) FROM idempotency_keys")
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(left_keys, "fresh,fresh");
    let left_notices = count("SELECT string_agg(subject_id, ',' ORDER BY subject_id) FROM notices")
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(left_notices, "dismissed,dismissed,unread,unread");
    for (table, sql) in [
        (
            "operations",
            "SELECT state, count(*) FROM operations GROUP BY state ORDER BY state",
        ),
        (
            "org_operations",
            "SELECT state, count(*) FROM org_operations GROUP BY state ORDER BY state",
        ),
    ] {
        let left: Vec<(String, i64)> = sqlx::query_as(sql).fetch_all(&mut admin).await?;
        // In both tenants: the day-old cancelled one and the pending one stay, the old finished one is gone.
        assert_eq!(
            left,
            [("cancelled".to_owned(), 2), ("pending".to_owned(), 2)],
            "{table}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_refused_decision_stops_the_handler_and_nothing_moves() -> TestResult {
    use krishiv_platform_types::{ApiError, ErrorCode};
    let f = fixture().await?;
    let ops =
        Operations::new(f.db.store.clone()).kind("test.cancellable", CancelRule::WhilePending);
    let ws = Scope::Workspace(f.workspace);
    let id = make(&f.db.store, f.caller, ws, "test.cancellable").await?;
    let org = make(
        &f.db.store,
        f.caller,
        Scope::Organization,
        "test.cancellable",
    )
    .await?;
    for (refusal, want) in [
        (
            ApiError::permission_denied("You may not.", serde_json::json!([])),
            StatusCode::FORBIDDEN,
        ),
        (ApiError::not_found(), StatusCode::NOT_FOUND),
    ] {
        let app = build_with(
            Some(f.caller),
            &ops,
            FrameConfig::default(),
            Decide(Some(refusal.clone())),
            None,
        )?;
        for (method, uri) in [
            ("GET", ws_path(f.workspace, id, "")),
            ("POST", ws_path(f.workspace, id, ":cancel")),
            ("GET", format!("/api/v1/org/operations/{org}")),
            ("POST", format!("/api/v1/org/operations/{org}:cancel")),
        ] {
            let (status, body) = send(&app, method, &uri).await?;
            assert_eq!(status, want, "{method} {uri}: {body}");
            assert_ne!(body["error"]["code"], ErrorCode::Internal.as_str());
        }
    }
    // Neither operation moved, and no read ran: the decision came first.
    assert_eq!(ops.reads(), 0);
    let app = build(Some(f.caller), &ops, FrameConfig::default())?;
    for uri in [
        ws_path(f.workspace, id, ""),
        format!("/api/v1/org/operations/{org}"),
    ] {
        let (_, body) = send(&app, "GET", &uri).await?;
        assert_eq!(body["state"], "pending", "{uri}");
    }
    // A router with a `Needs` entry and no access check cannot be built.
    let table = RouteTable::new(operation_entries()).map_err(|p| format!("{p:?}"))?;
    let unchecked =
        mount_operations(ApiRouter::<()>::new(table, Listener::Public), &ops).map(|_| ());
    assert!(
        matches!(
            unchecked,
            Err(krishiv_platform_api::MountError::NoAccessCheck(_, _))
        ),
        "{unchecked:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_cancel_with_a_key_is_replayed_not_run_again() -> TestResult {
    use jiff::Timestamp;
    use krishiv_platform_testkit::ManualClock;
    let f = fixture().await?;
    let ops =
        Operations::new(f.db.store.clone()).kind("test.cancellable", CancelRule::WhilePending);
    let keys = Idempotency::new(
        f.db.store.clone(),
        Arc::new(ManualClock::at(Timestamp::now())),
    );
    let app = build_with(
        Some(f.caller),
        &ops,
        FrameConfig::default(),
        Decide(None),
        Some(keys),
    )?;
    for scope in [Scope::Workspace(f.workspace), Scope::Organization] {
        let id = make(&f.db.store, f.caller, scope, "test.cancellable").await?;
        let uri = match scope {
            Scope::Workspace(ws) => ws_path(ws, id, ":cancel"),
            Scope::Organization => format!("/api/v1/org/operations/{id}:cancel"),
        };
        let key = format!("cancel-{id}");
        let (status, replayed, first) = send_with(&app, "POST", &uri, Some(&key), "").await?;
        assert_eq!(
            (status, replayed, first["state"].as_str()),
            (StatusCode::OK, false, Some("cancelled"))
        );
        // The answer was lost: the retry with the key is the stored answer, not a second run.
        let (status, replayed, again) = send_with(&app, "POST", &uri, Some(&key), "").await?;
        assert_eq!((status, replayed), (StatusCode::OK, true), "{again}");
        assert_eq!(again, first);
        // A refused cancel frees its key: the same key on a request that fails is not stored.
        let other = make(&f.db.store, f.caller, scope, "test.never").await?;
        let uri = match scope {
            Scope::Workspace(ws) => ws_path(ws, other, ":cancel"),
            Scope::Organization => format!("/api/v1/org/operations/{other}:cancel"),
        };
        let key = format!("cancel-{other}");
        for _ in 0..2 {
            let (status, replayed, _) = send_with(&app, "POST", &uri, Some(&key), "").await?;
            assert_eq!((status, replayed), (StatusCode::CONFLICT, false));
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_move_wakes_only_its_own_operation_s_waiters() -> TestResult {
    let f = fixture().await?;
    // A tick past the test's length: every read counted here is a wake's, never the fallback's.
    let ops = Operations::new(f.db.store.clone())
        .tick(Duration::from_secs(120))
        .listen()
        .await;
    let app = build(Some(f.caller), &ops, FrameConfig::default())?;
    let ws = Scope::Workspace(f.workspace);
    let first = make(&f.db.store, f.caller, ws, "test.work").await?;
    let second = make(&f.db.store, f.caller, ws, "test.work").await?;
    let wait = |id| {
        let app = app.clone();
        let uri = ws_path(f.workspace, id, "?wait_seconds=20");
        tokio::spawn(async move { send(&app, "GET", &uri).await.map_err(|e| e.to_string()) })
    };
    let first_wait = wait(first);
    let second_wait = wait(second);
    reads_reach(&ops, 2).await?;
    // Moves of the first only: each wakes the first's waiter alone (one read), never the second's.
    moved(&f.db.store, f.caller, ws, first, None).await?;
    reads_reach(&ops, 3).await?;
    moved(
        &f.db.store,
        f.caller,
        ws,
        first,
        Some(Outcome::Succeeded(None)),
    )
    .await?;
    let (status, body) = first_wait.await??;
    assert_eq!(
        (status, body["state"].as_str()),
        (StatusCode::OK, Some("succeeded"))
    );
    // Well inside the 5-second tick, the second waiter has read once only.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        ops.reads(),
        4,
        "the second waiter was woken by the first's moves"
    );
    second_wait.abort();
    Ok(())
}

/// Records what the gate hands the checker, and allows.
#[derive(Default)]
struct Recording(std::sync::Mutex<Vec<Decision>>);

/// One call of the checker: verb, kind, the entry's path, the parameters by name.
type Decision = (String, String, String, Vec<(String, String)>);

impl AccessCheck for Recording {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        entry: &'static krishiv_platform_api::RouteEntry,
        params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        let mut sorted = params.to_vec();
        sorted.sort();
        if let Ok(mut seen) = self.0.lock() {
            seen.push((
                verb.to_owned(),
                resource_kind.to_owned(),
                entry.path.to_owned(),
                sorted,
            ));
        }
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn the_checker_is_given_the_entry_s_verb_kind_and_decoded_parameters() -> TestResult {
    let f = fixture().await?;
    let ops =
        Operations::new(f.db.store.clone()).kind("test.cancellable", CancelRule::WhilePending);
    let recording = Arc::new(Recording::default());
    let routes = |caller: Option<Caller>| -> Result<Router, Box<dyn Error>> {
        let table = RouteTable::new(operation_entries()).map_err(|p| format!("{p:?}"))?;
        let mut router = ApiRouter::new(table, Listener::Public).access(recording.clone());
        if let Some(c) = caller {
            router = router.authenticate(Extension(c));
        }
        Ok(mount_operations(router, &ops)?.finish((), FrameConfig::default())?)
    };
    let ws_id = WorkspaceId::from_uuid(f.workspace).to_string();
    let id = make(
        &f.db.store,
        f.caller,
        Scope::Workspace(f.workspace),
        "test.cancellable",
    )
    .await?;
    let org = make(
        &f.db.store,
        f.caller,
        Scope::Organization,
        "test.cancellable",
    )
    .await?;
    // Nobody signed in: the checker is never reached.
    let anonymous = routes(None)?;
    let (status, _) = send(&anonymous, "GET", &ws_path(f.workspace, id, "")).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // A parameter that does not decode: refused before the checker.
    let app = routes(Some(f.caller))?;
    let (status, body) = send(&app, "GET", &format!("/api/v1/w/%FF/operations/{id}")).await?;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_request"))
    );
    assert!(recording.0.lock().map_err(|e| e.to_string())?.is_empty());
    for (method, uri) in [
        ("GET", ws_path(f.workspace, id, "")),
        ("POST", ws_path(f.workspace, id, ":cancel")),
        ("GET", format!("/api/v1/org/operations/{org}")),
        ("POST", format!("/api/v1/org/operations/{org}:cancel")),
    ] {
        let (status, body) = send(&app, method, &uri).await?;
        assert_eq!(status, StatusCode::OK, "{method} {uri}: {body}");
    }
    let seen = recording.0.lock().map_err(|e| e.to_string())?.clone();
    let p = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    };
    let (id, org) = (id.to_string(), org.to_string());
    assert_eq!(
        seen,
        [
            (
                "use".into(),
                "workspace".into(),
                "/api/v1/w/{ws}/operations/{op}".into(),
                p(&[("op", &id), ("ws", &ws_id)])
            ),
            (
                "use".into(),
                "workspace".into(),
                "/api/v1/w/{ws}/operations/{op}:cancel".into(),
                p(&[("op", &id), ("ws", &ws_id)])
            ),
            (
                "manage".into(),
                "organization".into(),
                "/api/v1/org/operations/{op}".into(),
                p(&[("op", &org)])
            ),
            (
                "manage".into(),
                "organization".into(),
                "/api/v1/org/operations/{op}:cancel".into(),
                p(&[("op", &org)])
            ),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_refusal_comes_before_a_replay_and_only_the_starter_cancels() -> TestResult {
    use jiff::Timestamp;
    use krishiv_platform_api::MountError;
    use krishiv_platform_testkit::ManualClock;
    use krishiv_platform_types::ApiError;
    let f = fixture().await?;
    let ops =
        Operations::new(f.db.store.clone()).kind("test.cancellable", CancelRule::WhilePending);
    let keys = || {
        Idempotency::new(
            f.db.store.clone(),
            Arc::new(ManualClock::at(Timestamp::now())),
        )
    };
    let allowed = build_with(
        Some(f.caller),
        &ops,
        FrameConfig::default(),
        Decide(None),
        Some(keys()),
    )?;
    let id = make(
        &f.db.store,
        f.caller,
        Scope::Workspace(f.workspace),
        "test.cancellable",
    )
    .await?;
    let uri = ws_path(f.workspace, id, ":cancel");
    let (status, _, _) = send_with(&allowed, "POST", &uri, Some("k1"), "").await?;
    assert_eq!(status, StatusCode::OK);
    // The grant is gone: the same key is the refusal, not the stored answer.
    let refused = build_with(
        Some(f.caller),
        &ops,
        FrameConfig::default(),
        Decide(Some(ApiError::permission_denied(
            "You may not.",
            serde_json::json!([]),
        ))),
        Some(keys()),
    )?;
    let (status, replayed, _) = send_with(&refused, "POST", &uri, Some("k1"), "").await?;
    assert_eq!((status, replayed), (StatusCode::FORBIDDEN, false));
    // Another principal of the organization may read it but not cancel it.
    let other = Caller {
        org_id: f.caller.org_id,
        principal_id: Uuid::new_v4(),
    };
    let theirs = build(Some(other), &ops, FrameConfig::default())?;
    let pending = make(
        &f.db.store,
        f.caller,
        Scope::Workspace(f.workspace),
        "test.cancellable",
    )
    .await?;
    let (status, body) = send(&theirs, "POST", &ws_path(f.workspace, pending, ":cancel")).await?;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("permission_denied"))
    );
    let (status, body) = send(&theirs, "GET", &ws_path(f.workspace, pending, "")).await?;
    assert_eq!(
        (status, body["state"].as_str()),
        (StatusCode::OK, Some("pending"))
    );
    // Keys set after a `POST` was mounted would leave it without them: refused.
    let table = RouteTable::new(operation_entries()).map_err(|p| format!("{p:?}"))?;
    let late = mount_operations(
        ApiRouter::<()>::new(table, Listener::Public).access(Arc::new(Decide(None))),
        &ops,
    )?
    .idempotency(keys())
    .finish((), FrameConfig::default())
    .map(|_| ());
    assert!(matches!(late, Err(MountError::KeysAfterMount)), "{late:?}");
    Ok(())
}

/// Every audit record of the workspace or the organization's own, oldest first.
async fn audit(f: &Fixture, scope: Scope) -> Result<Vec<serde_json::Value>, Box<dyn Error>> {
    let (mut tx, table) = match scope {
        Scope::Workspace(ws) => (
            f.db.store.workspace(f.caller.org_id, ws).await?,
            "audit_records",
        ),
        Scope::Organization => (
            f.db.store.organization(f.caller.org_id).await?,
            "org_audit_records",
        ),
    };
    let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT jsonb_build_object('record', jsonb_build_array(action, outcome, reason_class), \
                'principal', principal_id, 'object', jsonb_build_array(object_kind, object_id), \
                'changes', changes, 'details', details)::text FROM {table} ORDER BY at"
    )))
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    rows.iter().map(|r| Ok(serde_json::from_str(r)?)).collect()
}

#[tokio::test]
async fn a_cancel_leaves_its_record_and_the_one_of_the_operation_s_end() -> TestResult {
    let f = fixture().await?;
    let ops =
        Operations::new(f.db.store.clone()).kind("test.cancellable", CancelRule::WhilePending);
    let app = build(Some(f.caller), &ops, FrameConfig::default())?;
    for (scope, action) in [
        (Scope::Workspace(f.workspace), "operation.cancel"),
        (Scope::Organization, "org_operation.cancel"),
    ] {
        let path = |id: OperationId| match scope {
            Scope::Workspace(ws) => ws_path(ws, id, ":cancel"),
            Scope::Organization => format!("/api/v1/org/operations/{id}:cancel"),
        };
        let id = make(&f.db.store, f.caller, scope, "test.cancellable").await?;
        // The second finds it cancelled and changes nothing.
        for _ in 0..2 {
            let (status, body) = send(&app, "POST", &path(id)).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        // Refused ones: running, and a kind that is never cancelled.
        let running = make(&f.db.store, f.caller, scope, "test.cancellable").await?;
        moved(&f.db.store, f.caller, scope, running, None).await?;
        let never = make(&f.db.store, f.caller, scope, "test.never").await?;
        for refused in [running, never] {
            let (status, _) = send(&app, "POST", &path(refused)).await?;
            assert_eq!(status, StatusCode::CONFLICT);
        }

        let all = audit(&f, scope).await?;
        let records: Vec<_> = all.iter().map(|r| r["record"].clone()).collect();
        assert_eq!(
            records,
            [
                serde_json::json!([action, "allowed", null]),
                serde_json::json!(["test.cancellable", "failed", "cancelled"]),
                serde_json::json!([action, "failed", "not_ready"]),
                serde_json::json!([action, "failed", "conflict"]),
            ],
            "{all:#?}"
        );
        assert_eq!(
            [&all[2]["object"], &all[3]["object"]],
            [running, never]
                .map(|id| serde_json::json!(["operation", id.to_string()]))
                .each_ref()
        );
        let id = id.to_string();
        assert_eq!(
            all[0]["object"],
            serde_json::json!(["operation", id]),
            "{all:#?}"
        );
        let change = &all[0]["changes"][0];
        assert_eq!(
            (&change["field"], &change["before"], &change["after"]),
            (&"state".into(), &"pending".into(), &"cancelled".into())
        );
        assert_eq!(all[1]["details"]["operation"], id.as_str());
        assert_eq!(all[1]["details"]["state"], "cancelled");
        assert_eq!(all[1]["object"][0], "organization", "the target");
        for r in &all {
            let by = krishiv_platform_types::PersonId::from_uuid(f.caller.principal_id);
            assert_eq!(r["principal"], by.to_string(), "{r}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_failed_attempt_takes_its_change_back_and_keeps_its_record() -> TestResult {
    let f = fixture().await?;
    let scope = Scope::Workspace(f.workspace);
    let (mut parts, ()) = Request::builder().body(())?.into_parts();
    parts.extensions.insert(f.caller);
    let recorder = Recorder::from_request_parts(&mut parts, &()).await?;
    let on = Changed {
        table: RecordTable::Workspace,
        object: Object {
            kind: "operation",
            id: Some("op_x"),
            name: None,
        },
        changes: &[],
        details: &[],
        compute_id: None,
    };
    // `broken` leaves the transaction aborted by the database, as a constraint's refusal does.
    for (code, broken) in [
        (ErrorCode::Conflict, false),
        (ErrorCode::Conflict, true),
        (ErrorCode::Internal, false),
        (ErrorCode::PermissionDenied, false),
        (ErrorCode::NotFound, false),
    ] {
        let tx = f.db.store.workspace(f.caller.org_id, f.workspace).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let target = ResourceRef::of(WorkspaceId::from_uuid(f.workspace));
        operation::create(
            attempt.tx(),
            f.caller.org_id,
            scope,
            "test.cancellable",
            target,
            f.caller.principal_id,
        )
        .await?;
        if broken {
            let refused = sqlx::query("SELECT 1 / 0")
                .execute(&mut **attempt.tx())
                .await;
            assert!(refused.is_err());
        }
        let made: Result<(), HttpError> = Err(HttpError(ApiError::new(code, "no")));
        let answer = attempt
            .end(&recorder, &CANCEL_WORKSPACE_OPERATION, &on, made)
            .await;
        assert_eq!(answer.map_err(|e| e.0.code()), Err(code));
    }
    let records: Vec<_> = audit(&f, scope)
        .await?
        .iter()
        .map(|r| r["record"].clone())
        .collect();
    assert_eq!(
        records,
        ["conflict", "conflict", "internal"].map(|reason| serde_json::json!([
            "operation.cancel",
            "failed",
            reason
        ]))
    );
    let mut tx = f.db.store.workspace(f.caller.org_id, f.workspace).await?;
    let operations: i64 = sqlx::query_scalar("SELECT count(*) FROM operations")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    assert_eq!(operations, 0, "each change was taken back");

    // With no caller the record cannot be written: the refusal does not go out as if it were recorded.
    let tx = f.db.store.workspace(f.caller.org_id, f.workspace).await?;
    let attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
    let error = HttpError(ApiError::new(ErrorCode::Conflict, "no"));
    let answer = attempt
        .failed(
            &Recorder::default(),
            &CANCEL_WORKSPACE_OPERATION,
            &on,
            error,
        )
        .await;
    assert_eq!(answer.0.code(), ErrorCode::Internal);
    Ok(())
}
