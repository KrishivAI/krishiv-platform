// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `system.lineage.tables` (LI-1d): one row per run, source and target, as workspace admins read it.
//!
//! [`COLUMNS`] is the table's fixed shape and [`LineageRow`] one row in it. [`rows_after`] gives the stored events as
//! rows in the order of their `position`, the order in which the export to the workspace's `system` tables goes on
//! where it stopped. An event has no position until the database stamps it, so an event of a transaction that commits
//! late is never skipped. [`SystemLineage`] gives the same rows to a caller, admins only.
//!
//! The rows name the tables of every schema, other people's personal ones too. [`SystemLineage`] records no such read
//! yet: before SQL or a route shows the table to people, an admin's read of them has to become an audited one.

use std::sync::Arc;

use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::{Caller, store_error, time_text};
use krishiv_platform_store::Store;
use krishiv_platform_types::{
    ApiError, ErrorCode, JobId, PlatformId, RunId, TableId, VolumeId, WorkspaceId,
};
use serde::Serialize;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::lineage::database_error;

/// The table's full name.
pub const TABLE: &str = "system.lineage.tables";

/// The version of the shape: the table property `krishiv.schema.version`. A new column goes to the end.
pub const SCHEMA_VERSION: u32 = 1;

/// The most rows of one read.
pub const MAX_ROWS: i64 = 10_000;

/// One column of the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Column {
    /// The name.
    pub name: &'static str,
    /// The SQL type.
    pub sql_type: &'static str,
    /// Whether it can be null.
    pub nullable: bool,
}

const fn column(name: &'static str, sql_type: &'static str, nullable: bool) -> Column {
    Column {
        name,
        sql_type,
        nullable,
    }
}

/// The columns, in order.
///
/// An outside object and a path have no catalog id, and a run that is no query (an ingest or a sync) has no compute,
/// session or query.
pub const COLUMNS: [Column; 16] = [
    column("workspace_id", "STRING", false),
    column("event_time", "TIMESTAMP", false),
    column("source_table_id", "STRING", true),
    column("source_table_name", "STRING", false),
    column("target_table_id", "STRING", true),
    column("target_table_name", "STRING", false),
    column("compute_id", "STRING", true),
    column("session_id", "STRING", true),
    column("query_id", "STRING", true),
    column("principal_id", "STRING", false),
    column("principal_kind", "STRING", false),
    column("job_id", "STRING", true),
    column("job_run_id", "STRING", true),
    column("event_date", "DATE", false),
    column("edge_kind", "STRING", false),
    column("pipeline_id", "STRING", true),
];

/// One row, with the fields in the order of [`COLUMNS`]. Times are UTC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LineageRow {
    /// The workspace.
    pub workspace_id: String,
    /// When the run ended.
    pub event_time: String,
    /// The catalog id of what was read; `None` for an outside object and a path.
    pub source_table_id: Option<String>,
    /// What it was called then: `connection:<connection>/<remote name>` for an outside object, the address for a path.
    pub source_table_name: String,
    /// The catalog id of what was written, as for the source.
    pub target_table_id: Option<String>,
    /// What it was called then, as for the source.
    pub target_table_name: String,
    /// The compute, for a query.
    pub compute_id: Option<String>,
    /// The session, for a query.
    pub session_id: Option<String>,
    /// The query.
    pub query_id: Option<String>,
    /// Whom it ran as.
    pub principal_id: String,
    /// `person`, `service` or `agent`.
    pub principal_kind: String,
    /// The job, when a job ran it.
    pub job_id: Option<String>,
    /// The job's run.
    pub job_run_id: Option<String>,
    /// The day of `event_time`.
    pub event_date: String,
    /// `query`, `pipeline`, `refresh`, `ingest` or `sync`.
    pub edge_kind: String,
    /// The pipeline, as a plain UUID: pipelines have no prefixed id.
    pub pipeline_id: Option<String>,
}

/// A row and where it stands in the export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionedRow {
    /// Greater than that of every row before it.
    pub position: i64,
    /// The row.
    pub row: LineageRow,
}

/// One end of an edge as it is stored.
struct End {
    kind: String,
    id: Option<Uuid>,
    text: Option<String>,
    name: Option<String>,
}

