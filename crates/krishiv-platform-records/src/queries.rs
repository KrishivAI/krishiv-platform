// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The query history API (AU-T3): `GET /api/v1/w/{ws}/queries` and `GET /api/v1/w/{ws}/queries/{query_id}`.
//!
//! **Two phases, one list.** `status=queued` or `running` reads `query_live` rows in that state; `finished`,
//! `failed` or `cancelled` reads `query_history`; no `status` reads both: first the live rows (`queued`,
//! `running`) by `submitted_at` descending (a row whose `Submitted` is not ingested yet last), then the history
//! rows by `ended_at` descending, each phase then by the query key (`compute_id`, `session_id`, `query_id`)
//! descending. A page may hold the end of the live phase and the start of the history phase. The page token
//! carries the phase, the last item's sort time and its query key, so a page resumes in its own phase. A query
//! that ends between two pages can appear in both phases (once running, once ended) and one that ends before its
//! live page is read appears only in history: the documents say so, and the console de-duplicates by query key.
//!
//! **Visibility**: a caller sees their own queries (the principal or the actor is the caller, in its `usr_` or
//! `sp_` form) and every query on a compute where they hold `MANAGE`, which [`ManagedComputes`] answers (the
//! access module's; `platformd` composes it). Any other query is absent: not in a list, `404` by id.
//!
//! **Decisions of this module** (the spec's row leaves them open; the API documents state them):
//! - `person` takes a person's (`usr_`) or a service principal's (`sp_`) id and matches the principal or the
//!   actor.
//! - `source` is the console's word (J6-D): `job_run` (the query ran for a job run), `agent` (the principal or the
//!   actor is an agent), else a history row's `tags.source` when it is `sql_editor`, `notebook`, `bi_tool` or
//!   `agent` (the platform's end of a statement run writes `sql_editor` or `agent`), else `other`. A live row has no
//!   tags, so it is `job_run`, `agent` or `other`.
//! - `from` (inclusive) and `to` (exclusive) bound `submitted_at` for live rows and `ended_at` for history rows,
//!   the column each phase is sorted and indexed by; with either, a live row not yet submitted is left out.
//!
//! The query's profile and plan are the engine's (`GetQuery`), not this module's.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, RawQuery};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::page::{decode, encode, filters_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, HttpError, Method, MountError,
    RouteEntry, TextParam, not_a_workspace_id, store_error, time_text,
};
use krishiv_platform_store::{Store, TenantTx, cost_tags};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, FieldProblem, Page, PageSize, PageToken, PersonId, PlatformId,
    ServicePrincipalId, StatementId, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row as _;
use uuid::Uuid;

/// What a list's caller must hold, and the detail's: use of the workspace. Which rows they see is the module's
/// visibility rule, not the grant.
const WORKSPACE_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// The list's filters, as the documents write them.
const LIST_FILTERS: &[TextParam] = &[
    TextParam {
        name: "person",
        description: "A person's (`usr_`) or service principal's (`sp_`) id: queries it ran or ran for someone.",
        values: &[],
        format: None,
    },
    TextParam {
        name: "status",
        description: "`queued` or `running` lists live queries in that state; `finished`, `failed` or \
                      `cancelled` ended ones in that state; absent, both (live first).",
        values: &["queued", "running", "finished", "failed", "cancelled"],
        format: None,
    },
    TextParam {
        name: "compute",
        description: "A compute's id, as the computes list gives it (`cmp_`) or as a record's `compute_id`: queries on \
                      that compute.",
        values: &[],
        format: None,
    },
    TextParam {
        name: "source",
        description: "`job_run`: run for a job run; `agent`: the principal or the actor is an agent, or sent by \
                      an agent; `sql_editor`, `notebook`, `bi_tool`: the client its record names; `other`: any \
                      other.",
        values: SOURCES,
        format: None,
    },
    TextParam {
        name: "reported_by",
        description: "`platform`: queries this platform ran; `compute`: those the engine of a registered compute \
                      reported.",
        values: REPORTERS,
        format: None,
    },
    TextParam {
        name: "from",
        description: "Live queries submitted, ended queries ended at or after this time.",
        values: &[],
        format: Some("date-time"),
    },
    TextParam {
        name: "to",
        description: "Live queries submitted, ended queries ended before this time.",
        values: &[],
        format: Some("date-time"),
    },
];

/// The detail's narrowing, as the documents write it: an engine's query id is unique only within its session.
const KEY_FILTERS: &[TextParam] = &[
    TextParam {
        name: "compute",
        description: "The compute's id (the record's `compute_id`, or the `cmp_` id of the computes list): only a \
                      query on that compute.",
        values: &[],
        format: None,
    },
    TextParam {
        name: "session",
        description: "The session's id (the record's `session_id`): only a query of that session. With \
                      `compute`, the query key names exactly one query.",
        values: &[],
        format: None,
    },
];

/// The list's order, as the documents write it.
/// Each field descending but `phase`; `id` (the three before it as one text) never decides, and closes the list
/// as every list's order does.
const LIST_ORDER: &[&str] = &[
    "phase (live, then history)",
    "submitted_at (live) or ended_at (history), newest first",
    "compute_id",
    "session_id",
    "query_id",
    "id",
];

/// `GET /api/v1/w/{ws}/queries`.
pub static LIST_QUERIES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/queries",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.lists(LIST_ORDER)
.text_query(LIST_FILTERS)
.doc(Doc {
    operation_id: "list_queries",
    summary: "A workspace's queries the caller may see: running and queued ones first, then ended ones. A query \
              that ends between two pages can appear on both (once running, once ended): de-duplicate by \
              compute_id, session_id and query_id.",
    request: None,
    answers: &[Answer::json(
        200,
        "One page of queries.",
        page_of::<QueryRecord>,
    )],
});

