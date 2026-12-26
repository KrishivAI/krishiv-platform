// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The router of the program-internal listeners: the unix socket and the TLS listener. With a router domain
//! ([`super::ROUTER_DOMAIN`]) they also serve `krishiv-router`'s table stream and wake call.

use std::sync::Arc;

use axum::Router;
use axum::extract::FromRef;
use krishiv_platform_api::internal::InternalAuth;
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, Metrics, RouteTable, VERSION};
use krishiv_platform_computes::router_stream::{ROUTER_TABLE, Relay, router_table};
use krishiv_platform_computes::statement_api::StatementEngine;
use krishiv_platform_computes::wake_route::{self, WakeApi};
use krishiv_platform_mcp::internal::{STATEMENTS, StatementBackends, run_statement};
use krishiv_platform_mcp::proposals::{PROPOSALS, run_propose};
use krishiv_platform_mcp::reads::{McpReads, READS, run_read};
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::SystemClock;

use super::ServeError;
use crate::mcp_proposals::StoreProposals;
use crate::mcp_statements;

/// The program-internal socket's mode: `platformd`'s user and group only.
pub(super) const PROGRAMS_SOCKET_MODE: u32 = 0o660;

/// What the router's routes need, shared by every listener that serves them.
#[derive(Clone)]
pub(super) struct RouterRoutes {
    /// The table stream's source; [`Relay::close`] ends its streams at shutdown.
    pub relay: Arc<Relay>,
    /// The wake call's state.
    pub wake: WakeApi,
}

#[derive(Clone)]
struct WithRouter {
    backends: StatementBackends,
    routes: RouterRoutes,
}

impl FromRef<WithRouter> for StatementBackends {
    fn from_ref(state: &WithRouter) -> Self {
        state.backends.clone()
    }
}

impl FromRef<WithRouter> for Arc<Relay> {
    fn from_ref(state: &WithRouter) -> Self {
        Arc::clone(&state.routes.relay)
    }
}

impl FromRef<WithRouter> for WakeApi {
    fn from_ref(state: &WithRouter) -> Self {
        state.routes.wake.clone()
    }
}

/// The program-internal router: the MCP statement, read and proposal routes over the store and, with `router`,
/// `krishiv-router`'s two routes. Callers are proven by `auth`: on the socket by their peer's user id (this
/// process's own as `Platformd`, role `platform-mcp`; [`super::PROGRAMS_ROUTER_UID`]'s as `Router`), on the TLS
/// listener by their client certificate.
pub(super) fn programs_router(
    store: &Store,
    engine: Arc<dyn StatementEngine>,
    reads: Arc<dyn McpReads>,
    metrics: Arc<Metrics>,
    auth: Arc<dyn InternalAuth>,
    router: Option<&RouterRoutes>,
) -> Result<Router, ServeError> {
    let mut entries = vec![&VERSION, &STATEMENTS, &READS, &PROPOSALS];
    if router.is_some() {
        entries.push(&ROUTER_TABLE);
        entries.extend(wake_route::entries());
    }
    let table = RouteTable::new(entries).map_err(ServeError::Table)?;
    let backends = mcp_statements::backends(store, engine)
        .with_reads(reads)
        .with_proposals(Arc::new(StoreProposals::new(
            store.clone(),
            Arc::new(SystemClock),
        )));
    let frame = FrameConfig {
        metrics,
        ..FrameConfig::default()
    };
    let Some(routes) = router else {
        return Ok(ApiRouter::internal(table, Listener::ProgramInternal, auth)?
            .mount(&STATEMENTS, run_statement)?
            .mount(&READS, run_read)?
            .mount(&PROPOSALS, run_propose)?
            .finish(backends, frame)?);
    };
    let api = ApiRouter::internal(table, Listener::ProgramInternal, auth)?
        .mount(&STATEMENTS, run_statement)?
        .mount(&READS, run_read)?
        .mount(&PROPOSALS, run_propose)?
        .mount(&ROUTER_TABLE, router_table)?;
    Ok(wake_route::mount(api)?.finish(
        WithRouter {
            backends,
            routes: routes.clone(),
        },
        frame,
    )?)
}
