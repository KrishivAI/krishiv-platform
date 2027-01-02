// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Runs over a real store, with an engine that answers what a test tells it: every state a run can be found in, what
//! is lost on the way, cancels, stale runs, lineage, and who may start and stop what.

#[path = "runs/asks.rs"]
mod asks;
#[expect(
    dead_code,
    reason = "tests/pipelines.rs uses the helpers this file does not"
)]
mod common;
#[path = "common/deployed.rs"]
#[expect(
    dead_code,
    reason = "tests/deploy.rs uses the helpers this file does not"
)]
mod deployed;
#[path = "runs/supervisor.rs"]
mod supervisor;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::http::StatusCode;
use common::{ALL, Answer, Fallible, Setup, Workspace, app, pipelines, send, send_with};
use deployed::{Case, FILTERED, member};
use krishiv_platform_api::Caller;
use krishiv_platform_api::lineage::{
    LineageObject, LineageRecord, LineageRecorded, LineageRun, LineageSink, RecordedFuture,
};
use krishiv_platform_pipelines::pipelines::MANAGED_BY_PROJECT;
use krishiv_platform_pipelines::project::PROJECT_FILE;
use krishiv_platform_pipelines::run_state::RunEnd;
use krishiv_platform_pipelines::seams::{
    Answer as EngineAnswer, AttemptLease, Calendar, CheckQuery, Checker, DatasetClass, DatasetRun,
    EngineRun, Found, Generation, Guard, JobEnd, Member, Place, Queue, RunAsk, Runs, SeamFuture,
    SentAsk, Subject, Unmeasured, UsedName,
};
use krishiv_platform_pipelines::{
    AWAITING_OWNER, COMPUTE_LOST, Left, MAY_LOSE_DATA, NOT_DEPLOYED, PAUSED, Pipelines, Progress,
    RUN_FAILED, RUN_LOST, RUN_STALE,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::restore::pipelines::{marked, start};
use krishiv_platform_store::roles::Role;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Value, json};
use sqlx::PgConnection;
use tokio::sync::Notify;
use uuid::Uuid;

/// What the engine, the jobs and the lineage hold.
#[derive(Default)]
struct Shop {
    asks: Vec<RunAsk>,
    /// By request, as the engine keeps them: one request is one run.
    runs: BTreeMap<Uuid, EngineRun>,
    /// The engine starts the run, and its answer does not arrive.
    lost: bool,
    /// The answer does not arrive, and the run is not there yet: [`Work::lands`] starts it.
    late: bool,
    /// The answer to the next start is kept back until it is let go.
    held: Option<Arc<Held>>,
    refuses: Option<&'static str>,
    /// The engine takes no run yet, and says so before it wrote anything down.
    not_yet: bool,
    /// The compute has no started generation.
    no_place: bool,
    /// How often the compute was started again.
    started_again: i64,
    /// The epoch of the attempt that holds the job's task.
    epoch: i64,
    /// Another attempt takes the task over while the engine starts the run.
    taken_over: bool,
    unreachable: bool,
    /// The class the engine refuses to read a run with.
    unread: Option<&'static str>,
    /// The compute of every run is confirmed as stopped.
    stopped: bool,
    stops: Vec<String>,
    queued: Vec<Uuid>,
    cancelled: Vec<Uuid>,
    recorded: Vec<LineageRecord>,
    no_lineage: Option<ErrorCode>,
    /// The job runs that are over, by how; `None` for one that cannot be read.
    ended: BTreeMap<Uuid, Option<JobEnd>>,
}

/// An answer of the engine that is on its way.
#[derive(Default)]
struct Held {
    asked: Notify,
    let_go: Notify,
}

#[derive(Clone, Default)]
struct Work(Arc<Mutex<Shop>>);

fn no_answer() -> ApiError {
    ApiError::new(ErrorCode::Unavailable, "The engine does not answer.")
}

/// The run the engine makes of an ask.
fn made_of(ask: &RunAsk, number: usize) -> EngineRun {
    EngineRun {
        run_id: format!("run-{number}"),
        status: "QUEUED".to_owned(),
        run_as: Some("owner".to_owned()),
        generation: Some(ask.generation),
        error_class: None,
        error_message: None,
        datasets: Vec::new(),
    }
}

impl Work {
    /// What the engine says to `ask`.
    fn answer(&self, ask: &RunAsk) -> Result<EngineAnswer, ApiError> {
        let mut shop = self.shop();
        shop.asks.push(ask.clone());
        if shop.taken_over {
            shop.epoch += 1;
        }
        if let Some(class) = shop.refuses {
            return Ok(EngineAnswer::Refused(
                ApiError::new(ErrorCode::Conflict, "The engine refuses.").with_class(class, None),
            ));
        }
        if shop.not_yet {
            return Ok(EngineAnswer::NotYet(no_answer()));
        }
        if shop.late {
            return Err(no_answer());
        }
        let number = shop.runs.len() + 1;
        let run = shop
            .runs
            .entry(ask.request_id)
            .or_insert_with(|| made_of(ask, number))
            .clone();
        if shop.lost {
            return Err(no_answer());
        }
        Ok(EngineAnswer::Run(Box::new(run)))
    }

    /// The start of ask number `nth`, whose answer was lost, arrives at the engine only now.
    fn lands(&self, nth: usize) -> Fallible {
        let mut shop = self.shop();
        let ask = shop.asks.get(nth).ok_or("no such request")?.clone();
        let number = shop.runs.len() + 1;
        shop.runs.insert(ask.request_id, made_of(&ask, number));
        Ok(())
    }

    fn shop(&self) -> MutexGuard<'_, Shop> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the engine says about its run number `nth` from now on.
    fn says(&self, nth: usize, status: &str, datasets: Vec<DatasetRun>) -> Fallible {
        let mut shop = self.shop();
        let request = shop.asks.get(nth).ok_or("no such request")?.request_id;
        let run = shop.runs.get_mut(&request).ok_or("no such run")?;
        run.status = status.to_owned();
        run.datasets = datasets;
        Ok(())
    }
}

impl Runs for Work {
    fn place<'a>(&'a self, _subject: &'a Subject, _update: Uuid) -> SeamFuture<'a, Place> {
        Box::pin(async move {
            let shop = self.shop();
            Ok(Place {
                compute_id: Uuid::from_u128(7),
                number: (!shop.no_place).then_some(1 + shop.started_again),
            })
        })
    }

    fn start<'a>(&'a self, _subject: &'a Subject, ask: &'a RunAsk) -> SeamFuture<'a, EngineAnswer> {
        Box::pin(async move {
            let answer = self.answer(ask);
            let held = self.shop().held.take();
            if let Some(held) = held {
                held.asked.notify_one();
                held.let_go.notified().await;
            }
            answer
        })
    }

    fn find<'a>(&'a self, _subject: &'a Subject, ask: &'a SentAsk) -> SeamFuture<'a, Found> {
        Box::pin(async move {
            let shop = self.shop();
            assert!(ask.asked_us > 0 && ask.token > 0);
            let run = shop.runs.get(&ask.request_id);
            if let (Some(run), false) = (run, shop.unreachable) {
                return Ok(Found::Run(Box::new(run.clone())));
            }
            if shop.stopped {
                return Ok(Found::Never);
            }
            if shop.unreachable {
                return Err(no_answer());
            }
            Ok(Found::Open)
        })
    }

    fn read<'a>(
        &'a self,
        _subject: &'a Subject,
        run_id: &'a str,
    ) -> SeamFuture<'a, Option<EngineRun>> {
        Box::pin(async move {
            let shop = self.shop();
            if shop.unreachable {
                return Err(no_answer());
            }
            if let Some(class) = shop.unread {
                return Err(ApiError::new(ErrorCode::Conflict, "The engine refuses.")
                    .with_class(class, None));
            }
            Ok(shop.runs.values().find(|r| r.run_id == run_id).cloned())
        })
    }

    fn stop<'a>(&'a self, _subject: &'a Subject, run_id: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            self.shop().stops.push(run_id.to_owned());
            Ok(())
        })
    }

    fn is_stopped<'a>(
        &'a self,
        _subject: &'a Subject,
        _generation: Generation,
    ) -> SeamFuture<'a, bool> {
        Box::pin(async move { Ok(self.shop().stopped) })
    }
}

impl Queue for Work {
    fn enqueue<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _subject: &'a Subject,
    ) -> SeamFuture<'a, Uuid> {
        Box::pin(async move {
            let id = Uuid::now_v7();
            self.shop().queued.push(id);
            Ok(id)
        })
    }

    fn cancel<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _subject: &'a Subject,
        job_run: Uuid,
    ) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            self.shop().cancelled.push(job_run);
            Ok(())
        })
    }

    fn ended<'a>(&'a self, _tx: &'a mut TenantTx, job_run: Uuid) -> SeamFuture<'a, Option<JobEnd>> {
        Box::pin(async move {
            match self.shop().ended.get(&job_run) {
                Some(None) => Err(no_answer()),
                Some(end) => Ok(end.clone()),
                None => Ok(None),
            }
        })
    }

    fn holds<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _job_run: Uuid,
        by: &'a AttemptLease,
    ) -> SeamFuture<'a, bool> {
        Box::pin(async move { Ok(by.epoch == self.shop().epoch) })
    }
}

/// The attempt of the job's task that asks, with this epoch.
fn attempt(epoch: i64) -> AttemptLease {
    AttemptLease {
        task_key: "pipeline".to_owned(),
        repair_pass: 0,
        attempt: 1,
        epoch,
    }
}

impl LineageSink for Work {
    fn record<'a>(
        &'a self,
        _conn: &'a mut PgConnection,
        record: &'a LineageRecord,
    ) -> RecordedFuture<'a> {
        Box::pin(async move {
            let mut shop = self.shop();
            if let Some(code) = shop.no_lineage {
                return Err(ApiError::new(code, "No lineage today."));
            }
            shop.recorded.push(record.clone());
            Ok(LineageRecorded::default())
        })
    }
}

/// A start without an answer.
const UNCONFIRMED: Progress = Progress::Waiting("start_unconfirmed");

/// A deployed pipeline whose runs go to [`Work`].
struct Running {
    case: Case,
    work: Work,
    owner: Router,
    pipelines: Pipelines,
    /// The outbox's relay, once an event needed one.
    relay: tokio::sync::Mutex<Option<krishiv_platform_store::outbox::relay::Relay>>,
}

impl Running {
    async fn new() -> Fallible<Self> {
        let case = Case::new().await?;
        case.deployed().await?;
        Self::over(case)
    }

    fn over(case: Case) -> Fallible<Self> {
        let work = Work::default();
        let owner = app(&case.db, case.maker, setup(&case, &work, &[]))?;
        let pipelines = pipelines(&case.db, &setup(&case, &work, &[]));
        Ok(Self {
            case,
            work,
            owner,
            pipelines,
            relay: tokio::sync::Mutex::new(None),
        })
    }

