// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! What time costs: the declared tag keys and the budgets.

use serde_json::{Value, json};

use super::{Area, Run, TestResult, stale, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "cost",
    operations: 4,
    without_allowed: &[],
    without_failed: &[],
    elsewhere: &[],
};

/// The declared tag keys and a budget.
pub(crate) async fn walk(run: &mut Run<'_>) -> TestResult {
    run.area = AREA.name;
    let keys = |key: &str| json!({"keys": [{"key": key}]});
    run.made("declare_cost_tags", with("", keys("team")))
        .await?;
    run.fails("declare_cost_tags", stale("", keys("project")))
        .await?;
    let budget = || json!({"name": "all", "scope": {"kind": "workspace"}, "unit": "core_hours", "amount": 100});
    let made = run.made("create_budget", with("", budget())).await?;
    let id = text(&made, "id")?;
    run.fails("create_budget", with("", budget())).await?;
    run.made("update_budget", with(&id, json!({"amount": 200})))
        .await?;
    run.fails("update_budget", stale(&id, json!({"amount": 300})))
        .await?;
    run.fails("delete_budget", stale(&id, Value::Null)).await?;
    run.made("delete_budget", to(&id)).await?;
    Ok(())
}
