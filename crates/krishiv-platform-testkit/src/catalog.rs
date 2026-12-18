// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog check (TN0-2; `tenancy.md` section 4 rule 5 and section 5).
//!
//! It reads Postgres's own catalogs of a migrated database, never the SQL text, and returns every violation:
//! - a schema other than `public` (and Postgres's own), and any table, view, materialized view, foreign table or
//!   function in one;
//! - a materialized view or a foreign table not on [`LISTED_RELATIONS`] (row security does not apply to either);
//! - a table of schema `public` that is neither on [`INSTALL_WIDE`] nor under enabled and forced row security with
//!   exactly the two policies and the grants the helper writes (both compared with the helper's own output on a
//!   scratch table, rolled back, plus the table's entries of [`XORG_GRANTS`], [`XORG_COLUMN_GRANTS`] and
//!   [`XORG_SELECT`], and the owner's policies of [`OWNER_POLICIES`]), its tenancy
//!   columns `NOT NULL` and leading its primary key; a table is a workspace table when its `tenancy` policy reads
//!   `krishiv.workspace_id`, not because it has a `workspace_id` column, and a table with a `NOT NULL`
//!   `workspace_id` whose `tenancy` policy does not read it fails (made as an organization table by mistake); a
//!   table on [`POSITIONED`] has `position_apply`'s grants and pair too (its own content columns folded), and no
//!   other table has the pair;
//! - an install-wide table whose row-security state, grants (a positioned one's content columns folded) or
//!   policies differ from its entry and [`INSTALL_POLICIES`];
//! - a unique index of a tenant table without its tenancy columns among its key columns (`workspace_id` too in a
//!   workspace table: one with that column, unless it is on [`ORDINARY_WORKSPACE_ID`]; `INCLUDE` columns enforce
//!   nothing), and a foreign key that does not pair them with the target's own (`org_id` with `organizations.id` or
//!   the target's `org_id`; `workspace_id` with `workspaces.id` or the target's `workspace_id`, and required between
//!   two workspace tables), unless it is exactly an entry of
//!   [`CROSS_ORG_UNIQUE`] or [`CROSS_ORG_KEYS`]; any other foreign key from a tenant table to an install-wide one;
//!   an entry of either list that is missing, a listed index whose `WHERE` differs from its entry, or a nullable
//!   column of a listed index (but `host_label`); grants compared with their grant option;
//! - a partition not under enabled and forced row security, or with a policy or a grant;
//! - a table partitioned by range not in `records_partitioned_tables`, a listed table not partitioned by range on its
//!   `partition_column`, and an export cursor on a table with no `position` column; a plan of
//!   `organizations_plan_check` with no `records_retention_defaults` row for some class, or `install` with none for
//!   `audit`;
//! - a view without `security_invoker`;
//! - a function not owned by the migration owner, or whose `search_path` is not exactly `pg_catalog, public,
//!   pg_temp`; one that
//!   is `SECURITY DEFINER` and not on [`DEFINER_FUNCTIONS`] (matched by signature), or whose `EXECUTE` holders
//!   differ from its entry, or an entry with no function; any other function of ours that a role may execute; a
//!   leakproof one;
//! - a policy `TO` a role other than the application and cross-organization roles (but the position role's pair on
//!   a table of [`POSITIONED`], the policies of [`INSTALL_POLICIES`] and [`OWNER_POLICIES`], and the owner's
//!   [`OWNER_READ_POLICY`] on a table of [`OWNER_READ`]);
//! - the helper itself: exactly one `tenancy_apply`, with the five-argument signature, and what it writes pinned
//!   here, not only compared with itself: `tenancy` `TO` both roles with its `USING` and `WITH CHECK` for each
//!   kind ([`ORG_COND`], [`WS_COND`]), `cross_org` `FOR SELECT` with no holder set ([`CROSS_ORG_QUAL`]), the
//!   cross-organization role's `SELECT` and, on a workspace table only, `DELETE`; every other write grant of that
//!   role on a tenant table is an entry of [`XORG_GRANTS`];
//! - a membership of one of the five roles in another role.
//!
//! The check is run on the migrated database by the test of every migration (CI), so a new table that skips the
//! helper fails the PR that adds it.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_store::roles::Role;
use sqlx::postgres::PgRow;
use sqlx::{Connection, Executor, PgConnection, Row};

/// One install-wide table: its row-security state and the exact privileges each role has (table-level privileges
/// as `SELECT`, column-level as `SELECT (col)`). The migration owner owns every table and is not listed.
#[derive(Debug, Clone, Copy)]
pub struct InstallWide {
    /// The table.
    pub table: &'static str,
    /// Whether it is under row security (only `install_audit_records`, phase 1).
    pub row_security: bool,
    /// `(role, privilege)` pairs, exactly.
    pub grants: &'static [(&'static str, &'static str)],
}

/// A unique index that holds across organizations (`tenancy.md` section 4 rule 5).
#[derive(Debug, Clone, Copy)]
pub struct CrossOrgUnique {
    /// The tenant table.
    pub table: &'static str,
    /// The index.
    pub index: &'static str,
    /// Its key columns, in order, exactly (`INCLUDE` columns enforce nothing and are not listed).
    pub columns: &'static [&'static str],
    /// Its `WHERE`, as `pg_get_expr` prints it, or `None` for an index over every row.
    pub predicate: Option<&'static str>,
}

/// A foreign key from a tenant table to an install-wide table.
#[derive(Debug, Clone, Copy)]
pub struct CrossOrgKey {
    /// The tenant table.
    pub table: &'static str,
    /// Its columns, in order, exactly.
    pub columns: &'static [&'static str],
    /// The install-wide table.
    pub target: &'static str,
    /// The referenced columns, in order, exactly.
    pub target_columns: &'static [&'static str],
}

/// The `search_path` every function of ours is fixed with, in order.
const SEARCH_PATH: [&str; 3] = ["pg_catalog", "public", "pg_temp"];

const APP: &str = "krishiv_platform_app";
const XORG: &str = "krishiv_platform_xorg";
const POSITION: &str = "krishiv_platform_position";
const HOUSEKEEPING: &str = "krishiv_platform_housekeeping";
const OWNER: &str = "krishiv_platform_owner";

/// The install-wide list of `tenancy.md` section 5, as far as the migrations made it today.
pub const INSTALL_WIDE: &[InstallWide] = &[
    InstallWide {
        table: "_sqlx_migrations",
        row_security: false,
        grants: &[],
    },
    InstallWide {
        table: "schema_compat",
        row_security: false,
        grants: &[(APP, "SELECT"), (XORG, "SELECT")],
    },
    InstallWide {
        table: "install_settings",
        row_security: false,
        grants: &[
            (APP, "SELECT"),
            (XORG, "SELECT"),
            (XORG, "INSERT"),
            (XORG, "UPDATE"),
        ],
    },
    InstallWide {
        table: "setup_links",
        row_security: false,
        grants: &[
            (XORG, "INSERT"),
            (XORG, "DELETE"),
            (XORG, "SELECT (expires_at)"),
        ],
    },
    // The secrets' store's start check of install-level roots (the secrets' store note, section 3): `platformd`
    // reads it at start; the root's first configuration writes a row, the old root's removal deletes it.
    InstallWide {
        table: "root_key_checks",
        row_security: false,
        grants: &[
            (APP, "SELECT"),
            (XORG, "SELECT"),
            (XORG, "INSERT"),
            (XORG, "DELETE"),
        ],
    },
    InstallWide {
        table: "signing_keys",
        row_security: false,
        grants: &[(APP, "SELECT")],
    },
    InstallWide {
        table: "relay_lease",
        row_security: false,
        grants: &[
            (XORG, "SELECT"),
            (XORG, "UPDATE"),
            (POSITION, "SELECT"),
            (POSITION, "UPDATE (holder)"),
        ],
    },
    InstallWide {
        table: "outbox_floor",
        row_security: false,
        grants: &[(APP, "SELECT"), (XORG, "SELECT"), (XORG, "UPDATE")],
    },
    InstallWide {
        table: "queue_tasks",
        row_security: false,
        grants: &[(XORG, "SELECT"), (XORG, "INSERT"), (XORG, "UPDATE")],
    },
    InstallWide {
        table: "endpoint_labels",
        row_security: false,
        grants: &[(APP, "INSERT"), (XORG, "SELECT")],
    },
    // The router table's version (`tenancy.md` section 5's row `router_table_version`; `router.md` section 4): one
    // number, taken by the application role's state changes and the reconcile loop's (CM-T4); its step is held by
    // a trigger.
    InstallWide {
        table: "router_table_version",
        row_security: false,
        grants: &[
            (APP, "SELECT"),
            (APP, "UPDATE (v)"),
            (XORG, "SELECT"),
            (XORG, "UPDATE (v)"),
        ],
    },
    InstallWide {
        table: "records_partitioned_tables",
        row_security: false,
        grants: &[(XORG, "SELECT")],
    },
    InstallWide {
        table: "install_audit_records",
        row_security: true,
        grants: &[
            (APP, "INSERT (<content>)"),
            (XORG, "SELECT"),
            (POSITION, "SELECT (at)"),
            (POSITION, "SELECT (insert_order)"),
            (POSITION, "SELECT (position)"),
            (POSITION, "UPDATE (position)"),
            (POSITION, "UPDATE (positioned_at)"),
        ],
    },
    InstallWide {
        table: "install_denial_counts",
        row_security: false,
        grants: &[(XORG, "SELECT")],
    },
    InstallWide {
        table: "records_retention_defaults",
        row_security: false,
        grants: &[(APP, "SELECT"), (XORG, "SELECT")],
    },
];

/// One expected policy: name, command (`pg_policy.polcmd`: `a` insert, `r` select, `w` update, `d` delete), its one
/// role,
/// `USING` and `WITH CHECK` as `pg_get_expr` prints them (empty when absent).
pub type ListedPolicy = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);

