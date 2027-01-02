// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Dispatch's pass on a real Postgres: the
//! claim and its lease, two copies, the overlap hold, the workspace cap, the bounds, placement and cancels.

use std::collections::HashSet;
use std::error::Error;

use jiff::Timestamp;
use krishiv_platform_api::placement::{
    ComputePlacement, HeldCompute, HeldFuture, PlaceFuture, Placement, PlacementRequest,
    PlacementWait, ReleaseFuture,
};
use krishiv_platform_jobs::dispatch::{Dispatch, Failure, MAX_PER_ORG, Pass, WORKSPACE_RUNNING};
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::json;
use uuid::Uuid;

#[path = "common/clock.rs"]
mod clock;
mod common;

use clock::db_now;
use common::{
    TestResult, Workspace, assert_counted, exec, exec_with, texts, texts_with, uncounted, workspace,
};

const COMPUTE: Uuid = Uuid::from_u128(0xC0);

/// Answers by the job's `compute`: `shared:full` waits, `shared:refused` is not allowed, `shared:over-policy` is past the compute policy, `shared:broken` fails, anything else is [`COMPUTE`] by rule 1.
struct Places;

impl ComputePlacement for Places {
    fn place<'a>(&'a self, run: &'a PlacementRequest) -> PlaceFuture<'a> {
        Box::pin(async move {
            match run.compute.as_str() {
                "shared:full" => Ok(Placement::Wait {
                    reason: PlacementWait::SmallJobGroupFull,
                    holder: "default".to_owned(),
                }),
                "shared:refused" => Ok(Placement::NotAllowed {
                    holder: "no RUN".to_owned(),
                }),
                "shared:over-policy" => Ok(Placement::OverPolicy {
                    holder: "size L".to_owned(),
                }),
                "shared:broken" => Err(ApiError::new(ErrorCode::Internal, "no answer")),
                _ => Ok(Placement::On {
                    compute_id: COMPUTE,
                    rule: 1,
                }),
            }
        })
    }

    fn held(&self) -> HeldFuture<'_> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn release<'a>(&'a self, _: &'a HeldCompute) -> ReleaseFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// A job with the given `compute`; answers its id and its version's.
async fn job(db: &TestDb, w: Workspace, compute: &str) -> Result<(Uuid, Uuid), Box<dyn Error>> {
    let (job, version, owner) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::new_v4());
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO jobs (org_id, workspace_id, id, name, name_key, current_version_id, owner_principal, \
                           run_as_principal, created_by) VALUES ($1, $2, $3, $4, $4, $5, $6, $6, $6)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(job)
    .bind(job.to_string())
    .bind(version)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO job_versions (org_id, workspace_id, id, job_id, number, definition, definition_hash, source, \
                                   created_by) VALUES ($1, $2, $3, $4, 1, $5, '', 'api', $6)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(version)
    .bind(job)
    .bind(json!({"tasks": [], "compute": compute}))
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((job, version))
}

/// A run queued at `at` (seconds into 2026-12-01) with one ready `sql` attempt per key of `tasks`.
async fn run(
    db: &TestDb,
    w: Workspace,
    (job, version): (Uuid, Uuid),
    at: i32,
    overlap: Option<&str>,
    tasks: &[&str],
) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::now_v7();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
                           run_as_principal, overlap_outcome, queued_at) \
         VALUES ($1, $2, $3, $4, 'j', $5, 'queued', 'cron', $6, $7, \
                 '2026-12-01T00:00:00Z'::timestamptz + make_interval(secs => $8))",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(id)
    .bind(job)
    .bind(version)
    .bind(Uuid::new_v4())
    .bind(overlap)
    .bind(f64::from(at))
    .execute(&mut *tx)
    .await?;
    for task in tasks {
        sqlx::query(
            "INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, \
                                        task_kind, job_version_id, not_before) \
             VALUES ($1, $2, $3, $4, 0, 1, 'pending', 'sql', $5, \
                     '2026-12-01T00:00:00Z'::timestamptz + make_interval(secs => $6))",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(id)
        .bind(task)
        .bind(version)
        .bind(f64::from(at))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(id)
}

fn copy<'a>(db: &'a TestDb, id: u128, cap: i64) -> Dispatch<'a> {
    Dispatch {
        store: &db.store,
        copy: Uuid::from_u128(id),
        kinds: &[TaskKind::Sql],
        placement: &Places,
        workspace_running: cap,
        metrics: uncounted(),
    }
}

