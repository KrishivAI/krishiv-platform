// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Sweeper on a real Postgres (the jobs specification, section 3; `KRISHIV_PLATFORM_TEST_DATABASE_URL`): the run's
//! timeout, and the engine sessions whose close is still owed.

use std::error::Error;

use krishiv_platform_api::placement::{
    ComputePlacement, HeldCompute, HeldFuture, PlaceFuture, Placement, PlacementRequest,
    ReleaseFuture,
};
use krishiv_platform_jobs::executor::{Ended, Lease};
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_jobs::outcome::End;
use krishiv_platform_jobs::reaper::{Gone, Reaper};
use krishiv_platform_jobs::sweeper::{Pass, Sweeper};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use serde_json::json;
use uuid::Uuid;

mod common;
#[path = "common/run.rs"]
mod run;

use common::{TestResult, Workspace, assert_counted, exec, texts, uncounted};
use run::{ATTEMPTS, COPY, RUN, RUN_EVENTS, after, claim, claim_one, executor, failure, run, sql};

fn sweeper(db: &TestDb) -> Sweeper<'_> {
    Sweeper {
        store: &db.store,
        kinds: &[TaskKind::Sql],
        metrics: uncounted(),
    }
}

fn ended(pass: Pass) -> Result<usize, Box<dyn Error>> {
    if pass.search_failed.is_some() || !pass.failed.is_empty() {
        return Err(format!("{pass:?}").into());
    }
    Ok(pass.timed_out.len())
}

/// The job's timeout is a minute.
async fn one_minute(db: &TestDb, w: Workspace) -> TestResult {
    exec(
        db,
        w,
        "UPDATE job_versions SET definition = definition || '{\"timeout_seconds\": 60}'",
    )
    .await
}

async fn started_an_hour_ago(db: &TestDb, w: Workspace) -> TestResult {
    exec(
        db,
        w,
        "UPDATE runs SET started_at = now() - interval '1 hour'",
    )
    .await
}

#[tokio::test]
async fn a_run_past_its_timeout_ends_with_its_attempts_and_no_task_follows() -> TestResult {
    let (db, w) = run(json!([sql("a"), sql("b"), after("c", &["a"])])).await?;
    one_minute(&db, w).await?;
    let claims = claim(&db).await?;
    let [a, _] = claims.as_slice() else {
        return Err(format!("{claims:?}").into());
    };
    // `b` waits again, as a retry does.
    exec(
        &db,
        w,
        "UPDATE task_attempts SET state = 'pending', lease_owner = NULL, lease_expires_at = NULL, \
                                  engine_session_id = NULL WHERE task_key = 'b'",
    )
    .await?;
    assert_eq!(ended(sweeper(&db).time_out().await)?, 0, "not yet");
    started_an_hour_ago(&db, w).await?;
    let metrics = Metrics::new();
    let counting = Sweeper {
        metrics: &metrics,
        ..sweeper(&db)
    };
    assert_eq!(ended(counting.time_out().await)?, 1);
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 timed_out KRISHIV_JOB_RUN_TIMEOUT", "b 1 cancelled"]
    );
    assert_eq!(texts(&db, w, RUN).await?, ["timed_out t"]);
    assert_eq!(texts(&db, w, RUN_EVENTS).await?, ["running", "timed_out"]);
    assert_counted(
        &metrics,
        &["krishiv_platform_jobs_runs_total{state=\"timed_out\",trigger=\"manual\"} 1"],
    );
    // The copy that ran it stops at its next write.
    assert_eq!(executor(&db).renew(a).await?, Lease::TakenOver);
    assert_eq!(
        executor(&db).end(a, &End::Succeeded).await?,
        Ended::TakenOver
    );
    assert_eq!(ended(sweeper(&db).time_out().await)?, 0, "once");
    Ok(())
}

#[tokio::test]
async fn a_run_without_a_timeout_or_being_cancelled_is_left_alone() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    claim_one(&db).await?;
    started_an_hour_ago(&db, w).await?;
    assert_eq!(ended(sweeper(&db).time_out().await)?, 0, "no timeout");
    one_minute(&db, w).await?;
    exec(
        &db,
        w,
        "UPDATE runs SET state = 'cancelling', cancel_requested_at = now()",
    )
    .await?;
    assert_eq!(ended(sweeper(&db).time_out().await)?, 0, "cancelling");
    // The mark alone, as a cancel that commits between the search and the end leaves it.
    exec(&db, w, "UPDATE runs SET state = 'running'").await?;
    assert_eq!(ended(sweeper(&db).time_out().await)?, 0, "cancel asked");
    assert_eq!(texts(&db, w, ATTEMPTS).await?, ["a 1 running"]);
    Ok(())
}

