// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The router's `:wake` route (RT-T2) over the program-internal router against a migrated Postgres: only the router
//! reaches it, the body's name must be the compute's, a start writes its `compute.start` record in the same
//! transaction, a refusal answers `409` with a failed record, and answers repeat for 30 s per compute.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use krishiv_platform_api::internal::{InternalAuth, InternalCaller, Program, ProgramCaller};
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, RouteTable};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::start::{self, AskedStart, Outside};
use krishiv_platform_computes::wake_route::{self, WakeAccess, WakeApi};
use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const COMPUTE_LABEL: &str = "abcdefghijklmnopqrstuvwxyz";

/// The refusal test's window: long enough for two calls, short enough to wait out.
const WINDOW: Duration = Duration::from_secs(2);

/// The outside causes: a plan refusal when `plan` is set; one failed read when `fail` is set; counts the calls.
#[derive(Debug, Default)]
struct Causes {
    plan: AtomicBool,
    fail: AtomicBool,
    asked: AtomicUsize,
}

impl WakeAccess for Causes {
    fn outside<'a>(&'a self, _: &'a ComputeKey) -> BoxFuture<'a, Result<Outside, ApiError>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let plan = self.plan.load(Ordering::SeqCst);
        let fail = self.fail.swap(false, Ordering::SeqCst);
        Box::pin(async move {
            if fail {
                return Err(ApiError::new(ErrorCode::Internal, "outside unread"));
            }
            Ok(Outside {
                plan,
                spending_cap: false,
                quota: false,
                org_certificate_issued: true,
                in_operations_workspace: false,
            })
        })
    }
}

/// Proves the program the header `x-test-program` names.
#[derive(Debug)]
struct ByName;

impl InternalAuth for ByName {
    fn caller(&self, request: &Request) -> Result<InternalCaller, ApiError> {
        request
            .headers()
            .get("x-test-program")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<Program>().ok())
            .map(|program| {
                InternalCaller::Program(ProgramCaller {
                    program,
                    role: "default".to_owned(),
                    install_id: Uuid::nil(),
                })
            })
            .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated, "No caller."))
    }
}

/// The route's state with the default settings and a registry of its own.
fn wake_api(store: Store, access: Arc<dyn WakeAccess>) -> WakeApi {
    WakeApi::new(store, access, Admission::default(), Arc::default())
}

fn router(api: WakeApi) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(wake_route::entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::internal(table, Listener::ProgramInternal, Arc::new(ByName))?;
    Ok(wake_route::mount(router)?.finish(api, FrameConfig::default())?)
}

/// An organization and workspace (endpoint label `ws_label`), one stopped compute and its claim row.
async fn compute(db: &TestDb, ws_label: &str) -> Result<ComputeKey, Box<dyn Error>> {
    let (org, ws, id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(ws_label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(ws_label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by, idle_timeout, desired_state, stop_reason) \
         VALUES ($1, $2, $3, 'etl', 'etl', $4, 'shared', 'small', 'sql', 'local', '4.1', $5, $5, 600, 'stopped', \
         'IdleStop')",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .bind(COMPUTE_LABEL)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(ComputeKey {
        org_id: org,
        workspace_id: ws,
        compute_id: id,
    })
}

async fn call(
    router: &Router,
    program: Option<&str>,
    compute: &str,
    body: &Value,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("/internal/v1/computes/{compute}:wake"))
        .header("content-type", "application/json");
    if let Some(p) = program {
        request = request.header("x-test-program", p);
    }
    let response = router
        .clone()
        .oneshot(request.body(Body::from(body.to_string()))?)
        .await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

fn body(name: &str) -> Value {
    json!({"name": name, "source_addr": "192.0.2.7", "router_id": "router-a"})
}

/// The compute's desired state and the `compute.start` records as (outcome, reason_class, client_ip, details).
async fn state(
    db: &TestDb,
    key: ComputeKey,
) -> Result<(String, Vec<(String, Option<String>, String, Value)>), Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let desired: String = sqlx::query_scalar("SELECT CASE WHEN c.desired_state = 'stopped' AND k.start_cause IS NOT NULL AND k.start_turn IS NOT NULL \
             THEN 'queued' ELSE c.desired_state END \
         FROM computes c LEFT JOIN compute_claims k ON k.compute_id = c.id WHERE c.id = $1")
        .bind(key.compute_id)
        .fetch_one(&mut *tx)
        .await?;
    let records: Vec<(String, Option<String>, String, Value)> = sqlx::query_as(
        "SELECT outcome, reason_class, host(client_ip), details FROM audit_records \
         WHERE action = 'compute.start' AND compute_id = $1 ORDER BY at",
    )
    .bind(key.compute_id.to_string())
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((desired, records))
}