fn clean(pass: Pass) -> Result<Pass, Box<dyn Error>> {
    match (&pass.search_failed, pass.failed.is_empty()) {
        (None, true) => Ok(pass),
        _ => Err(format!("{pass:?}").into()),
    }
}

fn noon() -> Result<Timestamp, jiff::Error> {
    "2026-12-01T12:00:00Z".parse()
}

const RUNS: &str = "SELECT concat_ws(' ', state, wait_reason, compute_rule, (started_at IS NOT NULL)::text) FROM runs \
                    ORDER BY queued_at, id";
const ATTEMPTS: &str = "SELECT concat_ws(' ', a.task_key, a.state, a.wait_reason, a.lease_epoch) FROM task_attempts a \
                        JOIN runs r ON r.id = a.run_id ORDER BY r.queued_at, r.id, a.task_key";

#[tokio::test]
async fn a_claim_writes_the_lease_the_compute_and_the_timeline_once() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, None, "a").await?;
    let of = job(&db, w, "shared:etl").await?;
    let id = run(&db, w, of, 0, None, &["load", "other"]).await?;

    let early = clean(
        copy(&db, 1, 100)
            .pass("2026-11-30T00:00:00Z".parse()?, 10)
            .await,
    )?;
    assert!(early.claimed.is_empty(), "{early:?}");

    let before = db_now(&db, w).await?;
    let pass = clean(copy(&db, 1, 100).pass(noon()?, 10).await)?;
    assert_eq!(pass.claimed.len(), 2, "{pass:?}");
    let sessions: HashSet<_> = pass.claimed.iter().map(|c| c.engine_session_id).collect();
    assert_eq!(sessions.len(), 2, "a session of its own per attempt");
    assert!(!sessions.contains(&None));
    let marks: HashSet<_> = sessions
        .iter()
        .flatten()
        .map(|s| krishiv_platform_store::rights_session::mark(*s))
        .collect();
    assert_eq!(
        marks.len(),
        1,
        "both of one principal, with one set of rights"
    );
    assert!(!marks.contains(&None));
    for claim in &pass.claimed {
        assert_eq!((claim.attempt.run_id, claim.lease_epoch), (id, 1));
        assert_eq!((claim.compute_id, claim.job_version_id), (COMPUTE, of.1));
    }
    assert_eq!(texts(&db, w, RUNS).await?, ["running 1 true"]);
    assert_eq!(
        texts_with(
            &db,
            w,
            "SELECT concat_ws(' ', task_key, state, lease_owner, compute_id, \
                    lease_expires_at BETWEEN $1::timestamptz + interval '30 s' \
                                         AND clock_timestamp() + interval '30 s') \
             FROM task_attempts ORDER BY task_key",
            &[&before]
        )
        .await?,
        ["load", "other"].map(|t| format!("{t} running {} {COMPUTE} t", Uuid::from_u128(1)))
    );
    let timeline = "SELECT concat_ws(' ', seq, kind, detail->>'task_key', detail->>'state') FROM job_run_events \
                    ORDER BY seq";
    let want = [
        "1 run.state running",
        "2 task_attempt.state load running",
        "3 task_attempt.state other running",
    ];
    assert_eq!(texts(&db, w, timeline).await?, want);
    assert_eq!(
        texts(
            &db,
            w,
            "SELECT DISTINCT actor->>'system' FROM outbox WHERE subject_type = 'run'"
        )
        .await?,
        ["jobs.dispatch"]
    );
    // Nothing is left for another copy.
    let again = clean(copy(&db, 2, 100).pass(noon()?, 10).await)?;
    assert!(again.claimed.is_empty(), "{again:?}");
    assert_eq!(texts(&db, w, timeline).await?, want);
    Ok(())
}

#[tokio::test]
async fn two_copies_never_claim_one_attempt_twice_nor_pass_the_cap() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, None, "a").await?;
    for at in 0..12 {
        let of = job(&db, w, "auto").await?;
        run(&db, w, of, at, None, &["t"]).await?;
    }
    let (a, b) = (copy(&db, 1, 8), copy(&db, 2, 8));
    let (one, two) = tokio::join!(a.pass(noon()?, 20), b.pass(noon()?, 20));
    let (one, two) = (clean(one)?, clean(two)?);
    let runs: Vec<Uuid> = [&one, &two]
        .iter()
        .flat_map(|p| p.claimed.iter().map(|c| c.attempt.run_id))
        .collect();
    assert_eq!(runs.len(), 8, "{one:?} {two:?}");
    assert_eq!(runs.iter().collect::<HashSet<_>>().len(), 8);
    Ok(())
}

