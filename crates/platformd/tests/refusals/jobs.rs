// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Jobs and their runs.

use krishiv_platform_types::{BackfillId, PlatformId};
use serde_json::{Value, json};

use crate::{Area, TestResult, World};

pub(crate) const AREA: Area = Area {
    answers: ANSWERS,
    empty: &[("list_tasks_of_runs", &[0, 1])],
    query,
    body,
};

/// See [`Area::answers`].
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("backfill_job", [404, 404, 404, 202]),
    ("cancel_backfill", [404, 404, 404, 200]),
    ("cancel_run", [404, 404, 404, 200]),
    ("check_job_definition", [200, 200, 404, 200]),
    ("create_job", [403, 403, 404, 201]),
    ("delete_job", [404, 404, 404, 412]),
    ("get_backfill", [404, 404, 404, 200]),
    ("get_job", [404, 404, 404, 200]),
    ("get_run", [404, 404, 404, 200]),
    ("list_backfills", [404, 404, 404, 200]),
    ("get_run_logs", [404, 404, 404, 503]),
    ("get_task_dbt_results", [404, 404, 404, 503]),
    ("get_task_output", [404, 404, 404, 200]),
    ("list_job_fires", [200, 200, 404, 200]),
    ("list_job_versions", [404, 404, 404, 200]),
    ("list_jobs", [200, 200, 404, 200]),
    ("list_run_events", [404, 404, 404, 200]),
    ("list_run_tasks", [404, 404, 404, 200]),
    ("list_runs", [200, 200, 404, 200]),
    ("list_tasks_of_runs", [200, 200, 404, 200]),
    ("pause_job", [404, 404, 404, 200]),
    ("preview_job_fires", [200, 200, 404, 200]),
    ("repair_run", [404, 404, 404, 202]),
    ("resume_job", [404, 404, 404, 200]),
    ("run_job", [404, 404, 404, 202]),
    ("update_job", [404, 404, 404, 412]),
];

/// Makes what the paths of this area name.
pub(crate) async fn fill(w: &mut World, boss: &str) -> TestResult {
    // A job and a run of it, so that a refusal is not a missing job.
    w.make(
        boss,
        "/w/{ws}/jobs",
        json!({
            "name": "daily",
            "definition": {"tasks": [{"key": "load", "kind": "sql", "statements": ["SELECT 1"]}]}
        }),
    )
    .await?;
    w.name("job", "daily");
    let queued = w.make(boss, "/w/{ws}/jobs/daily:run", json!({})).await?;
    w.name(
        "run",
        queued["id"].as_str().ok_or_else(|| queued.to_string())?,
    );
    w.name("task_key", "load");
    let range = json!({"start": "2026-01-01T00:00:00Z", "end": "2026-01-02T00:00:00Z"});
    w.make(boss, "/w/{ws}/jobs/daily:backfill", range).await?;
    let id = w
        .plant("SELECT id FROM backfills WHERE org_id = $1 AND workspace_id = $2 AND $3::uuid IS NOT NULL")
        .await?;
    w.name("backfill", BackfillId::from_uuid(id));
    Ok(())
}

/// See [`Area::query`].
fn query(w: &World, operation: &str) -> Option<String> {
    Some(match operation {
        "get_run_logs" => "?task=load".to_owned(),
        "list_job_fires" => "?from=2030-01-01T00:00:00Z&to=2030-01-02T00:00:00Z".to_owned(),
        "list_tasks_of_runs" => format!("?runs={}", w.named.get("run")?),
        "preview_job_fires" => "?expression=0%202%20%2A%20%2A%20%2A&time_zone=UTC".to_owned(),
        _ => return None,
    })
}

/// See [`Area::body`].
fn body(_: &World, operation: &str) -> Option<Value> {
    Some(match operation {
        "check_job_definition" => json!({
            "definition": {"tasks": [{"key": "load", "kind": "sql", "statements": ["SELECT 1"]}]},
        }),
        "create_job" => json!({
            "name": "walked",
            "definition": {"tasks": [{"key": "load", "kind": "sql", "statements": ["SELECT 1"]}]},
        }),
        "backfill_job" => json!({"start": "2027-01-01T00:00:00Z", "end": "2027-01-02T00:00:00Z"}),
        "cancel_backfill" => json!({}),
        "update_job" => json!({
            "definition": {"tasks": [{"key": "load", "kind": "sql", "statements": ["SELECT 2"]}]},
        }),
        _ => return None,
    })
}
