// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The module routes the public router mounts.

use krishiv_platform_api::frame_entries;
use krishiv_platform_api::limits::{Limits, RequestLimits, mount_limits};
use krishiv_platform_api::system_health::system_health_entries;
use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_projects::routes::project_entries;
use krishiv_platform_records::alert_routes::alert_rule_entries;
use krishiv_platform_records::audit::{audit_entries, install_audit_entries};
use krishiv_platform_records::lineage_graph::lineage_entries;
use krishiv_platform_records::queries::query_entries;
use krishiv_platform_records::report_route::report_entries;
use krishiv_platform_records::rule_coverage::rule_coverage_entries;
use krishiv_platform_store::Store;

use super::ServeError;
use crate::backup::routes as backup_routes;
use crate::ext::Extensions;
use crate::{flag_routes, mounts, webhook_routes};

/// Sets the request points (PL3) when the admin turned them on, then mounts the frame's own routes. Call it before any
/// other mount, so every route has the points.
pub(super) fn frame_routes(
    router: ApiRouter<mounts::PublicState>,
    store: &Store,
    limits: RequestLimits,
) -> Result<ApiRouter<mounts::PublicState>, ServeError> {
    let router = if limits.enabled {
        router.limits(Limits::new(store.clone(), limits))
    } else {
        router
    };
    let router = router
        .mount_version()?
        .mount_audit_actions()?
        .mount_product_events()?;
    Ok(mount_limits(router)?)
}

/// Mounts the identity module's routes.
pub(super) fn identity_routes(
    router: ApiRouter<mounts::PublicState>,
) -> Result<ApiRouter<mounts::PublicState>, ServeError> {
    let router = krishiv_platform_identity::routes::mount(router)?;
    let router = krishiv_platform_identity::own::mount(router)?;
    let router = krishiv_platform_identity::oidc_provider_routes::mount(router)?;
    let router = krishiv_platform_identity::org_setting_routes::mount(router)?;
    let router = krishiv_platform_identity::service_principal_routes::mount(router)?;
    let router = krishiv_platform_identity::agent_routes::mount(router)?;
    let router = krishiv_platform_identity::agent_limits::mount(router)?;
    let router = krishiv_platform_identity::team_routes::mount(router)?;
    let router = krishiv_platform_identity::workspace_member_routes::mount(router)?;
    let router = krishiv_platform_identity::people_routes::mount(router)?;
    let router = krishiv_platform_identity::passkey_routes::mount(router)?;
    let router = krishiv_platform_identity::recovery_routes::mount(router)?;
    let router = krishiv_platform_identity::totp_routes::mount(router)?;
    let router = krishiv_platform_identity::compute_token::mount(router)?;
    let router = krishiv_platform_identity::statement_token::mount(router)?;
    Ok(router)
}

/// The identity module's entries in the public route list.
pub(super) fn identity_entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(krishiv_platform_identity::routes::entries());
    entries.extend(krishiv_platform_identity::own::entries());
    entries.extend(krishiv_platform_identity::oidc_provider_routes::entries());
    entries.extend(krishiv_platform_identity::org_setting_routes::entries());
    entries.extend(krishiv_platform_identity::service_principal_routes::entries());
    entries.extend(krishiv_platform_identity::agent_routes::entries());
    entries.extend(krishiv_platform_identity::agent_limits::entries());
    entries.extend(krishiv_platform_identity::team_routes::entries());
    entries.extend(krishiv_platform_identity::workspace_member_routes::entries());
    entries.extend(krishiv_platform_identity::people_routes::entries());
    entries.extend(krishiv_platform_identity::overview::entries());
    entries.extend(krishiv_platform_identity::passkey_routes::entries());
    entries.extend(krishiv_platform_identity::recovery_routes::entries());
    entries.extend(krishiv_platform_identity::totp_routes::entries());
    entries.extend(krishiv_platform_identity::compute_token::entries());
    entries.extend(krishiv_platform_identity::statement_token::entries());
    entries
}

/// The public listener's entries: the frame's and every mounted module's. [`start`](super::start) leaves out the volumes' files
/// when the install has no store for them ([`crate::volume_files`]).
#[must_use]
pub fn public_entries() -> Vec<&'static RouteEntry> {
    public_entries_with(&Extensions::open())
}

/// [`public_entries`] over `ext`: the workspace lifecycle is `ext`'s.
#[must_use]
pub fn public_entries_with(ext: &Extensions) -> Vec<&'static RouteEntry> {
    let mut entries = frame_entries();
    entries.extend(identity_entries());
    entries.extend(krishiv_platform_access::entries());
    entries.extend(ext.tenancy.entries());
    entries.extend(krishiv_platform_computes::statement_api::entries());
    entries.extend(krishiv_platform_computes::statement_api::load_entries());
    entries.extend(krishiv_platform_catalog::table_loads::route::entries());
    entries.extend(krishiv_platform_catalog::result_shares::route::entries());
    entries.extend(krishiv_platform_catalog::samples::route::entries());
    entries.extend(krishiv_platform_catalog::volumes::route::entries());
    entries.extend(krishiv_platform_catalog::api::entries());
    entries.extend(krishiv_platform_catalog::context::routes::entries());
    entries.extend(krishiv_platform_catalog::connections::routes::entries());
    entries.extend(krishiv_platform_catalog::storage::entries());
    entries.extend(krishiv_platform_catalog::proposals::routes::entries());
    entries.extend(krishiv_platform_computes::compute_api::entries());
    entries.extend(krishiv_platform_sandboxes::sandbox_api::entries());
    entries.extend(query_entries());
    entries.extend(lineage_entries());
    entries.extend(krishiv_platform_cost::entries());
    entries.extend(krishiv_platform_dashboards::routes::entries());
    entries.extend(krishiv_platform_dashboards::alert_api::entries());
    entries.extend(alert_rule_entries());
    entries.extend(rule_coverage_entries());
    entries.extend(audit_entries());
    entries.extend(report_entries());
    entries.extend(krishiv_platform_notebooks::routes::entries());
    entries.extend(webhook_routes::entries());
    entries.extend(flag_routes::entries());
    // Self-hosted only: the open edition's binary is the one that mounts them.
    entries.extend(system_health_entries());
    entries.extend(backup_routes::entries());
    entries.extend(krishiv_platform_jobs::entries());
    entries.extend(krishiv_platform_pipelines::entries());
    entries.extend(project_entries());
    entries.extend(install_audit_entries());
    entries
}