#[tokio::test]
async fn a_run_queued_behind_an_active_one_waits_for_it_in_order() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, None, "a").await?;
    let of = job(&db, w, "auto").await?;
    let first = run(&db, w, of, 0, None, &["t"]).await?;
    run(&db, w, of, 1, Some("queued"), &["t"]).await?;
    run(&db, w, of, 2, Some("queued"), &["t"]).await?;
    let d = copy(&db, 1, 100);

    let pass = clean(d.pass(noon()?, 10).await)?;
    assert_eq!(pass.claimed.len(), 1);
    assert_eq!(pass.claimed[0].attempt.run_id, first);
    let held = [
        "running 1 true",
        "waiting overlap false",
        "waiting overlap false",
    ];
    assert_eq!(texts(&db, w, RUNS).await?, held);
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["t running 1", "t pending overlap 0", "t pending overlap 0"]
    );
    let holder = "SELECT DISTINCT wait_holder FROM runs WHERE state = 'waiting'";
    let by = texts(&db, w, holder).await?;
    assert_eq!(by.len(), 1, "{by:?}");
    assert!(by[0].starts_with("run_"), "{by:?}");

    // A second pass changes nothing and writes no second event.
    assert!(clean(d.pass(noon()?, 10).await)?.claimed.is_empty());
    let events = "SELECT count(*)::text FROM job_run_events WHERE detail->>'state' = 'waiting'";
    assert_eq!(texts(&db, w, events).await?, ["2"]);

    // The first ends: the second starts, the third still waits, now for the second.
    exec(
        &db,
        w,
        "UPDATE runs SET state = 'succeeded' WHERE state = 'running'",
    )
    .await?;
    exec(
        &db,
        w,
        "UPDATE task_attempts SET state = 'succeeded' WHERE state = 'running'",
    )
    .await?;
    assert_eq!(clean(d.pass(noon()?, 10).await)?.claimed.len(), 1);
    assert_eq!(
        texts(&db, w, RUNS).await?,
        [
            "succeeded 1 true",
            "running 1 true",
            "waiting overlap false"
        ]
    );
    assert_ne!(texts(&db, w, holder).await?, by);
    Ok(())
}

#[tokio::test]
async fn the_cap_holds_one_workspace_and_not_its_neighbour() -> TestResult {
    let db = TestDb::new().await?;
    let a = workspace(&db, None, "a").await?;
    let b = workspace(&db, Some(a.org), "b").await?;
    let of = job(&db, a, "auto").await?;
    run(&db, a, of, 0, None, &["t1", "t2", "t3"]).await?;
    let later = job(&db, a, "auto").await?;
    run(&db, a, later, 1, None, &["t"]).await?;
    let other = job(&db, b, "auto").await?;
    run(&db, b, other, 2, None, &["t"]).await?;

    let d = copy(&db, 1, 2);
    assert_eq!(clean(d.pass(noon()?, 10).await)?.claimed.len(), 3);
    // A run with a running attempt stays `running`; one that has not started waits.
    assert_eq!(
        texts(&db, a, RUNS).await?,
        ["running 1 true", "waiting concurrency false"]
    );
    assert_eq!(
        texts(&db, a, ATTEMPTS).await?,
        [
            "t1 running 1",
            "t2 running 1",
            "t3 pending concurrency 0",
            "t pending concurrency 0"
        ]
    );
    assert_eq!(texts(&db, b, RUNS).await?, ["running 1 true"]);

    // A place comes free: the oldest waiting attempt takes it and loses its reason.
    exec(
        &db,
        a,
        "UPDATE task_attempts SET state = 'succeeded' WHERE task_key = 't1'",
    )
    .await?;
    let pass = clean(d.pass(noon()?, 10).await)?;
    assert_eq!(pass.claimed.len(), 1);
    assert_eq!(pass.claimed[0].attempt.task_key, "t3");
    assert_eq!(texts(&db, a, ATTEMPTS).await?[2], "t3 running 1");
    Ok(())
}

