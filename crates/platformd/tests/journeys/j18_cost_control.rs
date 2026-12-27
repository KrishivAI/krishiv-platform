// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J18 Cost control: attribution by query_tag and team, budgets and alerts checked at the end of a statement, and the
//! compute's statement time limit and queue, and only real work keeping a compute up (CG-1). Checkpoint: Sat 01-23.

use std::collections::BTreeMap;
use std::error::Error;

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

#[test]
#[ignore = "RT2-e: needs a running engine member in the journey stack"]
fn s13_probes_keep_a_compute_only_for_its_idle_timeout() -> Step {
    pending(
        "RT2-e",
        "a compute woken by a signed-in client that only sends health calls and catalog browsing stays up for its idle timeout, its session survives that time, then it stops with IdleStop",
    )
}

#[test]
#[ignore = "K2-E1: the engine does not report a query's kind (work or metadata)"]
fn s14_metadata_statements_do_not_keep_a_compute_up() -> Step {
    pending(
        "K2-E1",
        "SHOW and DESCRIBE statements alone do not keep a compute past its idle timeout, while a CACHE TABLE does",
    )
}

/// A rate in the settings file reaches the three answers that carry a cost.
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
