// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The registry of audit actions (AU-R6; AU-T4b): the registered actions, each with the operations that make it,
//! whether it is an audited read, and the fields its `changes` may hold. `platformd`'s `audit_registry` test holds
//! it against every route. The writer does not refuse an unregistered name yet.
//!
//! An action is `<resource>.<verb>`: the resource singular, the verb the imperative of the operation, never a past
//! tense and never an outcome (a record's `outcome` carries it). A custom API action `POST .../{id}:{verb}` is
//! `<resource>.<verb>`. A resource may be of several words (`network.connection`).
//!
//! The registry is a public surface (`GET /api/v1/audit/actions`): actions are only added. A route that makes a
//! record adds its action here, in order of the name, in the PR that adds the route.

use std::fmt;
use std::str::FromStr;

use jiff::civil::Date;
use uuid::Uuid;

/// The public id of an audit record, `aud_<day>_<uuid>` (`aud_20261212_...`). The day is the record's, in UTC: the
/// tables are partitioned by day, so the id alone finds the record in one partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditRecordId {
    /// The day the record was written, in UTC.
    pub day: Date,
    /// The record's id in its table.
    pub id: Uuid,
}

impl fmt::Display for AuditRecordId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day) = (self.day.year(), self.day.month(), self.day.day());
        write!(f, "aud_{year:04}{month:02}{day:02}_{}", self.id)
    }
}

/// A text that is no audit record's id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("is not an audit record's id (`aud_<day>_<uuid>`)")]
pub struct NotAnAuditRecordId;

impl FromStr for AuditRecordId {
    type Err = NotAnAuditRecordId;

    /// Takes the one spelling [`Display`](fmt::Display) writes.
    fn from_str(text: &str) -> Result<Self, NotAnAuditRecordId> {
        let parse = || {
            let (day, id) = text.strip_prefix("aud_")?.split_once('_')?;
            if day.len() != 8 || !day.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            // Year 0 is a valid civil date here but not a day the database takes: no record has it.
            let year: i16 = day.get(..4)?.parse().ok()?;
            if year < 1 {
                return None;
            }
            let day = Date::new(
                year,
                day.get(4..6)?.parse().ok()?,
                day.get(6..)?.parse().ok()?,
            )
            .ok()?;
            let id = Uuid::try_parse(id).ok()?;
            Some(Self { day, id })
        };
        parse()
            .filter(|id| id.to_string() == text)
            .ok_or(NotAnAuditRecordId)
    }
}

/// The longest action name the record tables take.
pub const AUDIT_ACTION_MAX: usize = 127;

/// One field of an action's `changes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditField {
    /// The field's name, as the API names it.
    pub name: &'static str,
    /// Whether it is a secret: the record says it changed, never from what to what.
    pub secret: bool,
}

/// How many records one allowed call of an action leaves. A refused call leaves one and a replay under an
/// `Idempotency-Key` none; a call that is allowed and then fails leaves one, but for [`AuditRecords::DeniedOnly`] and
/// [`AuditRecords::ReadOfOthers`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditRecords {
    /// One, in the transaction of the change; none when the call changed nothing (an empty `PATCH`, the name it has
    /// already, a repeated cancel).
    One,
    /// One for each object that changed, tied by the support id; none when nothing changed.
    EachObject,
    /// None: an allowed call is an access to data, which the query history records (section 5.1 rule 4).
    DeniedOnly,
    /// One, written before the answer, for a read of what others did. None for a read of the caller's own, which the
    /// scope of the request decides and not what it found, and none for a read that fails: it answered nothing.
    ReadOfOthers,
    /// Two, for a call that starts an operation: one at the accept, and one at the operation's end, tied by the
    /// operation's id. A cancel that ends the operation writes the second one, next to the cancel's own.
    AcceptAndEnd {
        /// The action of the end record: the operation's kind.
        end: &'static str,
    },
}

/// One action of the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditAction {
    /// The name a record holds, `<resource>.<verb>`.
    pub action: &'static str,
    /// The ids of the API operations that make it.
    pub operations: &'static [&'static str],
    /// Whether it is an audited read (section 5.1 rule 2).
    pub audited_read: bool,
    /// The fields its `changes` may hold, and no others.
    pub changes: &'static [AuditField],
    /// How many records an allowed call leaves.
    pub records: AuditRecords,
}

