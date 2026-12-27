// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of branches and commits.

pub(super) const TREE: &[(&str, &str)] =
    &tables!["branch_tables", "branches", "commit_log", "refused_commits",];
