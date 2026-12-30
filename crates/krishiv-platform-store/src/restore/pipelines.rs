// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The pipelines that start nothing after a restore, and how an administrator lets them start again.
//!
//! A run that began after the backup may still write, and no restored row names it. So a restore marks every pipeline
//! (`writer_unproven`), and only a person who has made sure that the old computes are stopped takes the mark away
//! ([`start`]). What the database does know is checked first: it refuses while a run of the pipeline is alive.

use krishiv_platform_types::{PipelineId, PlatformId as _};
use sqlx::{Connection, PgConnection, Row};
use uuid::Uuid;

use super::{force, held, lift};
use crate::StoreError;
use crate::records::audit::{AuditRecord, Client, Object, Outcome, RecordTable, write};

/// The tables read or changed here. The policies are forced on the owner, who reads every organization's rows.
const TOUCHED: &str = "pipelines,updates,update_asks,computes,compute_members,compute_events,workspaces,audit_records";

/// Whether the member `m` of `compute_members` may still run: its row is not final, it names an object of the backend,
/// or an object of it could not be deleted and the sweep has not said since that it is gone.
pub const MEMBER_MAY_RUN: &str = "(m.state NOT IN ('stopped', 'failed') OR m.backend_ref IS NOT NULL OR EXISTS ( \
     SELECT 1 FROM compute_events o WHERE o.org_id = m.org_id AND o.workspace_id = m.workspace_id \
       AND o.member_id = m.id AND o.reason = 'MemberObjectOrphaned' AND NOT EXISTS ( \
         SELECT 1 FROM compute_events g WHERE g.org_id = o.org_id AND g.workspace_id = o.workspace_id \
           AND g.member_id = o.member_id AND g.reason = 'MemberOrphanRemoved' AND g.at >= o.at)))";

/// A pipeline that starts nothing until [`start`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marked {
    /// Its id.
    pub id: Uuid,
    /// `workspace.pipeline`.
    pub name: String,
}

/// The marked pipelines, by name; deleted ones that can be brought back included. `conn` is the owner's.
///
/// # Errors
/// The database refused a statement.
pub async fn marked(conn: &mut PgConnection) -> Result<Vec<Marked>, StoreError> {
    let mut tx = conn.begin().await?;
    lift_soon(&mut tx, "pipelines,workspaces").await?;
    let marked = sqlx::query(
        "SELECT p.id, w.name || '.' || p.name AS name FROM pipelines p \
         JOIN workspaces w ON (w.org_id, w.id) = (p.org_id, p.workspace_id) \
         WHERE p.writer_unproven ORDER BY 2, 1",
    )
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .map(|row| {
        Ok(Marked {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
        })
    })
    .collect::<Result<_, sqlx::Error>>()?;
    force(&mut tx, "pipelines,workspaces").await?;
    tx.commit().await?;
    Ok(marked)
}

/// Lets the marked pipeline `id` start runs again, and writes that to the audit log of its workspace. The caller has
/// the administrator's word that no run from before the restore still writes. What the engine was asked for before is
/// closed as stopped; the next run settles the old ones. `false`: no such pipeline is marked. `conn` is the owner's.
///
/// # Errors
/// [`StoreError::Refused`] while the install is held or a run of the pipeline is alive; otherwise the database refused
/// a statement, or a table stayed locked for ten seconds. Nothing was changed.
pub async fn start(conn: &mut PgConnection, id: Uuid) -> Result<bool, StoreError> {
    let mut tx = conn.begin().await?;
    let started = start_in(&mut tx, id).await;
    if matches!(started, Ok(true)) {
        tx.commit().await?;
        return started;
    }
    // A dropped transaction is rolled back only when the connection is used again; until then the tables stay locked.
    let undone = tx.rollback().await;
    let started = started?;
    undone?;
    Ok(started)
}

