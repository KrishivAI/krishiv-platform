// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The audit trail, the query history, alert rules and lineage.

use super::Class;

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    // The install's registry of audit actions: one fixed list, the same for every organization.
    ("/api/v1/audit/actions", Class::PreAuth),
    (
        "/api/v1/org/system/audit",
        // The installation's own records, of no organization, mounted by `serve` only; its refusals are in
        // `tests/refusals/records.rs`.
        Class::NotInSuite("the installation's audit records: no organization's object"),
    ),
    (
        "/api/v1/org/system/audit/{record}",
        Class::NotInSuite("the installation's audit records: no organization's object"),
    ),
    (
        "/api/v1/w/{ws}/failure-causes",
        Class::NotServed(
            "records, the failure causes by week (platformd's `mount_rule_coverage`): this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/queries",
        Class::NotServed(
            "queries, the query history (platformd's `mount_queries`): this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/queries/{query_id}",
        Class::NotServed(
            "queries, the query history (platformd's `mount_queries`): this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/objects/{object}/history",
        Class::NotServed(
            "records, an object's history: a shape only, until every change leaves its record",
        ),
    ),
    (
        "/api/v1/w/{ws}/alert-rules",
        Class::NotServed(
            "alert rules (platformd's `mount_alert_rules`): this suite does not mount them yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/alert-rules/{rule}",
        Class::NotServed(
            "alert rules (platformd's `mount_alert_rules`): this suite does not mount them yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/audit",
        Class::NotServed(
            "records, the audit search (platformd's `mount_audit`): this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/audit/{record}",
        Class::NotServed(
            "records, the audit search (platformd's `mount_audit`): this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/org/audit",
        Class::NotServed(
            "records, the audit search (platformd's `mount_audit`): this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/org/audit/{record}",
        Class::NotServed(
            "records, the audit search (platformd's `mount_audit`): this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/org/audit/digests/{day}",
        Class::NotServed(
            "records, the audit search (platformd's `mount_audit`): this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/lineage/graph",
        Class::NotInSuite("lineage: `lineage_graph.rs` has its own two-organization test"),
    ),
    (
        "/api/v1/w/{ws}/lineage/impact",
        Class::NotInSuite("lineage: `lineage_graph.rs` has its own two-organization test"),
    ),
    (
        "/api/v1/w/{ws}/lineage/used-by",
        Class::NotInSuite("lineage: `lineage_graph.rs` has its own two-organization test"),
    ),
];
