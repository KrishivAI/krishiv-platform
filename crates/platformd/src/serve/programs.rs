// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The router of the program-internal listeners: the unix socket and the TLS listener. With a router domain
//! ([`super::ROUTER_DOMAIN`]) they also serve `krishiv-router`'s table stream, its wake call and the routes it reports
//! refusals and usage to.

use std::sync::{Arc, OnceLock};

use axum::Router;
use axum::extract::FromRef;
use krishiv_platform_api::internal::{CertPrograms, InternalAuth, PeerPrograms, Program};
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, Metrics, RouteTable, VERSION};
use krishiv_platform_catalog::connections::external::{self, External};
use krishiv_platform_computes::router_records::{self, RouterRecords};
use krishiv_platform_computes::router_stream::{ROUTER_TABLE, Relay, router_table};
use krishiv_platform_computes::statement_api::StatementEngine;
use krishiv_platform_computes::wake_route::{self, WakeApi};
use krishiv_platform_mcp::activity::{ACTIVITY, write_activity};
use krishiv_platform_mcp::internal::{MCP_ROLE, STATEMENTS, StatementBackends, run_statement};
use krishiv_platform_mcp::proposals::{PROPOSALS, run_propose};
use krishiv_platform_mcp::reads::{McpReads, READS, run_read};
use krishiv_platform_notebooks::{Notebooks, internal as notebook_routes};
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::SystemClock;
use uuid::Uuid;

use super::{AUTHORITY_DIR, LISTEN_PROGRAMS_TLS, ServeConfig, ServeError};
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
    /// Where the router's reports are written.
    pub records: RouterRecords,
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

impl FromRef<WithRouter> for RouterRecords {
    fn from_ref(state: &WithRouter) -> Self {
        state.routes.records.clone()
    }
}

/// The program-internal router: the MCP statement, read, proposal and activity routes, the notebook relay's
/// and the tasks of connections over the store and, with `router`, `krishiv-router`'s routes. Callers are proven by `auth`: on the socket by their peer's user id (this
/// process's own as `Platformd`, role `platform-mcp`; [`super::PROGRAMS_ROUTER_UID`]'s as `Router`), on the TLS
/// listener by their client certificate.
///
/// `activity`: mount [`ACTIVITY`]. Only the socket's router does: the route asks for no live token, so a certificate
/// alone must not reach it. Its callers are the dataplane and `platformd`, so the frame refuses a `Router` peer.
#[expect(
    clippy::too_many_arguments,
    reason = "the parts one program router is made of; `routers` builds three with different `auth`"
)]
fn programs_router(
    store: &Store,
    engine: Arc<dyn StatementEngine>,
    reads: Arc<dyn McpReads>,
    metrics: Arc<Metrics>,
    auth: Arc<dyn InternalAuth>,
    router: Option<&RouterRoutes>,
    activity: bool,
    notebooks: &Notebooks,
    connections: &External,
) -> Result<Router, ServeError> {
    let mut entries = vec![&VERSION, &STATEMENTS, &READS, &PROPOSALS];
    if activity {
        entries.push(&ACTIVITY);
    }
    entries.extend(notebook_routes::entries());
    entries.extend(external::entries());
    if router.is_some() {
        entries.push(&ROUTER_TABLE);
        entries.extend(wake_route::entries());
        entries.extend(router_records::entries());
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
        let mut api = ApiRouter::internal(table, Listener::ProgramInternal, auth)?
            .mount(&STATEMENTS, run_statement)?
            .mount(&READS, run_read)?
            .mount(&PROPOSALS, run_propose)?;
        api = external::mount(notebook_routes::mount(api, notebooks)?, connections)?;
        if activity {
            api = api.mount(&ACTIVITY, write_activity)?;
        }
        return Ok(api.finish(backends, frame)?);
    };
    let mut api = ApiRouter::internal(table, Listener::ProgramInternal, auth)?
        .mount(&STATEMENTS, run_statement)?
        .mount(&READS, run_read)?
        .mount(&PROPOSALS, run_propose)?
        .mount(&ROUTER_TABLE, router_table)?;
    api = external::mount(notebook_routes::mount(api, notebooks)?, connections)?;
    if activity {
        api = api.mount(&ACTIVITY, write_activity)?;
    }
    Ok(router_records::mount(wake_route::mount(api)?)?.finish(
        WithRouter {
            backends,
            routes: routes.clone(),
        },
        frame,
    )?)
}

/// The program routes of each listener that serves them.
pub(super) struct Routers {
    /// The program-internal socket's.
    pub socket: Router,
    /// The public listener's MCP calls, made in process as `platformd`.
    pub public: Router,
    /// The TCP listener's, for programs that present a certificate.
    pub tls: Option<Router>,
}

/// Builds [`Routers`].
///
/// A function of its own, never inlined, so what it builds them with stays off the stack frame of
/// the start future: a debug build's test threads have 2 MiB of stack.
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "the parts of a start that the program routers take; split out for stack size"
)]
pub(super) fn routers(
    config: &ServeConfig,
    store: &Store,
    engine: &Arc<dyn StatementEngine>,
    reads: Arc<dyn McpReads>,
    metrics: &Arc<Metrics>,
    install_id: Uuid,
    tls_install: Option<Arc<OnceLock<Uuid>>>,
    router: Option<&RouterRoutes>,
    notebooks: &Notebooks,
    connections: &External,
) -> Result<Routers, ServeError> {
    let build = |auth: Arc<dyn InternalAuth>, router, activity| {
        programs_router(
            store,
            Arc::clone(engine),
            Arc::clone(&reads),
            Arc::clone(metrics),
            auth,
            router,
            activity,
            notebooks,
            connections,
        )
    };
    let own_uid = rustix::process::geteuid().as_raw();
    let platformd_peer = (own_uid, (Program::Platformd, MCP_ROLE.to_owned()));
    let public = build(
        Arc::new(PeerPrograms::new(
            install_id,
            [platformd_peer.clone()].into(),
        )),
        None,
        true,
    )?;
    let mut socket_peers = vec![platformd_peer];
    if let Some(uid) = config.router.as_ref().and_then(|r| r.socket_uid) {
        socket_peers.push((uid, (Program::Router, "default".to_owned())));
    }
    let socket = build(
        Arc::new(PeerPrograms::new(
            install_id,
            socket_peers.into_iter().collect(),
        )),
        router,
        true,
    )?;
    let tls = match (&config.programs_tls, tls_install) {
        (Some(_), Some(install)) => {
            Some(build(Arc::new(CertPrograms::new(install)), router, false)?)
        }
        (Some(_), None) => {
            return Err(ServeError::Config(format!(
                "{LISTEN_PROGRAMS_TLS} is set but {AUTHORITY_DIR} is not"
            )));
        }
        (None, _) => None,
    };
    Ok(Routers {
        socket,
        public,
        tls,
    })
}
