// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `propose_change`: the one write tool. An agent asks a person to make a change; the platform files a proposal and
//! changes nothing else.
//!
//! The role holds no data. It sends the verified call to [`PROPOSALS`] on the program-internal listener, where
//! `platformd` checks that the token is still live, takes the principal from the token (never from the arguments)
//! and files the proposal.

use std::fmt;

use axum::Extension;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use krishiv_platform_http::internal::{InternalCaller, Object};
use krishiv_platform_http::openapi::{Answer, Doc, schema};
use krishiv_platform_http::{ApiJson, Audit, HttpError, Listener, Method, RouteEntry};
use krishiv_platform_types::{ApiError, PrincipalRef};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::errors::{TOKEN_NOT_LIVE, invalid_argument};
use crate::internal::{BackendFuture, CALLERS, StatementBackends};
use crate::reads::ReadAnswer;
use crate::statement::StatementRequest;

/// The tool's name.
pub const TOOL: &str = "propose_change";

/// The arguments the tool takes.
const KNOWN: [&str; 7] = [
    "arguments",
    "base_version",
    "diff",
    "file",
    "kind",
    "operation",
    "summary",
];

/// The most bytes the arguments of one call may take, as JSON.
const MAX_ARGUMENTS: usize = 64 * 1024;

/// The arguments of one call, checked for shape here and for meaning by the proposal's own rules in `platformd`.
///
/// # Errors
/// A sentence that names the argument at fault, for the agent.
pub fn parse(args: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    if let Some(key) = args.keys().find(|k| !KNOWN.contains(&k.as_str())) {
        return Err(format!("unknown argument `{key}`"));
    }
    for key in ["kind", "summary"] {
        if !matches!(args.get(key), Some(Value::String(s)) if !s.is_empty()) {
            return Err(format!("`{key}` is required: a non-empty string"));
        }
    }
    if serde_json::to_vec(args).map_or(usize::MAX, |b| b.len()) > MAX_ARGUMENTS {
        return Err("the arguments are too long".to_owned());
    }
    Ok(args.clone())
}

/// One proposal to file, for a verified token.
#[derive(Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposeRequest {
    /// The organization of the token.
    pub org_id: String,
    /// The workspace of the token.
    pub workspace_id: String,
    /// Whom the token was issued to.
    pub principal: PrincipalRef,
    /// The client of the token.
    pub client_id: String,
    /// The token's id: checked against the live sign-ins.
    pub jti: String,
    /// The tool's arguments, as [`parse`] checked them.
    #[schema(value_type = Object)]
    pub arguments: Map<String, Value>,
}

impl fmt::Debug for ProposeRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProposeRequest")
            .field("workspace_id", &self.workspace_id)
            .field("principal", &self.principal)
            .finish_non_exhaustive()
    }
}

impl ProposeRequest {
    /// The same token as a statement request: the live check reads the token's fields only.
    fn token(&self) -> StatementRequest {
        StatementRequest {
            org_id: self.org_id.clone(),
            workspace_id: self.workspace_id.clone(),
            principal: self.principal.clone(),
            client_id: self.client_id.clone(),
            jti: self.jti.clone(),
            compute: None,
            sql: String::new(),
            max_rows: None,
            max_bytes: None,
            max_seconds: None,
            allow_heavy: false,
            form: None,
        }
    }
}

/// Files proposals as the agent of a token that was found live.
pub trait McpProposals: Send + Sync + 'static {
    /// Files the proposal, or answers with the open one it repeats; writes the audit record. The answer is the
    /// tool's `result`: `proposal`, `state`, `url` and `expires_at`.
    fn propose<'a>(&'a self, request: &'a ProposeRequest) -> BackendFuture<'a, ReadAnswer>;
}

static ANSWERS: &[Answer] = &[Answer::json(
    200,
    "The proposal's id, state, link and expiry.",
    schema::<ReadAnswer>,
)];

/// `POST /internal/v1/mcp/proposals`.
pub static PROPOSALS: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/mcp/proposals",
    Listener::ProgramInternal,
    CALLERS,
    Object::CheckedByHandler(
        "the principal, client and jti the platform MCP verified hold a live mcp_token_ids row of the workspace",
    ),
    Audit::Action("mcp_proposal.file"),
)
.body_limit(MAX_ARGUMENTS + 4096)
.phase(2)
.doc(Doc {
    operation_id: "mcp_propose_change",
    summary: "Files one proposal of the platform MCP's propose_change as the verified agent.",
    request: Some(schema::<ProposeRequest>),
    answers: ANSWERS,
});

/// The handler of [`PROPOSALS`]; mount it with [`StatementBackends`] as its state.
pub async fn run_propose(
    State(backends): State<StatementBackends>,
    Extension(caller): Extension<InternalCaller>,
    ApiJson(request): ApiJson<ProposeRequest>,
) -> Response {
    match answer(&backends, &caller, &request).await {
        Ok(answer) => ApiJson(answer).into_response(),
        Err(error) => HttpError(error).into_response(),
    }
}

async fn answer(
    backends: &StatementBackends,
    caller: &InternalCaller,
    request: &ProposeRequest,
) -> Result<ReadAnswer, ApiError> {
    if !matches!(caller, InternalCaller::Program(_)) {
        return Err(ApiError::not_found().with_cause("not a program caller"));
    }
    let empty = [
        ("org_id", &request.org_id),
        ("workspace_id", &request.workspace_id),
        ("client_id", &request.client_id),
        ("jti", &request.jti),
        ("principal.id", &request.principal.id),
    ]
    .into_iter()
    .find(|(_, v)| v.is_empty());
    if let Some((field, _)) = empty {
        return Err(invalid_argument(format!("`{field}` must not be empty")));
    }
    let Some(proposals) = &backends.proposals else {
        return Err(ApiError::not_found().with_cause("no backend for propose_change"));
    };
    if !backends.tokens.live(&request.token()).await? {
        return Err(ApiError::not_found()
            .with_class(TOKEN_NOT_LIVE, None)
            .with_cause("no live mcp_token_ids row for the jti the role named"));
    }
    proposals.propose(request).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn args(v: &Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn a_call_is_checked_for_shape() {
        let ok = args(
            &json!({"kind": "api", "summary": "s", "operation": "pause_job", "arguments": {}}),
        );
        assert_eq!(parse(&ok), Ok(ok.clone()));
        for (call, named) in [
            (json!({"summary": "s"}), "`kind`"),
            (json!({"kind": "api"}), "`summary`"),
            (json!({"kind": "api", "summary": ""}), "`summary`"),
            (json!({"kind": 1, "summary": "s"}), "`kind`"),
            (
                json!({"kind": "api", "summary": "s", "proposer": "sp_x"}),
                "`proposer`",
            ),
        ] {
            let message = parse(&args(&call)).err().unwrap_or_default();
            assert!(message.contains(named), "{call}: {message}");
        }
    }

    #[test]
    fn too_long_arguments_are_refused() {
        let call =
            args(&json!({"kind": "diff", "summary": "s", "diff": "x".repeat(MAX_ARGUMENTS)}));
        assert!(parse(&call).err().is_some_and(|m| m.contains("too long")));
    }
}
