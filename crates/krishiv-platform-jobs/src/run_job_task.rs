// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A `run_job` task: it starts a run of another job of the workspace and waits for it.
//!
//! The child run is made in one transaction with the attempt's `executor_ref`, which holds its id, so a repeat and a
//! take-over go on with the same run. The task succeeds when the child run does, and fails when it ends any other way.
//! A task that is cancelled, times out or ends without success cancels its child run.
//!
//! **Decisions of this module** *(mine)*: the parent run's run-as principal asks for the child run and needs RUN on
//! the job; the child run runs as its own job's run-as. Its trigger is `manual`. A chain of [`MAX_DEPTH`] runs started
//! by each other starts no further one, so a job that runs itself ends. A copy that dies while the parent *run* times
//! out leaves the child run to its own timeout.

use std::convert::Infallible;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_store::records::audit::{Party, PrincipalKind};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::{
    ApiError, ErrorCode, PersonId, PlatformId, RunId, ServicePrincipalId,
};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

use crate::definition::ITEM_PARAMETER;
use crate::dispatch::Claim;
use crate::executor::{Ended, Executor, Started};
use crate::held::{Held, Stop, now};
use crate::jobs::{Jobs, KRISHIV_JOB_LIMIT_EXCEEDED, sql_error, stored_definition};
use crate::loops::{RunnerFuture, TaskRunner};
use crate::model::{RunState, TaskKind};
use crate::outcome::{self, End, Failure};
use crate::reaper::Work;
use crate::record;
use crate::runs::{ManualRun, create_run, parameters_of};
use crate::sandbox_task::TASK_FAILED;
use crate::scheduler::{Actor, AttemptKey, Holder, stored};
use crate::sql_task::{DEFAULT_TIMEOUT, Left, Timing};

/// How many runs may start each other in a row.
pub const MAX_DEPTH: usize = 10;

/// How often the child run is read.
const POLL: Duration = Duration::from_secs(2);

const ACTOR: Actor = Actor::Loop("jobs.executor");

/// Runs the `run_job` tasks.
#[derive(Clone)]
pub struct ChildRunRunner {
    jobs: Jobs,
    copy: Uuid,
    timing: Timing,
    poll: Duration,
    metrics: Arc<Metrics>,
}

impl ChildRunRunner {
    /// A runner for the copy `copy`, which starts runs through `jobs`.
    #[must_use]
    pub fn new(jobs: Jobs, copy: Uuid, metrics: Arc<Metrics>) -> Self {
        Self {
            jobs,
            copy,
            timing: Timing::default(),
            poll: POLL,
            metrics,
        }
    }

    /// The same runner with other periods.
    #[must_use]
    pub fn with_periods(mut self, timing: Timing, poll: Duration) -> Self {
        self.timing = timing;
        self.poll = poll;
        self
    }

    fn executor(&self) -> Executor<'_> {
        Executor {
            store: &self.jobs.store,
            copy: self.copy,
            metrics: &self.metrics,
        }
    }

    fn store(&self) -> &Store {
        &self.jobs.store
    }

    /// Cancels the run `child`; whether it is over.
    async fn cancel(&self, holder: &Holder, parent: Uuid, child: Uuid) -> Result<bool, StoreError> {
        let mut tx = self
            .store()
            .workspace(holder.org_id, holder.workspace_id)
            .await?;
        let (first, ended) = outcome::cancel(&mut tx, holder, ACTOR, child).await?;
        if first {
            record::child_cancelled(&mut tx, child, parent).await?;
        }
        let state: Option<String> = sqlx::query_scalar(
            "SELECT state FROM runs WHERE org_id = $2 AND workspace_id = $3 AND id = $1",
        )
        .bind(child)
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        if let Some(ended) = ended {
            ended.count(&self.metrics);
        }
        Ok(state
            .as_deref()
            .and_then(RunState::parse)
            .is_none_or(RunState::is_final))
    }

    /// The child run of the attempt and the attempt's state.
    async fn attempt(
        &self,
        holder: &Holder,
        key: &AttemptKey,
    ) -> Result<Option<(Option<Uuid>, String)>, StoreError> {
        let mut tx = self
            .store()
            .workspace(holder.org_id, holder.workspace_id)
            .await?;
        let row: Option<(Option<String>, String)> = sqlx::query_as(
            "SELECT executor_ref, state FROM task_attempts \
             WHERE org_id = $5 AND workspace_id = $6 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
               AND attempt = $4",
        )
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(stored(key.attempt))
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(row.map(|(child, state)| (child.and_then(|c| c.parse().ok()), state)))
    }

    /// Cancels the child run of an attempt that another one ended without success: a run timeout, say. An attempt
    /// that only changed its holder keeps its child run.
    async fn abandon(&self, claim: &Claim) -> Result<(), StoreError> {
        if let Some((Some(child), state)) = self.attempt(&claim.holder, &claim.attempt).await?
            && state != "running"
            && state != "succeeded"
        {
            self.cancel(&claim.holder, claim.attempt.run_id, child)
                .await?;
        }
        Ok(())
    }
}