#[tokio::test]
async fn a_wake_starts_the_compute_once_with_its_record_and_repeats_for_30_s() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsa").await?;
    let causes = Arc::new(Causes::default());
    let router = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let id = key.compute_id.to_string();

    let (status, answer) = call(
        &router,
        Some("krishiv-router"),
        &id,
        &body(&format!("{COMPUTE_LABEL}.wsa.local.krishiv.test")),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    assert_eq!(answer, json!({"state": "queued"}));
    // Flight SQL's name, inside the window: the same answer, no second start or record.
    let (status, answer) = call(
        &router,
        Some("krishiv-router"),
        &id,
        &body(&format!("{COMPUTE_LABEL}-f.WSA.local.krishiv.test.")),
    )
    .await?;
    assert_eq!(
        (status, answer),
        (StatusCode::ACCEPTED, json!({"state": "queued"}))
    );
    assert_eq!(causes.asked.load(Ordering::SeqCst), 1);
    assert_eq!(
        wake_api(db.store.clone(), causes as _).window,
        wake_route::IDEMPOTENT_FOR
    );

    let (desired, records) = state(&db, key).await?;
    assert_eq!(desired, "queued");
    assert_eq!(records.len(), 1, "{records:?}");
    let (outcome, reason, ip, details) = &records[0];
    assert_eq!(outcome, "allowed");
    assert_eq!(reason, &None);
    assert_eq!(ip, "192.0.2.7");
    assert_eq!(details["actor"], "router");
    assert_eq!(details["router_id"], "router-a");
    assert_eq!(details["reason"], "WakeOnConnect");
    Ok(())
}

#[tokio::test]
async fn a_wake_past_the_vcpu_quota_is_refused() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsq").await?;
    no_vcpus(&db, key).await?;
    let mut api = wake_api(db.store.clone(), Arc::new(Causes::default()) as _);
    api.window = WINDOW;
    let router = router(api)?;
    let id = key.compute_id.to_string();
    let name = format!("{COMPUTE_LABEL}.wsq.local.krishiv.test");

    let (_, answer) = call(&router, Some("krishiv-router"), &id, &body(&name)).await?;
    assert_eq!(
        answer["error"]["class"], "KRISHIV_COMPUTE_QUOTA_EXCEEDED",
        "{answer}"
    );
    let (desired, records) = state(&db, key).await?;
    assert_eq!(desired, "stopped");
    assert_eq!(
        records[0].1.as_deref(),
        Some("KRISHIV_COMPUTE_QUOTA_EXCEEDED")
    );
    Ok(())
}

/// A limit of no vCPUs for `key`'s organization, and a size the limit knows.
async fn no_vcpus(db: &TestDb, key: ComputeKey) -> TestResult {
    let mut tx = db.store.organization(key.org_id).await?;
    sqlx::query(
        "INSERT INTO org_quotas (org_id, id, quota, limit_value, unit) \
         VALUES ($1, $1, 'compute_vcpus', 0, 'vcpus')",
    )
    .bind(key.org_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query("UPDATE computes SET size = 'S'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_refusal_answers_409_with_a_failed_record_and_is_not_remembered() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsb").await?;
    let causes = Arc::new(Causes::default());
    causes.plan.store(true, Ordering::SeqCst);
    let mut api = wake_api(db.store.clone(), Arc::clone(&causes) as _);
    api.window = WINDOW;
    let router = router(api)?;
    let id = key.compute_id.to_string();
    let name = format!("{COMPUTE_LABEL}.wsb.local.krishiv.test");

    let (status, answer) = call(&router, Some("krishiv-router"), &id, &body(&name)).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"]["class"], "KRISHIV_COMPUTE_STOPPED");
    let (desired, records) = state(&db, key).await?;
    assert_eq!(desired, "stopped");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].0, "failed");
    assert_eq!(records[0].1.as_deref(), Some("KRISHIV_COMPUTE_STOPPED"));

    // A refusal is not remembered: inside the window the gate runs again and counts a wake of its own; once
    // the plan allows it, the next call starts the compute at once, counted and recorded.
    let (status, _) = call(&router, Some("krishiv-router"), &id, &body(&name)).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(wakes(&db, key).await?, 2);
    assert_eq!(state(&db, key).await?.1.len(), 2);
    causes.plan.store(false, Ordering::SeqCst);
    let (status, _) = call(&router, Some("krishiv-router"), &id, &body(&name)).await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (desired, records) = state(&db, key).await?;
    assert_eq!(desired, "queued");
    let outcomes: Vec<&str> = records.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(outcomes, ["failed", "failed", "allowed"]);
    assert_eq!(wakes(&db, key).await?, 3);
    assert_eq!(causes.asked.load(Ordering::SeqCst), 3);
    Ok(())
}

