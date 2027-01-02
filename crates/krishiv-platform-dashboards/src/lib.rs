// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The dashboards module (layer 3).
//!
//! Saved queries, dashboards and alerts on a saved query, each a document (`saved_query`, `document`, `alert`) with
//! one check that the API's save, a version restore and `krishiv.yaml` (`kinds`) all run. `store` keeps the current
//! document, its version and the kept versions; `routes` serves saved queries and dashboards with their versions,
//! `diff` and restore; `run` starts a dashboard's panels with the values `values` binds. `alert_store` keeps alerts with
//! the copy of the query each runs, `alert_events` opens and closes their events, `alert_recipients` whom it writes
//! to and `alert_mails` sends the emails, `judge` decides what an evaluation's
//! rows mean, and `evaluate` runs one evaluation that a person asks for. `alert_api` holds the shapes of the alerts' routes.

pub mod alert;
pub mod alert_api;
mod alert_events;
pub mod alert_mails;
pub mod alert_recipients;
pub mod alert_routes;
pub mod alert_store;
pub mod api;
pub mod diff;
pub mod document;
pub mod evaluate;
pub mod evaluator;
pub mod judge;
pub mod kinds;
pub mod routes;
pub mod run;
pub mod saved_query;
pub mod store;
pub mod values;
