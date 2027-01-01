// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! `:copy`: a person's own copy of a pipeline, made in the request, and what it builds deployed
//! after it, under an operation.
//!
//! The copy's deploy lock is held from before the request commits until the deploy ends. So an
//! operation that is not finished while the lock is free was left by a process that is gone: the
//! next call ends it and starts again.

use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use krishiv_platform_api::audited::Attempt;
use krishiv_platform_api::idempotency::{self, StoredAnswer};
use krishiv_platform_api::operation::{self, Operation, Outcome, ResourceRef, Scope};
use krishiv_platform_api::{HttpError, store_error};
use krishiv_platform_store::{SessionLock, TenantTx};
use krishiv_platform_types::{ApiError, OperationId, PipelineId, PlatformId as _, WorkspaceId};
use serde_json::json;
use uuid::Uuid;

use super::graph::{Sampled, Selection};
use super::record::{Chosen, Made};
use crate::api::{CopyPipeline, DeployPipeline};
use crate::checks::{bad_field, internal, sql_error};
use crate::deploy::kept;
use crate::pipelines::{Pipelines, Row, Target, Which, denied, stored};
use crate::record::By;
use crate::routes::COPY;

/// The kind of the operation that builds a copy.
const KIND: &str = "pipeline.copy";
/// The most datasets that are chosen by name.
const MAX_CHOSEN: usize = 1_000;
/// The most characters of the name of one.
const MAX_CHOSEN_NAME: usize = 1_024;

/// What is left to do for a copy once its request is answered.
struct Build {
    copy: Uuid,
    operation: OperationId,
    lock: SessionLock,
}

impl CopyPipeline {
    fn chosen(&self) -> Result<Chosen, ApiError> {
        if self.full && !self.select.is_empty() {
            return Err(bad_field(
                "full",
                "already takes every dataset: leave `select` out",
            ));
        }
        if self.select.len() > MAX_CHOSEN {
            return Err(bad_field("select", "has more than 1,000 datasets"));
        }
        if self.select.iter().any(|name| {
            name.trim_end_matches('+').trim().is_empty() || name.chars().count() > MAX_CHOSEN_NAME
        }) {
            return Err(bad_field(
                "select",
                "has a name that is empty or longer than 1,024 characters",
            ));
        }
        if self.select.iter().any(|name| name.contains('\0')) {
            return Err(bad_field(
                "select",
                "has a name with a character that no name has",
            ));
        }
        if self
            .sample
            .is_some_and(|percent| !(percent > 0.0 && percent < 100.0))
        {
            return Err(bad_field(
                "sample",
                "must be a percentage above 0 and below 100",
            ));
        }
        let selection = Selection {
            datasets: self.select.clone(),
            full: self.full,
        };
        Ok(Chosen {
            selection: serde_json::to_value(&selection)
                .map_err(|_| internal("a selection does not serialize"))?,
            sampled: self
                .sample
                .map(|percent| serde_json::to_value(Sampled { percent }))
                .transpose()
                .map_err(|_| internal("a sample does not serialize"))?,
        })
    }
}