#[tokio::test]
async fn another_name_an_unknown_id_or_another_program_changes_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsc").await?;
    let other = compute(&db, "wsd").await?;
    let causes = Arc::new(Causes::default());
    let router = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let id = key.compute_id.to_string();
    let good = body(&format!("{COMPUTE_LABEL}.wsc.local.krishiv.test"));

    // Another workspace's name for the same compute label: not this compute's.
    let wrong = body(&format!("{COMPUTE_LABEL}.wsd.local.krishiv.test"));
    assert_eq!(
        call(&router, Some("krishiv-router"), &id, &wrong).await?.0,
        StatusCode::NOT_FOUND
    );
    let random = Uuid::new_v4().to_string();
    assert_eq!(
        call(&router, Some("krishiv-router"), &random, &good)
            .await?
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&router, Some("krishiv-router"), "cmp1", &good)
            .await?
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&router, Some("platformd"), &id, &good).await?.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&router, None, &id, &good).await?.0,
        StatusCode::UNAUTHORIZED
    );
    let bad_source = json!({"name": "x", "source_addr": "here", "router_id": "r"});
    assert_eq!(
        call(&router, Some("krishiv-router"), &id, &bad_source)
            .await?
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(causes.asked.load(Ordering::SeqCst), 0);
    for k in [key, other] {
        let (desired, records) = state(&db, k).await?;
        assert_eq!(desired, "stopped");
        assert!(records.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn ten_concurrent_wakes_start_once_and_write_one_record() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wse").await?;
    let causes = Arc::new(Causes::default());
    let router = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let id = key.compute_id.to_string();
    let name = format!("{COMPUTE_LABEL}.wse.local.krishiv.test");
    let calls: Vec<_> = (0..10)
        .map(|_| {
            let (router, id, name) = (router.clone(), id.clone(), name.clone());
            tokio::spawn(async move {
                call(&router, Some("krishiv-router"), &id, &body(&name))
                    .await
                    .map(|(status, _)| status)
                    .map_err(|e| e.to_string())
            })
        })
        .collect();
    for c in calls {
        assert_eq!(c.await??, StatusCode::ACCEPTED);
    }
    assert_eq!(causes.asked.load(Ordering::SeqCst), 1);
    let (desired, records) = state(&db, key).await?;
    assert_eq!(desired, "queued");
    assert_eq!(records.len(), 1);
    Ok(())
}

/// The compute's rows of `compute_wakes`.
async fn wakes(db: &TestDb, key: ComputeKey) -> Result<i64, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM compute_wakes WHERE compute_id = $1")
        .bind(key.compute_id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(n)
}

/// Adds `n` wakes of the compute from `source`, `age` ago.
async fn add_wakes(
    db: &TestDb,
    key: ComputeKey,
    n: i64,
    source: &str,
    age: &str,
) -> Result<(), Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(
        "INSERT INTO compute_wakes (org_id, workspace_id, id, compute_id, source_addr, started, at) \
         SELECT $1, $2, gen_random_uuid(), $3, $4::inet, true, now() - $5::interval FROM generate_series(1, $6)",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(key.compute_id)
    .bind(source)
    .bind(age)
    .bind(n)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Takes the compute's place in the queue of starts away, so that the next call is a new wake.
async fn lose_place(db: &TestDb) -> TestResult {
    let mut admin = db.connect_admin().await?;
    sqlx::query("DELETE FROM compute_start_queue")
        .execute(&mut admin)
        .await?;
    Ok(())
}

fn from(name: &str, source: &str) -> Value {
    json!({"name": name, "source_addr": source, "router_id": "router-a"})
}

#[tokio::test]
async fn guard_2_counts_wakes_over_both_copies_per_source_and_per_compute() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsf").await?;
    let causes = Arc::new(Causes::default());
    // Two copies of platformd with no repeat window: every call is a wake, counted in Postgres.
    let copies = [(), ()].map(|()| {
        let mut api = wake_api(db.store.clone(), Arc::clone(&causes) as _);
        api.window = Duration::ZERO;
        router(api)
    });
    let [a, b] = copies;
    let (a, b) = (a?, b?);
    let id = key.compute_id.to_string();
    let name = format!("{COMPUTE_LABEL}.wsf.local.krishiv.test");
    // A row past the hour goes with the next count.
    add_wakes(&db, key, 1, "192.0.2.9", "2 hours").await?;

    // One source: three wakes over the two copies, then 429 from either; nothing started, recorded or counted.
    for router in [&a, &b, &a] {
        lose_place(&db).await?;
        let (status, answer) = call(
            router,
            Some("krishiv-router"),
            &id,
            &from(&name, "192.0.2.1"),
        )
        .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    }
    assert_eq!(wakes(&db, key).await?, 3);
    lose_place(&db).await?;
    let (status, answer) = call(&b, Some("krishiv-router"), &id, &from(&name, "192.0.2.1")).await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{answer}");
    assert_eq!(answer["error"]["code"], "rate_limited");
    // The outside causes are read before the count (a failed read must not spend a wake).
    assert_eq!(causes.asked.load(Ordering::SeqCst), 4);
    assert_eq!(state(&db, key).await?.1.len(), 3);
    assert_eq!(wakes(&db, key).await?, 3);

    // Another source still wakes.
    lose_place(&db).await?;
    let (status, _) = call(&a, Some("krishiv-router"), &id, &from(&name, "192.0.2.2")).await?;
    assert_eq!(status, StatusCode::ACCEPTED);

    // 20 per compute from all sources within the hour: 4 so far, 15 more from elsewhere (older than 10 minutes,
    // newer than the hour), one more source's first wake makes 20, the next source's first is refused.
    add_wakes(&db, key, 15, "198.51.100.1", "30 minutes").await?;
    lose_place(&db).await?;
    let (status, _) = call(&b, Some("krishiv-router"), &id, &from(&name, "192.0.2.3")).await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    lose_place(&db).await?;
    let (status, _) = call(&a, Some("krishiv-router"), &id, &from(&name, "192.0.2.4")).await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(wakes(&db, key).await?, 20);
    assert_eq!(causes.asked.load(Ordering::SeqCst), 7);
    Ok(())
}

#[tokio::test]
async fn guard_2_forgets_a_source_after_10_minutes() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsg").await?;
    let causes = Arc::new(Causes::default());
    let mut api = wake_api(db.store.clone(), Arc::clone(&causes) as _);
    api.window = Duration::ZERO;
    let router = router(api)?;
    let id = key.compute_id.to_string();
    let name = format!("{COMPUTE_LABEL}.wsg.local.krishiv.test");
    add_wakes(&db, key, 3, "2001:db8::1", "11 minutes").await?;
    lose_place(&db).await?;
    let (status, answer) = call(
        &router,
        Some("krishiv-router"),
        &id,
        &from(&name, "2001:db8::1"),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    add_wakes(&db, key, 2, "2001:db8::1", "1 minute").await?;
    lose_place(&db).await?;
    let (status, _) = call(
        &router,
        Some("krishiv-router"),
        &id,
        &from(&name, "2001:db8::1"),
    )
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    Ok(())
}

#[tokio::test]
async fn a_sources_limit_is_not_repeated_to_another_source() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsh").await?;
    let causes = Arc::new(Causes::default());
    // The default window: the in-memory answer and guard 2 together.
    let router = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let id = key.compute_id.to_string();
    let name = format!("{COMPUTE_LABEL}.wsh.local.krishiv.test");
    add_wakes(&db, key, 3, "192.0.2.1", "5 minutes").await?;
    let (status, _) = call(
        &router,
        Some("krishiv-router"),
        &id,
        &from(&name, "192.0.2.1"),
    )
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let (status, answer) = call(
        &router,
        Some("krishiv-router"),
        &id,
        &from(&name, "192.0.2.2"),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    assert_eq!(wakes(&db, key).await?, 4);
    // Once the compute's own limit is reached, every source hears it from memory.
    let other = compute(&db, "wsi").await?;
    add_wakes(&db, other, 20, "198.51.100.1", "30 minutes").await?;
    let other_id = other.compute_id.to_string();
    let other_name = format!("{COMPUTE_LABEL}.wsi.local.krishiv.test");
    let asked = causes.asked.load(Ordering::SeqCst);
    for source in ["192.0.2.3", "192.0.2.4"] {
        let (status, _) = call(
            &router,
            Some("krishiv-router"),
            &other_id,
            &from(&other_name, source),
        )
        .await?;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    }
    assert_eq!(causes.asked.load(Ordering::SeqCst), asked + 1);
    Ok(())
}

#[tokio::test]
async fn a_failed_call_spends_no_wake_so_the_retry_is_the_only_one() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsj").await?;
    let causes = Arc::new(Causes::default());
    causes.fail.store(true, Ordering::SeqCst);
    let router = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let id = key.compute_id.to_string();
    let name = body(&format!("{COMPUTE_LABEL}.wsj.local.krishiv.test"));
    let (status, _) = call(&router, Some("krishiv-router"), &id, &name).await?;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(wakes(&db, key).await?, 0);
    let (status, _) = call(&router, Some("krishiv-router"), &id, &name).await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(wakes(&db, key).await?, 1);
    assert_eq!(state(&db, key).await?.1.len(), 1);
    Ok(())
}

#[tokio::test]
async fn two_copies_inside_the_window_are_one_wake() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsk").await?;
    let causes = Arc::new(Causes::default());
    let a = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let b = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let id = key.compute_id.to_string();
    let name = format!("{COMPUTE_LABEL}.wsk.local.krishiv.test");
    for (router, source) in [(&a, "192.0.2.1"), (&b, "192.0.2.2")] {
        let (status, answer) =
            call(router, Some("krishiv-router"), &id, &from(&name, source)).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    }
    assert_eq!(wakes(&db, key).await?, 1);
    let (desired, records) = state(&db, key).await?;
    assert_eq!(desired, "queued");
    assert_eq!(records.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_cause_lifted_after_a_refusal_starts_through_another_copy_counted_and_recorded()
-> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsl").await?;
    let causes = Arc::new(Causes::default());
    causes.plan.store(true, Ordering::SeqCst);
    let a = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let b = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let id = key.compute_id.to_string();
    let name = body(&format!("{COMPUTE_LABEL}.wsl.local.krishiv.test"));
    assert_eq!(
        call(&a, Some("krishiv-router"), &id, &name).await?.0,
        StatusCode::CONFLICT
    );
    causes.plan.store(false, Ordering::SeqCst);
    let (status, answer) = call(&b, Some("krishiv-router"), &id, &name).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    assert_eq!(wakes(&db, key).await?, 2);
    let (desired, records) = state(&db, key).await?;
    assert_eq!(desired, "queued");
    let outcomes: Vec<&str> = records.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(outcomes, ["failed", "allowed"]);
    Ok(())
}

#[tokio::test]
async fn a_refusal_inside_the_window_of_a_start_is_counted_and_recorded() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsq").await?;
    let causes = Arc::new(Causes::default());
    let a = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let b = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let id = key.compute_id.to_string();
    let name = body(&format!("{COMPUTE_LABEL}.wsq.local.krishiv.test"));
    let (status, answer) = call(&a, Some("krishiv-router"), &id, &name).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    // A cause begins inside the 30 s of copy A's start: copy B's refusal is not that wake.
    causes.plan.store(true, Ordering::SeqCst);
    let (status, answer) = call(&b, Some("krishiv-router"), &id, &name).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(wakes(&db, key).await?, 2);
    let (_, records) = state(&db, key).await?;
    let outcomes: Vec<&str> = records.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(outcomes, ["allowed", "failed"]);
    // Guard 2 bounds the refused calls: the third from the source is counted, the fourth is limited.
    assert_eq!(
        call(&b, Some("krishiv-router"), &id, &name).await?.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(&b, Some("krishiv-router"), &id, &name).await?.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(wakes(&db, key).await?, 3);
    Ok(())
}

#[tokio::test]
async fn the_cloud_form_names_the_organizations_host_label() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsm").await?;
    let mut tx = db.store.organization(key.org_id).await?;
    sqlx::query("UPDATE organizations SET host_label = 'acme' WHERE id = $1")
        .bind(key.org_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let causes = Arc::new(Causes::default());
    let router = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let id = key.compute_id.to_string();
    let open_form = body(&format!("{COMPUTE_LABEL}.wsm.local.krishiv.test"));
    assert_eq!(
        call(&router, Some("krishiv-router"), &id, &open_form)
            .await?
            .0,
        StatusCode::NOT_FOUND
    );
    let cloud = body(&format!("{COMPUTE_LABEL}.acme.c1.krishiv.cloud"));
    let (status, answer) = call(&router, Some("krishiv-router"), &id, &cloud).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    Ok(())
}

#[tokio::test]
async fn no_claim_row_or_an_overlong_field_counts_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsn").await?;
    let causes = Arc::new(Causes::default());
    let router = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let id = key.compute_id.to_string();
    let name = format!("{COMPUTE_LABEL}.wsn.local.krishiv.test");
    let long_router =
        json!({"name": name, "source_addr": "192.0.2.7", "router_id": "r".repeat(129)});
    assert_eq!(
        call(&router, Some("krishiv-router"), &id, &long_router)
            .await?
            .0,
        StatusCode::BAD_REQUEST
    );
    let long_name = body(&format!("{name}.{}", "a".repeat(250)));
    assert_eq!(
        call(&router, Some("krishiv-router"), &id, &long_name)
            .await?
            .0,
        StatusCode::BAD_REQUEST
    );
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query("DELETE FROM compute_claims WHERE compute_id = $1")
        .bind(key.compute_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(
        call(&router, Some("krishiv-router"), &id, &body(&name))
            .await?
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(wakes(&db, key).await?, 0);
    assert!(state(&db, key).await?.1.is_empty());
    Ok(())
}

#[tokio::test]
async fn housekeeping_removes_wakes_past_the_hour_and_a_deleted_compute_takes_its_rows()
-> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wso").await?;
    let other = compute(&db, "wsp").await?;
    add_wakes(&db, key, 2, "192.0.2.1", "2 hours").await?;
    add_wakes(&db, key, 1, "192.0.2.1", "5 minutes").await?;
    add_wakes(&db, other, 2, "192.0.2.1", "90 minutes").await?;
    let work = wake_route::wakes_work();
    assert_eq!(work.len(), 1);
    let work = &work[0];
    assert_eq!(work.name(), "computes.wakes");
    assert_eq!(work.period(), wake_route::HOUSEKEEPING_PERIOD);
    let now = jiff::Timestamp::now();
    let mut steps = 0;
    loop {
        let mut tx = db.store.cross_organization().await?;
        let step = work.run(&mut tx, now).await?;
        tx.commit().await?;
        steps += 1;
        if step == Step::Done {
            break;
        }
        assert!(steps < 10, "housekeeping does not end");
    }
    assert_eq!(wakes(&db, key).await?, 1);
    assert_eq!(wakes(&db, other).await?, 0);

    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query("DELETE FROM computes WHERE id = $1")
        .bind(key.compute_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(wakes(&db, key).await?, 0);
    Ok(())
}

/// Queues the starts of two more computes of the workspace of `key`.
async fn fill_workspace(admin: &mut sqlx::PgConnection, key: ComputeKey) -> TestResult {
    sqlx::query(
        "WITH others AS ( \
             INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
                                   backend, spark_version, owner_principal, created_by, desired_state) \
             SELECT c.org_id, c.workspace_id, gen_random_uuid(), 'o' || n, 'o' || n, \
                    repeat('a', 24) || chr(97 + n % 26) || chr(97 + n / 26), c.kind, c.size, \
                    c.profile, c.backend, c.spark_version, c.owner_principal, c.created_by, 'stopped' \
             FROM computes c, generate_series(1, 2) n WHERE c.id = $1 \
             RETURNING org_id, workspace_id, id) \
         INSERT INTO compute_start_queue (org_id, workspace_id, compute_id, class, deadline, org_served, \
                                          workspace_served, queued_at) \
         SELECT org_id, workspace_id, id, 2, now() + interval '1 hour', 0, 0, now() FROM others",
    )
    .bind(key.compute_id)
    .execute(admin)
    .await?;
    Ok(())
}

