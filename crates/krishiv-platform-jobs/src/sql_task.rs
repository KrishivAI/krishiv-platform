// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The SQL task: the statements of one attempt, in order, in one engine
//! session.
//!
//! [`SqlTask::run`] takes a claim of Dispatch or a take-over of the Reaper and goes on until the attempt ended or this
//! copy must let go of it:
//! - **Ids before calls.** The session's id is in the claim, and each statement's query id is stored, under the fence,
//!   before the statement is sent. A copy that takes the attempt over follows the same query under the same id.
//! - **Where it starts.** At the first statement with no recorded outcome. The session is opened only while no statement
//!   was sent: later, a session that is not open has lost its state (`USE`, views, settings). The engine's own id of it
//!   and the member are stored before the first statement, and every later call reaches that session or none.
//! - **The lease.** It is renewed every [`Timing::renew_every`] while a call runs. Every call is made only while the last
//!   successful renewal, counted from when it was **sent**, is younger than [`Timing::lease`] on a clock that also
//!   counts suspended time. Past that, or when the fence no longer matches, the copy stops at once and cancels nothing:
//!   the work is the next holder's.
//! - **The end.** The last statement's outcome and the attempt's end are one commit. The session is closed after it; a
//!   close that is not confirmed is left to the Sweeper, and a retry waits for it.
//!
//! **A statement is sent once.** Its stored id is the mark that it may have been sent: whoever finds the mark, and this copy
//! after a call with no answer, only follows the query.
//!
//! **A session that is not open** ends the attempt with [`SESSION_LOST`]: `lost`, which is repeated for free, only when no
//! statement was sent. A sent statement whose end is not known ends it `failed` ([`OUTCOME_UNKNOWN`]), and no retry of
//! the task follows: the statement may have taken effect, or may still do so.

use std::collections::BTreeMap;
use std::fmt;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use krishiv_platform_api::task_session::{
    EngineAnswer, OpenAnswer, TaskSession, TaskSessions, TaskStatement,
};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::{JobId, PlatformId, RunId};
use rustix::time::{ClockId, clock_gettime};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

use crate::dispatch::Claim;
use crate::executor::{Ended, Executor, Lease, Started, Statement};
use crate::loops::{RunnerFuture, TaskRunner};
use crate::model::TaskKind;
use crate::outcome::{End, Failure};
use crate::reaper::Work;
use crate::scheduler::{Holder, LEASE, RENEW_EVERY};

/// The engine no longer has the attempt's session.
pub const SESSION_LOST: &str = "KRISHIV_JOB_SESSION_LOST";
/// A statement was sent and may or may not have taken effect.
pub const OUTCOME_UNKNOWN: &str = "KRISHIV_JOB_STATEMENT_OUTCOME_UNKNOWN";
/// The task's timeout passed.
pub const TASK_TIMEOUT: &str = "KRISHIV_JOB_TASK_TIMEOUT";
/// An attempt's timeout when its task names none.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(3600);

/// How often and how long an attempt is held.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// How long the attempt is this copy's after a renewal; a value over [`LEASE`], what a renewal writes, counts as it.
    pub lease: Duration,
    /// The time between two renewals.
    pub renew_every: Duration,
    /// The wait before a call that got no answer is made again.
    pub retry: Duration,
    /// How long the closing calls after the end may take.
    pub close: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            lease: LEASE.unsigned_abs(),
            renew_every: RENEW_EVERY.unsigned_abs(),
            retry: Duration::from_secs(1),
            close: Duration::from_secs(30),
        }
    }
}

/// Why [`SqlTask::run`] returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Left {
    /// This copy wrote the attempt's end.
    Ended,
    /// The attempt ended before, or another copy holds it.
    TakenOver,
    /// The lease could not be renewed in time; the attempt is left to the copy that takes it over.
    NotRenewed,
}

/// Runs the SQL attempts of one copy.
#[derive(Debug, Clone, Copy)]
pub struct SqlTask<'a> {
    /// The copy's fenced writes.
    pub executor: Executor<'a>,
    /// The engines.
    pub sessions: &'a dyn TaskSessions,
    /// The lease's times.
    pub timing: Timing,
}

/// Why the attempt goes no further here.
#[derive(Debug)]
enum Stop {
    /// It is over, with the outcome of its last statement when it has one.
    End(End, Option<Statement>),
    Left(Left),
}

impl From<End> for Stop {
    fn from(end: End) -> Self {
        Self::End(end, None)
    }
}

