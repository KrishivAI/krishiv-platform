// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of computes, sandboxes and the agent limits.

pub(super) const ROWS: &[(&str, &str)] = &tables![
    "sandbox_intervals",
    "sandboxes",
    "compute_auto_decisions",
    "compute_claims",
    "compute_events",
    "compute_intervals",
    "session_grants" whole,
    "compute_members",
    "compute_policies",
    "compute_report_positions",
    "compute_report_state",
    "compute_report_tokens" whole,
    "compute_wakes",
    "agent_workspace_limits",
    "workspace_agent_settings",
    "computes",
];