    /// Somebody who is not the owner and holds these verbs.
    fn other(&self, holds: &'static [&'static str]) -> Fallible<Router> {
        app(
            &self.case.db,
            self.case.place.person(),
            setup(&self.case, &self.work, holds),
        )
    }

    async fn run(&self, body: &Value) -> Fallible<Answer> {
        send(&self.owner, "POST", &self.case.at(":run"), Some(body)).await
    }

    async fn stop(&self) -> Fallible<Answer> {
        send(&self.owner, "POST", &self.case.at(":stop"), None).await
    }

    /// Calls a verb without a body as the owner.
    async fn call(&self, verb: &str) -> Fallible<Answer> {
        send(&self.owner, "POST", &self.case.at(verb), None).await
    }

    /// Asks for a run, and gives the job run it is for.
    async fn queued(&self) -> Fallible<Uuid> {
        let answer = self.run(&json!({})).await?;
        assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
        self.work
            .shop()
            .queued
            .last()
            .copied()
            .ok_or_else(|| "nothing was queued".into())
    }

    /// A run that the engine has started.
    async fn started(&self) -> Fallible<Uuid> {
        let job_run = self.queued().await?;
        assert_eq!(self.step(job_run).await?, Progress::Running, "resolved");
        assert_eq!(self.step(job_run).await?, Progress::Running, "started");
        assert_eq!(self.last("state").await?, "running");
        Ok(job_run)
    }

    async fn step(&self, job_run: Uuid) -> Fallible<Progress> {
        self.try_step(job_run)
            .await
            .map_err(|e| format!("the step failed: {}", e.message()).into())
    }

    async fn try_step(&self, job_run: Uuid) -> Result<Progress, ApiError> {
        let epoch = self.work.shop().epoch;
        self.step_by(job_run, epoch).await
    }

    /// A step by the attempt with this epoch.
    async fn step_by(&self, job_run: Uuid, epoch: i64) -> Result<Progress, ApiError> {
        let place = self.case.place;
        let guard = Guard::Attempt(attempt(epoch));
        self.pipelines
            .advance(place.org, place.ws, job_run, &guard)
            .await
    }

    /// Every ask in order: its token and its outcome.
    async fn asked(&self) -> Fallible<Vec<String>> {
        self.texts("SELECT concat_ws(' ', token, outcome) FROM update_asks ORDER BY token")
            .await
    }

    /// The token the pipeline's writers are checked against now.
    async fn token(&self) -> Fallible<i64> {
        let rows = self
            .texts("SELECT update_generation::text FROM pipelines")
            .await?;
        Ok(rows.first().ok_or("no pipeline")?.parse()?)
    }

    async fn texts(&self, query: &'static str) -> Fallible<Vec<String>> {
        self.case.place.texts(&self.case.db, query).await
    }

    /// A column of the newest run, empty when it is not set.
    async fn last(&self, column: &str) -> Fallible<String> {
        let rows = self
            .texts(
                "SELECT json_build_object('state', state, 'wait', wait_reason, 'class', error_class, \
                 'engine', engine_run_id, 'request', request_id, 'settled', settled_at IS NOT NULL, \
                 'cancel', cancel_requested_at IS NOT NULL)::text FROM updates ORDER BY queued_at",
            )
            .await?;
        let row: Value = serde_json::from_str(rows.last().ok_or("no run")?)?;
        Ok(match &row[column] {
            Value::Null => String::new(),
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
    }

    /// Each dataset of every run with its state.
    async fn datasets(&self) -> Fallible<Vec<String>> {
        self.texts(
            "SELECT concat_ws(' ', r.dataset_name, r.state) FROM table_refreshes r \
             JOIN updates u ON u.id = r.update_id ORDER BY u.queued_at, r.dataset_name",
        )
        .await
    }

    async fn pipeline(&self) -> Fallible<Uuid> {
        let ids = self.texts("SELECT id::text FROM pipelines").await?;
        Ok(ids.first().ok_or("no pipeline")?.parse()?)
    }

    /// Whether the run started with `token` may commit now, else the class it is refused with.
    async fn may_commit(&self, token: i64) -> Fallible<Result<(), String>> {
        let place = self.case.place;
        let pipeline = self.pipeline().await?;
        let mut tx = self.case.db.store.workspace(place.org, place.ws).await?;
        let answer = self
            .pipelines
            .may_commit(&mut tx, place.org, place.ws, pipeline, token)
            .await;
        tx.rollback().await?;
        Ok(answer.map_err(|e| e.class().unwrap_or("no class").to_owned()))
    }

    async fn stale(&self, view: Uuid) -> Fallible<u64> {
        let place = self.case.place;
        let mut tx = self.case.db.store.workspace(place.org, place.ws).await?;
        let marked = Pipelines::mark_stale(&mut tx, &[view])
            .await
            .map_err(|e| e.message().to_owned())?;
        tx.commit().await?;
        Ok(marked)
    }
}

fn setup(case: &Case, work: &Work, holds: &'static [&'static str]) -> Setup {
    Setup {
        runs: Some((
            Arc::new(work.clone()),
            Arc::new(work.clone()),
            Arc::new(work.clone()),
        )),
        calendar: Some(Arc::new(Hourly)),
        ..case.fake.setup(holds)
    }
}

fn dataset(status: &str) -> DatasetRun {
    DatasetRun {
        name: "orders".to_owned(),
        status: status.to_owned(),
        ..DatasetRun::default()
    }
}

/// `orders` with a commit.
fn committed() -> DatasetRun {
    DatasetRun {
        refresh_id: Some("refresh-1".to_owned()),
        method: Some("APPEND".to_owned()),
        committed_us: Some(1_798_000_000_000_000),
        ..dataset("COMPLETED")
    }
}

fn failed(class: &str) -> Progress {
    Progress::Over {
        end: RunEnd::Failed,
        class: Some(class.to_owned()),
    }
}

const COMPLETED: Progress = Progress::Over {
    end: RunEnd::Completed,
    class: None,
};
const CANCELLED: Progress = Progress::Over {
    end: RunEnd::Cancelled,
    class: None,
};

#[path = "runs/events.rs"]
mod events;

#[tokio::test]
async fn a_run_goes_to_its_end_and_its_commit_is_in_the_lineage_once() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    assert_eq!(it.last("state").await?, "queued");
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.last("state").await?, "resolving");
    assert_eq!(it.datasets().await?, ["orders queued"]);
    assert!(it.work.shop().asks.is_empty(), "the state is written first");

    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.last("state").await?, "running");
    assert_eq!(it.last("engine").await?, "run-1");
    assert_eq!(
        it.case
            .place
            .texts(&it.case.db, "SELECT dataset_id::text FROM dataset_holds")
            .await?
            .len(),
        1,
        "a started run holds its dataset"
    );

    it.work.says(0, "RUNNING", vec![dataset("RUNNING")])?;
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.datasets().await?, ["orders running"]);
    assert!(it.work.shop().recorded.is_empty());

    it.work.says(0, "RUNNING", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.step(job_run).await?, Progress::Running);
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, COMPLETED);
    assert_eq!(it.step(job_run).await?, COMPLETED, "asked again");
    assert_eq!(it.last("state").await?, "completed");
    assert_eq!(it.last("settled").await?, "true");
    assert!(
        it.case
            .place
            .texts(&it.case.db, "SELECT dataset_id::text FROM dataset_holds")
            .await?
            .is_empty(),
        "a run that is over holds nothing"
    );
    assert_eq!(it.datasets().await?, ["orders completed"]);

    let recorded = it.work.shop().recorded.clone();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    let record = &recorded[0];
    assert!(matches!(record.run, LineageRun::Pipeline { .. }));
    assert_eq!(record.job_run_id, Some(job_run));
    assert_eq!(record.pipeline_id, Some(it.pipeline().await?));
    assert_eq!(record.targets.len(), 1);
    assert_eq!(record.sources.len(), 1);
    assert!(
        matches!(record.sources[0].object, LineageObject::Path { .. }),
        "{:?}",
        record.sources
    );
    Ok(())
}

#[tokio::test]
async fn an_engine_that_refuses_the_start_fails_the_run_with_its_class() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    it.step(job_run).await?;
    it.work.shop().refuses = Some("SOME_ENGINE_CLASS");
    assert_eq!(it.step(job_run).await?, failed("SOME_ENGINE_CLASS"));
    assert_eq!(it.last("class").await?, "SOME_ENGINE_CLASS");
    assert_eq!(it.datasets().await?, ["orders skipped"]);
    Ok(())
}

#[tokio::test]
async fn a_second_request_joins_the_run_that_waits_and_not_the_one_under_way() -> Fallible {
    let it = Running::new().await?;
    let first = it.queued().await?;
    let again = it.run(&json!({})).await?;
    assert_eq!(again.status, StatusCode::ACCEPTED, "{}", again.body);
    assert_eq!(it.work.shop().queued.len(), 1, "one run for both");

    it.step(first).await?;
    it.step(first).await?;
    let second = it.queued().await?;
    assert_ne!(first, second);
    assert_eq!(it.step(second).await?, Progress::Waiting("previous_run"));
    assert_eq!(it.last("wait").await?, "previous_run");
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(first).await?, COMPLETED);
    assert_eq!(it.step(second).await?, Progress::Running);
    assert_eq!(it.last("wait").await?, "");
    Ok(())
}

#[tokio::test]
async fn a_run_waits_until_the_one_before_is_known_to_be_over() -> Fallible {
    let it = Running::new().await?;
    let first = it.started().await?;
    it.work.shop().runs.clear();
    assert_eq!(it.step(first).await?, failed(RUN_LOST));
    assert_eq!(it.last("settled").await?, "false", "it may still write");

    let second = it.queued().await?;
    let waits = Progress::Waiting("compute_unreachable");
    assert_eq!(
        it.step(second).await?,
        waits,
        "the engine knows no such run"
    );
    it.work.shop().unreachable = true;
    assert_eq!(it.step(second).await?, waits, "the engine does not answer");
    assert_eq!(it.work.shop().asks.len(), 1);

    it.work.shop().stopped = true;
    assert_eq!(it.step(second).await?, Progress::Running);
    assert_eq!(it.last("state").await?, "resolving");
    let settled = it
        .texts("SELECT (settled_at IS NOT NULL)::text FROM updates ORDER BY queued_at LIMIT 1")
        .await?;
    assert_eq!(settled, ["true"]);
    Ok(())
}

#[tokio::test]
async fn a_run_waits_while_another_run_holds_one_of_its_datasets() -> Fallible<()> {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    it.case
        .change(
            "INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, trigger_kind, requested_by,
                                  request_id, state, queued_at, ended_at, settled_at)
             SELECT org_id, workspace_id, gen_random_uuid(), id, gen_random_uuid(), 'manual', gen_random_uuid(),
                    gen_random_uuid(), 'completed', now() - interval '1 hour', now(), now()
             FROM pipelines",
        )
        .await?;
    it.case
        .change(
            "INSERT INTO dataset_holds (org_id, workspace_id, dataset_id, update_id)
             SELECT d.org_id, d.workspace_id, d.id, u.id
             FROM pipeline_datasets d JOIN updates u ON u.workspace_id = d.workspace_id AND u.state = 'completed'",
        )
        .await?;
    assert_eq!(it.step(job_run).await?, Progress::Waiting("dataset_held"));

    it.case.change("DELETE FROM dataset_holds").await?;
    assert_ne!(it.step(job_run).await?, Progress::Waiting("dataset_held"));
    Ok(())
}

#[tokio::test]
async fn a_run_whose_compute_stopped_failed_and_the_next_one_starts() -> Fallible {
    let it = Running::new().await?;
    let first = it.started().await?;
    it.work.shop().stopped = true;
    assert_eq!(it.step(first).await?, failed(COMPUTE_LOST));
    assert_eq!(it.last("settled").await?, "true");
    let second = it.queued().await?;
    assert_eq!(it.step(second).await?, Progress::Running);
    Ok(())
}

#[tokio::test]
async fn an_engine_out_of_reach_ends_no_run() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    it.work.shop().unreachable = true;
    assert!(it.try_step(job_run).await.is_err());
    assert_eq!(it.last("state").await?, "running");
    it.work.shop().unreachable = false;
    it.work.says(0, "SOME_NEW_WORD", vec![dataset("ANOTHER")])?;
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.last("state").await?, "running");
    Ok(())
}