/// The policies of each install-wide table, exactly (`tenancy.md` section 5); a table not named here has none.
/// `install_audit_records` has five: the application role's and the migration owner's insert-only (the second for
/// `install_denial_sweep()`'s summaries), the cross-organization role's select-only, and the relay's pair.
pub const INSTALL_POLICIES: &[(&str, &[ListedPolicy])] = &[(
    "install_audit_records",
    &[
        ("app_insert", "a", APP, "", "true"),
        ("cross_org_read", "r", XORG, "true", ""),
        ("owner_insert", "a", OWNER, "", "true"),
        ("position_read", "r", POSITION, "true", ""),
        (
            "position_stamp",
            "w",
            POSITION,
            "(\"position\" IS NULL)",
            "(\"position\" IS NOT NULL)",
        ),
    ],
)];

/// Organization tables with a `workspace_id` that is an ordinary column, not a tenancy one (`api.md` section 3: the
/// outbox's events of a workspace and of the organization share one table, and a stream filters by it). Any other
/// table with a `workspace_id` column is a workspace table.
pub const ORDINARY_WORKSPACE_ID: &[&str] = &["outbox"];

/// The tenant tables the migration owner reads (and forced row security applies to it): each has, besides the
/// helper's two, exactly [`OWNER_READ_POLICY`]. No other table has a policy for the owner but
/// `install_audit_records`'s insert and those of [`OWNER_POLICIES`].
pub const OWNER_READ: &[&str] = &[
    "legal_holds",
    "org_audit_exports",
    "org_retention_settings",
    "organizations",
    "retention_settings",
    "system_exports",
];

/// The owner's select-only policy on each table of [`OWNER_READ`]: name, command, its one role, `USING`.
pub const OWNER_READ_POLICY: (&str, &str, &str, &str) = ("owner_read", "r", OWNER, "true");

/// The migration owner's policies on a tenant table besides the helper's two, exactly, for a definer function that
/// writes it (forced row security binds the owner, which has no `BYPASSRLS`). Each reaches the holder's rows only,
/// with tenancy's own expression ([`WS_COND`]), so an unset setting reaches none. `query_history`:
/// `query_history_rewrite()`, the ingest loop's fill and replace; `query_history_platform_end()` reads through the
/// select.
pub const OWNER_POLICIES: &[(&str, &[ListedPolicy])] = &[
    (
        "query_history",
        &[
            ("owner_delete", "d", OWNER, WS_COND, ""),
            ("owner_insert", "a", OWNER, "", WS_COND),
            ("owner_select", "r", OWNER, WS_COND, ""),
        ],
    ),
    // `query_history_end()` reads the live row's content as the owner.
    ("query_live", &[("owner_select", "r", OWNER, WS_COND, "")]),
];

/// The tenant tables whose rows the relay stamps with a position: each has the position role's grants and two
/// policies, exactly as `position_apply` writes them.
pub const POSITIONED: &[&str] = &[
    "outbox",
    "query_history",
    "audit_records",
    "org_audit_records",
    "install_audit_records",
];

/// The column besides `position_apply`'s that the position role reads on a tenant table partitioned by day, its
/// partition column (so it opens those partitions only).
pub const POSITION_SELECT: &[(&str, &str)] = &[
    ("query_history", "ended_at"),
    ("audit_records", "at"),
    ("org_audit_records", "at"),
];

/// A write grant of the cross-organization role on a tenant table beyond the helper's defaults (`tenancy.md`
/// sections 5 and 6). Each names its loop and spec row.
#[derive(Debug, Clone, Copy)]
pub struct XorgGrant {
    /// The tenant table.
    pub table: &'static str,
    /// The privilege as [`check`] prints it: `DELETE`, `UPDATE (col)` for a column grant, or
    /// `INSERT (<content>)` for a positioned table's content columns (folded as for the application role).
    pub privilege: &'static str,
    /// The loop and the spec row that need it.
    pub why: &'static str,
}