/// [`start`] in the caller's transaction, which it commits only after `true`.
async fn start_in(tx: &mut PgConnection, id: Uuid) -> Result<bool, StoreError> {
    if held(&mut *tx).await? {
        // `restore --undo` can still bring back the database from before, which would not know what starts now.
        return Err(StoreError::Refused(
            "the installation is held after a restore; run `restore release` first".to_owned(),
        ));
    }
    // This locks the tables, so no step of a run goes on between the checks and the commit.
    lift_soon(&mut *tx, TOUCHED).await?;
    let Some(row) = sqlx::query(
        "SELECT org_id::text AS org, workspace_id::text AS workspace, name FROM pipelines \
         WHERE id = $1 AND writer_unproven",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(false);
    };
    let name: String = row.try_get("name")?;
    if let Some(why) = alive(&mut *tx, id).await? {
        return Err(StoreError::Refused(format!(
            "the pipeline {name} ({id}) stays as it is: {why}"
        )));
    }
    let closed = sqlx::query(
        "UPDATE update_asks SET outcome = 'stopped', closed_at = clock_timestamp() \
         WHERE pipeline_id = $1 AND closed_at IS NULL",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected()
    .to_string();
    sqlx::query(
        "UPDATE pipelines SET writer_unproven = false, takeover_update_id = NULL WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
    )
    .bind(row.try_get::<String, _>("org")?)
    .bind(row.try_get::<String, _>("workspace")?)
    .execute(&mut *tx)
    .await?;
    let object = PipelineId::from_uuid(id).to_string();
    let details = [
        ("via", "platformd restore"),
        ("asks_closed", closed.as_str()),
    ];
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        "pipeline.confirm_stopped",
        Outcome::Allowed,
    );
    record.client = Some(Client::Cli);
    record.object = Some(Object {
        kind: "pipeline",
        id: Some(&object),
        name: Some(&name),
    });
    record.details = &details;
    write(&mut *tx, &record).await?;
    force(&mut *tx, TOUCHED).await?;
    Ok(true)
}

/// Why a run of the pipeline `id` may be alive by what the database knows; `None`: nothing says so.
async fn alive(tx: &mut PgConnection, id: Uuid) -> Result<Option<String>, StoreError> {
    let running: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM updates WHERE pipeline_id = $1 AND ended_at IS NULL \
         AND (asked_at IS NOT NULL OR engine_run_id IS NOT NULL))",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if running {
        return Ok(Some("a run of it is under way".to_owned()));
    }
    // An older version stored no asks: its runs name their compute themselves.
    let compute: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT c.name FROM ( \
           SELECT org_id, workspace_id, compute_id, compute_generation FROM update_asks \
           WHERE pipeline_id = $1 AND closed_at IS NULL \
           UNION SELECT org_id, workspace_id, compute_id, compute_generation FROM updates \
           WHERE pipeline_id = $1 AND settled_at IS NULL AND engine_run_id IS NOT NULL) a \
         JOIN computes c ON (c.org_id, c.workspace_id, c.id) = (a.org_id, a.workspace_id, a.compute_id) \
         JOIN compute_members m ON (m.org_id, m.workspace_id, m.compute_id) = (c.org_id, c.workspace_id, c.id) \
         WHERE (extract(epoch FROM m.created_at) * 1000000)::bigint <= a.compute_generation AND {MEMBER_MAY_RUN} \
         ORDER BY 1 LIMIT 1"
    )))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    Ok(compute.map(|compute| {
        format!(
            "a member of the compute {compute} that got one of its runs may still be at work; stop the compute and \
             try again"
        )
    }))
}

/// [`lift`] that gives up after ten seconds: the install serves meanwhile, and others wait behind this.
async fn lift_soon(tx: &mut PgConnection, tables: &str) -> Result<(), StoreError> {
    sqlx::query("SET LOCAL lock_timeout = '10s'")
        .execute(&mut *tx)
        .await?;
    lift(tx, tables).await
}