/// The start queue's bound for one workspace is the install's answer: no wake is counted, none is recorded, and the
/// next call is taken as soon as there is room.
#[tokio::test]
async fn a_full_start_queue_answers_429_and_is_not_counted_or_remembered() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsq").await?;
    let mut admin = db.connect_admin().await?;
    fill_workspace(&mut admin, key).await?;
    let mut api = wake_api(db.store.clone(), Arc::new(Causes::default()) as _);
    api.admission.queue_max_per_workspace = 2;
    let metrics = Arc::clone(&api.metrics);
    let router = router(api)?;
    let id = key.compute_id.to_string();
    let name = body(&format!("{COMPUTE_LABEL}.wsq.local.krishiv.test"));
    // One more than guard 2 takes from one source: the install's refusals are not among them.
    for _ in 0..4 {
        let (status, answer) = call(&router, Some("krishiv-router"), &id, &name).await?;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{answer}");
        assert!(
            answer
                .to_string()
                .contains("KRISHIV_COMPUTE_START_QUEUE_FULL"),
            "{answer}"
        );
    }
    assert_eq!(wakes(&db, key).await?, 0);
    let (desired, records) = state(&db, key).await?;
    assert_eq!((desired.as_str(), records.len()), ("stopped", 0));
    assert!(metrics.render().contains(
        "krishiv_platform_admission_refused_total{class=\"interactive\",reason=\"over_share\"} 4\n"
    ));

    sqlx::query("DELETE FROM compute_start_queue")
        .execute(&mut admin)
        .await?;
    let (status, answer) = call(&router, Some("krishiv-router"), &id, &name).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    assert_eq!(wakes(&db, key).await?, 1);
    Ok(())
}

