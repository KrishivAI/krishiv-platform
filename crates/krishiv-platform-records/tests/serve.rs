// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Records ingest, served: `POST /internal/compute/v1/records:ingest` on the compute-internal router with a test
//! proof of the caller, and the one-machine collector's in-process post, both on the migrated schema.

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use jiff::Timestamp;
use krishiv_platform_api::internal::{InternalAuth, InternalCaller, TokenCaller, TokenKind};
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, RouteTable};
use krishiv_platform_collector::reader::{Line, Position};
use krishiv_platform_collector::run::{IngestBatch, Post, PostError};
use krishiv_platform_records::ingest::{INGEST, ingest_entries};
use krishiv_platform_records::serve::{InProcess, IngestCounters, IngestService, mount_ingest};
use krishiv_platform_records::write::Member;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::ApiError;
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Fixture {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    compute: Uuid,
    member: Uuid,
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws, compute, member) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'o')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', 'o', 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(compute)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, accepts_new, \
                                      address) \
         VALUES ($1, $2, $3, $4, 'small', 'running', 'start', true, '127.0.0.1:15003')",
    )
    .bind(org)
    .bind(ws)
    .bind(member)
    .bind(compute)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Fixture {
        db,
        org,
        ws,
        compute,
        member,
    })
}

/// Proves the one caller it holds, whatever the request.
#[derive(Debug)]
struct Always(InternalCaller);

impl InternalAuth for Always {
    fn caller(&self, _request: &Request) -> Result<InternalCaller, ApiError> {
        Ok(self.0.clone())
    }
}

fn token(f: &Fixture, kind: TokenKind, holder: Uuid) -> InternalCaller {
    InternalCaller::Token(TokenCaller {
        kind,
        holder_id: holder,
        workspace_id: f.ws,
        org_id: f.org,
        workload: None,
        person_id: None,
        statement: None,
    })
}

fn router(service: &IngestService, caller: InternalCaller) -> Result<Router, Box<dyn Error>> {
    let mut entries = vec![&krishiv_platform_api::VERSION];
    entries.extend(ingest_entries());
    let table = RouteTable::new(entries).map_err(|p| format!("{p:?}"))?;
    let auth: Arc<dyn InternalAuth> = Arc::new(Always(caller));
    let router = ApiRouter::internal(table, Listener::ComputeInternal, auth)?;
    Ok(mount_ingest(router, service)?.finish((), FrameConfig::default())?)
}

async fn call(router: &Router, body: &IngestBatch) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let request = Request::builder()
        .method("POST")
        .uri(INGEST.path)
        .header("content-type", "application/json")
        .header("authorization", "Bearer test")
        .body(Body::from(serde_json::to_vec(body)?))?;
    let response = router.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

fn submitted(compute: &str, seq: u64, ms: i64) -> String {
    format!(
        r#"{{"schema":"krishiv.event.v1","minor":1,"seq":{seq},"emitted_at_ms":{ms},"query":{{"query_id":"q1","session_id":"s1","principal":"p@x","delegated_by":null,"compute_id":"{compute}","trace_id":"t1","tags":{{}},"stage_id":null,"task_id":null,"attempt":null,"worker_id":null}},"kind":"submitted","statement_class":"query","text":"SELECT 1"}}"#
    )
}

fn batch(lines: &[String], final_batch: bool) -> IngestBatch {
    let records: Vec<Line> = lines
        .iter()
        .zip(1..)
        .map(|(text, line)| Line {
            generation: 1,
            line,
            text: text.clone(),
            lost_before: 0,
        })
        .collect();
    let through = Position {
        generation: 1,
        line: records.last().map_or(0, |l| l.line),
    };
    IngestBatch {
        records,
        through,
        final_batch,
        read_through: None,
        lost: None,
        buffer_full: false,
    }
}

fn now_ms() -> i64 {
    Timestamp::now().as_millisecond()
}

async fn live_member(f: &Fixture) -> Result<Option<String>, Box<dyn Error>> {
    let mut admin = f.db.connect_admin().await?;
    Ok(sqlx::query_scalar(
        "SELECT member_id FROM query_live WHERE org_id = $1 AND compute_id = $2 AND query_id = 'q1'",
    )
    .bind(f.org)
    .bind(f.compute.to_string())
    .fetch_optional(&mut admin)
    .await?)
}

fn service(f: &Fixture) -> IngestService {
    IngestService::new(f.db.store.clone(), Arc::new(IngestCounters::default()))
}

