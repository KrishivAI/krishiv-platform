// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Pipelines.

use serde_json::{Value, json};

use super::{Area, Run, TestResult, leaves_its_records, stale, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "pipelines",
    operations: &OPERATIONS,
    without_allowed: &[],
    without_failed: &[],
    elsewhere: &[],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, walk)
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 4] = [
    "create_pipeline",
    "delete_pipeline",
    "undelete_pipeline",
    "update_pipeline",
];

/// Makes, changes, deletes and restores a pipeline.
async fn walk(run: &mut Run<'_>) -> TestResult {
    let pipeline = json!({"name": "orders"});
    let made = run
        .made("create_pipeline", with("", pipeline.clone()))
        .await?;
    run.fails("create_pipeline", with("", pipeline.clone()))
        .await?;
    let id = text(&made, "id")?;
    run.made("update_pipeline", with(&id, json!({"description": "new"})))
        .await?;
    run.fails(
        "update_pipeline",
        stale(&id, json!({"description": "other"})),
    )
    .await?;
    run.fails("delete_pipeline", stale(&id, Value::Null))
        .await?;
    run.made("delete_pipeline", to(&id)).await?;
    // Another pipeline has the name now, so the deleted one cannot come back.
    let other = run.made("create_pipeline", with("", pipeline)).await?;
    run.fails("undelete_pipeline", to(&id)).await?;
    run.made("delete_pipeline", to(&text(&other, "id")?))
        .await?;
    run.made("undelete_pipeline", to(&id)).await?;
    Ok(())
}
