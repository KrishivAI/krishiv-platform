// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The runs of pipelines. The runs are the pipelines module's, the queue is the jobs module's and the engines are the
//! computes module's, and none of them depends on another, so this program joins them:
//!
//! - [`JobQueue`] makes a run a run of the pipeline's own job, which waits for its compute as any job does.
//! - [`PipelineTask`] is that job's one task: it takes the run's next step until the run is over.
//! - [`EngineRuns`] asks the compute's engine, over its admin service, to run, to stop and how far it is.

use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_computes::compute_api::{AdminMember, MemberAdmin};
use krishiv_platform_computes::statement_api::RunDecision;
use krishiv_platform_engine_client::admin::NO_PIPELINE;
use krishiv_platform_engine_client::proto::{
    PipelineMemberRun, PipelineRun, RunPipelineRequest, Timestamp,
};
use krishiv_platform_engine_client::{AdminClient, CallError};
use krishiv_platform_jobs::loops::RunnerFuture;
use krishiv_platform_jobs::managed::{self, PipelineJob};
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_jobs::outcome::Failure;
use krishiv_platform_jobs::outside_task::{Look, Outside};
use krishiv_platform_jobs::scheduler::{self, Holder};
use krishiv_platform_pipelines::run_state::RunEnd;
use krishiv_platform_pipelines::seams::{
    Answer, AttemptLease, DatasetRun, EngineRun, Found, Generation, Guard, JobEnd, Place, Queue,
    RunAsk, Runs, SeamFuture, SentAsk, Subject,
};
use krishiv_platform_pipelines::{
    NOT_DEPLOYED, OWNER_DIFFERS, OWNER_MAY_NOT_USE_COMPUTE, Pipelines, Progress, RUN_FAILED,
    RUN_UNAVAILABLE,
};
use krishiv_platform_store::restore::pipelines::MEMBER_MAY_RUN;
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use sqlx::Row as _;
use uuid::Uuid;

use crate::statement_access::DecisionStatements;

/// How many of a pipeline's newest runs are searched for one whose start was not answered.
const NEWEST: i32 = 10;

/// How long an engine may take to say that it can take a run. This and the next two together stay below what the
/// pipelines module gives a whole start.
const READY: Duration = Duration::from_secs(15);
/// How long it may take to start the run and name it.
const BEGIN: Duration = Duration::from_secs(15);
/// How long it may take to say what it knows of the run it has just named, which the start can do without.
const FIRST_READ: Duration = Duration::from_secs(5);

/// How the engine names a run that the platform started for the pipeline's owner.
const BY_PLATFORM: &str = "admin";

/// The time a member's row was made, in microseconds: the number of the generation it is. The argument qualifies the
/// column where a query joins other tables that have one of the same name.
macro_rules! made_us {
    ($row:literal) => {
        concat!(
            "(extract(epoch FROM ",
            $row,
            "created_at) * 1000000)::bigint"
        )
    };
}
pub(crate) use made_us;

/// [`made_us`] in a query of `compute_members` alone.
const MADE_US: &str = made_us!("");

/// The task of a pipeline's job.
pub(crate) struct PipelineTask(pub Pipelines);

impl Outside for PipelineTask {
    fn kind(&self) -> TaskKind {
        TaskKind::PipelineRefresh
    }

    fn look<'a>(
        &'a self,
        holder: &'a Holder,
        run: Uuid,
        lease: Option<&'a scheduler::AttemptLease>,
    ) -> RunnerFuture<'a, Result<Look, ApiError>> {
        Box::pin(async move {
            let guard = lease.map_or(Guard::JobOver, attempt_guard);
            let progress = self
                .0
                .advance(holder.org_id, holder.workspace_id, run, &guard)
                .await?;
            Ok(look_of(progress))
        })
    }

    fn cancel<'a>(
        &'a self,
        holder: &'a Holder,
        run: Uuid,
        lease: Option<&'a scheduler::AttemptLease>,
        why: Option<&'a Failure>,
    ) -> RunnerFuture<'a, Result<(), ApiError>> {
        Box::pin(async move {
            let why = why.map(|f| (f.class.as_str(), f.message.as_str()));
            let guard = lease.map(attempt_guard);
            self.0
                .cancel_run(holder.org_id, holder.workspace_id, run, guard.as_ref(), why)
                .await
        })
    }
}

