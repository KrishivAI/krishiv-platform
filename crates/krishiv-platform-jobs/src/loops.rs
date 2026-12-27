// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The loops of one copy: what calls the passes of [`crate::trigger`],
//! [`crate::dispatch`] and [`crate::reaper`], and runs what they hand to this copy.
//!
//! [`Loops::serve`] runs three tasks until it is told to stop:
//! - **Trigger**, every [`Periods::trigger`], and when an event was stamped (slowed to the tick when wakes fire
//!   nothing).
//! - **Dispatch and the Reaper**, every [`Periods::dispatch`] (and at once when a run became ready) and every
//!   [`Periods::reaper`]. They are one task because both fill the same executor slots: one after the other, neither
//!   counts a slot the other is about to use.
//! - **The Sweeper**, every [`Periods::sweeper`]: the runs past their timeout, then the live queries that are over, then
//!   the session closes still owed. A compute that does not answer holds up its own closes only, and a pass starts no
//!   close once it took a whole period: what is left waits for the next pass, so the timeouts are late by one close
//!   ([`CLOSE`] and its record) at most.
//!
//! Every attempt this copy holds runs in its own task, with the [`TaskRunner`] of its kind. An attempt of a kind with no
//! runner is never claimed here.
//!
//! **The stop.** The pass that runs is finished (the Sweeper's closes are dropped: they can be repeated), the attempts
//! are dropped where they are, and their leases are given back, so another copy goes on at its next Reaper pass and does
//! not wait for the lease to lapse. Nothing is stopped in an engine: the next holder follows the same work.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_api::placement::ComputePlacement;
use krishiv_platform_api::volumes::{NoVolumes, VolumeReader};
use krishiv_platform_store::listen::Wakes;
use krishiv_platform_store::outbox::STAMPED;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::ApiError;
use tokio::sync::watch;
use tokio::task::{Id, JoinError, JoinSet};
use tokio::time::{Instant, Interval, MissedTickBehavior, interval, sleep, timeout};
use uuid::Uuid;

use crate::dispatch::{Claim, Dispatch, EXECUTOR_SLOTS, WORKSPACE_RUNNING};
use crate::executor::Executor;
use crate::metrics::waiting;
use crate::model::TaskKind;
use crate::reaper::{Confirm, Confirmed, Reaper, Taken, Work};
use crate::scheduler::{AttemptKey, Holder, RENEW_EVERY, RUN_READY, database_now};
use crate::sweeper::{CLOSE, CLOSING, Owed, Sweeper};
use crate::{dispatch, feed, reaper, sweeper, trigger};

/// The least time between two passes of the Trigger loop.
const WAKE_GAP: Duration = Duration::from_millis(100);

/// When the Trigger loop passes: at its tick, the guarantee, and at a wake, the gap after the last pass at the earliest.
///
/// Every stamped event of the install wakes the loop, and a pass searches the whole install. So while wakes come without
/// a pause and the passes are of no use, the gap doubles from [`WAKE_GAP`] up to the tick. It is short again after a
/// pass that was of use, and after a quiet moment: a tick that found no wake, or a wake that came no sooner than the gap
/// after the rest. A wake during a pass or a rest is one without a pause.
#[derive(Debug)]
struct Pace {
    tick: Interval,
    longest: Duration,
    gap: Duration,
    /// Whether the last wait was a quiet moment.
    quiet: bool,
}

impl Pace {
    fn new(period: Duration) -> Self {
        let mut tick = interval(period);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Self {
            tick,
            longest: period.max(WAKE_GAP),
            gap: WAKE_GAP,
            quiet: true,
        }
    }

    /// Waits until the next pass is due. A `wake` goes before the tick: after a long rest both are ready, and only a tick
    /// with no wake beside it is a quiet moment.
    async fn wait(&mut self, wake: impl Future<Output = ()>) {
        let start = Instant::now();
        self.quiet = tokio::select! {
            biased;
            () = wake => start.elapsed() >= self.gap,
            _ = self.tick.tick() => true,
        };
    }

