// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The read tools the platform itself answers: `query_history`, `list_computes`, `get_compute`, `list_pipelines`
//! and `get_pipeline`.
//!
//! The role holds no data. It sends a verified call to [`READS`] on the program-internal listener, where
//! `platformd` checks that the token is still live and answers as the principal the token names, with the rules of
//! the `REST` API: an agent never sees a query or a compute its principal could not see in the console.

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
use crate::statement::{StatementRequest, uint_arg};

/// The tools [`READS`] answers.
pub const READ_TOOLS: [&str; 12] = [
    "describe_table",
    "get_compute",
    "get_pipeline",
    "get_table_context",
    "list_catalogs",
    "list_computes",
    "list_pipelines",
    "list_tables",
    "list_verified_queries",
    "query_history",
    "search_tables",
    "search_terms",
];

/// The status words `query_history` takes.
const STATUSES: [&str; 5] = ["queued", "running", "finished", "failed", "cancelled"];

/// The longest name, search text or page token a call may carry, in bytes.
const MAX_TEXT: usize = 4096;

/// One read, with its arguments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "tool", rename_all = "snake_case", deny_unknown_fields)]
pub enum Read {
    /// The catalogs the principal sees.
    ListCatalogs {},
    /// The tables and views of one schema.
    ListTables {
        /// `schema` or `catalog.schema`; without it the default schema.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        namespace: Option<String>,
    },
    /// The tables and views whose name matches.
    SearchTables {
        /// `*` matches any text.
        pattern: String,
    },
    /// The columns of one table or view.
    DescribeTable {
        /// `table`, `schema.table` or `catalog.schema.table`.
        table: String,
    },
    /// The queries the principal may see, newest first.
    QueryHistory {
        /// Only queries with this status.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        /// The most queries in the answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
        /// The `next_page_token` of the answer before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page_token: Option<String>,
    },
    /// The computes the principal may run queries on.
    ListComputes {
        /// The most computes in the answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
        /// The `next_page_token` of the answer before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page_token: Option<String>,
    },
    /// One of those computes.
    GetCompute {
        /// Its id or name.
        compute: String,
    },
    /// What the workspace says about one table.
    GetTableContext {
        /// The table, as `catalog.schema.table`.
        table: String,
    },
    /// Questions with the SQL their author vouches for.
    ListVerifiedQueries {
        /// Words the question or the SQL must hold.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        /// Only queries that read this table, as `catalog.schema.table`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        table: Option<String>,
        /// The most queries in the answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
        /// The `next_page_token` of the answer before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page_token: Option<String>,
    },
    /// The business terms of the workspace.
    SearchTerms {
        /// Words the term must hold.
        query: String,
        /// The most terms in the answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
        /// The `next_page_token` of the answer before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page_token: Option<String>,
    },
    /// The pipelines the principal may read, a page at a time.
    ListPipelines {
        /// Most items to return.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
        /// The `next_page_token` of the previous answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page_token: Option<String>,
    },
    /// One pipeline.
    GetPipeline {
        /// The pipeline's id or name.
        pipeline: String,
    },
}

/// The most sample rows `describe_table` accepts.
const MAX_SAMPLE_ROWS: u64 = 20;

