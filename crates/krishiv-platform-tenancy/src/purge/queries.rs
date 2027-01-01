// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of statements, saved work and operations.

pub(super) const ROWS: &[(&str, &str)] = &tables![
    "query_diagnoses" whole,
    "query_diagnoses_due" whole,
    "query_diagnoses_first_pass" whole,
    "query_errors" whole,
    "query_live" whole,
    "query_history" whole,
    "console_statements" whole,
    "result_share_people" whole,
    "result_shares" whole,
    "context_items" whole,
    "saved_queries",
    "dashboards",
    "proposals" whole,
    "operations",
    "sample_installs",
];
