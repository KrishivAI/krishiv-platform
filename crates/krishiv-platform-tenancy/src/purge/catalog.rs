// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of catalog objects, schemas and catalogs.

pub(super) const TREE: &[(&str, &str)] = &tables![
    "tables",
    "views",
    "metric_views",
    "functions",
    "secret_versions" whole,
    "secrets",
    "objects",
    "schemas",
    "catalogs",
];
