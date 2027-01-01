// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of notebooks.

pub(super) const ROWS: &[(&str, &str)] = &tables![
    "notebook_presence",
    "notebook_kernels" whole,
    "notebook_sessions" whole,
];

pub(super) const TREE: &[(&str, &str)] = &tables!["notebook_snapshots",];
