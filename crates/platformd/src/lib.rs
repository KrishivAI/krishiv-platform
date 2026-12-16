// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd`'s composition (phase-0 section 3): the route table of the whole platform, the frame's entries and
//! every module's, from which the router is mounted and both OpenAPI documents are generated. A module joins by
//! adding its `entries()` here. `init` and `config` are `platformd init`; `setup` is the single-binary form's
//! `krishiv setup`.

mod act_as;
pub mod compute_internal;
pub mod compute_loop;
pub mod compute_specs;
mod computes_mount;
pub mod config;
mod grant_gate;
pub mod init;
pub mod install_authority;
mod log_text;
pub mod managed;

pub mod mcp_statements;

pub mod migrate;
mod mounts;
pub mod object_store;
pub mod probe;
pub mod program_engine;
pub mod s3_transport;
pub mod serve;
pub mod setup;
mod statement_access;
pub mod status;
pub mod volume_access;
pub mod volume_files;

use krishiv_platform_api::{RouteProblem, RouteTable, frame_entries};

/// Every entry of the platform: the frame's, then each module's in layer order.
#[must_use]
pub fn entries() -> Vec<&'static krishiv_platform_api::RouteEntry> {
    let mut entries = frame_entries();
    entries.extend(krishiv_platform_identity::entries());
    entries.extend(krishiv_platform_access::entries());
    entries.extend(krishiv_platform_computes::statement_api::entries());
    entries.extend(krishiv_platform_computes::compute_api::entries());
    entries.extend(krishiv_platform_catalog::samples::route::entries());
    entries.extend(krishiv_platform_catalog::volumes::route::entries());
    entries.extend(krishiv_platform_records::queries::query_entries());
    entries.extend(krishiv_platform_mcp::internal::entries());
    entries
}

/// The platform's route table.
///
/// # Errors
/// Every [`RouteProblem`] of the assembled entries ([`RouteTable::new`]).
pub fn route_table() -> Result<RouteTable, Vec<RouteProblem>> {
    RouteTable::new(entries())
}