/// The cross-organization role's named writes on tenant tables, exactly.
pub const XORG_GRANTS: &[XorgGrant] = &[
    XorgGrant {
        table: "workspaces",
        privilege: "UPDATE (state)",
        why: "workspace create, creating to active (tenancy.md section 6 Create)",
    },
    XorgGrant {
        table: "workspaces",
        privilege: "UPDATE (version)",
        why: "workspace create, creating to active (tenancy.md section 6 Create)",
    },
    XorgGrant {
        table: "workspaces",
        privilege: "DELETE",
        why: "a failed create's removal, the purge's last row (tenancy.md section 6 Create, Delete)",
    },
    XorgGrant {
        table: "objects",
        privilege: "UPDATE (updated_at)",
        why: "the trash purge's row lock before a folder purge, FOR UPDATE (catalog.md section 10)",
    },
    XorgGrant {
        table: "outbox",
        privilege: "DELETE",
        why: "housekeeping's aged-row removal, per organization (api.md section 3; design note item 3)",
    },
    XorgGrant {
        table: "outbox",
        privilege: "INSERT (<content>)",
        why: "query.state in the transaction that changes a query_live row's state, through outbox::append_holder \
              (AU-T2)",
    },
    XorgGrant {
        table: "sign_in_steps",
        privilege: "DELETE",
        why: "housekeeping's sweep of ended steps, per organization",
    },
    XorgGrant {
        table: "passkey_ceremonies",
        privilege: "DELETE",
        why: "housekeeping's sweep of ended ceremonies, per organization",
    },
    // The API frame's aged rows (API1-1, `api.aged_rows`): per organization, under its settings.
    XorgGrant {
        table: "idempotency_keys",
        privilege: "DELETE",
        why: "housekeeping's removal of keys past 24 hours (api.md section 3; API1-1)",
    },
    XorgGrant {
        table: "org_operations",
        privilege: "DELETE",
        why: "housekeeping's removal of operations finished 7 days ago (TA4.8; API1-1)",
    },
    // Records (REC-A, `tenancy.md` section 5 "Who deletes rows" (a) and (d)): the cross-organization role writes
    // these under one holder's settings.
    XorgGrant {
        table: "query_history",
        privilege: "INSERT (<content>)",
        why: "the ingest loop's rows and its replace of a row",
    },
    XorgGrant {
        table: "ingest_positions",
        privilege: "INSERT",
        why: "the ingest loop's first position of a member's stream (AU-T2)",
    },
    XorgGrant {
        table: "audit_records",
        privilege: "INSERT (<content>)",
        why: "retention.apply records and the denial sweep's summaries (audit section 10.2 step 4, section 5.4)",
    },
    XorgGrant {
        table: "org_audit_records",
        privilege: "INSERT (<content>)",
        why: "retention.apply, organization.update (plan) and the denial sweep's summaries (audit 10.2, 5.4)",
    },
    XorgGrant {
        table: "org_audit_records",
        privilege: "DELETE",
        why: "the hourly retention delete (tenancy.md section 5 Who deletes rows (a); audit section 10.2 step 2)",
    },
    XorgGrant {
        table: "org_audit_denial_counts",
        privilege: "DELETE",
        why: "the denial sweep's delete of a past minute's counters (audit section 5.4)",
    }, // The computes' reconcile loop (CM-T4, `computes.md` section 6.1): it writes one compute at a time under
    // that compute's settings.
    XorgGrant {
        table: "compute_claims",
        privilege: "UPDATE (due_at)",
        why: "the reconcile loop's claim and lease (computes.md section 6.1)",
    },
    XorgGrant {
        table: "compute_claims",
        privilege: "UPDATE (lease_epoch)",
        why: "the reconcile loop's claim and lease (computes.md section 6.1)",
    },
    XorgGrant {
        table: "compute_claims",
        privilege: "UPDATE (lease_owner)",
        why: "the reconcile loop's claim and lease (computes.md section 6.1)",
    },
    XorgGrant {
        table: "compute_claims",
        privilege: "UPDATE (lease_until)",
        why: "the reconcile loop's claim and lease (computes.md section 6.1)",
    },
    XorgGrant {
        table: "compute_claims",
        privilege: "UPDATE (start_cause)",
        why: "the pass that inserts the asked member clears the asked cause (computes.md sections 6.1, 6.2)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "INSERT",
        why: "the reconcile loop's new member, pending before the backend call (computes.md sections 3, 6.1)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (accepts_new)",
        why: "the reconcile loop's member transitions and observations (computes.md sections 3, 6.1)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (address)",
        why: "the reconcile loop's member transitions and observations (computes.md sections 3, 6.1)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (backend_ref)",
        why: "the reconcile loop's member transitions and observations (computes.md sections 3, 6.1)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (client_endpoints)",
        why: "the reconcile loop's member transitions and observations (computes.md sections 3, 6.1)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (engine_version)",
        why: "the reconcile loop's member transitions and observations (computes.md sections 3, 6.1)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (generation)",
        why: "the reconcile loop's member transitions and observations (computes.md sections 3, 6.1)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (idle_since)",
        why: "the reconcile loop's idle window, written with its observations (computes.md section 6.3)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (last_seen_at)",
        why: "the reconcile loop's member transitions and observations (computes.md sections 3, 6.1)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (local_uid)",
        why: "the reconcile loop's allocation of a member's compute.local_users user (computes.md section 6.8)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (local_uid_freed_at)",
        why: "the reconcile loop frees a final member's compute.local_users user (computes.md section 6.8)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (local_uid_held_back)",
        why: "the reconcile loop holds back an orphaned member's compute.local_users user (computes.md section 6.8)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (ready_at)",
        why: "the reconcile loop's member transitions and observations (computes.md sections 3, 6.1)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (started_at)",
        why: "the reconcile loop's member transitions and observations (computes.md sections 3, 6.1)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (state)",
        why: "the reconcile loop's member transitions and observations (computes.md sections 3, 6.1)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (state_reason)",
        why: "the reconcile loop's member transitions and observations (computes.md sections 3, 6.1)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (token_minted_at)",
        why: "the reconcile loop's renewal of a member's token (computes.md section 6.8)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (trust_version)",
        why: "the start's and the reconcile loop's stamp of a member's trust material (computes.md section 6.8)",
    },
    XorgGrant {
        table: "compute_members",
        privilege: "UPDATE (updated_at)",
        why: "the reconcile loop's member transitions and observations (computes.md sections 3, 6.1)",
    },
    XorgGrant {
        table: "compute_intervals",
        privilege: "INSERT",
        why: "the billing record opened in the member's fenced transaction (computes.md sections 6.1, 9)",
    },
    XorgGrant {
        table: "compute_intervals",
        privilege: "UPDATE (stop_reason)",
        why: "the billing record closed in the member's fenced transaction (computes.md sections 6.1, 9)",
    },
    XorgGrant {
        table: "compute_intervals",
        privilege: "UPDATE (stopped_at)",
        why: "the billing record closed in the member's fenced transaction (computes.md sections 6.1, 9)",
    },
    XorgGrant {
        table: "compute_intervals",
        privilege: "UPDATE (updated_at)",
        why: "the billing record closed in the member's fenced transaction (computes.md sections 6.1, 9)",
    },
    XorgGrant {
        table: "compute_events",
        privilege: "INSERT",
        why: "the reconcile loop's compute events (computes.md section 13)",
    },
    XorgGrant {
        table: "computes",
        privilege: "UPDATE (desired_state)",
        why: "a crash loop's or a certificate's stop and its start_refusal (computes.md sections 3.1, 6.5)",
    },
    XorgGrant {
        table: "computes",
        privilege: "UPDATE (generation)",
        why: "a crash loop's or a certificate's stop and its start_refusal (computes.md sections 3.1, 6.5)",
    },
    XorgGrant {
        table: "computes",
        privilege: "UPDATE (start_refusal)",
        why: "a crash loop's or a certificate's stop and its start_refusal (computes.md sections 3.1, 6.5)",
    },
    XorgGrant {
        table: "computes",
        privilege: "UPDATE (stop_reason)",
        why: "a crash loop's or a certificate's stop and its start_refusal (computes.md sections 3.1, 6.5)",
    },
    XorgGrant {
        table: "computes",
        privilege: "UPDATE (updated_at)",
        why: "a crash loop's or a certificate's stop and its start_refusal (computes.md sections 3.1, 6.5)",
    },
    // The router table (`router.md` section 4.2).
    XorgGrant {
        table: "router_rows",
        privilege: "INSERT",
        why: "the reconcile loop's router rows and their changes, one version each (router.md section 4.2)",
    },
    XorgGrant {
        table: "router_rows",
        privilege: "UPDATE (content)",
        why: "the reconcile loop's router rows and their changes, one version each (router.md section 4.2)",
    },
    XorgGrant {
        table: "router_rows",
        privilege: "UPDATE (version)",
        why: "the reconcile loop's router rows and their changes, one version each (router.md section 4.2)",
    },
    XorgGrant {
        table: "router_changes",
        privilege: "INSERT",
        why: "the reconcile loop's router rows and their changes, one version each (router.md section 4.2)",
    },
    // The temporary statement routes' housekeeping loop (HQ1-1, `computes.md` section 10).
    XorgGrant {
        table: "console_statements",
        privilege: "UPDATE (expires_at)",
        why: "the statement housekeeping loop: a pending row past the resubmit window, a running one whose member is gone (computes.md section 10, HQ1-1)",
    },
    XorgGrant {
        table: "console_statements",
        privilege: "UPDATE (member_id)",
        why: "the statement housekeeping loop: a pending row past the resubmit window, a running one whose member is gone (computes.md section 10, HQ1-1)",
    },
    XorgGrant {
        table: "console_statements",
        privilege: "UPDATE (submitted_at)",
        why: "the statement housekeeping loop: a pending row past the resubmit window, a running one whose member is gone (computes.md section 10, HQ1-1)",
    },
    XorgGrant {
        table: "console_statements",
        privilege: "UPDATE (engine_handle)",
        why: "the statement housekeeping loop: a pending row past the resubmit window, a running one whose member is gone (computes.md section 10, HQ1-1)",
    },
    XorgGrant {
        table: "console_statements",
        privilege: "UPDATE (error)",
        why: "the statement housekeeping loop: a pending row past the resubmit window, a running one whose member is gone (computes.md section 10, HQ1-1)",
    },
    XorgGrant {
        table: "console_statements",
        privilege: "UPDATE (error_class)",
        why: "the statement housekeeping loop: a pending row past the resubmit window, a running one whose member is gone (computes.md section 10, HQ1-1)",
    },
    XorgGrant {
        table: "console_statements",
        privilege: "UPDATE (finished_at)",
        why: "the statement housekeeping loop: a pending row past the resubmit window, a running one whose member is gone (computes.md section 10, HQ1-1)",
    },
    XorgGrant {
        table: "console_statements",
        privilege: "UPDATE (state)",
        why: "the statement housekeeping loop: a pending row past the resubmit window, a running one whose member is gone (computes.md section 10, HQ1-1)",
    },
    XorgGrant {
        table: "console_statements",
        privilege: "UPDATE (updated_at)",
        why: "the statement housekeeping loop: a pending row past the resubmit window, a running one whose member is gone (computes.md section 10, HQ1-1)",
    },
    // The secrets' store's key rotation (CT-T6s; the secrets' store note, sections 5 and 7.2), per organization.
    XorgGrant {
        table: "org_keys",
        privilege: "INSERT",
        why: "an organization key's rotation, wrap counter and retire step (the secrets' store note, sections 5, 7.2)",
    },
    XorgGrant {
        table: "org_keys",
        privilege: "UPDATE (retired_at)",
        why: "an organization key's rotation, wrap counter and retire step (the secrets' store note, sections 5, 7.2)",
    },
    XorgGrant {
        table: "org_keys",
        privilege: "UPDATE (retiring_at)",
        why: "an organization key's rotation, wrap counter and retire step (the secrets' store note, sections 5, 7.2)",
    },
    XorgGrant {
        table: "org_keys",
        privilege: "UPDATE (root_key_ref)",
        why: "a root key rotation's new root_key_ref (the secrets' store note, section 7.1)",
    },
    XorgGrant {
        table: "org_keys",
        privilege: "UPDATE (seals)",
        why: "an organization key's rotation, wrap counter and retire step (the secrets' store note, sections 5, 7.2)",
    },
    XorgGrant {
        table: "org_keys",
        privilege: "UPDATE (state)",
        why: "an organization key's rotation, wrap counter and retire step (the secrets' store note, sections 5, 7.2)",
    },
    XorgGrant {
        table: "org_keys",
        privilege: "UPDATE (wrapped)",
        why: "an organization key's rotation, wrap counter and retire step (the secrets' store note, sections 5, 7.2)",
    },
    XorgGrant {
        table: "org_keys",
        privilege: "UPDATE (wraps)",
        why: "an organization key's rotation, wrap counter and retire step (the secrets' store note, sections 5, 7.2)",
    },
    XorgGrant {
        table: "secret_versions",
        privilege: "UPDATE (dk)",
        why: "the rewrap batch (the secrets' store note, section 7.2)",
    },
    XorgGrant {
        table: "secret_versions",
        privilege: "UPDATE (dk_nonce)",
        why: "the rewrap batch (the secrets' store note, section 7.2)",
    },
    XorgGrant {
        table: "secret_versions",
        privilege: "UPDATE (org_key_version)",
        why: "the rewrap batch (the secrets' store note, section 7.2)",
    },
];

/// Column grants of the cross-organization role on a tenant table beyond the helper's defaults, one entry per
/// table and command: each column is checked as `<privilege> (<col>)`, exactly as an entry of [`XORG_GRANTS`].
#[derive(Debug, Clone, Copy)]
pub struct XorgColumnGrant {
    /// The tenant table.
    pub table: &'static str,
    /// `INSERT` or `UPDATE`.
    pub privilege: &'static str,
    /// The columns.
    pub columns: &'static [&'static str],
    /// The loop and the spec row that need it.
    pub why: &'static str,
}

/// The cross-organization role's column writes on tenant tables, exactly (with [`XORG_GRANTS`]).
pub const XORG_COLUMN_GRANTS: &[XorgColumnGrant] = &[
    XorgColumnGrant {
        table: "query_live",
        privilege: "INSERT",
        columns: &[
            "org_id",
            "workspace_id",
            "compute_id",
            "session_id",
            "query_id",
            "member_id",
            "state",
            "principal_id",
            "principal_name",
            "principal_kind",
            "actor_id",
            "actor_name",
            "actor_kind",
            "statement_class",
            "statement_text",
            "submitted_at",
            "started_at",
            "ended_at",
            "ended_by",
            "job_id",
            "job_run_id",
            "task_key",
            "space_id",
            "seq",
            "submitted_seen",
            "state_seq",
        ],
        why: "the ingest loop's upsert and the statement housekeeping's platform end of a statement's query, every \
              column but updated_at (AU-T2, J6-D)",
    },
    XorgColumnGrant {
        table: "query_live",
        privilege: "UPDATE",
        columns: &[
            "state",
            "principal_id",
            "principal_name",
            "principal_kind",
            "actor_id",
            "actor_name",
            "actor_kind",
            "statement_class",
            "statement_text",
            "submitted_at",
            "started_at",
            "ended_at",
            "ended_by",
            "job_id",
            "job_run_id",
            "task_key",
            "space_id",
            "seq",
            "updated_at",
            "submitted_seen",
            "state_seq",
        ],
        why: "the upsert's update and the late Submitted's fill, never the key or member_id (audit section 4, AU-T2)",
    },
    XorgColumnGrant {
        table: "ingest_positions",
        privilege: "UPDATE",
        columns: &["position", "updated_at", "member_ended_at", "final_at"],
        why: "the batch's position, the final batch and the interval close (AU-T2)",
    },
];

