// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The parts of the job routes that a list page needs, over HTTP on a real Postgres: the list's search and filters,
//! what a grant on one job opens, the check of a definition, and the tasks of several runs.

use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_jobs::backfill::{backfill_entries, mount_backfills};
use krishiv_platform_jobs::check::{check_entries, mount_check};
use krishiv_platform_jobs::fires::{fire_entries, mount_fires};
use krishiv_platform_jobs::granted::{ForgetFuture, Granted, GrantedFuture, JobGrants};
use krishiv_platform_jobs::jobs::{Jobs, job_entries, mount_jobs};
use krishiv_platform_jobs::run_tasks::{mount_run_tasks, run_tasks_entries};
use krishiv_platform_jobs::runs::{mount_runs, run_entries};
use krishiv_platform_store::TenantTx;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{JobId, PlatformId, RunId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

#[expect(dead_code, reason = "helpers shared by the test binaries")]
mod common;
use common::{TestResult, Workspace, exec_with, workspace};

struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _: &'a Caller,
        _: &'static str,
        _: &'static str,
        _: &'static RouteEntry,
        _: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// No role gives anything on jobs.
struct HoldsNothing;

impl HoldsCheck for HoldsNothing {
    fn holds<'a>(
        &'a self,
        _: &'a Caller,
        _: &'static str,
        _: &'static str,
        _: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async { Ok(false) })
    }
}

/// Grants of (principal, verb, job), and the jobs forgotten.
#[derive(Default)]
struct Grants {
    rows: Mutex<Vec<(Uuid, &'static str, Uuid)>>,
    forgotten: Mutex<Vec<Uuid>>,
}

impl JobGrants for Grants {
    fn granted<'a>(&'a self, caller: &'a Caller, verb: &'static str, _: Uuid) -> GrantedFuture<'a> {
        let jobs = self
            .rows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(who, what, _)| *who == caller.principal_id && *what == verb)
            .map(|(_, _, job)| *job)
            .collect();
        Box::pin(async move { Ok(Granted::Only(jobs)) })
    }

    fn forget<'a>(&'a self, _: &'a mut TenantTx, _: Uuid, _: Uuid, job: Uuid) -> ForgetFuture<'a> {
        self.forgotten
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(job);
        Box::pin(async { Ok(()) })
    }
}

struct Fixture {
    db: TestDb,
    w: Workspace,
    grants: Arc<Grants>,
}

impl Fixture {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let w = workspace(&db, None, "w").await?;
        Ok(Self {
            db,
            w,
            grants: Arc::default(),
        })
    }

    /// The routes, as principal `who` calls them.
    fn app(&self, who: Uuid) -> Result<App, Box<dyn Error>> {
        let mut entries = job_entries();
        entries.extend(run_entries());
        entries.extend(run_tasks_entries());
        entries.extend(check_entries());
        entries.extend(fire_entries());
        entries.extend(backfill_entries());
        let table = RouteTable::new(entries).map_err(|p| format!("{p:?}"))?;
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Allow))
            .authenticate(Extension(Caller {
                org_id: self.w.org,
                principal_id: who,
            }));
        let jobs = Jobs::new(
            self.db.store.clone(),
            Arc::new(HoldsNothing),
            Arc::new(Metrics::new()),
        )
        .with_grants(self.grants.clone());
        let router = mount_runs(mount_jobs(router, &jobs)?, &jobs)?;
        let router = mount_check(mount_run_tasks(router, &jobs)?)?;
        let router = mount_backfills(router, &jobs)?;
        Ok(App {
            router: mount_fires(router, &jobs)?.finish((), FrameConfig::default())?,
            base: format!("/api/v1/w/{}", WorkspaceId::from_uuid(self.w.ws)),
        })
    }

    fn grant(&self, who: Uuid, verb: &'static str, job: Uuid) {
        self.grants
            .rows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((who, verb, job));
    }

    /// Ends `run` in `state`.
    async fn end(&self, run: Uuid, state: &str) -> TestResult {
        exec_with(
            &self.db,
            self.w,
            "UPDATE runs SET state = $2, ended_at = now() WHERE id = $1::uuid",
            &[&run.to_string(), state],
        )
        .await
    }

    /// Adds an attempt of `task` in `run`, or sets its state: the run starts with the first attempt of each root task.
    async fn attempt(&self, run: Uuid, task: &str, pass: i32, n: i32, state: &str) -> TestResult {
        exec_with(
            &self.db,
            self.w,
            "INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, \
                                        task_kind, job_version_id) \
             SELECT org_id, workspace_id, id, $2, $3::int, $4::int, $5, 'sql', job_version_id FROM runs \
             WHERE id = $1::uuid \
             ON CONFLICT (org_id, workspace_id, run_id, task_key, repair_pass, attempt) \
             DO UPDATE SET state = EXCLUDED.state",
            &[
                &run.to_string(),
                task,
                &pass.to_string(),
                &n.to_string(),
                state,
            ],
        )
        .await
    }
}

