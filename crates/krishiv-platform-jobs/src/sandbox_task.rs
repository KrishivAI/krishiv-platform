// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Python, container and dbt tasks: one attempt, run by one sandbox of profile `task`.
//!
//! [`SandboxTask::run`] takes a claim of Dispatch or a take-over of the Reaper and goes on until the attempt ended or
//! this copy must let go of it:
//! - **The id before the call.** The sandbox's id is stored on the attempt, under the fence, before the sandbox is asked
//!   for. A copy that takes the attempt over finds the id and follows that sandbox; it asks for one only when none
//!   exists under the id.
//! - **The lease.** As a SQL task's ([`crate::sql_task`]). The sandbox is kept while this copy follows it; one nobody
//!   keeps ends by its own lease.
//! - **The end.** Exit 0 is success. A sandbox that never started is [`End::Lost`], repeated for free. One that ran and
//!   left no exit code is a failure: what the code did is not known.
//! - **The timeout.** The manager looks at a sandbox only now and then, so code may have ended in time without anyone
//!   having seen it when the timeout passes. The sandbox has the same deadline, and one whose code had ended by then
//!   stays readable for a while, so the manager's next look says which it was: it is waited for, at most
//!   [`Timing::close`], before the sandbox is stopped, since a stopped one keeps no files. One that is starting is waited
//!   for as well, since its code may have run without anyone having seen it; one that was only asked for is stopped at
//!   once. An end before the timeout is the attempt's, whichever copy finds it and however late.
//! - **No two runners.** Before an end that a retry may follow, and before a cancel is recorded, the sandbox is stopped
//!   and waited for, at most [`Timing::close`].
//! - **The log.** The sandbox manager puts what the code prints into the attempt's log ([`crate::sandbox_output`]) and
//!   is done with it before the sandbox is gone. So a success waits for that too, for at most [`Timing::close`], and
//!   then this copy writes how the attempt ended as the log's last line.
//!
//! What runs in the sandbox is given by a [`TaskLaunch`] of the composition: its size, environment, mounts and the
//! run-as token, and for a `python` or `dbt` task its image and command. A `container` task's image and command are its
//! definition's.
//!
//! A `dbt` task's failure names the first model that failed, from the results dbt left ([`crate::dbt`]).

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::sandboxes::{
    ComputeRoute, CreateSandbox, HomePath, InputFile, KEEP_EVERY, RequestedBy, ResultFile,
    SandboxFuture, SandboxKey, SandboxOwner, SandboxService, SandboxState, SandboxView, StopReason,
    TaskAttempt,
};
use krishiv_platform_sandbox_backend::{Image, Mount, Profile, SandboxSize};
use krishiv_platform_store::Store;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, JobId, OrgId, PersonId, PlatformId, RunId, SandboxId, Secret,
    ServicePrincipalId, WorkspaceId,
};
use krishiv_sandbox_protocol::{End as ProcessEnd, FileName};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

use crate::dbt::{self, DbtDefinition};
use crate::dbt_results;
use crate::definition::pinned_image;
use crate::dispatch::Claim;
use crate::executor::{Asked, Ended, Executor, Started};
use crate::held::{Held, Stop, now};
use crate::loops::{RunnerFuture, TaskRunner};
use crate::model::TaskKind;
use crate::outcome::{End, Failure};
use crate::reaper::Work;
use crate::scheduler::{AttemptKey, Holder};
use crate::sql_task::{DEFAULT_TIMEOUT, Left, TASK_TIMEOUT, Timing};
use crate::task_log::{LogKey, LogStore, TaskLog};

/// The task's code did not exit with 0.
pub const TASK_FAILED: &str = "KRISHIV_JOB_TASK_FAILED";
/// The task's sandbox did not start, or is gone without saying how the code ended.
pub const SANDBOX_LOST: &str = "KRISHIV_JOB_SANDBOX_LOST";
/// The task's sandbox may not run.
pub const SANDBOX_REFUSED: &str = "KRISHIV_JOB_SANDBOX_REFUSED";

/// The attempt a sandbox is to run.
#[derive(Debug, Clone)]
pub struct LaunchRequest {
    /// The attempt's org.
    pub org_id: Uuid,
    /// Its workspace.
    pub workspace_id: Uuid,
    /// The attempt.
    pub attempt: AttemptKey,
    /// The compute the code's session goes to.
    pub compute_id: Uuid,
    /// Who the code runs as.
    pub run_as: Uuid,
    /// What the task runs.
    pub work: TaskWork,
    /// The run's parameters.
    pub parameters: BTreeMap<String, String>,
    /// What is left of the task's timeout.
    pub time_left: Duration,
}

/// What a task's definition says to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskWork {
    /// A `python` task.
    Python {
        /// The task's file in the workspace.
        file: String,
    },
    /// A `container` task. The launch's image and command are not used.
    Container {
        /// The image, pinned by digest.
        image: Image,
        /// The program and its arguments.
        command: Vec<String>,
    },
    /// A `dbt` task.
    Dbt(DbtDefinition),
}

