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
//! - [`state_dir`]: the program's way to the wanted state, two files in a directory.
//!
//! **Who is calling** is told by the network, not by a secret: a listener is bound to the proxy's address on one
//! sandbox's own network, and takes a connection only from an address of that network. This holds where every sandbox
//! has a network of its own. Where sandboxes share one, they need a credential each, which this crate does not have.

pub mod proxy;
pub mod rules;
pub mod state_dir;
pub mod wanted;

mod connection;

/// The port HTTP requests and `CONNECT` are taken on.
pub const PROXY_PORT: u16 = 3128;