/// The memory of a wake's answer holds only while its start does: one that lost its place is queued again.
#[tokio::test]
async fn a_wake_right_after_its_start_was_displaced_is_queued_again() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsd").await?;
    let causes = Arc::new(Causes::default());
    let router = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let id = key.compute_id.to_string();
    let name = body(&format!("{COMPUTE_LABEL}.wsd.local.krishiv.test"));
    let mut admin = db.connect_admin().await?;
    for (state, turn) in [("queued", 1_i64), ("displaced", 2)] {
        sqlx::query("UPDATE compute_start_queue SET state = $2 WHERE compute_id = $1")
            .bind(key.compute_id)
            .bind(state)
            .execute(&mut admin)
            .await?;
        let (status, answer) = call(&router, Some("krishiv-router"), &id, &name).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
        let entry: (String, i64) =
            sqlx::query_as("SELECT state, turn FROM compute_start_queue WHERE compute_id = $1")
                .bind(key.compute_id)
                .fetch_one(&mut admin)
                .await?;
        assert_eq!(entry, ("queued".to_owned(), turn));
    }
    assert_eq!(wakes(&db, key).await?, 1, "the same wake");
    assert_eq!(causes.asked.load(Ordering::SeqCst), 2);

    // A compute that runs answers from the memory.
    sqlx::query("UPDATE computes SET desired_state = 'running' WHERE id = $1")
        .bind(key.compute_id)
        .execute(&mut admin)
        .await?;
    let (status, answer) = call(&router, Some("krishiv-router"), &id, &name).await?;
    assert_eq!(
        (status, answer),
        (StatusCode::ACCEPTED, json!({"state": "starting"}))
    );
    assert_eq!(causes.asked.load(Ordering::SeqCst), 2);
    Ok(())
}

