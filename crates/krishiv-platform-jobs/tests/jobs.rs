// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The job routes over HTTP on a real Postgres: journey step 1 (create a SQL job on cron: the job, version 1 and its trigger
//! rows), read by id and by name, the list's order, cursor and `owner` filter, a change that makes version 2 and
//! replaces the trigger, `If-Match`, the hard delete, and the refusals (a bad definition with its pointer, a cycle,
//! a taken name, another run-as, a job someone else owns: absent to read, `403` to change for a reader).

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::openapi::{Surface, document_text};
use krishiv_platform_api::page::encode;
use krishiv_platform_api::placement::{
    ComputePlacement, HeldCompute, HeldFuture, PlaceFuture, PlacementRequest, ReleaseFuture,
};
use krishiv_platform_api::volumes::{
    FileHashes, NoVolumes, VolumeFuture, VolumeReader, WatchedVolume,
};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_jobs::OWNED_KINDS;
use krishiv_platform_jobs::backfill::{self, backfill_entries, mount_backfills};
use krishiv_platform_jobs::feed::FeedHold;
use krishiv_platform_jobs::fires::{fire_entries, mount_fires};
use krishiv_platform_jobs::jobs::{Jobs, job_entries, mount_jobs};
use krishiv_platform_jobs::loops::{Loops, Periods, Report};
use krishiv_platform_jobs::runs::{mount_runs, run_entries};
use krishiv_platform_jobs::trigger;
use krishiv_platform_store::outbox::Hold as _;
use krishiv_platform_store::outbox::relay::Relay;
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::owned;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{
    ApiError, ErrorCode, PersonId, PlatformId, RunId, VolumeId, WorkspaceId,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

struct Fixture {
    db: TestDb,
    metrics: Arc<Metrics>,
    org: Uuid,
    owner: Caller,
    other: Caller,
    workspace: Uuid,
    ws: String,
    rates: BTreeMap<String, u64>,
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let org = Uuid::new_v4();
    let workspace = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', 'w', 'local')",
    )
    .bind(org)
    .bind(workspace)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Fixture {
        db,
        metrics: Arc::new(Metrics::new()),
        org,
        owner: Caller {
            org_id: org,
            principal_id: Uuid::new_v4(),
        },
        other: Caller {
            org_id: org,
            principal_id: Uuid::new_v4(),
        },
        workspace,
        ws: WorkspaceId::from_uuid(workspace).to_string(),
        rates: BTreeMap::new(),
    })
}

/// Allows every request: which jobs a caller sees is the module's rule, under test here.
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

/// Holds the listed verbs on every workspace's jobs.
struct Holds(&'static [&'static str]);

impl HoldsCheck for Holds {
    fn holds<'a>(
        &'a self,
        _caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        let named_ws = params
            .iter()
            .any(|(k, v)| k == "ws" && v.starts_with("ws_"));
        let held = named_ws && resource_kind == "job" && self.0.contains(&verb);
        Box::pin(async move { Ok(held) })
    }
}

fn app(
    f: &Fixture,
    caller: &Caller,
    holds: &'static [&'static str],
) -> Result<Router, Box<dyn Error>> {
    app_with(f, caller, holds, None, Arc::new(NoVolumes))
}

/// [`app`], with the idempotency cache in front of the routes when `keys` is given.
fn app_with(
    f: &Fixture,
    caller: &Caller,
    holds: &'static [&'static str],
    keys: Option<Idempotency>,
    volumes: Arc<dyn VolumeReader>,
) -> Result<Router, Box<dyn Error>> {
    let mut entries = job_entries();
    entries.extend(run_entries());
    entries.extend(fire_entries());
    entries.extend(backfill_entries());
    let table = RouteTable::new(entries).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Allow))
        .authenticate(Extension(*caller))
        .denials(Denials::new(f.db.store.clone(), Arc::new(SystemClock)));
    let router = match keys {
        Some(keys) => router.idempotency(keys),
        None => router,
    };
    let jobs = Jobs::new(
        f.db.store.clone(),
        Arc::new(Holds(holds)),
        Arc::clone(&f.metrics),
    )
    .rates(f.rates.clone())
    .with_volumes(volumes);
    let router = mount_fires(mount_runs(mount_jobs(router, &jobs)?, &jobs)?, &jobs)?;
    let router = mount_backfills(router, &jobs)?;
    Ok(router.finish((), FrameConfig::default())?)
}

fn assert_one_cancelled(f: &Fixture) {
    let text = f.metrics.render();
    let want = "krishiv_platform_jobs_runs_total{state=\"cancelled\",trigger=\"manual\"} 1";
    assert!(text.lines().any(|l| l == want), "{text}");
    assert!(!text.contains("run_duration"), "{text}");
}

struct Answer {
    status: StatusCode,
    etag: Option<String>,
    body: Value,
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    if_match: Option<&str>,
) -> Result<Answer, Box<dyn Error>> {
    let headers: Vec<(&str, &str)> = if_match.map(|tag| ("if-match", tag)).into_iter().collect();
    send_with(app, method, uri, body, &headers).await
}

async fn send_with(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> Result<Answer, Box<dyn Error>> {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = match body {
        Some(b) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&b)?))?,
        None => request.body(Body::empty())?,
    };
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let etag = response
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok(Answer { status, etag, body })
}

fn sql_job(name: &str) -> Value {
    json!({
        "name": name,
        "definition": {
            "tasks": [
                {"key": "load", "kind": "sql", "statements": ["INSERT INTO t SELECT * FROM s"]},
                {"key": "check", "kind": "sql", "statements": ["SELECT count(*) FROM t"], "after": ["load"]}
            ],
            "triggers": [{"kind": "cron", "expression": "0 2 * * *", "time_zone": "Europe/Berlin"}],
            "parameters": {"day": "today"}
        }
    })
}

async fn count(f: &Fixture, table: &str) -> Result<i64, Box<dyn Error>> {
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    let text = format!("SELECT count(*) FROM {table}");
    let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(text))
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    Ok(n)
}

#[tokio::test]
async fn step_1_create_a_sql_job_on_cron() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let created = send(&app, "POST", &jobs, Some(sql_job("Nightly")), None).await?;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_str().unwrap_or_default().to_owned();
    assert!(id.starts_with("job_"), "{id}");
    assert_eq!(created.body["current_version"], 1);
    assert_eq!(created.body["version"], 1);
    assert_eq!(created.etag.as_deref(), Some("\"1\""));
    assert_eq!(created.body["paused"], false);
    let me = PersonId::from_uuid(f.owner.principal_id).to_string();
    assert_eq!(created.body["owner"]["id"], me.as_str());
    assert_eq!(created.body["run_as"]["id"], me.as_str());
    assert_eq!(created.body["definition"]["compute"], "auto");
    assert_eq!(
        created.body["definition"]["tasks"][1]["after"],
        json!(["load"])
    );
    assert_eq!(
        (
            count(&f, "jobs").await?,
            count(&f, "job_versions").await?,
            count(&f, "job_triggers").await?
        ),
        (1, 1, 1)
    );

    let by_id = send(&app, "GET", &format!("{jobs}/{id}"), None, None).await?;
    assert_eq!(by_id.status, StatusCode::OK);
    assert_eq!(by_id.body, created.body);
    assert_eq!(by_id.etag.as_deref(), Some("\"1\""));
    let by_name = send(&app, "GET", &format!("{jobs}/nIGHTLY"), None, None).await?;
    assert_eq!(by_name.body["id"], id.as_str());

    let taken = send(&app, "POST", &jobs, Some(sql_job("NIGHTLY")), None).await?;
    assert_eq!(taken.status, StatusCode::CONFLICT);
    assert_eq!(taken.body["error"]["class"], "KRISHIV_JOB_NAME_TAKEN");
    Ok(())
}

#[tokio::test]
async fn a_bad_definition_a_cycle_and_another_run_as_are_refused() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);

    let mut unknown = sql_job("a");
    unknown["definition"]["tasks"][0]["colour"] = json!("red");
    let r = send(&app, "POST", &jobs, Some(unknown), None).await?;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let mut cycle = sql_job("b");
    cycle["definition"]["tasks"][0]["after"] = json!(["check"]);
    let r = send(&app, "POST", &jobs, Some(cycle), None).await?;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["error"]["class"], "KRISHIV_JOB_CYCLE");

    let mut empty = sql_job("c");
    empty["definition"]["tasks"][0]["statements"] = json!([]);
    let r = send(&app, "POST", &jobs, Some(empty), None).await?;
    assert_eq!(
        r.body["error"]["class"], "KRISHIV_JOB_DEFINITION_INVALID",
        "{}",
        r.body
    );
    let pointer = r.body.to_string();
    assert!(pointer.contains("/definition/tasks/0"), "{pointer}");

    // A trigger kind this build cannot run is refused, not saved to never start.
    let mut event = sql_job("e");
    event["definition"]["triggers"] = json!([{ "kind": "webhook" }]);
    let r = send(&app, "POST", &jobs, Some(event), None).await?;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);

    let mut run_as = sql_job("d");
    run_as["run_as"] = json!(PersonId::from_uuid(f.other.principal_id).to_string());
    let r = send(&app, "POST", &jobs, Some(run_as), None).await?;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.body["error"]["class"], "KRISHIV_JOB_RUN_AS_NOT_ALLOWED");

    let mut myself = sql_job("e");
    myself["run_as"] = json!(PersonId::from_uuid(f.owner.principal_id).to_string());
    let r = send(&app, "POST", &jobs, Some(myself), None).await?;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);

    let r = send(&app, "POST", &jobs, Some(json!([1])), None).await?;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(count(&f, "jobs").await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_change_makes_a_version_and_a_delete_is_hard() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let created = created(&app, &jobs, sql_job("nightly")).await?;
    let job = format!("{jobs}/{}", created["id"].as_str().unwrap_or_default());

    let mut definition = sql_job("x")["definition"].clone();
    definition["triggers"] =
        json!([{"kind": "cron", "expression": "30 3 * * 1", "time_zone": "UTC"}]);
    let stale = send(
        &app,
        "PATCH",
        &job,
        Some(json!({"definition": definition})),
        Some("\"7\""),
    )
    .await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);

    let changed = send(
        &app,
        "PATCH",
        &job,
        Some(json!({"definition": definition, "name": "Weekly"})),
        Some("\"1\""),
    )
    .await?;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(changed.body["current_version"], 2);
    assert_eq!(changed.body["version"], 2);
    assert_eq!(changed.body["name"], "Weekly");
    assert_eq!(changed.etag.as_deref(), Some("\"2\""));
    assert_eq!(
        changed.body["definition"]["triggers"][0]["expression"],
        "30 3 * * 1"
    );
    assert_eq!(count(&f, "job_triggers").await?, 1);

    let unknown = send(&app, "PATCH", &job, Some(json!({"paused": true})), None).await?;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    let same = send(&app, "PATCH", &job, Some(json!({})), None).await?;
    assert_eq!(same.body["version"], 2);

    let versions = send(
        &app,
        "GET",
        &format!("{job}/versions?page_size=1"),
        None,
        None,
    )
    .await?;
    assert_eq!(versions.status, StatusCode::OK, "{}", versions.body);
    assert_eq!(versions.body["items"][0]["number"], 2);
    assert_eq!(versions.body["items"][0]["source"], "api");
    let token = versions.body["next_page_token"]
        .as_str()
        .unwrap_or_default();
    let older = send(
        &app,
        "GET",
        &format!("{job}/versions?page_size=1&page_token={token}"),
        None,
        None,
    )
    .await?;
    assert_eq!(older.body["items"][0]["number"], 1, "{}", older.body);
    assert_eq!(
        older.body["items"][0]["definition"]["triggers"][0]["expression"],
        "0 2 * * *"
    );
    assert!(older.body["next_page_token"].is_null());

    let stale = send(&app, "DELETE", &job, None, Some("\"1\"")).await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let deleted = send(&app, "DELETE", &job, None, Some("\"2\"")).await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    let gone = send(&app, "GET", &job, None, None).await?;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    assert_eq!(gone.body["error"]["class"], "KRISHIV_JOB_NOT_FOUND");
    assert_eq!(
        (
            count(&f, "jobs").await?,
            count(&f, "job_versions").await?,
            count(&f, "job_triggers").await?
        ),
        (0, 0, 0)
    );
    Ok(())
}

/// What a job does is changed only by the principal its runs execute as: else WRITE on a job would be enough to run
/// one's own SQL as its creator.
#[tokio::test]
async fn only_the_run_as_principal_changes_what_a_job_does() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let writer = app(&f, &f.other, &["read", "write", "run"])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let created = created(&owner, &jobs, sql_job("nightly")).await?;
    let job = format!("{jobs}/{}", created["id"].as_str().unwrap_or_default());
    let me = PersonId::from_uuid(f.owner.principal_id).to_string();
    let them = PersonId::from_uuid(f.other.principal_id).to_string();
    let mut definition = sql_job("x")["definition"].clone();
    definition["tasks"][0]["statements"] = json!(["SELECT * FROM only_the_owner_reads"]);

    // No `run_as`, or the one the job has: the new statements would run as the job's creator.
    for body in [
        json!({"definition": definition}),
        json!({"definition": definition, "name": "renamed"}),
        json!({"definition": definition, "run_as": me}),
        json!({"run_as": me}),
        json!({"run_as": "nobody"}),
    ] {
        let r = send(&writer, "PATCH", &job, Some(body.clone()), None).await?;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{body}: {}", r.body);
        assert_eq!(r.body["error"]["class"], "KRISHIV_JOB_RUN_AS_NOT_ALLOWED");
    }
    let unchanged = send(&owner, "GET", &job, None, None).await?;
    assert_eq!(unchanged.body, created);
    assert_eq!(count(&f, "job_versions").await?, 1);

    // A name is no part of what the job does.
    let renamed = send(
        &writer,
        "PATCH",
        &job,
        Some(json!({"name": "NIGHTLY"})),
        None,
    )
    .await?;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(renamed.body["run_as"]["id"], me.as_str());

    // A run that is queued keeps the identity and the version it was made with.
    let before = new_run(&owner, &jobs).await?;

    let taken = send(
        &writer,
        "PATCH",
        &job,
        Some(json!({"definition": definition, "run_as": them})),
        None,
    )
    .await?;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.body);
    assert_eq!(taken.body["run_as"]["id"], them.as_str());
    assert_eq!(taken.body["owner"]["id"], me.as_str());
    assert_eq!(taken.body["current_version"], 2);
    let after = new_run(&writer, &jobs).await?;
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    for (run, principal, number) in [
        (&before, f.owner.principal_id, 1),
        (&after, f.other.principal_id, 2),
    ] {
        let ran: (Uuid, i32) = sqlx::query_as(
            "SELECT r.run_as_principal, v.number FROM runs r JOIN job_versions v ON v.id = r.job_version_id \
             WHERE r.id = $1",
        )
        .bind(run.parse::<RunId>()?.as_uuid())
        .fetch_one(&mut *tx)
        .await?;
        assert_eq!(ran, (principal, number));
    }
    tx.rollback().await?;

    // The rule holds for the owner too, who takes the job back by naming themselves; that alone makes no version.
    let r = send(
        &owner,
        "PATCH",
        &job,
        Some(json!({"definition": definition})),
        None,
    )
    .await?;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let back = send(&owner, "PATCH", &job, Some(json!({"run_as": me})), None).await?;
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    assert_eq!(back.body["run_as"]["id"], me.as_str());
    assert_eq!(back.body["current_version"], 2);
    assert_eq!(back.body["version"], 4);
    let same = send(&owner, "PATCH", &job, Some(json!({"run_as": me})), None).await?;
    assert_eq!(same.body["version"], 4, "{}", same.body);
    Ok(())
}

#[tokio::test]
async fn the_list_is_newest_first_with_a_cursor_and_hides_others_jobs() -> Result<(), Box<dyn Error>>
{
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let other = app(&f, &f.other, &[])?;
    let reader = app(&f, &f.other, &["read"])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    for name in ["a", "b", "c"] {
        created(&owner, &jobs, sql_job(name)).await?;
    }
    created(&other, &jobs, sql_job("theirs")).await?;

    let first = send(&owner, "GET", &format!("{jobs}?page_size=2"), None, None).await?;
    assert_eq!(names(&first.body), ["c", "b"], "{}", first.body);
    let token = first.body["next_page_token"].as_str().unwrap_or_default();
    let second = send(
        &owner,
        "GET",
        &format!("{jobs}?page_size=2&page_token={token}"),
        None,
        None,
    )
    .await?;
    assert_eq!(names(&second.body), ["a"]);
    let other_filter = send(
        &owner,
        "GET",
        &format!("{jobs}?page_size=2&owner=me&page_token={token}"),
        None,
        None,
    )
    .await?;
    assert_eq!(other_filter.status, StatusCode::BAD_REQUEST);

    let theirs = send(&other, "GET", &jobs, None, None).await?;
    assert_eq!(names(&theirs.body), ["theirs"]);
    let hidden = send(&other, "GET", &format!("{jobs}/a"), None, None).await?;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);
    let hidden = send(&other, "DELETE", &format!("{jobs}/a"), None, None).await?;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);

    let all = send(&reader, "GET", &jobs, None, None).await?;
    assert_eq!(names(&all.body), ["theirs", "c", "b", "a"]);
    let mine = send(&reader, "GET", &format!("{jobs}?owner=me"), None, None).await?;
    assert_eq!(names(&mine.body), ["theirs"]);
    let owners = PersonId::from_uuid(f.owner.principal_id).to_string();
    let by_owner = send(
        &reader,
        "GET",
        &format!("{jobs}?owner={owners}"),
        None,
        None,
    )
    .await?;
    assert_eq!(names(&by_owner.body), ["c", "b", "a"]);
    let bad = send(&reader, "GET", &format!("{jobs}?owner=ws_x"), None, None).await?;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    let read = send(&reader, "GET", &format!("{jobs}/a"), None, None).await?;
    assert_eq!(read.status, StatusCode::OK);
    let change = send(
        &reader,
        "PATCH",
        &format!("{jobs}/a"),
        Some(json!({"name": "z"})),
        None,
    )
    .await?;
    assert_eq!(change.status, StatusCode::FORBIDDEN);
    let delete = send(&reader, "DELETE", &format!("{jobs}/a"), None, None).await?;
    assert_eq!(delete.status, StatusCode::FORBIDDEN);
    Ok(())
}