/// Tenant tables whose migration passes `xorg_select` as a column list (a records table: its tenancy columns,
/// partition column and `position`, `tenancy.md` section 5 "Who deletes rows" (a); an identity table that holds a
/// secret or its hash: no secret column, SH1-1; a table whose loop needs only some columns); every other table's
/// is `{table}`.
pub const XORG_SELECT: &[(&str, &[&str])] = &[
    // The key columns and the wrapped data key, never the value (`ct`, `value_nonce`): the rewrap batch and the
    // retire step (the secrets' store note, sections 3, 5, 7.2).
    (
        "secret_versions",
        &[
            "org_id",
            "workspace_id",
            "secret_id",
            "version",
            "org_key_version",
            "dk_nonce",
            "dk",
        ],
    ),
    // With its row key's identifiers: the ingest loop's replace deletes a row by its key (audit section 4).
    (
        "query_history",
        &[
            "org_id",
            "workspace_id",
            "compute_id",
            "session_id",
            "query_id",
            "ended_at",
            "position",
        ],
    ),
    // Its row key: the ingest loop's sweep deletes a live row by its key (audit section 4, AU-T3); and the states
    // and times the upsert's condition, its RETURNING and the history replace read, and `query.state`'s counter, no
    // content (AU-T2).
    (
        "query_live",
        &[
            "org_id",
            "workspace_id",
            "compute_id",
            "session_id",
            "query_id",
            "seq",
            "state",
            "ended_at",
            "ended_by",
            "submitted_seen",
            "state_seq",
            // The interval close's and the sweep's `WHERE member_id = ...`.
            "member_id",
        ],
    ),
    (
        "audit_records",
        &["org_id", "workspace_id", "at", "position"],
    ),
    ("org_audit_records", &["org_id", "at", "position"]),
    ("credentials", &["org_id", "id", "principal_id", "kind"]),
    ("oidc_providers", &["org_id", "id"]),
    ("sessions", &["org_id", "id", "principal_id", "expires_at"]),
    ("sign_in_steps", &["org_id", "principal_id", "expires_at"]),
    (
        "passkey_ceremonies",
        &["org_id", "principal_id", "expires_at"],
    ),
    (
        "api_tokens",
        &["org_id", "id", "principal_id", "expires_at"],
    ),
    // The secret's hash and the client id stay out.
    (
        "agent_credentials",
        &["org_id", "id", "agent_id", "expires_at"],
    ),
    // Never the summary, the target or the payload.
    (
        "proposals",
        &[
            "org_id",
            "workspace_id",
            "id",
            "kind",
            "state",
            "expires_at",
            "apply_by",
            "lease_until",
            "lease_epoch",
        ],
    ),
    ("context_items", &["org_id", "workspace_id", "id"]),
    (
        "device_requests",
        &["org_id", "id", "principal_id", "expires_at"],
    ),
    (
        "invitations",
        &["org_id", "principal_id", "expires_at", "used_at"],
    ),
    // What the statement housekeeping's statements name (computes.md section 10, HQ1-1): never the key, the
    // request's hash, the `jti` or the error.
    (
        "console_statements",
        &[
            "org_id",
            "workspace_id",
            "id",
            "origin",
            "compute_id",
            "member_id",
            "session_id",
            "operation_id",
            "engine_handle",
            "state",
            "created_at",
            "submitted_at",
            "finished_at",
            "expires_at",
            "owner_principal",
            "updated_at",
        ],
    ),
];

/// The cross-organization role's `cross_org` policy on every tenant table, as `pg_get_expr` prints it: it reads
/// only with no holder set.
pub const CROSS_ORG_QUAL: &str =
    "(NULLIF(current_setting('krishiv.org_id'::text, true), ''::text) IS NULL)";

/// The `USING` and `WITH CHECK` of an organization table's `tenancy` policy as Postgres prints them, the tenancy
/// column written `<org>`: the holder's organization only.
pub const ORG_COND: &str =
    "(<org> = (NULLIF(current_setting('krishiv.org_id'::text, true), ''::text))::uuid)";

/// The same for a workspace table: both settings.
pub const WS_COND: &str = "((<org> = (NULLIF(current_setting('krishiv.org_id'::text, true), ''::text))::uuid) \
     AND (workspace_id = (NULLIF(current_setting('krishiv.workspace_id'::text, true), ''::text))::uuid))";

/// The helper's one signature, as Postgres prints it.
const HELPER: &str = "tenancy_apply(regclass,text,name,text[],text[])";

/// The unique indexes that must hold across organizations (`tenancy.md` section 4 rule 5).
pub const CROSS_ORG_UNIQUE: &[CrossOrgUnique] = &[
    CrossOrgUnique {
        table: "organizations",
        index: "organizations_cell_host_label",
        columns: &["cell", "host_label"],
        predicate: None,
    },
    CrossOrgUnique {
        table: "workspaces",
        index: "workspaces_region_endpoint_label",
        columns: &["region", "endpoint_label"],
        predicate: None,
    },
];

/// The foreign keys from a tenant table to an install-wide one.
pub const CROSS_ORG_KEYS: &[CrossOrgKey] = &[CrossOrgKey {
    table: "workspaces",
    columns: &["region", "endpoint_label"],
    target: "endpoint_labels",
    target_columns: &["region", "label"],
}];

/// The `SECURITY DEFINER` functions, by signature as Postgres prints it, and the one role that may execute each.
pub const DEFINER_FUNCTIONS: &[(&str, &str)] = &[
    ("setup_link_redeem(bytea)", APP),
    ("setup_link_peek(bytea)", APP),
    (
        "signing_key_put(text,text,bytea,text,timestamp with time zone,timestamp with time zone)",
        XORG,
    ),
    (
        "signing_key_publish_current(text,text,bytea,timestamp with time zone)",
        XORG,
    ),
    ("records_partition_ensure()", HOUSEKEEPING),
    ("install_denial_count(jsonb,uuid)", APP),
    ("install_authority_fingerprint_set(text)", APP),
    ("records_denial_minute()", APP),
    ("install_denial_sweep(integer)", XORG),
    ("records_partition_candidates()", HOUSEKEEPING),
    ("records_partition_drop(text,date)", HOUSEKEEPING),
    (
        "query_history_rewrite(uuid,uuid,text,text,text,timestamp with time zone,jsonb,boolean)",
        XORG,
    ),
    ("query_history_end(uuid,uuid,text,text,text,jsonb)", XORG),
    (
        "query_history_platform_end(uuid,uuid,text,text,text,timestamp with time zone)",
        XORG,
    ),
];

/// The materialized views and foreign tables allowed (none: row security applies to neither).
pub const LISTED_RELATIONS: &[&str] = &[];

/// Schemas of Postgres's own, outside the check. `pg_toast*` and `pg_temp*` are matched by prefix.
const SYSTEM_SCHEMAS: &str = "n.nspname NOT IN ('public', 'pg_catalog', 'information_schema') \
     AND n.nspname NOT LIKE 'pg\\_toast%' AND n.nspname NOT LIKE 'pg\\_temp\\_%'";

/// Runs the check and returns every violation, as one line each; empty means the database passes.
///
/// `conn` must be the database's owner or a superuser: the policy and grant comparison makes two scratch tables
/// inside a transaction that is rolled back.
///
/// # Errors
/// The database refused a catalog read.
pub async fn check(conn: &mut PgConnection) -> Result<Vec<String>, sqlx::Error> {
    let mut found = Vec::new();
    let helper = helper_output(conn).await?;
    helper_pinned(conn, &helper, &mut found).await?;
    outside_public(conn, &mut found).await?;
    tables(conn, &helper, &mut found).await?;
    partitions_and_views(conn, &mut found).await?;
    partitioned_record_tables(conn, &mut found).await?;
    functions(conn, &mut found).await?;
    policies_and_roles(conn, &mut found).await?;
    Ok(found)
}

/// Schemas other than `public`, anything in them, and materialized views and foreign tables anywhere.
async fn outside_public(
    conn: &mut PgConnection,
    found: &mut Vec<String>,
) -> Result<(), sqlx::Error> {
    let schemas = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(format!(
        "SELECT n.nspname::text FROM pg_namespace n WHERE {SYSTEM_SCHEMAS} ORDER BY 1"
    )))
    .fetch_all(&mut *conn)
    .await?;
    for schema in schemas {
        found.push(format!("{schema}: a schema other than public"));
    }
    let relations = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(format!(
        "SELECT n.nspname::text || '.' || c.relname::text FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE {SYSTEM_SCHEMAS} AND c.relkind IN ('r', 'p', 'v', 'm', 'f') \
         UNION ALL \
         SELECT n.nspname::text || '.' || p.oid::regprocedure::text FROM pg_proc p \
         JOIN pg_namespace n ON n.oid = p.pronamespace WHERE {SYSTEM_SCHEMAS} ORDER BY 1"
    )))
    .fetch_all(&mut *conn)
    .await?;
    for relation in relations {
        found.push(format!("{relation}: outside schema public"));
    }
    let unlisted = sqlx::query_scalar::<_, String>(
        "SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND c.relkind IN ('m', 'f') AND NOT c.relname = ANY ($1) ORDER BY 1",
    )
    .bind(LISTED_RELATIONS.to_vec())
    .fetch_all(&mut *conn)
    .await?;
    for relation in unlisted {
        found.push(format!(
            "{relation}: a materialized view or foreign table not on the list (row security does not apply)"
        ));
    }
    Ok(())
}

