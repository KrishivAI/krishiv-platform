// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Branches, context items and the proposals of agents.

use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_catalog::api::branch_routes::mount_branches;
use krishiv_platform_catalog::context::ContextItems;
use krishiv_platform_catalog::context::routes::mount_context;
use krishiv_platform_catalog::iceberg::routes::IcebergState;
use krishiv_platform_catalog::proposals::routes::{Proposals, mount_proposals};
use krishiv_platform_store::Store;

use crate::mounts::PublicState;
use crate::serve::ServeError;

/// The context items' entries.
pub(in crate::serve) fn context_entries() -> Vec<&'static RouteEntry> {
    krishiv_platform_catalog::context::routes::entries()
        .into_iter()
        .collect()
}

/// The proposals' entries.
pub(in crate::serve) fn proposal_entries() -> Vec<&'static RouteEntry> {
    krishiv_platform_catalog::proposals::routes::entries()
        .into_iter()
        .collect()
}

/// Mounts the branches', the context items' and the proposals' routes; the MCP tools read the same context items.
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
    store: &Store,
    iceberg_state: &IcebergState,
) -> Result<(ApiRouter<PublicState>, ContextItems), ServeError> {
    let router = mount_branches(router, &crate::trash::branch_routes(store.clone()))?;
    // What the workspace wrote about its tables: the routes, and the MCP tools that read the same items.
    let context = ContextItems::new(
        iceberg_state.clone(),
        Arc::new(RoleCheck::new(store.clone())),
    );
    let router = mount_context(router, &context)?;
    // The inbox of what agents proposed.
    let proposals = Proposals::new(store.clone(), Arc::new(RoleCheck::new(store.clone())));
    Ok((mount_proposals(router, &proposals)?, context))
}
