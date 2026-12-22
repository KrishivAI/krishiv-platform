// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The proposals of agents: what an agent filed for a person to accept. Their home is the `proposals` table.
//!
//! [`store`] reads and writes the rows in the caller's workspace transaction. [`operations`] lists the API operations
//! that take proposals.

pub mod apply;
pub mod events;
pub mod expiry;
pub mod operations;
pub mod propose;
pub mod routes;
pub mod store;
