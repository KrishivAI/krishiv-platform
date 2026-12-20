// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The webhook sender's writes, part of the cross-organization role's grants.

use super::XorgGrant;

pub(super) const GRANTS: &[XorgGrant] = &[
    XorgGrant {
        table: "webhook_deliveries",
        privilege: "INSERT",
        why: "the webhook sender's record of an attempt, under the endpoint's workspace (api.md section 8a)",
    },
    XorgGrant {
        table: "webhook_endpoints",
        privilege: "UPDATE (position)",
        why: "the webhook sender moves past what it sent, under the endpoint's workspace (api.md section 8a)",
    },
    XorgGrant {
        table: "webhook_endpoints",
        privilege: "UPDATE (state)",
        why: "the webhook sender stops a failing or ownerless endpoint (api.md section 8a, D 4 b)",
    },
    XorgGrant {
        table: "webhook_endpoints",
        privilege: "UPDATE (state_reason)",
        why: "with the state (api.md section 8a)",
    },
    XorgGrant {
        table: "webhook_endpoints",
        privilege: "UPDATE (version)",
        why: "with the state, so an admin's stale change is refused (api.md section 8a)",
    },
    XorgGrant {
        table: "webhook_endpoints",
        privilege: "UPDATE (updated_at)",
        why: "with the state (api.md section 8a)",
    },
    XorgGrant {
        table: "webhook_endpoints",
        privilege: "UPDATE (failing_since)",
        why: "where the sender's retry window starts and ends, under the endpoint's workspace (api.md section 8a)",
    },
];
