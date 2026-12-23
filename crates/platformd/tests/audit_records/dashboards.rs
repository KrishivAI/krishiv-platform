// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The saved queries, the dashboards and the alerts.

use serde_json::{Value, json};

use super::{Area, Run, TestResult, stale, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "dashboards",
    operations: 13,
    // Needs an engine that answers a statement; the dashboards crate's tests have one.
    without_allowed: &["evaluate_alert"],
    without_failed: &[],
    elsewhere: &[],
};

/// A saved query and a dashboard, the same calls for both.
pub(crate) async fn walk(run: &mut Run<'_>) -> TestResult {
    run.area = AREA.name;
    let query = |sql: &str| json!({"version": 1, "title": "Sales", "sql": sql});
    let board = |title: &str| json!({"version": 1, "title": title, "panels": []});
    for (operations, first, second) in [
        (
            [
                "create_saved_query",
                "update_saved_query",
                "restore_saved_query",
                "delete_saved_query",
            ],
            query("SELECT 1"),
            query("SELECT 2"),
        ),
        (
            [
                "create_dashboard",
                "update_dashboard",
                "restore_dashboard",
                "delete_dashboard",
            ],
            board("One"),
            board("Two"),
        ),
    ] {
        let [create, update, restore, delete] = operations;
        let body = json!({"name": "sales", "document": first});
        let made = run.made(create, with("", body.clone())).await?;
        let id = text(&made, "id")?;
        run.fails_with(409, create, with("", body)).await?;
        let body = json!({"document": second});
        run.made(update, with(&id, body.clone())).await?;
        run.fails_with(412, update, stale(&id, body)).await?;
        let body = json!({"number": 1});
        run.made(restore, with(&id, body.clone())).await?;
        run.fails_with(412, restore, stale(&id, body)).await?;
        if create == "create_dashboard" {
            run.made("run_dashboard", with(&id, json!({}))).await?;
            // A variable the dashboard does not have.
            let body = json!({"variables": {"nobody": "1"}});
            run.fails_with(400, "run_dashboard", with(&id, body))
                .await?;
        }
        run.fails_with(412, delete, stale(&id, Value::Null)).await?;
        run.made(delete, to(&id)).await?;
    }
    Ok(())
}

/// An alert on a saved query whose compute, `compute`, its user stopped: it does not start for a statement.
pub(crate) async fn alert(run: &mut Run<'_>, compute: &str) -> TestResult {
    run.area = AREA.name;
    let document = json!({"version": 1, "title": "Sales", "sql": "SELECT 1", "compute": compute});
    let body = json!({"name": "orders", "document": document});
    let orders = run.made("create_saved_query", with("", body)).await?;
    let document = json!({
        "version": 1, "title": "Too few orders", "saved_query": "orders",
        "condition": {"type": "any_rows"}, "every_minutes": 60
    });
    let body = json!({"name": "few", "document": document, "saved_query_version": 1});
    let few = run.made("create_alert", with("", body.clone())).await?;
    let few = text(&few, "id")?;
    run.fails_with(409, "create_alert", with("", body)).await?;
    let body = json!({"enabled": false});
    run.made("update_alert", with(&few, body.clone())).await?;
    run.fails_with(412, "update_alert", stale(&few, body))
        .await?;
    run.fails("evaluate_alert", to(&few)).await?;
    run.fails_with(412, "delete_alert", stale(&few, Value::Null))
        .await?;
    run.made("delete_alert", to(&few)).await?;
    run.made("delete_saved_query", to(&text(&orders, "id")?))
        .await?;
    Ok(())
}
