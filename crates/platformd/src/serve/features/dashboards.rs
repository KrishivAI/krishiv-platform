// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Saved queries, dashboards and their alerts.

use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_computes::statement_api::StatementApi;
use krishiv_platform_dashboards::evaluator::{AlertEvaluator, EvaluationSweep};
use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::Work;
use krishiv_platform_telemetry::metrics::Metrics;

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
    let router = krishiv_platform_dashboards::alert_routes::mount_alerts(
        router,
        &dashboards,
        statements as _,
    )?;
    Ok(router)
}

/// The housekeeping of the alerts: their evaluations on schedule, started through `statements` as the alert's run-as
/// principal, and the removal of old evaluations.
pub(in crate::serve) fn alert_work(
    store: &Store,
    statements: &Arc<StatementApi>,
    metrics: &Arc<Metrics>,
) -> Vec<Arc<dyn Work>> {
    let evaluator = AlertEvaluator::new(
        store.clone(),
        crate::run_as::run_as(),
        Arc::clone(statements) as _,
        Arc::clone(metrics),
    );
    vec![
        Arc::new(evaluator),
        Arc::new(EvaluationSweep::new(store.clone())),
    ]
}
