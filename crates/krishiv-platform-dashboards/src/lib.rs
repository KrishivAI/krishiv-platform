// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The dashboards module (layer 3).
//!
//! Saved queries, dashboards and alerts on a saved query, each a document (`saved_query`, `document`, `alert`) with
//! one check that the API's save, a version restore and `krishiv.yaml` (`project`) all run. `store` keeps the current
//! document, its version and the kept versions; `routes` serves saved queries and dashboards with their versions,
//! `diff` and restore; `run` starts a dashboard's panels with the values `values` binds. `alert_store`
//! keeps alerts with the copy of the query each runs, `judge` decides what an evaluation's rows mean, and `evaluate`
//! runs one evaluation that a person asks for. `planned`
//! holds the shapes agreed and not served yet: the alerts' routes.

pub mod alert;
pub mod alert_routes;
pub mod alert_store;
pub mod api;
pub mod diff;
pub mod document;
pub mod evaluate;
pub mod evaluator;
pub mod judge;
pub mod planned;
pub mod project;
pub mod routes;
pub mod run;
pub mod saved_query;
pub mod store;
pub mod values;
