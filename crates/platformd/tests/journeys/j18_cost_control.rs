// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J18 Cost control: attribution by query_tag and team, budgets and alerts checked at the end of a statement, and the
//! compute's statement time limit and queue, and only real work keeping a compute up (CG-1). Checkpoint: Sat 01-23.

use std::collections::BTreeMap;
use std::error::Error;
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use platformd::settings_file::ComputeSettings;
use serde_json::{Value, json};

use super::common::{Install, Step, pending};

#[test]
#[ignore = "CO-1"]
fn s01_a_tagged_statement_is_billed() -> Step {
    pending(
        "CO-1",
        "a statement with a query_tag appears in query history and billing with compute-seconds",
    )
}

#[test]
#[ignore = "CO-1"]
fn s02_a_missing_owner_is_refused() -> Step {
    pending(
        "CO-1",
        "an untagged statement is refused where the owner or team is required",
    )
}

/// The idle timeout s13 sets, the shortest one.
const IDLE_SECONDS: u32 = 60;

/// How much earlier than [`IDLE_SECONDS`] after the platform's record of the statement's end a stop may be.
const IDLE_SLACK_SECONDS: u32 = 5;

/// The compute s13 makes. A journey's install has no compute: `default` is made by the setup page.
const COMPUTE: &str = "probed";

/// A team called `name` and the path of its members.
async fn team(install: &Install, name: &str) -> Result<(String, String), Box<dyn Error>> {
    let team = install
        .console(
            Method::POST,
            "/api/v1/org/teams",
            Some(&json!({ "name": name })),
            None,
        )
        .await?
        .expect(StatusCode::CREATED)?;
    let id = team["id"].as_str().ok_or("a team has its id")?.to_owned();
    let members = format!("/api/v1/org/teams/{id}/members");
    Ok((id, members))
}

/// A budget of 100 core hours a month for `team`, as the answer to its creation.
async fn team_budget(install: &Install, team: &str) -> Result<Value, Box<dyn Error>> {
    install
        .console(
            Method::POST,
            &format!("/api/v1/w/{}/budgets", install.ws),
            Some(&json!({
                "name": "analysts", "scope": { "kind": "team", "id": team },
                "unit": "core_hours", "amount": 100,
            })),
            None,
        )
        .await?
        .expect(StatusCode::CREATED)
}

// A budget takes no webhook yet: `destination_ids` must be empty.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s03_a_budget_is_created() -> Step {
    let install = Install::start().await?;
    let (team, _) = team(&install, "analysts").await?;
    let made = team_budget(&install, &team).await?;
    let id = made["id"].as_str().ok_or("a budget has its id")?;
    let budget = install
        .console(
            Method::GET,
            &format!("/api/v1/w/{}/budgets/{id}", install.ws),
            None,
            None,
        )
        .await?
        .expect(StatusCode::OK)?;
    assert_eq!(budget["scope"]["kind"], "team", "{budget}");
    assert_eq!(budget["scope"]["id"], team.as_str(), "{budget}");
    assert_eq!(budget["amount"].as_f64(), Some(100.0), "{budget}");
    assert_eq!(budget["thresholds"], json!([50, 80, 100]), "{budget}");
    install.stop().await
}

#[test]
#[ignore = "CO-1"]
fn s04_a_budget_alert_fires_at_statement_end() -> Step {
    pending(
        "CO-1",
        "a statement that ends past the budget triggers the alert and the webhook",
    )
}

#[test]
#[ignore = "CO-1"]
fn s05_the_view_shows_spend_per_team() -> Step {
    pending(
        "CO-1",
        "the budget view shows spend against the limit per team",
    )
}

#[test]
#[ignore = "CO-1"]
fn s06_a_run_costs_its_statements() -> Step {
    pending("CO-1", "cost per run of a job is the sum of its statements")
}

#[test]
#[ignore = "CO-1: tag scope follows ID-2 and may move to 0.3"]
fn s07_a_tag_scoped_budget() -> Step {
    pending(
        "CO-1",
        "a budget scoped by a governed tag counts the statements on the tagged objects and alerts past its limit",
    )
}

#[test]
#[ignore = "PG-2"]
fn s08_the_console_shows_cost_and_budgets() -> Step {
    pending(
        "PG-2",
        "the console shows cost per team and the budgets page",
    )
}

