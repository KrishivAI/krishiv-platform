// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Reaper on a real Postgres: the
//! take-over of lapsed leases, the end of work that is gone, and the hold of its retry.

use std::error::Error;

use krishiv_platform_jobs::executor::{Ended, Lease};
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_jobs::outcome::End;
use krishiv_platform_jobs::reaper::{Confirm, Confirmed, Gone, Pass, Reaper, Taken};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use serde_json::json;
use uuid::Uuid;

#[path = "common/clock.rs"]
mod clock;
mod common;
#[path = "common/run.rs"]
mod run;

use clock::db_now;
use common::{TestResult, Workspace, assert_counted, exec, texts, texts_with, uncounted};
use run::{ATTEMPTS, COPY, RUN, RUN_EVENTS, after, claim, claim_one, executor, failure, run, sql};

const OTHER: Uuid = Uuid::from_u128(2);
const LOST: &str = "KRISHIV_JOB_LEASE_LOST";
/// The attempts with their leases; the last column says a lease ends 30 s or more after `since`, the database's
/// time before it was written.
const LEASES: &str = "SELECT concat_ws(' ', attempt, state, wait_reason, lease_owner IS NOT NULL, \
                                       lease_expires_at >= $1::timestamptz + interval '30 s') \
                      FROM task_attempts ORDER BY attempt";

fn reaper(db: &TestDb, copy: Uuid) -> Reaper<'_> {
    Reaper {
        store: &db.store,
        copy,
        kinds: &[TaskKind::Sql],
        metrics: uncounted(),
    }
}

/// Puts every lease far ahead, so that what expects one to be held does not depend on how long the test takes.
async fn hold_leases(db: &TestDb, w: Workspace) -> TestResult {
    exec(
        db,
        w,
        "UPDATE task_attempts SET lease_expires_at = clock_timestamp() + interval '1 hour' \
         WHERE lease_expires_at IS NOT NULL",
    )
    .await
}

async fn lapse(db: &TestDb, w: Workspace) -> TestResult {
    exec(
        db,
        w,
        "UPDATE task_attempts SET lease_expires_at = clock_timestamp() - interval '1 s' \
         WHERE lease_expires_at IS NOT NULL",
    )
    .await
}

fn taken(pass: Pass) -> Result<Vec<Taken>, Box<dyn Error>> {
    if pass.search_failed.is_some() || !pass.failed.is_empty() {
        return Err(format!("{pass:?}").into());
    }
    Ok(pass.taken)
}

/// The one retry that `gone` holds back.
fn held(gone: Gone) -> Result<Confirm, Box<dyn Error>> {
    match gone {
        Gone::Retry(confirm) => Ok(*confirm),
        other => Err(format!("{other:?}").into()),
    }
}

#[tokio::test]
async fn a_lapsed_attempt_goes_on_under_the_copy_that_takes_it_over() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    let since = db_now(&db, w).await?;
    let old = claim_one(&db).await?;
    hold_leases(&db, w).await?;
    assert!(taken(reaper(&db, OTHER).pass(10).await)?.is_empty(), "held");
    exec(
        &db,
        w,
        "UPDATE task_attempts SET query_ids = '{q1}', statement_index = 0, executor_ref = 'r'",
    )
    .await?;
    lapse(&db, w).await?;
    let no_executor = Reaper {
        kinds: &[TaskKind::Python],
        ..reaper(&db, OTHER)
    };
    assert!(taken(no_executor.pass(10).await)?.is_empty());
    assert!(taken(reaper(&db, OTHER).pass(0).await)?.is_empty());

    let got = taken(reaper(&db, OTHER).pass(10).await)?;
    let [Taken::Watch { claim: new, work }] = got.as_slice() else {
        return Err(format!("{got:?}").into());
    };
    assert_eq!(new.lease_epoch, old.lease_epoch + 1);
    assert_eq!(new.engine_session_id, old.engine_session_id);
    assert_eq!(new.compute_id, old.compute_id);
    assert_eq!(work.attempt, old.attempt);
    assert_eq!(work.open_session, old.engine_session_id);
    assert_eq!(work.query_ids, ["q1"]);
    assert_eq!(work.statement_index, Some(0));
    assert_eq!(work.executor_ref.as_deref(), Some("r"));
    assert_eq!(
        texts_with(&db, w, LEASES, &[&since]).await?,
        ["1 running t t"]
    );

    // The old holder writes nothing more; the new one is an executor like any other.
    assert_eq!(executor(&db).renew(&old).await?, Lease::TakenOver);
    let gone = reaper(&db, COPY).work_gone(&old, failure(LOST)).await?;
    assert_eq!(gone, Gone::TakenOver);
    let mut other = executor(&db);
    other.copy = OTHER;
    assert_eq!(other.renew(new).await?, Lease::Held);
    assert_eq!(other.end(new, &End::Succeeded).await?, Ended::Written);
    assert_eq!(texts(&db, w, RUN).await?, ["succeeded t"]);
    lapse(&db, w).await?;
    assert!(taken(reaper(&db, OTHER).pass(10).await)?.is_empty(), "over");
    Ok(())
}