fn names(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|i| i["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// A create, expected to answer `201`; its body.
async fn created(app: &Router, uri: &str, body: Value) -> Result<Value, Box<dyn Error>> {
    let answer = send(app, "POST", uri, Some(body), None).await?;
    if answer.status == StatusCode::CREATED {
        Ok(answer.body)
    } else {
        Err(format!("{}: {}", answer.status, answer.body).into())
    }
}

/// Inserts a task attempt of `run` straight into the table.
async fn attempt(
    f: &Fixture,
    run: &str,
    task: &str,
    pass: i32,
    n: i32,
) -> Result<(), Box<dyn Error>> {
    let run = run.parse::<RunId>()?.as_uuid();
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    sqlx::query(
        "INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, \
                                    task_kind, job_version_id, query_ids, error_class) \
         SELECT $1, $2, $3, $4, $5, $6, 'failed', 'sql', job_version_id, '{q1}', 'X' FROM runs WHERE id = $3",
    )
    .bind(f.org)
    .bind(f.workspace)
    .bind(run)
    .bind(task)
    .bind(pass)
    .bind(n)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Every item's `field` across the pages of `uri`, walked with `page_size=1`.
async fn walk(app: &Router, uri: &str, field: &str) -> Result<Vec<Value>, Box<dyn Error>> {
    let mut seen = Vec::new();
    let mut listed = Vec::new();
    let mut token: Option<String> = None;
    let more = if uri.contains('?') { '&' } else { '?' };
    loop {
        let page_uri = match &token {
            Some(t) => format!("{uri}{more}page_size=1&page_token={t}"),
            None => format!("{uri}{more}page_size=1"),
        };
        let page = send(app, "GET", &page_uri, None, None).await?;
        if page.status != StatusCode::OK {
            return Err(format!("{}: {}", page.status, page.body).into());
        }
        for item in page.body["items"].as_array().into_iter().flatten() {
            // A token holds its issue time, so a cursor that repeats shows in the items, not in the text.
            if listed.contains(item) {
                return Err(format!("listed twice: {item}").into());
            }
            listed.push(item.clone());
            seen.push(item[field].clone());
        }
        match page.body["next_page_token"].as_str() {
            Some(t) => token = Some(t.to_owned()),
            None => return Ok(seen),
        }
    }
}

#[tokio::test]
async fn a_manual_run_is_queued_with_its_parameters_and_its_first_event()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let job = created(&owner, &jobs, sql_job("Nightly")).await?;
    let job_id = job["id"].as_str().unwrap_or_default().to_owned();

    let unknown = send(
        &owner,
        "POST",
        &format!("{jobs}/{job_id}:run"),
        Some(json!({"parameters": {"days": "1"}})),
        None,
    )
    .await?;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST, "{}", unknown.body);
    let headers = [("idempotency-key", "run-1")];
    let ran = send_with(
        &owner,
        "POST",
        &format!("{jobs}/nightly:run"),
        Some(json!({"parameters": {"day": "2026-12-01"}})),
        &headers,
    )
    .await?;
    assert_eq!(ran.status, StatusCode::ACCEPTED, "{}", ran.body);
    let run = ran.body["id"].as_str().unwrap_or_default().to_owned();
    assert!(run.starts_with("run_"), "{run}");
    assert_eq!(ran.body["state"], "queued");
    assert_eq!(ran.body["trigger_kind"], "manual");
    assert_eq!(ran.body["job_id"], job_id.as_str());
    assert_eq!(ran.body["job_name"], "Nightly");
    assert_eq!(ran.body["job_version"], 1);
    assert_eq!(ran.body["parameters"], json!({"day": "2026-12-01"}));
    let me = PersonId::from_uuid(f.owner.principal_id).to_string();
    assert_eq!(ran.body["actor"]["id"], me.as_str());
    // The same key asking for other values is refused.
    let other = send_with(
        &owner,
        "POST",
        &format!("{jobs}/{job_id}:run"),
        Some(json!({"parameters": {"day": "2026-12-02"}})),
        &headers,
    )
    .await?;
    assert_eq!(
        other.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        other.body
    );
    assert_eq!(other.body["error"]["code"], "idempotency_mismatch");
    // The same key answers the run it made, not a second one.
    let again = send_with(
        &owner,
        "POST",
        &format!("{jobs}/{job_id}:run"),
        None,
        &headers,
    )
    .await?;
    assert_eq!(again.status, StatusCode::ACCEPTED, "{}", again.body);
    assert_eq!(again.body["id"], run.as_str());
    assert_eq!(again.body["parameters"], json!({"day": "2026-12-01"}));
    // Once the stored answer is gone the run still answers, though the job no longer takes `day`.
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    sqlx::query("DELETE FROM idempotency_keys")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut without = sql_job("Nightly")["definition"].clone();
    without["parameters"] = json!({});
    let changed = send(
        &owner,
        "PATCH",
        &format!("{jobs}/{job_id}"),
        Some(json!({"definition": without})),
        None,
    )
    .await?;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    let later = send_with(
        &owner,
        "POST",
        &format!("{jobs}/{job_id}:run"),
        Some(json!({"parameters": {"day": "2026-12-01"}})),
        &headers,
    )
    .await?;
    assert_eq!(later.status, StatusCode::ACCEPTED, "{}", later.body);
    assert_eq!(later.body["id"], run.as_str());
    let restored = sql_job("Nightly")["definition"].clone();
    let mut restored_with_day = restored;
    restored_with_day["parameters"] = json!({"day": "today"});
    let back = send(
        &owner,
        "PATCH",
        &format!("{jobs}/{job_id}"),
        Some(json!({"definition": restored_with_day})),
        None,
    )
    .await?;
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    // A NUL is refused before it reaches the database.
    let nul = send(
        &owner,
        "POST",
        &format!("{jobs}/{job_id}:run"),
        Some(json!({"parameters": {"day": "a\u{0}b"}})),
        None,
    )
    .await?;
    assert_eq!(nul.status, StatusCode::BAD_REQUEST, "{}", nul.body);
    let keyed = send_with(
        &owner,
        "POST",
        &format!("{jobs}/{job_id}:run"),
        Some(json!({"parameters": {"day": "a\u{0}b"}})),
        &[("idempotency-key", "run-nul")],
    )
    .await?;
    assert_eq!(keyed.status, StatusCode::BAD_REQUEST, "{}", keyed.body);
    let mut bad = sql_job("Nul");
    bad["definition"]["tasks"][0]["statements"] = json!(["SELECT '\u{0}'"]);
    let refused = send(&owner, "POST", &jobs, Some(bad), None).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);

    // No key, no body: a second run with the defaults.
    let plain = send(&owner, "POST", &format!("{jobs}/{job_id}:run"), None, None).await?;
    assert_eq!(plain.status, StatusCode::ACCEPTED, "{}", plain.body);
    assert_eq!(plain.body["parameters"], json!({"day": "today"}));
    let plain_id = plain.body["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(
        (
            count(&f, "runs").await?,
            count(&f, "job_run_events").await?,
            count(&f, "outbox").await?
        ),
        (2, 2, 2)
    );

    let runs = format!("/api/v1/w/{}/runs", f.ws);
    let one = send(&owner, "GET", &format!("{runs}/{run}"), None, None).await?;
    assert_eq!(one.status, StatusCode::OK);
    assert_eq!(one.body, ran.body);
    assert_eq!(
        walk(&owner, &runs, "id").await?,
        vec![json!(plain_id), json!(run)]
    );
    let filtered = send(
        &owner,
        "GET",
        &format!("{runs}?job={job_id}&state=queued&trigger=manual"),
        None,
        None,
    )
    .await?;
    assert_eq!(filtered.body["items"].as_array().map(Vec::len), Some(2));
    // By the job's name too, in any case; a name no job has matches nothing.
    let job = send(
        &owner,
        "GET",
        &format!("/api/v1/w/{}/jobs/{job_id}", f.ws),
        None,
        None,
    )
    .await?;
    let name = job.body["name"].as_str().ok_or("name")?.to_uppercase();
    let named = send(&owner, "GET", &format!("{runs}?job={name}"), None, None).await?;
    assert_eq!(named.body["items"], filtered.body["items"]);
    for empty in ["state=running", "job=no-such-job", "job=a%00b"] {
        let none = send(&owner, "GET", &format!("{runs}?{empty}"), None, None).await?;
        assert_eq!(none.body["items"], json!([]), "{empty}");
    }
    for bad in [
        "state=done",
        "trigger=hourly",
        "job=",
        "job=ws_0000000000000000000000000a",
    ] {
        let refused = send(&owner, "GET", &format!("{runs}?{bad}"), None, None).await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{bad}");
    }

    let events = walk(&owner, &format!("{runs}/{run}/events"), "kind").await?;
    assert_eq!(events, vec![json!("run.state")]);
    let detail = send(&owner, "GET", &format!("{runs}/{run}/events"), None, None).await?;
    assert_eq!(detail.body["items"][0]["detail"]["state"], "queued");
    assert_eq!(detail.body["items"][0]["id"], "1");

    // The run was inserted with attempt 1 of its root task, ready now; the later ones are put in by hand.
    let root = send(&owner, "GET", &format!("{runs}/{run}/tasks"), None, None).await?;
    assert_eq!(root.body["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(root.body["items"][0]["id"], "0.1.load");
    assert_eq!(root.body["items"][0]["state"], "pending");
    attempt(&f, &run, "load", 0, 2).await?;
    attempt(&f, &run, "check", 0, 1).await?;
    attempt(&f, &run, "check", 1, 1).await?;
    assert_eq!(
        walk(&owner, &format!("{runs}/{run}/tasks"), "id").await?,
        vec![
            json!("0.1.check"),
            json!("0.1.load"),
            json!("0.2.load"),
            json!("1.1.check")
        ]
    );
    let tasks = send(&owner, "GET", &format!("{runs}/{run}/tasks"), None, None).await?;
    assert_eq!(tasks.body["items"][0]["state"], "failed");
    assert_eq!(tasks.body["items"][0]["query_ids"], json!(["q1"]));
    assert_eq!(tasks.body["items"][0]["error_class"], "X");

    // Someone else sees neither the job's runs nor the job; a reader sees the runs but may not run the job.
    let other = app(&f, &f.other, &[])?;
    let hidden = send(&other, "GET", &format!("{runs}/{run}"), None, None).await?;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);
    assert_eq!(hidden.body["error"]["class"], "KRISHIV_JOB_RUN_NOT_FOUND");
    for sub in ["tasks", "events"] {
        let hidden = send(&other, "GET", &format!("{runs}/{run}/{sub}"), None, None).await?;
        assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{sub}");
    }
    let garbage = send(&other, "GET", &format!("{runs}/nightly"), None, None).await?;
    assert_eq!(garbage.status, StatusCode::NOT_FOUND);
    assert_eq!(
        send(&other, "GET", &runs, None, None).await?.body["items"],
        json!([])
    );
    let not_yours = send(&other, "POST", &format!("{jobs}/{job_id}:run"), None, None).await?;
    assert_eq!(not_yours.status, StatusCode::NOT_FOUND);
    let reader = app(&f, &f.other, &["read"])?;
    assert_eq!(walk(&reader, &runs, "id").await?.len(), 2);
    let no_run = send(&reader, "POST", &format!("{jobs}/{job_id}:run"), None, None).await?;
    assert_eq!(no_run.status, StatusCode::FORBIDDEN, "{}", no_run.body);
    let runner = app(&f, &f.other, &["read", "run"])?;
    let theirs = send(&runner, "POST", &format!("{jobs}/{job_id}:run"), None, None).await?;
    assert_eq!(theirs.status, StatusCode::ACCEPTED, "{}", theirs.body);
    let them = PersonId::from_uuid(f.other.principal_id).to_string();
    assert_eq!(theirs.body["actor"]["id"], them.as_str());

    // Runs outlive their job: the reader still sees them, without the version; the owner's view went with the job.
    let deleted = send(
        &owner,
        "DELETE",
        &format!("{jobs}/{job_id}?cancel_runs=true"),
        None,
        Some("\"3\""),
    )
    .await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    let kept = send(&reader, "GET", &format!("{runs}/{run}"), None, None).await?;
    assert_eq!(kept.status, StatusCode::OK);
    assert_eq!(kept.body["job_version"], Value::Null);
    assert_eq!(kept.body["job_name"], "Nightly");
    let gone = send(&owner, "GET", &format!("{runs}/{run}"), None, None).await?;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    Ok(())
}

/// Every run and attempt of the workspace, oldest run first, with whether it ended.
async fn states(f: &Fixture) -> Result<Vec<String>, Box<dyn Error>> {
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    let rows = sqlx::query_scalar(
        "SELECT concat_ws(' ', r.state, r.ended_at IS NOT NULL, a.task_key, a.state, a.ended_at IS NOT NULL) \
         FROM runs r LEFT JOIN task_attempts a ON a.run_id = r.id ORDER BY r.id, a.task_key",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(rows)
}

/// Starts `run` and its attempts straight in the tables, as Dispatch does.
async fn start(f: &Fixture, run: &str) -> Result<(), Box<dyn Error>> {
    let run = run.parse::<RunId>()?.as_uuid();
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    for text in [
        "UPDATE runs SET state = 'running', started_at = now() WHERE id = $1",
        "UPDATE task_attempts SET state = 'running', lease_owner = gen_random_uuid(), lease_epoch = 1, \
                                  lease_expires_at = now() + interval '30 s', started_at = now() WHERE run_id = $1",
    ] {
        sqlx::query(text).bind(run).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn new_run(app: &Router, jobs: &str) -> Result<String, Box<dyn Error>> {
    run_now(app, &format!("{jobs}/nightly")).await
}

/// Runs the job at `uri` by hand; the run's id.
async fn run_now(app: &Router, uri: &str) -> Result<String, Box<dyn Error>> {
    let ran = send(app, "POST", &format!("{uri}:run"), None, None).await?;
    assert_eq!(ran.status, StatusCode::ACCEPTED, "{}", ran.body);
    Ok(ran.body["id"].as_str().unwrap_or_default().to_owned())
}

/// The limits of a manual run.
#[tokio::test]
async fn a_run_past_the_jobs_limits_is_refused() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let run = format!("{jobs}/nightly:run");
    created(&owner, &jobs, sql_job("Nightly")).await?;
    let refused = |r: &Answer| {
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
        assert_eq!(r.body["error"]["class"], "KRISHIV_JOB_LIMIT_EXCEEDED");
    };

    // Counted on the JSON of the whole map: `{"day":"…"}` is ten bytes and the value.
    let day = |n: usize| json!({"parameters": {"day": "x".repeat(n)}});
    let over = (64 << 10) - 9;
    let r = send(&owner, "POST", &run, Some(day(over)), None).await?;
    refused(&r);
    let mut defaults = sql_job("b");
    defaults["definition"]["parameters"] = day(over)["parameters"].clone();
    let r = send(&owner, "POST", &jobs, Some(defaults), None).await?;
    refused(&r);
    assert_eq!(count(&f, "runs").await?, 0);
    let r = send(&owner, "POST", &run, Some(day(over - 1)), None).await?;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);

    for _ in 2..50 {
        new_run(&owner, &jobs).await?;
    }
    let key = [("idempotency-key", "the-50th")];
    let last = send_with(&owner, "POST", &run, None, &key).await?;
    assert_eq!(last.status, StatusCode::ACCEPTED, "{}", last.body);
    let r = send(&owner, "POST", &run, None, None).await?;
    refused(&r);
    // The refused run left nothing, and a key that made a run still answers it.
    assert_eq!(count(&f, "runs").await?, 50);
    let again = send_with(&owner, "POST", &run, None, &key).await?;
    assert_eq!(again.body["id"], last.body["id"], "{}", again.body);

    let id = last.body["id"].as_str().unwrap_or_default();
    let cancel = format!("/api/v1/w/{}/runs/{id}:cancel", f.ws);
    let r = send(&owner, "POST", &cancel, None, None).await?;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    new_run(&owner, &jobs).await?;
    Ok(())
}

#[tokio::test]
async fn a_cancel_ends_a_queued_run_and_asks_a_running_one_to_stop() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let runs = format!("/api/v1/w/{}/runs", f.ws);
    created(&owner, &jobs, sql_job("Nightly")).await?;
    let run = new_run(&owner, &jobs).await?;
    let cancel = format!("{runs}/{run}:cancel");

    // Absent to who may not read it; a reader needs RUN.
    let other = app(&f, &f.other, &[])?;
    let hidden = send(&other, "POST", &cancel, None, None).await?;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);
    assert_eq!(hidden.body["error"]["class"], "KRISHIV_JOB_RUN_NOT_FOUND");
    let reader = app(&f, &f.other, &["read"])?;
    let refused = send(&reader, "POST", &cancel, None, None).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let garbage = send(
        &owner,
        "POST",
        &format!("{runs}/nightly:cancel"),
        None,
        None,
    )
    .await?;
    assert_eq!(garbage.status, StatusCode::NOT_FOUND);
    assert_eq!(states(&f).await?, ["queued f load pending f"]);

    let done = send(&owner, "POST", &cancel, None, None).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    assert_eq!(done.body["state"], "cancelled");
    assert!(done.body["ended_at"].is_string(), "{}", done.body);
    assert_eq!(states(&f).await?, ["cancelled t load cancelled t"]);
    // The timeline has the moves in order, and the outbox names the caller. A second cancel adds nothing.
    for _ in 0..2 {
        let events = walk(&owner, &format!("{runs}/{run}/events"), "detail").await?;
        let moves: Vec<&Value> = events.iter().map(|e| &e["state"]).collect();
        assert_eq!(moves, ["queued", "cancelled", "cancelled"]);
        let again = send(&owner, "POST", &cancel, None, None).await?;
        assert_eq!(again.status, StatusCode::OK);
        assert_eq!(again.body, done.body);
    }
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    let by: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT actor->>'principal' FROM outbox WHERE type LIKE '%.state'",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(by, [f.owner.principal_id.to_string()]);

    // A running one is `cancelling`: its task's holder stops it and ends the run.
    let run = new_run(&owner, &jobs).await?;
    start(&f, &run).await?;
    let runner = app(&f, &f.other, &["read", "run"])?;
    for _ in 0..2 {
        let asked = send(&runner, "POST", &format!("{runs}/{run}:cancel"), None, None).await?;
        assert_eq!(asked.status, StatusCode::OK, "{}", asked.body);
        assert_eq!(asked.body["state"], "cancelling");
        assert_eq!(asked.body["ended_at"], Value::Null);
    }
    assert_eq!(states(&f).await?[1], "cancelling f load running f");
    // Only the one that ended is counted, once, and it never started.
    assert_one_cancelled(&f);
    let events = walk(&owner, &format!("{runs}/{run}/events"), "detail").await?;
    assert_eq!(events.len(), 2, "{events:?}");
    Ok(())
}