/// `GET /api/v1/w/{ws}/queries/{query_id}`.
pub static GET_QUERY: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/queries/{query_id}",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.text_query(KEY_FILTERS)
.doc(Doc {
    operation_id: "get_query",
    summary: "One query by the engine's id: the running or queued one, else the newest that ended. `compute` \
              and `session` narrow it to one query key (an engine query id is unique only within its session).",
    request: None,
    answers: &[Answer::json(200, "The query.", schema::<QueryRecord>)],
});

/// The module's entries, for the public table.
#[must_use]
pub fn query_entries() -> Vec<&'static RouteEntry> {
    vec![&LIST_QUERIES, &GET_QUERY]
}

/// The future [`ManagedComputes::managed`] answers with.
pub type ManagedFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<String>, ApiError>> + Send + 'a>>;

/// The computes of a workspace where a caller holds `MANAGE`. The access module answers it; `platformd`
/// composes the two.
pub trait ManagedComputes: Send + Sync + 'static {
    /// The ids of the computes in workspace `workspace` where `caller` holds `MANAGE`.
    fn managed<'a>(&'a self, caller: &'a Caller, workspace: Uuid) -> ManagedFuture<'a>;
}

/// A fixed answer, for tests and for an install that grants `MANAGE` on no compute.
#[derive(Debug, Clone, Default)]
pub struct FixedManaged(pub Vec<String>);

impl ManagedComputes for FixedManaged {
    fn managed<'a>(&'a self, _caller: &'a Caller, _workspace: Uuid) -> ManagedFuture<'a> {
        let ids = self.0.clone();
        Box::pin(async move { Ok(ids) })
    }
}

/// Which table a record came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum QueryPhase {
    /// `query_live`: queued or running.
    Live,
    /// `query_history`: ended.
    History,
}

impl QueryPhase {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::History => "history",
        }
    }
}

/// One query, live or ended: one shape for both phases. Fields only an ended query has are absent on a live one.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct QueryRecord {
    /// The query key (`compute_id`, `session_id`, `query_id`) as one text, each part with `%` and `/`
    /// percent-encoded, joined by `/`: what the console de-duplicates by across the two phases.
    pub id: String,
    /// Which table it came from.
    pub phase: QueryPhase,
    /// The engine's query id.
    pub query_id: String,
    /// The compute it ran on.
    pub compute_id: String,
    /// The engine's session.
    pub session_id: String,
    /// The compute member (process) it ran in.
    pub member_id: String,
    /// `queued`, `running`, `finished`, `failed` or `cancelled`.
    pub state: String,
    /// `sql_editor`, `notebook`, `job_run`, `bi_tool`, `agent` or `other` (see the list's `source`).
    pub source: String,
    /// `platform`, or `compute` for a record that the engine of a registered compute reported. The platform did not
    /// check such a record; its `member_id` is `registered` and no usage, cost or budget counts it.
    pub reported_by: String,
    /// The compute's name when it ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compute_name: Option<String>,
    /// Whose query it is (`usr_`, `sp_` or an agent's id).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal_id: Option<String>,
    /// The principal's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal_name: Option<String>,
    /// `person`, `service` or `agent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal_kind: Option<String>,
    /// Who sent it for the principal, if not the principal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor_id: Option<String>,
    /// The actor's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor_name: Option<String>,
    /// `service` or `agent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor_kind: Option<String>,
    /// The statement's class (`query`, `dml`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statement_class: Option<String>,
    /// The statement, masked as the system tables mask it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statement_text: Option<String>,
    /// Whether a statement is there and not shown: a registered compute reported it, and the caller does not manage
    /// that compute.
    pub statement_hidden: bool,
    /// When it was submitted (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submitted_at: Option<String>,
    /// When it started running.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    /// When it ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    /// `engine`, or `platform` for a query of a member that is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_by: Option<String>,
    /// The error class of a failed query.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_class: Option<String>,
    /// The engine's message of a failed query. Only in the single-query read, only to the principal who ran the
    /// query, and only for a query the platform's statement routes sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// The SQLSTATE that came with `error_message`, shown to the same principal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_sqlstate: Option<String>,
    /// Why a cancelled query was cancelled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel_reason: Option<String>,
    /// Nanoseconds queued.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued_ns: Option<i64>,
    /// Nanoseconds from start to end.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wall_ns: Option<i64>,
    /// CPU nanoseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_ns: Option<i64>,
    /// The most memory it held.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak_memory_bytes: Option<i64>,
    /// Bytes it scanned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_scanned: Option<i64>,
    /// Rows it read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows_read: Option<i64>,
    /// Rows it wrote.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows_written: Option<i64>,
    /// Bytes it spilled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spill_bytes: Option<i64>,
    /// Whether the result came from the result cache.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_cache_hit: Option<bool>,
    /// The job it ran for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// The job run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_run_id: Option<String>,
    /// The job run's task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_key: Option<String>,
    /// The Sarathi Ask space whose run sent it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
    /// The console or MCP statement (`stmt_...`) that ran it, until that statement expires: its `:cancel` route
    /// stops a live query. Absent for a query the platform's statement routes did not send (a notebook's, a job's,
    /// a BI tool's) and once the statement has expired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statement_id: Option<String>,
    /// The query's tag: the one its console statement was sent with, or a client's own `query_tag` once the query has
    /// ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_tag: Option<String>,
}

/// The query resource: the store and the `MANAGE` answer.
#[derive(Clone)]
pub struct Queries {
    store: Store,
    managed: Arc<dyn ManagedComputes>,
}

