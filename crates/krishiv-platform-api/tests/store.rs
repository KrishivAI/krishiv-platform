// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The store part of API0-2 on a real Postgres (`KRISHIV_PLATFORM_TEST_DATABASE_URL`; missing is a failure).
//!
//! Idempotency over HTTP on a test-only `POST` (API0-2; `api.md` section 6 row 5): the first handler paused past
//! its lease, a second request takes the key over, and exactly one change commits; a repeat replays the same
//! operation with `Idempotency-Replayed: true`; a live lease is `409`; another request with the key is `422`; a
//! handler that fails frees the key, and so does one the deadline drops; a replay carries the first answer's
//! `Location`; a release racing a second reservation never makes it fail. The authentication layer runs inside
//! the frame. Operations: the moves, their refusals and the answer's shape.

use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Router};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::idempotency::{
    self, IDEMPOTENCY_KEY, IDEMPOTENCY_REPLAYED, Idempotency, IdempotentRequest, Reserved,
    StoredAnswer,
};
use krishiv_platform_api::operation::{self, OperationState, Outcome, ResourceRef, Scope};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, Credential, ErrorLine, ErrorLog, FrameConfig, HttpError,
    Listener, Method, REQUEST_ID, RouteEntry, RouteTable,
};
use krishiv_platform_store::Store;
use krishiv_platform_testkit::ManualClock;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, OrgId, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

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

/// Test-only: phase 0's one resource has no `POST`, so the reserve and commit are carried by this route.
static START: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/org/test-things",
    Credential::Needs {
        verb: "manage",
        resource_kind: "organization",
    },
    Audit::Action("test.start"),
)
.body_limit(256);

/// A route with no credential, as a sign-in, which a client may call with the token it still has.
static OPEN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/open-things",
    Credential::Public,
    Audit::Action("test.start"),
);

/// A route whose body carries a secret.
static SECRET: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/org/secret-things",
    Credential::Needs {
        verb: "manage",
        resource_kind: "organization",
    },
    Audit::Action("test.start"),
)
.secret_request();

/// A gate the next handler waits at: it says it has entered, then waits to be let go.
type Gate = (oneshot::Sender<()>, oneshot::Receiver<()>);

#[derive(Clone)]
struct App {
    store: Store,
    gate: Arc<Mutex<Option<Gate>>>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    fail: bool,
    /// Answer `204` without a body instead of `202` with the operation.
    #[serde(default)]
    empty: bool,
    /// Store that the answer is shown once.
    #[serde(default)]
    once: bool,
}

fn internal(e: impl std::fmt::Display) -> HttpError {
    HttpError(ApiError::new(ErrorCode::Internal, e.to_string()))
}

/// Starts an organization operation and answers `202` with it, the answer stored with the key in the same
/// transaction.
async fn start(
    State(app): State<App>,
    Extension(caller): Extension<Caller>,
    IdempotentRequest(reservation): IdempotentRequest,
    ApiJson(body): ApiJson<Start>,
) -> Result<Response, HttpError> {
    let gate = app.gate.lock().map_err(internal)?.take();
    if let Some((entered, go)) = gate {
        let _ = entered.send(());
        let _ = go.await;
    }
    if body.fail {
        return Err(HttpError(ApiError::new(
            ErrorCode::NotReady,
            "Asked to fail.",
        )));
    }
    let mut tx = app
        .store
        .organization(caller.org_id)
        .await
        .map_err(internal)?;
    let op = operation::create(
        &mut tx,
        caller.org_id,
        Scope::Organization,
        "test.start",
        ResourceRef::of(OrgId::from_uuid(caller.org_id)),
        caller.principal_id,
    )
    .await
    .map_err(HttpError)?;
    let answer = if body.empty {
        StoredAnswer::without_body(StatusCode::NO_CONTENT)
    } else {
        StoredAnswer::new(
            StatusCode::ACCEPTED,
            serde_json::to_value(&op).map_err(internal)?,
        )
        .location(format!("/api/v1/org/operations/{}", op.id))
    };
    let stored = if body.once {
        StoredAnswer::shown_once()
    } else {
        answer.clone()
    };
    idempotency::commit(tx, reservation.as_ref(), &stored)
        .await
        .map_err(HttpError)?;
    Ok(answer.into_response())
}

