// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Carries continuous pipelines on: one run after another, each driven by the one supervisor that holds the lease.
//!
//! A continuous run is not meant to end. An end that nobody asked for, "completed" included, is a failure: the next
//! run starts after a wait that doubles, and after [`MOST_RESTARTS`] in an hour the pipeline is left alone until a
//! person resumes it. A run whose writer was replaced is never started again by itself.
//!
//! The checks of a run that is over are measured before the next one begins, which would write to the same tables. A
//! pipeline that is not to run any more keeps its supervisor until they are.
//!
//! A supervisor drives only runs without a job run, and a job run's task never drives those. A new supervisor goes on
//! with the run that it finds, under the token that the run has.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use krishiv_platform_api::store_error;
use krishiv_platform_store::{TenantTx, restore};
use krishiv_platform_types::{ApiError, OrgId, PlatformId as _, WorkspaceId};
use serde_json::json;
use sqlx::Row as _;
use tokio::task::{Id, JoinSet};
use tokio::time::Instant;
use uuid::Uuid;

use crate::advance::{Ending, Progress, RUN_STALE, end_unstarted, replaced};
use crate::asks::unclosed;
use crate::checks::sql_error;
use crate::lease;
use crate::measure::Limits;
use crate::owner::{owner_acts, starts_by_itself};
use crate::pipelines::Pipelines;
use crate::runs::event;
use crate::seams::PipelineLease;

/// The class of a continuous pipeline that failed too often to be started again by itself.
pub const GAVE_UP: &str = "KRISHIV_PIPELINE_GAVE_UP";

/// The engine's class, with its subclasses, of a run whose writer another one replaced.
const WRITER_FENCED: &str = "KRISHIV_STREAM_WRITER_FENCED";

/// How many times a pipeline is started again in one hour.
const MOST_RESTARTS: i64 = 10;

/// The longest wait before a start after a failure, in seconds. The first one is a second.
const LONGEST_WAIT_SECS: f64 = 300.0;

/// How long the driver of a pipeline waits between two steps.
const STEP_EVERY: Duration = Duration::from_secs(5);

/// How long one step may take. A step may be given up anywhere: the next one goes by what the database says.
const STEP_LASTS: Duration = Duration::from_mins(1);

/// How often a lease is renewed, a third of how long it lasts.
const RENEW_EVERY: Duration = Duration::from_secs(10);

/// What became of one step for a continuous pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Carried {
    /// There is nothing to do for it: it is not to run, and no run of it is open.
    Nothing,
    /// A run is to start, but not yet.
    Waiting,
    /// A run is open, or one that is over had checks to measure.
    Working,
    /// It failed, with this class, and stays so until a person resumes it.
    GaveUp(String),
}

/// What the database says of a pipeline and its lease.
struct Standing {
    /// It is meant to run: continuous, active, not deleted and not given up.
    wanted: bool,
    owner: Uuid,
    /// The restarts of the last hour.
    restarts: i64,
}

/// The last continuous run that is over.
struct Last {
    id: Uuid,
    failed: bool,
    class: Option<String>,
    /// It ended before a person last resumed the pipeline.
    forgiven: bool,
    /// The wait after it is over.
    waited: bool,
}

