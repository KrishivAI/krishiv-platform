// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of projects and their deployments.

pub(super) const ROWS: &[(&str, &str)] = &tables![
    "project_deployment_resources",
    "project_bundles",
    "project_plans",
    "managed_objects",
    "project_targets",
    "project_deployments",
    "project_target_names",
    "project_suffixes",
    "project_storage",
    "project_blobs",
    "projects",
];
