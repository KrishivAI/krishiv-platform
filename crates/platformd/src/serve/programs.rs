// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The router of the program-internal listeners: the unix socket and the TLS listener.

use std::sync::Arc;

use axum::Router;
use krishiv_platform_api::internal::InternalAuth;
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, Metrics, RouteTable, VERSION};
use krishiv_platform_computes::statement_api::StatementEngine;
use krishiv_platform_mcp::internal::{STATEMENTS, run_statement};
use krishiv_platform_mcp::proposals::{PROPOSALS, run_propose};
use krishiv_platform_mcp::reads::{McpReads, READS, run_read};
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::SystemClock;

use super::ServeError;
use crate::mcp_proposals::StoreProposals;
use crate::mcp_statements;

/// The program-internal socket's mode: `platformd`'s user and group only.
pub(super) const PROGRAMS_SOCKET_MODE: u32 = 0o660;

/// The program-internal router: the MCP statement, read and proposal routes over the store, their callers proven by `auth`:
/// on the socket by their peer's user id, of which only this process's own is a program (`Platformd`, role
/// `platform-mcp`); on the TLS listener by their client certificate.
pub(super) fn programs_router(
    store: &Store,
    engine: Arc<dyn StatementEngine>,
    reads: Arc<dyn McpReads>,
    metrics: Arc<Metrics>,
    auth: Arc<dyn InternalAuth>,
) -> Result<Router, ServeError> {
    let table = RouteTable::new(vec![&VERSION, &STATEMENTS, &READS, &PROPOSALS])
        .map_err(ServeError::Table)?;
    Ok(ApiRouter::internal(table, Listener::ProgramInternal, auth)?
        .mount(&STATEMENTS, run_statement)?
        .mount(&READS, run_read)?
        .mount(&PROPOSALS, run_propose)?
        .finish(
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
