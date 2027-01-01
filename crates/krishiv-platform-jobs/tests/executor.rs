// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The executor's writes on a real Postgres:
//! renewal, the fence, and the outcome transaction with its retries, downstream tasks, cancels and the run's end.

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_jobs::dispatch::Claim;
use krishiv_platform_jobs::executor::{Ended, Executor, Lease};
use krishiv_platform_jobs::ingest_loads::{self, FileVersion, Issued};
use krishiv_platform_jobs::ingest_streams::{self, State, Stream};
use krishiv_platform_jobs::outcome::{End, Failure};
use krishiv_platform_loads::definition::Mode;
use krishiv_platform_loads::load::{Load, Position, Range, Settings, SourceKey};
use krishiv_platform_telemetry::metrics::Metrics;
use serde_json::json;
use uuid::Uuid;

#[path = "common/clock.rs"]
mod clock;
mod common;
#[path = "common/run.rs"]
mod run;

use clock::db_now;
use common::{TestResult, assert_counted, exec, texts, texts_with};
use run::{
    ATTEMPTS, RUN, RUN_EVENTS, after, claim, claim_at, claim_one, executor, failure, run, sql,
};

#[tokio::test]
async fn a_success_starts_what_follows_and_the_last_one_ends_the_run() -> TestResult {
    let (db, w) = run(json!([sql("a"), after("b", &["a"])])).await?;
    let a = claim_one(&db).await?;
    assert_eq!(
        executor(&db).end(&a, &End::Succeeded).await?,
        Ended::Written
    );
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 succeeded", "b 1 pending"]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["running f"]);
    let b = claim_one(&db).await?;
    assert_eq!(
        executor(&db).end(&b, &End::Succeeded).await?,
        Ended::Written
    );
    assert_eq!(texts(&db, w, RUN).await?, ["succeeded t"]);
    assert_eq!(texts(&db, w, RUN_EVENTS).await?, ["running", "succeeded"]);
    // Every timeline row has its outbox event, under the same number.
    let unmatched = "SELECT e.seq::text FROM job_run_events e FULL JOIN outbox o \
                     ON o.subject_id = e.run_id AND o.seq = e.seq AND o.type = e.kind \
                     WHERE e.seq IS NULL OR o.seq IS NULL";
    assert!(texts(&db, w, unmatched).await?.is_empty());
    // An ended attempt has no lease to take over, and a repeat writes nothing.
    let leases = "SELECT task_key FROM task_attempts WHERE lease_expires_at IS NOT NULL";
    assert!(texts(&db, w, leases).await?.is_empty());
    let again = executor(&db).end(&b, &End::Failed(failure("X"))).await?;
    assert_eq!(again, Ended::TakenOver);
    assert_eq!(texts(&db, w, RUN_EVENTS).await?, ["running", "succeeded"]);
    Ok(())
}

#[tokio::test]
async fn two_tasks_that_end_at_once_start_the_next_one_once() -> TestResult {
    let (db, w) = run(json!([sql("a"), sql("b"), after("c", &["a", "b"])])).await?;
    let claims = claim(&db).await?;
    let [a, b] = claims.as_slice() else {
        return Err(format!("{claims:?}").into());
    };
    let executor = executor(&db);
    let (a, b) = tokio::join!(
        executor.end(a, &End::Succeeded),
        executor.end(b, &End::Succeeded)
    );
    assert_eq!((a?, b?), (Ended::Written, Ended::Written));
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 succeeded", "b 1 succeeded", "c 1 pending"]
    );
    Ok(())
}

#[tokio::test]
async fn a_retry_waits_for_its_backoff_and_the_close_of_the_earlier_session() -> TestResult {
    let mut a = sql("a");
    a["retries"] = json!(1);
    let (db, w) = run(json!([a, after("b", &["a"])])).await?;
    let first = claim_one(&db).await?;
    let failed = End::Failed(failure("DIVIDE_BY_ZERO"));
    let before = db_now(&db, w).await?;
    executor(&db).end(&first, &failed).await?;
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 failed DIVIDE_BY_ZERO", "a 2 pending"]
    );
    let wait = "SELECT (not_before BETWEEN $1::timestamptz + interval '27 s' \
                                       AND clock_timestamp() + interval '30 s')::text \
                FROM task_attempts WHERE attempt = 2";
    assert_eq!(texts_with(&db, w, wait, &[&before]).await?, ["true"]);
    let deadline = texts(
        &db,
        w,
        "SELECT (extract(epoch FROM not_before) * 1000000)::bigint::text FROM task_attempts WHERE attempt = 2",
    )
    .await?;
    let deadline = Timestamp::from_microsecond(deadline.first().ok_or("no deadline")?.parse()?)?;

    assert!(claim(&db).await?.is_empty(), "the session is open");
    executor(&db).session_closed(&first).await?;
    let margin = SignedDuration::from_millis(1);
    assert!(
        claim_at(&db, deadline - margin).await?.is_empty(),
        "backing off"
    );
    let claims = claim_at(&db, deadline + margin).await?;
    let [second] = claims.as_slice() else {
        return Err(format!("{claims:?}").into());
    };
    assert_eq!(second.attempt.attempt, 2);
    assert_ne!(second.engine_session_id, first.engine_session_id);

    let timed_out = End::TimedOut(failure("KRISHIV_JOB_TIMEOUT"));
    executor(&db).end(second, &timed_out).await?;
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        [
            "a 1 failed DIVIDE_BY_ZERO",
            "a 2 timed_out KRISHIV_JOB_TIMEOUT",
            "b 1 upstream_failed"
        ]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);
    // The message may hold a row's value: it stays on the attempt.
    // A run id is random letters and digits, so it is left out of the search.
    let told = "SELECT data::text FROM outbox WHERE (data::jsonb - 'run_id')::text LIKE '%why%' \
                UNION ALL SELECT detail::text FROM job_run_events WHERE detail::text LIKE '%why%'";
    assert!(texts(&db, w, told).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_lost_attempt_comes_back_three_times_without_a_retry() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    for _ in 0..4 {
        let claim = claim_one(&db).await?;
        let lost = End::Lost(failure("KRISHIV_JOB_SESSION_LOST"));
        executor(&db).end(&claim, &lost).await?;
        executor(&db).session_closed(&claim).await?;
    }
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        [
            "a 1 lost KRISHIV_JOB_SESSION_LOST",
            "a 2 lost KRISHIV_JOB_SESSION_LOST",
            "a 3 lost KRISHIV_JOB_SESSION_LOST",
            "a 4 failed KRISHIV_JOB_SESSION_LOST"
        ]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);
    Ok(())
}