/// The guard of the attempt that holds `lease`.
fn attempt_guard(lease: &scheduler::AttemptLease) -> Guard {
    Guard::Attempt(AttemptLease {
        task_key: lease.attempt.task_key.clone(),
        repair_pass: lease.attempt.repair_pass,
        attempt: lease.attempt.attempt,
        epoch: lease.epoch,
    })
}

/// What the task shows of its run.
fn look_of(progress: Progress) -> Look {
    match progress {
        Progress::Waiting(_) | Progress::Running => Look::Going,
        Progress::Over {
            end: RunEnd::Completed,
            ..
        } => Look::Succeeded,
        Progress::Over {
            end: RunEnd::Cancelled,
            ..
        } => Look::Cancelled,
        // The engine's text can hold values of rows, which who reads the job may not see. The pipeline's run shows it
        // to who may.
        Progress::Over {
            end: RunEnd::Failed,
            class,
        } => Look::Failed {
            class: class.unwrap_or_else(|| RUN_FAILED.to_owned()),
            message: "The pipeline's run failed. Its run page has the details.".to_owned(),
        },
    }
}

/// The queue of runs: each is a run of the pipeline's own job.
pub(crate) struct JobQueue;

impl Queue for JobQueue {
    fn enqueue<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        subject: &'a Subject,
    ) -> SeamFuture<'a, Uuid> {
        Box::pin(async move {
            let shared: Option<String> = sqlx::query_scalar(
                "SELECT c.name FROM pipelines p JOIN computes c \
                   ON c.org_id = p.org_id AND c.workspace_id = p.workspace_id AND c.id = p.compute_id \
                 WHERE p.id = $1",
            )
            .bind(subject.pipeline_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(sql_error)?;
            let compute = shared.map_or_else(|| "auto".to_owned(), |name| format!("shared:{name}"));
            let job = PipelineJob {
                pipeline: subject.pipeline_id,
                name: &subject.name,
                owner: subject.owner,
                compute: &compute,
            };
            managed::queue_run(tx, caller, subject.workspace_id, job).await
        })
    }

    fn cancel<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        subject: &'a Subject,
        job_run: Uuid,
    ) -> SeamFuture<'a, ()> {
        Box::pin(managed::cancel_run(
            tx,
            caller,
            subject.workspace_id,
            subject.pipeline_id,
            job_run,
        ))
    }

    fn ended<'a>(&'a self, tx: &'a mut TenantTx, job_run: Uuid) -> SeamFuture<'a, Option<JobEnd>> {
        Box::pin(async move {
            let end = managed::run_end(tx, job_run).await?;
            Ok(end.map(|end| JobEnd {
                cancelled: end.cancelled,
                class: end.class,
                message: end.message,
            }))
        })
    }

    fn holds<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        job_run: Uuid,
        attempt: &'a AttemptLease,
    ) -> SeamFuture<'a, bool> {
        Box::pin(async move {
            // The lock keeps the attempt from another process until the caller's transaction ends.
            let held: Option<i32> = sqlx::query_scalar(
                "SELECT 1 FROM task_attempts \
                 WHERE run_id = $1 AND task_key = $2 AND repair_pass = $3 AND attempt = $4 AND lease_epoch = $5 \
                   AND state IN ('running', 'waiting') FOR SHARE",
            )
            .bind(job_run)
            .bind(&attempt.task_key)
            .bind(i64::from(attempt.repair_pass))
            .bind(i64::from(attempt.attempt))
            .bind(attempt.epoch)
            .fetch_optional(&mut **tx)
            .await
            .map_err(sql_error)?;
            Ok(held.is_some())
        })
    }
}

