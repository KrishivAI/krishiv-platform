// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The deploy of a pipeline, in five steps under one lock (design section 5.1).
//!
//! 1. The version becomes `pending`, with the engine's live version as its parent.
//! 2. The engine's dry run is checked and kept with it. The engine may be asked from here on.
//! 3. The engine deploys exactly the graph that was checked, over exactly that parent.
//! 4. The sources are written down and the missing tables made.
//! 5. The version becomes `live`, with the audit record, in one transaction.
//!
//! A deploy that ends between two steps leaves a `pending` row, which [`crate::settle`] judges by what the engine has.
//! A refusal in step 4 leaves the row `pending` with its reason: the engine has the version, so it is not `failed`.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use krishiv_platform_api::audited::Attempt;
use krishiv_platform_api::idempotency::{self, StoredAnswer};
use krishiv_platform_api::{Caller, HttpError, store_error};
use krishiv_platform_store::{SessionLock, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode, PipelineId, PlatformId as _};
use serde_json::{Value, json};
use sqlx::Row as _;
use uuid::Uuid;

use crate::api::DeployPipeline;
use crate::checks::{bad_field, internal, not_found, sql_error};
use crate::datasets::{bind_table, retire, write_datasets};
use crate::owner::{deploys_for, owner_inactive};
use crate::pause::{AWAITING_OWNER, awaiting_owner};
use crate::pipelines::{
    Pipelines, Row, Target, VERSION_SELECT, Which, denied, next_number, not_by_project, version_of,
};
use crate::plan::{DECISION_REQUIRED, Planned, decided, files_of, owners_code, stale};
use crate::project::Files;
use crate::record::By;
use crate::routes::{DEPLOY, RESUME_DEPLOY};
use crate::seams::{DeployAsk, Deployed, Engine, Source, Sources, Subject, Tables};
use crate::settle::{STANDING_COLUMNS, Standing, Version, diverge, end_failed, reopen, sent};

/// The class of a deploy where no engine can be asked.
pub const DEPLOY_UNAVAILABLE: &str = "KRISHIV_PIPELINE_DEPLOY_UNAVAILABLE";
/// The class of a deploy while another one of the pipeline runs.
pub const DEPLOY_RUNNING: &str = "KRISHIV_PIPELINE_DEPLOY_RUNNING";
/// The class of a pipeline whose version in the engine was not deployed here.
pub const VERSION_DIVERGED: &str = "KRISHIV_PIPELINE_VERSION_DIVERGED";
/// The class of a resumed deploy where none waits.
pub const NO_OPEN_DEPLOY: &str = "KRISHIV_PIPELINE_NO_OPEN_DEPLOY";

/// What the deploy lock is on.
const LOCK: &str = "pipeline-deploy";
/// The most characters of a reason.
pub(crate) const MAX_REASON: usize = 1024;

/// What a deploy asks of the engine and the catalog.
#[derive(Clone)]
pub(crate) struct Deploys {
    pub(crate) engine: Arc<dyn Engine>,
    pub(crate) sources: Arc<dyn Sources>,
    pub(crate) tables: Arc<dyn Tables>,
}

/// The pipeline of `row` as a seam is asked about it.
pub(crate) fn subject_of(org_id: Uuid, workspace_id: Uuid, row: &Row) -> Subject {
    Subject {
        org_id,
        workspace_id,
        pipeline_id: row.id,
        name: row.name.clone(),
        storage: row.storage.clone(),
        owner: row.owner,
    }
}

fn diverged() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "The engine's version of this pipeline is not the one that was deployed here.",
    )
    .with_class(VERSION_DIVERGED, None)
    .with_hint(
        "Check the pipeline, then deploy with `accept_diverged` to replace the engine's version.",
    )
}

/// What a version keeps of `error`.
fn kept(error: &ApiError) -> Value {
    json!({ "class": error.class(), "message": error.message() })
}

/// Whether the engine or the catalog answered with a refusal. Anything else leaves open what happened.
pub(crate) fn refused(error: &ApiError) -> bool {
    error.status() < 500
}