impl TaskWork {
    fn of(kind: TaskKind, started: &Started) -> Option<Self> {
        match kind {
            TaskKind::Container => {
                let (reference, digest) = pinned_image(started.image.as_deref()?)?;
                Some(Self::Container {
                    image: Image::Pinned {
                        reference: reference.to_owned(),
                        digest: digest.to_owned(),
                    },
                    command: started.command.clone(),
                })
            }
            TaskKind::Python => started.file.clone().map(|file| Self::Python { file }),
            TaskKind::Dbt => started.dbt.clone().map(Self::Dbt),
            _ => None,
        }
    }
}

/// What runs in an attempt's sandbox: the parts of [`CreateSandbox`] the jobs module does not decide.
#[derive(Debug)]
pub struct Launch {
    /// Its CPU, memory and disk.
    pub size: SandboxSize,
    /// The image.
    pub image: Option<Image>,
    /// The command.
    pub command: Option<Vec<String>>,
    /// The environment; never a secret.
    pub env: BTreeMap<String, String>,
    /// The files mounted.
    pub mounts: Vec<Mount>,
    /// The secrets given as files, the run-as token among them.
    pub secret_files: BTreeMap<FileName, Secret>,
    /// The files put into its home; never a secret.
    pub files: BTreeMap<HomePath, InputFile>,
    /// The files of its home that are kept with the attempt's log.
    pub results: Vec<ResultFile>,
}

/// Says what runs in an attempt's sandbox. It is asked only when no sandbox exists for the attempt.
pub trait TaskLaunch: Send + Sync + 'static {
    /// The launch of `request`.
    ///
    /// # Errors
    /// `unavailable`, `internal` and `rate_limited` are asked again; any other fails the attempt.
    fn launch<'a>(&'a self, request: &'a LaunchRequest) -> SandboxFuture<'a, Launch>;
}

/// Runs one sandbox attempt.
#[derive(Clone, Copy)]
pub struct SandboxTask<'a> {
    /// The copy's fenced writes.
    pub executor: Executor<'a>,
    /// The sandbox manager.
    pub sandboxes: &'a dyn SandboxService,
    /// What runs in them.
    pub launch: &'a dyn TaskLaunch,
    /// The lease's times; [`Timing::retry`] is also the time between two looks at the sandbox.
    pub timing: Timing,
    /// The time between two keeps of the sandbox.
    pub keep_every: Duration,
    /// Where the attempt's log lies; `None` keeps none.
    pub logs: Option<&'a dyn LogStore>,
}

impl fmt::Debug for SandboxTask<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SandboxTask")
            .field("timing", &self.timing)
            .field("keep_every", &self.keep_every)
            .finish_non_exhaustive()
    }
}

impl SandboxTask<'_> {
    /// Runs the attempt of `claim`.
    pub async fn run(&self, claim: &Claim) -> Left {
        let mut attempt = Attempt {
            task: self,
            claim,
            held: Held::new(self.executor, claim, self.timing),
            sandbox: None,
            exit: None,
            taken_over: false,
            limit: None,
        };
        let end = match attempt.drive().await {
            Ok(never) => match never {},
            Err(Stop::End(end, _)) => end,
            Err(Stop::Left(left)) => return left,
        };
        attempt.end(end).await
    }
}

/// Runs the attempts of one sandbox task kind that the loops hand to one copy.
#[derive(Clone)]
pub struct SandboxRunner {
    /// The kind it runs: `python`, `container` or `dbt`.
    pub kind: TaskKind,
    /// The store.
    pub store: Store,
    /// The copy of the loops it runs for ([`crate::loops::Loops::copy`]).
    pub copy: Uuid,
    /// The sandbox manager.
    pub sandboxes: Arc<dyn SandboxService>,
    /// What runs in the sandboxes.
    pub launch: Arc<dyn TaskLaunch>,
    /// The lease's times.
    pub timing: Timing,
    /// The time between two keeps of a sandbox.
    pub keep_every: Duration,
    /// Counts the runs that end and the leases this copy loses.
    pub metrics: Arc<Metrics>,
    /// Where the attempts' logs lie; `None` keeps none.
    pub logs: Option<Arc<dyn LogStore>>,
}

impl SandboxRunner {
    /// A runner with the default times.
    pub fn new(
        kind: TaskKind,
        store: Store,
        copy: Uuid,
        sandboxes: Arc<dyn SandboxService>,
        launch: Arc<dyn TaskLaunch>,
        metrics: Arc<Metrics>,
        logs: Option<Arc<dyn LogStore>>,
    ) -> Self {
        Self {
            kind,
            store,
            copy,
            sandboxes,
            launch,
            timing: Timing::default(),
            keep_every: KEEP_EVERY,
            metrics,
            logs,
        }
    }
}