/// Displaced, and its share has no room for it now: the wake says so, and the dead entry stays for its pass.
#[tokio::test]
async fn a_wake_of_a_displaced_start_is_refused_when_its_share_is_full() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wso").await?;
    let mut api = wake_api(db.store.clone(), Arc::new(Causes::default()) as _);
    api.admission.queue_max_per_workspace = 2;
    let router = router(api)?;
    let id = key.compute_id.to_string();
    let name = body(&format!("{COMPUTE_LABEL}.wso.local.krishiv.test"));
    let (status, answer) = call(&router, Some("krishiv-router"), &id, &name).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    let mut admin = db.connect_admin().await?;
    sqlx::query("UPDATE compute_start_queue SET state = 'displaced'")
        .execute(&mut admin)
        .await?;
    fill_workspace(&mut admin, key).await?;
    let (status, answer) = call(&router, Some("krishiv-router"), &id, &name).await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{answer}");
    assert_eq!(
        answer["error"]["details"]["reason"], "over_share",
        "{answer}"
    );
    let entry: (String, i64) =
        sqlx::query_as("SELECT state, turn FROM compute_start_queue WHERE compute_id = $1")
            .bind(key.compute_id)
            .fetch_one(&mut admin)
            .await?;
    assert_eq!(entry, ("displaced".to_owned(), 1));
    Ok(())
}