#[tokio::test]
async fn two_copies_end_a_run_once() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    claim_one(&db).await?;
    one_minute(&db, w).await?;
    started_an_hour_ago(&db, w).await?;
    let (one, two) = (sweeper(&db), sweeper(&db));
    let (one, two) = tokio::join!(one.time_out(), two.time_out());
    assert_eq!(ended(one)? + ended(two)?, 1);
    assert_eq!(texts(&db, w, RUN_EVENTS).await?, ["running", "timed_out"]);
    Ok(())
}

#[tokio::test]
async fn an_ended_attempts_session_is_owed_until_its_close_is_recorded() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    let a = claim_one(&db).await?;
    assert!(sweeper(&db).owed().await?.is_empty(), "it still runs");
    executor(&db).end(&a, &End::Succeeded).await?;
    let other_kind = Sweeper {
        kinds: &[TaskKind::Python],
        ..sweeper(&db)
    };
    assert!(other_kind.owed().await?.is_empty());
    let owed = sweeper(&db).owed().await?;
    let [one] = owed.as_slice() else {
        return Err(format!("{owed:?}").into());
    };
    assert_eq!(one.holder, a.holder);
    assert_eq!(one.work.attempt, a.attempt);
    assert_eq!(one.work.open_session, a.engine_session_id);
    assert_eq!(one.work.compute_id, Some(a.compute_id));
    sweeper(&db).closed(one).await?;
    let closed_at = "SELECT session_closed_at::text FROM task_attempts";
    let first = texts(&db, w, closed_at).await?;
    sweeper(&db).closed(one).await?;
    assert_eq!(texts(&db, w, closed_at).await?, first, "a repeat");
    assert!(sweeper(&db).owed().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_retry_is_claimed_only_after_the_sweeper_recorded_the_close() -> TestResult {
    let mut task = sql("a");
    task["retries"] = json!(1);
    let (db, _) = run(json!([task])).await?;
    let a = claim_one(&db).await?;
    executor(&db).end(&a, &End::Failed(failure("X"))).await?;
    assert!(claim(&db).await?.is_empty(), "the close is owed");
    for owed in sweeper(&db).owed().await? {
        sweeper(&db).closed(&owed).await?;
    }
    assert_eq!(claim_one(&db).await?.attempt.attempt, 2);
    Ok(())
}

#[tokio::test]
async fn the_session_of_a_held_back_retry_is_the_reapers_until_the_run_times_out() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    let a = claim_one(&db).await?;
    let reaper = Reaper {
        store: &db.store,
        copy: COPY,
        kinds: &[TaskKind::Sql],
        metrics: uncounted(),
    };
    let gone = reaper.work_gone(&a, failure("GONE")).await?;
    assert!(matches!(gone, Gone::Retry(_)), "{gone:?}");
    assert!(sweeper(&db).owed().await?.is_empty());
    one_minute(&db, w).await?;
    started_an_hour_ago(&db, w).await?;
    assert_eq!(ended(sweeper(&db).time_out().await)?, 1);
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 lost GONE", "a 2 cancelled"]
    );
    let owed = sweeper(&db).owed().await?;
    assert_eq!(owed.len(), 1, "{owed:?}");
    Ok(())
}

const JOB: &str =
    "SELECT concat_ws(' ', paused, version, (SELECT bool_or(enabled) FROM job_triggers)) FROM jobs";

/// The job of `run` with a schedule, its first run gone.
async fn scheduled() -> Result<(TestDb, Workspace), Box<dyn Error>> {
    let (db, w) = run(json!([sql("a")])).await?;
    exec(&db, w, "DELETE FROM runs").await?;
    exec(
        &db,
        w,
        "INSERT INTO job_triggers (org_id, workspace_id, id, job_id, kind, spec, created_by, next_fire_at) \
         SELECT org_id, workspace_id, gen_random_uuid(), id, 'cron', '{}', created_by, now() + interval '1 day' \
         FROM jobs",
    )
    .await?;
    Ok((db, w))
}

/// One run of the job's current version that ended `ago` minutes ago.
async fn ran(db: &TestDb, w: Workspace, state: &str, kind: &str, ago: i32) -> TestResult {
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
                           run_as_principal, ended_at) \
         SELECT org_id, workspace_id, gen_random_uuid(), id, name, current_version_id, $1, $2, run_as_principal, \
                now() - make_interval(mins => $3) FROM jobs",
    )
    .bind(state)
    .bind(kind)
    .bind(ago)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn paused_count(db: &TestDb) -> Result<usize, Box<dyn Error>> {
    let done = sweeper(db).pause_failing().await;
    if done.search_failed.is_some() || !done.failed.is_empty() {
        return Err(format!("{done:?}").into());
    }
    Ok(done.paused.len())
}

