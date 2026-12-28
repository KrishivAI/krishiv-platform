// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of members and the workspace's own settings and quotas.

pub(super) const ROWS: &[(&str, &str)] = &tables![
    "role_bindings",
    "workspace_members",
    "maintenance_policies",
    "workspace_settings",
    "quota_usage",
    "quotas",
    "workspace_permission_versions",
];
