// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `system.ai.agent_activity`: one row of a tool call, appended to the role's [`Spool`],
//! and [`ACTIVITY`], the program-internal route the spool delivers to. The role writes no table itself.
//!
//! The route asks for no live token: a row is delivered after the call, and may be delivered again after its
//! token has expired or been revoked. The caller check (the platform MCP's own program and role) is what
//! guards it, and writing a row twice writes it once.

use std::io;
use std::time::Duration;

use axum::Extension;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_agent::activity::{
    AgentActivity, Outcome, ReasonClass, RefusalKey, ToolClass,
};
use krishiv_platform_http::internal::{InternalCaller, Object};
use krishiv_platform_http::openapi::{Answer, Doc, schema};
use krishiv_platform_http::{ApiJson, Audit, HttpError, Listener, Method, RouteEntry};
use krishiv_platform_types::{ApiError, ErrorCode, SupportId, WorkspaceId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::{SECRET_IN_ARGUMENT, STATEMENT_NOT_ALLOWED, TOOL_DISABLED, invalid_argument};
use crate::internal::{BackendFuture, CALLERS, StatementBackends};
use crate::redact::sha256_hex;
use crate::spool::Spool;
use crate::token::VerifiedToken;

/// A delivery: one spool segment of one workspace, well under this.
const BODY_LIMIT: usize = 2 * 1024 * 1024;

/// The rows of one workspace to write. Its `Debug` leaves the rows out: content stays out of logs.
#[derive(Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ActivityRequest {
    /// The organization.
    pub org_id: String,
    /// The workspace.
    pub workspace_id: String,
    /// The rows, as `system.ai.agent_activity` names their fields.
    #[schema(value_type = Vec<Object>)]
    pub rows: Vec<Value>,
}

impl std::fmt::Debug for ActivityRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActivityRequest")
            .field("org_id", &self.org_id)
            .field("workspace_id", &self.workspace_id)
            .field("rows", &self.rows.len())
            .finish()
    }
}

/// How many rows were new.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ActivityWritten {
    /// Rows written; a row delivered before is not counted.
    pub written: u64,
}

/// Where delivered rows are kept.
pub trait McpActivity: Send + Sync + 'static {
    /// Writes every row or none, and each `call_id` once.
    fn write<'a>(&'a self, request: &'a ActivityRequest) -> BackendFuture<'a, ActivityWritten>;
}

static ANSWERS: &[Answer] = &[Answer::json(
    200,
    "How many rows were new.",
    schema::<ActivityWritten>,
)];

/// `POST /internal/v1/mcp/activity`.
pub static ACTIVITY: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/mcp/activity",
    Listener::ProgramInternal,
    CALLERS,
    Object::CheckedByHandler("the caller is the platform MCP's program, which serves every workspace; the write takes a row only when the workspace and its principal are the organization's"),
    // The rows are themselves the record of what agents did.
    Audit::ReadNotRecorded,
)
.body_limit(BODY_LIMIT)
.phase(1)
.doc(Doc {
    operation_id: "mcp_write_activity",
    summary: "Writes the platform MCP's records of its tool calls to system.ai.agent_activity.",
    request: Some(schema::<ActivityRequest>),
    answers: ANSWERS,
});

/// The handler of [`ACTIVITY`].
pub async fn write_activity(
    State(backends): State<StatementBackends>,
    Extension(caller): Extension<InternalCaller>,
    ApiJson(request): ApiJson<ActivityRequest>,
) -> Response {
    match answer(&backends, &caller, &request).await {
        Ok(written) => ApiJson(written).into_response(),
        Err(error) => HttpError(error).into_response(),
    }
}

