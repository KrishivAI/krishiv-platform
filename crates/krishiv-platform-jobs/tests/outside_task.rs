// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A pipeline's run as a job run on a real Postgres (`KRISHIV_PLATFORM_TEST_DATABASE_URL`): the hidden job that stands
//! behind it, and the runner that follows work which another module carries out, here a script of answers.

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_jobs::dispatch::{Claim, Dispatch, WORKSPACE_RUNNING};
use krishiv_platform_jobs::jobs::{Jobs, job_entries, mount_jobs};
use krishiv_platform_jobs::loops::{RunnerFuture, TaskRunner as _};
use krishiv_platform_jobs::managed::{PipelineJob, cancel_run, queue_run};
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_jobs::outcome::Failure;
use krishiv_platform_jobs::outside_task::{Look, Outside, OutsideRunner};
use krishiv_platform_jobs::reaper::{Reaper, Taken};
use krishiv_platform_jobs::runs::{mount_runs, run_entries};
use krishiv_platform_jobs::scheduler::{AttemptLease, Holder};
use krishiv_platform_jobs::sql_task::Timing;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode, JobId, PlatformId, RunId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

#[expect(dead_code, reason = "helpers shared by the test binaries")]
mod common;
#[expect(dead_code, reason = "helpers shared by the test binaries")]
#[path = "common/run.rs"]
mod run;

use common::{TestResult, Workspace, exec, texts, uncounted, workspace};
use run::{COPY, OneCompute};

const OTHER: Uuid = Uuid::from_u128(2);
const PIPELINE: Uuid = Uuid::from_u128(0xA1);
const OWNER: Uuid = Uuid::from_u128(0xB1);
const ATTEMPT: &str =
    "SELECT concat_ws(' ', state, error_class, error_message) FROM task_attempts ORDER BY run_id";
const RUNS: &str = "SELECT state FROM runs ORDER BY id";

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

impl HoldsCheck for Allow {
    fn holds<'a>(
        &'a self,
        _: &'a Caller,
        _: &'static str,
        _: &'static str,
        _: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async { Ok(true) })
    }
}

/// Answers each look with the next word of the script, and with its last one from then on.
struct Script {
    looks: Mutex<VecDeque<Result<Look, ErrorCode>>>,
    /// What a look answers once the work was asked to stop and this many looks have passed.
    stops_after: usize,
    cancels: Mutex<Vec<Uuid>>,
    /// The class each cancel gave as its reason.
    whys: Mutex<Vec<Option<String>>>,
    looked: Mutex<Vec<Uuid>>,
    /// The lease each look and each cancel named.
    leases: Mutex<Vec<Option<AttemptLease>>>,
    /// Looks since the first cancel.
    since: Mutex<usize>,
    /// How long a look takes once the work was asked to stop.
    slow: Duration,
}

fn locked<T>(of: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Script {
    fn new(looks: Vec<Result<Look, ErrorCode>>) -> Arc<Self> {
        Self::stopping_after(looks, 0)
    }

    fn stopping_after(looks: Vec<Result<Look, ErrorCode>>, stops_after: usize) -> Arc<Self> {
        Arc::new(Self::with(looks, stops_after, Duration::ZERO))
    }

    fn with(looks: Vec<Result<Look, ErrorCode>>, stops_after: usize, slow: Duration) -> Self {
        Self {
            looks: Mutex::new(looks.into()),
            stops_after,
            slow,
            cancels: Mutex::new(Vec::new()),
            whys: Mutex::new(Vec::new()),
            looked: Mutex::new(Vec::new()),
            leases: Mutex::new(Vec::new()),
            since: Mutex::new(0),
        }
    }

    fn cancelled(&self) -> bool {
        !locked(&self.cancels).is_empty()
    }

    fn next(&self, run: Uuid) -> Result<Look, ApiError> {
        locked(&self.looked).push(run);
        if self.cancelled() {
            let mut since = locked(&self.since);
            *since += 1;
            if *since > self.stops_after {
                return Ok(Look::Cancelled);
            }
        }
        let mut looks = locked(&self.looks);
        let answer = if looks.len() > 1 {
            looks.pop_front()
        } else {
            looks.front().cloned()
        };
        answer
            .unwrap_or(Ok(Look::Going))
            .map_err(|code| ApiError::new(code, "no answer"))
    }
}

impl Outside for Script {
    fn kind(&self) -> TaskKind {
        TaskKind::PipelineRefresh
    }

    fn look<'a>(
        &'a self,
        _: &'a Holder,
        run: Uuid,
        lease: Option<&'a AttemptLease>,
    ) -> RunnerFuture<'a, Result<Look, ApiError>> {
        Box::pin(async move {
            locked(&self.leases).push(lease.cloned());
            if self.cancelled() {
                tokio::time::sleep(self.slow).await;
            }
            self.next(run)
        })
    }

    fn cancel<'a>(
        &'a self,
        _: &'a Holder,
        run: Uuid,
        lease: Option<&'a AttemptLease>,
        why: Option<&'a Failure>,
    ) -> RunnerFuture<'a, Result<(), ApiError>> {
        Box::pin(async move {
            locked(&self.leases).push(lease.cloned());
            locked(&self.whys).push(why.map(|f| f.class.clone()));
            locked(&self.cancels).push(run);
            Ok(())
        })
    }
}

