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
//!   scratch table, rolled back, plus the table's entries of [`XORG_GRANTS`], [`XORG_COLUMN_GRANTS`],
//!   [`XORG_SELECT`] and [`APP_KEEPS`], and the owner's policies of [`OWNER_POLICIES`]), its tenancy
//!   columns `NOT NULL` and leading its primary key; a table is a workspace table when its `tenancy` policy reads
//!   `krishiv.workspace_id`, not because it has a `workspace_id` column, and a table with a `NOT NULL`
//!   `workspace_id` whose `tenancy` policy does not read it fails (made as an organization table by mistake),
//!   unless it is on [`ORDINARY_WORKSPACE_ID`]; a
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
//! - a table partitioned by range neither in `records_partitioned_tables` nor on [`OWN_PARTITIONS`], a listed table not partitioned by range on its
//!   `partition_column`, and an export cursor on a table with no `position` column; a plan of
//!   `organizations_plan_check` with no `records_retention_defaults` row for some class, or `install` with none for
//!   `audit`;
//! - a view without `security_invoker`;
//! - a function not owned by the migration owner, or whose `search_path` is not exactly `pg_catalog, public,
//!   pg_temp`; one that
//!   is `SECURITY DEFINER` and not on [`DEFINER_FUNCTIONS`] (matched by signature), or whose `EXECUTE` holders
//!   differ from its entry, or an entry with no function; the same for the plain functions of [`INVOKER_HELPERS`];
//!   any other function of ours that a role may execute; a leakproof one;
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
use sqlx::{PgConnection, Row};

mod helper;

use helper::{
    Helper, Policy, fold_content, grants, helper_output, helper_pinned, pairs, policies,
    policies_of,
};

