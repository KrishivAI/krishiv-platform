// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Carrying a run out, one step for each time the job run's task asks.
//!
//! Every step reads the run from Postgres, asks the engine outside any transaction, and writes what it learned while
//! it holds the pipeline's row and then the run's. So a step can be cut off anywhere and done again, by another
//! process too: each start is written down before the engine hears of it, is sent once, and is never sent again.
//!
//! A run starts only when the engine's run before it is known to be over: the engine said so, or the generation of the
//! compute it ran on is stopped. An engine that does not answer has not said so.

use std::collections::BTreeMap;

use krishiv_platform_api::{
    lineage::{LineageNode, LineageObject, LineagePrincipalKind, LineageRecord, LineageRun},
    store_error,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId as _};
use serde_json::json;
use sqlx::{Row as _, postgres::PgRow};
use uuid::Uuid;

use crate::{
    asks::{self, Ask, Closed},
    checks::{internal, principal, sql_error},
    datasets::{Seen, emptied, held_by_another, release_holds, saw, take_holds, write_datasets},
    deploy::{refused, subject_of, write_sources},
    lease,
    measure::{self, Limits},
    owner::run_owner,
    pipelines::{Pipelines, Row, by_id},
    run_state::{
        Asked, RunEnd, asked_whole, dataset_at_end, dataset_is_over, dataset_state, every, runs,
        select,
    },
    runs::{event, live_plan, plan_of_run},
    seams::{
        Answer, DatasetRun, EngineRun, Found, Generation, Guard, JobEnd, PipelineLease, RunAsk,
        Source, Subject,
    },
};

/// What a run waits for that is to stop while nobody knows whether the engine started it.
const START_UNCONFIRMED: &str = "start_unconfirmed";
/// What a run waits for that is to stop on a compute that does not answer.
const COMPUTE_UNREACHABLE: &str = "compute_unreachable";
/// What a run waits for whose compute is starting, or is not ready for another reason.
const ENGINE_NOT_READY: &str = "engine_not_ready";
/// What a run waits for whose start was refused too often: a person has to look.
const START_REFUSED: &str = "start_refused";
/// What a run waits for while a restored database may not know of every run that can still write.
const WRITER_UNPROVEN: &str = "writer_unproven";
/// What a run waits for whose starts were lost too often: a person has to look.
const START_UNANSWERED: &str = "start_unanswered";
/// What a run says that was stopped because its job run failed without a message.
const JOB_ENDED: &str = "The run's job ended before the run did.";

/// The class of a run that the engine failed without saying why.
pub const RUN_FAILED: &str = "KRISHIV_PIPELINE_RUN_FAILED";
/// The class of a run whose compute stopped under it.
pub const COMPUTE_LOST: &str = "KRISHIV_PIPELINE_COMPUTE_LOST";
/// The class of a run that its engine no longer knows.
pub const RUN_LOST: &str = "KRISHIV_PIPELINE_RUN_LOST";
/// The class of a refused commit of a run that read through a view that changed since.
pub const RUN_STALE: &str = "KRISHIV_PIPELINE_RUN_STALE";
/// The class of a continuous run that the engine ended without being asked to.
pub const RUN_ENDED: &str = "KRISHIV_PIPELINE_RUN_ENDED";

/// The class of a start that the engine would run as another owner than the pipeline's.
pub const OWNER_DIFFERS: &str = "KRISHIV_PIPELINE_OWNER_DIFFERS";

/// The class of a run on a compute that the pipeline's owner may not use.
pub const OWNER_MAY_NOT_USE_COMPUTE: &str = "KRISHIV_PIPELINE_OWNER_MAY_NOT_USE_COMPUTE";

/// The class of a step by a driver that no longer carries the run on.
pub const DRIVER_REPLACED: &str = "KRISHIV_PIPELINE_DRIVER_REPLACED";

/// Where a run is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// It has not started, for the reason given.
    Waiting(&'static str),
    /// It is under way.
    Running,
    /// It is over.
    Over {
        /// How it ended.
        end: RunEnd,
        /// Why it failed. The error's text is with the run and not here: it can hold values of rows.
        class: Option<String>,
    },
}

/// A row of `updates`, as far as a step needs it.
struct Run {
    org: Uuid,
    ws: Uuid,
    id: Uuid,
    pipeline: Uuid,
    /// The pipeline's owner when it was asked for. None when nothing says it: such a run goes no further.
    owner: Option<Uuid>,
    /// The job run it runs in. A continuous one has none.
    job_run: Option<Uuid>,
    state: String,
    wait_reason: Option<String>,
    asked: Asked,
    /// Whether it was asked for every dataset, whatever `asked` names.
    whole: bool,
    selected: Vec<String>,
    request: Uuid,
    engine_version: Option<i64>,
    engine_run: Option<String>,
    /// How the engine ended that run, when this was found out and the run is not over here yet.
    said: Option<(RunEnd, EngineRun)>,
    /// The principal that the engine runs it as, in the engine's words.
    ran_as: Option<String>,
    generation: Option<Generation>,
    sources: Vec<Source>,
    cancel: bool,
    /// Whether it was found without the rights it needs while it was under way: the catalog takes nothing more from it.
    lost: bool,
    /// When the engine was first asked to start it, in microseconds since 1970.
    asked_us: Option<i64>,
    /// When it was last asked.
    asked_last_us: Option<i64>,
    /// Who carries it on, when that is to be checked.
    guard: Option<Guard>,
    stale: bool,
    error_class: Option<String>,
    error_message: Option<String>,
    /// Whether it is over and its checks are still to be measured.
    checks_pending: bool,
}

const RUN_COLUMNS: &str = concat!(
    "SELECT u.org_id, u.workspace_id, u.id, u.pipeline_id, ",
    run_owner!("u"),
    " AS owner_principal, u.job_run_id, u.state, \
     u.wait_reason, u.requested_datasets, u.include_downstream, u.full_refresh, u.selected_datasets, u.request_id, \
     (SELECT v.engine_version FROM pipeline_versions v WHERE v.org_id = u.org_id \
     AND v.workspace_id = u.workspace_id AND v.id = u.pipeline_version_id)::bigint AS engine_version, \
     u.engine_run_id, u.engine_end, u.run_as, u.compute_id, u.compute_generation, u.sources, \
     u.cancel_requested_at IS NOT NULL AS cancel, u.rights_lost_at IS NOT NULL AS lost, \
     u.stale_since IS NOT NULL AS stale, u.error_class, u.error_message, \
     (extract(epoch FROM u.asked_at) * 1000000)::bigint AS asked_us, \
     (extract(epoch FROM u.asked_last_at) * 1000000)::bigint AS asked_last_us, \
     u.checks_state IS NOT DISTINCT FROM 'pending' AS checks_pending, ",
    asked_whole!("u"),
    " AS whole FROM updates u"
);

impl Run {
    fn of(row: &PgRow) -> Result<Self, ApiError> {
        let compute: Option<Uuid> = row.try_get("compute_id").map_err(sql_error)?;
        let number: Option<i64> = row.try_get("compute_generation").map_err(sql_error)?;
        let engine_run: Option<String> = row.try_get("engine_run_id").map_err(sql_error)?;
        let said: Option<String> = row.try_get("engine_end").map_err(sql_error)?;
        let said = said
            .map(|text| serde_json::from_str::<EngineRun>(&text))
            .transpose()
            .map_err(|_| internal("the stored end of a run is not one"))?
            // A server that does not know the column may have begun the run again since.
            .filter(|said| engine_run.as_ref() == Some(&said.run_id))
            .and_then(|said| Some((RunEnd::of_engine(&said.status)?, said)));
        Ok(Self {
            org: row.try_get("org_id").map_err(sql_error)?,
            ws: row.try_get("workspace_id").map_err(sql_error)?,
            id: row.try_get("id").map_err(sql_error)?,
            pipeline: row.try_get("pipeline_id").map_err(sql_error)?,
            owner: row.try_get("owner_principal").map_err(sql_error)?,
            job_run: row.try_get("job_run_id").map_err(sql_error)?,
            state: row.try_get("state").map_err(sql_error)?,
            wait_reason: row.try_get("wait_reason").map_err(sql_error)?,
            asked: Asked {
                datasets: row.try_get("requested_datasets").map_err(sql_error)?,
                include_downstream: row.try_get("include_downstream").map_err(sql_error)?,
                full_refresh: row.try_get("full_refresh").map_err(sql_error)?,
            },
            whole: row.try_get("whole").map_err(sql_error)?,
            selected: row.try_get("selected_datasets").map_err(sql_error)?,
            request: row.try_get("request_id").map_err(sql_error)?,
            engine_version: row.try_get("engine_version").map_err(sql_error)?,
            engine_run,
            said,
            ran_as: row.try_get("run_as").map_err(sql_error)?,
            generation: compute
                .zip(number)
                .map(|(compute_id, number)| Generation { compute_id, number }),
            sources: serde_json::from_value(row.try_get("sources").map_err(sql_error)?)
                .map_err(|_| internal("the stored sources of a run are not sources"))?,
            cancel: row.try_get("cancel").map_err(sql_error)?,
            lost: row.try_get("lost").map_err(sql_error)?,
            asked_us: row.try_get("asked_us").map_err(sql_error)?,
            asked_last_us: row.try_get("asked_last_us").map_err(sql_error)?,
            guard: None,
            stale: row.try_get("stale").map_err(sql_error)?,
            error_class: row.try_get("error_class").map_err(sql_error)?,
            error_message: row.try_get("error_message").map_err(sql_error)?,
            checks_pending: row.try_get("checks_pending").map_err(sql_error)?,
        })
    }

