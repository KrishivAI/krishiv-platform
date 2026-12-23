// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Jobs and their runs.

use serde_json::{Value, json};

use super::{Area, Run, TestResult, leaves_its_records, stale, text, to, with};

pub(crate) const AREA: Area = Area {
    name: "jobs",
    operations: &OPERATIONS,
    without_allowed: &[],
    without_failed: &WITHOUT_FAILED,
    elsewhere: &[],
};

#[test]
fn each_operation_leaves_its_records() -> TestResult {
    leaves_its_records(&AREA, walk)
}

/// The served operations of the area that record and need a caller, by name.
const OPERATIONS: [&str; 8] = [
    "cancel_run",
    "create_job",
    "delete_job",
    "pause_job",
    "repair_run",
    "resume_job",
    "run_job",
    "update_job",
];

/// No failing call here, and why.
const WITHOUT_FAILED: [&str; 3] = [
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
    run.fails("delete_job", stale("daily", Value::Null)).await?;
    run.made("delete_job", to("daily")).await?;
    Ok(())
}
