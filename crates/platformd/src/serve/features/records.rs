// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the installation records: the query history, lineage, rule coverage, alert rules, the audit trail and reports.

use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_records::alert_routes::{AlertRules, alert_rule_entries, mount_alert_rules};
use krishiv_platform_records::audit::{
    AuditTrail, audit_entries, mount_audit, mount_install_audit,
};
use krishiv_platform_records::lineage_graph::{lineage_entries, mount_lineage};
use krishiv_platform_records::queries::{Queries, mount_queries, query_entries};
use krishiv_platform_records::report_route::{mount_report, report_entries};
use krishiv_platform_records::rule_coverage::{
    RuleCoverageReport, mount_rule_coverage, rule_coverage_entries,
};
use krishiv_platform_records::serve::IngestService;
use krishiv_platform_store::Store;

use crate::ext::Extensions;
use crate::mounts::{self, PublicState};
use crate::serve::ServeError;

/// The query history's entries.
pub(in crate::serve) fn history_entries() -> Vec<&'static RouteEntry> {
    let mut entries: Vec<&'static RouteEntry> = query_entries().into_iter().collect();
    entries.extend(lineage_entries());
    entries
}

/// The entries of the alert rules, rule coverage, audit and report routes.
pub(in crate::serve) fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(alert_rule_entries());
    entries.extend(rule_coverage_entries());
    entries.extend(audit_entries());
    entries.extend(report_entries());
    entries
}

/// Mounts the route that collectors and engines post their records to.
pub(in crate::serve) fn mount_ingest(
    router: ApiRouter<PublicState>,
    ingest: &IngestService,
) -> Result<ApiRouter<PublicState>, ServeError> {
    Ok(mount_report(router, ingest)?)
}

/// Mounts the query history, rule coverage, alert rules and audit routes.
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
    store: &Store,
    queries: &Queries,
    ext: &Extensions,
) -> Result<ApiRouter<PublicState>, ServeError> {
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
    let trail = AuditTrail::new(store.clone(), Arc::new(RoleCheck::new(store.clone())))
        .with_actions(ext.plugin_actions().into_iter().map(|entry| entry.action));
    let router = mount_audit(router, &trail)?;
    let router = mount_install_audit(router, &trail)?;
    Ok(router)
}
