// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The removal of a deleted workspace's rows once its grace period has ended (`tenancy.md` section 6):
//! housekeeping work `tenancy.workspace_purge`. An unlifted legal hold, a compute or sandbox that still runs, or a
//! compute's hour of usage that is not final yet holds the whole workspace. An object with files stays, with its
//! schema, its catalog and the rows that locate the files, until this purge deletes files too, and so do the rows of
//! [`WITH_FILES`]; every other row goes. Audit and usage records stay ([`KEPT`]), and so does the `workspaces`
//! row, which their retention reads.

use std::sync::{Arc, Mutex, PoisonError};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::records::settings::share_holds;
use krishiv_platform_store::{CrossOrgTx, StoreError};
use uuid::Uuid;

/// The most rows of one table that one step deletes.
const BATCH: i64 = 1_000;

/// The delete of a table's rows of workspace `$2` in organization `$1`: at most `$3` of them in one step, or all of
/// them where the role may read only some columns (`whole`), which a batch cannot name its rows with.
macro_rules! statement {
    ($table:literal) => {
        concat!(
            "DELETE FROM ",
            $table,
            " WHERE (tableoid, ctid) IN (SELECT tableoid, ctid FROM ",
            $table,
            " WHERE org_id = $1 AND workspace_id = $2 LIMIT $3)"
        )
    };
    ($table:literal whole) => {
        concat!(
            "DELETE FROM ",
            $table,
            " WHERE org_id = $1 AND workspace_id = $2 AND $3 > 0"
        )
    };
}

/// Each table with its delete.
macro_rules! tables {
    ($($table:literal $($whole:ident)?,)*) => {
        [$(($table, statement!($table $($whole)?)),)*]
    };
}

/// The tables that locate no file, each before the tables it refers to. A pipeline takes its versions and its claim
/// on its folder with it, so it goes before them. A managed folder lies under the workspace's own prefix, where a
/// folder purge finds it without these rows; a folder the project file named elsewhere is the customer's and stays.
const ROWS: [(&str, &str); 94] = tables![
    "notebook_presence",
    "notebook_kernels" whole,
    "notebook_sessions" whole,
    "sandbox_intervals",
    "sandboxes",
    "compute_auto_decisions",
    "compute_claims",
    "compute_events",
    "compute_intervals",
    "session_grants" whole,
    "compute_members",
    "compute_policies",
    "compute_report_positions",
    "compute_report_state",
    "compute_report_tokens" whole,
    "compute_wakes",
    "agent_workspace_limits",
    "workspace_agent_settings",
    "computes",
    // A Git copy's records before the copy they hang on.
    "git_conflicts",
    "git_operation_paths",
    "git_operations" whole,
    "git_copies",
    "alert_evaluations" whole,
    "alert_states" whole,
    "alert_events" whole,
    "alert_rule_state" whole,
    "alerts" whole,
    "alert_rules" whole,
    "budget_alerts" whole,
    "budgets" whole,
    "webhook_deliveries",
    "webhook_endpoints",
    "backfills",
    "job_run_events",
    "task_attempts",
    "task_values",
    "runs",
    "job_triggers",
    "jobs",
    "job_versions",
    "project_deployment_resources",
    "project_bundles",
    "project_plans",
    "managed_objects",
    "project_targets",
    "project_deployments",
    "project_target_names",
    "project_suffixes",
    "project_storage",
    "project_blobs",
    "projects",
    "pipelines",
    "pipeline_versions",
    "pipeline_files",
    "dataset_sources",
    "query_diagnoses" whole,
    "query_diagnoses_due" whole,
    "query_diagnoses_first_pass" whole,
    "query_live" whole,
    "query_history" whole,
    "console_statements" whole,
    "context_items" whole,
    "saved_queries",
    "dashboards",
    "proposals" whole,
    "operations",
    "sample_installs",
    "lineage_edges" whole,
    "lineage_view_edges" whole,
    "lineage_views" whole,
    "lineage_events" whole,
    "router_changes",
    "router_rows",
    "router_count_receipts",
    "network_allowlist_entries",
    "network_allowlists",
    "mcp_token_ids",
    "oauth_consents" whole,
    "member_preferences",
    "grants",
    "grant_versions",
    "certifications",
    "tag_assignments",
    "tag_policies",
    "tags",
    "external_locations",
    "storage_credentials",
    "connections",
    "role_bindings",
    "workspace_members",
    "maintenance_policies",
    "workspace_settings",
    "workspace_permission_versions",
];

/// The catalog tree and what hangs on it, each before the tables it refers to: emptied when no object has files.
const TREE: [(&str, &str); 24] = tables![
    "branch_tables",
    "branches",
    "commit_log",
    "refused_commits",
    "table_commit_stats",
    "table_scan_stats",
    "table_quality_state",
    "maintenance_runs",
    "table_loads" whole,
    "schema_byte_deltas",
    "object_versions",
    "file_write_handles",
    "file_versions",
    "volume_files",
    "volumes",
    "tables",
    "views",
    "metric_views",
    "functions",
    "secret_versions" whole,
    "secrets",
    "objects",
    "schemas",
    "catalogs",
];