#[tokio::test]
async fn two_copies_share_the_lapsed_attempts_and_a_copy_stops_at_its_slots() -> TestResult {
    let (db, w) = run(json!([sql("a"), sql("b"), sql("c")])).await?;
    claim(&db).await?;
    lapse(&db, w).await?;
    assert_eq!(taken(reaper(&db, OTHER).pass(1).await)?.len(), 1);
    let (one, two) = (reaper(&db, COPY), reaper(&db, OTHER));
    let (one, two) = tokio::join!(one.pass(10), two.pass(10));
    // A copy that meets the other's lock takes nothing; nothing is taken twice.
    let total = taken(one)?.len() + taken(two)?.len();
    assert_eq!(total, 2);
    let epochs = "SELECT lease_epoch::text FROM task_attempts";
    assert_eq!(texts(&db, w, epochs).await?, ["2", "2", "2"]);
    Ok(())
}

/// The statement may still commit after its copy is gone, so nothing may run beside it.
#[tokio::test]
async fn a_lost_attempt_with_a_sent_statement_gets_no_retry() -> TestResult {
    let mut task = sql("a");
    task["retries"] = json!(2);
    let (db, w) = run(json!([task])).await?;
    let first = claim_one(&db).await?;
    exec(
        &db,
        w,
        "UPDATE task_attempts SET query_ids = '{q1}', statement_index = 0",
    )
    .await?;
    let gone = reaper(&db, COPY).work_gone(&first, failure(LOST)).await?;
    assert_eq!(gone, Gone::Ended);
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 failed KRISHIV_JOB_LEASE_LOST"]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);
    Ok(())
}

