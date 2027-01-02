// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One rule for each table of the schema. The order is the order they are applied in.
//!
//! `restore_epoch`'s open row gives the statements their times: `restored_to` is when the rows are from, which is
//! where something that was open ends; `restored_at` is now.

/// What a restore does with a table's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// They stay as they were at the backup.
    Keep,
    /// They stay, and are compared with the files they name before anything writes or deletes there.
    Check,
    /// Credentials: they end, unless the restore keeps them.
    Suspend,
    /// Removed: of use only to someone who was there at the time.
    Delete,
    /// Work that was open ends, with the restore as its reason.
    End,
    /// Computes stop.
    Stop,
    /// The row stays and its lease goes.
    Clear,
    /// What waited to be sent is not sent.
    Drop,
    /// Schedules go on at their first time after the release.
    Next,
    /// Dropped objects keep their files for a new full holding period.
    Hold,
}

/// A table and what a restore does with it.
#[derive(Debug, Clone, Copy)]
pub struct TableRule {
    /// The table, in the schema `public`.
    pub table: &'static str,
    /// Its rule.
    pub rule: Rule,
    /// The statements of the restore.
    pub(super) on_restore: &'static [&'static str],
    /// The statements of the release.
    pub(super) on_release: &'static [&'static str],
    /// The other tables that the statements read or change. Row security hides the rows of any table that is not named
    /// here or by a rule with statements of its own.
    pub(super) also: &'static [&'static str],
}

const fn table(table: &'static str, rule: Rule) -> TableRule {
    TableRule {
        table,
        rule,
        on_restore: &[],
        on_release: &[],
        also: &[],
    }
}

impl TableRule {
    const fn restore(mut self, statements: &'static [&'static str]) -> Self {
        self.on_restore = statements;
        self
    }

    const fn release(mut self, statements: &'static [&'static str]) -> Self {
        self.on_release = statements;
        self
    }

    const fn also(mut self, tables: &'static [&'static str]) -> Self {
        self.also = tables;
        self
    }
}