impl std::fmt::Debug for Queries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Queries").finish_non_exhaustive()
    }
}

/// The list's query.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
    person: Option<String>,
    status: Option<String>,
    compute: Option<String>,
    source: Option<String>,
    reported_by: Option<String>,
    from: Option<String>,
    to: Option<String>,
}

/// The detail's query: the rest of the query key.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyQuery {
    compute: Option<String>,
    session: Option<String>,
}

impl KeyQuery {
    fn checked(&self) -> Result<(), ApiError> {
        if self.compute.as_deref() == Some("") {
            return Err(bad_field("compute", "is a compute's id"));
        }
        if self.session.as_deref() == Some("") {
            return Err(bad_field("session", "is a session's id"));
        }
        Ok(())
    }
}

/// A compute's id as the query tables hold it: the public `cmp_` id names the UUID they store; any other text is
/// compared as it stands (a record's own `compute_id`).
fn stored_compute(id: &str) -> String {
    id.parse::<ComputeId>()
        .map_or_else(|_| id.to_owned(), |c| c.as_uuid().to_string())
}

/// The list's filters, checked.
#[derive(Debug, Default)]
struct Filters {
    person: Option<String>,
    /// The phase the status reads, and the state; `None`: both phases, any state.
    status: Option<(QueryPhase, String)>,
    compute: Option<String>,
    source: Option<String>,
    reported_by: Option<String>,
    from: Option<i64>,
    to: Option<i64>,
}

/// Where a page resumes: after this item's phase, sort time and query key.
#[derive(Debug, Clone, PartialEq, Eq)]
struct After {
    phase: QueryPhase,
    /// Microseconds; `None` for a live row not yet submitted (which sorts last).
    at: Option<i64>,
    key: [String; 3],
}

/// Who the caller is in the records' text columns, and the computes they manage.
struct Seen {
    own: Vec<String>,
    managed: Vec<String>,
}

