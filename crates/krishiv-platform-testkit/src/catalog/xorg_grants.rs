// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`XORG_GRANTS`]: the cross-organization role's named write grants on tenant tables, the longest list of the
//! catalog check, in a file of its own so that `catalog.rs` stays under the line cap.

/// A write grant of the cross-organization role on a tenant table beyond the helper's defaults (`tenancy.md`
/// sections 5 and 6). Each names its loop and spec row.
#[derive(Debug, Clone, Copy)]
pub struct XorgGrant {
    /// The tenant table.
    pub table: &'static str,
    /// The privilege as [`check`](super::check) prints it: `DELETE`, `UPDATE (col)` for a column grant, or
    /// `INSERT (<content>)` for a positioned table's content columns (folded as for the application role).
    pub privilege: &'static str,
    /// The loop and the spec row that need it.
    pub why: &'static str,
}

/// The cross-organization role's named writes on tenant tables, exactly (with `webhooks::GRANTS`).
pub const XORG_GRANTS: &[XorgGrant] = &[
    XorgGrant {
        table: "session_grants",
        privilege: "UPDATE (closed_at)",
        why: "the end of a gone member's sessions and of an expired grant's (computes.md section 10, session.changed)",
    },
    XorgGrant {
        table: "session_grants",
        privilege: "UPDATE (version)",
        why: "the seq of the same session.changed event (computes.md section 10)",
    },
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
        why: "the trash purge's row lock before it deletes a row, its files and its grants, FOR UPDATE (catalog.md \
              section 10)",
    },
    XorgGrant {
        table: "schemas",
        privilege: "UPDATE (updated_at)",
        why: "the trash purge's row lock before it deletes a row and its grants, FOR UPDATE (catalog.md section 10)",
    },
    XorgGrant {
        table: "catalogs",
        privilege: "UPDATE (updated_at)",
        why: "the trash purge's row lock before it deletes a row and its grants, FOR UPDATE (catalog.md section 10)",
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
; and the jobs loops' event of every state change",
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
    XorgGrant {
        table: "oauth_consents",
        privilege: "DELETE",
        why: "housekeeping's sweep of ended consents to MCP clients, per organization",
    },
    XorgGrant {
        table: "api_tokens",
        privilege: "DELETE",
        why: "housekeeping's sweep of ended API tokens, per organization",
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
    XorgGrant {
        table: "notices",
        privilege: "DELETE",
        why: "housekeeping's removal of notices 90 days old, or dismissed 30 days ago (api.md section 3)",
    },
    // Records (REC-A, `tenancy.md` section 5 "Who deletes rows" (a) and (d)): the cross-organization role writes
    // these under one holder's settings.
    XorgGrant {
        table: "query_history",
        privilege: "INSERT (<content>)",
        why: "the ingest loop's rows and its replace of a row",
    },
    XorgGrant {
        table: "query_diagnoses_due",
        privilege: "INSERT",
        why: "the statement housekeeping's platform end queues a failed or cancelled query's diagnosis in its \
              record_ends statement (OP-1 piece 6)",
    },
    XorgGrant {
        table: "ingest_positions",
        privilege: "INSERT",
        why: "the ingest loop's first position of a member's stream (AU-T2)",
    },
    XorgGrant {
        table: "ingest_gaps",
        privilege: "INSERT",
        why: "the ingest loop's row for lost segments of a member's event file (CO-1)",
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
        table: "agent_activity",
        privilege: "DELETE",
        why: "the hourly retention delete (tenancy.md section 5 Who deletes rows (a); audit section 10.2 step 2)",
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
    },
    XorgGrant {
        table: "compute_report_positions",
        privilege: "INSERT",
        why: "a compute's delivery: a new event ring (CO-1)",
    },
    XorgGrant {
        table: "compute_report_positions",
        privilege: "UPDATE",
        why: "a compute's delivery: the ring's position moves with its records (CO-1)",
    },
    XorgGrant {
        table: "compute_report_state",
        privilege: "INSERT",
        why: "a compute's first delivery: the counters of its limits (CO-1)",
    },
    XorgGrant {
        table: "compute_report_state",
        privilege: "UPDATE",
        why: "a compute's delivery: the counters of its limits (CO-1)",
    },
    XorgGrant {
        table: "compute_report_tokens",
        privilege: "UPDATE (last_used_at)",
        why: "a compute's delivery marks its token's use (CO-1)",
    },
    // The computes' reconcile loop (CM-T4, `computes.md` section 6.1): it writes one compute at a time under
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
        privilege: "UPDATE (queued_cause)",
        why: "the pass keeps the cause of the start it queued (computes.md sections 6.1, 6.5, T8 K2.2)",
    },
    XorgGrant {
        table: "compute_claims",
        privilege: "UPDATE (start_cause)",
        why: "the pass that inserts the asked member clears the asked cause (computes.md sections 6.1, 6.2)",
    },
    XorgGrant {
        table: "compute_claims",
        privilege: "UPDATE (start_ended_as)",
        why: "the pass keeps why an asked start got no start slot (computes.md section 6.2, T8 K2.2)",
    },
    XorgGrant {
        table: "compute_claims",
        privilege: "UPDATE (start_turn)",
        why: "the pass keeps the turn of its compute's entry in the start queue (computes.md section 6.1, T8 K2.2)",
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
        privilege: "UPDATE (act_as_path)",
        why: "the reconcile loop's act-as path, fixed with the member's start (T8 RT2-f, C-6)",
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
        privilege: "UPDATE (groups_version)",
        why: "the reconcile loop's stamp of the resource-group document a member holds (T8 RT2-c)",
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
        privilege: "UPDATE (records_buffer_full)",
        why: "the records writer marks a member whose collector buffer is full (OP1-e)",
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
        privilege: "UPDATE (cancel_copied_at)",
        why: "the copy of a budget's cancel into the query's record (CO-1)",
    },
    XorgGrant {
        table: "console_statements",
        privilege: "UPDATE (cancel_detail)",
        why: "a statement that ends without its budget's cancel, by the loop: the trigger empties the mark (CO-1)",
    },
    XorgGrant {
        table: "console_statements",
        privilege: "UPDATE (cancel_marked_at)",
        why: "a statement that ends without its budget's cancel, by the loop: the trigger empties the mark (CO-1)",
    },
    XorgGrant {
        table: "console_statements",
        privilege: "UPDATE (cancel_reason)",
        why: "a statement that ends without its budget's cancel, by the loop: the trigger empties the mark (CO-1)",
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
    XorgGrant {
        table: "result_shares",
        privilege: "UPDATE (state)",
        why: "the sweep of shared results: a copy that ran too long fails, a share past its end ends",
    },
    XorgGrant {
        table: "result_shares",
        privilege: "UPDATE (end_reason)",
        why: "the same sweep: why the share failed or ended",
    },
    XorgGrant {
        table: "result_shares",
        privilege: "UPDATE (ended_at)",
        why: "the same sweep: when the share failed or ended",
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
    XorgGrant {
        table: "sandbox_intervals",
        privilege: "INSERT",
        why: "the sandbox meter opened in the manager's fenced transaction (sandboxes.md sections 6.4, 10)",
    },
    XorgGrant {
        table: "sandbox_intervals",
        privilege: "UPDATE (ended_at)",
        why: "the sandbox meter closed in the manager's fenced transaction (sandboxes.md sections 6.4, 10)",
    },
    XorgGrant {
        table: "runs",
        privilege: "INSERT",
        why: "the Trigger loop: a fire's run, its root attempts and timeline",
    },
    XorgGrant {
        table: "task_attempts",
        privilege: "INSERT",
        why: "the Trigger loop: a fire's run, its root attempts and timeline",
    },
    XorgGrant {
        table: "job_run_events",
        privilege: "INSERT",
        why: "the Trigger loop: a fire's run, its root attempts and timeline",
    },
    XorgGrant {
        table: "job_triggers",
        privilege: "UPDATE (next_fire_at)",
        why: "the Trigger loop: the move to the next fire",
    },
    XorgGrant {
        table: "job_triggers",
        privilege: "UPDATE (feed_position)",
        why: "the Trigger loop: an event trigger's consumption",
    },
    XorgGrant {
        table: "job_triggers",
        privilege: "UPDATE (feed_read_at)",
        why: "the Trigger loop: when an event trigger last read",
    },
    XorgGrant {
        table: "job_triggers",
        privilege: "UPDATE (feed_pending)",
        why: "the Trigger loop: the files that wait for a file trigger's run",
    },
    XorgGrant {
        table: "job_triggers",
        privilege: "UPDATE (feed_volume_closed)",
        why: "the Trigger loop: a lost right to the volume, written down once",
    },
    XorgGrant {
        table: "job_triggers",
        privilege: "UPDATE (feed_lost_before)",
        why: "the outbox removal's hold: files removed before the trigger read them",
    },
    XorgGrant {
        table: "objects",
        privilege: "UPDATE (deleted_at)",
        why: "the workspace purge: an object with files goes to the trash's purge (tenancy.md section 6 Delete)",
    },
    XorgGrant {
        table: "objects",
        privilege: "UPDATE (purge_after)",
        why: "the workspace purge: an object with files goes to the trash's purge (tenancy.md section 6 Delete)",
    },
    XorgGrant {
        table: "objects",
        privilege: "UPDATE (purge_requested_at)",
        why: "the workspace purge: an object with files goes to the trash's purge (tenancy.md section 6 Delete)",
    },
    XorgGrant {
        table: "table_quality_state",
        privilege: "UPDATE (late_after_at)",
        why: "the same write's trigger objects_table_quality_trashed",
    },
    XorgGrant {
        table: "table_quality_state",
        privilege: "UPDATE (load_closes_at)",
        why: "the same write's trigger objects_table_quality_trashed",
    },
    XorgGrant {
        table: "alert_events",
        privilege: "UPDATE (resolved_at)",
        why: "the same write's trigger objects_table_quality_trashed",
    },
];
