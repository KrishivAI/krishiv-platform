// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The start and stop paths (CM-T4) against a migrated Postgres: the gate's refusals write nothing, a passed
//! start leaves its cause and makes the compute due at once, a person's stop voids an untaken cause, and both
//! notify the loops' channel. A resize writes the size, and on a compute that should run leaves the cause
//! `resize` that no later start replaces.

use std::error::Error;
use std::time::Duration;

use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::claims::{CHANNEL, ComputeKey};
use krishiv_platform_computes::refusal::{GateRefusal, StartRefusal};
use krishiv_platform_computes::start::{
    AskError, Asked, AskedStart, Outside, ask_resize, ask_start, ask_stop,
};
use krishiv_platform_testkit::TestDb;
use sqlx::postgres::PgListener;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The hang guard for a wait on a notification: long, so that a loaded runner cannot fail it (a short
/// per-wait deadline is what made these tests flaky).
const HANG: Duration = Duration::from_secs(60);

const CLEAR: Outside = Outside {
    plan: false,
    spending_cap: false,
    quota: false,
    org_certificate_issued: true,
    in_operations_workspace: false,
};

/// An organization, workspace, compute and claim row; the compute stopped with `stop_reason`.
async fn compute(
    db: &TestDb,
    label: &str,
    stop_reason: Option<&str>,
) -> Result<ComputeKey, Box<dyn Error>> {
    let (org, ws, id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let refusal = match stop_reason {
        Some("Spec") => Some("stopped_by_user"),
        Some("CrashLoop") => Some("crash_loop"),
        _ => None,
    };
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by, idle_timeout, desired_state, stop_reason, start_refusal) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4, 600, 'stopped', $5, $6)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .bind(Uuid::new_v4())
    .bind(stop_reason)
    .bind(refusal)
    .execute(&mut *tx)
    .await?;
    // On the timer: a pass put the next due time ahead. An hour, not the 10 s timer, so that a stalled run
    // never sees the claim due before a test reads it.
    sqlx::query(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id, due_at) \
         VALUES ($1, $2, $3, now() + interval '1 hour')",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(ComputeKey {
        org_id: org,
        workspace_id: ws,
        compute_id: id,
    })
}

/// What the paths write: desired_state, stop_reason, start_refusal, generation, start_cause, whether due now,
/// due_at in microseconds.
type Row = (
    String,
    Option<String>,
    Option<String>,
    i64,
    Option<String>,
    bool,
    i64,
);

async fn row(db: &TestDb, key: ComputeKey) -> Result<Row, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let r: Row = sqlx::query_as(
        "SELECT c.desired_state, c.stop_reason, c.start_refusal, c.generation, k.start_cause, \
             k.due_at <= clock_timestamp(), (extract(epoch FROM k.due_at) * 1000000)::bigint \
         FROM computes c JOIN compute_claims k ON k.compute_id = c.id WHERE c.id = $1",
    )
    .bind(key.compute_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(r)
}