/// Short times, except the lease: a slow machine must not end a test's hold.
fn runner(db: &TestDb, copy: Uuid, script: &Arc<Script>) -> OutsideRunner {
    let timing = Timing {
        renew_every: Duration::from_millis(500),
        retry: Duration::from_millis(10),
        ..Timing::default()
    };
    let outside: Arc<dyn Outside> = Arc::<Script>::clone(script);
    OutsideRunner::new(db.store.clone(), outside, copy, Arc::new(Metrics::new()))
        .with_periods(timing, Duration::from_millis(10))
}

fn caller(w: Workspace) -> Caller {
    Caller {
        org_id: w.org,
        principal_id: Uuid::from_u128(0xCA),
    }
}

fn daily() -> PipelineJob<'static> {
    PipelineJob {
        pipeline: PIPELINE,
        name: "daily",
        owner: OWNER,
        compute: "shared:main",
    }
}

async fn queue(db: &TestDb, w: Workspace, of: PipelineJob<'_>) -> Result<Uuid, Box<dyn Error>> {
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let run = queue_run(&mut tx, &caller(w), w.ws, of).await?;
    tx.commit().await?;
    Ok(run)
}

async fn queued() -> Result<(TestDb, Workspace, Uuid), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let w = workspace(&db, None, "a").await?;
    let run = queue(&db, w, daily()).await?;
    Ok((db, w, run))
}

async fn claim_one(db: &TestDb) -> Result<Claim, Box<dyn Error>> {
    let mut pass = Dispatch {
        store: &db.store,
        copy: COPY,
        kinds: &[TaskKind::PipelineRefresh],
        placement: &OneCompute,
        workspace_running: WORKSPACE_RUNNING,
        metrics: uncounted(),
    }
    .pass(Timestamp::now() + SignedDuration::from_hours(1), 10)
    .await;
    match (pass.claimed.pop(), pass.claimed.is_empty()) {
        (Some(claim), true) => Ok(claim),
        (claim, _) => Err(format!("not one claim: {claim:?} {pass:?}").into()),
    }
}

/// Runs the attempt to its end.
async fn follow(runner: &OutsideRunner, claim: &Claim) -> TestResult {
    tokio::time::timeout(Duration::from_secs(60), runner.run(claim)).await?;
    Ok(())
}

/// Waits until `done` holds.
async fn until(what: &str, done: impl Fn() -> bool) -> TestResult {
    for _ in 0..1000 {
        if done() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(format!("never came: {what}").into())
}

/// What the jobs API answers to someone who holds everything on every job.
async fn get(db: &TestDb, w: Workspace, path: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let entries = job_entries().into_iter().chain(run_entries()).collect();
    let table = RouteTable::new(entries).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Allow))
        .authenticate(Extension(caller(w)));
    let jobs = Jobs::new(db.store.clone(), Arc::new(Allow), Arc::new(Metrics::new()));
    let app: Router =
        mount_runs(mount_jobs(router, &jobs)?, &jobs)?.finish((), FrameConfig::default())?;
    let request = Request::builder()
        .uri(format!("/api/v1/w/{}{path}", WorkspaceId::from_uuid(w.ws)))
        .body(Body::empty())?;
    let response = app.oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