#[tokio::test]
async fn a_lease_taken_over_stops_every_write_of_the_old_holder() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    let old = claim_one(&db).await?;
    exec(
        &db,
        w,
        "UPDATE task_attempts SET lease_expires_at = clock_timestamp() + interval '1 s'",
    )
    .await?;
    let before = db_now(&db, w).await?;
    assert_eq!(executor(&db).renew(&old).await?, Lease::Held);
    let renewed =
        "SELECT (lease_expires_at >= $1::timestamptz + interval '30 s')::text FROM task_attempts";
    assert_eq!(texts_with(&db, w, renewed, &[&before]).await?, ["true"]);
    // As the Reaper does it; the same copy may take its own lapsed attempt over.
    exec(
        &db,
        w,
        "UPDATE task_attempts SET lease_epoch = lease_epoch + 1",
    )
    .await?;
    assert_eq!(executor(&db).renew(&old).await?, Lease::TakenOver);
    assert_eq!(
        executor(&db).end(&old, &End::Succeeded).await?,
        Ended::TakenOver
    );
    let new = Claim {
        lease_epoch: old.lease_epoch + 1,
        ..old
    };
    let metrics = Metrics::new();
    let other = Executor {
        store: &db.store,
        copy: Uuid::from_u128(2),
        metrics: &metrics,
    };
    assert_eq!(other.end(&new, &End::Succeeded).await?, Ended::TakenOver);
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 running"]);
    assert_eq!(metrics.render(), "", "an end that is not written");
    let holder = Executor {
        metrics: &metrics,
        ..executor(&db)
    };
    assert_eq!(holder.end(&new, &End::Succeeded).await?, Ended::Written);
    assert_counted(
        &metrics,
        &["krishiv_platform_jobs_runs_total{state=\"succeeded\",trigger=\"manual\"} 1"],
    );
    assert_eq!(texts(&db, w, RUN).await?, ["succeeded t"]);
    Ok(())
}

#[tokio::test]
async fn a_cancel_ends_what_waits_and_the_run_with_its_last_task() -> TestResult {
    let mut a = sql("a");
    a["retries"] = json!(3);
    let (db, w) = run(json!([a, sql("b"), sql("c"), after("d", &["a"])])).await?;
    // `c` is not started: it waits, as a retry would.
    exec(
        &db,
        w,
        "UPDATE task_attempts SET not_before = now() + interval '2 hours' WHERE task_key = 'c'",
    )
    .await?;
    let claims = claim(&db).await?;
    let [a, b] = claims.as_slice() else {
        return Err(format!("{claims:?}").into());
    };
    exec(&db, w, "UPDATE runs SET cancel_requested_at = now()").await?;
    assert_eq!(executor(&db).renew(a).await?, Lease::CancelRequested);
    // A failure next to the cancel is not retried.
    executor(&db).end(a, &End::Failed(failure("X"))).await?;
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 failed X", "b 1 running", "c 1 cancelled"]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["cancelling f"]);
    executor(&db).end(b, &End::Cancelled).await?;
    assert_eq!(texts(&db, w, RUN).await?, ["cancelled t"]);
    assert_eq!(
        texts(&db, w, RUN_EVENTS).await?,
        ["running", "cancelling", "cancelled"]
    );
    Ok(())
}

#[tokio::test]
async fn a_run_whose_job_was_deleted_ends_with_its_last_attempt() -> TestResult {
    let (db, w) = run(json!([sql("a"), after("b", &["a"])])).await?;
    let a = claim_one(&db).await?;
    exec(&db, w, "DELETE FROM jobs").await?;
    executor(&db).end(&a, &End::Succeeded).await?;
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);
    assert_eq!(
        texts(&db, w, RUN_EVENTS).await?,
        ["running", "failed job_deleted"]
    );
    Ok(())
}

