// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Python and container tasks: one attempt, run by one sandbox of profile `task`.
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
//!   having seen it when the timeout passes. The stopped sandbox says when its code ended: an end before the timeout is
//!   the attempt's.
//! - **No two runners.** Before an end that a retry may follow, and before a cancel is recorded, the sandbox is stopped
//!   and waited for, at most [`Timing::close`].
//! - **The log.** The sandbox manager puts what the code prints into the attempt's log ([`crate::sandbox_output`]) and
//!   is done with it before the sandbox is gone. So a success waits for that too, for at most [`Timing::close`], and
//!   then this copy writes how the attempt ended as the log's last line.
//!
//! What runs in the sandbox is given by a [`TaskLaunch`] of the composition: its size, environment, mounts and the
//! run-as token, and for a `python` task its image and command. A `container` task's image and command are its
//! definition's.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::sandboxes::{
    CreateSandbox, HomePath, InputFile, KEEP_EVERY, RequestedBy, ResultFile, SandboxFuture,
    SandboxKey, SandboxOwner, SandboxService, SandboxState, SandboxView, StopReason,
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

use crate::definition::pinned_image;
use crate::dispatch::Claim;
use crate::executor::{Asked, Ended, Executor, RunTimeout, Started};
use crate::held::{Held, Stop, now};
use crate::loops::{RunnerFuture, TaskRunner};
use crate::model::TaskKind;
use crate::outcome::{End, Failure};
use crate::reaper::Work;
use crate::scheduler::{AttemptKey, Holder};
use crate::sql_task::{DEFAULT_TIMEOUT, Left, TASK_TIMEOUT, Timing};
use crate::sweeper::RUN_TIMEOUT;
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
        /// The SHA-256 the file had when the job's version was saved. Only that file is run.
        sha256: Option<String>,
    },
    /// A `container` task. The launch's image and command are not used.
    Container {
        /// The image, pinned by digest.
        image: Image,
        /// The program and its arguments.
        command: Vec<String>,
    },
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
            TaskKind::Python => started.file.clone().map(|file| Self::Python {
                file,
                sha256: started.file_sha256.clone(),
            }),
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
            taken_over: false,
            limit: None,
            run_first: false,
            lived_out: false,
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
    /// The kind it runs: `python` or `container`.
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
            match look(&*self.sandboxes, key(holder, id), StopReason::Owner).await {
                Found::Ended => true,
                // A holder that has not noticed the attempt's end may still ask for it.
                Found::Missing => work.let_go,
                Found::Open => false,
            }
        })
    }
}

/// What [`look`] finds of a sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    /// It has ended for good.
    Ended,
    /// There is none.
    Missing,
    /// It may still run.
    Open,
}

/// Looks at the sandbox of `key` and stops one that has not ended.
async fn look(sandboxes: &dyn SandboxService, key: SandboxKey, reason: StopReason) -> Found {
    match sandboxes.get(key).await {
        Ok(view) if view.state.is_final() => Found::Ended,
        Ok(_) => {
            // What fails here is repeated by the next look.
            let _ = sandboxes.stop(key, reason).await;
            Found::Open
        }
        Err(e) if e.code() == ErrorCode::NotFound => Found::Missing,
        Err(_) => Found::Open,
    }
}