    /// Rests after a pass, which was of use or not ([`of_use`]).
    async fn rest(&mut self, of_use: bool) {
        self.gap = if of_use || self.quiet {
            WAKE_GAP
        } else {
            (self.gap * 2).min(self.longest)
        };
        sleep(self.gap).await;
    }
}

/// Whether a pass was worth its search: it fired, and nothing failed. A trigger that fails at every pass therefore slows
/// the wakes of a busy install down to the tick, for every organization: its repeats must not cost a pass every
/// [`WAKE_GAP`].
fn of_use(pass: &Result<trigger::Pass, StoreError>) -> bool {
    pass.as_ref()
        .is_ok_and(|p| !p.fired.is_empty() && p.failed.is_empty())
}

/// How long the record of a closed session may take; past it the close is made again by a later pass.
const RECORD: Duration = Duration::from_secs(5);

/// The future a [`TaskRunner`] call answers with.
pub type RunnerFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Runs the attempts of one task kind.
pub trait TaskRunner: Send + Sync + 'static {
    /// The kind.
    fn kind(&self) -> TaskKind;

    /// Runs the attempt of `claim`, new or taken over, until it ended or this copy must let go of it. The runner renews
    /// the lease and writes the end. The future may be dropped at any point: the next holder goes on.
    fn run<'a>(&'a self, claim: &'a Claim) -> RunnerFuture<'a, ()>;

    /// Stops the `work` an ended attempt of `holder` left; `true` once all of it is confirmed gone. It is called again
    /// until then, also by several copies at once. `budget` is how long the caller waits: an answer that takes longer
    /// counts as `false`, so a step that may hang gets only a part of it.
    fn stop<'a>(
        &'a self,
        holder: &'a Holder,
        work: &'a Work,
        budget: Duration,
    ) -> RunnerFuture<'a, bool>;
}

/// How often the loops run.
#[derive(Debug, Clone, Copy)]
pub struct Periods {
    /// Trigger's, when no event wakes it.
    pub trigger: Duration,
    /// Dispatch's, when nothing wakes it.
    pub dispatch: Duration,
    /// The Reaper's, and the wait before work that is not gone is asked for again.
    pub reaper: Duration,
    /// The Sweeper's.
    pub sweeper: Duration,
}

impl Default for Periods {
    fn default() -> Self {
        Self {
            trigger: Duration::from_secs(1),
            dispatch: Duration::from_secs(1),
            reaper: Duration::from_secs(5),
            sweeper: Duration::from_secs(60),
        }
    }
}