#[tokio::test]
async fn five_failed_scheduled_runs_in_a_row_pause_the_job_once() -> TestResult {
    let (db, w) = scheduled().await?;
    for ago in [50, 40, 30, 20] {
        ran(&db, w, "failed", "cron", ago).await?;
    }
    // Neither a manual failure, a cancel nor a skip is one of them, and none ends the row.
    ran(&db, w, "failed", "manual", 15).await?;
    ran(&db, w, "cancelled", "cron", 14).await?;
    ran(&db, w, "skipped", "cron", 13).await?;
    assert_eq!(paused_count(&db).await?, 0, "four");
    ran(&db, w, "timed_out", "cron", 10).await?;
    assert_eq!(paused_count(&db).await?, 1);
    assert_eq!(texts(&db, w, JOB).await?, ["t 2 f"]);
    assert_eq!(
        texts(
            &db,
            w,
            "SELECT concat_ws(' ', type, seq, data->>'consecutive_failures', actor->>'system') FROM outbox"
        )
        .await?,
        ["job.paused 2 5 jobs.sweeper"]
    );
    assert_eq!(
        texts(
            &db,
            w,
            "SELECT concat_ws(' ', action, outcome, details->>'consecutive_failures') FROM audit_records"
        )
        .await?,
        ["job.pause allowed 5"]
    );
    assert_eq!(paused_count(&db).await?, 0, "already paused");
    Ok(())
}

#[tokio::test]
async fn a_success_a_resume_a_new_version_and_the_job_s_own_number_are_counted_from() -> TestResult
{
    let (db, w) = scheduled().await?;
    exec(
        &db,
        w,
        "UPDATE job_versions SET definition = definition || '{\"pause_after_failures\": 2}'",
    )
    .await?;
    ran(&db, w, "failed", "cron", 30).await?;
    // Any run that succeeds ends the row.
    ran(&db, w, "succeeded", "manual", 20).await?;
    ran(&db, w, "failed", "cron", 10).await?;
    assert_eq!(paused_count(&db).await?, 0, "one since the success");
    ran(&db, w, "failed", "cron", 9).await?;
    exec(
        &db,
        w,
        "UPDATE jobs SET resumed_at = now() - interval '5 minutes'",
    )
    .await?;
    assert_eq!(paused_count(&db).await?, 0, "both before the resume");
    ran(&db, w, "failed", "cron", 2).await?;
    ran(&db, w, "failed", "cron", 1).await?;
    exec(
        &db,
        w,
        "UPDATE job_versions SET definition = definition || '{\"pause_after_failures\": 0}'",
    )
    .await?;
    assert_eq!(paused_count(&db).await?, 0, "0 never pauses");
    exec(
        &db,
        w,
        "UPDATE job_versions SET definition = definition || '{\"pause_after_failures\": 2}'",
    )
    .await?;
    exec(&db, w, "UPDATE runs SET job_version_id = gen_random_uuid()").await?;
    assert_eq!(paused_count(&db).await?, 0, "another version's runs");
    exec(
        &db,
        w,
        "UPDATE runs SET job_version_id = (SELECT current_version_id FROM jobs)",
    )
    .await?;
    assert_eq!(paused_count(&db).await?, 1);
    Ok(())
}

/// Holds the computes of the runs given; records the released ones.
#[derive(Default)]
struct Computes {
    held: Vec<HeldCompute>,
    released: std::sync::Mutex<Vec<Uuid>>,
}

impl ComputePlacement for Computes {
    fn place<'a>(&'a self, _: &'a PlacementRequest) -> PlaceFuture<'a> {
        Box::pin(async {
            Ok(Placement::On {
                compute_id: Uuid::nil(),
                rule: 5,
            })
        })
    }