impl Pipelines {
    /// Does the next step for the continuous pipeline of `lease`: ends the run that is no longer wanted, begins the
    /// one that is, or carries the open one on. The checks of a run that is over come before the next run.
    ///
    /// # Errors
    /// The lease is no longer in force, or the database or the engine does not answer.
    pub async fn carry_on(&self, lease: &PipelineLease) -> Result<Carried, ApiError> {
        let mut tx = self
            .store
            .workspace(lease.org.as_uuid(), lease.ws.as_uuid())
            .await
            .map_err(store_error)?;
        let Some(standing) = standing(&mut tx, lease).await? else {
            return Err(replaced());
        };
        let open = sqlx::query(
            "SELECT id, state FROM updates WHERE pipeline_id = $1 AND job_run_id IS NULL AND ended_at IS NULL \
             ORDER BY queued_at, id LIMIT 1 FOR UPDATE",
        )
        .bind(lease.pipeline)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?;
        let Some(open) = open else {
            if let Some(ended) = unmeasured(&mut tx, lease).await? {
                tx.commit().await.map_err(store_error)?;
                let limits = if standing.wanted {
                    Limits::BEFORE_RESTART
                } else {
                    Limits::SUPERVISED
                };
                self.measure_led(lease, ended, limits).await?;
                return Ok(Carried::Working);
            }
            let carried = if standing.wanted {
                next_run(&mut tx, lease, &standing).await?
            } else {
                Carried::Nothing
            };
            tx.commit().await.map_err(store_error)?;
            return Ok(carried);
        };
        let id: Uuid = open.try_get("id").map_err(sql_error)?;
        if !standing.wanted {
            let state: String = open.try_get("state").map_err(sql_error)?;
            let unstarted = matches!(state.as_str(), "queued" | "waiting" | "initializing");
            if unstarted && unclosed(&mut tx, id).await?.is_empty() {
                end_unstarted(&mut tx, id, &Ending::CANCELLED).await?;
                tx.commit().await.map_err(store_error)?;
                return Ok(Carried::Nothing);
            }
            sqlx::query(
                "UPDATE updates SET cancel_requested_at = coalesce(cancel_requested_at, now()) WHERE id = $1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(sql_error)?;
        }
        tx.commit().await.map_err(store_error)?;
        Ok(match self.step_led(lease, id).await? {
            Progress::Waiting(_) => Carried::Waiting,
            // What follows an end is the next step's to say.
            Progress::Running | Progress::Over { .. } => Carried::Working,
        })
    }

    /// Claims the lease of a pipeline for the supervisor `owner`. `None` while another one holds it.
    ///
    /// # Errors
    /// The database does not answer.
    pub async fn claim_lease(
        &self,
        place: (OrgId, WorkspaceId, Uuid),
        owner: Uuid,
    ) -> Result<Option<PipelineLease>, ApiError> {
        lease::claim(&self.store, place, owner).await
    }

    /// The pipelines that need a supervisor and have none: those that are to run, those with an open run, and those
    /// with a run that ended within a day and has checks to measure. The day lets the index on `ended_at` find them.
    async fn unled(&self) -> Result<Vec<(Uuid, Uuid, Uuid)>, ApiError> {
        let mut tx = self.store.cross_organization().await.map_err(store_error)?;
        // A restored database starts nothing until an administrator lets it.
        if restore::held(&mut tx).await.map_err(store_error)? {
            tx.rollback().await.map_err(store_error)?;
            return Ok(Vec::new());
        }
        let found = sqlx::query_as(
            concat!("SELECT p.org_id, p.workspace_id, p.id FROM pipelines p LEFT JOIN pipeline_leases l \
             ON l.org_id = p.org_id AND l.workspace_id = p.workspace_id AND l.pipeline_id = p.id \
             WHERE (l.lease_expires_at IS NULL OR l.lease_expires_at <= clock_timestamp()) \
             AND ((p.mode = 'continuous' AND ", starts_by_itself!("p"), " AND p.deleted_at IS NULL \
             AND l.failed_class IS NULL) OR EXISTS (SELECT 1 FROM updates u WHERE u.org_id = p.org_id \
             AND u.workspace_id = p.workspace_id AND u.pipeline_id = p.id AND u.job_run_id IS NULL \
             AND (u.ended_at IS NULL OR (u.checks_state = 'pending' AND u.ended_at > now() - interval '1 day')))) \
             ORDER BY p.org_id, p.workspace_id, p.id"),
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)?;
        Ok(found)
    }
}

/// Holds the pipeline and its lease, and reads both. One whose owner may not act in the workspace is not to run, which
/// only this connection of the workspace can tell. `None` when the lease is no longer in force.
async fn standing(tx: &mut TenantTx, lease: &PipelineLease) -> Result<Option<Standing>, ApiError> {
    let pipeline = sqlx::query(concat!(
        "SELECT p.owner_principal, p.mode = 'continuous' AND p.deleted_at IS NULL AND ",
        starts_by_itself!("p"),
        " AND ",
        owner_acts!("p"),
        " AS wanted FROM pipelines p WHERE p.id = $1 FOR UPDATE"
    ))
    .bind(lease.pipeline)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    let Some(pipeline) = pipeline else {
        return Ok(None);
    };
    if !lease::held(tx, lease).await? {
        return Ok(None);
    }
    let row = sqlx::query(
        "SELECT failed_class IS NOT NULL AS failed, (SELECT count(*) FROM unnest(restarts) AS at \
         WHERE at > clock_timestamp() - interval '1 hour') AS restarts FROM pipeline_leases WHERE pipeline_id = $1",
    )
    .bind(lease.pipeline)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    let wanted: bool = pipeline.try_get("wanted").map_err(sql_error)?;
    let failed: bool = row.try_get("failed").map_err(sql_error)?;
    Ok(Some(Standing {
        wanted: wanted && !failed,
        owner: pipeline.try_get("owner_principal").map_err(sql_error)?,
        restarts: row.try_get("restarts").map_err(sql_error)?,
    }))
}

/// The first continuous run of the pipeline that is over and whose checks nobody measured.
async fn unmeasured(tx: &mut TenantTx, lease: &PipelineLease) -> Result<Option<Uuid>, ApiError> {
    sqlx::query_scalar(
        "SELECT id FROM updates WHERE pipeline_id = $1 AND job_run_id IS NULL AND ended_at IS NOT NULL \
         AND checks_state = 'pending' ORDER BY ended_at, id LIMIT 1",
    )
    .bind(lease.pipeline)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)
}