    const fn key(&self) -> (Uuid, Uuid, Uuid) {
        (self.org, self.ws, self.id)
    }

    /// Whether the engine was never asked to start it.
    fn unstarted(&self) -> bool {
        matches!(self.state.as_str(), "queued" | "waiting" | "initializing")
    }

    /// How this run ends once it has stopped because it was asked to: as cancelled, or with the failure it was stopped
    /// for.
    fn stopped(&self) -> Ending<'_> {
        self.error_class
            .as_deref()
            .map_or(Ending::CANCELLED, |class| {
                Ending::failed(
                    class,
                    self.error_message.as_deref().unwrap_or(JOB_ENDED),
                    true,
                )
            })
    }

    /// How this run ends when it was stopped for a failure and may still write. What is found out later does not replace
    /// that failure.
    fn stopped_unsettled(&self) -> Option<Ending<'_>> {
        (self.cancel && self.error_class.is_some()).then(|| Ending {
            settled: false,
            ..self.stopped()
        })
    }

    fn over(&self) -> Option<Progress> {
        let end = match self.state.as_str() {
            "completed" => RunEnd::Completed,
            "failed" => RunEnd::Failed,
            "cancelled" => RunEnd::Cancelled,
            _ => return None,
        };
        Some(Progress::Over {
            end,
            class: self.error_class.clone(),
        })
    }

    /// Where it is, without a step: what a step answers when another process took it first.
    fn progress(&self) -> Progress {
        match self.over() {
            Some(over) if !self.checks_pending => over,
            _ => Progress::Running,
        }
    }
}

/// How a run ends.
pub(crate) struct Ending<'a> {
    end: RunEnd,
    class: Option<&'a str>,
    message: Option<&'a str>,
    /// Whether the engine's run is known to be over, or never began.
    settled: bool,
}

impl<'a> Ending<'a> {
    pub(crate) const CANCELLED: Ending<'static> = Ending {
        end: RunEnd::Cancelled,
        class: None,
        message: None,
        settled: true,
    };

    pub(crate) const fn failed(class: &'a str, message: &'a str, settled: bool) -> Self {
        Self {
            end: RunEnd::Failed,
            class: Some(class),
            message: Some(message),
            settled,
        }
    }

    fn progress(&self) -> Progress {
        Progress::Over {
            end: self.end,
            class: self.class.map(str::to_owned),
        }
    }

    /// How a run ends that has not started and whose job run ended as `end`.
    pub(crate) fn of_job(end: &'a JobEnd) -> Self {
        if end.cancelled {
            return Self::CANCELLED;
        }
        Self::failed(
            end.class.as_deref().unwrap_or(RUN_FAILED),
            end.message.as_deref().unwrap_or(JOB_ENDED),
            true,
        )
    }
}

/// What became of an ask.
enum Became {
    /// Nothing of it can commit any more.
    Over(Closed),
    /// The engine started this run for it.
    Began(Box<EngineRun>),
    /// Nobody knows yet.
    Unknown,
}