impl fmt::Debug for SandboxRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SandboxRunner")
            .field("kind", &self.kind)
            .field("copy", &self.copy)
            .field("timing", &self.timing)
            .finish_non_exhaustive()
    }
}

impl TaskRunner for SandboxRunner {
    fn kind(&self) -> TaskKind {
        self.kind
    }

    fn run<'a>(&'a self, claim: &'a Claim) -> RunnerFuture<'a, ()> {
        Box::pin(async move {
            let task = SandboxTask {
                executor: Executor {
                    store: &self.store,
                    copy: self.copy,
                    metrics: &self.metrics,
                },
                sandboxes: &*self.sandboxes,
                launch: &*self.launch,
                timing: self.timing,
                keep_every: self.keep_every,
                logs: self.logs.as_deref(),
            };
            match task.run(claim).await {
                Left::Ended => {}
                Left::TakenOver | Left::NotRenewed => self.metrics.job_lease_lost(),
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
            let Some(reference) = &work.executor_ref else {
                return true;
            };
            // Not an id of a sandbox: none was ever asked for under it.
            let Ok(id) = reference.parse::<SandboxId>() else {
                return true;
            };
            gone(&*self.sandboxes, key(holder, id), StopReason::Owner).await
        })
    }
}

/// Stops the sandbox of `key`; whether it has ended for good.
async fn gone(sandboxes: &dyn SandboxService, key: SandboxKey, reason: StopReason) -> bool {
    match sandboxes.get(key).await {
        Ok(view) if view.state.is_final() => true,
        Ok(_) => {
            // What fails here is repeated by the next look.
            let _ = sandboxes.stop(key, reason).await;
            false
        }
        Err(e) => e.code() == ErrorCode::NotFound,
    }
}

fn key(holder: &Holder, id: SandboxId) -> SandboxKey {
    SandboxKey {
        org: OrgId::from_uuid(holder.org_id),
        workspace: WorkspaceId::from_uuid(holder.workspace_id),
        id,
    }
}

/// One attempt while this copy drives it.
struct Attempt<'a> {
    task: &'a SandboxTask<'a>,
    claim: &'a Claim,
    held: Held<'a>,
    /// The sandbox stored on the attempt.
    sandbox: Option<SandboxId>,
    /// What its command exited with, once it has.
    exit: Option<i32>,
    /// An earlier holder stored it, and may have closed the log.
    taken_over: bool,
    /// The attempt's timeout, known once the attempt was read. [`Held::deadline`] is never before this copy took the
    /// attempt, and says only how long it goes on.
    limit: Option<Limit>,
}

