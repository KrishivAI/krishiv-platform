// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of Git copies, a copy's records before the copy they hang on.

pub(super) const ROWS: &[(&str, &str)] = &tables![
    "git_conflicts",
    "git_operation_paths",
    "git_operations" whole,
    "git_copies",
];