/// Connections, a person's `:start` and a statement for one compute, at once: one place in the queue.
#[tokio::test]
async fn wakes_a_start_and_a_statement_at_once_make_one_entry() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsm").await?;
    let causes = Arc::new(Causes::default());
    let router = router(wake_api(db.store.clone(), Arc::clone(&causes) as _))?;
    let id = key.compute_id.to_string();
    let name = body(&format!("{COMPUTE_LABEL}.wsm.local.krishiv.test"));
    let calls: Vec<_> = (0..10)
        .map(|_| {
            let (router, id, name) = (router.clone(), id.clone(), name.clone());
            tokio::spawn(async move {
                call(&router, Some("krishiv-router"), &id, &name)
                    .await
                    .map_err(|e| e.to_string())
            })
        })
        .collect();
    let outside = causes.outside(&key).await.map_err(|e| e.to_string())?;
    let settings = Admission::default();
    let ask = |asked| start::ask_start(&db.store, &key, asked, &outside, &settings);
    let (person, statement) = tokio::join!(ask(AskedStart::Start), ask(AskedStart::Statement));
    person?;
    statement?;
    for c in calls {
        let (status, answer) = c.await??;
        assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    }
    let mut admin = db.connect_admin().await?;
    let turns: Vec<i64> = sqlx::query_scalar("SELECT turn FROM compute_start_queue")
        .fetch_all(&mut admin)
        .await?;
    assert_eq!(turns, [1]);
    Ok(())
}