impl Pipelines {
    /// These pipelines with an engine to deploy to, and the catalog's answers about sources and tables.
    #[must_use]
    pub fn with_deploy(
        mut self,
        engine: Arc<dyn Engine>,
        sources: Arc<dyn Sources>,
        tables: Arc<dyn Tables>,
    ) -> Self {
        self.deploys = Some(Deploys {
            engine,
            sources,
            tables,
        });
        self
    }

    pub(crate) fn deploys(&self) -> Result<&Deploys, ApiError> {
        self.deploys.as_ref().ok_or_else(|| {
            ApiError::new(
                ErrorCode::Conflict,
                "This installation cannot deploy pipelines yet.",
            )
            .with_class(DEPLOY_UNAVAILABLE, None)
        })
    }

    /// The deploy lock of the pipeline `id`, or `None` while another holds it.
    pub(crate) async fn deploy_lock(&self, id: Uuid) -> Result<Option<SessionLock>, ApiError> {
        self.store.session_lock(LOCK, id).await.map_err(store_error)
    }

    /// The deploy lock of the pipeline `id`, or the refusal of a request that cannot run beside a deploy.
    pub(crate) async fn free_of_deploys(&self, id: Uuid) -> Result<SessionLock, ApiError> {
        self.deploy_lock(id).await?.ok_or_else(|| {
            ApiError::new(ErrorCode::Conflict, "Another deploy of this pipeline runs.")
                .with_class(DEPLOY_RUNNING, None)
                .with_retry_after(5)
        })
    }

    /// Deploys the newest version. The caller runs this to its end even when the request is gone.
    pub(crate) async fn deploy(
        self,
        by: By,
        ws: Uuid,
        pipeline: String,
        ask: DeployPipeline,
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        self.change(by, ws, &pipeline, Some(ask), reservation).await
    }

    /// Takes the last two steps of a deploy that the engine has and that was refused after it.
    pub(crate) async fn resume_deploy(
        self,
        by: By,
        ws: Uuid,
        pipeline: String,
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        self.change(by, ws, &pipeline, None, reservation).await
    }

    /// A deploy of `ask`, or the rest of the open one without it.
    async fn change(
        &self,
        by: By,
        ws: Uuid,
        pipeline: &str,
        ask: Option<DeployPipeline>,
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, pipeline).await?;
        let row = self.deployable(&mut tx, &by.caller, ws, pipeline).await;
        tx.rollback().await.map_err(store_error)?;