async fn set(db: &TestDb, key: ComputeKey, sql: &'static str) -> TestResult {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(sql)
        .bind(key.compute_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

fn refused(r: Result<Asked, AskError>) -> Option<GateRefusal> {
    match r {
        Err(AskError::Refused(g)) => Some(g),
        _ => None,
    }
}

#[tokio::test]
async fn a_persons_stop_refuses_an_on_demand_start_and_only_start_lifts_it() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s1", Some("Spec")).await?;
    let before = row(&db, key).await?;
    for asked in [
        AskedStart::Statement,
        AskedStart::Wake,
        AskedStart::Scheduled,
    ] {
        let r = ask_start(&db.store, &key, asked, &CLEAR, &Admission::default()).await;
        assert_eq!(
            refused(r),
            Some(GateRefusal::Stopped(StartRefusal::StoppedByUser)),
            "{asked:?}"
        );
    }
    assert_eq!(
        row(&db, key).await?,
        before,
        "a refused start writes nothing"
    );

    assert_eq!(
        ask_start(
            &db.store,
            &key,
            AskedStart::Start,
            &CLEAR,
            &Admission::default()
        )
        .await?,
        Asked::Queued { displaced: false }
    );
    let (desired, reason, refusal, generation, cause, due, _) = row(&db, key).await?;
    assert_eq!(
        (desired.as_str(), reason, refusal, cause.as_deref(), due),
        ("stopped", None, None, Some("start"), true)
    );
    assert_eq!(generation, before.3 + 1);
    Ok(())
}

#[tokio::test]
async fn an_idle_stop_is_woken_on_demand_and_its_reason_cleared() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s2", Some("IdleStop")).await?;
    assert_eq!(
        ask_start(
            &db.store,
            &key,
            AskedStart::Wake,
            &CLEAR,
            &Admission::default()
        )
        .await?,
        Asked::Queued { displaced: false }
    );
    let (desired, reason, _, _, cause, due, _) = row(&db, key).await?;
    assert_eq!(
        (desired.as_str(), reason, cause.as_deref(), due),
        ("stopped", None, Some("wake"), true)
    );
    Ok(())
}

#[tokio::test]
async fn an_admin_cause_refuses_even_a_persons_start() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s3", Some("CrashLoop")).await?;
    let before = row(&db, key).await?;
    let plan = Outside {
        plan: true,
        ..CLEAR
    };
    let r = ask_start(
        &db.store,
        &key,
        AskedStart::Start,
        &plan,
        &Admission::default(),
    )
    .await;
    assert_eq!(refused(r), Some(GateRefusal::Stopped(StartRefusal::Plan)));
    assert_eq!(row(&db, key).await?, before);
    // The crash loop is a person's to lift: `:start` passes once the plan allows it.
    assert_eq!(
        ask_start(
            &db.store,
            &key,
            AskedStart::Start,
            &CLEAR,
            &Admission::default()
        )
        .await?,
        Asked::Queued { displaced: false }
    );
    assert_eq!(row(&db, key).await?.1, None);
    Ok(())
}

#[tokio::test]
async fn the_workload_rule_runs_at_every_start() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s4", None).await?;
    set(
        &db,
        key,
        "UPDATE computes SET workload = 'storage-meter' WHERE id = $1",
    )
    .await?;
    let r = ask_start(
        &db.store,
        &key,
        AskedStart::Start,
        &CLEAR,
        &Admission::default(),
    )
    .await;
    assert_eq!(refused(r), Some(GateRefusal::WorkloadNotAllowed));
    let ops = Outside {
        in_operations_workspace: true,
        ..CLEAR
    };
    assert_eq!(
        ask_start(
            &db.store,
            &key,
            AskedStart::Statement,
            &ops,
            &Admission::default()
        )
        .await?,
        Asked::Queued { displaced: false }
    );
    Ok(())
}

#[tokio::test]
async fn a_start_while_a_pass_holds_the_claim_moves_due_at_past_the_claimed_one() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s5", None).await?;
    // Held, and claimed at a due time the database's clock has not reached (the loop's clock ran ahead). An hour
    // ahead (the lease too), not seconds: a start that comes later than the lead under load sees `now()` past it.
    set(
        &db,
        key,
        "UPDATE compute_claims SET lease_owner = gen_random_uuid(), lease_until = now() + interval '1 hour', \
         due_at = now() + interval '1 hour' WHERE compute_id = $1",
    )
    .await?;
    let claimed = row(&db, key).await?.6;
    ask_start(
        &db.store,
        &key,
        AskedStart::Statement,
        &CLEAR,
        &Admission::default(),
    )
    .await?;
    assert_eq!(row(&db, key).await?.6, claimed + 1);
    Ok(())
}

