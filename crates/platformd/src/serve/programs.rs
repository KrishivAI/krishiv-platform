// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The program-internal routes.

use std::sync::Arc;

use axum::Router;
use krishiv_platform_api::internal::{PeerPrograms, Program};
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, Metrics, RouteTable, VERSION};
use krishiv_platform_computes::statement_api::StatementEngine;
use krishiv_platform_mcp::internal::{MCP_ROLE, STATEMENTS, run_statement};
use krishiv_platform_mcp::proposals::{PROPOSALS, run_propose};
use krishiv_platform_mcp::reads::{McpReads, READS, run_read};
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::SystemClock;
use uuid::Uuid;

use super::{ServeError, step};
use crate::mcp_proposals::StoreProposals;
use crate::mcp_statements;

/// The program-internal socket's mode: `platformd`'s user and group only.
pub(super) const PROGRAMS_SOCKET_MODE: u32 = 0o660;

/// The program-internal router: the MCP statement and read routes over the store, their callers proven by their socket peer's
/// user id, of which only this process's own is a program (`Platformd`, role `platform-mcp`).
pub(super) async fn programs_router(
    store: &Store,
    engine: Arc<dyn StatementEngine>,
    reads: Arc<dyn McpReads>,
    metrics: Arc<Metrics>,
) -> Result<Router, ServeError> {
    // The install's organization names the install; before `platformd init` there is none, and no token row exists
    // either, so every statement is refused at the token check. Read once: a `serve` started before `init` keeps
    // the nil id until a restart. No check of this socket's routes reads it (the object of both is
    // `CheckedByHandler`); read it per request once a route here does.
    let install_id = step("the install identity read", store.install_identity())
        .await?
        .map_or(Uuid::nil(), |identity| identity.org_id);
    let own_uid = rustix::process::geteuid().as_raw();
    let peers = PeerPrograms::new(
        install_id,
        [(own_uid, (Program::Platformd, MCP_ROLE.to_owned()))].into(),
    );
    let table = RouteTable::new(vec![&VERSION, &STATEMENTS, &READS, &PROPOSALS])
        .map_err(ServeError::Table)?;
    Ok(
        ApiRouter::internal(table, Listener::ProgramInternal, Arc::new(peers))?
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
            )?,
    )
}