/// What the loops tell their caller, for its log and its metrics.
#[derive(Debug)]
pub enum Report<'a> {
    /// A Trigger pass.
    Trigger(&'a Result<trigger::Pass, StoreError>),
    /// A Dispatch pass.
    Dispatch(&'a dispatch::Pass),
    /// A Reaper pass.
    Reaper(&'a reaper::Pass),
    /// The confirmation of a retry was not written; it is tried again.
    Confirm(&'a AttemptKey, &'a StoreError),
    /// The task of an attempt panicked; the attempt's lease lapses and it is taken over.
    Panicked(&'a AttemptKey, &'a JoinError),
    /// The Sweeper's pass over the runs past their timeout.
    Sweeper(&'a sweeper::Pass),
    /// The Sweeper's pass over the failing schedules.
    Paused(&'a sweeper::Pauses),
    /// The Sweeper's pass over the job computes.
    Released(&'a sweeper::Releases),
    /// The Sweeper's pass over the queries no engine event told of.
    Queries(&'a sweeper::Queries),
    /// The closes still owed were not read; the next pass reads them again.
    Owed(&'a StoreError),
    /// A confirmed close was not recorded; the next pass closes the session again.
    Closed(&'a AttemptKey, &'a StoreError),
    /// The task that closed one compute's sessions panicked; the next pass goes on.
    ClosePanicked(&'a JoinError),
    /// The waiting runs were not counted; the metric keeps its last numbers.
    Waiting(&'a StoreError),
    /// The event triggers' lag was not read; the metric keeps its last number.
    Lag(&'a StoreError),
    /// The backfills' pass failed.
    Backfill(&'a ApiError),
    /// A lease was not given back at the stop; it lapses.
    GiveBack(&'a AttemptKey, &'a StoreError),
}

/// What [`Loops::serve`] calls with every [`Report`].
pub type Observe = Arc<dyn Fn(Report<'_>) + Send + Sync>;

/// One copy's loops.
#[derive(Clone)]
pub struct Loops {
    /// The store.
    pub store: Store,
    /// This copy, the `lease_owner` of what it holds. A new one per process.
    pub copy: Uuid,
    /// Chooses each run's compute.
    pub placement: Arc<dyn ComputePlacement>,
    /// Answers who may read a volume, for `file_arrived` triggers; [`Loops::new`] sets one that lets nobody.
    pub volumes: Arc<dyn VolumeReader>,
    /// The runners, one per kind this copy executes.
    pub runners: Vec<Arc<dyn TaskRunner>>,
    /// Most attempts this copy holds at once.
    pub slots: usize,
    /// Most attempts of one workspace that run at once.
    pub workspace_running: i64,
    /// How often the loops run.
    pub periods: Periods,
    /// Told what happens.
    pub observe: Observe,
    /// Counts what happens.
    pub metrics: Arc<Metrics>,
}

impl fmt::Debug for Loops {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Loops")
            .field("copy", &self.copy)
            .field("kinds", &self.kinds())
            .field("slots", &self.slots)
            .finish_non_exhaustive()
    }
}

/// An attempt this copy holds, as its fence names it.
#[derive(Debug, Clone)]
struct Held {
    holder: Holder,
    attempt: AttemptKey,
    lease_epoch: i64,
}

/// The tasks of the attempts this copy holds.
#[derive(Debug, Default)]
struct Running {
    tasks: JoinSet<()>,
    held: HashMap<Id, Held>,
    /// The tasks that only wait for another run; they take no slot, or a chain of them would starve its own runs.
    watching: HashSet<Id>,
}

impl Running {
    fn spawn(&mut self, held: Held, work: impl Future<Output = ()> + Send + 'static) -> Id {
        let id = self.tasks.spawn(work).id();
        self.held.insert(id, held);
        id
    }

    /// Frees the slot of a task that ended.
    fn ended(&mut self, ended: Result<(Id, ()), JoinError>, observe: &Observe) {
        let (id, panic) = match ended {
            Ok((id, ())) => (id, None),
            Err(e) => (e.id(), Some(e)),
        };
        self.watching.remove(&id);
        let held = self.held.remove(&id);
        if let (Some(held), Some(e)) = (held, panic) {
            observe(Report::Panicked(&held.attempt, &e));
        }
    }

    /// Stops the tasks; `held` keeps the attempts of those it stopped. One that ended or panicked before that is told of
    /// as in the loop, and its attempt is not held any more.
    async fn stop(&mut self, observe: &Observe) {
        self.tasks.abort_all();
        while let Some(ended) = self.tasks.join_next_with_id().await {
            if !ended.as_ref().is_err_and(JoinError::is_cancelled) {
                self.ended(ended, observe);
            }
        }
    }
}

impl Loops {
    /// The loops with the default bounds and periods, for the copy `copy`: the one id the runners are given too
    /// ([`crate::sql_task::SqlRunner::copy`]), so that the Reaper's claims and the runners' writes are one copy's.
    #[must_use]
    pub fn new(
        copy: Uuid,
        store: Store,
        placement: Arc<dyn ComputePlacement>,
        runners: Vec<Arc<dyn TaskRunner>>,
        observe: Observe,
        metrics: Arc<Metrics>,
    ) -> Self {
        Self {
            store,
            copy,
            placement,
            volumes: Arc::new(NoVolumes),
            runners,
            slots: EXECUTOR_SLOTS,
            workspace_running: WORKSPACE_RUNNING,
            periods: Periods::default(),
            observe,
            metrics,
        }
    }

    fn kinds(&self) -> Vec<TaskKind> {
        self.runners.iter().map(|r| r.kind()).collect()
    }

    /// Runs the loops until `stop` resolves, then gives the leases of this copy back.
    pub async fn serve(self, stop: impl Future<Output = ()> + Send) {
        let (stopping, stopped) = watch::channel(false);
        let wait = |mut rx: watch::Receiver<bool>| async move {
            // An error means the sender is gone, which also means stop.
            let _ = rx.wait_for(|stop| *stop).await;
        };
        let signal = async {
            stop.await;
            let _ = stopping.send(true);
        };
        tokio::join!(
            signal,
            self.trigger(wait(stopped.clone())),
            self.attempts(wait(stopped.clone())),
            self.sweeps(wait(stopped.clone()))
        );
    }

    async fn trigger(&self, stop: impl Future<Output = ()>) {
        let mut stop = std::pin::pin!(stop);
        // Not a notification of the run's end: an event is read by its position, which the relay gives it later.
        let wakes = Wakes::start(&self.store, STAMPED, self.periods.trigger).await;
        let mut pace = Pace::new(self.periods.trigger);
        loop {
            tokio::select! {
                biased;
                () = &mut stop => return,
                () = pace.wait(wakes.notified()) => {}
            }
            let pass = match database_now(&self.store).await {
                Ok(now) => {
                    trigger::pass_with(&self.store, &self.metrics, self.volumes.as_ref(), now).await
                }
                Err(error) => Err(error),
            };
            (self.observe)(Report::Trigger(&pass));
            if let Err(e) = crate::backfill::pass(&self.store).await {
                (self.observe)(Report::Backfill(&e));
            }
            tokio::select! {
                biased;
                () = &mut stop => return,
                () = pace.rest(of_use(&pass)) => {}
            }
        }
    }

    /// Dispatch, the Reaper and what they hand to this copy.
    async fn attempts(&self, stop: impl Future<Output = ()>) {
        let mut stop = std::pin::pin!(stop);
        let kinds = self.kinds();
        let dispatch = Dispatch {
            store: &self.store,
            copy: self.copy,
            kinds: &kinds,
            placement: &*self.placement,
            workspace_running: self.workspace_running,
            metrics: &self.metrics,
        };
        let reaper = Reaper {
            store: &self.store,
            copy: self.copy,
            kinds: &kinds,
            metrics: &self.metrics,
        };
        let wakes = Wakes::start(&self.store, RUN_READY, self.periods.dispatch).await;
        let mut dispatching = interval(self.periods.dispatch);
        dispatching.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut reaping = interval(self.periods.reaper);
        reaping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut running = Running::default();
        // Whose tick is polled first when both are due: the other kind of pass than the last one. A pass slower than its
        // period leaves its next tick ready at once, and polled first every time it would keep the other pass out.
        let mut reaper_first = false;
        loop {
            // Stop and the ended tasks come first, whichever pass is.
            let reap = if reaper_first {
                tokio::select! {
                    biased;
                    () = &mut stop => break,
                    Some(ended) = running.tasks.join_next_with_id() => {
                        running.ended(ended, &self.observe);
                        continue;
                    }
                    _ = reaping.tick() => true,
                    _ = dispatching.tick() => false,
                    () = wakes.notified() => false,
                }
            } else {
                tokio::select! {
                    biased;
                    () = &mut stop => break,
                    Some(ended) = running.tasks.join_next_with_id() => {
                        running.ended(ended, &self.observe);
                        continue;
                    }
                    _ = dispatching.tick() => false,
                    () = wakes.notified() => false,
                    _ = reaping.tick() => true,
                }
            };
            reaper_first = !reap;
            let free = self
                .slots
                .saturating_sub(running.tasks.len() - running.watching.len());
            if reap {
                let pass = reaper.pass(free).await;
                (self.observe)(Report::Reaper(&pass));
                for taken in pass.taken {
                    match taken {
                        Taken::Watch { claim, .. } => self.run(&mut running, claim),
                        Taken::Confirm(confirm) => self.confirm(&mut running, confirm),
                    }
                }
                // After the tasks above, which renew their leases: a slow count cannot let one lapse.
                match waiting(&self.store).await {
                    Ok(by_reason) => self.metrics.job_runs_waiting(by_reason),
                    Err(e) => (self.observe)(Report::Waiting(&e)),
                }
                match feed::lag(&self.store).await {
                    Ok(behind) => self.metrics.job_trigger_lag(behind),
                    Err(e) => (self.observe)(Report::Lag(&e)),
                }
            } else {
                let pass = match database_now(&self.store).await {
                    Ok(now) => dispatch.pass(now, free).await,
                    Err(error) => dispatch::Pass {
                        search_failed: Some(error),
                        ..dispatch::Pass::default()
                    },
                };
                (self.observe)(Report::Dispatch(&pass));
                for claim in pass.claimed {
                    self.run(&mut running, claim);
                }
            }
        }
        self.give_back(running).await;
    }

    /// The runner of `kind`. The passes answer only kinds that have one.
    fn runner(&self, kind: TaskKind) -> Option<Arc<dyn TaskRunner>> {
        self.runners.iter().find(|r| r.kind() == kind).cloned()
    }

    fn run(&self, running: &mut Running, claim: Claim) {
        let Some(runner) = self.runner(claim.kind) else {
            return;
        };
        let held = Held {
            holder: claim.holder,
            attempt: claim.attempt.clone(),
            lease_epoch: claim.lease_epoch,
        };
        let watches = claim.kind == TaskKind::RunJob;
        let id = running.spawn(held, async move { runner.run(&claim).await });
        if watches {
            running.watching.insert(id);
        }
    }

    /// Stops what an earlier attempt left, again and again until it is gone, then hands its retry to Dispatch.
    fn confirm(&self, running: &mut Running, confirm: Confirm) {
        let Some(runner) = self.runner(confirm.kind) else {
            return;
        };
        let held = Held {
            holder: confirm.holder,
            attempt: confirm.retry.clone(),
            lease_epoch: confirm.lease_epoch,
        };
        let copy = self.clone();
        running.spawn(held, async move {
            let kinds = [confirm.kind];
            let reaper = Reaper {
                store: &copy.store,
                copy: copy.copy,
                kinds: &kinds,
                metrics: &copy.metrics,
            };
            let mut gone = false;
            loop {
                gone = gone
                    || timeout(
                        RENEW_EVERY.unsigned_abs(),
                        runner.stop(&confirm.holder, &confirm.work, RENEW_EVERY.unsigned_abs()),
                    )
                    .await
                    .unwrap_or(false);
                match reaper.confirm(&confirm, gone).await {
                    Ok(Confirmed::Waiting) => {}
                    Ok(Confirmed::Ready | Confirmed::Cancelled | Confirmed::TakenOver) => return,
                    Err(e) => (copy.observe)(Report::Confirm(&confirm.retry, &e)),
                }
                sleep(copy.periods.reaper).await;
            }
        });
    }

    async fn sweeps(&self, stop: impl Future<Output = ()>) {
        let mut stop = std::pin::pin!(stop);
        let kinds = self.kinds();
        let sweeper = Sweeper {
            store: &self.store,
            kinds: &kinds,
            metrics: &self.metrics,
        };
        let mut tick = interval(self.periods.sweeper);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = &mut stop => return,
                _ = tick.tick() => {}
            }
            (self.observe)(Report::Sweeper(&sweeper.time_out().await));
            (self.observe)(Report::Paused(&sweeper.pause_failing().await));
            (self.observe)(Report::Paused(&sweeper.pause_disabled().await));
            (self.observe)(Report::Queries(&sweeper.end_queries().await));
            // After the timeouts, so the sessions of the runs it ended are closed in the same pass.
            tokio::select! {
                biased;
                () = &mut stop => return,
                () = self.close_owed(&sweeper) => {}
            }
            // After the closes: a compute takes its sessions with it.
            tokio::select! {
                biased;
                () = &mut stop => return,
                releases = sweeper.release_computes(&*self.placement) => {
                    (self.observe)(Report::Released(&releases));
                }
            }
        }
    }

    /// Closes the sessions still owed, one after the other on each compute and [`CLOSING`] computes at a time. None is
    /// started later than one period after the closes began: the next pass reads what is owed then, in another order.
    async fn close_owed(&self, sweeper: &Sweeper<'_>) {
        let began = Instant::now();
        let owed = match sweeper.owed().await {
            Ok(owed) => owed,
            Err(e) => return (self.observe)(Report::Owed(&e)),
        };
        let mut computes: HashMap<Option<Uuid>, Vec<Owed>> = HashMap::new();
        for owed in owed {
            computes.entry(owed.work.compute_id).or_default().push(owed);
        }
        let mut closing = JoinSet::new();
        for owed in computes.into_values() {
            if closing.len() >= CLOSING {
                self.close_ended(closing.join_next().await);
            }
            if began.elapsed() >= self.periods.sweeper {
                break;
            }
            let copy = self.clone();
            closing.spawn(async move { copy.close_on_compute(owed, began).await });
        }
        while let Some(ended) = closing.join_next().await {
            self.close_ended(Some(ended));
        }
    }

    fn close_ended(&self, ended: Option<Result<(), JoinError>>) {
        if let Some(Err(e)) = ended {
            (self.observe)(Report::ClosePanicked(&e));
        }
    }

    /// Closes the sessions of one compute. After one close with no answer in [`CLOSE`] the rest wait for the next pass,
    /// which takes them in another order; so do those not started when the pass that `began` then took a period.
    async fn close_on_compute(&self, owed: Vec<Owed>, began: Instant) {
        let kinds = self.kinds();
        let sweeper = Sweeper {
            store: &self.store,
            kinds: &kinds,
            metrics: &self.metrics,
        };
        for owed in owed {
            if began.elapsed() >= self.periods.sweeper {
                return;
            }
            let Some(runner) = self.runner(owed.kind) else {
                continue;
            };
            match timeout(CLOSE, runner.stop(&owed.holder, &owed.work, CLOSE)).await {
                Ok(true) => {
                    // Bounded too: the next pass's timeouts wait for this one.
                    let recorded =
                        timeout(RECORD, sweeper.closed(&owed))
                            .await
                            .unwrap_or_else(|_| {
                                Err(StoreError::Refused(
                                    "jobs: recording a session's close took too long".to_owned(),
                                ))
                            });
                    if let Err(e) = recorded {
                        (self.observe)(Report::Closed(&owed.work.attempt, &e));
                    }
                }
                Ok(false) => {}
                Err(_) => return,
            }
        }
    }

    /// Drops the attempts and gives their leases back. An attempt that ended in between is not this copy's any more.
    async fn give_back(&self, mut running: Running) {
        running.stop(&self.observe).await;
        let executor = Executor {
            store: &self.store,
            copy: self.copy,
            metrics: &self.metrics,
        };
        for held in running.held.values() {
            if let Err(e) = executor
                .give_back(&held.holder, &held.attempt, held.lease_epoch)
                .await
            {
                (self.observe)(Report::GiveBack(&held.attempt, &e));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, PoisonError};

    use tokio::sync::Notify;

    use super::*;

    fn held(task: &str) -> Held {
        Held {
            holder: Holder {
                org_id: Uuid::nil(),
                workspace_id: Uuid::nil(),
            },
            attempt: AttemptKey {
                run_id: Uuid::nil(),
                task_key: task.to_owned(),
                repair_pass: 0,
                attempt: 1,
            },
            lease_epoch: 1,
        }
    }

    const TICK: Duration = Duration::from_secs(1);

    /// Passes of no use, each with a wake that came during the rest before it; answers the gaps after them.
    async fn burst(pace: &mut Pace, wakes: &Notify, passes: usize) -> Vec<u128> {
        let mut gaps = Vec::new();
        for _ in 0..passes {
            wakes.notify_one();
            pace.wait(wakes.notified()).await;
            pace.rest(false).await;
            gaps.push(pace.gap.as_millis());
        }
        gaps
    }

    #[tokio::test(start_paused = true)]
    async fn a_burst_of_useless_passes_slows_to_the_tick_and_a_quiet_tick_makes_the_wake_quick_again()
     {
        let wakes = Notify::new();
        let mut pace = Pace::new(TICK);
        pace.wait(wakes.notified()).await;
        pace.rest(false).await;
        assert_eq!(pace.gap, WAKE_GAP, "the first tick");
        assert_eq!(
            burst(&mut pace, &wakes, 5).await,
            [200, 400, 800, 1000, 1000]
        );

        // No wake any more, and every pass fails: the gap is short from the first tick on, and the ticks keep their time.
        let start = Instant::now();
        for _ in 0..10 {
            pace.wait(wakes.notified()).await;
            pace.rest(of_use(&Err(sqlx::Error::PoolClosed.into())))
                .await;
            assert_eq!(pace.gap, WAKE_GAP);
        }
        let took = start.elapsed();
        assert!(took > TICK * 9 && took < TICK * 10, "{took:?}");

        // The next event is taken when it comes, not at the tick.
        let start = Instant::now();
        let event = async {
            sleep(Duration::from_millis(300)).await;
            wakes.notify_one();
        };
        tokio::join!(pace.wait(wakes.notified()), event);
        assert!(start.elapsed() < Duration::from_millis(310));
        pace.rest(false).await;
        assert_eq!(pace.gap, WAKE_GAP, "it came after a pause");
    }

    #[tokio::test(start_paused = true)]
    async fn a_tick_inside_a_long_gap_is_quiet_and_a_useful_pass_ends_a_burst() {
        let wakes = Notify::new();
        let mut pace = Pace::new(TICK);
        assert_eq!(burst(&mut pace, &wakes, 3).await, [200, 400, 800]);
        pace.wait(wakes.notified()).await;
        pace.rest(false).await;
        assert_eq!(pace.gap, WAKE_GAP);

        assert_eq!(burst(&mut pace, &wakes, 2).await, [200, 400]);
        wakes.notify_one();
        pace.wait(wakes.notified()).await;
        pace.rest(true).await;
        assert_eq!(pace.gap, WAKE_GAP);

        // A tick shorter than the least gap does not shorten it.
        let mut quick = Pace::new(Duration::from_millis(20));
        assert_eq!(burst(&mut quick, &wakes, 2).await, [100, 100]);
    }

    /// Current-thread runtime: a task is polled only while the test waits.
    #[tokio::test]
    #[expect(clippy::panic, reason = "the test needs a task that panics")]
    async fn a_stop_tells_of_a_panic_the_loop_did_not_see_and_holds_only_what_it_stopped() {
        let mut running = Running::default();
        // Each sender is dropped inside its task's last poll, which is over when this thread runs again.
        let (ended, has_ended) = tokio::sync::oneshot::channel::<()>();
        let (panicked, has_panicked) = tokio::sync::oneshot::channel::<()>();
        running.spawn(held("ended"), async move { drop(ended) });
        running.spawn(held("panicked"), async move {
            let _dropped = panicked;
            panic!("the task's panic")
        });
        running.spawn(held("stopped"), std::future::pending());
        assert!(has_ended.await.is_err() && has_panicked.await.is_err());
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let reports = Arc::clone(&seen);
        let observe: Observe = Arc::new(move |report| {
            let what = match report {
                Report::Panicked(key, _) => format!("panicked {}", key.task_key),
                _ => "another report".to_owned(),
            };
            reports
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(what);
        });
        running.stop(&observe).await;
        assert_eq!(
            *seen.lock().unwrap_or_else(PoisonError::into_inner),
            ["panicked panicked"]
        );
        let left: Vec<_> = running
            .held
            .values()
            .map(|h| h.attempt.task_key.as_str())
            .collect();
        assert_eq!(left, ["stopped"]);
    }
}
