// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The jobs that stand behind a pipeline.
//!
//! A pipeline's run is a job run with one task, so that the queue, the leases and the take-over of a lost process are
//! those of every other run. The job it belongs to is made here and is not a job of the user's: the jobs API neither
//! lists nor names it or its runs, and the pipeline's own routes show them.

use std::collections::BTreeMap;

use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::ApiError;
use uuid::Uuid;

use crate::definition::{JobDefinition, TaskDefinition};
use crate::errors::{internal, sql_error};
use crate::jobs::definition_json;
use crate::model::{RunIf, TaskKind};
use crate::outcome;
use crate::runs::{ManualRun, actor, create_run, holder};

/// Keeps the jobs of the user's, of the row `j` of `jobs`.
pub(crate) const OF_THE_USER: &str = "NOT starts_with(j.managed_by, 'pipeline:')";

/// Keeps the runs of the user's jobs, of the row `r` of `runs`. The runs of a deleted job stay.
pub(crate) const RUN_OF_THE_USER: &str = "NOT EXISTS (SELECT 1 FROM jobs m WHERE m.org_id = r.org_id \
     AND m.workspace_id = r.workspace_id AND m.id = r.job_id AND starts_with(m.managed_by, 'pipeline:'))";

/// The key of the only task.
const TASK: &str = "refresh";

/// The pipeline whose job runs, as it is now.
#[derive(Debug, Clone, Copy)]
pub struct PipelineJob<'a> {
    /// The pipeline.
    pub pipeline: Uuid,
    /// Its name, which its runs carry.
    pub name: &'a str,
    /// Whose rights its runs have.
    pub owner: Uuid,
    /// The compute that its runs use, as a job's definition names it.
    pub compute: &'a str,
}

fn managed_by(pipeline: Uuid) -> String {
    format!("pipeline:{pipeline}")
}

/// The job's place among the workspace's names. A name that a user gives holds no control character, so none is equal.
fn hidden_key(pipeline: Uuid) -> String {
    format!("\u{1}pipeline:{pipeline}")
}

fn definition_of(compute: &str) -> JobDefinition {
    JobDefinition {
        tasks: vec![TaskDefinition {
            key: TASK.to_owned(),
            kind: TaskKind::PipelineRefresh,
            statements: Vec::new(),
            file: None,
            expression: None,
            job: None,
            image: None,
            command: Vec::new(),
            items: None,
            task: None,
            concurrency: None,
            parameters: BTreeMap::new(),
            when: BTreeMap::new(),
            after: Vec::new(),
            run_if: RunIf::default(),
            // A run that could not start, or whose compute was lost, is started again by the pipeline itself.
            retries: 0,
            retry_backoff_seconds: 30,
            timeout_seconds: None,
            capture_result: false,
            ingest: None,
            dbt: None,
        }],
        triggers: Vec::new(),
        parameters: BTreeMap::new(),
        timeout_seconds: None,
        compute: compute.to_owned(),
        pause_after_failures: None,
    }
}

/// Queues a run of the pipeline's job in `tx`, and answers its id. The job is made by the first run, and follows the
/// pipeline's name, owner and compute.
///
/// # Errors
/// The store failed, or the job has 50 runs that are not over.
pub async fn queue_run(
    tx: &mut TenantTx,
    caller: &Caller,
    ws: Uuid,
    of: PipelineJob<'_>,
) -> Result<Uuid, ApiError> {
    let definition = definition_of(of.compute);
    let (job, version) = settle_job(tx, caller, ws, of, &definition).await?;
    let new = ManualRun {
        holder: holder(caller, ws),
        actor: actor(caller),
        job_id: job,
        job_name: of.name,
        version_id: version,
        actor_principal: caller.principal_id,
        run_as: of.owner,
        parameters: BTreeMap::new(),
        key: None,
    };
    create_run(tx, new, &definition).await
}

