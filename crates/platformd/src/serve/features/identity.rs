// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Sign-in and the people, teams, service principals and agents of an organization. The sign-in state itself is made
//! by [`auth_api`](super::super::parts::auth_api).

use krishiv_platform_api::{ApiRouter, RouteEntry};

use crate::mounts;
use crate::serve::ServeError;

/// Mounts the identity module's routes.
pub(in crate::serve) fn mount(
    router: ApiRouter<mounts::PublicState>,
) -> Result<ApiRouter<mounts::PublicState>, ServeError> {
    let router = krishiv_platform_identity::routes::mount(router)?;
    let router = krishiv_platform_identity::own::mount(router)?;
    let router = krishiv_platform_identity::oidc_provider_routes::mount(router)?;
    let router = krishiv_platform_identity::org_mail_routes::mount(router)?;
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
pub(in crate::serve) fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(krishiv_platform_identity::routes::entries());
    entries.extend(krishiv_platform_identity::own::entries());
    entries.extend(krishiv_platform_identity::oidc_provider_routes::entries());
    entries.extend(krishiv_platform_identity::org_mail_routes::entries());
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