        let mut held = None;
        let made = match row {
            Ok(row) => {
                self.up_to_last_step(&by.caller, ws, &row, ask.as_ref(), &mut held)
                    .await
            }
            Err(e) => Err(e),
        };
        let entry = if ask.is_some() {
            &DEPLOY
        } else {
            &RESUME_DEPLOY
        };
        let reason = ask.as_ref().and_then(|ask| ask.reason.as_deref());
        let ended = async {
            let tx = self
                .store
                .workspace(by.caller.org_id, ws)
                .await
                .map_err(store_error)?;
            let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
            let made = match made {
                Ok((subject, version)) => {
                    let tx = attempt.tx();
                    async {
                        go_live(tx, &subject, &version, Some(by.caller.principal_id)).await?;
                        let details = Details::of(&subject, &version, reason)?;
                        by.pipeline(
                            tx,
                            entry,
                            (subject.pipeline_id, &subject.name),
                            &[],
                            &details.pairs(),
                        )
                        .await?;
                        answer(tx, &subject, version.id, reservation.as_ref()).await
                    }
                    .await
                }
                Err(e) => Err(e),
            };
            by.end(attempt, entry, target.object(), made).await
        }
        .await;
        if let Some(lock) = held {
            lock.release().await;
        }
        Ok(ended?.into_response())
    }

    async fn deployable(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        pipeline: &str,
    ) -> Result<Row, ApiError> {
        let row = self.readable(tx, caller, ws, pipeline, Which::Live).await?;
        if !self.may(caller, "manage", ws, row.owner).await? {
            return Err(denied("Deploying this pipeline needs MANAGE on it."));
        }
        not_by_project(&row)?;
        // Its tables are made in the owner's name, who has not said yes to that.
        if row.waits_for_owner() && row.owner != caller.principal_id {
            return Err(awaiting_owner());
        }
        Ok(row)
    }

    /// Steps 1 to 4. The lock is left in `held` for the last step, also after an error.
    async fn up_to_last_step(
        &self,
        caller: &Caller,
        ws: Uuid,
        row: &Row,
        ask: Option<&DeployPipeline>,
        held: &mut Option<SessionLock>,
    ) -> Result<(Subject, Version), ApiError> {
        let deploys = self.deploys()?;
        if ask
            .and_then(|ask| ask.reason.as_ref())
            .is_some_and(|reason| reason.chars().count() > MAX_REASON)
        {
            return Err(bad_field("reason", "is longer than 1,024 characters"));
        }
        // Without it, decisions made on one plan would answer another plan with the same questions.
        if ask.is_some_and(|ask| !ask.decisions.is_empty() && ask.fingerprint.is_none()) {
            return Err(bad_field("fingerprint", "is needed with decisions"));
        }
        let lock = held.insert(self.free_of_deploys(row.id).await?);
        // Asked again under the lock: a transfer holds it until it is committed, and may have come first.
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let id = PipelineId::from_uuid(row.id).to_string();
        let row = &self.deployable(&mut tx, caller, ws, &id).await?;
        tx.rollback().await.map_err(store_error)?;
        // Before the engine is asked anything in the owner's name.
        if !row.owner_acts {
            return Err(owner_inactive());
        }
        let subject = subject_of(caller.org_id, ws, row);
        let (standing, live) = self.settle(deploys, &subject).await?;
        let version = match (ask, standing) {
            (None, Standing::Open(version)) => {
                // Whoever finishes a deploy answers for its code as whoever started it did.
                let plan = version
                    .plan
                    .clone()
                    .ok_or_else(|| internal("a deployed version has no plan"))?;
                owners_code(caller, row, &Planned::of(plan)?.run)?;
                self.taken_over(caller, &subject, &version).await?;
                *version
            }
            (None, Standing::Clear) => {
                return Err(ApiError::new(
                    ErrorCode::Conflict,
                    "No deploy of this pipeline waits to be finished.",
                )
                .with_class(NO_OPEN_DEPLOY, None));
            }
            (None, Standing::Diverged) => return Err(diverged()),
            (Some(ask), Standing::Diverged) if !ask.accept_diverged => return Err(diverged()),
            (Some(ask), _) => {
                self.sent_version(deploys, lock, caller, row, &subject, ask, live)
                    .await?
            }
        };
        self.bind(deploys, lock, &subject, &version, Some(caller.principal_id))
            .await?;
        lock.check().await.map_err(store_error)?;
        Ok((subject, version))
    }

    /// Lets `caller` finish the open `version`. One that began for another owner was planned with that owner's rights, so
    /// only the owner of now may say yes to it. It is theirs from then on.
    async fn taken_over(
        &self,
        caller: &Caller,
        subject: &Subject,
        version: &Version,
    ) -> Result<(), ApiError> {
        if version.owner == Some(subject.owner) {
            return Ok(());
        }
        if caller.principal_id != subject.owner {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "This deploy began for another owner of the pipeline.",
            )
            .with_class(AWAITING_OWNER, None)
            .with_hint(
                "The pipeline's owner finishes it, or somebody deploys the pipeline again.",
            ));
        }
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        deploys_for(&mut tx, subject, Some(caller.principal_id)).await?;
        sqlx::query(
            "UPDATE pipeline_versions SET owner_principal = $2 WHERE id = $1 AND state = 'pending'",
        )
        .bind(version.id)
        .bind(subject.owner)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)
    }

    /// Steps 1 to 3: answers the pending version once the engine has it.
    #[expect(
        clippy::too_many_arguments,
        reason = "the steps share what the lock's holder found out"
    )]
    async fn sent_version(
        &self,
        deploys: &Deploys,
        lock: &mut SessionLock,
        caller: &Caller,
        row: &Row,
        subject: &Subject,
        ask: &DeployPipeline,
        live: Option<Deployed>,
    ) -> Result<Version, ApiError> {
        let parent = live.map(|live| live.version);
        lock.check().await.map_err(store_error)?;
        let deploy_id = Uuid::now_v7();
        let (version, files) = self.open(caller, subject, deploy_id, parent).await?;

        let planned = match self
            .planned(deploys, caller, row, subject, ask, &files, parent)
            .await
        {
            Ok(planned) => planned,
            Err((error, planned)) => {
                self.close(subject, version, &error, planned.as_ref())
                    .await?;
                return Err(error);
            }
        };
        // From here on the engine may have been asked, whatever becomes of this process.
        self.may_be_sent(caller, subject, version, &planned, ask)
            .await?;
        lock.check().await.map_err(store_error)?;
        let now = deploys.engine.live(subject).await?;
        // A change of owner waits for no deploy, and the engine is to get nothing in the name of the one before.
        let goes_on = if now.map(|now| now.version) == parent {
            self.still_for(caller, subject).await
        } else {
            Err(stale())
        };
        if let Err(error) = goes_on {
            if refused(&error) {
                self.close(subject, version, &error, None).await?;
            }
            return Err(error);
        }
        let order = DeployAsk {
            deploy_id,
            parent,
            graph: planned.run.graph.clone(),
            fingerprint: planned.run.fingerprint.clone(),
            decisions: ask.decisions.clone(),
        };
        let deployed = match deploys.engine.deploy(subject, &order).await {
            Ok(deployed) => deployed,
            Err(error) => {
                if refused(&error) {
                    self.close(subject, version, &error, None).await?;
                }
                return Err(error);
            }
        };
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        sent(&mut tx, subject, version, &deployed).await?;
        let same = deployed.fingerprint == planned.run.fingerprint;
        if !same {
            diverge(&mut tx, subject, Some(&deployed)).await?;
        }
        let version = standing_version(&mut tx, version).await?;
        tx.commit().await.map_err(store_error)?;
        if same { Ok(version) } else { Err(diverged()) }
    }

    /// Refuses a step that `caller` may not take in the name of `subject`'s owner any more: see [`deploys_for`].
    async fn still_for(&self, caller: &Caller, subject: &Subject) -> Result<(), ApiError> {
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        deploys_for(&mut tx, subject, Some(caller.principal_id)).await?;
        tx.rollback().await.map_err(store_error)
    }

    /// Step 1: the newest version becomes `pending`, or a copy of it where it was deployed before. An open deploy ends
    /// as superseded: the engine has it, and this one replaces it there. It opens again where this one never gets there.
    async fn open(
        &self,
        caller: &Caller,
        subject: &Subject,
        deploy_id: Uuid,
        parent: Option<u64>,
    ) -> Result<(Uuid, Files), ApiError> {
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        deploys_for(&mut tx, subject, Some(caller.principal_id)).await?;
        let found = sqlx::query(
            "SELECT v.id, v.state FROM pipelines p \
             JOIN pipeline_versions v ON v.id = p.current_version_id AND v.pipeline_id = p.id \
             WHERE p.id = $1 AND p.deleted_at IS NULL FOR UPDATE OF p",
        )
        .bind(subject.pipeline_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(sql_error)?
        .ok_or_else(|| not_found(&subject.name))?;
        let newest: Uuid = found.try_get("id").map_err(sql_error)?;
        let state: String = found.try_get("state").map_err(sql_error)?;
        sqlx::query(
            "UPDATE pipeline_versions SET state = 'superseded', deploy_ended_at = now() \
             WHERE pipeline_id = $1 AND state = 'pending'",
        )
        .bind(subject.pipeline_id)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        let id = if state == "saved" {
            newest
        } else {
            let id = Uuid::now_v7();
            let number = next_number(&mut tx, subject.pipeline_id).await?;
            sqlx::query(
                "INSERT INTO pipeline_versions \
                 (org_id, workspace_id, id, pipeline_id, number, files, source, created_by) \
                 SELECT org_id, workspace_id, $2, pipeline_id, $3, files, source, $4 \
                 FROM pipeline_versions WHERE id = $1",
            )
            .bind(newest)
            .bind(id)
            .bind(number)
            .bind(caller.principal_id)
            .execute(&mut *tx)
            .await
            .map_err(sql_error)?;
            sqlx::query(
                "UPDATE pipelines SET current_version_id = $2, version = version + 1, updated_at = now() \
                 WHERE id = $1",
            )
            .bind(subject.pipeline_id)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(sql_error)?;
            id
        };
        sqlx::query(
            "UPDATE pipeline_versions SET state = 'pending', deploy_id = $2, deploy_step = 1, deployed_by = $3, \
             parent_engine_version = $4, deploy_started_at = now(), deploy_ended_at = NULL, step_error = NULL, \
             owner_principal = $5 WHERE id = $1",
        )
        .bind(id)
        .bind(deploy_id)
        .bind(caller.principal_id)
        .bind(parent.map(|parent| parent.to_string()))
        .bind(subject.owner)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        let files = files_of(&mut tx, id).await?;
        tx.commit().await.map_err(store_error)?;
        Ok((id, files))
    }

    /// Step 2: the plan that may be deployed. A refusal comes with the plan where there is one to show.
    #[expect(
        clippy::too_many_arguments,
        reason = "the plan is checked against the request, the caller and the parent"
    )]
    async fn planned(
        &self,
        deploys: &Deploys,
        caller: &Caller,
        row: &Row,
        subject: &Subject,
        ask: &DeployPipeline,
        files: &Files,
        parent: Option<u64>,
    ) -> Result<Planned, (ApiError, Option<Planned>)> {
        let planned = self
            .checked_run(deploys, caller, subject, files)
            .await
            .map_err(|e| (e, None))?;
        let fits = || {
            owners_code(caller, row, &planned.run)?;
            if planned.run.compared_with != parent
                || ask
                    .fingerprint
                    .as_ref()
                    .is_some_and(|seen| *seen != planned.run.fingerprint)
            {
                return Err(stale());
            }
            decided(&planned.run, &ask.decisions)
        };
        match fits() {
            Ok(()) => Ok(planned),
            Err(e) => Err((e, Some(planned))),
        }
    }

    /// Writes the plan down before the engine is asked, or ends the version where it may not be.
    async fn may_be_sent(
        &self,
        caller: &Caller,
        subject: &Subject,
        version: Uuid,
        planned: &Planned,
        ask: &DeployPipeline,
    ) -> Result<(), ApiError> {
        let decisions = serde_json::to_value(&ask.decisions)
            .map_err(|_| internal("decisions do not serialize"))?;
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        if let Err(error) = deploys_for(&mut tx, subject, Some(caller.principal_id)).await {
            tx.rollback().await.map_err(store_error)?;
            if refused(&error) {
                self.close(subject, version, &error, Some(planned)).await?;
            }
            return Err(error);
        }
        let done = sqlx::query(
            "UPDATE pipeline_versions SET deploy_step = 2, plan = $2, graph_fingerprint = $3, decisions = $4 \
             WHERE id = $1 AND state = 'pending' AND deploy_step = 1",
        )
        .bind(version)
        .bind(planned.value()?)
        .bind(&planned.run.fingerprint)
        .bind(decisions)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        if done.rows_affected() != 1 {
            return Err(internal("a deploy lost its version"));
        }
        tx.commit().await.map_err(store_error)
    }

    /// Ends a version that the engine does not have.
    async fn close(
        &self,
        subject: &Subject,
        version: Uuid,
        error: &ApiError,
        planned: Option<&Planned>,
    ) -> Result<(), ApiError> {
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        if let Some(planned) = planned {
            sqlx::query(
                "UPDATE pipeline_versions SET plan = $2, graph_fingerprint = $3 WHERE id = $1",
            )
            .bind(version)
            .bind(planned.value()?)
            .bind(&planned.run.fingerprint)
            .execute(&mut *tx)
            .await
            .map_err(sql_error)?;
        }
        if error.class() == Some(DECISION_REQUIRED) {
            sqlx::query(
                "UPDATE pipeline_versions SET state = 'needs_decision', deploy_ended_at = now() \
                 WHERE id = $1 AND state = 'pending'",
            )
            .bind(version)
            .execute(&mut *tx)
            .await
            .map_err(sql_error)?;
            reopen(&mut tx, version).await?;
        } else {
            end_failed(&mut tx, version, &kept(error)).await?;
        }
        tx.commit().await.map_err(store_error)
    }

    /// Step 4: writes down the sources of `version` and makes its missing tables. It can be repeated. A refusal is kept
    /// with the version, which waits for a person; any other error leaves it to the sweeper. Nothing is made or kept in
    /// the name of an owner for whom the deploy may not go on: see [`deploys_for`], also for `by`.
    pub(crate) async fn bind(
        &self,
        deploys: &Deploys,
        lock: &mut SessionLock,
        subject: &Subject,
        version: &Version,
        by: Option<Uuid>,
    ) -> Result<(), ApiError> {
        let made = self.bind_once(deploys, lock, subject, version, by).await;
        let why = match &made {
            Ok(()) => None,
            Err(e) if refused(e) => Some(kept(e)),
            Err(_) => return made,
        };
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        // A refusal that comes from a change of owner says nothing of the version: the next owner goes on with it,
        // once they say so.
        if let Err(e) = deploys_for(&mut tx, subject, by).await {
            return made.and(Err(e));
        }
        sqlx::query(
            "UPDATE pipeline_versions SET step_error = $2, deploy_step = CASE WHEN $2::jsonb IS NULL THEN 4 ELSE 3 END \
             WHERE id = $1 AND state = 'pending'",
        )
        .bind(version.id)
        .bind(why)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)?;
        made
    }

    async fn bind_once(
        &self,
        deploys: &Deploys,
        lock: &mut SessionLock,
        subject: &Subject,
        version: &Version,
        by: Option<Uuid>,
    ) -> Result<(), ApiError> {
        let planned = version
            .plan
            .clone()
            .map(Planned::of)
            .transpose()?
            .ok_or_else(|| internal("a deployed version has no plan"))?;
        // A plan that was stored before may hold what may not run any more.
        deploys.engine.may_run(&planned.run)?;
        lock.check().await.map_err(store_error)?;
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        // A deactivation waits for no deploy. Its tables are not made in the name of somebody who lost the pipeline.
        deploys_for(&mut tx, subject, by).await?;
        deploys
            .sources
            .hold(&mut tx, subject, &planned.sources)
            .await?;
        write_datasets(&mut tx, subject, &planned.run.members).await?;
        write_sources(&mut tx, subject, version.number, &planned.sources).await?;
        let engine_id: Option<Uuid> =
            sqlx::query_scalar("SELECT engine_pipeline_id FROM pipelines WHERE id = $1")
                .bind(subject.pipeline_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)?;
        let engine_id =
            engine_id.ok_or_else(|| internal("a deployed pipeline has no id in the engine"))?;
        for member in planned.run.members.iter().filter(|m| m.has_table()) {
            lock.check().await.map_err(store_error)?;
            // Asked before each table, and again with the lock that its row is written under.
            let mut tx = self
                .store
                .workspace(subject.org_id, subject.workspace_id)
                .await
                .map_err(store_error)?;
            deploys_for(&mut tx, subject, by).await?;
            tx.rollback().await.map_err(store_error)?;
            let table = deploys.tables.make(subject, engine_id, member).await?;
            let mut tx = self
                .store
                .workspace(subject.org_id, subject.workspace_id)
                .await
                .map_err(store_error)?;
            deploys_for(&mut tx, subject, by).await?;
            sqlx::query(
                "UPDATE dataset_sources SET target_table_id = $3 \
                 WHERE pipeline_id = $1 AND dataset_name = $2 AND retired_at IS NULL",
            )
            .bind(subject.pipeline_id)
            .bind(&member.name)
            .bind(table)
            .execute(&mut *tx)
            .await
            .map_err(sql_error)?;
            bind_table(&mut tx, subject.pipeline_id, &member.name, table).await?;
            tx.commit().await.map_err(store_error)?;
        }
        Ok(())
    }
}