#[test]
#[ignore = "CO-1"]
fn s09_the_webhook_is_signed() -> Step {
    pending("CO-1", "the budget alert's webhook payload is signed")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s10_no_access_is_not_found() -> Step {
    let install = Install::start().await?;
    let (team, members) = team(&install, "analysts").await?;
    let made = team_budget(&install, &team).await?;
    let id = made["id"].as_str().ok_or("a budget has its id")?;
    let budget = format!("/api/v1/w/{}/budgets/{id}", install.ws);
    let (inside, inside_token) = install.operator("inside").await?;
    let (_, outside_token) = install.operator("outside").await?;
    install
        .console(
            Method::POST,
            &members,
            Some(&json!({ "principal": inside })),
            None,
        )
        .await?
        .expect(StatusCode::CREATED)?;

    install
        .call(&inside_token, Method::GET, &budget, None, None)
        .await?
        .expect(StatusCode::OK)?;
    for path in [budget.clone(), format!("{budget}/status")] {
        let hidden = install
            .call(&outside_token, Method::GET, &path, None, None)
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        assert!(
            !hidden.to_string().contains("analysts"),
            "the answer names the budget: {hidden}"
        );
    }
    install.stop().await
}

#[test]
#[ignore = "RT2-d: needs a running engine 0.3+ member in the journey stack"]
fn s11_a_statement_past_the_time_limit_ends() -> Step {
    pending(
        "RT2-d",
        "a statement that runs past the compute's time_limit_seconds ends with KRISHIV_QUERY_TIMEOUT, and the compute reports the limit locked",
    )
}

#[test]
#[ignore = "RT2-d: needs a running engine member in the journey stack"]
fn s12_statements_over_concurrency_queue_then_are_refused() -> Step {
    pending(
        "RT2-d",
        "statements past the compute's concurrency wait in its queue and start in turn; one past max_queued is refused with KRISHIV_RESOURCE_GROUP_QUEUE_FULL",
    )
}

/// RT2-e (CG-1): only real work keeps a compute awake. A statement wakes the compute; then a signed-in person only
/// browses (computes, capabilities, catalogs) while `platformd` probes the member's health, and the idle stop still
/// comes, not before its time. The stack has no router, so no Spark Connect client sends health calls of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn s13_probes_keep_a_compute_only_for_its_idle_timeout() -> Step {
    let install = Install::start_with_engine(21_600..=21_609).await?;
    let computes = format!("/api/v1/w/{}/computes", install.ws);
    let probed = format!("{computes}/{COMPUTE}");

    // The shortest idle timeout, so that the step does not wait for long.
    install
        .console(
            Method::POST,
            &computes,
            Some(&json!({ "name": COMPUTE, "size": "XS", "idle_timeout": IDLE_SECONDS })),
            None,
        )
        .await?
        .expect(StatusCode::CREATED)?;

    run_statement(&install).await?;
    let ran = Instant::now();
    let browse = [
        computes.clone(),
        format!("{probed}/capabilities"),
        format!("/api/v1/w/{}/catalogs", install.ws),
    ];
    let stopped_by = ran + Duration::from_secs(u64::from(IDLE_SECONDS) + 120);
    loop {
        for path in &browse {
            install
                .admin(Method::GET, path, None)
                .await?
                .expect(StatusCode::OK)?;
        }
        let compute = install
            .admin(Method::GET, &probed, None)
            .await?
            .expect(StatusCode::OK)?;
        if compute["state"] == "stopped" {
            break;
        }
        if Instant::now() > stopped_by {
            return Err(format!("browsing kept the compute up: {compute}").into());
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }

    // Both times are the database's own, so how late the loop above saw the stop does not count.
    let mut db = install.db.connect_admin().await?;
    let idle: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM i.stopped_at - s.finished_at)::float8
         FROM compute_intervals i
         JOIN console_statements s USING (org_id, workspace_id, compute_id)
         WHERE i.org_id = $1 AND i.workspace_id = $2 AND i.compute_name = $3",
    )
    .bind(install.org)
    .bind(install.workspace)
    .bind(COMPUTE)
    .fetch_one(&mut db)
    .await?;
    // The platform learns that a statement ended a moment after the engine's idle clock started.
    assert!(
        idle >= f64::from(IDLE_SECONDS - IDLE_SLACK_SECONDS),
        "stopped {idle} s after the statement ended"
    );

    let reason: Option<String> = sqlx::query_scalar(
        "SELECT stop_reason FROM computes WHERE org_id = $1 AND workspace_id = $2 AND name = $3",
    )
    .bind(install.org)
    .bind(install.workspace)
    .bind(COMPUTE)
    .fetch_one(&mut db)
    .await?;
    assert_eq!(reason.as_deref(), Some("IdleStop"));
    install.stop().await
}

/// Runs `SELECT 1` on [`COMPUTE`], waiting for its compute to start.
async fn run_statement(install: &Install) -> Step {
    let statements = format!("/api/v1/w/{}/statements", install.ws);
    let mut statement = install
        .admin(
            Method::POST,
            &statements,
            Some(&json!({ "text": "SELECT 1", "compute": COMPUTE, "wait_timeout": 30 })),
        )
        .await?
        .expect(StatusCode::OK)?;
    let deadline = Instant::now() + Duration::from_secs(180);
    while statement["state"] == "pending" || statement["state"] == "running" {
        if Instant::now() > deadline {
            return Err(format!("the statement did not end: {statement}").into());
        }
        let id = statement["id"].as_str().ok_or("a statement has its id")?;
        statement = install
            .admin(
                Method::GET,
                &format!("{statements}/{id}?wait_timeout=10"),
                None,
            )
            .await?
            .expect(StatusCode::OK)?;
    }
    assert_eq!(statement["state"], "succeeded", "{statement}");
    Ok(())
}

