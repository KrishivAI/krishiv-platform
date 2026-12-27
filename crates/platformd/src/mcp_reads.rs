// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! What the MCP read tools answer from: the query history, the computes and the context items of the
//! platform's store.
//!
//! The call names the principal, a person or an agent, and the workspace of a live MCP token. The answer holds only
//! what that principal may see with the same routes of the API: their rights are read again here, at each call. One who
//! is no longer in the workspace, neither as a member nor through a role, gets the answer of a workspace that never
//! was, although their token is still live.

use std::sync::Arc;
use std::time::Instant;

use krishiv_platform_api::Caller;
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_catalog::api::browse::BrowseRoutes;
use krishiv_platform_catalog::api::browse::agent::{AgentColumn, AgentTables};
use krishiv_platform_catalog::context::ContextItems;
use krishiv_platform_catalog::context::reads::Asked;
use krishiv_platform_computes::compute_api::{Compute, ComputeApi};
use krishiv_platform_computes::statements::MCP_CALLS_AT_ONCE;
use krishiv_platform_mcp::internal::{
    BackendFuture, DEFAULT_MAX_BYTES, DEFAULT_MAX_ROWS, DEFAULT_MAX_SECONDS,
};
use krishiv_platform_mcp::reads::{McpReads, Read, ReadAnswer, ReadRequest};
use krishiv_platform_pipelines::Pipelines;
use krishiv_platform_records::queries::{Queries, QueryRecord};
use krishiv_platform_types::{ApiError, ErrorCode, OrgId, PageToken, WorkspaceId};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::mcp_statements::{principal_row, uuid_of};

/// The read tools over the platform's store.
#[derive(Clone)]
pub struct StoreReads {
    computes: ComputeApi,
    queries: Queries,
    context: ContextItems,
    pipelines: Pipelines,
    holds: Arc<dyn HoldsCheck>,
    catalog: BrowseRoutes,
}

impl std::fmt::Debug for StoreReads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreReads").finish_non_exhaustive()
    }
}

impl StoreReads {
    /// The tools over these parts of the API, and the role decision their routes have.
    #[must_use]
    pub fn new(
        computes: ComputeApi,
        queries: Queries,
        context: ContextItems,
        pipelines: Pipelines,
        holds: Arc<dyn HoldsCheck>,
        catalog: BrowseRoutes,
    ) -> Self {
        Self {
            computes,
            queries,
            context,
            pipelines,
            holds,
            catalog,
        }
    }

    async fn answer(&self, request: &ReadRequest) -> Result<ReadAnswer, ApiError> {
        let org_id = uuid_of::<OrgId>(&request.org_id).ok_or_else(ApiError::not_found)?;
        let workspace =
            uuid_of::<WorkspaceId>(&request.workspace_id).ok_or_else(ApiError::not_found)?;
        let Some((principal_id, "person" | "agent", ..)) = principal_row(&request.principal) else {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "The read tools run for a person or an agent only on this server.",
            ));
        };
        let caller = Caller {
            org_id,
            principal_id,
        };
        // The routes of the API have this decision at the gate; a call in process has to make it.
        let place = [("ws".to_owned(), request.workspace_id.clone())];
        if !self
            .holds
            .holds(&caller, "use", "workspace", &place)
            .await?
        {
            return Err(ApiError::not_found());
        }
        let started = Instant::now();
        let result = match &request.read {
            Read::ListCatalogs {} => {
                let found = self
                    .catalog
                    .agent_catalogs(&caller, workspace)
                    .await
                    .map_err(|e| e.0)?;
                json!({ "catalogs": found.names, "complete": found.complete })
            }
            Read::ListTables { namespace } => {
                let found = self
                    .catalog
                    .agent_tables(&caller, workspace, namespace.as_deref())
                    .await
                    .map_err(|e| e.0)?;
                table_rows(&found, started)
            }
            Read::SearchTables { pattern } => {
                let found = self
                    .catalog
                    .agent_search(&caller, workspace, pattern)
                    .await
                    .map_err(|e| e.0)?;
                table_rows(&found, started)
            }
            Read::DescribeTable { table } => {
                let columns = self
                    .catalog
                    .agent_describe(&caller, workspace, table)
                    .await
                    .map_err(|e| e.0)?;
                json!({
                    "schema": columns.map(|columns| column_rows(&columns, started)),
                    "sample": Value::Null,
                })
            }
            Read::QueryHistory {
                status,
                limit,
                page_token,
            } => {
                let token = page_token.as_deref().map(PageToken::new);
                let page = self
                    .queries
                    .recent(caller, workspace, status.clone(), *limit, token)
                    .await?;
                json!({
                    "queries": page.items.iter().map(query).collect::<Vec<_>>(),
                    "next_page_token": page.next_page_token,
                })
            }
            Read::ListComputes { limit, page_token } => {
                let token = page_token.as_deref().map(PageToken::new);
                let page = self
                    .computes
                    .runnable(&caller, workspace, *limit, token)
                    .await?;
                json!({
                    "computes": page.items.iter().map(|c| Value::Object(compute(c))).collect::<Vec<_>>(),
                    "next_page_token": page.next_page_token,
                })
            }
            Read::GetCompute { compute: named } => {
                let found = self
                    .computes
                    .runnable_named(&caller, workspace, named)
                    .await?;
                let mut one = compute(&found);
                one.insert("limits".into(), limits());
                Value::Object(one)
            }
            Read::ListPipelines { limit, page_token } => {
                let token = page_token.as_deref().map(PageToken::new);
                let page = self
                    .pipelines
                    .read_page(&caller, workspace, *limit, token)
                    .await?;
                json!({
                    "pipelines": page.items,
                    "next_page_token": page.next_page_token,
                })
            }
            Read::GetPipeline { pipeline } => {
                json!(
                    self.pipelines
                        .read_one(&caller, workspace, pipeline)
                        .await?
                )
            }
            Read::GetTableContext { table } => {
                self.context
                    .table_context(&caller, workspace, table)
                    .await?
            }
            Read::ListVerifiedQueries {
                query,
                table,
                limit,
                page_token,
            } => {
                let token = page_token.as_deref().map(PageToken::new);
                let asked = Asked {
                    query: query.as_deref(),
                    table: table.as_deref(),
                    limit: *limit,
                    page_token: token.as_ref(),
                };
                self.context
                    .verified_queries(&caller, workspace, asked)
                    .await?
            }
            Read::SearchTerms {
                query,
                limit,
                page_token,
            } => {
                let token = page_token.as_deref().map(PageToken::new);
                let asked = Asked {
                    query: Some(query),
                    table: None,
                    limit: *limit,
                    page_token: token.as_ref(),
                };
                self.context.search_terms(&caller, workspace, asked).await?
            }
        };
        match result {
            Value::Object(result) => Ok(ReadAnswer { result }),
            _ => Err(ApiError::new(
                ErrorCode::Internal,
                "The answer of the tool has no fields.",
            )),
        }
    }
}

