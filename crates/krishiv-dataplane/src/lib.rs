// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The data plane: the program that moves content between people and a workspace's storage beside the control plane.
//!
//! Its first role is the notebook relay (`krishiv-platform-kernel-relay`). The program listens on plain TCP behind the
//! machine's TLS terminator, loads the keys of the notebook tickets from `platformd` over its program socket, and bounds
//! what one client can hold: a connection, an unfinished request head, a slow upload, an answer it does not read.
//! It keeps no state, has no database and decides no right by itself.
//!
//! [`server::Dataplane`] is the program on any [`krishiv_platform_kernel_relay::NotebookFiles`]; the binary passes
//! [`files::PlatformdFiles`], which reads a notebook's current version and nothing else yet.

pub mod config;
pub mod files;
mod keys;
mod listener;
mod ops;
mod send_limit;
pub mod server;