/// The time since boot, suspended time included: a paused machine does not stop it.
pub(crate) fn now() -> Duration {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let clock = ClockId::Boottime;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let clock = ClockId::Monotonic;
    Duration::try_from(clock_gettime(clock)).unwrap_or_default()
}

impl SqlTask<'_> {
    /// Runs the attempt of `claim` from its first statement with no recorded outcome.
    pub async fn run(&self, claim: &Claim) -> Left {
        let mut attempt = Attempt {
            task: self,
            claim,
            renewed: now(),
            deadline: None,
            session: None,
            in_flight: None,
        };
        match attempt.statements().await {
            Stop::End(end, statement) => attempt.end(&end, statement.as_ref()).await,
            Stop::Left(left) => left,
        }
    }
}

/// Runs the SQL attempts the loops hand to one copy.
#[derive(Clone)]
pub struct SqlRunner {
    /// The store.
    pub store: Store,
    /// The copy of the loops it runs for ([`crate::loops::Loops::copy`]).
    pub copy: Uuid,
    /// The engines.
    pub sessions: Arc<dyn TaskSessions>,
    /// The lease's times.
    pub timing: Timing,
    /// Counts the runs that end and the leases this copy loses.
    pub metrics: Arc<Metrics>,
}

impl fmt::Debug for SqlRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqlRunner")
            .field("copy", &self.copy)
            .field("timing", &self.timing)
            .finish_non_exhaustive()
    }
}

impl SqlRunner {
    fn executor(&self) -> Executor<'_> {
        Executor {
            store: &self.store,
            copy: self.copy,
            metrics: &self.metrics,
        }
    }
}

impl TaskRunner for SqlRunner {
    fn kind(&self) -> TaskKind {
        TaskKind::Sql
    }

    fn run<'a>(&'a self, claim: &'a Claim) -> RunnerFuture<'a, ()> {
        Box::pin(async move {
            let task = SqlTask {
                executor: self.executor(),
                sessions: &*self.sessions,
                timing: self.timing,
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
        budget: Duration,
    ) -> RunnerFuture<'a, bool> {
        Box::pin(async move {
            let Some(session_id) = work.open_session else {
                return true;
            };
            let Some(compute_id) = work.compute_id else {
                return false;
            };
            let began = Instant::now();
            let run_as = self.executor().run_as(holder, work.attempt.run_id).await;
            let Ok(Some(run_as)) = run_as else {
                return false;
            };
            let session = TaskSession {
                org_id: holder.org_id,
                workspace_id: holder.workspace_id,
                compute_id,
                session_id,
                engine: work.engine.clone(),
                run_as,
                // Tags are for statements, and none is sent.
                tags: BTreeMap::new(),
            };
            // Only the query started last can still run: the statements go one after the other.
            if let Some(query) = work.query_ids.last() {
                // Half of what is left after the lookup, so that a cancel with no answer still leaves `close` its turn.
                let left = budget.saturating_sub(began.elapsed()) / 2;
                let _ = timeout(left, self.sessions.cancel(&session, query)).await;
            }
            self.sessions.close(&session).await
        })
    }
}

/// One attempt while this copy drives it.
struct Attempt<'a> {
    task: &'a SqlTask<'a>,
    claim: &'a Claim,
    /// When the last successful renewal was sent.
    renewed: Duration,
    /// When the task's timeout passes.
    deadline: Option<Duration>,
    session: Option<TaskSession>,
    /// The query that may run in the engine.
    in_flight: Option<String>,
}

impl Attempt<'_> {
    /// The statements, until something stops them: after the last one, the attempt's success.
    async fn statements(&mut self) -> Stop {
        match self.try_statements().await {
            Ok(never) => match never {},
            Err(stop) => stop,
        }
    }

