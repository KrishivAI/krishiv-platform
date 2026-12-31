// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! **Job computes** (C3, the computes specification, section 6.4): a compute of kind `job` made for one run,
//! owned by the run's run-as identity and removed after it. `platformd` gives these three to the jobs module
//! behind its placement trait, so neither crate depends on the other.
//!
//! - [`ComputeApi::make_job_compute`] makes **one per run** (the column `job_run_id`, unique among live rows) and
//!   asks its start; asked again for the same run it asks the start of the compute it made. A refusal is
//!   [`JobRefused`], at most [`MOST_JOB_COMPUTES`] per workspace.
//! - [`ComputeApi::named_compute`] and [`ComputeApi::start_for_job`] serve a job that names a shared compute.
//! - [`ComputeApi::job_computes`] lists those not removed, of every organization.
//! - [`ComputeApi::remove_job_compute`] removes one, as `DELETE` does.
//!
//! The create and the removal leave the records `compute.create` and `compute.delete` with `actor = system`.

use krishiv_platform_store::records::audit::{self, AuditRecord, Object, Outcome, RecordTable};
use krishiv_platform_types::{ApiError, ComputeId, PlatformId as _};
use sqlx::Row as _;
use uuid::Uuid;

use super::ComputeApi;
use super::create::{default_engine, idle_timeout};
use super::edit::remove_in;
use super::enforce;
use crate::claims::ComputeKey;
use crate::refusal::{GateRefusal, StartRefusal};
use crate::settings::Profile;
use crate::start::{self, AskError, AskedStart, Outside};

const KIND: &str = "job";

/// The most job computes a workspace holds at once (the computes specification's limits).
pub const MOST_JOB_COMPUTES: i64 = 500;

/// Why no compute starts for a run now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobRefused {
    /// The start gate: a stop, the plan, a cap, a quota.
    Gate(GateRefusal),
    /// The workspace holds [`MOST_JOB_COMPUTES`] already.
    Limit,
    /// The run-as principal's compute policy does not allow the size.
    Policy,
    /// The queue of compute starts is full: the system's refusal, asked again later.
    Busy,
}

/// The compute, or why none starts.
pub type Started = Result<Uuid, JobRefused>;

/// A run that needs a compute of its own.
#[derive(Debug, Clone)]
pub struct NewJobCompute<'a> {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The run.
    pub run_id: Uuid,
    /// The principal the run acts as: it owns the compute, so it alone may use it.
    pub run_as: Uuid,
    /// The size's name in the install's list.
    pub size: &'a str,
    /// The causes of the organization that can refuse a start.
    pub outside: Outside,
}

/// A live job compute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobCompute {
    /// Where it is.
    pub key: ComputeKey,
    /// The run it was made for.
    pub run_id: Uuid,
}

