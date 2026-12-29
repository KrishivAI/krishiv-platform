// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Carrying a run out, one step for each time the job run's task asks.
//!
//! Every step reads the run from Postgres, asks the engine outside any transaction, and writes what it learned while
//! it holds the pipeline's row and then the run's. So a step can be cut off anywhere and done again, by another
//! process too: the start of the engine's run is the same request each time, and nothing else begins anything.
//!
//! A run starts only when the engine's run before it is known to be over: the engine said so, or the generation of the
//! compute it ran on is stopped. An engine that does not answer has not said so.

use std::collections::BTreeMap;

use krishiv_platform_api::{
    lineage::{LineageNode, LineageObject, LineagePrincipalKind, LineageRecord, LineageRun},
    store_error,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::json;
use sqlx::{Row as _, postgres::PgRow};
use uuid::Uuid;

use crate::{
    checks::{internal, principal, sql_error},
    datasets::{Seen, emptied, held_by_another, release_holds, saw, take_holds, write_datasets},
    deploy::{refused, subject_of, write_sources},
    pipelines::{Pipelines, Row, by_id},
    run_state::{
        Asked, RunEnd, asked_whole, dataset_at_end, dataset_is_over, dataset_state, every, runs,
        select,
    },
    runs::{event, live_plan},
    seams::{AskedAt, DatasetRun, EngineRun, Found, Generation, JobEnd, RunAsk, Source, Subject},
};

/// What a run waits for that is to stop while nobody knows whether the engine started it.
const START_UNCONFIRMED: &str = "start_unconfirmed";
/// What a run waits for that is to stop on a compute that does not answer.
const COMPUTE_UNREACHABLE: &str = "compute_unreachable";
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
    job_run: Uuid,
    state: String,
    wait_reason: Option<String>,
    asked: Asked,
    /// Whether it was asked for every dataset, whatever `asked` names.
    whole: bool,
    selected: Vec<String>,
    request: Uuid,
    engine_version: Option<i64>,
    engine_run: Option<String>,
    generation: Option<Generation>,
    sources: Vec<Source>,
    cancel: bool,
    /// When the engine was asked to start it; nothing while it was not.
    asked_at: Option<AskedAt>,
    stale: bool,
    error_class: Option<String>,
    error_message: Option<String>,
}

const RUN_COLUMNS: &str = concat!(
    "SELECT u.org_id, u.workspace_id, u.id, u.pipeline_id, u.job_run_id, u.state, \
     u.wait_reason, u.requested_datasets, u.include_downstream, u.full_refresh, u.selected_datasets, u.request_id, \
     (SELECT v.engine_version FROM pipeline_versions v WHERE v.org_id = u.org_id \
     AND v.workspace_id = u.workspace_id AND v.id = u.pipeline_version_id)::bigint AS engine_version, \
     u.engine_run_id, u.compute_id, u.compute_generation, u.sources, \
     u.cancel_requested_at IS NOT NULL AS cancel, u.stale_since IS NOT NULL AS stale, u.error_class, u.error_message, \
     (extract(epoch FROM u.asked_at) * 1000000)::bigint AS asked_us, \
     (extract(epoch FROM u.asked_last_at) * 1000000)::bigint AS asked_last_us, ",
    asked_whole!("u"),
    " AS whole FROM updates u"
);

