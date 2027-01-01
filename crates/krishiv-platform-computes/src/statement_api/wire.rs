// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The statement routes' bodies ("The console's shapes for these routes"; the console's stub on
//! `p1/ui-c-sql-editor`, `openapi.stub.json`: `StatementRequest`, `Statement`, `ResultPage`). Field names are the
//! stub's. `Statement.submitted_at` is when `platformd` took the request (the row's commit); `started_at` when the
//! engine took the operation.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use utoipa::ToSchema;

/// `POST /statements`'s body. Its `Debug` leaves the text out.
#[derive(Clone, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RunRequest {
    /// The statement.
    pub text: String,
    /// The compute's name.
    pub compute: String,
    /// The session's current catalog. Engine 0.3.2 refuses a statement with it: name tables in full
    /// (`catalog.schema.table`).
    #[serde(default)]
    pub catalog: Option<String>,
    /// The session's current schema. Engine 0.3.2 refuses a statement with it, as with `catalog`.
    #[serde(default)]
    pub schema: Option<String>,
    /// The statement's parameters by name: each `:name` marker's value under its name, bound by the engine as a
    /// value (never spliced into the text). Not with `positional_parameters`.
    #[serde(default)]
    pub parameters: Option<Map<String, Value>>,
    /// The statement's parameters by position: the `?` markers' values, in order, bound as `parameters` are. Not
    /// with `parameters`.
    #[serde(default)]
    pub positional_parameters: Option<Vec<Value>>,
    /// The query's tag: the query list shows it and usage and cost can be grouped by it. 1 to 128 characters, no
    /// control characters.
    #[serde(default)]
    #[schema(min_length = 1, max_length = 128)]
    pub query_tag: Option<String>,
    /// The statement may only read, whatever you may do: one that would change anything is refused and changes
    /// nothing.
    #[serde(default)]
    pub read_only: bool,
    /// Seconds to wait for the statement to end before answering, 0 to 30 (default 10).
    #[serde(default)]
    pub wait_timeout: Option<u32>,
    /// The caller's running notebook session on the compute: its statements run in one engine session, so the
    /// catalog and schema a `USE` set last for the next ones. Nothing else of a statement lasts. A change between
    /// statements with `read_only` and statements that may write ends that session: the first statement after it is
    /// refused and was not run.
    #[serde(default)]
    pub notebook_session_id: Option<String>,
}

impl std::fmt::Debug for RunRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunRequest")
            .field("text_len", &self.text.len())
            .field("compute", &self.compute)
            .field("catalog", &self.catalog)
            .field("schema", &self.schema)
            .field("parameters", &self.parameters.as_ref().map(Map::len))
            .field(
                "positional_parameters",
                &self.positional_parameters.as_ref().map(Vec::len),
            )
            .field("query_tag", &self.query_tag)
            .field("read_only", &self.read_only)
            .field("wait_timeout", &self.wait_timeout)
            .field("notebook_session_id", &self.notebook_session_id)
            .finish()
    }
}

impl RunRequest {
    /// The request's parameters, by name or by position; a request with both is refused, the text naming both
    /// fields.
    pub(super) fn wire_parameters(&self) -> Result<Option<WireParameters<'_>>, String> {
        match (&self.parameters, &self.positional_parameters) {
            (Some(_), Some(_)) => Err(
                "A statement takes `parameters` (by name) or `positional_parameters` (by position), not both."
                    .to_owned(),
            ),
            (Some(named), None) => Ok(Some(WireParameters::Named(named))),
            (None, Some(positional)) => Ok(Some(WireParameters::Positional(positional))),
            (None, None) => Ok(None),
        }
    }
}

/// A request's parameters: `RunRequest.parameters` or `RunRequest.positional_parameters`, never both.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum WireParameters<'a> {
    /// Each `:name` marker's value under its name (`[A-Za-z_][A-Za-z0-9_]*`).
    Named(&'a Map<String, Value>),
    /// The `?` markers' values, in order.
    Positional(&'a [Value]),
}

impl WireParameters<'_> {
    /// How many parameters.
    #[must_use]
    pub(super) fn len(self) -> usize {
        match self {
            Self::Named(m) => m.len(),
            Self::Positional(v) => v.len(),
        }
    }
}

/// A statement's state on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WireState {
    /// Committed; the compute is starting or the submit is under way.
    Pending,
    /// Submitted to its member.
    Running,
    /// Ended with a result.
    Succeeded,
    /// Ended with an error.
    Failed,
    /// Cancelled.
    Cancelled,
}