impl End {
    /// The id and the name of the table's columns. A name that was not known then is the id.
    fn columns(self) -> (Option<String>, String) {
        let Some(id) = self.id else {
            return (None, self.text.or(self.name).unwrap_or(self.kind));
        };
        if self.kind == "outside" {
            let connection = self.name.unwrap_or_else(|| id.to_string());
            let remote = self.text.unwrap_or_default();
            return (None, format!("connection:{connection}/{remote}"));
        }
        let id = if self.kind == "volume" {
            VolumeId::from_uuid(id).to_string()
        } else {
            TableId::from_uuid(id).to_string()
        };
        let name = self.name.unwrap_or_else(|| id.clone());
        (Some(id), name)
    }
}

/// At most `limit` rows (at least one, at most [`MAX_ROWS`]) after the position `after`, in order, in a transaction of
/// the workspace. `after` is 0 for the first read. Nothing is checked here: a caller that answers a person uses
/// [`SystemLineage`].
///
/// # Errors
///
/// When the database fails.
pub async fn rows_after(
    conn: &mut PgConnection,
    org: Uuid,
    workspace: Uuid,
    after: i64,
    limit: i64,
) -> Result<Vec<PositionedRow>, ApiError> {
    let events = sqlx::query!(
        r#"SELECT position AS "position!", (extract(epoch FROM at) * 1000000)::bigint AS "at!",
                  to_char(at AT TIME ZONE 'UTC', 'YYYY-MM-DD') AS "date!", kind,
                  source_kind, source_id, source_text, source_name,
                  target_kind, target_id, target_text, target_name,
                  compute_id, session_id, query_id, principal_id, principal_kind, job_id, job_run_id, pipeline_id
           FROM lineage_events
           WHERE org_id = $1 AND workspace_id = $2 AND position > $3
           ORDER BY position
           LIMIT $4"#,
        org,
        workspace,
        after,
        limit.clamp(1, MAX_ROWS),
    )
    .fetch_all(conn)
    .await
    .map_err(database_error)?;
    events
        .into_iter()
        .map(|e| {
            let (source_table_id, source_table_name) = End {
                kind: e.source_kind,
                id: e.source_id,
                text: e.source_text,
                name: e.source_name,
            }
            .columns();
            let (target_table_id, target_table_name) = End {
                kind: e.target_kind,
                id: e.target_id,
                text: e.target_text,
                name: e.target_name,
            }
            .columns();
            Ok(PositionedRow {
                position: e.position,
                row: LineageRow {
                    workspace_id: WorkspaceId::from_uuid(workspace).to_string(),
                    event_time: time_text(e.at)?,
                    source_table_id,
                    source_table_name,
                    target_table_id,
                    target_table_name,
                    compute_id: e.compute_id,
                    session_id: e.session_id,
                    query_id: e.query_id,
                    principal_id: e.principal_id,
                    principal_kind: e.principal_kind,
                    job_id: e.job_id.map(|id| JobId::from_uuid(id).to_string()),
                    job_run_id: e.job_run_id.map(|id| RunId::from_uuid(id).to_string()),
                    event_date: e.date,
                    edge_kind: e.kind,
                    pipeline_id: e.pipeline_id.map(|id| id.to_string()),
                },
            })
        })
        .collect()
}

/// The table for a caller: the store, and the question whether the caller administers the workspace.
#[derive(Clone)]
pub struct SystemLineage {
    store: Store,
    admin: Arc<dyn HoldsCheck>,
}

impl std::fmt::Debug for SystemLineage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemLineage").finish_non_exhaustive()
    }
}

impl SystemLineage {
    /// Over `store`; `admin` is asked whether the caller holds `manage` on the workspace.
    #[must_use]
    pub fn new(store: Store, admin: Arc<dyn HoldsCheck>) -> Self {
        Self { store, admin }
    }

    /// [`rows_after`] for `caller`.
    ///
    /// # Errors
    ///
    /// `permission_denied` for a caller who does not administer the workspace, and when the database fails.
    pub async fn read(
        &self,
        caller: &Caller,
        workspace: Uuid,
        after: i64,
        limit: i64,
    ) -> Result<Vec<PositionedRow>, ApiError> {
        let params = [(
            "ws".to_owned(),
            WorkspaceId::from_uuid(workspace).to_string(),
        )];
        if !self
            .admin
            .holds(caller, "manage", "workspace", &params)
            .await?
        {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                format!("Only workspace admins can read {TABLE}."),
            )
            .with_hint("Ask a workspace admin."));
        }
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace)
            .await
            .map_err(store_error)?;
        rows_after(&mut tx, caller.org_id, workspace, after, limit).await
    }
}
