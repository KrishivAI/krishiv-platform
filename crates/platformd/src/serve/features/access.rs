// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Access (roles and grants) and the workspace lifecycle of this edition.

use std::sync::Arc;

use krishiv_platform_api::access::AccessCheck;
use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_store::Store;

use crate::access_mount::access_routes;
use crate::ext::Extensions;
use crate::mounts::PublicState;
use crate::serve::ServeError;

/// The access routes' entries, then the workspace lifecycle's, which is `ext`'s.
pub(in crate::serve) fn entries(ext: &Extensions) -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(krishiv_platform_access::entries());
    entries.extend(ext.tenancy.entries());
    entries
}

/// Mounts the access routes and the workspace lifecycle's.
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
    store: &Store,
    access: Arc<dyn AccessCheck>,
    ext: &Extensions,
) -> Result<ApiRouter<PublicState>, ServeError> {
    let router = access_routes(router, store, access)?;
    Ok(ext.tenancy.mount(router, store)?)
}