#[tokio::test]
async fn a_run_that_did_not_start_is_cancelled_at_once() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    let answer = it.stop().await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(it.last("state").await?, "cancelled");
    assert_eq!(it.work.shop().cancelled, [job_run]);
    assert_eq!(it.step(job_run).await?, CANCELLED);
    assert!(it.work.shop().asks.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_paused_pipeline_starts_nothing_until_it_is_resumed() -> Fallible {
    let it = Running::new().await?;
    let under_way = it.started().await?;
    let waits = it.queued().await?;
    let answer = it.call(":pause").await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.body["state"], "paused");
    assert_eq!(it.work.shop().cancelled, [waits], "not {under_way}");
    assert_eq!(it.last("state").await?, "cancelled");
    assert_eq!(it.step(under_way).await?, Progress::Running);

    let refused = it.run(&json!({})).await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(refused.class(), PAUSED);
    let again = it.call(":pause").await?;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);

    let answer = it.call(":resume").await?;
    assert_eq!(answer.body["state"], "active", "{}", answer.body);
    assert_eq!(it.work.shop().queued.len(), 2, "a resume starts no run");
    it.queued().await?;
    let records = it
        .texts(
            "SELECT action FROM audit_records WHERE action IN ('pipeline.pause', 'pipeline.resume') \
             ORDER BY action",
        )
        .await?;
    assert_eq!(records, ["pipeline.pause", "pipeline.resume"]);
    Ok(())
}

#[tokio::test]
async fn only_the_owner_starts_a_pipeline_that_awaits_its_owner() -> Fallible {
    let it = Running::new().await?;
    let place = &it.case.place;
    let mut tx = it.case.db.store.workspace(place.org, place.ws).await?;
    sqlx::query("UPDATE pipelines SET engine_state = 'awaiting_owner'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let refused = it.run(&json!({})).await?;
    assert_eq!(refused.class(), AWAITING_OWNER, "{}", refused.body);
    let refused = it.call(":pause").await?;
    assert_eq!(refused.class(), AWAITING_OWNER, "{}", refused.body);
    let manager = it.other(ALL)?;
    let refused = send(&manager, "POST", &it.case.at(":resume"), None).await?;
    assert_eq!(refused.class(), AWAITING_OWNER, "{}", refused.body);
    let answer = it.call(":resume").await?;
    assert_eq!(answer.body["state"], "active", "{}", answer.body);
    it.queued().await?;
    Ok(())
}

#[tokio::test]
async fn a_pause_needs_write_and_a_deployed_pipeline() -> Fallible {
    let it = Running::over(Case::new().await?)?;
    for call in [":pause", ":resume"] {
        let answer = it.call(call).await?;
        assert_eq!(answer.status, StatusCode::CONFLICT, "{}", answer.body);
        assert_eq!(answer.class(), NOT_DEPLOYED);
        let reader = it.other(&["read"])?;
        let refused = send(&reader, "POST", &it.case.at(call), None).await?;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
        let unseen = send(&it.other(&[])?, "POST", &it.case.at(call), None).await?;
        assert_eq!(unseen.status, StatusCode::NOT_FOUND, "{}", unseen.body);
    }
    Ok(())
}

#[tokio::test]
async fn a_cancelled_run_is_over_when_the_engine_says_so_and_keeps_its_commits() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    it.work.says(0, "RUNNING", vec![committed()])?;
    let answer = it.stop().await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(it.last("cancel").await?, "true");
    assert_eq!(it.last("state").await?, "running", "the engine still runs");
    assert_eq!(
        it.may_commit(it.token().await?).await?,
        Err(RUN_STALE.to_owned())
    );

    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.work.shop().stops, ["run-1"]);
    it.work.says(0, "CANCELLED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, CANCELLED);
    assert_eq!(it.datasets().await?, ["orders completed"]);
    assert_eq!(it.work.shop().recorded.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_cancelled_run_whose_compute_stopped_is_cancelled() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    let place = it.case.place;
    it.pipelines
        .cancel_run(place.org, place.ws, job_run, None, None)
        .await
        .map_err(|e| e.message().to_owned())?;
    it.work.shop().stopped = true;
    assert_eq!(it.step(job_run).await?, CANCELLED);
    assert_eq!(it.datasets().await?, ["orders cancelled"]);
    Ok(())
}

#[tokio::test]
async fn a_source_that_got_a_filter_fails_the_run_before_the_engine_is_asked() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    it.case.fake.world().unreadable = Some(FILTERED);
    assert_eq!(it.step(job_run).await?, failed(FILTERED));
    assert_eq!(it.last("class").await?, FILTERED);
    assert!(it.work.shop().asks.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_commit_needs_a_run_under_way_and_sources_it_may_still_read() -> Fallible {
    let it = Running::new().await?;
    let stale = Err(RUN_STALE.to_owned());
    assert_eq!(it.may_commit(0).await?, stale, "no run");
    let job_run = it.queued().await?;
    it.step(job_run).await?;
    assert_eq!(
        it.may_commit(it.token().await?).await?,
        stale,
        "not asked for"
    );
    it.step(job_run).await?;
    let token = it.token().await?;
    assert_eq!(it.may_commit(token).await?, Ok(()));
    assert_eq!(it.may_commit(token - 1).await?, stale, "an older token");
    assert_eq!(it.may_commit(token + 1).await?, stale, "a token of no ask");

    it.case.fake.world().filtered_later = true;
    assert_eq!(it.may_commit(token).await?, Err(FILTERED.to_owned()));
    it.case.fake.world().filtered_later = false;
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, COMPLETED);
    assert_eq!(it.may_commit(token).await?, stale, "over");
    Ok(())
}

/// Blocks `orders` by one policy since `since`, released when `released`.
async fn block(it: &Running, since: &str, released: bool) -> Fallible {
    let place = it.case.place;
    let mut tx = it.case.db.store.workspace(place.org, place.ws).await?;
    let done = sqlx::query(
        "UPDATE pipeline_datasets SET policy_block = jsonb_build_array(jsonb_build_object( \
         'id', gen_random_uuid(), 'source', gen_random_uuid(), 'policy', gen_random_uuid(), 'since', now() + $1::interval, \
         'released_at', CASE WHEN $2 THEN now() END)) WHERE name = 'orders'",
    )
    .bind(since)
    .bind(released)
    .execute(&mut *tx)
    .await?;
    assert_eq!(done.rows_affected(), 1);
    tx.commit().await?;
    Ok(())
}

const BLOCKED: &str = "KRISHIV_PIPELINE_DATASET_BLOCKED";

#[tokio::test]
async fn a_run_that_started_before_a_block_commits_nothing_even_after_its_release() -> Fallible {
    let it = Running::new().await?;
    it.started().await?;
    let token = it.token().await?;
    assert_eq!(it.may_commit(token).await?, Ok(()));
    block(&it, "0", false).await?;
    assert_eq!(it.may_commit(token).await?, Err(BLOCKED.to_owned()));
    block(&it, "0", true).await?;
    assert_eq!(it.may_commit(token).await?, Err(BLOCKED.to_owned()));
    // A block that was released before the run began is no reason.
    block(&it, "-1 hour", true).await?;
    assert_eq!(it.may_commit(token).await?, Ok(()));
    Ok(())
}

#[tokio::test]
async fn a_blocked_dataset_is_filled_by_no_new_run_until_its_release() -> Fallible {
    let it = Running::new().await?;
    block(&it, "-1 hour", false).await?;
    let job_run = it.queued().await?;
    assert_eq!(it.step(job_run).await?, failed(BLOCKED));
    assert!(it.work.shop().asks.is_empty());

    block(&it, "-1 hour", true).await?;
    it.started().await?;
    assert_eq!(it.may_commit(it.token().await?).await?, Ok(()));
    Ok(())
}

/// A block is told before a filter that reached the source: the first needs a person, whatever the second says.
#[tokio::test]
async fn a_blocked_dataset_says_so_also_when_its_source_is_filtered() -> Fallible {
    let it = Running::new().await?;
    block(&it, "-1 hour", false).await?;
    it.case.fake.world().unreadable = Some(FILTERED);
    let job_run = it.queued().await?;
    assert_eq!(it.step(job_run).await?, failed(BLOCKED));
    assert!(it.work.shop().asks.is_empty());

    block(&it, "-1 hour", true).await?;
    let job_run = it.queued().await?;
    assert_eq!(it.step(job_run).await?, failed(FILTERED));
    Ok(())
}

/// The same for a commit of a run that is under way.
#[tokio::test]
async fn a_commit_to_a_blocked_dataset_says_so_also_when_its_source_is_filtered() -> Fallible {
    let it = Running::new().await?;
    it.started().await?;
    let token = it.token().await?;
    it.case.fake.world().filtered_later = true;
    assert_eq!(it.may_commit(token).await?, Err(FILTERED.to_owned()));
    block(&it, "0", false).await?;
    assert_eq!(it.may_commit(token).await?, Err(BLOCKED.to_owned()));
    Ok(())
}

/// A run of the version that all runs before it had: nothing else was read, so nothing is kept.
#[tokio::test]
async fn the_first_run_that_records_all_sources_keeps_nothing_when_nothing_changed() -> Fallible {
    let it = Running::new().await?;
    it.sql("UPDATE dataset_sources SET first_run_at = now()")
        .await?;
    it.sql("UPDATE pipelines SET sources_complete = false")
        .await?;
    let before = "SELECT concat_ws(' ', dataset_name, source_name, retired_at, indirect) FROM dataset_sources";
    let sources = it.texts(before).await?;
    assert!(!sources.is_empty());
    it.started().await?;
    assert_eq!(it.texts(before).await?, sources);
    assert_eq!(
        it.texts("SELECT sources_complete::text FROM pipelines")
            .await?,
        ["true"]
    );
    Ok(())
}

/// A dataset that reads no table has no row among the sources; its table is known from the dataset itself.
#[tokio::test]
async fn the_lineage_of_a_commit_names_the_table_of_the_dataset() -> Fallible {
    let it = Running::new().await?;
    let table = it
        .texts("SELECT table_id::text FROM pipeline_datasets WHERE name = 'orders'")
        .await?;
    let job_run = it.started().await?;
    it.sql("UPDATE dataset_sources SET target_table_id = NULL")
        .await?;
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, COMPLETED);
    let recorded = it.work.shop().recorded.clone();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    let LineageObject::Table { object_id } = &recorded[0].targets[0].object else {
        return Err(format!("{:?}", recorded[0].targets).into());
    };
    assert_eq!([object_id.to_string()].as_slice(), table);
    Ok(())
}

#[tokio::test]
async fn a_run_that_read_a_changed_view_begins_again_as_a_new_request() -> Fallible {
    let it = Running::new().await?;
    let view = Uuid::now_v7();
    it.case.fake.world().views = vec![UsedName {
        name: "main.raw.recent".to_owned(),
        view_id: view,
        view_version: 1,
    }];
    let job_run = it.started().await?;
    let request = it.last("request").await?;
    assert_eq!(it.stale(Uuid::now_v7()).await?, 0, "a view it did not read");
    let token = it.token().await?;
    assert_eq!(it.may_commit(token).await?, Ok(()));
    assert_eq!(it.stale(view).await?, 1);
    assert_eq!(it.may_commit(token).await?, Err(RUN_STALE.to_owned()));

    it.work.says(0, "FAILED", vec![dataset("FAILED")])?;
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.last("state").await?, "initializing");
    assert_eq!(it.last("engine").await?, "");
    assert_ne!(it.last("request").await?, request);

    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.datasets().await?, ["orders queued"]);
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.last("engine").await?, "run-2");
    assert_eq!(it.may_commit(token).await?, Err(RUN_STALE.to_owned()));
    assert_eq!(it.token().await?, token + 1);
    it.work.says(1, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, COMPLETED);
    Ok(())
}