/// The pipeline's job and its current version, made or brought up to date.
async fn settle_job(
    tx: &mut TenantTx,
    caller: &Caller,
    ws: Uuid,
    of: PipelineJob<'_>,
    definition: &JobDefinition,
) -> Result<(Uuid, Uuid), ApiError> {
    let (value, hash) = definition_json(definition)?;
    let first = Uuid::now_v7();
    // Two first runs of one pipeline: the second waits here for the first, then finds its job below. `paused` keeps the
    // sweeper from pausing the job for its failures and from sending notices about it; no run waits for it.
    let made = sqlx::query(
        "INSERT INTO jobs (org_id, workspace_id, id, name, name_key, managed_by, paused, owner_principal, \
                           run_as_principal, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, true, $7, $7, $8) \
         ON CONFLICT (org_id, workspace_id, name_key) DO NOTHING",
    )
    .bind(caller.org_id)
    .bind(ws)
    .bind(first)
    .bind(of.name)
    .bind(hidden_key(of.pipeline))
    .bind(managed_by(of.pipeline))
    .bind(of.owner)
    .bind(caller.principal_id)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?
    .rows_affected();
    // Locked before its version is read, so that the version is the one a change that held the lock has made.
    let job: Uuid = sqlx::query_scalar("SELECT id FROM jobs WHERE name_key = $1 FOR UPDATE")
        .bind(hidden_key(of.pipeline))
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
    let current: Option<(Uuid, i32, Vec<u8>)> = sqlx::query_as(
        "SELECT v.id, v.number, v.definition_hash FROM jobs j JOIN job_versions v \
             ON v.org_id = j.org_id AND v.workspace_id = j.workspace_id AND v.id = j.current_version_id \
         WHERE j.id = $1",
    )
    .bind(job)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    if made == 0 && current.is_none() {
        return Err(internal("a pipeline's job has no version"));
    }
    let number = current.as_ref().map_or(1, |(_, number, _)| number + 1);
    let version = match current {
        Some((id, _, saved)) if saved == hash => id,
        _ => {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO job_versions (org_id, workspace_id, id, job_id, number, definition, definition_hash, \
                                           source, created_by) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, 'pipeline', $8)",
            )
            .bind(caller.org_id)
            .bind(ws)
            .bind(id)
            .bind(job)
            .bind(number)
            .bind(value)
            .bind(hash)
            .bind(caller.principal_id)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
            id
        }
    };
    sqlx::query(
        "UPDATE jobs SET name = $2, owner_principal = $3, run_as_principal = $3, current_version_id = $4, \
         version = version + 1, updated_at = now() \
         WHERE id = $1 AND (name, owner_principal, run_as_principal, current_version_id) \
                           IS DISTINCT FROM ($2, $3, $3, $4)",
    )
    .bind(job)
    .bind(of.name)
    .bind(of.owner)
    .bind(version)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok((job, version))
}

/// Cancels the job run `run` of the pipeline in `tx`. A run that is over, or that is not the pipeline's, is left.
///
/// # Errors
/// The store failed.
pub async fn cancel_run(
    tx: &mut TenantTx,
    caller: &Caller,
    ws: Uuid,
    pipeline: Uuid,
    run: Uuid,
) -> Result<(), ApiError> {
    let of_it: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM runs r JOIN jobs j \
             ON j.org_id = r.org_id AND j.workspace_id = r.workspace_id AND j.id = r.job_id \
         WHERE r.id = $1 AND j.managed_by = $2)",
    )
    .bind(run)
    .bind(managed_by(pipeline))
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    if of_it {
        outcome::cancel(tx, &holder(caller, ws), actor(caller), run)
            .await
            .map_err(store_error)?;
    }
    Ok(())
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    /// Whether it was cancelled.
    pub cancelled: bool,
    /// The class its last attempt failed with, when there was one.
    pub class: Option<String>,
    /// The text its last attempt failed with, when there was one.
    pub message: Option<String>,
}

/// How the run `run` ended; `None` while it is not over. One that is not there any more counts as cancelled.
///
/// # Errors
/// The store failed.
pub async fn run_end(tx: &mut TenantTx, run: Uuid) -> Result<Option<Ended>, ApiError> {
    let row: Option<(bool, bool, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT r.ended_at IS NOT NULL, r.state = 'cancelled', a.error_class, a.error_message FROM runs r \
         LEFT JOIN LATERAL (SELECT t.error_class, t.error_message FROM task_attempts t \
             WHERE t.org_id = r.org_id AND t.workspace_id = r.workspace_id AND t.run_id = r.id \
             ORDER BY t.repair_pass DESC, t.attempt DESC LIMIT 1) a ON true \
         WHERE r.id = $1",
    )
    .bind(run)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(match row {
        None => Some(Ended {
            cancelled: true,
            class: None,
            message: None,
        }),
        Some((false, ..)) => None,
        Some((true, cancelled, class, message)) => Some(Ended {
            cancelled,
            class,
            message,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::checks::name_key;

    #[test]
    fn no_name_of_a_user_is_the_hidden_one() {
        assert!(name_key(&hidden_key(Uuid::nil())).is_err());
    }

    #[test]
    fn its_definition_is_refused_from_a_user_and_reads_back() {
        let definition = definition_of("shared:main");
        assert!(!definition.check().is_empty());
        let value = definition_json(&definition).ok().map(|(value, _)| value);
        let read = value.and_then(|value| serde_json::from_value::<JobDefinition>(value).ok());
        assert_eq!(read, Some(definition));
    }
}