pub(crate) fn bad_field(field: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        "A field of the request is not accepted; `details` says which.",
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

/// A bound of the range in whole microseconds, the stored times' precision, rounded up: cut off instead, `from`
/// would list a query just before it and `to` would leave one out.
pub(crate) fn micros_of(field: &str, text: &str) -> Result<i64, ApiError> {
    let up = jiff::TimestampRound::new()
        .smallest(jiff::Unit::Microsecond)
        .mode(jiff::RoundMode::Ceil);
    text.parse::<jiff::Timestamp>()
        .and_then(|t| t.round(up))
        .map(jiff::Timestamp::as_microsecond)
        .map_err(|_| bad_field(field, "is not an RFC 3339 time"))
}

impl Filters {
    fn of(query: &ListQuery) -> Result<Self, ApiError> {
        let person = match query.person.as_deref() {
            None => None,
            Some(text) => {
                if text.parse::<PersonId>().is_ok() || text.parse::<ServicePrincipalId>().is_ok() {
                    Some(text.to_owned())
                } else {
                    return Err(bad_field(
                        "person",
                        "is not a person's (`usr_`) or service principal's (`sp_`) id",
                    ));
                }
            }
        };
        let status = match query.status.as_deref() {
            None => None,
            Some(s @ ("queued" | "running")) => Some((QueryPhase::Live, s.to_owned())),
            Some(s @ ("finished" | "failed" | "cancelled")) => {
                Some((QueryPhase::History, s.to_owned()))
            }
            Some(_) => {
                return Err(bad_field(
                    "status",
                    "is one of queued, running, finished, failed, cancelled",
                ));
            }
        };
        let source = match query.source.as_deref() {
            None => None,
            Some(s) if SOURCES.contains(&s) => Some(s.to_owned()),
            Some(_) => {
                return Err(bad_field(
                    "source",
                    "is one of sql_editor, notebook, job_run, bi_tool, agent, other",
                ));
            }
        };
        let reported_by = match query.reported_by.as_deref() {
            None => None,
            Some(s) if REPORTERS.contains(&s) => Some(s.to_owned()),
            Some(_) => return Err(bad_field("reported_by", "is one of platform, compute")),
        };
        if query.compute.as_deref() == Some("") {
            return Err(bad_field("compute", "is a compute's id"));
        }
        let from = query
            .from
            .as_deref()
            .map(|t| micros_of("from", t))
            .transpose()?;
        let to = query
            .to
            .as_deref()
            .map(|t| micros_of("to", t))
            .transpose()?;
        if let (Some(f), Some(t)) = (from, to)
            && f > t
        {
            return Err(bad_field("to", "is not before `from`"));
        }
        Ok(Self {
            person,
            status,
            compute: query.compute.as_deref().map(stored_compute),
            source,
            reported_by,
            from,
            to,
        })
    }

    /// Whether `phase` is read at all.
    fn reads(&self, phase: QueryPhase) -> bool {
        self.status.as_ref().is_none_or(|(p, _)| *p == phase)
    }
}

impl After {
    fn token_key(&self) -> Vec<Value> {
        vec![
            json!(self.phase.as_str()),
            self.at.map_or(Value::Null, |m| json!(m)),
            json!(self.key[0]),
            json!(self.key[1]),
            json!(self.key[2]),
        ]
    }

    fn of_token(key: &[Value]) -> Option<Self> {
        let [phase, at, c, s, q] = key else {
            return None;
        };
        let phase = match phase.as_str()? {
            "live" => QueryPhase::Live,
            "history" => QueryPhase::History,
            _ => return None,
        };
        let at = match at {
            Value::Null if phase == QueryPhase::Live => None,
            other => Some(other.as_i64()?),
        };
        Some(Self {
            phase,
            at,
            key: [
                c.as_str()?.to_owned(),
                s.as_str()?.to_owned(),
                q.as_str()?.to_owned(),
            ],
        })
    }
}

/// A time column as microseconds since the epoch (exact: `extract` is numeric).
pub(crate) fn micros(column: &str) -> String {
    format!("(extract(epoch FROM {column}) * 1000000)::bigint")
}

/// The columns both phases select, in [`decode_row`]'s order; `history` picks the history table's own columns,
/// else typed nulls.
fn columns(history: bool) -> String {
    let only = |col: &str, ty: &str| {
        if history {
            col.to_owned()
        } else {
            format!("NULL::{ty}")
        }
    };
    [
        "query_id".to_owned(),
        "compute_id".to_owned(),
        "session_id".to_owned(),
        "member_id".to_owned(),
        "state".to_owned(),
        only("compute_name", "text"),
        "principal_id".to_owned(),
        "principal_name".to_owned(),
        "principal_kind".to_owned(),
        "actor_id".to_owned(),
        "actor_name".to_owned(),
        "actor_kind".to_owned(),
        "statement_class".to_owned(),
        "statement_text".to_owned(),
        micros("submitted_at"),
        micros("started_at"),
        micros("ended_at"),
        "ended_by".to_owned(),
        only("error_class", "text"),
        only("cancel_reason", "text"),
        only("queued_ns", "bigint"),
        only("wall_ns", "bigint"),
        only("cpu_ns", "bigint"),
        only("peak_memory_bytes", "bigint"),
        only("bytes_scanned", "bigint"),
        only("rows_read", "bigint"),
        only("rows_written", "bigint"),
        only("spill_bytes", "bigint"),
        only("result_cache_hit", "boolean"),
        "job_id".to_owned(),
        "job_run_id".to_owned(),
        "task_key".to_owned(),
        "space_id".to_owned(),
        source_sql(history),
        statement_sql(history),
        query_tag_sql(history),
        "reported_by".to_owned(),
    ]
    .join(", ")
}

/// The id of the statement whose run is this query, as SQL: the `console_statements` row of the same holder whose
/// (`compute_id`, `session_id`, `operation_id`) is the query key, the ids `platformd` sent with the submit
/// (J6-D). Workspace row security bounds it to the caller's workspace; the outer row is one the caller may
/// already see, and the id is no content. Index `console_statements_query`.
fn statement_sql(history: bool) -> String {
    format!("(SELECT s.id {})", statement_of(history))
}

/// The `FROM ... WHERE ... LIMIT 1` that finds the `console_statements` row whose run is this query (see
/// [`statement_sql`]), correlated with the outer row of the phase's table.
fn statement_of(history: bool) -> String {
    let t = if history {
        "query_history"
    } else {
        "query_live"
    };
    format!(
        "FROM console_statements s \
          WHERE s.org_id = {t}.org_id AND s.workspace_id = {t}.workspace_id \
            AND s.operation_id::text = {t}.query_id AND s.session_id::text = {t}.session_id \
            AND s.compute_id::text = {t}.compute_id LIMIT 1"
    )
}

/// The `reported_by` words.
const REPORTERS: &[&str] = &["platform", "compute"];

/// The `source` words, the console's (J6-D).
const SOURCES: &[&str] = &[
    "sql_editor",
    "notebook",
    "job_run",
    "bi_tool",
    "agent",
    "other",
];

/// The `source` of a `console_statements` row `s`, as SQL: the words `statement_history::source` writes.
pub(crate) const STATEMENT_SOURCE: &str = "CASE s.origin WHEN 'mcp' THEN 'agent' WHEN 'load' THEN 'other' WHEN 'lineage' THEN 'other' WHEN 'check' THEN 'other' WHEN 'alert' THEN 'other' ELSE 'sql_editor' END";

/// The `source` a row has, as SQL over its columns: a history row's `tags.source` names its client; a live row has
/// no tags, so a live query a console or MCP statement ran takes its source from that statement's origin (the words
/// `statement_history::source` writes at its end: `agent` for MCP, `sql_editor` for the console), and any other
/// live query is `other`.
fn source_sql(history: bool) -> String {
    if history {
        "CASE WHEN job_id IS NOT NULL THEN 'job_run' \
         WHEN principal_kind = 'agent' OR actor_kind = 'agent' THEN 'agent' \
         WHEN tags->>'source' IN ('sql_editor', 'notebook', 'bi_tool', 'agent') THEN tags->>'source' \
         ELSE 'other' END"
            .to_owned()
    } else {
        format!(
            "CASE WHEN job_id IS NOT NULL THEN 'job_run' \
             WHEN principal_kind = 'agent' OR actor_kind = 'agent' THEN 'agent' \
             ELSE coalesce((SELECT {STATEMENT_SOURCE} {}), 'other') END",
            statement_of(false)
        )
    }
}

/// The `query_tag` a row has, as SQL over its columns: a history row's tag, which a Spark Connect client's
/// `addTag("query_tag=...")` stores as one key with no value; a live row has no tags, so its statement's.
fn query_tag_sql(history: bool) -> String {
    if history {
        "coalesce(tags->>'query_tag', (SELECT substr(t.key, 11) FROM jsonb_each_text(tags) t \
         WHERE t.value = '' AND starts_with(t.key, 'query_tag=') ORDER BY t.key LIMIT 1))"
            .to_owned()
    } else {
        format!("(SELECT s.query_tag {})", statement_of(false))
    }
}

fn opt_time(micros: Option<i64>) -> Result<Option<String>, ApiError> {
    micros.map(time_text).transpose()
}

/// The record's `id`: the query key as one text.
fn key_id(compute_id: &str, session_id: &str, query_id: &str) -> String {
    let part = |p: &str| p.replace('%', "%25").replace('/', "%2F");
    format!(
        "{}/{}/{}",
        part(compute_id),
        part(session_id),
        part(query_id)
    )
}

fn decode_row(row: &sqlx::postgres::PgRow, phase: QueryPhase) -> Result<QueryRecord, sqlx::Error> {
    let text = |i: usize| row.try_get::<Option<String>, _>(i);
    let num = |i: usize| row.try_get::<Option<i64>, _>(i);
    let job_id = text(29)?;
    let principal_kind = text(8)?;
    let actor_kind = text(11)?;
    let source: String = row.try_get(33)?;
    // Times are carried as micros here and made text in `record_of`, where a bad one is a 500.
    let query_id: String = row.try_get(0)?;
    let compute_id: String = row.try_get(1)?;
    let session_id: String = row.try_get(2)?;
    Ok(QueryRecord {
        id: key_id(&compute_id, &session_id, &query_id),
        phase,
        query_id,
        compute_id,
        session_id,
        member_id: row.try_get(3)?,
        state: row.try_get(4)?,
        source,
        reported_by: row.try_get(36)?,
        compute_name: text(5)?,
        principal_id: text(6)?,
        principal_name: text(7)?,
        principal_kind,
        actor_id: text(9)?,
        actor_name: text(10)?,
        actor_kind,
        statement_class: text(12)?,
        statement_text: text(13)?,
        statement_hidden: false,
        submitted_at: num(14)?.map(|m| m.to_string()),
        started_at: num(15)?.map(|m| m.to_string()),
        ended_at: num(16)?.map(|m| m.to_string()),
        ended_by: text(17)?,
        error_class: text(18)?,
        // Read by `own_error`, never with the row: a list carries no message.
        error_message: None,
        error_sqlstate: None,
        cancel_reason: text(19)?,
        queued_ns: num(20)?,
        wall_ns: num(21)?,
        cpu_ns: num(22)?,
        peak_memory_bytes: num(23)?,
        bytes_scanned: num(24)?,
        rows_read: num(25)?,
        rows_written: num(26)?,
        spill_bytes: num(27)?,
        result_cache_hit: row.try_get::<Option<bool>, _>(28)?,
        job_id,
        job_run_id: text(30)?,
        task_key: text(31)?,
        space_id: text(32)?,
        statement_id: row
            .try_get::<Option<Uuid>, _>(34)?
            .map(|id| StatementId::from_uuid(id).to_string()),
        query_tag: text(35)?.filter(|tag| cost_tags::is_value(tag)),
    })
}

impl Seen {
    /// `record` as the caller may see it: the platform did not check who ran a reported statement, so only those who
    /// manage the compute read its text.
    fn shown(&self, mut record: QueryRecord) -> QueryRecord {
        if record.reported_by != "platform" && !self.managed.contains(&record.compute_id) {
            record.statement_hidden = record.statement_text.take().is_some();
        }
        record
    }
}

/// The row's sort position, read before its times become text.
fn after_of(record: &QueryRecord) -> After {
    let at = match record.phase {
        QueryPhase::Live => record.submitted_at.as_deref(),
        QueryPhase::History => record.ended_at.as_deref(),
    };
    After {
        phase: record.phase,
        at: at.and_then(|m| m.parse().ok()),
        key: [
            record.compute_id.clone(),
            record.session_id.clone(),
            record.query_id.clone(),
        ],
    }
}

/// The record with its times as RFC 3339 text.
fn record_of(mut record: QueryRecord) -> Result<QueryRecord, ApiError> {
    let parse = |t: Option<String>| -> Result<Option<String>, ApiError> {
        opt_time(t.map(|m| m.parse::<i64>()).transpose().map_err(|_| {
            ApiError::new(ErrorCode::Internal, "This did not finish. Try again. If it keeps happening, send the support id to your admin.")
                .with_cause("a stored time is not a number")
        })?)
    };
    record.submitted_at = parse(record.submitted_at.take())?;
    record.started_at = parse(record.started_at.take())?;
    record.ended_at = parse(record.ended_at.take())?;
    Ok(record)
}

/// A statement under construction: its text and its binds, in order.
#[derive(Default)]
pub(crate) struct Sql {
    pub(crate) text: String,
    texts: Vec<Option<String>>,
    lists: Vec<Vec<String>>,
    ints: Vec<Option<i64>>,
    order: Vec<Bind>,
}

#[derive(Clone, Copy)]
enum Bind {
    Text(usize),
    List(usize),
    Int(usize),
}

impl Sql {
    pub(crate) fn text(&mut self, value: Option<String>) -> String {
        self.texts.push(value);
        self.order.push(Bind::Text(self.texts.len() - 1));
        format!("${}::text", self.order.len())
    }

    pub(crate) fn list(&mut self, value: Vec<String>) -> String {
        self.lists.push(value);
        self.order.push(Bind::List(self.lists.len() - 1));
        format!("${}::text[]", self.order.len())
    }

    pub(crate) fn int(&mut self, value: Option<i64>) -> String {
        self.ints.push(value);
        self.order.push(Bind::Int(self.ints.len() - 1));
        format!("${}::bigint", self.order.len())
    }

    /// A time bound as `timestamptz`. `bigint * interval` goes through `double precision`, which is exact below 2^53
    /// microseconds (about the year 2255), so every time this API takes comes back unchanged.
    pub(crate) fn time(&mut self, micros: i64) -> String {
        let at = self.int(Some(micros));
        format!("(timestamptz 'epoch' + {at} * interval '1 microsecond')")
    }

    pub(crate) async fn fetch(
        &self,
        tx: &mut sqlx::PgConnection,
    ) -> Result<Vec<sqlx::postgres::PgRow>, sqlx::Error> {
        let mut query = sqlx::query(sqlx::AssertSqlSafe(self.text.clone()));
        for bind in &self.order {
            query = match *bind {
                Bind::Text(i) => query.bind(self.texts[i].clone()),
                Bind::List(i) => query.bind(self.lists[i].clone()),
                Bind::Int(i) => query.bind(self.ints[i]),
            };
        }
        query.fetch_all(tx).await
    }
}

/// The `WHERE` conditions every read shares: visibility, a known member and the filters but time.
///
/// A row without a member is not read: `/api/v1` (v0.1.0) promises `member_id` on every query. Such a row is a
/// job's query between the runner's hold and the engine's first record, normally seconds.
fn common(sql: &mut Sql, seen: &Seen, filters: &Filters, phase: QueryPhase) -> Vec<String> {
    let own = sql.list(seen.own.clone());
    let managed = sql.list(seen.managed.clone());
    let mut conditions = vec![
        format!(
            "(principal_id = ANY({own}) OR actor_id = ANY({own}) OR compute_id = ANY({managed}))"
        ),
        "member_id IS NOT NULL".to_owned(),
    ];
    if let Some(person) = &filters.person {
        let p = sql.text(Some(person.clone()));
        conditions.push(format!("(principal_id = {p} OR actor_id = {p})"));
    }
    if let Some(compute) = &filters.compute {
        let c = sql.text(Some(compute.clone()));
        conditions.push(format!("compute_id = {c}"));
    }
    if let Some(source) = &filters.source {
        let s = sql.text(Some(source.clone()));
        let source = source_sql(phase == QueryPhase::History);
        conditions.push(format!("({source}) = {s}"));
    }
    if let Some(reported_by) = &filters.reported_by {
        let r = sql.text(Some(reported_by.clone()));
        conditions.push(format!("reported_by = {r}"));
    }
    conditions
}

/// One phase's page: at most `limit` rows after `after` (of this phase).
fn phase_sql(
    phase: QueryPhase,
    seen: &Seen,
    filters: &Filters,
    after: Option<&After>,
    limit: usize,
) -> Sql {
    let mut sql = Sql::default();
    let mut conditions = common(&mut sql, seen, filters, phase);
    let (table, at) = match phase {
        QueryPhase::Live => ("query_live", "submitted_at"),
        QueryPhase::History => ("query_history", "ended_at"),
    };
    match (&filters.status, phase) {
        (Some((_, state)), _) => {
            let s = sql.text(Some(state.clone()));
            conditions.push(format!("state = {s}"));
        }
        (None, QueryPhase::Live) => conditions.push("state <> 'ended'".to_owned()),
        (None, QueryPhase::History) => {}
    }
    if let Some(from) = filters.from {
        let f = sql.time(from);
        conditions.push(format!("{at} >= {f}"));
    }
    if let Some(to) = filters.to {
        let t = sql.time(to);
        conditions.push(format!("{at} < {t}"));
    }
    if let Some(after) = after {
        let c = sql.text(Some(after.key[0].clone()));
        let s = sql.text(Some(after.key[1].clone()));
        let q = sql.text(Some(after.key[2].clone()));
        let key = format!("(compute_id, session_id, query_id) < ({c}, {s}, {q})");
        conditions.push(match after.at {
            // Live rows without a time sort last: after one, only others without a time follow.
            None => format!("({at} IS NULL AND {key})"),
            Some(m) => {
                let t = sql.time(m);
                let later_nulls = if phase == QueryPhase::Live {
                    format!("{at} IS NULL OR ")
                } else {
                    String::new()
                };
                format!("({later_nulls}{at} < {t} OR ({at} = {t} AND {key}))")
            }
        });
    }
    let limit = sql.int(Some(i64::try_from(limit).unwrap_or(i64::MAX)));
    sql.text = format!(
        "SELECT {} FROM {table} WHERE {} \
         ORDER BY {at} DESC NULLS LAST, compute_id DESC, session_id DESC, query_id DESC LIMIT {limit}",
        columns(phase == QueryPhase::History),
        conditions.join(" AND "),
    );
    sql
}

/// The newest row of `query_id` in one phase that the caller may see.
fn detail_sql(phase: QueryPhase, seen: &Seen, query_id: &str, key: &KeyQuery) -> Sql {
    let mut sql = Sql::default();
    let filters = Filters {
        compute: key.compute.as_deref().map(stored_compute),
        ..Filters::default()
    };
    let mut conditions = common(&mut sql, seen, &filters, phase);
    let q = sql.text(Some(query_id.to_owned()));
    conditions.push(format!("query_id = {q}"));
    if let Some(session) = &key.session {
        let s = sql.text(Some(session.clone()));
        conditions.push(format!("session_id = {s}"));
    }
    let (table, at) = match phase {
        QueryPhase::Live => {
            conditions.push("state <> 'ended'".to_owned());
            ("query_live", "submitted_at")
        }
        QueryPhase::History => ("query_history", "ended_at"),
    };
    sql.text = format!(
        "SELECT {} FROM {table} WHERE {} \
         ORDER BY {at} DESC NULLS LAST, compute_id DESC, session_id DESC LIMIT 1",
        columns(phase == QueryPhase::History),
        conditions.join(" AND "),
    );
    sql
}

pub(crate) fn sql_error(error: sqlx::Error) -> ApiError {
    store_error(krishiv_platform_store::StoreError::from(error))
}

impl Queries {
    /// Over `store`, with `managed` answering which computes a caller manages.
    #[must_use]
    pub fn new(store: Store, managed: Arc<dyn ManagedComputes>) -> Self {
        Self { store, managed }
    }

    async fn seen(&self, caller: &Caller, workspace: Uuid) -> Result<Seen, ApiError> {
        Ok(Seen {
            own: vec![
                PersonId::from_uuid(caller.principal_id).to_string(),
                ServicePrincipalId::from_uuid(caller.principal_id).to_string(),
            ],
            managed: self.managed.managed(caller, workspace).await?,
        })
    }

    async fn rows(
        tx: &mut TenantTx,
        sql: &Sql,
        phase: QueryPhase,
        seen: &Seen,
    ) -> Result<Vec<QueryRecord>, ApiError> {
        sql.fetch(tx)
            .await
            .map_err(sql_error)?
            .iter()
            .map(|row| {
                decode_row(row, phase)
                    .map(|record| seen.shown(record))
                    .map_err(sql_error)
            })
            .collect()
    }

    /// The newest queries the caller may see (their own, and those of the computes they manage), newest first,
    /// as `GET /queries` lists them.
    ///
    /// # Errors
    /// `invalid_request` for an unknown `status`, a page size out of range or a page token of another list; a
    /// store failure is `internal`.
    pub async fn recent(
        &self,
        caller: Caller,
        workspace: Uuid,
        status: Option<String>,
        page_size: Option<u32>,
        page_token: Option<PageToken>,
    ) -> Result<Page<QueryRecord>, ApiError> {
        // Only a known word gets past `Filters::of`, so the text needs no escaping.
        let filters = status.as_ref().map(|status| format!("status={status}"));
        let query = ListQuery {
            page_size,
            page_token,
            status,
            ..ListQuery::default()
        };
        self.list(caller, workspace, &query, filters.as_deref())
            .await
    }

    /// One page of the list.
    async fn list(
        &self,
        caller: Caller,
        workspace: Uuid,
        query: &ListQuery,
        raw: Option<&str>,
    ) -> Result<Page<QueryRecord>, ApiError> {
        let size = usize::try_from(PageSize::new(query.page_size)?.get()).unwrap_or(usize::MAX);
        let filters = Filters::of(query)?;
        let filter_text = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            None => None,
            Some(token) => {
                let key = decode(token, &filter_text, now)?;
                let after = After::of_token(&key)
                    .filter(|a| filters.reads(a.phase))
                    .ok_or_else(|| bad_field("page_token", "is not valid"))?;
                Some(after)
            }
        };
        let seen = self.seen(&caller, workspace).await?;
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace)
            .await
            .map_err(store_error)?;
        let mut items = Vec::new();
        let in_history = after
            .as_ref()
            .is_some_and(|a| a.phase == QueryPhase::History);
        if filters.reads(QueryPhase::Live) && !in_history {
            let live_after = after.as_ref().filter(|a| a.phase == QueryPhase::Live);
            let sql = phase_sql(QueryPhase::Live, &seen, &filters, live_after, size + 1);
            items.extend(Self::rows(&mut tx, &sql, QueryPhase::Live, &seen).await?);
        }
        if filters.reads(QueryPhase::History) && items.len() <= size {
            let history_after = after.as_ref().filter(|a| a.phase == QueryPhase::History);
            // One row more than the page has room for, so a full page knows whether another follows.
            let room = size + 1 - items.len();
            let sql = phase_sql(QueryPhase::History, &seen, &filters, history_after, room);
            items.extend(Self::rows(&mut tx, &sql, QueryPhase::History, &seen).await?);
        }
        tx.rollback().await.map_err(store_error)?;
        let more = items.len() > size;
        items.truncate(size);
        let next = items
            .last()
            .filter(|_| more)
            .map(|last| encode(after_of(last).token_key(), &filter_text, now));
        let items = items
            .into_iter()
            .map(record_of)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(match next {
            Some(token) => Page::with_next(items, token),
            None => Page::last(items),
        })
    }

    /// Puts the engine's message on a failed `record`, if `caller` is the principal whose statement ran it. A
    /// message can quote values of the data the query read, so no right over the compute or the query list shows
    /// another principal's.
    async fn own_error(
        tx: &mut TenantTx,
        caller: &Caller,
        workspace: Uuid,
        record: &mut QueryRecord,
    ) -> Result<(), ApiError> {
        let row: Option<(Option<String>, String)> = sqlx::query_as(
            "SELECT error_sqlstate, error_message FROM query_errors \
              WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND session_id = $4 AND query_id = $5 \
                AND owner_principal = $6 \
              ORDER BY recorded_at DESC LIMIT 1",
        )
        .bind(caller.org_id)
        .bind(workspace)
        .bind(&record.compute_id)
        .bind(&record.session_id)
        .bind(&record.query_id)
        .bind(caller.principal_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
        if let Some((sqlstate, message)) = row {
            record.error_sqlstate = sqlstate;
            record.error_message = Some(message);
        }
        Ok(())
    }

    /// One query: the live row, else the newest ended one; `404` when the caller may see neither.
    async fn get(
        &self,
        caller: Caller,
        workspace: Uuid,
        query_id: &str,
        key: &KeyQuery,
    ) -> Result<QueryRecord, ApiError> {
        key.checked()?;
        let seen = self.seen(&caller, workspace).await?;
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace)
            .await
            .map_err(store_error)?;
        let mut found = None;
        for phase in [QueryPhase::Live, QueryPhase::History] {
            let sql = detail_sql(phase, &seen, query_id, key);
            if let Some(record) = Self::rows(&mut tx, &sql, phase, &seen)
                .await?
                .into_iter()
                .next()
            {
                found = Some(record);
                break;
            }
        }
        if let Some(record) = found.as_mut().filter(|r| r.state == "failed") {
            Self::own_error(&mut tx, &caller, workspace, record).await?;
        }
        tx.rollback().await.map_err(store_error)?;
        found
            .ok_or_else(|| ApiError::not_found().with_cause(no_such_query(query_id)))
            .and_then(record_of)
    }
}

