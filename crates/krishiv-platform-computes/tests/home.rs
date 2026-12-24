// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The compute manager's Home section (API1-6) against a migrated Postgres: the `default` compute's page state,
//! size and idle stop, and the caller's own newest statements; and the health part's counts by the same page state.

use std::error::Error;

use krishiv_platform_api::Caller;
use krishiv_platform_api::health::{HealthPart, HealthState, PartReason, PartReport};
use krishiv_platform_api::home::{FirstSteps, HomeBody, HomeCompute, HomeSection, RecentKind};
use krishiv_platform_computes::health::ComputesHealth;
use krishiv_platform_computes::home::{ComputesHome, RECENT_STATEMENTS};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId, StatementId};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Ws {
    org: Uuid,
    ws: Uuid,
}

async fn workspace(db: &TestDb, label: &str) -> Result<Ws, Box<dyn Error>> {
    let org = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    workspace_in(db, org, label).await
}

/// A second workspace, named `w-<label>`, in the organization `org`.
async fn workspace_in(db: &TestDb, org: Uuid, label: &str) -> Result<Ws, Box<dyn Error>> {
    let ws = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, $4, $4, $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(label)
    .bind(format!("w-{label}"))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Ws { org, ws })
}

/// A compute named `name` (`local` unless `registered`), stopped, size `small`, idle stop 1800 s.
async fn compute(
    db: &TestDb,
    w: &Ws,
    name: &str,
    label: &str,
    registered: bool,
) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let (backend, url) = if registered {
        (
            "registered",
            Some("sc://engine.example:15002/;use_ssl=true"),
        )
    } else {
        ("local", None)
    };
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by, idle_timeout, url) \
         VALUES ($1, $2, $3, $4, lower($4), $5, 'shared', 'small', 'sql', $6, '4.1', $7, $7, 1800, $8)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(id)
    .bind(name)
    .bind(label)
    .bind(backend)
    .bind(Uuid::new_v4())
    .bind(url)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

async fn exec(db: &TestDb, w: &Ws, sql: &'static str, compute: Uuid) -> TestResult {
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query(sql)
        .bind(w.org)
        .bind(w.ws)
        .bind(compute)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// A member of `compute` in `state`; `ago` seconds since its last move.
async fn member(
    db: &TestDb,
    w: &Ws,
    compute: Uuid,
    state: &str,
    accepts_new: bool,
    ago: i32,
) -> TestResult {
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, accepts_new, \
         updated_at) VALUES ($1, $2, $3, $4, 'small', $5, 'start', $6, now() - make_interval(secs => $7))",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(Uuid::new_v4())
    .bind(compute)
    .bind(state)
    .bind(accepts_new)
    .bind(f64::from(ago))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// A finished statement of `owner` on `compute`, ended `ago` seconds ago.
async fn statement(
    db: &TestDb,
    w: &Ws,
    compute: Uuid,
    owner: Uuid,
    state: &str,
    ago: i32,
) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::now_v7();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, compute_id, session_id, \
         operation_id, idempotency_key, request_hash, state, error_class, created_at, finished_at, expires_at) \
         VALUES ($1, $2, $3, $4, 'console', $5, $6, $6, $3::text, decode(repeat('00', 32), 'hex'), $7, \
         CASE WHEN $7 = 'failed' THEN 'DIVIDE_BY_ZERO' END, \
         now() - make_interval(secs => $8 + 1), now() - make_interval(secs => $8), now() + interval '1 hour')",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(id)
    .bind(owner)
    .bind(compute)
    .bind(Uuid::new_v4())
    .bind(state)
    .bind(f64::from(ago))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

fn empty_body() -> HomeBody {
    HomeBody {
        workspace_id: "ws_test".to_owned(),
        recent: Vec::new(),
        failed_runs: Vec::new(),
        first_steps: FirstSteps {
            done: 0,
            total: 3,
            steps: Vec::new(),
        },
        compute: None,
    }
}

async fn home(db: &TestDb, w: &Ws, principal: Uuid) -> Result<HomeBody, Box<dyn Error>> {
    let caller = Caller {
        org_id: w.org,
        principal_id: principal,
    };
    let mut body = empty_body();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    ComputesHome.fill(&mut tx, &caller, &mut body).await?;
    tx.rollback().await?;
    Ok(body)
}

async fn state(db: &TestDb, w: &Ws) -> Result<String, Box<dyn Error>> {
    Ok(home(db, w, Uuid::new_v4())
        .await?
        .compute
        .ok_or("no compute")?
        .state)
}

