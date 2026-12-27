// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of object versions, files and volumes.

pub(super) const TREE: &[(&str, &str)] = &tables![
    "object_versions",
    "file_write_handles",
    "file_versions",
    "volume_files",
    "volumes",
];
