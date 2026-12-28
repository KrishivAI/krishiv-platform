// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The mounts of a workspace's own pages.

use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::ApiRouter;
use krishiv_platform_api::health::{Health, mount_health};
use krishiv_platform_api::home::{Home, mount_home};
use krishiv_platform_api::onboarding::mount_onboarding;
use krishiv_platform_api::usage::{Usage, mount_usage};
use krishiv_platform_computes::health::ComputesHealth;
use krishiv_platform_computes::home::ComputesHome;
use krishiv_platform_computes::statement_api::StatementApi;
use krishiv_platform_cost::budgets::Budgets;
use krishiv_platform_cost::watch::Sizes;
use krishiv_platform_git::routes::mount_git;
use krishiv_platform_identity::compute_token::SignerSlot as TokenSignerSlot;
use krishiv_platform_notebooks::routes::mount_notebooks;
use krishiv_platform_records::alert_routes::{AlertRules, mount_alert_rules};
use krishiv_platform_records::audit::{AuditTrail, mount_audit, mount_install_audit};
use krishiv_platform_records::health::QueriesHealth;
use krishiv_platform_records::lineage_graph::mount_lineage;
use krishiv_platform_records::queries::{Queries, mount_queries};
use krishiv_platform_records::rule_coverage::{RuleCoverageReport, mount_rule_coverage};
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::SystemClock;

use super::ServeError;
use super::sizes::{size_cores, size_rates};
use crate::{git_mount, mounts, notebooks_mount};

/// Mounts a workspace's own pages: home, setup, health, queries, alert rules, audit, usage, budgets, dashboards,
/// alerts and notebooks.
pub(super) fn workspace_routes(
    router: ApiRouter<mounts::PublicState>,
    store: &Store,
    queries: &Queries,
    signer: &TokenSignerSlot,
    statements: Arc<StatementApi>,
) -> Result<ApiRouter<mounts::PublicState>, ServeError> {
    // The frame's `GET /api/v1/w/{ws}/home` (API1-6), with the compute manager's section.
    let home = Home::new(store.clone()).section(Arc::new(ComputesHome));
    let router = mount_onboarding(mount_home(router, &home)?, store)?;
    // The frame's `GET /api/v1/w/{ws}/health` (OP-1 piece 4): the compute manager's part, then records'.
    let health = Health::new(store.clone())
        .part(Arc::new(ComputesHealth))
        .part(Arc::new(QueriesHealth));
    let router = mount_health(router, &health)?;
    // The query history (J6-D, AU-T3).
    let router = mount_queries(router, queries)?;
    // The lineage graph and impact of a change (LI-1c), filtered to what the caller may see.
    let lineage = crate::lineage_sight::lineage_routes(store.clone());
    let router = mount_lineage(router, &lineage)?;
    // How many of its failures the diagnosis rules explained, by week (FD-2).
    let router = mount_rule_coverage(router, &RuleCoverageReport::new(store.clone()))?;
    // The workspace's alert rules (OP-1 piece 5); a rule's compute is shown to the callers who manage it.
    let alert_rules = AlertRules::new(
        store.clone(),
        Arc::new(mounts::AdminManaged::new(store.clone())),
    );
    let router = mount_alert_rules(router, &alert_rules)?;
    // The audit search (OP-1 3b): every record for an admin, else the caller's own; the role check answers which.
    let trail = AuditTrail::new(store.clone(), Arc::new(RoleCheck::new(store.clone())));
    let router = mount_audit(router, &trail)?;
    let router = mount_install_audit(router, &trail)?;
    // The workspace's usage (BI-T14): every query for a workspace admin, else the caller's own; the role check
    // answers the admin question.
    let usage = Usage::new(
        store.clone(),
        Arc::new(SystemClock),
        Arc::new(RoleCheck::new(store.clone())),
    )
    .rates(size_rates());
    let router = mount_usage(router, &usage)?;
    // The organization's declared cost tag keys and the workspaces' budgets; the role check says who is an admin.
    let budgets = Budgets::new(
        store.clone(),
        Arc::new(SystemClock),
        Arc::new(RoleCheck::new(store.clone())),
        Sizes {
            cores: size_cores(),
            rates: size_rates(),
        },
    );
    let router = krishiv_platform_cost::mount(router, &budgets)?;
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
    // The notebooks' sessions, presence and tickets; the tickets are signed with the slot's current key, which a
    // rotation replaces.
    let router = mount_notebooks(router, &notebooks_mount::notebooks(store, signer.clone()))?;
    // The Git copies, their operations and conflicts.
    let router = with_git(router, store)?;
    Ok(router)
}

/// Mounts the Git routes in a frame of its own: `workspace_routes` is on the start path, whose stack is bounded.
#[inline(never)]
fn with_git(
    router: ApiRouter<mounts::PublicState>,
    store: &Store,
) -> Result<ApiRouter<mounts::PublicState>, ServeError> {
    Ok(mount_git(router, &git_mount::git(store))?)
}
