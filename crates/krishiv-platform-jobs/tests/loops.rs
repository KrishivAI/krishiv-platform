// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The loops of a copy on a real Postgres (`KRISHIV_PLATFORM_TEST_DATABASE_URL`):
//! a run goes from its trigger to its end with nothing but the loops, the slots are a bound, a stop gives the leases
//! back, and a lost attempt's retry waits until its work is gone.

use std::error::Error;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use krishiv_platform_jobs::dispatch::Claim;
use krishiv_platform_jobs::executor::Executor;
use krishiv_platform_jobs::loops::{Loops, Observe, Periods, Report, RunnerFuture, TaskRunner};
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_jobs::outcome::End;
use krishiv_platform_jobs::reaper::{Gone, Reaper, Work};
use krishiv_platform_jobs::scheduler::Holder;
use krishiv_platform_store::Store;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use serde_json::json;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

mod common;
#[path = "common/run.rs"]
mod run;

use common::{TestResult, Workspace, assert_counted, exec, texts, uncounted};
use run::{
    ATTEMPTS, COPY, OneCompute, RUN, RUN_EVENTS, after, claim_one, executor, failure, run, sql,
};

/// What the runner does with an attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Does {
    Succeed,
    Hang,
    Panic,
}

/// A runner that remembers what it was given.
struct Fake {
    store: Store,
    copy: Uuid,
    metrics: Arc<Metrics>,
    does: Does,
    started: Mutex<Vec<String>>,
    /// How many more times the old work is not gone yet.
    not_gone: AtomicUsize,
    /// How long a stop takes.
    stop_takes: Duration,
    stops: AtomicUsize,
}

impl Fake {
    fn started(&self) -> Vec<String> {
        self.started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[expect(clippy::panic, reason = "a test needs a runner that panics")]
impl TaskRunner for Fake {
    fn kind(&self) -> TaskKind {
        TaskKind::Sql
    }

    fn run<'a>(&'a self, claim: &'a Claim) -> RunnerFuture<'a, ()> {
        Box::pin(async move {
            self.started
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(format!(
                    "{} {}",
                    claim.attempt.task_key, claim.attempt.attempt
                ));
            match self.does {
                Does::Succeed => {
                    let executor = Executor {
                        store: &self.store,
                        copy: self.copy,
                        metrics: &self.metrics,
                    };
                    // A refused write shows in the test's rows: the attempt stays `running`.
                    let _ = executor.end(claim, &End::Succeeded).await;
                }
                Does::Hang => std::future::pending().await,
                Does::Panic => panic!("the runner's panic"),
            }
        })
    }

    fn stop<'a>(&'a self, _: &'a Holder, _: &'a Work, _: Duration) -> RunnerFuture<'a, bool> {
        Box::pin(async {
            self.stops.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.stop_takes).await;
            self.not_gone
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_err()
        })
    }
}

/// One copy whose loops run until [`Copy::stop`].
struct Copy {
    runner: Arc<Fake>,
    reports: Arc<Mutex<Vec<String>>>,
    /// How many Dispatch passes have finished.
    dispatches: Arc<AtomicUsize>,
    stop: oneshot::Sender<()>,
    serving: JoinHandle<()>,
}

impl Copy {
    fn start(db: &TestDb, copy: Uuid, does: Does, slots: usize, not_gone: usize) -> Self {
        Self::start_slow(db, copy, does, slots, not_gone, Duration::ZERO)
    }