mod webhooks;
mod xorg_grants;
pub use xorg_grants::{XORG_GRANTS, XorgGrant};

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
    // Backups are of the whole install. The application role asks for one by hand and edits the schedule; the backup
    // worker, as the cross-organization role, does the rest.
    InstallWide {
        table: "backup_schedule",
        row_security: false,
        grants: &[
            (APP, "SELECT"),
            (APP, "UPDATE (enabled)"),
            (APP, "UPDATE (cron)"),
            (APP, "UPDATE (timezone)"),
            (APP, "UPDATE (keep)"),
            (APP, "UPDATE (target)"),
            (APP, "UPDATE (next_at)"),
            (APP, "UPDATE (version)"),
            (APP, "UPDATE (updated_at)"),
            (APP, "UPDATE (updated_by)"),
            (XORG, "SELECT"),
            (XORG, "UPDATE (next_at)"),
        ],
    },
    InstallWide {
        table: "backups",
        row_security: false,
        grants: &[
            (APP, "SELECT"),
            (APP, "INSERT (id)"),
            (APP, "INSERT (target)"),
            (APP, "INSERT (requested_by)"),
            (XORG, "SELECT"),
            (XORG, "INSERT"),
            (XORG, "UPDATE"),
            (XORG, "DELETE"),
        ],
    },
    InstallWide {
        table: "restore_epoch",
        row_security: false,
        grants: &[(APP, "SELECT"), (XORG, "SELECT")],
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
    // The starts of every tenant's computes share one queue and one admission row (T8 RT-2, K2.2): no role reads or
    // writes either, only the `compute_start_*` definer functions.
    // The vCPUs of each size of the install, read by the start of a compute (PL7).
    InstallWide {
        table: "compute_size_vcpus",
        row_security: false,
        grants: &[(APP, "SELECT")],
    },
    InstallWide {
        table: "compute_admission",
        row_security: false,
        grants: &[],
    },
    InstallWide {
        table: "compute_start_queue",
        row_security: false,
        grants: &[],
    },
    InstallWide {
        table: "endpoint_labels",
        row_security: false,
        grants: &[(APP, "INSERT"), (XORG, "SELECT")],
    },
    // Since when each source of lineage is recorded on this install (LI-1a): a fact about the version that runs, no
    // tenant's data.
    InstallWide {
        table: "lineage_writers",
        row_security: false,
        grants: &[(APP, "INSERT"), (APP, "SELECT"), (XORG, "INSERT")],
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
            // The backup worker's entries.
            (XORG, "INSERT (action)"),
            (XORG, "INSERT (at)"),
            (XORG, "INSERT (details)"),
            (XORG, "INSERT (id)"),
            (XORG, "INSERT (object_id)"),
            (XORG, "INSERT (object_kind)"),
            (XORG, "INSERT (outcome)"),
            (XORG, "INSERT (reason_class)"),
            (XORG, "INSERT (source)"),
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
/// `install_audit_records` has six: the application role's and the migration owner's insert-only (the second for
/// `install_denial_sweep()`'s summaries), the cross-organization role's select-only and its insert of the backup
/// worker's three actions, and the relay's pair.
pub const INSTALL_POLICIES: &[(&str, &[ListedPolicy])] = &[(
    "install_audit_records",
    &[
        ("app_insert", "a", APP, "", "true"),
        (
            "backup_worker_insert",
            "a",
            XORG,
            "",
            "((source = 'platform'::text) AND (action = ANY (ARRAY['backup.expire'::text, 'backup.finish'::text, \
             'backup.restore'::text])))",
        ),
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
/// outbox's events of a workspace and of the organization share one table, and a stream filters by it; a consent names
/// the one workspace its tokens are for, and signing out everywhere ends a person's consents in all of them at once).
/// Any other table with a `workspace_id` column is a workspace table.
pub const ORDINARY_WORKSPACE_ID: &[&str] = &["outbox", "oauth_consents"];

/// The tenant tables the migration owner reads (the partition definer functions run as the owner, and forced row
/// security applies to it): each has, besides the helper's two, exactly [`OWNER_READ_POLICY`]. No other table has a
/// policy for the owner but `install_audit_records`'s insert and those of [`OWNER_POLICIES`].
pub const OWNER_READ: &[&str] = &[
    // `compute_report_token_find()` looks a delivery's token up by its hash, before there is an organization.
    "compute_report_tokens",
    // `org_running_vcpus()` sums the organization's running computes across its workspaces, and
    // `compute_report_token_find()` reads whether a token's compute is a live registered one.
    "computes",
    "legal_holds",
    "org_audit_exports",
    "org_retention_settings",
    "organizations",
    "retention_settings",
    "system_exports",
    "vended_keys",
];

/// The owner's select-only policy on each table of [`OWNER_READ`]: name, command, its one role, `USING`.
pub const OWNER_READ_POLICY: (&str, &str, &str, &str) = ("owner_read", "r", OWNER, "true");

/// The migration owner's policies on a tenant table besides the helper's two, exactly, for a definer function that
/// writes it (forced row security binds the owner, which has no `BYPASSRLS`). Each reaches the holder's rows only,
/// with tenancy's own expression ([`WS_COND`]) or, on `grants`, the lapsed ones of the holder's organization
/// ([`LAPSED_COND`]), so an unset setting reaches none. `query_history`: `query_history_rewrite()`, the ingest loop's
/// fill and replace; `query_history_platform_end()` reads through the select.
pub const OWNER_POLICIES: &[(&str, &[ListedPolicy])] = &[
    // `grants_lapse()`, `principals_lapsed_grants()` and `grants_lapsed_key()` remove lapsed grants.
    (
        "grants",
        &[
            ("owner_delete", "d", OWNER, LAPSED_COND, ""),
            ("owner_select", "r", OWNER, LAPSED_COND, ""),
        ],
    ),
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
    // `usage_late_record()`, the trigger on `query_history`, runs as the owner whoever writes the history (CO-1).
    (
        "usage_late_records",
        &[("owner_insert", "a", OWNER, "", WS_COND)],
    ),
    // `query_history_end()` and `query_history_rewrite()` queue a diagnosis as the owner (OP-1 piece 6).
    (
        "query_diagnoses_due",
        &[("owner_insert", "a", OWNER, "", WS_COND)],
    ),
];

/// The restrictive policies on a tenant table, exactly: each narrows `tenancy` for the application role. `grants`: a
/// grant past its end is not read.
pub const RESTRICTIVE_POLICIES: &[(&str, &[ListedPolicy])] = &[(
    "grants",
    &[(
        "unexpired",
        "r",
        APP,
        "((expires_at IS NULL) OR (expires_at > statement_timestamp()))",
        "",
    )],
)];

/// The tenant tables whose rows the relay stamps with a position: each has the position role's grants and two
/// policies, exactly as `position_apply` writes them.
pub const POSITIONED: &[&str] = &[
    "outbox",
    "query_history",
    "audit_records",
    "org_audit_records",
    "install_audit_records",
    "agent_activity",
    "lineage_events",
];

/// The tenant tables whose rows the application role keeps as they were written, with the only columns it may update:
/// it may not delete from one (`vended_keys`: the record of a key is not edited, its
/// hand-outs are counted on it, and it leaves with its month; `audit_digests`: a digest is written once).
pub const APP_KEEPS: &[(&str, &[&str])] = &[
    ("audit_digests", &["files"]),
    ("vended_keys", &["handouts", "last_handed_at"]),
];

/// The tables partitioned by range on purpose without a row in `records_partitioned_tables`: that list's partitions
/// are days and its drop follows an export's position. `vended_keys` has months, its own two functions.
pub const OWN_PARTITIONS: &[&str] = &["vended_keys"];

/// The column besides `position_apply`'s that the position role reads on a tenant table partitioned by day, its
/// partition column (so it opens those partitions only).
pub const POSITION_SELECT: &[(&str, &str)] = &[
    ("query_history", "ended_at"),
    ("audit_records", "at"),
    ("org_audit_records", "at"),
    ("agent_activity", "event_time"),
    ("lineage_events", "day"),
];

/// A tenant table on which the application role has less than the helper's `SELECT, INSERT, UPDATE, DELETE`: the
/// table privileges it lost, and the columns it may still update.
#[derive(Debug, Clone, Copy)]
pub struct AppNarrowed {
    /// The tenant table.
    pub table: &'static str,
    /// The table privileges revoked from the application role.
    pub revoked: &'static [&'static str],
    /// The columns it keeps `UPDATE` on.
    pub updates: &'static [&'static str],
    /// Why.
    pub why: &'static str,
}

/// The application role's narrowed tenant tables, exactly.
pub const APP_NARROWED: &[AppNarrowed] = &[AppNarrowed {
    table: "org_keys",
    revoked: &["UPDATE", "DELETE"],
    updates: &["seals", "wraps"],
    why: "a key's bytes, state and root change only in the rotation housekeeping, and a key goes only with its \
          organization (the secrets' store note, sections 5, 7.2)",
}];

/// [`XORG_GRANTS`] and the lists kept in files of their own.
fn xorg_grants() -> impl Iterator<Item = &'static XorgGrant> {
    XORG_GRANTS.iter().chain(webhooks::GRANTS)
}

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
        table: "jobs",
        privilege: "UPDATE",
        columns: &["paused", "version", "updated_at"],
        why: "the Sweeper's pause of a job whose schedule keeps failing (CG-2)",
    },
    XorgColumnGrant {
        table: "job_triggers",
        privilege: "UPDATE",
        columns: &["enabled", "updated_at"],
        why: "the Sweeper's pause of a job whose schedule keeps failing (CG-2)",
    },
    XorgColumnGrant {
        table: "runs",
        privilege: "UPDATE",
        columns: &[
            "cancel_requested_at",
            "overlap_outcome",
            "trigger_ref",
            "state",
            "wait_reason",
            "wait_holder",
            "ended_at",
            "compute_id",
            "compute_rule",
            "started_at",
        ],
        why: "the Trigger loop: overlap replace, an event joining a queued run; Dispatch: the run starts or waits",
    },
    XorgColumnGrant {
        table: "task_attempts",
        privilege: "UPDATE",
        columns: &[
            "state",
            "wait_reason",
            "ended_at",
            "lease_owner",
            "lease_epoch",
            "lease_expires_at",
            "compute_id",
            "engine_session_id",
            "started_at",
            "error_class",
            "error_message",
            "session_closed_at",
        ],
        why: "the Trigger loop: overlap replace ends a waiting run's attempts; Dispatch: the claim; the Reaper: the \
          take-over, a lost attempt's end and the close of its session \
",
    },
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
            "reported_by",
            "claimed_tags",
        ],
        why: "the ingest loop's upsert and the statement housekeeping's platform end of a statement's query, every \
              column but updated_at and a running query's samples (AU-T2, J6-D)",
    },
    XorgColumnGrant {
        table: "query_live",
        privilege: "UPDATE",
        columns: &[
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
            "updated_at",
            "submitted_seen",
            "state_seq",
            "progress",
            "progress_partial",
            "reported_by",
            "claimed_tags",
        ],
        why: "the upsert's update, the late Submitted's and Started's fills, the member of a row that has none and a running \
              query's samples; never the key (audit section 4, AU-T2, CO-1)",
    },
    XorgColumnGrant {
        table: "ingest_positions",
        privilege: "UPDATE",
        columns: &[
            "position",
            "updated_at",
            "member_ended_at",
            "final_at",
            "read_through",
        ],
        why: "the batch's position, the final batch, the interval close (AU-T2) and how far the file was read (CO-1)",
    },
    XorgColumnGrant {
        table: "ingest_gaps",
        privilege: "UPDATE",
        columns: &["lost_to"],
        why: "the first record after a loss ends its stretch (CO-1)",
    },
    XorgColumnGrant {
        table: "sandboxes",
        privilege: "UPDATE",
        columns: &[
            "state",
            "state_since",
            "stop_reason",
            "problem_class",
            "problem",
            "end_kind",
            "end_value",
            "finished_at",
            "backend",
            "backend_ref",
            "channel_endpoint",
            "isolation",
            "spec_hash",
            "control_key_id",
            "local_uid",
            "last_activity_at",
            "check_at",
            "claim_owner",
            "claim_until",
            "claim_epoch",
            "version",
            "updated_at",
        ],
        why: "the sandbox manager's claim and the fenced writes of a pass (sandboxes.md sections 3.1, 3.2, 10)",
    },
    XorgColumnGrant {
        table: "alert_states",
        privilege: "SELECT",
        columns: &["firing"],
        why: "the alert evaluator's count of the alerts that fire, a yes or no and never the state, a number or an \
              identity of a person (T12, DB1-c)",
    },
];