#[tokio::test]
async fn one_organization_gets_fifty_a_pass_and_a_copy_never_more_than_its_slots() -> TestResult {
    let db = TestDb::new().await?;
    let (a, b) = (
        workspace(&db, None, "a").await?,
        workspace(&db, None, "b").await?,
    );
    let keys: Vec<String> = (0..260).map(|i| format!("t{i:03}")).collect();
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let of = job(&db, a, "auto").await?;
    run(&db, a, of, 0, None, &keys).await?;
    let of = job(&db, b, "auto").await?;
    run(&db, b, of, 1, None, &["t"]).await?;

    let d = copy(&db, 1, WORKSPACE_RUNNING);
    let few = clean(d.pass(noon()?, 3).await)?;
    let got: Vec<&str> = few
        .claimed
        .iter()
        .map(|c| c.attempt.task_key.as_str())
        .collect();
    assert_eq!(got, ["t000", "t001", "t002"]);
    assert!(clean(d.pass(noon()?, 0).await)?.claimed.is_empty());

    // The other organization's attempt is behind more than a page of this one's.
    let pass = clean(d.pass(noon()?, 200).await)?;
    let of_a = pass.claimed.iter().filter(|c| c.holder.org_id == a.org);
    assert_eq!(of_a.count(), MAX_PER_ORG);
    assert_eq!(pass.claimed.len(), MAX_PER_ORG + 1);
    // Past the bounds nothing is marked: it waits for the next pass only.
    let marked = "SELECT count(*)::text FROM task_attempts WHERE wait_reason IS NOT NULL";
    assert_eq!(texts(&db, a, marked).await?, ["0"]);

    // At the cap the whole queue is marked, over more than one page, and a later pass finds it marked.
    for _ in 0..2 {
        clean(d.pass(noon()?, 200).await)?;
    }
    assert_eq!(
        texts(
            &db,
            a,
            "SELECT concat_ws(' ', state, wait_reason, count(*)) FROM task_attempts \
             GROUP BY state, wait_reason ORDER BY state"
        )
        .await?,
        ["pending concurrency 160", "running 100"]
    );
    Ok(())
}

#[tokio::test]
async fn placement_may_wait_or_fail_and_others_still_start() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, None, "a").await?;
    for (at, compute) in [(0, "shared:full"), (1, "shared:broken"), (2, "auto")] {
        let of = job(&db, w, compute).await?;
        run(&db, w, of, at, None, &["t"]).await?;
    }

    let pass = copy(&db, 1, 100).pass(noon()?, 10).await;
    assert!(pass.search_failed.is_none());
    assert_eq!(pass.claimed.len(), 1);
    assert!(
        matches!(&pass.failed[..], [(_, Failure::Placement { .. })]),
        "{pass:?}"
    );
    assert_eq!(
        texts(&db, w, RUNS).await?,
        [
            "waiting small_job_group_full false",
            "queued false",
            "running 1 true"
        ]
    );
    assert_eq!(
        texts(
            &db,
            w,
            "SELECT wait_holder FROM runs WHERE wait_holder IS NOT NULL"
        )
        .await?,
        ["default"]
    );
    Ok(())
}

#[tokio::test]
async fn a_cancelled_run_a_locked_run_and_an_unknown_kind_are_left_alone() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, None, "a").await?;
    let of = job(&db, w, "auto").await?;
    run(&db, w, of, 0, None, &["asked"]).await?;
    exec(&db, w, "UPDATE runs SET cancel_requested_at = now()").await?;
    run(&db, w, of, 1, None, &["container"]).await?;
    exec(
        &db,
        w,
        "UPDATE task_attempts SET task_kind = 'container' WHERE task_key = 'container'",
    )
    .await?;
    let locked = run(&db, w, of, 2, None, &["locked"]).await?;
    let d = copy(&db, 1, 100);

    // A cancel holds the run's lock: Dispatch does not wait for it.
    let mut cancel = db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE runs SET state = 'cancelled' WHERE id = $1")
        .bind(locked)
        .execute(&mut *cancel)
        .await?;
    assert!(clean(d.pass(noon()?, 10).await)?.claimed.is_empty());
    cancel.commit().await?;
    assert!(clean(d.pass(noon()?, 10).await)?.claimed.is_empty());
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["asked pending 0", "container pending 0", "locked pending 0"]
    );
    Ok(())
}

