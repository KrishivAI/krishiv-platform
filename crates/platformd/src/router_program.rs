// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The program-internal socket's routes: the MCP statement route, and for `krishiv-router` (when the install names
//! one) the address table's stream and the `:wake` call. A caller is proven by its socket peer's user id:
//! `platformd`'s own is the program `Platformd` (role `platform-mcp`), and [`ROUTER_UID`]'s is the program `Router`.
//!
//! The socket's mode is `0660`, so the router's user must be in `platformd`'s group.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::FromRef;
use krishiv_platform_api::internal::{PeerPrograms, Program};
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, Metrics, RouteTable, VERSION};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::router_stream::{ROUTER_TABLE, Relay, router_table};
use krishiv_platform_computes::start::Outside;
use krishiv_platform_computes::wake_route::{self, WakeAccess, WakeApi};
use krishiv_platform_mcp::internal::{MCP_ROLE, STATEMENTS, StatementBackends, run_statement};
use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_types::ApiError;
use uuid::Uuid;

use crate::computes_mount::{failure, read_operations};
use crate::mcp_statements;
use crate::serve::{ServeError, step};

/// The variable holding the user id `krishiv-router` runs as.
pub const ROUTER_UID: &str = "KRISHIV_PROGRAMS_ROUTER_UID";
/// The variable holding the install's router domain (without a leading dot): the table's names end in it.
pub const ROUTER_DOMAIN: &str = "KRISHIV_ROUTER_DOMAIN";

/// The install's router: who it is on the socket and the domain its table's names end in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouterProgram {
    /// The user id the router runs as.
    pub uid: u32,
    /// The router domain.
    pub domain: String,
}

impl RouterProgram {
    /// Reads [`ROUTER_UID`] and [`ROUTER_DOMAIN`] through `var`; neither set (or both empty): no router.
    /// `own_uid` is this process's, and `socket` whether there is a program socket.
    ///
    /// # Errors
    /// [`ServeError::Config`]: only one of the two set, a user id that is not a number or is `platformd`'s own, or
    /// a router without a program socket.
    pub fn from_vars(
        var: impl Fn(&str) -> Option<String>,
        own_uid: u32,
        socket: bool,
    ) -> Result<Option<Self>, ServeError> {
        let read = |name: &str| var(name).filter(|v| !v.is_empty());
        let (uid, domain) = match (read(ROUTER_UID), read(ROUTER_DOMAIN)) {
            (None, None) => return Ok(None),
            (Some(uid), Some(domain)) => (uid, domain),
            _ => {
                return Err(ServeError::Config(format!(
                    "{ROUTER_UID} and {ROUTER_DOMAIN} are set together or not at all"
                )));
            }
        };
        let uid: u32 = uid.parse().map_err(|e| {
            ServeError::Config(format!("{ROUTER_UID}: `{uid}` is not a user id: {e}"))
        })?;
        if uid == own_uid {
            return Err(ServeError::Config(format!(
                "{ROUTER_UID}: {uid} is platformd's own user; the router runs as another"
            )));
        }
        if !socket {
            return Err(ServeError::Config(format!(
                "{ROUTER_UID} is set but {} is not: the router connects to that socket",
                crate::serve::LISTEN_PROGRAMS
            )));
        }
        Ok(Some(Self { uid, domain }))
    }
}

/// The wake route's outside causes: an open install has none but whether the organization is the operations one
/// (as [`crate::computes_mount`]).
#[derive(Debug)]
struct Wakes(Store);

impl WakeAccess for Wakes {
    fn outside<'a>(&'a self, compute: &'a ComputeKey) -> BoxFuture<'a, Result<Outside, ApiError>> {
        Box::pin(async move {
            let operations = read_operations(&self.0, compute.org_id)
                .await
                .map_err(|e| failure(&e))?;
            Ok(Outside {
                plan: false,
                spending_cap: false,
                quota: false,
                org_certificate_issued: true,
                in_operations_workspace: operations,
            })
        })
    }
}

#[derive(Clone)]
struct RouterState {
    statements: StatementBackends,
    relay: Arc<Relay>,
    wake: WakeApi,
}

impl FromRef<RouterState> for StatementBackends {
    fn from_ref(state: &RouterState) -> Self {
        state.statements.clone()
    }
}

