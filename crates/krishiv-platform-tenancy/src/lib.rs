// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Krishiv Data Platform tenancy module (`tenancy.md` sections 5 to 7; TN1-1): the handlers of the workspace
//! lifecycle (create as an organization operation, list, get, rename, delete with a grace period, `:restore`,
//! `:retry`), the runner of `workspace.create` ([`runner`]), the organization ([`org`]) and a workspace's
//! settings ([`settings`]). The route entries and wire shapes stay in `krishiv-platform-identity::tenancy`
//! (SH1-1); `platformd` mounts these handlers on those entries with [`mount`].

mod common;
pub mod label;
pub mod names;
pub mod org;
pub mod purge;
mod quotas;
pub mod runner;
pub mod sandbox_settings;
pub mod settings;
mod workspace_quotas;
pub mod workspaces;

use std::sync::Arc;

use axum::extract::FromRef;
use krishiv_platform_api::catalog_names::CatalogNames;
use krishiv_platform_api::{ApiRouter, MountError, RouteEntry};
use krishiv_platform_identity::tenancy::{
    ORG, ORG_QUOTAS, ORG_QUOTAS_PUT, ORG_UPDATE, SETTING, SETTING_PUT, WORKSPACE, WORKSPACE_CREATE,
    WORKSPACE_DELETE, WORKSPACE_QUOTA_PUT, WORKSPACE_QUOTAS, WORKSPACE_RESTORE, WORKSPACE_RETRY,
    WORKSPACE_UPDATE, WORKSPACES,
};
use krishiv_platform_store::Store;

/// The fifteen entries [`mount`] mounts, for a router's table that holds only mounted modules' entries
/// (`platformd serve`: [`krishiv_platform_api::ApiRouter::finish`] refuses an unmounted one).
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &ORG,
        &ORG_UPDATE,
        &ORG_QUOTAS,
        &ORG_QUOTAS_PUT,
        &WORKSPACES,
        &WORKSPACE_CREATE,
        &WORKSPACE,
        &WORKSPACE_UPDATE,
        &WORKSPACE_DELETE,
        &WORKSPACE_RESTORE,
        &WORKSPACE_RETRY,
        &SETTING,
        &SETTING_PUT,
        &WORKSPACE_QUOTAS,
        &WORKSPACE_QUOTA_PUT,
    ]
}

/// Mounts the fifteen tenancy entries (the organization, its quotas, the seven workspace ones, the setting's two,
/// the workspace quotas' two) on `router`.
/// `catalog` is what the workspace routes ask about a workspace's name (`tenancy.md` section 3 rule 6).
///
/// # Errors
/// [`MountError`] when an entry is not in the router's table or is mounted already.
pub fn mount<S>(
    router: ApiRouter<S>,
    catalog: &Arc<dyn CatalogNames>,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    Store: FromRef<S>,
{
    workspaces::mount(router, catalog)
        .and_then(org::mount)
        .and_then(quotas::mount)
        .and_then(settings::mount)
        .and_then(workspace_quotas::mount)
}

/// [`mount`] for a build that allows one workspace: a create or restore that would make a second live one is refused.
///
/// # Errors
/// As [`mount`].
pub fn mount_single<S>(
    router: ApiRouter<S>,
    catalog: &Arc<dyn CatalogNames>,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    Store: FromRef<S>,
{
    workspaces::mount_single(router, catalog)
        .and_then(org::mount)
        .and_then(quotas::mount)
        .and_then(settings::mount)
        .and_then(workspace_quotas::mount)
}