    async fn try_statements(&mut self) -> Result<std::convert::Infallible, Stop> {
        let executor = self.task.executor;
        let claim = self.claim;
        // `asked` is on the clock `deadline` is on, read in the call just before `running_for` is, so a retried call
        // does not count its wait twice and the deadline is never later than the timeout.
        let started = self.stored(|| executor.started(claim)).await?;
        let asked = started.asked;
        // Known before the fence is asked: an earlier holder may have left both in the engine, and a cancel stops them.
        self.session = claim
            .engine_session_id
            .map(|id| session(claim, id, &started));
        self.in_flight = started.query_ids.get(started.ended).cloned();
        self.hold(None).await?;
        if started.deleted {
            return Err(End::Cancelled.into());
        }
        let left = started
            .timeout
            .unwrap_or(DEFAULT_TIMEOUT)
            .saturating_sub(started.running_for);
        self.deadline = Some(asked + left);
        let sent = started.query_ids.len();
        let Some(mut session) = self.session.clone() else {
            return Err(lost(sent, started.ended).into());
        };
        let sessions = self.task.sessions;
        // Once a statement was sent the session is never opened again: a new one under the same id would be empty.
        if started.query_ids.is_empty() {
            let opened = self
                .engine(
                    || sessions.open(&session),
                    |a| matches!(a, OpenAnswer::NoAnswer),
                )
                .await?;
            let engine = match opened {
                OpenAnswer::Open(engine) => engine,
                OpenAnswer::Failed { class, message } => {
                    return Err(End::Failed(Failure { class, message }).into());
                }
                OpenAnswer::Gone | OpenAnswer::NoAnswer => return Err(lost(0, 0).into()),
            };
            if self.stored(|| executor.opened(claim, &engine)).await? == Ended::TakenOver {
                return Err(Stop::Left(Left::TakenOver));
            }
            session.engine = Some(engine);
            self.session = Some(session.clone());
        }
        for (index, sql) in started.statements.iter().enumerate().skip(started.ended) {
            // A statement this copy finds stored may have been sent: it is followed, never sent again.
            let sent = AtomicBool::new(started.query_ids.get(index).is_some());
            let query_id = started
                .query_ids
                .get(index)
                .cloned()
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let statement = Statement {
                index,
                query_id,
                error_class: None,
            };
            self.hold(Some(&statement)).await?;
            self.in_flight = Some(statement.query_id.clone());
            let answer = self
                .engine(
                    || {
                        let text = TaskStatement {
                            query_id: &statement.query_id,
                            sql,
                            parameters: &started.parameters,
                            follow: sent.swap(true, Ordering::Relaxed),
                        };
                        sessions.run(&session, text)
                    },
                    |a| matches!(a, EngineAnswer::NoAnswer),
                )
                .await?;
            self.in_flight = None;
            match answer {
                EngineAnswer::Done => {}
                EngineAnswer::Failed { class, message } => {
                    let failed = Statement {
                        error_class: Some(class.clone()),
                        ..statement
                    };
                    let end = End::Failed(Failure { class, message });
                    return Err(Stop::End(end, Some(failed)));
                }
                EngineAnswer::OutcomeUnknown { reason } => {
                    let end = End::Failed(Failure {
                        class: OUTCOME_UNKNOWN.to_owned(),
                        message: reason.unwrap_or_else(|| {
                            "the engine cannot tell how the statement ended".to_owned()
                        }),
                    });
                    return Err(end.into());
                }
                EngineAnswer::SessionNotOpen | EngineAnswer::NoAnswer => {
                    return Err(lost(index + 1, index).into());
                }
            }
            if index + 1 == started.statements.len() {
                return Err(Stop::End(End::Succeeded, Some(statement)));
            }
            match self
                .stored(|| executor.statement_ended(claim, &statement))
                .await?
            {
                Ended::Written => {}
                Ended::TakenOver => return Err(Stop::Left(Left::TakenOver)),
            }
        }
        Err(End::Succeeded.into())
    }

    /// How much of the lease is left; `NotRenewed` when nothing is.
    fn lease_left(&self) -> Result<Duration, Stop> {
        (self.renewed + self.task.timing.lease.min(LEASE.unsigned_abs()))
            .checked_sub(now())
            .filter(|left| !left.is_zero())
            .ok_or(Stop::Left(Left::NotRenewed))
    }

    /// A read or write of the store, repeated after an error, for no longer than the lease.
    async fn stored<T, F>(&self, call: impl Fn() -> F) -> Result<T, Stop>
    where
        F: Future<Output = Result<T, StoreError>>,
    {
        loop {
            match timeout(self.lease_left()?, call()).await {
                Ok(Ok(answer)) => return Ok(answer),
                Ok(Err(_)) => sleep(self.task.timing.retry.min(self.lease_left()?)).await,
                Err(_) => return Err(Stop::Left(Left::NotRenewed)),
            }
        }
    }

    /// Renews the lease; with `statement`, in the same write, stores that it starts.
    async fn hold(&mut self, statement: Option<&Statement>) -> Result<(), Stop> {
        let (executor, claim) = (self.task.executor, self.claim);
        let (sent, lease) = self
            .stored(|| async {
                let sent = now();
                Ok((sent, executor.hold(claim, statement).await?))
            })
            .await?;
        match lease {
            Lease::Held => {
                self.renewed = sent;
                Ok(())
            }
            Lease::CancelRequested => {
                self.renewed = sent;
                Err(End::Cancelled.into())
            }
            Lease::TakenOver => Err(Stop::Left(Left::TakenOver)),
        }
    }