impl Read {
    /// The read a tool call asks for. Unknown arguments are refused, as `run_query` refuses them.
    ///
    /// # Errors
    /// A sentence that names the argument at fault, for the agent.
    pub fn parse(tool: &str, args: &Map<String, Value>) -> Result<Self, String> {
        let known: &[&str] = match tool {
            "query_history" => &["limit", "page_token", "status"],
            "list_computes" => &["limit", "page_token"],
            "get_compute" => &["compute"],
            "list_pipelines" => &["limit", "page_token"],
            "get_pipeline" => &["pipeline"],
            "get_table_context" => &["table"],
            "list_catalogs" => &[],
            "list_tables" => &["namespace"],
            "search_tables" => &["pattern"],
            "describe_table" => &["sample_rows", "table"],
            "list_verified_queries" => &["limit", "page_token", "query", "table"],
            "search_terms" => &["limit", "page_token", "query"],
            _ => return Err(format!("`{tool}` is not a read tool")),
        };
        if let Some(key) = args.keys().find(|k| !known.contains(&k.as_str())) {
            return Err(format!("unknown argument `{key}`"));
        }
        if tool == "get_compute" {
            return match text_arg(args, "compute")? {
                Some(compute) => Ok(Self::GetCompute { compute }),
                None => Err("`compute` is required: a compute's id or name".to_owned()),
            };
        }
        if tool == "get_pipeline" {
            return match text_arg(args, "pipeline")? {
                Some(pipeline) => Ok(Self::GetPipeline { pipeline }),
                None => Err("`pipeline` is required: a pipeline's id or name".to_owned()),
            };
        }
        if tool == "get_table_context" {
            return match text_arg(args, "table")? {
                Some(table) => Ok(Self::GetTableContext { table }),
                None => Err("`table` is required: `catalog.schema.table`".to_owned()),
            };
        }
        if tool == "list_catalogs" {
            return Ok(Self::ListCatalogs {});
        }
        if tool == "list_tables" {
            return Ok(Self::ListTables {
                namespace: text_arg(args, "namespace")?,
            });
        }
        if tool == "search_tables" {
            return match text_arg(args, "pattern")? {
                Some(pattern) => Ok(Self::SearchTables { pattern }),
                None => Err("`pattern` is required: a table name, `*` matches any text".to_owned()),
            };
        }
        if tool == "describe_table" {
            // The server reads the rows themselves, as a statement; here the number is only checked.
            if uint_arg(args, "sample_rows")?.is_some_and(|n| n > MAX_SAMPLE_ROWS) {
                return Err(format!("`sample_rows` is at most {MAX_SAMPLE_ROWS}"));
            }
            return match text_arg(args, "table")? {
                Some(table) => Ok(Self::DescribeTable { table }),
                None => Err("`table` is required: a table's name".to_owned()),
            };
        }
        let limit = match uint_arg(args, "limit")? {
            None => None,
            Some(0) => return Err("`limit` must be at least 1".to_owned()),
            Some(limit) => {
                Some(u32::try_from(limit).map_err(|_| "`limit` is too large".to_owned())?)
            }
        };
        let page_token = text_arg(args, "page_token")?;
        if tool == "list_computes" {
            return Ok(Self::ListComputes { limit, page_token });
        }
        if tool == "list_pipelines" {
            return Ok(Self::ListPipelines { limit, page_token });
        }
        if tool == "search_terms" {
            return match text_arg(args, "query")? {
                Some(query) => Ok(Self::SearchTerms {
                    query,
                    limit,
                    page_token,
                }),
                None => Err("`query` is required: words to search for".to_owned()),
            };
        }
        if tool == "list_verified_queries" {
            return Ok(Self::ListVerifiedQueries {
                query: text_arg(args, "query")?,
                table: text_arg(args, "table")?,
                limit,
                page_token,
            });
        }
        let status = text_arg(args, "status")?;
        if let Some(status) = &status
            && !STATUSES.contains(&status.as_str())
        {
            return Err(format!("`status` must be one of {}", STATUSES.join(", ")));
        }
        Ok(Self::QueryHistory {
            status,
            limit,
            page_token,
        })
    }
}

/// A string argument: absent and `null` are the same, empty and over-long ones are refused.
fn text_arg(args: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.is_empty() => Err(format!("`{key}` must not be empty")),
        Some(Value::String(text)) if text.len() > MAX_TEXT => Err(format!("`{key}` is too long")),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("`{key}` must be a string")),
    }
}

/// One read for a verified token.
#[derive(Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadRequest {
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
    /// What to read.
    pub read: Read,
}

impl fmt::Debug for ReadRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadRequest")
            .field("workspace_id", &self.workspace_id)
            .field("principal", &self.principal)
            .field("read", &self.read)
            .finish_non_exhaustive()
    }
}

impl ReadRequest {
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

/// The answer of a read, in the tool's `result` shape of the vocabulary.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ReadAnswer {
    /// The tool's structured content.
    #[schema(value_type = Object)]
    pub result: Map<String, Value>,
}

/// Answers a read as the principal of a token that was found live.
pub trait McpReads: Send + Sync + 'static {
    /// Answers `request`. What the principal may not see is left out of a list, and is `not_found` by name.
    fn read<'a>(&'a self, request: &'a ReadRequest) -> BackendFuture<'a, ReadAnswer>;
}

static ANSWERS: &[Answer] = &[Answer::json(
    200,
    "The tool's structured content.",
    schema::<ReadAnswer>,
)];

/// `POST /internal/v1/mcp/reads`.
pub static READS: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/mcp/reads",
    Listener::ProgramInternal,
    CALLERS,
    Object::CheckedByHandler(
        "the principal, client and jti the platform MCP verified hold a live mcp_token_ids row of the workspace",
    ),
    Audit::ReadNotRecorded,
)
.body_limit(16 * 1024)
.phase(1)
.doc(Doc {
    operation_id: "mcp_read",
    summary: "Answers one read tool of the platform MCP as the verified principal.",
    request: Some(schema::<ReadRequest>),
    answers: ANSWERS,
});

/// The handler of [`READS`]; mount it with [`StatementBackends`] as its state.
pub async fn run_read(
    State(backends): State<StatementBackends>,
    Extension(caller): Extension<InternalCaller>,
    ApiJson(request): ApiJson<ReadRequest>,
) -> Response {
    match answer(&backends, &caller, &request).await {
        Ok(answer) => ApiJson(answer).into_response(),
        Err(error) => HttpError(error).into_response(),
    }
}