/// The runs in the engines of the computes.
pub(crate) struct EngineRuns {
    store: Store,
    members: Arc<dyn MemberAdmin>,
    access: DecisionStatements,
}

/// A live member of a compute, and which generation it is.
struct Live {
    member: AdminMember,
    generation: Generation,
    /// It takes new runs.
    takes_new: bool,
}

impl EngineRuns {
    /// Over the engines `members` reaches.
    pub(crate) fn new(store: Store, members: Arc<dyn MemberAdmin>, clock: Arc<dyn Clock>) -> Self {
        Self {
            access: DecisionStatements::new(store.clone(), clock),
            store,
            members,
        }
    }

    /// The transaction of `subject`'s workspace.
    async fn tx(&self, subject: &Subject) -> Result<TenantTx, ApiError> {
        self.store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)
    }

    /// The live members of `compute`, the one new work goes to first.
    async fn live(&self, subject: &Subject, compute: Uuid) -> Result<Vec<Live>, ApiError> {
        let mut tx = self.tx(subject).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT id, address, backend_ref, admin_trust, {MADE_US} AS made, \
               (accepts_new AND state = 'running') AS takes_new FROM compute_members \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND state IN ('running', 'draining') \
             ORDER BY accepts_new DESC, id DESC"
        )))
        .bind(subject.org_id)
        .bind(subject.workspace_id)
        .bind(compute)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        rows.iter()
            .map(|row| {
                Ok(Live {
                    member: AdminMember {
                        id: row.try_get("id")?,
                        address: row.try_get("address")?,
                        backend_ref: row.try_get("backend_ref")?,
                        admin_trust: row.try_get("admin_trust")?,
                    },
                    generation: Generation {
                        compute_id: compute,
                        number: row.try_get("made")?,
                    },
                    takes_new: row.try_get("takes_new")?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(sql_error)
    }

    /// The engine's id of `subject`.
    async fn engine_id(&self, subject: &Subject) -> Result<String, ApiError> {
        let mut tx = self.tx(subject).await?;
        let id: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT engine_pipeline_id FROM pipelines WHERE id = $1")
                .bind(subject.pipeline_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(sql_error)?;
        id.flatten()
            .map(|id| id.to_string())
            .ok_or_else(not_deployed)
    }

    /// The compute of `update` and its generation that takes new runs: for a run of a job the compute the dispatcher
    /// gave it, for one without a job the pipeline's own.
    async fn placed(&self, subject: &Subject, update: Uuid) -> Result<Place, ApiError> {
        let mut tx = self.tx(subject).await?;
        let compute: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT CASE WHEN u.job_run_id IS NULL THEN p.compute_id ELSE r.compute_id END \
             FROM updates u \
             JOIN pipelines p ON p.org_id = u.org_id AND p.workspace_id = u.workspace_id AND p.id = u.pipeline_id \
             LEFT JOIN runs r \
               ON r.org_id = u.org_id AND r.workspace_id = u.workspace_id AND r.id = u.job_run_id \
             WHERE u.pipeline_id = $1 AND u.id = $2",
        )
        .bind(subject.pipeline_id)
        .bind(update)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?;
        drop(tx);
        let compute_id = compute.flatten().ok_or_else(no_engine)?;
        let live = self.live(subject, compute_id).await?;
        Ok(Place {
            compute_id,
            number: live
                .iter()
                .find(|one| one.takes_new)
                .map(|one| one.generation.number),
        })
    }

    /// The engine that holds the run `run_id`: the member it started in, else another live one of its compute, which
    /// reads the same records.
    async fn holding(&self, subject: &Subject, run_id: &str) -> Result<Reached, ApiError> {
        let mut tx = self.tx(subject).await?;
        let row = sqlx::query(
            "SELECT compute_id, compute_generation FROM update_asks WHERE pipeline_id = $1 AND engine_run_id = $2 \
             UNION ALL \
             SELECT compute_id, compute_generation FROM updates \
              WHERE pipeline_id = $1 AND engine_run_id = $2 AND compute_id IS NOT NULL \
             LIMIT 1",
        )
        .bind(subject.pipeline_id)
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?;
        drop(tx);
        let (compute, number): (Option<Uuid>, Option<i64>) = match row {
            Some(row) => (
                row.try_get("compute_id").map_err(sql_error)?,
                row.try_get("compute_generation").map_err(sql_error)?,
            ),
            None => (None, None),
        };
        let mut live = self.live(subject, compute.ok_or_else(no_engine)?).await?;
        live.sort_by_key(|one| Some(one.generation.number) != number);
        self.reach(live).await
    }

    /// The first of `live` that a client can be made for.
    async fn reach(&self, live: Vec<Live>) -> Result<Reached, ApiError> {
        for one in live {
            if let Some(client) = self.members.client(&one.member).await {
                return Ok(Reached {
                    client,
                    generation: one.generation,
                });
            }
        }
        Err(no_engine())
    }

    /// The run that the unanswered start `ask` left. It never started only when the generation it was asked of is
    /// stopped: a member that answers without the run may still be about to begin it. That is read before the engine's
    /// runs are, so that no run can begin between the two.
    async fn left(&self, subject: &Subject, ask: &SentAsk) -> Result<Found, ApiError> {
        let stopped = self.is_stopped(subject, ask.generation).await?;
        match self.look_for_left(subject, ask).await {
            Ok(Some(run)) => Ok(Found::Run(Box::new(run))),
            Ok(None) if stopped => Ok(Found::Never),
            Ok(None) => Ok(Found::Open),
            // Nothing of a stopped generation can commit any more, so its run need not be found.
            Err(_) if stopped => Ok(Found::Never),
            Err(error) => Err(error),
        }
    }

    /// The run that the start `ask` left, as a live member of its compute shows it.
    async fn look_for_left(
        &self,
        subject: &Subject,
        ask: &SentAsk,
    ) -> Result<Option<EngineRun>, ApiError> {
        let id = self.engine_id(subject).await?;
        let mut live = self.live(subject, ask.generation.compute_id).await?;
        live.sort_by_key(|one| one.generation != ask.generation);
        let Reached { client, .. } = self.reach(live).await?;
        let newest = client
            .newest_pipeline_runs(&id, NEWEST)
            .await
            .map_err(call_error)?;
        let ids: Vec<&str> = newest.iter().map(|run| run.run_id.as_str()).collect();
        let mut tx = self.tx(subject).await?;
        let known: Vec<String> = sqlx::query_scalar(
            "SELECT engine_run_id FROM updates WHERE pipeline_id = $1 AND engine_run_id = ANY($2) \
             UNION \
             SELECT engine_run_id FROM update_asks WHERE pipeline_id = $1 AND engine_run_id = ANY($2)",
        )
        .bind(subject.pipeline_id)
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        drop(tx);
        Ok(left_behind(newest, &known, ask.asked_us)
            .map(|run| engine_run(run, Some(ask.generation), now_us())))
    }

    /// Makes sure that the engine can take the run `ask`, and gives the engine and its id of the pipeline. Nothing
    /// here starts a run, so whatever fails, the ask left none.
    async fn ready(
        &self,
        subject: &Subject,
        ask: &RunAsk,
    ) -> Result<(AdminClient, String), ApiError> {
        may_use(&self.access, subject, ask.generation.compute_id).await?;
        let id = self.engine_id(subject).await?;
        let mut live = self.live(subject, ask.generation.compute_id).await?;
        // The ask is stored as one of this generation. A run in another could not be proven stopped by it.
        live.retain(|one| one.generation == ask.generation);
        let Reached { client, .. } = self.reach(live).await?;
        if !client.version().await.map_err(call_error)?.has_pipelines() {
            return Err(unavailable());
        }
        let newest = client
            .newest_pipeline_runs(&id, NEWEST)
            .await
            .map_err(call_error)?;
        if newest
            .iter()
            .any(|run| run.trigger == BY_PLATFORM && RunEnd::of_engine(&run.status).is_none())
        {
            return Err(ApiError::new(
                ErrorCode::Unavailable,
                "The engine still works on another run of this pipeline.",
            ));
        }
        let live = client
            .pipeline(&id)
            .await
            .map_err(call_error)?
            .ok_or_else(not_deployed)?;
        same_owner(&live.owner, subject.owner)?;
        if live.awaiting_owner {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "The engine waits for the pipeline's new owner to accept it.",
            )
            .with_class(NOT_DEPLOYED, None)
            .with_hint("Deploy the pipeline again, then run it."));
        }
        if u64::try_from(live.version).ok() != Some(ask.version) {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "The engine has another version of this pipeline than the one to run.",
            )
            .with_class(NOT_DEPLOYED, None)
            .with_hint("Deploy the pipeline again, then run it."));
        }
        // A cancelled run leaves the pipeline stopped, and a stopped one takes no run.
        if matches!(live.state.as_str(), "paused" | "stopped") {
            may_use(&self.access, subject, ask.generation.compute_id).await?;
            client
                .resume_pipeline(&id, &ask.request_id.to_string())
                .await
                .map_err(call_error)?;
        }
        // Asked again: the right may be gone since the first time, and the engine took its time to answer.
        may_use(&self.access, subject, ask.generation.compute_id).await?;
        Ok((client, id))
    }

    /// Asks the engine once to start what `ask` says. An error is no answer: the run may be under way.
    async fn begin(&self, subject: &Subject, ask: &RunAsk) -> Result<Answer, ApiError> {
        // An engine that says nothing here was not asked to start, which the caller could not tell once it gives up.
        let (client, id) = match tokio::time::timeout(READY, self.ready(subject, ask)).await {
            Ok(Ok(ready)) => ready,
            Ok(Err(error)) => return Ok(not_started(error)),
            Err(_) => return Ok(not_started(no_engine())),
        };
        let start = client.run_pipeline(RunPipelineRequest {
            pipeline_id: id.clone(),
            refresh: ask.datasets.clone(),
            full_refresh: ask.full_refresh.clone(),
            full_refresh_all: false,
            request_id: ask.request_id.to_string(),
        });
        let started = tokio::time::timeout(BEGIN, start)
            .await
            .map_err(|_| no_engine())?;
        let run_id = match started {
            Ok(run_id) => run_id,
            Err(error) if refused_unlogged(&error) => return Ok(not_started(call_error(error))),
            Err(error) => return Err(call_error(error)),
        };
        let read = client.pipeline_run(&id, &run_id);
        let run = first_read(read, run_id.clone(), ask.generation).await;
        Ok(Answer::Run(Box::new(run)))
    }
}