impl McpReads for StoreReads {
    fn read<'a>(&'a self, request: &'a ReadRequest) -> BackendFuture<'a, ReadAnswer> {
        Box::pin(self.answer(request))
    }
}

/// An answer in the shape of an SQL result, for the tools the engine answers with a statement.
fn result_shape(
    columns: &[(&str, &str)],
    rows: Vec<Value>,
    complete: bool,
    started: Instant,
) -> Value {
    let columns: Vec<Value> = columns
        .iter()
        .map(|(name, data_type)| json!({"name": name, "type": data_type}))
        .collect();
    json!({
        "query_id": Uuid::now_v7().to_string(),
        "columns": columns,
        "status": if complete { "complete" } else { "row_cap" },
        "rows_shown": rows.len(),
        "rows_total": rows.len(),
        "total_exact": complete,
        "rows": rows,
        "hash": Value::Null,
        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "tables": [],
    })
}

/// The columns of `SHOW TABLES`.
fn table_rows(found: &AgentTables, started: Instant) -> Value {
    let rows = found
        .tables
        .iter()
        .map(|t| json!([t.namespace, t.name, "false"]))
        .collect();
    result_shape(
        &[
            ("namespace", "string"),
            ("tableName", "string"),
            ("isTemporary", "boolean"),
        ],
        rows,
        found.complete,
        started,
    )
}

/// The columns of `DESCRIBE TABLE`.
fn column_rows(columns: &[AgentColumn], started: Instant) -> Value {
    let rows = columns
        .iter()
        .map(|c| json!([c.name, c.data_type, c.comment]))
        .collect();
    result_shape(
        &[
            ("col_name", "string"),
            ("data_type", "string"),
            ("comment", "string"),
        ],
        rows,
        true,
        started,
    )
}

/// One row of the query history. `statement` is the text the store keeps: the engine masks its literals before it sends
/// it.
fn query(row: &QueryRecord) -> Value {
    json!({
        "id": row.id,
        "status": row.state,
        "compute": row.compute_name,
        "principal": row.principal_name,
        "statement": row.statement_text,
        "submitted_at": row.submitted_at,
        "ended_at": row.ended_at,
        "duration_ms": row.wall_ns.map(|ns| ns / 1_000_000),
        "rows_read": row.rows_read,
        "bytes_scanned": row.bytes_scanned,
        "error_class": row.error_class,
    })
}

fn compute(compute: &Compute) -> Map<String, Value> {
    [
        ("id", json!(compute.id)),
        ("name", json!(compute.name)),
        ("state", json!(compute.state)),
        ("size", json!(compute.size)),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect()
}

/// What one `run_query` call of this principal may use, whatever the size of the compute.
fn limits() -> Value {
    json!({
        "max_rows": DEFAULT_MAX_ROWS,
        "max_bytes": DEFAULT_MAX_BYTES,
        "max_seconds": DEFAULT_MAX_SECONDS,
        "calls_at_once": MCP_CALLS_AT_ONCE,
    })
}
