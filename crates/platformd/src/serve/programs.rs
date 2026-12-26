// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The router of the program-internal listeners: the unix socket and the TLS listener.

use std::sync::Arc;

use axum::Router;
use krishiv_platform_api::internal::InternalAuth;
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, Metrics, RouteTable, VERSION};
use krishiv_platform_computes::statement_api::StatementEngine;
use krishiv_platform_mcp::activity::{ACTIVITY, write_activity};
use krishiv_platform_mcp::internal::{STATEMENTS, run_statement};
use krishiv_platform_mcp::proposals::{PROPOSALS, run_propose};
use krishiv_platform_mcp::reads::{McpReads, READS, run_read};
use krishiv_platform_notebooks::{Notebooks, internal as notebook_routes};
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::SystemClock;

use super::ServeError;
use crate::mcp_proposals::StoreProposals;
use crate::mcp_statements;

/// The program-internal socket's mode: `platformd`'s user and group only.
pub(super) const PROGRAMS_SOCKET_MODE: u32 = 0o660;

/// The program-internal router: the MCP statement, read, proposal and activity routes, and the notebook relay's,
/// over the store, their callers proven by `auth`:
/// on the socket by their peer's user id, of which only this process's own is a program (`Platformd`, role
/// `platform-mcp`); on the TLS listener by their client certificate.
///
/// `activity`: mount [`ACTIVITY`]. Only the socket's router does: the route asks for no live token, so a
/// certificate alone must not reach it.
pub(super) fn programs_router(
    store: &Store,
    engine: Arc<dyn StatementEngine>,
    reads: Arc<dyn McpReads>,
    metrics: Arc<Metrics>,
    auth: Arc<dyn InternalAuth>,
    activity: bool,
    notebooks: &Notebooks,
) -> Result<Router, ServeError> {
    let mut entries = vec![&VERSION, &STATEMENTS, &READS, &PROPOSALS];
    if activity {
        entries.push(&ACTIVITY);
    }
    entries.extend(notebook_routes::entries());
    let table = RouteTable::new(entries).map_err(ServeError::Table)?;
    let mut routes = ApiRouter::internal(table, Listener::ProgramInternal, auth)?
        .mount(&STATEMENTS, run_statement)?
        .mount(&READS, run_read)?
        .mount(&PROPOSALS, run_propose)?;
    routes = notebook_routes::mount(routes, notebooks)?;
    if activity {
        routes = routes.mount(&ACTIVITY, write_activity)?;
    }
    Ok(routes.finish(
        mcp_statements::backends(store, engine)
            .with_reads(reads)
            .with_proposals(Arc::new(StoreProposals::new(
                store.clone(),
                Arc::new(SystemClock),
            ))),
        FrameConfig {
            metrics,
            ..FrameConfig::default()
        },
    )?)
}