impl FromRef<RouterState> for Arc<Relay> {
    fn from_ref(state: &RouterState) -> Self {
        Self::clone(&state.relay)
    }
}

impl FromRef<RouterState> for WakeApi {
    fn from_ref(state: &RouterState) -> Self {
        state.wake.clone()
    }
}

/// The socket's router, and the table stream to close at shutdown when there is a router.
pub(crate) async fn programs_router(
    store: &Store,
    metrics: Arc<Metrics>,
    router: Option<&RouterProgram>,
    admission: Admission,
) -> Result<(Router, Option<Arc<Relay>>), ServeError> {
    // The install's organization names the install; before `platformd init` there is none, and no token row exists
    // either, so every statement is refused at the token check. Read once: a `serve` started before `init` keeps
    // the nil id until a restart. No check of this socket's routes reads it (each object is `CheckedByHandler` or
    // `Itself`); read it per request once a route here does.
    let install_id = step("the install identity read", store.install_identity())
        .await?
        .map_or(Uuid::nil(), |identity| identity.org_id);
    let own_uid = rustix::process::geteuid().as_raw();
    let mut by_uid = BTreeMap::from([(own_uid, (Program::Platformd, MCP_ROLE.to_owned()))]);
    if let Some(router) = router {
        by_uid.insert(router.uid, (Program::Router, String::new()));
    }
    let peers = Arc::new(PeerPrograms::new(install_id, by_uid));
    let frame = FrameConfig {
        metrics: Arc::clone(&metrics),
        ..FrameConfig::default()
    };
    let mut entries = vec![&VERSION, &STATEMENTS];
    if router.is_some() {
        entries.push(&ROUTER_TABLE);
        entries.extend(wake_route::entries());
    }
    let table = RouteTable::new(entries).map_err(ServeError::Table)?;
    let Some(program) = router else {
        let router = ApiRouter::internal(table, Listener::ProgramInternal, peers)?
            .mount(&STATEMENTS, run_statement)?
            .finish(mcp_statements::backends(store), frame)?;
        return Ok((router, None));
    };
    let relay = Arc::new(Relay::start(store.clone(), &program.domain).await?);
    let state = RouterState {
        statements: mcp_statements::backends(store),
        relay: Arc::clone(&relay),
        wake: WakeApi::new(
            store.clone(),
            Arc::new(Wakes(store.clone())),
            admission,
            metrics,
        ),
    };
    let router = ApiRouter::internal(table, Listener::ProgramInternal, peers)?
        .mount(&STATEMENTS, run_statement)?
        .mount(&ROUTER_TABLE, router_table)?;
    let router = wake_route::mount(router)?.finish(state, frame)?;
    Ok((router, Some(relay)))
}

#[cfg(test)]
mod tests {
    //! What the two variables say.

    use super::{ROUTER_DOMAIN, ROUTER_UID, RouterProgram};

    fn read(uid: &str, domain: &str, socket: bool) -> Result<Option<RouterProgram>, String> {
        let var = |name: &str| match name {
            ROUTER_UID => Some(uid.to_owned()),
            ROUTER_DOMAIN => Some(domain.to_owned()),
            _ => None,
        };
        RouterProgram::from_vars(var, 1000, socket).map_err(|e| e.to_string())
    }

    #[test]
    fn a_router_needs_its_user_its_domain_and_the_socket() {
        assert_eq!(read("", "", false), Ok(None));
        assert_eq!(
            read("1001", "krishiv.test", true),
            Ok(Some(RouterProgram {
                uid: 1001,
                domain: "krishiv.test".to_owned(),
            }))
        );
        for (uid, domain, socket, said) in [
            ("1001", "", true, "set together"),
            ("", "krishiv.test", true, "set together"),
            ("router", "krishiv.test", true, "is not a user id"),
            ("1000", "krishiv.test", true, "platformd's own user"),
            (
                "1001",
                "krishiv.test",
                false,
                "KRISHIV_LISTEN_PROGRAMS is not",
            ),
        ] {
            let refused = read(uid, domain, socket);
            assert!(
                refused.as_ref().is_err_and(|e| e.contains(said)),
                "{uid} {domain} {socket}: {refused:?}"
            );
        }
    }
}
