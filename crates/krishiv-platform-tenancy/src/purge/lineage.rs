// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of lineage.

pub(super) const ROWS: &[(&str, &str)] = &tables![
    "lineage_edges" whole,
    "lineage_view_edges" whole,
    "lineage_views" whole,
    "lineage_events" whole,
    "lineage_exports" whole,
];