/// Begins the next run of a pipeline that is meant to run and has none open, waits, or gives the pipeline up.
async fn next_run(
    tx: &mut TenantTx,
    lease: &PipelineLease,
    standing: &Standing,
) -> Result<Carried, ApiError> {
    // A triggered run from before the pipeline became continuous ends first.
    let triggered: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM updates WHERE pipeline_id = $1 AND job_run_id IS NOT NULL AND ended_at IS NULL)",
    )
    .bind(lease.pipeline)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    if triggered {
        return Ok(Carried::Waiting);
    }
    let after_failure = match last_run(tx, lease, standing.restarts).await? {
        // A run of an older deploy makes room for the new one: no failure.
        Some(last) if last.failed && !last.forgiven && last.class.as_deref() != Some(RUN_STALE) => {
            if let Some(class) = last.class.filter(|class| class.starts_with(WRITER_FENCED)) {
                return give_up(tx, lease, last.id, class).await;
            }
            if standing.restarts >= MOST_RESTARTS {
                return give_up(tx, lease, last.id, GAVE_UP.to_owned()).await;
            }
            if !last.waited {
                return Ok(Carried::Waiting);
            }
            true
        }
        _ => false,
    };
    begin_run(tx, lease, standing.owner, after_failure).await?;
    Ok(Carried::Working)
}

async fn last_run(
    tx: &mut TenantTx,
    lease: &PipelineLease,
    restarts: i64,
) -> Result<Option<Last>, ApiError> {
    let exponent = i32::try_from(restarts).unwrap_or(i32::MAX).min(16);
    let wait = 2_f64.powi(exponent).min(LONGEST_WAIT_SECS);
    let row = sqlx::query(
        "SELECT u.id, u.state <> 'cancelled' AS failed, u.error_class, \
         coalesce(u.ended_at < l.failures_from, false) AS forgiven, \
         u.ended_at + make_interval(secs => $2) <= clock_timestamp() AS waited \
         FROM updates u JOIN pipeline_leases l ON l.pipeline_id = u.pipeline_id \
         WHERE u.pipeline_id = $1 AND u.job_run_id IS NULL AND u.ended_at IS NOT NULL \
         ORDER BY u.ended_at DESC, u.id DESC LIMIT 1",
    )
    .bind(lease.pipeline)
    .bind(wait)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    row.map(|row| {
        Ok(Last {
            id: row.try_get("id")?,
            failed: row.try_get("failed")?,
            class: row.try_get("error_class")?,
            forgiven: row.try_get("forgiven")?,
            waited: row.try_get("waited")?,
        })
    })
    .transpose()
    .map_err(sql_error)
}

/// Leaves the pipeline alone until a person resumes it, and says so in the events of its last run.
async fn give_up(
    tx: &mut TenantTx,
    lease: &PipelineLease,
    last: Uuid,
    class: String,
) -> Result<Carried, ApiError> {
    sqlx::query(
        "UPDATE pipeline_leases SET failed_class = $2, failed_at = clock_timestamp() WHERE pipeline_id = $1",
    )
    .bind(lease.pipeline)
    .bind(&class)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    let place = (lease.org.as_uuid(), lease.ws.as_uuid(), last);
    event(tx, place, "gave_up", None, &json!({ "class": class })).await?;
    Ok(Carried::GaveUp(class))
}

/// Queues a run in the name of the pipeline's owner.
async fn begin_run(
    tx: &mut TenantTx,
    lease: &PipelineLease,
    owner: Uuid,
    after_failure: bool,
) -> Result<(), ApiError> {
    if after_failure {
        sqlx::query(
            "UPDATE pipeline_leases SET restarts = array_append(ARRAY(SELECT at FROM unnest(restarts) AS at \
             WHERE at > clock_timestamp() - interval '1 hour' ORDER BY at), clock_timestamp()) \
             WHERE pipeline_id = $1",
        )
        .bind(lease.pipeline)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
    }
    let id = Uuid::now_v7();
    let cause = if after_failure { "restart" } else { "manual" };
    sqlx::query(
        "INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, trigger_kind, requested_by, \
         requested_datasets, include_downstream, full_refresh, reason, request_id, every_dataset, cause, \
         owner_principal) \
         VALUES ($1, $2, $3, $4, NULL, 'continuous', $5, '{}', false, '{}', NULL, $6, true, $7, $5)",
    )
    .bind(lease.org.as_uuid())
    .bind(lease.ws.as_uuid())
    .bind(id)
    .bind(lease.pipeline)
    .bind(owner)
    .bind(Uuid::now_v7())
    .bind(cause)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    let place = (lease.org.as_uuid(), lease.ws.as_uuid(), id);
    event(tx, place, "queued", None, &json!({ "cause": cause })).await
}

