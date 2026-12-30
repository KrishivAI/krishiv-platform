// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A task whose work another module of the control plane carries out, such as a pipeline's run: [`OutsideRunner`] holds
//! the attempt's lease and asks the module's [`Outside`] how far the work is.
//!
//! The work is known by the job run's id, which the module stored in the transaction that queued the run. So nothing of
//! it is stored on the attempt, and the next holder of a lapsed lease goes on with the same work.
//!
//! **Decisions of this module** *(mine)*:
//! - An answer that did not come decides nothing: it is asked for again, for as long as the lease holds. The module says
//!   when its work is over, so an unreachable engine never ends a task.
//! - A refusal is an answer, and does not get better by asking again. It fails the task, and the module is asked once
//!   more to stop the work.
//! - Only a timeout that the definition names ends the task, not the default one of a SQL task: a pipeline's first
//!   refresh may take days.
//! - A task that is cancelled or times out is over once the module says that its work has stopped, not before. A
//!   job run that has ended therefore has nothing left that writes.

use std::convert::Infallible;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::ApiError;
use tokio::time::{sleep, timeout};
use uuid::Uuid;

use crate::dispatch::Claim;
use crate::executor::{Ended, Executor};
use crate::held::{Held, Stop};
use crate::loops::{RunnerFuture, TaskRunner};
use crate::model::TaskKind;
use crate::outcome::{End, Failure};
use crate::reaper::Work;
use crate::sandbox_task::TASK_FAILED;
use crate::scheduler::{AttemptKey, AttemptLease, Holder, stored};
use crate::sql_task::{Left, Timing};

/// The wait between two looks at the work.
const POLL: Duration = Duration::from_secs(2);

/// What a task says whose module refused to go on with its work. The refusal's own text may name what not everyone who
/// reads the job run may see.
const REFUSED: &str = "The task's work was refused.";

/// Whether the module answered with a refusal. Anything else leaves open what happened.
fn refused(error: &ApiError) -> bool {
    error.status() < 500
}

/// How far the work of a task is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Look {
    /// It waits or runs.
    Going,
    /// It is over, and did what it was asked.
    Succeeded,
    /// It is over because it was cancelled.
    Cancelled,
    /// It is over and failed. The message is shown to everyone who may read the job run.
    Failed {
        /// The error class.
        class: String,
        /// What went wrong, without values of anyone's rows.
        message: String,
    },
}

/// Work that a module carries out for the tasks of one kind. Every call is safe to repeat, and safe from several copies
/// of the control plane at once.
pub trait Outside: Send + Sync + 'static {
    /// The kind of the tasks.
    fn kind(&self) -> TaskKind;

    /// Takes the work of the job run `run` one step further, and says how far it is. The caller holds `lease`, or
    /// follows work whose job run is over. A caller whose lease was taken over changes nothing and gets an error that
    /// is no refusal.
    fn look<'a>(
        &'a self,
        holder: &'a Holder,
        run: Uuid,
        lease: Option<&'a AttemptLease>,
    ) -> RunnerFuture<'a, Result<Look, ApiError>>;

    /// Asks the work of `run` to stop, with the reason when its task failed or ran out of time. [`Self::look`] says
    /// when it has.
    fn cancel<'a>(
        &'a self,
        holder: &'a Holder,
        run: Uuid,
        lease: Option<&'a AttemptLease>,
        why: Option<&'a Failure>,
    ) -> RunnerFuture<'a, Result<(), ApiError>>;
}

/// Runs the tasks of the kind of one [`Outside`].
#[derive(Clone)]
pub struct OutsideRunner {
    store: Store,
    outside: Arc<dyn Outside>,
    copy: Uuid,
    timing: Timing,
    poll: Duration,
    metrics: Arc<Metrics>,
}

impl OutsideRunner {
    /// The runner of this `copy` of the control plane.
    #[must_use]
    pub fn new(store: Store, outside: Arc<dyn Outside>, copy: Uuid, metrics: Arc<Metrics>) -> Self {
        Self {
            store,
            outside,
            copy,
            timing: Timing::default(),
            poll: POLL,
            metrics,
        }
    }

    /// With other periods, for tests.
    #[must_use]
    pub fn with_periods(mut self, timing: Timing, poll: Duration) -> Self {
        self.timing = timing;
        self.poll = poll;
        self
    }