#[tokio::test]
async fn what_a_deleted_job_left_waiting_ends_and_is_not_tried_again() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, None, "a").await?;
    let of = job(&db, w, "auto").await?;
    let started = run(&db, w, of, 0, None, &["t"]).await?;
    let first = clean(copy(&db, 1, 100).pass(noon()?, 1).await)?;
    assert_eq!(first.claimed.len(), 1);
    // One that started and has another task ready, and two that wait: behind it, and for a place.
    exec(
        &db,
        w,
        "INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, task_kind, \
                                    job_version_id) \
         SELECT org_id, workspace_id, run_id, 'u', 0, 1, 'pending', 'sql', job_version_id FROM task_attempts",
    )
    .await?;
    run(&db, w, of, 1, Some("queued"), &["t", "u"]).await?;
    run(&db, w, of, 2, None, &["t"]).await?;
    exec(&db, w, "DELETE FROM jobs").await?;

    let metrics = Metrics::new();
    let counting = Dispatch {
        metrics: &metrics,
        ..copy(&db, 1, 1)
    };
    let pass = clean(counting.pass(noon()?, 10).await)?;
    assert!(pass.claimed.is_empty());
    assert_counted(
        &metrics,
        &["krishiv_platform_jobs_runs_total{state=\"cancelled\",trigger=\"cron\"} 2"],
    );
    assert_eq!(
        texts(&db, w, RUNS).await?,
        ["running 1 true", "cancelled false", "cancelled false"]
    );
    let ended = "SELECT DISTINCT concat_ws(' ', task_key, state) FROM task_attempts ORDER BY 1";
    assert_eq!(
        texts(&db, w, ended).await?,
        ["t cancelled", "t running", "u cancelled"]
    );
    let why = "SELECT concat_ws(' ', detail->>'state', detail->>'reason') FROM job_run_events \
               WHERE kind = 'run.state' ORDER BY run_id, seq";
    let told = ["running", "cancelled job_deleted", "cancelled job_deleted"];
    assert_eq!(texts(&db, w, why).await?, told);
    // A run that had started, with nothing running: a retry was left.
    exec(
        &db,
        w,
        "UPDATE task_attempts SET state = 'pending', lease_owner = NULL, engine_session_id = NULL \
         WHERE state = 'running'",
    )
    .await?;
    clean(copy(&db, 1, 100).pass(noon()?, 10).await)?;
    let state = texts(&db, w, RUNS).await?;
    assert_eq!(
        state.first().map(String::as_str),
        Some("failed 1 true"),
        "{started}"
    );
    Ok(())
}

#[tokio::test]
async fn the_wait_of_an_attempt_is_counted_from_when_it_was_due() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, None, "a").await?;
    let of = job(&db, w, "auto").await?;
    run(&db, w, of, 0, None, &["after", "root"]).await?;
    // The run was written a minute ago for a fire of two hours ago; `after` became due 100 seconds ago. The buckets
    // leave each wait minutes of slack.
    for sql in [
        "UPDATE runs SET queued_at = clock_timestamp() - interval '1 minute', \
                         fire_time = clock_timestamp() - interval '2 hours'",
        "UPDATE task_attempts SET not_before = (SELECT queued_at FROM runs) WHERE task_key = 'root'",
        "UPDATE task_attempts SET not_before = clock_timestamp() - interval '100 seconds' WHERE task_key = 'after'",
    ] {
        exec(&db, w, sql).await?;
    }
    let metrics = Metrics::new();
    let counting = Dispatch {
        metrics: &metrics,
        ..copy(&db, 1, 100)
    };
    let pass = clean(counting.pass(Timestamp::now(), 10).await)?;
    assert_eq!(pass.claimed.len(), 2, "{pass:?}");
    let name = "krishiv_platform_jobs_dispatch_latency_seconds";
    assert_counted(
        &metrics,
        &[
            &format!("{name}_bucket{{le=\"10\"}} 0"),
            &format!("{name}_bucket{{le=\"60\"}} 0"),
            &format!("{name}_bucket{{le=\"300\"}} 1"),
            &format!("{name}_count 2"),
        ],
    );
    Ok(())
}