#[tokio::test]
async fn a_job_with_an_active_run_is_deleted_only_with_its_runs_cancelled()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    created(&owner, &jobs, sql_job("Nightly")).await?;
    let first = new_run(&owner, &jobs).await?;
    start(&f, &first).await?;
    new_run(&owner, &jobs).await?;

    let job = format!("{jobs}/nightly");
    for uri in [job.clone(), format!("{job}?cancel_runs=false")] {
        let refused = send(&owner, "DELETE", &uri, None, Some("\"1\"")).await?;
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(refused.body["error"]["code"], "not_ready");
    }
    let unknown = send(
        &owner,
        "DELETE",
        &format!("{job}?force=true"),
        None,
        Some("\"1\""),
    )
    .await?;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST, "{}", unknown.body);
    let before = ["running f load running f", "queued f load pending f"];
    assert_eq!(states(&f).await?, before);
    assert_eq!(count(&f, "jobs").await?, 1);

    let deleted = send(
        &owner,
        "DELETE",
        &format!("{job}?cancel_runs=true"),
        None,
        Some("\"1\""),
    )
    .await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert_eq!(count(&f, "jobs").await?, 0);
    let after = [
        "cancelling f load running f",
        "cancelled t load cancelled t",
    ];
    assert_eq!(states(&f).await?, after);
    assert_one_cancelled(&f);
    Ok(())
}

/// Puts the database's clock five days ahead of this process's, and stops it there: `clock_timestamp()` is found in a schema before
/// `pg_catalog`, on every connection made from now on; those already open are ended, and the pool makes new ones.
/// Five, as the audit's partitions end eight days ahead.
async fn database_five_days_ahead(f: &Fixture) -> Result<(), Box<dyn Error>> {
    let mut admin = f.db.connect_admin().await?;
    let path = format!(
        "ALTER DATABASE {} SET search_path = ahead, pg_catalog, public",
        f.db.name
    );
    // One instant, so creation, resume and the assertions all see the same time.
    let frozen: String =
        sqlx::query_scalar("SELECT (pg_catalog.clock_timestamp() + interval '5 days')::text")
            .fetch_one(&mut admin)
            .await?;
    let function = format!(
        "CREATE FUNCTION ahead.clock_timestamp() RETURNS timestamptz LANGUAGE sql \
         AS $$ SELECT '{frozen}'::timestamptz $$"
    );
    for text in [
        "CREATE SCHEMA ahead",
        "GRANT USAGE ON SCHEMA ahead TO PUBLIC",
        &function,
        &path,
        "SELECT pg_terminate_backend(pid, 10000) FROM pg_stat_activity \
         WHERE datname = current_database() AND pid <> pg_backend_pid()",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(text.to_owned()))
            .execute(&mut admin)
            .await?;
    }
    Ok(())
}

/// A copy whose own clock is wrong must not move a trigger: a new job and a resumed one take the first fire after the
/// database's time.
#[tokio::test]
async fn the_next_fire_follows_the_databases_clock() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    database_five_days_ahead(&f).await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    // The clock is read before the write it judges: a fire that passes in between is still later than it.
    let clock = || async {
        let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
        let at: String = sqlx::query_scalar("SELECT clock_timestamp()::text")
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok::<_, Box<dyn Error>>(at)
    };
    let by_the_database = |before: String| async {
        let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
        // `now()` is not moved: it stands for this process's clock.
        let yes: bool = sqlx::query_scalar(
            "SELECT bool_and(next_fire_at > $1::timestamptz \
                             AND next_fire_at <= clock_timestamp() + interval '25 hours' \
                             AND next_fire_at > now() + interval '4 days') FROM job_triggers",
        )
        .bind(before)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok::<_, Box<dyn Error>>(yes)
    };
    let before = clock().await?;
    created(&owner, &jobs, sql_job("Nightly")).await?;
    assert!(by_the_database(before).await?);
    let before = clock().await?;
    for verb in ["pause", "resume"] {
        let uri = format!("{jobs}/nightly:{verb}");
        let answer = send(&owner, "POST", &uri, None, None).await?;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    }
    assert!(by_the_database(before).await?);
    Ok(())
}

#[tokio::test]
async fn pause_and_resume_turn_the_triggers_off_and_on() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let since = jiff::Timestamp::now().to_string();
    created(&owner, &jobs, sql_job("Nightly")).await?;
    let enabled = |f: &Fixture| {
        let (org, ws, store) = (f.org, f.workspace, f.db.store.clone());
        let since = since.clone();
        async move {
            let mut tx = store.workspace(org, ws).await?;
            // On means a next fire at 02:00 Berlin within a day of `since`; off means none.
            let on: bool = sqlx::query_scalar(
                "SELECT bool_and(enabled) FROM job_triggers \
                 HAVING bool_and(CASE WHEN enabled THEN next_fire_at > $1::timestamptz \
                                           AND next_fire_at <= now() + interval '25 hours' \
                                           AND extract(hour FROM next_fire_at AT TIME ZONE 'Europe/Berlin') IN (2, 3) \
                                      ELSE next_fire_at IS NULL END)",
            )
            .bind(since)
            .fetch_one(&mut *tx)
            .await?;
            tx.rollback().await?;
            Ok::<_, Box<dyn Error>>(on)
        }
    };

    assert!(enabled(&f).await?);
    let paused = send(&owner, "POST", &format!("{jobs}/nightly:pause"), None, None).await?;
    assert_eq!(paused.status, StatusCode::OK, "{}", paused.body);
    assert_eq!(paused.body["paused"], true);
    assert_eq!(paused.body["version"], 2);
    assert_eq!(paused.etag.as_deref(), Some("\"2\""));
    assert!(!enabled(&f).await?);
    let twice = send(&owner, "POST", &format!("{jobs}/nightly:pause"), None, None).await?;
    assert_eq!(twice.body["version"], 2);
    // A change of a paused job keeps its new triggers off.
    let changed = send(
        &owner,
        "PATCH",
        &format!("{jobs}/nightly"),
        Some(json!({"definition": sql_job("x")["definition"]})),
        Some("\"2\""),
    )
    .await?;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert!(!enabled(&f).await?);
    // A manual run of a paused job still runs.
    let ran = send(&owner, "POST", &format!("{jobs}/nightly:run"), None, None).await?;
    assert_eq!(ran.status, StatusCode::ACCEPTED);
    assert_eq!(ran.body["job_version"], 2);

    let reader = app(&f, &f.other, &["read"])?;
    let refused = send(
        &reader,
        "POST",
        &format!("{jobs}/nightly:resume"),
        None,
        None,
    )
    .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let refused = send(
        &reader,
        "POST",
        &format!("{jobs}/nightly:pause"),
        None,
        None,
    )
    .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let manager = app(&f, &f.other, &["read", "manage"])?;
    let resumed = send(
        &manager,
        "POST",
        &format!("{jobs}/nightly:resume"),
        None,
        None,
    )
    .await?;
    assert_eq!(resumed.status, StatusCode::OK, "{}", resumed.body);
    assert_eq!(resumed.body["paused"], false);
    assert_eq!(resumed.body["version"], 4);
    assert!(enabled(&f).await?);
    let stamped: bool = {
        let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
        sqlx::query_scalar("SELECT resumed_at IS NOT NULL FROM jobs")
            .fetch_one(&mut *tx)
            .await?
    };
    assert!(stamped, "the resume starts the count of failed runs again");
    let missing = send(&owner, "POST", &format!("{jobs}/nope:pause"), None, None).await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    Ok(())
}

/// Ends `run` in `state` at `ended` (an SQL time), straight in the table.
async fn end_run(f: &Fixture, run: &str, state: &str, ended: &str) -> Result<(), Box<dyn Error>> {
    let run = run.parse::<RunId>()?.as_uuid();
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    let text = format!("UPDATE runs SET state = $2, ended_at = {ended} WHERE id = $1");
    sqlx::query(sqlx::AssertSqlSafe(text))
        .bind(run)
        .bind(state)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn failing_lists_the_jobs_whose_latest_ended_run_failed() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    for name in ["a", "b", "c", "d"] {
        created(&owner, &jobs, sql_job(name)).await?;
    }
    let run = |job: &'static str| {
        let (owner, jobs) = (owner.clone(), jobs.clone());
        async move {
            let ran = send(&owner, "POST", &format!("{jobs}/{job}:run"), None, None).await?;
            if ran.status != StatusCode::ACCEPTED {
                return Err(format!("{}: {}", ran.status, ran.body).into());
            }
            let id = ran.body["id"].as_str().ok_or("a run without an id")?;
            Ok::<_, Box<dyn Error>>(id.to_owned())
        }
    };
    // a: failed, then a run still in progress (still failing). b: failed, then succeeded. c: timed out. d: none.
    let a1 = run("a").await?;
    end_run(&f, &a1, "failed", "now() - interval '1 hour'").await?;
    // A fire skipped while the next run is in progress does not clear the failure.
    let skipped = run("a").await?;
    end_run(&f, &skipped, "skipped", "now()").await?;
    run("a").await?;
    let b1 = run("b").await?;
    end_run(&f, &b1, "failed", "now() - interval '2 hours'").await?;
    let b2 = run("b").await?;
    end_run(&f, &b2, "succeeded", "now() - interval '1 hour'").await?;
    let c1 = run("c").await?;
    end_run(&f, &c1, "timed_out", "now()").await?;
    let failing = send(&owner, "GET", &format!("{jobs}?failing=true"), None, None).await?;
    assert_eq!(names(&failing.body), vec!["c", "a"]);
    let fine = send(&owner, "GET", &format!("{jobs}?failing=false"), None, None).await?;
    assert_eq!(names(&fine.body), vec!["d", "b"]);
    Ok(())
}

/// The URL of the fires from `from` to `to` days from now.
fn fires_uri(f: &Fixture, from: i64, to: i64, more: &str) -> String {
    // A Saturday's midnight (UTC) at least 60 days ahead, taken once: the counts do not depend on when the request is
    // served, and never on the day the test runs.
    static BASE: std::sync::OnceLock<jiff::Timestamp> = std::sync::OnceLock::new();
    let base = *BASE.get_or_init(|| {
        let days = jiff::Timestamp::now().as_second().div_euclid(86_400) + 60;
        // The epoch's day 0 is a Thursday, so day 2 mod 7 is a Saturday.
        let days = days + (2 - days).rem_euclid(7);
        jiff::Timestamp::from_second(days * 86_400).unwrap_or(jiff::Timestamp::MAX)
    });
    let day = |n: i64| base + jiff::SignedDuration::from_hours(24 * n);
    format!(
        "/api/v1/w/{}/jobs/fires?from={}&to={}{more}",
        f.ws,
        day(from),
        day(to)
    )
}

#[tokio::test]
async fn fires_are_listed_in_order_for_the_jobs_the_caller_reads() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let (owner, other) = (app(&f, &f.owner, &[])?, app(&f, &f.other, &[])?);
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let cron = |name: &str, expression: &str| {
        let mut job = sql_job(name);
        job["definition"]["triggers"] = json!([
            {"kind": "cron", "expression": expression, "time_zone": "Asia/Kolkata", "overlap": "queue"}
        ]);
        job
    };
    let hourly = created(&owner, &jobs, cron("hourly", "0 * * * *")).await?;
    let noon = created(&owner, &jobs, cron("noon", "0 12 * * *")).await?;
    created(&other, &jobs, cron("theirs", "0 * * * *")).await?;

    let uri = fires_uri(&f, 0, 2, "");
    let all = walk(&owner, &uri, "fire_time").await?;
    assert_eq!(all.len(), 48 + 2);
    let page = send(&owner, "GET", &uri, None, None).await?;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let first = &page.body["items"][0];
    assert_eq!(first["job_id"], hourly["id"]);
    assert_eq!(first["job_name"], "hourly");
    assert_eq!(first["time_zone"], "Asia/Kolkata");
    assert_eq!(first["overlap_policy"], "queue");
    assert_eq!(
        (&first["paused"], &first["dst"]),
        (&json!(false), &json!("none"))
    );
    assert!(
        first["trigger_id"]
            .as_str()
            .is_some_and(|t| t.starts_with("trg_"))
    );
    assert!(
        first["local_time"]
            .as_str()
            .is_some_and(|t| t.ends_with("+05:30"))
    );
    // A past `from` is moved to now.
    let recent = format!(
        "/api/v1/w/{}/jobs/fires?from={}&to={}",
        f.ws,
        jiff::Timestamp::now() - jiff::SignedDuration::from_hours(48),
        jiff::Timestamp::now() + jiff::SignedDuration::from_hours(48)
    );
    let before = jiff::Timestamp::now();
    let moved = send(&owner, "GET", &recent, None, None).await?;
    let used: jiff::Timestamp = moved.body["from_used"]
        .as_str()
        .ok_or("from_used")?
        .parse()?;
    assert!(jiff::Timestamp::now().duration_since(used) < jiff::SignedDuration::from_mins(1));
    // Not before the request was made: it was moved to now, not left in the past.
    assert!(used.duration_since(before) > -jiff::SignedDuration::from_mins(1));
    assert!(used.duration_since(before) < jiff::SignedDuration::from_mins(1));

    // One job's, also while it is paused.
    let noon_id = noon["id"].as_str().ok_or("id")?;
    let paused = send(
        &owner,
        "POST",
        &format!("{jobs}/{noon_id}:pause"),
        None,
        None,
    )
    .await?;
    assert_eq!(paused.status, StatusCode::OK);
    let uri = fires_uri(&f, 0, 2, &format!("&job={noon_id}"));
    let one = send(&owner, "GET", &uri, None, None).await?;
    assert_eq!(one.body["items"].as_array().map(Vec::len), Some(2));
    assert_eq!(one.body["items"][0]["paused"], true);
    for (name, fires) in [("Noon", 2), ("no-such-job", 0)] {
        let uri = fires_uri(&f, 0, 2, &format!("&job={name}"));
        let named = send(&owner, "GET", &uri, None, None).await?;
        assert_eq!(
            named.body["items"].as_array().map(Vec::len),
            Some(fires),
            "{name}"
        );
    }
    // Someone else's job is absent, not an error; with READ on the workspace every job's fires are there.
    let hidden = send(&other, "GET", &uri, None, None).await?;
    assert_eq!(hidden.body["items"], json!([]));
    let reader = app(&f, &f.other, &["read"])?;
    let uri = fires_uri(&f, 0, 1, "");
    let seen = send(&reader, "GET", &uri, None, None).await?;
    assert_eq!(
        seen.body["items"].as_array().map(Vec::len),
        Some(24 + 1 + 24)
    );
    Ok(())
}

#[tokio::test]
async fn a_bad_fires_query_is_refused_and_the_preview_needs_no_job() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let long = send(&owner, "GET", &fires_uri(&f, 0, 32, ""), None, None).await?;
    assert_eq!(long.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        long.body["error"]["class"], "KRISHIV_JOB_FIRES_RANGE_INVALID",
        "{}",
        long.body
    );
    let base = format!("/api/v1/w/{}/jobs/fires", f.ws);
    for query in [
        "",
        "?from=today&to=2027-01-01T00:00:00Z",
        "?from=2027-01-01T00:00:00Z&to=tomorrow",
    ] {
        let bad = send(&owner, "GET", &format!("{base}{query}"), None, None).await?;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{query}");
    }
    for more in ["&job=ws_0000000000000000000000000a", "&page_token=00"] {
        let bad = send(&owner, "GET", &fires_uri(&f, 0, 1, more), None, None).await?;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{more}");
    }

    let uri =
        format!("{base}/preview?expression=0%202%20*%20*%20*&time_zone=Europe/Berlin&count=3");
    let next = send(&owner, "GET", &uri, None, None).await?;
    assert_eq!(next.status, StatusCode::OK, "{}", next.body);
    assert_eq!(next.body["items"].as_array().map(Vec::len), Some(3));
    let uri = format!("{base}/preview?expression=61%20*%20*%20*%20*&time_zone=UTC");
    let bad = send(&owner, "GET", &uri, None, None).await?;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad.body["error"]["details"][0]["field"], "expression");

    // Neither the path's own word nor an id is a job's name.
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    for name in ["Fires", "job_00000000000000000000000000"] {
        let named = send(&owner, "POST", &jobs, Some(sql_job(name)), None).await?;
        assert_eq!(named.status, StatusCode::BAD_REQUEST, "{name}");
        assert_eq!(named.body["error"]["details"][0]["field"], "name");
    }
    Ok(())
}