#[tokio::test]
async fn a_persons_stop_voids_an_untaken_start_and_both_paths_notify() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s6", None).await?;
    let pool = sqlx::PgPool::connect_lazy_with(db.admin_options());
    let mut listener = PgListener::connect_with(&pool).await?;
    listener.listen(CHANNEL).await?;

    ask_start(
        &db.store,
        &key,
        AskedStart::Statement,
        &CLEAR,
        &Admission::default(),
    )
    .await?;
    let n = tokio::time::timeout(HANG, listener.recv()).await??;
    assert_eq!(n.payload(), key.compute_id.to_string());

    assert_eq!(ask_stop(&db.store, &key, &CLEAR).await?, Asked::Changed);
    let (desired, reason, refusal, _, cause, due, _) = row(&db, key).await?;
    assert_eq!(
        (
            desired.as_str(),
            reason.as_deref(),
            refusal.as_deref(),
            cause,
            due
        ),
        ("stopped", Some("Spec"), Some("stopped_by_user"), None, true)
    );
    let n = tokio::time::timeout(HANG, listener.recv()).await??;
    assert_eq!(n.payload(), key.compute_id.to_string());

    // Stopped by a person already: nothing written, nothing sent.
    let before = row(&db, key).await?;
    assert_eq!(ask_stop(&db.store, &key, &CLEAR).await?, Asked::Unchanged);
    assert_eq!(row(&db, key).await?, before);
    let none = tokio::time::timeout(Duration::from_millis(300), listener.recv()).await;
    assert!(none.is_err(), "no notification for an unchanged stop");
    Ok(())
}

#[tokio::test]
async fn a_missing_or_deleted_compute_is_not_found() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s7", None).await?;
    let other = ComputeKey {
        compute_id: Uuid::new_v4(),
        ..key
    };
    assert!(matches!(
        ask_start(
            &db.store,
            &other,
            AskedStart::Start,
            &CLEAR,
            &Admission::default()
        )
        .await,
        Err(AskError::NotFound)
    ));
    set(
        &db,
        key,
        "UPDATE computes SET deleted_at = now(), start_refusal = 'deleted' WHERE id = $1",
    )
    .await?;
    assert!(matches!(
        ask_stop(&db.store, &key, &CLEAR).await,
        Err(AskError::NotFound)
    ));
    let r = ask_start(
        &db.store,
        &key,
        AskedStart::Start,
        &CLEAR,
        &Admission::default(),
    )
    .await;
    assert_eq!(
        refused(r),
        Some(GateRefusal::Stopped(StartRefusal::Deleted))
    );
    Ok(())
}

#[tokio::test]
async fn a_start_on_a_compute_that_should_run_leaves_its_cause_and_wakes() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s8", None).await?;
    // Running, no member serving (a crash restart waits out its backoff), on the timer, no cause asked.
    set(
        &db,
        key,
        "UPDATE computes SET desired_state = 'running' WHERE id = $1",
    )
    .await?;
    let before = row(&db, key).await?;
    assert_eq!((before.4.as_deref(), before.5), (None, false));
    assert_eq!(
        ask_start(
            &db.store,
            &key,
            AskedStart::Start,
            &CLEAR,
            &Admission::default()
        )
        .await?,
        Asked::CauseLeft
    );
    let after = row(&db, key).await?;
    assert_eq!(
        (after.0.as_str(), after.3, after.4.as_deref(), after.5),
        ("running", before.3, Some("start"), true),
        "the cause and the wake only: desired_state and generation untouched"
    );
    // The gate still runs on it.
    let quota = Outside {
        quota: true,
        ..CLEAR
    };
    let r = ask_start(
        &db.store,
        &key,
        AskedStart::Statement,
        &quota,
        &Admission::default(),
    )
    .await;
    assert_eq!(refused(r), Some(GateRefusal::Stopped(StartRefusal::Quota)));
    assert_eq!(row(&db, key).await?, after);
    Ok(())
}

