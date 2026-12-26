// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The MCP listener's routes and the program routers: what agents and the install's own programs call.

use std::sync::Arc;

use axum::Router;
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::internal::{CertPrograms, PeerPrograms, Program};
use krishiv_platform_api::{FrameConfig, Metrics};
use krishiv_platform_catalog::context::ContextItems;
use krishiv_platform_computes::compute_api::ComputeApi;
use krishiv_platform_computes::statement_api::StatementEngine;
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_mcp::internal::MCP_ROLE;
use krishiv_platform_mcp::reads::McpReads;
use krishiv_platform_mcp::spool::Spool;
use krishiv_platform_records::queries::Queries;
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::Clock;
use uuid::Uuid;

use crate::install_authority::InstallAuthority;
use crate::mcp_mount;
use crate::mcp_reads::StoreReads;
use crate::serve::open::open_spool;
use crate::serve::programs::programs_router;
use crate::serve::{AUTHORITY_DIR, LISTEN_PROGRAMS_TLS, ServeConfig, ServeError};

/// What the MCP tools read: the computes, the query history and the context items, under the role check.
pub(in crate::serve) fn reads(
    store: &Store,
    computes: ComputeApi,
    queries: Queries,
    context: ContextItems,
) -> Arc<dyn McpReads> {
    Arc::new(StoreReads::new(
        computes,
        queries,
        context,
        Arc::new(RoleCheck::new(store.clone())),
    ))
}

/// What [`routes`] is made over.
pub(in crate::serve) struct McpParts<'a> {
    pub config: &'a ServeConfig,
    pub store: &'a Store,
    pub engine: Arc<dyn StatementEngine>,
    pub reads: Arc<dyn McpReads>,
    pub metrics: Arc<Metrics>,
    pub keys: PlatformKeys,
    pub install_id: Uuid,
    pub clock: Arc<dyn Clock>,
    pub frame: FrameConfig,
}

/// The public router with the MCP routes, the program-internal router and the MCP's spool.
pub(in crate::serve) struct McpRoutes {
    pub public_router: Router,
    pub program_routes: Router,
    pub spool: Option<Arc<Spool>>,
}

/// Builds the program-internal router, whose only program is `platformd`'s own user, opens the spool and merges the
/// MCP routes into `public_router`.
pub(in crate::serve) fn routes(
    public_router: Router,
    parts: McpParts<'_>,
) -> Result<McpRoutes, ServeError> {
    let own_uid = rustix::process::geteuid().as_raw();
    let peers = PeerPrograms::new(
        parts.install_id,
        [(own_uid, (Program::Platformd, MCP_ROLE.to_owned()))].into(),
    );
    let program_routes = programs_router(
        parts.store,
        parts.engine,
        parts.reads,
        parts.metrics,
        Arc::new(peers),
        true,
    )?;
    let spool = open_spool(parts.config)?;
    let public_router = match mcp_mount::router(
        &parts.config.console_url,
        parts.keys,
        parts.store.clone(),
        parts.clock,
        program_routes.clone(),
        parts.frame,
        spool.clone(),
    ) {
        Some(mcp) => public_router.merge(mcp),
        None => public_router,
    };
    Ok(McpRoutes {
        public_router,
        program_routes,
        spool,
    })
}

/// The program TLS listener's router, whose callers are proven by certificate; `None` without the listener.
///
/// # Errors
/// [`ServeError::Config`] when the listener is set without an install authority.
pub(in crate::serve) fn tls_router(
    config: &ServeConfig,
    authority: Option<&Arc<InstallAuthority>>,
    store: &Store,
    engine: Arc<dyn StatementEngine>,
    reads: Arc<dyn McpReads>,
    metrics: Arc<Metrics>,
) -> Result<Option<Router>, ServeError> {
    match (&config.programs_tls, authority) {
        (Some(_), Some(authority)) => Ok(Some(programs_router(
            store,
            engine,
            reads,
            metrics,
            Arc::new(CertPrograms::new(authority.install_id())),
            false,
        )?)),
        (Some(_), None) => Err(ServeError::Config(format!(
            "{LISTEN_PROGRAMS_TLS} is set but {AUTHORITY_DIR} is not"
        ))),
        (None, _) => Ok(None),
    }
}
