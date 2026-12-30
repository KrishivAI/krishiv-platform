// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `run_query` in phase 1 (AO1-4): the role calls `platformd`'s `POST /internal/v1/mcp/statements` with its
//! program certificate, naming the principal, the OAuth client and the token's `jti`; never the caller's token.
//! `platformd` checks `RUN` and the live `jti`, opens the read-only Flight SQL session (ON-E1), renders the rows
//! as text and writes `mcp_statement.run`. [`StatementRoute`] is that call; [`crate::internal`] is the route's
//! side in `platformd`.

use std::future::Future;

use krishiv_platform_types::{ApiError, PrincipalRef};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::reads::{ReadAnswer, ReadRequest};

/// One statement for the internal route (its body). Its `Debug` leaves the statement out: content
/// stays out of logs.
#[derive(Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StatementRequest {
    /// The organization.
    pub org_id: String,
    /// The workspace.
    pub workspace_id: String,
    /// Who runs it: the token's principal.
    pub principal: PrincipalRef,
    /// The OAuth client of the token (the audit record's client).
    pub client_id: String,
    /// The token's `jti` (`platformd` checks it is live).
    pub jti: String,
    /// The compute named by the address (`…/mcp/c/{compute}`); `None`: the agent's, then the workspace's default.
    #[serde(default)]
    pub compute: Option<String>,
    /// The statement.
    pub sql: String,
    /// The caller's cap on rows, if any (at least 1).
    #[serde(default)]
    #[schema(minimum = 1)]
    pub max_rows: Option<u64>,
    /// The caller's cap on bytes, if any (at least 1).
    #[serde(default)]
    #[schema(minimum = 1)]
    pub max_bytes: Option<u64>,
    /// The caller's cap on seconds, if any (finite, positive).
    #[serde(default)]
    pub max_seconds: Option<f64>,
    /// Accepted; this release never refuses a statement as heavy.
    #[serde(default)]
    pub allow_heavy: bool,
    /// What the answer is for, when it is not `run_query`'s text. A `platformd` that does not know the field
    /// refuses the request, so nothing runs as something else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<StatementForm>,
}

impl std::fmt::Debug for StatementRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatementRequest")
            .field("workspace_id", &self.workspace_id)
            .field("principal", &self.principal)
            .field("client_id", &self.client_id)
            .field("compute", &self.compute)
            .field("sql_len", &self.sql.len())
            .finish_non_exhaustive()
    }
}

/// What a statement's answer is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StatementForm {
    /// `sql` is one query, explained and not run.
    Explain,
    /// `sql` is one query, run, with its plan's counts and times.
    ExplainAnalyze,
    /// `sql` reads a table's first rows, answered as a result as well as text.
    Sample,
}

/// The route's answer: rows rendered as text by `platformd` (not part of the contract), cuts
/// said in words. The role puts the data-framing sentence first. An answer, so unknown fields are ignored: a
/// newer `platformd` may add one (structured content, say) without breaking a role of the previous image.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct StatementText {
    /// The rendering.
    pub text: String,
    /// The same rows in the engine's result shape, for a request with a [`StatementForm`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
}

impl std::fmt::Debug for StatementText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatementText")
            .field("len", &self.text.len())
            .finish()
    }
}

/// The internal statement route, as the role sees it.
pub trait StatementRoute: Send + Sync + 'static {
    /// Runs one statement. A refusal (`KRISHIV_MCP_STATEMENT_NOT_ALLOWED`, `KRISHIV_MCP_COMPUTE_STARTING`,
    /// `KRISHIV_MCP_NO_COMPUTE`, a missing `RUN`, an engine error) is an [`ApiError`] with its class.
    fn run(
        &self,
        request: StatementRequest,
    ) -> impl Future<Output = Result<StatementText, ApiError>> + Send;

    /// Answers one read tool. A dead token and a refusal come back as [`run`](Self::run)'s do.
    fn read(
        &self,
        request: ReadRequest,
    ) -> impl Future<Output = Result<ReadAnswer, ApiError>> + Send;

    /// Files one `propose_change` proposal. A dead token and a refusal come back as [`run`](Self::run)'s do.
    fn propose(
        &self,
        request: crate::proposals::ProposeRequest,
    ) -> impl Future<Output = Result<ReadAnswer, ApiError>> + Send;
}

/// `run_query`'s arguments, checked as the engine checks them (`tools.rs`): unknown arguments refused. Its
/// `Debug` leaves the statement out, as [`StatementRequest`]'s does.
#[derive(Clone, PartialEq)]
pub struct RunQueryArgs {
    /// The statement.
    pub sql: String,
    /// Rows cap.
    pub max_rows: Option<u64>,
    /// Bytes cap.
    pub max_bytes: Option<u64>,
    /// Seconds cap.
    pub max_seconds: Option<f64>,
    /// Heavy flag.
    pub allow_heavy: bool,
}