#[tokio::test]
async fn a_failed_run_keeps_the_class_of_the_engine() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    it.work.says(0, "FAILED", vec![dataset("QUEUED")])?;
    assert_eq!(it.step(job_run).await?, failed(RUN_FAILED), "it named none");
    assert_eq!(it.datasets().await?, ["orders skipped"]);

    let next = it.started().await?;
    it.work.says(1, "FAILED", vec![dataset("FAILED")])?;
    for run in it.work.shop().runs.values_mut() {
        run.error_class = Some("DIVIDE_BY_ZERO".to_owned());
    }
    assert_eq!(it.step(next).await?, failed("DIVIDE_BY_ZERO"));
    Ok(())
}

#[tokio::test]
async fn the_method_told_is_that_of_the_last_commit() -> Fallible {
    let kept = "SELECT coalesce(last_method, 'none') FROM pipeline_datasets";
    let with = |method: &str, run: DatasetRun| DatasetRun {
        method: Some(method.to_owned()),
        ..run
    };
    let it = Running::new().await?;
    let first = it.started().await?;
    it.work
        .says(0, "SUCCEEDED", vec![with("incremental", committed())])?;
    assert_eq!(it.step(first).await?, COMPLETED);
    assert_eq!(it.texts(kept).await?, ["incremental"]);

    let second = it.started().await?;
    it.work
        .says(1, "RUNNING", vec![with("full", dataset("RUNNING"))])?;
    it.step(second).await?;
    assert_eq!(it.texts(kept).await?, ["incremental"], "while it runs");
    it.work
        .says(1, "FAILED", vec![with("full", dataset("FAILED"))])?;
    assert_eq!(it.step(second).await?, failed(RUN_FAILED));
    assert_eq!(it.texts(kept).await?, ["incremental"], "after it failed");

    // A commit whose method the engine does not tell is not credited with the one before.
    let third = it.started().await?;
    let untold = DatasetRun {
        method: None,
        committed_us: Some(1_798_000_001_000_000),
        ..committed()
    };
    it.work.says(2, "SUCCEEDED", vec![untold])?;
    assert_eq!(it.step(third).await?, COMPLETED);
    assert_eq!(it.texts(kept).await?, ["none"]);
    Ok(())
}

#[tokio::test]
async fn a_table_that_a_full_refresh_empties_has_no_last_method() -> Fallible {
    let it = Running::new().await?;
    let first = it.started().await?;
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(first).await?, COMPLETED);
    let kept =
        "SELECT concat_ws(' ', last_method, last_good_refresh_at IS NULL) FROM pipeline_datasets";
    assert_eq!(it.texts(kept).await?, ["APPEND f"]);

    let asked = it
        .run(&json!({
            "full_refresh": ["orders"], "reason": "a late fix", "confirm_data_loss": ["orders"]
        }))
        .await?;
    assert_eq!(asked.status, StatusCode::ACCEPTED, "{}", asked.body);
    let second = *it.work.shop().queued.last().ok_or("nothing was queued")?;
    it.step(second).await?;
    it.step(second).await?;
    assert_eq!(it.last("state").await?, "running");
    assert_eq!(it.texts(kept).await?, ["t"]);
    Ok(())
}

#[tokio::test]
async fn the_state_tells_the_name_that_a_run_of_one_dataset_is_asked_with() -> Fallible {
    let it = Running::new().await?;
    let path = it
        .case
        .place
        .path("")
        .replace("/pipelines", "/datasets/main.sales.orders/state");
    let state = send(&it.owner, "GET", &path, None).await?;
    assert_eq!(state.status, StatusCode::OK, "{}", state.body);
    let name = &state.body["pipeline"]["dataset"];
    // The pipeline's own spelling, and not the catalog's name that was asked for.
    assert_eq!(name, "orders");
    let run = it.run(&json!({ "datasets": [name] })).await?;
    assert_eq!(run.status, StatusCode::ACCEPTED, "{}", run.body);
    Ok(())
}

#[tokio::test]
async fn lineage_that_is_refused_stops_no_run_and_an_error_is_tried_again() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    it.work.says(0, "RUNNING", vec![committed()])?;
    it.work.shop().no_lineage = Some(ErrorCode::Unavailable);
    assert!(it.try_step(job_run).await.is_err());
    it.work.shop().no_lineage = None;
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.work.shop().recorded.len(), 1);
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, COMPLETED);

    let next = it.started().await?;
    it.work.shop().no_lineage = Some(ErrorCode::InvalidRequest);
    it.work.says(1, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(next).await?, COMPLETED);
    assert_eq!(it.work.shop().recorded.len(), 1);
    Ok(())
}

#[tokio::test]
async fn the_run_of_a_deleted_pipeline_is_cancelled() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    let place = it.case.place;
    let mut tx = it.case.db.store.workspace(place.org, place.ws).await?;
    sqlx::query("UPDATE pipelines SET deleted_at = now()")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(it.step(job_run).await?, CANCELLED);
    assert_eq!(it.step(Uuid::now_v7()).await?, CANCELLED, "no such run");
    Ok(())
}

#[tokio::test]
async fn a_pipeline_without_a_live_version_has_nothing_to_run() -> Fallible {
    let it = Running::over(Case::new().await?)?;
    let answer = it.run(&json!({})).await?;
    assert_eq!(answer.status, StatusCode::CONFLICT, "{}", answer.body);
    assert_eq!(answer.class(), NOT_DEPLOYED);
    assert!(it.work.shop().queued.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_run_needs_write_and_a_full_refresh_needs_manage_and_a_reason() -> Fallible {
    let it = Running::new().await?;
    let path = it.case.at(":run");
    let (plain, full) = (
        json!({}),
        json!({ "full_refresh": ["orders"], "confirm_data_loss": ["orders"], "reason": "a late fix" }),
    );
    let unseen = send(&it.other(&[])?, "POST", &path, Some(&plain)).await?;
    assert_eq!(unseen.status, StatusCode::NOT_FOUND, "{}", unseen.body);
    let reader = it.other(&["read"])?;
    let refused = send(&reader, "POST", &path, Some(&plain)).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let refused = send(&reader, "POST", &it.case.at(":stop"), None).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let writer = it.other(&["read", "write"])?;
    let refused = send(&writer, "POST", &path, Some(&full)).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let manager = it.other(ALL)?;
    let bare = json!({ "full_refresh": ["orders"] });
    let refused = send(&manager, "POST", &path, Some(&bare)).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    assert!(it.work.shop().queued.is_empty());

    let answer = send(&writer, "POST", &path, Some(&plain)).await?;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    let answer = send(&manager, "POST", &path, Some(&full)).await?;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    Ok(())
}

#[tokio::test]
async fn a_full_refresh_of_a_streaming_table_needs_its_name_again() -> Fallible {
    let it = Running::new().await?;
    // A run that waits already is not joined by a request that is refused.
    it.queued().await?;
    let mut body = json!({ "full_refresh": ["orders"], "reason": "a late fix" });
    let refused = it.run(&body).await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(refused.class(), MAY_LOSE_DATA);
    assert!(
        refused
            .body
            .to_string()
            .contains(r#""datasets":["orders"]"#),
        "{}",
        refused.body
    );
    body["confirm_data_loss"] = json!(["orders", "others"]);
    let refused = it.run(&body).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    let asked = "SELECT array_to_string(full_refresh, ',') FROM updates";
    assert_eq!(it.texts(asked).await?, [""]);

    body["confirm_data_loss"] = json!(["orders"]);
    let answer = it.run(&body).await?;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    assert_eq!(it.texts(asked).await?, ["orders"]);
    Ok(())
}

#[tokio::test]
async fn a_full_refresh_that_the_engine_chose_is_one_event() -> Fallible {
    let events = "SELECT concat_ws(' ', dataset_name, detail->>'reason') FROM pipeline_events \
                  WHERE kind = 'full_refresh'";
    let with = |status: &str, reason: &str| DatasetRun {
        reasons: vec!["source_changed".to_owned(), reason.to_owned()],
        ..dataset(status)
    };
    let it = Running::new().await?;
    let job_run = it.started().await?;
    it.work
        .says(0, "RUNNING", vec![with("RUNNING", "initial_refresh")])?;
    it.step(job_run).await?;
    assert!(it.texts(events).await?.is_empty());
    for status in ["RUNNING", "RUNNING", "COMPLETED"] {
        it.work
            .says(0, "RUNNING", vec![with(status, "missing_operator_state")])?;
        it.step(job_run).await?;
    }
    assert_eq!(it.texts(events).await?, ["orders missing_operator_state"]);
    Ok(())
}

#[tokio::test]
async fn the_events_and_the_run_tell_how_and_why_a_dataset_is_refreshed() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    let why = |status: &str, reasons: &[&str]| DatasetRun {
        method: (!reasons.is_empty()).then(|| "full".to_owned()),
        reasons: reasons.iter().map(|r| (*r).to_owned()).collect(),
        ..dataset(status)
    };
    let both = ["non_incremental_operator(window)", "source_schema_changed"];
    // The engine says it only after it began, and then again with every answer.
    for said in [
        why("RUNNING", &[]),
        why("RUNNING", &both),
        why("RUNNING", &both),
        why("COMPLETED", &both),
    ] {
        it.work.says(0, "RUNNING", vec![said])?;
        it.step(job_run).await?;
    }
    let events = "SELECT concat_ws(' ', detail->>'state', detail->>'method', detail->>'reasons') \
                  FROM pipeline_events WHERE kind = 'dataset_state' ORDER BY seq";
    let told = r#"full ["non_incremental_operator(window)", "source_schema_changed"]"#;
    assert_eq!(
        it.texts(events).await?,
        [
            "running".to_owned(),
            format!("running {told}"),
            format!("completed {told}"),
        ]
    );
    let stored =
        "SELECT concat_ws(' ', method, reason, array_to_string(reasons, ',')) FROM table_refreshes";
    assert_eq!(
        it.texts(stored).await?,
        [format!("full {} {}", both[0], both.join(","))]
    );
    Ok(())
}

#[tokio::test]
async fn old_runs_and_events_are_removed_and_what_is_still_needed_stays() -> Fallible {
    let it = Running::new().await?;
    // The name of a run is its reason: its state, how many days ago it ended, and what else sets it apart. The newest
    // whole one is of a server that does not know `every_dataset`.
    it.sql(
        "INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, state, trigger_kind, requested_by, \
             request_id, requested_datasets, every_dataset, engine_run_id, reason, queued_at, started_at, ended_at, settled_at) \
         SELECT p.org_id, p.workspace_id, gen_random_uuid(), p.id, gen_random_uuid(), r.state, 'manual', \
             gen_random_uuid(), gen_random_uuid(), r.asked::text[], r.asked = '{}' AND r.name <> 'whole, newest', r.engine, r.name, \
             now() - make_interval(days => r.days), now() - make_interval(days => r.days), \
             now() - make_interval(days => r.days), \
             CASE WHEN r.settled THEN now() - make_interval(days => r.days) END \
         FROM pipelines p, (VALUES \
             ('whole, older', 'completed', '{}', 'e1', 60, true), \
             ('whole, newest', 'completed', '{}', 'e2', 50, true), \
             ('not known to be over', 'failed', '{}', 'e3', 45, false), \
             ('of one dataset', 'completed', '{orders}', 'e4', 40, true), \
             ('never started', 'cancelled', '{}', NULL, 35, false), \
             ('last', 'failed', '{}', 'e5', 31, true)) r (name, state, asked, engine, days, settled)",
    )
    .await?;
    it.sql(
        "INSERT INTO pipeline_events (org_id, workspace_id, update_id, seq, kind, source, at) \
         SELECT org_id, workspace_id, id, 1000, 'test', 'platform', ended_at FROM updates",
    )
    .await?;
    let trimmed = |answer: Result<u64, ApiError>| answer.map_err(|e| e.message().to_owned());
    let kept = "SELECT coalesce(reason, 'new') FROM updates ORDER BY queued_at";

    assert_eq!(trimmed(it.pipelines.trim_runs().await)?, 3);
    assert_eq!(
        it.texts(kept).await?,
        ["whole, newest", "not known to be over", "last"]
    );
    assert_eq!(it.texts("SELECT kind FROM pipeline_events").await?.len(), 3);
    assert_eq!(trimmed(it.pipelines.trim_runs().await)?, 0);
    assert_eq!(trimmed(it.pipelines.trim_events().await)?, 3);

    // Once the engine's run is known to be over, and a newer whole run has completed, only what is recent stays.
    it.sql(
        "UPDATE updates SET settled_at = ended_at, \
         ended_at = CASE reason WHEN 'last' THEN now() - interval '29 days' ELSE ended_at END",
    )
    .await?;
    let job_run = it.started().await?;
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, COMPLETED);
    assert_eq!(trimmed(it.pipelines.trim_runs().await)?, 2);
    assert_eq!(it.texts(kept).await?, ["last", "new"]);
    Ok(())
}

#[tokio::test]
async fn another_organization_sees_and_moves_no_run() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    let other = Workspace::make(&it.case.db, "other").await?;
    let theirs = it
        .pipelines
        .advance(other.org, other.ws, job_run, &Guard::Attempt(attempt(0)))
        .await
        .map_err(|e| e.message().to_owned())?;
    assert_eq!(theirs, CANCELLED, "no such run there");
    it.pipelines
        .cancel_run(other.org, other.ws, job_run, None, None)
        .await
        .map_err(|e| e.message().to_owned())?;
    assert_eq!(it.last("state").await?, "queued");
    assert_eq!(it.last("cancel").await?, "false");
    Ok(())
}