impl Attempt<'_> {
    /// Runs until something stops the attempt.
    async fn drive(&mut self) -> Result<Infallible, Stop> {
        let (executor, claim) = (self.task.executor, self.claim);
        let started = self.held.stored(|| executor.started(claim)).await?;
        // Known before the fence is asked: an earlier holder may have left a sandbox, and a cancel stops it.
        let stored = started
            .executor_ref
            .as_deref()
            .and_then(|r| r.parse::<SandboxId>().ok());
        self.sandbox = stored;
        self.taken_over = stored.is_some();
        self.held.hold(None).await?;
        if started.deleted {
            return Err(End::Cancelled.into());
        }
        let limit = started.timeout.unwrap_or(if claim.kind == TaskKind::Dbt {
            dbt::MAX_TIMEOUT
        } else {
            DEFAULT_TIMEOUT
        });
        let deadline = started.asked + limit.saturating_sub(started.running_for);
        self.held.deadline = Some(deadline);
        let asked = Asked {
            running_for: started.running_for,
            sent: started.asked,
            answered: started.answered,
        };
        self.limit = Some(Limit::new(&asked, limit));
        let id = match stored {
            Some(id) => id,
            None => {
                let reference = SandboxId::from_uuid(Uuid::now_v7()).to_string();
                let kept = self
                    .held
                    .stored(|| executor.placed(claim, &reference))
                    .await?;
                let Some(kept) = kept else {
                    return Err(Stop::Left(Left::TakenOver));
                };
                let Ok(id) = kept.parse::<SandboxId>() else {
                    return Err(failed(SANDBOX_LOST, "the attempt's sandbox id is not one").into());
                };
                self.sandbox = Some(id);
                id
            }
        };
        let key = key(&claim.holder, id);
        // A fresh id has no sandbox; a stored one may have none, when its holder stopped before it asked.
        let view = match stored {
            // The task may have ended in time while nobody held the attempt: how it ended is asked before the timeout
            // counts.
            Some(_) => {
                self.held.deadline = Some(deadline.max(now() + self.task.timing.close));
                let view = self.look(key).await?;
                let late = match &view {
                    Some(view) => self.ended_late(view).await?,
                    None => false,
                };
                self.held.deadline = Some(deadline);
                if late {
                    return Err(timed_out().into());
                }
                view
            }
            None => None,
        };
        let mut view = match view {
            Some(view) => view,
            None => self.create(key, &started).await?,
        };
        // A sandbox taken over may be near the end of its own lease: it is kept at once.
        let mut kept = stored.map_or_else(now, |_| Duration::ZERO);
        loop {
            if let Some(end) = self.end_of(&view) {
                return Err(end.into());
            }
            let retry = self.task.timing.retry;
            self.held.renewing(sleep(retry)).await?;
            if kept + self.task.keep_every <= now() {
                kept = now();
                // A keep that fails shows in the next look.
                let _ = self.held.renewing(self.task.sandboxes.keep(key)).await?;
            }
            view = match self.look(key).await? {
                Some(view) => view,
                None => return Err(failed(SANDBOX_LOST, "the task's sandbox is gone").into()),
            };
        }
    }

    /// [`Limit::late`] for this attempt. While the time that an answer of the database took leaves it open, the
    /// database is asked again, a few times.
    async fn ended_late(&mut self, view: &SandboxView) -> Result<bool, Stop> {
        let (executor, claim) = (self.task.executor, self.claim);
        for _ in 0..ASK_AGAIN {
            match self.limit {
                Some(limit) if limit.leaves_open(view) => {
                    let asked = self.held.stored(|| executor.running_for(claim)).await?;
                    self.limit = Some(limit.narrowed(&asked));
                }
                _ => break,
            }
        }
        Ok(self.limit.is_some_and(|limit| limit.late(view)))
    }

    /// Whether the code is known to have ended by itself before the timeout.
    fn ended_in_time(&self, view: &SandboxView) -> bool {
        self.limit.is_some_and(|limit| limit.in_time(view))
    }

    /// The sandbox as it is; `None` when there is none. Asked again while the manager cannot answer.
    async fn look(&mut self, key: SandboxKey) -> Result<Option<SandboxView>, Stop> {
        loop {
            match self.held.renewing(self.task.sandboxes.get(key)).await? {
                Ok(view) => return Ok(Some(seen(view))),
                Err(e) if e.code() == ErrorCode::NotFound => return Ok(None),
                Err(e) => self.again(&e).await?,
            }
        }
    }

    /// Waits after an error that may pass; any other ends the attempt.
    async fn again(&mut self, error: &ApiError) -> Result<(), Stop> {
        if !matches!(
            error.code(),
            ErrorCode::Unavailable | ErrorCode::Internal | ErrorCode::RateLimited
        ) {
            let class = dbt::refusal(error).unwrap_or(SANDBOX_REFUSED);
            return Err(failed(class, error.message()).into());
        }
        let retry = self.task.timing.retry;
        self.held.renewing(sleep(retry)).await
    }

    /// Asks for the attempt's sandbox.
    async fn create(&mut self, key: SandboxKey, started: &Started) -> Result<SandboxView, Stop> {
        let claim = self.claim;
        let Some(work) = TaskWork::of(claim.kind, started) else {
            return Err(failed(TASK_FAILED, "the task names nothing to run").into());
        };
        let left = |deadline: Option<Duration>| {
            deadline.map_or(DEFAULT_TIMEOUT, |d| d.saturating_sub(now()))
        };
        let mut request = LaunchRequest {
            org_id: claim.holder.org_id,
            workspace_id: claim.holder.workspace_id,
            attempt: claim.attempt.clone(),
            compute_id: claim.compute_id,
            run_as: started.run_as,
            work,
            parameters: started.parameters.clone(),
            time_left: left(self.held.deadline),
        };
        loop {
            request.time_left = left(self.held.deadline);
            let launch = self
                .held
                .renewing(self.task.launch.launch(&request))
                .await?;
            let launch = match launch {
                Ok(launch) => launch,
                Err(e) => {
                    self.again(&e).await?;
                    continue;
                }
            };
            let (image, command) = match &request.work {
                TaskWork::Container { image, command } => {
                    (Some(image.clone()), Some(command.clone()))
                }
                TaskWork::Python { .. } | TaskWork::Dbt(_) => (launch.image, launch.command),
            };
            let create = CreateSandbox {
                id: key.id,
                org: key.org,
                workspace: key.workspace,
                owner: if started.service {
                    SandboxOwner::ServicePrincipal(ServicePrincipalId::from_uuid(started.run_as))
                } else {
                    SandboxOwner::Person(PersonId::from_uuid(started.run_as))
                },
                compute: Some(ComputeId::from_uuid(claim.compute_id)),
                requested_by: requested_by(claim, started),
                profile: Profile::Task,
                size: launch.size,
                image,
                command,
                env: launch.env,
                mounts: launch.mounts,
                secret_files: launch.secret_files,
                files: launch.files,
                results: launch.results,
                deadline: Some(left(self.held.deadline)),
            };
            match self
                .held
                .renewing(self.task.sandboxes.create(create))
                .await?
            {
                Ok(view) => return Ok(view),
                Err(e) => self.again(&e).await?,
            }
        }
    }

    /// Waits until the sandbox has ended, however long that takes: an end written while the code still runs would let
    /// a retry run next to it. The lease is renewed meanwhile, so no other copy acts, and the run's cancel changes
    /// nothing here.
    async fn destroy(&mut self, key: SandboxKey, reason: StopReason) -> Result<(), Stop> {
        self.held.deadline = None;
        loop {
            let call = gone(self.task.sandboxes, key, reason);
            match self
                .held
                .renewing(timeout(self.task.timing.close, call))
                .await
            {
                Ok(Ok(true)) => return Ok(()),
                Err(Stop::Left(left)) => return Err(Stop::Left(left)),
                Ok(_) | Err(Stop::End(..)) => {}
            }
            match self.held.renewing(sleep(self.task.timing.retry)).await {
                Err(Stop::Left(left)) => return Err(Stop::Left(left)),
                Ok(()) | Err(Stop::End(..)) => {}
            }
        }
    }

    /// How the code ended, when it did so before the timeout and nobody had seen it: the manager is asked until it has
    /// looked again, for at most [`Timing::close`]. `None` when it did not, or that is not known by then.
    async fn in_time(&mut self, key: SandboxKey) -> Result<Option<End>, Left> {
        self.held.deadline = None;
        let until = now() + self.task.timing.close;
        let rest = || until.checked_sub(now()).filter(|left| !left.is_zero());
        while let Some(left) = rest() {
            let call = timeout(left, self.task.sandboxes.get(key));
            let call = self.held.renewing(call).await;
            match call.map(|answer| answer.map(|view| view.map(seen))) {
                Ok(Ok(Ok(view))) if self.ended_in_time(&view) => return Ok(self.end_of(&view)),
                Ok(Ok(Ok(view)))
                    if view.end.is_some() || view.stop.is_some() || view.state.is_final() =>
                {
                    return Ok(None);
                }
                // Not made yet, so no code of it can have ended. One that is starting may have run already.
                Ok(Ok(Ok(view))) if view.state == SandboxState::Requested => return Ok(None),
                Ok(Ok(Err(e))) if e.code() == ErrorCode::NotFound => return Ok(None),
                Err(Stop::Left(left)) => return Err(left),
                // Cancelled: nothing more is waited for.
                Err(Stop::End(..)) => return Ok(None),
                Ok(_) => {}
            }
            let pause = rest().unwrap_or_default().min(self.task.timing.retry);
            match self.held.renewing(sleep(pause)).await {
                Ok(()) => {}
                Err(Stop::Left(left)) => return Err(left),
                Err(Stop::End(..)) => return Ok(None),
            }
        }
        Ok(None)
    }

    /// The end `view` says, its exit code remembered.
    fn end_of(&mut self, view: &SandboxView) -> Option<End> {
        if let Some(ProcessEnd::Exited(code)) = view.end {
            self.exit = Some(code);
        }
        outcome(view, self.limit)
    }

    /// The sandbox that has ended, asked for until the manager answers; `None` when there is none.
    async fn last(&mut self, key: SandboxKey) -> Result<Option<SandboxView>, Left> {
        loop {
            let call = timeout(self.task.timing.close, self.task.sandboxes.get(key));
            match self.held.renewing_through_cancel(call).await? {
                Ok(Ok(view)) => return Ok(Some(seen(view))),
                Ok(Err(e)) if e.code() == ErrorCode::NotFound => return Ok(None),
                _ => {}
            }
            let retry = self.task.timing.retry;
            self.held.renewing_through_cancel(sleep(retry)).await?;
        }
    }

    /// Waits until the sandbox of a task that succeeded is gone, and with it until its output and files are kept; for
    /// at most [`Timing::close`]. What is not gone then ends by its own lease.
    async fn settle(&mut self, key: SandboxKey) -> Result<(), Stop> {
        self.held.deadline = None;
        let until = now() + self.task.timing.close;
        let rest = || until.checked_sub(now()).filter(|left| !left.is_zero());
        while let Some(left) = rest() {
            let call = gone(self.task.sandboxes, key, StopReason::Owner);
            match self.held.renewing(timeout(left, call)).await {
                Ok(Ok(true)) => return Ok(()),
                Err(Stop::Left(left)) => return Err(Stop::Left(left)),
                Ok(_) | Err(Stop::End(..)) => {}
            }
            let pause = rest().unwrap_or_default().min(self.task.timing.retry);
            match self.held.renewing(sleep(pause)).await {
                Err(Stop::Left(left)) => return Err(Stop::Left(left)),
                Ok(()) | Err(Stop::End(..)) => {}
            }
        }
        Ok(())
    }

    /// `end` with the model that failed, for a `dbt` task whose results say it. Results that cannot be read in
    /// [`Timing::close`] leave it as it is.
    async fn named(&mut self, end: &End, log: &LogKey) -> Result<End, Left> {
        let (End::Failed(failure), Some(code), TaskKind::Dbt) = (end, self.exit, self.claim.kind)
        else {
            return Ok(end.clone());
        };
        if failure.class != TASK_FAILED {
            return Ok(end.clone());
        }
        let results = match self.task.logs {
            Some(logs) => {
                let read = timeout(self.task.timing.close, dbt_results::kept(logs, log));
                let read = self.held.renewing_through_cancel(read).await?;
                read.ok().and_then(Result::ok).flatten()
            }
            None => None,
        };
        Ok(dbt::failure(code, results.as_ref())
            .map_or_else(|| end.clone(), |(class, message)| failed(class, &message)))
    }

    /// Stops what still runs, ends the log and writes the attempt's end.
    async fn end(&mut self, mut end: End) -> Left {
        let (executor, claim) = (self.task.executor, self.claim);
        let key = self.sandbox.map(|id| key(&claim.holder, id));
        if let Some(key) = key {
            if matches!(end, End::TimedOut(_)) {
                match self.in_time(key).await {
                    Ok(seen) => end = seen.unwrap_or(end),
                    Err(left) => return left,
                }
            }
            let over = match &end {
                End::Succeeded => self.settle(key).await,
                End::TimedOut(_) => self.destroy(key, StopReason::Deadline).await,
                _ => self.destroy(key, StopReason::Owner).await,
            };
            if let Err(Stop::Left(left)) = over {
                return left;
            }
            if matches!(end, End::TimedOut(_)) {
                match self.last(key).await {
                    Ok(Some(view)) if self.ended_in_time(&view) => {
                        end = self.end_of(&view).unwrap_or(end);
                    }
                    Ok(_) => {}
                    Err(left) => return left,
                }
            }
        }
        let log = LogKey {
            holder: claim.holder,
            attempt: claim.attempt.clone(),
        };
        let end = match self.named(&end, &log).await {
            Ok(end) => end,
            Err(left) => return left,
        };
        let log = TaskLog::new(self.task.logs, log);
        log.close(&end, self.taken_over, self.task.timing.lease / 4)
            .await;
        match self
            .held
            .stored(|| executor.finish(claim, &end, None))
            .await
        {
            Ok(Ended::Written) => Left::Ended,
            Ok(Ended::TakenOver) => Left::TakenOver,
            Err(_) => Left::NotRenewed,
        }
    }
}