#[tokio::test]
async fn a_persons_stop_keeps_the_certificate_cause_while_the_issue_is_in_backoff() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s9", Some("CertificateUnavailable")).await?;
    set(
        &db,
        key,
        "UPDATE computes SET start_refusal = 'certificate_unavailable' WHERE id = $1",
    )
    .await?;
    let backoff = Outside {
        org_certificate_issued: false,
        ..CLEAR
    };
    let before = row(&db, key).await?;
    assert_eq!(ask_stop(&db.store, &key, &backoff).await?, Asked::Unchanged);
    assert_eq!(row(&db, key).await?, before);
    let r = ask_start(
        &db.store,
        &key,
        AskedStart::Start,
        &backoff,
        &Admission::default(),
    )
    .await;
    assert_eq!(
        refused(r),
        Some(GateRefusal::Stopped(StartRefusal::CertificateUnavailable))
    );
    assert_eq!(
        row(&db, key).await?,
        before,
        "Stop then Start gets nothing past it"
    );
    // Once issued, the reason is no cause any more: a person's stop replaces it.
    assert_eq!(ask_stop(&db.store, &key, &CLEAR).await?, Asked::Changed);
    assert_eq!(row(&db, key).await?.1.as_deref(), Some("Spec"));
    Ok(())
}

#[tokio::test]
async fn a_held_claim_due_in_the_past_is_due_now_and_a_stop_under_a_holder_moves_it_too()
-> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s10", None).await?;
    set(
        &db,
        key,
        "UPDATE computes SET desired_state = 'running' WHERE id = $1",
    )
    .await?;
    set(
        &db,
        key,
        "UPDATE compute_claims SET lease_owner = gen_random_uuid(), lease_until = now() + interval '1 hour', \
         due_at = now() - interval '5 seconds' WHERE compute_id = $1",
    )
    .await?;
    let claimed = row(&db, key).await?.6;
    assert_eq!(ask_stop(&db.store, &key, &CLEAR).await?, Asked::Changed);
    let after = row(&db, key).await?;
    assert_eq!(after.0, "stopped");
    // greatest(now(), due_at + 1 us) took now(): well past the claimed time, and due.
    assert!(after.6 > claimed + 1_000_000, "{} vs {claimed}", after.6);
    assert!(after.5);
    Ok(())
}

async fn size(db: &TestDb, key: ComputeKey) -> Result<String, Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let s: String = sqlx::query_scalar("SELECT size FROM computes WHERE id = $1")
        .bind(key.compute_id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(s)
}

#[tokio::test]
async fn a_resize_of_a_stopped_compute_writes_only_the_size() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s11", Some("Spec")).await?;
    let before = row(&db, key).await?;
    // A person's stop holds: the resize is no start, and the gate does not run on a stopped compute.
    let cap = Outside {
        spending_cap: true,
        ..CLEAR
    };
    assert_eq!(
        ask_resize(&db.store, &key, "large", &cap).await?,
        Asked::Changed
    );
    let after = row(&db, key).await?;
    assert_eq!(size(&db, key).await?, "large");
    assert_eq!(
        (
            after.0.as_str(),
            after.1.as_deref(),
            after.3,
            after.4.as_deref(),
            after.5
        ),
        ("stopped", Some("Spec"), before.3 + 1, None, false),
        "the size and the generation only: no cause, no wake"
    );
    // The same size again changes nothing.
    assert_eq!(
        ask_resize(&db.store, &key, "large", &CLEAR).await?,
        Asked::Unchanged
    );
    assert_eq!(row(&db, key).await?, after);
    Ok(())
}

