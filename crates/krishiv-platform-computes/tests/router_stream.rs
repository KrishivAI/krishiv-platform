// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The router table's stream on a real Postgres, through the program-internal router.

use std::collections::BTreeSet;
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use http_body_util::BodyExt;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::internal::{InternalAuth, InternalCaller, Program, ProgramCaller};
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, RouteTable};
use krishiv_platform_computes::router_stream::{
    ChangesRemoval, MAX_STREAMS, ROUTER_TABLE, Relay, router_table as handler,
};
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::ApiError;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Two lines of `crates/krishiv-router/src/fixtures/stream.ndjson` (RT-T1), the shape both sides are tested on.
const FIXTURE_SNAPSHOT: &str = r#"{"version":10,"rows":[{"name":"fs.ws1.local.krishiv.test","org_id":"org1","workspace_id":"ws1","compute_id":"cmp1","state":"running","start_refusal":null,"wake":"on_connect","targets":[{"member_id":"mem1","address":"10.0.0.7","port":15002,"weight":0,"accepts_new":true,"proxy_protocol":false}],"allowlist_ref":null,"version":10}]}"#;
const FIXTURE_REMOVE: &str = r#"{"op":"remove","version":14,"name":"x.ws2.local.krishiv.test"}"#;

#[derive(Debug)]
struct Is(Program);

impl InternalAuth for Is {
    fn caller(&self, _request: &Request) -> Result<InternalCaller, ApiError> {
        Ok(InternalCaller::Program(ProgramCaller {
            program: self.0,
            role: "router".to_owned(),
            install_id: Uuid::nil(),
        }))
    }
}

fn app(relay: &Arc<Relay>, program: Program) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(vec![&ROUTER_TABLE]).map_err(|p| format!("{p:?}"))?;
    Ok(
        ApiRouter::internal(table, Listener::ProgramInternal, Arc::new(Is(program)))?
            .mount(&ROUTER_TABLE, handler)?
            .finish(Arc::clone(relay), FrameConfig::default())?,
    )
}

/// An open stream and the bytes not yet read as lines.
struct Stream {
    body: Body,
    rest: Vec<u8>,
}

impl Stream {
    async fn open(app: Router) -> Result<Self, Box<dyn Error>> {
        let request = Request::get("/internal/v1/router-table?since=7").body(Body::empty())?;
        let response = app.oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get("content-type").map(|v| v.as_bytes()),
            Some(b"application/x-ndjson".as_slice())
        );
        Ok(Self {
            body: response.into_body(),
            rest: Vec::new(),
        })
    }

    /// The next line; `None` at the stream's end. A line is due within the heartbeat's 5 s.
    async fn line(&mut self) -> Result<Option<Value>, Box<dyn Error>> {
        loop {
            if let Some(at) = self.rest.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.rest.drain(..=at).collect();
                return Ok(Some(serde_json::from_slice(&line)?));
            }
            match tokio::time::timeout(Duration::from_secs(20), self.body.frame()).await? {
                None => return Ok(None),
                Some(frame) => {
                    if let Ok(data) = frame?.into_data() {
                        self.rest.extend_from_slice(&data);
                    }
                }
            }
        }
    }

    /// The next line that is no heartbeat.
    async fn change(&mut self) -> Result<Option<Value>, Box<dyn Error>> {
        loop {
            match self.line().await? {
                Some(l) if l["op"] == "heartbeat" => {}
                other => return Ok(other),
            }
        }
    }
}