#[tokio::test]
async fn no_default_compute_and_no_statements_leave_the_body_empty() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, "aaaaaaaaaaaaaaaaaaaaaaaaaa").await?;
    compute(&db, &w, "etl", "aaaaaaaaaaaaaaaaaaaaaaaaab", false).await?;
    let body = home(&db, &w, Uuid::new_v4()).await?;
    assert_eq!(body.compute, None);
    assert!(body.recent.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_default_compute_as_the_page_shows_it() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, "baaaaaaaaaaaaaaaaaaaaaaaaa").await?;
    let c = compute(&db, &w, "Default", "baaaaaaaaaaaaaaaaaaaaaaaab", false).await?;
    let body = home(&db, &w, Uuid::new_v4()).await?;
    assert_eq!(
        body.compute,
        Some(HomeCompute {
            name: "Default".to_owned(),
            state: "stopped".to_owned(),
            size: "small".to_owned(),
            idle_timeout_seconds: Some(1800),
        })
    );

    // The newest ended member failed, a start is wanted and nothing stopped it: a restart is due (row 7).
    member(&db, &w, c, "stopped", false, 60).await?;
    member(&db, &w, c, "failed", false, 30).await?;
    exec(
        &db,
        &w,
        "UPDATE computes SET desired_state = 'running' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        c,
    )
    .await?;
    assert_eq!(state(&db, &w).await?, "failed_restarting");

    // Stopped by the crash loop: no restart (row 8).
    exec(
        &db,
        &w,
        "UPDATE computes SET desired_state = 'stopped', stop_reason = 'CrashLoop', start_refusal = 'crash_loop' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        c,
    )
    .await?;
    assert_eq!(state(&db, &w).await?, "failed");

    // A live serving member wins over the ended ones.
    exec(
        &db,
        &w,
        "UPDATE computes SET desired_state = 'running', stop_reason = NULL, start_refusal = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        c,
    )
    .await?;
    member(&db, &w, c, "running", true, 0).await?;
    assert_eq!(state(&db, &w).await?, "running");

    // Another workspace's `default`, in the same organization, is not this workspace's compute.
    let other = workspace(&db, "bbaaaaaaaaaaaaaaaaaaaaaaaa").await?;
    compute(&db, &other, "default", "bbaaaaaaaaaaaaaaaaaaaaaaab", false).await?;
    let mine = workspace_in(&db, other.org, "bcaaaaaaaaaaaaaaaaaaaaaaaa").await?;
    assert_eq!(home(&db, &mine, Uuid::new_v4()).await?.compute, None);

    // An always-on compute has no idle stop.
    exec(
        &db,
        &w,
        "UPDATE computes SET idle_timeout = NULL WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        c,
    )
    .await?;
    let compute = home(&db, &w, Uuid::new_v4())
        .await?
        .compute
        .ok_or("no compute")?;
    assert_eq!(compute.idle_timeout_seconds, None);
    Ok(())
}

#[tokio::test]
async fn a_deleted_default_is_absent() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, "caaaaaaaaaaaaaaaaaaaaaaaaa").await?;
    let c = compute(&db, &w, "default", "caaaaaaaaaaaaaaaaaaaaaaaab", false).await?;
    exec(
        &db,
        &w,
        "UPDATE computes SET deleted_at = now(), stop_reason = 'Delete', start_refusal = 'deleted' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        c,
    )
    .await?;
    assert_eq!(home(&db, &w, Uuid::new_v4()).await?.compute, None);
    Ok(())
}

#[tokio::test]
async fn a_registered_default_is_running_only_while_freshly_healthy() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, "daaaaaaaaaaaaaaaaaaaaaaaaa").await?;
    let c = compute(&db, &w, "default", "daaaaaaaaaaaaaaaaaaaaaaaab", true).await?;
    assert_eq!(state(&db, &w).await?, "unreachable");
    exec(
        &db,
        &w,
        "UPDATE computes SET health_ok = true, health_checked_at = now() - interval '10 seconds' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        c,
    )
    .await?;
    assert_eq!(state(&db, &w).await?, "running");
    exec(
        &db,
        &w,
        "UPDATE computes SET health_checked_at = now() - interval '91 seconds' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        c,
    )
    .await?;
    assert_eq!(state(&db, &w).await?, "unreachable");
    Ok(())
}

