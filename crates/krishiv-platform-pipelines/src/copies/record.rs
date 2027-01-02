// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The row of a person's copy: made from the version of its source that runs, or brought back when
//! it was deleted a short while ago, and what goes and comes with it.
//!
//! A person has one copy of a pipeline. The copy is looked for under the workspace's lock, so two
//! calls at once make one. Its folder is its own, new one: never that of its source or of another
//! copy.

use krishiv_platform_api::Caller;
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Value, json};
use sqlx::Row as _;
use uuid::Uuid;

use super::names::{Whose, pipeline_name, user_part};
use crate::checks::{internal, name_key, sql_error};
use crate::pipelines::{
    Hashed, Pipelines, Row, by_id, contents, lock, next_number, room_for_one, taken,
};
use crate::project::{Files, LIMIT_EXCEEDED, move_storage, wrong};
use crate::runs::NOT_DEPLOYED;
use crate::seams::CopySchemas;
use crate::settle::DEPLOY_NOT_SENT;
use crate::storage::StorageUri;

/// The class of a copy of a pipeline that is a copy itself.
pub const COPY_OF_COPY: &str = "KRISHIV_PIPELINE_COPY_OF_COPY";
/// The most live copies of a workspace, inside its limit of pipelines.
pub const MAX_COPIES: i64 = 100;

/// What part of its source a copy has, as its caller chose it.
#[derive(Debug, Clone)]
pub(crate) struct Chosen {
    /// The datasets, as the caller gave them.
    pub(crate) selection: Value,
    /// How much of the production rows it reads, `None` for all.
    pub(crate) sampled: Option<Value>,
}

impl Made {
    /// The word for the record.
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::New => "made",
            Self::Back => "restored",
            Self::Kept => "kept",
        }
    }
}

/// What a call for a copy did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Made {
    /// The caller had none.
    New,
    /// The caller's deleted copy came back.
    Back,
    /// The caller has one already, left as it is.
    Kept,
}