/// Every query parameter but the paging pair, as `openapi.json` will name it once the routes are served.
#[test]
fn the_documents_name_every_query_parameter() -> Result<(), Box<dyn Error>> {
    let table = RouteTable::new(krishiv_platform_jobs::entries()).map_err(|p| format!("{p:?}"))?;
    let text = document_text(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    let document: Value = serde_json::from_str(&text)?;
    let mut found = Vec::new();
    for (path, operations) in document["paths"].as_object().ok_or("paths")? {
        for (method, operation) in operations.as_object().ok_or("operations")? {
            for p in operation["parameters"].as_array().into_iter().flatten() {
                let name = p["name"].as_str().unwrap_or_default();
                if p["in"] == "query" && !name.starts_with("page_") {
                    let path = path.trim_start_matches("/api/v1/w/{ws}");
                    let kind = p["schema"]["type"].as_str().unwrap_or_default();
                    let need = if p["required"] == true { "!" } else { "" };
                    found.push(format!("{method} {path} {name}{need} {kind}"));
                }
            }
        }
    }
    found.sort();
    assert_eq!(
        found,
        [
            "delete /jobs/{job} cancel_runs boolean",
            "get /jobs compute string",
            "get /jobs failing boolean",
            "get /jobs last_result string",
            "get /jobs owner string",
            "get /jobs paused boolean",
            "get /jobs q string",
            "get /jobs shared string",
            "get /jobs/fires from! string",
            "get /jobs/fires job string",
            "get /jobs/fires to! string",
            "get /jobs/fires/preview count integer",
            "get /jobs/fires/preview expression! string",
            "get /jobs/fires/preview time_zone! string",
            "get /runs backfill string",
            "get /runs job string",
            "get /runs state string",
            "get /runs trigger string",
            "get /runs/tasks runs! string",
            "get /runs/{run}/logs after string",
            "get /runs/{run}/logs attempt string",
            "get /runs/{run}/logs follow string",
            "get /runs/{run}/logs repair_pass string",
            "get /runs/{run}/logs task string",
            "get /runs/{run}/tasks/{task_key}/output attempt string",
            "get /runs/{run}/tasks/{task_key}/output pass string",
            "get /runs/{run}/tasks/{task_key}/output rows string",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_job_shows_its_last_ten_runs_and_its_principals_names() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let mut tx = f.db.store.organization(f.org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'Asha Rao', 'asha rao', 'asha@example.com', 'asha@example.com')",
    )
    .bind(f.org)
    .bind(f.owner.principal_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let job = created(&owner, &jobs, sql_job("nightly")).await?;
    created(&owner, &jobs, sql_job("b")).await?;
    assert_eq!(job["recent_runs"], json!([]));
    assert_eq!(job["last_ended_run"], json!(null));
    assert_eq!(job["owner"]["name"], "Asha Rao");
    assert_eq!(job["run_as"]["name"], "Asha Rao");

    let mut runs = Vec::new();
    for _ in 0..11 {
        runs.push(new_run(&owner, &jobs).await?);
    }
    end_run(&f, &runs[10], "failed", "now()").await?;
    runs.reverse();
    let list = send(&owner, "GET", &jobs, None, None).await?;
    assert_eq!(names(&list.body), ["b", "nightly"]);
    assert_eq!(list.body["items"][0]["recent_runs"], json!([]));
    let strip = &list.body["items"][1]["recent_runs"];
    let ids: Vec<_> = strip
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| &r["id"])
        .collect();
    assert_eq!(ids, runs[..10].iter().collect::<Vec<_>>(), "{strip}");
    assert_eq!(strip[0]["state"], "failed");
    assert_eq!(strip[1]["state"], "queued");

    let run = send(
        &owner,
        "GET",
        &format!("/api/v1/w/{}/runs/{}", f.ws, runs[1]),
        None,
        None,
    )
    .await?;
    assert_eq!(strip[1]["queued_at"], run.body["queued_at"]);
    assert_eq!(strip[1]["ended_at"], json!(null));
    let ended = format!("/api/v1/w/{}/runs/{}", f.ws, runs[0]);
    let ended = send(&owner, "GET", &ended, None, None).await?;
    assert!(ended.body["ended_at"].is_string(), "{}", ended.body);
    assert_eq!(strip[0]["ended_at"], ended.body["ended_at"]);
    assert_eq!(list.body["items"][1]["last_ended_run"], strip[0]);

    // The one that ended last stays, when ten newer runs are all skipped or still go on.
    end_run(&f, &runs[0], "skipped", "now()").await?;
    end_run(&f, &runs[10], "timed_out", "now()").await?;
    let one = send(&owner, "GET", &format!("{jobs}/nightly"), None, None).await?;
    let last = &one.body["last_ended_run"];
    assert_eq!(last["id"], json!(runs[10]), "{last}");
    assert_eq!(last["state"], "timed_out");
    assert!(last["ended_at"].is_string(), "{last}");
    let recent = one.body["recent_runs"].as_array().into_iter().flatten();
    assert!(recent.into_iter().all(|r| r["id"] != last["id"]));
    assert_eq!(run.body["actor"]["name"], "Asha Rao");
    let versions = send(
        &owner,
        "GET",
        &format!("{jobs}/nightly/versions"),
        None,
        None,
    )
    .await?;
    assert_eq!(versions.body["items"][0]["created_by"]["name"], "Asha Rao");
    // A principal with no row has no name.
    let other = app(&f, &f.other, &[])?;
    let theirs = created(&other, &jobs, sql_job("theirs")).await?;
    assert_eq!(theirs["owner"].get("name"), None);
    Ok(())
}

#[tokio::test]
async fn a_repeat_is_the_cached_answer_first_and_the_run_it_made_after()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let clock = Arc::new(ManualClock::at(jiff::Timestamp::now()));
    let keys = Idempotency::new(f.db.store.clone(), clock);
    let owner = app_with(&f, &f.owner, &[], Some(keys), Arc::new(NoVolumes))?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    created(&owner, &jobs, sql_job("Nightly")).await?;
    let uri = format!("{jobs}/nightly:run");
    let headers = [("idempotency-key", "cached-1")];
    let body = json!({"parameters": {"day": "2026-12-01"}});
    let first = send_with(&owner, "POST", &uri, Some(body.clone()), &headers).await?;
    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.body);
    // The cache compares the whole request, so leaving a value out is refused while it holds the answer.
    let without = send_with(&owner, "POST", &uri, None, &headers).await?;
    assert_eq!(
        without.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        without.body
    );
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    let removed = sqlx::query("DELETE FROM idempotency_keys")
        .execute(&mut *tx)
        .await?
        .rows_affected();
    tx.commit().await?;
    assert_eq!(removed, 1, "the answer was stored");
    let later = send_with(&owner, "POST", &uri, None, &headers).await?;
    assert_eq!(later.status, StatusCode::ACCEPTED, "{}", later.body);
    assert_eq!(later.body["id"], first.body["id"]);
    Ok(())
}

#[tokio::test]
async fn what_a_path_or_a_cursor_cannot_carry_is_refused() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    for name in [".", ".."] {
        let refused = send(&owner, "POST", &jobs, Some(sql_job(name)), None).await?;
        assert_eq!(
            refused.status,
            StatusCode::BAD_REQUEST,
            "{name}: {}",
            refused.body
        );
    }
    created(&owner, &jobs, sql_job("nightly.v2")).await?;
    let ran = send(
        &owner,
        "POST",
        &format!("{jobs}/nightly.v2:run"),
        None,
        None,
    )
    .await?;
    assert_eq!(ran.status, StatusCode::ACCEPTED, "{}", ran.body);
    let run = ran.body["id"].as_str().ok_or("a run without an id")?;
    let token = encode(
        vec![json!(0), json!("\u{0}"), json!(1)],
        "",
        jiff::Timestamp::now(),
    );
    let tasks = format!(
        "/api/v1/w/{}/runs/{run}/tasks?page_token={}",
        f.ws,
        serde_json::to_value(token)?.as_str().ok_or("a token")?
    );
    let refused = send(&owner, "GET", &tasks, None, None).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    Ok(())
}

/// The audit records of the fixture's workspace, oldest first: the action, the principal, the object, the changes and
/// the details.
async fn records(f: &Fixture) -> Result<Vec<Value>, Box<dyn Error>> {
    let mut conn = f.db.connect_admin().await?;
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT jsonb_build_object('action', action, 'outcome', outcome, 'principal', principal_id, \
                'object', jsonb_build_array(object_kind, object_id, object_name), 'changes', changes, \
                'details', details, 'support', support_id)::text \
         FROM audit_records WHERE workspace_id = $1 ORDER BY at, insert_order",
    )
    .bind(f.workspace)
    .fetch_all(&mut conn)
    .await?;
    rows.iter().map(|r| Ok(serde_json::from_str(r)?)).collect()
}

#[tokio::test]
async fn every_change_leaves_one_record_and_a_call_that_changes_nothing_leaves_none()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app_owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let job = created(&app_owner, &jobs, sql_job("nightly")).await?;
    let id = job["id"].as_str().ok_or("no id")?.to_owned();
    let uri = format!("{jobs}/{id}");
    let tag = |a: &Answer| a.etag.clone().ok_or("no etag");
    let expect = |a: &Answer, status: StatusCode| assert_eq!(a.status, status, "{}", a.body);

    // A change of the name and the definition; an empty change; a reader's refused change.
    let read = send(&app_owner, "GET", &uri, None, None).await?;
    let change = json!({"name": "daily", "definition": sql_job("x")["definition"]});
    let changed = send(&app_owner, "PATCH", &uri, Some(change), Some(&tag(&read)?)).await?;
    expect(&changed, StatusCode::OK);
    let current = tag(&changed)?;
    let empty = send(&app_owner, "PATCH", &uri, Some(json!({})), Some(&current)).await?;
    expect(&empty, StatusCode::OK);
    let same = json!({"name": "daily"});
    let same = send(&app_owner, "PATCH", &uri, Some(same), Some(&current)).await?;
    expect(&same, StatusCode::OK);
    assert_eq!(tag(&same)?, current);
    let reader = app(&f, &f.other, &["read"])?;
    let refused = json!({"name": "mine"});
    let refused = send(&reader, "PATCH", &uri, Some(refused), Some(&current)).await?;
    expect(&refused, StatusCode::FORBIDDEN);

    // Each of these twice: the second changes nothing.
    for verb in ["pause", "resume"] {
        for _ in 0..2 {
            let answer = send(&app_owner, "POST", &format!("{uri}:{verb}"), None, None).await?;
            expect(&answer, StatusCode::OK);
        }
    }
    let first = run_now(&app_owner, &uri).await?;
    let cancel = format!("/api/v1/w/{}/runs/{first}:cancel", f.ws);
    for _ in 0..2 {
        let answer = send(&app_owner, "POST", &cancel, None, None).await?;
        expect(&answer, StatusCode::OK);
    }

    // A delete that cancels a run makes a record of each, tied by the support id.
    let second = run_now(&app_owner, &uri).await?;
    let last = tag(&send(&app_owner, "GET", &uri, None, None).await?)?;
    let delete = format!("{uri}?cancel_runs=true");
    let deleted = send(&app_owner, "DELETE", &delete, None, Some(&last)).await?;
    expect(&deleted, StatusCode::NO_CONTENT);

    let (denied, found): (Vec<Value>, Vec<Value>) = records(&f)
        .await?
        .into_iter()
        .partition(|r| r["outcome"] == "denied");
    let reader_id = PersonId::from_uuid(f.other.principal_id).to_string();
    let refusals: Vec<Value> = denied
        .iter()
        .map(|r| json!([r["action"], r["principal"]]))
        .collect();
    assert_eq!(
        refusals,
        vec![json!(["job.update", reader_id])],
        "{denied:?}"
    );
    let principal = PersonId::from_uuid(f.owner.principal_id).to_string();
    for r in &found {
        assert_eq!(r["outcome"], "allowed", "{r}");
        assert_eq!(r["principal"], principal.as_str(), "{r}");
        assert!(r["support"].is_string(), "{r}");
    }
    let what: Vec<Value> = found
        .iter()
        .map(|r| json!([r["action"], r["object"], r["changes"], r["details"]]))
        .collect();
    let on_job = |name: &str| json!(["job", id, name]);
    let on_run = |run: &str| json!(["run", run, null]);
    let renamed = json!([{"field": "name", "before": "nightly", "after": "daily"}]);
    assert_eq!(
        what,
        vec![
            json!(["job.create", on_job("nightly"), null, {"definition_version": "1"}]),
            json!(["job.update", on_job("daily"), renamed, {"definition_version": "2"}]),
            json!(["job.pause", on_job("daily"), null, null]),
            json!(["job.resume", on_job("daily"), null, null]),
            json!(["job.run", on_job("daily"), null, {"run_id": first, "trigger": "manual"}]),
            json!(["run.cancel", on_run(&first), null, {"job_id": id}]),
            json!(["job.run", on_job("daily"), null, {"run_id": second, "trigger": "manual"}]),
            json!(["run.cancel", on_run(&second), null, {"job_id": id, "reason": "job.delete"}]),
            json!(["job.delete", on_job("daily"), null, null]),
        ]
    );
    let support = |i: usize| found.get(i).map(|r| r["support"].clone());
    assert_eq!(support(7), support(8));
    assert_ne!(support(6), support(7));
    Ok(())
}

#[tokio::test]
async fn a_take_over_of_a_job_is_in_its_record() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let writer = app(&f, &f.other, &["read", "write"])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    created(&owner, &jobs, sql_job("nightly")).await?;
    let me = PersonId::from_uuid(f.owner.principal_id).to_string();
    let them = PersonId::from_uuid(f.other.principal_id).to_string();
    let change = json!({"run_as": them});
    let taken = send(
        &writer,
        "PATCH",
        &format!("{jobs}/nightly"),
        Some(change),
        None,
    )
    .await?;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.body);
    let found = records(&f).await?;
    let last = found.last().ok_or("no record")?;
    assert_eq!(last["action"], "job.update");
    assert_eq!(last["principal"], them.as_str());
    assert_eq!(
        last["changes"],
        json!([{"field": "run_as", "before": me, "after": them}])
    );
    Ok(())
}

/// A refusal of this module's handlers is recorded by the access check: which job or run, why, and nothing of the body.
#[tokio::test]
async fn a_refused_change_leaves_a_denied_record_that_names_its_object()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let reader = app(&f, &f.other, &["read"])?;
    let writer = app(&f, &f.other, &["read", "write", "run"])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let job = created(&owner, &jobs, sql_job("nightly")).await?;
    let id = job["id"].as_str().ok_or("no id")?.to_owned();
    let run = new_run(&owner, &jobs).await?;
    let before = records(&f).await?.len();

    let mut definition = sql_job("x")["definition"].clone();
    definition["tasks"][0]["statements"] = json!(["SELECT 'not for the record'"]);
    let cancel = format!("/api/v1/w/{}/runs/{run}:cancel", f.ws);
    for (app, method, uri, body) in [
        (
            &writer,
            "PATCH",
            format!("{jobs}/{id}"),
            Some(json!({"definition": definition.clone()})),
        ),
        (
            &writer,
            "PATCH",
            format!("{jobs}/Nightly"),
            Some(json!({"definition": definition})),
        ),
        (&reader, "POST", cancel, None),
    ] {
        let r = send(app, method, &uri, body, None).await?;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{uri}: {}", r.body);
    }

    let denied = records(&f).await?.split_off(before);
    let told: Vec<Value> = denied
        .iter()
        .map(|r| json!([r["action"], r["outcome"], r["object"]]))
        .collect();
    assert_eq!(
        told,
        [
            json!(["job.update", "denied", ["job", id, "nightly"]]),
            json!(["job.update", "denied", ["job", id, "nightly"]]),
            json!(["run.cancel", "denied", ["run", run, null]]),
        ]
    );
    assert!(!json!(denied).to_string().contains("not for the record"));
    Ok(())
}

/// A job that runs after `upstream`, when a run of it ends in one of `states`.
fn after(name: &str, upstream: &str, states: &[&str]) -> Value {
    let mut job = sql_job(name);
    job["definition"]["triggers"] =
        json!([{"kind": "job_finished", "job": upstream, "states": states}]);
    job
}

/// Ends a new run of the job `nightly` as `cancelled`, and gives its event a position.
async fn nightly_ends(
    app: &Router,
    f: &Fixture,
    relay: &mut Relay,
) -> Result<String, Box<dyn Error>> {
    let run = new_run(app, &format!("/api/v1/w/{}/jobs", f.ws)).await?;
    let cancel = format!("/api/v1/w/{}/runs/{run}:cancel", f.ws);
    let ended = send(app, "POST", &cancel, None, None).await?;
    assert!(ended.status.is_success(), "{} {}", ended.status, ended.body);
    relay.pass().await?;
    Ok(run)
}

fn relay(f: &Fixture) -> Relay {
    Relay::new(f.db.store.clone(), Arc::new(SystemClock), Uuid::new_v4())
}

async fn trigger_pass(f: &Fixture) -> Result<trigger::Pass, Box<dyn Error>> {
    Ok(trigger::pass(&f.db.store, &f.metrics, jiff::Timestamp::now()).await?)
}

/// The text column of `sql`'s rows in the workspace.
async fn texts(f: &Fixture, sql: &'static str) -> Result<Vec<String>, Box<dyn Error>> {
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    let rows = sqlx::query_scalar(sql).fetch_all(&mut *tx).await?;
    tx.rollback().await?;
    Ok(rows)
}

async fn exec(f: &Fixture, sql: &'static str) -> Result<(), Box<dyn Error>> {
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    sqlx::query(sql).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// The runs events started, oldest first: the state, the overlap outcome and how many ended runs each names.
const FOLLOWING: &str = "SELECT concat_ws(' ', job_name, state, overlap_outcome, \
                                jsonb_array_length(trigger_ref->'runs')) \
                         FROM runs WHERE trigger_kind = 'job_finished' ORDER BY id";

#[tokio::test]
async fn an_ended_run_starts_the_job_that_follows_it_once() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let mut relay = relay(&f);
    created(&owner, &jobs, sql_job("Nightly")).await?;
    created(
        &owner,
        &jobs,
        after("report", "nightly", &["failed", "cancelled"]),
    )
    .await?;
    created(
        &owner,
        &jobs,
        after("other states", "nightly", &["succeeded"]),
    )
    .await?;

    let ended = nightly_ends(&owner, &f, &mut relay).await?;
    let (one, two) = tokio::join!(trigger_pass(&f), trigger_pass(&f));
    let (one, two) = (one?, two?);
    assert!(
        one.failed.is_empty() && two.failed.is_empty(),
        "{one:?} {two:?}"
    );
    assert_eq!(one.fired.len() + two.fired.len(), 1, "{one:?} {two:?}");
    assert_eq!(texts(&f, FOLLOWING).await?, ["report queued 1"]);
    assert_eq!(
        texts(
            &f,
            "SELECT concat_ws(' ', trigger_ref->'runs'->>0, fire_time, \
                    (SELECT count(*) FROM task_attempts a WHERE a.run_id = r.id)) \
             FROM runs r WHERE trigger_kind = 'job_finished'"
        )
        .await?,
        [format!("{ended} 1")]
    );

    let uri = format!("/api/v1/w/{}/runs?trigger=job_finished", f.ws);
    let listed = send(&owner, "GET", &uri, None, None).await?.body;
    assert_eq!(
        listed["items"][0]["trigger_ref"],
        json!({"runs": [ended], "more": 0}),
        "{listed}"
    );
    // A shape this release does not know reads as absent, and the list still answers.
    exec(
        &f,
        "UPDATE runs SET trigger_ref = jsonb_build_object('v', 2, 'was', trigger_ref) WHERE trigger_ref IS NOT NULL",
    )
    .await?;
    let listed = send(&owner, "GET", &uri, None, None).await?;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(
        listed.body["items"].as_array().map(Vec::len),
        Some(1),
        "{}",
        listed.body
    );
    assert_eq!(listed.body["items"][0]["trigger_ref"], Value::Null);
    exec(
        &f,
        "UPDATE runs SET trigger_ref = trigger_ref->'was' WHERE trigger_ref IS NOT NULL",
    )
    .await?;

    // The run has not started: what ends now joins it, also two runs at once.
    nightly_ends(&owner, &f, &mut relay).await?;
    nightly_ends(&owner, &f, &mut relay).await?;
    trigger_pass(&f).await?;
    assert_eq!(texts(&f, FOLLOWING).await?, ["report queued 3"]);
    let timeline = "SELECT concat_ws(' ', e.seq, e.kind, jsonb_array_length(e.detail->'trigger_ref'->'runs')) \
                    FROM job_run_events e JOIN runs r ON r.id = e.run_id \
                    WHERE r.trigger_kind = 'job_finished' ORDER BY e.run_id, e.seq";
    assert_eq!(
        texts(&f, timeline).await?,
        ["1 run.state 1", "2 run.joined 2"]
    );

    // It runs: the next end starts a run that waits for it, and the one after joins that.
    exec(
        &f,
        "UPDATE runs SET state = 'running' WHERE trigger_kind = 'job_finished'",
    )
    .await?;
    for _ in 0..2 {
        nightly_ends(&owner, &f, &mut relay).await?;
        trigger_pass(&f).await?;
    }
    let want = ["report running 3", "report queued queued 2"];
    assert_eq!(texts(&f, FOLLOWING).await?, want);
    assert!(trigger_pass(&f).await?.fired.is_empty());
    assert_eq!(texts(&f, FOLLOWING).await?, want);
    Ok(())
}