/// Tenant tables whose migration passes `xorg_select` as a column list (a records table: its tenancy columns,
/// partition column and `position`, `tenancy.md` section 5 "Who deletes rows" (a); an identity table that holds a
/// secret or its hash: no secret column, SH1-1; a table whose loop needs only some columns); every other table's
/// is `{table}`.
pub const XORG_SELECT: &[(&str, &[&str])] = &[
    // The alert evaluator's find step: which alerts are due or running, and never a document, statement or number.
    ("alerts", &["org_id", "workspace_id"]),
    (
        "alert_states",
        &[
            "org_id",
            "workspace_id",
            "alert_id",
            "next_due_at",
            "started_at",
        ],
    ),
    ("alert_evaluations", &["org_id", "workspace_id"]),
    // The end of a gone member's sessions and of the grants long not renewed, and their `session.changed`: never a
    // grant's hash or whom it acts for.
    (
        "session_grants",
        &[
            "org_id",
            "workspace_id",
            "member_id",
            "id",
            "version",
            "session_id",
            "principal_id",
            "renewed_at",
            "closed_at",
        ],
    ),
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
    // Whether a delivery's token is still live, under the lock of its batch; never the hash (CO-1).
    (
        "compute_report_tokens",
        &[
            "org_id",
            "workspace_id",
            "compute_id",
            "id",
            "last_used_at",
            "expires_at",
            "revoked_at",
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
            // Whether a start was read: a late `Started` and the end record fill only a missing one (CO-1).
            "started_at",
            // The samples there are: a worker's older one is not written over its newer one (CO-1).
            "progress",
            "progress_partial",
            // The count of a compute's own live rows, and the sweep of those that never ended (CO-1).
            "reported_by",
            "updated_at",
        ],
    ),
    // The split's job finds the hours that are not final; housekeeping deletes by the hour (CO-1).
    (
        "usage_hour_state",
        &[
            "org_id",
            "workspace_id",
            "compute_id",
            "member_id",
            "hour_start",
            "state",
        ],
    ),
    (
        "usage_hours",
        &["org_id", "workspace_id", "id", "hour_start"],
    ),
    ("usage_day_sums", &["org_id", "workspace_id", "day"]),
    ("cost_tag_values", &["org_id", "workspace_id", "month"]),
    ("usage_late_records", &["org_id", "workspace_id", "id"]),
    // `cost.budget_evaluate` finds the budgets (CO-1).
    ("budgets", &["org_id", "workspace_id", "id"]),
    (
        "budget_alerts",
        &["org_id", "workspace_id", "budget_id", "month"],
    ),
    // `statements.budget_stop` finds the budgets that stop queries now (CO-1).
    (
        "budget_stops",
        &[
            "org_id",
            "workspace_id",
            "budget_id",
            "confirmed_at",
            "valid_until",
        ],
    ),
    // The retention delete ages a tool call's row by `event_time`; the relay stamps its position (AM-T8).
    (
        "agent_activity",
        &["org_id", "workspace_id", "event_time", "position"],
    ),
    // The retention delete ages a diagnosis by `ended_at` (OP-1 piece 6).
    ("query_diagnoses", &["org_id", "workspace_id", "ended_at"]),
    ("query_errors", &["org_id", "workspace_id", "recorded_at"]),
    // The retention delete ages an event by its day and ends its batch at a row's number (LI-1a); the purge's `WHERE`
    // on the other two.
    (
        "lineage_events",
        &["org_id", "workspace_id", "day", "insert_order", "position"],
    ),
    ("lineage_edges", &["org_id", "workspace_id"]),
    ("lineage_view_edges", &["org_id", "workspace_id"]),
    // The lineage loop's search for views that are due.
    (
        "lineage_views",
        &["org_id", "workspace_id", "view_id", "next_attempt_at"],
    ),
    // The diagnosis task's search for workspaces with due rows; `tries` puts a workspace whose rows keep failing
    // behind the others.
    (
        "query_diagnoses_due",
        &["org_id", "workspace_id", "due_at", "tries"],
    ),
    // The diagnosis task's search for workspaces whose first pass is not done.
    (
        "query_diagnoses_first_pass",
        &["org_id", "workspace_id", "done_at"],
    ),
    // The alert evaluator's search for workspaces with enabled rules (OP-1 piece 5); the purge's `WHERE` on the
    // other two.
    ("alert_rules", &["org_id", "workspace_id", "enabled"]),
    ("alert_rule_state", &["org_id", "workspace_id"]),
    // The table rules' search for events closed 30 days ago, and the trigger of a table that goes.
    (
        "alert_events",
        &[
            "org_id",
            "workspace_id",
            "rule_id",
            "subject_kind",
            "resolved_at",
        ],
    ),
    // The purge's `WHERE` and the trigger's.
    ("table_loads", &["org_id", "workspace_id", "table_id"]),
    (
        "audit_records",
        &["org_id", "workspace_id", "at", "position"],
    ),
    ("org_audit_records", &["org_id", "at", "position"]),
    // The daily job writes and reads a digest in its organization's transaction; the purge of one finds them.
    ("audit_digests", &["org_id"]),
    ("vended_keys", &["org_id", "at"]),
    ("credentials", &["org_id", "id", "principal_id", "kind"]),
    ("oidc_providers", &["org_id", "id"]),
    ("sign_in_providers", &["org_id", "id"]),
    ("directory_links", &["org_id", "principal_id"]),
    ("oidc_subjects", &["org_id", "principal_id"]),
    ("org_quotas", &["org_id", "id"]),
    ("sessions", &["org_id", "id", "principal_id", "expires_at"]),
    ("sign_in_steps", &["org_id", "principal_id", "expires_at"]),
    (
        "notebook_sessions",
        &["org_id", "workspace_id", "id", "last_used_at", "ended_at"],
    ),
    (
        "notebook_kernels",
        &["org_id", "workspace_id", "session_id", "state", "since"],
    ),
    (
        "git_operations",
        &[
            "org_id",
            "workspace_id",
            "state",
            "started_at",
            "ended_at",
            "put_back_pending",
        ],
    ),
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
    ("oauth_clients", &["org_id", "id", "registered_at"]),
    (
        "oauth_consents",
        &["org_id", "workspace_id", "principal_id", "expires_at"],
    ),
    ("oauth_refresh_tokens", &["org_id", "consent_id"]),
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
            "writes",
            "cancel_marked_at",
            "cancel_recorded_at",
            "cancel_copied_at",
            "query_tag",
        ],
    ),
    // The sweep of shared results: never a title, a column name or whose share it is.
    (
        "result_shares",
        &[
            "org_id",
            "workspace_id",
            "id",
            "state",
            "created_at",
            "ends_at",
            "ended_at",
            "files_removed_at",
        ],
    ),
    (
        "result_share_people",
        &["org_id", "workspace_id", "share_id"],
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

/// The grants of the holder's organization that are past their end, as Postgres prints it.
pub const LAPSED_COND: &str = "((<org> = (NULLIF(current_setting('krishiv.org_id'::text, true), ''::text))::uuid) \
     AND (expires_at <= statement_timestamp()))";

/// The helper's one signature, as Postgres prints it.
const HELPER: &str = "tenancy_apply(regclass,text,name,text[],text[])";

/// The columns the relay alone writes on a positioned table.
pub const RELAY_COLUMNS: [&str; 3] = ["insert_order", "position", "positioned_at"];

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
    // A sandbox's id keys its backend object and its control credential, and the orphan sweep looks a row up by it.
    CrossOrgUnique {
        table: "sandboxes",
        index: "sandboxes_id",
        columns: &["id"],
        predicate: None,
    },
    // A compute's delivery names no organization: its token's hash finds it.
    CrossOrgUnique {
        table: "compute_report_tokens",
        index: "compute_report_tokens_hash",
        columns: &["token_hash"],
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

/// The `SECURITY DEFINER` trigger functions. A trigger needs no `EXECUTE`, so no role holds it.
pub const DEFINER_TRIGGERS: &[&str] = &[
    "grants_lapsed_key()",
    "principals_lapsed_grants()",
    "usage_late_record()",
];

/// The functions that run with their caller's rights and that trigger functions or the platform's own statements call,
/// by signature, and the one role that may execute each. A trigger function runs as the writer, so the writer needs
/// `EXECUTE` on what it calls; the function gives the role nothing that its own grants and the row policies don't.
pub const INVOKER_HELPERS: &[(&str, &str)] = &[
    ("active_teams_of(uuid)", APP),
    ("workspace_memberships_of(uuid,uuid)", APP),
    ("lineage_mark_name(uuid,uuid,text,text,text)", APP),
    ("lineage_mark_views(uuid,uuid,uuid[],text)", APP),
];

/// The `SECURITY DEFINER` functions, by signature as Postgres prints it, and the one role that may execute each.
pub const DEFINER_FUNCTIONS: &[(&str, &str)] = &[
    ("grants_lapse(text,text)", APP),
    ("setup_link_redeem(bytea)", APP),
    ("setup_link_peek(bytea)", APP),
    ("org_running_vcpus(uuid)", APP),
    ("compute_report_token_find(bytea)", APP),
    (
        "signing_key_put(text,text,bytea,text,timestamp with time zone,timestamp with time zone)",
        XORG,
    ),
    (
        "signing_key_publish_current(text,text,bytea,timestamp with time zone)",
        XORG,
    ),
    (
        "signing_keys_put_set(text,text,bytea,timestamp with time zone,text,bytea,timestamp with time zone,text[])",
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
    ("vended_keys_partition_ensure()", HOUSEKEEPING),
    ("vended_keys_partition_drop()", HOUSEKEEPING),
    (
        "compute_start_enqueue(uuid,smallint,timestamp with time zone,timestamp with time zone,\
         timestamp with time zone,integer,integer,integer)",
        APP,
    ),
    ("compute_start_waits(uuid,timestamp with time zone)", APP),
    ("compute_start_woken(uuid,timestamp with time zone)", APP),
    ("compute_start_restore(uuid,timestamp with time zone)", XORG),
    ("compute_start_admit(uuid,timestamp with time zone)", XORG),
    ("compute_start_release(uuid,bigint)", XORG),
    ("compute_start_counts(timestamp with time zone)", XORG),
    ("compute_start_waited(uuid,timestamp with time zone)", XORG),
    ("compute_start_next(timestamp with time zone)", XORG),
    ("compute_start_limits(integer,integer,integer)", XORG),
    ("compute_start_recover(timestamp with time zone)", XORG),
    (
        "compute_start_sample(uuid,boolean,timestamp with time zone,timestamp with time zone)",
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

/// The record of a plug-in's migrations: the start of a serving process reads what is applied.
const PLUGIN_RECORD: InstallWide = InstallWide {
    table: "_ext_<plug-in>_migrations",
    row_security: false,
    grants: &[(XORG, "SELECT (success)"), (XORG, "SELECT (version)")],
};

/// The entry of the install-wide table `name`, if it is one. The record of a plug-in's migrations, `_ext_<plug-in>_migrations`,
/// has the entry [`PLUGIN_RECORD`].
fn install_wide(name: &str) -> Option<&'static InstallWide> {
    let plugin = name
        .strip_prefix("_ext_")
        .and_then(|rest| rest.strip_suffix("_migrations"));
    if plugin.is_some_and(krishiv_platform_store::plugin::is_plugin_name) {
        return Some(&PLUGIN_RECORD);
    }
    INSTALL_WIDE.iter().find(|entry| entry.table == name)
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
        if let Some(entry) = install_wide(&name) {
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
        // A workspace key cannot hold a null workspace (`tenancy.md` section 4 rule 1). So a `NOT NULL` one under an
        // organization policy is a workspace table made with the wrong kind, and every workspace of the organization
        // would read every other's, unless the table is listed as one where that is meant.
        if ws_policy == Some(false)
            && row.try_get::<bool, _>("ws_not_null")?
            && !ORDINARY_WORKSPACE_ID.contains(&name.as_str())
        {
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
        for (list, of, permissive) in [
            ("OWNER_POLICIES", OWNER_POLICIES, true),
            ("RESTRICTIVE_POLICIES", RESTRICTIVE_POLICIES, false),
        ] {
            let listed = of.iter().find(|(t, _)| *t == name).map(|(_, l)| *l);
            for (n, cmd, role, qual, chk) in listed.unwrap_or_default() {
                let policy = (
                    (*n).to_owned(),
                    (*cmd).to_owned(),
                    permissive,
                    (*role).to_owned(),
                    (*qual).to_owned(),
                    (*chk).to_owned(),
                );
                if let Some(i) = have.iter().position(|p| *p == policy) {
                    have.remove(i);
                } else {
                    found.push(format!(
                        "{name}: on {list} and without the {n} policy {policy:?}"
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
            let install_wide =
                install_wide(&target).is_some() || !k.try_get::<bool, _>("target_rls")?;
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
                // The ordinary `workspace_id` of a listed target still names a workspace: pairing it is allowed (the
                // row then follows one of its own workspace), though not required.
                (Some("workspace_id"), None)
                    if ORDINARY_WORKSPACE_ID.contains(&target.as_str()) => {}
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
           AND c.relname::text <> ALL ($1) \
           AND NOT EXISTS (SELECT 1 FROM records_partitioned_tables r WHERE r.tbl = c.relname::text) ORDER BY 1",
    )
    .bind(OWN_PARTITIONS.to_vec())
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
            None if DEFINER_TRIGGERS.contains(&name.as_str()) => {
                seen.extend(DEFINER_TRIGGERS.iter().filter(|t| **t == name));
                if !definer || !holders.is_empty() {
                    found.push(format!(
                        "{name}: definer {definer}, EXECUTE {holders:?}; a trigger's is held by nobody"
                    ));
                }
            }
            None if let Some((listed, role)) = INVOKER_HELPERS.iter().find(|(n, _)| *n == name) => {
                seen.insert(*listed);
                if definer || holders != [(*role).to_owned()] {
                    found.push(format!(
                        "{name}: definer {definer}, EXECUTE {holders:?}; the list says its caller's rights, {role} only"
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
    let functions = DEFINER_FUNCTIONS
        .iter()
        .chain(INVOKER_HELPERS)
        .map(|(listed, _)| listed);
    for listed in functions.chain(DEFINER_TRIGGERS) {
        if !seen.contains(listed) {
            found.push(format!("{listed}: a listed function is missing"));
        }
    }
    Ok(())
}

/// Policies `TO` any role but the two; memberships and attributes of the five; the backup role's rule; `CREATE` on
/// schema `public`.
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
        "SELECT r.rolname::text FROM pg_roles r WHERE r.rolname = ANY ($1) \
         AND r.rolname <> 'krishiv_platform_owner' AND has_schema_privilege(r.oid, 'public', 'CREATE') ORDER BY 1",
    )
    .bind(
        Role::ALL
            .into_iter()
            .chain([Role::Backup])
            .map(Role::name)
            .collect::<Vec<_>>(),
    )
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
    for narrowed in APP_NARROWED.iter().filter(|n| n.table == table) {
        for privilege in narrowed.revoked {
            out.remove(&(APP.to_owned(), (*privilege).to_owned()));
        }
        out.extend(
            narrowed
                .updates
                .iter()
                .map(|c| (APP.to_owned(), format!("UPDATE ({c})"))),
        );
    }
    if let Some((_, columns)) = XORG_SELECT.iter().find(|(t, _)| *t == table) {
        out.remove(&(XORG.to_owned(), "SELECT".to_owned()));
        out.extend(
            columns
                .iter()
                .map(|c| (XORG.to_owned(), format!("SELECT ({c})"))),
        );
    }
    if let Some((_, columns)) = APP_KEEPS.iter().find(|(t, _)| *t == table) {
        out.remove(&(APP.to_owned(), "DELETE".to_owned()));
        out.remove(&(APP.to_owned(), "UPDATE".to_owned()));
        out.extend(
            columns
                .iter()
                .map(|c| (APP.to_owned(), format!("UPDATE ({c})"))),
        );
    }
    out.extend(
        POSITION_SELECT
            .iter()
            .filter(|(t, _)| *t == table)
            .map(|(_, c)| (POSITION.to_owned(), format!("SELECT ({c})"))),
    );
    out.extend(
        xorg_grants()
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