/// Who asks for the attempt's sandbox. dbt reaches the compute through the router, and the workspace's package hosts;
/// any other task has the sandbox's own endpoint.
fn requested_by(claim: &Claim, started: &Started) -> RequestedBy {
    let job = JobId::from_uuid(started.job_id);
    let run = RunId::from_uuid(claim.attempt.run_id);
    let task = claim.attempt.task_key.clone();
    let (repair_pass, attempt) = (claim.attempt.repair_pass, claim.attempt.attempt);
    if claim.kind == TaskKind::Dbt {
        return RequestedBy::Route {
            attempt: TaskAttempt {
                job,
                run,
                task,
                repair_pass,
                attempt,
            },
            routes: BTreeSet::from([ComputeRoute::FlightSql, ComputeRoute::SparkConnect]),
            packages: true,
        };
    }
    RequestedBy::Run {
        job,
        run,
        task,
        repair_pass,
        attempt,
    }
}

fn failed(class: &str, message: &str) -> End {
    End::Failed(Failure {
        class: class.to_owned(),
        message: message.to_owned(),
    })
}

fn timed_out() -> End {
    End::TimedOut(Failure {
        class: TASK_TIMEOUT.to_owned(),
        message: "the task ran longer than its timeout".to_owned(),
    })
}

fn signed(duration: Duration) -> SignedDuration {
    SignedDuration::try_from(duration).unwrap_or(SignedDuration::MAX)
}

