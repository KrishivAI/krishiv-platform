// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Trigger loop's pass on a real Postgres: journey step 2 (a cron fires once per instant across two copies) and step 8
//! (overlap `skip`), the policies `queue` and `replace`, missed fires, and a broken trigger beside a good one.

use std::error::Error;

use jiff::Timestamp;
use krishiv_platform_jobs::model::RunState;
use krishiv_platform_jobs::trigger::{self, TriggerKey};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PersonId, PlatformId, RunId, ServicePrincipalId, TriggerId};
use serde_json::{Value, json};
use sqlx::Row as _;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// 02:00 in Berlin in winter.
const FIRE: &str = "2026-12-01T01:00:00Z";

const CANCELLED: &str = "krishiv_platform_jobs_runs_total{state=\"cancelled\",trigger=\"cron\"} ";
const SKIPPED: &str = "krishiv_platform_jobs_runs_total{state=\"skipped\",trigger=\"cron\"} ";

/// Asserts that `metrics` counted `n` runs under `series`.
fn assert_counted(metrics: &Metrics, series: &str, n: usize) {
    let (text, want) = (metrics.render(), format!("{series}{n}"));
    assert!(text.lines().any(|l| l == want), "{want}\n{text}");
}

struct Workspace {
    org: Uuid,
    ws: Uuid,
}

async fn workspace(db: &TestDb, label: &str) -> Result<Workspace, Box<dyn Error>> {
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
        .bind(org)
        .bind(label)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, $3, $3, $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Workspace { org, ws })
}

fn cron(expression: &str, overlap: &str) -> Value {
    json!({"kind": "cron", "expression": expression, "time_zone": "Europe/Berlin", "overlap": overlap})
}

/// A job of two tasks (`check` after `load`) with `triggers`, each due first at `first`.
async fn job(
    db: &TestDb,
    w: &Workspace,
    triggers: &[Value],
    first: &str,
) -> Result<Vec<TriggerKey>, Box<dyn Error>> {
    let (job, version, owner) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::new_v4());
    let definition = json!({
        "tasks": [
            {"key": "load", "kind": "sql", "statements": ["SELECT 1"]},
            {"key": "check", "kind": "sql", "statements": ["SELECT 2"], "after": ["load"]}
        ],
        "parameters": {"day": "today"}
    });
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
    .bind(definition)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    let mut keys = Vec::new();
    for spec in triggers {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO job_triggers (org_id, workspace_id, id, job_id, kind, spec, created_by, next_fire_at) \
             VALUES ($1, $2, $3, $4, 'cron', $5, $6, $7::text::timestamptz)",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(id)
        .bind(job)
        .bind(spec)
        .bind(owner)
        .bind(first)
        .execute(&mut *tx)
        .await?;
        keys.push(TriggerKey {
            org_id: w.org,
            workspace_id: w.ws,
            job_id: job,
            trigger_id: id,
        });
    }
    tx.commit().await?;
    Ok(keys)
}

/// `sql`'s rows in the workspace, each as its one text column.
async fn texts(
    db: &TestDb,
    w: &Workspace,
    sql: &'static str,
) -> Result<Vec<String>, Box<dyn Error>> {
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    let rows = sqlx::query(sql).fetch_all(&mut *tx).await?;
    rows.iter()
        .map(|r| Ok(r.try_get::<String, _>(0)?))
        .collect()
}

