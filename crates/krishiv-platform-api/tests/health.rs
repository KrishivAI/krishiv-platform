// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace's health over HTTP on a real Postgres (OP-1 piece 4; `KRISHIV_PLATFORM_TEST_DATABASE_URL`): parts
//! answer in their order and the page is the worst counted one; a part past 500 ms is `unavailable` with `timeout`
//! and a refused one with `error`, and the parts after them are still answered; no part is `unavailable`; the
//! answer is kept for each workspace; the refusals (no caller 401, a wrong id prefix 404).

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::health::{
    Health, HealthPart, HealthState, PartFuture, PartReport, health_entries, mount_health,
};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_store::TenantTx;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

async fn fixture() -> Result<(TestDb, Caller, Uuid), Box<dyn Error>> {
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
    Ok((db, caller, workspace))
}

struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static krishiv_platform_api::RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// What a fake part does.
enum Does {
    /// Answers `state` after one statement, and counts its reads.
    Answer(HealthState, Arc<AtomicI64>),
    /// Sleeps a second in the database.
    Sleep,
    /// Sends a statement the database refuses.
    Refused,
}

struct Fake(&'static str, Does);

impl HealthPart for Fake {
    fn name(&self) -> &'static str {
        self.0
    }

    fn read<'a>(&'a self, tx: &'a mut TenantTx, _org_id: Uuid) -> PartFuture<'a> {
        Box::pin(async move {
            match &self.1 {
                Does::Answer(state, reads) => {
                    let n: i64 = sqlx::query_scalar("SELECT 1::bigint")
                        .fetch_one(&mut **tx)
                        .await?;
                    let mut r = PartReport::new(self.0, *state);
                    r.counts
                        .insert("reads".to_owned(), reads.fetch_add(n, Ordering::SeqCst) + n);
                    Ok(r)
                }
                Does::Sleep => {
                    sqlx::query("SELECT pg_sleep(1)").execute(&mut **tx).await?;
                    Ok(PartReport::new(self.0, HealthState::Ok))
                }
                Does::Refused => {
                    sqlx::query("SELECT * FROM no_such_table")
                        .execute(&mut **tx)
                        .await?;
                    Ok(PartReport::new(self.0, HealthState::Ok))
                }
            }
        })
    }
}

fn build(caller: Option<Caller>, health: &Health) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(health_entries()).map_err(|p| format!("{p:?}"))?;
    let mut router = ApiRouter::new(table, Listener::Public).access(Arc::new(Allow));
    if let Some(c) = caller {
        router = router.authenticate(Extension(c));
    }
    Ok(mount_health(router, health)?.finish((), FrameConfig::default())?)
}

async fn get(app: &Router, uri: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty())?)
        .await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

fn uri(ws: Uuid) -> String {
    format!("/api/v1/w/{}/health", WorkspaceId::from_uuid(ws))
}

fn parts(body: &Value) -> Vec<(String, String, Option<String>)> {
    body["parts"]
        .as_array()
        .map(|ps| {
            ps.iter()
                .map(|p| {
                    (
                        p["part"].as_str().unwrap_or("").to_owned(),
                        p["state"].as_str().unwrap_or("").to_owned(),
                        p["reason"].as_str().map(str::to_owned),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn p(part: &str, state: &str, reason: Option<&str>) -> (String, String, Option<String>) {
    (part.to_owned(), state.to_owned(), reason.map(str::to_owned))
}

#[tokio::test]
async fn a_slow_or_refused_part_is_unavailable_and_the_rest_answer() -> TestResult {
    let (db, caller, ws) = fixture().await?;
    let reads = Arc::new(AtomicI64::new(0));
    let health = Health::new(db.store.clone())
        .keep_for(Duration::ZERO)
        .part(Arc::new(Fake(
            "first",
            Does::Answer(HealthState::Ok, Arc::clone(&reads)),
        )))
        .part(Arc::new(Fake("slow", Does::Sleep)))
        .part(Arc::new(Fake("broken", Does::Refused)))
        .part(Arc::new(Fake(
            "last",
            Does::Answer(HealthState::Attention, Arc::clone(&reads)),
        )));
    let app = build(Some(caller), &health)?;
    let (status, body) = get(&app, &uri(ws)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        parts(&body),
        vec![
            p("first", "ok", None),
            p("slow", "unavailable", Some("timeout")),
            p("broken", "unavailable", Some("error")),
            p("last", "attention", None),
        ]
    );
    assert_eq!(body["state"], "attention");
    assert!(body["checked_at"].is_string());
    // An unavailable part answers no counts: never a zero.
    assert_eq!(
        body["parts"][1],
        json!({"part": "slow", "state": "unavailable", "reason": "timeout"})
    );
    Ok(())
}

#[tokio::test]
async fn no_counted_part_leaves_the_page_unavailable() -> TestResult {
    let (db, caller, ws) = fixture().await?;
    let app = build(Some(caller), &Health::new(db.store.clone()))?;
    let (status, body) = get(&app, &uri(ws)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["state"].clone(), body["parts"].clone()),
        (json!("unavailable"), json!([]))
    );
    let health = Health::new(db.store.clone()).part(Arc::new(Fake("broken", Does::Refused)));
    let (_, body) = get(&build(Some(caller), &health)?, &uri(ws)).await?;
    assert_eq!(body["state"], "unavailable");
    Ok(())
}

#[tokio::test]
async fn the_answer_is_kept_for_each_workspace() -> TestResult {
    let (db, caller, ws) = fixture().await?;
    let reads = Arc::new(AtomicI64::new(0));
    let health = Health::new(db.store.clone()).part(Arc::new(Fake(
        "count",
        Does::Answer(HealthState::Ok, Arc::clone(&reads)),
    )));
    let app = build(Some(caller), &health)?;
    let (_, first) = get(&app, &uri(ws)).await?;
    let (_, second) = get(&app, &uri(ws)).await?;
    assert_eq!(first, second);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    // Another workspace is read on its own (no row needed: the part reads nothing of the workspace).
    let other = Uuid::new_v4();
    let (_, third) = get(&app, &uri(other)).await?;
    assert_ne!(third["parts"], first["parts"]);
    Ok(())
}

#[tokio::test]
async fn refusals() -> TestResult {
    let (db, caller, ws) = fixture().await?;
    let health = Health::new(db.store.clone());
    let (status, _) = get(&build(None, &health)?, &uri(ws)).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = get(
        &build(Some(caller), &health)?,
        "/api/v1/w/op_00000000000000000000000000/health",
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}