#[tokio::test]
async fn a_run_another_transaction_ended_is_left_as_it_is() -> TestResult {
    let (db, w) = run(json!([sql("a"), after("b", &["a"])])).await?;
    let a = claim_one(&db).await?;
    exec(
        &db,
        w,
        "UPDATE runs SET state = 'timed_out', ended_at = now()",
    )
    .await?;
    executor(&db).end(&a, &End::Succeeded).await?;
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 succeeded"]);
    assert_eq!(texts(&db, w, RUN).await?, ["timed_out t"]);
    assert_eq!(texts(&db, w, RUN_EVENTS).await?, ["running"]);
    Ok(())
}

#[tokio::test]
async fn a_load_row_is_written_once_and_only_by_the_holder() -> TestResult {
    let (db, _) = run(json!([sql("a")])).await?;
    let claim = claim_one(&db).await?;
    let executor = executor(&db);
    let table = Uuid::from_u128(7);
    let source = SourceKey {
        connection: Uuid::from_u128(8),
        remote: "public.orders".into(),
    };
    let full = Load {
        number: 1,
        settings: Settings {
            mode: Mode::Full,
            cursor: None,
        },
        range: Range {
            from: None,
            to: None,
            replace: true,
        },
        run: Uuid::from_u128(9),
        base: None,
    };
    let merge = Load {
        number: 2,
        settings: Settings {
            mode: Mode::Merge,
            cursor: Some("updated_at".into()),
        },
        range: Range {
            from: Some(Position::Number(i128::MIN)),
            to: Some(Position::Time(1_800_000_000_000_000)),
            replace: false,
        },
        run: Uuid::from_u128(10),
        base: Some(-4),
    };
    let stale = Claim {
        lease_epoch: claim.lease_epoch + 1,
        ..claim.clone()
    };
    let file = FileVersion {
        id: Uuid::from_u128(12),
        version: "s3".into(),
    };
    assert!(!ingest_loads::issue(&executor, &stale, table, &source, &full, Some(&file)).await?);
    assert!(ingest_loads::issue(&executor, &claim, table, &source, &merge, None).await?);
    assert!(ingest_loads::issue(&executor, &claim, table, &source, &full, Some(&file)).await?);
    let taken = Load {
        run: Uuid::from_u128(11),
        ..merge.clone()
    };
    assert!(!ingest_loads::issue(&executor, &claim, table, &source, &taken, None).await?);
    assert_eq!(
        ingest_loads::issued(&executor, &claim, table, &source).await?,
        [
            Issued {
                load: full,
                file: Some(file)
            },
            Issued {
                load: merge,
                file: None
            }
        ]
    );
    let other = SourceKey {
        remote: "public.lines".into(),
        ..source
    };
    assert_eq!(
        ingest_loads::issued(&executor, &claim, table, &other).await?,
        []
    );
    Ok(())
}

#[tokio::test]
async fn a_stream_row_follows_one_statement_and_is_written_only_by_the_holder() -> TestResult {
    let (db, _) = run(json!([sql("a")])).await?;
    let claim = claim_one(&db).await?;
    let executor = executor(&db);
    let stale = Claim {
        lease_epoch: claim.lease_epoch + 1,
        ..claim.clone()
    };
    let (first, second) = (Uuid::from_u128(1), Uuid::from_u128(2));
    assert!(!ingest_streams::sending(&executor, &stale, "orders", first).await?);
    assert!(ingest_streams::sending(&executor, &claim, "orders", first).await?);
    // A copy that goes on with the attempt sends a new statement in place of the one it cancelled.
    assert!(ingest_streams::sending(&executor, &claim, "orders", second).await?);
    assert!(!ingest_streams::ended(&executor, &claim, "orders", first, Ok(Some(3))).await?);
    assert!(!ingest_streams::ended(&executor, &stale, "orders", second, Ok(Some(3))).await?);
    assert!(ingest_streams::ended(&executor, &claim, "orders", second, Ok(Some(3))).await?);
    // What committed stays committed.
    assert!(!ingest_streams::sending(&executor, &claim, "orders", first).await?);
    let why = Failure {
        class: "KRISHIV_INGEST_TARGET_NOT_EMPTY".into(),
        message: "the table has rows".into(),
    };
    assert!(!ingest_streams::ended(&executor, &claim, "orders", second, Err(&why)).await?);
    assert!(ingest_streams::sending(&executor, &claim, "lines", first).await?);
    assert!(ingest_streams::ended(&executor, &claim, "lines", first, Err(&why)).await?);
    assert_eq!(
        ingest_streams::streams(&executor, &claim).await?,
        [
            Stream {
                name: "lines".into(),
                query_id: first,
                state: State::Failed(why),
            },
            Stream {
                name: "orders".into(),
                query_id: second,
                state: State::Succeeded { rows: Some(3) },
            },
        ]
    );
    Ok(())
}