async fn exec(db: &TestDb, w: &Workspace, sql: &'static str) -> TestResult {
    let mut tx = db.store.workspace(w.org, w.ws).await?;
    sqlx::query(sql).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

const RUNS: &str = "SELECT concat_ws(' ', to_char(fire_time AT TIME ZONE 'UTC', 'DD HH24:MI'), state, skip_reason, \
                           overlap_outcome) FROM runs ORDER BY fire_time, id";

#[tokio::test]
async fn step_2_cron_fires_once_per_instant_across_copies() -> TestResult {
    let db = TestDb::new().await?;
    let metrics = Metrics::new();
    let (a, b) = (workspace(&db, "a").await?, workspace(&db, "b").await?);
    let key = job(&db, &a, &[cron("0 2 * * *", "skip")], FIRE).await?[0];
    job(&db, &b, &[cron("0 2 * * *", "skip")], FIRE).await?;

    let early = trigger::pass(&db.store, &metrics, "2026-12-01T00:59:59Z".parse()?).await?;
    assert!(early.fired.is_empty() && early.failed.is_empty());

    // The job of `a` runs as a service principal; that of `b` as a principal without a row.
    exec(
        &db,
        &a,
        "INSERT INTO principals (org_id, id, kind, name, name_key) \
         SELECT org_id, run_as_principal, 'service', 'Loader', 'loader' FROM jobs",
    )
    .await?;
    let now: Timestamp = "2026-12-01T01:00:00.7Z".parse()?;
    let (one, two) = tokio::join!(
        trigger::pass(&db.store, &metrics, now),
        trigger::pass(&db.store, &metrics, now)
    );
    let (one, two) = (one?, two?);
    assert!(
        one.failed.is_empty() && two.failed.is_empty(),
        "{one:?} {two:?}"
    );
    assert_eq!(one.fired.len() + two.fired.len(), 2, "{one:?} {two:?}");
    for w in [&a, &b] {
        assert_eq!(texts(&db, w, RUNS).await?, ["01 01:00 queued"]);
        assert_eq!(
            texts(
                &db,
                w,
                "SELECT concat_ws(' ', task_key, repair_pass, attempt, state, task_kind) FROM task_attempts"
            )
            .await?,
            ["load 0 1 pending sql"]
        );
        assert_eq!(
            texts(
                &db,
                w,
                "SELECT concat_ws(' ', seq, kind, detail->>'state') FROM job_run_events"
            )
            .await?,
            ["1 run.state queued"]
        );
        assert_eq!(
            texts(
                &db,
                w,
                "SELECT concat_ws(' ', o.type, o.seq, o.data->>'state', o.actor->>'system') FROM outbox o \
                 JOIN runs r ON r.id = o.subject_id AND r.workspace_id = o.workspace_id"
            )
            .await?,
            ["run.state 1 queued jobs.trigger"]
        );
        assert_eq!(
            texts(
                &db,
                w,
                "SELECT to_char(next_fire_at AT TIME ZONE 'UTC', 'DD HH24:MI') FROM job_triggers"
            )
            .await?,
            ["02 01:00"]
        );
    }
    assert_eq!(
        texts(
            &db,
            &a,
            "SELECT concat_ws(' ', trigger_kind, parameters->>'day') FROM runs"
        )
        .await?,
        ["cron today"]
    );
    // A root attempt was due when its run was queued: the wait metric counts from the fire time only then.
    assert_eq!(
        texts(
            &db,
            &a,
            "SELECT bool_and(t.not_before = r.queued_at)::text FROM task_attempts t JOIN runs r ON r.id = t.run_id"
        )
        .await?,
        ["true"]
    );

    // A fire repeated for the same instant (its move of `next_fire_at` undone) finds its run and adds nothing.
    exec(
        &db,
        &a,
        "UPDATE job_triggers SET next_fire_at = '2026-12-01T01:00:00Z'",
    )
    .await?;
    exec(&db, &a, "UPDATE runs SET state = 'succeeded'").await?;
    let again = trigger::fire(&db.store, &metrics, &key, now)
        .await?
        .ok_or("not due")?;
    assert_eq!(again.run, None);
    assert_eq!(texts(&db, &a, RUNS).await?, ["01 01:00 succeeded"]);
    assert_eq!(trigger::fire(&db.store, &metrics, &key, now).await?, None);

    // Each workspace has the one audit record of its one run.
    let mut conn = db.connect_admin().await?;
    for w in [&a, &b] {
        let mut tx = db.store.workspace(w.org, w.ws).await?;
        let (run, trigger, run_as): (Uuid, Uuid, Uuid) = sqlx::query_as(
            "SELECT r.id, t.id, r.run_as_principal FROM runs r JOIN job_triggers t ON t.id = r.trigger_id",
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        let (run, trigger) = (RunId::from_uuid(run), TriggerId::from_uuid(trigger));
        let records: Vec<String> = sqlx::query_scalar(
            "SELECT concat_ws(' ', action, outcome, object_kind, details->>'actor', details->>'trigger', \
                              details->>'run_id', details->>'trigger_id', principal_kind, principal_id, \
                              principal_name) \
             FROM audit_records WHERE workspace_id = $1",
        )
        .bind(w.ws)
        .fetch_all(&mut conn)
        .await?;
        let principal = if w.ws == a.ws {
            format!("service {} Loader", ServicePrincipalId::from_uuid(run_as))
        } else {
            format!("person {}", PersonId::from_uuid(run_as))
        };
        let want = format!("job.run allowed job scheduler cron {run} {trigger} {principal}");
        assert_eq!(records, [want]);
    }
    Ok(())
}

#[tokio::test]
async fn step_8_overlap_skip() -> TestResult {
    let db = TestDb::new().await?;
    let metrics = Metrics::new();
    let w = workspace(&db, "w").await?;
    // Two triggers of one job due together: one run starts, the other fire finds it.
    let both = [cron("0 * * * *", "skip"), cron("0 2 * * *", "skip")];
    job(&db, &w, &both, FIRE).await?;
    let done = trigger::pass(&db.store, &metrics, FIRE.parse()?).await?;
    let states: Vec<_> = done
        .fired
        .iter()
        .filter_map(|(_, f)| f.run)
        .map(|r| r.1)
        .collect();
    assert_eq!(states, [RunState::Queued, RunState::Skipped], "{done:?}");
    assert_counted(&metrics, SKIPPED, 1);
    assert_eq!(
        texts(&db, &w, "SELECT concat_ws(' ', state, skip_reason, ended_at IS NOT NULL) FROM runs ORDER BY state")
            .await?,
        ["queued f", "skipped overlap t"]
    );
    assert_eq!(
        texts(&db, &w, "SELECT task_key FROM task_attempts").await?,
        ["load"],
        "a skipped run has no attempt"
    );
    Ok(())
}

#[tokio::test]
async fn overlap_queue_holds_ten_then_skips() -> TestResult {
    let db = TestDb::new().await?;
    let metrics = Metrics::new();
    let w = workspace(&db, "w").await?;
    job(&db, &w, &[cron("* * * * *", "queue")], FIRE).await?;
    let fire: Timestamp = FIRE.parse()?;
    for minute in 0..12 {
        let now = fire.checked_add(jiff::SignedDuration::from_mins(minute))?;
        let done = trigger::pass(&db.store, &metrics, now).await?;
        assert_eq!((done.fired.len(), done.failed.len()), (1, 0), "{done:?}");
        if minute == 0 {
            exec(&db, &w, "UPDATE runs SET state = 'running'").await?;
        }
    }
    let runs = texts(&db, &w, RUNS).await?;
    assert_eq!(runs[0], "01 01:00 running");
    assert_eq!(runs[1], "01 01:01 queued queued");
    assert_eq!(runs[10], "01 01:10 queued queued");
    assert_eq!(runs[11], "01 01:11 skipped overlap skipped");
    Ok(())
}

#[tokio::test]
async fn overlap_replace_ends_a_waiting_run_and_marks_a_running_one() -> TestResult {
    let db = TestDb::new().await?;
    let metrics = Metrics::new();
    let w = workspace(&db, "w").await?;
    job(&db, &w, &[cron("* * * * *", "replace")], FIRE).await?;
    trigger::pass(&db.store, &metrics, FIRE.parse()?).await?;
    trigger::pass(&db.store, &metrics, "2026-12-01T01:01:00Z".parse()?).await?;
    assert_eq!(
        texts(&db, &w, RUNS).await?,
        ["01 01:00 cancelled replaced", "01 01:01 queued"]
    );
    assert_counted(&metrics, CANCELLED, 1);
    assert_eq!(
        texts(&db, &w, "SELECT state FROM task_attempts ORDER BY run_id").await?,
        ["cancelled", "pending"]
    );
    let moves = "SELECT concat_ws(' ', e.seq, e.kind, e.detail->>'state') FROM job_run_events e \
                 JOIN runs r ON r.id = e.run_id WHERE r.state = 'cancelled' ORDER BY e.seq";
    assert_eq!(
        texts(&db, &w, moves).await?,
        [
            "1 run.state queued",
            "2 task_attempt.state cancelled",
            "3 run.state cancelled"
        ]
    );

    let started = "UPDATE runs SET state = 'running' WHERE state = 'queued'";
    exec(&db, &w, started).await?;
    // A running run whose only attempt is not yet claimed ends at once, and nothing holds the new one.
    trigger::pass(&db.store, &metrics, "2026-12-01T01:02:00Z".parse()?).await?;
    assert_eq!(
        texts(&db, &w, RUNS).await?[1..],
        ["01 01:01 cancelled replaced", "01 01:02 queued"]
    );

    // One with a running attempt is marked, and the new run waits behind it.
    exec(&db, &w, started).await?;
    exec(
        &db,
        &w,
        "UPDATE task_attempts SET state = 'running' WHERE state = 'pending'",
    )
    .await?;
    trigger::pass(&db.store, &metrics, "2026-12-01T01:03:00Z".parse()?).await?;
    assert_eq!(
        texts(&db, &w, RUNS).await?[2..],
        ["01 01:02 cancelling replaced", "01 01:03 queued queued"]
    );
    // The one that ended at once is counted; the one still running has not ended.
    assert_counted(&metrics, CANCELLED, 2);
    assert_eq!(
        texts(
            &db,
            &w,
            "SELECT state FROM runs WHERE cancel_requested_at IS NOT NULL ORDER BY fire_time"
        )
        .await?,
        ["cancelled", "cancelling"]
    );
    Ok(())
}

#[tokio::test]
async fn overlap_replace_skips_while_the_job_is_full_of_runs_still_stopping() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, "w").await?;
    job(&db, &w, &[cron("* * * * *", "replace")], FIRE).await?;
    trigger::pass(&db.store, &Metrics::new(), FIRE.parse()?).await?;
    exec(&db, &w, "UPDATE runs SET state = 'running'").await?;
    exec(&db, &w, "UPDATE task_attempts SET state = 'running'").await?;
    // Up to the limit of 50, each with an attempt that has to stop.
    exec(
        &db,
        &w,
        "WITH r AS (INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, \
                                      trigger_kind, run_as_principal) \
                    SELECT org_id, workspace_id, gen_random_uuid(), job_id, job_name, job_version_id, 'running', \
                           'manual', run_as_principal FROM runs, generate_series(1, 49) \
                    RETURNING org_id, workspace_id, id, job_version_id) \
         INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, task_kind, \
                                    job_version_id) \
         SELECT org_id, workspace_id, id, 'load', 0, 1, 'running', 'sql', job_version_id FROM r",
    )
    .await?;
    trigger::pass(&db.store, &Metrics::new(), "2026-12-01T01:01:00Z".parse()?).await?;
    assert_eq!(
        texts(
            &db,
            &w,
            "SELECT concat_ws(' ', state, count(*)) FROM runs GROUP BY state ORDER BY state"
        )
        .await?,
        ["cancelling 50", "skipped 1"]
    );
    Ok(())
}