impl Pipelines {
    /// The caller's copy of `source`, whose row the transaction has locked. It is made or brought
    /// back when there is none; its schemas are the deploy's to make.
    pub(crate) async fn own_copy(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        source: &Row,
        chosen: &Chosen,
    ) -> Result<(Row, Made), ApiError> {
        if source.copy.is_some() {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "This pipeline is a copy, and a copy cannot be copied.",
            )
            .with_class(COPY_OF_COPY, None)
            .with_hint("Copy the pipeline it was made from."));
        }
        // Rows come before the workspace's lock, as everywhere: `:undelete` holds the row of a deleted copy and waits for
        // that lock. The source's row keeps every other `:copy` of it out, so no copy is made in between.
        let held: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM pipelines \
             WHERE copy_of = $1 AND owner_principal = $2 AND copy_kind = 'per_user' \
             AND (deleted_at IS NULL OR deleted_at > now() - interval '7 days') ORDER BY id FOR UPDATE",
        )
        .bind(source.id)
        .bind(caller.principal_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
        lock(tx, "pipelines.workspace", ws).await?;
        let found: Option<(Uuid, Option<i64>)> = sqlx::query_as(
            "SELECT id, (extract(epoch FROM deleted_at) * 1000000)::bigint FROM pipelines \
             WHERE copy_of = $1 AND owner_principal = $2 AND copy_kind = 'per_user' \
             AND (deleted_at IS NULL OR deleted_at > now() - interval '7 days') \
             ORDER BY deleted_at DESC NULLS FIRST, created_at DESC, id DESC LIMIT 1",
        )
        .bind(source.id)
        .bind(caller.principal_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
        if let Some((id, None)) = found {
            return Ok((by_id(tx, id).await?, Made::Kept));
        }
        // It became the caller's and was deleted since the rows were locked.
        if found.is_some_and(|(id, _)| !held.contains(&id)) {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "Your copy of this pipeline changes right now.",
            )
            .with_retry_after(1));
        }
        let (base, files) = running(tx, source.id).await?;
        room_for_one(tx).await?;
        let made = if let Some((id, Some(deleted_us))) = found {
            self.bring_back(tx, caller, ws, (id, deleted_us), (base, files), chosen)
                .await?;
            (id, Made::Back)
        } else {
            let id = self
                .new_copy(tx, caller, ws, source, (base, files), chosen)
                .await?;
            (id, Made::New)
        };
        Ok((by_id(tx, made.0).await?, made.1))
    }

    async fn new_copy(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        source: &Row,
        (base, mut files): (Uuid, Files),
        chosen: &Chosen,
    ) -> Result<Uuid, ApiError> {
        room_for_copy(tx).await?;
        let id = Uuid::now_v7();
        let folder = self
            .storage
            .managed(caller.org_id, ws)?
            .ok_or_else(|| {
                wrong(
                    "storage",
                    "of a copy is a folder of this installation, which has no storage of its own for pipelines",
                )
            })?
            .child(&id.to_string())
            .map_err(|_| internal("the folder of a pipeline is not a storage address"))?;
        move_storage(&mut files, &folder)?;
        let files = Hashed::of(files).await?;
        let person: String = sqlx::query_scalar("SELECT name FROM principals WHERE id = $1")
            .bind(caller.principal_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(sql_error)?;
        let whose = Whose::User(user_part(&person, caller.principal_id));
        let name = pipeline_name(&source.name, &whose);
        let version = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, description, owner_principal, \
                                    storage_uri, current_version_id, created_by, copy_of, copy_kind, \
                                    base_version, selection, sampled, copy_label, copied_at, last_update_at, expires_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $7, $10, 'per_user', $11, $12, $13, $14, \
                     now(), now(), now() + interval '14 days')",
        )
        .bind(caller.org_id)
        .bind(ws)
        .bind(id)
        .bind(&name)
        .bind(name_key(&name)?)
        .bind(&source.description)
        .bind(caller.principal_id)
        .bind(folder.as_str())
        .bind(version)
        .bind(source.id)
        .bind(base)
        .bind(&chosen.selection)
        .bind(&chosen.sampled)
        .bind(whose.label())
        .execute(&mut **tx)
        .await
        .map_err(|e| taken(e, &name))?;
        // The folder is named after the new id, so nobody else can have it; a refusal names nothing.
        self.claim(tx, caller, ws, id, &folder, false).await?;
        self.save(tx, caller, ws, (id, version, 1), &files).await?;
        Ok(id)
    }

    /// Brings a deleted copy back with its id, folder and schemas, on the version that runs now.
    /// What it builds stays as it was where the call chooses nothing. One that was paused or has triggers is paused,
    /// also a stopped one, whose triggers would fire: a deploy starts nothing by itself.
    async fn bring_back(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        (id, deleted_us): (Uuid, i64),
        (base, mut files): (Uuid, Files),
        chosen: &Chosen,
    ) -> Result<(), ApiError> {
        let row = by_id(tx, id).await?;
        self.copy_returns(tx, &row, deleted_us).await?;
        let folder = StorageUri::parse(&row.storage)
            .map_err(|_| internal("the folder of a pipeline is not a storage address"))?;
        move_storage(&mut files, &folder)?;
        let files = Hashed::of(files).await?;
        let version = Uuid::now_v7();
        let number = next_number(tx, id).await?;
        // What it had deployed is not what it has now: it runs again once the version made here is deployed. A deploy
        // that never ended failed, or the next one that fails would open it again.
        sqlx::query(
            "UPDATE pipeline_versions SET deploy_ended_at = coalesce(deploy_ended_at, now()), \
             state = CASE WHEN deploy_step = 5 THEN 'superseded' ELSE 'failed' END, \
             step_error = CASE WHEN deploy_step = 5 THEN step_error ELSE $2 END \
             WHERE pipeline_id = $1 AND (state IN ('pending', 'live', 'diverged') \
             OR (state = 'superseded' AND deploy_step IN (3, 4)))",
        )
        .bind(id)
        .bind(json!({
            "class": DEPLOY_NOT_SENT,
            "message": "The copy was deleted before this deploy ended.",
        }))
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        self.save(tx, caller, ws, (id, version, number), &files)
            .await?;
        sqlx::query(
            "UPDATE pipelines SET deleted_at = NULL, deleted_by = NULL, version = version + 1, updated_at = now(), \
             engine_state = CASE WHEN engine_state = 'paused' \
             OR EXISTS (SELECT 1 FROM pipeline_triggers t WHERE t.pipeline_id = pipelines.id) THEN 'paused' \
             WHEN engine_state = 'stopped' THEN 'stopped' END, \
             current_version_id = $2, base_version = $3, \
             sampled = CASE WHEN $4 = '{}'::jsonb AND $5::jsonb IS NULL THEN sampled ELSE $5 END, \
             selection = CASE WHEN $4 = '{}'::jsonb THEN selection ELSE $4 END WHERE id = $1",
        )
        .bind(id)
        .bind(version)
        .bind(base)
        .bind(&chosen.selection)
        .bind(&chosen.sampled)
        .execute(&mut **tx)
        .await
        .map_err(|e| taken(e, &row.name))?;
        Ok(())
    }

    /// What a copy needs to come back from the trash, under the workspace's lock and before its row
    /// is live again: its schemas, which stay there for 7 days, room, and no other copy of the same
    /// person. Its time starts anew.
    pub(crate) async fn copy_returns(
        &self,
        tx: &mut TenantTx,
        row: &Row,
        deleted_us: i64,
    ) -> Result<(), ApiError> {
        let kept: bool = sqlx::query_scalar(
            "SELECT deleted_at > now() - interval '7 days' FROM pipelines WHERE id = $1",
        )
        .bind(row.id)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
        if !kept {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "This copy was deleted more than 7 days ago, and its schemas are gone.",
            )
            .with_hint("Make a new copy of the pipeline."));
        }
        let other: Option<String> = sqlx::query_scalar(
            "SELECT o.name FROM pipelines c JOIN pipelines o ON o.copy_of = c.copy_of \
             AND o.copy_kind = c.copy_kind AND o.id <> c.id AND o.deleted_at IS NULL \
             AND (o.pr_ref = c.pr_ref OR (c.pr_ref IS NULL AND o.owner_principal = c.owner_principal)) \
             WHERE c.id = $1 LIMIT 1",
        )
        .bind(row.id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
        if let Some(other) = other {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                format!("There is a newer copy of the same pipeline, \"{other}\"."),
            )
            .with_hint("Delete the newer copy first."));
        }
        room_for_copy(tx).await?;
        self.schemas_of_copies()?
            .restore(tx, row.id, deleted_us)
            .await?;
        sqlx::query(
            "UPDATE pipelines SET copied_at = now(), last_update_at = now(), \
             expires_at = now() + CASE copy_kind WHEN 'per_user' THEN interval '14 days' ELSE interval '30 days' END \
             WHERE id = $1",
        )
        .bind(row.id)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        Ok(())
    }

    /// Puts the schemas of a copy in the trash, in the transaction that deletes it. Their names, for
    /// the record.
    pub(crate) async fn drop_schemas(
        &self,
        tx: &mut TenantTx,
        copy: Uuid,
        by: Uuid,
    ) -> Result<String, ApiError> {
        let names = self.schemas_of_copies()?.drop(tx, copy, by).await?;
        Ok(names.join(", "))
    }

    fn schemas_of_copies(&self) -> Result<&dyn CopySchemas, ApiError> {
        self.copy_schemas
            .as_deref()
            .ok_or_else(|| internal("the schemas of a copy cannot be reached: no catalog is given"))
    }
}

