// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd`'s composition (phase-0 section 3): the route table of the whole platform, the frame's entries and
//! every module's, from which the router is mounted and both OpenAPI documents are generated. A module joins by
//! adding its `entries()` here. `init` and `config` are `platformd init`; `setup` is the single-binary form's
//! `krishiv setup`.

pub mod access_check;
mod access_mount;
mod act_as;
mod admin_trust;
pub mod agent_sessions;
pub mod backup;
mod capability_lists;
pub mod catalog_objects;
mod catalog_wiring;
mod compute_grants;
pub mod compute_internal;
pub mod compute_loop;
pub mod compute_specs;
mod computes_mount;
pub mod config;
pub mod connection_access;
pub mod connection_secrets;
pub mod doctor;
mod event_collectors;
pub mod flag_routes;
pub mod folder_purge;
mod git_mount;
mod grant_gate;
pub mod init;
pub mod install_authority;
mod job_container;
mod job_grants;
mod job_loops;
mod job_placement;
mod job_python;
mod job_volumes;
pub mod lineage_sight;
mod log_text;
pub mod managed;

mod mcp_mount;
pub mod mcp_proposals;
pub mod mcp_reads;
pub mod mcp_statements;
pub mod mcp_tokens;

mod cli;
pub mod ext;
mod gateway_token;
mod mail_sealer;
mod member_admin;
pub mod migrate;
mod mounts;
mod notebooks_mount;
pub mod object_store;
mod pipeline_checks;
mod pipeline_engine;
mod pipeline_plan;
mod pipeline_runs;
mod pipeline_sources;
mod pipeline_tables;
mod pipeline_watch;
mod pipelines_mount;
pub mod probe;
pub mod program_engine;
pub mod program_secret;
pub mod programs_tls;
pub mod purge_release;
mod result_shares;
pub mod root_key;
pub mod run_as;
pub mod s3_transport;
pub mod sandbox_caller;
pub mod sandbox_docker;
pub mod sandbox_loop;
mod sandbox_seams;
pub mod sandbox_wall;
mod sandboxes_mount;
mod seed_sealer;
pub mod serve;
mod session_grants;
pub mod settings_file;
pub mod setup;
mod signer_keys;
mod statement_access;
pub mod statement_exchange;
pub mod status;
pub mod storage_access;
pub mod system_health;
pub mod table_loads;
mod task_logs;
pub mod trash;
mod trash_gate;
pub mod upgrade_check;
mod view_lineage;
pub mod volume_access;
pub mod volume_files;
pub mod webhook_routes;
pub mod webhook_sender;

pub use cli::run;
pub use ext::Extensions;
pub use mounts::PublicState;

use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;

pub use job_placement::JobPlacement;
pub use job_volumes::JobVolumes;

use krishiv_platform_api::{RouteProblem, RouteTable, frame_entries};
use krishiv_platform_catalog::context::ContextItems;
use krishiv_platform_store::Store;

/// What the workspaces wrote about their tables, over the grants in `store`, as `serve` has it with no storage root
/// configured: tables with no metadata to read. For a test suite that mounts the routes on a frame of its own.
#[must_use]
pub fn context_items(store: Store) -> ContextItems {
    let holds = Arc::new(RoleCheck::new(store.clone()));
    let iceberg = mounts::iceberg_state(store, Arc::new(mounts::NoCommits));
    ContextItems::new(iceberg, holds)
}

