// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Pipelines.

use krishiv_platform_types::{
    IngestStreamId, PipelineId, PipelineUpdateId, PlatformId as _, ResyncRequestId,
};
use serde_json::json;
use uuid::Uuid;

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: &[],
    query: |_, _| None,
    body: |_, operation| match operation {
        "create_pipeline" => Some(json!({"name": "walked"})),
        "deploy_pipeline" | "run_pipeline" => Some(json!({})),
        "set_pipeline_triggers" => Some(json!({"triggers": []})),
        "detach_ingest_stream" => {
            Some(json!({"source_object": "public.orders", "reason": "walked"}))
        }
        "resync_ingest_stream" => Some(json!({"reason": "walked"})),
        "confirm_resync_request" => Some(json!({"table_name": "orders"})),
        "update_pipeline" => Some(json!({"description": "new"})),
        _ => None,
    },
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("confirm_resync_request", [404, 404, 404, 404]),
    // 400: this installation has no storage of its own, so a pipeline must name its folder.
    ("create_pipeline", [403, 403, 404, 400]),
    ("delete_pipeline", [404, 404, 404, 404]),
    ("deploy_pipeline", [404, 404, 404, 404]),
    ("detach_ingest_stream", [404, 404, 404, 404]),
    // No engine is set up, so the pages of a dataset answer `409 KRISHIV_PIPELINE_DEPLOY_UNAVAILABLE` before they look
    // for the table.
    ("get_dataset_refresh", [409, 409, 404, 409]),
    ("get_dataset_state", [409, 409, 404, 409]),
    ("get_dataset_usage", [409, 409, 404, 409]),
    ("get_ingest_stream", [404, 404, 404, 404]),
    ("get_pipeline", [404, 404, 404, 404]),
    ("get_pipeline_graph", [404, 404, 404, 404]),
    ("get_pipeline_plan", [404, 404, 404, 404]),
    ("get_pipeline_triggers", [404, 404, 404, 404]),
    ("get_pipeline_update", [404, 404, 404, 404]),
    ("get_pipeline_version", [404, 404, 404, 404]),
    ("get_resync_request", [404, 404, 404, 404]),
    ("list_dataset_refreshes", [409, 409, 404, 409]),
    ("list_ingest_stream_events", [404, 404, 404, 404]),
    ("list_ingest_streams", [200, 200, 404, 200]),
    ("list_pipeline_events", [404, 404, 404, 404]),
    ("list_pipeline_updates", [404, 404, 404, 404]),
    ("list_pipeline_versions", [404, 404, 404, 404]),
    ("list_pipelines", [200, 200, 404, 200]),
    ("pause_pipeline", [404, 404, 404, 404]),
    ("resume_pipeline", [404, 404, 404, 404]),
    ("resume_pipeline_deploy", [404, 404, 404, 404]),
    ("resync_ingest_stream", [404, 404, 404, 404]),
    ("run_pipeline", [404, 404, 404, 404]),
    ("set_pipeline_triggers", [404, 404, 404, 404]),
    ("stop_pipeline", [404, 404, 404, 404]),
    ("undelete_pipeline", [404, 404, 404, 404]),
    ("update_pipeline", [404, 404, 404, 404]),
    ("validate_pipeline", [404, 404, 404, 404]),
];

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World) -> TestResult {
    w.name("pipeline", PipelineId::from_uuid(Uuid::new_v4()));
    w.name("update", PipelineUpdateId::from_uuid(Uuid::new_v4()));
    w.name("stream", IngestStreamId::from_uuid(Uuid::new_v4()));
    w.name("resync", ResyncRequestId::from_uuid(Uuid::new_v4()));
    w.name("full_name", "main.sales.missing");
    w.name("refresh", PipelineUpdateId::from_uuid(Uuid::new_v4()));
    Ok(())
}