async fn answer(
    backends: &StatementBackends,
    caller: &InternalCaller,
    request: &ActivityRequest,
) -> Result<ActivityWritten, ApiError> {
    if !matches!(caller, InternalCaller::Program(_)) {
        // The frame admits programs only; a second wall for a table that lists another kind by mistake.
        return Err(ApiError::not_found().with_cause("not a program caller"));
    }
    if request.org_id.is_empty() || request.workspace_id.is_empty() {
        return Err(invalid_argument(
            "`org_id` and `workspace_id` must not be empty".to_owned(),
        ));
    }
    let Some(activity) = &backends.activity else {
        return Err(ApiError::not_found().with_cause("no backend for the activity rows"));
    };
    activity.write(request).await
}

/// The surface of this role's rows.
const SURFACE: &str = "platform_mcp";

/// What one call was.
pub(crate) struct Call {
    pub(crate) token: VerifiedToken,
    pub(crate) session: String,
    pub(crate) tool: String,
    pub(crate) class: ToolClass,
    pub(crate) vocabulary_version: String,
    pub(crate) inputs_redacted: String,
    /// The proposal a write call was answered with.
    pub(crate) proposal_id: Option<String>,
    pub(crate) support_id: SupportId,
    pub(crate) at: Timestamp,
}

/// Why a call was refused; `None` is a failure.
fn refusal(error: &ApiError) -> Option<ReasonClass> {
    if matches!(
        error.class(),
        Some(SECRET_IN_ARGUMENT | STATEMENT_NOT_ALLOWED)
    ) {
        return Some(ReasonClass::Class);
    }
    if error.class() == Some(TOOL_DISABLED) {
        return Some(ReasonClass::Switch);
    }
    match error.code() {
        ErrorCode::PermissionDenied => Some(ReasonClass::Grant),
        ErrorCode::RateLimited | ErrorCode::QuotaExceeded => Some(ReasonClass::Limit),
        _ => None,
    }
}