/// The install-wide tables against their entries, and every other table of `public` against the helper.
async fn tables(
    conn: &mut PgConnection,
    helper: &BTreeMap<&'static str, Helper>,
    found: &mut Vec<String>,
) -> Result<(), sqlx::Error> {
    let rows = sqlx::query(
        "SELECT c.oid::bigint AS oid, c.relname::text AS name, c.relrowsecurity AS rls, \
                c.relforcerowsecurity AS forced, \
                EXISTS (SELECT 1 FROM pg_attribute a WHERE a.attrelid = c.oid AND a.attname = 'workspace_id' \
                        AND NOT a.attisdropped) AS has_ws, \
                (SELECT pg_get_expr(p.polqual, p.polrelid) LIKE '%krishiv.workspace_id%' FROM pg_policy p \
                 WHERE p.polrelid = c.oid AND p.polname = 'tenancy') AS ws_policy, \
                EXISTS (SELECT 1 FROM pg_attribute a WHERE a.attrelid = c.oid AND a.attname = 'workspace_id' \
                        AND NOT a.attisdropped AND a.attnotnull) AS ws_not_null \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') AND NOT c.relispartition ORDER BY 2",
    )
    .fetch_all(&mut *conn)
    .await?;
    let oids = rows
        .iter()
        .map(|row| row.try_get("oid"))
        .collect::<Result<Vec<i64>, _>>()?;
    let parts = Parts::read(conn, &oids).await?;
    let mut seen_indexes = BTreeSet::new();
    let mut seen_keys = BTreeSet::new();
    for row in &rows {
        let name: String = row.try_get("name")?;
        let rls: bool = row.try_get("rls")?;
        let forced: bool = row.try_get("forced")?;
        let oid: i64 = row.try_get("oid")?;
        if let Some(entry) = INSTALL_WIDE.iter().find(|e| e.table == name) {
            if rls != entry.row_security {
                found.push(format!(
                    "{name}: row security is {rls}, the install-wide list says {}",
                    entry.row_security
                ));
            }
            let mut have = parts.grants.get(&oid).cloned().unwrap_or_default();
            if POSITIONED.contains(&name.as_str()) {
                have = fold_content(conn, oid, have).await?;
            }
            let want = pairs(entry.grants);
            let listed = INSTALL_POLICIES
                .iter()
                .find(|(t, _)| *t == name)
                .map_or(&[][..], |(_, p)| *p);
            let want_policies: Vec<Policy> = listed
                .iter()
                .map(|(n, cmd, role, qual, chk)| {
                    (
                        (*n).to_owned(),
                        (*cmd).to_owned(),
                        true,
                        (*role).to_owned(),
                        (*qual).to_owned(),
                        (*chk).to_owned(),
                    )
                })
                .collect();
            let have_policies = policies_of(&parts.policies, oid, "org_id");
            if have_policies != want_policies {
                found.push(format!(
                    "{name}: policies {have_policies:?}, the install-wide list says {want_policies:?}"
                ));
            }
            if have != want {
                found.push(format!(
                    "{name}: grants {have:?}, the install-wide list says {want:?}"
                ));
            }
            continue;
        }
        // A tenant table. Its kind is what its `tenancy` policy reads; with no such policy (the policy line fails
        // it anyway) a `workspace_id` column decides, so the key checks still run.
        let ws_policy = row.try_get::<Option<bool>, _>("ws_policy")?;
        let workspace = ws_policy.unwrap_or(row.try_get::<bool, _>("has_ws")?);
        // A workspace key cannot hold a null workspace (`tenancy.md` section 4 rule 1); the one organization table
        // with a `workspace_id` (the outbox) has it nullable. So a `NOT NULL` one under an organization policy is a
        // workspace table made with the wrong kind: every workspace of the organization would read every other's.
        if ws_policy == Some(false) && row.try_get::<bool, _>("ws_not_null")? {
            found.push(format!(
                "{name}: a NOT NULL workspace_id under a tenancy policy that does not read krishiv.workspace_id"
            ));
        }
        let (kind, org_col) = if name == "organizations" {
            ("organization", "id")
        } else if workspace {
            ("workspace", "org_id")
        } else {
            ("organization", "org_id")
        };
        let tenancy: Vec<&str> = if workspace {
            vec![org_col, "workspace_id"]
        } else {
            vec![org_col]
        };
        if !(rls && forced) {
            found.push(format!(
                "{name}: not under enabled and forced row security (and not on the install-wide list)"
            ));
        }
        let positioned = POSITIONED.contains(&name.as_str());
        let key = if positioned {
            format!("{kind}+position")
        } else {
            kind.to_owned()
        };
        let want = helper.get(key.as_str());
        let mut have = policies_of(&parts.policies, oid, org_col);
        if OWNER_READ.contains(&name.as_str()) {
            let (n, cmd, role, qual) = OWNER_READ_POLICY;
            let owner = (
                n.to_owned(),
                cmd.to_owned(),
                true,
                role.to_owned(),
                qual.to_owned(),
                String::new(),
            );
            if let Some(i) = have.iter().position(|p| *p == owner) {
                have.remove(i);
            } else {
                found.push(format!(
                    "{name}: on OWNER_READ and without the owner's select-only {n} policy"
                ));
            }
        }
        if let Some((_, listed)) = OWNER_POLICIES.iter().find(|(t, _)| *t == name) {
            for (n, cmd, role, qual, chk) in *listed {
                let owner = (
                    (*n).to_owned(),
                    (*cmd).to_owned(),
                    true,
                    (*role).to_owned(),
                    (*qual).to_owned(),
                    (*chk).to_owned(),
                );
                if let Some(i) = have.iter().position(|p| *p == owner) {
                    have.remove(i);
                } else {
                    found.push(format!(
                        "{name}: on OWNER_POLICIES and without the owner's {n} policy {owner:?}"
                    ));
                }
            }
        }
        if Some(&have) != want.map(|h| &h.policies) {
            found.push(format!(
                "{name}: policies {have:?} are not the helper's for a {key} table"
            ));
        }
        let mut have = parts.grants.get(&oid).cloned().unwrap_or_default();
        if positioned {
            have = fold_content(conn, oid, have).await?;
        }
        let expected = want.map(|h| expected_grants(&name, &h.grants));
        if Some(&have) != expected.as_ref() {
            found.push(format!(
                "{name}: grants {have:?} are not the helper's for a {key} table with its listed lines {expected:?}"
            ));
        }
        key_shape(&parts, oid, &name, &tenancy, found);
        for u in parts.uniques.get(&oid).into_iter().flatten() {
            let index: String = u.try_get("name")?;
            let cols: Vec<String> = u.try_get("cols")?;
            let nullable: Vec<String> = u.try_get("nullable")?;
            let predicate: Option<String> = u.try_get("predicate")?;
            match CROSS_ORG_UNIQUE
                .iter()
                .find(|e| e.table == name && e.index == index)
            {
                Some(entry) => {
                    seen_indexes.insert(entry.index);
                    if cols != entry.columns {
                        found.push(format!(
                            "{name}.{index}: columns {cols:?}, the list says {:?}",
                            entry.columns
                        ));
                    }
                    if predicate.as_deref() != entry.predicate {
                        found.push(format!(
                            "{name}.{index}: predicate {predicate:?}, the list says {:?}",
                            entry.predicate
                        ));
                    }
                    if nullable.iter().any(|c| c != "host_label") {
                        found.push(format!(
                            "{name}.{index}: nullable columns {nullable:?} in a listed index"
                        ));
                    }
                }
                None => {
                    if let Some(col) = tenancy.iter().find(|t| !cols.iter().any(|c| c == *t)) {
                        found.push(format!("{name}.{index}: a unique index without {col}"));
                    }
                }
            }
        }
        for k in parts.keys.get(&oid).into_iter().flatten() {
            let target: String = k.try_get("target")?;
            let cols: Vec<String> = k.try_get("cols")?;
            let target_cols: Vec<String> = k.try_get("target_cols")?;
            let listed = CROSS_ORG_KEYS.iter().position(|e| {
                e.table == name
                    && e.target == target
                    && cols == e.columns
                    && target_cols == e.target_columns
            });
            if let Some(at) = listed {
                seen_keys.insert(at);
                continue;
            }
            let install_wide = INSTALL_WIDE.iter().any(|e| e.table == target)
                || !k.try_get::<bool, _>("target_rls")?;
            if install_wide {
                found.push(format!(
                    "{name}: a foreign key {cols:?} to the install-wide {target} {target_cols:?}, not on the list"
                ));
                continue;
            }
            // Each tenancy column must name the target's own, position by position: a key that carries `org_id`
            // but pairs it with the target's `id` lets a row name another organization's row.
            // An ordinary `workspace_id` (ORDINARY_WORKSPACE_ID) is not the target's tenancy column.
            let target_ws: bool = k.try_get::<bool, _>("target_ws")?
                && !ORDINARY_WORKSPACE_ID.contains(&target.as_str());
            let paired = |local: &str| {
                cols.iter()
                    .position(|c| c == local)
                    .and_then(|at| target_cols.get(at))
                    .map(String::as_str)
            };
            let target_org = if target == "organizations" {
                "id"
            } else {
                "org_id"
            };
            match paired(org_col) {
                None => found.push(format!(
                    "{name}: a foreign key to {target} without {org_col}"
                )),
                Some(t) if t != target_org => found.push(format!(
                    "{name}: a foreign key pairs {org_col} with {target}.{t}, not {target}.{target_org}"
                )),
                Some(_) => {}
            }
            let target_workspace = if target_ws {
                Some("workspace_id")
            } else if target == "workspaces" {
                Some("id")
            } else {
                None
            };
            match (paired("workspace_id"), target_workspace) {
                (None, Some("workspace_id")) if workspace => found.push(format!(
                    "{name}: a foreign key to {target} without workspace_id"
                )),
                (Some(t), want) if want != Some(t) => found.push(format!(
                    "{name}: a foreign key pairs workspace_id with {target}.{t}, not {}",
                    want.map_or_else(
                        || "a workspace column".to_owned(),
                        |w| format!("{target}.{w}")
                    )
                )),
                _ => {}
            }
        }
    }
    for entry in CROSS_ORG_UNIQUE {
        if !seen_indexes.contains(entry.index) {
            found.push(format!(
                "{}.{}: a listed index is missing",
                entry.table, entry.index
            ));
        }
    }
    for (list, tables) in [
        ("positioned", POSITIONED),
        ("ordinary-workspace_id", ORDINARY_WORKSPACE_ID),
    ] {
        for table in tables {
            if !rows
                .iter()
                .any(|r| r.try_get::<String, _>("name").is_ok_and(|n| n == *table))
            {
                found.push(format!("{table}: a table of the {list} list is missing"));
            }
        }
    }
    for (at, entry) in CROSS_ORG_KEYS.iter().enumerate() {
        if !seen_keys.contains(&at) {
            found.push(format!(
                "{}: the listed foreign key {:?} to {} {:?} is missing",
                entry.table, entry.columns, entry.target, entry.target_columns
            ));
        }
    }
    Ok(())
}

