// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Pipelines.

use krishiv_platform_types::{PersonId, PlatformId as _};
use serde_json::{Value, json};

use super::{Area, Run, TestResult, leaves_its_records, stale, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "pipelines",
    operations: &OPERATIONS,
    // No engine is joined to this installation: the module's `tests/deploy.rs` has the allowed calls.
    without_allowed: &[
        "check_compute_pipelines",
        "deploy_pipeline",
        "pause_pipeline",
        "resume_pipeline",
        "resume_pipeline_deploy",
        "run_pipeline",
        "stop_pipeline",
        "validate_pipeline",
    ],
    without_failed: &[],
    elsewhere: &[],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, walk)
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 14] = [
    "check_compute_pipelines",
    "create_pipeline",
    "delete_pipeline",
    "deploy_pipeline",
    "pause_pipeline",
    "resume_pipeline",
    "resume_pipeline_deploy",
    "run_pipeline",
    "set_pipeline_triggers",
    "stop_pipeline",
    "transfer_pipeline",
    "undelete_pipeline",
    "update_pipeline",
    "validate_pipeline",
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
    run.made("set_pipeline_triggers", with(&id, json!({"triggers": []})))
        .await?;
    run.fails(
        "set_pipeline_triggers",
        with(
            &id,
            json!({"triggers": [{"kind": "target_lag", "seconds": 1}]}),
        ),
    )
    .await?;
    run.fails_with(409, "validate_pipeline", to(&id)).await?;
    run.fails_with(409, "deploy_pipeline", with(&id, json!({})))
        .await?;
    run.fails_with(409, "resume_pipeline_deploy", to(&id))
        .await?;
    run.fails_with(409, "run_pipeline", with(&id, json!({})))
        .await?;
    run.fails_with(409, "pause_pipeline", to(&id)).await?;
    run.given(
        "create_compute",
        with("", json!({"name": "etl", "size": "XS"})),
    )
    .await?;
    run.fails_with(409, "check_compute_pipelines", to("etl"))
        .await?;
    run.fails_with(409, "resume_pipeline", to(&id)).await?;
    run.fails_with(409, "stop_pipeline", to(&id)).await?;
    let nia = PersonId::from_uuid(run.w.nia().await?.0).to_string();
    run.fails("transfer_pipeline", with(&id, json!({"owner": "nia"})))
        .await?;
    run.made("transfer_pipeline", with(&id, json!({"owner": nia})))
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
