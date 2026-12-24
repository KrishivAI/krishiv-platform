// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The router's records (RT-T3, `router.md` §6.2 and §7) over the program-internal router against a migrated
//! Postgres: only the router reaches the routes, a refusal becomes its audit record until a cap stops it, and a
//! count or a usage record sent twice is taken once.

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::internal::{InternalAuth, InternalCaller, Program, ProgramCaller};
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, RouteTable};
use krishiv_platform_computes::router_records::{self, BATCH, RouterRecords};
use krishiv_platform_store::queue::housekeeping::Step;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

/// An audit record as (outcome, reason, client address, object name, details).
type Record = (String, Option<String>, String, Option<String>, Value);

type TestResult = Result<(), Box<dyn Error>>;

const REFUSALS: &str = "/internal/v1/router-refusals";
const USAGE: &str = "/internal/v1/router-usage";
/// 2026-12-13 12:00:00 UTC, the start of a minute and an hour.
const NOON: i64 = 1_797_163_200;
const NAME: &str = "etl.ws.local.krishiv.test";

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

/// The routes at 30 s past [`NOON`].
fn router(db: &TestDb) -> Result<Router, Box<dyn Error>> {
    let api = RouterRecords {
        store: db.store.clone(),
        clock: Arc::new(ManualClock::at(Timestamp::from_second(NOON + 30)?)),
    };
    let table = RouteTable::new(router_records::entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::internal(table, Listener::ProgramInternal, Arc::new(ByName))?;
    Ok(router_records::mount(router)?.finish(api, FrameConfig::default())?)
}

/// An organization and its workspace, whose endpoint label is `label`.
async fn workspace(db: &TestDb, label: &str) -> Result<(Uuid, Uuid), Box<dyn Error>> {
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((org, ws))
}

async fn post(
    router: &Router,
    program: &str,
    path: &str,
    body: &Value,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .header("x-test-program", program)
        .body(Body::from(body.to_string()))?;
    let response = router.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

/// Sends `body` as the router and expects `taken`, `repeated` and `unknown_workspace`.
async fn taken(router: &Router, path: &str, body: &Value, expected: [u64; 3]) -> TestResult {
    let (status, answer) = post(router, "krishiv-router", path, body).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let [taken, repeated, unknown] = expected;
    assert_eq!(
        answer,
        json!({"taken": taken, "repeated": repeated, "unknown_workspace": unknown})
    );
    Ok(())
}

fn refusals(incarnation: u64, singles: &[Value], counts: &[Value]) -> Value {
    json!({"router_id": "router-a", "incarnation": incarnation, "singles": singles, "counts": counts})
}

fn single(ws: Uuid, address: &str) -> Value {
    json!({"workspace_id": ws, "source_addr": address, "name": NAME, "reason": "not_listed",
           "at_ms": (NOON + 29) * 1000})
}

fn count(ws: Uuid, minute: i64, address: Option<&str>, n: u64) -> Value {
    json!({"workspace_id": ws, "minute_start": minute, "source_addr": address, "name": NAME, "count": n})
}

/// The counter rows as (minute in seconds, address, count, rows written).
async fn counters(
    db: &TestDb,
    (org, ws): (Uuid, Uuid),
) -> Result<Vec<(i64, Option<String>, i64, i64)>, Box<dyn Error>> {
    let mut tx = db.store.workspace(org, ws).await?;
    let rows = sqlx::query_as(
        "SELECT extract(epoch FROM minute)::bigint, host(source_address), count, rows_written \
         FROM audit_denial_counts ORDER BY minute, source_address NULLS FIRST",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows)
}

/// How many rows of `table` the workspace has.
async fn rows(db: &TestDb, (org, ws): (Uuid, Uuid), table: &str) -> Result<i64, Box<dyn Error>> {
    let mut tx = db.store.workspace(org, ws).await?;
    let n = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(n)
}

#[tokio::test]
async fn a_single_is_recorded_until_its_cap_and_counted_after() -> TestResult {
    let db = TestDb::new().await?;
    let key = workspace(&db, "wsa").await?;
    let router = router(&db)?;
    // Twelve of one address, the mapped form among them, and one of another.
    let mut singles = vec![single(key.1, "192.0.2.7"); 11];
    singles.push(single(key.1, "::ffff:192.0.2.7"));
    singles.push(single(key.1, "2001:db8::1"));
    taken(&router, REFUSALS, &refusals(1, &singles, &[]), [13, 0, 0]).await?;

    assert_eq!(
        counters(&db, key).await?,
        [
            (NOON, None, 11, 11),
            (NOON, Some("192.0.2.7".to_owned()), 12, 10),
            (NOON, Some("2001:db8::1".to_owned()), 1, 1),
        ]
    );
    let mut tx = db.store.workspace(key.0, key.1).await?;
    let records: Vec<Record> = sqlx::query_as(
        "SELECT outcome, reason_class, host(client_ip), object_name, details FROM audit_records \
         WHERE action = 'network.connection.refused' ORDER BY client_ip",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(records.len(), 11);
    assert_eq!(
        records[0],
        (
            "denied".to_owned(),
            Some("not_listed".to_owned()),
            "192.0.2.7".to_owned(),
            Some(NAME.to_owned()),
            json!({"refused_at": "2026-12-13T12:00:29Z", "router_id": "router-a"}),
        )
    );
    Ok(())
}

#[tokio::test]
async fn a_count_sent_again_is_added_once_per_copy_and_start() -> TestResult {
    let db = TestDb::new().await?;
    let key = workspace(&db, "wsb").await?;
    let router = router(&db)?;
    let before = NOON - 60;
    let counts = [
        count(key.1, before, Some("192.0.2.7"), 5),
        count(key.1, before, None, 40),
    ];
    taken(&router, REFUSALS, &refusals(1, &[], &counts), [2, 0, 0]).await?;
    taken(&router, REFUSALS, &refusals(1, &[], &counts), [0, 2, 0]).await?;
    // The same copy started again counted other refusals.
    taken(&router, REFUSALS, &refusals(2, &[], &counts), [2, 0, 0]).await?;
    assert_eq!(
        counters(&db, key).await?,
        [
            (before, None, 80, 0),
            (before, Some("192.0.2.7".to_owned()), 10, 0)
        ]
    );
    assert_eq!(rows(&db, key, "audit_records").await?, 0);
    Ok(())
}

#[tokio::test]
async fn counts_of_minutes_to_come_are_added_together_in_the_current_one() -> TestResult {
    let db = TestDb::new().await?;
    let key = workspace(&db, "wsc").await?;
    let router = router(&db)?;
    // A router whose clock ran ahead: two later minutes meet in one row, and a repeat is still a repeat.
    let counts = [
        count(key.1, NOON + 86_400, None, 3),
        count(key.1, NOON + 86_460, None, 4),
        count(key.1, NOON, None, 1),
    ];
    taken(&router, REFUSALS, &refusals(1, &[], &counts), [3, 0, 0]).await?;
    taken(&router, REFUSALS, &refusals(1, &[], &counts), [0, 3, 0]).await?;
    assert_eq!(counters(&db, key).await?, [(NOON, None, 8, 0)]);
    Ok(())
}

#[tokio::test]
async fn an_unknown_workspace_holds_nothing_back_and_workspaces_stay_apart() -> TestResult {
    let db = TestDb::new().await?;
    let (one, two) = (workspace(&db, "wsd").await?, workspace(&db, "wse").await?);
    let router = router(&db)?;
    let nobody = Uuid::new_v4();
    let body = refusals(
        1,
        &[single(nobody, "192.0.2.7"), single(one.1, "192.0.2.7")],
        &[count(nobody, NOON, None, 9), count(two.1, NOON, None, 2)],
    );
    taken(&router, REFUSALS, &body, [2, 0, 2]).await?;
    assert_eq!(counters(&db, one).await?.len(), 2);
    assert_eq!(counters(&db, two).await?, [(NOON, None, 2, 0)]);

    let body = usage(&[record(nobody, 1), record(two.1, 2)]);
    taken(&router, USAGE, &body, [1, 0, 1]).await?;
    assert_eq!(rows(&db, one, "router_bytes").await?, 0);
    assert_eq!(rows(&db, two, "router_bytes").await?, 1);
    Ok(())
}

fn record(ws: Uuid, id: usize) -> Value {
    json!({"id": format!("{id:032x}"), "period_start": NOON - 3600, "copy_id": "router-a", "incarnation": 1,
           "workspace_id": ws, "compute_id": Uuid::from_u128(7), "path": "private_link", "bytes_in": 10,
           "bytes_out": 2_000, "connections": 3})
}

fn usage(records: &[Value]) -> Value {
    json!({"router_id": "router-a", "incarnation": 1, "records": records})
}

#[tokio::test]
async fn usage_is_stored_once_per_id_over_more_than_one_batch() -> TestResult {
    let db = TestDb::new().await?;
    let key = workspace(&db, "wsf").await?;
    let router = router(&db)?;
    let records: Vec<Value> = (0..=BATCH).map(|i| record(key.1, i)).collect();
    let all = records.len() as u64;
    // A first send that got half way, then the whole message twice.
    taken(&router, USAGE, &usage(&records[..10]), [10, 0, 0]).await?;
    taken(&router, USAGE, &usage(&records), [all - 10, 10, 0]).await?;
    taken(&router, USAGE, &usage(&records), [0, all, 0]).await?;

    let mut tx = db.store.workspace(key.0, key.1).await?;
    let found: (i64, i64, String, Uuid, String, i64, i64) = sqlx::query_as(
        "SELECT count(*), min(extract(epoch FROM period_start))::bigint, min(copy_id), min(compute_id::text)::uuid, \
                min(path), sum(bytes_out)::bigint, sum(connections)::bigint FROM router_bytes",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let n = i64::try_from(all)?;
    assert_eq!(
        found,
        (
            n,
            NOON - 3600,
            "router-a".to_owned(),
            Uuid::from_u128(7),
            "private_link".to_owned(),
            2_000 * n,
            3 * n
        )
    );
    Ok(())
}

#[tokio::test]
async fn another_program_or_a_malformed_message_writes_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let key = workspace(&db, "wsg").await?;
    let router = router(&db)?;
    let good = single(key.1, "192.0.2.7");
    let with = |of: &Value, field: &str, value: Value| {
        let mut v = of.clone();
        v[field] = value;
        v
    };
    let one = count(key.1, NOON, None, 1);
    let hour = record(key.1, 1);
    let too_big = json!(u64::MAX);
    let bad_single = |field, value| refusals(1, &[good.clone(), with(&good, field, value)], &[]);
    let bad_count =
        |field, value| refusals(1, std::slice::from_ref(&good), &[with(&one, field, value)]);
    let bad_hour = |field, value| usage(&[record(key.1, 2), with(&hour, field, value)]);
    let cases = [
        (
            REFUSALS,
            with(
                &refusals(1, std::slice::from_ref(&good), &[]),
                "router_id",
                json!(""),
            ),
        ),
        (
            REFUSALS,
            refusals(u64::MAX, std::slice::from_ref(&good), &[]),
        ),
        (REFUSALS, bad_single("name", json!("a".repeat(254)))),
        (REFUSALS, bad_single("reason", json!("a\u{0}"))),
        (REFUSALS, bad_single("at_ms", json!(i64::MAX))),
        (REFUSALS, bad_count("count", json!(0))),
        (REFUSALS, bad_count("count", too_big.clone())),
        (REFUSALS, bad_count("name", json!(""))),
        (REFUSALS, bad_count("minute_start", json!(NOON + 1))),
        (
            REFUSALS,
            bad_count("minute_start", json!(i64::MAX / 60 * 60)),
        ),
        (
            USAGE,
            with(
                &usage(std::slice::from_ref(&hour)),
                "router_id",
                json!("r".repeat(129)),
            ),
        ),
        (USAGE, bad_hour("id", json!("A".repeat(32)))),
        (USAGE, bad_hour("id", json!("a".repeat(31)))),
        (USAGE, bad_hour("copy_id", json!(""))),
        (USAGE, bad_hour("period_start", json!(NOON + 60))),
        (USAGE, bad_hour("bytes_out", too_big)),
    ];
    for (path, body) in &cases {
        let (status, answer) = post(&router, "krishiv-router", path, body).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
    }
    for (path, body) in [
        (REFUSALS, refusals(1, &[good], &[one])),
        (USAGE, usage(&[hour])),
    ] {
        let (status, _) = post(&router, "platformd", path, &body).await?;
        assert!(status.is_client_error(), "{status}");
    }
    assert!(counters(&db, key).await?.is_empty());
    assert_eq!(rows(&db, key, "router_bytes").await?, 0);
    assert_eq!(rows(&db, key, "router_count_receipts").await?, 0);
    Ok(())
}

#[tokio::test]
async fn housekeeping_removes_receipts_past_the_hour() -> TestResult {
    let db = TestDb::new().await?;
    let (one, two) = (workspace(&db, "wsh").await?, workspace(&db, "wsi").await?);
    let router = router(&db)?;
    let counts = [count(one.1, NOON, None, 1), count(two.1, NOON, None, 1)];
    taken(&router, REFUSALS, &refusals(1, &[], &counts), [2, 0, 0]).await?;
    let work = router_records::receipts_work();
    assert_eq!(work.len(), 1);
    let work = &work[0];
    assert_eq!(work.name(), "computes.router_receipts");
    assert_eq!(work.period(), router_records::HOUSEKEEPING_PERIOD);
    for (after, left) in [(59, 1), (61, 0)] {
        let now = Timestamp::now() + SignedDuration::from_mins(after);
        for step in 0.. {
            assert!(step < 10, "housekeeping does not end");
            let mut tx = db.store.cross_organization().await?;
            let done = work.run(&mut tx, now).await? == Step::Done;
            tx.commit().await?;
            if done {
                break;
            }
        }
        assert_eq!(rows(&db, one, "router_count_receipts").await?, left);
        assert_eq!(rows(&db, two, "router_count_receipts").await?, left);
    }
    Ok(())
}