#[tokio::test]
async fn a_lost_attempts_retry_waits_until_its_work_is_gone() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    let since = db_now(&db, w).await?;
    let first = claim_one(&db).await?;
    let copy = reaper(&db, COPY);
    let confirm = held(copy.work_gone(&first, failure(LOST)).await?)?;
    assert_eq!(confirm.work.attempt, first.attempt);
    assert_eq!(confirm.work.open_session, first.engine_session_id);
    assert!(confirm.work.query_ids.is_empty());
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 lost KRISHIV_JOB_LEASE_LOST", "a 2 waiting"]
    );

    // An unreachable compute: the run goes on waiting, and no pass takes the hold or claims the retry.
    for _ in 0..3 {
        exec(
            &db,
            w,
            "UPDATE task_attempts SET lease_expires_at = clock_timestamp() + interval '1 s' WHERE attempt = 2",
        )
        .await?;
        assert_eq!(copy.confirm(&confirm, false).await?, Confirmed::Waiting);
        assert_eq!(
            texts_with(&db, w, LEASES, &[&since]).await?,
            ["1 lost t", "2 waiting compute_unreachable t t"]
        );
        hold_leases(&db, w).await?;
        assert!(taken(reaper(&db, OTHER).pass(10).await)?.is_empty());
        assert!(claim(&db).await?.is_empty());
    }
    assert_eq!(
        texts_with(&db, w, LEASES, &[&since]).await?,
        ["1 lost t", "2 waiting compute_unreachable t t"]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["running f"]);

    assert_eq!(copy.confirm(&confirm, true).await?, Confirmed::Ready);
    assert_eq!(
        texts_with(&db, w, LEASES, &[&since]).await?,
        ["1 lost t", "2 pending f"]
    );
    assert_eq!(copy.confirm(&confirm, true).await?, Confirmed::TakenOver);
    let second = claim_one(&db).await?;
    assert_eq!(second.attempt.attempt, 2);
    assert!(second.lease_epoch > confirm.lease_epoch);
    executor(&db).end(&second, &End::Succeeded).await?;
    assert_eq!(texts(&db, w, RUN).await?, ["succeeded t"]);
    let moves = "SELECT concat_ws(' ', detail->>'attempt', detail->>'state') FROM job_run_events \
                 WHERE kind = 'task_attempt.state' ORDER BY seq";
    assert_eq!(
        texts(&db, w, moves).await?,
        [
            "1 running",
            "1 lost",
            "2 pending",
            "2 running",
            "2 succeeded"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_next_copy_finishes_a_confirmation_and_makes_no_third_attempt() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    let first = claim_one(&db).await?;
    let died = held(reaper(&db, COPY).work_gone(&first, failure(LOST)).await?)?;
    lapse(&db, w).await?;
    let copy = reaper(&db, OTHER);
    let got = taken(copy.pass(10).await)?;
    let [Taken::Confirm(confirm)] = got.as_slice() else {
        return Err(format!("{got:?}").into());
    };
    assert_eq!(confirm.retry, died.retry);
    // The same work, under the lease of the copy that took it over.
    let mut under_the_new_lease = died.work.clone();
    let lease = under_the_new_lease.lease.as_mut().ok_or("no lease")?;
    lease.epoch += 1;
    assert_eq!(confirm.work, under_the_new_lease);
    assert_eq!(
        reaper(&db, COPY).confirm(&died, true).await?,
        Confirmed::TakenOver
    );
    assert!(claim(&db).await?.is_empty(), "not confirmed yet");
    assert_eq!(copy.confirm(confirm, true).await?, Confirmed::Ready);
    claim_one(&db).await?;
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 lost KRISHIV_JOB_LEASE_LOST", "a 2 running"]
    );
    Ok(())
}

#[tokio::test]
async fn an_attempt_with_a_finished_statement_uses_a_retry() -> TestResult {
    let mut a = sql("a");
    a["retries"] = json!(1);
    let (db, w) = run(json!([a])).await?;
    let since = db_now(&db, w).await?;
    let copy = reaper(&db, COPY);
    let first = claim_one(&db).await?;
    // The first statement's outcome is recorded and the second was not started.
    exec(
        &db,
        w,
        "INSERT INTO job_run_events (org_id, workspace_id, run_id, seq, kind, detail) \
         SELECT org_id, workspace_id, run_id, 100, 'task_attempt.statement', \
                jsonb_build_object('task_key', task_key, 'repair_pass', repair_pass, 'attempt', attempt, 'statement', 0) \
         FROM task_attempts",
    )
    .await?;
    let confirm = held(copy.work_gone(&first, failure(LOST)).await?)?;
    assert_eq!(copy.confirm(&confirm, true).await?, Confirmed::Ready);
    let backoff = "SELECT (not_before >= $1::timestamptz + interval '27 s')::text \
                   FROM task_attempts WHERE attempt = 2";
    assert_eq!(texts_with(&db, w, backoff, &[&since]).await?, ["true"]);

    let second = claim_one(&db).await?;
    // The first attempt's recorded statement is not the second's: the second, in its first statement, is lost.
    exec(
        &db,
        w,
        "UPDATE task_attempts SET statement_index = 0 WHERE attempt = 2",
    )
    .await?;
    let confirm = held(copy.work_gone(&second, failure(LOST)).await?)?;
    assert_eq!(copy.confirm(&confirm, true).await?, Confirmed::Ready);
    // An attempt whose own second statement was started has finished one.
    let third = claim_one(&db).await?;
    exec(
        &db,
        w,
        "UPDATE task_attempts SET statement_index = 1 WHERE attempt = 3",
    )
    .await?;
    assert_eq!(copy.work_gone(&third, failure(LOST)).await?, Gone::Ended);
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        [
            "a 1 failed KRISHIV_JOB_LEASE_LOST",
            "a 2 lost KRISHIV_JOB_LEASE_LOST",
            "a 3 failed KRISHIV_JOB_LEASE_LOST"
        ]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);
    Ok(())
}

