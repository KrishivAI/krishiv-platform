// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of table statistics and maintenance.

pub(super) const TREE: &[(&str, &str)] = &tables![
    "table_commit_stats",
    "table_scan_stats",
    "table_quality_state",
    "maintenance_runs",
    "table_loads" whole,
    "schema_byte_deltas",
];
