// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The lease of one attempt while a runner drives it: the renewals, the store calls bounded by the lease and the
//! task's timeout. Every runner holds its attempt through this.

use std::pin::pin;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::StoreError;
use rustix::time::{ClockId, clock_gettime};
use tokio::time::{sleep, timeout};

use crate::dispatch::Claim;
use crate::executor::{Executor, Lease, Statement};
use crate::outcome::{End, Failure};
use crate::scheduler::LEASE;
use crate::sql_task::{Left, TASK_TIMEOUT, Timing};

/// Why the attempt goes no further here.
#[derive(Debug)]
pub(crate) enum Stop {
    /// It is over, with the outcome of its last statement when it has one.
    End(End, Option<Statement>),
    Left(Left),
}

impl From<End> for Stop {
    fn from(end: End) -> Self {
        Self::End(end, None)
    }
}

/// How long before the lease's end new work must be written down. It covers the commit, and the difference between this
/// machine's clock and the database's: once the lease has ended, what is not there does not come any more.
const STARTED_BY: SignedDuration = SignedDuration::from_secs(10);

/// The time since boot, suspended time included: a paused machine does not stop it.
pub(crate) fn now() -> Duration {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let clock = ClockId::Boottime;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let clock = ClockId::Monotonic;
    Duration::try_from(clock_gettime(clock)).unwrap_or_default()
}

/// An attempt's lease, as this copy holds it.
pub(crate) struct Held<'a> {
    executor: Executor<'a>,
    claim: &'a Claim,
    timing: Timing,
    /// When the last successful renewal was sent.
    renewed: Duration,
    /// When the task's timeout passes.
    pub(crate) deadline: Option<Duration>,
}

impl<'a> Held<'a> {
    /// The lease of a claim just taken.
    pub(crate) fn new(executor: Executor<'a>, claim: &'a Claim, timing: Timing) -> Self {
        Self {
            executor,
            claim,
            timing,
            renewed: now(),
            deadline: None,
        }
    }

    /// How much of the lease is left; `NotRenewed` when nothing is.
    fn lease_left(&self) -> Result<Duration, Stop> {
        (self.renewed + self.timing.lease.min(LEASE.unsigned_abs()))
            .checked_sub(now())
            .filter(|left| !left.is_zero())
            .ok_or(Stop::Left(Left::NotRenewed))
    }

    /// Until when work may be started under the lease as it is now: [`STARTED_BY`] before its end.
    pub(crate) fn starts_until(&self) -> Result<Timestamp, Stop> {
        let end = Timestamp::now().checked_add(self.lease_left()?);
        Ok(end
            .and_then(|end| end.checked_sub(STARTED_BY))
            .unwrap_or(Timestamp::MIN))
    }

    /// A read or write of the store, repeated after an error, for no longer than the lease.
    pub(crate) async fn stored<T, F>(&self, call: impl Fn() -> F) -> Result<T, Stop>
    where
        F: Future<Output = Result<T, StoreError>>,
    {
        loop {
            match timeout(self.lease_left()?, call()).await {
                Ok(Ok(answer)) => return Ok(answer),
                Ok(Err(_)) => sleep(self.timing.retry.min(self.lease_left()?)).await,
                Err(_) => return Err(Stop::Left(Left::NotRenewed)),
            }
        }
    }

    /// Renews the lease; with `statement`, in the same write, stores that it starts.
    pub(crate) async fn hold(&mut self, statement: Option<&Statement>) -> Result<(), Stop> {
        let (executor, claim) = (self.executor, self.claim);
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

    /// `work` to its end, the lease renewed meanwhile. The timer is asked before the work each time, so a copy that was
    /// suspended renews before the work goes on.
    pub(crate) async fn renewing<T>(&mut self, work: impl Future<Output = T>) -> Result<T, Stop> {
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
            let renewal = self.renewed + self.timing.renew_every;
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

    /// Like [`Self::renewing`] for a run that is being cancelled already: a cancel mark does not cut `work` short. The
    /// attempt must have no deadline any more.
    pub(crate) async fn renewing_through_cancel<T>(
        &mut self,
        work: impl Future<Output = T>,
    ) -> Result<T, Left> {
        let mut work = pin!(work);
        loop {
            match self.renewing(work.as_mut()).await {
                Ok(answer) => return Ok(answer),
                Err(Stop::Left(left)) => return Err(left),
                // The renewal that found the mark counts, so the next one is a whole interval away.
                Err(Stop::End(..)) => {}
            }
        }
    }
}
