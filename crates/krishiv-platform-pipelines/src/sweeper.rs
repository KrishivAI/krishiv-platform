// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sweep of deploys: it finishes what a stopped process left and finds versions that the engine lost or replaced.
//! It never deploys.

use krishiv_platform_api::audited::{Changed, record_for};
use krishiv_platform_api::store_error;
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::restore;
use krishiv_platform_types::{ApiError, PipelineId, PlatformId as _};
use uuid::Uuid;

use crate::checks::sql_error;
use crate::deploy::{Deploys, Details, go_live, subject_of};
use crate::pipelines::{Pipelines, Which, find};
use crate::seams::Subject;
use crate::settle::Standing;

/// The action of the record of a deploy.
const ACTION: &str = "pipeline.deploy";

/// What a sweep did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Swept {
    /// Deploys it finished.
    pub finished: u32,
    /// Pipelines whose version in the engine is not the one deployed here.
    pub diverged: u32,
    /// Pipelines it could not settle, by why; the next sweep tries them again. A stopped compute is one of them.
    pub skipped: Vec<(Uuid, String)>,
}

enum Outcome {
    Settled,
    Finished,
    Diverged,
}

impl Pipelines {
    /// Settles every pipeline with a deploy that has not moved for `idle`, or with a live version.
    ///
    /// One that cannot be settled does not keep the others from it. A deploy that waits for a person is left alone.
    /// While the install is held after a restore it settles nothing: the engine may be the one another install uses.
    ///
    /// # Errors
    /// The database cannot be asked which pipelines there are.
    pub async fn sweep(&self, idle: std::time::Duration) -> Result<Swept, ApiError> {
        let mut swept = Swept::default();
        let Some(deploys) = &self.deploys else {
            return Ok(swept);
        };
        let idle = i64::try_from(idle.as_micros()).unwrap_or(i64::MAX);
        let mut tx = self.store.cross_organization().await.map_err(store_error)?;
        if restore::held(&mut tx).await.map_err(store_error)? {
            tx.rollback().await.map_err(store_error)?;
            return Ok(swept);
        }
        let found: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "SELECT DISTINCT v.org_id, v.workspace_id, v.pipeline_id FROM pipeline_versions v \
             JOIN pipelines p ON p.org_id = v.org_id AND p.workspace_id = v.workspace_id AND p.id = v.pipeline_id \
             WHERE p.deleted_at IS NULL AND (v.state = 'live' OR (v.state = 'pending' AND v.step_error IS NULL \
             AND v.deploy_started_at <= now() - $1 * interval '1 microsecond')) \
             ORDER BY v.org_id, v.workspace_id, v.pipeline_id",
        )
        .bind(idle)
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)?;
        for (org, ws, id) in found {
            match self.sweep_one(deploys, org, ws, id).await {
                Ok(Outcome::Settled) => {}
                Ok(Outcome::Finished) => swept.finished += 1,
                Ok(Outcome::Diverged) => swept.diverged += 1,
                Err(e) => swept.skipped.push((id, e.message().to_owned())),
            }
        }
        Ok(swept)
    }

    async fn sweep_one(
        &self,
        deploys: &Deploys,
        org: Uuid,
        ws: Uuid,
        id: Uuid,
    ) -> Result<Outcome, ApiError> {
        // A deploy that runs holds the lock, and settles by itself.
        let Some(mut lock) = self.deploy_lock(id).await? else {
            return Ok(Outcome::Settled);
        };
        let done = self.sweep_locked(deploys, &mut lock, org, ws, id).await;
        lock.release().await;
        done
    }

    async fn sweep_locked(
        &self,
        deploys: &Deploys,
        lock: &mut krishiv_platform_store::SessionLock,
        org: Uuid,
        ws: Uuid,
        id: Uuid,
    ) -> Result<Outcome, ApiError> {
        let text = PipelineId::from_uuid(id).to_string();
        let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
        let row = find(&mut tx, &text, Which::Live).await?;
        tx.rollback().await.map_err(store_error)?;
        let Some(row) = row else {
            return Ok(Outcome::Settled);
        };
        // Nothing is read or made in the name of an owner who has not agreed. Only that owner goes on with its deploy.
        if row.waits_for_owner() {
            return Ok(Outcome::Settled);
        }
        let subject = subject_of(org, ws, &row);
        let version = match self.settle(deploys, &subject).await?.0 {
            Standing::Clear => return Ok(Outcome::Settled),
            Standing::Diverged => return Ok(Outcome::Diverged),
            Standing::Open(version) if version.step_error.is_some() => {
                return Ok(Outcome::Settled);
            }
            Standing::Open(version) => version,
        };
        // Asked again: a deactivation does not wait for the lock.
        if self.waits_for_owner(&subject).await? {
            return Ok(Outcome::Settled);
        }
        self.bind(deploys, lock, &subject, &version).await?;
        lock.check().await.map_err(store_error)?;
        let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
        // Nobody asks for it now, so it is refused when the owner changed since.
        go_live(&mut tx, &subject, &version, None).await?;
        // The person who deployed it is the one who made it live.
        let by = version.deployed_by.unwrap_or(subject.owner);
        let details = Details::of(&subject, &version, None)?;
        record_for(
            &mut tx,
            by,
            ACTION,
            &Changed {
                table: RecordTable::Workspace,
                object: Object {
                    kind: "pipeline",
                    id: Some(&text),
                    name: Some(&subject.name),
                },
                changes: &[],
                details: &details.pairs(),
                compute_id: None,
            },
        )
        .await?;
        tx.commit().await.map_err(store_error)?;
        Ok(Outcome::Finished)
    }

    /// Whether the pipeline has an owner who has not agreed to it yet.
    async fn waits_for_owner(&self, subject: &Subject) -> Result<bool, ApiError> {
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        let waits = sqlx::query_scalar(
            "SELECT owner_unasked OR engine_state IS NOT DISTINCT FROM 'awaiting_owner' FROM pipelines WHERE id = $1",
        )
        .bind(subject.pipeline_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        Ok(waits)
    }
}
