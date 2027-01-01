// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of pipelines.

pub(super) const ROWS: &[(&str, &str)] = &tables![
    // Before the streams they belong to.
    "resync_requests",
    "ingest_events",
    "ingest_streams",
    "pipeline_triggers",
    "pipelines",
    "pipeline_versions",
    "pipeline_checks",
    "pipeline_files",
    "dataset_sources",
    "check_results",
    "updates",
    "update_asks",
    "pipeline_leases",
    "table_refreshes",
    "pipeline_events",
    "pipeline_datasets",
    "dataset_holds",
    "dataset_usage_daily",
];
