// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Pipelines.

use krishiv_platform_types::{IngestStreamId, PipelineId, PlatformId as _};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Area, Run, TestResult, leaves_its_records, stale, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "pipelines",
    operations: &OPERATIONS,
    // No engine is joined to this installation: the module's `tests/deploy.rs` has the allowed calls.
    without_allowed: &[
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
const OPERATIONS: [&str; 15] = [
    "confirm_resync_request",
    "create_pipeline",
    "delete_pipeline",
    "deploy_pipeline",
    "detach_ingest_stream",
    "pause_pipeline",
    "resume_pipeline",
    "resume_pipeline_deploy",
    "resync_ingest_stream",
    "run_pipeline",
    "set_pipeline_triggers",
    "stop_pipeline",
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
    run.fails_with(409, "resume_pipeline", to(&id)).await?;
    run.fails_with(409, "stop_pipeline", to(&id)).await?;
    streams(run, &id).await?;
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

/// Syncs a table of `pipeline` again and takes it out. No engine deploys here, so its stream is written by hand.
async fn streams(run: &mut Run<'_>, pipeline: &str) -> TestResult {
    let stream = IngestStreamId::from_uuid(Uuid::new_v4());
    let mut admin = run.w.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO ingest_streams (org_id, workspace_id, id, owner_kind, owner_id, connection_id, source_object, \
                                     target_table, mode, state) \
         VALUES ($1, $2, $3, 'pipeline', $4, gen_random_uuid(), 'public.orders', 'main.sales.orders', \
                 'snapshot_then_changes', 'streaming')",
    )
    .bind(run.w.org)
    .bind(run.w.ws)
    .bind(stream.as_uuid())
    .bind(pipeline.parse::<PipelineId>()?.as_uuid())
    .execute(&mut admin)
    .await?;
    let stream = stream.to_string();
    run.fails("resync_ingest_stream", with(&stream, json!({"reason": ""})))
        .await?;
    let asked = run
        .made(
            "resync_ingest_stream",
            with(&stream, json!({"reason": "late"})),
        )
        .await?;
    let asked = text(&asked, "id")?;
    run.fails(
        "confirm_resync_request",
        with(&asked, json!({"table_name": "other"})),
    )
    .await?;
    run.made(
        "confirm_resync_request",
        with(&asked, json!({"table_name": "main.sales.orders"})),
    )
    .await?;
    let body = |object: &str| json!({"source_object": object, "reason": "moved"});
    run.fails("detach_ingest_stream", with(&stream, body("public.other")))
        .await?;
    run.made("detach_ingest_stream", with(&stream, body("public.orders")))
        .await?;
    Ok(())
}