impl AuditAction {
    /// The resource: the name up to its last `.`.
    #[must_use]
    pub fn resource(&self) -> &'static str {
        self.action
            .rsplit_once('.')
            .map_or(self.action, |(resource, _)| resource)
    }

    /// The verb: the name after its last `.`.
    #[must_use]
    pub fn verb(&self) -> &'static str {
        self.action.rsplit_once('.').map_or("", |(_, verb)| verb)
    }
}

/// The change of a state: an operation's cancel, a hold's lift.
const STATE: &[AuditField] = &[AuditField {
    name: "state",
    secret: false,
}];

/// The change of an organization's declared cost tag keys.
const COST_TAG_KEYS: &[AuditField] = &[AuditField {
    name: "keys",
    secret: false,
}];

/// The fields of a budget. Its scope and unit change only by its create and its delete.
const BUDGET: &[AuditField] = &[
    plain("name"),
    plain("scope"),
    plain("unit"),
    plain("amount"),
    plain("thresholds"),
    plain("forecast"),
    plain("anomaly"),
    plain("destination_ids"),
    plain("on_exceeded"),
    plain("include_jobs"),
];

/// The change of a name.
const NAME: &[AuditField] = &[AuditField {
    name: "name",
    secret: false,
}];

/// The change of a quota.
const QUOTA: &[AuditField] = &[plain("compute_vcpus")];
const WORKSPACE_QUOTA: &[AuditField] = &[plain("limit")];
/// What a person may change of a job; a new definition is a version, in the record's details.
const JOB: &[AuditField] = &[
    plain("name"),
    plain("run_as"),
    plain("owner_team_id"),
    plain("cost_tags"),
];
/// What the costs of a new job are charged to.
const NEW_JOB: &[AuditField] = &[plain("owner_team_id"), plain("cost_tags")];
/// What a person may change of a pipeline; `files_version` is the number of the version its files are in.
const PIPELINE: &[AuditField] = &[plain("name"), plain("description"), plain("files_version")];

/// What a person may change of a compute.
const COMPUTE: &[AuditField] = &[
    plain("idle_timeout"),
    plain("engine_setting"),
    plain("profile"),
    plain("limits"),
    plain("mode"),
    plain("auto"),
    plain("pinned"),
    plain("url"),
    plain("flight_sql_url"),
    plain("trusts_install_root"),
];

/// What a webhook's change may say. The address is `<changed>` only: its path or query may hold a credential.
const WEBHOOK: &[AuditField] = &[
    plain("name"),
    AuditField {
        name: "url",
        secret: true,
    },
    plain("events"),
    plain("state"),
    plain("owner"),
];

/// What may change of a connection: its name, its options as JSON text, and the ids of its secrets by slot. The
/// values of the secrets are nowhere in a connection.
const CONNECTION: &[AuditField] = &[plain("name"), plain("options"), plain("secret_refs")];

/// What may change of a storage credential: its name and the cloud identity it names, as JSON text (never a key).
const STORAGE_CREDENTIAL: &[AuditField] = &[plain("name"), plain("identity")];

/// What may change of an external location.
const EXTERNAL_LOCATION: &[AuditField] = &[
    plain("name"),
    plain("url"),
    plain("credential_id"),
    plain("read_only"),
];

/// What a workspace admin may change of a context item. That its text changed is a detail: the record does not repeat
/// the text.
const CONTEXT_ITEM: &[AuditField] = &[
    plain("name"),
    plain("source"),
    plain("tables"),
    plain("published"),
];

/// What a change of an alert rule may say: each field as JSON text.
const ALERT_RULE: &[AuditField] = &[
    plain("name"),
    plain("kind"),
    plain("params"),
    plain("for_seconds"),
    plain("enabled"),
    plain("destinations"),
];

/// What a change of the backup schedule may say.
const BACKUP_SCHEDULE: &[AuditField] = &[
    plain("enabled"),
    plain("cron"),
    plain("timezone"),
    plain("keep"),
    plain("target"),
];

/// What a change of a feature flag may say.
const FLAG: &[AuditField] = &[
    plain("description"),
    plain("default"),
    plain("state"),
    plain("scope"),
    plain("value"),
    plain("expires_at"),
];

/// What a compute policy allows.
const COMPUTE_POLICY: &[AuditField] = &[
    plain("sizes_allowed"),
    plain("max_size"),
    plain("idle_min"),
    plain("idle_max"),
    plain("never_allowed"),
    plain("max_computes"),
    plain("profiles_allowed"),
];

/// The mode, and an entry a change added, removed or relabelled.
const NETWORK_ALLOWLIST: &[AuditField] = &[plain("mode"), plain("entries")];