#[tokio::test]
async fn a_resize_of_a_running_compute_runs_the_gate_first_and_leaves_its_cause() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s12", None).await?;
    set(
        &db,
        key,
        "UPDATE computes SET desired_state = 'running' WHERE id = $1",
    )
    .await?;
    let before = row(&db, key).await?;
    // A spending cap refuses before anything is stopped: nothing written.
    let cap = Outside {
        spending_cap: true,
        ..CLEAR
    };
    let r = ask_resize(&db.store, &key, "large", &cap).await;
    assert_eq!(
        refused(r),
        Some(GateRefusal::Stopped(StartRefusal::SpendingCap))
    );
    assert_eq!(row(&db, key).await?, before);
    assert_eq!(size(&db, key).await?, "small");

    let pool = sqlx::PgPool::connect_lazy_with(db.admin_options());
    let mut listener = PgListener::connect_with(&pool).await?;
    listener.listen(CHANNEL).await?;
    assert_eq!(
        ask_resize(&db.store, &key, "large", &CLEAR).await?,
        Asked::Changed
    );
    let after = row(&db, key).await?;
    assert_eq!(size(&db, key).await?, "large");
    assert_eq!(
        (after.0.as_str(), after.3, after.4.as_deref(), after.5),
        ("running", before.3 + 1, Some("resize"), true)
    );
    let note = tokio::time::timeout(Duration::from_secs(5), listener.recv()).await??;
    assert_eq!(note.payload(), key.compute_id.to_string());

    // A start asked while the old member drains keeps the resize's cause; a person's stop voids it.
    assert_eq!(
        ask_start(
            &db.store,
            &key,
            AskedStart::Statement,
            &CLEAR,
            &Admission::default()
        )
        .await?,
        Asked::CauseLeft
    );
    assert_eq!(row(&db, key).await?.4.as_deref(), Some("resize"));
    assert_eq!(ask_stop(&db.store, &key, &CLEAR).await?, Asked::Changed);
    assert_eq!(row(&db, key).await?.4, None);
    Ok(())
}

#[tokio::test]
async fn a_resize_of_a_deleted_or_missing_compute_is_not_found() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s13", None).await?;
    set(
        &db,
        key,
        "UPDATE computes SET deleted_at = now(), start_refusal = 'deleted' WHERE id = $1",
    )
    .await?;
    let r = ask_resize(&db.store, &key, "large", &CLEAR).await;
    assert!(matches!(r, Err(AskError::NotFound)), "{r:?}");
    let missing = ComputeKey {
        compute_id: Uuid::new_v4(),
        ..key
    };
    let r = ask_resize(&db.store, &missing, "large", &CLEAR).await;
    assert!(matches!(r, Err(AskError::NotFound)), "{r:?}");
    Ok(())
}

/// A member of `key` in `state` with `state_reason`, ended `ago_s` seconds ago by the database's clock.
async fn ended_member(
    db: &TestDb,
    key: ComputeKey,
    state: &str,
    reason: &str,
    ago_s: i64,
) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, state_reason, start_cause, \
         accepts_new, updated_at) VALUES ($1, $2, $3, $4, 'small', $5, $6, 'wake', true, \
         now() - make_interval(secs => $7::bigint))",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(id)
    .bind(key.compute_id)
    .bind(state)
    .bind(reason)
    .bind(ago_s)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

#[tokio::test]
async fn a_wake_or_statement_within_60_s_of_a_timed_out_wait_for_a_user_fails_at_once() -> TestResult
{
    let db = TestDb::new().await?;
    let key = compute(&db, "s9", None).await?;
    let waited = ended_member(&db, key, "failed", "local_users_exhausted", 10).await?;
    let before = row(&db, key).await?;
    for asked in [AskedStart::Wake, AskedStart::Statement] {
        let r = ask_start(&db.store, &key, asked, &CLEAR, &Admission::default()).await;
        assert_eq!(
            refused(r),
            Some(GateRefusal::LocalUsersExhausted),
            "{asked:?}"
        );
    }
    assert_eq!(row(&db, key).await?, before, "a held start writes nothing");
    assert_eq!(
        GateRefusal::LocalUsersExhausted.error_class(),
        "KRISHIV_COMPUTE_START_FAILED"
    );

    // Past 60 s the wake asks again.
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(
        "UPDATE compute_members SET updated_at = now() - interval '61 seconds' WHERE id = $1",
    )
    .bind(waited)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(
        ask_start(
            &db.store,
            &key,
            AskedStart::Wake,
            &CLEAR,
            &Admission::default()
        )
        .await?,
        Asked::Queued { displaced: false }
    );
    Ok(())
}

