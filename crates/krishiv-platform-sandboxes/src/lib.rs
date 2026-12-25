// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sandbox manager module (layer 3).
//!
//! It owns a sandbox's lifetime: a row before anything on a backend, a lease its caller keeps, and an end that is
//! recorded. `manager` is the service and its loop. It decides with the parts that have no store: the state machine
//! (`state`), what is due on a sandbox at a moment (`due`), what it reaches (`network`) and the credential of its
//! control channel (`credential`). `agent_tls` is the key by which it knows an agent over the network, and `agents` the channel itself. `store` has
//! every statement the manager runs, `seams` what other modules give it, and `backend` the backends as one type.
//! `identity` makes the files that give a sandbox's code its rights. `sandbox_api` is the public API, which reads
//! sandboxes and stops them.

pub mod agent_tls;
pub mod agents;
pub mod backend;
mod cause;
pub mod credential;
pub mod due;
pub mod events;
pub mod identity;
pub mod manager;
pub mod network;
pub mod row;
pub mod sandbox_api;
pub mod seams;
pub mod state;
pub mod store;
