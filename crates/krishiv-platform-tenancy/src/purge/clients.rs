// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of routing, the network allowlist, client tokens, and what a member has chosen or asked for.

pub(super) const ROWS: &[(&str, &str)] = &tables![
    "router_changes",
    "router_rows",
    "router_count_receipts",
    "network_allowlist_entries",
    "network_allowlists",
    "mcp_token_ids",
    "oauth_consents" whole,
    "member_preferences",
    "notices",
    "access_requests",
];