impl Pipelines {
    /// Carries the run of the job run `job_run` one step on, and says where it is.
    ///
    /// # Errors
    /// What kept the step from being done. Nothing is decided then: ask again. A driver that `guard` does not hold for
    /// any more changes nothing.
    pub async fn advance(
        &self,
        org: Uuid,
        ws: Uuid,
        job_run: Uuid,
        guard: &Guard,
    ) -> Result<Progress, ApiError> {
        let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{RUN_COLUMNS} WHERE u.job_run_id = $1"
        )))
        .bind(job_run)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?;
        let Some(row) = row else {
            // The pipeline was purged, and its runs with it.
            return Ok(Progress::Over {
                end: RunEnd::Cancelled,
                class: None,
            });
        };
        let mut run = Run::of(&row)?;
        run.guard = Some(guard.clone());
        let over = run.over();
        if let Some(over) = over.as_ref().filter(|_| !run.checks_pending) {
            return Ok(over.clone());
        }
        let pipeline = by_id(&mut tx, run.pipeline).await?;
        tx.rollback().await.map_err(store_error)?;
        if let Some(over) = over {
            let subject = subject_of(org, ws, &pipeline);
            return self.measure(&subject, run.id, over, Limits::PATIENT).await;
        }
        self.step(run, &pipeline).await
    }

    /// Does the next step of the continuous run `id` for the holder of `lease`.
    pub(crate) async fn step_led(
        &self,
        lease: &PipelineLease,
        id: Uuid,
    ) -> Result<Progress, ApiError> {
        let mut tx = self
            .store
            .workspace(lease.org.as_uuid(), lease.ws.as_uuid())
            .await
            .map_err(store_error)?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{RUN_COLUMNS} WHERE u.id = $1"
        )))
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
        let mut run = Run::of(&row)?;
        run.guard = Some(Guard::Lease(lease.clone()));
        if let Some(over) = run.over() {
            return Ok(over);
        }
        let pipeline = by_id(&mut tx, run.pipeline).await?;
        tx.rollback().await.map_err(store_error)?;
        self.step(run, &pipeline).await
    }

    /// Measures the checks of the continuous run `id`, which is over.
    pub(crate) async fn measure_led(
        &self,
        lease: &PipelineLease,
        id: Uuid,
        limits: Limits,
    ) -> Result<(), ApiError> {
        let (org, ws) = (lease.org.as_uuid(), lease.ws.as_uuid());
        let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{RUN_COLUMNS} WHERE u.id = $1"
        )))
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
        let Some(over) = Run::of(&row)?.over() else {
            return Ok(());
        };
        let pipeline = by_id(&mut tx, lease.pipeline).await?;
        tx.rollback().await.map_err(store_error)?;
        let subject = subject_of(org, ws, &pipeline);
        // No guard: the counts are stored once, whoever takes them.
        self.measure(&subject, id, over, limits).await?;
        Ok(())
    }

    /// Does the one step that `run` needs next.
    async fn step(&self, mut run: Run, pipeline: &Row) -> Result<Progress, ApiError> {
        let subject = subject_of(run.org, run.ws, pipeline);
        if run.unstarted() {
            return self.begin(run, &subject).await;
        }
        // Stored before the engine hears of it: an owner who may act again before the stop arrives does not save it.
        if !run.lost
            && is_known_lost(&run, pipeline, &subject)
            && self.ends(&run, &subject, None).await?
        {
            run.cancel = true;
            run.lost = true;
        }
        if run.state == "resolving" {
            self.launch(run, &subject).await
        } else {
            self.follow(run, &subject).await
        }
    }

    /// Asks that the run of the job run `job_run` stops. One that has not started is over at once; [`Self::advance`]
    /// says when another has stopped. With `why`, the class and the message of a failure, it ends as failed with them,
    /// and else as cancelled.
    ///
    /// # Errors
    /// A database that does not answer.
    pub async fn cancel_run(
        &self,
        org: Uuid,
        ws: Uuid,
        job_run: Uuid,
        guard: Option<&Guard>,
        why: Option<(&str, &str)>,
    ) -> Result<(), ApiError> {
        let ending = why.map_or(Ending::CANCELLED, |(class, message)| {
            Ending::failed(class, message, true)
        });
        self.give_up(org, ws, job_run, guard, &ending).await?;
        Ok(())
    }

    /// Ends the run of the job run `job_run` as `ending` when it has not started, and else asks that it stops and keeps
    /// `ending` for then. The first who asks decides how it ends. Returns whether it is over.
    pub(crate) async fn give_up(
        &self,
        org: Uuid,
        ws: Uuid,
        job_run: Uuid,
        guard: Option<&Guard>,
        ending: &Ending<'_>,
    ) -> Result<bool, ApiError> {
        let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{RUN_COLUMNS} WHERE u.job_run_id = $1 AND u.ended_at IS NULL"
        )))
        .bind(job_run)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?;
        let Some(row) = row else {
            return Ok(true);
        };
        let mut run = Run::of(&row)?;
        run.guard = guard.cloned();
        let (_, now) = self.locked(&mut tx, &run).await?;
        if now.over().is_some() {
            return Ok(true);
        }
        // A driver at work on it reads under the same lock that it is over, before it asks for a run.
        if now.unstarted() && asks::unclosed(&mut tx, now.id).await?.is_empty() {
            over(tx, &now, ending).await?;
            return Ok(true);
        }
        to_stop(&mut tx, now.id, ending.class, ending.message).await?;
        tx.commit().await.map_err(store_error)?;
        Ok(false)
    }

    /// Marks the runs under way that read through one of `views`, in the transaction that changes the views: they may
    /// commit nothing more, and run again. Returns how many there are.
    ///
    /// # Errors
    /// A database that does not answer.
    pub async fn mark_stale(tx: &mut TenantTx, views: &[Uuid]) -> Result<u64, ApiError> {
        sqlx::query(
            "UPDATE updates SET stale_since = now() WHERE state IN ('resolving', 'running') AND stale_since IS NULL \
             AND EXISTS (SELECT 1 FROM jsonb_array_elements(used_names) n WHERE (n->>'view_id')::uuid = ANY($1))",
        )
        .bind(views)
        .execute(&mut **tx)
        .await
        .map(|done| done.rows_affected())
        .map_err(sql_error)
    }

    /// Whether the engine's run that was asked for with `token` may commit to `pipeline` in `tx`: no later ask was made,
    /// it is under way, nobody asked to cancel it or deleted the pipeline, the pipeline has the owner it was asked for
    /// by, no view it read through changed, and its sources are still what they were when it started. They stay so
    /// until `tx` ends.
    ///
    /// # Errors
    /// A refusal, or a database that does not answer: the commit must then not happen.
    pub async fn may_commit(
        &self,
        tx: &mut TenantTx,
        org: Uuid,
        ws: Uuid,
        pipeline: Uuid,
        token: i64,
    ) -> Result<(), ApiError> {
        // The pipeline before the run, as everywhere. Its owner stays the same until the commit is over.
        sqlx::query("SELECT 1 FROM pipelines WHERE id = $1 FOR SHARE")
            .bind(pipeline)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{RUN_COLUMNS} WHERE u.pipeline_id = $1 AND u.state IN ('resolving', 'running') \
             AND EXISTS (SELECT 1 FROM update_asks a WHERE a.update_id = u.id AND a.token = $2 \
             AND a.outcome IN ('open', 'started')) \
             AND $2 = (SELECT p.update_generation FROM pipelines p WHERE p.id = u.pipeline_id) FOR SHARE OF u"
        )))
        .bind(pipeline)
        .bind(token)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
        let run = row
            .as_ref()
            .map(Run::of)
            .transpose()?
            .filter(|run| !run.stale);
        let row = by_id(tx, pipeline).await?;
        let subject = subject_of(org, ws, &row);
        // The run of a deleted pipeline is stopped like a cancelled one, so it commits nothing either; nor does the run
        // of an owner who lost the pipeline.
        let Some(run) = run.filter(|run| !is_to_end(run, &row, &subject)) else {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "This run may not commit: it is over or being cancelled, its pipeline has another owner, or a view it read \
                 changed.",
            )
            .with_class(RUN_STALE, None));
        };
        self.deploys()?
            .sources
            .hold(tx, &subject, &run.sources)
            .await
    }

    /// Opens a transaction that holds the pipeline of `run` and the run, as [`Self::locked`] does.
    async fn relock(&self, run: &Run) -> Result<(TenantTx, Row, Run), ApiError> {
        let mut tx = self
            .store
            .workspace(run.org, run.ws)
            .await
            .map_err(store_error)?;
        let (pipeline, now) = self.locked(&mut tx, run).await?;
        Ok((tx, pipeline, now))
    }

    /// Holds the pipeline of `run`, the lease of who carries it on and then the run, and reads them as they are now.
    /// A driver that was replaced gets an error, and so writes nothing.
    async fn locked(&self, tx: &mut TenantTx, run: &Run) -> Result<(Row, Run), ApiError> {
        sqlx::query("SELECT 1 FROM pipelines WHERE id = $1 FOR UPDATE")
            .bind(run.pipeline)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        let holds = match (&run.guard, run.job_run) {
            (None, _) => true,
            (Some(Guard::Attempt(attempt)), Some(job)) => {
                self.working()?.queue.holds(tx, job, attempt).await?
            }
            (Some(Guard::JobOver), Some(job)) => {
                self.working()?.queue.ended(tx, job).await?.is_some()
            }
            (Some(Guard::Lease(held)), None) => lease::held(tx, held).await?,
            (Some(Guard::Lease(_)), Some(_)) | (Some(_), None) => false,
        };
        if !holds {
            return Err(replaced());
        }
        let pipeline = by_id(tx, run.pipeline).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{RUN_COLUMNS} WHERE u.id = $1 FOR UPDATE OF u"
        )))
        .bind(run.id)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
        let mut now = Run::of(&row)?;
        now.guard.clone_from(&run.guard);
        Ok((pipeline, now))
    }

    /// Starts a run that waits, when nothing is in its way any more.
    async fn begin(&self, run: Run, subject: &Subject) -> Result<Progress, ApiError> {
        let (mut tx, pipeline, run) = self.relock(&run).await?;
        if !run.unstarted() {
            return Ok(run.progress());
        }
        if is_to_end(&run, &pipeline, subject) {
            return over(tx, &run, &run.stopped()).await;
        }
        if asks::unproven(&mut tx, run.pipeline).await? {
            return waits(tx, &run, WRITER_UNPROVEN).await;
        }
        let busy: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM updates WHERE pipeline_id = $1 AND id <> $2 \
             AND state IN ('initializing', 'resolving', 'running'))",
        )
        .bind(run.pipeline)
        .bind(run.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
        if busy {
            return waits(tx, &run, "previous_run").await;
        }
        let tries = asks::tries(&mut tx, run.id).await?;
        if tries.refused >= asks::MOST_REFUSED {
            return waits(tx, &run, START_REFUSED).await;
        }
        if tries.too_early() {
            return waits(tx, &run, ENGINE_NOT_READY).await;
        }
        tx.rollback().await.map_err(store_error)?;
        if !self.prove_past(&run, subject).await? {
            let (tx, _, run) = self.relock(&run).await?;
            if !run.unstarted() {
                return Ok(run.progress());
            }
            return waits(tx, &run, COMPUTE_UNREACHABLE).await;
        }
        // A deploy writes the same rows about sources, and changes which version is live.
        let Some(lock) = self.deploy_lock(run.pipeline).await? else {
            let (tx, _, run) = self.relock(&run).await?;
            if !run.unstarted() {
                return Ok(run.progress());
            }
            return waits(tx, &run, "deploying").await;
        };
        let resolved = self.resolve(&run, subject).await;
        lock.release().await;
        match resolved {
            Err(e) if refused(&e) => {
                let (tx, pipeline, run) = self.relock(&run).await?;
                if !run.unstarted() {
                    return Ok(run.progress());
                }
                if is_to_end(&run, &pipeline, subject) {
                    return over(tx, &run, &run.stopped()).await;
                }
                let class = e.class().unwrap_or(RUN_FAILED);
                over(tx, &run, &Ending::failed(class, e.message(), true)).await
            }
            other => other,
        }
    }

    /// Finds out what became of every earlier run of the pipeline that may still be at work, and settles those that
    /// are over. Returns whether all of them are.
    async fn prove_past(&self, run: &Run, subject: &Subject) -> Result<bool, ApiError> {
        let mut tx = self
            .store
            .workspace(run.org, run.ws)
            .await
            .map_err(store_error)?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{RUN_COLUMNS} WHERE u.pipeline_id = $1 AND u.id <> $2 AND u.ended_at IS NOT NULL \
             AND u.settled_at IS NULL AND (u.engine_run_id IS NOT NULL OR u.asked_at IS NOT NULL)"
        )))
        .bind(run.pipeline)
        .bind(run.id)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        let marked = asks::unproven(&mut tx, run.pipeline).await?;
        let mut past = Vec::new();
        for row in &rows {
            let earlier = Run::of(row)?;
            let asked = asks::any(&mut tx, earlier.id).await?;
            let open = asks::unclosed(&mut tx, earlier.id).await?;
            past.push((earlier, asked, open));
        }
        tx.rollback().await.map_err(store_error)?;
        let mut proven = true;
        for (earlier, asked, open) in &past {
            let mut found = Vec::new();
            for ask in open {
                found.push((ask.sent.token, self.what_became(subject, ask, marked).await));
            }
            // One without asks was started by an older process, which stored none.
            let known = *asked || self.known_over(earlier, subject, marked).await;
            let (mut tx, pipeline, _) = self.relock(run).await?;
            for (token, became) in &found {
                match became {
                    Became::Over(how) => {
                        asks::close(&mut tx, run.pipeline, *token, *how).await?;
                    }
                    Became::Began(engine) => {
                        asks::started(&mut tx, run.pipeline, *token, engine).await?;
                        if RunEnd::of_engine(&engine.status).is_some() {
                            asks::close(&mut tx, run.pipeline, *token, Closed::Ended).await?;
                        }
                    }
                    Became::Unknown => {}
                }
            }
            // Nobody comes back to a run that is settled, so its lineage is told before that.
            if known
                && asks::unclosed(&mut tx, earlier.id).await?.is_empty()
                && self.told(&mut tx, earlier, &pipeline).await?
            {
                sqlx::query(
                    "UPDATE updates SET settled_at = now() WHERE id = $1 AND settled_at IS NULL",
                )
                .bind(earlier.id)
                .execute(&mut *tx)
                .await
                .map_err(sql_error)?;
                release_holds(&mut tx, earlier.id).await?;
            } else {
                proven = false;
            }
            tx.commit().await.map_err(store_error)?;
        }
        Ok(proven)
    }

    /// What became of an ask of a run that is over here. A run of the engine that is still at work is asked to stop.
    async fn what_became(&self, subject: &Subject, ask: &Ask, marked: bool) -> Became {
        let Ok(working) = self.working() else {
            return Became::Unknown;
        };
        let Some(id) = ask.engine_run.as_deref() else {
            return match working.runs.find(subject, &ask.sent).await {
                Ok(Found::Run(engine)) => {
                    if RunEnd::of_engine(&engine.status).is_none() {
                        let _ = working.runs.stop(subject, &engine.run_id).await;
                    }
                    Became::Began(engine)
                }
                Ok(Found::Never) if ask.stop_counts(marked) => Became::Over(Closed::Stopped),
                Ok(Found::Never | Found::Open) | Err(_) => Became::Unknown,
            };
        };
        if ask.stop_counts(marked)
            && matches!(
                working.runs.is_stopped(subject, ask.sent.generation).await,
                Ok(true)
            )
        {
            return Became::Over(Closed::Stopped);
        }
        match working.runs.read(subject, id).await {
            Ok(Some(read)) if RunEnd::of_engine(&read.status).is_some() => {
                Became::Over(Closed::Ended)
            }
            Ok(Some(_)) => {
                let _ = working.runs.stop(subject, id).await;
                Became::Unknown
            }
            _ => Became::Unknown,
        }
    }

    /// Whether the engine's run of `run` is known to be over. No answer is not a yes.
    async fn known_over(&self, run: &Run, subject: &Subject, marked: bool) -> bool {
        let (Ok(working), Some(id)) = (self.working(), run.engine_run.as_deref()) else {
            return false;
        };
        if !marked
            && let Some(generation) = run.generation
            && matches!(working.runs.is_stopped(subject, generation).await, Ok(true))
        {
            return true;
        }
        matches!(
            working.runs.read(subject, id).await,
            Ok(Some(read)) if RunEnd::of_engine(&read.status).is_some()
        )
    }

    /// Fixes what the run runs: the version, the datasets, the sources and the views, all as they are now.
    async fn resolve(&self, run: &Run, subject: &Subject) -> Result<Progress, ApiError> {
        let deploys = self.deploys()?;
        let (mut tx, pipeline, run) = self.relock(run).await?;
        if !run.unstarted() {
            return Ok(run.progress());
        }
        if is_to_end(&run, &pipeline, subject) {
            return over(tx, &run, &run.stopped()).await;
        }
        let deploying: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pipeline_versions WHERE pipeline_id = $1 AND state = 'pending')",
        )
        .bind(run.pipeline)
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
        if deploying {
            return waits(tx, &run, "deploying").await;
        }
        let (version, plan) = live_plan(&mut tx, run.pipeline).await?;
        // A version that went live before may hold what does not run any more.
        deploys.engine.may_run(&plan.run)?;
        if version.engine_version.is_none() {
            return Err(internal(
                "a live pipeline version has no version of the engine",
            ));
        }
        let mut asked = run.asked.clone();
        if run.whole && !asked.full_refresh.is_empty() {
            // The names were those of the version that was live when the run was asked for.
            asked.datasets = every(&plan.run);
        }
        let selection = select(&plan.run, &asked)?;
        let filled: Vec<&str> = plan
            .run
            .members
            .iter()
            .filter(|m| runs(m))
            .map(|m| m.name.as_str())
            .filter(|name| {
                selection.datasets.is_empty() || selection.datasets.iter().any(|d| d == name)
            })
            .collect();
        if held_by_another(&mut tx, run.pipeline, run.id, &filled).await? {
            return waits(tx, &run, "dataset_held").await;
        }
        let sources = deploys
            .sources
            .resolve_for_run(&mut tx, subject, &plan.run)
            .await?;
        deploys.sources.hold(&mut tx, subject, &sources).await?;
        let names = deploys
            .sources
            .used_names(&mut tx, subject, &plan.run)
            .await?;
        write_datasets(&mut tx, subject, &plan.run.members).await?;
        take_holds(&mut tx, run.pipeline, run.id, &filled).await?;
        write_sources(&mut tx, subject, version.number, &sources).await?;
        sqlx::query(
            "UPDATE dataset_sources SET first_run_at = now() \
             WHERE pipeline_id = $1 AND retired_at IS NULL AND first_run_at IS NULL",
        )
        .bind(run.pipeline)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        sqlx::query(
            "UPDATE updates SET state = 'resolving', wait_reason = NULL, pipeline_version_id = $2, \
             selected_datasets = $3, full_refresh = $4, sources = $5, used_names = $6 WHERE id = $1",
        )
        .bind(run.id)
        .bind(version.id)
        .bind(&selection.datasets)
        .bind(&selection.full_refresh)
        .bind(serde_json::to_value(&sources).map_err(|_| internal("a value of a run has no stored form"))?)
        .bind(serde_json::to_value(&names).map_err(|_| internal("a value of a run has no stored form"))?)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        let (mut datasets, mut states) = (Vec::new(), Vec::new());
        for member in plan.run.members.iter().filter(|m| runs(m)) {
            let chosen = filled.contains(&member.name.as_str());
            datasets.push(member.name.clone());
            states.push(if chosen { "queued" } else { "not_selected" });
        }
        // A run that begins again keeps which commits lineage knows, and nothing else.
        sqlx::query(
            "INSERT INTO table_refreshes (org_id, workspace_id, update_id, dataset_name, dataset_id, state) \
             SELECT $1, $2, $3, d.name, (SELECT p.id FROM pipeline_datasets p WHERE p.pipeline_id = $4 \
             AND p.name = d.name), d.state \
             FROM unnest($5::text[], $6::text[]) AS d(name, state) \
             ON CONFLICT (org_id, workspace_id, update_id, dataset_name) DO UPDATE SET \
             dataset_id = excluded.dataset_id, state = excluded.state, refresh_id = NULL, method = NULL, \
             reason = NULL, reason_text = NULL, error_class = NULL, started_at = NULL, committed_at = NULL, \
             ended_at = NULL",
        )
        .bind(run.org)
        .bind(run.ws)
        .bind(run.id)
        .bind(run.pipeline)
        .bind(&datasets)
        .bind(&states)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        event(
            &mut tx,
            run.key(),
            "resolved",
            None,
            &json!({"version": version.number}),
        )
        .await?;
        tx.commit().await.map_err(store_error)?;
        Ok(Progress::Running)
    }

    /// Has the engine start the run: stores the ask, sends it once and writes the answer down. An ask without an answer
    /// is looked for and never sent again.
    async fn launch(&self, run: Run, subject: &Subject) -> Result<Progress, ApiError> {
        let version = run
            .engine_version
            .and_then(|v| u64::try_from(v).ok())
            .ok_or_else(|| internal("a run that starts has no version of the engine"))?;
        let working = self.working()?;
        let (mut tx, pipeline, now) = self.relock(&run).await?;
        if now.state != "resolving" || now.request != run.request {
            return Ok(now.progress());
        }
        if let Some(ask) = asks::unclosed(&mut tx, now.id).await?.pop() {
            drop(tx);
            return self.look_for(&run, subject, &ask).await;
        }
        if let Some(last_us) = now.asked_last_us
            && !asks::any(&mut tx, now.id).await?
        {
            drop(tx);
            return self.adopt_unstored(&run, subject, last_us).await;
        }
        if is_to_end(&now, &pipeline, subject) {
            return over(tx, &now, &now.stopped()).await;
        }
        // Another server may have chosen its version, before or without the check in `resolve`.
        let plan = plan_of_run(&mut tx, now.id).await?;
        if let Err(e) = self.deploys()?.engine.may_run(&plan.run) {
            let class = e.class().unwrap_or(RUN_FAILED);
            return over(tx, &now, &Ending::failed(class, e.message(), true)).await;
        }
        if asks::unproven(&mut tx, now.pipeline).await? {
            return waits(tx, &now, WRITER_UNPROVEN).await;
        }
        let tries = asks::tries(&mut tx, now.id).await?;
        if tries.unanswered >= asks::MOST_UNANSWERED {
            return waits(tx, &now, START_UNANSWERED).await;
        }
        // A refused run is still resolving here when another waits behind it, so it is paced here as in `begin`.
        if tries.refused >= asks::MOST_REFUSED {
            return waits(tx, &now, START_REFUSED).await;
        }
        if tries.too_early() {
            return waits(tx, &now, ENGINE_NOT_READY).await;
        }
        let blocked = asks::blocked(&mut tx, now.pipeline, now.id).await?;
        drop(tx);
        if blocked && !self.prove_past(&run, subject).await? {
            let (tx, _, now) = self.relock(&run).await?;
            if now.state != "resolving" {
                return Ok(now.progress());
            }
            return waits(tx, &now, COMPUTE_UNREACHABLE).await;
        }
        let place = working.runs.place(subject, run.id).await;
        let (mut tx, pipeline, now) = self.relock(&run).await?;
        if now.state != "resolving"
            || now.request != run.request
            // Before the ask is stored: nothing is sent with the rights of the owner before after they lost it.
            || is_to_end(&now, &pipeline, subject)
            || asks::unproven(&mut tx, now.pipeline).await?
            || asks::blocked(&mut tx, now.pipeline, now.id).await?
        {
            return Ok(now.progress());
        }
        let place = match place {
            Ok(place) => place,
            Err(e) if refused(&e) => {
                let class = e.class().unwrap_or(RUN_FAILED);
                return over(tx, &now, &Ending::failed(class, e.message(), true)).await;
            }
            Err(e) => return Err(e),
        };
        let Some(number) = place.number else {
            return waits(tx, &now, ENGINE_NOT_READY).await;
        };
        let generation = Generation {
            compute_id: place.compute_id,
            number,
        };
        let request = Uuid::now_v7();
        let owner = Some(subject.owner);
        let token = asks::store(
            &mut tx,
            now.pipeline,
            now.id,
            request,
            generation,
            None,
            owner,
        )
        .await?;
        sqlx::query(
            "UPDATE updates SET request_id = $2, asked_at = coalesce(asked_at, now()), asked_last_at = now() \
             WHERE id = $1",
        )
        .bind(now.id)
        .bind(request)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        // From here on the run counts as started, and a transfer is refused while it is open. When its owner is
        // deactivated before the engine has it, the next step stops it, and until then it may commit nothing.
        tx.commit().await.map_err(store_error)?;
        let ask = RunAsk {
            request_id: request,
            token,
            generation,
            version,
            datasets: run.selected.clone(),
            full_refresh: run.asked.full_refresh.clone(),
        };
        let answer = working.runs.start(subject, &ask).await;
        self.answered(&run, subject, token, answer).await
    }

    /// Writes down what the engine said to the ask `token`, when nobody has found that out before.
    async fn answered(
        &self,
        run: &Run,
        subject: &Subject,
        token: i64,
        answer: Result<Answer, ApiError>,
    ) -> Result<Progress, ApiError> {
        let (mut tx, pipeline, now) = self.relock(run).await?;
        let ends = is_to_end(&now, &pipeline, subject);
        if now.state != "resolving" || !asks::is_open(&mut tx, now.pipeline, token).await? {
            return Ok(now.progress());
        }
        match answer {
            Ok(Answer::Run(engine)) => self.started(tx, run, subject, token, &engine).await,
            Ok(Answer::Refused(e)) => {
                asks::close(&mut tx, now.pipeline, token, Closed::Refused).await?;
                let ending = if ends {
                    now.stopped()
                } else {
                    Ending::failed(e.class().unwrap_or(RUN_FAILED), e.message(), true)
                };
                over(tx, &now, &ending).await
            }
            Ok(Answer::NotYet(e)) => {
                asks::close(&mut tx, now.pipeline, token, Closed::Refused).await?;
                event(
                    &mut tx,
                    now.key(),
                    "refused",
                    None,
                    &json!({"class": e.class(), "message": e.message()}),
                )
                .await?;
                // It started nothing, and nobody is to join it.
                if ends {
                    return over(tx, &now, &now.stopped()).await;
                }
                // Only one run can wait. With one queued behind, this one keeps its turn and stays resolving.
                sqlx::query(
                    "UPDATE updates SET state = CASE WHEN EXISTS (SELECT 1 FROM updates WHERE pipeline_id = $3 \
                     AND state IN ('queued', 'waiting')) THEN state ELSE 'waiting' END, wait_reason = $2 WHERE id = $1",
                )
                    .bind(now.id)
                    .bind(ENGINE_NOT_READY)
                    .bind(now.pipeline)
                    .execute(&mut *tx)
                    .await
                    .map_err(sql_error)?;
                tx.commit().await.map_err(store_error)?;
                Ok(Progress::Waiting(ENGINE_NOT_READY))
            }
            Err(_) => open_still(tx, &now, &pipeline, subject, START_UNCONFIRMED).await,
        }
    }

    /// Writes down that the ask `token` of `run` started `engine`, and ends the run when that one is over already: the
    /// next read may get no answer, or the compute is gone by then. One that works for nobody who may act now is stopped.
    async fn started(
        &self,
        mut tx: TenantTx,
        run: &Run,
        subject: &Subject,
        token: i64,
        engine: &EngineRun,
    ) -> Result<Progress, ApiError> {
        asks::started(&mut tx, run.pipeline, token, engine).await?;
        under_way(&mut tx, run, engine).await?;
        let is_over = RunEnd::of_engine(&engine.status).is_some();
        // Read again, with whom the engine runs it as: that may be somebody else, and the owner may have left meanwhile.
        let (pipeline, now) = self.locked(&mut tx, run).await?;
        let lost = is_known_lost(&now, &pipeline, subject);
        if is_over {
            keep_end(&mut tx, run.id, engine).await?;
        } else if lost {
            to_stop(&mut tx, now.id, None, None).await?;
            lose_rights(&mut tx, now.id).await?;
        }
        // Whatever fails after this, the id of the engine's run must stay: without it, the run could be started again.
        tx.commit().await.map_err(store_error)?;
        if is_over {
            return self.ended(&now, subject).await;
        }
        if lost {
            // The next step asks again, so an error here needs no answer.
            let _ = self.working()?.runs.stop(subject, &engine.run_id).await;
        }
        Ok(Progress::Running)
    }

    /// Stores the ask that an older process made at `last_us` without writing it down, so it is looked for like any other.
    async fn adopt_unstored(
        &self,
        run: &Run,
        subject: &Subject,
        last_us: i64,
    ) -> Result<Progress, ApiError> {
        let place = self.working()?.runs.place(subject, run.id).await?;
        let (mut tx, _, now) = self.relock(run).await?;
        if now.state != "resolving" || asks::any(&mut tx, now.id).await? {
            return Ok(now.progress());
        }
        // A generation is named after the time it began, so none that began before the last ask has a higher number.
        let at = Generation {
            compute_id: place.compute_id,
            number: last_us,
        };
        asks::store(
            &mut tx,
            now.pipeline,
            now.id,
            now.request,
            at,
            now.asked_us,
            None,
        )
        .await?;
        tx.commit().await.map_err(store_error)?;
        Ok(Progress::Running)
    }

    /// Looks for the run that an ask without an answer left. Without one, another ask may follow only when none can
    /// begin any more.
    async fn look_for(
        &self,
        run: &Run,
        subject: &Subject,
        ask: &Ask,
    ) -> Result<Progress, ApiError> {
        let sent = &ask.sent;
        let found = self.working()?.runs.find(subject, sent).await;
        // One that is over keeps its end, as in `follow`. Any other may be at work, and for the catalog it is under way.
        let is_over = matches!(&found, Ok(Found::Run(e)) if RunEnd::of_engine(&e.status).is_some());
        if !is_over {
            self.may_go_on(run, subject, sent.generation.compute_id)
                .await?;
        }
        let found = match found {
            Err(e) if e.code() == ErrorCode::Internal => return Err(e),
            other => other,
        };
        let (mut tx, pipeline, now) = self.relock(run).await?;
        if now.state != "resolving" || now.request != run.request {
            return Ok(now.progress());
        }
        match found {
            Ok(Found::Run(engine)) => self.started(tx, run, subject, sent.token, &engine).await,
            Ok(Found::Never) => {
                if !ask.stop_counts(asks::unproven(&mut tx, now.pipeline).await?) {
                    return open_still(tx, &now, &pipeline, subject, START_UNCONFIRMED).await;
                }
                asks::close(&mut tx, now.pipeline, sent.token, Closed::Stopped).await?;
                // Nothing began, so whoever made that ask says nothing about whom the run works for any more.
                let (pipeline, now) = self.locked(&mut tx, run).await?;
                if is_to_end(&now, &pipeline, subject) {
                    return over(tx, &now, &now.stopped()).await;
                }
                tx.commit().await.map_err(store_error)?;
                Ok(Progress::Running)
            }
            Ok(Found::Open) => open_still(tx, &now, &pipeline, subject, START_UNCONFIRMED).await,
            Err(_) => open_still(tx, &now, &pipeline, subject, COMPUTE_UNREACHABLE).await,
        }
    }

    /// Whether "its generation is stopped" says anything about the engine's run `id` of `run`.
    async fn stop_counts(&self, run: &Run, id: &str) -> Result<bool, ApiError> {
        let mut tx = self
            .store
            .workspace(run.org, run.ws)
            .await
            .map_err(store_error)?;
        let marked = asks::unproven(&mut tx, run.pipeline).await?;
        let open = asks::unclosed(&mut tx, run.id).await?;
        tx.rollback().await.map_err(store_error)?;
        Ok(open
            .iter()
            .find(|ask| ask.engine_run.as_deref() == Some(id))
            .map_or(!marked, |ask| ask.stop_counts(marked)))
    }

    /// Reads what the engine's run did since, and ends the run when that one is over.
    async fn follow(&self, run: Run, subject: &Subject) -> Result<Progress, ApiError> {
        let working = self.working()?;
        let id = run
            .engine_run
            .as_deref()
            .ok_or_else(|| internal("a run under way has no run of the engine"))?;
        if run.said.is_some() {
            return self.ended(&run, subject).await;
        }
        // A compute that stopped answers nothing, and what its record last said is not what happened.
        let lost = match run.generation {
            Some(generation) => {
                self.stop_counts(&run, id).await?
                    && working.runs.is_stopped(subject, generation).await?
            }
            None => false,
        };
        let read = if lost {
            Ok(None)
        } else {
            if run.cancel {
                // Asked again at every step until the run is over, so an error here needs no answer.
                let _ = working.runs.stop(subject, id).await;
            }
            working.runs.read(subject, id).await
        };
        // Every read says it again, because the answer to the start may not have, or nobody heard it.
        let who = match &read {
            Ok(Some(engine)) => engine.run_as.clone(),
            // Its record still says whom it worked for, whatever became of it. Without an answer that stays unknown.
            _ if lost && run.ran_as.is_none() => working
                .runs
                .read(subject, id)
                .await
                .ok()
                .flatten()
                .and_then(|engine| engine.run_as),
            _ => None,
        };
        let mut asked = run.cancel;
        // The engine stops the whole pipeline, so asking for a run that is over could end the one after it.
        let going =
            matches!(&read, Ok(Some(engine)) if RunEnd::of_engine(&engine.status).is_none());
        if let Some(who) = who.filter(|who| run.ran_as.as_ref() != Some(who))
            && self.works_as(&run, subject, &who).await?
            && going
            && !asked
        {
            let _ = working.runs.stop(subject, id).await;
            asked = true;
        }
        // An engine that does not answer may still be at work on it. One that was asked to stop may be too.
        let silent = matches!(&read, Err(e) if !refused(e));
        if let Some(generation) = run.generation
            && (going || silent)
            && !self.may_go_on(&run, subject, generation.compute_id).await?
            && !asked
        {
            let _ = working.runs.stop(subject, id).await;
            asked = true;
        }
        // Nothing below is reached without an answer, and the owner may have left while it was waited for.
        if silent && !run.lost && self.ends(&run, subject, None).await? && !asked {
            let _ = working.runs.stop(subject, id).await;
            asked = true;
        }
        let read = match read {
            Err(e) if silent && (!asked || e.code() == ErrorCode::Internal) => return Err(e),
            other => other,
        };
        let (mut tx, mut pipeline, mut now) = self.relock(&run).await?;
        if now.over().is_some() || now.engine_run != run.engine_run {
            return Ok(now.progress());
        }
        // Another worker may have heard the end since. What the engine said then counts, and not what it says now.
        if now.said.is_some() {
            tx.rollback().await.map_err(store_error)?;
            return self.ended(&run, subject).await;
        }
        // The engine was asked without the lock, and the pipeline may have another owner since.
        let no_rights = if matches!(read, Ok(Some(_))) {
            is_lost(&now, &pipeline, subject)
        } else {
            is_known_lost(&now, &pipeline, subject)
        };
        let stop = run.cancel || now.cancel || no_rights;
        if no_rights && !now.lost && (going || silent) {
            // What follows may fail, and that must not take this back.
            to_stop(&mut tx, now.id, None, None).await?;
            lose_rights(&mut tx, now.id).await?;
            tx.commit().await.map_err(store_error)?;
            (tx, pipeline, now) = self.relock(&run).await?;
            if now.over().is_some() || now.engine_run != run.engine_run {
                return Ok(now.progress());
            }
            if now.said.is_some() {
                tx.rollback().await.map_err(store_error)?;
                return self.ended(&run, subject).await;
            }
        }
        let engine = match read {
            Ok(engine) => engine,
            // The run may still write, so its stop waits for the compute, and the page says so.
            Err(e) if !refused(&e) => return waits(tx, &now, COMPUTE_UNREACHABLE).await,
            // It is refused at every step from now on, and the run may still write.
            Err(e) => {
                let ending = now.stopped_unsettled().unwrap_or_else(|| {
                    Ending::failed(e.class().unwrap_or(RUN_FAILED), e.message(), false)
                });
                self.told(&mut tx, &now, &pipeline).await?;
                return over(tx, &now, &ending).await;
            }
        };
        let Some(engine) = engine else {
            if lost {
                asks::close_run(&mut tx, now.id, id, Closed::Stopped).await?;
                // What it committed before is known, and nobody comes back to this run to tell it.
                self.tell_lineage(&mut tx, &now, &pipeline).await?;
            } else {
                self.told(&mut tx, &now, &pipeline).await?;
            }
            let ending = if lost && stop {
                now.stopped()
            } else if lost {
                Ending::failed(COMPUTE_LOST, "The compute stopped during the run.", true)
            } else if let Some(ending) = now.stopped_unsettled() {
                ending
            } else {
                Ending::failed(
                    RUN_LOST,
                    "The engine no longer knows this run, so it may still write. The next run starts once the \
                     pipeline's compute is stopped or restarted.",
                    false,
                )
            };
            return over(tx, &now, &ending).await;
        };
        if RunEnd::of_engine(&engine.status).is_none() {
            datasets(&mut tx, &now, &engine.datasets).await?;
            if now.wait_reason.is_some() {
                sqlx::query("UPDATE updates SET wait_reason = NULL WHERE id = $1")
                    .bind(now.id)
                    .execute(&mut *tx)
                    .await
                    .map_err(sql_error)?;
            }
            tx.commit().await.map_err(store_error)?;
            if stop && !asked {
                // Only this read told it. As above, the next step asks again.
                let _ = working.runs.stop(subject, id).await;
            }
            // In a transaction of its own: when it fails, what the engine committed is known all the same.
            let (mut tx, pipeline, now) = self.relock(&run).await?;
            if now.over().is_none() && now.engine_run == run.engine_run {
                self.tell_lineage(&mut tx, &now, &pipeline).await?;
                tx.commit().await.map_err(store_error)?;
            }
            return Ok(Progress::Running);
        }
        keep_end(&mut tx, now.id, &engine).await?;
        tx.commit().await.map_err(store_error)?;
        self.ended(&run, subject).await
    }

    /// Ends `run`, which the engine is done with, from what [`keep_end`] stored of it. It asks the engine nothing, so a
    /// step that fails here is done again with the same result, also when the engine is gone.
    async fn ended(&self, run: &Run, subject: &Subject) -> Result<Progress, ApiError> {
        let (mut tx, pipeline, now) = self.relock(run).await?;
        let Some((end, engine)) = now.said.as_ref().filter(|_| now.over().is_none()) else {
            return Ok(now.progress());
        };
        let (now, end) = (&now, *end);
        let stop = is_to_end(now, &pipeline, subject);
        datasets(&mut tx, now, &engine.datasets).await?;
        self.tell_lineage(&mut tx, now, &pipeline).await?;
        asks::close_run(&mut tx, now.id, &engine.run_id, Closed::Ended).await?;
        if end == RunEnd::Failed && now.stale && !stop {
            return again(tx, now).await;
        }
        let ending = if stop || now.job_run.is_some() || end == RunEnd::Failed {
            None
        } else {
            // A continuous run ends only when it is asked to, so its supervisor starts another.
            Some(Ending::failed(
                RUN_ENDED,
                "The continuous run ended by itself.",
                true,
            ))
        };
        let ending = if let Some(ending) = ending {
            ending
        } else if end == RunEnd::Cancelled || (now.cancel && now.error_class.is_some()) {
            // It was stopped for a failure, and the engine may have been done before it heard of that.
            now.stopped()
        } else {
            ending_of(end, engine)
        };
        over(tx, now, &ending).await
    }

    /// Stores that the engine runs `run` as `who`, and says whether the run is to end now. In a transaction of its own:
    /// commits, checks and lineage go by it, so nothing that fails later in the step may take it back.
    async fn works_as(&self, run: &Run, subject: &Subject, who: &str) -> Result<bool, ApiError> {
        let (mut tx, _, now) = self.relock(run).await?;
        if now.over().is_some() || now.engine_run != run.engine_run {
            return Ok(false);
        }
        sqlx::query("UPDATE updates SET run_as = $2 WHERE id = $1")
            .bind(now.id)
            .bind(who)
            .execute(&mut *tx)
            .await
            .map_err(sql_error)?;
        let (pipeline, now) = self.locked(&mut tx, run).await?;
        let lost = is_lost(&now, &pipeline, subject);
        if lost {
            to_stop(&mut tx, now.id, None, None).await?;
            lose_rights(&mut tx, now.id).await?;
        }
        tx.commit().await.map_err(store_error)?;
        Ok(now.cancel || lost)
    }

    /// Whether the owner may still use the compute `compute` that `run` is on. That may be taken away during a run, also
    /// during one that was asked to stop. When it was, this stores it as [`Self::ends`] does. Not to know is no reason to
    /// end a run.
    async fn may_go_on(
        &self,
        run: &Run,
        subject: &Subject,
        compute: Uuid,
    ) -> Result<bool, ApiError> {
        if run.lost {
            return Ok(false);
        }
        match self.working()?.runs.may_use(subject, compute).await {
            Err(why) if refused(&why) => Ok(!self.ends(run, subject, Some(&why)).await?),
            _ => Ok(true),
        }
    }

    /// Stores that `run`, which the engine may be at work on, lost its rights and is to stop, and says whether it did:
    /// because of `why`, or else when its pipeline still does not work for its owner. One that was asked to stop before
    /// keeps how it ends. In a transaction of its own, before the engine is told: once decided, a run stops and writes
    /// nothing, also when its owner gets back what they lost or the rest of the step fails.
    async fn ends(
        &self,
        run: &Run,
        subject: &Subject,
        why: Option<&ApiError>,
    ) -> Result<bool, ApiError> {
        let (mut tx, pipeline, now) = self.relock(run).await?;
        if now.over().is_some() || now.engine_run != run.engine_run {
            return Ok(false);
        }
        if why.is_none() && !is_known_lost(&now, &pipeline, subject) {
            return Ok(false);
        }
        let class = why.map(|why| why.class().unwrap_or(OWNER_MAY_NOT_USE_COMPUTE));
        to_stop(&mut tx, now.id, class, why.map(ApiError::message)).await?;
        lose_rights(&mut tx, now.id).await?;
        tx.commit().await.map_err(store_error)?;
        Ok(true)
    }

    /// As [`Self::tell_lineage`], for a run that may still write or is over: a failure keeps nothing else from being
    /// stored, and the answer says whether all of it was told. [`Self::prove_past`] asks again before it settles the run.
    async fn told(&self, tx: &mut TenantTx, run: &Run, pipeline: &Row) -> Result<bool, ApiError> {
        sqlx::query("SAVEPOINT told")
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        let told = self.tell_lineage(tx, run, pipeline).await.is_ok();
        let end = if told {
            "RELEASE SAVEPOINT told"
        } else {
            "ROLLBACK TO SAVEPOINT told"
        };
        sqlx::query(end)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        Ok(told)
    }

    /// Records what each dataset that committed read, unless that is recorded already.
    async fn tell_lineage(
        &self,
        tx: &mut TenantTx,
        run: &Run,
        pipeline: &Row,
    ) -> Result<(), ApiError> {
        let sink = &self.working()?.lineage;
        // It read with the rights of whoever the engine ran it as, who may not be the pipeline's owner any more.
        let ran_as = run.ran_as.as_deref().and_then(|id| id.parse().ok());
        let Some(owner) = ran_as.or(run.owner) else {
            // Naming the owner of now would say that somebody read what they did not.
            return Ok(());
        };
        let kind: Option<String> = if owner == pipeline.owner {
            pipeline.owner_kind.clone()
        } else {
            sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
                .bind(owner)
                .fetch_optional(&mut **tx)
                .await
                .map_err(sql_error)?
        };
        let committed = sqlx::query(
            "SELECT t.dataset_name, (extract(epoch FROM t.committed_at) * 1000000)::bigint AS committed_us, \
             (SELECT s.target_table_id FROM dataset_sources s WHERE s.pipeline_id = $2 \
             AND s.dataset_name = t.dataset_name AND s.retired_at IS NULL AND s.target_table_id IS NOT NULL LIMIT 1) \
             AS target FROM table_refreshes t WHERE t.update_id = $1 AND t.committed_at IS NOT NULL \
             AND NOT t.lineage_recorded ORDER BY t.dataset_name",
        )
        .bind(run.id)
        .bind(run.pipeline)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
        for row in committed {
            let name: String = row.try_get("dataset_name").map_err(sql_error)?;
            let target: Option<Uuid> = row.try_get("target").map_err(sql_error)?;
            let Some(target) = target else { continue };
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
            let recorded = sink.record(tx, &record).await;
            let undo = match &recorded {
                Ok(_) => "RELEASE SAVEPOINT lineage",
                // It will be refused each time, and the run does not depend on it.
                Err(e) if refused(e) => "ROLLBACK TO SAVEPOINT lineage",
                Err(_) => return recorded.map(|_| ()),
            };
            sqlx::query(undo)
                .execute(&mut **tx)
                .await
                .map_err(sql_error)?;
            if recorded.is_err() {
                continue;
            }
            sqlx::query(
                "UPDATE table_refreshes SET lineage_recorded = true WHERE update_id = $1 AND dataset_name = $2",
            )
            .bind(run.id)
            .bind(&name)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
        }
        Ok(())
    }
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