/// [`look`] for the holder of the attempt, who alone asks for its sandbox: whether nothing of it runs.
async fn gone(sandboxes: &dyn SandboxService, key: SandboxKey, reason: StopReason) -> bool {
    look(sandboxes, key, reason).await != Found::Open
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
    /// An earlier holder stored it, and may have closed the log.
    taken_over: bool,
    /// Known once the attempt was read.
    limit: Option<Limit>,
    /// The run's timeout passes before the task's.
    run_first: bool,
    /// The end comes from a sandbox that reached its longest life, which is no timeout of the run.
    lived_out: bool,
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
        let own = started.timeout.unwrap_or(DEFAULT_TIMEOUT);
        let timeout = started.run_limit.map_or(own, |run| own.min(run));
        // When both pass at once, the run is over: another attempt could not run.
        self.run_first = started.run_limit.is_some_and(|run| run <= own);
        let deadline = started.asked + timeout.saturating_sub(started.running_for);
        self.held.deadline = Some(deadline);
        let asked = Asked {
            running_for: started.running_for,
            sent: started.asked,
            answered: started.answered,
        };
        self.limit = Some(Limit::new(&asked, timeout));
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
            if let Some(end) = self.outcome(&view).await? {
                self.lived_out = lived_out(&view);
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

    /// [`Limit::late`] for this attempt.
    async fn ended_late(&mut self, view: &SandboxView) -> Result<bool, Stop> {
        self.narrow(view).await?;
        Ok(self.limit.is_some_and(|limit| limit.late(view)))
    }

    /// [`outcome`] for this attempt.
    async fn outcome(&mut self, view: &SandboxView) -> Result<Option<End>, Stop> {
        self.narrow(view).await?;
        Ok(outcome(view, self.limit))
    }

    /// While the time that an answer of the database took leaves open whether the code ended in time, the database is
    /// asked again, a few times.
    async fn narrow(&mut self, view: &SandboxView) -> Result<(), Stop> {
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
        Ok(())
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
            return Err(failed(SANDBOX_REFUSED, error.message()).into());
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
                TaskWork::Python { .. } => (launch.image, launch.command),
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
                requested_by: RequestedBy::Run {
                    job: JobId::from_uuid(started.job_id),
                    run: RunId::from_uuid(claim.attempt.run_id),
                    task: claim.attempt.task_key.clone(),
                    repair_pass: claim.attempt.repair_pass,
                    attempt: claim.attempt.attempt,
                },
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
                not_after: Some(self.held.starts_until()?),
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
    /// at most [`Timing::close`]; whether it is gone. What is not gone then is the Sweeper's to stop.
    async fn settle(&mut self, key: SandboxKey) -> Result<bool, Stop> {
        self.held.deadline = None;
        let until = now() + self.task.timing.close;
        let rest = || until.checked_sub(now()).filter(|left| !left.is_zero());
        while let Some(left) = rest() {
            let call = gone(self.task.sandboxes, key, StopReason::Owner);
            match self.held.renewing(timeout(left, call)).await {
                Ok(Ok(true)) => return Ok(true),
                Err(Stop::Left(left)) => return Err(Stop::Left(left)),
                Ok(_) | Err(Stop::End(..)) => {}
            }
            let pause = rest().unwrap_or_default().min(self.task.timing.retry);
            match self.held.renewing(sleep(pause)).await {
                Err(Stop::Left(left)) => return Err(Stop::Left(left)),
                Ok(()) | Err(Stop::End(..)) => {}
            }
        }
        Ok(false)
    }

    /// Ends the run whose timeout stopped the attempt; `None` when the attempt's own end is to be written: the run is
    /// being cancelled, which `end` then says, or its timeout cannot be read any more.
    async fn end_run(&mut self, end: &mut End) -> Option<Left> {
        let (executor, claim) = (self.task.executor, self.claim);
        let until = now() + self.task.timing.close;
        loop {
            match self.held.stored(|| executor.time_out_run(claim)).await {
                Ok(RunTimeout::Ended) => return Some(Left::Ended),
                Ok(RunTimeout::TakenOver) => return Some(Left::TakenOver),
                Ok(RunTimeout::Stopped) => {
                    *end = End::Cancelled;
                    return None;
                }
                Ok(RunTimeout::NotYet) if until <= now() => return None,
                Ok(RunTimeout::NotYet) => {}
                Err(_) => return Some(Left::NotRenewed),
            }
            let retry = self.task.timing.retry;
            if let Err(left) = self.held.renewing_through_cancel(sleep(retry)).await {
                return Some(left);
            }
        }
    }

    /// Stops what still runs, ends the log and writes the attempt's end.
    async fn end(&mut self, mut end: End) -> Left {
        let (executor, claim) = (self.task.executor, self.claim);
        let key = self.sandbox.map(|id| key(&claim.holder, id));
        self.held.deadline = None;
        let mut closed = false;
        if let Some(key) = key {
            let over = match &end {
                End::Succeeded => self.settle(key).await,
                End::TimedOut(_) => self.destroy(key, StopReason::Deadline).await.map(|()| true),
                _ => self.destroy(key, StopReason::Owner).await.map(|()| true),
            };
            closed = match over {
                Ok(gone) => gone,
                Err(Stop::Left(left)) => return left,
                Err(Stop::End(..)) => false,
            };
            if matches!(end, End::TimedOut(_)) {
                match self.last(key).await {
                    Ok(Some(view)) => match self.outcome(&view).await {
                        Ok(Some(seen)) if ended_in_time(&view, self.limit) => {
                            self.lived_out = lived_out(&view);
                            end = seen;
                        }
                        Ok(_) | Err(Stop::End(..)) => {}
                        Err(Stop::Left(left)) => return left,
                    },
                    Ok(None) => {}
                    Err(left) => return left,
                }
            }
        }
        let run_over =
            matches!(end, End::TimedOut(_)) && run_over(self.run_first, self.lived_out, self.limit);
        if run_over {
            end = End::TimedOut(Failure {
                class: RUN_TIMEOUT.to_owned(),
                message: "the run ran longer than its timeout".to_owned(),
            });
        }
        let log = LogKey {
            holder: claim.holder,
            attempt: claim.attempt.clone(),
        };
        let log = TaskLog::new(self.task.logs, log);
        log.close(&end, self.taken_over, self.task.timing.lease / 4)
            .await;
        if run_over {
            if let Some(left) = self.end_run(&mut end).await {
                return left;
            }
            if matches!(end, End::Cancelled) {
                // The line above named the timeout, and the last one counts.
                log.close(&end, self.taken_over, self.task.timing.lease / 4)
                    .await;
            }
        }
        match self
            .held
            .stored(|| executor.finish_sandbox(claim, &end, closed))
            .await
        {
            Ok(Ended::Written) => Left::Ended,
            Ok(Ended::TakenOver) => Left::TakenOver,
            Err(_) => Left::NotRenewed,
        }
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

/// `view`, as it just came. Code that ended at a time that nobody noted had ended by now: however long the rest takes
/// from here on, it does not make the end later.
fn seen(mut view: SandboxView) -> SandboxView {
    if view.end.is_some() && view.finished_at.is_none() {
        view.finished_at = Some(Timestamp::now());
    }
    view
}

/// Whether the sandbox's code ended by itself at least `ago` ago.
fn ended_before(view: &SandboxView, ago: Duration) -> bool {
    let itself = matches!(
        view.end,
        Some(ProcessEnd::Exited(_) | ProcessEnd::Signalled(_) | ProcessEnd::OutOfMemory)
    );
    let ago = SignedDuration::try_from(ago);
    itself
        && view.finished_at.is_some_and(|finished| {
            ago.is_ok_and(|ago| Timestamp::now().duration_since(finished) >= ago)
        })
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

/// An attempt's timeout, its own or the run's, and how long the attempt runs. The database took its time somewhere
/// between the question and the answer, so that is known as a least and a most.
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
    fn late(self, view: &SandboxView) -> bool {
        ended_late(view, self.passed())
    }

    /// How long ago the timeout passed, at least. Not from the attempt's deadline: that is never before the question,
    /// however long the timeout has passed.
    fn passed(self) -> Duration {
        self.least.until(now()).saturating_sub(self.timeout)
    }

    /// Whether the code ended in the time between the least and the most, so that either answer may be wrong.
    fn leaves_open(self, view: &SandboxView) -> bool {
        let most = self.most.until(now()).saturating_sub(self.timeout);
        ended_late(view, most) && !ended_late(view, self.passed())
    }
}

/// Whether the code ran on past a timeout that passed `over` ago, while nobody held the attempt. An end at an unknown
/// time counts from when it was [`seen`]; how code ended that nobody knows the end of stays unknown.
fn ended_late(view: &SandboxView, over: Duration) -> bool {
    !over.is_zero()
        && view.end.is_some_and(|end| end != ProcessEnd::Unknown)
        && !ended_before(view, over)
}

/// Whether the sandbox's code ended by itself before the timeout.
fn ended_in_time(view: &SandboxView, limit: Option<Limit>) -> bool {
    ended_before(view, Duration::ZERO) && limit.is_some_and(|limit| !limit.late(view))
}

/// Whether the sandbox was stopped because it reached its longest life.
fn lived_out(view: &SandboxView) -> bool {
    view.stop == Some(StopReason::Lifetime)
}

/// Whether an attempt that timed out did so by the run's timeout. A sandbox may reach its longest life before that:
/// then the run goes on, unless its timeout has passed meanwhile. For any other end the time is not asked again, as
/// [`Limit::passed`] is only a lower bound.
fn run_over(run_first: bool, lived_out: bool, limit: Option<Limit>) -> bool {
    run_first && (!lived_out || limit.is_some_and(|limit| !limit.passed().is_zero()))
}

/// How the attempt with this limit ended, when the sandbox says it.
///
/// A stop that the task did not ask for decides before the code's own end, which may only answer the stop: code that
/// exits with 0 on the signal did not finish its work. So code that ended by itself just before such a stop counts as
/// stopped too. A sandbox whose end was seen first has no stop and keeps that end. One that the backend lost keeps it
/// as well: nothing told its code to end.
fn outcome(view: &SandboxView, limit: Option<Limit>) -> Option<End> {
    let problem = view.problem.as_ref().map(|p| p.message.as_str());
    if view.state == SandboxState::Refused {
        return Some(failed(
            SANDBOX_REFUSED,
            problem.unwrap_or("the task's sandbox may not run"),
        ));
    }
    if view.stop == Some(StopReason::Deadline) && !ended_in_time(view, limit) {
        return Some(timed_out());
    }
    let over = view.end.is_some() || view.state == SandboxState::Destroyed;
    if let Some(stopped) = view.stop.filter(|_| over).and_then(|s| stopped(s, problem)) {
        return Some(stopped);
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

/// How an attempt ended whose sandbox was stopped for this reason; `None` when the reason does not say it.
fn stopped(reason: StopReason, problem: Option<&str>) -> Option<End> {
    Some(match reason {
        StopReason::Lifetime => End::TimedOut(Failure {
            class: TASK_TIMEOUT.to_owned(),
            message: "the task's sandbox reached its longest life".to_owned(),
        }),
        StopReason::Owner | StopReason::Admin => failed(
            SANDBOX_REFUSED,
            problem.unwrap_or("the task's sandbox was stopped"),
        ),
        StopReason::Lease => failed(
            SANDBOX_LOST,
            problem.unwrap_or("the task's sandbox was stopped, as nobody kept it any more"),
        ),
        StopReason::Idle | StopReason::Deadline | StopReason::BackendLost => return None,
    })
}

#[cfg(test)]
mod tests {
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
    fn a_sandbox_that_is_still_stopping_says_nothing_yet() {
        let mut view = exited(None);
        view.state = SandboxState::Stopping;
        view.stop = Some(StopReason::Admin);
        view.end = None;
        assert!(outcome(&view, None).is_none());
        view.end = Some(ProcessEnd::Exited(0));
        assert!(matches!(outcome(&view, None), Some(End::Failed(_))));
    }

    #[test]
    fn a_sandbox_that_reached_its_longest_life_is_no_timeout_of_a_longer_run() {
        let ran = |running_for| Ran {
            running_for: seconds(running_for),
            at: now(),
        };
        let limit = |running_for| {
            Some(Limit {
                least: ran(running_for),
                most: ran(running_for),
                timeout: seconds(3600),
            })
        };
        let mut view = exited(None);
        view.stop = Some(StopReason::Lifetime);
        let Some(End::TimedOut(why)) = outcome(&view, limit(60)) else {
            unreachable!("the longest life ends a task as timed out");
        };
        assert_eq!(why.class, TASK_TIMEOUT);
        assert_eq!(why.message, "the task's sandbox reached its longest life");
        assert!(!run_over(true, lived_out(&view), limit(60)));
        // The run's timeout passed while the sandbox was being stopped.
        assert!(run_over(true, lived_out(&view), limit(3700)));
        // The task's own timeout is the shorter one.
        assert!(!run_over(false, lived_out(&view), limit(3700)));

        // A stop at the deadline is the run's, also when the least that is known does not reach it yet.
        view.stop = Some(StopReason::Deadline);
        assert!(run_over(true, lived_out(&view), limit(60)));
        assert!(!run_over(false, lived_out(&view), limit(60)));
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