struct App {
    router: Router,
    base: String,
}

impl App {
    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let request = Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.base));
        let request = match body {
            Some(body) => request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))?,
            None => request.body(Body::empty())?,
        };
        let response = self.router.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, body))
    }

    /// Creates job `name`; its id.
    async fn create(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let (status, body) = self.send("POST", "/jobs", Some(job(name))).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        Ok(body["id"]
            .as_str()
            .ok_or("no id")?
            .parse::<JobId>()?
            .as_uuid())
    }

    /// Runs `job`; the run's id.
    async fn run(&self, job: &str) -> Result<Uuid, Box<dyn Error>> {
        let (status, body) = self.send("POST", &format!("/jobs/{job}:run"), None).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        Ok(body["id"]
            .as_str()
            .ok_or("no id")?
            .parse::<RunId>()?
            .as_uuid())
    }

    /// The names the list answers for `query`.
    async fn names(&self, query: &str) -> Result<Vec<String>, Box<dyn Error>> {
        let (status, body) = self.send("GET", &format!("/jobs{query}"), None).await?;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        Ok(body["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|job| job["name"].as_str().map(str::to_owned))
            .collect())
    }
}

fn job(name: &str) -> Value {
    json!({
        "name": name,
        "definition": {
            "tasks": [{"key": "load", "kind": "sql", "statements": ["SELECT 1"]}],
            "triggers": [{"kind": "cron", "expression": "0 2 * * *", "time_zone": "UTC"}]
        }
    })
}