/// The change of an agent's limits.
const AGENT_LIMITS: &[AuditField] = &[
    plain("limits_max_concurrent"),
    plain("limits_max_queued"),
    plain("limits_per_query_memory_bytes"),
    plain("limits_agent_memory_bytes"),
    plain("limits_scan_budget_bytes"),
    plain("limits_scan_budget_period"),
    plain("limits_max_scan_bytes"),
    plain("limits_max_query_seconds"),
    plain("limits_max_result_rows"),
    plain("limits_max_result_bytes"),
    plain("limits_tool_calls_per_minute"),
    plain("limits_max_calls_at_once"),
    plain("default_compute"),
    plain("allow_trigger_run"),
];

/// The change of a workspace's settings for agents.
const AGENT_SETTINGS: &[AuditField] = &[
    plain("mcp_enabled"),
    plain("mcp_data_tools"),
    plain("approval_expiry_seconds"),
    plain("default_mcp_compute"),
    plain("defaults_max_concurrent"),
    plain("defaults_max_queued"),
    plain("defaults_per_query_memory_bytes"),
    plain("defaults_agent_memory_bytes"),
    plain("defaults_scan_budget_bytes"),
    plain("defaults_scan_budget_period"),
    plain("defaults_max_scan_bytes"),
    plain("defaults_max_query_seconds"),
    plain("defaults_max_result_rows"),
    plain("defaults_max_result_bytes"),
    plain("defaults_tool_calls_per_minute"),
    plain("defaults_max_calls_at_once"),
    plain("person_tool_calls_per_minute"),
    plain("person_max_calls_at_once"),
];

/// A field that is no secret.
const fn plain(name: &'static str) -> AuditField {
    AuditField {
        name,
        secret: false,
    }
}

/// The change of a workspace's or a table's maintenance settings.
const MAINTENANCE: &[AuditField] = &[
    plain("expiry_enabled"),
    plain("expiry_keep_days"),
    plain("expiry_keep_last"),
    plain("orphans_enabled"),
    plain("orphans_older_than_days"),
];

/// The change of a retention period.
const RETENTION_DAYS: &[AuditField] = &[AuditField {
    name: "days",
    secret: false,
}];

/// What a new legal hold says.
const HOLD_REASON: &[AuditField] = &[AuditField {
    name: "reason",
    secret: false,
}];

/// An action whose `changes` hold no field.
const fn action(action: &'static str, operations: &'static [&'static str]) -> AuditAction {
    changing(action, operations, &[])
}

/// An action whose `changes` may hold `changes`.
const fn changing(
    action: &'static str,
    operations: &'static [&'static str],
    changes: &'static [AuditField],
) -> AuditAction {
    AuditAction {
        action,
        operations,
        audited_read: false,
        changes,
        records: AuditRecords::One,
    }
}

/// An action that changes several objects in one call.
const fn each(action: &'static str, operations: &'static [&'static str]) -> AuditAction {
    AuditAction {
        records: AuditRecords::EachObject,
        ..changing(action, operations, &[])
    }
}

/// An action that starts an operation of the kind `end`.
const fn starting(
    action: &'static str,
    operations: &'static [&'static str],
    end: &'static str,
) -> AuditAction {
    AuditAction {
        records: AuditRecords::AcceptAndEnd { end },
        ..changing(action, operations, &[])
    }
}

