// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The queue module and the housekeeping loop (TN1-4): a claim moves from a worker paused past its lease and the
//! work runs once; a worker paused inside its fenced transaction keeps the row until the server ends that
//! transaction; work registered by another crate runs on the timer with `LISTEN` cut.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::queue::housekeeping::{
    BoxFuture, Housekeeping, Step, Work, store_work,
};
use krishiv_platform_store::queue::{self, Fenced};
use krishiv_platform_store::{CrossOrgTx, StoreError};
use krishiv_platform_testkit::{ManualClock, TestDb};
use sqlx::Executor;
use uuid::Uuid;

const LEASE: SignedDuration = SignedDuration::from_secs(1);
const PERIOD: SignedDuration = SignedDuration::from_mins(10);
const YEAR: SignedDuration = SignedDuration::from_hours(365 * 24);

/// Work "of another crate": counts its committed steps in the database and its calls in memory.
#[derive(Debug)]
struct Counting {
    name: &'static str,
    begins: AtomicUsize,
    calls: AtomicUsize,
    steps: usize,
    fail: bool,
}

impl Counting {
    fn new(name: &'static str) -> Arc<Self> {
        Arc::new(Self {
            name,
            begins: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
            steps: 1,
            fail: false,
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Work for Counting {
    fn name(&self) -> &'static str {
        self.name
    }

    fn period(&self) -> SignedDuration {
        PERIOD
    }

    fn begin(&self) {
        self.begins.fetch_add(1, Ordering::SeqCst);
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if self.fail {
                return Err(StoreError::Refused("counting: failed on purpose".into()));
            }
            // A write in the fenced transaction: it commits with the lease check or not at all.
            sqlx::query("SELECT pg_notify('counting_writes', $1)")
                .bind(self.name)
                .execute(&mut **tx)
                .await?;
            Ok(if call.is_multiple_of(self.steps) {
                Step::Done
            } else {
                Step::More
            })
        })
    }
}

struct Setup {
    db: TestDb,
    clock: Arc<ManualClock>,
}

async fn setup() -> Result<Setup, Box<dyn Error>> {
    Ok(Setup {
        db: TestDb::new().await?,
        clock: Arc::new(ManualClock::at(Timestamp::from_second(1_800_000_000)?)),
    })
}

fn worker(s: &Setup, work: Vec<Arc<dyn Work>>, tick: Duration) -> Result<Housekeeping, StoreError> {
    let mut hk = Housekeeping::new(s.db.store.clone(), s.clock.clone(), Uuid::new_v4())
        .with_timing(LEASE, SignedDuration::from_secs(60), tick);
    for w in work {
        hk.register(w)?;
    }
    Ok(hk)
}

async fn row(s: &Setup, name: &str) -> Result<(i64, Option<Uuid>, bool), Box<dyn Error>> {
    let mut admin = s.db.connect_admin().await?;
    let r: (i64, Option<Uuid>, bool) = sqlx::query_as(
        "SELECT epoch, holder, finished_at IS NOT NULL FROM queue_tasks WHERE name = $1",
    )
    .bind(name)
    .fetch_one(&mut admin)
    .await?;
    Ok(r)
}

#[tokio::test]
async fn a_claim_moves_from_a_worker_paused_past_its_lease_and_the_work_runs_once()
-> Result<(), Box<dyn Error>> {
    let s = setup().await?;
    let work = Counting::new("test.counting");
    let b = worker(&s, vec![work.clone()], Housekeeping::TICK)?;
    b.start().await?;

    // Worker A claims, then pauses before its first step.
    let a = Uuid::new_v4();
    let mut tx = s.db.store.cross_organization().await?;
    let names = vec!["test.counting".to_owned()];
    let a_claim = queue::claim(&mut tx, &names, a, s.clock.now(), LEASE)
        .await?
        .ok_or("A claimed nothing")?;
    tx.commit().await?;
    assert_eq!(a_claim.fence.epoch, 1);

    // While A's lease runs, B finds nothing to claim.
    let report = b.pass().await?;
    assert!(
        report.finished.is_empty() && report.lost.is_empty(),
        "{report:?}"
    );
    assert_eq!(work.calls(), 0);

    // A's lease lapses: B takes the claim over (epoch 2) and runs the work.
    s.clock.advance(SignedDuration::from_secs(2));
    let report = b.pass().await?;
    assert_eq!(report.finished, vec!["test.counting"]);
    assert_eq!(work.calls(), 1);
    let (epoch, holder, finished) = row(&s, "test.counting").await?;
    assert_eq!((epoch, holder, finished), (2, None, true));

    // A wakes: its fence is lost, so it writes nothing, and the work has run once.
    let mut tx = s.db.store.cross_organization().await?;
    assert_eq!(
        queue::fence(&mut tx, &a_claim, s.clock.now(), LEASE).await?,
        Fenced::Lost
    );
    assert!(!queue::finish(&mut tx, &a_claim, s.clock.now()).await?);
    tx.rollback().await?;
    assert_eq!(work.calls(), 1);

    // Not due again until a period after the finished run.
    assert!(b.pass().await?.finished.is_empty());
    s.clock.advance(PERIOD);
    assert_eq!(b.pass().await?.finished, vec!["test.counting"]);
    assert_eq!(work.calls(), 2);
    Ok(())
}

#[tokio::test]
async fn a_worker_paused_inside_its_fenced_transaction_holds_the_row_until_the_server_ends_it()
-> Result<(), Box<dyn Error>> {
    let s = setup().await?;
    let work = Counting::new("test.paused");
    let b = worker(&s, vec![work.clone()], Housekeeping::TICK)?;
    b.start().await?;

    let a = Uuid::new_v4();
    let names = vec!["test.paused".to_owned()];
    let mut tx = s.db.store.cross_organization().await?;
    let a_claim = queue::claim(&mut tx, &names, a, s.clock.now(), LEASE)
        .await?
        .ok_or("A claimed nothing")?;
    tx.commit().await?;

    // A is inside its fenced transaction, and pauses there.
    let mut a_tx = s.db.store.cross_organization().await?;
    assert_eq!(
        queue::fence(&mut a_tx, &a_claim, s.clock.now(), LEASE).await?,
        Fenced::Held
    );

    // Past the lease on the clock, the row is still locked by A: B skips it.
    s.clock.advance(SignedDuration::from_secs(2));
    assert!(b.pass().await?.finished.is_empty());
    assert_eq!(work.calls(), 0);

    // The server ends A's idle transaction after the lease length; then B claims and runs it.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let report = b.pass().await?;
    assert_eq!(report.finished, vec!["test.paused"]);
    assert_eq!(work.calls(), 1);

    // A's late commit fails: nothing of its transaction was written.
    assert!(a_tx.commit().await.is_err());
    let (epoch, holder, _) = row(&s, "test.paused").await?;
    assert_eq!((epoch, holder), (2, None));
    Ok(())
}

#[tokio::test]
async fn work_registered_by_another_crate_runs_on_the_timer_with_listen_cut()
-> Result<(), Box<dyn Error>> {
    let s = setup().await?;
    let work = Counting::new("other.crate_work");
    let hk = Arc::new(worker(&s, vec![work.clone()], Duration::from_millis(100))?);
    hk.start().await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn({
        let hk = hk.clone();
        async move {
            hk.run(
                async {
                    let _ = stopped.await;
                },
                |_| {},
            )
            .await;
        }
    });

    wait_for(|| work.calls() == 1).await?;

    // Cut the loop's LISTEN connection.
    let mut admin = s.db.connect_admin().await?;
    let mut cut = 0_i64;
    for _ in 0..50 {
        cut = sqlx::query_scalar(
            "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity \
             WHERE datname = current_database() AND query ILIKE 'LISTEN%'",
        )
        .fetch_one(&mut admin)
        .await?;
        if cut > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(cut > 0, "no LISTEN connection to cut");

    // Due again: the tick alone runs it.
    s.clock.advance(PERIOD);
    wait_for(|| work.calls() == 2).await?;

    let _ = stop.send(());
    running.await?;
    Ok(())
}

#[tokio::test]
async fn a_notification_wakes_the_loop_before_its_tick() -> Result<(), Box<dyn Error>> {
    let s = setup().await?;
    let work = Counting::new("test.woken");
    let hk = Arc::new(worker(&s, vec![work.clone()], Duration::from_secs(3600))?);
    hk.start().await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn({
        let hk = hk.clone();
        async move {
            hk.run(
                async {
                    let _ = stopped.await;
                },
                |_| {},
            )
            .await;
        }
    });
    wait_for(|| work.calls() == 1).await?;

    s.clock.advance(PERIOD);
    // The listener may not be listening yet; send until it hears one (a lost notification is the timer's job).
    for _ in 0..50 {
        let mut tx = s.db.store.cross_organization().await?;
        queue::wake(&mut tx, "test.woken").await?;
        tx.commit().await?;
        tokio::time::sleep(Duration::from_millis(100)).await;
        if work.calls() == 2 {
            break;
        }
    }
    assert_eq!(work.calls(), 2);
    let _ = stop.send(());
    running.await?;
    Ok(())
}

/// A clock that was a year ahead left a finished piece due in a year; with the clock right again it runs at once,
/// and then once a period.
#[tokio::test]
async fn work_finished_on_a_clock_that_was_ahead_runs_again_once_the_clock_is_right()
-> Result<(), Box<dyn Error>> {
    let s = setup().await?;
    let work = Counting::new("test.ahead");
    let hk = worker(&s, vec![work.clone()], Housekeeping::TICK)?;
    hk.start().await?;

    s.clock.advance(YEAR);
    assert_eq!(hk.pass().await?.finished, vec!["test.ahead"]);

    s.clock.advance(-YEAR);
    assert_eq!(hk.pass().await?.finished, vec!["test.ahead"]);
    assert!(hk.pass().await?.finished.is_empty());
    s.clock.advance(PERIOD);
    assert_eq!(hk.pass().await?.finished, vec!["test.ahead"]);
    assert_eq!(work.calls(), 3);
    Ok(())
}

/// A worker that died on a clock a year ahead left a lease of a year: it counts as lapsed, and the dead worker's
/// claim is lost.
#[tokio::test]
async fn a_lease_from_a_clock_that_was_ahead_counts_as_lapsed() -> Result<(), Box<dyn Error>> {
    let s = setup().await?;
    let work = Counting::new("test.ahead_lease");
    let hk = worker(&s, vec![work.clone()], Housekeeping::TICK)?;
    hk.start().await?;

    let names = vec!["test.ahead_lease".to_owned()];
    let mut tx = s.db.store.cross_organization().await?;
    let dead = queue::claim(&mut tx, &names, Uuid::new_v4(), s.clock.now() + YEAR, LEASE)
        .await?
        .ok_or("claimed nothing")?;
    tx.commit().await?;

    assert_eq!(hk.pass().await?.finished, vec!["test.ahead_lease"]);
    let mut tx = s.db.store.cross_organization().await?;
    assert_eq!(
        queue::fence(&mut tx, &dead, s.clock.now(), LEASE).await?,
        Fenced::Lost
    );
    tx.rollback().await?;
    Ok(())
}

/// Two workers' clocks differ a little: up to [`queue::CLOCK_SLACK`] ahead, a due time and a lease are kept, so
/// the piece is not run twice a period and a live lease is not taken.
#[tokio::test]
async fn a_worker_a_little_behind_keeps_the_due_time_and_the_lease_of_another()
-> Result<(), Box<dyn Error>> {
    let s = setup().await?;
    let names = vec!["test.skew".to_owned()];
    let behind = s.clock.now();
    let ahead = behind + queue::CLOCK_SLACK;
    let mut tx = s.db.store.cross_organization().await?;
    queue::register(&mut tx, "test.skew", PERIOD, behind).await?;
    let a = queue::claim(&mut tx, &names, Uuid::new_v4(), ahead, LEASE)
        .await?
        .ok_or("claimed nothing")?;
    let b = Uuid::new_v4();
    // The lease of the worker ahead is live for the one behind.
    assert_eq!(queue::claim(&mut tx, &names, b, behind, LEASE).await?, None);
    // So is the due time it left.
    assert!(queue::finish(&mut tx, &a, ahead).await?);
    assert_eq!(queue::claim(&mut tx, &names, b, behind, LEASE).await?, None);
    // One microsecond more is no skew.
    let before = behind - SignedDuration::from_micros(1);
    assert!(
        queue::claim(&mut tx, &names, b, before, LEASE)
            .await?
            .is_some()
    );
    Ok(())
}

#[tokio::test]
async fn a_piece_in_steps_and_a_failing_piece() -> Result<(), Box<dyn Error>> {
    let s = setup().await?;
    let steps = Arc::new(Counting {
        name: "test.steps",
        begins: AtomicUsize::new(0),
        calls: AtomicUsize::new(0),
        steps: 3,
        fail: false,
    });
    let failing = Arc::new(Counting {
        name: "test.failing",
        begins: AtomicUsize::new(0),
        calls: AtomicUsize::new(0),
        steps: 1,
        fail: true,
    });
    let hk = worker(&s, vec![steps.clone(), failing.clone()], Housekeeping::TICK)?;
    hk.start().await?;

    let report = hk.pass().await?;
    assert_eq!(report.finished, vec!["test.steps"]);
    assert_eq!(steps.calls(), 3);
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].0, "test.failing");
    let (_, holder, finished) = row(&s, "test.failing").await?;
    assert_eq!((holder, finished), (None, false));

