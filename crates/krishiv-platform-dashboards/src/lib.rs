// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The dashboards module (layer 3).
//!
//! Saved queries, dashboards and alerts on a saved query, each a document (`saved_query`, `document`, `alert`) with
//! one check that the API's save, a version restore and `krishiv.yaml` (`project`) all run. `store` keeps the current
//! document, its version and the kept versions; `routes` serves saved queries and dashboards with their versions,
//! `diff` and restore. `planned` holds the shapes agreed and not served yet: running a dashboard, and alerts.

pub mod alert;
pub mod api;
pub mod diff;
pub mod document;
pub mod planned;
pub mod project;
pub mod routes;
pub mod saved_query;
pub mod store;