/// The workspace tables the purge leaves: records kept for their retention period, and the cursors of those.
pub const KEPT: [&str; 11] = [
    "audit_records",
    "audit_denial_counts",
    "agent_activity",
    "usage_day_sums",
    "usage_hour_state",
    "usage_hours",
    "usage_late_records",
    "router_bytes",
    "cost_tag_values",
    "retention_settings",
    "system_exports",
];

/// The tables whose rows name stored files and are in no object: left until this purge deletes files too.
pub const WITH_FILES: [&str; 1] = ["notebook_snapshots"];

/// Each table the purge deletes from with its statement, in the order it does.
pub fn statements() -> impl Iterator<Item = (&'static str, &'static str)> {
    ROWS.iter().chain(&TREE).copied()
}

/// An object of workspace `$2` that has files: not rows only, not deleted outright, not an external table.
macro_rules! rows_only {
    () => {
        "(o.kind = ANY($3) OR o.kind = ANY($4) OR EXISTS (SELECT 1 FROM tables t WHERE t.org_id = o.org_id \
          AND t.workspace_id = o.workspace_id AND t.object_id = o.id AND NOT t.managed))"
    };
}

/// Hears why a due workspace is not, or not wholly, removed. Called inside the step's transaction: it must not
/// block.
pub type Report = Arc<dyn Fn(&str) + Send + Sync>;

/// The catalog's object kinds that hold no files (`krishiv_platform_catalog::trash`). The composition hands them in,
/// since modules do not depend on each other.
#[derive(Debug, Clone, Copy)]
pub struct Kinds {
    /// Kinds whose purge deletes rows only.
    pub rows_only: &'static [&'static str],
    /// Kinds that are deleted outright, with no trash.
    pub hard: &'static [&'static str],
}

/// `tenancy.workspace_purge`: every hour, one due workspace per step.
pub struct WorkspacePurge {
    batch: i64,
    kinds: Kinds,
    usage_window_us: i64,
    report: Report,
    /// The last workspace this run has been to.
    after: Mutex<(Uuid, Uuid)>,
}

impl std::fmt::Debug for WorkspacePurge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspacePurge")
            .field("batch", &self.batch)
            .finish_non_exhaustive()
    }
}

impl WorkspacePurge {
    /// The job; `report` hears what it holds. `usage_window_us` is how far back the usage job still splits hours
    /// (`krishiv_platform_records::hours::KEPT`): it finds them through the compute's intervals, so those stay until
    /// every such hour is final.
    #[must_use]
    pub fn new(kinds: Kinds, usage_window_us: i64, report: Report) -> Self {
        Self {
            batch: BATCH,
            kinds,
            usage_window_us,
            report,
            after: Mutex::default(),
        }
    }

    /// With at most `batch` rows of a table in one step (at least 1).
    #[must_use]
    pub fn with_batch(mut self, batch: i64) -> Self {
        self.batch = batch.max(1);
        self
    }