impl Pipelines {
    /// Makes the caller's copy of a pipeline, or answers the one there is.
    pub(crate) async fn copy(
        self,
        by: By,
        ws: Uuid,
        pipeline: String,
        ask: CopyPipeline,
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, &pipeline).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let mut build = None;
        let made = self
            .copy_in(
                attempt.tx(),
                &by,
                ws,
                &pipeline,
                &ask,
                reservation.as_ref(),
                &mut build,
            )
            .await;
        match by.end(attempt, &COPY, target.object(), made).await {
            Ok(answer) => {
                if let Some(build) = build {
                    tokio::spawn(self.build_copy(by, ws, build));
                }
                Ok(answer.into_response())
            }
            Err(error) => {
                if let Some(build) = build {
                    build.lock.release().await;
                }
                Err(error)
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one request's parts, and what it leaves to do"
    )]
    async fn copy_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        pipeline: &str,
        ask: &CopyPipeline,
        reservation: Option<&idempotency::Reservation>,
        build: &mut Option<Build>,
    ) -> Result<StoredAnswer, ApiError> {
        let source = self
            .readable(tx, &by.caller, ws, pipeline, Which::LiveLocked)
            .await?;
        // The copy is the caller's, and an owner reads the files: so only who may read those of the source copies it.
        if !self.may(&by.caller, "write", ws, source.owner).await?
            && !self.holds(&by.caller, "manage", ws).await?
        {
            return Err(denied(
                "Copying this pipeline needs the right to change it: the copy shows its files.",
            ));
        }
        let chosen = ask.chosen()?;
        self.deploys()?;
        self.copying()?;
        let (row, made) = self.own_copy(tx, &by.caller, ws, &source, &chosen).await?;
        let operation = self.operation_of(tx, by, ws, (&row, made), build).await?;
        let source_id = PipelineId::from_uuid(source.id).to_string();
        let operation_id = operation.as_ref().map(|op| op.id.to_string());
        let mut details = vec![("copy_of", source_id.as_str()), ("result", made.text())];
        if let Some(id) = &operation_id {
            details.push(("operation", id));
        }
        by.pipeline(tx, &COPY, (row.id, &row.name), &[], &details)
            .await?;
        let answer = match &operation {
            Some(operation) => StoredAnswer::new(
                StatusCode::ACCEPTED,
                serde_json::to_value(operation)
                    .map_err(|_| internal("an operation does not serialize"))?,
            )
            .location(format!(
                "/api/v1/w/{}/operations/{}",
                WorkspaceId::from_uuid(ws),
                operation.id
            )),
            None => stored(StatusCode::OK, &row.answer()?, ws, false)?,
        };
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }

    /// The operation that builds the copy: the one that runs, or a new one where something is left to build. `None`
    /// for a copy that stands as it is.
    async fn operation_of(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        (row, made): (&Row, Made),
        build: &mut Option<Build>,
    ) -> Result<Option<Operation>, ApiError> {
        let scope = Scope::Workspace(ws);
        // The operation is looked for after the lock: one read before it may have ended since, and would end twice.
        let Some(lock) = self.deploy_lock(row.id).await? else {
            return match open_operation(tx, row.id).await? {
                Some(id) => operation::get(tx, scope, OperationId::from_uuid(id))
                    .await
                    .map(Some),
                None => Ok(None),
            };
        };
        // From here on whoever ends this request gives the lock back.
        *build = Some(Build {
            copy: row.id,
            operation: OperationId::from_uuid(Uuid::nil()),
            lock,
        });
        let open = open_operation(tx, row.id).await?;
        if let Some(id) = open {
            let id = OperationId::from_uuid(id);
            // It may not have started; an operation ends only after it did.
            if operation::get(tx, scope, id).await?.state == operation::OperationState::Pending {
                operation::start(tx, scope, id).await?;
            }
            let why = json!({ "message": "The server stopped before the copy was built." });
            operation::finish(tx, scope, id, &Outcome::Failed(why)).await?;
        }
        let begin = match made {
            Made::New | Made::Back => true,
            Made::Kept => open.is_some() || !built(tx, row.id).await? && chose(tx, row.id).await?,
        };
        if !begin {
            if let Some(build) = build.take() {
                build.lock.release().await;
            }
            return Ok(None);
        }
        let target = ResourceRef::of(PipelineId::from_uuid(row.id));
        let who = by.caller.principal_id;
        let made = operation::create(tx, by.caller.org_id, scope, KIND, target, who).await?;
        // A copy of the changes has none yet: its source's version is the one that runs.
        if !chose(tx, row.id).await? {
            operation::start(tx, scope, made.id).await?;
            let done = Outcome::Succeeded(Some(target));
            let done = operation::finish(tx, scope, made.id, &done).await?;
            if let Some(build) = build.take() {
                build.lock.release().await;
            }
            return Ok(Some(done));
        }
        if let Some(build) = build {
            build.operation = made.id;
        }
        Ok(Some(made))
    }

    /// Deploys a copy and ends its operation. Where the store cannot be reached the operation stays open, and the next
    /// call for the copy ends it.
    async fn build_copy(self, by: By, ws: Uuid, build: Build) {
        let org = by.caller.org_id;
        let scope = Scope::Workspace(ws);
        let id = PipelineId::from_uuid(build.copy);
        let begun = async {
            let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
            operation::start(&mut tx, scope, build.operation).await?;
            tx.commit().await.map_err(store_error)
        }
        .await;
        if begun.is_err() {
            build.lock.release().await;
            return;
        }
        let ask = DeployPipeline::default();
        // The lock is kept until the operation has ended: a call that finds it free would start the build again.
        let mut held = Some(build.lock);
        let made = self
            .change(by, ws, &id.to_string(), Some(ask), None, &mut held)
            .await;
        let outcome = match made {
            Ok(_) => Outcome::Succeeded(Some(ResourceRef::of(id))),
            Err(error) => Outcome::Failed(kept(&error)),
        };
        if let Ok(mut tx) = self.store.workspace(org, ws).await
            && operation::finish(&mut tx, scope, build.operation, &outcome)
                .await
                .is_ok()
        {
            // An error leaves the operation open, as above.
            let _ = tx.commit().await;
        }
        if let Some(lock) = held {
            lock.release().await;
        }
    }
}

/// The operation that builds the copy `id` and has not ended.
async fn open_operation(tx: &mut TenantTx, id: Uuid) -> Result<Option<Uuid>, ApiError> {
    sqlx::query_scalar(
        "SELECT id FROM operations WHERE kind = $1 AND target_id = $2 \
         AND state IN ('pending', 'running') ORDER BY created_at DESC LIMIT 1",
    )
    .bind(KIND)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)
}

/// Whether the engine has a version of the pipeline.
async fn built(tx: &mut TenantTx, id: Uuid) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pipeline_versions WHERE pipeline_id = $1 AND state = 'live')",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)
}

/// Whether datasets were chosen for the copy when it was made.
async fn chose(tx: &mut TenantTx, id: Uuid) -> Result<bool, ApiError> {
    let kept: sqlx::types::Json<Selection> =
        sqlx::query_scalar("SELECT selection FROM pipelines WHERE id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .map_err(sql_error)?;
    Ok(!kept.0.is_changes())
}