/// The run `run_id` that the engine has just named, as `read` shows it. It is under way whatever that says or whether it
/// answers at all: its id must reach the caller.
async fn first_read(
    read: impl Future<Output = Result<Option<PipelineRun>, CallError>>,
    run_id: String,
    generation: Generation,
) -> EngineRun {
    match tokio::time::timeout(FIRST_READ, read).await {
        Ok(Ok(Some(run))) => engine_run(run, Some(generation), now_us()),
        Ok(Ok(None) | Err(_)) | Err(_) => EngineRun {
            run_id,
            status: "queued".to_owned(),
            run_as: None,
            generation: Some(generation),
            error_class: None,
            error_message: None,
            datasets: Vec::new(),
        },
    }
}

/// The answer of an ask that certainly started nothing: one to ask again later, or a refusal.
fn not_started(error: ApiError) -> Answer {
    if error.status() >= 500 {
        Answer::NotYet(error)
    } else {
        Answer::Refused(error)
    }
}

/// Whether the engine refused a start before it wrote anything about it: it does not know the call or the pipeline.
/// Any other error, a refusal's too, may come after the run is in its log.
fn refused_unlogged(error: &CallError) -> bool {
    matches!(error, CallError::Engine(e) if e.is_unknown_call() || e.is(NO_PIPELINE))
}