#[tokio::test]
async fn a_name_is_looked_up_by_its_normalised_key_and_a_nul_names_no_job()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    // Stored decomposed (`e` and a combining acute), asked for precomposed.
    let made = created(&app, &jobs, sql_job("Resume\u{301}")).await?;
    let found = send(&app, "GET", &format!("{jobs}/resum%C3%A9"), None, None).await?;
    assert_eq!(found.body["id"], made["id"], "{}", found.body);
    let taken = send(&app, "POST", &jobs, Some(sql_job("RESUM\u{c9}")), None).await?;
    assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);
    for (method, path, body) in [
        ("GET", "a%00", None),
        ("PATCH", "a%00", Some(json!({"name": "b"}))),
        ("DELETE", "a%00", None),
        ("GET", "a%00/runs", None),
    ] {
        let answer = send(&app, method, &format!("{jobs}/{path}"), body, Some("\"1\"")).await?;
        assert_eq!(
            answer.status,
            StatusCode::NOT_FOUND,
            "{method} {path}: {}",
            answer.body
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_job_is_an_owned_object_that_can_be_given_to_another_owner() -> Result<(), Box<dyn Error>>
{
    let f = fixture().await?;
    let app = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    created(&app, &jobs, sql_job("nightly")).await?;
    let (from, to) = (f.owner.principal_id, f.other.principal_id);
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    let held = owned::owned(&mut tx, OWNED_KINDS, f.org, f.workspace, from).await?;
    let moved = owned::reassign(&mut tx, OWNED_KINDS, f.org, f.workspace, from, to).await?;
    assert_eq!(held, moved);
    assert_eq!(
        moved
            .iter()
            .map(|o| (&*o.kind, &*o.name))
            .collect::<Vec<_>>(),
        [("job", "nightly")]
    );
    let kept: (Uuid, Uuid, i64) =
        sqlx::query_as("SELECT owner_principal, run_as_principal, version FROM jobs")
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(kept, (to, from, 2), "the run-as identity stays");
    Ok(())
}

/// Charges `minutes` of `size` on `compute` to the current hour, as the usage pass does.
async fn charge(
    f: &Fixture,
    compute: &str,
    size: &str,
    minutes: i64,
    billable: bool,
    job_run_id: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    sqlx::query(
        "INSERT INTO usage_hours (org_id, workspace_id, hour_start, compute_id, compute_name, member_id, \
         compute_size, billable, attribution, job_run_id, quantity_us) \
         VALUES ($1, $2, date_trunc('hour', now(), 'UTC'), $3, 'c', 'm', $4, $5, 'idle', $6, $7 * 60000000)",
    )
    .bind(f.org)
    .bind(f.workspace)
    .bind(compute)
    .bind(size)
    .bind(billable)
    .bind(job_run_id)
    .bind(minutes)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// A late correction of `run`'s query: six minutes of size M move from unattributed to the query, in a pair on the
/// compute `lands` that corrects an hour of the compute `corrects`.
async fn correct(
    f: &Fixture,
    lands: &str,
    corrects: &str,
    run: &str,
) -> Result<(), Box<dyn Error>> {
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    sqlx::query(
        "INSERT INTO usage_hours (org_id, workspace_id, hour_start, compute_id, compute_name, member_id, \
         compute_size, billable, attribution, session_id, query_id, job_run_id, corrects_hour_start, \
         corrects_compute_id, quantity_us) \
         SELECT $1, $2, date_trunc('hour', now(), 'UTC'), $3, 'c', 'm', 'M', true, x.attribution, x.session_id, \
                x.query_id, x.job_run_id, date_trunc('hour', now(), 'UTC') - interval '3 hours', $5, x.us \
         FROM (VALUES ('late_correction', 's', 'q', $4, 360000000), \
                      ('not_attributed', NULL, NULL, NULL, -360000000)) \
              AS x (attribution, session_id, query_id, job_run_id, us)",
    )
    .bind(f.org)
    .bind(f.workspace)
    .bind(lands)
    .bind(run)
    .bind(corrects)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn an_edit_loses_no_event_and_a_pause_takes_none() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let mut relay = relay(&f);
    created(&owner, &jobs, sql_job("nightly")).await?;
    let report = created(&owner, &jobs, after("report", "nightly", &["cancelled"])).await?;
    let uri = format!("{jobs}/report");
    let ids = "SELECT id::text FROM job_triggers WHERE kind = 'job_finished'";
    let id = texts(&f, ids).await?;

    nightly_ends(&owner, &f, &mut relay).await?;
    let mut change = after("report", "nightly", &["cancelled", "failed"]);
    change.as_object_mut().ok_or("an object")?.remove("name");
    let tag = format!("\"{}\"", report["version"]);
    let r = send(&owner, "PATCH", &uri, Some(change), Some(&tag)).await?;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(texts(&f, ids).await?, id, "the trigger keeps its row");
    trigger_pass(&f).await?;
    assert_eq!(texts(&f, FOLLOWING).await?, ["report queued 1"]);
    exec(&f, "DELETE FROM runs WHERE trigger_kind = 'job_finished'").await?;

    for (action, runs) in [("pause", 0), ("resume", 0)] {
        let r = send(&owner, "POST", &format!("{uri}:{action}"), None, None).await?;
        assert!(r.status.is_success(), "{action}: {} {}", r.status, r.body);
        if action == "pause" {
            nightly_ends(&owner, &f, &mut relay).await?;
        }
        trigger_pass(&f).await?;
        assert_eq!(texts(&f, FOLLOWING).await?.len(), runs, "{action}");
    }
    nightly_ends(&owner, &f, &mut relay).await?;
    trigger_pass(&f).await?;
    assert_eq!(texts(&f, FOLLOWING).await?, ["report queued 1"]);
    Ok(())
}

/// The trigger that follows a job: its id, the job it follows and its place.
const FOLLOWS: &str = "SELECT concat_ws(' ', id, upstream_job_id, feed_position) FROM job_triggers \
                       WHERE kind = 'job_finished'";

#[tokio::test]
async fn a_trigger_follows_its_job_after_a_rename_whoever_edits_the_rest()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let first = created(&owner, &jobs, sql_job("nightly")).await?;
    let report = created(&owner, &jobs, after("report", "nightly", &["cancelled"])).await?;
    let follows = texts(&f, FOLLOWS).await?;
    let save = async |definition: &Value, version: u32| {
        let uri = format!("{jobs}/report");
        let body = json!({ "definition": definition });
        let tag = format!("\"{version}\"");
        send(&owner, "PATCH", &uri, Some(body), Some(&tag)).await
    };
    let rename = json!({"name": "nightly_v1"});
    let r = send(
        &owner,
        "PATCH",
        &format!("{jobs}/nightly"),
        Some(rename),
        Some("\"1\""),
    )
    .await?;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // Nobody has the name now; then another job has it.
    let mut definition = report["definition"].clone();
    definition["timeout_seconds"] = json!(600);
    let r = save(&definition, 1).await?;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(texts(&f, FOLLOWS).await?, follows);
    let second = created(&owner, &jobs, sql_job("nightly")).await?;
    definition["timeout_seconds"] = json!(700);
    let r = save(&definition, 2).await?;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(texts(&f, FOLLOWS).await?, follows);

    // Who may change the job but not read the followed one changes the rest of it.
    exec(
        &f,
        "UPDATE jobs SET owner_principal = gen_random_uuid() WHERE name = 'nightly_v1'",
    )
    .await?;
    definition["timeout_seconds"] = json!(800);
    let r = save(&definition, 3).await?;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(texts(&f, FOLLOWS).await?, follows);

    // A `job` that changed is looked up, and so is the name of a job that was deleted.
    definition["triggers"][0]["job"] = second["id"].clone();
    let r = save(&definition, 4).await?;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let upstream = "SELECT upstream_job_id::text FROM job_triggers WHERE kind = 'job_finished'";
    let id_of = "SELECT id::text FROM jobs WHERE name = 'nightly'";
    assert_ne!(first["id"], second["id"]);
    assert_eq!(texts(&f, upstream).await?, texts(&f, id_of).await?);
    let deleted = send(
        &owner,
        "DELETE",
        &format!("{jobs}/nightly"),
        None,
        Some("\"1\""),
    )
    .await?;
    assert!(deleted.status.is_success(), "{}", deleted.body);
    let r = save(&definition, 5).await?;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["error"]["class"], "KRISHIV_JOB_DEFINITION_INVALID");
    Ok(())
}

/// What the outbox's removal does when it has passed every event there is.
async fn events_removed(f: &Fixture) -> Result<(), Box<dyn Error>> {
    let mut admin = f.db.connect_admin().await?;
    sqlx::raw_sql(
        "UPDATE outbox_floor SET (removed_through, removing_through) = \
             (SELECT max(position), max(position) FROM outbox); \
         DELETE FROM outbox WHERE position IS NOT NULL",
    )
    .execute(&mut admin)
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_run_shows_the_cost_of_its_own_compute_and_of_its_queries_elsewhere()
-> Result<(), Box<dyn Error>> {
    let mut f = fixture().await?;
    f.rates = BTreeMap::from([("S".to_owned(), 3600), ("M".to_owned(), 7200)]);
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    created(&owner, &jobs, sql_job("Nightly")).await?;
    let run = new_run(&owner, &jobs).await?;
    let uri = format!("/api/v1/w/{}/runs", f.ws);
    let one = format!("{uri}/{run}");
    let before = send(&owner, "GET", &one, None, None).await?;
    assert_eq!(before.status, StatusCode::OK, "{}", before.body);
    assert_eq!(before.body["cost"], Value::Null);

    let compute = Uuid::new_v4();
    let mut admin = f.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by, url, job_run_id) \
         VALUES ($1, $2, $3, 'j', 'j', repeat('a', 26), 'sql', 'S', 'p', 'registered', '4.2', $3, $3, \
                 'sc://j.example:443/;use_ssl=true', $4)",
    )
    .bind(f.org)
    .bind(f.workspace)
    .bind(compute)
    .bind(run.parse::<RunId>()?.as_uuid())
    .execute(&mut admin)
    .await?;
    let own = compute.to_string();
    // Its own compute's time, counted once even where a row also names the run.
    charge(&f, &own, "S", 30, true, Some(&run)).await?;
    // A query of the run on another compute.
    charge(&f, "shared", "M", 6, true, Some(&run)).await?;
    // Not billed, and not this run's.
    charge(&f, &own, "S", 60, false, None).await?;
    charge(&f, "shared", "M", 60, true, None).await?;

    let got = send(&owner, "GET", &one, None, None).await?;
    assert_eq!(got.body["cost"], 1800 + 720, "{}", got.body);
    let listed = send(&owner, "GET", &uri, None, None).await?;
    assert_eq!(listed.body["items"][0]["cost"], 2520, "{}", listed.body);

    // A late correction of its query on the other compute, whose pair landed on its own: the pair adds nothing to the
    // job compute's whole, and the query's time is still the run's.
    correct(&f, &own, "shared", &run).await?;
    let late = send(&owner, "GET", &one, None, None).await?;
    assert_eq!(late.body["cost"], 2520 + 720, "{}", late.body);
    // A query that ran on its own compute is in that compute's hours already, wherever the pair lands.
    correct(&f, "shared", &own, &run).await?;
    correct(&f, &own, &own, &run).await?;
    let held = send(&owner, "GET", &one, None, None).await?;
    assert_eq!(held.body["cost"], 2520 + 720, "{}", held.body);

    // A size without a rate leaves the cost unknown, not short.
    charge(&f, &own, "XL", 1, true, None).await?;
    let unknown = send(&owner, "GET", &one, None, None).await?;
    assert_eq!(unknown.body["cost"], Value::Null, "{}", unknown.body);
    Ok(())
}

#[tokio::test]
async fn events_removed_before_they_were_read_leave_one_skipped_run() -> Result<(), Box<dyn Error>>
{
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let mut relay = relay(&f);
    created(&owner, &jobs, sql_job("nightly")).await?;
    created(&owner, &jobs, after("report", "nightly", &["cancelled"])).await?;
    created(&owner, &jobs, after("quiet", "nightly", &["succeeded"])).await?;
    let runs = "SELECT concat_ws(' ', job_name, state, skip_reason, trigger_ref->'runs') \
                FROM runs WHERE trigger_kind = 'job_finished' ORDER BY id";

    // An event that was read and then removed was not missed.
    let read = nightly_ends(&owner, &f, &mut relay).await?;
    trigger_pass(&f).await?;
    events_removed(&f).await?;
    let pass = trigger_pass(&f).await?;
    assert!(pass.fired.is_empty() && pass.failed.is_empty(), "{pass:?}");
    let mut want = vec![format!("report queued [\"{read}\"]")];
    assert_eq!(texts(&f, runs).await?, want);
    exec(
        &f,
        "UPDATE runs SET state = 'running' WHERE trigger_kind = 'job_finished'",
    )
    .await?;
    want[0] = format!("report running [\"{read}\"]");

    // Two that were not: one run names both, and the one still there starts its own.
    let lost = [
        nightly_ends(&owner, &f, &mut relay).await?,
        nightly_ends(&owner, &f, &mut relay).await?,
    ];
    events_removed(&f).await?;
    let kept = nightly_ends(&owner, &f, &mut relay).await?;
    let pass = trigger_pass(&f).await?;
    assert!(pass.failed.is_empty(), "{pass:?}");
    assert_eq!(pass.fired.len(), 1, "the quiet trigger missed nothing");
    assert_eq!(pass.fired[0].1.missed, 1);
    want.push(format!(
        "report skipped missed_window [\"{}\", \"{}\"]",
        lost[0], lost[1]
    ));
    want.push(format!("report queued [\"{kept}\"]"));
    assert_eq!(texts(&f, runs).await?, want);

    assert!(trigger_pass(&f).await?.fired.is_empty());
    assert_eq!(texts(&f, runs).await?, want);
    let behind = "SELECT t.id::text FROM job_triggers t, outbox_floor f WHERE t.feed_position < f.removed_through";
    assert!(texts(&f, behind).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_job_follows_a_job_the_caller_reads_and_never_itself() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let other = app(&f, &f.other, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    created(&owner, &jobs, sql_job("a")).await?;
    created(&owner, &jobs, after("b", "a", &["succeeded"])).await?;
    let c = created(&owner, &jobs, after("c", "B", &["succeeded"])).await?;
    let c = c["id"].as_str().ok_or("an id")?;

    // Absent, and someone else's: the same answer.
    for (app, upstream) in [(&owner, "nothing"), (&other, "a")] {
        let r = send(
            app,
            "POST",
            &jobs,
            Some(after("d", upstream, &["failed"])),
            None,
        )
        .await?;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
        assert_eq!(r.body["error"]["class"], "KRISHIV_JOB_DEFINITION_INVALID");
        assert_eq!(
            r.body["error"]["details"][0]["field"],
            "/definition/triggers/0/job"
        );
    }
    let r = send(
        &owner,
        "POST",
        &jobs,
        Some(after("d", "d", &["failed"])),
        None,
    )
    .await?;
    assert_eq!(r.body["error"]["class"], "KRISHIV_JOB_CYCLE", "{}", r.body);
    // a -> c closes a, b, c.
    let change = json!({ "definition": after("a", c, &["succeeded"])["definition"] });
    let r = send(
        &owner,
        "PATCH",
        &format!("{jobs}/a"),
        Some(change),
        Some("\"1\""),
    )
    .await?;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["error"]["class"], "KRISHIV_JOB_CYCLE");
    assert_eq!(count(&f, "jobs").await?, 3);
    Ok(())
}

#[tokio::test]
async fn an_event_is_held_until_its_run_is_written() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let mut relay = relay(&f);
    created(&owner, &jobs, sql_job("nightly")).await?;
    created(&owner, &jobs, after("report", "nightly", &["cancelled"])).await?;
    let position = "SELECT feed_position::text FROM job_triggers WHERE kind = 'job_finished'";
    let before = texts(&f, position).await?;
    let held = async || -> Result<Option<i64>, Box<dyn Error>> {
        let mut tx = f.db.store.cross_organization().await?;
        let held = FeedHold
            .oldest_needed(&mut tx, jiff::Timestamp::now())
            .await?;
        tx.rollback().await?;
        Ok(held)
    };
    assert_eq!(held().await?, None);

    // A fire that fails leaves the event where it is; the next pass takes it.
    nightly_ends(&owner, &f, &mut relay).await?;
    exec(
        &f,
        "UPDATE jobs SET current_version_id = NULL WHERE name = 'report'",
    )
    .await?;
    let failed = trigger_pass(&f).await?;
    assert_eq!(
        (failed.fired.len(), failed.failed.len()),
        (0, 1),
        "{failed:?}"
    );
    assert_eq!(texts(&f, position).await?, before);
    assert!(held().await? > before[0].parse().ok());
    exec(
        &f,
        "UPDATE jobs j SET current_version_id = v.id FROM job_versions v WHERE v.job_id = j.id",
    )
    .await?;
    assert_eq!(trigger_pass(&f).await?.fired.len(), 1);
    assert_eq!(texts(&f, FOLLOWING).await?, ["report queued 1"]);
    assert_eq!(held().await?, None);

    // Far behind with nothing for it, the position moves and no run starts.
    let read = texts(&f, position).await?;
    exec(
        &f,
        "UPDATE job_triggers SET feed_position = -2000, upstream_job_id = gen_random_uuid() \
         WHERE kind = 'job_finished'",
    )
    .await?;
    assert!(trigger_pass(&f).await?.fired.is_empty());
    assert!(texts(&f, position).await?[0].parse::<i64>()? >= read[0].parse()?);
    assert_eq!(texts(&f, FOLLOWING).await?.len(), 1);
    Ok(())
}

/// A placement no run of these tests gets to.
struct NoCompute;

impl ComputePlacement for NoCompute {
    fn place<'a>(&'a self, _: &'a PlacementRequest) -> PlaceFuture<'a> {
        Box::pin(std::future::pending())
    }