/// The registry, in order of [`AuditAction::action`]. An action with no operation is made by the platform itself (a
/// background task, a start-up step or a command on the machine) or by a route outside the API's route table: the
/// Iceberg REST catalog's creates and registers (`object.create`, `object.register`), `table.commit`, `table.read` and
/// `view.read`. Its drops, renames, view replaces and namespace writes share the actions of the REST API's routes
/// (`object.drop`, `object.rename`, `object.update`, `schema.*`). The token route
/// (`issue_cli_token`) makes `token.issue` for the device grant and `token.exchange` for the token-exchange grant; a
/// route names one action, so `token.exchange` names no operation.
pub static AUDIT_ACTIONS: &[AuditAction] = &[
    action("access.deny", &[]),
    action("access.explain", &["explain_access"]),
    action("access_request.approve", &["approve_access_request"]),
    action("access_request.create", &["create_access_request"]),
    action("access_request.decline", &["decline_access_request"]),
    action("agent.create", &["create_agent"]),
    action("agent.delete", &["delete_agent"]),
    action("agent.resume", &["resume_agent"]),
    action("agent.suspend", &["suspend_agent"]),
    action("agent.transfer", &["transfer_agent"]),
    action("agent.update", &["update_agent"]),
    action("agent_credential.create", &["create_agent_credential"]),
    action("agent_credential.delete", &["delete_agent_credential"]),
    changing(
        "agent_limits.update",
        &["update_agent_limits"],
        AGENT_LIMITS,
    ),
    action("agent_membership.create", &["admit_agent"]),
    action("agent_membership.delete", &["remove_agent"]),
    changing(
        "agent_settings.update",
        &["update_agent_settings"],
        AGENT_SETTINGS,
    ),
    action("alert.create", &["create_alert"]),
    action("alert.delete", &["delete_alert"]),
    action("alert.evaluate", &["evaluate_alert"]),
    action("alert.update", &["update_alert"]),
    changing("alert_rule.create", &["create_alert_rule"], ALERT_RULE),
    action("alert_rule.delete", &["delete_alert_rule"]),
    changing("alert_rule.update", &["update_alert_rule"], ALERT_RULE),
    AuditAction {
        audited_read: true,
        records: AuditRecords::ReadOfOthers,
        ..action(
            "audit.search",
            &[
                "get_audit_record",
                "get_install_audit_record",
                "get_org_audit_record",
                "search_audit",
                "search_install_audit",
                "search_org_audit",
            ],
        )
    },
    action("backfill.cancel", &["cancel_backfill"]),
    action("backup.create", &["create_backup"]),
    action("backup.expire", &[]),
    action("backup.finish", &[]),
    action("backup.restore", &[]),
    changing(
        "backup_schedule.update",
        &["update_backup_schedule"],
        BACKUP_SCHEDULE,
    ),
    action("branch.create", &["create_branch"]),
    action("branch.discard", &["discard_branch"]),
    changing("budget.create", &["create_budget"], BUDGET),
    changing("budget.delete", &["delete_budget"], BUDGET),
    changing("budget.update", &["update_budget"], BUDGET),
    action("catalog.create", &["create_catalog"]),
    action("catalog.drop", &["drop_catalog"]),
    action("catalog.purge", &["purge_catalog"]),
    action("catalog.undrop", &["undrop_catalog"]),
    action("catalog.update", &["patch_catalog"]),
    action("cdc_slot.create", &[]),
    action("cdc_slot.drop", &["drop_cdc_slot"]),
    action("cdc_slot.mark_handled", &["mark_cdc_slot_handled"]),
    action("cdc_slot.unwatch", &["unwatch_cdc_slot"]),
    action("cdc_slot.watch", &["watch_cdc_slot"]),
    action("certification.remove", &["remove_certification"]),
    action("certification.set", &["set_certification"]),
    action("client.consent", &["decide_client_consent"]),
    action("client.register", &["register_mcp_client"]),
    action("compute.create", &["create_compute"]),
    action("compute.delete", &["delete_compute"]),
    action("compute.query_cancel", &["cancel_compute_query"]),
    action(
        "compute.report_token_create",
        &["create_compute_report_token"],
    ),
    action(
        "compute.report_token_revoke",
        &["revoke_compute_report_token"],
    ),
    starting("compute.resize", &["resize_compute"], "compute.resize"),
    starting("compute.restart", &["restart_compute"], "compute.restart"),
    AuditAction {
        records: AuditRecords::DeniedOnly,
        ..action(
            "compute.run",
            &[
                "run_statement",
                "check_compute_access",
                "renew_session_grant",
            ],
        )
    },
    action("compute.session_close", &["close_compute_session"]),
    starting("compute.start", &["start_compute"], "compute.start"),
    starting("compute.stop", &["stop_compute"], "compute.stop"),
    changing("compute.update", &["update_compute"], COMPUTE),
    changing(
        "compute_policy.create",
        &["create_compute_policy"],
        COMPUTE_POLICY,
    ),
    changing(
        "compute_policy.delete",
        &["delete_compute_policy"],
        COMPUTE_POLICY,
    ),
    changing(
        "compute_policy.update",
        &["update_compute_policy"],
        COMPUTE_POLICY,
    ),
    action("connection.cdc_check", &["check_cdc_setup"]),
    action("connection.create", &["create_connection"]),
    action("connection.delete", &["delete_connection"]),
    action("connection.release_refused", &[]),
    AuditAction {
        audited_read: true,
        ..action("connection.secret_released", &["resolve_external_task"])
    },
    starting(
        "connection.test",
        &["finish_external_task", "test_connection"],
        "connection.test",
    ),
    changing("connection.update", &["update_connection"], CONNECTION),
    action("context_item.create", &["create_context_item"]),
    action("context_item.delete", &["delete_context_item"]),
    changing(
        "context_item.update",
        &["update_context_item"],
        CONTEXT_ITEM,
    ),
    changing("cost_tag.declare", &["declare_cost_tags"], COST_TAG_KEYS),
    action("credential.delete", &["delete_my_credential"]),
    action(
        "credential.enrol",
        &["add_passkey_finish", "add_totp_finish"],
    ),
    action("credential.passkey_begin", &["add_passkey_begin"]),
    action("credential.totp_begin", &["add_totp_begin"]),
    action(
        "credential.update",
        &[
            "change_my_password",
            "regenerate_my_recovery_codes",
            "rename_my_credential",
        ],
    ),
    action("dashboard.create", &["create_dashboard"]),
    action("dashboard.delete", &["delete_dashboard"]),
    action("dashboard.restore", &["restore_dashboard"]),
    action("dashboard.run", &["run_dashboard"]),
    action("dashboard.update", &["update_dashboard"]),
    action("external_location.create", &["create_external_location"]),
    action("external_location.delete", &["delete_external_location"]),
    changing(
        "external_location.update",
        &["update_external_location"],
        EXTERNAL_LOCATION,
    ),
    action("file.commit", &["complete_file_upload"]),
    action("file.delete", &["delete_file"]),
    AuditAction {
        audited_read: true,
        ..action("file.download", &["read_file", "authorize_notebook_file"])
    },
    action("file.move", &["move_file"]),
    action("file.restore", &["restore_file"]),
    action("file.upload", &["start_file_upload"]),
    action("file.upload_abort", &["abort_file_upload"]),
    changing("flag.delete", &["delete_flag"], FLAG),
    changing("flag.update", &["update_flag"], FLAG),
    changing("flag_rule.delete", &["delete_flag_rule"], FLAG),
    changing("flag_rule.set", &["set_flag_rule"], FLAG),
    action("git.abort_merge", &["abort_git_merge"]),
    action("git.checkout", &["checkout_git_branch"]),
    action("git.clone", &["create_git_copy"]),
    action("git.commit", &["commit_git_copy"]),
    action("git.delete", &["delete_git_copy"]),
    action("git.discard", &["discard_git_changes"]),
    action("git.pull", &["pull_git_copy"]),
    action("git.push", &["push_git_copy"]),
    action("git.resolve", &["resolve_git_conflict"]),
    each("grant.create", &["add_grants"]),
    each("grant.delete", &["remove_grants"]),
    action("ingest_stream.detach", &["detach_ingest_stream"]),
    action("ingest_stream.resync", &["resync_ingest_stream"]),
    action("install_authority.create", &[]),
    action("job.backfill", &["backfill_job"]),
    changing("job.create", &["create_job"], NEW_JOB),
    action("job.delete", &["delete_job"]),
    AuditAction {
        audited_read: true,
        ..action("job.output.read", &["get_task_output"])
    },
    action("job.pause", &["pause_job"]),
    action("job.resume", &["resume_job"]),
    action("job.run", &["run_job"]),
    changing("job.update", &["update_job"], JOB),
    action("kernel.stop", &["stop_kernel"]),
    changing("legal_hold.create", &[], HOLD_REASON),
    changing("legal_hold.lift", &[], STATE),
    action("mcp_proposal.file", &["mcp_propose_change"]),
    action("mcp_statement.run", &["mcp_run_statement"]),
    action("mcp_token.issue", &["issue_mcp_token"]),
    action("me.update", &["update_me"]),
    changing(
        "network.allowlist.update",
        &["put_network_allowlist"],
        NETWORK_ALLOWLIST,
    ),
    action("network.connection.refused", &[]),
    action("notebook_session.create", &["create_notebook_session"]),
    action("notebook_session.delete", &["delete_notebook_session"]),
    action("notebook_session.expire", &[]),
    action(
        "notebook_session.switch_compute",
        &["switch_notebook_compute"],
    ),
    action("notice.dismiss", &["dismiss_my_notice"]),
    action("object.create", &["create_volume"]),
    action("object.drop", &["drop_object"]),
    action("object.purge", &["purge_object"]),
    action("object.register", &[]),
    action("object.rename", &["rename_object"]),
    action("object.undrop", &["undrop_object"]),
    action("object.update", &["patch_object"]),
    action("oidc_provider.create", &["create_oidc_provider"]),
    action("oidc_provider.delete", &["delete_oidc_provider"]),
    action("oidc_provider.test", &["test_oidc_provider"]),
    action("oidc_provider.update", &["update_oidc_provider"]),
    changing("operation.cancel", &["cancel_operation"], STATE),
    each("org_grant.create", &["add_org_grants"]),
    each("org_grant.delete", &["remove_org_grants"]),
    action("org_mail.delete", &["delete_org_mail"]),
    action("org_mail.set", &["set_org_mail"]),
    action("org_mail.test", &["test_org_mail"]),
    changing("org_operation.cancel", &["cancel_org_operation"], STATE),
    action("org_role_binding.set", &["set_org_role_binding"]),
    action("org_setting.set", &["set_org_setting"]),
    action("organization.recover", &[]),
    action("organization.setup", &["setup"]),
    changing("organization.update", &["update_organization"], NAME),
    changing(
        "organization_quota.set",
        &["set_organization_quotas"],
        QUOTA,
    ),
    action("person.accept", &["accept_invitation"]),
    action("person.add", &["add_person"]),
    action("person.deactivate", &["deactivate_person"]),
    action("person.reactivate", &["reactivate_person"]),
    action("person.reinvite", &["reinvite_person"]),
    action("person.reset_credentials", &["reset_person_credentials"]),
    action("person.reset_second_step", &["reset_person_second_step"]),
    action("person.update", &["update_person"]),
    action("pipeline.confirm_stopped", &[]),
    action("pipeline.create", &["create_pipeline"]),
    action("pipeline.delete", &["delete_pipeline"]),
    action(
        "pipeline.deploy",
        &["deploy_pipeline", "resume_pipeline_deploy"],
    ),
    action("pipeline.pause", &["pause_pipeline"]),
    action("pipeline.resume", &["resume_pipeline"]),
    action("pipeline.run", &["run_pipeline"]),
    action("pipeline.stop", &["stop_pipeline"]),
    action("pipeline.undelete", &["undelete_pipeline"]),
    changing(
        "pipeline.update",
        &["set_pipeline_triggers", "update_pipeline"],
        PIPELINE,
    ),
    action("pipeline.validate", &["validate_pipeline"]),
    action("policy.create", &["create_tag_policy"]),
    action("policy.delete", &["delete_tag_policy"]),
    action("program_secret.remove", &[]),
    action("program_secret.set", &[]),
    // Written by the apply loop, which no request starts.
    action("project_deployment.apply_resource", &[]),
    action("project_deployment.cancel", &["cancel_project_deployment"]),
    action("project_deployment.create", &["create_project_deployment"]),
    AuditAction {
        audited_read: true,
        ..action(
            "project_deployment.download",
            &["get_project_deployment_bundle"],
        )
    },
    action("project_deployment.end", &[]),
    // Written beside the record of an upload, a plan or a deploy that took the files, so no operation makes it.
    action("project_deployment.lose_files", &[]),
    action("project_target.create", &["plan_project_deployment"]),
    action("project_target_name.create", &[]),
    action("proposal.accept", &["accept_proposal"]),
    action("proposal.apply", &[]),
    action("proposal.expire", &[]),
    action("proposal.reject", &["reject_proposal"]),
    action("proposal.withdraw", &["withdraw_proposal"]),
    action("purge.release", &[]),
    action("query.cancel", &["cancel_statement"]),
    changing("quota.set", &["set_workspace_quota"], WORKSPACE_QUOTA),
    action("records.partition_drop", &[]),
    AuditAction {
        audited_read: true,
        ..action("result.download", &["get_statement_result"])
    },
    action("result_share.create", &["create_result_share"]),
    action("result_share.end", &["end_result_share"]),
    AuditAction {
        audited_read: true,
        ..action("result_share.read", &["read_result_share"])
    },
    action("result_share.update", &["change_result_share"]),
    action("resync_request.confirm", &["confirm_resync_request"]),
    action("retention.apply", &[]),
    changing("retention.delete", &[], RETENTION_DAYS),
    changing("retention.update", &[], RETENTION_DAYS),
    action("role_binding.set", &["set_role_binding"]),
    action("run.cancel", &["cancel_run"]),
    action("run.repair", &["repair_run"]),
    starting("sample.install", &["install_samples"], "sample.install"),
    starting("sandbox.stop", &["stop_sandbox"], "sandbox.stop"),
    action("saved_query.create", &["create_saved_query"]),
    action("saved_query.delete", &["delete_saved_query"]),
    action("saved_query.restore", &["restore_saved_query"]),
    action("saved_query.update", &["update_saved_query"]),
    action("schema.create", &["create_schema"]),
    action("schema.drop", &["drop_schema"]),
    action("schema.purge", &["purge_schema"]),
    action("schema.undrop", &["undrop_schema"]),
    action("schema.update", &["patch_schema"]),
    action("secret.create", &["create_secret"]),
    action("secret.rotate", &["rotate_secret"]),
    action("secret.update", &["patch_secret"]),
    action("service_principal.create", &["create_service_principal"]),
    action(
        "service_principal.deactivate",
        &["deactivate_service_principal"],
    ),
    action("service_principal.delete", &["delete_service_principal"]),
    action(
        "service_principal.reactivate",
        &["reactivate_service_principal"],
    ),
    action("service_principal.update", &["update_service_principal"]),
    action("session.delete", &["delete_my_session"]),
    action("session.device_start", &["start_device_sign_in"]),
    action("session.oidc_begin", &["sign_in_oidc_begin"]),
    action("session.passkey_begin", &["sign_in_passkey_begin"]),
    action(
        "session.revoke_all",
        &["revoke_my_sessions", "revoke_person_sessions"],
    ),
    action(
        "session.sign_in",
        &[
            "sign_in_oidc_callback",
            "sign_in_passkey_finish",
            "sign_in_password",
            "sign_in_totp",
        ],
    ),
    action("session.sign_out", &["sign_out"]),
    action("storage_credential.create", &["create_storage_credential"]),
    action("storage_credential.delete", &["delete_storage_credential"]),
    changing(
        "storage_credential.update",
        &["update_storage_credential"],
        STORAGE_CREDENTIAL,
    ),
    action("table.commit", &[]),
    starting("table.load", &["load_table"], "table.load"),
    changing(
        "table.maintenance.update",
        &["set_table_maintenance"],
        MAINTENANCE,
    ),
    AuditAction {
        records: AuditRecords::DeniedOnly,
        ..action("table.read", &[])
    },
    action("table.stats.mute", &["mute_table_stats"]),
    action("table.stats.unmute", &["unmute_table_stats"]),
    action("tag.assign", &["assign_tag"]),
    action("tag.create", &["create_tag"]),
    action("tag.delete", &["delete_tag"]),
    action("tag.unassign", &["unassign_tag"]),
    action("tag.update", &["update_tag"]),
    action("team.create", &["create_team"]),
    action("team.delete", &["delete_team"]),
    action("team.member_add", &["add_team_member"]),
    action("team.member_remove", &["remove_team_member"]),
    action("team.update", &["update_team"]),
    action("ticket.create", &["create_ticket"]),
    action("token.act_as", &[]),
    action("token.compute", &["create_compute_token"]),
    action("token.create", &["create_my_token", "create_service_token"]),
    action(
        "token.delete",
        &[
            "delete_my_current_token",
            "delete_my_token",
            "delete_service_token",
        ],
    ),
    action("token.device_approve", &["approve_device_request"]),
    action("token.device_deny", &["deny_device_request"]),
    action("token.exchange", &[]),
    action("token.gateway", &["create_gateway_token"]),
    action("token.issue", &["issue_cli_token"]),
    action("token.statement", &["create_statement_token"]),
    action("trust_rule.create", &["create_trust_rule"]),
    action("trust_rule.delete", &["delete_trust_rule"]),
    AuditAction {
        records: AuditRecords::DeniedOnly,
        ..action("view.read", &[])
    },
    AuditAction {
        records: AuditRecords::DeniedOnly,
        ..action("volume.credentials", &["get_volume_credentials"])
    },
    changing("webhook.create", &["create_webhook"], WEBHOOK),
    action("webhook.delete", &["delete_webhook"]),
    changing("webhook.update", &["update_webhook"], WEBHOOK),
    starting(
        "workspace.create",
        &["create_workspace"],
        "workspace.create",
    ),
    action("workspace.delete", &["delete_workspace"]),
    changing(
        "workspace.maintenance.update",
        &["set_workspace_maintenance"],
        MAINTENANCE,
    ),
    action("workspace.member_add", &["add_member"]),
    action("workspace.member_remove", &["remove_member"]),
    changing("workspace.rename", &["update_workspace"], NAME),
    changing("workspace.restore", &["restore_workspace"], NAME),
    starting("workspace.retry", &["retry_workspace"], "workspace.create"),
    action("workspace_setting.set", &["set_workspace_setting"]),
];