#[tokio::test]
async fn another_organization_reads_nothing_of_a_run() -> Fallible {
    let it = Running::new().await?;
    it.started().await?;
    let other = Workspace::make(&it.case.db, "other").await?;
    for count in [
        "SELECT count(*)::text FROM updates",
        "SELECT count(*)::text FROM table_refreshes",
        "SELECT count(*)::text FROM pipeline_events",
    ] {
        assert_ne!(it.texts(count).await?, ["0"], "{count}");
        assert_eq!(other.texts(&it.case.db, count).await?, ["0"], "{count}");
    }

    let theirs = app(&it.case.db, other.person(), setup(&it.case, &it.work, ALL))?;
    let runs = send(&it.owner, "GET", &it.case.at("/updates"), None).await?;
    let run = runs.body["items"][0]["id"].as_str().ok_or("no run")?;
    let pipeline = it.pipeline().await?;
    for rest in [
        "/updates".to_owned(),
        format!("/updates/{run}"),
        "/events".to_owned(),
        "/graph".to_owned(),
        "/triggers".to_owned(),
    ] {
        let own = send(&it.owner, "GET", &it.case.at(&rest), None).await?;
        assert_eq!(own.status, StatusCode::OK, "{rest}: {}", own.body);
        // By the address in their own workspace, and by the one in ours.
        for path in [other.path(&format!("/{pipeline}{rest}")), it.case.at(&rest)] {
            let read = send(&theirs, "GET", &path, None).await?;
            assert_eq!(read.status, StatusCode::NOT_FOUND, "{path}: {}", read.body);
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_job_run_cancelled_before_its_run_started_ends_it() -> Fallible {
    let it = Running::new().await?;
    let place = it.case.place;
    let first = it.queued().await?;
    it.pipelines
        .cancel_run(place.org, place.ws, first, None, None)
        .await
        .map_err(|e| e.message().to_owned())?;
    assert_eq!(it.last("state").await?, "cancelled");
    assert_ne!(
        it.queued().await?,
        first,
        "the next request has its own run"
    );
    assert_eq!(it.last("state").await?, "queued");
    Ok(())
}

#[tokio::test]
async fn a_request_does_not_join_a_run_whose_job_run_is_over() -> Fallible {
    let it = Running::new().await?;
    let first = it.queued().await?;
    let cancelled = JobEnd {
        cancelled: true,
        ..JobEnd::default()
    };
    it.work.shop().ended.insert(first, Some(cancelled));
    assert_ne!(it.queued().await?, first, "it has its own run");
    assert_eq!(it.last("state").await?, "queued");
    let left = it.pipelines.end_left_runs().await;
    let left = left.map_err(|e| e.message().to_owned())?;
    assert_eq!(left, Left::default(), "the first is over already");
    Ok(())
}

#[tokio::test]
async fn a_run_whose_job_run_is_over_is_ended() -> Fallible {
    let it = Running::new().await?;
    let sweep = async || {
        it.pipelines
            .end_left_runs()
            .await
            .map_err(|e| e.message().to_owned())
    };
    let first = it.queued().await?;
    assert_eq!(sweep().await?, Left::default(), "its job run is not over");
    assert_eq!(it.last("state").await?, "queued");

    it.work.shop().ended.insert(first, None);
    let left = sweep().await?;
    assert_eq!((left.ended, left.skipped.len()), (0, 1));
    assert_eq!(it.last("state").await?, "queued");

    let timed_out = JobEnd {
        class: Some("TASK_TIMEOUT".to_owned()),
        ..JobEnd::default()
    };
    it.work.shop().ended.insert(first, Some(timed_out));
    assert_eq!(sweep().await?.ended, 1);
    assert_eq!(it.last("state").await?, "failed");
    assert_eq!(it.last("class").await?, "TASK_TIMEOUT");

    // One that started ends when the engine says so.
    let second = it.started().await?;
    let cancelled = JobEnd {
        cancelled: true,
        ..JobEnd::default()
    };
    it.work.shop().ended.insert(second, Some(cancelled));
    assert_eq!(sweep().await?, Left::default());
    assert_eq!(it.last("cancel").await?, "true");
    assert_eq!(it.work.shop().stops, ["run-1"]);
    it.work.says(0, "CANCELLED", vec![dataset("CANCELLED")])?;
    assert_eq!(sweep().await?.ended, 1);
    assert_eq!(it.last("state").await?, "cancelled");

    // One whose job run failed keeps that failure, though the engine only says that it was cancelled.
    let third = it.started().await?;
    let timed_out = JobEnd {
        class: Some("TASK_TIMEOUT".to_owned()),
        ..JobEnd::default()
    };
    it.work.shop().ended.insert(third, Some(timed_out));
    assert_eq!(sweep().await?, Left::default());
    assert_eq!(it.last("cancel").await?, "true");
    it.work.says(1, "CANCELLED", vec![dataset("CANCELLED")])?;
    assert_eq!(sweep().await?.ended, 1);
    assert_eq!(it.last("state").await?, "failed");
    assert_eq!(it.last("class").await?, "TASK_TIMEOUT");
    Ok(())
}

#[tokio::test]
async fn a_run_stopped_for_a_failure_fails_with_it_unless_someone_cancelled_it_first() -> Fallible {
    const WHY: Option<(&str, &str)> = Some(("TASK_TIMEOUT", "The task ran out of time."));
    for (asked, state) in [([WHY, None], "failed"), ([None, WHY], "cancelled")] {
        for compute_stopped in [false, true] {
            let it = Running::new().await?;
            let job_run = it.started().await?;
            let place = it.case.place;
            for why in asked {
                it.pipelines
                    .cancel_run(place.org, place.ws, job_run, None, why)
                    .await
                    .map_err(|e| e.message().to_owned())?;
            }
            if compute_stopped {
                it.work.shop().stopped = true;
            } else {
                it.work.says(0, "CANCELLED", vec![dataset("CANCELLED")])?;
            }
            it.step(job_run).await?;
            assert_eq!(it.last("state").await?, state, "{compute_stopped}");
            if state == "failed" {
                assert_eq!(it.last("class").await?, "TASK_TIMEOUT");
            }
            assert_eq!(it.last("settled").await?, "true");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_run_that_the_engine_refuses_to_read_fails_and_may_still_write() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    it.work.shop().unread = Some(NOT_DEPLOYED);
    assert_eq!(it.step(job_run).await?, failed(NOT_DEPLOYED));
    assert_eq!(it.last("state").await?, "failed");
    assert_eq!(it.last("class").await?, NOT_DEPLOYED);
    assert_eq!(it.last("settled").await?, "false");
    Ok(())
}

#[tokio::test]
async fn a_run_that_was_joined_keeps_its_first_reason_except_for_a_full_refresh() -> Fallible {
    let it = Running::new().await?;
    let full = json!({ "full_refresh": ["orders"], "confirm_data_loss": ["orders"], "reason": "the source was repaired" });
    for (body, reason) in [
        (json!({ "reason": "the nightly load" }), "the nightly load"),
        (json!({ "reason": "me too" }), "the nightly load"),
        (full, "the source was repaired"),
        (json!({}), "the source was repaired"),
    ] {
        let answer = it.run(&body).await?;
        assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
        assert_eq!(it.texts("SELECT reason FROM updates").await?, [reason]);
    }
    Ok(())
}

#[tokio::test]
async fn a_pipeline_that_reads_a_connection_shows_no_error_text() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    it.work.says(0, "FAILED", vec![dataset("FAILED")])?;
    for run in it.work.shop().runs.values_mut() {
        run.error_message = Some("the row 4711 is wrong".to_owned());
    }
    it.step(job_run).await?;
    let path = it.case.at("/updates");
    let seen = send(&it.owner, "GET", &path, None).await?;
    assert_eq!(seen.status, StatusCode::OK, "{}", seen.body);
    assert!(seen.body.to_string().contains("4711"), "{}", seen.body);
    it.case.fake.world().connection = Some(Uuid::from_u128(9));
    let seen = send(&it.owner, "GET", &path, None).await?;
    assert_eq!(seen.status, StatusCode::OK, "{}", seen.body);
    assert!(!seen.body.to_string().contains("4711"), "{}", seen.body);
    Ok(())
}

/// Schedules without a clock to wait for: `hourly` is an hour from now, `never` has no date to come.
struct Hourly;

impl Calendar for Hourly {
    fn next(
        &self,
        expression: &str,
        _time_zone: &str,
        after: jiff::Timestamp,
    ) -> Result<Option<jiff::Timestamp>, String> {
        match expression {
            "hourly" => Ok(Some(after + jiff::SignedDuration::from_hours(1))),
            "never" => Ok(None),
            _ => Err("it is no schedule".to_owned()),
        }
    }
}

fn hourly() -> Value {
    json!({ "kind": "cron", "expression": "hourly", "time_zone": "UTC" })
}

fn lag(seconds: i64) -> Value {
    json!({ "kind": "target_lag", "seconds": seconds })
}

impl Running {
    async fn put(&self, triggers: Value) -> Fallible<Answer> {
        let body = json!({ "triggers": triggers });
        send(&self.owner, "PUT", &self.case.at("/triggers"), Some(&body)).await
    }

    /// Sets the triggers, which have to be taken.
    async fn triggered(&self, triggers: Value) -> Fallible {
        self.owned().await?;
        let answer = self.put(triggers).await?;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        Ok(())
    }

    /// Makes the pipeline's owner a member of the workspace, whom its triggers can run as.
    async fn owned(&self) -> Fallible {
        let place = self.case.place;
        let mut tx = self.case.db.store.workspace(place.org, place.ws).await?;
        for statement in [
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             SELECT org_id, owner_principal, 'person', 'Olga', 'olga', 'olga@example.com', 'olga@example.com' \
             FROM pipelines ON CONFLICT DO NOTHING",
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
             SELECT org_id, workspace_id, owner_principal, owner_principal FROM pipelines ON CONFLICT DO NOTHING",
        ] {
            sqlx::query(statement).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Why a pass over the triggers could not start a run, for each that it speaks of. It starts none.
    async fn refused(&self) -> Fallible<Vec<String>> {
        let fired = self
            .pipelines
            .fire_triggers()
            .await
            .map_err(|e| e.message().to_owned())?;
        assert_eq!(fired.started, 0);
        Ok(fired.skipped.into_iter().map(|(_, why)| why).collect())
    }

    /// The administrator's word after a restore, as `platformd restore start-pipelines` gives it.
    async fn confirm_stopped(&self) -> Fallible {
        let mut owner = self.case.db.connect(Role::Owner).await?;
        for pipeline in marked(&mut owner).await? {
            assert!(start(&mut owner, &pipeline).await?);
        }
        Ok(())
    }

    async fn sql(&self, statement: &'static str) -> Fallible {
        let place = self.case.place;
        let mut tx = self.case.db.store.workspace(place.org, place.ws).await?;
        let done = sqlx::query(statement).execute(&mut *tx).await?;
        assert!(done.rows_affected() > 0, "{statement}");
        tx.commit().await?;
        Ok(())
    }

    /// How many runs a pass over the triggers starts, with nothing going wrong.
    async fn fire(&self) -> Fallible<u32> {
        let fired = self
            .pipelines
            .fire_triggers()
            .await
            .map_err(|e| e.message().to_owned())?;
        assert_eq!(fired.skipped, []);
        Ok(fired.started)
    }

    /// Whether the next time of the schedule is still to come.
    async fn waits(&self) -> Fallible<bool> {
        let rows = self
            .texts("SELECT (next_fire_at > now())::text FROM pipeline_triggers")
            .await?;
        assert_eq!(rows.len(), 1, "{rows:?}");
        Ok(rows == ["true"])
    }

    /// A run of every dataset that ends well.
    async fn completed(&self) -> Fallible {
        let job_run = self.started().await?;
        self.work.says(0, "SUCCEEDED", vec![committed()])?;
        assert_eq!(self.step(job_run).await?, COMPLETED);
        Ok(())
    }
}

#[tokio::test]
async fn triggers_are_replaced_as_a_whole_and_no_other_organization_sees_them() -> Fallible {
    let it = Running::new().await?;
    let path = it.case.at("/triggers");
    let none = send(&it.owner, "GET", &path, None).await?;
    assert_eq!(none.body, json!({ "triggers": [] }));

    let set = it.put(json!([hourly(), lag(3600)])).await?;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    let read = send(&it.owner, "GET", &path, None).await?;
    assert_eq!(read.body, set.body);
    let shown = &read.body["triggers"];
    assert_eq!(shown[0]["trigger"], hourly(), "{shown}");
    assert!(shown[0]["next_run_at"].is_string(), "{shown}");
    assert_eq!(shown[1]["trigger"], lag(3600), "{shown}");
    assert!(shown[1].get("next_run_at").is_none(), "{shown}");

    let foreign = Workspace::make(&it.case.db, "v").await?;
    let count = "SELECT count(*)::text FROM pipeline_triggers";
    assert_eq!(it.texts(count).await?, ["2"]);
    assert_eq!(foreign.texts(&it.case.db, count).await?, ["0"]);

    it.triggered(json!([])).await?;
    assert_eq!(it.texts(count).await?, ["0"]);
    let records = it
        .texts("SELECT outcome FROM audit_records WHERE details ? 'triggers'")
        .await?;
    assert_eq!(records, ["allowed", "allowed"]);
    Ok(())
}

#[tokio::test]
async fn another_organization_sets_no_trigger_and_pauses_and_resumes_nothing() -> Fallible {
    let it = Running::new().await?;
    it.triggered(json!([hourly()])).await?;
    let other = Workspace::make(&it.case.db, "other").await?;
    let theirs = app(&it.case.db, other.person(), setup(&it.case, &it.work, ALL))?;
    let pipeline = it.pipeline().await?;
    let none = json!({ "triggers": [] });
    let state = "SELECT engine_state FROM pipelines";
    // A resume is tried on a paused pipeline, where it would change something.
    for (method, rest, body, stays) in [
        ("PUT", "/triggers", Some(&none), "active"),
        ("POST", ":pause", None, "active"),
        ("POST", ":resume", None, "paused"),
    ] {
        if stays == "paused" {
            let answer = it.call(":pause").await?;
            assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        }
        // By the address in their own workspace, and by the one in ours.
        for path in [other.path(&format!("/{pipeline}{rest}")), it.case.at(rest)] {
            let refused = send(&theirs, method, &path, body).await?;
            assert_eq!(
                refused.status,
                StatusCode::NOT_FOUND,
                "{path}: {}",
                refused.body
            );
        }
        assert_eq!(it.texts(state).await?, [stays], "{rest}");
    }
    let kept = it.texts("SELECT kind FROM pipeline_triggers").await?;
    assert_eq!(kept, ["cron"]);
    Ok(())
}

#[tokio::test]
async fn triggers_that_cannot_work_are_refused_and_the_old_ones_stay() -> Fallible {
    let it = Running::new().await?;
    it.triggered(json!([hourly()])).await?;
    let cron = |expression: &str| json!([{ "kind": "cron", "expression": expression, "time_zone": "UTC" }]);
    for (triggers, says) in [
        (json!(vec![hourly(); 11]), "more than 10"),
        (json!([lag(60), lag(61)]), "more than one target lag"),
        (json!([lag(59)]), "triggers[0].seconds"),
        (json!([hourly(), lag(2_678_401)]), "triggers[1].seconds"),
        (cron("never"), "no date to come"),
        (cron("sometimes"), "it is no schedule"),
        (json!([{ "kind": "full_moon" }]), ""),
    ] {
        let refused = it.put(triggers).await?;
        assert!(refused.status.is_client_error(), "{}", refused.body);
        assert!(refused.message().contains(says), "{}", refused.body);
    }
    let kept = it.texts("SELECT kind FROM pipeline_triggers").await?;
    assert_eq!(kept, ["cron"]);
    Ok(())
}

#[tokio::test]
async fn triggers_need_write_and_a_pipeline_of_no_project() -> Fallible {
    let it = Running::new().await?;
    let (path, body) = (it.case.at("/triggers"), json!({ "triggers": [] }));
    let reader = it.other(&["read"])?;
    let read = send(&reader, "GET", &path, None).await?;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    let refused = send(&reader, "PUT", &path, Some(&body)).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let unseen = send(&it.other(&[])?, "GET", &path, None).await?;
    assert_eq!(unseen.status, StatusCode::NOT_FOUND, "{}", unseen.body);

    it.sql("UPDATE pipelines SET managed_by = 'project'")
        .await?;
    let refused = it.put(json!([])).await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(refused.class(), MANAGED_BY_PROJECT);
    Ok(())
}

const DUE: &str = "UPDATE pipeline_triggers SET next_fire_at = now() - interval '1 minute'";

#[tokio::test]
async fn a_schedule_starts_one_run_as_the_owner_and_moves_on() -> Fallible {
    let it = Running::new().await?;
    it.triggered(json!([hourly()])).await?;
    assert_eq!(it.fire().await?, 0, "not yet");
    it.sql(DUE).await?;
    assert_eq!(it.fire().await?, 1);
    assert!(it.waits().await?);
    assert_eq!(it.fire().await?, 0, "it fired already");
    assert_eq!(it.work.shop().queued.len(), 1);
    let runs = it.texts("SELECT trigger_kind FROM updates").await?;
    assert_eq!(runs, ["cron"]);
    let by_owner = it
        .texts(
            "SELECT concat_ws(' ', principal_id = details->>'owner', details->>'trigger') FROM audit_records \
             WHERE action = 'pipeline.run'",
        )
        .await?;
    assert_eq!(by_owner, ["t cron"]);
    Ok(())
}

#[tokio::test]
async fn a_schedule_leaves_out_what_is_too_late_or_paused() -> Fallible {
    let it = Running::new().await?;
    it.triggered(json!([hourly()])).await?;
    it.sql("UPDATE pipeline_triggers SET next_fire_at = now() - interval '61 minutes'")
        .await?;
    assert_eq!(it.fire().await?, 0, "too late");
    assert!(it.waits().await?);

    let paused = it.call(":pause").await?;
    assert_eq!(paused.status, StatusCode::OK, "{}", paused.body);
    it.sql(DUE).await?;
    assert_eq!(it.fire().await?, 0, "paused");
    assert!(it.waits().await?);
    it.call(":resume").await?;
    assert_eq!(it.fire().await?, 0, "a missed run is not made up for");

    it.sql("UPDATE pipelines SET engine_state = 'awaiting_owner'")
        .await?;
    it.sql(DUE).await?;
    assert_eq!(it.fire().await?, 0, "awaits its owner");
    assert!(it.waits().await?);
    assert!(it.work.shop().queued.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_schedule_that_cannot_be_read_any_more_says_so_and_starts_nothing() -> Fallible {
    let it = Running::new().await?;
    it.triggered(json!([hourly()])).await?;
    it.sql(
        "UPDATE pipeline_triggers SET next_fire_at = now() - interval '1 minute', \
         spec = jsonb_set(spec, '{expression}', '\"gone\"')",
    )
    .await?;
    assert_eq!(it.refused().await?, ["it is no schedule"]);
    assert_eq!(it.fire().await?, 0, "it is not due again");
    assert!(it.work.shop().queued.is_empty());
    let shown = send(&it.owner, "GET", &it.case.at("/triggers"), None).await?;
    let error = &shown.body["triggers"][0]["last_error"];
    assert_eq!(*error, "it is no schedule", "{}", shown.body);
    assert!(shown.body["triggers"][0].get("next_run_at").is_none());
    Ok(())
}

#[tokio::test]
async fn a_trigger_starts_nothing_for_an_owner_who_left_or_is_not_active() -> Fallible {
    const LEFT: &str = "The owner of the pipeline is no longer active in this workspace, and its runs run as the owner.";
    let it = Running::new().await?;
    it.triggered(json!([lag(3600)])).await?;
    it.sql("DELETE FROM workspace_members").await?;
    assert_eq!(it.refused().await?, [LEFT]);
    assert_eq!(it.fire().await?, 0, "it is said once");
    let shown = send(&it.owner, "GET", &it.case.at("/triggers"), None).await?;
    assert_eq!(shown.body["triggers"][0]["last_error"], LEFT);

    it.owned().await?;
    it.sql("UPDATE principals SET state = 'deactivated'")
        .await?;
    assert_eq!(it.fire().await?, 0, "for the same reason");
    assert!(it.work.shop().queued.is_empty());

    it.sql("UPDATE principals SET state = 'active'").await?;
    assert_eq!(it.fire().await?, 1);
    let shown = send(&it.owner, "GET", &it.case.at("/triggers"), None).await?;
    assert!(shown.body["triggers"][0].get("last_error").is_none());
    Ok(())
}

#[tokio::test]
async fn a_schedule_needs_a_calendar() -> Fallible {
    let it = Running::new().await?;
    let without = Setup {
        calendar: None,
        ..setup(&it.case, &it.work, &["write"])
    };
    let caller = app(&it.case.db, it.case.maker, without)?;
    let path = it.case.at("/triggers");
    let body = json!({ "triggers": [hourly()] });
    let answer = send(&caller, "PUT", &path, Some(&body)).await?;
    assert_eq!(answer.status, StatusCode::CONFLICT, "{}", answer.body);
    Ok(())
}

#[tokio::test]
async fn a_schedule_waits_for_a_calendar_that_was_taken_away() -> Fallible {
    let mut it = Running::new().await?;
    it.triggered(json!([hourly()])).await?;
    it.sql(DUE).await?;
    let without = Setup {
        calendar: None,
        ..setup(&it.case, &it.work, &[])
    };
    it.pipelines = pipelines(&it.case.db, &without);
    let why = "This installation cannot run pipelines on a schedule.";
    assert_eq!(it.refused().await?, [why]);
    assert_eq!(it.fire().await?, 0, "it is said once");
    let shown = send(&it.owner, "GET", &it.case.at("/triggers"), None).await?;
    assert_eq!(shown.body["triggers"][0]["last_error"], why);

    it.pipelines = pipelines(&it.case.db, &setup(&it.case, &it.work, &[]));
    assert_eq!(it.fire().await?, 1);
    Ok(())
}

#[tokio::test]
async fn the_triggers_show_the_next_run_and_whether_the_lag_can_be_met() -> Fallible {
    let it = Running::new().await?;
    it.triggered(json!([hourly(), lag(3600)])).await?;
    let path = it.case.at("/triggers");
    let shown = send(&it.owner, "GET", &path, None).await?;
    assert!(shown.body["triggers"][1].get("attainable").is_none());
    it.completed().await?;
    let shown = send(&it.owner, "GET", &path, None).await?;
    assert_eq!(shown.body["triggers"][1]["attainable"], true);
    it.sql("UPDATE updates SET started_at = ended_at - interval '2 hours'")
        .await?;
    it.call(":pause").await?;
    let shown = send(&it.owner, "GET", &path, None).await?;
    assert_eq!(shown.body["triggers"][1]["attainable"], false);
    // The schedule goes on while the pipeline is paused; only its runs are left out.
    assert!(shown.body["triggers"][0]["next_run_at"].is_string());
    Ok(())
}

#[tokio::test]
async fn a_whole_run_that_a_full_refresh_joined_still_counts_as_whole() -> Fallible {
    let it = Running::new().await?;
    it.triggered(json!([lag(3600)])).await?;
    let job_run = it.queued().await?;
    let full = json!({ "full_refresh": ["orders"], "confirm_data_loss": ["orders"], "reason": "a late fix" });
    let answer = it.run(&full).await?;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    let asked = "SELECT concat_ws(' ', requested_datasets::text, every_dataset) FROM updates";
    assert_eq!(it.texts(asked).await?, ["{orders} t"]);
    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
    assert_eq!(it.step(job_run).await?, Progress::Running, "started");
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, COMPLETED);
    assert_eq!(it.fire().await?, 0, "fresh");
    Ok(())
}

#[tokio::test]
async fn a_whole_run_of_a_server_that_does_not_mark_it_counts_as_whole() -> Fallible {
    let unmarked = "UPDATE updates SET every_dataset = false";
    let it = Running::new().await?;
    it.triggered(json!([lag(3600)])).await?;
    it.completed().await?;
    it.sql(unmarked).await?;
    assert_eq!(it.fire().await?, 0, "fresh");

    let it = Running::new().await?;
    it.queued().await?;
    it.sql(unmarked).await?;
    let full = json!({ "full_refresh": ["orders"], "confirm_data_loss": ["orders"], "reason": "a late fix" });
    let answer = it.run(&full).await?;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    let asked = "SELECT concat_ws(' ', requested_datasets::text, every_dataset) FROM updates";
    assert_eq!(it.texts(asked).await?, ["{orders} t"]);
    Ok(())
}

#[tokio::test]
async fn a_whole_run_with_a_full_refresh_computes_what_is_live_when_it_starts() -> Fallible {
    let it = Running::new().await?;
    let deploys = async |fingerprint: &str, members: Vec<Member>| {
        {
            let mut world = it.case.fake.world();
            world.fingerprint = fingerprint.to_owned();
            world.members = members;
        }
        it.case.deployed().await
    };
    let orders = || member("orders", DatasetClass::Unchanged);
    deploys("g2", vec![orders(), member("old", DatasetClass::Added)]).await?;
    let job_run = it.queued().await?;
    let full = json!({ "full_refresh": ["orders"], "confirm_data_loss": ["orders"], "reason": "a late fix" });
    let answer = it.run(&full).await?;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    let asked = "SELECT requested_datasets::text FROM updates";
    assert_eq!(it.texts(asked).await?, ["{orders,old}"]);

    deploys("g3", vec![orders(), member("new", DatasetClass::Added)]).await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
    assert_eq!(it.datasets().await?, ["new queued", "orders queued"]);
    Ok(())
}

#[tokio::test]
async fn the_last_event_of_an_open_run_stays_however_old_it_is() -> Fallible {
    let it = Running::new().await?;
    it.started().await?;
    it.sql(
        "INSERT INTO pipeline_events (org_id, workspace_id, update_id, seq, kind, source, at) \
         SELECT org_id, workspace_id, id, s, 'test', 'platform', now() - interval '40 days' \
         FROM updates, generate_series(1001, 1002) s",
    )
    .await?;
    let trimmed = it.pipelines.trim_events().await;
    assert_eq!(trimmed.map_err(|e| e.message().to_owned())?, 1);
    let left = "SELECT seq::text FROM pipeline_events WHERE kind = 'test'";
    assert_eq!(it.texts(left).await?, ["1002"]);
    Ok(())
}

#[tokio::test]
async fn events_of_one_time_come_page_by_page_without_what_is_hidden() -> Fallible {
    let it = Running::new().await?;
    let answer = it.run(&json!({ "datasets": ["orders"] })).await?;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    // The odd ones are of the dataset, and all are of one time.
    it.sql(
        "INSERT INTO pipeline_events (org_id, workspace_id, update_id, seq, kind, source, dataset_name, at) \
         SELECT org_id, workspace_id, id, 1000 + s, 'test', 'platform', \
             CASE WHEN s % 2 = 1 THEN 'orders' END, now() + interval '1 minute' \
         FROM updates, generate_series(1, 5) s",
    )
    .await?;
    let reader = it.other(&["read"])?;
    let pages = async |hidden: &[&str]| -> Fallible<Vec<Vec<i64>>> {
        it.case.fake.world().hidden = hidden.iter().map(|n| (*n).to_owned()).collect();
        let (mut pages, mut path) = (Vec::new(), it.case.at("/events?page_size=2"));
        loop {
            let page = send(&reader, "GET", &path, None).await?;
            assert_eq!(page.status, StatusCode::OK, "{}", page.body);
            let items = page.body["items"].as_array().ok_or("no items")?;
            for e in items {
                let run = e["run"].as_str().ok_or("no run")?;
                assert_eq!(e["id"], format!("{run}:{}", e["seq"]));
            }
            let of_test = items.iter().filter(|e| e["kind"] == "test");
            let seqs: Vec<i64> = of_test.filter_map(|e| e["seq"].as_i64()).collect();
            // The run's own events are older, and end the list.
            if !seqs.is_empty() {
                pages.push(seqs);
            }
            let Some(token) = page.body["next_page_token"].as_str() else {
                return Ok(pages);
            };
            path = it
                .case
                .at(&format!("/events?page_size=2&page_token={token}"));
        }
    };
    assert_eq!(
        pages(&[]).await?,
        [vec![1005, 1004], vec![1003, 1002], vec![1001]]
    );
    assert_eq!(pages(&["orders"]).await?, [vec![1004, 1002]]);
    Ok(())
}

#[tokio::test]
async fn the_graph_says_that_it_leaves_out_a_hidden_dataset() -> Fallible {
    let it = Running::new().await?;
    let path = it.case.at("/graph");
    let all = send(&it.owner, "GET", &path, None).await?;
    assert_eq!(all.body["datasets"][0]["name"], "orders", "{}", all.body);
    assert_eq!(all.body["hidden"], false);
    it.case.fake.world().hidden = vec!["orders".to_owned()];
    let less = send(&it.other(&["read"])?, "GET", &path, None).await?;
    assert_eq!(less.status, StatusCode::OK, "{}", less.body);
    assert_eq!(less.body["hidden"], true);
    assert!(!less.body["datasets"].to_string().contains("\"orders\""));
    Ok(())
}

#[tokio::test]
async fn a_target_lag_runs_when_the_data_is_about_to_be_too_old() -> Fallible {
    let it = Running::new().await?;
    it.triggered(json!([lag(3600)])).await?;
    assert_eq!(it.fire().await?, 1, "nothing has run yet");
    assert_eq!(it.fire().await?, 0, "its run is under way");
    let stopped = it.stop().await?;
    assert!(stopped.status.is_success(), "{}", stopped.body);
    assert_eq!(it.last("state").await?, "cancelled");
    assert_eq!(
        it.fire().await?,
        0,
        "a stopped run is not started again at once"
    );

    it.completed().await?;
    assert_eq!(it.fire().await?, 0, "fresh");
    it.sql(
        "UPDATE updates SET started_at = started_at - interval '2 hours', \
         ended_at = ended_at - interval '2 hours' WHERE state = 'completed'",
    )
    .await?;
    it.sql("UPDATE updates SET ended_at = ended_at - interval '2 hours' WHERE state = 'cancelled'")
        .await?;
    assert_eq!(it.fire().await?, 1, "too old");
    assert_eq!(it.last("state").await?, "queued");
    Ok(())
}

/// Asks for the run `job_run` to stop.
async fn cancel(it: &Running, job_run: Uuid) -> Fallible {
    let place = it.case.place;
    it.pipelines
        .cancel_run(place.org, place.ws, job_run, None, None)
        .await
        .map_err(|e| e.message().to_owned())?;
    Ok(())
}

/// A run whose start the engine never answered, and that is to stop.
async fn unanswered(it: &Running) -> Fallible<Uuid> {
    let job_run = it.queued().await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
    it.work.shop().lost = true;
    assert_eq!(it.step(job_run).await?, UNCONFIRMED, "no answer");
    assert_eq!(it.last("state").await?, "resolving");
    cancel(it, job_run).await?;
    Ok(job_run)
}

#[tokio::test]
async fn a_stop_before_the_engine_was_asked_sends_it_nothing() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
    cancel(&it, job_run).await?;
    assert_eq!(it.step(job_run).await?, CANCELLED);
    assert_eq!(it.last("settled").await?, "true");
    assert!(it.work.shop().asks.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_pipeline_deleted_before_the_engine_was_asked_sends_it_nothing() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.queued().await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "resolved");
    let place = it.case.place;
    let mut tx = it.case.db.store.workspace(place.org, place.ws).await?;
    sqlx::query("UPDATE pipelines SET deleted_at = now()")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(it.step(job_run).await?, CANCELLED);
    assert!(it.work.shop().asks.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_stop_after_a_start_without_an_answer_finds_the_run_and_stops_it() -> Fallible {
    let it = Running::new().await?;
    let job_run = unanswered(&it).await?;
    assert_eq!(it.step(job_run).await?, Progress::Running, "found");
    assert_eq!(it.last("state").await?, "running");
    assert_ne!(it.last("engine").await?, "");
    it.step(job_run).await?;
    assert_eq!(it.work.shop().stops.len(), 1);
    assert_eq!(it.work.shop().asks.len(), 1, "not asked for again");
    it.work.says(0, "CANCELLED", vec![])?;
    assert_eq!(it.step(job_run).await?, CANCELLED);
    Ok(())
}

#[tokio::test]
async fn a_stopped_run_that_nobody_finds_stays_open_until_its_compute_is_stopped() -> Fallible {
    let it = Running::new().await?;
    let job_run = unanswered(&it).await?;
    it.work.shop().runs.clear();
    let open = Progress::Waiting("start_unconfirmed");
    assert_eq!(it.step(job_run).await?, open);
    assert_eq!(it.last("state").await?, "resolving");
    assert_eq!(it.last("wait").await?, "start_unconfirmed");
    assert_eq!(it.last("settled").await?, "false");

    it.work.shop().unreachable = true;
    let unreachable = Progress::Waiting("compute_unreachable");
    assert_eq!(it.step(job_run).await?, unreachable);
    assert_eq!(it.last("state").await?, "resolving");

    it.work.shop().stopped = true;
    assert_eq!(it.step(job_run).await?, CANCELLED);
    assert_eq!(it.last("wait").await?, "");
    assert_eq!(it.last("settled").await?, "true");
    assert_eq!(it.work.shop().asks.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_stop_on_a_compute_that_does_not_answer_says_what_it_waits_for() -> Fallible {
    let it = Running::new().await?;
    let job_run = it.started().await?;
    cancel(&it, job_run).await?;
    it.work.shop().unreachable = true;
    let unreachable = Progress::Waiting("compute_unreachable");
    assert_eq!(it.step(job_run).await?, unreachable);
    assert_eq!(it.last("state").await?, "running");
    assert_eq!(it.last("wait").await?, "compute_unreachable");
    it.work.shop().unreachable = false;
    assert_eq!(it.step(job_run).await?, Progress::Running);
    assert_eq!(it.last("wait").await?, "", "it answers again");
    Ok(())
}

#[tokio::test]
async fn a_run_that_lasts_says_how_often_it_was_started_again_and_where() -> Fallible {
    let it = Running::new().await?;
    it.queued().await?;
    // Two starts again in the last hour, the second of which lasts now, and one before it.
    it.case
        .change(
            "INSERT INTO updates (org_id, workspace_id, id, pipeline_id, trigger_kind, requested_by, request_id,
                                  state, cause, queued_at, ended_at, settled_at)
             SELECT org_id, workspace_id, gen_random_uuid(), id, 'manual', gen_random_uuid(), gen_random_uuid(),
                    CASE WHEN live THEN 'running' ELSE 'failed' END, 'restart', now() - age,
                    CASE WHEN live THEN NULL ELSE now() END, CASE WHEN live THEN NULL ELSE now() END
             FROM pipelines, (VALUES (interval '2 hours', false), (interval '30 minutes', false),
                                     (interval '-1 second', true)) AS starts (age, live)",
        )
        .await?;
    it.case
        .change(
            "INSERT INTO update_asks (org_id, workspace_id, pipeline_id, update_id, request_id, token, compute_id,
                                      compute_generation)
             SELECT org_id, workspace_id, pipeline_id, id, gen_random_uuid(), 1,
                    '00000000-0000-7000-8000-000000000001', 1
             FROM updates WHERE job_run_id IS NULL AND ended_at IS NULL",
        )
        .await?;
    let answer = send(&it.owner, "GET", &it.case.at("/updates"), None).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let runs = answer.body["items"].as_array().ok_or("no runs")?;
    let lasting = &runs[0];
    assert_eq!(lasting["continuous"], true, "{lasting}");
    assert_eq!(lasting["restarts_last_hour"], 2, "{lasting}");
    assert!(
        lasting["compute_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("cmp_")),
        "{lasting}"
    );
    // A run that ended, and a run of the Jobs module, say neither.
    for other in &runs[1..] {
        assert!(other.get("restarts_last_hour").is_none(), "{other}");
        assert!(other.get("compute_id").is_none(), "{other}");
    }
    assert_eq!(runs[1]["continuous"], false, "{}", runs[1]);
    Ok(())
}

/// Answers each query of checks with the next scripted answer, and keeps what it was asked.
#[derive(Clone, Default)]
struct Reader(Arc<Mutex<Script>>);

#[derive(Default)]
struct Script {
    answers: Vec<Result<Vec<i64>, Unmeasured>>,
    asked: Vec<String>,
}

impl Reader {
    fn script(&self) -> MutexGuard<'_, Script> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn answering(answers: &[Result<Vec<i64>, Unmeasured>]) -> Self {
        let reader = Self::default();
        reader.script().answers = answers.to_vec();
        reader
    }
}

impl Checker for Reader {
    fn read<'a>(
        &'a self,
        _subject: &'a Subject,
        query: &'a CheckQuery,
        _within: std::time::Duration,
    ) -> SeamFuture<'a, Result<Vec<i64>, Unmeasured>> {
        Box::pin(async move {
            let mut script = self.script();
            script.asked.push(query.select.clone());
            if script.answers.is_empty() {
                return Ok(Err(Unmeasured::Error));
            }
            Ok(script.answers.remove(0))
        })
    }
}

const CHECKS: &str = "dataset: orders
checks:
  - name: positive
    expr: id > 0
    action: warn
  - name: known
    expr: id IS NOT NULL
    action: warn
";

/// A deployed pipeline whose `orders` has two checks, with `reader` to count.
async fn checked(reader: &Reader) -> Fallible<Running> {
    let case = Case::new().await?;
    let files = json!([
        {
            "path": PROJECT_FILE,
            "content": "name: Orders\nlibraries:\n  - glob:\n      include: transformations/**\n",
        },
        { "path": "transformations/orders.sql", "content": "SELECT 1" },
        { "path": "checks/orders.yml", "content": CHECKS },
    ]);
    let changed = send_with(
        &case.owner,
        "PATCH",
        &case.at(""),
        Some(&json!({ "files": files })),
        &[("if-match", "\"1\"")],
    )
    .await?;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    case.deployed().await?;
    let mut it = Running::over(case)?;
    it.pipelines = pipelines(&it.case.db, &setup(&it.case, &it.work, &[]))
        .with_checker(Arc::new(reader.clone()));
    Ok(it)
}

/// Runs `orders` to its commit and to the end of its checks, and gives the run's checks as the API shows them.
async fn run_checked(it: &Running) -> Fallible<Vec<String>> {
    let job_run = it.started().await?;
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    for _ in 0..3 {
        it.step(job_run).await?;
    }
    assert_eq!(
        it.last("state").await?,
        "completed",
        "a check never fails a run"
    );
    let runs = send(&it.owner, "GET", &it.case.at("/updates"), None).await?;
    let run = runs.body["items"][0]["id"].as_str().ok_or("no run")?;
    let got = send(
        &it.owner,
        "GET",
        &it.case.at(&format!("/updates/{run}")),
        None,
    )
    .await?;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    let checks = got.body["checks"].as_array().ok_or("no checks")?;
    Ok(checks
        .iter()
        .map(|c| {
            format!(
                "{} {} {} {} {}",
                c["name"], c["state"], c["passed_rows"], c["failed_rows"], c["reason"]
            )
            .replace('"', "")
        })
        .collect())
}

#[tokio::test]
async fn the_rows_that_fail_a_check_are_counted_and_the_run_completes() -> Fallible {
    let reader = Reader::answering(&[Ok(vec![5, 2, 0])]);
    let it = checked(&reader).await?;
    assert_eq!(
        run_checked(&it).await?,
        ["known passed 5 0 null", "positive failed 3 2 null"]
    );
    assert_eq!(
        reader.script().asked.len(),
        1,
        "one query for the dataset, once"
    );
    Ok(())
}

#[tokio::test]
async fn a_check_that_cannot_be_counted_is_not_measured_and_the_others_are() -> Fallible {
    let reader = Reader::answering(&[Err(Unmeasured::Error), Ok(vec![5, 1])]);
    let it = checked(&reader).await?;
    assert_eq!(
        run_checked(&it).await?,
        [
            "known not_measured null null error",
            "positive failed 4 1 null"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_table_under_a_mask_is_never_shown_as_passed() -> Fallible {
    let reader = Reader::answering(&[Err(Unmeasured::Masked)]);
    let it = checked(&reader).await?;
    assert_eq!(
        run_checked(&it).await?,
        [
            "known not_measured null null masked",
            "positive not_measured null null masked"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_checks_of_a_run_are_measured_once() -> Fallible {
    let reader = Reader::answering(&[Ok(vec![5, 0, 0])]);
    let it = checked(&reader).await?;
    let job_run = it.started().await?;
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    for _ in 0..5 {
        it.step(job_run).await?;
    }
    assert_eq!(reader.script().asked.len(), 1);
    assert_eq!(
        it.texts("SELECT count(*)::text FROM check_results").await?,
        ["2"]
    );
    Ok(())
}

#[tokio::test]
async fn a_cancelled_run_does_not_measure_its_checks() -> Fallible {
    let reader = Reader::answering(&[Ok(vec![5, 0, 0])]);
    let it = checked(&reader).await?;
    let job_run = it.started().await?;
    it.work.says(0, "RUNNING", vec![committed()])?;
    assert_eq!(it.stop().await?.status, StatusCode::OK);
    assert_eq!(it.step(job_run).await?, Progress::Running);
    it.work.says(0, "CANCELLED", vec![committed()])?;
    assert_eq!(it.step(job_run).await?, CANCELLED);
    assert!(reader.script().asked.is_empty());
    assert_eq!(
        it.texts(
            "SELECT concat_ws(' ', check_name, reason, passed::text) FROM check_results ORDER BY 1"
        )
        .await?,
        ["known cancelled", "positive cancelled"]
    );
    Ok(())
}

#[tokio::test]
async fn a_cancelled_run_has_no_check_for_a_dataset_it_did_not_commit() -> Fallible {
    let reader = Reader::default();
    let it = checked(&reader).await?;
    let job_run = it.started().await?;
    it.work.says(0, "RUNNING", vec![dataset("RUNNING")])?;
    assert_eq!(it.stop().await?.status, StatusCode::OK);
    assert_eq!(it.step(job_run).await?, Progress::Running);
    it.work.says(0, "CANCELLED", vec![dataset("CANCELLED")])?;
    assert_eq!(it.step(job_run).await?, CANCELLED);
    assert_eq!(
        it.texts("SELECT count(*)::text FROM check_results").await?,
        ["0"]
    );
    Ok(())
}

#[tokio::test]
async fn counts_read_after_a_later_run_began_again_are_superseded() -> Fallible {
    let reader = Reader::answering(&[Ok(vec![5, 0, 0])]);
    let it = checked(&reader).await?;
    let first = it.started().await?;
    it.work.says(0, "SUCCEEDED", vec![committed()])?;
    it.step(first).await?;
    assert!(reader.script().asked.is_empty(), "not counted yet");
    let later = it.started().await?;
    it.sql("UPDATE updates SET stale_since = now() WHERE state = 'running'")
        .await?;
    it.work.says(1, "FAILED", vec![])?;
    it.step(later).await?;
    assert_eq!(it.last("state").await?, "initializing");
    it.step(first).await?;
    assert_eq!(
        it.texts("SELECT concat_ws(' ', check_name, reason) FROM check_results ORDER BY 1")
            .await?,
        ["known superseded", "positive superseded"]
    );
    Ok(())
}
