// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Jobs and their runs.

use krishiv_platform_types::{BackfillId, PlatformId};
use serde_json::{Value, json};

use super::{Area, Run, TestResult, leaves_its_records, stale, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "jobs",
    operations: &OPERATIONS,
    without_allowed: &[],
    without_failed: &WITHOUT_FAILED,
    elsewhere: &[&OUTPUT],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, walk)
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 11] = [
    "backfill_job",
    "cancel_backfill",
    "cancel_run",
    "create_job",
    "delete_job",
    "get_task_output",
    "pause_job",
    "repair_run",
    "resume_job",
    "run_job",
    "update_job",
];

/// No call here: no attempt runs, so there is no output to read. The jobs crate's log tests hold its records.
const OUTPUT: [&str; 1] = ["get_task_output"];

/// No failing call here, and why.
const WITHOUT_FAILED: [&str; 4] = [
    // `404` for a backfill that is not there; else only an error of ours: an ended backfill answers as it is.
    "cancel_backfill",
    // `404` for a run that is not there; else only an error of ours: a run that is over answers as it is.
    "cancel_run",
    // `404` for a job that is not there; else only an error of ours: a paused job stays paused.
    "pause_job",
    // Fails only of an error of ours.
    "resume_job",
];

/// The job and run operations. No scheduler runs, so a run stays queued until it is cancelled.
async fn walk(run: &mut Run<'_>) -> TestResult {
    let job = json!({"name": "nightly", "definition": {"tasks": [
        {"key": "load", "kind": "sql", "statements": ["SELECT 1"]}]}});
    run.made("create_job", with("", job.clone())).await?;
    run.fails("create_job", with("", job)).await?;
    run.made("update_job", with("nightly", json!({"name": "daily"})))
        .await?;
    run.fails("update_job", stale("daily", json!({"name": "weekly"})))
        .await?;
    run.made("pause_job", to("daily")).await?;
    run.made("resume_job", to("daily")).await?;
    let unknown = json!({"parameters": {"nothing": "x"}});
    run.fails("run_job", with("daily", unknown)).await?;
    let queued = run.made("run_job", to("daily")).await?;
    let id = text(&queued, "id")?;
    run.fails("repair_run", to(&id)).await?;
    run.made("cancel_run", to(&id)).await?;
    run.made("repair_run", to(&id)).await?;
    // Nothing is deleted while a run is not over.
    run.made("cancel_run", to(&id)).await?;
    let range = json!({"start": "2026-01-01T00:00:00Z", "end": "2026-01-02T00:00:00Z"});
    run.fails("backfill_job", with("daily", json!({}))).await?;
    run.made("backfill_job", with("daily", range)).await?;
    let mut admin = run.w.db.connect_admin().await?;
    let backfill: uuid::Uuid = sqlx::query_scalar("SELECT id FROM backfills WHERE org_id = $1")
        .bind(run.w.org)
        .fetch_one(&mut admin)
        .await?;
    let backfill = BackfillId::from_uuid(backfill).to_string();
    run.made("cancel_backfill", to(&backfill)).await?;
    run.fails("delete_job", stale("daily", Value::Null)).await?;
    run.made("delete_job", to("daily")).await?;
    Ok(())
}
