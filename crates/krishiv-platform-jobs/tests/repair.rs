// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Repair of a finished run over HTTP on a real Postgres (the jobs specification, section 10;
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`), its attempts claimed and ended as the loops do.

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_jobs::executor::Lease;
use krishiv_platform_jobs::jobs::Jobs;
use krishiv_platform_jobs::model::TaskKind;
use krishiv_platform_jobs::outcome::End;
use krishiv_platform_jobs::runs::{mount_runs, run_entries};
use krishiv_platform_jobs::sweeper::Sweeper;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId, RunId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

mod common;
#[path = "common/run.rs"]
mod run;

use common::{TestResult, Workspace, assert_counted, exec, texts};
use run::{ATTEMPTS, RUN, RUN_EVENTS, after, claim, claim_one, executor, failure, run, sql};

/// Each attempt as `task pass state`.
const PASSES: &str = "SELECT concat_ws(' ', task_key, repair_pass, state) FROM task_attempts \
                      ORDER BY repair_pass, task_key, attempt";
/// The run's version, and `own` when it runs as that version's author.
const RUNS_AS: &str = "SELECT concat_ws(' ', v.number, CASE WHEN r.run_as_principal = v.created_by THEN 'own' END) \
                       FROM runs r JOIN job_versions v ON v.id = r.job_version_id";

struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _: &'a Caller,
        _: &'static str,
        _: &'static str,
        _: &'static RouteEntry,
        _: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// Holds the listed verbs on every job.
struct Holds(&'static [&'static str]);

impl HoldsCheck for Holds {
    fn holds<'a>(
        &'a self,
        _: &'a Caller,
        verb: &'static str,
        _: &'static str,
        _: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        let held = self.0.contains(&verb);
        Box::pin(async move { Ok(held) })
    }
}

/// Asks for a repair of the oldest run as someone with `holds`; the status and the body.
async fn repair_as(
    db: &TestDb,
    w: Workspace,
    holds: &'static [&'static str],
    body: Value,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let table = RouteTable::new(run_entries()).map_err(|p| format!("{p:?}"))?;
    let caller = Caller {
        org_id: w.org,
        principal_id: Uuid::new_v4(),
    };
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Allow))
        .authenticate(Extension(caller));
    let jobs = Jobs::new(
        db.store.clone(),
        Arc::new(Holds(holds)),
        Arc::new(Metrics::new()),
    );
    let app: Router = mount_runs(router, &jobs)?.finish((), FrameConfig::default())?;
    let ids = texts(db, w, "SELECT id::text FROM runs ORDER BY queued_at").await?;
    let run = RunId::from_uuid(ids.first().ok_or("no run")?.parse()?);
    let request = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/w/{}/runs/{run}:repair",
            WorkspaceId::from_uuid(w.ws)
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .body(if body.is_null() {
            Body::empty()
        } else {
            Body::from(body.to_string())
        })?;
    let response = app.oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

async fn repair(
    db: &TestDb,
    w: Workspace,
    body: Value,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    repair_as(db, w, &["read", "run"], body).await
}

/// Asks for a repair that is taken.
async fn repaired(db: &TestDb, w: Workspace, body: Value) -> Result<Value, Box<dyn Error>> {
    let (status, body) = repair(db, w, body).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    Ok(body)
}

/// Asks for a repair that is refused with `class` and changes nothing.
async fn refused(
    db: &TestDb,
    w: Workspace,
    body: Value,
    (status, class): (StatusCode, &str),
) -> TestResult {
    let before = (texts(db, w, RUN_EVENTS).await?, texts(db, w, PASSES).await?);
    let (got, answer) = repair(db, w, body).await?;
    assert_eq!(got, status, "{answer}");
    assert_eq!(answer["error"]["class"], class, "{answer}");
    let now = (texts(db, w, RUN_EVENTS).await?, texts(db, w, PASSES).await?);
    assert_eq!(now, before, "{class}");
    Ok(())
}

/// Claims what is ready, which must be the tasks of `ends`, and ends each so; their sessions are closed.
async fn step(db: &TestDb, ends: &[(&str, End)]) -> TestResult {
    let claims = claim(db).await?;
    let keys: Vec<&str> = claims.iter().map(|c| c.attempt.task_key.as_str()).collect();
    let ends: BTreeMap<&str, &End> = ends.iter().map(|(key, end)| (*key, end)).collect();
    assert_eq!(keys, ends.keys().copied().collect::<Vec<_>>());
    for (claim, end) in claims.iter().zip(ends.values()) {
        executor(db).end(claim, end).await?;
        executor(db).session_closed(claim).await?;
    }
    Ok(())
}

fn failed() -> End {
    End::Failed(failure("X"))
}

const NOTHING: (StatusCode, &str) = (StatusCode::BAD_REQUEST, "KRISHIV_JOB_REPAIR_NOTHING_TO_RUN");

#[tokio::test]
async fn a_repair_runs_what_failed_and_what_follows_it_and_keeps_the_rest() -> TestResult {
    let tasks = json!([sql("a"), sql("z"), after("b", &["a"]), after("c", &["b"])]);
    let (db, w) = run(tasks).await?;
    step(&db, &[("a", End::Succeeded), ("z", End::Succeeded)]).await?;
    step(&db, &[("b", failed())]).await?;
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);
    let mut conn = db.connect_admin().await?;
    sqlx::query("UPDATE runs SET logs_removed_at = now()")
        .execute(&mut conn)
        .await?;

    let body = repaired(&db, w, Value::Null).await?;
    // The repaired run writes logs again, so they are due again once it is old.
    let removed: Vec<bool> = sqlx::query_scalar("SELECT logs_removed_at IS NOT NULL FROM runs")
        .fetch_all(&mut conn)
        .await?;
    assert_eq!(removed, [false]);
    let records: Vec<String> = sqlx::query_scalar(
        "SELECT concat_ws(' ', action, outcome, object_kind) FROM audit_records WHERE action = 'run.repair'",
    )
    .fetch_all(&mut conn)
    .await?;
    assert_eq!(records, ["run.repair allowed run"]);
    assert_eq!(
        (
            &body["state"],
            &body["repair_pass"],
            &body["started_at"],
            &body["ended_at"]
        ),
        (&json!("queued"), &json!(1), &Value::Null, &Value::Null)
    );
    step(&db, &[("b", End::Succeeded)]).await?;
    step(&db, &[("c", End::Succeeded)]).await?;
    assert_eq!(texts(&db, w, RUN).await?, ["succeeded t"]);
    assert_eq!(
        texts(&db, w, PASSES).await?,
        [
            "a 0 succeeded",
            "b 0 failed",
            "c 0 upstream_failed",
            "z 0 succeeded",
            "b 1 succeeded",
            "c 1 succeeded",
        ]
    );
    assert_eq!(
        texts(&db, w, RUN_EVENTS).await?,
        ["running", "failed", "queued", "running", "succeeded"]
    );
    // Everything ended well now.
    refused(&db, w, json!({}), NOTHING).await
}

#[tokio::test]
async fn a_repair_that_runs_nothing_or_comes_too_early_is_refused_and_changes_nothing() -> TestResult
{
    let tasks = json!([sql("a"), after("b", &["a"]), sql("d")]);
    let (db, w) = run(tasks).await?;
    let early = (StatusCode::CONFLICT, "KRISHIV_JOB_RUN_NOT_FINAL");
    refused(&db, w, json!({}), early).await?;
    step(&db, &[("a", failed()), ("d", End::Succeeded)]).await?;

    // `b` cannot run while `a`, which is not asked for, has failed; `d` succeeded.
    refused(&db, w, json!({"tasks": ["b"]}), NOTHING).await?;
    refused(&db, w, json!({"tasks": ["d"]}), NOTHING).await?;
    for body in [
        json!({"tasks": []}),
        json!({"tasks": ["a", "x"]}),
        json!({"version": "newest"}),
        json!({"task": "a"}),
    ] {
        let (status, answer) = repair(&db, w, body).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    }
    let (hidden, _) = repair_as(&db, w, &[], json!({})).await?;
    assert_eq!(hidden, StatusCode::NOT_FOUND);
    let (reader, _) = repair_as(&db, w, &["read"], json!({})).await?;
    assert_eq!(reader, StatusCode::FORBIDDEN);

    exec(&db, w, "UPDATE runs SET repair_pass = 20").await?;
    let limit = (StatusCode::FORBIDDEN, "KRISHIV_JOB_LIMIT_EXCEEDED");
    refused(&db, w, json!({}), limit).await?;
    exec(&db, w, "UPDATE runs SET repair_pass = 0, state = 'skipped'").await?;
    refused(&db, w, json!({}), NOTHING).await?;
    exec(&db, w, "UPDATE runs SET state = 'failed'").await?;

    // 50 other runs of the job are active; `repair_as` takes the oldest run.
    exec(
        &db,
        w,
        "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
                           run_as_principal, queued_at) \
         SELECT org_id, workspace_id, gen_random_uuid(), job_id, job_name, job_version_id, 'waiting', 'manual', \
                run_as_principal, now() FROM runs, generate_series(1, 50)",
    )
    .await?;
    refused(&db, w, json!({}), limit).await
}

#[tokio::test]
async fn a_cancelled_run_is_repaired_without_its_cancel_and_runs_what_never_started() -> TestResult
{
    let (db, w) = run(json!([sql("a"), after("b", &["a"])])).await?;
    let a = &claim_one(&db).await?;
    exec(
        &db,
        w,
        "UPDATE runs SET cancel_requested_at = now(), state = 'cancelling'",
    )
    .await?;
    // `a` had succeeded when the cancel reached it, so `b` has no attempt.
    executor(&db).end(a, &End::Succeeded).await?;
    assert_eq!(texts(&db, w, RUN).await?, ["cancelled t"]);

    repaired(&db, w, json!({"version": "original"})).await?;
    let b = &claim_one(&db).await?;
    assert_eq!(
        (b.attempt.task_key.as_str(), b.attempt.repair_pass),
        ("b", 1)
    );
    assert!(
        matches!(executor(&db).renew(b).await?, Lease::Held),
        "no cancel"
    );
    executor(&db).end(b, &End::Succeeded).await?;
    assert_eq!(texts(&db, w, RUN).await?, ["succeeded t"]);
    Ok(())
}

#[tokio::test]
async fn a_repaired_run_has_its_whole_timeout_again() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    let hour = "UPDATE job_versions SET definition = definition || '{\"timeout_seconds\": 3600}'";
    exec(&db, w, hour).await?;
    let metrics = Metrics::new();
    let sweeper = Sweeper {
        store: &db.store,
        kinds: &[TaskKind::Sql],
        metrics: &metrics,
    };
    let timed_out = claim_one(&db).await?;
    exec(
        &db,
        w,
        "UPDATE runs SET started_at = now() - interval '2 hours'",
    )
    .await?;
    assert_eq!(sweeper.time_out().await.timed_out.len(), 1);
    // The timed-out attempt's session is closed before the task runs again.
    let open = (StatusCode::CONFLICT, "KRISHIV_JOB_SESSION_OPEN");
    refused(&db, w, json!({}), open).await?;
    executor(&db).session_closed(&timed_out).await?;
    repaired(&db, w, json!({})).await?;
    assert_eq!(claim(&db).await?.len(), 1);
    assert!(sweeper.time_out().await.timed_out.is_empty());
    assert_counted(
        &metrics,
        &["krishiv_platform_jobs_runs_total{state=\"timed_out\",trigger=\"manual\"} 1"],
    );
    assert_eq!(texts(&db, w, RUN).await?, ["running f"]);
    Ok(())
}

/// Someone else takes the job over with version 2: `b` is new before `c`, and `old` is gone.
async fn version_2(db: &TestDb, w: Workspace) -> TestResult {
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let definition = json!({
        "tasks": [sql("a"), after("b", &["a"]), after("c", &["b"])],
        "parameters": {"day": "today", "region": "eu"},
    });
    let version = Uuid::now_v7();
    let who = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO job_versions (org_id, workspace_id, id, job_id, number, definition, definition_hash, source, \
                                   created_by) SELECT org_id, workspace_id, $1, id, 2, $2, '', 'api', $3 FROM jobs",
    )
    .bind(version)
    .bind(definition)
    .bind(who)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE jobs SET current_version_id = $1, run_as_principal = $2")
        .bind(version)
        .bind(who)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn the_current_version_runs_as_its_own_principal_with_its_new_tasks_and_the_original_as_the_first()
-> TestResult {
    let (db, w) = run(json!([sql("a"), after("c", &["a"]), sql("old")])).await?;
    exec(
        &db,
        w,
        "UPDATE runs SET parameters = '{\"day\": \"monday\"}'",
    )
    .await?;
    step(&db, &[("a", End::Succeeded), ("old", failed())]).await?;
    let c = &claim_one(&db).await?;
    executor(&db).end(c, &failed()).await?;
    version_2(&db, w).await?;

    // `c`'s session is still open, and only the principal that opened it can close it.
    let stopping = (StatusCode::CONFLICT, "KRISHIV_JOB_RUN_NOT_FINAL");
    refused(&db, w, json!({}), stopping).await?;
    executor(&db).session_closed(c).await?;
    let missing = repair(&db, w, json!({"tasks": ["old"]})).await?;
    assert_eq!(missing.0, StatusCode::BAD_REQUEST, "{}", missing.1);

    let body = repaired(&db, w, json!({"tasks": ["c"]})).await?;
    // The version `original` runs is still told once the run is at another.
    assert_eq!(
        (&body["job_version"], &body["first_job_version"]),
        (&json!(2), &json!(1))
    );
    assert_eq!(body["parameters"], json!({"day": "monday", "region": "eu"}));
    assert_eq!(texts(&db, w, RUNS_AS).await?, ["2 own"]);
    step(&db, &[("b", End::Succeeded)]).await?;
    step(&db, &[("c", failed())]).await?;
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);

    let body = repaired(&db, w, json!({"version": "original"})).await?;
    assert_eq!(
        (&body["job_version"], &body["repair_pass"]),
        (&json!(1), &json!(2))
    );
    assert_eq!(body["first_job_version"], 1);
    assert_eq!(texts(&db, w, RUNS_AS).await?, ["1 own"]);
    step(&db, &[("c", End::Succeeded), ("old", failed())]).await?;
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);

    // The current version has no `old`, so its failure is not the run's any more; nothing of it is left to run.
    refused(&db, w, json!({}), NOTHING).await
}

/// A repair of a task whose session is not confirmed closed is refused, and runs at once when the person accepts that
/// the old statement may still finish; the sessions of the new pass are waited for as before.
#[tokio::test]
async fn a_repair_waits_for_the_old_session_or_for_a_person_to_accept_it() -> TestResult {
    let (db, w) = run(json!([sql("a"), sql("b")])).await?;
    let claims = claim(&db).await?;
    for c in &claims {
        executor(&db).end(c, &failed()).await?;
    }
    let b = claims
        .iter()
        .find(|c| c.attempt.task_key == "b")
        .ok_or("b")?;
    executor(&db).session_closed(b).await?;

    let open = (StatusCode::CONFLICT, "KRISHIV_JOB_SESSION_OPEN");
    refused(&db, w, json!({}), open).await?;
    refused(&db, w, json!({"accept_unfinished": false}), open).await?;
    assert_eq!(texts(&db, w, RUN).await?, ["failed t"]);

    repaired(&db, w, json!({"accept_unfinished": true})).await?;
    let mut conn = db.connect_admin().await?;
    let accepted: Vec<String> = sqlx::query_scalar(
        "SELECT details ->> 'accept_unfinished' FROM audit_records \
         WHERE action = 'run.repair' AND outcome = 'allowed' AND principal_id IS NOT NULL",
    )
    .fetch_all(&mut conn)
    .await?;
    assert_eq!(accepted, ["true"]);
    let waived = "SELECT task_key || ' ' || repair_pass FROM task_attempts WHERE close_waived_at IS NOT NULL";
    assert_eq!(texts(&db, w, waived).await?, ["a 0"]);
    // Still owed: the Sweeper goes on closing it.
    let owed = "SELECT task_key FROM task_attempts WHERE close_waived_at IS NOT NULL AND session_closed_at IS NULL";
    assert_eq!(texts(&db, w, owed).await?, ["a"]);
    let again = claim(&db).await?;
    let keys: Vec<&str> = again.iter().map(|c| c.attempt.task_key.as_str()).collect();
    assert_eq!(keys, ["a", "b"]);
    for c in &again {
        executor(&db).end(c, &failed()).await?;
    }
    // The acceptance was for the first pass only.
    refused(&db, w, json!({}), open).await
}

#[tokio::test]
async fn a_repair_waits_for_the_old_sandbox_or_for_a_person_to_accept_it() -> TestResult {
    let task = json!({"key": "a", "kind": "python", "file": "a.py"});
    let (db, w) = run(json!([task])).await?;
    let a = claim_one(&db).await?;
    exec(&db, w, "UPDATE task_attempts SET executor_ref = 'x'").await?;
    executor(&db).end(&a, &failed()).await?;
    let open = (StatusCode::CONFLICT, "KRISHIV_JOB_SESSION_OPEN");
    refused(&db, w, json!({}), open).await?;
    repaired(&db, w, json!({"accept_unfinished": true})).await?;
    assert_eq!(claim_one(&db).await?.attempt.repair_pass, 1);
    Ok(())
}

/// A repair queues the run anew, behind a run that waits already.
#[tokio::test]
async fn the_next_run_waits_for_what_a_repaired_run_left_open() -> TestResult {
    let task = |key| json!({"key": key, "kind": "python", "file": "a.py"});
    let (db, w) = run(json!([task("a"), task("b")])).await?;
    let claims = claim(&db).await?;
    let [a, b] = claims.as_slice() else {
        return Err(format!("{claims:?}").into());
    };
    exec(&db, w, "UPDATE task_attempts SET executor_ref = 'x'").await?;
    executor(&db).end(a, &End::Succeeded).await?;
    executor(&db).end(b, &failed()).await?;
    executor(&db).session_closed(b).await?;

    let next = Uuid::now_v7();
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
                           run_as_principal) \
         SELECT org_id, workspace_id, $1, job_id, job_name, job_version_id, 'queued', 'manual', run_as_principal \
         FROM runs",
    )
    .bind(next)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, \
                                    task_kind, job_version_id, not_before) \
         SELECT org_id, workspace_id, id, 'a', 0, 1, 'pending', 'python', job_version_id, now() \
         FROM runs WHERE id = $1",
    )
    .bind(next)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    assert!(claim(&db).await?.is_empty(), "the sandbox of a is open");

    repaired(&db, w, json!({})).await?;
    let again = claim_one(&db).await?;
    assert_eq!(again.attempt.run_id, b.attempt.run_id);
    assert_eq!(again.attempt.repair_pass, 1);
    assert!(claim(&db).await?.is_empty(), "it is open after the repair");
    executor(&db).session_closed(a).await?;
    assert_eq!(claim_one(&db).await?.attempt.run_id, next);
    Ok(())
}

#[tokio::test]
async fn a_repair_waits_for_the_old_session_of_a_for_each_item() -> TestResult {
    let each = json!({"key": "each", "kind": "for_each", "after": ["load"], "items": ["a"],
        "task": {"kind": "sql", "statements": ["SELECT :item"]}});
    let (db, w) = run(json!([sql("load"), each])).await?;
    let load = claim_one(&db).await?;
    executor(&db).end(&load, &End::Succeeded).await?;
    executor(&db).session_closed(&load).await?;
    let item = claim_one(&db).await?;
    executor(&db).end(&item, &failed()).await?;

    let open = (StatusCode::CONFLICT, "KRISHIV_JOB_SESSION_OPEN");
    refused(&db, w, json!({}), open).await?;
    repaired(&db, w, json!({"accept_unfinished": true})).await?;
    let waived = "SELECT task_key || ' ' || repair_pass FROM task_attempts WHERE close_waived_at IS NOT NULL";
    assert_eq!(texts(&db, w, waived).await?, ["each.0 0"]);
    assert_eq!(claim_one(&db).await?.attempt.task_key, "each.0");
    Ok(())
}

#[tokio::test]
async fn one_of_two_repairs_at_once_is_taken_and_a_deleted_jobs_run_is_not_repaired() -> TestResult
{
    let (db, w) = run(json!([sql("a")])).await?;
    step(&db, &[("a", failed())]).await?;
    let (one, two) = tokio::join!(repair(&db, w, json!({})), repair(&db, w, json!({})));
    let mut statuses = [one?.0, two?.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::ACCEPTED, StatusCode::CONFLICT]);
    step(&db, &[("a", failed())]).await?;
    assert_eq!(
        texts(&db, w, ATTEMPTS).await?,
        ["a 1 failed X", "a 1 failed X"]
    );
    exec(&db, w, "DELETE FROM jobs").await?;
    refused(&db, w, json!({}), NOTHING).await
}

#[tokio::test]
async fn a_repair_keeps_what_the_run_is_charged_to() -> TestResult {
    let (db, w) = run(json!([sql("a")])).await?;
    exec(
        &db,
        w,
        "UPDATE runs SET owner_team_id = gen_random_uuid(), cost_tags = '{\"project\": \"x\"}'",
    )
    .await?;
    let charged = "SELECT concat_ws(' ', owner_team_id, cost_tags) FROM runs";
    let before = texts(&db, w, charged).await?;
    step(&db, &[("a", failed())]).await?;
    exec(&db, w, "UPDATE jobs SET cost_tags = '{\"project\": \"y\"}'").await?;
    repaired(&db, w, Value::Null).await?;
    assert_eq!(texts(&db, w, charged).await?, before);
    Ok(())
}