    // A failed piece is due again after the retry delay (60 s), not the period.
    s.clock.advance(SignedDuration::from_secs(61));
    let report = hk.pass().await?;
    assert!(report.finished.is_empty());
    assert_eq!(failing.calls(), 2);
    Ok(())
}

#[tokio::test]
async fn registration_refuses_a_second_name_and_a_bad_one() -> Result<(), Box<dyn Error>> {
    let s = setup().await?;
    let mut hk = worker(&s, vec![Counting::new("test.once")], Housekeeping::TICK)?;
    assert!(hk.register(Counting::new("test.once")).is_err());
    hk.register(Counting::new("Bad-Name"))?;
    assert!(hk.start().await.is_err());

    let mut tx = s.db.store.cross_organization().await?;
    assert!(
        queue::register(&mut tx, "ok.name", SignedDuration::ZERO, s.clock.now())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn expired_setup_links_are_removed() -> Result<(), Box<dyn Error>> {
    let s = setup().await?;
    let mut admin = s.db.connect_admin().await?;
    admin
        .execute(
            "INSERT INTO setup_links (hash, kind, expires_at) VALUES \
             ('\\x01', 'setup', to_timestamp(1799999000)), ('\\x02', 'recover', to_timestamp(1800009000))",
        )
        .await?;
    let hk = worker(&s, store_work(), Housekeeping::TICK)?;
    hk.start().await?;
    // The store's work runs in name order; the outbox removal (API1-2) and the other sweeps find nothing.
    assert_eq!(
        hk.pass().await?.finished,
        vec![
            "store.outbox_aged",
            "store.session_grants_expired",
            "store.setup_links_expired",
            "store.sign_in_expired",
            "store.table_commit_stats_aged",
            "store.table_scan_stats_aged",
            "store.webhook_deliveries_aged"
        ]
    );
    let left: Vec<Vec<u8>> = sqlx::query_scalar("SELECT hash FROM setup_links")
        .fetch_all(&mut admin)
        .await?;
    assert_eq!(left, vec![vec![2_u8]]);
    Ok(())
}

async fn wait_for(done: impl Fn() -> bool) -> Result<(), Box<dyn Error>> {
    for _ in 0..100 {
        if done() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err("timed out".into())
}

/// Each claim begins the work once, however many steps it takes, so a place kept from a run that was cut off is gone.
#[tokio::test]
async fn every_claim_begins_the_work_once() -> Result<(), Box<dyn Error>> {
    let s = setup().await?;
    let work = Arc::new(Counting {
        name: "test.begins",
        begins: AtomicUsize::new(0),
        calls: AtomicUsize::new(0),
        steps: 3,
        fail: false,
    });
    let hk = worker(&s, vec![work.clone()], Housekeeping::TICK)?;
    hk.start().await?;
    for run in 1..=2 {
        assert_eq!(hk.pass().await?.finished, ["test.begins"]);
        assert_eq!(
            (work.begins.load(Ordering::SeqCst), work.calls()),
            (run, 3 * run)
        );
        s.clock.advance(PERIOD);
    }
    Ok(())
}

/// Work that goes on while the install is held.
struct Allowed(Arc<Counting>);

impl Work for Allowed {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn period(&self) -> SignedDuration {
        self.0.period()
    }

    fn runs_while_held(&self) -> bool {
        true
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        self.0.run(tx, now)
    }
}

#[tokio::test]
async fn while_the_install_is_held_only_allowed_work_runs() -> Result<(), Box<dyn Error>> {
    let s = setup().await?;
    let (stopped, allowed) = (Counting::new("test.stopped"), Counting::new("test.allowed"));
    let hk = worker(
        &s,
        vec![stopped.clone(), Arc::new(Allowed(allowed.clone()))],
        Housekeeping::TICK,
    )?;
    hk.start().await?;
    s.db.hold(s.clock.now()).await?;
    assert_eq!(hk.pass().await?.finished, ["test.allowed"]);
    assert_eq!(stopped.calls.load(Ordering::SeqCst), 0);
    s.db.release(s.clock.now()).await?;
    // It was due all along, so the first pass after the release runs it.
    assert_eq!(hk.pass().await?.finished, ["test.stopped"]);
    Ok(())
}
