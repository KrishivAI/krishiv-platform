// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A workspace's usage, the organization's cost tag keys and the budgets.

use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::usage::{Usage, mount_usage};
use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_cost::budgets::Budgets;
use krishiv_platform_cost::watch::Sizes;
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::SystemClock;

use crate::mounts::PublicState;
use crate::serve::ServeError;
use crate::serve::sizes::{size_cores, size_rates};

/// The cost tag keys' and budgets' entries; the usage route's is the frame's.
pub(in crate::serve) fn entries() -> Vec<&'static RouteEntry> {
    krishiv_platform_cost::entries().into_iter().collect()
}

/// Mounts usage and budgets, with the cores, rates and currency of `sizes`.
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
    store: &Store,
    sizes: &SizeList,
) -> Result<ApiRouter<PublicState>, ServeError> {
    // The workspace's usage (BI-T14): every query for a workspace admin, else the caller's own; the role check
    // answers the admin question.
    let usage = Usage::new(
        store.clone(),
        Arc::new(SystemClock),
        Arc::new(RoleCheck::new(store.clone())),
    )
    .rates(size_rates(sizes))
    .currency(sizes.currency());
    let router = mount_usage(router, &usage)?;
    // The organization's declared cost tag keys and the workspaces' budgets; the role check says who is an admin.
    let budgets = Budgets::new(
        store.clone(),
        Arc::new(SystemClock),
        Arc::new(RoleCheck::new(store.clone())),
        Sizes {
            cores: size_cores(sizes),
            rates: size_rates(sizes),
        },
    )
    .currency(sizes.currency());
    let router = krishiv_platform_cost::mount(router, &budgets)?;
    Ok(router)
}