struct Fixture {
    db: TestDb,
    caller: Caller,
    workspace: Uuid,
    clock: Arc<ManualClock>,
    gate: Arc<Mutex<Option<Gate>>>,
    app: Router,
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    fixture_with(FrameConfig::default()).await
}

async fn fixture_with(config: FrameConfig) -> Result<Fixture, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let caller = Caller {
        org_id: Uuid::new_v4(),
        principal_id: Uuid::new_v4(),
    };
    let workspace = Uuid::new_v4();
    // The organization's row inside its own settings.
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
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let gate = Arc::new(Mutex::new(None));
    let table = RouteTable::new(vec![&START, &OPEN, &SECRET]).map_err(|p| format!("{p:?}"))?;
    // The caller as the authentication layer would insert it, inside the frame.
    let app = ApiRouter::new(table, Listener::Public)
        .idempotency(Idempotency::new(db.store.clone(), clock.clone()))
        .authenticate(Extension(caller))
        .access(Arc::new(Allow))
        .mount(&START, start)
        .and_then(|r| r.mount(&OPEN, start))
        .and_then(|r| r.mount(&SECRET, start))
        .and_then(|r| {
            r.finish(
                App {
                    store: db.store.clone(),
                    gate: gate.clone(),
                },
                config,
            )
        })
        .map_err(|e| format!("{e:?}"))?;
    Ok(Fixture {
        db,
        caller,
        workspace,
        clock,
        gate,
        app,
    })
}

async fn post(
    app: &Router,
    key: &str,
    body: Value,
) -> Result<(StatusCode, bool, Value), Box<dyn Error>> {
    let (status, replayed, _, value) = post_location(app, key, body).await?;
    Ok((status, replayed, value))
}

/// As [`post`], with the answer's `Location`.
async fn post_location(
    app: &Router,
    key: &str,
    body: Value,
) -> Result<(StatusCode, bool, Option<String>, Value), Box<dyn Error>> {
    post_to(app, START.path, key, body).await
}

/// As [`post_location`], to `path`.
async fn post_to(
    app: &Router,
    path: &str,
    key: &str,
    body: Value,
) -> Result<(StatusCode, bool, Option<String>, Value), Box<dyn Error>> {
    let request = Request::post(path)
        .header("content-type", "application/json")
        .header(IDEMPOTENCY_KEY, key)
        .header("authorization", "Bearer test")
        .body(Body::from(body.to_string()))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let replayed = response.headers().get(IDEMPOTENCY_REPLAYED).is_some();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok((status, replayed, location, value))
}

async fn org_operations(f: &Fixture) -> Result<i64, Box<dyn Error>> {
    let mut tx = f.db.store.organization(f.caller.org_id).await?;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM org_operations")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    Ok(n)
}

fn code(answer: &Value) -> &str {
    answer["error"]["code"].as_str().unwrap_or_default()
}

/// Holds the next handler at its gate; returns the signal that it entered and the key to let it go.
fn hold_next(f: &Fixture) -> Result<(oneshot::Receiver<()>, oneshot::Sender<()>), Box<dyn Error>> {
    let (entered_tx, entered_rx) = oneshot::channel();
    let (go_tx, go_rx) = oneshot::channel();
    *f.gate.lock().map_err(|e| e.to_string())? = Some((entered_tx, go_rx));
    Ok((entered_rx, go_tx))
}

#[tokio::test]
async fn a_first_handler_past_its_lease_and_the_take_over_make_exactly_one_change() -> TestResult {
    let f = fixture().await?;
    let (entered, go) = hold_next(&f)?;
    let app = f.app.clone();
    let first = tokio::spawn(async move {
        post(&app, "k-1", json!({"fail": false}))
            .await
            .map_err(|e| e.to_string())
    });
    entered.await?;
    // While the first runs with a live lease, the same request is refused.
    let (status, _, answer) = post(&f.app, "k-1", json!({"fail": false})).await?;
    assert_eq!((status, code(&answer)), (StatusCode::CONFLICT, "conflict"));
    // Its lease runs out (no renewal: the renewal timer is real time); the next request takes the key over.
    f.clock.advance(SignedDuration::from_secs(61));
    let (status, replayed, second) = post(&f.app, "k-1", json!({"fail": false})).await?;
    assert_eq!(
        (status, replayed),
        (StatusCode::ACCEPTED, false),
        "{second}"
    );
    // The first handler wakes, makes its change and finds the key no longer its own: rolled back.
    let _ = go.send(());
    let (status, _, answer) = first.await??;
    assert_eq!(
        (status, code(&answer)),
        (StatusCode::CONFLICT, "conflict"),
        "{answer}"
    );
    assert_eq!(org_operations(&f).await?, 1, "exactly one change committed");
    // A repeat answers with the same operation and its `Location`, replayed.
    let (status, replayed, location, again) =
        post_location(&f.app, "k-1", json!({"fail": false})).await?;
    assert_eq!((status, replayed), (StatusCode::ACCEPTED, true));
    assert_eq!(again["id"], second["id"]);
    let id = second["id"].as_str().unwrap_or_default();
    assert_eq!(
        location.as_deref(),
        Some(format!("/api/v1/org/operations/{id}").as_str()),
        "the replay carries the first answer's Location"
    );
    assert_eq!(
        org_operations(&f).await?,
        1,
        "a replay starts no second operation"
    );
    Ok(())
}