    fn executor(&self) -> Executor<'_> {
        Executor {
            store: &self.store,
            copy: self.copy,
            metrics: &self.metrics,
        }
    }

    /// Asks the work of `run` to stop; `true` once it is over, or the module refuses to say.
    async fn stopped(
        &self,
        holder: &Holder,
        run: Uuid,
        lease: Option<&AttemptLease>,
        why: Option<&Failure>,
    ) -> bool {
        self.outside.cancel(holder, run, lease, why).await.is_ok()
            && match self.outside.look(holder, run, lease).await {
                Ok(look) => look != Look::Going,
                Err(e) => refused(&e),
            }
    }

    /// The attempt's state, if it is there.
    async fn state(&self, holder: &Holder, key: &AttemptKey) -> Result<Option<String>, StoreError> {
        let mut tx = self
            .store
            .workspace(holder.org_id, holder.workspace_id)
            .await?;
        let state = sqlx::query_scalar(
            "SELECT state FROM task_attempts \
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
        Ok(state)
    }

    /// Asks the work to stop if the attempt was ended without this copy. One that runs elsewhere goes on.
    async fn abandon(&self, claim: &Claim) {
        if let Ok(Some(state)) = self.state(&claim.holder, &claim.attempt).await
            && state != "running"
            && state != "succeeded"
        {
            // The Reaper asks again.
            let _ = self
                .outside
                .cancel(&claim.holder, claim.attempt.run_id, None, None)
                .await;
        }
    }
}

impl fmt::Debug for OutsideRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutsideRunner")
            .field("kind", &self.outside.kind())
            .field("copy", &self.copy)
            .field("timing", &self.timing)
            .finish_non_exhaustive()
    }
}

impl TaskRunner for OutsideRunner {
    fn kind(&self) -> TaskKind {
        self.outside.kind()
    }

    fn run<'a>(&'a self, claim: &'a Claim) -> RunnerFuture<'a, ()> {
        Box::pin(async move {
            let mut attempt = Attempt {
                runner: self,
                claim,
                lease: AttemptLease {
                    attempt: claim.attempt.clone(),
                    epoch: claim.lease_epoch,
                },
                held: Held::new(self.executor(), claim, self.timing),
                over: false,
            };
            let left = match attempt.drive().await {
                Ok(never) => match never {},
                Err(Stop::End(end, _)) => attempt.end(&end).await,
                Err(Stop::Left(left)) => left,
            };
            match left {
                Left::Ended => {}
                Left::TakenOver => {
                    self.abandon(claim).await;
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
        budget: Duration,
    ) -> RunnerFuture<'a, bool> {
        Box::pin(async move {
            timeout(
                budget,
                self.stopped(holder, work.attempt.run_id, work.lease.as_ref(), None),
            )
            .await
            .unwrap_or(false)
        })
    }
}

/// One attempt on this copy.
struct Attempt<'a> {
    runner: &'a OutsideRunner,
    claim: &'a Claim,
    lease: AttemptLease,
    held: Held<'a>,
    /// The module said that the work is over.
    over: bool,
}

impl Attempt<'_> {
    /// Follows the work until it is over, or the attempt has to stop.
    async fn drive(&mut self) -> Result<Infallible, Stop> {
        let (runner, claim) = (self.runner, self.claim);
        let executor = runner.executor();
        let started = self.held.stored(|| executor.started(claim)).await?;
        self.held.hold(None).await?;
        if started.deleted {
            return Err(End::Cancelled.into());
        }
        self.held.deadline = started
            .timeout
            .map(|limit| started.asked + limit.saturating_sub(started.running_for));
        loop {
            let look = runner
                .outside
                .look(&claim.holder, claim.attempt.run_id, Some(&self.lease));
            let end = match self.held.renewing(look).await? {
                Err(e) if refused(&e) => {
                    return Err(End::Failed(Failure {
                        class: e.class().unwrap_or(TASK_FAILED).to_owned(),
                        message: REFUSED.to_owned(),
                    })
                    .into());
                }
                Ok(Look::Going) | Err(_) => None,
                Ok(Look::Succeeded) => Some(End::Succeeded),
                Ok(Look::Cancelled) => Some(End::Cancelled),
                Ok(Look::Failed { class, message }) => {
                    Some(End::Failed(Failure { class, message }))
                }
            };
            if let Some(end) = end {
                self.over = true;
                return Err(end.into());
            }
            self.held.renewing(sleep(runner.poll)).await?;
        }
    }

    /// Asks the work to stop, for the reason `why`, and waits until it has.
    async fn stop_work(&mut self, why: Option<&Failure>) -> Result<(), Left> {
        let (runner, claim) = (self.runner, self.claim);
        self.held.deadline = None;
        loop {
            let stopped =
                runner.stopped(&claim.holder, claim.attempt.run_id, Some(&self.lease), why);
            if self.held.renewing_through_cancel(stopped).await? {
                return Ok(());
            }
            self.held
                .renewing_through_cancel(sleep(runner.timing.retry))
                .await?;
        }
    }

    /// Writes how the attempt ended, once nothing of its work is left.
    async fn end(&mut self, end: &End) -> Left {
        if !self.over
            && let Err(left) = self.stop_work(end.failure()).await
        {
            return left;
        }
        let (executor, claim) = (self.runner.executor(), self.claim);
        match self.held.stored(|| executor.finish(claim, end, None)).await {
            Ok(Ended::Written) => Left::Ended,
            Ok(Ended::TakenOver) => Left::TakenOver,
            Err(_) => Left::NotRenewed,
        }
    }
}