#[tokio::test]
async fn a_collector_posts_its_members_batch_and_a_replay_counts_as_duplicates() -> TestResult {
    let f = fixture().await?;
    let service = service(&f);
    let router = router(&service, token(&f, TokenKind::Collector, f.member))?;
    let body = batch(&[submitted(&f.compute.to_string(), 1, now_ms())], false);
    let (status, answer) = call(&router, &body).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["applied"], 1);
    assert_eq!(answer["duplicates"], 0);
    assert_eq!(live_member(&f).await?, Some(f.member.to_string()));
    let (status, answer) = call(&router, &body).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["applied"], 0);
    assert_eq!(answer["duplicates"], 1);
    let totals = service.counters().snapshot();
    assert_eq!(
        (
            totals.batches,
            totals.applied,
            totals.duplicates,
            totals.refused
        ),
        (2, 1, 1, 0)
    );
    Ok(())
}

#[tokio::test]
async fn a_record_of_another_compute_is_refused_and_nothing_is_written() -> TestResult {
    let f = fixture().await?;
    let service = service(&f);
    let router = router(&service, token(&f, TokenKind::Collector, f.member))?;
    let other = Uuid::new_v4().to_string();
    let (status, answer) = call(&router, &batch(&[submitted(&other, 1, now_ms())], false)).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["error"]["code"], "permission_denied");
    assert_eq!(live_member(&f).await?, None);
    assert_eq!(service.counters().snapshot().refused, 1);
    Ok(())
}

#[tokio::test]
async fn out_of_order_records_are_an_invalid_request() -> TestResult {
    let f = fixture().await?;
    let router = router(&service(&f), token(&f, TokenKind::Collector, f.member))?;
    let mut body = batch(&[submitted(&f.compute.to_string(), 1, now_ms())], false);
    body.through = Position {
        generation: 1,
        line: 0,
    };
    let (status, answer) = call(&router, &body).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["error"]["code"], "invalid_request");
    Ok(())
}

#[tokio::test]
async fn a_member_that_is_not_there_is_not_found_and_another_kind_is_refused() -> TestResult {
    let f = fixture().await?;
    let service = service(&f);
    let body = batch(&[submitted(&f.compute.to_string(), 1, now_ms())], false);
    let absent = router(&service, token(&f, TokenKind::Collector, Uuid::new_v4()))?;
    let (status, answer) = call(&absent, &body).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(answer["error"]["code"], "not_found");
    // A compute's own token holds the member too, but only the collector's posts records.
    let compute = router(&service, token(&f, TokenKind::Compute, f.member))?;
    let (status, answer) = call(&compute, &body).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(live_member(&f).await?, None);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_in_process_post_writes_and_refuses_for_good() -> TestResult {
    let f = fixture().await?;
    let member = Member {
        org_id: f.org,
        workspace_id: f.ws,
        compute_id: f.compute.to_string(),
        member_id: f.member.to_string(),
    };
    let mut post = InProcess::new(service(&f), member, tokio::runtime::Handle::current());
    let good = batch(&[submitted(&f.compute.to_string(), 1, now_ms())], true);
    let other = Uuid::new_v4().to_string();
    let bad = batch(&[submitted(&other, 1, now_ms())], false);
    let (first, second) = tokio::task::spawn_blocking(move || {
        let first = post.post(&good);
        let second = post.post(&bad);
        (first, second)
    })
    .await?;
    first?;
    assert!(matches!(second, Err(PostError::Refused(_))), "{second:?}");
    assert_eq!(live_member(&f).await?, Some(f.member.to_string()));
    let mut admin = f.db.connect_admin().await?;
    let final_set: bool = sqlx::query_scalar(
        "SELECT final_at IS NOT NULL FROM ingest_positions WHERE member_id = $1",
    )
    .bind(f.member.to_string())
    .fetch_one(&mut admin)
    .await?;
    assert!(final_set);
    Ok(())
}

#[tokio::test]
async fn the_window_starts_at_the_oldest_partition() -> TestResult {
    let f = fixture().await?;
    let window = service(&f).window().await?;
    let oldest = window.oldest_kept.ok_or("no partition")?;
    // The migration makes today - 8 through today + 8 (by the database's clock).
    let span = window.today.since(oldest)?.get_days();
    assert!((7..=9).contains(&span), "{oldest} vs {}", window.today);
    Ok(())
}

/// The module's entries join the frame's in one route table, as `platformd` assembles it: every route once, ingest
/// on the compute-internal listener.
#[test]
fn module_entries_join_the_frame() -> Result<(), Box<dyn Error>> {
    let entries = krishiv_platform_records::entries();
    assert_eq!(entries.len(), 13);
    assert!(entries.iter().any(|e| std::ptr::eq(*e, &INGEST)));
    let mut all = krishiv_platform_api::frame_entries();
    all.extend(entries);
    RouteTable::new(all).map_err(|p| format!("{p:?}"))?;
    Ok(())
}
