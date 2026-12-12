// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The records module (layer 3).
//!
//! So far AU-T3: the query history API over `query_live` (running and queued queries) and `query_history`
//! (ended ones), for the console's Queries pages, the CLI and agents. The tables and their writers are the
//! store's (AU-T1, the collector AU-T2).

pub mod queries;
