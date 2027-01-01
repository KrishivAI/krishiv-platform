// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Krishiv Data Platform's one client for an address taken from data: the OIDC discovery, key-set and token addresses,
//! webhooks, and the address of a mail server (`krishiv-platform-mail` speaks to it).
//!
//! [`address`] is the rule (only globally routable unicast, after unmapping; a named private host; the cell's
//! ranges refused); [`resolve`] parses a URL, resolves its name once and judges every address, so the connection
//! goes to the address that was checked; [`client`] sends one HTTP/1.1 request to that address (TLS with
//! aws-lc-rs and the webpki roots, no redirect followed unless asked, a deadline and a body limit); [`own`] reads the
//! addresses of the machine itself, for the callers that refuse them. `reqwest` anywhere else in the control plane is a `[forbidden]` line (`xtask/layers.toml`).

pub mod address;
pub mod client;
pub mod own;
pub mod resolve;
pub mod webhook;

pub use address::{
    Cidr, CidrError, Class, EGRESS_CELL_RANGES, EGRESS_PRIVATE_HOSTS, Egress, EgressConfigError,
    classify,
};
pub use client::{Client, Dial, DialFuture, Limits, Request, Response, TcpDial};
pub use resolve::{Checked, OutboundError, Resolve, ResolveFuture, Rules, SystemResolver};