#[tokio::test]
async fn recent_holds_the_callers_newest_statements_only() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, "eaaaaaaaaaaaaaaaaaaaaaaaaa").await?;
    let c = compute(&db, &w, "etl", "eaaaaaaaaaaaaaaaaaaaaaaaab", false).await?;
    let (alice, bob) = (Uuid::new_v4(), Uuid::new_v4());
    let mut ids = Vec::new();
    for i in 0..12 {
        let state = if i == 0 { "failed" } else { "succeeded" };
        ids.push(statement(&db, &w, c, alice, state, 100 - i).await?);
    }
    statement(&db, &w, c, bob, "succeeded", 0).await?;
    // A table load and the platform's own look at a view are no queries of the caller: the newest rows, not listed.
    for origin in ["load", "lineage"] {
        let row = statement(&db, &w, c, alice, "succeeded", 0).await?;
        let mut tx = db.store.workspace(w.org, w.ws).await?;
        sqlx::query("UPDATE console_statements SET origin = $2 WHERE id = $1")
            .bind(row)
            .bind(origin)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
    let other = workspace(&db, "faaaaaaaaaaaaaaaaaaaaaaaaa").await?;
    let oc = compute(&db, &other, "etl", "faaaaaaaaaaaaaaaaaaaaaaaab", false).await?;
    statement(&db, &other, oc, alice, "succeeded", 0).await?;

    let body = home(&db, &w, alice).await?;
    let want: Vec<String> = ids
        .iter()
        .rev()
        .take(10)
        .map(|id| StatementId::from_uuid(*id).to_string())
        .collect();
    assert!(body.recent.iter().all(|r| r.id.starts_with("stmt_")));
    let got: Vec<String> = body.recent.iter().map(|r| r.id.clone()).collect();
    assert_eq!(got, want);
    assert_eq!(body.recent.len(), usize::try_from(RECENT_STATEMENTS)?);
    assert!(
        body.recent
            .iter()
            .all(|r| r.kind == RecentKind::Query && r.state == "succeeded")
    );
    assert!(body.recent.windows(2).all(|p| p[0].at > p[1].at));

    // Bob sees his one statement, not Alice's.
    let body = home(&db, &w, bob).await?;
    assert_eq!(body.recent.len(), 1);
    Ok(())
}

/// The health part's report of `w`.
async fn health(db: &TestDb, w: &Ws) -> Result<PartReport, Box<dyn Error>> {
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let report = ComputesHealth.read(&mut tx, w.org).await?;
    tx.rollback().await?;
    Ok(report)
}

fn counts(r: &PartReport) -> (i64, i64, i64) {
    (r.counts["running"], r.counts["stopped"], r.counts["failed"])
}

/// The health part counts the workspace's live computes by the same page state as Home: a running one, a stopped
/// one, one stopped by its crash loop and a registered one whose health was never answered (failed). A failure
/// beside a running compute is `attention`; with none running it is `failing`; none failed is `ok`. Another
/// workspace's computes and a deleted one are not counted.
#[tokio::test]
async fn the_health_part_counts_computes_by_their_page_state() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, "haaaaaaaaaaaaaaaaaaaaaaaaa").await?;
    let empty = health(&db, &w).await?;
    assert_eq!(
        (empty.part.as_str(), empty.state, counts(&empty)),
        ("computes", HealthState::Ok, (0, 0, 0))
    );

    let running = compute(&db, &w, "etl", "haaaaaaaaaaaaaaaaaaaaaaaab", false).await?;
    exec(
        &db,
        &w,
        "UPDATE computes SET desired_state = 'running' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        running,
    )
    .await?;
    member(&db, &w, running, "running", true, 0).await?;
    compute(&db, &w, "idle", "haaaaaaaaaaaaaaaaaaaaaaaac", false).await?;
    let looped = compute(&db, &w, "loop", "haaaaaaaaaaaaaaaaaaaaaaaad", false).await?;
    member(&db, &w, looped, "failed", false, 30).await?;
    exec(
        &db,
        &w,
        "UPDATE computes SET desired_state = 'stopped', stop_reason = 'CrashLoop', start_refusal = 'crash_loop' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        looped,
    )
    .await?;
    compute(&db, &w, "outside", "haaaaaaaaaaaaaaaaaaaaaaaae", true).await?;
    let gone = compute(&db, &w, "gone", "haaaaaaaaaaaaaaaaaaaaaaaaf", false).await?;
    exec(
        &db,
        &w,
        "UPDATE computes SET deleted_at = now(), start_refusal = 'deleted' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        gone,
    )
    .await?;
    let other = workspace_in(&db, w.org, "hbaaaaaaaaaaaaaaaaaaaaaaaa").await?;
    compute(&db, &other, "theirs", "hbaaaaaaaaaaaaaaaaaaaaaaab", true).await?;

    let r = health(&db, &w).await?;
    assert_eq!(counts(&r), (1, 1, 2));
    assert_eq!(
        (r.state, r.reason),
        (HealthState::Attention, Some(PartReason::ComputeFailed))
    );

    // The running compute stops: failures and nothing running.
    exec(
        &db,
        &w,
        "UPDATE compute_members SET state = 'stopped', accepts_new = false WHERE org_id = $1 AND workspace_id = $2 \
         AND compute_id = $3",
        running,
    )
    .await?;
    exec(
        &db,
        &w,
        "UPDATE computes SET desired_state = 'stopped', stop_reason = 'Spec' WHERE org_id = $1 AND workspace_id = $2 \
         AND id = $3",
        running,
    )
    .await?;
    let r = health(&db, &w).await?;
    assert_eq!(counts(&r), (0, 2, 2));
    assert_eq!(r.state, HealthState::Failing);

    // The other workspace's registered compute alone: failed there, nothing here changes.
    let theirs = health(&db, &other).await?;
    assert_eq!(counts(&theirs), (0, 0, 1));
    Ok(())
}