/// The cause of a `404` for a query id: the path segment's length only. A segment that names no query can still
/// have an id's form (`alice.smith`), so its text is never logged.
fn no_such_query(query_id: &str) -> Cause {
    Cause::new("no visible query has the id in the path (")
        .length_of(query_id)
        .words(")")
}

pub(crate) fn workspace_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<WorkspaceId>()
        .map(|ws| ws.as_uuid())
        .map_err(|_| ApiError::not_found().with_cause(not_a_workspace_id(text)))
}

pub(crate) fn signed_in(caller: Option<Extension<Caller>>) -> Result<Caller, ApiError> {
    caller
        .map(|Extension(c)| c)
        .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated, "Sign in to continue."))
}

/// Mounts [`query_entries`] on `router`, answered from `queries`. The router needs the access check
/// ([`ApiRouter::access`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_queries<S>(router: ApiRouter<S>, queries: &Queries) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let list = queries.clone();
    let get = queries.clone();
    router
        .mount(
            &LIST_QUERIES,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                list.list(caller, ws, &query, raw.as_deref())
                    .await
                    .map(|page| ApiJson(page).into_response())
                    .map_err(HttpError)
            },
        )?
        .mount(
            &GET_QUERY,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, query_id)): Path<(String, String)>,
                  ApiQuery(key): ApiQuery<KeyQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                get.get(caller, ws, &query_id, &key)
                    .await
                    .map(|record| -> Response { ApiJson(record).into_response() })
                    .map_err(HttpError)
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cause_of_a_missing_query_holds_no_segment_text() {
        for segment in [
            "customer-demo",
            "alice.smith",
            "0b4f9c3e-1d2a-4c5b-8e6f-7a8b9c0d1e2f",
        ] {
            let cause = no_such_query(segment);
            assert!(!cause.as_str().contains(segment), "{}", cause.as_str());
            assert_eq!(
                cause.as_str(),
                format!(
                    "no visible query has the id in the path (<text, {} bytes>)",
                    segment.len()
                )
            );
        }
    }

    #[test]
    fn a_bound_between_two_microseconds_goes_up() {
        for (text, micros) in [
            ("1970-01-01T00:00:00.000001Z", 1),
            ("1970-01-01T00:00:00.000001001Z", 2),
            ("1969-12-31T23:59:59.999998001Z", -1),
        ] {
            assert_eq!(micros_of("from", text).ok(), Some(micros), "{text}");
        }
        assert!(micros_of("from", "yesterday").is_err());
    }

    #[test]
    fn a_token_key_round_trips_and_a_bad_one_is_refused() {
        let after = After {
            phase: QueryPhase::Live,
            at: None,
            key: ["c".into(), "s".into(), "q".into()],
        };
        assert_eq!(After::of_token(&after.token_key()), Some(after));
        let after = After {
            phase: QueryPhase::History,
            at: Some(5),
            key: ["c".into(), "s".into(), "q".into()],
        };
        assert_eq!(After::of_token(&after.token_key()), Some(after));
        for bad in [
            vec![],
            vec![json!("later"), json!(1), json!("c"), json!("s"), json!("q")],
            vec![
                json!("history"),
                Value::Null,
                json!("c"),
                json!("s"),
                json!("q"),
            ],
            vec![
                json!("live"),
                json!("x"),
                json!("c"),
                json!("s"),
                json!("q"),
            ],
            vec![json!("live"), json!(1), json!(2), json!("s"), json!("q")],
        ] {
            assert_eq!(After::of_token(&bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_id_is_the_query_key_and_no_two_keys_share_one() {
        assert_eq!(key_id("cmp_a", "s1", "q1"), "cmp_a/s1/q1");
        assert_ne!(key_id("a/b", "c", "d"), key_id("a", "b/c", "d"));
        assert_eq!(key_id("a%2F", "/", "q"), "a%252F/%2F/q");
    }

    #[test]
    fn filters_are_checked() {
        let q = |f: fn(&mut ListQuery)| {
            let mut query = ListQuery::default();
            f(&mut query);
            Filters::of(&query).err().map(|e| e.status())
        };
        assert_eq!(q(|q| q.status = Some("done".into())), Some(400));
        assert_eq!(q(|q| q.source = Some("bi".into())), Some(400));
        assert_eq!(q(|q| q.person = Some("ws_x".into())), Some(400));
        assert_eq!(q(|q| q.compute = Some(String::new())), Some(400));
        assert_eq!(q(|q| q.from = Some("yesterday".into())), Some(400));
        assert_eq!(q(|q| q.to = Some("noon".into())), Some(400));
        assert_eq!(
            q(|q| {
                q.from = Some("2026-12-02T10:00:00Z".into());
                q.to = Some("2026-12-02T09:00:00Z".into());
            }),
            Some(400)
        );
        assert_eq!(q(|q| q.status = Some("running".into())), None);
        let filters = Filters::of(&ListQuery {
            status: Some("failed".into()),
            ..ListQuery::default()
        })
        .ok();
        assert_eq!(
            filters.map(|f| (f.reads(QueryPhase::Live), f.reads(QueryPhase::History))),
            Some((false, true))
        );
    }
}