/// What [`tables`] reads of its tables, each part in one statement for all of them: one statement per table
/// and part was most of the check's time, and the fixtures run the check dozens of times.
struct Parts {
    grants: BTreeMap<i64, BTreeSet<(String, String)>>,
    policies: BTreeMap<i64, Vec<Policy>>,
    /// The nullable columns, by name.
    nullable: BTreeMap<i64, Vec<String>>,
    /// The primary key's columns, in key order.
    primary: BTreeMap<i64, Vec<String>>,
    /// The unique indexes, by name.
    uniques: BTreeMap<i64, Vec<PgRow>>,
    /// The foreign keys, by target and columns.
    keys: BTreeMap<i64, Vec<PgRow>>,
}

impl Parts {
    async fn read(conn: &mut PgConnection, oids: &[i64]) -> Result<Self, sqlx::Error> {
        let nullable = sqlx::query(
            "SELECT a.attrelid::bigint AS oid, a.attname::text AS name FROM pg_attribute a \
             WHERE a.attrelid = ANY ($1::bigint[]::oid[]) AND a.attnum > 0 AND NOT a.attnotnull ORDER BY 2",
        )
        .bind(oids)
        .fetch_all(&mut *conn)
        .await?;
        let primary = sqlx::query(
            "SELECT x.indrelid::bigint AS oid, \
                    ARRAY(SELECT a.attname::text FROM unnest(x.indkey) WITH ORDINALITY k(attnum, n) \
                          JOIN pg_attribute a ON a.attrelid = x.indrelid AND a.attnum = k.attnum \
                          WHERE k.n <= x.indnkeyatts ORDER BY k.n) AS cols \
             FROM pg_index x WHERE x.indrelid = ANY ($1::bigint[]::oid[]) AND x.indisprimary",
        )
        .bind(oids)
        .fetch_all(&mut *conn)
        .await?;
        let uniques = sqlx::query(
            "SELECT x.indrelid::bigint AS oid, i.relname::text AS name, \
                    ARRAY(SELECT a.attname::text FROM unnest(x.indkey) WITH ORDINALITY k(attnum, n) \
                          JOIN pg_attribute a ON a.attrelid = x.indrelid AND a.attnum = k.attnum \
                          WHERE k.n <= x.indnkeyatts ORDER BY k.n) AS cols, \
                    ARRAY(SELECT a.attname::text FROM unnest(x.indkey) WITH ORDINALITY k(attnum, n) \
                          JOIN pg_attribute a ON a.attrelid = x.indrelid AND a.attnum = k.attnum \
                          WHERE k.n <= x.indnkeyatts AND NOT a.attnotnull ORDER BY 1) AS nullable, \
                    pg_get_expr(x.indpred, x.indrelid) AS predicate \
             FROM pg_index x JOIN pg_class i ON i.oid = x.indexrelid \
             WHERE x.indrelid = ANY ($1::bigint[]::oid[]) AND x.indisunique ORDER BY 2",
        )
        .bind(oids)
        .fetch_all(&mut *conn)
        .await?;
        let keys = sqlx::query(
            "SELECT k.conrelid::bigint AS oid, r.relname::text AS target, r.relrowsecurity AS target_rls, \
                    EXISTS (SELECT 1 FROM pg_attribute a WHERE a.attrelid = r.oid AND a.attname = 'workspace_id' \
                            AND NOT a.attisdropped) AS target_ws, \
                    ARRAY(SELECT a.attname::text FROM unnest(k.conkey) WITH ORDINALITY u(attnum, n) \
                          JOIN pg_attribute a ON a.attrelid = k.conrelid AND a.attnum = u.attnum \
                          ORDER BY u.n) AS cols, \
                    ARRAY(SELECT a.attname::text FROM unnest(k.confkey) WITH ORDINALITY u(attnum, n) \
                          JOIN pg_attribute a ON a.attrelid = k.confrelid AND a.attnum = u.attnum \
                          ORDER BY u.n) AS target_cols \
             FROM pg_constraint k JOIN pg_class r ON r.oid = k.confrelid \
             WHERE k.conrelid = ANY ($1::bigint[]::oid[]) AND k.contype = 'f' ORDER BY 2, 5",
        )
        .bind(oids)
        .fetch_all(&mut *conn)
        .await?;
        let mut parts = Self {
            grants: grants(conn, oids).await?,
            policies: policies(conn, oids).await?,
            nullable: BTreeMap::new(),
            primary: BTreeMap::new(),
            uniques: by_table(uniques)?,
            keys: by_table(keys)?,
        };
        for row in nullable {
            let columns = parts.nullable.entry(row.try_get("oid")?).or_default();
            columns.push(row.try_get("name")?);
        }
        for row in primary {
            parts
                .primary
                .insert(row.try_get("oid")?, row.try_get("cols")?);
        }
        Ok(parts)
    }
}

/// Rows under their `oid` column, in the order read.
fn by_table(rows: Vec<PgRow>) -> Result<BTreeMap<i64, Vec<PgRow>>, sqlx::Error> {
    let mut out: BTreeMap<i64, Vec<PgRow>> = BTreeMap::new();
    for row in rows {
        out.entry(row.try_get("oid")?).or_default().push(row);
    }
    Ok(out)
}

/// .1: the tenancy columns are `NOT NULL` and lead the primary key, in order.
fn key_shape(parts: &Parts, oid: i64, name: &str, tenancy: &[&str], found: &mut Vec<String>) {
    for col in parts.nullable.get(&oid).into_iter().flatten() {
        if tenancy.contains(&col.as_str()) {
            found.push(format!("{name}.{col}: a tenancy column that is nullable"));
        }
    }
    match parts.primary.get(&oid) {
        None => found.push(format!("{name}: a tenant table without a primary key")),
        Some(cols)
            if !cols
                .iter()
                .map(String::as_str)
                .take(tenancy.len())
                .eq(tenancy.iter().copied()) =>
        {
            found.push(format!(
                "{name}: the primary key {cols:?} does not lead with {tenancy:?}"
            ));
        }
        Some(_) => {}
    }
}