    fn held(&self) -> HeldFuture<'_> {
        Box::pin(async { Ok(self.held.clone()) })
    }

    fn release<'a>(&'a self, held: &'a HeldCompute) -> ReleaseFuture<'a> {
        Box::pin(async {
            if let Ok(mut released) = self.released.lock() {
                released.push(held.run_id);
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_job_compute_is_released_once_its_run_has_ended_or_is_gone() -> TestResult {
    let (db, w) = run::run(json!([{"key": "a", "kind": "sql"}])).await?;
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let queued: Uuid = sqlx::query_scalar("SELECT id FROM runs")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    let gone = Uuid::now_v7();
    let of = |run_id| HeldCompute {
        org_id: w.org,
        workspace_id: w.ws,
        run_id,
    };
    let computes = Computes {
        held: vec![of(queued), of(gone)],
        ..Computes::default()
    };
    let done = sweeper(&db).release_computes(&computes).await;
    assert!(
        done.failed.is_empty() && done.search_failed.is_none(),
        "{done:?}"
    );
    assert_eq!(
        done.released,
        vec![gone],
        "the queued run keeps its compute"
    );

    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE runs SET state = 'succeeded', ended_at = now()")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let done = sweeper(&db).release_computes(&computes).await;
    assert_eq!(done.released, vec![queued, gone], "{done:?}");
    Ok(())
}

/// While a compute is being removed its run's row is locked, so a repair cannot queue the run onto it.
#[tokio::test]
async fn a_repair_waits_for_the_removal_of_the_runs_compute() -> TestResult {
    let (db, w) = run::run(json!([{"key": "a", "kind": "sql"}])).await?;
    exec(&db, w, "UPDATE runs SET state = 'failed', ended_at = now()").await?;
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let ended: Uuid = sqlx::query_scalar("SELECT id FROM runs")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    let repair = Repair {
        store: db.store.clone(),
        org: w.org,
        ws: w.ws,
        locked: std::sync::Mutex::new(None),
        held: HeldCompute {
            org_id: w.org,
            workspace_id: w.ws,
            run_id: ended,
        },
    };
    let done = sweeper(&db).release_computes(&repair).await;
    assert_eq!(done.released, vec![ended], "{done:?}");
    assert_eq!(
        repair.locked.lock().ok().and_then(|l| *l),
        Some(true),
        "the run's row was free while its compute was removed"
    );
    // Freed once the compute is gone.
    exec(&db, w, "UPDATE runs SET state = 'queued', ended_at = NULL").await?;
    Ok(())
}

/// Tries to take the run's row from inside the removal, as a repair would.
struct Repair {
    store: krishiv_platform_store::Store,
    org: Uuid,
    ws: Uuid,
    held: HeldCompute,
    locked: std::sync::Mutex<Option<bool>>,
}

impl ComputePlacement for Repair {
    fn place<'a>(&'a self, _: &'a PlacementRequest) -> PlaceFuture<'a> {
        Box::pin(async {
            Ok(Placement::On {
                compute_id: Uuid::nil(),
                rule: 5,
            })
        })
    }

    fn held(&self) -> HeldFuture<'_> {
        Box::pin(async { Ok(vec![self.held]) })
    }

    fn release<'a>(&'a self, held: &'a HeldCompute) -> ReleaseFuture<'a> {
        Box::pin(async {
            if let Ok(mut tx) = self.store.workspace(self.org, self.ws).await {
                let taken = sqlx::query("SELECT id FROM runs WHERE id = $1 FOR UPDATE NOWAIT")
                    .bind(held.run_id)
                    .fetch_optional(&mut *tx)
                    .await;
                if let Ok(mut locked) = self.locked.lock() {
                    // Only "lock not available" (55P03) shows the row is held; any other error is not the lock.
                    *locked = Some(match &taken {
                        Ok(_) => false,
                        Err(sqlx::Error::Database(e)) => e.code().as_deref() == Some("55P03"),
                        Err(_) => false,
                    });
                }
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn the_jobs_of_a_disabled_run_as_principal_are_paused_once() -> TestResult {
    let (db, w) = scheduled().await?;
    exec(
        &db,
        w,
        "INSERT INTO principals (org_id, id, kind, name, name_key) \
         SELECT org_id, run_as_principal, 'service', 'nightly', 'nightly' FROM jobs",
    )
    .await?;
    let paused = async || {
        let done = sweeper(&db).pause_disabled().await;
        match (&done.search_failed, done.failed.is_empty()) {
            (None, true) => Ok(done.paused.len()),
            _ => Err(format!("{done:?}")),
        }
    };
    assert_eq!(paused().await?, 0, "active");
    exec(&db, w, "UPDATE principals SET state = 'deactivated'").await?;
    assert_eq!(paused().await?, 1);
    assert_eq!(paused().await?, 0, "already paused");
    assert_eq!(texts(&db, w, JOB).await?, ["t 2 f"]);
    assert_eq!(
        texts(
            &db,
            w,
            "SELECT concat_ws(' ', type, seq, data->>'reason', actor->>'system') FROM outbox"
        )
        .await?,
        ["job.paused 2 run_as_disabled jobs.sweeper"]
    );
    assert_eq!(
        texts(
            &db,
            w,
            "SELECT concat_ws(' ', action, outcome, details->>'reason') FROM audit_records"
        )
        .await?,
        ["job.pause allowed run_as_disabled"]
    );
    Ok(())
}