fn ending_of(end: RunEnd, engine: &EngineRun) -> Ending<'_> {
    let failed = end == RunEnd::Failed;
    Ending {
        end,
        class: failed.then(|| engine.error_class.as_deref().unwrap_or(RUN_FAILED)),
        message: engine.error_message.as_deref().filter(|_| failed),
        settled: true,
    }
}

/// What a driver hears that no longer carries the run on. It is no refusal: the run goes on with another driver.
pub(crate) fn replaced() -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "Another worker carries this run on.",
    )
    .with_class(DRIVER_REPLACED, None)
}

/// Writes down that the engine carries out `run`, as its run `engine`.
async fn under_way(tx: &mut TenantTx, run: &Run, engine: &EngineRun) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE updates SET state = 'running', wait_reason = NULL, engine_run_id = $2, compute_id = $3, \
         compute_generation = $4, run_as = $5, started_at = now() WHERE id = $1",
    )
    .bind(run.id)
    .bind(&engine.run_id)
    .bind(engine.generation.map(|g| g.compute_id))
    .bind(engine.generation.map(|g| g.number))
    .bind(&engine.run_as)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    emptied(tx, run.pipeline, &run.asked.full_refresh).await?;
    event(tx, run.key(), "started", None, &json!({})).await
}

/// Stores what the engine said of its run `engine`, which is over, for [`Pipelines::ended`].
async fn keep_end(tx: &mut TenantTx, id: Uuid, engine: &EngineRun) -> Result<(), ApiError> {
    let text = serde_json::to_string(engine)
        .map_err(|_| internal("a value of a run has no stored form"))?;
    sqlx::query("UPDATE updates SET engine_end = $2 WHERE id = $1")
        .bind(id)
        .bind(text)
        .execute(&mut **tx)
        .await
        .map(drop)
        .map_err(sql_error)
}