/// `view`, as it just came. Code that ended at a time that nobody noted had ended by now: however long the rest takes
/// from here on, it does not make the end later.
fn seen(mut view: SandboxView) -> SandboxView {
    if view.end.is_some() && view.finished_at.is_none() {
        view.finished_at = Some(Timestamp::now());
    }
    view
}

/// Whether the sandbox's code ended by itself before a timeout that passed `over` ago, or passes in `-over`.
fn ended_in_time(view: &SandboxView, over: SignedDuration) -> bool {
    let itself = matches!(
        view.end,
        Some(ProcessEnd::Exited(_) | ProcessEnd::Signalled(_) | ProcessEnd::OutOfMemory)
    );
    let ago = view
        .finished_at
        .map(|finished| Timestamp::now().duration_since(finished));
    itself && ago.is_some_and(|ago| ago >= over)
}

/// How often the database is asked again how long an attempt runs, when its first answer came too slowly to tell.
const ASK_AGAIN: usize = 3;

/// How long an attempt ran at a time of [`now`].
#[derive(Debug, Clone, Copy)]
struct Ran {
    running_for: Duration,
    at: Duration,
}

impl Ran {
    fn until(self, time: Duration) -> Duration {
        self.running_for + time.saturating_sub(self.at)
    }
}

/// An attempt's timeout, and how long the attempt runs. The database took its time somewhere between the question and
/// the answer, so that is known as a least and a most.
#[derive(Debug, Clone, Copy)]
struct Limit {
    least: Ran,
    most: Ran,
    timeout: Duration,
}

