// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The workspace purge's tables of connections and their credentials.

pub(super) const ROWS: &[(&str, &str)] = &tables![
    "external_locations",
    "storage_credentials",
    "cdc_slots",
    "connection_tasks",
    "connections",
];