/// Records `call`, which took `latency` and ended in `error` if it did not succeed. A refusal is counted; every
/// other call is on disk when this returns.
pub(crate) fn record(
    spool: &Spool,
    call: Call,
    latency: Duration,
    error: Option<&ApiError>,
) -> io::Result<()> {
    let token = call.token;
    let workspace_id: WorkspaceId = token
        .workspace_id
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not a workspace id"))?;
    let reason = error.and_then(refusal);
    let outcome = match (error, reason) {
        (None, _) if call.proposal_id.is_some() => Outcome::Proposed,
        (None, _) => Outcome::Ok,
        (Some(_), Some(_)) => Outcome::Refused,
        (Some(_), None) => Outcome::Error,
    };
    let support_id = call.support_id.to_string();
    let row = AgentActivity {
        call_id: uuid::Uuid::new_v4().simple().to_string(),
        event_time: call.at,
        workspace_id,
        principal: token.principal,
        conversation_id: Some(sha256_hex(call.session.as_bytes())),
        trace_id: Some(support_id.clone()),
        surface: SURFACE.to_owned(),
        tool: call.tool,
        tool_class: call.class,
        vocabulary_version: call.vocabulary_version,
        inputs_redacted: call.inputs_redacted,
        refusal_count: None,
        query_id: None,
        rows_returned: None,
        bytes_returned: None,
        outcome,
        reason_class: reason,
        proposal_id: call.proposal_id,
        latency_ms: u64::try_from(latency.as_millis()).unwrap_or(u64::MAX),
        support_id,
    };
    let (org, workspace) = (token.org_id, token.workspace_id);
    match reason {
        Some(reason) => {
            let key = RefusalKey::new(workspace_id, &row.principal.id, &row.tool, reason, call.at);
            spool.refused(&org, &workspace, key, row);
            Ok(())
        }
        None => spool.append(&org, &workspace, &row),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use krishiv_platform_types::{PrincipalKind, PrincipalRef};
    use serde_json::Value;

    use super::*;
    use crate::spool::{ActivitySink, DEFAULT_SHARE};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const ONE: &str = "ws_00000000000000000000000001";
    const TWO: &str = "ws_00000000000000000000000002";

    /// Keeps what it is given; refuses the workspace named in `down`.
    #[derive(Default)]
    struct Sink {
        rows: Mutex<Vec<(String, Value)>>,
        down: Option<String>,
    }

    impl Sink {
        fn rows(&self) -> Vec<(String, Value)> {
            self.rows.lock().map(|r| r.clone()).unwrap_or_default()
        }
    }

    impl ActivitySink for Sink {
        async fn deliver(
            &self,
            _: String,
            workspace: String,
            rows: Vec<Value>,
        ) -> Result<(), ApiError> {
            if self.down.as_ref() == Some(&workspace) {
                return Err(ApiError::new(ErrorCode::Unavailable, "down"));
            }
            if let Ok(mut kept) = self.rows.lock() {
                kept.extend(rows.into_iter().map(|row| (workspace.clone(), row)));
            }
            Ok(())
        }
    }

    #[expect(clippy::expect_used, reason = "a fixed test value")]
    fn call(workspace: &str, at: Timestamp) -> Call {
        Call {
            token: VerifiedToken {
                org_id: "org_1".to_owned(),
                workspace_id: workspace.to_owned(),
                workspace_name: "w".to_owned(),
                principal: PrincipalRef {
                    kind: PrincipalKind::Person,
                    id: "usr_1".to_owned(),
                    name: None,
                },
                client_id: "c".to_owned(),
                jti: "j".to_owned(),
                audience: "a".to_owned(),
                data_tools: crate::token::DataTools::On,
                calls_per_minute: 60,
            },
            session: "session-id".to_owned(),
            tool: "run_query".to_owned(),
            class: ToolClass::Read,
            vocabulary_version: "0.1".to_owned(),
            inputs_redacted: "{}".to_owned(),
            proposal_id: None,
            support_id: SupportId::from_bytes([1; 16]).expect("an id"),
            at,
        }
    }

    fn at(second: i64) -> Result<Timestamp, jiff::Error> {
        Timestamp::from_second(second)
    }

    fn done(spool: &Spool, workspace: &str, error: Option<&ApiError>) -> TestResult {
        record(
            spool,
            call(workspace, at(600)?),
            Duration::from_millis(7),
            error,
        )?;
        Ok(())
    }

    /// Refuses for good any batch that holds a row of the tool `bad`.
    struct Picky(Sink);

    impl ActivitySink for Picky {
        async fn deliver(
            &self,
            org: String,
            workspace: String,
            rows: Vec<Value>,
        ) -> Result<(), ApiError> {
            if rows.iter().any(|row| row["tool"] == "bad") {
                return Err(ApiError::unprocessable("no"));
            }
            self.0.deliver(org, workspace, rows).await
        }
    }

    #[tokio::test]
    async fn a_row_refused_for_good_is_set_aside_and_blocks_nothing() -> TestResult {
        let dir = tempfile::tempdir()?;
        let spool = Spool::open(dir.path(), DEFAULT_SHARE)?;
        for tool in ["run_query", "bad", "server_status"] {
            let mut one = call(ONE, at(600)?);
            one.tool = tool.to_owned();
            record(&spool, one, Duration::from_millis(7), None)?;
        }
        let sink = Picky(Sink::default());
        spool.deliver(&sink, at(660)?).await?;
        let tools: Vec<_> = sink
            .0
            .rows()
            .into_iter()
            .map(|(_, r)| r["tool"].clone())
            .collect();
        assert_eq!(tools, ["run_query", "server_status"]);
        assert_eq!(spool.bytes(), 0);
        let kept =
            std::fs::read_to_string(dir.path().join("org_1").join(ONE).join("rejected.jsonl"))?;
        assert_eq!(kept.lines().count(), 1);
        assert!(kept.contains("\"bad\""), "{kept}");
        Ok(())
    }

    #[tokio::test]
    async fn a_call_is_on_disk_until_the_sink_takes_it() -> TestResult {
        let dir = tempfile::tempdir()?;
        {
            let spool = Spool::open(dir.path(), DEFAULT_SHARE)?;
            done(&spool, ONE, None)?;
            done(
                &spool,
                ONE,
                Some(&ApiError::new(ErrorCode::Internal, "boom")),
            )?;
            done(&spool, TWO, None)?;
            let sink = Sink {
                down: Some(ONE.to_owned()),
                ..Sink::default()
            };
            assert!(spool.deliver(&sink, at(600)?).await.is_err());
            assert_eq!(sink.rows().len(), 1, "the other workspace's row went");
            assert!(spool.bytes() > 0);
        }
        // Another process takes up what the first left.
        let spool = Spool::open(dir.path(), DEFAULT_SHARE)?;
        done(&spool, ONE, None)?;
        let sink = Sink::default();
        spool.deliver(&sink, at(600)?).await?;
        let outcomes: Vec<_> = sink
            .rows()
            .iter()
            .map(|(_, r)| r["outcome"].clone())
            .collect();
        assert_eq!(outcomes, ["ok", "error", "ok"]);
        assert_eq!(spool.bytes(), 0);
        let row = &sink.rows()[0].1;
        assert_eq!(row["surface"], "platform_mcp");
        assert_eq!(row["latency_ms"], 7);
        assert_eq!(row["conversation_id"], sha256_hex(b"session-id"));
        assert_eq!(row["trace_id"], row["support_id"]);
        Ok(())
    }

    #[tokio::test]
    async fn a_filed_proposal_is_proposed_and_names_it() -> TestResult {
        let dir = tempfile::tempdir()?;
        let spool = Spool::open(dir.path(), DEFAULT_SHARE)?;
        let mut filed = call(ONE, at(600)?);
        filed.proposal_id = Some("prp_1".to_owned());
        record(&spool, filed, Duration::ZERO, None)?;
        let sink = Sink::default();
        spool.deliver(&sink, at(600)?).await?;
        let row = &sink.rows()[0].1;
        assert_eq!(row["outcome"], "proposed");
        assert_eq!(row["proposal_id"], "prp_1");
        Ok(())
    }

    #[tokio::test]
    async fn refusals_of_one_minute_are_one_row() -> TestResult {
        let dir = tempfile::tempdir()?;
        let spool = Spool::open(dir.path(), DEFAULT_SHARE)?;
        let limited = ApiError::new(ErrorCode::RateLimited, "slow down");
        for second in 600..640 {
            record(
                &spool,
                call(ONE, at(second)?),
                Duration::ZERO,
                Some(&limited),
            )?;
        }
        let sink = Sink::default();
        spool.deliver(&sink, at(659)?).await?;
        assert!(sink.rows().is_empty(), "the minute is not over");
        spool.deliver(&sink, at(660)?).await?;
        let rows = sink.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1["refusal_count"], 40);
        assert_eq!(rows[0].1["outcome"], "refused");
        assert_eq!(rows[0].1["reason_class"], "limit");
        Ok(())
    }

    #[test]
    fn a_refusal_by_the_data_tools_setting_is_counted_as_switch() {
        let error = crate::errors::tool_disabled("run_query", "off");
        assert_eq!(refusal(&error), Some(ReasonClass::Switch));
    }

    #[test]
    fn a_full_share_is_one_workspaces() -> TestResult {
        let dir = tempfile::tempdir()?;
        let spool = Spool::open(dir.path(), 1)?;
        assert!(spool.has_room("org_1", ONE));
        done(&spool, ONE, None)?;
        assert!(!spool.has_room("org_1", ONE));
        assert!(spool.has_room("org_1", TWO));
        Ok(())
    }

    #[test]
    fn one_process_holds_the_spool_and_ids_are_not_paths() -> TestResult {
        let dir = tempfile::tempdir()?;
        let spool = Spool::open(dir.path(), DEFAULT_SHARE)?;
        assert!(Spool::open(dir.path(), DEFAULT_SHARE).is_err());
        let mut outside = call(ONE, at(600)?);
        outside.token.org_id = "..".to_owned();
        assert!(record(&spool, outside, Duration::ZERO, None).is_err());
        assert!(record(&spool, call("acme", at(600)?), Duration::ZERO, None).is_err());
        Ok(())
    }
}
