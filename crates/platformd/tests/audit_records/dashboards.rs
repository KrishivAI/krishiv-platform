// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The saved queries and the dashboards.

use serde_json::{Value, json};

use super::{Area, Run, TestResult, stale, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "dashboards",
    operations: 8,
    without_allowed: &[],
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
        run.fails_with(412, delete, stale(&id, Value::Null)).await?;
        run.made(delete, to(&id)).await?;
    }
    Ok(())
}
