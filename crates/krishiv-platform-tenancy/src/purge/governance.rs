// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of grants, certifications and tags.

pub(super) const ROWS: &[(&str, &str)] = &tables![
    "grants",
    "grant_versions",
    "certifications",
    "tag_assignments",
    "tag_policies",
    "tags",
];
