// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog's browse and trash routes, table loads, samples and volumes.

use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_catalog::api::browse::{BrowseRoutes, mount_browse};
use krishiv_platform_catalog::api::trash_routes::mount_trash;
use krishiv_platform_catalog::samples::route::{Samples, mount_samples};
use krishiv_platform_store::Store;

use crate::mounts::PublicState;
use crate::serve::ServeError;

/// The entries of table loads, samples, volumes and the catalog's own routes.
pub(in crate::serve) fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(krishiv_platform_catalog::table_loads::route::entries());
    entries.extend(krishiv_platform_catalog::result_shares::route::entries());
    entries.extend(krishiv_platform_catalog::samples::route::entries());
    entries.extend(krishiv_platform_catalog::volumes::route::entries());
    entries.extend(krishiv_platform_catalog::api::entries());
    entries
}

/// Mounts the samples' routes.
pub(in crate::serve) fn mount_sample_routes(
    router: ApiRouter<PublicState>,
    samples: &Samples,
) -> Result<ApiRouter<PublicState>, ServeError> {
    Ok(mount_samples(router, samples)?)
}

/// Mounts the trash and the catalog's browse routes.
pub(in crate::serve) fn mount_pages(
    router: ApiRouter<PublicState>,
    store: &Store,
    browse: &BrowseRoutes,
) -> Result<ApiRouter<PublicState>, ServeError> {
    let router = mount_trash(router, &crate::trash::trash_routes(store.clone()))?;
    Ok(mount_browse(router, browse)?)
}
