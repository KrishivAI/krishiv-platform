// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! What our programs say about themselves (layer 1): the log, JSON lines of the closed field list
//! ([`krishiv_platform_types::log`]), and the metrics, one registry written as Prometheus text.
//!
//! Nothing here sends anything: a log line goes to standard error, and the metrics are read from the ops listener.

mod json;
pub mod metrics;

pub use json::{InitError, JsonLines, QUEUED_LINES, init};
/// The level a program logs at, for [`init`].
pub use tracing_subscriber::filter::LevelFilter;