/// Writes down that the run `id` is to stop, and the failure it is stopped for. The first who asks decides that.
async fn to_stop(
    tx: &mut TenantTx,
    id: Uuid,
    class: Option<&str>,
    message: Option<&str>,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE updates SET cancel_requested_at = now(), error_class = $2, error_message = $3 \
         WHERE id = $1 AND cancel_requested_at IS NULL",
    )
    .bind(id)
    .bind(class)
    .bind(message)
    .execute(&mut **tx)
    .await
    .map(drop)
    .map_err(sql_error)
}

/// Writes down that the run `id` has not the rights it needs. Nothing takes that back: `act_as` in platformd lets such a
/// run write nothing, while one that somebody only stopped may finish the dataset it is at.
async fn lose_rights(tx: &mut TenantTx, id: Uuid) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE updates SET rights_lost_at = now() WHERE id = $1 AND rights_lost_at IS NULL",
    )
    .bind(id)
    .execute(&mut **tx)
    .await
    .map(drop)
    .map_err(sql_error)
}

/// Writes down that `run` waits, and for what.
async fn waits(mut tx: TenantTx, run: &Run, reason: &'static str) -> Result<Progress, ApiError> {
    if run.wait_reason.as_deref() != Some(reason) {
        // One that begins again is still the run under way: the one that waits behind it must not pass it.
        sqlx::query(
            "UPDATE updates SET state = CASE WHEN state IN ('initializing', 'resolving', 'running') THEN state \
             ELSE 'waiting' END, wait_reason = $2 WHERE id = $1",
        )
        .bind(run.id)
        .bind(reason)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        event(
            &mut tx,
            run.key(),
            "waiting",
            None,
            &json!({"reason": reason}),
        )
        .await?;
    }
    tx.commit().await.map_err(store_error)?;
    Ok(Progress::Waiting(reason))
}

