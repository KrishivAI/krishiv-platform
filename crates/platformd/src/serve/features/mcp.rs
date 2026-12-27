// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The MCP routes on the public listener and what the MCP tools read.

use std::sync::Arc;

use axum::Router;
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::FrameConfig;
use krishiv_platform_catalog::api::browse::BrowseRoutes;
use krishiv_platform_catalog::context::ContextItems;
use krishiv_platform_computes::compute_api::ComputeApi;
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_mcp::reads::McpReads;
use krishiv_platform_mcp::spool::Spool;
use krishiv_platform_pipelines::Pipelines;
use krishiv_platform_records::queries::Queries;
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::Clock;

use crate::mcp_mount;
use crate::mcp_reads::StoreReads;
use crate::serve::open::open_spool;
use crate::serve::{ServeConfig, ServeError};

/// What the MCP tools read: the computes, the query history, the context items, the pipelines and the catalog's browse
/// routes, under the role check.
pub(in crate::serve) fn reads(
    store: &Store,
    computes: ComputeApi,
    queries: Queries,
    context: ContextItems,
    pipelines: Pipelines,
    browse: BrowseRoutes,
) -> Arc<dyn McpReads> {
    Arc::new(StoreReads::new(
        computes,
        queries,
        context,
        pipelines,
        Arc::new(RoleCheck::new(store.clone())),
        browse,
    ))
}

/// What [`routes`] is made over.
pub(in crate::serve) struct McpParts<'a> {
    pub config: &'a ServeConfig,
    pub store: &'a Store,
    /// The router the MCP calls are made through, in process.
    pub program_routes: Router,
    pub keys: PlatformKeys,
    pub clock: Arc<dyn Clock>,
    pub frame: FrameConfig,
}

/// The public router with the MCP routes, and the MCP's spool.
pub(in crate::serve) struct McpRoutes {
    pub public_router: Router,
    pub spool: Option<Arc<Spool>>,
}

/// Opens the spool and merges the MCP routes into `public_router`.
pub(in crate::serve) fn routes(
    public_router: Router,
    parts: McpParts<'_>,
) -> Result<McpRoutes, ServeError> {
    let spool = open_spool(parts.config)?;
    let public_router = match mcp_mount::router(
        &parts.config.console_url,
        parts.keys,
        parts.store.clone(),
        parts.clock,
        parts.program_routes,
        parts.frame,
        spool.clone(),
    ) {
        Some(mcp) => public_router.merge(mcp),
        None => public_router,
    };
    Ok(McpRoutes {
        public_router,
        spool,
    })
}