    fn after(&self) -> std::sync::MutexGuard<'_, (Uuid, Uuid)> {
        self.after.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn step(&self, tx: &mut CrossOrgTx, now: Timestamp) -> Result<Step, StoreError> {
        let before = *self.after();
        hold(tx, "", "").await?;
        let due: Option<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT org_id, id FROM workspaces WHERE state = 'deleting' \
               AND purge_after <= timestamptz 'epoch' + $1 * interval '1 microsecond' AND (org_id, id) > ($2, $3) \
             ORDER BY org_id, id LIMIT 1",
        )
        .bind(now.as_microsecond())
        .bind(before.0)
        .bind(before.1)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((org, workspace)) = due else {
            // The next run starts from the front.
            *self.after() = Default::default();
            return Ok(Step::Done);
        };
        // Passed over from here on, so one workspace that fails does not stop those after it.
        *self.after() = (org, workspace);
        hold(tx, &org.to_string(), &workspace.to_string()).await?;
        if self.purge(tx, org, workspace).await? {
            // The next step goes on with this workspace.
            *self.after() = before;
        }
        hold(tx, "", "").await?;
        Ok(Step::More)
    }

    /// Removes what may go of one due workspace; `true` when a table still has rows to delete.
    async fn purge(
        &self,
        tx: &mut CrossOrgTx,
        org: Uuid,
        workspace: Uuid,
    ) -> Result<bool, StoreError> {
        // A restore locks the same row; whoever holds it now is left alone. The time is the database's, as the
        // restore's is: a worker whose clock runs ahead removes nothing that can still be restored.
        let locked: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM workspaces WHERE org_id = $1 AND id = $2 AND state = 'deleting' \
               AND purge_after <= clock_timestamp() FOR UPDATE SKIP LOCKED",
        )
        .bind(org)
        .bind(workspace)
        .fetch_optional(&mut **tx)
        .await?;
        if locked.is_none() {
            return Ok(false);
        }
        share_holds(tx, &org.to_string()).await?;
        let (held, running): (bool, bool) = sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM legal_holds WHERE org_id = $1 AND lifted_at IS NULL), \
                    EXISTS (SELECT 1 FROM compute_members WHERE org_id = $1 AND workspace_id = $2 \
                              AND state NOT IN ('stopped', 'failed')) \
                 OR EXISTS (SELECT 1 FROM sandboxes WHERE org_id = $1 AND workspace_id = $2 \
                              AND state NOT IN ('destroyed', 'refused', 'failed'))",
        )
        .bind(org)
        .bind(workspace)
        .fetch_one(&mut **tx)
        .await?;
        let why = if held {
            Some("a legal hold")
        } else if running {
            Some("a compute or sandbox that still runs")
        } else if self.unsettled(tx, org, workspace).await? {
            Some("usage hours that are not final yet")
        } else {
            None
        };
        if let Some(why) = why {
            (self.report)(&format!("workspace {workspace} of {org} is held by {why}"));
            return Ok(false);
        }
        let files: bool = sqlx::query_scalar(concat!(
            "SELECT EXISTS (SELECT 1 FROM objects o WHERE o.org_id = $1 AND o.workspace_id = $2 AND NOT ",
            rows_only!(),
            ")"
        ))
        .bind(org)
        .bind(workspace)
        .bind(self.kinds.rows_only)
        .bind(self.kinds.hard)
        .fetch_one(&mut **tx)
        .await?;
        if self.delete(tx, &ROWS, org, workspace).await? {
            return Ok(true);
        }
        let snapshots: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM notebook_snapshots WHERE org_id = $1 AND workspace_id = $2)",
        )
        .bind(org)
        .bind(workspace)
        .fetch_one(&mut **tx)
        .await?;
        if snapshots {
            (self.report)(&format!(
                "workspace {workspace} of {org} keeps its notebook snapshots: this purge deletes no files yet"
            ));
        }
        if !files {
            return self.delete(tx, &TREE, org, workspace).await;
        }
        // Views, functions, secrets and external tables go; their schemas and catalogs stay for the rest.
        sqlx::query(concat!(
            "DELETE FROM objects o WHERE o.org_id = $1 AND o.workspace_id = $2 AND ",
            rows_only!()
        ))
        .bind(org)
        .bind(workspace)
        .bind(self.kinds.rows_only)
        .bind(self.kinds.hard)
        .execute(&mut **tx)
        .await?;
        (self.report)(&format!(
            "workspace {workspace} of {org} keeps its objects with files: this purge deletes no files yet"
        ));
        Ok(false)
    }

    /// Whether an hour in which a member ran is still to be split: the usage job's own test (`hours::due`).
    async fn unsettled(
        &self,
        tx: &mut CrossOrgTx,
        org: Uuid,
        workspace: Uuid,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 \
             FROM (SELECT now() - $3 * interval '1 microsecond' AS at) oldest, compute_intervals i, \
                  generate_series(date_trunc('hour', greatest(i.started_at, oldest.at), 'UTC'), \
                                  coalesce(i.stopped_at, now()) - interval '1 microsecond', interval '1 hour') AS h (hour) \
             WHERE i.org_id = $1 AND i.workspace_id = $2 AND coalesce(i.stopped_at, now()) > oldest.at \
               AND h.hour + interval '1 hour' > oldest.at AND h.hour < now() \
               AND NOT EXISTS (SELECT FROM usage_hour_state s \
                               WHERE s.org_id = i.org_id AND s.workspace_id = i.workspace_id \
                                 AND s.compute_id = i.compute_id::text AND s.member_id = i.member_id::text \
                                 AND s.hour_start = h.hour AND s.state = 'final'))",
        )
        .bind(org)
        .bind(workspace)
        .bind(self.usage_window_us)
        .fetch_one(&mut **tx)
        .await?)
    }

    /// Empties `tables` of the workspace in order, stopping at the first that fills a batch.
    async fn delete(
        &self,
        tx: &mut CrossOrgTx,
        tables: &[(&'static str, &'static str)],
        org: Uuid,
        workspace: Uuid,
    ) -> Result<bool, StoreError> {
        for (_, sql) in tables {
            let done = sqlx::query(*sql)
                .bind(org)
                .bind(workspace)
                .bind(self.batch)
                .execute(&mut **tx)
                .await?;
            if done.rows_affected() >= self.batch.unsigned_abs() {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

async fn hold(tx: &mut CrossOrgTx, org: &str, workspace: &str) -> Result<(), StoreError> {
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
    )
    .bind(org)
    .bind(workspace)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

impl Work for WorkspacePurge {
    fn name(&self) -> &'static str {
        "tenancy.workspace_purge"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx, now))
    }
}
