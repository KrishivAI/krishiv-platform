// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The public route list, in order, and the frame's own routes. Each feature's lines are in [`super::features`].

use krishiv_platform_api::frame_entries;
use krishiv_platform_api::limits::{Limits, RequestLimits, mount_limits};
use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_store::Store;

use super::ServeError;
use super::features::{
    access, catalog, computes, connections, cost, dashboards, health, identity, jobs, notebooks,
    proposals, records, webhooks,
};
use crate::ext::Extensions;
use crate::mounts;

/// Sets the request points (PL3) when the admin turned them on, then mounts the frame's own routes. Call it before any
/// other mount, so every route has the points.
pub(super) fn frame_routes(
    router: ApiRouter<mounts::PublicState>,
    store: &Store,
    limits: RequestLimits,
    ext: &Extensions,
) -> Result<ApiRouter<mounts::PublicState>, ServeError> {
    let router = if limits.enabled {
        router.limits(Limits::new(store.clone(), limits))
    } else {
        router
    };
    let router = router
        .mount_version()?
        .mount_audit_actions_with(&ext.plugin_actions())?
        .mount_product_events_with(ext.plugin_events())?;
    Ok(mount_limits(router)?)
}

/// The public listener's entries: the frame's and every mounted module's. [`start`](super::start) leaves out the volumes' files
/// when the install has no store for them ([`crate::volume_files`]).
#[must_use]
pub fn public_entries() -> Vec<&'static RouteEntry> {
    public_entries_with(&Extensions::open())
}

/// [`public_entries`] over `ext`: the workspace lifecycle is `ext`'s, and its plug-ins' entries come last.
#[must_use]
pub fn public_entries_with(ext: &Extensions) -> Vec<&'static RouteEntry> {
    let mut entries = frame_entries();
    entries.extend(identity::entries());
    entries.extend(access::entries(ext));
    entries.extend(computes::statement_entries());
    entries.extend(catalog::entries());
    entries.extend(proposals::context_entries());
    entries.extend(connections::entries());
    entries.extend(proposals::proposal_entries());
    entries.extend(computes::compute_entries());
    entries.extend(records::history_entries());
    entries.extend(cost::entries());
    entries.extend(dashboards::entries());
    entries.extend(records::entries());
    entries.extend(notebooks::entries());
    entries.extend(webhooks::entries());
    entries.extend(health::entries());
    entries.extend(jobs::entries());
    entries.extend(krishiv_platform_git::routes::entries());
    entries.extend(krishiv_platform_records::audit::install_audit_entries());
    entries.extend(ext.plugin_entries());
    entries
}