/// A workspace with its own label; `(org, workspace, compute)`.
async fn compute(db: &TestDb) -> Result<(Uuid, Uuid, Uuid), Box<dyn Error>> {
    let (org, ws, id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let label = format!("w{}", ws.simple());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((org, ws, id))
}

async fn publish(
    db: &TestDb,
    (org_id, workspace_id, compute_id): (Uuid, Uuid, Uuid),
    sql: Option<&'static str>,
) -> TestResult {
    let mut tx = db.store.workspace(org_id, workspace_id).await?;
    if let Some(sql) = sql {
        sqlx::query(sql).bind(compute_id).execute(&mut *tx).await?;
    }
    krishiv_platform_computes::router_table::publish(
        &mut tx,
        &krishiv_platform_computes::claims::ComputeKey {
            org_id,
            workspace_id,
            compute_id,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

const RUN: &str = "UPDATE computes SET desired_state = 'running' WHERE id = $1";

fn keys(v: &Value) -> BTreeSet<String> {
    v.as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn a_stream_is_a_snapshot_a_heartbeat_then_each_change_with_the_next_version() -> TestResult {
    let db = TestDb::new().await?;
    // Two organizations: the router reads every one's rows.
    let (a, b) = (compute(&db).await?, compute(&db).await?);
    publish(&db, a, None).await?;
    publish(&db, b, None).await?;
    let relay = Arc::new(Relay::start(db.store.clone(), "krishiv.test").await?);
    let mut s = Stream::open(app(&relay, Program::Router)?).await?;

    let first = s.line().await?.ok_or("snapshot")?;
    let fixture: Value = serde_json::from_str(FIXTURE_SNAPSHOT)?;
    assert_eq!(keys(&first), keys(&fixture));
    assert_eq!(first["version"], 6);
    let rows = first["rows"].as_array().ok_or("rows")?;
    assert_eq!(rows.len(), 6);
    for r in rows {
        assert_eq!(keys(r), keys(&fixture["rows"][0]));
        let name = r["name"].as_str().ok_or("name")?;
        assert!(name.ends_with(".local.krishiv.test"), "{name}");
    }
    assert_eq!(
        s.line().await?,
        Some(json!({ "op": "heartbeat", "version": 6 })),
        "the router settles on the first heartbeat"
    );

    publish(&db, a, Some(RUN)).await?;
    for v in [7, 8, 9] {
        let put = s.change().await?.ok_or("put")?;
        assert_eq!(
            (put["op"].as_str(), put["version"].as_i64()),
            (Some("put"), Some(v))
        );
        assert_eq!(put["row"]["state"], "starting");
        assert_eq!(put["row"]["version"], v);
    }
    let delete = "UPDATE computes SET deleted_at = now(), desired_state = 'stopped', \
                  start_refusal = 'deleted' WHERE id = $1";
    publish(&db, a, Some(delete)).await?;
    let remove = s.change().await?.ok_or("remove")?;
    assert_eq!(keys(&remove), keys(&serde_json::from_str(FIXTURE_REMOVE)?));
    assert_eq!(
        (remove["op"].as_str(), remove["version"].as_i64()),
        (Some("remove"), Some(10))
    );
    assert!(
        remove["name"]
            .as_str()
            .is_some_and(|n| n.ends_with(".local.krishiv.test"))
    );
    for v in [11, 12] {
        assert_eq!(s.change().await?.ok_or("remove")?["version"], v);
    }
    // A quiet stream goes on with heartbeats at the table's version.
    assert_eq!(
        s.line().await?,
        Some(json!({ "op": "heartbeat", "version": 12 }))
    );
    Ok(())
}

#[tokio::test]
async fn only_the_router_reads_it_and_closing_ends_it() -> TestResult {
    let db = TestDb::new().await?;
    let relay = Arc::new(Relay::start(db.store.clone(), "krishiv.test").await?);
    for other in Program::ALL
        .iter()
        .copied()
        .filter(|p| *p != Program::Router)
    {
        let request = Request::get("/internal/v1/router-table").body(Body::empty())?;
        let response = app(&relay, other)?.oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{other}");
    }
    let mut s = Stream::open(app(&relay, Program::Router)?).await?;
    assert_eq!(
        s.line().await?,
        Some(json!({ "version": 0, "rows": [] })),
        "an empty table"
    );
    relay.close();
    while s.line().await?.is_some() {}
    Ok(())
}

#[tokio::test]
async fn a_gap_ends_the_stream_and_the_next_connection_starts_over() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db).await?;
    publish(&db, key, None).await?;
    let relay = Arc::new(Relay::start(db.store.clone(), "krishiv.test").await?);
    let mut s = Stream::open(app(&relay, Program::Router)?).await?;
    assert_eq!(s.line().await?.ok_or("snapshot")?["version"], 3);
    // The change and the removal of its log commit together: the stream can only see the gap.
    let mut tx = db.store.workspace(key.0, key.1).await?;
    sqlx::query(RUN).bind(key.2).execute(&mut *tx).await?;
    let k = krishiv_platform_computes::claims::ComputeKey {
        org_id: key.0,
        workspace_id: key.1,
        compute_id: key.2,
    };
    krishiv_platform_computes::router_table::publish(&mut tx, &k).await?;
    sqlx::query("DELETE FROM router_changes WHERE version > 3")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(s.change().await?, None, "ended, never a line out of order");

    let mut s = Stream::open(app(&relay, Program::Router)?).await?;
    let again = s.line().await?.ok_or("snapshot")?;
    assert_eq!(again["version"], 6);
    assert_eq!(again["rows"][0]["state"], "starting");
    Ok(())
}

#[tokio::test]
async fn a_domain_is_lower_case_labels() -> TestResult {
    let db = TestDb::new().await?;
    for bad in [
        "",
        ".krishiv.test",
        "krishiv.",
        "Krishiv.test",
        "a b",
        "-a.test",
    ] {
        assert!(
            Relay::start(db.store.clone(), bad).await.is_err(),
            "{bad:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn changes_past_their_hour_are_removed_one_workspace_a_step() -> TestResult {
    let db = TestDb::new().await?;
    let (a, b) = (compute(&db).await?, compute(&db).await?);
    publish(&db, a, None).await?;
    publish(&db, b, None).await?;
    let run = async |now: Timestamp| -> Result<Step, Box<dyn Error>> {
        let mut tx = db.store.cross_organization().await?;
        let step = ChangesRemoval.run(&mut tx, now).await?;
        tx.commit().await?;
        Ok(step)
    };
    let count = async || -> Result<i64, Box<dyn Error>> {
        let mut tx = db.store.cross_organization().await?;
        let n = sqlx::query_scalar("SELECT count(*) FROM router_changes")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(n)
    };
    let now = Timestamp::now();
    assert_eq!(run(now).await?, Step::Done);
    assert_eq!(count().await?, 6, "younger than an hour");
    let later = now.checked_add(SignedDuration::from_mins(90))?;
    assert_eq!(run(later).await?, Step::More);
    assert_eq!(count().await?, 3, "one workspace a step");
    assert_eq!(run(later).await?, Step::More);
    assert_eq!(run(later).await?, Step::Done);
    assert_eq!(count().await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_stream_past_the_cap_is_refused_until_one_ends() -> TestResult {
    let db = TestDb::new().await?;
    let relay = Arc::new(Relay::start(db.store.clone(), "krishiv.test").await?);
    let mut open = Vec::new();
    for _ in 0..MAX_STREAMS {
        open.push(Stream::open(app(&relay, Program::Router)?).await?);
    }
    let request = || Request::get("/internal/v1/router-table").body(Body::empty());
    let refused = app(&relay, Program::Router)?.oneshot(request()?).await?;
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);

    open.pop();
    // The dropped stream's task gives its place back when it next runs.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let answer = app(&relay, Program::Router)?.oneshot(request()?).await?;
        if answer.status() == StatusCode::OK {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{}",
            answer.status()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}