/// The version of a pipeline that runs, with its files.
async fn running(tx: &mut TenantTx, pipeline: Uuid) -> Result<(Uuid, Files), ApiError> {
    let row = sqlx::query(
        "SELECT id, files FROM pipeline_versions WHERE pipeline_id = $1 AND state = 'live' \
         ORDER BY number DESC LIMIT 1",
    )
    .bind(pipeline)
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?
    .ok_or_else(|| {
        ApiError::new(
            ErrorCode::NotReady,
            "This pipeline has never been deployed.",
        )
        .with_class(NOT_DEPLOYED, None)
        .with_hint("Deploy it first: a copy starts from the version that runs.")
    })?;
    let list: Value = row.try_get("files").map_err(sql_error)?;
    let files = contents(tx, list)
        .await?
        .into_iter()
        .map(|file| (file.path, file.content))
        .collect();
    Ok((row.try_get("id").map_err(sql_error)?, files))
}

/// Refuses one more copy when the workspace has as many as it may.
async fn room_for_copy(tx: &mut TenantTx) -> Result<(), ApiError> {
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pipelines WHERE copy_of IS NOT NULL AND deleted_at IS NULL",
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)?;
    if live < MAX_COPIES {
        return Ok(());
    }
    Err(ApiError::new(
        ErrorCode::QuotaExceeded,
        format!("A workspace has at most {MAX_COPIES} copies of pipelines."),
    )
    .with_class(LIMIT_EXCEEDED, None)
    .with_hint("Delete a copy you no longer need."))
}
