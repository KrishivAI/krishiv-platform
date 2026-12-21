// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J18 Cost control: attribution by query_tag and team, budgets and alerts checked at the end of a statement, and the
//! compute's statement time limit and queue, and only real work keeping a compute up (CG-1). Checkpoint: Sat 01-23.

use super::common::{Step, pending};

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

#[test]
#[ignore = "CO-1"]
fn s03_a_budget_is_created() -> Step {
    pending(
        "CO-1",
        "a team budget is created with a limit and a webhook",
    )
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

#[test]
#[ignore = "CO-1"]
fn s10_no_access_is_not_found() -> Step {
    pending("CO-1", "a person outside the team cannot read its budget")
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