#[test]
#[ignore = "K2-E1: the engine does not report a query's kind (work or metadata)"]
fn s14_metadata_statements_do_not_keep_a_compute_up() -> Step {
    pending(
        "K2-E1",
        "SHOW and DESCRIBE statements alone do not keep a compute past its idle timeout, while a CACHE TABLE does",
    )
}

/// A rate in the settings file reaches the answers that carry a cost.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s15_a_rate_in_the_file_prices_usage_runs_and_budgets() -> Step {
    let install = Install::start_priced(ComputeSettings {
        currency: Some("EUR".to_owned()),
        cost_per_hour: ["XS", "S", "M", "L", "XL"]
            .into_iter()
            .map(|size| (size.to_owned(), 120))
            .collect::<BTreeMap<_, _>>(),
    })
    .await?;
    let ws = format!("/api/v1/w/{}", install.ws);
    install
        .console(
            Method::POST,
            &format!("{ws}/jobs"),
            Some(&json!({
                "name": "nightly",
                "definition": {
                    "tasks": [{ "key": "load", "kind": "sql", "statements": ["SELECT 1"] }]
                }
            })),
            None,
        )
        .await?
        .expect(StatusCode::CREATED)?;
    let run = install
        .console(Method::POST, &format!("{ws}/jobs/nightly:run"), None, None)
        .await?
        .expect(StatusCode::ACCEPTED)?;
    assert_eq!(run["currency"], "EUR", "{run}");
    assert_eq!(run["cost"], Value::Null, "{run}");
    let run = run["id"].as_str().ok_or("a run has its id")?;
    // Half an hour of size M for the run.
    let mut tx = install
        .db
        .store
        .workspace(install.org, install.workspace)
        .await?;
    sqlx::query(
        "INSERT INTO usage_hours (org_id, workspace_id, hour_start, compute_id, compute_name, member_id, \
         compute_size, billable, attribution, job_run_id, quantity_us) \
         VALUES ($1, $2, date_trunc('hour', now(), 'UTC'), 'c', 'c', 'm', 'M', true, 'idle', $3, 1800000000)",
    )
    .bind(install.org)
    .bind(install.workspace)
    .bind(run)
    .execute(&mut *tx)
    .await?;
    // The day's sum of it, which the usage split keeps and the forecast reads. The first day of the next month has the
    // same, so that the forecast reads one of the two also when the month ends between this and the request.
    sqlx::query(
        "INSERT INTO usage_day_sums (org_id, workspace_id, dimension, value, day, compute_size, size_cores, \
         quantity_us, final_us) \
         SELECT $1, $2, 'workspace', '', day::date, 'M', 0, 1800000000, 1800000000 \
         FROM (SELECT now() AT TIME ZONE 'UTC' AS today) t, \
              unnest(ARRAY[today, date_trunc('month', today) + interval '1 month']) day",
    )
    .bind(install.org)
    .bind(install.workspace)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let get = async |uri: String| -> Result<Value, Box<dyn Error>> {
        install
            .console(Method::GET, &uri, None, None)
            .await?
            .expect(StatusCode::OK)
    };
    let usage = get(format!("{ws}/usage")).await?;
    assert_eq!(usage["cost"], 60, "{usage}");
    assert_eq!(usage["currency"], "EUR", "{usage}");
    let forecast = get(format!("{ws}/usage/forecast")).await?;
    assert_eq!(forecast["spent"], 60, "{forecast}");
    assert_eq!(forecast["currency"], "EUR", "{forecast}");
    let priced = get(format!("{ws}/runs/{run}")).await?;
    assert_eq!(priced["cost"], 60, "{priced}");
    assert_eq!(priced["currency"], "EUR", "{priced}");
    let budget = install
        .console(
            Method::POST,
            &format!("{ws}/budgets"),
            Some(&json!({
                "name": "all", "scope": { "kind": "workspace" },
                "unit": "cost", "amount": 1000,
            })),
            None,
        )
        .await?
        .expect(StatusCode::CREATED)?;
    let id = budget["id"].as_str().ok_or("a budget has its id")?;
    let status = get(format!("{ws}/budgets/{id}/status")).await?;
    assert_eq!(status["currency"], "EUR", "{status}");
    assert_eq!(status["cost_missing_sizes"], json!([]), "{status}");
    install.stop().await
}