    /// An engine call, made again while `silent` says that it got no answer.
    async fn engine<T, F>(
        &mut self,
        call: impl Fn() -> F,
        silent: impl Fn(&T) -> bool,
    ) -> Result<T, Stop>
    where
        F: Future<Output = T>,
    {
        loop {
            let answer = self.renewing(call()).await?;
            if !silent(&answer) {
                return Ok(answer);
            }
            self.renewing(sleep(self.task.timing.retry)).await?;
        }
    }

    /// `work` to its end, the lease renewed meanwhile. The timer is asked before the work each time, so a copy that was
    /// suspended renews before the work goes on.
    async fn renewing<T>(&mut self, work: impl Future<Output = T>) -> Result<T, Stop> {
        let mut work = pin!(work);
        loop {
            self.lease_left()?;
            let now = now();
            if self.deadline.is_some_and(|deadline| deadline <= now) {
                return Err(End::TimedOut(Failure {
                    class: TASK_TIMEOUT.to_owned(),
                    message: "the task ran longer than its timeout".to_owned(),
                })
                .into());
            }
            let renewal = self.renewed + self.task.timing.renew_every;
            let next = self.deadline.map_or(renewal, |d| d.min(renewal));
            tokio::select! {
                biased;
                () = sleep(next.saturating_sub(now)) => {}
                answer = &mut work => return Ok(answer),
            }
            if renewal <= self::now() {
                self.hold(None).await?;
            }
        }
    }

    /// Writes the attempt's end, then stops what it left in the engine.
    async fn end(&self, end: &End, statement: Option<&Statement>) -> Left {
        let (executor, claim) = (self.task.executor, self.claim);
        match self.stored(|| executor.finish(claim, end, statement)).await {
            Ok(Ended::Written) => {}
            // Also when an earlier try committed and its answer was lost: the run's end is then not counted, and the
            // session's close is the Sweeper's.
            Ok(Ended::TakenOver) => return Left::TakenOver,
            Err(_) => return Left::NotRenewed,
        }
        if let Some(statement) = statement {
            // What fails here is the Sweeper's: it ends the row from the statement's record.
            let _ = timeout(self.task.timing.close, executor.refused(claim, statement)).await;
        }
        if let Some(session) = &self.session {
            // What fails or takes too long here is the Sweeper's to repeat: the session's close is still owed.
            let _ = timeout(self.task.timing.close, self.close(session)).await;
        }
        Left::Ended
    }

    async fn close(&self, session: &TaskSession) -> Result<(), StoreError> {
        if let Some(query) = &self.in_flight {
            let limit = self.task.timing.close / 2;
            let _ = timeout(limit, self.task.sessions.cancel(session, query)).await;
        }
        if self.task.sessions.close(session).await {
            self.task.executor.session_closed(self.claim).await?;
        }
        Ok(())
    }
}

fn session(claim: &Claim, session_id: Uuid, started: &Started) -> TaskSession {
    let key = &claim.attempt;
    TaskSession {
        org_id: claim.holder.org_id,
        workspace_id: claim.holder.workspace_id,
        compute_id: claim.compute_id,
        session_id,
        engine: started.engine.clone(),
        run_as: started.run_as,
        tags: BTreeMap::from([
            ("job_id", JobId::from_uuid(started.job_id).to_string()),
            ("job_run_id", RunId::from_uuid(key.run_id).to_string()),
            ("task_key", key.task_key.clone()),
            ("task_repair_pass", key.repair_pass.to_string()),
            ("task_attempt", key.attempt.to_string()),
        ]),
    }
}

/// The end of an attempt whose session is not open, after `sent` statements, `ended` of them with a recorded outcome. Only
/// with none sent is it [`End::Lost`], which is repeated for free.
fn lost(sent: usize, ended: usize) -> End {
    let class = SESSION_LOST.to_owned();
    if sent == 0 {
        End::Lost(Failure {
            class,
            message: "the engine no longer has the task's session".to_owned(),
        })
    } else {
        End::Failed(Failure {
            class,
            message: if ended == 0 {
                "the engine no longer has the task's session".to_owned()
            } else {
                format!(
                    "the engine no longer has the task's session; statements 1 to {ended} had finished"
                )
            },
        })
    }
}