#[tokio::test]
async fn a_persons_start_and_a_scheduled_start_are_never_held_back() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s10", None).await?;
    ended_member(&db, key, "failed", "local_users_exhausted", 5).await?;
    assert_eq!(
        ask_start(
            &db.store,
            &key,
            AskedStart::Scheduled,
            &CLEAR,
            &Admission::default()
        )
        .await?,
        Asked::Queued { displaced: false }
    );
    assert_eq!(
        ask_start(
            &db.store,
            &key,
            AskedStart::Start,
            &CLEAR,
            &Admission::default()
        )
        .await?,
        Asked::Queued { displaced: false }
    );
    Ok(())
}

#[tokio::test]
async fn only_the_newest_member_holds_a_wake_back() -> TestResult {
    let db = TestDb::new().await?;
    let key = compute(&db, "s11", None).await?;
    ended_member(&db, key, "failed", "local_users_exhausted", 5).await?;
    // A start made since (a person's), still pending: a wake is not held back by the older wait.
    ended_member(&db, key, "pending", "local_user_freeing", 0).await?;
    assert_eq!(
        ask_start(
            &db.store,
            &key,
            AskedStart::Wake,
            &CLEAR,
            &Admission::default()
        )
        .await?,
        Asked::Changed
    );
    // Another failure than a wait for a user holds nothing back either.
    let other = compute(&db, "s12", None).await?;
    ended_member(&db, other, "failed", "start_timeout", 5).await?;
    assert_eq!(
        ask_start(
            &db.store,
            &other,
            AskedStart::Statement,
            &CLEAR,
            &Admission::default()
        )
        .await?,
        Asked::Queued { displaced: false }
    );
    Ok(())
}

#[tokio::test]
async fn a_start_takes_its_bounds_and_waits_from_the_settings() -> TestResult {
    let db = TestDb::new().await?;
    let settings = Admission {
        queue_max: 2,
        queue_max_wait_s: 20,
        queue_park_s: 5,
        ..Admission::default()
    };
    let waits = async |key: ComputeKey| -> Result<(f64, Option<f64>), Box<dyn Error>> {
        let mut admin = db.connect_admin().await?;
        Ok(sqlx::query_as(
            "SELECT extract(epoch FROM deadline - queued_at)::float8, \
                    extract(epoch FROM parked_until - queued_at)::float8 \
             FROM compute_start_queue WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        )
        .bind(key.org_id)
        .bind(key.workspace_id)
        .bind(key.compute_id)
        .fetch_one(&mut admin)
        .await?)
    };
    let near = |got: f64, want: f64| (got - want).abs() < 1.0;

    let scheduled = compute(&db, "a1", None).await?;
    ask_start(
        &db.store,
        &scheduled,
        AskedStart::Scheduled,
        &CLEAR,
        &settings,
    )
    .await?;
    let (deadline, parked) = waits(scheduled).await?;
    assert!(near(deadline, 20.0) && parked.is_none(), "{deadline}");

    // The router's hold of 100 s, less 30 s to start; then 5 s past the hold.
    let woken = compute(&db, "a2", None).await?;
    ask_start(&db.store, &woken, AskedStart::Wake, &CLEAR, &settings).await?;
    let (deadline, parked) = waits(woken).await?;
    assert!(near(deadline, 70.0), "{deadline}");
    assert!(parked.is_some_and(|p| near(p, 105.0)), "{parked:?}");

    // The scheduled entry keeps waiting however slow the run, so both entries count for the bound.
    let mut tx = db.store.workspace(scheduled.org_id, scheduled.workspace_id).await?;
    sqlx::query(
        "UPDATE compute_start_queue SET deadline = now() + interval '1 hour' \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
    )
    .bind(scheduled.org_id)
    .bind(scheduled.workspace_id)
    .bind(scheduled.compute_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    // The queue of two is full, and this organization has none of it: under its part, it takes another's place.
    let third = compute(&db, "a3", None).await?;
    assert_eq!(
        ask_start(&db.store, &third, AskedStart::Start, &CLEAR, &settings).await?,
        Asked::Queued { displaced: true }
    );
    Ok(())
}