/// The registry's entry for `action`, if it has one.
#[must_use]
pub fn audit_action(action: &str) -> Option<&'static AuditAction> {
    AUDIT_ACTIONS
        .binary_search_by(|entry| entry.action.cmp(action))
        .ok()
        .and_then(|at| AUDIT_ACTIONS.get(at))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// A lower case word of letters, digits and `_`, as the record tables' check has it.
    fn is_word(word: &str) -> bool {
        word.starts_with(|c: char| c.is_ascii_lowercase())
            && word
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    }

    #[test]
    fn a_record_id_holds_its_day_and_has_one_spelling() {
        let text = "aud_20261212_0b4f9c3e-1d2a-4c5b-8e6f-7a8b9c0d1e2f";
        let id = text.parse::<AuditRecordId>();
        assert_eq!(id.map(|id| id.to_string()), Ok(text.to_owned()));
        assert_eq!(id.map(|id| id.day), Ok(jiff::civil::date(2026, 12, 12)));
        for bad in [
            "",
            "aud_",
            "aud_20261212",
            "aud_20261212_",
            "aud_20261332_0b4f9c3e-1d2a-4c5b-8e6f-7a8b9c0d1e2f",
            "aud_00000101_0b4f9c3e-1d2a-4c5b-8e6f-7a8b9c0d1e2f",
            "aud_2026121_0b4f9c3e-1d2a-4c5b-8e6f-7a8b9c0d1e2f",
            "aud_+0261212_0b4f9c3e-1d2a-4c5b-8e6f-7a8b9c0d1e2f",
            "aud_20261212_0B4F9C3E-1D2A-4C5B-8E6F-7A8B9C0D1E2F",
            "aud_20261212_0b4f9c3e1d2a4c5b8e6f7a8b9c0d1e2f",
            "usr_20261212_0b4f9c3e-1d2a-4c5b-8e6f-7a8b9c0d1e2f",
        ] {
            assert_eq!(
                bad.parse::<AuditRecordId>(),
                Err(NotAnAuditRecordId),
                "{bad}"
            );
        }
    }

    #[test]
    fn names_are_in_order_unique_and_take_the_tables_form() {
        for pair in AUDIT_ACTIONS.windows(2) {
            assert!(
                pair[0].action < pair[1].action,
                "{} comes before {}",
                pair[1].action,
                pair[0].action
            );
        }
        for entry in AUDIT_ACTIONS {
            assert!(entry.action.len() <= AUDIT_ACTION_MAX, "{}", entry.action);
            let words: Vec<&str> = entry.action.split('.').collect();
            assert!(
                words.len() >= 2 && words.iter().all(|w| is_word(w)),
                "{}: `<resource>.<verb>`",
                entry.action
            );
            assert_eq!(
                format!("{}.{}", entry.resource(), entry.verb()),
                entry.action
            );
        }
    }

    #[test]
    fn operations_and_fields_are_named_once_an_entry() {
        for entry in AUDIT_ACTIONS {
            let operations: BTreeSet<_> = entry.operations.iter().collect();
            assert_eq!(operations.len(), entry.operations.len(), "{}", entry.action);
            assert!(
                entry.operations.iter().all(|o| is_word(o)),
                "{}",
                entry.action
            );
            let fields: BTreeSet<_> = entry.changes.iter().map(|f| f.name).collect();
            assert_eq!(fields.len(), entry.changes.len(), "{}", entry.action);
            assert!(
                entry.changes.iter().all(|f| is_word(f.name)),
                "{}",
                entry.action
            );
            assert!(
                !entry.audited_read || entry.changes.is_empty(),
                "{}: a read changes nothing",
                entry.action
            );
        }
    }

    #[test]
    fn an_end_record_is_of_an_action_that_starts_the_same_operation() {
        let mut starts = 0;
        for entry in AUDIT_ACTIONS {
            let AuditRecords::AcceptAndEnd { end } = entry.records else {
                continue;
            };
            starts += 1;
            assert!(!entry.operations.is_empty(), "{}", entry.action);
            assert_eq!(
                audit_action(end).map(|kind| kind.records),
                Some(AuditRecords::AcceptAndEnd { end }),
                "{}: `{end}`",
                entry.action
            );
        }
        assert_eq!(starts, 10);
    }

    #[test]
    fn an_action_is_found_by_its_whole_name() {
        for entry in AUDIT_ACTIONS {
            assert_eq!(audit_action(entry.action), Some(entry));
        }
        for unknown in ["", "operation", "operation.", "operation.cancelled"] {
            assert_eq!(audit_action(unknown), None, "{unknown}");
        }
    }
}
