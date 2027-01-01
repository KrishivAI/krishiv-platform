// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of jobs and their runs.

pub(super) const ROWS: &[(&str, &str)] = &tables![
    "backfills",
    "job_run_events",
    "ingest_streams",
    "task_attempts",
    "task_values",
    "runs",
    "job_triggers",
    "ingest_loads",
    "jobs",
    "job_versions",
];