/// Every table's rule.
pub const RULES: &[TableRule] = &[
    table("sessions", Rule::Delete).restore(&[
        "DELETE FROM sessions",
    ]),
    table("sign_in_steps", Rule::Delete).restore(&[
        "DELETE FROM sign_in_steps",
    ]),
    table("setup_links", Rule::Delete).restore(&[
        "DELETE FROM setup_links",
    ]),
    table("device_requests", Rule::Delete).restore(&[
        "DELETE FROM device_requests",
    ]),
    table("passkey_ceremonies", Rule::Delete).restore(&[
        "DELETE FROM passkey_ceremonies",
    ]),
    // An old answer may name an object made after the backup.
    table("idempotency_keys", Rule::Delete).restore(&[
        "DELETE FROM idempotency_keys",
    ]),
    table("notebook_presence", Rule::Delete).restore(&[
        "DELETE FROM notebook_presence",
    ]),
    table("pipeline_checks", Rule::Delete).restore(&[
        "DELETE FROM pipeline_checks",
    ]),
    // A task is over in under a minute; one that was open at the backup has nobody left who runs it.
    table("connection_tasks", Rule::Delete).restore(&[
        "DELETE FROM connection_tasks",
    ]),
    table("compute_start_queue", Rule::Delete).restore(&[
        "DELETE FROM compute_start_queue",
    ]),
    table("query_diagnoses_due", Rule::Delete).restore(&[
        "DELETE FROM query_diagnoses_due",
    ]),
    // Its times are the backup's. After the release two evaluations must find the budget over before it stops queries.
    table("budget_stops", Rule::Delete).restore(&[
        "DELETE FROM budget_stops",
    ]),
    // Ended, so that every place that reads one refuses it as it does an expired one. The rows still name what to make
    // again. At the time of the backup, which is past by any clock.
    table("api_tokens", Rule::Suspend).restore(&[
        "UPDATE api_tokens SET expires_at = least(expires_at, e.restored_to) FROM restore_epoch e \
         WHERE e.released_at IS NULL",
    ]),
    table("agent_credentials", Rule::Suspend).restore(&[
        "UPDATE agent_credentials SET expires_at = least(expires_at, e.restored_to) \
         FROM restore_epoch e WHERE e.released_at IS NULL",
    ]),
    // Never before it was made, which the table refuses.
    table("compute_report_tokens", Rule::Suspend).restore(&[
        "UPDATE compute_report_tokens SET expires_at = greatest(created_at + interval '1 microsecond', \
         least(expires_at, e.restored_to)) FROM restore_epoch e WHERE e.released_at IS NULL",
    ]),
    // Its refresh tokens go with it, and the token ids it gave.
    table("oauth_consents", Rule::Suspend).restore(&[
        "DELETE FROM oauth_consents",
    ]),
    table("oauth_refresh_tokens", Rule::Suspend),
    // Those that came from no consent, too.
    table("mcp_token_ids", Rule::Suspend).restore(&["DELETE FROM mcp_token_ids"]),
    // A used one stays, as the record of who invited whom.
    table("invitations", Rule::Delete).restore(&[
        "DELETE FROM invitations WHERE used_at IS NULL",
    ]),
    table("runs", Rule::End).restore(&[
        "UPDATE runs SET state = 'cancelled', wait_reason = NULL, wait_holder = NULL, ended_at = \
         greatest(started_at, e.restored_to) FROM restore_epoch e WHERE e.released_at IS NULL AND \
         state IN ('queued', 'waiting', 'running', 'cancelling')",
    ]),
    // `session_closed_at` stays empty: the sweeper then closes an engine session that is still open.
    table("task_attempts", Rule::End).restore(&[
        "UPDATE task_attempts SET state = 'cancelled', wait_reason = NULL, error_class = \
         'KRISHIV_RESTORED', error_message = 'The install was restored from a backup taken while this \
         task was open.', lease_owner = NULL, lease_expires_at = NULL, lease_epoch = lease_epoch + 1, \
         not_before = NULL, ended_at = greatest(started_at, e.restored_to) FROM restore_epoch e WHERE \
         e.released_at IS NULL AND state IN ('pending', 'waiting', 'running')",
    ]),
    // `settled_at` stays empty: no other run of the pipeline starts before the engine's run is known to be over.
    table("updates", Rule::End).restore(&[
        "UPDATE updates SET state = 'cancelled', wait_reason = NULL, error_class = 'KRISHIV_RESTORED', \
         error_message = 'The install was restored from a backup taken while this run was open.', \
         ended_at = greatest(started_at, e.restored_to) FROM restore_epoch e WHERE e.released_at IS NULL \
         AND state IN ('queued', 'waiting', 'initializing', 'resolving', 'running')",
    ]),
    // An ask that is not closed stays so: its run may be at work, and the next start waits for it.
    table("update_asks", Rule::Keep).restore(&[
        "UPDATE update_asks SET under_mark = false FROM restore_epoch e WHERE e.released_at IS NULL \
         AND closed_at IS NULL AND under_mark",
    ]),
    table("operations", Rule::End).restore(&[
        "UPDATE operations SET state = 'failed', error = jsonb_build_object('code', 'conflict', \
         'message', 'The install was restored from a backup taken while this operation was open. Start \
         it again.'), finished_at = greatest(created_at, e.restored_to), version = version + 1 FROM \
         restore_epoch e WHERE e.released_at IS NULL AND state IN ('pending', 'running')",
    ]),
    // Stopped, as its runs are: a running one would start the steps that are left.
    table("backfills", Rule::End).restore(&[
        "UPDATE backfills SET state = 'stopped', ended_at = greatest(created_at, e.restored_to) \
         FROM restore_epoch e WHERE e.released_at IS NULL AND state IN ('running', 'stopping')",
    ]),
    // A workspace being made goes on: its steps start again from the rows, and without them it stays `creating`.
    table("org_operations", Rule::End).restore(&[
        "UPDATE org_operations SET state = 'failed', error = jsonb_build_object('code', 'conflict', \
         'message', 'The install was restored from a backup taken while this operation was open. Start \
         it again.'), finished_at = greatest(created_at, e.restored_to), version = version + 1 FROM \
         restore_epoch e WHERE e.released_at IS NULL AND state IN ('pending', 'running') AND \
         org_operations.kind <> 'workspace.create'",
    ]),
    table("console_statements", Rule::End).restore(&[
        "UPDATE console_statements SET state = 'failed', error_class = 'KRISHIV_RESTORED', error = \
         NULL, finished_at = greatest(created_at, e.restored_to), updated_at = e.restored_at FROM \
         restore_epoch e WHERE e.released_at IS NULL AND state IN ('pending', 'running')",
    ]),
    table("result_shares", Rule::End).restore(&[
        "UPDATE result_shares SET state = 'ended', end_reason = 'restored', ended_at = \
         greatest(created_at, e.restored_to) FROM restore_epoch e WHERE e.released_at IS NULL AND state IN \
         ('copying', 'ready')",
    ]),
    table("query_live", Rule::End).restore(&[
        "UPDATE query_live SET state = 'ended', ended_at = e.restored_to, ended_by = 'platform', \
         state_seq = state_seq + 1, updated_at = e.restored_at FROM restore_epoch e WHERE \
         e.released_at IS NULL AND state <> 'ended'",
    ]),
    table("sandboxes", Rule::End).restore(&[
        "UPDATE sandboxes SET state = 'failed', state_since = e.restored_at, problem_class = \
         'KRISHIV_RESTORED', problem = 'The install was restored from a backup taken while this \
         sandbox was open.', finished_at = e.restored_to, claim_owner = NULL, claim_until = NULL, \
         claim_epoch = claim_epoch + 1, version = version + 1, updated_at = e.restored_at FROM \
         restore_epoch e WHERE e.released_at IS NULL AND state IN ('requested', 'starting', 'running', \
         'stopping')",
    ]),
    // Time after the backup is not known, so it is not counted.
    table("sandbox_intervals", Rule::End).restore(&[
        "UPDATE sandbox_intervals SET ended_at = greatest(started_at, e.restored_to) FROM \
         restore_epoch e WHERE e.released_at IS NULL AND ended_at IS NULL",
    ]),
    table("notebook_kernels", Rule::End).restore(&[
        "UPDATE notebook_kernels SET state = 'stopped', stage = NULL, reason = 'crash', stops_at = \
         NULL, stop_reason = NULL, since = e.restored_at, version = version + 1 FROM restore_epoch e \
         WHERE e.released_at IS NULL AND state <> 'stopped'",
    ]),
    table("notebook_sessions", Rule::End).restore(&[
        "UPDATE notebook_sessions SET ended_at = e.restored_to, version = version + 1 FROM \
         restore_epoch e WHERE e.released_at IS NULL AND ended_at IS NULL",
    ]),
    table("project_deployments", Rule::End).restore(&[
        "UPDATE project_deployments SET outcome = 'cancelled', ended_at = e.restored_to, lease_holder \
         = NULL, lease_until = NULL FROM restore_epoch e WHERE e.released_at IS NULL AND outcome = \
         'applying'",
    ]),
    table("project_deployment_resources", Rule::End).restore(&[
        "UPDATE project_deployment_resources SET state = 'not_run' WHERE state = 'pending'",
    ]),
    table("sample_installs", Rule::End).restore(&[
        "UPDATE sample_installs SET state = 'failed', error_class = 'KRISHIV_RESTORED', finished_at = \
         e.restored_to, updated_at = e.restored_at FROM restore_epoch e WHERE e.released_at IS NULL \
         AND state = 'installing'",
    ]),
    // A running one may have written files before the backup: they wait to be put back.
    table("git_operations", Rule::End).restore(&[
        "UPDATE git_operations SET state = 'failed', put_back_pending = state = 'running', error = \
         jsonb_build_object('code', 'KRISHIV_RESTORED', 'message', 'The install was restored from a \
         backup taken while this operation was open.'), ended_at = greatest(started_at, \
         e.restored_to) FROM restore_epoch e WHERE e.released_at IS NULL AND state IN ('queued', \
         'running')",
    ]),
    table("file_write_handles", Rule::End).restore(&[
        "UPDATE file_write_handles SET state = 'void', ended_at = e.restored_to, version = version + \
         1, updated_at = e.restored_at FROM restore_epoch e WHERE e.released_at IS NULL AND state = \
         'open'",
    ]),
    // The backup that was restored is itself `running` in its own rows.
    table("backups", Rule::End).restore(&[
        "UPDATE backups SET state = 'failed', reason = 'interrupted', finished_at = \
         greatest(started_at, e.restored_to) FROM restore_epoch e WHERE e.released_at IS NULL AND \
         state IN ('queued', 'running')",
    ]),
    // A failed run covers no commit, so the planner queues the table again for its next slot.
    table("maintenance_runs", Rule::End).restore(&[
        "UPDATE maintenance_runs SET state = 'failed', error_class = 'KRISHIV_RESTORED', lease_until = \
         NULL, claim_id = NULL, finished_at = greatest(created_at, e.restored_to) FROM restore_epoch e \
         WHERE e.released_at IS NULL AND state IN ('queued', 'held', 'running')",
    ]),
    // As an idle stop, so that a statement can still start it while the install is held.
    table("computes", Rule::Stop).restore(&[
        "UPDATE computes SET desired_state = 'stopped', stop_reason = 'IdleStop', generation = \
         generation + 1, updated_at = e.restored_at FROM restore_epoch e WHERE e.released_at IS NULL \
         AND desired_state = 'running'",
    ]),
    // `backend_ref` and `local_uid` stay: the owner process's sweep removes what still runs and frees the uid.
    table("compute_members", Rule::Stop).restore(&[
        "UPDATE compute_members SET state = 'stopped', state_reason = 'restored', accepts_new = false, \
         claim_id = NULL, claim_epoch = NULL, generation = generation + 1, updated_at = e.restored_at \
         FROM restore_epoch e WHERE e.released_at IS NULL AND state NOT IN ('stopped', 'failed')",
    ]),
    // Its member is stopped, and the grant may be for access that was removed since. Also with the tokens kept.
    table("session_grants", Rule::End).restore(&[
        "UPDATE session_grants SET closed_at = e.restored_at, version = version + 1 FROM restore_epoch e \
         WHERE e.released_at IS NULL AND closed_at IS NULL",
    ]),
    table("compute_claims", Rule::Stop).restore(&[
        "UPDATE compute_claims SET due_at = e.restored_at, lease_owner = NULL, lease_until = NULL, \
         lease_epoch = lease_epoch + 1, start_cause = NULL, start_turn = NULL, queued_cause = NULL, \
         operation_id = NULL, operation_deadline = NULL FROM restore_epoch e WHERE e.released_at IS \
         NULL",
    ]),
    // As `sandbox_intervals`.
    table("compute_intervals", Rule::Stop).restore(&[
        "UPDATE compute_intervals SET stopped_at = greatest(started_at, e.restored_to), stop_reason = \
         'restored', updated_at = e.restored_at FROM restore_epoch e WHERE e.released_at IS NULL AND \
         stopped_at IS NULL",
    ]),
    table("queue_tasks", Rule::Clear).restore(&[
        "UPDATE queue_tasks SET holder = NULL, lease_expires_at = NULL, epoch = epoch + 1 WHERE holder \
         IS NOT NULL",
    ]),
    table("relay_lease", Rule::Clear).restore(&[
        "UPDATE relay_lease SET holder = NULL, expires_at = NULL, epoch = epoch + 1 WHERE holder IS \
         NOT NULL",
    ]),
    table("pipeline_leases", Rule::Clear).restore(&[
        "UPDATE pipeline_leases SET lease_owner = NULL, lease_expires_at = NULL, lease_epoch = lease_epoch + 1 \
         WHERE lease_owner IS NOT NULL",
    ]),
    table("proposals", Rule::Clear).restore(&[
        "UPDATE proposals SET lease_until = NULL, lease_epoch = lease_epoch + 1 WHERE lease_until IS \
         NOT NULL",
    ]),
    table("outbox", Rule::Drop).restore(&[
        "DELETE FROM outbox",
    ]),
    // A reader may hold a position from the lost time. The numbers jump past any it can hold, so it is told to load
    // again and never misses an event in silence.
    // A reader may hold a position given out after the backup, also one from an earlier restore of the same backup, so
    // the new floor is the time in microseconds: it rises faster than events are written. The other branch is for a
    // clock that went back.
    table("outbox_floor", Rule::Drop).restore(&[
        "UPDATE outbox_floor SET removed_through = p.at, removing_through = p.at FROM (SELECT \
         setval('outbox_position', CASE WHEN t.micros > s.last_value THEN t.micros ELSE \
         s.last_value + 1000000000 END) AS at FROM outbox_position s, (SELECT (extract(epoch FROM \
         restored_at) * 1000000)::bigint AS micros FROM restore_epoch WHERE released_at IS NULL) t) p",
    ]),
    // After `outbox_floor`, whose new position it takes.
    table("webhook_endpoints", Rule::Drop).restore(&[
        "UPDATE webhook_endpoints SET position = f.removed_through FROM outbox_floor f",
    ]),
    // Marked as told: the state is old, and the next evaluation opens what is still true.
    table("alert_events", Rule::Drop).restore(&[
        "UPDATE alert_events SET notified_at = e.restored_at FROM restore_epoch e WHERE e.released_at \
         IS NULL AND notified_at IS NULL",
    ]),
    // Their events are old, and most of these were sent before the restore.
    table("alert_mails", Rule::Drop).restore(&[
        "UPDATE alert_mails SET state = 'skipped', reason = 'restored', lease = NULL WHERE state = 'pending'",
    ]),
    // A row is itself the mark that a warning was sent; the message was in the outbox.
    table("budget_alerts", Rule::Drop),
    // The trigger loop records times up to the release as missed and runs none of them.
    table("job_triggers", Rule::Next),
    // A schedule that came due more than the catch-up time before the release is left out; its next time is after it.
    table("pipeline_triggers", Rule::Next),
    // An evaluation that was open is made again; one that is due after the release runs once.
    table("alert_states", Rule::Next).restore(&[
        "UPDATE alert_states SET statement_id = NULL, started_at = NULL, alert_version = NULL WHERE \
         statement_id IS NOT NULL",
    ]),
    // One that is due at the release runs once: missed times are never made up one by one.
    table("backup_schedule", Rule::Next),
    // Each row's own period, from the restore and then again from the release: an object dropped during the lost
    // time may be the only copy a person has left.
    table("catalogs", Rule::Hold).restore(&[
        "UPDATE catalogs SET purge_after = greatest(purge_after, e.restored_at + (purge_after - \
         deleted_at)) FROM restore_epoch e WHERE e.released_at IS NULL AND deleted_at IS NOT NULL",
    ]).release(&[
        "UPDATE catalogs SET purge_after = greatest(purge_after, \
         current_setting('krishiv.release_at')::timestamptz + (purge_after - greatest(deleted_at, \
         e.restored_at))) FROM restore_epoch e WHERE e.released_at IS NULL AND deleted_at IS NOT NULL",
    ]),
    table("schemas", Rule::Hold).restore(&[
        "UPDATE schemas SET purge_after = greatest(purge_after, e.restored_at + (purge_after - \
         deleted_at)) FROM restore_epoch e WHERE e.released_at IS NULL AND deleted_at IS NOT NULL",
    ]).release(&[
        "UPDATE schemas SET purge_after = greatest(purge_after, \
         current_setting('krishiv.release_at')::timestamptz + (purge_after - greatest(deleted_at, \
         e.restored_at))) FROM restore_epoch e WHERE e.released_at IS NULL AND deleted_at IS NOT NULL",
    ]),
    // One whose removal a person asked for keeps its time.
    table("objects", Rule::Hold).restore(&[
        "UPDATE objects SET purge_after = greatest(purge_after, e.restored_at + (purge_after - \
         deleted_at)) FROM restore_epoch e WHERE e.released_at IS NULL AND deleted_at IS NOT NULL AND \
         purge_requested_at IS NULL",
    ]).release(&[
        "UPDATE objects SET purge_after = greatest(purge_after, \
         current_setting('krishiv.release_at')::timestamptz + (purge_after - greatest(deleted_at, \
         e.restored_at))) FROM restore_epoch e WHERE e.released_at IS NULL AND deleted_at IS NOT NULL \
         AND purge_requested_at IS NULL",
    ]),
    table("workspaces", Rule::Hold).restore(&[
        "UPDATE workspaces SET purge_after = greatest(purge_after, e.restored_at + (purge_after - \
         deleted_at)) FROM restore_epoch e WHERE e.released_at IS NULL AND deleted_at IS NOT NULL",
    ]).release(&[
        "UPDATE workspaces SET purge_after = greatest(purge_after, \
         current_setting('krishiv.release_at')::timestamptz + (purge_after - greatest(deleted_at, \
         e.restored_at))) FROM restore_epoch e WHERE e.released_at IS NULL AND deleted_at IS NOT NULL",
    ]),
    table("organizations", Rule::Hold).restore(&[
        "UPDATE organizations SET purge_after = greatest(purge_after, e.restored_at + (purge_after - \
         deleted_at)) FROM restore_epoch e WHERE e.released_at IS NULL AND deleted_at IS NOT NULL",
    ]).release(&[
        "UPDATE organizations SET purge_after = greatest(purge_after, \
         current_setting('krishiv.release_at')::timestamptz + (purge_after - greatest(deleted_at, \
         e.restored_at))) FROM restore_epoch e WHERE e.released_at IS NULL AND deleted_at IS NOT NULL",
    ]),
    // Never past the 90 days a branch may live.
    table("branches", Rule::Hold).restore(&[
        "UPDATE branches SET expires_at = least(created_at + interval '90 days', greatest(expires_at, \
         e.restored_at + interval '7 days')) FROM restore_epoch e WHERE e.released_at IS NULL AND \
         state = 'live'",
    ]).release(&[
        "UPDATE branches SET expires_at = least(created_at + interval '90 days', greatest(expires_at, \
         current_setting('krishiv.release_at')::timestamptz + interval '7 days')) FROM restore_epoch e \
         WHERE e.released_at IS NULL AND state = 'live'",
    ]),
    table("tables", Rule::Check),
    table("views", Rule::Check),
    table("volumes", Rule::Check),
    table("volume_files", Rule::Check),
    table("file_versions", Rule::Check),
    table("commit_log", Rule::Check),
    table("_sqlx_migrations", Rule::Keep),
    table("access_requests", Rule::Keep),
    table("agent_activity", Rule::Keep),
    table("check_results", Rule::Keep),
    table("result_share_people", Rule::Keep),
    table("agent_suspensions", Rule::Keep),
    table("agent_workspace_limits", Rule::Keep),
    table("agents", Rule::Keep),
    table("alert_evaluations", Rule::Keep),
    table("alert_recipients", Rule::Keep),
    table("alert_rule_state", Rule::Keep),
    table("alert_rules", Rule::Keep),
    table("alerts", Rule::Keep),
    table("audit_denial_counts", Rule::Keep),
    table("audit_digests", Rule::Keep),
    table("audit_records", Rule::Keep),
    table("branch_tables", Rule::Keep),
    table("budgets", Rule::Keep),
    table("cdc_slots", Rule::Keep),
    table("certifications", Rule::Keep),
    table("compute_admission", Rule::Keep),
    table("compute_auto_decisions", Rule::Keep),
    table("compute_events", Rule::Keep),
    table("compute_policies", Rule::Keep),
    // What was read after the backup is gone: the next report shows it as a gap.
    table("compute_report_positions", Rule::Keep),
    table("compute_report_state", Rule::Keep),
    table("compute_size_vcpus", Rule::Keep),
    table("compute_wakes", Rule::Keep),
    table("connections", Rule::Keep),
    table("context_items", Rule::Keep),
    table("cost_tag_values", Rule::Keep),
    table("credentials", Rule::Keep),
    table("dashboards", Rule::Keep),
    table("dataset_holds", Rule::Keep),
    table("dataset_sources", Rule::Keep),
    table("dataset_usage_daily", Rule::Keep),
    table("endpoint_labels", Rule::Keep),
    table("external_locations", Rule::Keep),
    table("flag_rules", Rule::Keep),
    table("flags", Rule::Keep),
    table("functions", Rule::Keep),
    table("git_conflicts", Rule::Keep),
    table("git_copies", Rule::Keep),
    table("git_operation_paths", Rule::Keep),
    table("grant_versions", Rule::Keep),
    table("grants", Rule::Keep),
    table("ingest_gaps", Rule::Keep),
    table("ingest_loads", Rule::Keep),
    table("ingest_positions", Rule::Keep),
    table("install_audit_records", Rule::Keep),
    table("install_denial_counts", Rule::Keep),
    table("install_settings", Rule::Keep),
    table("job_run_events", Rule::Keep),
    table("job_versions", Rule::Keep),
    table("jobs", Rule::Keep),
    table("legal_holds", Rule::Keep),
    table("lineage_edges", Rule::Keep),
    table("lineage_events", Rule::Keep),
    table("lineage_view_edges", Rule::Keep),
    table("lineage_views", Rule::Keep),
    table("lineage_writers", Rule::Keep),
    table("maintenance_policies", Rule::Keep),
    table("managed_objects", Rule::Keep),
    table("member_preferences", Rule::Keep),
    table("metric_views", Rule::Keep),
    table("network_allowlist_entries", Rule::Keep),
    table("network_allowlists", Rule::Keep),
    table("notebook_snapshots", Rule::Keep),
    table("notices", Rule::Keep),
    table("oauth_clients", Rule::Keep),
    table("object_versions", Rule::Keep),
    table("oidc_providers", Rule::Keep),
    table("oidc_subjects", Rule::Keep),
    table("org_audit_denial_counts", Rule::Keep),
    table("org_audit_exports", Rule::Keep),
    table("org_audit_records", Rule::Keep),
    table("org_grants", Rule::Keep),
    table("org_keys", Rule::Keep),
    table("org_mail", Rule::Keep),
    table("org_quotas", Rule::Keep),
    table("org_retention_settings", Rule::Keep),
    table("org_role_bindings", Rule::Keep),
    table("org_settings", Rule::Keep),
    table("pipeline_datasets", Rule::Keep),
    table("pipeline_events", Rule::Keep),
    table("pipeline_files", Rule::Keep),
    table("pipeline_storage_claims", Rule::Keep),
    table("pipeline_versions", Rule::Keep),
    // Runs that started after the backup was made may still write, and nothing here names them. Releasing the restore
    // does not take the mark away; an administrator does, once the old computes are stopped.
    table("pipelines", Rule::Keep).restore(&[
        "UPDATE pipelines SET writer_unproven = true, takeover_update_id = NULL",
    ]),
    table("principals", Rule::Keep),
    table("project_blobs", Rule::Keep),
    table("project_bundles", Rule::Keep),
    table("project_plans", Rule::Keep),
    table("project_storage", Rule::Keep),
    table("project_suffixes", Rule::Keep),
    table("project_target_names", Rule::Keep),
    table("project_targets", Rule::Keep),
    table("projects", Rule::Keep),
    table("query_diagnoses", Rule::Keep),
    table("query_diagnoses_first_pass", Rule::Keep),
    table("query_errors", Rule::Keep),
    table("query_history", Rule::Keep),
    table("quota_usage", Rule::Keep),
    table("quotas", Rule::Keep),
    table("records_partitioned_tables", Rule::Keep),
    table("records_retention_defaults", Rule::Keep),
    table("refused_commits", Rule::Keep),
    table("request_budgets", Rule::Keep),
    table("restore_epoch", Rule::Keep),
    table("retention_settings", Rule::Keep),
    table("role_bindings", Rule::Keep),
    table("root_key_checks", Rule::Keep),
    table("router_bytes", Rule::Keep),
    table("router_changes", Rule::Keep),
    table("router_count_receipts", Rule::Keep),
    table("router_rows", Rule::Keep),
    table("router_table_version", Rule::Keep),
    table("saved_queries", Rule::Keep),
    table("schema_byte_deltas", Rule::Keep),
    table("schema_compat", Rule::Keep),
    // The versions in use stay. The password that a rotation tried goes: no task is left that keeps or deletes it.
    table("secret_versions", Rule::Delete).restore(&[
        "DELETE FROM secret_versions v USING secrets s \
         WHERE s.org_id = v.org_id AND s.workspace_id = v.workspace_id AND s.object_id = v.secret_id \
         AND v.version > s.current_version",
    ]).also(&["secrets"]),
    table("secrets", Rule::Keep),
    // As the sessions they signed are gone, they only sign new ones.
    table("signing_keys", Rule::Keep),
    table("storage_credentials", Rule::Keep),
    table("system_exports", Rule::Keep),
    table("table_commit_stats", Rule::Keep),
    table("table_loads", Rule::Keep),
    table("table_quality_state", Rule::Keep),
    table("table_refreshes", Rule::Keep),
    table("table_scan_stats", Rule::Keep),
    table("tag_assignments", Rule::Keep),
    table("tag_policies", Rule::Keep),
    table("tags", Rule::Keep),
    table("task_values", Rule::Keep),
    table("team_members", Rule::Keep),
    // One removed after the backup is back. The restore's summary says to look at them.
    table("trust_rules", Rule::Keep),
    table("usage_day_sums", Rule::Keep),
    table("usage_hour_state", Rule::Keep),
    table("usage_hours", Rule::Keep),
    table("usage_late_records", Rule::Keep),
    // The record of the storage keys that were cut; it holds none of them.
    table("vended_keys", Rule::Keep),
    table("webhook_deliveries", Rule::Keep),
    table("workspace_agent_settings", Rule::Keep),
    table("workspace_members", Rule::Keep),
    table("workspace_old_names", Rule::Keep),
    table("workspace_permission_versions", Rule::Keep),
    table("workspace_settings", Rule::Keep),
];