impl Run {
    fn of(row: &PgRow) -> Result<Self, ApiError> {
        let compute: Option<Uuid> = row.try_get("compute_id").map_err(sql_error)?;
        let number: Option<i64> = row.try_get("compute_generation").map_err(sql_error)?;
        let asked_us: Option<i64> = row.try_get("asked_us").map_err(sql_error)?;
        let asked_last_us: Option<i64> = row.try_get("asked_last_us").map_err(sql_error)?;
        Ok(Self {
            org: row.try_get("org_id").map_err(sql_error)?,
            ws: row.try_get("workspace_id").map_err(sql_error)?,
            id: row.try_get("id").map_err(sql_error)?,
            pipeline: row.try_get("pipeline_id").map_err(sql_error)?,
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
            engine_run: row.try_get("engine_run_id").map_err(sql_error)?,
            generation: compute
                .zip(number)
                .map(|(compute_id, number)| Generation { compute_id, number }),
            sources: serde_json::from_value(row.try_get("sources").map_err(sql_error)?)
                .map_err(|_| internal("the stored sources of a run are not sources"))?,
            cancel: row.try_get("cancel").map_err(sql_error)?,
            asked_at: asked_us
                .zip(asked_last_us)
                .map(|(first_us, last_us)| AskedAt { first_us, last_us }),
            stale: row.try_get("stale").map_err(sql_error)?,
            error_class: row.try_get("error_class").map_err(sql_error)?,
            error_message: row.try_get("error_message").map_err(sql_error)?,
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
        self.over().unwrap_or(Progress::Running)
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

impl Pipelines {
    /// Carries the run of the job run `job_run` one step on, and says where it is.
    ///
    /// # Errors
    /// What kept the step from being done. Nothing is decided then: ask again.
    pub async fn advance(&self, org: Uuid, ws: Uuid, job_run: Uuid) -> Result<Progress, ApiError> {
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
        let run = Run::of(&row)?;
        if let Some(over) = run.over() {
            return Ok(over);
        }
        let pipeline = by_id(&mut tx, run.pipeline).await?;
        tx.rollback().await.map_err(store_error)?;
        let subject = subject_of(org, ws, &pipeline);
        if run.unstarted() {
            self.begin(run, &subject).await
        } else if run.state == "resolving" {
            self.launch(run, &subject).await
        } else {
            let stop = run.cancel || pipeline.deleted_us.is_some();
            self.follow(run, &subject, stop).await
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
        why: Option<(&str, &str)>,
    ) -> Result<(), ApiError> {
        let ending = why.map_or(Ending::CANCELLED, |(class, message)| {
            Ending::failed(class, message, true)
        });
        self.give_up(org, ws, job_run, &ending).await?;
        Ok(())
    }

    /// Ends the run of the job run `job_run` as `ending` when it has not started, and else asks that it stops and keeps
    /// `ending` for then. The first who asks decides how it ends. Returns whether it is over.
    pub(crate) async fn give_up(
        &self,
        org: Uuid,
        ws: Uuid,
        job_run: Uuid,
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
        let (_, now) = locked(&mut tx, &Run::of(&row)?).await?;
        if now.over().is_some() {
            return Ok(true);
        }
        if now.unstarted() {
            over(tx, &now, ending).await?;
            return Ok(true);
        }
        sqlx::query(
            "UPDATE updates SET cancel_requested_at = now(), error_class = $2, error_message = $3 \
             WHERE id = $1 AND cancel_requested_at IS NULL",
        )
        .bind(now.id)
        .bind(ending.class)
        .bind(ending.message)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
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

    /// Whether the engine's run `engine_run` of `pipeline` may commit in `tx`: it is under way, nobody asked to
    /// cancel it, no view it read through changed, and its sources are still what they were when it started. They
    /// stay so until `tx` ends.
    ///
    /// # Errors
    /// A refusal, or a database that does not answer: the commit must then not happen.
    pub async fn may_commit(
        &self,
        tx: &mut TenantTx,
        org: Uuid,
        ws: Uuid,
        pipeline: Uuid,
        engine_run: &str,
    ) -> Result<(), ApiError> {
        // The engine can commit before its run id is written down: the run is then the one that is being started.
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{RUN_COLUMNS} WHERE u.pipeline_id = $1 AND u.state IN ('resolving', 'running') \
             AND (u.engine_run_id = $2 OR u.engine_run_id IS NULL) FOR SHARE OF u"
        )))
        .bind(pipeline)
        .bind(engine_run)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
        let run = row
            .as_ref()
            .map(Run::of)
            .transpose()?
            .filter(|run| !run.stale && !run.cancel);
        let Some(run) = run else {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "This run may not commit: it is over or being cancelled, or a view it read changed.",
            )
            .with_class(RUN_STALE, None));
        };
        let row = by_id(tx, pipeline).await?;
        let subject = subject_of(org, ws, &row);
        self.deploys()?
            .sources
            .hold(tx, &subject, &run.sources)
            .await
    }

    /// Starts a run that waits, when nothing is in its way any more.
    async fn begin(&self, run: Run, subject: &Subject) -> Result<Progress, ApiError> {
        let mut tx = self
            .store
            .workspace(run.org, run.ws)
            .await
            .map_err(store_error)?;
        let (pipeline, run) = locked(&mut tx, &run).await?;
        if !run.unstarted() {
            return Ok(run.progress());
        }
        if run.cancel || pipeline.deleted_us.is_some() {
            return over(tx, &run, &Ending::CANCELLED).await;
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
        let open = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{RUN_COLUMNS} WHERE u.pipeline_id = $1 AND u.id <> $2 AND u.engine_run_id IS NOT NULL \
             AND u.settled_at IS NULL"
        )))
        .bind(run.pipeline)
        .bind(run.id)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        for earlier in &open {
            let earlier = Run::of(earlier)?;
            let known = self.known_over(&earlier, subject).await;
            let mut tx = self
                .store
                .workspace(run.org, run.ws)
                .await
                .map_err(store_error)?;
            if !known {
                let (_, run) = locked(&mut tx, &run).await?;
                if !run.unstarted() {
                    return Ok(run.progress());
                }
                return waits(tx, &run, "compute_unreachable").await;
            }
            sqlx::query(
                "UPDATE updates SET settled_at = now() WHERE id = $1 AND settled_at IS NULL",
            )
            .bind(earlier.id)
            .execute(&mut *tx)
            .await
            .map_err(sql_error)?;
            release_holds(&mut tx, earlier.id).await?;
            tx.commit().await.map_err(store_error)?;
        }
        // A deploy writes the same rows about sources, and changes which version is live.
        let Some(lock) = self.deploy_lock(run.pipeline).await? else {
            let mut tx = self
                .store
                .workspace(run.org, run.ws)
                .await
                .map_err(store_error)?;
            let (_, run) = locked(&mut tx, &run).await?;
            if !run.unstarted() {
                return Ok(run.progress());
            }
            return waits(tx, &run, "deploying").await;
        };
        let resolved = self.resolve(&run, subject).await;
        lock.release().await;
        match resolved {
            Err(e) if refused(&e) => {
                let mut tx = self
                    .store
                    .workspace(run.org, run.ws)
                    .await
                    .map_err(store_error)?;
                let (_, run) = locked(&mut tx, &run).await?;
                if !run.unstarted() {
                    return Ok(run.progress());
                }
                let class = e.class().unwrap_or(RUN_FAILED);
                over(tx, &run, &Ending::failed(class, e.message(), true)).await
            }
            other => other,
        }
    }

    /// Whether the engine's run of `run` is known to be over. No answer is not a yes.
    async fn known_over(&self, run: &Run, subject: &Subject) -> bool {
        let (Ok(working), Some(id)) = (self.working(), run.engine_run.as_deref()) else {
            return false;
        };
        if let Some(generation) = run.generation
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
        let mut tx = self
            .store
            .workspace(run.org, run.ws)
            .await
            .map_err(store_error)?;
        let (pipeline, run) = locked(&mut tx, run).await?;
        if !run.unstarted() {
            return Ok(run.progress());
        }
        if run.cancel || pipeline.deleted_us.is_some() {
            return over(tx, &run, &Ending::CANCELLED).await;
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

    /// Has the engine start the run. The request is the same each time, so asking again starts nothing twice.
    async fn launch(&self, run: Run, subject: &Subject) -> Result<Progress, ApiError> {
        let version = run
            .engine_version
            .and_then(|v| u64::try_from(v).ok())
            .ok_or_else(|| internal("a run that starts has no version of the engine"))?;
        let ask = RunAsk {
            request_id: run.request,
            version,
            datasets: run.selected.clone(),
            full_refresh: run.asked.full_refresh.clone(),
        };
        let mut tx = self
            .store
            .workspace(run.org, run.ws)
            .await
            .map_err(store_error)?;
        let (pipeline, now) = locked(&mut tx, &run).await?;
        if now.state != "resolving" || now.request != run.request {
            return Ok(now.progress());
        }
        if now.cancel || pipeline.deleted_us.is_some() {
            let Some(asked) = now.asked_at else {
                return over(tx, &now, &now.stopped()).await;
            };
            drop(tx);
            return self.recover(&run, subject, &ask, asked).await;
        }
        // Written before the engine is asked: without an answer, a stop has to know that a run may be on its way.
        sqlx::query(
            "UPDATE updates SET asked_at = coalesce(asked_at, now()), asked_last_at = now() WHERE id = $1",
        )
        .bind(now.id)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)?;
        let started = match self.working()?.runs.start(subject, &ask).await {
            Err(e) if !refused(&e) => return Err(e),
            other => other,
        };
        let mut tx = self
            .store
            .workspace(run.org, run.ws)
            .await
            .map_err(store_error)?;
        let (_, now) = locked(&mut tx, &run).await?;
        if now.state != "resolving" || now.request != run.request {
            return Ok(now.progress());
        }
        let engine = match started {
            Ok(engine) => engine,
            Err(e) => {
                let class = e.class().unwrap_or(RUN_FAILED);
                return over(tx, &now, &Ending::failed(class, e.message(), true)).await;
            }
        };
        under_way(tx, &now, &engine).await
    }

    /// Settles a run that is to stop after the engine was asked to start it and gave no answer: the run it left is
    /// found and then stopped, and without one the run ends only when none can begin any more.
    async fn recover(
        &self,
        run: &Run,
        subject: &Subject,
        ask: &RunAsk,
        asked: AskedAt,
    ) -> Result<Progress, ApiError> {
        let found = match self.working()?.runs.find(subject, ask, asked).await {
            Err(e) if e.code() == ErrorCode::Internal => return Err(e),
            other => other,
        };
        let mut tx = self
            .store
            .workspace(run.org, run.ws)
            .await
            .map_err(store_error)?;
        let (_, now) = locked(&mut tx, run).await?;
        if now.state != "resolving" || now.request != run.request {
            return Ok(now.progress());
        }
        match found {
            Ok(Found::Run(engine)) => under_way(tx, &now, &engine).await,
            Ok(Found::Never) => over(tx, &now, &now.stopped()).await,
            Ok(Found::Open) => waits(tx, &now, START_UNCONFIRMED).await,
            Err(_) => waits(tx, &now, COMPUTE_UNREACHABLE).await,
        }
    }

    /// Reads what the engine's run did since, and ends the run when that one is over.
    async fn follow(&self, run: Run, subject: &Subject, stop: bool) -> Result<Progress, ApiError> {
        let working = self.working()?;
        let id = run
            .engine_run
            .as_deref()
            .ok_or_else(|| internal("a run under way has no run of the engine"))?;
        // A compute that stopped answers nothing, and what its record last said is not what happened.
        let lost = match run.generation {
            Some(generation) => working.runs.is_stopped(subject, generation).await?,
            None => false,
        };
        let read = if lost {
            Ok(None)
        } else {
            if stop {
                // Asked again at every step until the run is over, so an error here needs no answer.
                let _ = working.runs.stop(subject, id).await;
            }
            match working.runs.read(subject, id).await {
                Err(e) if !refused(&e) && (!stop || e.code() == ErrorCode::Internal) => {
                    return Err(e);
                }
                other => other,
            }
        };
        let mut tx = self
            .store
            .workspace(run.org, run.ws)
            .await
            .map_err(store_error)?;
        let (pipeline, now) = locked(&mut tx, &run).await?;
        if now.over().is_some() || now.engine_run != run.engine_run {
            return Ok(now.progress());
        }
        let engine = match read {
            Ok(engine) => engine,
            // The run may still write, so its stop waits for the compute, and the page says so.
            Err(e) if !refused(&e) => return waits(tx, &now, COMPUTE_UNREACHABLE).await,
            // It is refused at every step from now on, and the run may still write.
            Err(e) => {
                let class = e.class().unwrap_or(RUN_FAILED);
                return over(tx, &now, &Ending::failed(class, e.message(), false)).await;
            }
        };
        let Some(engine) = engine else {
            let ending = if lost && stop {
                now.stopped()
            } else if lost {
                Ending::failed(COMPUTE_LOST, "The compute stopped during the run.", true)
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
        datasets(&mut tx, &now, &engine.datasets).await?;
        self.tell_lineage(&mut tx, &now, &pipeline).await?;
        let Some(end) = RunEnd::of_engine(&engine.status) else {
            if now.wait_reason.is_some() {
                sqlx::query("UPDATE updates SET wait_reason = NULL WHERE id = $1")
                    .bind(now.id)
                    .execute(&mut *tx)
                    .await
                    .map_err(sql_error)?;
            }
            tx.commit().await.map_err(store_error)?;
            return Ok(Progress::Running);
        };
        if end == RunEnd::Failed && now.stale && !stop && !now.cancel {
            return again(tx, &now).await;
        }
        let ending = if end == RunEnd::Cancelled {
            now.stopped()
        } else {
            ending_of(end, &engine)
        };
        over(tx, &now, &ending).await
    }

    /// Records what each dataset that committed read, unless that is recorded already.
    async fn tell_lineage(
        &self,
        tx: &mut TenantTx,
        run: &Run,
        pipeline: &Row,
    ) -> Result<(), ApiError> {
        let sink = &self.working()?.lineage;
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
                principal_id: principal(pipeline.owner, pipeline.owner_kind.as_deref(), None).id,
                principal_kind: match pipeline.owner_kind.as_deref() {
                    Some("service") => LineagePrincipalKind::Service,
                    Some("agent") => LineagePrincipalKind::Agent,
                    _ => LineagePrincipalKind::Person,
                },
                job_id: None,
                job_run_id: Some(run.job_run),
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

/// Holds the pipeline of `run` and then the run, and reads both as they are now.
async fn locked(tx: &mut TenantTx, run: &Run) -> Result<(Row, Run), ApiError> {
    sqlx::query("SELECT 1 FROM pipelines WHERE id = $1 FOR UPDATE")
        .bind(run.pipeline)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
    let row = by_id(tx, run.pipeline).await?;
    let run = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{RUN_COLUMNS} WHERE u.id = $1 FOR UPDATE OF u"
    )))
    .bind(run.id)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok((row, Run::of(&run)?))
}

/// Writes down that the engine carries out `run`, as its run `engine`.
async fn under_way(mut tx: TenantTx, run: &Run, engine: &EngineRun) -> Result<Progress, ApiError> {
    sqlx::query(
        "UPDATE updates SET state = 'running', wait_reason = NULL, engine_run_id = $2, compute_id = $3, \
         compute_generation = $4, run_as = $5, started_at = now() WHERE id = $1",
    )
    .bind(run.id)
    .bind(&engine.run_id)
    .bind(engine.generation.map(|g| g.compute_id))
    .bind(engine.generation.map(|g| g.number))
    .bind(&engine.run_as)
    .execute(&mut *tx)
    .await
    .map_err(sql_error)?;
    emptied(&mut tx, run.pipeline, &run.asked.full_refresh).await?;
    event(&mut tx, run.key(), "started", None, &json!({})).await?;
    tx.commit().await.map_err(store_error)?;
    Ok(Progress::Running)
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

/// Ends `run`, and with it each of its datasets that was not over.
async fn over(mut tx: TenantTx, run: &Run, ending: &Ending<'_>) -> Result<Progress, ApiError> {
    close(&mut tx, run, ending).await?;
    tx.commit().await.map_err(store_error)?;
    Ok(ending.progress())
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
    close(tx, &Run::of(&row)?, ending).await
}

/// Writes down in `tx` that `run` is over, and with it each of its datasets that was not.
async fn close(tx: &mut TenantTx, run: &Run, ending: &Ending<'_>) -> Result<(), ApiError> {
    let open = sqlx::query("SELECT dataset_name, state FROM table_refreshes WHERE update_id = $1")
        .bind(run.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
    for row in open {
        let name: String = row.try_get("dataset_name").map_err(sql_error)?;
        let state: String = row.try_get("state").map_err(sql_error)?;
        let last = dataset_at_end(&state, ending.end);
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
         ended_at = now(), settled_at = CASE WHEN $5 THEN now() END WHERE id = $1",
    )
    .bind(run.id)
    .bind(ending.end.as_str())
    .bind(ending.class)
    .bind(ending.message)
    .bind(ending.settled)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    if ending.settled {
        release_holds(tx, run.id).await?;
    }
    let detail = json!({"state": ending.end.as_str(), "error_class": ending.class});
    event(tx, run.key(), "ended", None, &detail).await?;
    Ok(())
}

/// Has `run`, whose engine run is over, begin again from what is deployed and defined now. It stays the run under way.
async fn again(mut tx: TenantTx, run: &Run) -> Result<Progress, ApiError> {
    sqlx::query(
        "UPDATE updates SET state = 'initializing', request_id = $2, engine_run_id = NULL, compute_id = NULL, \
         compute_generation = NULL, stale_since = NULL, started_at = NULL, asked_at = NULL, asked_last_at = NULL, \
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