#[tokio::test]
async fn missed_fires_are_skipped_runs_and_one_summary() -> TestResult {
    let db = TestDb::new().await?;
    let metrics = Metrics::new();
    let w = workspace(&db, "w").await?;
    job(&db, &w, &[cron("* * * * *", "skip")], FIRE).await?;
    // Five hours down: 01:00 to 06:00 is 301 fires, the last of them runs.
    let done = trigger::pass(&db.store, &metrics, "2026-12-01T06:00:30Z".parse()?).await?;
    assert_eq!(done.fired.len(), 1, "{done:?}");
    assert_eq!(done.fired[0].1.missed, trigger::MAX_MISSED_ROWS);
    assert_eq!(
        texts(&db, &w, "SELECT concat_ws(' ', state, skip_reason, count(*)) FROM runs GROUP BY state, skip_reason \
                        ORDER BY state")
            .await?,
        ["queued 1", "skipped missed_window 100"]
    );
    assert_counted(&metrics, SKIPPED, 100);
    assert_eq!(
        texts(
            &db,
            &w,
            "SELECT concat_ws(' ', r.state, e.seq, e.detail->>'missed', e.detail->>'at_least') \
             FROM job_run_events e JOIN runs r ON r.id = e.run_id WHERE e.kind = 'run.missed_fires'"
        )
        .await?,
        ["queued 2 200 false"]
    );

    // A fire older than the window with none inside it: no run starts.
    let late = workspace(&db, "late").await?;
    job(&db, &late, &[cron("0 2 * * *", "skip")], FIRE).await?;
    trigger::pass(&db.store, &metrics, "2026-12-01T06:00:40Z".parse()?).await?;
    assert_eq!(
        texts(&db, &late, RUNS).await?,
        ["01 01:00 skipped missed_window"]
    );
    assert!(
        texts(&db, &late, "SELECT task_key FROM task_attempts")
            .await?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn a_broken_trigger_leaves_the_others_to_fire_and_a_disabled_one_is_not_due() -> TestResult {
    let db = TestDb::new().await?;
    let metrics = Metrics::new();
    let w = workspace(&db, "w").await?;
    let unread = json!({"kind": "cron", "from_a_newer_release": true});
    let broken = job(&db, &w, &[unread], "2026-12-01T00:59:00Z").await?[0];
    let off = workspace(&db, "off").await?;
    job(&db, &off, &[cron("0 2 * * *", "skip")], FIRE).await?;
    exec(&db, &off, "UPDATE job_triggers SET enabled = false").await?;
    let good = job(&db, &w, &[cron("0 2 * * *", "skip")], FIRE).await?[0];
    let done = trigger::pass(&db.store, &metrics, FIRE.parse()?).await?;
    assert_eq!(
        done.failed.iter().map(|f| f.0).collect::<Vec<_>>(),
        [broken]
    );
    assert_eq!(done.fired.iter().map(|f| f.0).collect::<Vec<_>>(), [good]);
    assert_eq!(texts(&db, &w, RUNS).await?, ["01 01:00 queued"]);
    assert!(texts(&db, &off, RUNS).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_run_of_a_fire_is_charged_as_its_job_is_then() -> TestResult {
    let db = TestDb::new().await?;
    let w = workspace(&db, "a").await?;
    job(&db, &w, &[cron("0 2 * * *", "queue")], FIRE).await?;
    exec(
        &db,
        &w,
        "INSERT INTO principals (org_id, id, kind, name, name_key) \
         SELECT org_id, gen_random_uuid(), 'team', 'mine', 'mine' FROM jobs",
    )
    .await?;
    exec(
        &db,
        &w,
        "UPDATE jobs SET owner_team_id = p.id, cost_tags = '{\"project\": \"x\"}' FROM principals p \
         WHERE p.org_id = jobs.org_id AND p.name = 'mine'",
    )
    .await?;
    let metrics = Metrics::new();
    trigger::pass(&db.store, &metrics, FIRE.parse()?).await?;
    exec(
        &db,
        &w,
        "UPDATE jobs SET owner_team_id = NULL, cost_tags = '{}'",
    )
    .await?;
    trigger::pass(&db.store, &metrics, "2026-12-02T01:00:00Z".parse()?).await?;
    let charged = "SELECT concat_ws(' ', coalesce(p.name, 'none'), r.cost_tags::text) \
                   FROM runs r LEFT JOIN principals p ON p.id = r.owner_team_id ORDER BY r.fire_time";
    assert_eq!(
        texts(&db, &w, charged).await?,
        ["mine {\"project\": \"x\"}", "none {}"]
    );
    Ok(())
}

#[tokio::test]
async fn nothing_fires_while_the_install_is_held_or_for_a_time_inside_the_hold() -> TestResult {
    let db = TestDb::new().await?;
    let metrics = Metrics::new();
    let w = workspace(&db, "a").await?;
    // Every ten minutes from 01:00 UTC; the hold lasts from 00:55 to 01:20, a fire time.
    job(&db, &w, &[cron("*/10 * * * *", "skip")], FIRE).await?;
    db.hold("2026-12-01T00:55:00Z".parse()?).await?;
    let held = trigger::pass(&db.store, &metrics, "2026-12-01T01:15:00Z".parse()?).await?;
    assert!(held.fired.is_empty() && held.failed.is_empty(), "{held:?}");
    assert!(texts(&db, &w, RUNS).await?.is_empty());

    db.release("2026-12-01T01:20:00Z".parse()?).await?;
    trigger::pass(&db.store, &metrics, "2026-12-01T01:25:00Z".parse()?).await?;
    let missed = [
        "01 01:00 skipped missed_window",
        "01 01:10 skipped missed_window",
        "01 01:20 skipped missed_window",
    ];
    assert_eq!(texts(&db, &w, RUNS).await?, missed);
    trigger::pass(&db.store, &metrics, "2026-12-01T01:30:00Z".parse()?).await?;
    let runs = texts(&db, &w, RUNS).await?;
    assert_eq!(
        runs.get(3).map(String::as_str),
        Some("01 01:30 queued"),
        "{runs:?}"
    );
    Ok(())
}