#[tokio::test]
async fn the_list_is_filtered_by_the_compute_of_the_current_version() -> TestResult {
    let f = Fixture::new().await?;
    let app = f.app(Uuid::new_v4())?;
    for (name, compute) in [
        ("default", None),
        ("shared", Some("shared:etl")),
        ("longer", Some("shared:etl_eu")),
    ] {
        let mut body = job(name);
        if let Some(compute) = compute {
            body["definition"]["compute"] = json!(compute);
        }
        let (status, body) = app.send("POST", "/jobs", Some(body)).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    assert_eq!(app.names("?compute=shared:etl").await?, ["shared"]);
    assert_eq!(app.names("?compute=auto").await?, ["default"]);
    assert_eq!(
        app.names("?compute=shared:none").await?,
        Vec::<String>::new()
    );
    assert_eq!(
        app.names("?compute=shared:etl&q=long").await?,
        Vec::<String>::new()
    );
    Ok(())
}

#[tokio::test]
async fn the_list_is_searched_by_name_and_filtered_by_result_and_pause() -> TestResult {
    let f = Fixture::new().await?;
    let app = f.app(Uuid::new_v4())?;
    for name in ["Orders", "orders_eu", "50%_off", "refunds"] {
        app.create(name).await?;
    }
    assert_eq!(app.names("?q=ORD").await?, ["orders_eu", "Orders"]);
    assert_eq!(app.names("?q=rders").await?, Vec::<String>::new());
    // `%` and `_` stand for themselves.
    assert_eq!(app.names("?q=50%25_").await?, ["50%_off"]);
    assert_eq!(app.names("?q=%25").await?, Vec::<String>::new());

    f.end(app.run("Orders").await?, "failed").await?;
    f.end(app.run("Orders").await?, "skipped").await?;
    f.end(app.run("refunds").await?, "succeeded").await?;
    assert_eq!(app.names("?last_result=failed").await?, ["Orders"]);
    assert_eq!(app.names("?last_result=succeeded").await?, ["refunds"]);
    let (status, _) = app.send("GET", "/jobs?last_result=skipped", None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = app.send("GET", "/jobs/refunds", None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["next_run_at"].is_string(), "{body}");
    let (status, body) = app.send("POST", "/jobs/refunds:pause", None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(app.names("?paused=true").await?, ["refunds"]);
    assert_eq!(
        app.names("?paused=false&q=o").await?,
        ["orders_eu", "Orders"]
    );
    let (_, body) = app.send("GET", "/jobs/refunds", None).await?;
    assert!(body["next_run_at"].is_null(), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_grant_opens_one_job_and_only_for_its_verb() -> TestResult {
    let f = Fixture::new().await?;
    let guest_id = Uuid::new_v4();
    let (owner, guest) = (f.app(Uuid::new_v4())?, f.app(guest_id)?);
    let shared = owner.create("shared").await?;
    let private = owner.create("private").await?;
    guest.create("own").await?;
    // RUN without READ leaves the job hidden.
    f.grant(guest_id, "run", private);
    let (status, _) = guest.send("POST", "/jobs/private:run", None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let run = RunId::from_uuid(owner.run("shared").await?);
    let hidden = RunId::from_uuid(owner.run("private").await?);
    assert_eq!(guest.names("").await?, ["own"]);

    f.grant(guest_id, "read", shared);
    assert_eq!(guest.names("").await?, ["own", "shared"]);
    assert_eq!(guest.names("?shared=with_me").await?, ["shared"]);
    let (status, _) = guest.send("GET", "/jobs/private", None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = guest.send("GET", &format!("/runs/{run}"), None).await?;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = guest.send("GET", &format!("/runs/{hidden}"), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, runs) = guest.send("GET", "/runs", None).await?;
    assert_eq!(runs["items"].as_array().map(Vec::len), Some(1), "{runs}");

    // READ is not RUN, nor WRITE.
    let (status, _) = guest.send("POST", "/jobs/shared:run", None).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let rename = Some(json!({"name": "mine"}));
    let (status, _) = guest.send("PATCH", "/jobs/shared", rename).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let range =
        json!({"start": "2026-03-01T00:00:00Z", "end": "2026-03-02T00:00:00Z", "step": "1d"});
    let (status, _) = guest
        .send("POST", "/jobs/shared:backfill", Some(range.clone()))
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    f.grant(guest_id, "run", shared);
    guest.run("shared").await?;
    let (status, body) = guest
        .send("POST", "/jobs/shared:backfill", Some(range))
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let (status, list) = guest.send("GET", "/jobs/shared/backfills", None).await?;
    assert_eq!(status, StatusCode::OK, "{list}");
    let backfill = list["items"][0]["id"].as_str().ok_or("no backfill")?;
    let path = format!("/backfills/{backfill}");
    let (status, body) = guest.send("GET", &path, None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Without a grant on the job, its backfill is absent.
    let stranger = f.app(Uuid::new_v4())?;
    let (status, _) = stranger.send("GET", &path, None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let cancel = format!("{path}:cancel");
    let (status, _) = stranger.send("POST", &cancel, Some(json!({}))).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = guest.send("POST", &cancel, Some(json!({}))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    f.grant(guest_id, "write", shared);
    let rename = Some(json!({"name": "renamed"}));
    let (status, body) = guest.send("PATCH", "/jobs/shared", rename).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    // WRITE is not MANAGE.
    let (status, _) = guest.send("DELETE", "/jobs/renamed", None).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = owner
        .send("DELETE", "/jobs/renamed?cancel_runs=true", None)
        .await?;
    assert!(status.is_success(), "{status}: {body}");
    assert_eq!(
        *f.grants
            .forgotten
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
        [shared]
    );
    Ok(())
}

#[tokio::test]
async fn a_check_answers_what_a_save_would_and_saves_nothing() -> TestResult {
    let f = Fixture::new().await?;
    let app = f.app(Uuid::new_v4())?;
    let check = |definition: Value| {
        let body = Some(json!({"definition": definition}));
        app.send("POST", "/job-definitions/check", body)
    };
    let (status, body) = check(job("x")["definition"].clone()).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"problems": []}));

    let cycle = json!({"tasks": [
        {"key": "a", "kind": "sql", "statements": ["SELECT 1"], "after": ["b"]},
        {"key": "b", "kind": "sql", "statements": ["SELECT 1"], "after": ["a"]}
    ]});
    let (status, body) = check(cycle.clone()).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let field = body["problems"][0]["field"].as_str().unwrap_or_default();
    assert!(field.starts_with("/definition/tasks"), "{body}");
    let (status, _) = app
        .send(
            "POST",
            "/jobs",
            Some(json!({"name": "x", "definition": cycle})),
        )
        .await?;
    assert!(status.is_client_error());
    assert_eq!(app.names("").await?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn the_tasks_of_several_runs_come_in_one_answer_with_their_latest_attempt() -> TestResult {
    let f = Fixture::new().await?;
    let guest_id = Uuid::new_v4();
    let (owner, guest) = (f.app(Uuid::new_v4())?, f.app(guest_id)?);
    let shared = owner.create("shared").await?;
    owner.create("private").await?;
    let (first, second) = (owner.run("shared").await?, owner.run("private").await?);
    f.attempt(first, "load", 0, 1, "failed").await?;
    f.attempt(first, "load", 0, 2, "failed").await?;
    f.attempt(first, "load", 1, 1, "succeeded").await?;
    f.attempt(first, "check", 0, 1, "failed").await?;
    let (a, b) = (RunId::from_uuid(first), RunId::from_uuid(second));
    let missing = RunId::from_uuid(Uuid::new_v4());
    let path = format!("/runs/tasks?runs={b},{missing},{a}");

    let (status, body) = owner.send("GET", &path, None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().ok_or("no items")?;
    assert_eq!(items.len(), 2, "{body}");
    // Nothing ran the second run: it has the pending attempt of its root task and nothing of the first run's.
    assert_eq!(items[0]["run_id"], b.to_string());
    let untouched: Vec<String> = items[0]["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| format!("{} {} {}", t["task_key"], t["state"], t["repair_pass"]))
        .collect();
    assert_eq!(untouched, ["\"load\" \"pending\" 0"], "{body}");
    assert_eq!(items[1]["run_id"], a.to_string());
    let states: Vec<String> = items[1]["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| format!("{} {}", t["state"], t["repair_pass"]))
        .collect();
    assert_eq!(states, ["\"failed\" 0", "\"succeeded\" 1"], "{body}");

    let (_, body) = guest.send("GET", &path, None).await?;
    assert_eq!(body, json!({"items": []}));
    f.grant(guest_id, "read", shared);
    let (_, body) = guest.send("GET", &path, None).await?;
    assert_eq!(body["items"].as_array().map(Vec::len), Some(1), "{body}");
    assert_eq!(body["items"][0]["run_id"], a.to_string());

    let (status, _) = owner.send("GET", "/runs/tasks", None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    Ok(())
}