/// Partitions (none today; each must be under enabled and forced row security with no policy and no grant) and
/// views.
async fn partitions_and_views(
    conn: &mut PgConnection,
    found: &mut Vec<String>,
) -> Result<(), sqlx::Error> {
    let partitions = sqlx::query_scalar::<_, String>(
        "SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND c.relispartition AND c.relkind IN ('r', 'p') \
           AND (NOT c.relrowsecurity OR NOT c.relforcerowsecurity OR c.relacl IS NOT NULL \
                OR EXISTS (SELECT 1 FROM pg_attribute a WHERE a.attrelid = c.oid AND a.attacl IS NOT NULL) \
                OR EXISTS (SELECT 1 FROM pg_policy p WHERE p.polrelid = c.oid)) ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await?;
    for p in partitions {
        found.push(format!(
            "{p}: a partition not enabled and forced, or with a policy or a grant"
        ));
    }
    let views = sqlx::query_scalar::<_, String>(
        "SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND c.relkind = 'v' \
           AND NOT coalesce('security_invoker=true' = ANY (c.reloptions), false) ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await?;
    for v in views {
        found.push(format!("{v}: a view without security_invoker"));
    }
    Ok(())
}

/// The list of day-partitioned record tables: a table partitioned by range with no row in
/// `records_partitioned_tables`, a row naming no such table or a column it lacks, and an export cursor other
/// than `none` on a table with no `position` column (a drop would meet `undefined_column`).
async fn partitioned_record_tables(
    conn: &mut PgConnection,
    found: &mut Vec<String>,
) -> Result<(), sqlx::Error> {
    let unlisted = sqlx::query_scalar::<_, String>(
        "SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_partitioned_table pt ON pt.partrelid = c.oid \
         WHERE n.nspname = 'public' AND NOT c.relispartition AND pt.partstrat = 'r' \
           AND NOT EXISTS (SELECT 1 FROM records_partitioned_tables r WHERE r.tbl = c.relname::text) ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await?;
    for t in unlisted {
        found.push(format!(
            "{t}: partitioned by range and not in records_partitioned_tables"
        ));
    }
    let rows = sqlx::query(
        "SELECT r.tbl, \
                EXISTS (SELECT 1 FROM pg_partitioned_table pt JOIN pg_class c ON c.oid = pt.partrelid \
                        JOIN pg_namespace n ON n.oid = c.relnamespace \
                        WHERE n.nspname = 'public' AND c.relname::text = r.tbl AND pt.partstrat = 'r' \
                          AND pt.partnatts = 1 \
                          AND (SELECT a.attname FROM pg_attribute a \
                               WHERE a.attrelid = c.oid AND a.attnum = pt.partattrs[0]) = r.partition_column) \
                    AS partitioned, \
                r.export_cursor = 'none' OR EXISTS (SELECT 1 FROM pg_attribute a \
                    WHERE a.attrelid = to_regclass(format('public.%I', r.tbl)) AND a.attname = 'position' \
                      AND NOT a.attisdropped) AS cursor_ok \
         FROM records_partitioned_tables r ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await?;
    for r in &rows {
        let tbl: String = r.try_get("tbl")?;
        if !r.try_get::<bool, _>("partitioned")? {
            found.push(format!(
                "{tbl}: listed in records_partitioned_tables but not partitioned by range on its partition_column"
            ));
        }
        if !r.try_get::<bool, _>("cursor_ok")? {
            found.push(format!("{tbl}: an export cursor and no position column"));
        }
    }
    retention_defaults(conn, found).await
}

/// Every plan `organizations_plan_check` allows has a `records_retention_defaults` row per class, and `install` one
/// for `audit` (`tenancy.md` section 4 rule 5): a plan without one keeps that class's rows for good. The plans are
/// read from the constraint, so a new plan without its rows fails.
async fn retention_defaults(
    conn: &mut PgConnection,
    found: &mut Vec<String>,
) -> Result<(), sqlx::Error> {
    let present: bool =
        sqlx::query_scalar("SELECT to_regclass('public.records_retention_defaults') IS NOT NULL")
            .fetch_one(&mut *conn)
            .await?;
    if !present {
        return Ok(());
    }
    let constraint: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_constraint c \
                        WHERE c.conrelid = 'public.organizations'::regclass AND c.conname = 'organizations_plan_check')",
    )
    .fetch_one(&mut *conn)
    .await?;
    if !constraint {
        found.push("organizations: no organizations_plan_check".to_owned());
    }
    let missing = sqlx::query(
        "WITH plans AS ( \
             SELECT (regexp_matches(pg_get_constraintdef(c.oid), '''([^'']+)''', 'g'))[1] AS plan \
             FROM pg_constraint c \
             WHERE c.conrelid = 'public.organizations'::regclass AND c.conname = 'organizations_plan_check' \
         ), need AS ( \
             SELECT p.plan, k.class FROM plans p \
             CROSS JOIN (VALUES ('audit'), ('history'), ('usage'), ('samples')) k (class) \
             UNION ALL SELECT 'install', 'audit' \
         ) \
         SELECT n.plan, n.class FROM need n \
         WHERE NOT EXISTS (SELECT 1 FROM records_retention_defaults d WHERE d.plan = n.plan AND d.class = n.class) \
         ORDER BY 1, 2",
    )
    .fetch_all(&mut *conn)
    .await?;
    for r in &missing {
        let plan: String = r.try_get("plan")?;
        let class: String = r.try_get("class")?;
        found.push(format!(
            "records_retention_defaults: no row for plan {plan}, class {class}"
        ));
    }
    Ok(())
}

/// Every function of `public`: owner, fixed `search_path`, leakproof, definer list and `EXECUTE` holders.
async fn functions(conn: &mut PgConnection, found: &mut Vec<String>) -> Result<(), sqlx::Error> {
    let rows = sqlx::query(
        "SELECT p.oid::regprocedure::text AS name, p.prosecdef AS definer, p.proleakproof AS leakproof, \
                pg_get_userbyid(p.proowner)::text AS owner, \
                (SELECT substr(c, 13) FROM unnest(p.proconfig) c WHERE c LIKE 'search\\_path=%') AS search_path, \
                ARRAY(SELECT CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE pg_get_userbyid(a.grantee)::text END \
                      FROM aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) a \
                      WHERE a.privilege_type = 'EXECUTE' AND a.grantee <> p.proowner ORDER BY 1) AS holders \
         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = 'public' ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut seen = BTreeSet::new();
    for f in &rows {
        let name: String = f.try_get("name")?;
        let definer: bool = f.try_get("definer")?;
        let holders: Vec<String> = f.try_get("holders")?;
        let owner: String = f.try_get("owner")?;
        let search_path: Option<String> = f.try_get("search_path")?;
        // A leakproof function may run before a policy's qualifier; none of ours is one.
        if f.try_get::<bool, _>("leakproof")? {
            found.push(format!("{name}: leakproof"));
        }
        if owner != Role::Owner.name() {
            found.push(format!("{name}: owned by {owner}, not the migration owner"));
        }
        // Exactly the fixed path: unnamed, `pg_temp` is searched first for tables, and any role may make a
        // temporary table; a path without `pg_catalog` or `public` names objects anyone may shadow.
        let path: Option<Vec<&str>> = search_path
            .as_deref()
            .map(|p| p.split(',').map(str::trim).collect());
        if path.as_deref() != Some(&SEARCH_PATH[..]) {
            found.push(format!(
                "{name}: search_path {search_path:?} is not pg_catalog, public, pg_temp"
            ));
        }
        match DEFINER_FUNCTIONS.iter().find(|(n, _)| *n == name) {
            Some((listed, role)) => {
                seen.insert(*listed);
                if !definer || holders != [(*role).to_owned()] {
                    found.push(format!(
                        "{name}: definer {definer}, EXECUTE {holders:?}; the list says {role} only"
                    ));
                }
            }
            None if definer => found.push(format!("{name}: SECURITY DEFINER and not on the list")),
            None if !holders.is_empty() => {
                found.push(format!("{name}: EXECUTE held by {holders:?}"));
            }
            None => {}
        }
    }
    for (listed, _) in DEFINER_FUNCTIONS {
        if !seen.contains(listed) {
            found.push(format!("{listed}: a listed definer function is missing"));
        }
    }
    Ok(())
}

/// Policies `TO` any role but the two; memberships and attributes of the five; `CREATE` on schema `public`.
async fn policies_and_roles(
    conn: &mut PgConnection,
    found: &mut Vec<String>,
) -> Result<(), sqlx::Error> {
    let stray = sqlx::query_scalar::<_, String>(
        "SELECT c.relname::text || '.' || p.polname::text FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND (EXISTS ( \
             SELECT 1 FROM pg_roles r WHERE r.oid = ANY (p.polroles) \
             AND r.rolname NOT IN ('krishiv_platform_app', 'krishiv_platform_xorg') \
             AND NOT (r.rolname = 'krishiv_platform_position' AND c.relname = ANY ($1)) \
             AND NOT (c.relname::text || '.' || p.polname::text = ANY ($2)) \
             AND NOT (r.rolname = 'krishiv_platform_owner' AND p.polname = $3 AND c.relname = ANY ($4))) \
            OR 0 = ANY (p.polroles)) ORDER BY 1",
    )
    .bind(POSITIONED.to_vec())
    .bind(
        INSTALL_POLICIES
            .iter()
            .chain(OWNER_POLICIES)
            .flat_map(|(t, ps)| ps.iter().map(move |p| format!("{t}.{}", p.0)))
            .collect::<Vec<_>>(),
    )
    .bind(OWNER_READ_POLICY.0)
    .bind(OWNER_READ.to_vec())
    .fetch_all(&mut *conn)
    .await?;
    for s in stray {
        found.push(format!(
            "{s}: a policy for a role other than the application and cross-organization roles"
        ));
    }

    // "Cannot SET ROLE" holds because none of the five is a member of another role: NOINHERIT does not
    // stop a SET ROLE to a granted role. Only `member` is read: from Postgres 16 a CREATEROLE admin that
    // ran the bootstrap is made a member of each role it created, outside the five.
    let memberships = sqlx::query_scalar::<_, String>(
        "SELECT pg_get_userbyid(m.member)::text || ' in ' || pg_get_userbyid(m.roleid)::text \
         FROM pg_auth_members m WHERE pg_get_userbyid(m.member) = ANY ($1) ORDER BY 1",
    )
    .bind(Role::ALL.map(Role::name).to_vec())
    .fetch_all(&mut *conn)
    .await?;
    for m in memberships {
        found.push(format!("{m}: a role membership of one of the five"));
    }
    // The attributes the store and `migrate()` refuse; memberships are named in full above, so their summary
    // line is left out here.
    for fault in krishiv_platform_store::roles::role_faults(&mut *conn).await? {
        if !fault.ends_with(": a member of another role") {
            found.push(fault);
        }
    }
    // No role but the migration owner may create in schema public (finding 2; the first migration revokes it).
    let creators = sqlx::query_scalar::<_, String>(
        "SELECT r.name FROM unnest($1::text[]) AS r(name) \
         WHERE r.name <> 'krishiv_platform_owner' AND has_schema_privilege(r.name, 'public', 'CREATE') ORDER BY 1",
    )
    .bind(Role::ALL.map(Role::name).to_vec())
    .fetch_all(&mut *conn)
    .await?;
    for r in creators {
        found.push(format!("{r}: may create in schema public"));
    }
    Ok(())
}

/// The grants a tenant table must have: the helper's for its kind, its column list of [`XORG_SELECT`] in place
/// of the cross-organization role's table `SELECT`, and its entries of [`XORG_GRANTS`] and [`XORG_COLUMN_GRANTS`].
fn expected_grants(table: &str, helper: &BTreeSet<(String, String)>) -> BTreeSet<(String, String)> {
    let mut out = helper.clone();
    if let Some((_, columns)) = XORG_SELECT.iter().find(|(t, _)| *t == table) {
        out.remove(&(XORG.to_owned(), "SELECT".to_owned()));
        out.extend(
            columns
                .iter()
                .map(|c| (XORG.to_owned(), format!("SELECT ({c})"))),
        );
    }
    out.extend(
        POSITION_SELECT
            .iter()
            .filter(|(t, _)| *t == table)
            .map(|(_, c)| (POSITION.to_owned(), format!("SELECT ({c})"))),
    );
    out.extend(
        XORG_GRANTS
            .iter()
            .filter(|g| g.table == table)
            .map(|g| (XORG.to_owned(), g.privilege.to_owned())),
    );
    out.extend(
        XORG_COLUMN_GRANTS
            .iter()
            .filter(|g| g.table == table)
            .flat_map(|g| {
                g.columns
                    .iter()
                    .map(move |c| (XORG.to_owned(), format!("{} ({c})", g.privilege)))
            }),
    );
    out
}

/// The helper is compared with itself on every table, so what it writes is pinned here: a helper changed back to
/// `FOR ALL`, `USING (true)` or a write grant, in a migration that also remakes every table with it, would
/// otherwise pass on all of them at once. Also: exactly one `tenancy_apply`, with the five-argument signature;
/// and every [`XORG_GRANTS`], [`XORG_COLUMN_GRANTS`], [`XORG_SELECT`], [`OWNER_POLICIES`] and [`POSITION_SELECT`]
/// entry names a tenant table that exists.
async fn helper_pinned(
    conn: &mut PgConnection,
    helper: &BTreeMap<&'static str, Helper>,
    found: &mut Vec<String>,
) -> Result<(), sqlx::Error> {
    let roles = format!("{APP},{XORG}");
    // `tenancy_apply`'s own output only: a `+position` scratch table also carries `position_apply`'s pair and
    // grants, which the table checks compare with that function's output.
    for (kind, h) in helper.iter().filter(|(k, _)| !k.ends_with("+position")) {
        let cond = if *kind == "workspace" {
            WS_COND
        } else {
            ORG_COND
        };
        let tenancy = h.policies.iter().find(|p| p.0 == "tenancy");
        if tenancy.is_none_or(|p| p.1 != "*" || !p.2 || p.3 != roles || p.4 != cond || p.5 != cond)
        {
            found.push(format!(
                "tenancy_apply: the {kind} tenancy policy {tenancy:?} is not permissive, for all commands, TO \
                 {roles}, USING and WITH CHECK {cond}"
            ));
        }
        let cross: Policy = (
            "cross_org".to_owned(),
            "r".to_owned(),
            true,
            XORG.to_owned(),
            CROSS_ORG_QUAL.to_owned(),
            String::new(),
        );
        if h.policies.len() != 2 || !h.policies.contains(&cross) {
            found.push(format!(
                "tenancy_apply: the {kind} policies {:?} are not tenancy and a select-only cross_org with no \
                 holder set",
                h.policies
            ));
        }
        let mut want: BTreeSet<(String, String)> = ["SELECT", "INSERT", "UPDATE", "DELETE"]
            .iter()
            .map(|p| (APP.to_owned(), (*p).to_owned()))
            .collect();
        want.insert((XORG.to_owned(), "SELECT".to_owned()));
        if *kind == "workspace" {
            want.insert((XORG.to_owned(), "DELETE".to_owned()));
        }
        if h.grants != want {
            found.push(format!(
                "tenancy_apply: the {kind} grants {:?} are not {want:?}",
                h.grants
            ));
        }
    }
    let helpers = sqlx::query_scalar::<_, String>(
        "SELECT p.oid::regprocedure::text FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = 'public' AND p.proname = 'tenancy_apply' ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await?;
    if helpers != [HELPER] {
        found.push(format!(
            "tenancy_apply: the functions {helpers:?}, not exactly {HELPER}"
        ));
    }
    let listed: BTreeSet<&str> = XORG_GRANTS
        .iter()
        .map(|g| g.table)
        .chain(XORG_COLUMN_GRANTS.iter().map(|g| g.table))
        .chain(XORG_SELECT.iter().map(|(t, _)| *t))
        .chain(OWNER_POLICIES.iter().map(|(t, _)| *t))
        .chain(POSITION_SELECT.iter().map(|(t, _)| *t))
        .collect();
    for table in listed {
        let present: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = 'public' AND c.relname = $1 AND p.polname = 'tenancy')",
        )
        .bind(table)
        .fetch_one(&mut *conn)
        .await?;
        if !present {
            found.push(format!(
                "{table}: listed in XORG_GRANTS, XORG_COLUMN_GRANTS, XORG_SELECT, OWNER_POLICIES or POSITION_SELECT \
                 and not a tenant table"
            ));
        }
    }
    Ok(())
}

fn pairs(list: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    list.iter()
        .map(|(r, p)| ((*r).to_owned(), (*p).to_owned()))
        .collect()
}

/// Table- and column-level privileges of every role but the owner on each of `oids`; `PUBLIC` by that name.
async fn grants(
    conn: &mut PgConnection,
    oids: &[i64],
) -> Result<BTreeMap<i64, BTreeSet<(String, String)>>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT c.oid::bigint AS oid, CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE pg_get_userbyid(a.grantee)::text END AS role, \
                a.privilege_type::text || CASE WHEN a.is_grantable THEN ' WITH GRANT OPTION' ELSE '' END \
                    AS privilege \
         FROM pg_class c, aclexplode(c.relacl) a \
         WHERE c.oid = ANY ($1::bigint[]::oid[]) AND a.grantee <> c.relowner \
         UNION ALL \
         SELECT c.oid::bigint, CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE pg_get_userbyid(a.grantee)::text END, \
                a.privilege_type::text || ' (' || t.attname::text || ')' \
                    || CASE WHEN a.is_grantable THEN ' WITH GRANT OPTION' ELSE '' END \
         FROM pg_attribute t JOIN pg_class c ON c.oid = t.attrelid, aclexplode(t.attacl) a \
         WHERE t.attrelid = ANY ($1::bigint[]::oid[]) AND t.attacl IS NOT NULL AND a.grantee <> c.relowner",
    )
    .bind(oids)
    .fetch_all(&mut *conn)
    .await?;
    let mut out: BTreeMap<i64, BTreeSet<(String, String)>> = BTreeMap::new();
    for r in &rows {
        let held = out.entry(r.try_get("oid")?).or_default();
        held.insert((r.try_get("role")?, r.try_get("privilege")?));
    }
    Ok(out)
}