/// [`waits`] for `run`, whose start may have begun something in the engine. When its pipeline does not work for its owner
/// any more, it is to stop, whatever comes of that start.
async fn open_still(
    mut tx: TenantTx,
    run: &Run,
    pipeline: &Row,
    subject: &Subject,
    reason: &'static str,
) -> Result<Progress, ApiError> {
    if !run.lost && is_known_lost(run, pipeline, subject) {
        to_stop(&mut tx, run.id, None, None).await?;
        lose_rights(&mut tx, run.id).await?;
    }
    waits(tx, run, reason).await
}

/// Whether the run starts nothing more, commits nothing more and is stopped: it was cancelled, or its pipeline does not
/// work any more for the owner that it was asked for by and that this step, which began with `subject`, works for.
fn is_to_end(run: &Run, pipeline: &Row, subject: &Subject) -> bool {
    run.cancel || is_lost(run, pipeline, subject)
}

/// [`is_to_end`] for another reason than that it was cancelled.
fn is_lost(run: &Run, pipeline: &Row, subject: &Subject) -> bool {
    !pipeline.works_for(run.owner) || !pipeline.works_for(Some(subject.owner))
}

/// [`is_lost`] before the engine has answered: that nothing says yet whom the run works for does not end it.
fn is_known_lost(run: &Run, pipeline: &Row, subject: &Subject) -> bool {
    if run.owner.is_none() && run.ran_as.is_none() {
        !pipeline.works_for(Some(subject.owner))
    } else {
        is_lost(run, pipeline, subject)
    }
}

