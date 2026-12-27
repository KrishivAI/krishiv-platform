// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The request points on a real Postgres (PL3; `KRISHIV_PLATFORM_TEST_DATABASE_URL`): two routers on one database
//! share one budget; each budget refuses under its own reason, with `Retry-After`; a refused call costs nothing and
//! keeps its `Idempotency-Key`; one principal's many calls hold up nobody else; `GET /api/v1/limits` costs nothing and
//! shows what is left; off, nothing is limited.
//!
//! The rates are one point a minute, so that none comes back while a test runs.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Router};
use jiff::Timestamp;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::{
    self, IDEMPOTENCY_KEY, IDEMPOTENCY_REPLAYED, Idempotency, IdempotentRequest, StoredAnswer,
};
use krishiv_platform_api::limits::{GET_LIMITS, Limits, RequestLimits, mount_limits};
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, Credential, FrameConfig, HttpError, Listener, Method, MountError,
    RouteEntry, RouteTable,
};
use krishiv_platform_store::Store;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const SELF: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "principal",
};

static READ: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/me/thing",
    SELF,
    Audit::ReadNotRecorded,
);
static CHANGE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/me/things",
    SELF,
    Audit::Action("test.change"),
);

/// Lets every caller through: only the points are under test.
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

#[derive(Clone)]
struct App {
    store: Store,
    changes: Arc<AtomicUsize>,
}

async fn change(
    State(app): State<App>,
    Extension(caller): Extension<Caller>,
    IdempotentRequest(reservation): IdempotentRequest,
) -> Result<Response, HttpError> {
    app.changes.fetch_add(1, Ordering::SeqCst);
    let tx = app
        .store
        .organization(caller.org_id)
        .await
        .map_err(|e| HttpError(ApiError::new(ErrorCode::Internal, e.to_string())))?;
    let answer = StoredAnswer::without_body(StatusCode::NO_CONTENT);
    idempotency::commit(tx, reservation.as_ref(), &answer)
        .await
        .map_err(HttpError)?;
    Ok(answer.into_response())
}

struct Fixture {
    db: TestDb,
    org: Uuid,
    changes: Arc<AtomicUsize>,
}

/// An answer: its status, `Retry-After`, whether it is a replay, and its body.
struct Answer {
    status: StatusCode,
    retry_after: Option<i64>,
    replayed: bool,
    body: Value,
}

impl Fixture {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let org = Uuid::new_v4();
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Self {
            db,
            org,
            changes: Arc::default(),
        })
    }

    /// A router of its own over the one database, as another `platformd` has, for one caller.
    fn router(
        &self,
        principal_id: Uuid,
        limits: Option<RequestLimits>,
    ) -> Result<Router, Box<dyn Error>> {
        let table =
            RouteTable::new(vec![&READ, &CHANGE, &GET_LIMITS]).map_err(|p| format!("{p:?}"))?;
        let clock = Arc::new(ManualClock::at(Timestamp::now()));
        let mut router = ApiRouter::<App>::new(table, Listener::Public)
            .access(Arc::new(Allow))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id,
            }))
            .idempotency(Idempotency::new(self.db.store.clone(), clock));
        if let Some(limits) = limits {
            limits.check()?;
            router = router.limits(Limits::new(self.db.store.clone(), limits));
        }
        let app = App {
            store: self.db.store.clone(),
            changes: self.changes.clone(),
        };
        Ok(mount_limits(router)?
            .mount(&READ, async || "read")?
            .mount(&CHANGE, change)?
            .finish(app, FrameConfig::default())?)
    }
}

/// One point a minute for a principal, at most `burst`; the organization has plenty.
fn principal_burst(burst: u32) -> RequestLimits {
    RequestLimits {
        enabled: true,
        principal_per_minute: 1,
        principal_burst: burst,
        ..RequestLimits::default()
    }
}

async fn send(app: &Router, request: Request<Body>) -> Result<Answer, Box<dyn Error>> {
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .map(|v| v.to_str().map(str::parse))
        .transpose()?
        .transpose()?;
    let replayed = response.headers().contains_key(IDEMPOTENCY_REPLAYED);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok(Answer {
        status,
        retry_after,
        replayed,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    })
}

async fn get(app: &Router, path: &str) -> Result<Answer, Box<dyn Error>> {
    send(app, Request::get(path).body(Body::empty())?).await
}

async fn post(app: &Router, key: &str) -> Result<Answer, Box<dyn Error>> {
    let request = Request::post(CHANGE.path)
        .header(IDEMPOTENCY_KEY, key)
        .header(header::AUTHORIZATION, "Bearer test")
        .body(Body::empty())?;
    send(app, request).await
}