impl std::fmt::Debug for RunQueryArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunQueryArgs")
            .field("sql_len", &self.sql.len())
            .field("max_rows", &self.max_rows)
            .field("max_bytes", &self.max_bytes)
            .field("max_seconds", &self.max_seconds)
            .field("allow_heavy", &self.allow_heavy)
            .finish()
    }
}

const RUN_QUERY_ARGS: [&str; 5] = ["sql", "max_rows", "max_bytes", "max_seconds", "allow_heavy"];

impl RunQueryArgs {
    /// Parses the arguments of a `tools/call`.
    ///
    /// # Errors
    /// The message of an argument error, as the engine words it.
    pub fn parse(args: &Map<String, Value>) -> Result<Self, String> {
        if let Some(key) = args.keys().find(|k| !RUN_QUERY_ARGS.contains(&k.as_str())) {
            return Err(format!("unknown argument `{key}`"));
        }
        let sql = match args.get("sql") {
            Some(Value::String(s)) => s.clone(),
            None | Some(Value::Null) => return Err("`sql` is required".to_owned()),
            Some(_) => return Err("`sql` must be a string".to_owned()),
        };
        let max_seconds = match args.get("max_seconds") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_f64()
                    .filter(|s| s.is_finite() && *s > 0.0)
                    .ok_or_else(|| "`max_seconds` must be positive".to_owned())?,
            ),
        };
        let allow_heavy = match args.get("allow_heavy") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("`allow_heavy` must be a boolean".to_owned()),
        };
        Ok(Self {
            sql,
            max_rows: uint_arg(args, "max_rows")?,
            max_bytes: uint_arg(args, "max_bytes")?,
            max_seconds,
            allow_heavy,
        })
    }
}

pub(crate) fn uint_arg(args: &Map<String, Value>, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("`{key}` must be a non-negative integer")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A request of the test principal, without caps.
    fn request() -> StatementRequest {
        StatementRequest {
            org_id: "org_1".into(),
            workspace_id: "ws_1".into(),
            principal: PrincipalRef {
                kind: krishiv_platform_types::PrincipalKind::Person,
                id: "usr_1".into(),
                name: None,
            },
            client_id: "cli_1".into(),
            jti: "jti-1".into(),
            compute: None,
            sql: "SELECT 1".into(),
            max_rows: None,
            max_bytes: None,
            max_seconds: None,
            allow_heavy: false,
            form: None,
        }
    }

    fn args(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    #[test]
    fn parses_the_engine_arguments() {
        let parsed = RunQueryArgs::parse(&args(serde_json::json!({
            "sql": "SELECT 1", "max_rows": 5, "max_bytes": 100, "max_seconds": 1.5, "allow_heavy": true
        })));
        assert_eq!(
            parsed,
            Ok(RunQueryArgs {
                sql: "SELECT 1".into(),
                max_rows: Some(5),
                max_bytes: Some(100),
                max_seconds: Some(1.5),
                allow_heavy: true,
            })
        );
    }

    #[test]
    fn refuses_what_the_engine_refuses() {
        for (input, message) in [
            (serde_json::json!({}), "`sql` is required"),
            (serde_json::json!({"sql": 1}), "`sql` must be a string"),
            (
                serde_json::json!({"sql": "x", "principal": "p"}),
                "unknown argument `principal`",
            ),
            (
                serde_json::json!({"sql": "x", "max_rows": -1}),
                "`max_rows` must be a non-negative integer",
            ),
            (
                serde_json::json!({"sql": "x", "max_seconds": 0}),
                "`max_seconds` must be positive",
            ),
            (
                serde_json::json!({"sql": "x", "allow_heavy": "yes"}),
                "`allow_heavy` must be a boolean",
            ),
        ] {
            assert_eq!(RunQueryArgs::parse(&args(input)), Err(message.to_owned()));
        }
    }

    #[test]
    fn debug_never_prints_the_statement() {
        let marker = "SELECT 'marker-9f2c' FROM secret_table";
        let parsed = RunQueryArgs::parse(&args(serde_json::json!({"sql": marker})));
        assert!(!format!("{parsed:?}").contains("marker-9f2c"));
        let request = StatementRequest {
            sql: marker.into(),
            ..request()
        };
        let printed = format!("{request:?}");
        assert!(
            !printed.contains("marker-9f2c") && !printed.contains("jti-1"),
            "{printed}"
        );
        let text = StatementText {
            text: marker.into(),
            result: None,
        };
        assert!(!format!("{text:?}").contains("marker-9f2c"));
    }
}