#[tokio::test]
async fn the_wait_of_a_backfill_run_is_not_counted_from_its_step() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, None, "a").await?;
    let of = job(&db, w, "auto").await?;
    run(&db, w, of, 0, None, &["root"]).await?;
    for sql in [
        "UPDATE runs SET trigger_kind = 'backfill', queued_at = clock_timestamp() - interval '1 second', \
                         fire_time = clock_timestamp() - interval '2 hours'",
        "UPDATE task_attempts SET not_before = (SELECT queued_at FROM runs)",
    ] {
        exec(&db, w, sql).await?;
    }
    let metrics = Metrics::new();
    let counting = Dispatch {
        metrics: &metrics,
        ..copy(&db, 1, 100)
    };
    let pass = clean(counting.pass(Timestamp::now(), 10).await)?;
    assert_eq!(pass.claimed.len(), 1, "{pass:?}");
    let name = "krishiv_platform_jobs_dispatch_latency_seconds";
    assert_counted(
        &metrics,
        &[
            &format!("{name}_bucket{{le=\"300\"}} 1"),
            &format!("{name}_count 1"),
        ],
    );
    Ok(())
}

#[tokio::test]
async fn every_holders_live_work_is_claimed_before_a_backfill() -> TestResult {
    let db = TestDb::new().await?;
    let a = workspace(&db, None, "a").await?;
    let b = workspace(&db, None, "b").await?;
    let (of_a, of_b) = (
        job(&db, a, "shared:etl").await?,
        job(&db, b, "shared:etl").await?,
    );
    let first = run(&db, a, of_a, 0, None, &["load"]).await?;
    let other = run(&db, b, of_b, 1, None, &["load"]).await?;
    let backfill = run(&db, a, of_a, 2, None, &["load"]).await?;
    let mark = "UPDATE runs SET priority = 'backfill' WHERE id = $1::uuid";
    exec_with(&db, a, mark, &[&backfill.to_string()]).await?;

    let pass = clean(copy(&db, 1, 100).pass(noon()?, 2).await)?;
    let claimed: Vec<Uuid> = pass.claimed.iter().map(|c| c.attempt.run_id).collect();
    assert_eq!(claimed, [first, other]);
    Ok(())
}

#[tokio::test]
async fn a_run_past_the_compute_policy_ends_failed_with_its_class() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, None, "a").await?;
    let of = job(&db, w, "shared:over-policy").await?;
    run(&db, w, of, 0, None, &["load"]).await?;

    let pass = clean(copy(&db, 1, 100).pass(noon()?, 10).await)?;
    assert!(pass.claimed.is_empty(), "{pass:?}");
    let timeline = "SELECT concat_ws(' ', seq, kind, detail->>'state', detail->>'reason', detail->>'error_class') \
                    FROM job_run_events ORDER BY seq";
    assert_eq!(
        texts(&db, w, timeline).await?,
        [
            "1 task_attempt.state failed KRISHIV_COMPUTE_POLICY_VIOLATION",
            "2 run.state failed compute_policy",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_run_refused_its_compute_ends_failed_and_is_not_asked_about_again() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, None, "a").await?;
    let of = job(&db, w, "shared:refused").await?;
    run(&db, w, of, 0, None, &["load", "other"]).await?;

    // Under a full workspace too: no wait ends a refusal.
    let pass = clean(copy(&db, 1, 0).pass(noon()?, 10).await)?;
    assert!(pass.claimed.is_empty(), "{pass:?}");
    assert_eq!(texts(&db, w, RUNS).await?, ["failed false"]);
    assert_eq!(
        texts(
            &db,
            w,
            "SELECT concat_ws(' ', task_key, state, error_class, error_message) FROM task_attempts ORDER BY task_key"
        )
        .await?,
        ["load", "other"].map(|t| format!("{t} failed KRISHIV_JOB_RUN_AS_NOT_ALLOWED no RUN"))
    );
    let timeline = "SELECT concat_ws(' ', seq, kind, detail->>'state', detail->>'reason', detail->>'error_class') \
                    FROM job_run_events ORDER BY seq";
    let events = texts(&db, w, timeline).await?;
    assert_eq!(
        events,
        [
            "1 task_attempt.state failed KRISHIV_JOB_RUN_AS_NOT_ALLOWED",
            "2 task_attempt.state failed KRISHIV_JOB_RUN_AS_NOT_ALLOWED",
            "3 run.state failed run_as_not_allowed",
        ]
    );

    clean(copy(&db, 1, 100).pass(noon()?, 10).await)?;
    assert_eq!(texts(&db, w, timeline).await?, events);
    Ok(())
}