    fn held(&self) -> HeldFuture<'_> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn release<'a>(&'a self, _: &'a HeldCompute) -> ReleaseFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// Waits until the metric `trigger.lag` is as `wanted`.
async fn lag_becomes(f: &Fixture, wanted: fn(f64) -> bool) -> Result<(), Box<dyn Error>> {
    let mut last = None;
    for _ in 0..1000 {
        last = f
            .metrics
            .render()
            .lines()
            .find_map(|l| l.strip_prefix("krishiv_platform_jobs_trigger_lag_seconds "))
            .map(str::parse)
            .transpose()?;
        if last.is_some_and(wanted) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(format!("the lag stays {last:?}").into())
}

#[tokio::test]
async fn a_stamped_event_wakes_the_trigger_loop_and_one_not_read_is_its_lag()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let mut relay = relay(&f);
    created(&owner, &jobs, sql_job("nightly")).await?;
    created(&owner, &jobs, after("report", "nightly", &["cancelled"])).await?;
    let (passed, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let hour = Duration::from_secs(3600);
    let loops = Loops {
        periods: Periods {
            trigger: hour,
            dispatch: hour,
            reaper: Duration::from_millis(50),
            sweeper: hour,
        },
        ..Loops::new(
            Uuid::new_v4(),
            f.db.store.clone(),
            Arc::new(NoCompute),
            Vec::new(),
            Arc::new(move |report| {
                if matches!(report, Report::Trigger(Ok(_))) {
                    let _ = passed.send(());
                }
            }),
            Arc::clone(&f.metrics),
        )
    };
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(loops.serve(async {
        let _ = stopped.await;
    }));
    // The first tick's pass; the next tick is an hour away.
    passes.recv().await.ok_or("the loops ended")?;
    lag_becomes(&f, |s| s == 0.0).await?;

    // Ended, but the relay has given the event no position: it cannot be read, and it is late.
    let run = new_run(&owner, &jobs).await?;
    let cancel = format!("/api/v1/w/{}/runs/{run}:cancel", f.ws);
    let ended = send(&owner, "POST", &cancel, None, None).await?;
    assert!(ended.status.is_success(), "{} {}", ended.status, ended.body);
    lag_becomes(&f, |s| s > 0.0).await?;
    assert!(texts(&f, FOLLOWING).await?.is_empty());

    relay.pass().await?;
    lag_becomes(&f, |s| s == 0.0).await?;
    assert_eq!(texts(&f, FOLLOWING).await?, ["report queued 1"]);
    let _ = stop.send(());
    tokio::time::timeout(Duration::from_secs(30), serving).await??;
    Ok(())
}

/// The files of `/Volumes/c/s/v` and a number for what each holds; only `reader` may read them.
struct Files {
    reader: Uuid,
    held: std::sync::Mutex<BTreeMap<String, u64>>,
    reads: AtomicUsize,
}

impl FileHashes for Files {
    fn sha256<'a>(
        &'a self,
        caller: &'a Caller,
        _: Uuid,
        path: &'a str,
    ) -> VolumeFuture<'a, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path)
            .copied();
        let found = held.filter(|_| caller.principal_id == self.reader);
        Box::pin(async move {
            found
                .map(|n| format!("{n:064x}"))
                .ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest, "The file is not there."))
        })
    }
}

const VERSION_FILES: &str =
    "SELECT number || ' ' || coalesce(task_files::text, 'none') FROM job_versions ORDER BY number";

#[tokio::test]
async fn a_version_keeps_what_its_python_files_held_when_it_was_saved() -> Result<(), Box<dyn Error>>
{
    const A: &str = "/Volumes/c/s/v/a.py";
    let f = fixture().await?;
    let files = Arc::new(Files {
        reader: f.owner.principal_id,
        held: std::sync::Mutex::new(BTreeMap::from([(A.to_owned(), 1)])),
        reads: AtomicUsize::new(0),
    });
    let jobs = Jobs::new(
        f.db.store.clone(),
        Arc::new(Holds(&[])),
        Arc::clone(&f.metrics),
    )
    .with_files(files.clone());
    let router = ApiRouter::new(
        RouteTable::new(job_entries()).map_err(|p| format!("{p:?}"))?,
        Listener::Public,
    )
    .access(Arc::new(Allow))
    .authenticate(Extension(f.owner))
    .denials(Denials::new(f.db.store.clone(), Arc::new(SystemClock)));
    let app = mount_jobs(router, &jobs)?.finish((), FrameConfig::default())?;
    // Someone who reads the owner's jobs, and someone who sees none of them.
    let other = |holds: &'static [&'static str]| -> Result<Router, Box<dyn Error>> {
        let jobs = Jobs::new(
            f.db.store.clone(),
            Arc::new(Holds(holds)),
            Arc::clone(&f.metrics),
        )
        .with_files(files.clone());
        let router = ApiRouter::new(
            RouteTable::new(job_entries()).map_err(|p| format!("{p:?}"))?,
            Listener::Public,
        )
        .access(Arc::new(Allow))
        .authenticate(Extension(f.other))
        .denials(Denials::new(f.db.store.clone(), Arc::new(SystemClock)));
        Ok(mount_jobs(router, &jobs)?.finish((), FrameConfig::default())?)
    };
    let (reader, stranger) = (other(&["read"])?, other(&[])?);
    let of = |file: &str| {
        json!({"tasks": [
            {"key": "q", "kind": "sql", "statements": ["SELECT 1"]},
            {"key": "p", "kind": "python", "file": file},
            {"key": "again", "kind": "python", "file": file},
        ]})
    };
    let uri = format!("/api/v1/w/{}/jobs", f.ws);

    let absent = json!({"name": "etl", "definition": of("/Volumes/c/s/v/b.py")});
    let refused = send(&app, "POST", &uri, Some(absent), None).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    let text = refused.body.to_string();
    assert!(text.contains("/definition/tasks/1/file"), "{text}");
    assert!(text.contains("The file is not there."), "{text}");

    let body = json!({"name": "etl", "definition": of(A)});
    let made = send(&app, "POST", &uri, Some(body), None).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let one = format!("{:064x}", 1);
    let first = format!("1 {{\"p\": \"{one}\", \"again\": \"{one}\"}}");
    assert_eq!(
        texts(&f, VERSION_FILES).await?,
        std::slice::from_ref(&first)
    );

    // A change that leaves the definition alone makes no version and reads nothing.
    files
        .held
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(A.to_owned(), 2);
    let job = format!("{uri}/{}", made.body["id"].as_str().ok_or("no id")?);
    let named = send(
        &app,
        "PATCH",
        &job,
        Some(json!({"name": "etl2"})),
        made.etag.as_deref(),
    )
    .await?;
    assert_eq!(named.status, StatusCode::OK, "{}", named.body);
    assert_eq!(
        texts(&f, VERSION_FILES).await?,
        std::slice::from_ref(&first)
    );

    let again = json!({"definition": of(A)});
    // A change that is refused reads no file: of no job, of one the caller does not see or only reads, and of a
    // version that is not the newest. Nor does a create with a name that is taken.
    let reads = files.reads.load(Ordering::SeqCst);
    let none = format!("{uri}/none");
    let before = records(&f).await?.len();
    for (app, job, etag, status) in [
        (&app, &none, &named.etag, StatusCode::NOT_FOUND),
        (&stranger, &job, &named.etag, StatusCode::NOT_FOUND),
        (&reader, &job, &named.etag, StatusCode::FORBIDDEN),
        (&app, &job, &made.etag, StatusCode::PRECONDITION_FAILED),
    ] {
        let refused = send(app, "PATCH", job, Some(again.clone()), etag.as_deref()).await?;
        assert_eq!(refused.status, status, "{}", refused.body);
    }
    let denied = records(&f).await?.split_off(before);
    let told: Vec<Value> = denied
        .iter()
        .map(|r| json!([r["action"], r["outcome"], r["object"]]))
        .collect();
    let object = json!(["job", made.body["id"], "etl2"]);
    // The owner may make the change, so the version that is not the newest is one that failed.
    assert_eq!(
        told,
        [
            json!(["job.update", "denied", object]),
            json!(["job.update", "failed", object])
        ]
    );
    let same = json!({"name": "ETL2", "definition": of(A)});
    let taken = send(&app, "POST", &uri, Some(same), None).await?;
    assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);
    assert_eq!(files.reads.load(Ordering::SeqCst), reads);
    let saved = send(&app, "PATCH", &job, Some(again), named.etag.as_deref()).await?;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    let two = format!("{:064x}", 2);
    let second = format!("2 {{\"p\": \"{two}\", \"again\": \"{two}\"}}");
    assert_eq!(texts(&f, VERSION_FILES).await?, [first, second]);
    Ok(())
}

/// One volume, `/Volumes/c/s/v`, that its asker reads while `open`, except the `barred` principal.
struct OneVolume {
    id: Uuid,
    open: AtomicBool,
    barred: OnceLock<Uuid>,
}

impl OneVolume {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            id: Uuid::now_v7(),
            open: AtomicBool::new(true),
            barred: OnceLock::new(),
        })
    }
}

impl VolumeReader for OneVolume {
    fn resolve<'a>(
        &'a self,
        _: &'a Caller,
        _: Uuid,
        path: &'a str,
    ) -> VolumeFuture<'a, Option<WatchedVolume>> {
        let found = path
            .strip_prefix("/Volumes/c/s/v")
            .filter(|_| self.open.load(Ordering::SeqCst))
            .map(|folder| WatchedVolume {
                volume_id: self.id,
                prefix: folder.trim_matches('/').to_owned(),
            });
        Box::pin(async move { Ok(found) })
    }

    fn may_read<'a>(
        &'a self,
        caller: &'a Caller,
        _: Uuid,
        volume_id: Uuid,
    ) -> VolumeFuture<'a, bool> {
        let readable = volume_id == self.id
            && self.open.load(Ordering::SeqCst)
            && self.barred.get() != Some(&caller.principal_id);
        Box::pin(async move { Ok(readable) })
    }
}

/// The event the volumes' copy worker writes when a file is at its path, with a position.
async fn written(
    f: &Fixture,
    relay: &mut Relay,
    volume: Uuid,
    path: &str,
) -> Result<(), Box<dyn Error>> {
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    let volume = VolumeId::from_uuid(volume).to_string();
    let event = NewEvent {
        id: Uuid::now_v7(),
        kind: "file.written".to_owned(),
        workspace_id: Some(f.workspace),
        subject_type: "file".to_owned(),
        subject_id: Uuid::now_v7(),
        seq: 1,
        actor: "{}".to_owned(),
        data: json!({ "volume_id": volume, "path": path, "version_seq": 1 }).to_string(),
        schema: 1,
    };
    outbox::append(&mut tx, &event).await?;
    tx.commit().await?;
    relay.pass().await?;
    Ok(())
}

fn on_files(name: &str, path: &str) -> Value {
    let mut job = sql_job(name);
    job["definition"]["triggers"] =
        json!([{"kind": "file_arrived", "path": path, "glob": "*.csv"}]);
    job
}

async fn file_pass(f: &Fixture, volumes: &OneVolume) -> Result<trigger::Pass, Box<dyn Error>> {
    let pass = trigger::pass_with(&f.db.store, &f.metrics, volumes, jiff::Timestamp::now()).await?;
    assert!(pass.failed.is_empty(), "{:?}", pass.failed);
    Ok(pass)
}

/// The runs files started, oldest first: the state, why it was skipped and the files it names.
const FILE_RUNS: &str = "SELECT concat_ws(' ', state, skip_reason, trigger_ref->>'files') \
                         FROM runs WHERE trigger_kind = 'file_arrived' ORDER BY id";