/// The router's hold (100 s) is longer than the window, so a client in a long queue comes back after it: to its own
/// place, waiting or parked, which guard 2 does not count and which has its record already.
#[tokio::test]
async fn a_wake_that_comes_back_to_its_place_in_the_queue_is_the_same_wake() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsp").await?;
    let id = key.compute_id.to_string();
    let name = body(&format!("{COMPUTE_LABEL}.wsp.local.krishiv.test"));
    let mut admin = db.connect_admin().await?;
    // Another copy each time: nothing is remembered.
    let copy = || router(wake_api(db.store.clone(), Arc::new(Causes::default()) as _));
    let (status, _) = call(&copy()?, Some("krishiv-router"), &id, &name).await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    add_wakes(&db, key, 2, "192.0.2.7", "2 minutes").await?;
    sqlx::query("UPDATE compute_wakes SET at = now() - interval '2 minutes'")
        .execute(&mut admin)
        .await?;
    for place in [
        "UPDATE compute_start_queue SET deadline = now() + interval '10 seconds'",
        "UPDATE compute_start_queue SET deadline = now() - interval '1 second', \
             parked_until = now() + interval '20 seconds'",
    ] {
        sqlx::query(place).execute(&mut admin).await?;
        let (status, answer) = call(&copy()?, Some("krishiv-router"), &id, &name).await?;
        assert_eq!(
            (status, answer),
            (StatusCode::ACCEPTED, json!({"state": "queued"}))
        );
        assert_eq!(wakes(&db, key).await?, 3);
        assert_eq!(state(&db, key).await?.1.len(), 1);
        let (turn, waits): (i64, bool) = sqlx::query_as(
            "SELECT turn, deadline > now() + interval '30 seconds' FROM compute_start_queue",
        )
        .fetch_one(&mut admin)
        .await?;
        assert_eq!((turn, waits), (1, true), "its place, with a new deadline");
    }
    // Its grace over, the place is gone: a new wake, which is one too many.
    sqlx::query(
        "UPDATE compute_start_queue SET deadline = now() - interval '2 seconds', \
             parked_until = now() - interval '1 second'",
    )
    .execute(&mut admin)
    .await?;
    let (status, answer) = call(&copy()?, Some("krishiv-router"), &id, &name).await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{answer}");
    Ok(())
}

/// A person's stop takes the start at once, its entry goes with the compute's next pass: a remembered wake does not
/// call it queued meanwhile.
#[tokio::test]
async fn a_remembered_wake_of_a_compute_stopped_since_is_refused() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wss").await?;
    let router = router(wake_api(db.store.clone(), Arc::new(Causes::default()) as _))?;
    let id = key.compute_id.to_string();
    let name = body(&format!("{COMPUTE_LABEL}.wss.local.krishiv.test"));
    let (status, _) = call(&router, Some("krishiv-router"), &id, &name).await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    let outside = Causes::default()
        .outside(&key)
        .await
        .map_err(|e| e.to_string())?;
    start::ask_stop(&db.store, &key, &outside).await?;
    let (status, answer) = call(&router, Some("krishiv-router"), &id, &name).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    Ok(())
}

#[tokio::test]
async fn guard_2_counts_an_ipv6_slash_64_as_one_source() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "wsn").await?;
    let causes = Arc::new(Causes::default());
    let mut api = wake_api(db.store.clone(), Arc::clone(&causes) as _);
    api.window = Duration::ZERO;
    let router = router(api)?;
    let id = key.compute_id.to_string();
    let name = format!("{COMPUTE_LABEL}.wsn.local.krishiv.test");
    for (source, expected) in [
        ("2001:db8:0:1::1", StatusCode::ACCEPTED),
        ("2001:db8:0:1::2", StatusCode::ACCEPTED),
        ("2001:db8:0:1:ffff::3", StatusCode::ACCEPTED),
        // A fourth address of the same /64 is the same source; the next /64 is another.
        ("2001:db8:0:1::4", StatusCode::TOO_MANY_REQUESTS),
        ("2001:db8:0:2::1", StatusCode::ACCEPTED),
    ] {
        // A queued start answers without counting a wake, so its place goes first.
        lose_place(&db).await?;
        let (status, answer) =
            call(&router, Some("krishiv-router"), &id, &from(&name, source)).await?;
        assert_eq!(status, expected, "{source}: {answer}");
    }
    Ok(())
}
