// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The end of copies: every copy past its end date goes to the trash with its schemas.

use krishiv_platform_api::audited::{Changed, record_for};
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::restore;
use krishiv_platform_types::{ApiError, PipelineId, PlatformId as _};
use uuid::Uuid;

use super::CopyRow;
use crate::checks::sql_error;
use crate::deploy::subject_of;
use crate::pipelines::{Pipelines, Which, find};

/// The audit action of a copy that ended by its date.
const EXPIRE: &str = "pipeline.copy_expire";

/// What one look for ended copies did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ended {
    /// The copies that went to the trash.
    pub ended: Vec<Uuid>,
    /// The copies that could not, with the reason; the next look tries again.
    pub skipped: Vec<(Uuid, String)>,
}

impl Pipelines {
    /// Puts every copy past its end date in the trash, with its schemas. A copy whose deploy runs
    /// waits for the next look, and so does one with a run under way: past its end date it starts no
    /// other, and one that has not started is cancelled. Nothing ends while a restore holds the installation.
    ///
    /// # Errors
    /// When the store cannot be read. A failure of one copy is in the answer instead.
    pub async fn sweep_copies(&self) -> Result<Ended, ApiError> {
        let mut swept = Ended::default();
        let mut tx = self.store.cross_organization().await.map_err(store_error)?;
        if restore::held(&mut tx).await.map_err(store_error)? {
            tx.rollback().await.map_err(store_error)?;
            return Ok(swept);
        }
        let due: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            // Those that wait for a run come last, or a hundred of them would keep all others from their turn.
            "SELECT p.org_id, p.workspace_id, p.id FROM pipelines p \
             WHERE p.copy_of IS NOT NULL AND p.deleted_at IS NULL AND p.expires_at <= now() \
             ORDER BY EXISTS (SELECT 1 FROM updates u WHERE u.org_id = p.org_id \
             AND u.workspace_id = p.workspace_id AND u.pipeline_id = p.id AND u.ended_at IS NULL), \
             p.expires_at, p.id LIMIT 100",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(sql_error)?;
        tx.commit().await.map_err(store_error)?;
        for (org, ws, id) in due {
            match self.end_copy(org, ws, id).await {
                Ok(true) => swept.ended.push(id),
                Ok(false) => {}
                Err(e) => swept.skipped.push((id, e.message().to_owned())),
            }
        }
        Ok(swept)
    }

    /// Ends one copy, unless a deploy or a run of it is open.
    async fn end_copy(&self, org: Uuid, ws: Uuid, id: Uuid) -> Result<bool, ApiError> {
        let Some(lock) = self.deploy_lock(id).await? else {
            return Ok(false);
        };
        let done = self.end_locked(org, ws, id).await;
        lock.release().await;
        done
    }

    async fn end_locked(&self, org: Uuid, ws: Uuid, id: Uuid) -> Result<bool, ApiError> {
        let mut tx = self.store.workspace(org, ws).await.map_err(store_error)?;
        let text = PipelineId::from_uuid(id).to_string();
        let Some(row) = find(&mut tx, &text, Which::LiveLocked).await? else {
            return Ok(false);
        };
        // The end date may have moved since the look, and another replica may have been first.
        if !row.copy.as_ref().is_some_and(CopyRow::is_over) {
            return Ok(false);
        }
        // A run that waits for a compute or for its turn would keep the copy for as long as that takes.
        let owner = Caller {
            org_id: org,
            principal_id: row.owner,
        };
        let cancelled = self
            .cancel_unstarted(&mut tx, &owner, &subject_of(org, ws, &row))
            .await?;
        // A run starts under the pipeline's row, which is held here.
        let runs: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM updates WHERE pipeline_id = $1 AND ended_at IS NULL)",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(sql_error)?;
        if runs {
            if cancelled.is_some() {
                tx.commit().await.map_err(store_error)?;
            }
            return Ok(false);
        }
        let due = sqlx::query(
            "UPDATE pipelines SET deleted_at = now(), deleted_by = owner_principal, \
             version = version + 1, updated_at = now() \
             WHERE id = $1 AND copy_of IS NOT NULL AND deleted_at IS NULL AND expires_at <= now()",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(sql_error)?
        .rows_affected();
        if due == 0 {
            return Ok(false);
        }
        let schemas = self.drop_schemas(&mut tx, id, row.owner).await?;
        record_for(
            &mut tx,
            row.owner,
            EXPIRE,
            &Changed {
                table: RecordTable::Workspace,
                object: Object {
                    kind: "pipeline",
                    id: Some(&text),
                    name: Some(&row.name),
                },
                changes: &[],
                details: &[("schemas", schemas.as_str())],
                compute_id: None,
            },
        )
        .await?;
        tx.commit().await.map_err(store_error)?;
        Ok(true)
    }
}