impl Limit {
    fn new(asked: &Asked, timeout: Duration) -> Self {
        let ran = |at| Ran {
            running_for: asked.running_for,
            at,
        };
        Self {
            least: ran(asked.answered),
            most: ran(asked.sent),
            timeout,
        }
    }

    /// With one more answer: both hold, so what each says best counts.
    fn narrowed(self, asked: &Asked) -> Self {
        let other = Self::new(asked, self.timeout);
        let time = asked.answered;
        Self {
            least: if other.least.until(time) > self.least.until(time) {
                other.least
            } else {
                self.least
            },
            most: if other.most.until(time) < self.most.until(time) {
                other.most
            } else {
                self.most
            },
            timeout: self.timeout,
        }
    }

    /// Whether the code ran on past the timeout, for certain: what the answers of the database leave open counts for
    /// the task.
    ///
    /// Nothing that this copy can read decides that. The code's end is a time of the sandbox's host and the attempt's
    /// start one of the database. Say an answer took 100 ms. An end at 60.05 s by clocks that agree, and one at 59.95 s
    /// with the database's clock 100 ms behind, then give the same numbers. So one of the two is judged wrongly, and a
    /// repeat of work that ended in time does more harm than a success that came late by less than an answer took.
    ///
    /// A sandbox that never ran has no such work. Its attempt is over once the timeout may have passed, and is not
    /// repeated for free then.
    fn late(self, view: &SandboxView) -> bool {
        if lost(view) {
            return self.over(self.most) > SignedDuration::ZERO;
        }
        ended_late(view, self.passed())
    }

    /// Whether the code ended by itself before the timeout. As in [`Limit::late`], what is open counts for the task.
    fn in_time(self, view: &SandboxView) -> bool {
        ended_in_time(view, self.passed())
    }

    /// How long ago the timeout passed, at least; negative before it. Not from the attempt's deadline: that is never
    /// before the question, however long the timeout has passed.
    fn passed(self) -> SignedDuration {
        self.over(self.least)
    }

    fn over(self, ran: Ran) -> SignedDuration {
        signed(ran.until(now())).saturating_sub(signed(self.timeout))
    }

    /// Whether the code ended in the time between the least and the most, so that either answer may be wrong. For a
    /// sandbox that never ran: whether the timeout passed in that time.
    fn leaves_open(self, view: &SandboxView) -> bool {
        if lost(view) {
            return self.over(self.most) > SignedDuration::ZERO
                && self.passed() <= SignedDuration::ZERO;
        }
        ended_late(view, self.over(self.most)) && !ended_late(view, self.passed())
    }
}

/// Whether the code ran on past a timeout that passed `over` ago, while nobody held the attempt. An end at an unknown
/// time counts from when it was [`seen`]; how code ended that nobody knows the end of stays unknown.
fn ended_late(view: &SandboxView, over: SignedDuration) -> bool {
    over > SignedDuration::ZERO
        && view.end.is_some_and(|end| end != ProcessEnd::Unknown)
        && !ended_in_time(view, over)
}

/// Whether the sandbox never ran, so that its attempt would be repeated for free.
fn lost(view: &SandboxView) -> bool {
    matches!(outcome(view, None), Some(End::Lost(_)))
}

/// How the attempt with the timeout `limit` ended, when the sandbox says it.
fn outcome(view: &SandboxView, limit: Option<Limit>) -> Option<End> {
    let problem = view.problem.as_ref().map(|p| p.message.as_str());
    if view.state == SandboxState::Refused {
        return Some(failed(
            SANDBOX_REFUSED,
            problem.unwrap_or("the task's sandbox may not run"),
        ));
    }
    if view.stop == Some(StopReason::Deadline) && !limit.is_some_and(|limit| limit.in_time(view)) {
        return Some(timed_out());
    }
    if let Some(end) = view.end {
        return Some(match end {
            ProcessEnd::Exited(0) => End::Succeeded,
            ProcessEnd::Exited(code) => {
                failed(TASK_FAILED, &format!("the task exited with {code}"))
            }
            ProcessEnd::Signalled(signal) => failed(
                TASK_FAILED,
                &format!("the task was ended by signal {signal}"),
            ),
            ProcessEnd::OutOfMemory => failed(TASK_FAILED, "the task ran out of memory"),
            ProcessEnd::Deadline => timed_out(),
            ProcessEnd::Unknown => failed(TASK_FAILED, "how the task ended is not known"),
        });
    }
    if view.state != SandboxState::Destroyed {
        return None;
    }
    Some(match problem {
        Some(problem) => End::Lost(Failure {
            class: SANDBOX_LOST.to_owned(),
            message: problem.to_owned(),
        }),
        None => failed(
            SANDBOX_LOST,
            "the task's sandbox is gone and its exit code is not known",
        ),
    })
}

