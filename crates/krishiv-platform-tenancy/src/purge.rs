// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The removal of a deleted workspace once its grace period has ended (`tenancy.md` section 6): housekeeping work
//! `tenancy.workspace_purge`. An unlifted legal hold, a compute or sandbox that still runs, or a compute's hour of
//! usage that is not final yet holds the whole workspace. Audit and usage records stay ([`KEPT`]), and so does the
//! `workspaces` row, which their retention reads.
//!
//! **Files.** This job deletes no table's or volume's files itself. It ends the time in the trash of every object that
//! has files, live and dropped alike, and the catalog's trash purge deletes each object's own folder and then its row,
//! with that purge's safety stop. The rows that locate files ([`TREE`]) go only when no such object is left. Just
//! before them go the folders of the workspace that belong to no object ([`WorkspaceFolders`]). Every step can be
//! repeated, so a run that stops half-way is taken up by the next one, and what cannot be deleted keeps its rows.

use std::sync::{Arc, Mutex, PoisonError};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::records::settings::share_holds;
use krishiv_platform_store::{CrossOrgTx, StoreError};
use sqlx::PgConnection;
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

// The tables are in one file per feature, under `purge/`. A new feature adds its own file and lists it below, at
// the place its tables have in the delete order.
mod alerts;
mod branches;
mod catalog;
mod clients;
mod compute;
mod connections;
mod files;
mod git;
mod governance;
mod jobs;
mod lineage;
mod maintenance;
mod members;
mod notebooks;
mod pipelines;
mod projects;
mod queries;
mod webhooks;

/// The tables that locate no file, each before the tables it refers to. A pipeline takes its versions and its claim
/// on its folder with it, so it goes before them. The managed folders of pipelines lie in one folder of the workspace,
/// which [`WorkspaceFolders`] deletes without these rows; a folder the project file named elsewhere is the customer's
/// and stays.
const ROWS: &[&[(&str, &str)]] = &[
    notebooks::ROWS,
    compute::ROWS,
    git::ROWS,
    alerts::ROWS,
    webhooks::ROWS,
    jobs::ROWS,
    projects::ROWS,
    pipelines::ROWS,
    queries::ROWS,
    lineage::ROWS,
    clients::ROWS,
    governance::ROWS,
    connections::ROWS,
    members::ROWS,
];

/// The catalog tree and what hangs on it, each before the tables it refers to: emptied when no object has files. A
/// notebook's saved outputs are files of a hidden volume, so the rows that name them go here too.
const TREE: &[&[(&str, &str)]] = &[
    notebooks::TREE,
    branches::TREE,
    maintenance::TREE,
    files::TREE,
    catalog::TREE,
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

/// Each table the purge deletes from with its statement, in the order it does.
pub fn statements() -> impl Iterator<Item = (&'static str, &'static str)> {
    ROWS.iter().chain(TREE).copied().flatten().copied()
}

/// Whether the object `o` has no files: rows only (`$3`), deleted outright (`$4`), or an external table.
macro_rules! rows_only {
    () => {
        "(o.kind = ANY($3) OR o.kind = ANY($4) OR EXISTS (SELECT 1 FROM tables t WHERE t.org_id = o.org_id \
          AND t.workspace_id = o.workspace_id AND t.object_id = o.id AND NOT t.managed))"
    };
}

/// What [`WorkspaceFolders`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Emptied {
    /// Nothing is left in them: the workspace's last rows may go.
    Done,
    /// Some files went and some are left: the step commits and the next one goes on. Only after progress.
    More,
    /// They cannot be deleted now; the implementation tells the operator why. The next run tries again.
    Held,
}

/// Deletes the folders of a workspace that belong to no object of its catalog: those its pipelines keep their state in.
pub trait WorkspaceFolders: Send + Sync {
    /// Empties them. `conn` is the purge's transaction under the workspace's settings, with the workspace's row locked.
    /// The deletion cannot be rolled back with it, so a repeat must be safe. An error undoes the step: a storage that
    /// fails is [`Emptied::Held`] instead.
    fn empty<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        org_id: Uuid,
        workspace_id: Uuid,
    ) -> BoxFuture<'a, Result<Emptied, StoreError>>;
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
    folders: Option<Arc<dyn WorkspaceFolders>>,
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
            folders: None,
            after: Mutex::default(),
        }
    }

    /// With the removal of the folders that belong to no object. Without it an install has no store for them.
    #[must_use]
    pub fn with_folders(mut self, folders: Option<Arc<dyn WorkspaceFolders>>) -> Self {
        self.folders = folders;
        self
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
        if self.delete(tx, ROWS, org, workspace).await? {
            return Ok(true);
        }
        if self.end_trash_time(tx, org, workspace).await? {
            return Ok(true);
        }
        let files: i64 = sqlx::query_scalar(concat!(
            "SELECT count(*) FROM objects o WHERE o.org_id = $1 AND o.workspace_id = $2 AND NOT ",
            rows_only!()
        ))
        .bind(org)
        .bind(workspace)
        .bind(self.kinds.rows_only)
        .bind(self.kinds.hard)
        .fetch_one(&mut **tx)
        .await?;
        if files > 0 {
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
                "workspace {workspace} of {org} waits for the trash purge to delete the files of {files} objects"
            ));
            return Ok(false);
        }
        if let Some(folders) = &self.folders {
            // Every workspace has catalogs until its last rows go, so one that is gone is not listed again every hour.
            let tree: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM catalogs WHERE org_id = $1 AND workspace_id = $2)",
            )
            .bind(org)
            .bind(workspace)
            .fetch_one(&mut **tx)
            .await?;
            if tree {
                match folders.empty(tx, org, workspace).await? {
                    Emptied::Done => {}
                    Emptied::More => return Ok(true),
                    Emptied::Held => return Ok(false),
                }
            }
        }
        self.delete(tx, TREE, org, workspace).await
    }

    /// Ends the time in the trash of the workspace's objects with files, a batch in one step: a live one goes into the
    /// trash, and one dropped earlier waits no longer than it. `true` when there may be more. The end is now and not
    /// the workspace's own, so a release of the trash purge's safety stop given earlier never covers them. A purge that
    /// somebody had requested becomes one of these: the stop of requested purges is the workspace's and nobody can
    /// release it once the workspace is gone.
    async fn end_trash_time(
        &self,
        tx: &mut CrossOrgTx,
        org: Uuid,
        workspace: Uuid,
    ) -> Result<bool, StoreError> {
        let ended = sqlx::query(concat!(
            "UPDATE objects SET deleted_at = coalesce(deleted_at, clock_timestamp()), \
                    purge_after = clock_timestamp(), purge_requested_at = NULL \
             WHERE org_id = $1 AND workspace_id = $2 AND id IN \
               (SELECT o.id FROM objects o WHERE o.org_id = $1 AND o.workspace_id = $2 \
                  AND (o.deleted_at IS NULL OR o.purge_after > clock_timestamp() \
                       OR o.purge_requested_at IS NOT NULL) AND NOT ",
            rows_only!(),
            " ORDER BY o.id LIMIT $5)"
        ))
        .bind(org)
        .bind(workspace)
        .bind(self.kinds.rows_only)
        .bind(self.kinds.hard)
        .bind(self.batch)
        .execute(&mut **tx)
        .await?;
        Ok(ended.rows_affected() >= self.batch.unsigned_abs())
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
        tables: &[&[(&'static str, &'static str)]],
        org: Uuid,
        workspace: Uuid,
    ) -> Result<bool, StoreError> {
        for part in tables {
            for (_, sql) in *part {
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
