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
const TOUCHED: &str = "pipelines,updates,update_asks,dataset_holds,computes,compute_members,compute_events,workspaces,audit_records";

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
    /// Its organization.
    pub org: Uuid,
    /// Its workspace. A pipeline's id is unique only within it.
    pub workspace: Uuid,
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
        "SELECT p.org_id, p.workspace_id, p.id, w.name || '.' || p.name AS name FROM pipelines p \
         JOIN workspaces w ON (w.org_id, w.id) = (p.org_id, p.workspace_id) \
         WHERE p.writer_unproven ORDER BY 4, 3, 2",
    )
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .map(|row| {
        Ok(Marked {
            org: row.try_get("org_id")?,
            workspace: row.try_get("workspace_id")?,
            id: row.try_get("id")?,
            name: row.try_get("name")?,
        })
    })
    .collect::<Result<_, sqlx::Error>>()?;
    force(&mut tx, "pipelines,workspaces").await?;
    tx.commit().await?;
    Ok(marked)
}

/// How many workspaces have a pipeline with this id, marked or not. `conn` is the owner's.
///
/// # Errors
/// The database refused a statement.
pub async fn workspaces_with(conn: &mut PgConnection, id: Uuid) -> Result<i64, StoreError> {
    let mut tx = conn.begin().await?;
    lift_soon(&mut tx, "pipelines").await?;
    let count = sqlx::query_scalar("SELECT count(*) FROM pipelines WHERE id = $1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    force(&mut tx, "pipelines").await?;
    tx.commit().await?;
    Ok(count)
}

/// Lets the marked `pipeline` start runs again, and writes that to the audit log of its workspace. The caller has
/// the administrator's word that no run from before the restore still writes. What the engine was asked for before is
/// closed as stopped, and every run that is over here is settled and holds no dataset any more. `false`: the pipeline is
/// not marked. `conn` is the owner's.
///
/// # Errors
/// [`StoreError::Refused`] while the install is held or a run of the pipeline is alive; otherwise the database refused
/// a statement, or a table stayed locked for ten seconds. Nothing was changed.
pub async fn start(conn: &mut PgConnection, pipeline: &Marked) -> Result<bool, StoreError> {
    let mut tx = conn.begin().await?;
    let started = start_in(&mut tx, pipeline).await;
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
async fn start_in(tx: &mut PgConnection, pipeline: &Marked) -> Result<bool, StoreError> {
    if held(&mut *tx).await? {
        // `restore --undo` can still bring back the database from before, which would not know what starts now.
        return Err(StoreError::Refused(
            "the installation is held after a restore; run `restore release` first".to_owned(),
        ));
    }
    // This locks the tables, so no step of a run goes on between the checks and the commit.
    lift_soon(&mut *tx, TOUCHED).await?;
    let Marked {
        org, workspace, id, ..
    } = *pipeline;
    let Some(name) = sqlx::query_scalar::<_, String>(
        "SELECT name FROM pipelines WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND writer_unproven",
    )
    .bind(org)
    .bind(workspace)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(false);
    };
    if let Some(why) = alive(&mut *tx, pipeline).await? {
        return Err(StoreError::Refused(format!(
            "the pipeline {name} ({id}) stays as it is: {why}"
        )));
    }
    let closed = close(&mut *tx, pipeline).await?.to_string();
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
    )
    .bind(org.to_string())
    .bind(workspace.to_string())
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

/// Takes the mark from `pipeline` and ends what is left of its runs from before. Returns how many asks it closed.
async fn close(tx: &mut PgConnection, pipeline: &Marked) -> Result<u64, StoreError> {
    let closed = sqlx::query(
        "UPDATE update_asks SET outcome = 'stopped', closed_at = clock_timestamp() \
         WHERE org_id = $1 AND workspace_id = $2 AND pipeline_id = $3 AND closed_at IS NULL",
    )
    .bind(pipeline.org)
    .bind(pipeline.workspace)
    .bind(pipeline.id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    for statement in [
        // The next run could not settle all of them: it looks at none that never asked the engine, and it can ask the
        // engine nothing about one that an older version started without an answer.
        "UPDATE updates SET settled_at = clock_timestamp() WHERE org_id = $1 AND workspace_id = $2 \
         AND pipeline_id = $3 AND ended_at IS NOT NULL AND settled_at IS NULL",
        "DELETE FROM dataset_holds h USING updates u WHERE u.org_id = $1 AND u.workspace_id = $2 \
         AND u.pipeline_id = $3 AND u.settled_at IS NOT NULL \
         AND (h.org_id, h.workspace_id, h.update_id) = (u.org_id, u.workspace_id, u.id)",
        "UPDATE pipelines SET writer_unproven = false, takeover_update_id = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    ] {
        sqlx::query(statement)
            .bind(pipeline.org)
            .bind(pipeline.workspace)
            .bind(pipeline.id)
            .execute(&mut *tx)
            .await?;
    }
    Ok(closed)
}

/// Why a run of `pipeline` may be alive by what the database knows; `None`: nothing says so.
async fn alive(tx: &mut PgConnection, pipeline: &Marked) -> Result<Option<String>, StoreError> {
    let running: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM updates WHERE org_id = $1 AND workspace_id = $2 AND pipeline_id = $3 \
         AND ended_at IS NULL AND (asked_at IS NOT NULL OR engine_run_id IS NOT NULL))",
    )
    .bind(pipeline.org)
    .bind(pipeline.workspace)
    .bind(pipeline.id)
    .fetch_one(&mut *tx)
    .await?;
    if running {
        return Ok(Some("a run of it is under way".to_owned()));
    }
    // An older version stored no asks. Its runs name their compute themselves, but only once the engine had answered:
    // a start without an answer may be on any compute of the workspace that was up then.
    let compute: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT c.name FROM ( \
           SELECT compute_id, compute_generation AS asked_us FROM update_asks \
           WHERE org_id = $1 AND workspace_id = $2 AND pipeline_id = $3 AND closed_at IS NULL \
           UNION SELECT u.compute_id, coalesce(u.compute_generation, \
             (extract(epoch FROM coalesce(u.asked_last_at, u.asked_at, u.ended_at)) * 1000000)::bigint) \
           FROM updates u WHERE u.org_id = $1 AND u.workspace_id = $2 AND u.pipeline_id = $3 \
             AND u.settled_at IS NULL AND (u.engine_run_id IS NOT NULL OR u.asked_at IS NOT NULL) \
             AND (u.compute_id IS NOT NULL OR NOT EXISTS (SELECT 1 FROM update_asks s \
               WHERE (s.org_id, s.workspace_id, s.update_id) = (u.org_id, u.workspace_id, u.id)))) a \
         JOIN computes c ON c.org_id = $1 AND c.workspace_id = $2 AND (a.compute_id IS NULL OR c.id = a.compute_id) \
         JOIN compute_members m ON (m.org_id, m.workspace_id, m.compute_id) = (c.org_id, c.workspace_id, c.id) \
         WHERE (extract(epoch FROM m.created_at) * 1000000)::bigint <= a.asked_us AND {MEMBER_MAY_RUN} \
         ORDER BY 1 LIMIT 1"
    )))
    .bind(pipeline.org)
    .bind(pipeline.workspace)
    .bind(pipeline.id)
    .fetch_optional(&mut *tx)
    .await?;
    Ok(compute.map(|compute| {
        format!(
            "a member of the compute {compute} that may have got one of its runs may still be at work; stop the compute and \
             try again (an object of it that could not be deleted is looked for every five minutes)"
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
