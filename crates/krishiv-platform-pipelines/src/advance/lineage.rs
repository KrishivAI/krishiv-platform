// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Telling lineage what the datasets of a run read.
//!
//! A step tells it with what it stores. Where that fails and the run ends all the same, [`Pipelines::tell_left_lineage`]
//! tells it later. So no run waits for lineage because of an earlier one, and nothing is missing when none follows.

use krishiv_platform_api::{
    lineage::{LineageNode, LineageObject, LineagePrincipalKind, LineageRecord, LineageRun},
    store_error,
};
use krishiv_platform_store::{TenantTx, restore};
use krishiv_platform_types::ApiError;
use sqlx::Row as _;
use uuid::Uuid;

use crate::{
    checks::{internal, principal, sql_error},
    deploy::refused,
    pipelines::Pipelines,
    seams::Source,
};

use super::{RUN_COLUMNS, Run};

/// The table that the dataset `$dataset` of the pipeline `$pipeline` has in the run `$run`. NULL where the run's version
/// writes it to no table, whatever it was in another version, and where it reads nothing. A later deploy may have retired
/// its sources.
macro_rules! target_of {
    ($pipeline:literal, $dataset:literal, $run:literal) => {
        concat!(
            "(SELECT s.target_table_id FROM dataset_sources s WHERE s.pipeline_id = ",
            $pipeline,
            " AND s.dataset_name = ",
            $dataset,
            " AND s.target_table_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM updates r JOIN pipeline_versions v \
             ON v.org_id = r.org_id AND v.workspace_id = r.workspace_id AND v.id = r.pipeline_version_id \
             CROSS JOIN LATERAL jsonb_array_elements(v.plan #> '{run,members}') AS m \
             WHERE r.id = ",
            $run,
            " AND m ->> 'name' = ",
            $dataset,
            " AND m ->> 'kind' IN ('sink', 'temporary_view')) ORDER BY s.retired_at DESC NULLS FIRST, s.id LIMIT 1)"
        )
    };
}
pub(super) use target_of;

/// What [`Pipelines::tell_left_lineage`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Told {
    /// Runs whose lineage it told.
    pub told: u32,
    /// Runs whose lineage it could not tell, by why; the next pass tries them again.
    pub skipped: Vec<(Uuid, String)>,
}

impl Pipelines {
    /// Tells lineage what runs committed that ended before it was told, also of a pipeline that is deleted since.
    ///
    /// One that cannot be told does not keep the others from it. While the install is held after a restore it tells none.
    ///
    /// # Errors
    /// The database cannot be asked which runs there are.
    pub async fn tell_left_lineage(&self) -> Result<Told, ApiError> {
        let mut told = Told::default();
        if self.working().is_err() {
            return Ok(told);
        }
        let mut tx = self.store.cross_organization().await.map_err(store_error)?;
        if restore::held(&mut tx).await.map_err(store_error)? {
            tx.rollback().await.map_err(store_error)?;
            return Ok(told);
        }
        // Also refreshes without their target, which a server of the version before wrote.
        let left: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "SELECT DISTINCT u.org_id, u.workspace_id, u.id FROM table_refreshes t JOIN updates u \
             ON u.org_id = t.org_id AND u.workspace_id = t.workspace_id AND u.id = t.update_id \
             WHERE t.committed_at IS NOT NULL AND NOT t.lineage_recorded \
             AND u.ended_at IS NOT NULL AND (u.run_as IS NOT NULL OR u.owner_principal IS NOT NULL) \
             ORDER BY u.org_id, u.workspace_id, u.id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)?;
        for (org, ws, id) in left {
            match self.tell_left(org, ws, id).await {
                Ok(true) => told.told += 1,
                // Another pass told it first, or it has nothing to tell.
                Ok(false) => {}
                Err(e) => told.skipped.push((id, e.message().to_owned())),
            }
        }
        Ok(told)
    }

    /// Whether it told anything.
    async fn tell_left(&self, org: Uuid, ws: Uuid, id: Uuid) -> Result<bool, ApiError> {
        let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{RUN_COLUMNS} WHERE u.id = $1 FOR UPDATE OF u"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?;
        let told = match row {
            Some(row) => self.tell_lineage(&mut tx, &Run::of(&row)?).await?,
            None => false,
        };
        tx.commit().await.map_err(store_error)?;
        Ok(told)
    }

    /// As [`Self::tell_lineage`], for a run that ends now: a failure keeps nothing else from being stored, and
    /// [`Self::tell_left_lineage`] tries again.
    pub(super) async fn told(&self, tx: &mut TenantTx, run: &Run) -> Result<(), ApiError> {
        sqlx::query("SAVEPOINT told")
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        let end = match self.tell_lineage(tx, run).await {
            Ok(_) => "RELEASE SAVEPOINT told",
            Err(_) => "ROLLBACK TO SAVEPOINT told",
        };
        sqlx::query(end)
            .execute(&mut **tx)
            .await
            .map(drop)
            .map_err(sql_error)
    }