/// Ends `run`, and with it each of its datasets that was not over.
async fn over(mut tx: TenantTx, run: &Run, ending: &Ending<'_>) -> Result<Progress, ApiError> {
    let pending = close(&mut tx, run, ending).await?;
    tx.commit().await.map_err(store_error)?;
    Ok(if pending {
        Progress::Running
    } else {
        ending.progress()
    })
}

/// Ends the run `id`, which has not started, in `tx`, which holds the lock of its pipeline.
pub(crate) async fn end_unstarted(
    tx: &mut TenantTx,
    id: Uuid,
    ending: &Ending<'_>,
) -> Result<(), ApiError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{RUN_COLUMNS} WHERE u.id = $1"
    )))
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    close(tx, &Run::of(&row)?, ending).await?;
    Ok(())
}

/// Writes down in `tx` that `run` is over, and with it each of its datasets that was not. Returns whether checks are
/// still to be measured.
async fn close(tx: &mut TenantTx, run: &Run, ending: &Ending<'_>) -> Result<bool, ApiError> {
    let settled = ending.settled && asks::unclosed(tx, run.id).await?.is_empty();
    let open = sqlx::query("SELECT dataset_name, state FROM table_refreshes WHERE update_id = $1")
        .bind(run.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
    let mut ended: Vec<(String, &str)> = Vec::new();
    for row in open {
        let name: String = row.try_get("dataset_name").map_err(sql_error)?;
        let state: String = row.try_get("state").map_err(sql_error)?;
        let last = dataset_at_end(&state, ending.end);
        ended.push((
            name.clone(),
            if last == "completed" { "completed" } else { "" },
        ));
        if last == state {
            continue;
        }
        sqlx::query(
            "UPDATE table_refreshes SET state = $3, ended_at = now() WHERE update_id = $1 AND dataset_name = $2",
        )
        .bind(run.id)
        .bind(&name)
        .bind(last)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        let seen = Seen {
            name: &name,
            state: last,
            committed_us: None,
            method: None,
        };
        saw(tx, run.pipeline, &seen).await?;
        event(
            tx,
            run.key(),
            "dataset_state",
            Some(&name),
            &json!({"state": last}),
        )
        .await?;
    }
    sqlx::query(
        "UPDATE updates SET state = $2, wait_reason = NULL, error_class = $3, error_message = $4, \
         engine_end = NULL, ended_at = now(), settled_at = CASE WHEN $5 THEN now() END WHERE id = $1",
    )
    .bind(run.id)
    .bind(ending.end.as_str())
    .bind(ending.class)
    .bind(ending.message)
    .bind(settled)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    if settled {
        release_holds(tx, run.id).await?;
    }
    let detail = json!({"state": ending.end.as_str(), "error_class": ending.class});
    event(tx, run.key(), "ended", None, &detail).await?;
    measure::at_end(tx, run.key(), ending.end, ending.class, &ended).await
}

/// Has `run`, whose engine run is over, begin again from what is deployed and defined now. It stays the run under way.
async fn again(mut tx: TenantTx, run: &Run) -> Result<Progress, ApiError> {
    sqlx::query(
        "UPDATE updates SET state = 'initializing', request_id = $2, engine_run_id = NULL, \
         engine_end = NULL, compute_id = NULL, \
         compute_generation = NULL, stale_since = NULL, started_at = NULL, asked_last_at = NULL, \
         wait_reason = NULL WHERE id = $1",
    )
    .bind(run.id)
    .bind(Uuid::now_v7())
    .execute(&mut *tx)
    .await
    .map_err(sql_error)?;
    event(
        &mut tx,
        run.key(),
        "restarted",
        None,
        &json!({"reason": "view_changed"}),
    )
    .await?;
    tx.commit().await.map_err(store_error)?;
    Ok(Progress::Running)
}

/// Why the engine computes a dataset again from nothing though nobody asked for it: something it found, not how the
/// dataset is defined. The other reasons hold for every refresh, or for the first.
const FOUND: [&str; 6] = [
    "expired_source_snapshot",
    "source_schema_changed",
    "late_retraction_full_refresh",
    "missing_operator_state",
    "mv_table_modified_externally",
    "mv_table_history_expired",
];

/// The reason of a full refresh that the engine chose, where `dataset` had one.
fn chosen_full_refresh(asked: &Asked, dataset: &DatasetRun) -> Option<&'static str> {
    let reason = dataset.reason.as_deref()?;
    FOUND
        .into_iter()
        .find(|found| found.eq_ignore_ascii_case(reason))
        .filter(|_| !asked.full_refresh.contains(&dataset.name))
}