/// The run that a start without an answer left, of the engine's `newest` runs. `known` are the runs that a row of the
/// pipeline already names, and `first_us` is when the engine was first asked. A run at work comes before one that is
/// over.
fn left_behind(newest: Vec<PipelineRun>, known: &[String], first_us: i64) -> Option<PipelineRun> {
    let mut ours: Vec<PipelineRun> = newest
        .into_iter()
        .filter(|run| run.trigger == BY_PLATFORM && !known.contains(&run.run_id))
        .filter(|run| {
            RunEnd::of_engine(&run.status).is_none()
                || run
                    .started
                    .as_ref()
                    .is_some_and(|at| micros(at) >= first_us)
        })
        .collect();
    // The sort keeps the engine's order among equals.
    ours.sort_by_key(|run| RunEnd::of_engine(&run.status).is_some());
    ours.into_iter().next()
}

/// An engine that can be asked.
struct Reached {
    client: AdminClient,
    generation: Generation,
}

impl Runs for EngineRuns {
    fn place<'a>(&'a self, subject: &'a Subject, update: Uuid) -> SeamFuture<'a, Place> {
        Box::pin(self.placed(subject, update))
    }

    fn may_use<'a>(&'a self, subject: &'a Subject, compute: Uuid) -> SeamFuture<'a, ()> {
        Box::pin(may_use(&self.access, subject, compute))
    }