    /// Records what each dataset that committed read, unless that is recorded already, and says whether it recorded any.
    pub(super) async fn tell_lineage(
        &self,
        tx: &mut TenantTx,
        run: &Run,
    ) -> Result<bool, ApiError> {
        let sink = &self.working()?.lineage;
        // It read with the rights of whoever the engine ran it as, who may not be the pipeline's owner any more.
        let ran_as = run.ran_as.as_deref().and_then(|id| id.parse().ok());
        let Some(owner) = ran_as.or(run.owner) else {
            // Naming the owner of now would say that somebody read what they did not.
            return Ok(false);
        };
        let committed = sqlx::query(concat!(
            "SELECT t.dataset_name, (extract(epoch FROM t.committed_at) * 1000000)::bigint AS committed_us, \
             coalesce(t.target_table_id, ",
            target_of!("$2", "t.dataset_name", "$1"),
            ") AS target FROM table_refreshes t WHERE t.update_id = $1 AND t.committed_at IS NOT NULL \
             AND NOT t.lineage_recorded ORDER BY t.dataset_name"
        ))
        .bind(run.id)
        .bind(run.pipeline)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
        if committed.is_empty() {
            return Ok(false);
        }
        let mut told = false;
        let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
            .bind(owner)
            .fetch_optional(&mut **tx)
            .await
            .map_err(sql_error)?;
        for row in committed {
            let name: String = row.try_get("dataset_name").map_err(sql_error)?;
            let target: Option<Uuid> = row.try_get("target").map_err(sql_error)?;
            let Some(target) = target else {
                // It wrote no table, and that stays so: nobody has to look at it again.
                recorded(tx, run.id, &name).await?;
                continue;
            };
            let at: i64 = row.try_get("committed_us").map_err(sql_error)?;
            let record = LineageRecord {
                org: run.org,
                workspace: run.ws,
                run: LineageRun::Pipeline { update_id: run.id },
                stream: name.clone(),
                at: jiff::Timestamp::from_microsecond(at)
                    .map_err(|_| internal("a value of a run has no stored form"))?,
                principal_id: principal(owner, kind.as_deref(), None).id,
                principal_kind: match kind.as_deref() {
                    Some("service") => LineagePrincipalKind::Service,
                    Some("agent") => LineagePrincipalKind::Agent,
                    _ => LineagePrincipalKind::Person,
                },
                job_id: None,
                job_run_id: run.job_run,
                pipeline_id: Some(run.pipeline),
                sources: run
                    .sources
                    .iter()
                    .filter(|s| s.dataset == name)
                    .filter_map(node)
                    .collect(),
                targets: vec![LineageNode {
                    object: LineageObject::Table { object_id: target },
                    branch_id: None,
                    name_at_time: Some(name.clone()),
                }],
            };
            // A refusal can come from a statement that failed, and that would end the whole transaction.
            sqlx::query("SAVEPOINT lineage")
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
            let undo = match sink.record(tx, &record).await {
                Ok(_) => {
                    told = true;
                    "RELEASE SAVEPOINT lineage"
                }
                // It will be refused each time, so nobody asks again, and the run does not depend on it.
                Err(e) if refused(&e) => "ROLLBACK TO SAVEPOINT lineage",
                Err(e) => return Err(e),
            };
            sqlx::query(undo)
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
            recorded(tx, run.id, &name).await?;
        }
        Ok(told)
    }
}

/// Writes down that nothing is left to tell of what `run` did to the dataset `name`.
async fn recorded(tx: &mut TenantTx, run: Uuid, name: &str) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE table_refreshes SET lineage_recorded = true WHERE update_id = $1 AND dataset_name = $2",
    )
    .bind(run)
    .bind(name)
    .execute(&mut **tx)
    .await
    .map(drop)
    .map_err(sql_error)
}

/// What a dataset read, as lineage names it; `None` for a source without anything to name it by.
fn node(source: &Source) -> Option<LineageNode> {
    let object = match (source.table_id, source.connection_id, source.path.as_ref()) {
        (Some(object_id), _, _) => LineageObject::Table { object_id },
        (None, Some(connection_id), _) => LineageObject::Outside {
            connection_id,
            remote_name: source.name.clone(),
        },
        (None, None, Some(path)) => LineageObject::Path {
            redacted_url: path.clone(),
        },
        (None, None, None) => return None,
    };
    Some(LineageNode {
        name_at_time: source.table_id.map(|_| source.name.clone()),
        object,
        branch_id: None,
    })
}