    fn start_slow(
        db: &TestDb,
        copy: Uuid,
        does: Does,
        slots: usize,
        not_gone: usize,
        stop_takes: Duration,
    ) -> Self {
        let metrics = Arc::new(Metrics::new());
        let runner = Arc::new(Fake {
            store: db.store.clone(),
            copy,
            metrics: Arc::clone(&metrics),
            does,
            started: Mutex::default(),
            not_gone: AtomicUsize::new(not_gone),
            stop_takes,
            stops: AtomicUsize::new(0),
        });
        let reports: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&reports);
        let dispatches = Arc::new(AtomicUsize::new(0));
        let passes = Arc::clone(&dispatches);
        let observe: Observe = Arc::new(move |report| {
            if matches!(report, Report::Dispatch(_)) {
                passes.fetch_add(1, Ordering::SeqCst);
            }
            let bad = match report {
                Report::Trigger(Ok(pass)) => !pass.failed.is_empty(),
                Report::Dispatch(pass) => !pass.failed.is_empty() || pass.search_failed.is_some(),
                Report::Reaper(pass) => !pass.failed.is_empty() || pass.search_failed.is_some(),
                Report::Queries(pass) => !pass.failed.is_empty() || pass.search_failed.is_some(),
                Report::Sweeper(pass) => !pass.failed.is_empty() || pass.search_failed.is_some(),
                Report::Paused(pass) => !pass.failed.is_empty() || pass.search_failed.is_some(),
                Report::Released(pass) => !pass.failed.is_empty() || pass.search_failed.is_some(),
                _ => true,
            };
            if bad {
                seen.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(format!("{report:?}"));
            }
        });
        let loops = Loops {
            copy,
            slots,
            periods: Periods {
                trigger: Duration::from_millis(50),
                dispatch: Duration::from_millis(50),
                reaper: Duration::from_millis(50),
                sweeper: Duration::from_millis(50),
            },
            ..Loops::new(
                copy,
                db.store.clone(),
                Arc::new(OneCompute),
                vec![Arc::clone(&runner) as Arc<dyn TaskRunner>],
                observe,
                metrics,
            )
        };
        let (stop, stopped) = oneshot::channel();
        let serving = tokio::spawn(loops.serve(async {
            let _ = stopped.await;
        }));
        Self {
            runner,
            reports,
            dispatches,
            stop,
            serving,
        }
    }

    /// Stops the loops and answers what they reported besides clean passes.
    async fn stop(self) -> Result<Vec<String>, Box<dyn Error>> {
        let _ = self.stop.send(());
        tokio::time::timeout(Duration::from_secs(30), self.serving).await??;
        let reports = self.reports.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(reports.clone())
    }
}