/// Name, command, permissive or restrictive, roles, `USING` and `WITH CHECK`.
type Policy = (String, String, bool, String, String, String);

/// The policies of each of `oids`, by name, as Postgres writes them.
async fn policies(
    conn: &mut PgConnection,
    oids: &[i64],
) -> Result<BTreeMap<i64, Vec<Policy>>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT polrelid::bigint AS oid, polname::text AS name, polcmd::text AS cmd, polpermissive AS permissive, \
                ARRAY(SELECT rolname::text FROM pg_roles WHERE oid = ANY (polroles) ORDER BY 1) AS roles, \
                coalesce(pg_get_expr(polqual, polrelid), '') AS qual, \
                coalesce(pg_get_expr(polwithcheck, polrelid), '') AS chk \
         FROM pg_policy WHERE polrelid = ANY ($1::bigint[]::oid[]) ORDER BY 2",
    )
    .bind(oids)
    .fetch_all(&mut *conn)
    .await?;
    let mut out: BTreeMap<i64, Vec<Policy>> = BTreeMap::new();
    for p in &rows {
        let roles: Vec<String> = p.try_get("roles")?;
        out.entry(p.try_get("oid")?).or_default().push((
            p.try_get("name")?,
            p.try_get("cmd")?,
            p.try_get("permissive")?,
            roles.join(","),
            p.try_get("qual")?,
            p.try_get("chk")?,
        ));
    }
    Ok(out)
}

/// One table's policies, with its tenancy column written as `<org>` where a policy compares it.
fn policies_of(all: &BTreeMap<i64, Vec<Policy>>, oid: i64, org_col: &str) -> Vec<Policy> {
    let org = format!("({org_col} = ");
    all.get(&oid)
        .into_iter()
        .flatten()
        .cloned()
        .map(|mut p| {
            p.4 = p.4.replace(&org, "(<org> = ");
            p.5 = p.5.replace(&org, "(<org> = ");
            p
        })
        .collect()
}

/// The columns the relay alone writes on a positioned table.
pub const RELAY_COLUMNS: [&str; 3] = ["insert_order", "position", "positioned_at"];

/// A positioned table's application role may insert exactly its content columns (every column but
/// [`RELAY_COLUMNS`]), which differ per table: that set of column grants is written as one `INSERT (<content>)`, so
/// the comparison with the helper's scratch table holds. Any other set is left as it is and fails the comparison.
async fn fold_content(
    conn: &mut PgConnection,
    oid: i64,
    grants: BTreeSet<(String, String)>,
) -> Result<BTreeSet<(String, String)>, sqlx::Error> {
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT attname::text FROM pg_attribute WHERE attrelid = $1::bigint::oid AND attnum > 0 \
         AND NOT attisdropped ORDER BY attnum",
    )
    .bind(oid)
    .fetch_all(&mut *conn)
    .await?;
    let mut folded = grants;
    for role in [APP, XORG] {
        let content: BTreeSet<(String, String)> = columns
            .iter()
            .filter(|c| !RELAY_COLUMNS.contains(&c.as_str()))
            .map(|c| (role.to_owned(), format!("INSERT ({c})")))
            .collect();
        if content.is_subset(&folded) {
            folded = folded.difference(&content).cloned().collect();
            folded.insert((role.to_owned(), "INSERT (<content>)".to_owned()));
        }
    }
    Ok(folded)
}

/// What the helper writes for one kind of table.
#[derive(Debug)]
struct Helper {
    policies: Vec<Policy>,
    grants: BTreeSet<(String, String)>,
}

/// What the helpers write for each kind, read back from four scratch tables in a rolled-back transaction: a
/// workspace and an organization table, each without and with `position_apply`. All five arguments of
/// `tenancy_apply` are passed, so a leftover overload with fewer cannot make the call ambiguous (it fails its own
/// line).
async fn helper_output(
    conn: &mut PgConnection,
) -> Result<BTreeMap<&'static str, Helper>, sqlx::Error> {
    let mut tx = conn.begin().await?;
    tx.execute(
        "CREATE TABLE krishiv_check_ws (org_id uuid, workspace_id uuid, id uuid); \
         CREATE TABLE krishiv_check_org (org_id uuid, id uuid); \
         CREATE TABLE krishiv_check_ws_pos (org_id uuid, workspace_id uuid, id uuid, insert_order bigint, \
                                            position bigint, positioned_at timestamptz); \
         CREATE TABLE krishiv_check_org_pos (org_id uuid, id uuid, insert_order bigint, position bigint, \
                                             positioned_at timestamptz); \
         SELECT tenancy_apply('krishiv_check_ws', 'workspace', 'org_id', ARRAY['table'], NULL); \
         SELECT tenancy_apply('krishiv_check_org', 'organization', 'org_id', ARRAY['table'], NULL); \
         SELECT tenancy_apply('krishiv_check_ws_pos', 'workspace', 'org_id', ARRAY['table'], NULL), \
                position_apply('krishiv_check_ws_pos'); \
         SELECT tenancy_apply('krishiv_check_org_pos', 'organization', 'org_id', ARRAY['table'], NULL), \
                position_apply('krishiv_check_org_pos');",
    )
    .await?;
    let mut out = BTreeMap::new();
    for (kind, table) in [
        ("workspace", "krishiv_check_ws"),
        ("organization", "krishiv_check_org"),
        ("workspace+position", "krishiv_check_ws_pos"),
        ("organization+position", "krishiv_check_org_pos"),
    ] {
        let oid: i64 = sqlx::query_scalar("SELECT $1::regclass::oid::bigint")
            .bind(table)
            .fetch_one(&mut *tx)
            .await?;
        let mut grants = grants(&mut tx, &[oid])
            .await?
            .remove(&oid)
            .unwrap_or_default();
        if kind.ends_with("+position") {
            grants = fold_content(&mut tx, oid, grants).await?;
        }
        let helper = Helper {
            policies: policies_of(&policies(&mut tx, &[oid]).await?, oid, "org_id"),
            grants,
        };
        out.insert(kind, helper);
    }
    tx.rollback().await?;
    Ok(out)
}
