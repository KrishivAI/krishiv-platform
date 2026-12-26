// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Saved queries, dashboards and their alerts.

use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_computes::statement_api::StatementApi;
use krishiv_platform_store::Store;

use crate::mounts::PublicState;
use crate::serve::ServeError;

/// The entries of the dashboards' and the alerts' routes.
pub(in crate::serve) fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(krishiv_platform_dashboards::routes::entries());
    entries.extend(krishiv_platform_dashboards::alert_api::entries());
    entries
}

/// Mounts the dashboards' and the alerts' routes; their runs start statements through `statements`.
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
    store: &Store,
    statements: Arc<StatementApi>,
) -> Result<ApiRouter<PublicState>, ServeError> {
    // Saved queries and dashboards: a caller's own, and every one of a workspace for its admin, by the role check.
    let dashboards = krishiv_platform_dashboards::routes::Dashboards::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Arc::clone(&statements) as _,
    );
    let router = krishiv_platform_dashboards::routes::mount(router, &dashboards)?;
    // The alerts' routes. Nothing evaluates a saved alert on its schedule yet: only `:evaluate` does.
    let router = krishiv_platform_dashboards::alert_routes::mount_alerts(
        router,
        &dashboards,
        statements as _,
    )?;
    Ok(router)
}
