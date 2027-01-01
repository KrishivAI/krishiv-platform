// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The agent as it ships, over its socket or its TLS port: both programs are the built ones, and the user code is `sh` and `python3`.
//!
//! Not tested here, as it takes root or a container: a sandbox with a user of its own, and the limits of a cgroup.
//! The backends' conformance suite holds those.

#![expect(clippy::unwrap_used, clippy::panic, reason = "test code")]

mod channels;
mod confinement;
mod dial;
mod files;
mod lifecycle;
mod server;
mod support;
mod tls;