/// What `GET /api/v1/limits` says is left: the principal's points and the organization's.
async fn left(app: &Router) -> Result<(Value, Value), Box<dyn Error>> {
    let answer = get(app, GET_LIMITS.path).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    Ok((
        answer.body["principal"]["remaining"].clone(),
        answer.body["organization"]["remaining"].clone(),
    ))
}

fn assert_refused(answer: &Answer, reason: &str, burst: u32) {
    assert_eq!(
        answer.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        answer.body
    );
    let error = &answer.body["error"];
    assert_eq!(error["code"], "rate_limited", "{error}");
    let details = &error["details"];
    assert_eq!(details["reason"], reason, "{error}");
    assert_eq!(details["limit_per_minute"], 1, "{error}");
    assert_eq!(details["burst"], burst, "{error}");
    assert_eq!(
        details["retry_after_seconds"].as_i64(),
        answer.retry_after,
        "{error}"
    );
}

#[tokio::test]
async fn two_routers_on_one_database_share_one_budget() -> TestResult {
    let f = Fixture::new().await?;
    let someone = Uuid::new_v4();
    let one = f.router(someone, Some(principal_burst(5)))?;
    let two = f.router(someone, Some(principal_burst(5)))?;
    for app in [&one, &two, &one, &two, &one] {
        assert_eq!(get(app, READ.path).await?.status, StatusCode::OK);
    }
    for app in [&one, &two] {
        let refused = get(app, READ.path).await?;
        assert_refused(&refused, "rate_principal", 5);
        // One point comes back a minute; at most a quarter more is added.
        let wait = refused.retry_after.ok_or("no Retry-After")?;
        assert!((30..=75).contains(&wait), "{wait}");
        assert_eq!(left(app).await?.0, 0);
    }
    // Another person of the organization has their own.
    let other = f.router(Uuid::new_v4(), Some(principal_burst(5)))?;
    assert_eq!(get(&other, READ.path).await?.status, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn calls_at_the_same_time_get_no_more_than_the_burst() -> TestResult {
    let f = Fixture::new().await?;
    let someone = Uuid::new_v4();
    let one = f.router(someone, Some(principal_burst(5)))?;
    let two = f.router(someone, Some(principal_burst(5)))?;
    let (a, b, c, d, e, g, h, i) = tokio::try_join!(
        get(&one, READ.path),
        get(&two, READ.path),
        get(&one, READ.path),
        get(&two, READ.path),
        get(&one, READ.path),
        get(&two, READ.path),
        get(&one, READ.path),
        get(&two, READ.path),
    )?;
    let served = [a, b, c, d, e, g, h, i]
        .iter()
        .filter(|answer| answer.status == StatusCode::OK)
        .count();
    assert_eq!(served, 5);
    Ok(())
}

#[tokio::test]
async fn many_calls_of_one_principal_leave_connections_for_the_others() -> TestResult {
    let f = Fixture::new().await?;
    let (busy, other) = (Uuid::new_v4(), Uuid::new_v4());
    let app = f.router(busy, Some(principal_burst(5)))?;
    assert_eq!(get(&app, READ.path).await?.status, StatusCode::OK);
    // The busy principal's row is locked, so the first of their calls waits for it with its connection.
    let mut held = f.db.store.organization(f.org).await?;
    sqlx::query("SELECT 1 FROM request_budgets WHERE holder_id = $1 FOR UPDATE")
        .bind(busy)
        .execute(&mut *held)
        .await?;
    let mut calls = tokio::task::JoinSet::new();
    for _ in 0..20 {
        let app = app.clone();
        calls.spawn(async move { get(&app, READ.path).await.map(|a| a.status).ok() });
    }
    // Time for them to take the pool's few connections, if they could.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let calm = f.router(other, Some(principal_burst(5)))?;
    let served = tokio::time::timeout(Duration::from_secs(10), get(&calm, READ.path)).await??;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    held.rollback().await?;
    let mut served = 0;
    while let Some(status) = calls.join_next().await {
        match status? {
            Some(StatusCode::OK) => served += 1,
            status => assert_eq!(status, Some(StatusCode::TOO_MANY_REQUESTS)),
        }
    }
    assert_eq!(served, 4);
    Ok(())
}

#[tokio::test]
async fn a_refused_principal_does_not_wait_for_the_organizations_row() -> TestResult {
    let f = Fixture::new().await?;
    let app = f.router(Uuid::new_v4(), Some(principal_burst(5)))?;
    for _ in 0..5 {
        assert_eq!(get(&app, READ.path).await?.status, StatusCode::OK);
    }
    let mut held = f.db.store.organization(f.org).await?;
    sqlx::query("SELECT 1 FROM request_budgets WHERE holder_id = $1 FOR UPDATE")
        .bind(f.org)
        .execute(&mut *held)
        .await?;
    let refused = tokio::time::timeout(Duration::from_secs(10), get(&app, READ.path)).await??;
    assert_refused(&refused, "rate_principal", 5);
    held.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn new_settings_do_not_wait_for_the_old_ones_to_refill() -> TestResult {
    let f = Fixture::new().await?;
    let someone = Uuid::new_v4();
    let slow = f.router(someone, Some(principal_burst(5)))?;
    for _ in 0..5 {
        assert_eq!(get(&slow, READ.path).await?.status, StatusCode::OK);
    }
    assert_eq!(
        get(&slow, READ.path).await?.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    // Five minutes to refill at the old rate, half a second at the new one.
    let fast = RequestLimits {
        principal_per_minute: 600,
        ..principal_burst(5)
    };
    let fast = f.router(someone, Some(fast))?;
    assert_eq!(left(&fast).await?.0, 5);
    assert_eq!(get(&fast, READ.path).await?.status, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn an_organizations_budget_is_over_all_its_principals() -> TestResult {
    let f = Fixture::new().await?;
    // The organization's burst is a tenth of its rate, and never under the points of one change: 5.
    let settings = RequestLimits {
        organization_per_minute: 1,
        ..principal_burst(60)
    };
    let one = f.router(Uuid::new_v4(), Some(settings))?;
    let two = f.router(Uuid::new_v4(), Some(settings))?;
    for app in [&one, &two, &one, &two, &one] {
        assert_eq!(get(app, READ.path).await?.status, StatusCode::OK);
    }
    assert_refused(&get(&one, READ.path).await?, "rate_organization", 5);
    assert_refused(&get(&two, READ.path).await?, "rate_organization", 5);
    // The refusal took nothing from the principal either.
    assert_eq!(left(&one).await?, (json!(57), json!(0)));
    assert_eq!(left(&two).await?, (json!(58), json!(0)));
    Ok(())
}

#[tokio::test]
async fn a_refused_change_costs_nothing_and_keeps_its_key() -> TestResult {
    let f = Fixture::new().await?;
    let someone = Uuid::new_v4();
    let tight = f.router(someone, Some(principal_burst(5)))?;
    assert_eq!(get(&tight, READ.path).await?.status, StatusCode::OK);
    // A change costs 5 and 4 are left.
    assert_refused(&post(&tight, "k1").await?, "rate_principal", 5);
    assert_eq!(f.changes.load(Ordering::SeqCst), 0);
    assert_eq!(left(&tight).await?.0, 4);
    // With room for it, the same key runs the change for the first time; then it is a replay.
    let roomy = f.router(someone, Some(principal_burst(20)))?;
    assert_eq!(left(&roomy).await?.0, 19);
    let first = post(&roomy, "k1").await?;
    assert_eq!(
        (first.status, first.replayed),
        (StatusCode::NO_CONTENT, false),
        "{}",
        first.body
    );
    assert_eq!(left(&roomy).await?.0, 14);
    let again = post(&roomy, "k1").await?;
    assert_eq!(
        (again.status, again.replayed),
        (StatusCode::NO_CONTENT, true)
    );
    assert_eq!(f.changes.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn without_limits_nothing_is_refused_or_counted() -> TestResult {
    let f = Fixture::new().await?;
    let app = f.router(Uuid::new_v4(), None)?;
    for _ in 0..70 {
        assert_eq!(get(&app, READ.path).await?.status, StatusCode::OK);
    }
    let answer = get(&app, GET_LIMITS.path).await?;
    assert_eq!(
        answer.body,
        json!({"enabled": false, "principal": null, "organization": null})
    );
    let mut tx = f.db.store.organization(f.org).await?;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM request_budgets")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(rows, 0);
    Ok(())
}

#[tokio::test]
async fn limits_set_after_a_mount_are_refused() -> TestResult {
    let f = Fixture::new().await?;
    let table = RouteTable::new(vec![&READ]).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::<()>::new(table, Listener::Public)
        .access(Arc::new(Allow))
        .mount(&READ, async || "read")?
        .limits(Limits::new(f.db.store.clone(), principal_burst(5)))
        .finish((), FrameConfig::default());
    assert!(matches!(router, Err(MountError::LimitsAfterMount)));
    Ok(())
}