    fn start<'a>(&'a self, subject: &'a Subject, ask: &'a RunAsk) -> SeamFuture<'a, Answer> {
        Box::pin(self.begin(subject, ask))
    }

    fn find<'a>(&'a self, subject: &'a Subject, ask: &'a SentAsk) -> SeamFuture<'a, Found> {
        Box::pin(self.left(subject, ask))
    }

    fn read<'a>(
        &'a self,
        subject: &'a Subject,
        run_id: &'a str,
    ) -> SeamFuture<'a, Option<EngineRun>> {
        Box::pin(async move {
            let id = self.engine_id(subject).await?;
            let engine = self.holding(subject, run_id).await?;
            let run = engine
                .client
                .pipeline_run(&id, run_id)
                .await
                .map_err(call_error)?;
            Ok(run.map(|run| engine_run(run, Some(engine.generation), now_us())))
        })
    }

    fn stop<'a>(&'a self, subject: &'a Subject, run_id: &'a str) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let id = self.engine_id(subject).await?;
            let engine = self.holding(subject, run_id).await?;
            engine
                .client
                .stop_pipeline(&id, run_id)
                .await
                .map_err(call_error)
        })
    }

    /// A member is stopped once its row is final and names no object of the backend any more. One whose object could
    /// not be deleted may still run, until the sweep that removes such objects has said it is gone.
    fn is_stopped<'a>(
        &'a self,
        subject: &'a Subject,
        generation: Generation,
    ) -> SeamFuture<'a, bool> {
        Box::pin(async move {
            let mut tx = self.tx(subject).await?;
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT NOT EXISTS (SELECT 1 FROM compute_members m \
                 WHERE m.org_id = $1 AND m.workspace_id = $2 AND m.compute_id = $3 AND {MADE_US} <= $4 \
                   AND {MEMBER_MAY_RUN})"
            )))
            .bind(subject.org_id)
            .bind(subject.workspace_id)
            .bind(generation.compute_id)
            .bind(generation.number)
            .fetch_one(&mut *tx)
            .await
            .map_err(sql_error)
        })
    }
}

/// The run as the pipelines module reads it. `now` is when it was read.
fn engine_run(run: PipelineRun, generation: Option<Generation>, now: i64) -> EngineRun {
    // The engine gives no time of a dataset's commit. The end of the run is the latest it can be, and while the run
    // goes on the time it is first seen committed; the first time given is the one that is kept.
    let seen = run.ended.as_ref().map_or(now, micros);
    EngineRun {
        run_id: run.run_id,
        status: run.status,
        run_as: some(run.run_as),
        generation,
        error_class: some(run.error_class),
        error_message: None,
        datasets: run
            .members
            .into_iter()
            .map(|member| dataset_run(member, seen))
            .collect(),
    }
}

