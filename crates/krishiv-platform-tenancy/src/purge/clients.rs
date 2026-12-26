// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of routing, client tokens and member preferences.

pub(super) const ROWS: &[(&str, &str)] = &tables![
    "router_changes",
    "router_rows",
    "mcp_token_ids",
    "oauth_consents" whole,
    "member_preferences",
];