#[tokio::test]
async fn a_written_file_starts_one_run_at_most_once_an_interval() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let volumes = OneVolume::new();
    let owner = app_with(&f, &f.owner, &[], None, Arc::clone(&volumes) as _)?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let mut relay = relay(&f);
    created(&owner, &jobs, on_files("load", "/Volumes/c/s/v/in")).await?;

    // Another folder, another kind of file and another volume start nothing.
    written(&f, &mut relay, volumes.id, "out/a.csv").await?;
    written(&f, &mut relay, volumes.id, "in/a.txt").await?;
    written(&f, &mut relay, Uuid::now_v7(), "in/a.csv").await?;
    assert!(file_pass(&f, &volumes).await?.fired.is_empty());
    assert!(texts(&f, FILE_RUNS).await?.is_empty());

    written(&f, &mut relay, volumes.id, "in/a.csv").await?;
    assert_eq!(file_pass(&f, &volumes).await?.fired.len(), 1);
    assert_eq!(texts(&f, FILE_RUNS).await?, [r#"queued ["in/a.csv"]"#]);
    // What arrives while the run is queued joins it, also inside the interval.
    written(&f, &mut relay, volumes.id, "in/b.csv").await?;
    assert_eq!(file_pass(&f, &volumes).await?.fired.len(), 1);
    assert_eq!(
        texts(&f, FILE_RUNS).await?,
        [r#"queued ["in/a.csv", "in/b.csv"]"#]
    );

    // Once it has ended, the next file waits for the interval and is not lost.
    exec(&f, "UPDATE runs SET state = 'succeeded', ended_at = now()").await?;
    written(&f, &mut relay, volumes.id, "in/c.csv").await?;
    assert!(file_pass(&f, &volumes).await?.fired.is_empty());
    assert_eq!(texts(&f, FILE_RUNS).await?.len(), 1);
    exec(
        &f,
        "UPDATE runs SET queued_at = queued_at - interval '61 seconds'",
    )
    .await?;
    assert_eq!(file_pass(&f, &volumes).await?.fired.len(), 1);
    assert_eq!(texts(&f, FILE_RUNS).await?[1], r#"queued ["in/c.csv"]"#);
    Ok(())
}

#[tokio::test]
async fn the_right_to_read_the_volume_is_asked_at_the_save_and_at_every_fire()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let volumes = OneVolume::new();
    let owner = app_with(&f, &f.owner, &[], None, Arc::clone(&volumes) as _)?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let mut relay = relay(&f);
    let load = created(&owner, &jobs, on_files("load", "/Volumes/c/s/v")).await?;

    // A volume that is not there, one the caller may not read and no volumes at all answer the same.
    let refusal = |answer: Answer| {
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
        answer.body["error"]["details"].clone()
    };
    let missing = on_files("other", "/Volumes/c/s/nothing");
    let missing = refusal(send(&owner, "POST", &jobs, Some(missing), None).await?);
    let unwired = app(&f, &f.owner, &[])?;
    let unwired_answer = on_files("other", "/Volumes/c/s/v");
    let unwired_answer = refusal(send(&unwired, "POST", &jobs, Some(unwired_answer), None).await?);
    assert_eq!(missing, unwired_answer);
    assert_eq!(missing[0]["field"], "/definition/triggers/0/path");

    volumes.open.store(false, Ordering::SeqCst);
    let closed = on_files("other", "/Volumes/c/s/v");
    assert_eq!(
        refusal(send(&owner, "POST", &jobs, Some(closed), None).await?),
        missing
    );
    // A path the job has already is asked about again.
    let again = json!({ "definition": on_files("load", "/Volumes/c/s/v")["definition"] });
    let path = format!("{jobs}/load");
    let version = load["version"].as_u64().ok_or("no version")?;
    let tag = format!("\"{version}\"");
    let patched = send(&owner, "PATCH", &path, Some(again), Some(&tag)).await?;
    assert_eq!(refusal(patched), missing);

    written(&f, &mut relay, volumes.id, "a.csv").await?;
    assert_eq!(file_pass(&f, &volumes).await?.fired.len(), 1);
    // Skipped, and no file is named.
    assert_eq!(texts(&f, FILE_RUNS).await?, ["skipped volume_not_readable"]);
    Ok(())
}

/// `a.csv` waits in a queued run whose principal may not read the volume, and the job now runs as one who may; `b.csv`
/// is written after that and waits for the run to start.
async fn held_by_a_queued_run(
    f: &Fixture,
    volumes: &Arc<OneVolume>,
    relay: &mut Relay,
) -> Result<(), Box<dyn Error>> {
    let owner = app_with(f, &f.owner, &[], None, Arc::clone(volumes) as _)?;
    let holds: &'static [&'static str] = &["read", "write", "run"];
    let writer = app_with(f, &f.other, holds, None, Arc::clone(volumes) as _)?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    created(&owner, &jobs, on_files("load", "/Volumes/c/s/v")).await?;
    written(f, relay, volumes.id, "a.csv").await?;
    assert_eq!(file_pass(f, volumes).await?.fired.len(), 1);

    // The job now runs as one who may read; the run that waits still runs as one who may not.
    let them = PersonId::from_uuid(f.other.principal_id).to_string();
    let path = format!("{jobs}/load");
    let taken = send(&writer, "PATCH", &path, Some(json!({"run_as": them})), None).await?;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.body);
    let _ = volumes.barred.set(f.owner.principal_id);
    written(f, relay, volumes.id, "b.csv").await?;
    assert!(file_pass(f, volumes).await?.fired.is_empty());
    assert_eq!(texts(f, FILE_RUNS).await?, [r#"queued ["a.csv"]"#]);
    Ok(())
}

#[tokio::test]
async fn a_file_waits_for_a_queued_run_to_start_when_its_principal_may_not_read_the_volume()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let volumes = OneVolume::new();
    let mut relay = relay(&f);
    held_by_a_queued_run(&f, &volumes, &mut relay).await?;

    // The file is not lost: once that run has started, a run of the job's principal takes it.
    exec(
        &f,
        "UPDATE runs SET state = 'running', queued_at = queued_at - interval '61 seconds'",
    )
    .await?;
    assert_eq!(file_pass(&f, &volumes).await?.fired.len(), 1);
    assert_eq!(
        texts(&f, FILE_RUNS).await?,
        [r#"running ["a.csv"]"#, r#"queued ["b.csv"]"#]
    );
    Ok(())
}

#[tokio::test]
async fn a_file_held_for_a_queued_run_is_taken_when_that_run_is_cancelled()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let volumes = OneVolume::new();
    let mut relay = relay(&f);
    held_by_a_queued_run(&f, &volumes, &mut relay).await?;

    exec(
        &f,
        "UPDATE runs SET state = 'cancelled', ended_at = now(), queued_at = queued_at - interval '61 seconds'",
    )
    .await?;
    assert_eq!(file_pass(&f, &volumes).await?.fired.len(), 1);
    assert_eq!(
        texts(&f, FILE_RUNS).await?,
        [r#"cancelled ["a.csv"]"#, r#"queued ["b.csv"]"#]
    );
    Ok(())
}

#[tokio::test]
async fn a_volume_lost_again_while_files_are_held_is_written_down_again()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let volumes = OneVolume::new();
    let mut relay = relay(&f);
    held_by_a_queued_run(&f, &volumes, &mut relay).await?;

    // Closed to everyone, open again with the queued run's principal still barred, and closed once more.
    for (open, file) in [(false, "c.csv"), (true, "d.csv"), (false, "e.csv")] {
        volumes.open.store(open, Ordering::SeqCst);
        written(&f, &mut relay, volumes.id, file).await?;
        file_pass(&f, &volumes).await?;
    }
    assert_eq!(
        texts(&f, FILE_RUNS).await?,
        [
            r#"queued ["a.csv"]"#,
            "skipped volume_not_readable",
            "skipped volume_not_readable"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn an_event_waits_for_the_admission_lock_then_queues_behind_a_manual_run()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let mut relay = relay(&f);
    created(&owner, &jobs, sql_job("nightly")).await?;
    created(&owner, &jobs, after("report", "nightly", &["cancelled"])).await?;
    nightly_ends(&owner, &f, &mut relay).await?;

    // A manual run of the job is being admitted: the event is left to be read again.
    let mut admitting = f.db.store.workspace(f.org, f.workspace).await?;
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('jobs.admission:' || id::text, 0)) \
         FROM jobs WHERE name = 'report'",
    )
    .execute(&mut *admitting)
    .await?;
    let pass = trigger_pass(&f).await?;
    assert!(pass.fired.is_empty() && pass.failed.is_empty(), "{pass:?}");
    assert!(texts(&f, FOLLOWING).await?.is_empty());
    admitting.rollback().await?;

    run_now(&owner, &format!("{jobs}/report")).await?;
    assert_eq!(trigger_pass(&f).await?.fired.len(), 1);
    assert_eq!(texts(&f, FOLLOWING).await?, ["report queued queued 1"]);
    // The audit record names what started it.
    let started: Vec<_> = records(&f)
        .await?
        .into_iter()
        .filter(|r| r["action"] == "job.run" && r["details"]["actor"] == "scheduler")
        .map(|r| r["details"]["trigger"].clone())
        .collect();
    assert_eq!(started, [json!("job_finished")]);
    Ok(())
}

/// The same event for `count` files under `path`, written together.
async fn written_many(
    f: &Fixture,
    relay: &mut Relay,
    volume: Uuid,
    path: &str,
    count: usize,
) -> Result<(), Box<dyn Error>> {
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    let volume = VolumeId::from_uuid(volume).to_string();
    for i in 0..count {
        let event = NewEvent {
            id: Uuid::now_v7(),
            kind: "file.written".to_owned(),
            workspace_id: Some(f.workspace),
            subject_type: "file".to_owned(),
            subject_id: Uuid::now_v7(),
            seq: 1,
            actor: "{}".to_owned(),
            data:
                json!({ "volume_id": volume, "path": format!("{path}/{i}.csv"), "version_seq": 1 })
                    .to_string(),
            schema: 1,
        };
        outbox::append(&mut tx, &event).await?;
    }
    tx.commit().await?;
    for _ in 0..20 {
        relay.pass().await?;
    }
    Ok(())
}

/// What the outbox's removal does before it cuts, as if it were `later` from now.
async fn hold_after(f: &Fixture, later: Duration) -> Result<(), Box<dyn Error>> {
    let mut tx = f.db.store.cross_organization().await?;
    let now = jiff::Timestamp::now().checked_add(jiff::SignedDuration::try_from(later)?)?;
    FeedHold.oldest_needed(&mut tx, now).await?;
    tx.commit().await?;
    Ok(())
}

async fn past_the_interval(f: &Fixture) -> Result<(), Box<dyn Error>> {
    exec(
        f,
        "UPDATE runs SET state = CASE state WHEN 'queued' THEN 'succeeded' ELSE state END, \
         ended_at = now(), queued_at = queued_at - interval '61 seconds'",
    )
    .await
}

#[tokio::test]
async fn a_file_behind_more_than_one_batch_of_events_is_read_by_one_pass()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let volumes = OneVolume::new();
    let owner = app_with(&f, &f.owner, &[], None, Arc::clone(&volumes) as _)?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let mut relay = relay(&f);
    created(&owner, &jobs, on_files("load", "/Volumes/c/s/v/in")).await?;

    written_many(&f, &mut relay, volumes.id, "out", 1_100).await?;
    written(&f, &mut relay, volumes.id, "in/a.csv").await?;
    assert_eq!(file_pass(&f, &volumes).await?.fired.len(), 1);
    assert_eq!(texts(&f, FILE_RUNS).await?, [r#"queued ["in/a.csv"]"#]);
    Ok(())
}

#[tokio::test]
async fn a_lost_right_is_written_down_once() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let volumes = OneVolume::new();
    let owner = app_with(&f, &f.owner, &[], None, Arc::clone(&volumes) as _)?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let mut relay = relay(&f);
    created(&owner, &jobs, on_files("load", "/Volumes/c/s/v")).await?;

    volumes.open.store(false, Ordering::SeqCst);
    written(&f, &mut relay, volumes.id, "a.csv").await?;
    assert_eq!(file_pass(&f, &volumes).await?.fired.len(), 1);
    past_the_interval(&f).await?;
    written(&f, &mut relay, volumes.id, "b.csv").await?;
    assert!(file_pass(&f, &volumes).await?.fired.is_empty());
    assert_eq!(texts(&f, FILE_RUNS).await?, ["skipped volume_not_readable"]);

    // Back: the files that arrived meanwhile are gone, the next one starts a run.
    volumes.open.store(true, Ordering::SeqCst);
    written(&f, &mut relay, volumes.id, "c.csv").await?;
    assert_eq!(file_pass(&f, &volumes).await?.fired.len(), 1);
    assert_eq!(texts(&f, FILE_RUNS).await?[1], r#"queued ["c.csv"]"#);
    Ok(())
}

#[tokio::test]
async fn files_removed_unread_leave_one_run_and_an_idle_trigger_none() -> Result<(), Box<dyn Error>>
{
    let f = fixture().await?;
    let volumes = OneVolume::new();
    let owner = app_with(&f, &f.owner, &[], None, Arc::clone(&volumes) as _)?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let mut relay = relay(&f);
    created(&owner, &jobs, on_files("load", "/Volumes/c/s/v/in")).await?;
    let day = Duration::from_secs(25 * 3600);

    written(&f, &mut relay, volumes.id, "out/a.csv").await?;
    hold_after(&f, day).await?;
    assert!(file_pass(&f, &volumes).await?.fired.is_empty());
    assert!(texts(&f, FILE_RUNS).await?.is_empty());

    written(&f, &mut relay, volumes.id, "in/a.csv").await?;
    hold_after(&f, day).await?;
    hold_after(&f, day).await?;
    file_pass(&f, &volumes).await?;
    file_pass(&f, &volumes).await?;
    let runs = texts(&f, FILE_RUNS).await?;
    // The record of the loss does not hold back the files that are still there.
    assert_eq!(runs, ["skipped events_removed", r#"queued ["in/a.csv"]"#]);
    assert_eq!(
        texts(
            &f,
            "SELECT (trigger_ref->>'before' IS NOT NULL)::text FROM runs WHERE state = 'skipped'"
        )
        .await?,
        ["true"]
    );
    Ok(())
}

#[tokio::test]
async fn only_who_may_read_the_volume_sees_the_paths_of_a_run() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let volumes = OneVolume::new();
    let owner = app_with(&f, &f.owner, &[], None, Arc::clone(&volumes) as _)?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let mut relay = relay(&f);
    created(&owner, &jobs, on_files("load", "/Volumes/c/s/v")).await?;
    written(&f, &mut relay, volumes.id, "secret-a.csv").await?;
    file_pass(&f, &volumes).await?;
    written(&f, &mut relay, volumes.id, "secret-b.csv").await?;
    file_pass(&f, &volumes).await?;

    let runs = format!("/api/v1/w/{}/runs", f.ws);
    let run = texts(&f, "SELECT id::text FROM runs").await?;
    let run = RunId::from_uuid(run.first().ok_or("no run")?.parse()?).to_string();
    let one = format!("{runs}/{run}");

    let list = send(&owner, "GET", &runs, None, None).await?;
    let events = send(&owner, "GET", &format!("{one}/events"), None, None).await?;
    for answer in [&list, &events] {
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        let text = answer.body.to_string();
        assert!(!text.contains("secret"), "{text}");
        assert!(text.contains("file_count"), "{text}");
    }

    let read = send(&owner, "GET", &one, None, None).await?;
    assert_eq!(
        read.body["trigger_ref"]["files"],
        json!(["secret-a.csv", "secret-b.csv"]),
        "{}",
        read.body
    );

    volumes.open.store(false, Ordering::SeqCst);
    let closed = send(&owner, "GET", &one, None, None).await?;
    assert_eq!(closed.status, StatusCode::OK, "{}", closed.body);
    assert_eq!(
        closed.body["trigger_ref"]["file_count"], 2,
        "{}",
        closed.body
    );
    assert!(
        !closed.body.to_string().contains("secret"),
        "{}",
        closed.body
    );
    Ok(())
}

#[tokio::test]
async fn two_triggers_on_one_folder_keep_their_own_place_when_reordered()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let volumes = OneVolume::new();
    let owner = app_with(&f, &f.owner, &[], None, Arc::clone(&volumes) as _)?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let csv = json!({"kind": "file_arrived", "path": "/Volumes/c/s/v", "glob": "*.csv"});
    let parquet = json!({"kind": "file_arrived", "path": "/Volumes/c/s/v", "glob": "*.parquet"});
    let mut job = sql_job("load");
    job["definition"]["triggers"] = json!([csv, parquet]);
    let load = created(&owner, &jobs, job.clone()).await?;
    let rows =
        "SELECT concat_ws(' ', id, spec->>'glob', feed_position) FROM job_triggers ORDER BY 1";
    let before = texts(&f, rows).await?;

    job["definition"]["triggers"] = json!([parquet, csv]);
    let version = load["version"].as_u64().ok_or("no version")?;
    let change = json!({ "definition": job["definition"] });
    let patched = send(
        &owner,
        "PATCH",
        &format!("{jobs}/load"),
        Some(change),
        Some(&format!("\"{version}\"")),
    )
    .await?;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.body);
    assert_eq!(texts(&f, rows).await?, before);
    Ok(())
}

/// The files that wait follow their own trigger when the list changes around it.
#[tokio::test]
async fn waiting_files_stay_with_their_trigger_when_the_list_changes() -> Result<(), Box<dyn Error>>
{
    let on = |glob: &str| json!({"kind": "file_arrived", "path": "/Volumes/c/s/v", "glob": glob});
    for (old, new) in [
        (vec!["*.csv"], vec!["*.parquet", "*.csv"]),
        (vec!["*.parquet", "*.csv"], vec!["*.csv"]),
        (vec!["*.parquet", "*.csv"], vec!["*.csv", "*.parquet"]),
    ] {
        let f = fixture().await?;
        let volumes = OneVolume::new();
        let owner = app_with(&f, &f.owner, &[], None, Arc::clone(&volumes) as _)?;
        let jobs = format!("/api/v1/w/{}/jobs", f.ws);
        let mut relay = relay(&f);
        let mut job = sql_job("load");
        job["definition"]["triggers"] = old.iter().map(|g| on(g)).collect();
        let load = created(&owner, &jobs, job.clone()).await?;
        written(&f, &mut relay, volumes.id, "a.csv").await?;

        job["definition"]["triggers"] = new.iter().map(|g| on(g)).collect();
        let version = load["version"].as_u64().ok_or("no version")?;
        let change = json!({ "definition": job["definition"] });
        let patched = send(
            &owner,
            "PATCH",
            &format!("{jobs}/load"),
            Some(change),
            Some(&format!("\"{version}\"")),
        )
        .await?;
        assert_eq!(patched.status, StatusCode::OK, "{}", patched.body);
        file_pass(&f, &volumes).await?;
        assert_eq!(
            texts(&f, FILE_RUNS).await?,
            [r#"queued ["a.csv"]"#],
            "{old:?} -> {new:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn the_longest_file_interval_leaves_a_stop_time_to_read() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let volumes = OneVolume::new();
    let owner = app_with(&f, &f.owner, &[], None, Arc::clone(&volumes) as _)?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    let mut job = on_files("load", "/Volumes/c/s/v");
    job["definition"]["triggers"][0]["min_interval_seconds"] = json!(43_201);
    let refused = send(&owner, "POST", &jobs, Some(job.clone()), None).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    job["definition"]["triggers"][0]["min_interval_seconds"] = json!(43_200);
    created(&owner, &jobs, job).await?;
    Ok(())
}

/// Three whole days of a job whose cron fires at 02:00 in Europe/Berlin.
fn three_days() -> Value {
    json!({"start": "2026-03-01T00:00:00+01:00", "end": "2026-03-04T00:00:00+01:00"})
}

/// The runs of a backfill, oldest step first, as (id, state, `run.date`).
async fn backfill_runs(
    app: &Router,
    ws: &str,
    backfill: &str,
) -> Result<Vec<(String, String, String)>, Box<dyn Error>> {
    let uri = format!("/api/v1/w/{ws}/runs?backfill={backfill}");
    let answer = send(app, "GET", &uri, None, None).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let text = |run: &Value, field: &str| run[field].as_str().unwrap_or_default().to_owned();
    let mut runs: Vec<(String, String, String)> = answer.body["items"]
        .as_array()
        .ok_or("no items")?
        .iter()
        .map(|run| {
            let date = text(&run["parameters"], "run.date");
            (text(run, "id"), text(run, "state"), date)
        })
        .collect();
    runs.sort_by(|a, b| a.2.cmp(&b.2));
    Ok(runs)
}

/// The runs of a backfill take the owner team and the cost tags of the job as they are when each run is made.
#[tokio::test]
async fn a_backfill_run_keeps_the_team_and_tags_its_job_had() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &["run"])?;
    let jobs_uri = format!("/api/v1/w/{}/jobs", f.ws);
    created(&app, &jobs_uri, sql_job("Nightly")).await?;
    let mut admin = f.db.connect_admin().await?;
    for change in [
        "INSERT INTO principals (org_id, id, kind, name, name_key) \
         SELECT org_id, gen_random_uuid(), 'team', 'mine', 'mine' FROM jobs",
        "UPDATE jobs SET owner_team_id = p.id, cost_tags = '{\"project\": \"x\"}' FROM principals p \
         WHERE p.org_id = jobs.org_id AND p.name = 'mine'",
    ] {
        sqlx::query(change).execute(&mut admin).await?;
    }
    let start = format!("{jobs_uri}/Nightly:backfill");
    let accepted = send(&app, "POST", &start, Some(three_days()), None).await?;
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);

    // Two runs are made at once; the third is made after the job lost its team and tags.
    sqlx::query("UPDATE jobs SET owner_team_id = NULL, cost_tags = '{}'")
        .execute(&mut admin)
        .await?;
    sqlx::query("UPDATE runs SET state = 'succeeded', ended_at = now()")
        .execute(&mut admin)
        .await?;
    backfill::pass(&f.db.store).await?;
    let charged: Vec<String> = sqlx::query_scalar(
        "SELECT concat_ws(' ', r.priority, coalesce(p.name, 'none'), r.cost_tags::text) \
         FROM runs r LEFT JOIN principals p ON p.id = r.owner_team_id ORDER BY r.step_start",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(
        charged,
        [
            "backfill mine {\"project\": \"x\"}",
            "backfill mine {\"project\": \"x\"}",
            "backfill none {}"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_backfill_runs_each_step_and_finishes() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &["run"])?;
    let jobs_uri = format!("/api/v1/w/{}/jobs", f.ws);
    created(&app, &jobs_uri, sql_job("Nightly")).await?;
    let start = format!("{jobs_uri}/Nightly:backfill");

    let mut dry = three_days();
    dry["dry_run"] = json!(true);
    let plan = send(&app, "POST", &start, Some(dry), None).await?;
    assert_eq!(plan.status, StatusCode::OK, "{}", plan.body);
    assert_eq!(plan.body["steps_total"], 3, "{}", plan.body);
    assert_eq!(plan.body["runs"], 3, "{}", plan.body);
    assert_eq!(count(&f, "runs").await?, 0);
    assert_eq!(count(&f, "backfills").await?, 0);

    let accepted = send(&app, "POST", &start, Some(three_days()), None).await?;
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
    let list = send(
        &app,
        "GET",
        &format!("{jobs_uri}/Nightly/backfills"),
        None,
        None,
    )
    .await?;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    let id = list.body["items"][0]["id"]
        .as_str()
        .ok_or("no id")?
        .to_owned();
    let uri = format!("/api/v1/w/{}/backfills/{id}", f.ws);

    // Two at a time by default: the third waits for a free place.
    let first = backfill_runs(&app, &f.ws, &id).await?;
    let dates: Vec<&str> = first.iter().map(|run| run.2.as_str()).collect();
    assert_eq!(dates, ["2026-03-01", "2026-03-02"]);
    backfill::pass(&f.db.store).await?;
    assert_eq!(backfill_runs(&app, &f.ws, &id).await?.len(), 2);

    for (run, _, _) in &first {
        end_run(&f, run, "succeeded", "now()").await?;
    }
    backfill::pass(&f.db.store).await?;
    let all = backfill_runs(&app, &f.ws, &id).await?;
    assert_eq!(all.len(), 3);
    assert_eq!(all[2].2, "2026-03-03");
    let running = send(&app, "GET", &uri, None, None).await?;
    assert_eq!(running.body["state"], "running", "{}", running.body);

    end_run(&f, &all[2].0, "succeeded", "now()").await?;
    backfill::pass(&f.db.store).await?;
    let done = send(&app, "GET", &uri, None, None).await?;
    assert_eq!(done.body["state"], "finished", "{}", done.body);
    assert_eq!(done.body["runs"]["succeeded"], 3, "{}", done.body);
    assert!(done.body["ended_at"].is_string(), "{}", done.body);

    // A second backfill of the range finds every step done.
    let mut again = three_days();
    again["skip_succeeded"] = json!(true);
    again["dry_run"] = json!(true);
    let plan = send(&app, "POST", &start, Some(again), None).await?;
    assert_eq!(plan.body["succeeded_steps"], 3, "{}", plan.body);
    assert_eq!(plan.body["runs"], 0, "{}", plan.body);

    // Without `skip_succeeded` they are listed and run again.
    let mut listed = three_days();
    listed["dry_run"] = json!(true);
    let plan = send(&app, "POST", &start, Some(listed), None).await?;
    assert_eq!(plan.body["succeeded_steps"], 3, "{}", plan.body);
    assert_eq!(plan.body["runs"], 3, "{}", plan.body);
    Ok(())
}

/// Starts a backfill of `range` of the job `Nightly`; its id.
async fn backfilled(app: &Router, ws: &str, range: Value) -> Result<String, Box<dyn Error>> {
    let jobs = format!("/api/v1/w/{ws}/jobs/Nightly");
    let accepted = send(app, "POST", &format!("{jobs}:backfill"), Some(range), None).await?;
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
    let list = send(app, "GET", &format!("{jobs}/backfills"), None, None).await?;
    Ok(list.body["items"][0]["id"]
        .as_str()
        .ok_or("no id")?
        .to_owned())
}

async fn cancels_audited(f: &Fixture) -> Result<i64, Box<dyn Error>> {
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM audit_records WHERE action = 'backfill.cancel'")
            .fetch_one(&mut *tx)
            .await?,
    )
}

#[tokio::test]
async fn a_cancel_ends_waiting_runs_and_a_second_one_is_recorded_only_when_it_adds_force()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &["run"])?;
    let jobs_uri = format!("/api/v1/w/{}/jobs", f.ws);
    created(&app, &jobs_uri, sql_job("Nightly")).await?;
    let id = backfilled(&app, &f.ws, three_days()).await?;
    let runs = backfill_runs(&app, &f.ws, &id).await?;
    start(&f, &runs[0].0).await?;
    end_run(&f, &runs[1].0, "waiting", "NULL").await?;

    let cancel = format!("/api/v1/w/{}/backfills/{id}:cancel", f.ws);
    let first = send(&app, "POST", &cancel, Some(json!({})), None).await?;
    assert_eq!(first.body["state"], "stopping", "{}", first.body);
    assert_eq!(first.body["runs"]["cancelled"], 1, "{}", first.body);
    assert_eq!(cancels_audited(&f).await?, 1);
    send(&app, "POST", &cancel, Some(json!({})), None).await?;
    assert_eq!(cancels_audited(&f).await?, 1);

    for _ in 0..2 {
        let forced = send(&app, "POST", &cancel, Some(json!({"force": true})), None).await?;
        assert_eq!(forced.status, StatusCode::OK, "{}", forced.body);
    }
    assert_eq!(cancels_audited(&f).await?, 2);
    Ok(())
}