/// One dataset of a run, committed at `seen` when it succeeded.
fn dataset_run(member: PipelineMemberRun, seen: i64) -> DatasetRun {
    let committed = RunEnd::of_engine(&member.status) == Some(RunEnd::Completed);
    DatasetRun {
        name: member.member,
        status: member.status,
        refresh_id: some(member.refresh_id),
        error_class: some(member.error_class),
        committed_us: committed.then_some(seen),
        ..DatasetRun::default()
    }
}

/// The wire's empty text is no text.
fn some(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}

/// `at` in microseconds.
fn micros(at: &Timestamp) -> i64 {
    at.seconds
        .saturating_mul(1_000_000)
        .saturating_add(i64::from(at.nanos) / 1_000)
}

/// The time now in microseconds.
fn now_us() -> i64 {
    jiff::Timestamp::now().as_microsecond()
}

/// What a failed call means for the run: a refusal ends it, anything else is asked again.
fn call_error(error: CallError) -> ApiError {
    match error {
        CallError::Engine(e) if e.is_unknown_call() => unavailable(),
        CallError::Engine(e) if e.is(NO_PIPELINE) => not_deployed(),
        CallError::Engine(e) if e.is_refusal() => {
            let refusal = ApiError::new(ErrorCode::Conflict, e.message);
            match e.class {
                Some(class) => refusal.with_class(class, e.sqlstate),
                None => refusal,
            }
        }
        CallError::Engine(_) => no_engine().with_cause(Cause::new("the member failed the call")),
        CallError::NoAnswer(cause) => no_engine().with_cause(cause),
        CallError::NotConfirmed(_) | CallError::OtherSession => no_engine(),
    }
}

/// No engine that could be asked now.
pub(crate) fn no_engine() -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "The pipeline's compute does not answer.",
    )
}

/// The engine of the run's compute has no pipelines.
pub(crate) fn unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "The engine of this compute cannot run pipelines.",
    )
    .with_class(RUN_UNAVAILABLE, None)
    .with_hint("Use a compute with engine 0.4.0 or later.")
}

/// The engine runs a pipeline as the owner that it knows, by the id the platform calls it with. A run is refused while
/// that is not the pipeline's own: it would use the rights of somebody who gave the pipeline away.
fn same_owner(engine: &str, owner: Uuid) -> Result<(), ApiError> {
    if engine == owner.to_string() {
        return Ok(());
    }
    Err(ApiError::new(
        ErrorCode::Conflict,
        "The engine does not have this pipeline's owner, so its runs would use the rights of another.",
    )
    .with_class(OWNER_DIFFERS, None)
    .with_hint(
        "Give the pipeline back to its former owner to run it. If that person is no longer active, it cannot run \
         until the engine has its new owner.",
    ))
}

/// Refuses a run on a compute that the pipeline's owner may not use now, whoever asked for the run and whatever the
/// owner had when the pipeline got the compute. The refusal is in the audit log.
async fn may_use(
    access: &DecisionStatements,
    subject: &Subject,
    compute: Uuid,
) -> Result<(), ApiError> {
    let decision = access
        .decide_for_pipeline(subject.org_id, subject.owner, subject.workspace_id, compute)
        .await?;
    if matches!(decision, RunDecision::Allowed { .. }) {
        return Ok(());
    }
    Err(ApiError::new(
        ErrorCode::Conflict,
        "The pipeline's owner may not use the compute of this run.",
    )
    .with_class(OWNER_MAY_NOT_USE_COMPUTE, None)
    .with_hint("Give the owner RUN on the compute, or choose another compute for the pipeline."))
}

/// The engine does not know the pipeline.
fn not_deployed() -> ApiError {
    ApiError::new(ErrorCode::Conflict, "This pipeline is not deployed.")
        .with_class(NOT_DEPLOYED, None)
        .with_hint("Deploy it, then run it.")
}