#[tokio::test]
async fn a_pipeline_has_one_job_which_follows_it() -> TestResult {
    let (db, w, first) = queued().await?;
    let second = queue(&db, w, daily()).await?;
    assert_ne!(first, second);
    let jobs = "SELECT concat_ws(' ', name, managed_by, owner_principal, run_as_principal, \
                (SELECT count(*) FROM job_versions v WHERE v.job_id = j.id)) FROM jobs j ORDER BY managed_by";
    let of = format!("pipeline:{PIPELINE}");
    assert_eq!(
        texts(&db, w, jobs).await?,
        [format!("daily {of} {OWNER} {OWNER} 1")]
    );
    // Another name, owner and compute: the same job, with a second version.
    let heir = Uuid::from_u128(0xB2);
    let changed = PipelineJob {
        name: "nightly",
        owner: heir,
        compute: "shared:other",
        ..daily()
    };
    queue(&db, w, changed).await?;
    assert_eq!(
        texts(&db, w, jobs).await?,
        [format!("nightly {of} {heir} {heir} 2")]
    );
    // A run keeps what it was queued with.
    assert_eq!(
        texts(
            &db,
            w,
            "SELECT concat_ws(' ', r.job_name, r.run_as_principal, v.number, v.definition->>'compute') \
             FROM runs r JOIN job_versions v ON v.id = r.job_version_id ORDER BY r.id"
        )
        .await?,
        [
            format!("daily {OWNER} 1 shared:main"),
            format!("daily {OWNER} 1 shared:main"),
            format!("nightly {heir} 2 shared:other"),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_jobs_api_shows_neither_the_job_nor_its_runs() -> TestResult {
    let (db, w, run) = queued().await?;
    let job: Uuid = texts(&db, w, "SELECT id::text FROM jobs").await?[0].parse()?;
    for path in ["/jobs", "/runs"] {
        let (status, body) = get(&db, w, path).await?;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert_eq!(body["items"], json!([]), "{path}");
    }
    let (job, run) = (JobId::from_uuid(job), RunId::from_uuid(run));
    for path in [
        format!("/jobs/{job}"),
        format!("/runs/{run}"),
        format!("/runs/{run}/tasks"),
    ] {
        let (status, body) = get(&db, w, &path).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
    }
    Ok(())
}

#[tokio::test]
async fn only_the_pipelines_own_run_is_cancelled() -> TestResult {
    let (db, w, run) = queued().await?;
    let other = Uuid::from_u128(0xA2);
    for (pipeline, want) in [(other, "queued"), (PIPELINE, "cancelled")] {
        let mut tx = db.store.workspace(w.org, w.ws).await?;
        cancel_run(&mut tx, &caller(w), w.ws, pipeline, run).await?;
        tx.commit().await?;
        assert_eq!(texts(&db, w, RUNS).await?, [want]);
    }
    // One that is over is left.
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    cancel_run(&mut tx, &caller(w), w.ws, PIPELINE, run).await?;
    tx.commit().await?;
    assert_eq!(texts(&db, w, RUNS).await?, ["cancelled"]);
    Ok(())
}

#[tokio::test]
async fn the_task_follows_the_work_past_answers_that_did_not_come() -> TestResult {
    let (db, w, run) = queued().await?;
    let script = Script::new(vec![
        Ok(Look::Going),
        Err(ErrorCode::Unavailable),
        Err(ErrorCode::Internal),
        Ok(Look::Going),
        Ok(Look::Succeeded),
    ]);
    follow(&runner(&db, COPY, &script), &claim_one(&db).await?).await?;
    assert_eq!(texts(&db, w, ATTEMPT).await?, ["succeeded"]);
    assert_eq!(texts(&db, w, RUNS).await?, ["succeeded"]);
    // Every look named the job run, and work that ended by itself was not asked to stop.
    assert_eq!(*locked(&script.looked), vec![run; 5]);
    assert!(!script.cancelled());
    Ok(())
}

#[tokio::test]
async fn a_refusal_fails_the_task_though_every_later_look_is_refused_too() -> TestResult {
    let (db, w, run) = queued().await?;
    let script =
        Script::stopping_after(vec![Ok(Look::Going), Err(ErrorCode::Conflict)], usize::MAX);
    follow(&runner(&db, COPY, &script), &claim_one(&db).await?).await?;
    let class = krishiv_platform_jobs::sandbox_task::TASK_FAILED;
    assert_eq!(
        texts(&db, w, ATTEMPT).await?,
        [format!("failed {class} The task's work was refused.")]
    );
    assert_eq!(texts(&db, w, RUNS).await?, ["failed"]);
    // The module was asked once to stop the work, and told why.
    assert_eq!(*locked(&script.cancels), [run]);
    assert_eq!(*locked(&script.whys), [Some(class.to_owned())]);
    Ok(())
}

#[tokio::test]
async fn failed_work_fails_the_task_with_its_class_and_no_retry() -> TestResult {
    let (db, w, _) = queued().await?;
    let script = Script::new(vec![Ok(Look::Failed {
        class: "KRISHIV_X".to_owned(),
        message: "why".to_owned(),
    })]);
    follow(&runner(&db, COPY, &script), &claim_one(&db).await?).await?;
    assert_eq!(texts(&db, w, ATTEMPT).await?, ["failed KRISHIV_X why"]);
    assert_eq!(texts(&db, w, RUNS).await?, ["failed"]);
    Ok(())
}

#[tokio::test]
async fn work_that_was_cancelled_elsewhere_cancels_the_task() -> TestResult {
    let (db, w, _) = queued().await?;
    let script = Script::new(vec![Ok(Look::Going), Ok(Look::Cancelled)]);
    follow(&runner(&db, COPY, &script), &claim_one(&db).await?).await?;
    assert_eq!(texts(&db, w, ATTEMPT).await?, ["cancelled"]);
    // Nobody asked to cancel the job run, so it did not do what it was to do.
    assert_eq!(texts(&db, w, RUNS).await?, ["failed"]);
    Ok(())
}

#[tokio::test]
async fn a_cancelled_run_is_over_only_when_its_work_has_stopped() -> TestResult {
    let (db, w, run) = queued().await?;
    let script = Script::stopping_after(vec![Ok(Look::Going)], 20);
    let claim = claim_one(&db).await?;
    let runner = runner(&db, COPY, &script);
    tokio::try_join!(follow(&runner, &claim), async {
        until("a look", || !locked(&script.looked).is_empty()).await?;
        let mut tx = db.store.workspace(w.org, w.ws).await?;
        cancel_run(&mut tx, &caller(w), w.ws, PIPELINE, run).await?;
        tx.commit().await?;
        until("the cancel", || script.cancelled()).await?;
        // Looks of the work that still runs have not ended the job run.
        if *locked(&script.since) <= script.stops_after {
            let state = texts(&db, w, RUNS).await?;
            if *locked(&script.since) <= script.stops_after {
                assert_eq!(state, ["cancelling"]);
            }
        }
        Ok(())
    })?;
    assert_eq!(texts(&db, w, RUNS).await?, ["cancelled"]);
    assert!(*locked(&script.since) > script.stops_after);
    assert!(locked(&script.cancels).iter().all(|asked| *asked == run));
    Ok(())
}

#[tokio::test]
async fn a_cancelled_run_ends_though_each_look_outlasts_a_renewal() -> TestResult {
    let (db, w, run) = queued().await?;
    let slow = Duration::from_millis(700);
    let script = Arc::new(Script::with(vec![Ok(Look::Going)], 0, slow));
    let claim = claim_one(&db).await?;
    let runner = runner(&db, COPY, &script);
    tokio::try_join!(follow(&runner, &claim), async {
        until("a look", || !locked(&script.looked).is_empty()).await?;
        let mut tx = db.store.workspace(w.org, w.ws).await?;
        cancel_run(&mut tx, &caller(w), w.ws, PIPELINE, run).await?;
        tx.commit().await?;
        Ok(())
    })?;
    assert_eq!(texts(&db, w, RUNS).await?, ["cancelled"]);
    assert_eq!(*locked(&script.since), 1);
    Ok(())
}

#[tokio::test]
async fn a_copy_that_takes_the_task_over_follows_the_same_work() -> TestResult {
    let (db, w, run) = queued().await?;
    let first = claim_one(&db).await?;
    let (old, new) = (
        Script::new(vec![Ok(Look::Going)]),
        Script::new(vec![Ok(Look::Going), Ok(Look::Succeeded)]),
    );
    let (old_runner, new_runner) = (runner(&db, COPY, &old), runner(&db, OTHER, &new));
    let taken = Mutex::new(None);
    tokio::try_join!(follow(&old_runner, &first), async {
        until("a look", || !locked(&old.looked).is_empty()).await?;
        for _ in 0..100 {
            exec(
                &db,
                w,
                "UPDATE task_attempts SET lease_expires_at = clock_timestamp() - interval '1 s'",
            )
            .await?;
            let mut pass = Reaper {
                store: &db.store,
                copy: OTHER,
                kinds: &[TaskKind::PipelineRefresh],
                metrics: uncounted(),
            }
            .pass(10)
            .await;
            if let Some(Taken::Watch { claim, .. }) = pass.taken.pop() {
                *locked(&taken) = Some(claim.lease_epoch);
                return follow(&new_runner, &claim).await;
            }
        }
        Err("the holder renewed its lease before each of 100 passes".into())
    })?;
    assert_eq!(texts(&db, w, ATTEMPT).await?, ["succeeded"]);
    assert_eq!(*locked(&new.looked), vec![run; 2]);
    // Each copy names its own lease, so the module can tell the one that was replaced.
    let epochs = |of: &Script| -> Vec<Option<i64>> {
        let mut epochs: Vec<_> = locked(&of.leases)
            .iter()
            .map(|l| l.as_ref().map(|l| l.epoch))
            .collect();
        epochs.dedup();
        epochs
    };
    let taken = *locked(&taken);
    assert_eq!(epochs(&old), [Some(first.lease_epoch)]);
    assert_eq!(epochs(&new), [taken]);
    assert!(taken > Some(first.lease_epoch));
    // The copy that lost the lease left the work alone.
    assert!(!old.cancelled() && !new.cancelled());
    Ok(())
}