#[cfg(test)]
mod tests {
    use krishiv_platform_api::sandboxes::SandboxProblem;

    use super::*;

    const fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn an_answer_that_took_long_leaves_open_what_a_second_one_decides() {
        let base = now();
        // The attempt ran 61 s of its 60 s when the database looked; the answer came up to 2 s later.
        let slow = Asked {
            running_for: seconds(61),
            sent: base,
            answered: base + seconds(2),
        };
        let limit = Limit::new(&slow, seconds(60));
        let bounds = |limit: Limit| {
            let time = base + seconds(4);
            (limit.least.until(time), limit.most.until(time))
        };
        assert_eq!(bounds(limit), (seconds(63), seconds(65)));
        // One with no delay, from the same attempt: it ran 64 s two seconds after the slow answer.
        let quick = Asked {
            running_for: seconds(64),
            sent: base + seconds(4),
            answered: base + seconds(4),
        };
        assert_eq!(bounds(limit.narrowed(&quick)), (seconds(64), seconds(64)));
        // A slower one takes nothing away from what is known.
        let slower = Asked {
            running_for: seconds(61),
            sent: base - seconds(5),
            answered: base + seconds(4),
        };
        assert_eq!(bounds(limit.narrowed(&slower)), (seconds(63), seconds(65)));
    }

    fn exited(finished_at: Option<Timestamp>) -> SandboxView {
        SandboxView {
            id: SandboxId::from_uuid(Uuid::nil()),
            state: SandboxState::Destroyed,
            endpoint: None,
            end: Some(ProcessEnd::Exited(0)),
            stop: None,
            problem: None,
            finished_at,
            results: Vec::new(),
        }
    }

    #[test]
    fn a_task_seen_ended_before_its_timeout_does_not_get_late_while_the_database_is_asked() {
        let view = seen(exited(None));
        assert!(view.finished_at.is_some());
        // A second look keeps the time of the first.
        assert_eq!(seen(view.clone()), view);
        // It ended 40 s ago, and the attempt has now run 70 s of its 60 s.
        let time = now();
        let ran = Ran {
            running_for: seconds(70),
            at: time,
        };
        let limit = Limit {
            least: ran,
            most: ran,
            timeout: seconds(60),
        };
        let earlier = exited(
            view.finished_at
                .map(|at| at - SignedDuration::from_secs(40)),
        );
        assert!(!limit.late(&earlier));
        // Without a time it counts as ended now, and so does one that is seen only now.
        assert!(limit.late(&exited(None)));
        assert!(limit.late(&seen(exited(None))));
    }

    #[test]
    fn what_every_answer_leaves_open_counts_for_the_task() {
        // The attempt started 70 s ago, and every answer of the database takes 20 s.
        let (time, started) = (now(), Timestamp::now() - SignedDuration::from_secs(70));
        let limit = Limit {
            least: Ran {
                running_for: seconds(60),
                at: time,
            },
            most: Ran {
                running_for: seconds(80),
                at: time,
            },
            timeout: seconds(60),
        };
        for millis in [59_950, 60_050] {
            let view = exited(Some(started + SignedDuration::from_millis(millis)));
            assert!(limit.leaves_open(&view), "{millis}");
            assert!(!limit.late(&view), "{millis}");
        }
    }

    #[test]
    fn a_sandbox_that_never_ran_is_late_once_the_timeout_may_have_passed() {
        let view = SandboxView {
            end: None,
            problem: Some(SandboxProblem {
                class: "KRISHIV_SANDBOX_START",
                message: "no host".to_owned(),
            }),
            ..exited(None)
        };
        let time = now();
        for (least, most, late, open) in [
            (30, 40, false, false),
            (50, 70, true, true),
            (70, 80, true, false),
        ] {
            let ran = |running_for| Ran {
                running_for: seconds(running_for),
                at: time,
            };
            let limit = Limit {
                least: ran(least),
                most: ran(most),
                timeout: seconds(60),
            };
            assert_eq!(limit.late(&view), late, "{least}");
            assert_eq!(limit.leaves_open(&view), open, "{least}");
        }
    }

    #[test]
    fn a_task_is_late_when_both_bounds_say_so() {
        let time = now();
        // The timeout passed 10 to 20 s ago.
        let limit = Limit {
            least: Ran {
                running_for: seconds(70),
                at: time,
            },
            most: Ran {
                running_for: seconds(80),
                at: time,
            },
            timeout: seconds(60),
        };
        for (ended_ago, late, open) in [(30, false, false), (15, false, true), (5, true, false)] {
            let view = exited(Some(
                Timestamp::now() - SignedDuration::from_secs(ended_ago),
            ));
            assert_eq!(limit.late(&view), late, "{ended_ago}");
            assert_eq!(limit.leaves_open(&view), open, "{ended_ago}");
        }
    }
}
