// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `run_job` task on a real Postgres (the jobs specification, section 5;
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`): the runner starts a run of another job and waits, the child's tasks claimed
//! and ended as the loops do.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_jobs::dispatch::{Claim, Dispatch, WORKSPACE_RUNNING};
use krishiv_platform_jobs::jobs::Jobs;
use krishiv_platform_jobs::loops::TaskRunner as _;
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_jobs::outcome::End;
use krishiv_platform_jobs::reaper::{Reaper, Taken};
use krishiv_platform_jobs::run_job_task::{ChildRunRunner, MAX_DEPTH};
use krishiv_platform_jobs::runs::{mount_runs, run_entries};
use krishiv_platform_jobs::sql_task::Timing;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId, RunId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

#[expect(dead_code, reason = "helpers shared by the test binaries")]
mod common;
#[expect(dead_code, reason = "helpers shared by the test binaries")]
#[path = "common/run.rs"]
mod run;

use common::{TestResult, Workspace, exec, texts, uncounted};
use run::{COPY, OneCompute, executor, failure, run, sql};

const OTHER: Uuid = Uuid::from_u128(2);
const RUNS: &str =
    "SELECT concat_ws(' ', job_name, state, trigger_kind) FROM runs ORDER BY job_name, id";
const PARENT_TASK: &str =
    "SELECT concat_ws(' ', state, error_class) FROM task_attempts WHERE task_key = 'call'";
const PARENT_ERROR: &str = "SELECT error_message FROM task_attempts WHERE task_key = 'call'";

/// Holds the listed verbs on every job.
struct Holds(&'static [&'static str]);

impl HoldsCheck for Holds {
    fn holds<'a>(
        &'a self,
        _caller: &'a Caller,
        verb: &'static str,
        _resource_kind: &'static str,
        _params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        let held = self.0.contains(&verb);
        Box::pin(async move { Ok(held) })
    }
}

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

/// `GET /runs/{run}/tasks`, as someone who may read every job.
async fn tasks_of(db: &TestDb, w: Workspace, run: Uuid) -> Result<Value, Box<dyn Error>> {
    let table = RouteTable::new(run_entries()).map_err(|p| format!("{p:?}"))?;
    let caller = Caller {
        org_id: w.org,
        principal_id: Uuid::new_v4(),
    };
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Allow))
        .authenticate(Extension(caller));
    let jobs = Jobs::new(
        db.store.clone(),
        Arc::new(Holds(&["read"])),
        Arc::new(krishiv_platform_telemetry::metrics::Metrics::new()),
    );
    let app: Router = mount_runs(router, &jobs)?.finish((), FrameConfig::default())?;
    let request = Request::builder()
        .uri(format!(
            "/api/v1/w/{}/runs/{}/tasks",
            WorkspaceId::from_uuid(w.ws),
            RunId::from_uuid(run)
        ))
        .body(Body::empty())?;
    let response = app.oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let body: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(body)
}

/// Short times, except the lease: a slow machine must not end a test's hold.
fn timing() -> Timing {
    Timing {
        renew_every: Duration::from_millis(500),
        retry: Duration::from_millis(10),
        ..Timing::default()
    }
}

fn runner(db: &TestDb, copy: Uuid, holds: &'static [&'static str]) -> ChildRunRunner {
    let metrics = Arc::new(krishiv_platform_telemetry::metrics::Metrics::new());
    let jobs = Jobs::new(
        db.store.clone(),
        Arc::new(Holds(holds)),
        Arc::clone(&metrics),
    );
    ChildRunRunner::new(jobs, copy, metrics).with_periods(timing(), Duration::from_millis(10))
}

fn call(job: &str) -> Value {
    json!({ "key": "call", "kind": "run_job", "job": job })
}

/// Adds the job `c` with one `sql` task `x`, owned by `owner` (the parent's principal when `None`), which runs as
/// its own principal.
async fn child_job(db: &TestDb, w: Workspace, owner: Option<Uuid>) -> Result<Uuid, Box<dyn Error>> {
    let (job, version, run_as) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::new_v4());
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let parent: Uuid = sqlx::query_scalar("SELECT owner_principal FROM jobs WHERE name = 'j'")
        .fetch_one(&mut *tx)
        .await?;
    let owner = owner.unwrap_or(parent);
    sqlx::query(
        "INSERT INTO jobs (org_id, workspace_id, id, name, name_key, current_version_id, owner_principal, \
                           run_as_principal, created_by) VALUES ($1, $2, $3, 'c', 'c', $4, $5, $6, $5)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(job)
    .bind(version)
    .bind(owner)
    .bind(run_as)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO job_versions (org_id, workspace_id, id, job_id, number, definition, definition_hash, source, \
                                   created_by) VALUES ($1, $2, $3, $4, 1, $5, '', 'api', $6)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(version)
    .bind(job)
    .bind(json!({ "tasks": [sql("x")], "parameters": { "day": "today", "n": "1" } }))
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(run_as)
}

/// What is ready of the kind `kind`, claimed by `COPY`.
async fn claim(db: &TestDb, kind: TaskKind) -> Result<Vec<Claim>, Box<dyn Error>> {
    let pass = Dispatch {
        store: &db.store,
        copy: COPY,
        kinds: &[kind],
        placement: &OneCompute,
        workspace_running: WORKSPACE_RUNNING,
        metrics: uncounted(),
    }
    .pass(Timestamp::now() + SignedDuration::from_hours(1), 10)
    .await;
    if pass.search_failed.is_some() || !pass.failed.is_empty() {
        return Err(format!("{pass:?}").into());
    }
    Ok(pass.claimed)
}

async fn claim_one(db: &TestDb, kind: TaskKind) -> Result<Claim, Box<dyn Error>> {
    let mut claims = claim(db, kind).await?;
    match (claims.pop(), claims.is_empty()) {
        (Some(claim), true) => Ok(claim),
        other => Err(format!("not one claim: {other:?} {claims:?}").into()),
    }
}

/// Waits until `query` answers `want`.
async fn until(db: &TestDb, w: Workspace, query: &str, want: &[&str]) -> TestResult {
    let mut got = Vec::new();
    for _ in 0..1000 {
        got = texts(db, w, query).await?;
        if got == want {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(format!("{query}: {got:?}, not {want:?}").into())
}

/// Runs the parent's attempt `claim` beside what the test does meanwhile.
async fn beside(
    runner: &ChildRunRunner,
    claim: &Claim,
    test: impl Future<Output = TestResult>,
) -> TestResult {
    tokio::try_join!(
        async {
            tokio::time::timeout(Duration::from_secs(60), runner.run(claim)).await?;
            Ok::<(), Box<dyn Error>>(())
        },
        test
    )?;
    Ok(())
}

/// Ends the child's one task with `end`, once it is there.
async fn end_child(db: &TestDb, w: Workspace, end: End) -> TestResult {
    until(
        db,
        w,
        "SELECT state FROM task_attempts WHERE task_key = 'x'",
        &["pending"],
    )
    .await?;
    let x = claim_one(db, TaskKind::Sql).await?;
    executor(db).end(&x, &end).await?;
    executor(db).session_closed(&x).await?;
    Ok(())
}

#[tokio::test]
async fn the_task_succeeds_when_the_run_it_started_does() -> TestResult {
    let mut task = call("c");
    task["parameters"] = json!({ "day": "monday" });
    let (db, w) = run(json!([task])).await?;
    let child_run_as = child_job(&db, w, None).await?;
    let parent = claim_one(&db, TaskKind::RunJob).await?;
    beside(
        &runner(&db, COPY, &[]),
        &parent,
        end_child(&db, w, End::Succeeded),
    )
    .await?;
    assert_eq!(texts(&db, w, PARENT_TASK).await?, ["succeeded"]);
    assert_eq!(
        texts(&db, w, RUNS).await?,
        ["c succeeded manual", "j succeeded manual"]
    );
    // The child runs as its own job's principal, asked for by the parent's.
    assert_eq!(
        texts(
            &db,
            w,
            "SELECT concat_ws(' ', c.run_as_principal, c.actor_principal = p.run_as_principal, c.parameters) \
             FROM runs c, runs p WHERE c.job_name = 'c' AND p.job_name = 'j'"
        )
        .await?,
        [format!(r#"{child_run_as} t {{"n": "1", "day": "monday"}}"#)]
    );
    // The attempt names the run it started.
    let child = texts(&db, w, "SELECT id::text FROM runs WHERE job_name = 'c'").await?;
    let child = RunId::from_uuid(child.first().ok_or("no child run")?.parse()?);
    let tasks = tasks_of(&db, w, parent.attempt.run_id).await?;
    assert_eq!(tasks["items"][0]["child_run_id"], json!(child.to_string()));
    Ok(())
}

#[tokio::test]
async fn the_task_fails_when_the_run_it_started_fails() -> TestResult {
    let (db, w) = run(json!([call("c")])).await?;
    child_job(&db, w, None).await?;
    let parent = claim_one(&db, TaskKind::RunJob).await?;
    let fail = End::Failed(failure("KRISHIV_X"));
    beside(&runner(&db, COPY, &[]), &parent, end_child(&db, w, fail)).await?;
    assert_eq!(
        texts(&db, w, PARENT_TASK).await?,
        ["failed KRISHIV_JOB_TASK_FAILED"]
    );
    let message = texts(&db, w, PARENT_ERROR).await?;
    assert!(message[0].ends_with(" ended failed"), "{message:?}");
    Ok(())
}

#[tokio::test]
async fn a_job_the_run_as_principal_may_only_read_is_not_run() -> TestResult {
    let (db, w) = run(json!([call("c")])).await?;
    child_job(&db, w, Some(Uuid::new_v4())).await?;
    let parent = claim_one(&db, TaskKind::RunJob).await?;
    beside(&runner(&db, COPY, &["read"]), &parent, async { Ok(()) }).await?;
    assert_eq!(
        texts(&db, w, PARENT_ERROR).await?,
        ["Running this job needs RUN on it."]
    );
    assert_eq!(texts(&db, w, RUNS).await?, ["j failed manual"]);
    Ok(())
}

#[tokio::test]
async fn cancelling_the_parent_run_cancels_the_child_run() -> TestResult {
    let (db, w) = run(json!([call("c")])).await?;
    child_job(&db, w, None).await?;
    let parent = claim_one(&db, TaskKind::RunJob).await?;
    beside(&runner(&db, COPY, &[]), &parent, async {
        until(&db, w, RUNS, &["c queued manual", "j running manual"]).await?;
        exec(
            &db,
            w,
            "UPDATE runs SET cancel_requested_at = now() WHERE job_name = 'j'",
        )
        .await
    })
    .await?;
    assert_eq!(texts(&db, w, PARENT_TASK).await?, ["cancelled"]);
    assert_eq!(
        texts(&db, w, RUNS).await?,
        ["c cancelled manual", "j cancelled manual"]
    );
    Ok(())
}

#[tokio::test]
async fn a_task_that_times_out_cancels_the_child_run() -> TestResult {
    let mut task = call("c");
    task["timeout_seconds"] = json!(1);
    let (db, w) = run(json!([task])).await?;
    child_job(&db, w, None).await?;
    let parent = claim_one(&db, TaskKind::RunJob).await?;
    beside(&runner(&db, COPY, &[]), &parent, async { Ok(()) }).await?;
    assert_eq!(
        texts(&db, w, RUNS).await?,
        ["c cancelled manual", "j failed manual"]
    );
    Ok(())
}

#[tokio::test]
async fn a_copy_that_takes_the_task_over_waits_for_the_same_run() -> TestResult {
    let (db, w) = run(json!([call("c")])).await?;
    child_job(&db, w, None).await?;
    let first = claim_one(&db, TaskKind::RunJob).await?;
    let (old, new) = (runner(&db, COPY, &[]), runner(&db, OTHER, &[]));
    let take_over = async {
        until(&db, w, RUNS, &["c queued manual", "j running manual"]).await?;
        for _ in 0..100 {
            exec(
                &db,
                w,
                "UPDATE task_attempts SET lease_expires_at = clock_timestamp() - interval '1 s' WHERE task_key = 'call'",
            )
            .await?;
            let mut pass = Reaper {
                store: &db.store,
                copy: OTHER,
                kinds: &[TaskKind::RunJob],
                metrics: uncounted(),
            }
            .pass(10)
            .await;
            if let Some(Taken::Watch { claim, .. }) = pass.taken.pop() {
                return Ok(claim);
            }
        }
        Err::<Claim, Box<dyn Error>>(
            "the holder renewed its lease before each of 100 passes".into(),
        )
    };
    tokio::try_join!(
        async {
            beside(&old, &first, async { Ok(()) }).await?;
            Ok::<(), Box<dyn Error>>(())
        },
        async {
            let claim = take_over.await?;
            beside(&new, &claim, end_child(&db, w, End::Succeeded)).await
        }
    )?;
    assert_eq!(texts(&db, w, PARENT_TASK).await?, ["succeeded"]);
    assert_eq!(
        texts(&db, w, RUNS).await?,
        ["c succeeded manual", "j succeeded manual"]
    );
    Ok(())
}

#[tokio::test]
async fn a_job_that_runs_itself_ends_after_max_depth_runs() -> TestResult {
    let (db, w) = run(json!([call("j")])).await?;
    let shared = Arc::new(runner(&db, COPY, &[]));
    let mut running = tokio::task::JoinSet::new();
    for _ in 0..1000 {
        for claim in claim(&db, TaskKind::RunJob).await? {
            let runner = Arc::clone(&shared);
            running.spawn(async move { runner.run(&claim).await });
        }
        if running.try_join_next().transpose()?.is_some() && running.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(running.is_empty(), "the chain did not end");
    let runs = texts(&db, w, "SELECT state FROM runs").await?;
    assert_eq!(runs, vec!["failed"; MAX_DEPTH]);
    let limit = texts(
        &db,
        w,
        "SELECT error_class FROM task_attempts WHERE error_class = 'KRISHIV_JOB_LIMIT_EXCEEDED'",
    )
    .await?;
    assert_eq!(limit.len(), 1);
    Ok(())
}
