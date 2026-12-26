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

use krishiv_platform_api::Caller;
use krishiv_platform_api::access::HoldsCheck;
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

use crate::mcp_statements::{principal_row, uuid_of};

/// The read tools over the platform's store.
#[derive(Clone)]
pub struct StoreReads {
    computes: ComputeApi,
    queries: Queries,
    context: ContextItems,
    pipelines: Pipelines,
    holds: Arc<dyn HoldsCheck>,
}

impl std::fmt::Debug for StoreReads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreReads").finish_non_exhaustive()
    }
}

impl StoreReads {
    /// The tools over these four parts of the API, and the role decision their routes have.
    #[must_use]
    pub fn new(
        computes: ComputeApi,
        queries: Queries,
        context: ContextItems,
        pipelines: Pipelines,
        holds: Arc<dyn HoldsCheck>,
    ) -> Self {
        Self {
            computes,
            queries,
            context,
            pipelines,
            holds,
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
        let result = match &request.read {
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
