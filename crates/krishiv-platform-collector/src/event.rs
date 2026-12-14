// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The platform's own types for the engine's `krishiv.event.v1` JSON lines.
//!
//! One line is one event. A line whose `schema` names a major this module does not know is
//! [`Parsed::Partial`], never a parse of a guessed layout. Fields added by a later minor of a known major are
//! ignored, so a newer engine of the same major still parses.

use serde::Deserialize;

/// The schema name of the major this module reads.
pub const SCHEMA_V1: &str = "krishiv.event.v1";

/// The prefix every engine event schema name starts with; the rest is `v<major>`.
const SCHEMA_PREFIX: &str = "krishiv.event.";

/// One line of the event file, read.
#[derive(Debug, Clone, PartialEq)]
pub enum Parsed {
    /// A `krishiv.event.v1` event.
    V1(Box<QueryEvent>),
    /// An engine event of a major this collector does not know: carried by its schema name, never parsed.
    Partial {
        /// The line's `schema` value, for instance `krishiv.event.v2`.
        schema: String,
    },
}

/// Why a line could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    /// The line is not a JSON object with a string `schema`.
    #[error("event line has no schema: {0}")]
    NoSchema(String),
    /// The `schema` is not an engine event schema at all.
    #[error("event line names a schema that is not an engine event: {0}")]
    NotAnEvent(String),
    /// A `krishiv.event.v1` line that does not hold the v1 fields.
    #[error("krishiv.event.v1 line does not parse: {0}")]
    Invalid(#[from] serde_json::Error),
}

/// Reads one line of the event file.
///
/// # Errors
/// [`ParseError`] when the line is not an engine event, or is a v1 event missing a required field.
pub fn parse_line(line: &str) -> Result<Parsed, ParseError> {
    #[derive(Deserialize)]
    struct Head {
        schema: Option<String>,
    }
    let head: Head = serde_json::from_str(line).map_err(|e| ParseError::NoSchema(e.to_string()))?;
    let schema = head
        .schema
        .ok_or_else(|| ParseError::NoSchema("missing `schema`".to_owned()))?;
    if schema == SCHEMA_V1 {
        let event: QueryEvent = serde_json::from_str(line)?;
        return Ok(Parsed::V1(Box::new(event)));
    }
    match schema
        .strip_prefix(SCHEMA_PREFIX)
        .and_then(|v| v.strip_prefix('v'))
    {
        Some(major) if !major.is_empty() && major.bytes().all(|b| b.is_ascii_digit()) => {
            Ok(Parsed::Partial { schema })
        }
        _ => Err(ParseError::NotAnEvent(schema)),
    }
}

/// A `krishiv.event.v1` query event.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct QueryEvent {
    /// The minor version of v1 the engine wrote.
    pub minor: u32,
    /// The event's sequence number within its query and worker.
    pub seq: u64,
    /// When the engine emitted it, Unix milliseconds.
    pub emitted_at_ms: i64,
    /// The query the event is about.
    pub query: QueryRef,
    /// The kind and its body.
    #[serde(flatten)]
    pub body: Body,
}

/// The query an event names.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct QueryRef {
    /// The engine's query id.
    pub query_id: String,
    /// The engine session.
    pub session_id: String,
    /// The person or service the query runs as.
    pub principal: String,
    /// Who delegated to the principal, if anyone.
    pub delegated_by: Option<String>,
    /// The compute the engine reports.
    pub compute_id: String,
    /// The trace id, if the query has one.
    pub trace_id: Option<String>,
    /// The query's tags.
    #[serde(default)]
    pub tags: std::collections::BTreeMap<String, String>,
    /// Stage, for task-level events.
    pub stage_id: Option<u32>,
    /// Task, for task-level events.
    pub task_id: Option<u32>,
    /// Attempt, for task-level events.
    pub attempt: Option<u32>,
    /// The worker that wrote the event; part of the event's id.
    pub worker_id: Option<String>,
}

/// The event kind (`kind`) with its fields.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Body {
    /// The statement was submitted.
    Submitted {
        /// The statement class.
        statement_class: Option<String>,
        /// The statement text.
        text: Option<String>,
    },
    /// The query waits in its resource group.
    Queued,
    /// The query started.
    Started {
        /// The resource group it runs in.
        resource_group: Option<String>,
        /// Nanoseconds it waited.
        queued_ns: Option<i64>,
    },
    /// Usage so far.
    Progress {
        /// The sampled usage.
        usage: UsageRecord,
    },
    /// The query ended.
    Finished {
        /// The end state.
        state: String,
        /// The exact usage.
        usage: UsageRecord,
        /// The error class when it failed.
        error_class: Option<String>,
        /// The statement class.
        statement_class: Option<String>,
        /// Whether the result came from the cache.
        #[serde(default)]
        result_cache_hit: bool,
    },
    /// The query was cancelled.
    Cancelled {
        /// Why.
        reason: Option<String>,
        /// The usage up to the cancel.
        usage: UsageRecord,
    },
}

/// The id of a usage record (the fold key of `usage_records`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UsageRecordId {
    /// The engine session.
    pub session_id: String,
    /// The query.
    pub query_id: String,
    /// The worker, if the record is a worker's.
    pub worker_id: Option<String>,
    /// The record's sequence number.
    pub seq: u64,
}

/// Whether a usage record is a sample or the query's final count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageKind {
    /// A sample while the query runs.
    Progress,
    /// The exact count at the end.
    Final,
}

/// A usage record.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[expect(
    missing_docs,
    reason = "the counters are named as the engine's UsageRecord names them"
)]
pub struct UsageRecord {
    /// The record's id.
    pub record_id: UsageRecordId,
    /// Sample or final.
    pub kind: UsageKind,
    pub principal: String,
    pub delegated_by: Option<String>,
    pub session_id: String,
    pub compute_id: String,
    pub workload_class: Option<String>,
    pub resource_group: Option<String>,
    pub statement_class: Option<String>,
    pub window_start_ms: i64,
    pub window_end_ms: i64,
    pub wall_ns: Option<i64>,
    pub queued_ns: Option<i64>,
    pub cpu_ns: Option<i64>,
    pub bytes_scanned: Option<i64>,
    pub rows_read: Option<i64>,
    pub files_read: Option<i64>,
    pub bytes_written: Option<i64>,
    pub rows_written: Option<i64>,
    pub files_written: Option<i64>,
    pub spill_bytes: Option<i64>,
    pub spill_files: Option<i64>,
    pub peak_memory_bytes: Option<i64>,
    #[serde(default)]
    pub result_cache_hit: bool,
}