/// Makes `dataset_sources` hold the sources of `planned`. A source that is no longer read keeps its row, retired, once
/// a run has used it.
pub(crate) async fn write_sources(
    tx: &mut TenantTx,
    subject: &Subject,
    number: i32,
    sources: &[Source],
) -> Result<(), ApiError> {
    type Key = (String, String, Option<String>, Option<Uuid>);
    let rows = sqlx::query(
        "SELECT id, dataset_id, dataset_name, source_name, source_path, source_table_id, \
         first_run_at IS NOT NULL AS used, retired_at IS NOT NULL AS retired \
         FROM dataset_sources WHERE pipeline_id = $1 ORDER BY id FOR UPDATE",
    )
    .bind(subject.pipeline_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    let wanted: BTreeSet<Key> = sources
        .iter()
        .map(|s| {
            (
                s.dataset.clone(),
                s.name.clone(),
                s.path.clone(),
                s.table_id,
            )
        })
        .collect();
    // A dataset has one id for its whole life, also while it reads nothing.
    let mut ids: std::collections::BTreeMap<String, Uuid> =
        sqlx::query_as("SELECT name, id FROM pipeline_datasets WHERE pipeline_id = $1")
            .bind(subject.pipeline_id)
            .fetch_all(&mut **tx)
            .await
            .map_err(sql_error)?
            .into_iter()
            .collect();
    let mut standing = BTreeSet::<Key>::new();
    for row in &rows {
        let dataset: String = row.try_get("dataset_name").map_err(sql_error)?;
        ids.insert(
            dataset.clone(),
            row.try_get("dataset_id").map_err(sql_error)?,
        );
        if row.try_get("retired").map_err(sql_error)? {
            continue;
        }
        let key = (
            dataset,
            row.try_get("source_name").map_err(sql_error)?,
            row.try_get("source_path").map_err(sql_error)?,
            row.try_get("source_table_id").map_err(sql_error)?,
        );
        if wanted.contains(&key) {
            standing.insert(key);
            continue;
        }
        let id: Uuid = row.try_get("id").map_err(sql_error)?;
        let gone = if row.try_get("used").map_err(sql_error)? {
            "UPDATE dataset_sources SET retired_at = now() WHERE id = $1"
        } else {
            "DELETE FROM dataset_sources WHERE id = $1"
        };
        sqlx::query(gone)
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(sql_error)?;
    }
    for source in sources {
        let key = (
            source.dataset.clone(),
            source.name.clone(),
            source.path.clone(),
            source.table_id,
        );
        let dataset = *ids
            .entry(source.dataset.clone())
            .or_insert_with(Uuid::now_v7);
        let query = if standing.contains(&key) {
            sqlx::query(
                "UPDATE dataset_sources SET version = $1, policy_version = $2, connection_id = $7 \
                 WHERE dataset_id = $3 AND source_name = $4 AND source_path IS NOT DISTINCT FROM $5 \
                 AND source_table_id IS NOT DISTINCT FROM $6 AND retired_at IS NULL",
            )
        } else {
            sqlx::query(
                "INSERT INTO dataset_sources (version, policy_version, dataset_id, source_name, source_path, \
                 source_table_id, connection_id, org_id, workspace_id, id, pipeline_id, dataset_name) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
            )
        }
        .bind(number)
        .bind(source.policy_version)
        .bind(dataset)
        .bind(&source.name)
        .bind(&source.path)
        .bind(source.table_id)
        .bind(source.connection_id);
        let query = if standing.contains(&key) {
            query
        } else {
            query
                .bind(subject.org_id)
                .bind(subject.workspace_id)
                .bind(Uuid::now_v7())
                .bind(subject.pipeline_id)
                .bind(&source.dataset)
        };
        query.execute(&mut **tx).await.map_err(sql_error)?;
    }
    Ok(())
}

/// Step 5: `version` is the live one. Refused where it is not this deploy's any more, and as [`deploys_for`] says, since
/// its tables were bound in the name of `subject`'s owner. An owner agrees to a pipeline that was never deployed by
/// deploying it.
pub(crate) async fn go_live(
    tx: &mut TenantTx,
    subject: &Subject,
    version: &Version,
    by: Option<Uuid>,
) -> Result<(), ApiError> {
    deploys_for(tx, subject, by).await?;
    let ours: Option<bool> = sqlx::query_scalar(
        "SELECT true FROM pipeline_versions \
         WHERE id = $1 AND deploy_id = $2 AND state = 'pending' AND deploy_step = 4 FOR UPDATE",
    )
    .bind(version.id)
    .bind(version.deploy_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    if ours.is_none() {
        return Err(stale());
    }
    sqlx::query(
        "UPDATE pipeline_versions SET state = 'superseded' \
         WHERE pipeline_id = $1 AND state IN ('live', 'diverged')",
    )
    .bind(subject.pipeline_id)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    sqlx::query(
        "UPDATE pipeline_versions SET state = 'live', deploy_step = 5, step_error = NULL, deploy_ended_at = now() \
         WHERE id = $1",
    )
    .bind(version.id)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    // A paused or stopped pipeline stays so: a deploy starts nothing.
    sqlx::query(
        "UPDATE pipelines SET engine_state = COALESCE(engine_state, 'active'), owner_unasked = false, \
         updated_at = now() WHERE id = $1",
    )
    .bind(subject.pipeline_id)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    if let Some(plan) = version.plan.clone() {
        retire(tx, subject.pipeline_id, &Planned::of(plan)?.run.members).await?;
    }
    Ok(())
}

async fn standing_version(tx: &mut TenantTx, id: Uuid) -> Result<Version, ApiError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {STANDING_COLUMNS} FROM pipeline_versions WHERE id = $1"
    )))
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    Version::of(&row)
}