#[tokio::test]
async fn a_public_post_and_one_with_a_secret_keep_no_key() -> TestResult {
    let f = fixture().await?;
    for (path, made) in [(OPEN.path, 2), (SECRET.path, 4)] {
        let (entered, go) = hold_next(&f)?;
        let app = f.app.clone();
        let first = tokio::spawn(async move {
            post_to(&app, path, "k", json!({"fail": false}))
                .await
                .map_err(|e| e.to_string())
        });
        entered.await?;
        // Not even while the call runs.
        let mut tx = f.db.store.organization(f.caller.org_id).await?;
        let keys: i64 = sqlx::query_scalar("SELECT count(*) FROM idempotency_keys")
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        assert_eq!(keys, 0, "{path}");
        let _ = go.send(());
        assert_eq!(first.await??.0, StatusCode::ACCEPTED, "{path}");
        let (status, replayed, ..) = post_to(&f.app, path, "k", json!({"fail": false})).await?;
        assert_eq!((status, replayed), (StatusCode::ACCEPTED, false), "{path}");
        assert_eq!(org_operations(&f).await?, made, "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn another_request_with_the_key_is_422_and_a_failed_handler_frees_it() -> TestResult {
    let f = fixture().await?;
    let (status, _, answer) = post(&f.app, "k-2", json!({"fail": true})).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(code(&answer), "not_ready");
    // The failed answer was not stored: the key is free, for this request or another.
    let (status, replayed, first) = post(&f.app, "k-2", json!({"fail": false})).await?;
    assert_eq!((status, replayed), (StatusCode::ACCEPTED, false), "{first}");
    let (status, _, answer) = post(&f.app, "k-2", json!({"fail": true})).await?;
    assert_eq!(
        (status, code(&answer)),
        (StatusCode::UNPROCESSABLE_ENTITY, "idempotency_mismatch")
    );
    // Without the header nothing is kept: each request makes its own change.
    let request = Request::post("/api/v1/org/test-things")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"fail": false}"#))?;
    assert_eq!(
        f.app.clone().oneshot(request).await?.status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(org_operations(&f).await?, 2);
    Ok(())
}

#[tokio::test]
async fn the_key_s_buffer_keeps_the_route_s_body_limit() -> TestResult {
    let f = fixture().await?;
    let (status, _, answer) = post(
        &f.app,
        "k-5",
        json!({"fail": false, "pad": "x".repeat(512)}),
    )
    .await?;
    assert_eq!(
        (status, code(&answer)),
        (StatusCode::PAYLOAD_TOO_LARGE, "invalid_request"),
        "{answer}"
    );
    assert_eq!(org_operations(&f).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_key_too_long_is_400() -> TestResult {
    let f = fixture().await?;
    let (status, _, answer) = post(&f.app, &"k".repeat(256), json!({"fail": false})).await?;
    assert_eq!(
        (status, code(&answer)),
        (StatusCode::BAD_REQUEST, "invalid_request")
    );
    assert_eq!(org_operations(&f).await?, 0);
    Ok(())
}

#[tokio::test]
async fn renew_moves_the_lease_and_reports_a_lost_reservation() -> TestResult {
    let f = fixture().await?;
    let keys = Idempotency::new(f.db.store.clone(), f.clock.clone());
    let idempotency::Reserved::Fresh(first) = keys.reserve(f.caller, "k-3", b"POST /x\n{}").await?
    else {
        return Err("not fresh".into());
    };
    f.clock.advance(SignedDuration::from_secs(50));
    assert!(keys.renew(&first).await?);
    // 50 s on from the renewal the lease (60 s) is still live.
    f.clock.advance(SignedDuration::from_secs(50));
    let refused = keys.reserve(f.caller, "k-3", b"POST /x\n{}").await;
    assert_eq!(refused.err().map(|e| e.code()), Some(ErrorCode::Conflict));
    f.clock.advance(SignedDuration::from_secs(11));
    let idempotency::Reserved::Fresh(second) =
        keys.reserve(f.caller, "k-3", b"POST /x\n{}").await?
    else {
        return Err("not taken over".into());
    };
    assert_ne!(first.reservation_id(), second.reservation_id());
    assert!(!keys.renew(&first).await?, "the first lost the key");
    // The first's release leaves the second's reservation alone.
    keys.release(&first).await?;
    assert!(keys.renew(&second).await?);
    Ok(())
}

#[tokio::test]
async fn operations_move_once_and_answer_in_ta4_8_shape() -> TestResult {
    let f = fixture().await?;
    let scope = Scope::Workspace(f.workspace);
    let target = ResourceRef::of(WorkspaceId::from_uuid(f.workspace));
    let mut tx = f.db.store.workspace(f.caller.org_id, f.workspace).await?;
    let op = operation::create(
        &mut tx,
        f.caller.org_id,
        scope,
        "test.work",
        target,
        f.caller.principal_id,
    )
    .await?;
    assert_eq!((op.state, op.version), (OperationState::Pending, 1));
    let running = operation::start(&mut tx, scope, op.id).await?;
    assert_eq!(
        (running.state, running.version),
        (OperationState::Running, 2)
    );
    let half = json!({"half": true});
    for (progress, changed) in [(Some(&half), true), (Some(&half), false), (None, true)] {
        let set = operation::report(&mut tx, scope, op.id, progress).await?;
        assert_eq!(set, changed, "{progress:?}");
        let now = operation::get(&mut tx, scope, op.id).await?.progress;
        assert_eq!(now.as_ref(), progress);
    }
    let again = operation::start(&mut tx, scope, op.id).await;
    assert_eq!(again.err().map(|e| e.code()), Some(ErrorCode::NotReady));
    let made = ResourceRef::of(WorkspaceId::from_uuid(f.workspace));
    let done = operation::finish(&mut tx, scope, op.id, &Outcome::Succeeded(Some(made))).await?;
    assert_eq!((done.state, done.version), (OperationState::Succeeded, 5));
    assert!(done.finished_at.is_some());
    assert!(
        !operation::report(&mut tx, scope, op.id, Some(&half)).await?,
        "ended"
    );
    let late = operation::finish(&mut tx, scope, op.id, &Outcome::Cancelled).await;
    assert_eq!(late.err().map(|e| e.code()), Some(ErrorCode::NotReady));
    let body = serde_json::to_value(operation::get(&mut tx, scope, op.id).await?)?;
    let ws = WorkspaceId::from_uuid(f.workspace).to_string();
    assert_eq!(body["id"], json!(op.id.to_string()));
    assert_eq!(body["state"], json!("succeeded"));
    assert_eq!(body["target"], json!({"type": "workspace", "id": ws}));
    assert_eq!(body["result"], json!({"type": "workspace", "id": ws}));
    assert!(
        body.get("error").is_none()
            && body.get("progress").is_none()
            && body.get("version").is_none()
    );
    assert!(
        body["created_at"]
            .as_str()
            .is_some_and(|t| t.ends_with('Z'))
    );
    // A failed operation carries the error object; an unknown id is 404, also from the organization's table.
    let other = operation::create(
        &mut tx,
        f.caller.org_id,
        scope,
        "test.work",
        target,
        f.caller.principal_id,
    )
    .await?;
    let error = json!({"code": "internal", "message": "boom"});
    let failed =
        operation::finish(&mut tx, scope, other.id, &Outcome::Failed(error.clone())).await?;
    assert_eq!(
        (failed.state, failed.error),
        (OperationState::Failed, Some(error))
    );
    let missing = OperationId::from_uuid(Uuid::new_v4());
    assert_eq!(
        operation::get(&mut tx, scope, missing)
            .await
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::NotFound)
    );
    assert_eq!(
        operation::get(&mut tx, Scope::Organization, op.id)
            .await
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::NotFound),
        "a workspace's operation is not the organization's"
    );
    tx.commit().await?;
    let mut tx = f.db.store.organization(f.caller.org_id).await?;
    let op = operation::create(
        &mut tx,
        f.caller.org_id,
        Scope::Organization,
        "test.work",
        target,
        f.caller.principal_id,
    )
    .await?;
    assert!(operation::report(&mut tx, Scope::Organization, op.id, Some(&half)).await?);
    let shown = operation::get(&mut tx, Scope::Organization, op.id).await?;
    assert_eq!(shown.progress, Some(half));
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_handler_the_deadline_drops_frees_its_key_and_logs_the_cause() -> TestResult {
    let lines: Arc<Mutex<Vec<ErrorLine>>> = Arc::default();
    let kept = lines.clone();
    let f = fixture_with(FrameConfig {
        deadline: Duration::from_secs(2),
        error_log: ErrorLog::new(move |line| {
            if let Ok(mut lines) = kept.lock() {
                lines.push(line.clone());
            }
        }),
        ..FrameConfig::default()
    })
    .await?;
    let (entered, _go) = hold_next(&f)?;
    let app = f.app.clone();
    let request = Request::post("/api/v1/org/test-things")
        .header("content-type", "application/json")
        .header(IDEMPOTENCY_KEY, "k-4")
        .body(Body::from(json!({"fail": false}).to_string()))?;
    let held = tokio::spawn(async move { app.oneshot(request).await });
    entered.await?;
    let response = held.await??;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let support_id = response
        .headers()
        .get(REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let body: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(code(&body), "unavailable");
    assert!(
        !body.to_string().contains("deadline of"),
        "the cause stays out of the answer: {body}"
    );
    // The log line carries the cause and the support id the answer names.
    let logged = lines.lock().map_err(|e| e.to_string())?.clone();
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(Some(logged[0].support_id.clone()), support_id);
    assert!(logged[0].cause.as_str().contains("deadline"), "{logged:?}");
    // The dropped handler's guard released the key (from a task of its own): a retry runs, no 409.
    let mut retried = None;
    for _ in 0..50 {
        let (status, replayed, answer) = post(&f.app, "k-4", json!({"fail": false})).await?;
        if status != StatusCode::CONFLICT {
            retried = Some((status, replayed, answer));
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (status, replayed, answer) = retried.ok_or("the key stayed held after the deadline")?;
    assert_eq!(
        (status, replayed),
        (StatusCode::ACCEPTED, false),
        "{answer}"
    );
    assert_eq!(org_operations(&f).await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_reservation_waiting_on_a_release_in_flight_gets_the_key() -> TestResult {
    // Review 3762bd8, finding 1 (a release deleting the row between the reserver's two statements, `500`) has no
    // window left to gate: reserving is one statement. What this pins down is the case that statement must get
    // right, a release in flight on the row it meets: it waits on the row's lock and, once the delete commits,
    // inserts, so the waiting request gets the key, never "no rows" (review 86de7de, nit 1).
    let f = fixture().await?;
    let keys = Idempotency::new(f.db.store.clone(), f.clock.clone());
    let Reserved::Fresh(first) = keys.reserve(f.caller, "race", b"POST /x\n{}").await? else {
        return Err("not fresh".into());
    };
    let mut release = f.db.store.organization(f.caller.org_id).await?;
    let deleted = sqlx::query("DELETE FROM idempotency_keys WHERE key = 'race'")
        .execute(&mut *release)
        .await?
        .rows_affected();
    assert_eq!(deleted, 1);
    let waiting = {
        let keys = keys.clone();
        let caller = f.caller;
        tokio::spawn(async move { keys.reserve(caller, "race", b"POST /x\n{}").await })
    };
    // The reservation is blocked on the deleted row's lock until the delete commits.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !waiting.is_finished(),
        "the reservation did not wait for the release"
    );
    release.commit().await?;
    match waiting.await? {
        Ok(Reserved::Fresh(second)) => {
            assert_ne!(second.reservation_id(), first.reservation_id());
        }
        other => return Err(format!("not a fresh reservation: {other:?}").into()),
    }
    Ok(())
}

#[tokio::test]
async fn the_authentication_layer_answers_inside_the_frame() -> TestResult {
    let f = fixture().await?;
    async fn refuse(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
        if request.headers().contains_key("authorization") {
            next.run(request).await
        } else {
            HttpError(ApiError::new(
                ErrorCode::Unauthenticated,
                "Sign in to continue.",
            ))
            .into_response()
        }
    }
    let table = RouteTable::new(vec![&START]).map_err(|p| format!("{p:?}"))?;
    let app = ApiRouter::new(table, Listener::Public)
        .authenticate(axum::middleware::from_fn(refuse))
        .access(Arc::new(Allow))
        .mount(&START, start)
        .and_then(|r| {
            r.finish(
                App {
                    store: f.db.store.clone(),
                    gate: Arc::default(),
                },
                FrameConfig::default(),
            )
        })
        .map_err(|e| format!("{e:?}"))?;
    let request = Request::post("/api/v1/org/test-things")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"fail": false}"#))?;
    let response = app.oneshot(request).await?;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let support_id = response
        .headers()
        .get(REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .ok_or("no X-Request-Id")?;
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let body: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(code(&body), "unauthenticated");
    assert_eq!(body["error"]["support_id"], json!(support_id));
    Ok(())
}

#[tokio::test]
async fn commit_refuses_an_answer_header_that_cannot_be_sent() -> TestResult {
    // Review 86de7de, nit 2: a bad `Location` would be dropped at the replay; it is refused at the first answer.
    let f = fixture().await?;
    let keys = Idempotency::new(f.db.store.clone(), f.clock.clone());
    let Reserved::Fresh(reservation) = keys.reserve(f.caller, "k-6", b"POST /x\n{}").await? else {
        return Err("not fresh".into());
    };
    let mut tx = f.db.store.organization(f.caller.org_id).await?;
    operation::create(
        &mut tx,
        f.caller.org_id,
        Scope::Organization,
        "test.start",
        ResourceRef::of(OrgId::from_uuid(f.caller.org_id)),
        f.caller.principal_id,
    )
    .await?;
    let answer = StoredAnswer::new(StatusCode::ACCEPTED, json!({})).location("/a\nb");
    let refused = idempotency::commit(tx, Some(&reservation), &answer).await;
    assert_eq!(refused.err().map(|e| e.code()), Some(ErrorCode::Internal));
    assert_eq!(org_operations(&f).await?, 0, "the change was rolled back");
    // The key is still the reservation's, unanswered: its release frees it.
    keys.release(&reservation).await?;
    let again = keys.reserve(f.caller, "k-6", b"POST /x\n{}").await?;
    assert!(matches!(again, Reserved::Fresh(_)));
    Ok(())
}

#[tokio::test]
async fn an_answer_that_is_shown_once_is_not_stored_and_not_done_again() -> TestResult {
    let f = fixture().await?;
    let asked = json!({"fail": false, "once": true});
    let (status, replayed, _) = post(&f.app, "k-once", asked.clone()).await?;
    assert_eq!((status, replayed), (StatusCode::ACCEPTED, false));
    let (status, replayed, body) = post(&f.app, "k-once", asked.clone()).await?;
    assert_eq!((status, replayed), (StatusCode::CONFLICT, true), "{body}");
    assert_eq!(
        body.pointer("/error/class"),
        Some(&json!(idempotency::ANSWER_SHOWN_ONCE))
    );
    assert!(body.pointer("/error/support_id").is_some(), "{body}");
    assert_eq!(org_operations(&f).await?, 1);
    let (status, _, _) = post(&f.app, "k-other", asked).await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(org_operations(&f).await?, 2);
    Ok(())
}

#[tokio::test]
async fn an_answer_without_a_body_is_stored_and_replayed_without_one() -> TestResult {
    // Review df6428c, finding 2: a `204` goes out, and replays, with no body and no `Content-Type`.
    let f = fixture().await?;
    for replay in [false, true] {
        let request = Request::post("/api/v1/org/test-things")
            .header("content-type", "application/json")
            .header(IDEMPOTENCY_KEY, "k-204")
            .header("authorization", "Bearer test")
            .body(Body::from(
                json!({"fail": false, "empty": true}).to_string(),
            ))?;
        let response = f.app.clone().oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            response.headers().get(IDEMPOTENCY_REPLAYED).is_some(),
            replay
        );
        assert!(
            response.headers().get(header::CONTENT_TYPE).is_none(),
            "replay {replay}: {:?}",
            response.headers()
        );
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        assert!(bytes.is_empty(), "replay {replay}: {bytes:?}");
    }
    assert_eq!(
        org_operations(&f).await?,
        1,
        "a replay starts no second operation"
    );
    Ok(())
}