async fn answer(
    backends: &StatementBackends,
    caller: &InternalCaller,
    request: &ReadRequest,
) -> Result<ReadAnswer, ApiError> {
    if !matches!(caller, InternalCaller::Program(_)) {
        // The frame admits programs only; a second wall for a table that lists another kind by mistake.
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
    let Some(reads) = &backends.reads else {
        return Err(ApiError::not_found().with_cause("no backend for the read tools"));
    };
    if !backends.tokens.live(&request.token()).await? {
        return Err(ApiError::not_found()
            .with_class(TOKEN_NOT_LIVE, None)
            .with_cause("no live mcp_token_ids row for the jti the role named"));
    }
    reads.read(request).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(tool: &str, args: &Value) -> Result<Read, String> {
        Read::parse(tool, args.as_object().unwrap_or(&Map::new()))
    }

    #[test]
    fn the_pipeline_tools_read_their_arguments() {
        assert_eq!(
            parse("list_pipelines", &json!({"limit": 2})),
            Ok(Read::ListPipelines {
                limit: Some(2),
                page_token: None
            })
        );
        assert_eq!(
            parse("get_pipeline", &json!({"pipeline": "daily"})),
            Ok(Read::GetPipeline {
                pipeline: "daily".into()
            })
        );
        assert!(parse("get_pipeline", &json!({})).is_err());
        assert!(parse("get_pipeline", &json!({"compute": "x"})).is_err());
    }

    #[test]
    fn the_arguments_of_each_tool_are_read() {
        assert_eq!(
            parse("query_history", &json!({"status": "failed", "limit": 5})),
            Ok(Read::QueryHistory {
                status: Some("failed".into()),
                limit: Some(5),
                page_token: None
            })
        );
        assert_eq!(
            parse("list_computes", &json!({"page_token": "t"})),
            Ok(Read::ListComputes {
                limit: None,
                page_token: Some("t".into())
            })
        );
        assert_eq!(
            parse("get_compute", &json!({"compute": "local"})),
            Ok(Read::GetCompute {
                compute: "local".into()
            })
        );
        assert_eq!(
            parse("get_table_context", &json!({"table": "sales.eu.orders"})),
            Ok(Read::GetTableContext {
                table: "sales.eu.orders".into()
            })
        );
        assert_eq!(
            parse("list_verified_queries", &json!({})),
            Ok(Read::ListVerifiedQueries {
                query: None,
                table: None,
                limit: None,
                page_token: None
            })
        );
        assert_eq!(
            parse("search_terms", &json!({"query": "churn", "limit": 2})),
            Ok(Read::SearchTerms {
                query: "churn".into(),
                limit: Some(2),
                page_token: None
            })
        );
    }

    #[test]
    fn a_wrong_argument_is_named() {
        for (tool, args, named) in [
            ("query_history", json!({"status": "lost"}), "`status`"),
            ("query_history", json!({"user": "x"}), "`user`"),
            ("query_history", json!({"limit": 0}), "`limit`"),
            (
                "query_history",
                json!({"limit": 5_000_000_000_u64}),
                "`limit`",
            ),
            ("list_computes", json!({"status": "failed"}), "`status`"),
            ("list_computes", json!({"page_token": 3}), "`page_token`"),
            ("get_compute", json!({}), "`compute`"),
            ("get_compute", json!({"compute": ""}), "`compute`"),
            ("get_table_context", json!({}), "`table`"),
            (
                "get_table_context",
                json!({"table": "a.b.c", "limit": 5}),
                "`limit`",
            ),
            ("list_verified_queries", json!({"limit": 0}), "`limit`"),
            ("list_verified_queries", json!({"term": "x"}), "`term`"),
            ("search_terms", json!({}), "`query`"),
            (
                "search_terms",
                json!({"query": "x", "table": "a.b.c"}),
                "`table`",
            ),
            (
                "get_compute",
                json!({"compute": "x".repeat(MAX_TEXT + 1)}),
                "`compute`",
            ),
        ] {
            let message = parse(tool, &args).err().unwrap_or_default();
            assert!(message.contains(named), "{tool} {args}: {message}");
        }
    }

    #[test]
    fn a_request_survives_the_wire_and_its_debug_leaves_the_token_out() -> serde_json::Result<()> {
        let request: ReadRequest = serde_json::from_value(json!({
            "org_id": "org", "workspace_id": "ws",
            "principal": {"kind": "person", "id": "alice"},
            "client_id": "client", "jti": "secret-jti",
            "read": {"tool": "get_compute", "compute": "local"},
        }))?;
        let again: ReadRequest = serde_json::from_slice(&serde_json::to_vec(&request)?)?;
        assert_eq!(request, again);
        assert!(!format!("{request:?}").contains("secret-jti"));
        Ok(())
    }
}