async fn answer(
    tx: &mut TenantTx,
    subject: &Subject,
    version: Uuid,
    reservation: Option<&idempotency::Reservation>,
) -> Result<StoredAnswer, ApiError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{VERSION_SELECT} AND v.id = $2"
    )))
    .bind(subject.pipeline_id)
    .bind(version)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    let body = serde_json::to_value(version_of(&row)?)
        .map_err(|_| internal("a version does not serialize"))?;
    let answer = StoredAnswer::new(StatusCode::OK, body);
    idempotency::store_answer(tx, reservation, &answer).await?;
    Ok(answer)
}

/// What the audit record of a deploy says besides who and what.
pub(crate) struct Details(Vec<(&'static str, String)>);

impl Details {
    pub(crate) fn of(
        subject: &Subject,
        version: &Version,
        reason: Option<&str>,
    ) -> Result<Self, ApiError> {
        let mut pairs = vec![
            ("version", version.number.to_string()),
            ("owner", subject.owner.to_string()),
            (
                "decisions",
                serde_json::to_string(&version.decisions)
                    .map_err(|_| internal("decisions do not serialize"))?,
            ),
        ];
        if let Some(engine) = version.engine_version {
            pairs.push(("engine_version", engine.to_string()));
        }
        if let Some(reason) = reason {
            pairs.push(("reason", reason.to_owned()));
        }
        Ok(Self(pairs))
    }

    pub(crate) fn pairs(&self) -> Vec<(&str, &str)> {
        self.0.iter().map(|(k, v)| (*k, v.as_str())).collect()
    }
}