/// Every entry of the platform: the frame's, then each module's in layer order.
#[must_use]
pub fn entries() -> Vec<&'static krishiv_platform_api::RouteEntry> {
    let mut entries = frame_entries();
    entries.extend(krishiv_platform_identity::entries());
    entries.extend(krishiv_platform_access::entries());
    entries.extend(krishiv_platform_computes::statement_api::entries());
    entries.extend(krishiv_platform_computes::statement_api::load_entries());
    entries.extend(krishiv_platform_catalog::table_loads::route::entries());
    entries.extend(krishiv_platform_catalog::result_shares::route::entries());
    entries.extend(krishiv_platform_computes::compute_api::entries());
    entries.extend(krishiv_platform_sandboxes::sandbox_api::entries());
    entries.extend(krishiv_platform_catalog::samples::route::entries());
    entries.extend(krishiv_platform_catalog::volumes::route::entries());
    entries.extend(krishiv_platform_catalog::api::entries());
    entries.extend(krishiv_platform_catalog::context::routes::entries());
    entries.extend(krishiv_platform_catalog::connections::routes::entries());
    entries.extend(krishiv_platform_catalog::storage::entries());
    entries.extend(krishiv_platform_catalog::proposals::routes::entries());
    entries.extend(krishiv_platform_catalog::api::secrets::entries());
    entries.extend(krishiv_platform_records::queries::query_entries());
    entries.extend(krishiv_platform_records::lineage_graph::lineage_entries());
    entries.extend(krishiv_platform_cost::entries());
    entries.push(&krishiv_platform_records::history::OBJECT_HISTORY);
    entries.extend(krishiv_platform_dashboards::routes::entries());
    entries.extend(krishiv_platform_dashboards::alert_api::entries());
    entries.extend(krishiv_platform_records::alert_routes::alert_rule_entries());
    entries.extend(krishiv_platform_records::rule_coverage::rule_coverage_entries());
    entries.extend(krishiv_platform_records::audit::audit_entries());
    entries.extend(krishiv_platform_records::report_route::report_entries());
    entries.extend(krishiv_platform_notebooks::routes::entries());
    entries.extend(krishiv_platform_notebooks::internal::entries());
    entries.extend(krishiv_platform_catalog::connections::external::entries());
    entries.extend(krishiv_platform_jobs::entries());
    entries.extend(krishiv_platform_pipelines::entries());
    entries.extend(krishiv_platform_projects::routes::project_entries());
    entries.extend(krishiv_platform_git::routes::entries());
    entries.extend(krishiv_platform_mcp::internal::entries());
    entries.push(&access_check::ACCESS_CHECK);
    entries.extend([&session_grants::RENEW_GRANT, &session_grants::CLOSE_GRANT]);
    entries.push(&gateway_token::GATEWAY_TOKEN);
    entries.extend(webhook_routes::entries());
    entries.extend(flag_routes::entries());
    // Self-hosted only: not in the frame's entries, so only `platformd` serves it.
    entries.extend(krishiv_platform_api::system_health::system_health_entries());
    entries.extend(krishiv_platform_records::audit::install_audit_entries());
    entries.extend(backup::routes::entries());
    entries
}

/// The entries this release serves: every entry of the internal listeners, and of the public listener only the
/// ones `serve` mounts ([`serve::public_entries`]). An entry of a later phase is in
/// [`entries`] but answers `404` until `serve` mounts it, so it is not published.
#[must_use]
pub fn served_entries() -> Vec<&'static krishiv_platform_api::RouteEntry> {
    served_entries_with(&Extensions::open())
}

/// [`served_entries`] over `ext`, the extensions the binary links.
#[must_use]
pub fn served_entries_with(ext: &Extensions) -> Vec<&'static krishiv_platform_api::RouteEntry> {
    let public = serve::public_entries_with(ext);
    entries()
        .into_iter()
        .filter(|e| {
            e.listener != krishiv_platform_api::Listener::Public
                || public.iter().any(|p| std::ptr::eq(*p, *e))
        })
        .collect()
}

/// The platform's route table as this release serves it ([`served_entries`]): what `openapi.json` documents.
///
/// # Errors
/// Every [`RouteProblem`] of the assembled entries ([`RouteTable::new`]).
pub fn route_table() -> Result<RouteTable, Vec<RouteProblem>> {
    route_table_with(&Extensions::open())
}

/// [`route_table`] over `ext`.
///
/// # Errors
/// As [`route_table`].
pub fn route_table_with(ext: &Extensions) -> Result<RouteTable, Vec<RouteProblem>> {
    RouteTable::new(served_entries_with(ext))
}

#[cfg(test)]
mod tests;
