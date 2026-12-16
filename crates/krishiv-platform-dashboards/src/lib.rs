// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The dashboards module (layer 3).
//!
//! It will own saved queries, dashboards and alerts on a query, their version history and the query
//! diagnostics hints. So far: the dashboard document (`document`) and the saved query document (`saved_query`), the
//! shapes the API, the store's version rows and `krishiv.yaml` share, with their validation; and their tables with
//! versions under `If-Match` (`store`). The design note is this crate's `CLAUDE.md`.

pub mod document;
pub mod saved_query;
pub mod store;