#[tokio::test]
async fn a_job_has_at_most_five_backfills_that_are_not_over() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &["run"])?;
    let jobs_uri = format!("/api/v1/w/{}/jobs", f.ws);
    created(&app, &jobs_uri, sql_job("Nightly")).await?;
    for _ in 0..5 {
        backfilled(&app, &f.ws, three_days()).await?;
    }
    let start = format!("{jobs_uri}/Nightly:backfill");
    let refused = send(&app, "POST", &start, Some(three_days()), None).await?;
    assert_eq!(
        refused.body["error"]["class"], "KRISHIV_JOB_LIMIT_EXCEEDED",
        "{}",
        refused.body
    );
    let mut dry = three_days();
    dry["dry_run"] = json!(true);
    let plan = send(&app, "POST", &start, Some(dry), None).await?;
    assert_eq!(plan.status, StatusCode::OK, "{}", plan.body);
    assert_eq!(count(&f, "backfills").await?, 5);
    Ok(())
}

#[tokio::test]
async fn a_job_with_a_backfill_that_is_not_over_is_deleted_only_with_its_runs_cancelled()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &["run"])?;
    let jobs_uri = format!("/api/v1/w/{}/jobs", f.ws);
    created(&app, &jobs_uri, sql_job("Nightly")).await?;
    let id = backfilled(&app, &f.ws, three_days()).await?;
    // No run is active, but the third step is still to start.
    for (run, _, _) in backfill_runs(&app, &f.ws, &id).await? {
        end_run(&f, &run, "succeeded", "now()").await?;
    }

    let job = format!("{jobs_uri}/Nightly");
    let refused = send(&app, "DELETE", &job, None, Some("\"1\"")).await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert!(refused.body.to_string().contains(&id), "{}", refused.body);
    let forced = format!("{job}?cancel_runs=true");
    let deleted = send(&app, "DELETE", &forced, None, Some("\"1\"")).await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert_eq!(cancels_audited(&f).await?, 1);
    backfill::pass(&f.db.store).await?;
    let uri = format!("/api/v1/w/{}/backfills/{id}", f.ws);
    // A deleted job's backfill is read through the workspace grant.
    let reader = self::app(&f, &f.owner, &["read"])?;
    let kept = send(&reader, "GET", &uri, None, None).await?;
    assert_eq!(kept.body["state"], "stopped", "{}", kept.body);
    assert_eq!(count(&f, "runs").await?, 2);

    // Its backfills are still listed by the job's id, and cancelling one needs RUN.
    let job_id = kept.body["job_id"].as_str().ok_or("no job id")?;
    let list = format!("{jobs_uri}/{job_id}/backfills");
    let listed = send(&reader, "GET", &list, None, None).await?;
    assert_eq!(listed.body["items"][0]["id"], id, "{}", listed.body);
    let hidden = send(&app, "GET", &list, None, None).await?;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.body);
    let cancel = format!("{uri}:cancel");
    let unseen = send(&app, "POST", &cancel, None, None).await?;
    assert_eq!(unseen.status, StatusCode::NOT_FOUND, "{}", unseen.body);
    assert!(
        unseen
            .body
            .to_string()
            .contains("KRISHIV_JOB_BACKFILL_NOT_FOUND"),
        "{}",
        unseen.body
    );
    let denied = send(&reader, "POST", &cancel, None, None).await?;
    assert_eq!(denied.status, StatusCode::FORBIDDEN, "{}", denied.body);
    let runner = self::app(&f, &f.owner, &["read", "run"])?;
    let ended = send(&runner, "POST", &cancel, None, None).await?;
    assert_eq!(ended.status, StatusCode::OK, "{}", ended.body);
    Ok(())
}

#[tokio::test]
async fn a_repair_of_a_backfill_run_opens_its_backfill_again() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &["run"])?;
    let jobs_uri = format!("/api/v1/w/{}/jobs", f.ws);
    created(&app, &jobs_uri, sql_job("Nightly")).await?;
    let day = json!({"start": "2026-03-01T00:00:00+01:00", "end": "2026-03-02T00:00:00+01:00"});
    let id = backfilled(&app, &f.ws, day).await?;
    let run = backfill_runs(&app, &f.ws, &id).await?.remove(0).0;
    let uri = format!("/api/v1/w/{}/backfills/{id}", f.ws);
    end_run(&f, &run, "failed", "now()").await?;
    backfill::pass(&f.db.store).await?;
    let done = send(&app, "GET", &uri, None, None).await?;
    assert_eq!(done.body["state"], "finished", "{}", done.body);

    let repair = format!("/api/v1/w/{}/runs/{run}:repair", f.ws);
    let repaired = send(&app, "POST", &repair, None, None).await?;
    assert_eq!(repaired.status, StatusCode::ACCEPTED, "{}", repaired.body);
    let open = send(&app, "GET", &uri, None, None).await?;
    assert_eq!(open.body["state"], "running", "{}", open.body);
    assert!(open.body["ended_at"].is_null(), "{}", open.body);

    end_run(&f, &run, "succeeded", "now()").await?;
    backfill::pass(&f.db.store).await?;
    let again = send(&app, "GET", &uri, None, None).await?;
    assert_eq!(again.body["state"], "finished", "{}", again.body);
    assert_eq!(again.body["runs"]["succeeded"], 1, "{}", again.body);
    Ok(())
}

#[tokio::test]
async fn a_repaired_backfill_ends_after_its_operation_was_removed() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &["run"])?;
    let jobs_uri = format!("/api/v1/w/{}/jobs", f.ws);
    created(&app, &jobs_uri, sql_job("Nightly")).await?;
    let day = json!({"start": "2026-03-01T00:00:00+01:00", "end": "2026-03-02T00:00:00+01:00"});
    let id = backfilled(&app, &f.ws, day).await?;
    let run = backfill_runs(&app, &f.ws, &id).await?.remove(0).0;
    let uri = format!("/api/v1/w/{}/backfills/{id}", f.ws);
    end_run(&f, &run, "failed", "now()").await?;
    backfill::pass(&f.db.store).await?;
    let done = send(&app, "GET", &uri, None, None).await?;
    assert_eq!(done.body["state"], "finished", "{}", done.body);

    let repair = format!("/api/v1/w/{}/runs/{run}:repair", f.ws);
    let repaired = send(&app, "POST", &repair, None, None).await?;
    assert_eq!(repaired.status, StatusCode::ACCEPTED, "{}", repaired.body);
    let open = send(&app, "GET", &uri, None, None).await?;
    assert_eq!(open.body["state"], "running", "{}", open.body);
    assert!(open.body["ended_at"].is_null(), "{}", open.body);

    end_run(&f, &run, "succeeded", "now()").await?;
    let mut tx = f.db.store.workspace(f.org, f.workspace).await?;
    sqlx::query("DELETE FROM operations")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    backfill::pass(&f.db.store).await?;
    let again = send(&app, "GET", &uri, None, None).await?;
    assert_eq!(again.body["state"], "finished", "{}", again.body);
    assert_eq!(again.body["runs"]["succeeded"], 1, "{}", again.body);
    Ok(())
}

#[tokio::test]
async fn a_forced_delete_stops_a_backfill_once_its_running_run_ends() -> Result<(), Box<dyn Error>>
{
    let f = fixture().await?;
    let app = app(&f, &f.owner, &["run"])?;
    let jobs_uri = format!("/api/v1/w/{}/jobs", f.ws);
    created(&app, &jobs_uri, sql_job("Nightly")).await?;
    let id = backfilled(&app, &f.ws, three_days()).await?;
    let run = backfill_runs(&app, &f.ws, &id).await?.remove(0).0;
    start(&f, &run).await?;

    let forced = format!("{jobs_uri}/Nightly?cancel_runs=true");
    let deleted = send(&app, "DELETE", &forced, None, Some("\"1\"")).await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    let uri = format!("/api/v1/w/{}/backfills/{id}", f.ws);
    // A deleted job's backfill is read through the workspace grant only, as its runs are.
    let hidden = send(&app, "GET", &uri, None, None).await?;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.body);
    assert!(
        hidden
            .body
            .to_string()
            .contains("KRISHIV_JOB_BACKFILL_NOT_FOUND"),
        "{}",
        hidden.body
    );
    let reader = self::app(&f, &f.owner, &["read"])?;
    let stopping = send(&reader, "GET", &uri, None, None).await?;
    assert_eq!(stopping.body["state"], "stopping", "{}", stopping.body);

    end_run(&f, &run, "cancelled", "now()").await?;
    backfill::pass(&f.db.store).await?;
    let stopped = send(&reader, "GET", &uri, None, None).await?;
    assert_eq!(stopped.body["state"], "stopped", "{}", stopped.body);
    Ok(())
}

#[tokio::test]
async fn cancelling_a_backfill_ends_its_queued_runs_and_starts_no_more()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &["run"])?;
    let jobs_uri = format!("/api/v1/w/{}/jobs", f.ws);
    created(&app, &jobs_uri, sql_job("Nightly")).await?;
    let start = format!("{jobs_uri}/Nightly:backfill");
    let accepted = send(&app, "POST", &start, Some(three_days()), None).await?;
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
    let list = send(
        &app,
        "GET",
        &format!("{jobs_uri}/Nightly/backfills"),
        None,
        None,
    )
    .await?;
    let id = list.body["items"][0]["id"]
        .as_str()
        .ok_or("no id")?
        .to_owned();

    let cancel = format!("/api/v1/w/{}/backfills/{id}:cancel", f.ws);
    let cancelled = send(&app, "POST", &cancel, Some(json!({})), None).await?;
    assert_eq!(cancelled.status, StatusCode::OK, "{}", cancelled.body);
    assert_eq!(cancelled.body["state"], "stopped", "{}", cancelled.body);
    assert_eq!(cancelled.body["runs"]["cancelled"], 2, "{}", cancelled.body);
    backfill::pass(&f.db.store).await?;
    assert_eq!(count(&f, "runs").await?, 2);

    // Cancelling an ended backfill changes nothing.
    let again = send(&app, "POST", &cancel, Some(json!({})), None).await?;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(again.body["state"], "stopped", "{}", again.body);
    Ok(())
}

#[tokio::test]
async fn a_backfill_refuses_a_bad_range_and_an_unknown_id() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &["run"])?;
    let jobs_uri = format!("/api/v1/w/{}/jobs", f.ws);
    created(&app, &jobs_uri, sql_job("Nightly")).await?;
    let start = format!("{jobs_uri}/Nightly:backfill");
    let day = "2026-03-01T00:00:00Z";
    for body in [
        json!({}),
        json!({"start": day, "end": day}),
        json!({"start": "yesterday", "end": day}),
        json!({"start": "2026-02-28T00:00:00.5Z", "end": day}),
        json!({"start": day, "end": "2026-03-02T00:00:00Z", "max_concurrency": 51}),
        json!({"start": day, "end": "2026-03-02T00:00:00Z", "step": "often"}),
    ] {
        let answer = send(&app, "POST", &start, Some(body.clone()), None).await?;
        assert_eq!(
            answer.status,
            StatusCode::BAD_REQUEST,
            "{body}: {}",
            answer.body
        );
    }
    let body = json!({"start": day, "end": "2026-04-01T00:00:00Z", "step": "1m"});
    let answer = send(&app, "POST", &start, Some(body), None).await?;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
    assert!(
        answer
            .body
            .to_string()
            .contains("KRISHIV_JOB_BACKFILL_TOO_LARGE"),
        "{}",
        answer.body
    );
    let unknown = format!("/api/v1/w/{}/backfills/nothing", f.ws);
    let answer = send(&app, "GET", &unknown, None, None).await?;
    assert_eq!(answer.status, StatusCode::NOT_FOUND, "{}", answer.body);
    assert!(
        answer
            .body
            .to_string()
            .contains("KRISHIV_JOB_BACKFILL_NOT_FOUND"),
        "{}",
        answer.body
    );
    assert_eq!(count(&f, "backfills").await?, 0);
    Ok(())
}

/// The plan of a backfill of `range` of the job `name`.
async fn plan_of(
    app: &Router,
    ws: &str,
    name: &str,
    mut range: Value,
) -> Result<Value, Box<dyn Error>> {
    range["dry_run"] = json!(true);
    let uri = format!("/api/v1/w/{ws}/jobs/{name}:backfill");
    let plan = send(app, "POST", &uri, Some(range), None).await?;
    assert_eq!(plan.status, StatusCode::OK, "{}", plan.body);
    Ok(plan.body)
}

#[tokio::test]
async fn a_backfill_needs_run_on_the_job_and_a_range() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let owner = app(&f, &f.owner, &[])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    created(&owner, &jobs, sql_job("Nightly")).await?;
    let start = format!("{jobs}/Nightly:backfill");

    let reader = app(&f, &f.other, &["read"])?;
    let refused = send(&reader, "POST", &start, Some(three_days()), None).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert!(
        refused
            .body
            .to_string()
            .contains("Backfilling this job needs RUN"),
        "{}",
        refused.body
    );

    let empty = send(&owner, "POST", &start, None, None).await?;
    assert_eq!(empty.status, StatusCode::BAD_REQUEST, "{}", empty.body);
    assert!(empty.body.to_string().contains("start"), "{}", empty.body);
    assert_eq!(count(&f, "backfills").await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_plan_says_how_the_cron_fires_were_used_and_has_no_estimate_without_runs()
-> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &["run"])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    for (name, triggers) in [
        ("by_hand", json!([])),
        // Mondays: of 1 to 3 March 2026, only the 2nd.
        (
            "weekly",
            json!([{"kind": "cron", "expression": "0 2 * * 1", "time_zone": "Europe/Berlin"}]),
        ),
        (
            "minutely",
            json!([{"kind": "cron", "expression": "* * * * *", "time_zone": "UTC"}]),
        ),
    ] {
        let mut job = sql_job(name);
        job["definition"]["triggers"] = triggers;
        created(&app, &jobs, job).await?;
    }

    let plan = plan_of(&app, &f.ws, "by_hand", three_days()).await?;
    assert_eq!(plan["fire_match"], "no_cron", "{plan}");
    assert!(plan["steps_without_fire"].is_null(), "{plan}");
    assert!(plan["estimate"].is_null(), "{plan}");

    let plan = plan_of(&app, &f.ws, "weekly", three_days()).await?;
    assert_eq!(plan["fire_match"], "used", "{plan}");
    assert_eq!(plan["steps_without_fire"], 2, "{plan}");

    // Over 100,000 fires: they are not looked at.
    let long = json!({"start": "2026-01-01T00:00:00Z", "end": "2026-04-01T00:00:00Z"});
    let plan = plan_of(&app, &f.ws, "minutely", long).await?;
    assert_eq!(plan["fire_match"], "skipped_too_many_fires", "{plan}");
    assert!(plan["steps_without_fire"].is_null(), "{plan}");
    assert_eq!(plan["runs"], 90, "{plan}");
    Ok(())
}

#[tokio::test]
async fn a_plan_estimates_from_the_runs_that_succeeded() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &["run"])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    created(&app, &jobs, sql_job("Nightly")).await?;
    let run = run_now(&app, &format!("{jobs}/Nightly")).await?;
    start(&f, &run).await?;
    end_run(&f, &run, "succeeded", "started_at + interval '90 s'").await?;
    // A longer run that failed does not count.
    let failed = run_now(&app, &format!("{jobs}/Nightly")).await?;
    start(&f, &failed).await?;
    end_run(&f, &failed, "failed", "started_at + interval '600 s'").await?;

    // Three runs of 90 seconds, two at a time.
    let plan = plan_of(&app, &f.ws, "Nightly", three_days()).await?;
    assert_eq!(plan["estimate"]["duration_seconds"], 135, "{plan}");
    assert_eq!(plan["estimate"]["basis_runs"], 1, "{plan}");
    Ok(())
}

#[tokio::test]
async fn the_backfills_of_a_job_are_paged_newest_first() -> Result<(), Box<dyn Error>> {
    let f = fixture().await?;
    let app = app(&f, &f.owner, &["run"])?;
    let jobs = format!("/api/v1/w/{}/jobs", f.ws);
    created(&app, &jobs, sql_job("Nightly")).await?;
    let older = backfilled(&app, &f.ws, three_days()).await?;
    let newer = backfilled(&app, &f.ws, three_days()).await?;
    assert_ne!(older, newer);

    let list = format!("{jobs}/Nightly/backfills?page_size=1");
    let first = send(&app, "GET", &list, None, None).await?;
    assert_eq!(first.body["items"][0]["id"], newer, "{}", first.body);
    let token = first.body["next_page_token"].as_str().ok_or("no token")?;
    let next = format!("{list}&page_token={token}");
    let second = send(&app, "GET", &next, None, None).await?;
    assert_eq!(second.body["items"][0]["id"], older, "{}", second.body);
    assert!(second.body["next_page_token"].is_null(), "{}", second.body);

    let bad = format!("{list}&page_token=nonsense");
    let refused = send(&app, "GET", &bad, None, None).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    Ok(())
}