/// Where in a statement's text its error is: 0-based offsets into the UTF-8 bytes of the text sent. Never empty
/// (`start <= stop`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatementPosition {
    /// The first byte.
    pub start: u32,
    /// The last byte, included.
    pub stop: u32,
}

/// A failed statement's error: the class, its SQLSTATE, and a message for a person (the engine's while its member
/// holds the result, else the platform's fixed text for the class).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatementFailure {
    /// The engine's or the platform's error class.
    pub class: String,
    /// Its SQLSTATE, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub sqlstate: Option<String>,
    /// Where in the text, when the engine names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub position: Option<StatementPosition>,
    /// One sentence for a person.
    pub message: String,
}

/// A statement as the routes answer it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatementBody {
    /// The statement's id (`stmt_...`).
    pub id: String,
    /// Its state.
    pub state: WireState,
    /// The compute's name.
    pub compute: String,
    /// When `platformd` took the request (RFC 3339).
    #[schema(format = DateTime)]
    pub submitted_at: String,
    /// When the engine took the operation (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub started_at: Option<String>,
    /// When it ended (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(format = DateTime, nullable = false)]
    pub finished_at: Option<String>,
    /// Rows in the result once succeeded, when the engine says.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub row_count: Option<u64>,
    /// A failed statement's error.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub error: Option<StatementFailure>,
    /// The budget that stopped a cancelled statement; absent for every other end.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub stopped_by_budget: Option<StoppedByBudget>,
}

/// The budget that stopped a statement. The person may have no right to read budgets, so this is all they learn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct StoppedByBudget {
    /// The budget's name when it stopped the statement.
    pub name: String,
    /// The month that it is used up for (`YYYY-MM`, UTC).
    pub month: String,
}

/// One result column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ResultColumn {
    /// The name.
    pub name: String,
    /// The Spark SQL type name.
    #[serde(rename = "type")]
    pub type_name: String,
    /// Whether it may hold NULL.
    pub nullable: bool,
}

/// The page limits of an answer (the console's, stated in it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub struct ResultLimits {
    /// Rows a page holds at most.
    pub rows: u32,
    /// Bytes a page holds at most.
    pub bytes: u64,
}

/// One JSON page of a result. Its `Debug` leaves the rows out.
#[derive(Clone, PartialEq, Serialize, ToSchema)]
pub struct ResultPage {
    /// The columns.
    pub columns: Vec<ResultColumn>,
    /// The rows, values in column order. A cell is any JSON value: `null`, a boolean, a number, a string (a
    /// 64-bit integer, a decimal, a date, a time or a timestamp), or JSON text of a nested value.
    #[schema(value_type = Vec<Vec<Value>>)]
    pub rows: Vec<Vec<Value>>,
    /// The next page's token; absent after the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub next_page_token: Option<String>,
    /// This page is one row over the page's byte limit.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub oversized_row: bool,
    /// The limits of this answer.
    pub limits: ResultLimits,
}

impl std::fmt::Debug for ResultPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResultPage")
            .field("columns", &self.columns)
            .field("rows", &self.rows.len())
            .field("next_page_token", &self.next_page_token.is_some())
            .field("oversized_row", &self.oversized_row)
            .field("limits", &self.limits)
            .finish()
    }
}

/// `GET /statements/{statement}`'s query.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateQuery {
    /// Seconds to wait for a running statement to end, 0 to 30 (default 0).
    #[serde(default)]
    pub wait_timeout: Option<u32>,
}

/// `GET /statements/{statement}/result`'s query.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultQuery {
    /// The page to read: a page's `next_page_token`; absent for the first page.
    #[serde(default)]
    pub page_token: Option<String>,
    /// The whole result as one file of this format, instead of a page.
    #[serde(default)]
    pub download: Option<DownloadFormat>,
}

/// A download's file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadFormat {
    /// RFC 4180 text with a header row.
    Csv,
    /// Apache Parquet, with the result's own types.
    Parquet,
}

impl DownloadFormat {
    /// The format's name in the query, the record and the metrics, also the file's extension.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Parquet => "parquet",
        }
    }

    /// The answer's `Content-Type`.
    #[must_use]
    pub const fn media_type(self) -> &'static str {
        match self {
            Self::Csv => "text/csv; charset=utf-8",
            Self::Parquet => "application/vnd.apache.parquet",
        }
    }
}