impl fmt::Debug for ChildRunRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChildRunRunner")
            .field("copy", &self.copy)
            .field("timing", &self.timing)
            .finish_non_exhaustive()
    }
}

impl TaskRunner for ChildRunRunner {
    fn kind(&self) -> TaskKind {
        TaskKind::RunJob
    }

    fn run<'a>(&'a self, claim: &'a Claim) -> RunnerFuture<'a, ()> {
        Box::pin(async move {
            let mut attempt = Attempt {
                runner: self,
                claim,
                held: Held::new(self.executor(), claim, self.timing),
            };
            let left = match attempt.drive().await {
                Ok(never) => match never {},
                Err(Stop::End(end, _)) => attempt.end(&end).await,
                Err(Stop::Left(left)) => left,
            };
            match left {
                Left::Ended => {}
                Left::TakenOver => {
                    // What fails here leaves the child run to its own timeout.
                    let _ = self.abandon(claim).await;
                    self.metrics.job_lease_lost();
                }
                Left::NotRenewed => self.metrics.job_lease_lost(),
            }
        })
    }

    fn stop<'a>(
        &'a self,
        holder: &'a Holder,
        work: &'a Work,
        _budget: Duration,
    ) -> RunnerFuture<'a, bool> {
        Box::pin(async move {
            let Some(child) = work
                .executor_ref
                .as_deref()
                .and_then(|r| r.parse::<Uuid>().ok())
            else {
                return true;
            };
            self.cancel(holder, work.attempt.run_id, child)
                .await
                .unwrap_or(false)
        })
    }
}

/// What the start of the child run answered.
enum Placed {
    Child(Uuid),
    Cancelled,
    TakenOver,
}

struct Attempt<'a> {
    runner: &'a ChildRunRunner,
    claim: &'a Claim,
    held: Held<'a>,
}

