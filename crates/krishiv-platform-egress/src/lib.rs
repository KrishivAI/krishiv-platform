// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The egress proxy of sandboxes, as a library and as the program `krishiv-egress-proxy`.
//!
//! A sandbox's network leads nowhere but to this proxy. It listens there on port [`PROXY_PORT`], for HTTP requests
//! and `CONNECT`, and on one fixed port per endpoint of the cell the sandbox may use.
//!
//! - [`wanted`]: what is attached, as platformd writes it: the sandboxes, their networks, policies and forwards.
//! - [`rules`]: whether a sandbox may reach a host, a port and the addresses the host's name gave.
//! - [`proxy`]: the listeners of every attached sandbox, opened and closed as the wanted state changes.
//! - [`program`]: the program itself.
//! - [`state_dir`]: the program's way to the wanted state, two files in a directory.
//!
//! **Who is calling** is told by the network, not by a secret: a listener is bound to the proxy's address on one
//! sandbox's own network, and takes a connection only from the address of that sandbox's container. This holds where
//! every sandbox has a network of its own, as with Docker. Where sandboxes share one, as on Kubernetes, they need a
//! credential each, which this crate does not have: there the program refuses to start.
//!
//! **Without current rules nothing is open**: not before the first wanted state, not from one written for an earlier
//! run of the program, and not when the state is missing, older than the last one or cannot be read.
//!
//! # For the backend that starts it
//!
//! - **The end of a sandbox.** An address can be given to another sandbox once its network is gone. So: write
//!   `wanted.json` without the sandbox, wait until `applied.json` names that version and this run, and only then remove
//!   the network. After a restart of the proxy the run is another one: write the state again for it first.
//! - **Kubernetes.** A backend for it must refuse this proxy until sandboxes have a credential there. The program's own
//!   refusal is the second line, not the first.

pub mod program;
pub mod proxy;
pub mod rules;
pub mod state_dir;
pub mod wanted;

mod connection;

/// The port HTTP requests and `CONNECT` are taken on.
pub const PROXY_PORT: u16 = 3128;

/// The most lookups that run at once for all sandboxes: the whole number of 256 of them, so that a few whose name
/// servers never answer do not stop the lookups of the others.
const LOOKUPS_OF_ALL: usize = 256 * connection::LOOKUPS;

/// The runtime for a [`proxy::Proxy`] with the system's resolver, which takes one of its blocking threads for a lookup.
/// A thread is made when it is needed, and ends some seconds after its last lookup.
///
/// # Errors
/// The system does not give the threads or the event queue.
pub fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(LOOKUPS_OF_ALL)
        .build()
}
