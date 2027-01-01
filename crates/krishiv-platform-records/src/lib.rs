// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The records module (layer 3).
//!
//! So far AU-T3: the query history API over `query_live` (running and queued queries) and `query_history`
//! (ended ones), for the console's Queries pages, the CLI and agents. The tables and their writers are the
//! store's (AU-T1, the collector AU-T2).
//!
//! [`split`] shares a member's running time in an hour among its queries, and [`hours`] is the
//! housekeeping job that calls it and writes `usage_hours`. [`late`] pays the records that come
//! after an hour is final, and [`expire`] deletes what is old.
//!
//! [`audit`]: the search over `audit_records` and `org_audit_records` (the audit spec's rows "Search audit",
//! "Organization audit" and "One record"), and a day's digests. [`digests`] is the housekeeping job that takes them.
//!
//! AU-T2 so far: [`ingest`], a collector batch checked before its transaction, and [`collect`], the one-machine
//! collector task that drives a member's collector.
//! [`write`](mod@write) is the batch's transaction, [`serve`] the route's handler and the in-process post that call it.
//!
//! OP-1 piece 6 so far: [`diagnosis`], the rules that answer why a failed or cancelled query ended, and
//! [`diagnoses`], the housekeeping task that applies them to the queued ends and stores the answers.
//!
//! OP-1 piece 4 so far: [`figures`], the figures of a window's ended queries, and [`health`], the `queries` part of
//! the workspace's health over them.
//!
//! OP-1 piece 5 so far: [`alerts`], the alert rules a workspace admin writes, and [`alert_eval`], the housekeeping
//! task that checks them.
//!
//! FD-2: [`rule_coverage`], how many failures a week the diagnosis rules explained.
//!
//! LI-1a: [`lineage`], the sink that stores what a run read and wrote, and what a workspace's lineage covers.
//!
//! LI-1c: [`lineage_graph`], the graph, impact and used-by API, which shows a reader only what they may see.
//! LI-3a: [`openlineage`], a finished run as OpenLineage events; `platformd` sends them.
//! LI-1d: [`system_lineage`], the stored events as rows of `system.lineage.tables`.
//! LI-1e: [`view_lineage`], what the views read, and whether that is known.

pub mod alert_eval;
pub mod alert_routes;
pub mod alerts;
pub mod audit;
pub mod claim;
pub mod collect;
pub mod diagnoses;
pub mod diagnosis;
pub mod digests;
pub mod expire;
pub mod figures;
pub mod health;
pub mod history;
pub mod hours;
pub mod ingest;
mod job;
pub mod late;
pub mod lineage;
pub mod lineage_graph;
mod lineage_walk;
pub mod openlineage;
pub mod queries;
pub mod report;
pub mod report_expire;
pub mod report_route;
pub mod rule_coverage;
pub mod serve;
pub mod split;
pub mod system_lineage;
pub mod view_lineage;
pub mod write;

use krishiv_platform_api::RouteEntry;

/// The module's route entries, which `platformd` adds to the frame's: the query history API's, the audit search's,
/// ingest's, the compute reports', the alert rules', then the failure causes'.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = queries::query_entries();
    entries.extend(audit::audit_entries());
    entries.extend(ingest::ingest_entries());
    entries.extend(report_route::report_entries());
    entries.extend(alert_routes::alert_rule_entries());
    entries.extend(rule_coverage::rule_coverage_entries());
    entries
}