/// Waits until `sql` answers `want`.
async fn becomes(db: &TestDb, w: Workspace, sql: &'static str, want: &[&str]) -> TestResult {
    let mut got = Vec::new();
    for _ in 0..1000 {
        got = texts(db, w, sql).await?;
        if got == want {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(format!("{got:?} is not {want:?}").into())
}

const NONE: [String; 0] = [];
const LAPSED: &str = "SELECT concat_ws(' ', state, lease_epoch, lease_expires_at <= clock_timestamp()) \
                      FROM task_attempts ORDER BY task_key, attempt";

#[tokio::test]
async fn a_run_goes_to_its_end_with_the_loops_alone() -> TestResult {
    let (db, w) = run(json!([sql("a"), after("b", &["a"])])).await?;
    let copy = Copy::start(&db, COPY, Does::Succeed, 10, 0);
    becomes(&db, w, RUN, &["succeeded t"]).await?;
    assert_eq!(copy.runner.started(), ["a 1", "b 1"]);
    assert_eq!(texts(&db, w, RUN_EVENTS).await?, ["running", "succeeded"]);
    let metrics = Arc::clone(&copy.runner.metrics);
    // The row is final before the runner has counted the end: wait for the count, bounded, before the stop aborts it.
    for _ in 0..1000 {
        if metrics
            .render()
            .lines()
            .any(|l| l == "krishiv_platform_jobs_run_duration_seconds_count 1")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(copy.stop().await?, NONE);
    assert_counted(
        &metrics,
        &[
            "krishiv_platform_jobs_runs_total{state=\"succeeded\",trigger=\"manual\"} 1",
            "krishiv_platform_jobs_run_duration_seconds_count 1",
            "krishiv_platform_jobs_dispatch_latency_seconds_count 2",
            "krishiv_platform_jobs_waiting_runs{reason=\"overlap\"} 0",
            "krishiv_platform_jobs_leases_taken_over_total 0",
        ],
    );
    Ok(())
}

#[tokio::test]
async fn a_due_cron_trigger_becomes_a_run_that_ends() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    exec(
        &db,
        w,
        "INSERT INTO job_triggers (org_id, workspace_id, id, job_id, kind, spec, created_by, next_fire_at) \
         SELECT org_id, workspace_id, gen_random_uuid(), id, 'cron', \
                '{\"kind\": \"cron\", \"expression\": \"0 0 1 1 *\", \"time_zone\": \"UTC\", \"overlap\": \"queue\"}', \
                owner_principal, now() - interval '1 minute' FROM jobs",
    )
    .await?;
    let copy = Copy::start(&db, COPY, Does::Succeed, 10, 0);
    let runs = "SELECT concat_ws(' ', trigger_kind, state) FROM runs ORDER BY trigger_kind";
    becomes(&db, w, runs, &["cron succeeded", "manual succeeded"]).await?;
    assert_eq!(copy.stop().await?, NONE);
    Ok(())
}

#[tokio::test]
async fn a_copy_holds_no_more_than_its_slots_and_a_stop_gives_them_back() -> TestResult {
    let (db, w) = run(json!([sql("a"), sql("b")])).await?;
    let copy = Copy::start(&db, COPY, Does::Hang, 1, 0);
    becomes(&db, w, ATTEMPTS, &["a 1 running", "b 1 pending"]).await?;
    // Several more dispatch passes, counted as they finish: none of them claims the second.
    let seen = copy.dispatches.load(Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(30), async {
        while copy.dispatches.load(Ordering::SeqCst) < seen + 5 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .map_err(|_| "the passes did not finish in 30 s")?;
    assert_eq!(copy.runner.started(), ["a 1"]);
    assert_eq!(copy.stop().await?, NONE);
    assert_eq!(texts(&db, w, LAPSED).await?, ["running 1 t", "pending 0"]);

    // Another copy goes on with the same attempt, well before a lease would have lapsed.
    let other = Copy::start(&db, Uuid::from_u128(2), Does::Succeed, 1, 0);
    becomes(&db, w, RUN, &["succeeded t"]).await?;
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 succeeded", "b 1 succeeded"]
    );
    assert_eq!(other.stop().await?, NONE);
    Ok(())
}

#[tokio::test]
async fn a_lost_attempts_retry_runs_once_its_work_is_gone() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    let first = claim_one(&db).await?;
    let dead = Reaper {
        store: &db.store,
        copy: COPY,
        kinds: &[TaskKind::Sql],
        metrics: uncounted(),
    };
    let gone = dead.work_gone(&first, failure("GONE")).await?;
    assert!(matches!(gone, Gone::Retry(_)), "{gone:?}");
    // The copy that held the retry back dies.
    exec(
        &db,
        w,
        "UPDATE task_attempts SET lease_expires_at = clock_timestamp() - interval '1 s' WHERE state = 'waiting'",
    )
    .await?;
    let copy = Copy::start(&db, Uuid::from_u128(2), Does::Succeed, 10, 2);
    becomes(&db, w, RUN, &["succeeded t"]).await?;
    assert_counted(
        &copy.runner.metrics,
        &["krishiv_platform_jobs_leases_taken_over_total 1"],
    );
    // Three asks until the lost attempt's work was gone, then the Sweeper's one close of the retry's session.
    let closed = "SELECT concat_ws(' ', attempt, state, session_closed_at IS NOT NULL) FROM task_attempts ORDER BY attempt";
    becomes(&db, w, closed, &["1 lost t", "2 succeeded t"]).await?;
    assert_eq!(copy.runner.stops.load(Ordering::SeqCst), 4);
    assert_eq!(copy.runner.started(), ["a 2"]);
    assert_eq!(copy.stop().await?, NONE);
    Ok(())
}

#[tokio::test]
async fn a_runner_that_panics_frees_its_slot_and_is_reported() -> TestResult {
    let (db, w) = run(json!([sql("a"), sql("b")])).await?;
    let copy = Copy::start(&db, COPY, Does::Panic, 1, 0);
    becomes(&db, w, ATTEMPTS, &["a 1 running", "b 1 running"]).await?;
    // An attempt is `running` from its claim on, before its runner panics.
    for _ in 0..600 {
        if copy
            .reports
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
            == 2
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let reports = copy.stop().await?;
    assert_eq!(reports.len(), 2, "{reports:?}");
    assert!(
        reports.iter().all(|r| r.starts_with("Panicked")),
        "{reports:?}"
    );
    Ok(())
}

#[tokio::test]
async fn only_the_holder_of_a_lease_gives_it_back() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    let a = claim_one(&db).await?;
    let copy = executor(&db);
    copy.give_back(&a.holder, &a.attempt, a.lease_epoch - 1)
        .await?;
    assert_eq!(texts(&db, w, LAPSED).await?, ["running 1 f"]);
    copy.give_back(&a.holder, &a.attempt, a.lease_epoch).await?;
    assert_eq!(texts(&db, w, LAPSED).await?, ["running 1 t"]);
    Ok(())
}

#[tokio::test]
async fn the_runs_that_wait_are_counted_by_reason() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    exec(
        &db,
        w,
        "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
                           run_as_principal, parameters, wait_reason, wait_holder) \
         SELECT org_id, workspace_id, gen_random_uuid(), job_id, job_name, job_version_id, 'waiting', trigger_kind, \
                run_as_principal, parameters, 'quota', 'team' FROM runs",
    )
    .await?;
    let copy = Copy::start(&db, COPY, Does::Succeed, 10, 0);
    let want = "krishiv_platform_jobs_waiting_runs{reason=\"quota\"} 1";
    for _ in 0..1000 {
        if copy.runner.metrics.render().lines().any(|l| l == want) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_counted(&copy.runner.metrics, &[want]);
    assert_eq!(copy.stop().await?, NONE);
    Ok(())
}

#[tokio::test]
async fn a_run_past_its_timeout_ends_and_its_session_is_closed_once_the_engine_confirms_it()
-> TestResult {
    let (db, w) = run(json!([sql("a"), after("b", &["a"])])).await?;
    exec(
        &db,
        w,
        "UPDATE job_versions SET definition = definition || '{\"timeout_seconds\": 1}'",
    )
    .await?;
    // The first two closes are not confirmed.
    let copy = Copy::start(&db, COPY, Does::Hang, 10, 2);
    becomes(&db, w, RUN, &["timed_out t"]).await?;
    let closed = "SELECT concat_ws(' ', attempt, state, session_closed_at IS NOT NULL) FROM task_attempts ORDER BY attempt";
    becomes(&db, w, closed, &["1 timed_out t"]).await?;
    assert_eq!(copy.runner.stops.load(Ordering::SeqCst), 3);
    assert_eq!(copy.runner.started(), ["a 1"]);
    assert_eq!(copy.stop().await?, NONE);
    Ok(())
}

/// SQL that copies the run's attempt `$owed` times, each a close owed on the compute the SQL `$compute` names.
macro_rules! owed_closes {
    ($compute:literal, $owed:literal) => {
        concat!(
            "INSERT INTO task_attempts SELECT (jsonb_populate_record(t, jsonb_build_object( \
                 'task_key', 'old' || n, 'state', 'failed', 'ended_at', now(), 'lease_expires_at', NULL, \
                 'compute_id', ",
            $compute,
            "))).* FROM task_attempts t, generate_series(1, ",
            $owed,
            ") n"
        )
    };
}

#[tokio::test]
async fn slow_closes_do_not_hold_up_the_run_timeouts() -> TestResult {
    // Forty closes owed on one compute, 12 s of them in all.
    timeout_passes_slow_closes(owed_closes!("t.compute_id", "40"), 20).await
}

#[tokio::test]
async fn slow_closes_on_many_computes_do_not_hold_up_the_run_timeouts() -> TestResult {
    // One close on each of 48 computes: three rounds of the computes closed at a time.
    timeout_passes_slow_closes(owed_closes!("gen_random_uuid()", "48"), 40).await
}

/// The closes `insert` owes, of 300 ms each: the run's timeout passes before `bound` of them were sent.
async fn timeout_passes_slow_closes(insert: &'static str, bound: usize) -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    claim_one(&db).await?;
    exec(&db, w, insert).await?;
    let slow = Duration::from_millis(300);
    let copy = Copy::start_slow(&db, Uuid::new_v4(), Does::Hang, 10, 0, slow);
    tokio::time::timeout(Duration::from_secs(30), async {
        while copy.runner.stops.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .map_err(|_| "no close was sent in 30 s")?;
    // The run is past its timeout from now on, while the closes are under way.
    exec(
        &db,
        w,
        "UPDATE job_versions SET definition = definition || '{\"timeout_seconds\": 1}'",
    )
    .await?;
    exec(
        &db,
        w,
        "UPDATE runs SET started_at = now() - interval '1 hour'",
    )
    .await?;
    becomes(&db, w, RUN, &["timed_out t"]).await?;
    let stops = copy.runner.stops.load(Ordering::SeqCst);
    assert!(stops < bound, "{stops} closes went first");
    assert_eq!(copy.stop().await?, NONE);
    Ok(())
}