/// Writes down where the engine says each dataset is.
async fn datasets(tx: &mut TenantTx, run: &Run, said: &[DatasetRun]) -> Result<(), ApiError> {
    let mut before: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
    for row in
        sqlx::query("SELECT dataset_name, state, reason FROM table_refreshes WHERE update_id = $1")
            .bind(run.id)
            .fetch_all(&mut **tx)
            .await
            .map_err(sql_error)?
    {
        before.insert(
            row.try_get("dataset_name").map_err(sql_error)?,
            (
                row.try_get("state").map_err(sql_error)?,
                row.try_get("reason").map_err(sql_error)?,
            ),
        );
    }
    for dataset in said {
        let state = dataset_state(&dataset.status);
        let known = before.get(&dataset.name);
        let old = known.map(|(state, _)| state.as_str());
        if old == Some("not_selected") && state != "running" && dataset.committed_us.is_none() {
            // The engine names every dataset, those that were left out too.
            continue;
        }
        sqlx::query(
            "INSERT INTO table_refreshes (org_id, workspace_id, update_id, dataset_name, state, refresh_id, method, \
             reason, reason_text, error_class, committed_at, started_at, ended_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, \
             timestamptz 'epoch' + $11::bigint * interval '1 microsecond', \
             CASE WHEN $5 <> 'queued' THEN now() END, CASE WHEN $12 THEN now() END) \
             ON CONFLICT (org_id, workspace_id, update_id, dataset_name) DO UPDATE SET state = excluded.state, \
             refresh_id = excluded.refresh_id, method = excluded.method, reason = excluded.reason, \
             reason_text = excluded.reason_text, error_class = excluded.error_class, \
             committed_at = coalesce(table_refreshes.committed_at, excluded.committed_at), \
             started_at = coalesce(table_refreshes.started_at, excluded.started_at), \
             ended_at = CASE WHEN $12 THEN coalesce(table_refreshes.ended_at, now()) END",
        )
        .bind(run.org)
        .bind(run.ws)
        .bind(run.id)
        .bind(&dataset.name)
        .bind(state)
        .bind(&dataset.refresh_id)
        .bind(&dataset.method)
        .bind(&dataset.reason)
        .bind(&dataset.reason_text)
        .bind(&dataset.error_class)
        .bind(dataset.committed_us)
        .bind(dataset_is_over(state))
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        let seen = Seen {
            name: &dataset.name,
            state,
            committed_us: dataset.committed_us,
            method: dataset.method.as_deref(),
        };
        saw(tx, run.pipeline, &seen).await?;
        if old != Some(state) {
            let detail = json!({"state": state, "error_class": dataset.error_class});
            event(tx, run.key(), "dataset_state", Some(&dataset.name), &detail).await?;
        }
        if let Some(reason) = chosen_full_refresh(&run.asked, dataset)
            && known.and_then(|(_, reason)| reason.as_ref()) != dataset.reason.as_ref()
        {
            let detail = json!({ "reason": reason });
            event(tx, run.key(), "full_refresh", Some(&dataset.name), &detail).await?;
        }
    }
    Ok(())
}