/// The continuous pipelines that this process carries on, each in a task of its own.
///
/// Dropping it stops the tasks. Their leases then run out and another process claims them. The engine's runs go on.
#[derive(Debug)]
pub struct Supervisor {
    pipelines: Pipelines,
    /// This supervisor, among those of the other processes.
    owner: Uuid,
    tasks: JoinSet<()>,
    /// The pipeline of each task.
    busy: HashMap<Id, Uuid>,
    news: News,
}

/// What the tasks want logged, until the next pass takes it.
#[derive(Debug, Clone, Default)]
struct News(Arc<Mutex<Vec<(Uuid, String)>>>);

impl News {
    fn say(&self, pipeline: Uuid, why: String) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((pipeline, why));
    }

    fn take(&self) -> Vec<(Uuid, String)> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Supervisor {
    /// A supervisor that holds no pipeline yet.
    #[must_use]
    pub fn new(pipelines: Pipelines) -> Self {
        Self {
            pipelines,
            owner: Uuid::now_v7(),
            tasks: JoinSet::new(),
            busy: HashMap::new(),
            news: News::default(),
        }
    }

    /// Claims the pipelines that nobody carries on. Returns what is to be logged since the last pass.
    ///
    /// # Errors
    /// The database cannot be asked which pipelines there are.
    pub async fn pass(&mut self) -> Result<Vec<(Uuid, String)>, ApiError> {
        while let Some(ended) = self.tasks.try_join_next_with_id() {
            match ended {
                Ok((task, ())) => {
                    self.busy.remove(&task);
                }
                Err(e) => {
                    if let Some(pipeline) = self.busy.remove(&e.id()) {
                        self.news.say(pipeline, "its task broke off".to_owned());
                    }
                }
            }
        }
        for (org, ws, pipeline) in self.pipelines.unled().await? {
            if self.busy.values().any(|busy| *busy == pipeline) {
                continue;
            }
            let place = (OrgId::from_uuid(org), WorkspaceId::from_uuid(ws), pipeline);
            match self.pipelines.claim_lease(place, self.owner).await {
                Ok(Some(lease)) => {
                    let task = lead(self.pipelines.clone(), lease, self.news.clone());
                    self.busy.insert(self.tasks.spawn(task).id(), pipeline);
                }
                Ok(None) => {}
                Err(e) => self.news.say(pipeline, e.message().to_owned()),
            }
        }
        Ok(self.news.take())
    }
}

/// Carries one pipeline on until there is nothing to do for it or its lease is lost.
async fn lead(pipelines: Pipelines, lease: PipelineLease, news: News) {
    // A step never delays a renewal, and the loss of the lease gives up the step.
    tokio::select! {
        () = drive(&pipelines, &lease, &news) => {
            if let Err(e) = lease::release(&pipelines.store, &lease).await {
                news.say(lease.pipeline, e.message().to_owned());
            }
        }
        () = keep(&pipelines, &lease) => {}
    }
}

async fn drive(pipelines: &Pipelines, lease: &PipelineLease, news: &News) {
    let mut last = None;
    loop {
        let trouble = match tokio::time::timeout(STEP_LASTS, pipelines.carry_on(lease)).await {
            Ok(Ok(Carried::Nothing)) => return,
            Ok(Ok(Carried::GaveUp(class))) => {
                news.say(lease.pipeline, format!("not started again: {class}"));
                return;
            }
            Ok(Ok(Carried::Waiting | Carried::Working)) => None,
            Ok(Err(e)) => Some(e.message().to_owned()),
            Err(_) => Some("a step took too long".to_owned()),
        };
        // Said once: a compute that is away for hours gives the same trouble at each step.
        if let Some(why) = trouble.clone().filter(|_| trouble != last) {
            news.say(lease.pipeline, why);
        }
        last = trouble;
        tokio::time::sleep(STEP_EVERY).await;
    }
}

/// Renews `lease` until it is lost or could not be renewed for as long as it lasts.
async fn keep(pipelines: &Pipelines, lease: &PipelineLease) {
    let lasts = Duration::from_secs_f64(lease::LASTS_SECS);
    let mut until = Instant::now() + lasts;
    loop {
        tokio::time::sleep(RENEW_EVERY.min(until.saturating_duration_since(Instant::now()))).await;
        // From before the renewal: the database counts from when it did it, which is later.
        let from = Instant::now();
        match tokio::time::timeout_at(until, lease::renew(&pipelines.store, lease)).await {
            Ok(Ok(true)) => until = from + lasts,
            Ok(Ok(false)) | Err(_) => return,
            Ok(Err(_)) if Instant::now() >= until => return,
            Ok(Err(_)) => {}
        }
    }
}