#[tokio::test]
async fn a_cancel_ends_a_held_retry_though_the_compute_is_unreachable() -> TestResult {
    let (db, w) = run(json!([sql("a"), after("b", &["a"])])).await?;
    let first = claim_one(&db).await?;
    let metrics = Metrics::new();
    let copy = Reaper {
        metrics: &metrics,
        ..reaper(&db, COPY)
    };
    let confirm = held(copy.work_gone(&first, failure(LOST)).await?)?;
    assert_eq!(metrics.render(), "", "the run goes on");
    exec(&db, w, "UPDATE runs SET cancel_requested_at = now()").await?;
    assert_eq!(copy.confirm(&confirm, false).await?, Confirmed::Cancelled);
    assert_counted(
        &metrics,
        &[
            "krishiv_platform_jobs_runs_total{state=\"cancelled\",trigger=\"manual\"} 1",
            "krishiv_platform_jobs_run_duration_seconds_count 1",
        ],
    );
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 lost KRISHIV_JOB_LEASE_LOST", "a 2 cancelled"]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["cancelled t"]);
    assert_eq!(
        texts(&db, w, RUN_EVENTS).await?,
        ["running", "cancelling", "cancelled"]
    );
    // Nothing confirmed the old session closed, so its close is still owed.
    let open = "SELECT attempt::text FROM task_attempts \
                WHERE engine_session_id IS NOT NULL AND session_closed_at IS NULL";
    assert_eq!(texts(&db, w, open).await?, ["1"]);
    Ok(())
}

#[tokio::test]
async fn a_task_the_reaper_fails_and_one_that_ends_start_the_next_one_once() -> TestResult {
    let mut c = after("c", &["a", "b"]);
    c["run_if"] = json!("any_failed");
    let (db, w) = run(json!([sql("a"), sql("b"), c])).await?;
    let claims = claim(&db).await?;
    let [a, b] = claims.as_slice() else {
        return Err(format!("{claims:?}").into());
    };
    exec(&db, w, "UPDATE task_attempts SET statement_index = 1").await?;
    let (copy, executor) = (reaper(&db, COPY), executor(&db));
    let (gone, ended) = tokio::join!(
        copy.work_gone(a, failure(LOST)),
        executor.end(b, &End::Succeeded)
    );
    assert_eq!((gone?, ended?), (Gone::Ended, Ended::Written));
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        [
            "a 1 failed KRISHIV_JOB_LEASE_LOST",
            "b 1 succeeded",
            "c 1 pending"
        ]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["running f"]);
    Ok(())
}

/// The answer `TakenOver` comes after the run's lock is given back: Dispatch skips a locked run, so a lock that outlives
/// the answer would cost the run a pass.
#[tokio::test]
async fn a_call_that_lost_its_lease_leaves_no_lock_behind() -> TestResult {
    let (db, _w) = run(json!([sql("a")])).await?;
    let mut other = db.connect_admin().await?;
    let mut free = async || {
        sqlx::query("SELECT id FROM runs FOR UPDATE NOWAIT")
            .execute(&mut other)
            .await
            .map(|rows| rows.rows_affected())
    };
    let claimed = claim_one(&db).await?;
    let mut stale = claimed.clone();
    stale.lease_epoch += 1;
    let copy = reaper(&db, COPY);
    for _ in 0..20 {
        let ended = executor(&db).end(&stale, &End::Succeeded).await?;
        assert_eq!((ended, free().await?), (Ended::TakenOver, 1));
        let gone = copy.work_gone(&stale, failure(LOST)).await?;
        assert_eq!((gone, free().await?), (Gone::TakenOver, 1));
    }
    let mut confirm = held(copy.work_gone(&claimed, failure(LOST)).await?)?;
    confirm.lease_epoch += 1;
    for _ in 0..20 {
        let confirmed = copy.confirm(&confirm, true).await?;
        assert_eq!((confirmed, free().await?), (Confirmed::TakenOver, 1));
    }
    Ok(())
}