impl ComputeApi {
    /// The compute of `run`: the one already made, or a new one, asked to start either way. In one
    /// transaction, so a refused start leaves no new compute.
    ///
    /// # Errors
    /// A size or a backend the install does not offer, or the database.
    pub async fn make_job_compute(&self, run: &NewJobCompute<'_>) -> Result<Started, ApiError> {
        let mut tx = self
            .store
            .workspace(run.org_id, run.workspace_id)
            .await
            .map_err(failed)?;
        // One at a time in a workspace: a run gets one compute, and the limit holds.
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('job_computes:' || $1::text, 0))",
        )
        .bind(run.workspace_id)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
        let key = (run.org_id, run.workspace_id, run.run_id);
        let (made, _) = start_made_in(
            &mut tx,
            key,
            run.run_as,
            &run.outside,
            &self.rules.admission,
        )
        .await?;
        if let Some(started) = made {
            if started.is_ok() {
                tx.commit().await.map_err(failed)?;
            }
            return Ok(started);
        }
        let rules = &self.rules;
        let Some(backend) = rules.backends.iter().find(|b| *b != "registered") else {
            return Err(failed(crate::ParseError {
                what: "backend list",
                word: "registered".to_owned(),
            }));
        };
        let size = rules.sizes.for_new(run.size).map_err(|_| {
            failed(crate::ParseError {
                what: "job compute size",
                word: run.size.to_owned(),
            })
        })?;
        if !enforce::size_allowed(&mut tx, self, run.workspace_id, run.run_as, &size.name)
            .await
            .map_err(|e| e.0)?
        {
            return Ok(Err(JobRefused::Policy));
        }
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM computes WHERE org_id = $1 AND workspace_id = $2 \
             AND job_run_id IS NOT NULL AND deleted_at IS NULL",
        )
        .bind(run.org_id)
        .bind(run.workspace_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed)?;
        if live >= MOST_JOB_COMPUTES {
            return Ok(Err(JobRefused::Limit));
        }
        let profile = Profile::Batch;
        let idle = idle_timeout(rules, profile, None).map_err(|e| e.0)?;
        let engine = default_engine(&mut tx, rules).await.map_err(|e| e.0)?;
        let id = Uuid::now_v7();
        let name = format!("job-{}", run.run_id.simple());
        let label = (rules.label)();
        sqlx::query(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
                                   backend, engine_setting, spark_version, idle_timeout, owner_principal, \
                                   created_by, job_run_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $14, $15)",
        )
        .bind(run.org_id)
        .bind(run.workspace_id)
        .bind(id)
        .bind(&name)
        .bind(self.access.name_key(&name))
        .bind(label)
        .bind(KIND)
        .bind(&size.name)
        .bind(profile.as_str())
        .bind(backend)
        .bind(engine)
        .bind(&rules.spark_version)
        .bind(idle)
        .bind(run.run_as)
        .bind(run.run_id)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
        let key = ComputeKey {
            org_id: run.org_id,
            workspace_id: run.workspace_id,
            compute_id: id,
        };
        sqlx::query(
            "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3)",
        )
        .bind(key.org_id)
        .bind(key.workspace_id)
        .bind(key.compute_id)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
        if let Err(e) = start::start_in(
            &mut tx,
            &key,
            AskedStart::Start,
            &run.outside,
            &rules.admission,
        )
        .await
        {
            return refused(e);
        }
        record(&mut tx, "compute.create", id, &name).await?;
        tx.commit().await.map_err(failed)?;
        Ok(Ok(id))
    }

    /// Asks the start of the compute already made for `run_id`; `None` when the run has none. What the run's
    /// size is offered as now does not matter to a compute that exists. One made for another identity than
    /// `run_as` (a repair after the job's run-as identity changed) is removed, and the answer is `None`.
    ///
    /// # Errors
    /// The database.
    pub async fn start_made_job_compute(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        run_id: Uuid,
        run_as: Uuid,
        outside: &Outside,
    ) -> Result<Option<Started>, ApiError> {
        let mut tx = self
            .store
            .workspace(org_id, workspace_id)
            .await
            .map_err(failed)?;
        let (started, removed) = start_made_in(
            &mut tx,
            (org_id, workspace_id, run_id),
            run_as,
            outside,
            &self.rules.admission,
        )
        .await?;
        if removed || matches!(started, Some(Ok(_))) {
            tx.commit().await.map_err(failed)?;
        }
        Ok(started)
    }

    /// The live compute a job names by `name`; a job compute is never one.
    ///
    /// # Errors
    /// The database.
    pub async fn named_compute(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        name: &str,
    ) -> Result<Option<Uuid>, ApiError> {
        let mut tx = self
            .store
            .workspace(org_id, workspace_id)
            .await
            .map_err(failed)?;
        let id = sqlx::query_scalar(
            "SELECT id FROM computes WHERE org_id = $1 AND workspace_id = $2 AND name_key = $3 \
             AND kind <> $4 AND deleted_at IS NULL",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(self.access.name_key(name))
        .bind(KIND)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?;
        tx.rollback().await.map_err(failed)?;
        Ok(id)
    }

    /// Asks the start of a named compute for a run, as a statement does: a stop by a person holds.
    ///
    /// # Errors
    /// The compute is gone, or the database.
    pub async fn start_for_job(
        &self,
        key: &ComputeKey,
        outside: &Outside,
    ) -> Result<Started, ApiError> {
        match start::ask_start(
            &self.store,
            key,
            AskedStart::Statement,
            outside,
            &self.rules.admission,
        )
        .await
        {
            Ok(_) => Ok(Ok(key.compute_id)),
            Err(e) => refused(e),
        }
    }

    /// The job computes that are not removed, of every organization.
    ///
    /// # Errors
    /// The database.
    pub async fn job_computes(&self) -> Result<Vec<JobCompute>, ApiError> {
        let mut tx = self.store.cross_organization().await.map_err(failed)?;
        let rows = sqlx::query(
            "SELECT org_id, workspace_id, id, job_run_id FROM computes \
             WHERE job_run_id IS NOT NULL AND deleted_at IS NULL ORDER BY id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(failed)?;
        tx.rollback().await.map_err(failed)?;
        rows.into_iter()
            .map(|row| {
                Ok(JobCompute {
                    key: ComputeKey {
                        org_id: row.try_get("org_id")?,
                        workspace_id: row.try_get("workspace_id")?,
                        compute_id: row.try_get("id")?,
                    },
                    run_id: row.try_get("job_run_id")?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(failed)
    }

    /// Removes the job compute of a run; nothing when there is none left.
    ///
    /// # Errors
    /// The database.
    pub async fn remove_job_compute(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        run_id: Uuid,
    ) -> Result<(), ApiError> {
        let mut tx = self
            .store
            .workspace(org_id, workspace_id)
            .await
            .map_err(failed)?;
        let Some((id, name, _)) = made(&mut tx, (org_id, workspace_id, run_id)).await? else {
            return Ok(());
        };
        let key = ComputeKey {
            org_id,
            workspace_id,
            compute_id: id,
        };
        remove_in(&mut tx, &key).await.map_err(|e| e.0)?;
        record(&mut tx, "compute.delete", id, &name).await?;
        tx.commit().await.map_err(failed)
    }
}

/// Asks the start of the live compute of the run `(organization, workspace, run)`, when it has one: a stopped one
/// is started, or refused as the gate says. One that `run_as` does not own is removed instead, so that a run never
/// executes on another identity's compute; the second value says so. The caller commits a start or a removal.
async fn start_made_in(
    tx: &mut krishiv_platform_store::TenantTx,
    (org_id, workspace_id, run_id): (Uuid, Uuid, Uuid),
    run_as: Uuid,
    outside: &Outside,
    admission: &crate::admission::Admission,
) -> Result<(Option<Started>, bool), ApiError> {
    let Some((there, name, owner)) = made(tx, (org_id, workspace_id, run_id)).await? else {
        return Ok((None, false));
    };
    let key = ComputeKey {
        org_id,
        workspace_id,
        compute_id: there,
    };
    if owner != run_as {
        remove_in(tx, &key).await.map_err(|e| e.0)?;
        record(tx, "compute.delete", there, &name).await?;
        return Ok((None, true));
    }
    match start::start_in(tx, &key, AskedStart::Statement, outside, admission).await {
        Ok(_) => Ok((Some(Ok(there)), false)),
        Err(e) => refused(e).map(|answer| (Some(answer), false)),
    }
}

/// The id, name and owner of the live compute of a run, its claim row locked first, as every start and stop path
/// locks (`crate::start`).
async fn made(
    tx: &mut krishiv_platform_store::TenantTx,
    (org_id, workspace_id, run_id): (Uuid, Uuid, Uuid),
) -> Result<Option<(Uuid, String, Uuid)>, ApiError> {
    sqlx::query_as(
        "SELECT c.id, c.name, c.owner_principal FROM compute_claims k \
         JOIN computes c ON c.org_id = k.org_id AND c.workspace_id = k.workspace_id AND c.id = k.compute_id \
         WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.job_run_id = $3 AND c.deleted_at IS NULL \
         FOR UPDATE OF k",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(run_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(failed)
}

/// The record of a change the platform makes by itself.
async fn record(
    tx: &mut krishiv_platform_store::TenantTx,
    action: &'static str,
    compute_id: Uuid,
    name: &str,
) -> Result<(), ApiError> {
    let compute = ComputeId::from_uuid(compute_id).to_string();
    let details = [("actor", "system"), ("reason", "job")];
    let mut record = AuditRecord::new(
        Uuid::now_v7(),
        RecordTable::Workspace,
        action,
        Outcome::Allowed,
    );
    record.object = Some(Object {
        kind: "compute",
        id: Some(&compute),
        name: Some(name),
    });
    record.compute_id = Some(&compute);
    record.details = &details;
    audit::write_record(tx, &record)
        .await
        .map_err(failed)
        .map(drop)
}

/// A gate refusal, a full quota and a full queue of starts are answers; anything else is a failure.
fn refused(e: AskError) -> Result<Started, ApiError> {
    match e {
        AskError::Refused(refusal) => Ok(Err(JobRefused::Gate(refusal))),
        AskError::Quota(_) => Ok(Err(JobRefused::Gate(GateRefusal::Stopped(
            StartRefusal::Quota,
        )))),
        AskError::Full(_) => Ok(Err(JobRefused::Busy)),
        other => Err(failed(super::during("the job compute's start: ", &other))),
    }
}

fn failed(e: impl super::Failure) -> ApiError {
    super::internal(e).0
}
