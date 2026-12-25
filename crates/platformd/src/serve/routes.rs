// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The module routes the public router mounts.

use krishiv_platform_api::limits::{Limits, RequestLimits, mount_limits};
use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_store::Store;

use super::ServeError;
use crate::mounts;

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
    entries.extend(krishiv_platform_identity::passkey_routes::entries());
    entries.extend(krishiv_platform_identity::recovery_routes::entries());
    entries.extend(krishiv_platform_identity::totp_routes::entries());
    entries.extend(krishiv_platform_identity::compute_token::entries());
    entries.extend(krishiv_platform_identity::statement_token::entries());
    entries
}