/// A failed statement of this program's own.
pub(crate) fn sql_error(error: sqlx::Error) -> ApiError {
    store_error(error.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(status: &str) -> PipelineMemberRun {
        PipelineMemberRun {
            member: "daily".to_owned(),
            status: status.to_owned(),
            ..PipelineMemberRun::default()
        }
    }

    #[test]
    fn a_run_is_refused_while_the_engine_has_another_owner_or_none() {
        let owner = Uuid::new_v4();
        assert!(same_owner(&owner.to_string(), owner).is_ok());
        for engine in [Uuid::new_v4().to_string(), String::new()] {
            assert!(same_owner(&engine, owner).is_err(), "{engine:?}");
        }
    }

    #[test]
    fn only_a_dataset_that_succeeded_is_committed_and_at_the_end_of_an_ended_run() {
        let run = |ended| PipelineRun {
            run_id: "r".to_owned(),
            status: "running".to_owned(),
            ended,
            members: vec![member("succeeded"), member("running"), member("failed")],
            ..PipelineRun::default()
        };
        let times = |run| {
            engine_run(run, None, 7)
                .datasets
                .iter()
                .map(|d| d.committed_us)
                .collect::<Vec<_>>()
        };
        assert_eq!(times(run(None)), [Some(7), None, None]);
        let ended = Timestamp {
            seconds: 2,
            nanos: 5_000,
        };
        assert_eq!(times(run(Some(ended))), [Some(2_000_005), None, None]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_that_the_engine_named_keeps_its_id_when_its_first_read_gets_no_answer() {
        let generation = Generation {
            compute_id: Uuid::from_u128(7),
            number: 1,
        };
        let run = first_read(std::future::pending(), "r-1".to_owned(), generation).await;
        assert_eq!(run.run_id, "r-1");
        assert_eq!(run.generation, Some(generation));
        assert!(RunEnd::of_engine(&run.status).is_none(), "{}", run.status);
    }

    #[test]
    fn a_start_without_an_answer_left_the_run_that_no_row_names() {
        let run = |id: &str, trigger: &str, status: &str, second| PipelineRun {
            run_id: id.to_owned(),
            trigger: trigger.to_owned(),
            status: status.to_owned(),
            started: Some(Timestamp {
                seconds: second,
                nanos: 0,
            }),
            ..PipelineRun::default()
        };
        let left = |runs, known: &[&str]| {
            let known: Vec<String> = known.iter().map(|id| (*id).to_owned()).collect();
            left_behind(runs, &known, 5_000_000).map(|run| run.run_id)
        };
        // Its own end counts, as long as it began after the ask.
        let ended = || run("new", BY_PLATFORM, "succeeded", 6);
        assert_eq!(left(vec![ended()], &[]).as_deref(), Some("new"));
        assert_eq!(left(vec![run("old", BY_PLATFORM, "failed", 4)], &[]), None);
        // A run of another row or of somebody else is not it.
        assert_eq!(left(vec![ended()], &["new"]), None);
        assert_eq!(left(vec![run("x", "manual", "running", 6)], &[]), None);
        // The one at work is it, also when the engine's clock is behind.
        let going = run("going", BY_PLATFORM, "running", 4);
        assert_eq!(left(vec![ended(), going], &[]).as_deref(), Some("going"));
        assert_eq!(left(Vec::new(), &[]), None);
    }

    #[test]
    fn a_failed_run_shows_its_class_and_no_text_of_the_engine() {
        let look = look_of(Progress::Over {
            end: RunEnd::Failed,
            class: Some("DIVIDE_BY_ZERO".to_owned()),
        });
        assert!(matches!(look, Look::Failed { class, message }
            if class == "DIVIDE_BY_ZERO" && message.contains("run page")));
        assert!(matches!(
            look_of(Progress::Waiting("previous_run")),
            Look::Going
        ));
    }

    #[test]
    fn a_compute_that_does_not_answer_is_asked_again() {
        let error = call_error(CallError::NoAnswer(Cause::new("cut")));
        assert_eq!(error.status(), 503);
        assert!(not_deployed().status() < 500);
    }
}