impl Attempt<'_> {
    async fn drive(&mut self) -> Result<Infallible, Stop> {
        let (executor, claim) = (self.runner.executor(), self.claim);
        let started = self.held.stored(|| executor.started(claim)).await?;
        self.held.hold(None).await?;
        if started.deleted {
            return Err(End::Cancelled.into());
        }
        self.held.deadline = Some(
            started.asked
                + started
                    .timeout
                    .unwrap_or(DEFAULT_TIMEOUT)
                    .saturating_sub(started.running_for),
        );
        let child = loop {
            self.held.hold(None).await?;
            // Bounded: the transaction locks the attempt, so no renewal runs beside it.
            match timeout(self.runner.timing.renew_every, self.start(&started)).await {
                Ok(Ok(Placed::Child(child))) => break child,
                Ok(Ok(Placed::Cancelled)) => return Err(End::Cancelled.into()),
                Ok(Ok(Placed::TakenOver)) => return Err(Stop::Left(Left::TakenOver)),
                // A refusal does not get better by asking again.
                Ok(Err(e)) if e.status() < 500 => {
                    return Err(failed(e.class().unwrap_or(TASK_FAILED), e.message()));
                }
                Ok(Err(_)) | Err(_) => {}
            }
            self.held.renewing(sleep(self.runner.timing.retry)).await?;
        };
        let holder = claim.holder;
        loop {
            let store = self.runner.store();
            let state = self
                .held
                .stored(|| async move {
                    let mut tx = store
                        .workspace(holder.org_id, holder.workspace_id)
                        .await?;
                    let state: Option<String> = sqlx::query_scalar(
                        "SELECT state FROM runs WHERE org_id = $2 AND workspace_id = $3 AND id = $1",
                    )
                    .bind(child)
                    .bind(holder.org_id)
                    .bind(holder.workspace_id)
                    .fetch_optional(&mut *tx)
                    .await?;
                    tx.rollback().await?;
                    Ok(state)
                })
                .await?;
            let run = RunId::from_uuid(child);
            match state.as_deref().and_then(RunState::parse) {
                Some(RunState::Succeeded) => return Err(End::Succeeded.into()),
                Some(state) if state.is_final() => {
                    return Err(failed(
                        TASK_FAILED,
                        &format!("the run {run} ended {}", state.as_str()),
                    ));
                }
                Some(_) => {}
                None => return Err(failed(TASK_FAILED, &format!("the run {run} is gone"))),
            }
            self.held.renewing(sleep(self.runner.poll)).await?;
        }
    }

    /// The attempt's child run, made now when it has none.
    async fn start(&self, started: &Started) -> Result<Placed, ApiError> {
        let (runner, claim) = (self.runner, self.claim);
        let (holder, key) = (claim.holder, &claim.attempt);
        let executor = runner.executor();
        let mut tx = executor.begin(claim).await.map_err(store_error)?;
        let Some(run) = executor.fence(&mut tx, claim).await.map_err(store_error)? else {
            return Ok(Placed::TakenOver);
        };
        let kept: Option<String> = sqlx::query_scalar(
            "SELECT executor_ref FROM task_attempts \
             WHERE org_id = $5 AND workspace_id = $6 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
               AND attempt = $4",
        )
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(stored(key.attempt))
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
        if let Some(child) = kept.and_then(|c| c.parse().ok()) {
            return Ok(Placed::Child(child));
        }
        if run.stopped() {
            return Ok(Placed::Cancelled);
        }
        let mut above = key.run_id;
        for depth in 1.. {
            let parent: Option<Uuid> = sqlx::query_scalar(
                "SELECT run_id FROM task_attempts \
                 WHERE org_id = $2 AND workspace_id = $3 AND task_kind = 'run_job' AND executor_ref = $1 LIMIT 1",
            )
            .bind(above.to_string())
            .bind(holder.org_id)
            .bind(holder.workspace_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(sql_error)?;
            let Some(parent) = parent else { break };
            if depth >= MAX_DEPTH - 1 {
                return Err(ApiError::new(
                    ErrorCode::QuotaExceeded,
                    format!("At most {MAX_DEPTH} runs start each other in a row."),
                )
                .with_class(KRISHIV_JOB_LIMIT_EXCEEDED, None));
            }
            above = parent;
        }
        let job = started.job.as_deref().unwrap_or_default();
        let caller = Caller {
            org_id: holder.org_id,
            principal_id: started.run_as,
        };
        let ws = holder.workspace_id;
        let row = runner
            .jobs
            .readable(&mut tx, &caller, ws, job, true)
            .await?;
        if !runner
            .jobs
            .may(&caller, "run", ws, row.owner, row.id)
            .await?
        {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "Running this job needs RUN on it.",
            ));
        }
        let definition = stored_definition(&row.definition)?;
        let mut overrides = started.task_parameters.clone();
        // A `for_each`'s item goes to a job that has a parameter for it.
        if let Some(item) = &started.item
            && definition.parameters.contains_key(ITEM_PARAMETER)
        {
            overrides
                .entry(ITEM_PARAMETER.to_owned())
                .or_insert_with(|| item.clone());
        }
        let parameters = parameters_of(&definition.parameters, overrides)?;
        let new = ManualRun {
            holder,
            actor: ACTOR,
            job_id: row.id,
            job_name: &row.name,
            version_id: row.version_id,
            actor_principal: started.run_as,
            run_as: row.run_as,
            parameters,
            key: None,
        };
        let child = create_run(&mut tx, new, &definition).await?;
        let (id, kind) = if started.service {
            (
                ServicePrincipalId::from_uuid(started.run_as).to_string(),
                PrincipalKind::Service,
            )
        } else {
            (
                PersonId::from_uuid(started.run_as).to_string(),
                PrincipalKind::Person,
            )
        };
        let by = Party {
            id: &id,
            name: None,
            kind,
        };
        record::child_run(&mut tx, (row.id, &row.name), by, child, key.run_id)
            .await
            .map_err(store_error)?;
        sqlx::query(
            "UPDATE task_attempts SET executor_ref = $7 \
             WHERE org_id = $5 AND workspace_id = $6 AND run_id = $1 AND task_key = $2 AND repair_pass = $3 \
               AND attempt = $4",
        )
        .bind(key.run_id)
        .bind(&key.task_key)
        .bind(stored(key.repair_pass))
        .bind(stored(key.attempt))
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .bind(child.to_string())
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)?;
        Ok(Placed::Child(child))
    }

    /// Cancels the child run, if there is one, and waits until it is over.
    async fn cancel_child(&mut self) -> Result<(), Left> {
        let (runner, claim) = (self.runner, self.claim);
        self.held.deadline = None;
        loop {
            let over = match runner.attempt(&claim.holder, &claim.attempt).await {
                Ok(Some((Some(child), _))) => runner
                    .cancel(&claim.holder, claim.attempt.run_id, child)
                    .await
                    .unwrap_or(false),
                Ok(_) => true,
                Err(_) => false,
            };
            if over {
                return Ok(());
            }
            let asked = now();
            if let Err(Stop::Left(left)) = self.held.renewing(sleep(runner.timing.retry)).await {
                return Err(left);
            }
            // A cancel mark ends the wait at once: keep the pace.
            sleep(
                runner
                    .timing
                    .retry
                    .saturating_sub(now().saturating_sub(asked)),
            )
            .await;
        }
    }

    async fn end(&mut self, end: &End) -> Left {
        let (executor, claim) = (self.runner.executor(), self.claim);
        if *end != End::Succeeded
            && let Err(left) = self.cancel_child().await
        {
            return left;
        }
        match self.held.stored(|| executor.finish(claim, end, None)).await {
            Ok(Ended::Written) => Left::Ended,
            Ok(Ended::TakenOver) => Left::TakenOver,
            Err(_) => Left::NotRenewed,
        }
    }
}

fn failed(class: &str, message: &str) -> Stop {
    End::Failed(Failure {
        class: class.to_owned(),
        message: message.to_owned(),
    })
    .into()
}
