// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The statement path's client of a member's engine (HQ1-1 slice 3): Spark Connect over gRPC to the member's
//! in-cell address with the member certificate.
//!
//! **Why Spark Connect for statements, not Flight SQL** (the agents' read-only queries, which keep no ids, are
//! [`flight`]): Spark Connect has `platformd` choose the session and operation ids, so a repeat resubmits the same operation and the engine
//! attaches it to the one it has (another text under the id is `INVALID_HANDLE.OPERATION_ALREADY_EXISTS`), or answers `INVALID_HANDLE.OPERATION_ABANDONED`
//! (the outcome is unknown). Spark Connect takes the client's ids (`ExecutePlanRequest.operation_id`, `ReattachExecute`, `ReleaseExecute`, `Interrupt` by
//! id); the engine's Flight SQL mints them server-side (krishiv-engine `crates/krishiv-flight-sql/src/statement.rs`).
//!
//! The messages ([`proto`]) are written by hand, the subset this client uses (no vendored protos, no generated
//! code); the calls ([`EngineClient`]) are tonic's `Grpc` with [`codec::ProstCodec`]. Layer 1: no store, no sqlx
//! (`xtask/layers.toml`). `krishiv-platform-computes` implements its `StatementEngine` over it.
//!
//! [`admin`] is the compute manager's client of the same member's admin service (`krishiv.admin.v1` on the admin
//! port): the readiness probe's `GetReadiness` and `GetVersion`, the idle stop's `ListQueries` and the agent
//! sweeper's `ListSessions` and `KillSession`.

pub mod admin;
pub mod client;
pub mod codec;
#[cfg(feature = "fake")]
pub mod fake;
pub mod flight;
pub mod load;
pub mod params;
pub mod proto;

pub use admin::{AdminClient, GroupConfig, Version};
pub use client::{
    ACT_AS_TOKEN, APPLIED, CERTIFICATE_NAME, CERTIFICATE_REFUSED, CLIENT_TYPE, CallError,
    EngineClient, EngineError, ErrorKept, Ids, NO_PATHS, OperationState, READ_ONLY, Release,
    SessionMode, TlsMaterial, is_query,
};
pub use params::{ParamType, ParamValue, Parameters, SqlProto, TypeProto, ValueProto};
