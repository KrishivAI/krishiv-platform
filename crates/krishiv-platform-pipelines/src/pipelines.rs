// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The pipelines of a workspace: create, read, change, delete and undelete, and the versions of their files.
//!
//! Every save of files makes a version that never changes. Its files are kept once per workspace by their SHA-256, so a
//! version costs only what changed. The folder a pipeline names as its `storage` is its identity: no other pipeline of
//! the organization may have it, lie in it or hold it, and a deleted pipeline keeps it.
//!
//! Locks are taken in one order: the pipeline's row, the workspace's (name count and stored bytes), the organization's
//! (folders).

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fmt::Write as _;
use std::sync::Arc;

use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::audited::Attempt;
use krishiv_platform_api::idempotency::{self, StoredAnswer};
use krishiv_platform_api::page::{decode, encode, filters_of};
use krishiv_platform_api::{Caller, HttpError, IfMatch, store_error, time_text};
use krishiv_platform_store::records::audit::{Change, Object};
use krishiv_platform_store::{SessionLock, Store, TenantTx};
use krishiv_platform_types::{
    ApiError, ErrorCode, Page, PageSize, PageToken, PipelineId, PipelineVersionId, PlatformId as _,
    WorkspaceId,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::api::{CreatePipeline, PatchPipeline, Pipeline, PipelineFile, PipelineVersion};
use crate::checks::{
    NOT_FOUND, after_of, bad_field, internal, name_key, not_found, object_body, path_key,
    principal, principal_uuid, sql_error,
};
use crate::copies::graph::Copying;
use crate::copies::{CopyRow, touch};
use crate::deploy::Deploys;
use crate::project::{
    Files, LIMIT_EXCEEDED, checked_files, checked_project, starter, with_storage, wrong,
};
use crate::record::By;
use crate::routes::{CREATE, DELETE, PATCH, UNDELETE};
use crate::runs::{RUN_ACTIVE, Working};
use crate::seams::{Calendar, Checker, CopySchemas, Storage};
use crate::storage::StorageUri;

/// The class of a name that another pipeline of the workspace has.
pub const NAME_TAKEN: &str = "KRISHIV_PIPELINE_NAME_TAKEN";
/// The class of a `storage` that belongs to another pipeline.
pub const STORAGE_CLAIMED: &str = "KRISHIV_PIPELINE_STORAGE_CLAIMED";
/// The class of a change to a pipeline that a deployed project manages.
pub const MANAGED_BY_PROJECT: &str = "KRISHIV_PIPELINE_MANAGED_BY_PROJECT";

/// The most pipelines of a workspace, without the deleted ones.
pub const MAX_PIPELINES: i64 = 500;
/// The most bytes of files that a workspace's versions hold together. Those of a deleted pipeline count too, since it
/// can come back with them: only the purge of the workspace frees them.
pub const MAX_STORED_BYTES: i64 = 512 * 1024 * 1024;
const MAX_DESCRIPTION: usize = 1_024;

pub(crate) const ROW_SELECT: &str = "SELECT p.id, p.name, p.description, p.managed_by, p.mode, p.storage_uri, p.owner_principal, \
     o.kind AS owner_kind, o.name AS owner_name, p.current_version_id, v.number, p.version, \
     p.engine_state, \
     (extract(epoch FROM p.created_at) * 1000000)::bigint AS created_us, \
     (extract(epoch FROM p.updated_at) * 1000000)::bigint AS updated_us, \
     (extract(epoch FROM p.deleted_at) * 1000000)::bigint AS deleted_us, \
     p.copy_of, p.copy_kind, p.pr_ref, p.base_version, p.sampled, \
     (extract(epoch FROM p.last_update_at) * 1000000)::bigint AS last_update_us, \
     (extract(epoch FROM p.expires_at) * 1000000)::bigint AS expires_us \
     FROM pipelines p \
     JOIN pipeline_versions v ON v.org_id = p.org_id AND v.workspace_id = p.workspace_id AND v.id = p.current_version_id \
     LEFT JOIN principals o ON o.org_id = p.org_id AND o.id = p.owner_principal";

pub(crate) const VERSION_SELECT: &str = "SELECT v.id, v.number, v.state, v.source, v.files, v.created_by, c.kind, c.name, \
     v.engine_version::bigint AS engine_version, \
     (extract(epoch FROM v.created_at) * 1000000)::bigint AS created_us \
     FROM pipeline_versions v LEFT JOIN principals c ON c.org_id = v.org_id AND c.id = v.created_by \
     WHERE v.pipeline_id = $1";

/// The longest text a list searches for, in characters.
const LONGEST_SEARCH: usize = 320;

/// The text to search names for, trimmed.
fn searched(q: &str) -> Result<&str, ApiError> {
    let q = q.trim();
    if q.is_empty() || q.contains('\0') || q.chars().count() > LONGEST_SEARCH {
        return Err(bad_field("q", "has 1 to 320 characters, and no NUL"));
    }
    Ok(q)
}

/// The list's query.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
    owner: Option<String>,
    q: Option<String>,
    #[serde(default)]
    deleted: bool,
}

/// The query of a list without filters.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageQuery {
    pub(crate) page_size: Option<u32>,
    pub(crate) page_token: Option<PageToken>,
}

/// One pipeline as the database has it.
pub(crate) struct Row {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) managed_by: String,
    pub(crate) mode: String,
    pub(crate) storage: String,
    pub(crate) owner: Uuid,
    pub(crate) owner_kind: Option<String>,
    pub(crate) owner_name: Option<String>,
    pub(crate) current: Uuid,
    pub(crate) number: i32,
    pub(crate) version: i64,
    /// `active`, `paused`, `stopped` or `awaiting_owner`; none before the first deploy.
    pub(crate) engine_state: Option<String>,
    pub(crate) created_us: i64,
    pub(crate) updated_us: i64,
    pub(crate) deleted_us: Option<i64>,
    pub(crate) copy: Option<CopyRow>,
}

impl Row {
    pub(crate) fn of(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            description: row.try_get("description")?,
            managed_by: row.try_get("managed_by")?,
            mode: row.try_get("mode")?,
            storage: row.try_get("storage_uri")?,
            owner: row.try_get("owner_principal")?,
            owner_kind: row.try_get("owner_kind")?,
            owner_name: row.try_get("owner_name")?,
            current: row.try_get("current_version_id")?,
            number: row.try_get("number")?,
            version: row.try_get("version")?,
            engine_state: row.try_get("engine_state")?,
            created_us: row.try_get("created_us")?,
            updated_us: row.try_get("updated_us")?,
            deleted_us: row.try_get("deleted_us")?,
            copy: CopyRow::of(row)?,
        })
    }

    pub(crate) fn answer(self) -> Result<Pipeline, ApiError> {
        let owner = principal(self.owner, self.owner_kind.as_deref(), self.owner_name);
        Ok(Pipeline {
            id: PipelineId::from_uuid(self.id).to_string(),
            name: self.name,
            description: self.description,
            storage: self.storage,
            managed_by: self.managed_by,
            mode: self.mode,
            current_version: number_of(self.number)?,
            state: self.engine_state,
            run_as: owner.clone(),
            owner,
            created_at: time_text(self.created_us)?,
            updated_at: time_text(self.updated_us)?,
            deleted_at: self.deleted_us.map(time_text).transpose()?,
            copy: self.copy.map(CopyRow::answer).transpose()?,
            version: record_version(self.version)?,
        })
    }
}

/// One file in a version's list of files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    path: String,
    /// The SHA-256 of its bytes in lower-case hexadecimal.
    hash: String,
    size: u64,
}

/// Which pipeline a call names, for the record of a call that fails.
pub(crate) struct Target(Option<(String, String)>);

impl Target {
    pub(crate) async fn read(tx: &mut TenantTx, text: &str) -> Result<Self, ApiError> {
        let row = sqlx::query(
            "SELECT id, name FROM pipelines \
             WHERE CASE WHEN $1::uuid IS NULL THEN name_key = $2 AND deleted_at IS NULL ELSE id = $1 END",
        )
        .bind(id_of(text))
        .bind(path_key(text))
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
        row.map(|row| {
            let id: Uuid = row.try_get("id")?;
            Ok((PipelineId::from_uuid(id).to_string(), row.try_get("name")?))
        })
        .transpose()
        .map(Self)
        .map_err(sql_error)
    }

    pub(crate) fn object(&self) -> Object<'_> {
        Object {
            kind: "pipeline",
            id: self.0.as_ref().map(|(id, _)| id.as_str()),
            name: self.0.as_ref().map(|(_, name)| name.as_str()),
        }
    }
}

/// The pipelines of every workspace.
#[derive(Clone)]
pub struct Pipelines {
    pub(crate) store: Store,
    holds: Arc<dyn HoldsCheck>,
    pub(crate) storage: Arc<dyn Storage>,
    most_stored: i64,
    /// Absent where no engine can be asked: a deploy is then refused.
    pub(crate) deploys: Option<Deploys>,
    /// Absent where no catalog can be asked: a copy can then not be deleted or brought back.
    pub(crate) copy_schemas: Option<Arc<dyn CopySchemas>>,
    /// Absent where no graph can be rewritten: no copy is then made or deployed.
    pub(crate) copying: Option<Copying>,
    /// Absent where no engine can run anything: a run is then refused.
    pub(crate) runs: Option<Working>,
    /// Absent where nothing reads a schedule: one is then refused.
    pub(crate) calendar: Option<Arc<dyn Calendar>>,
    /// Absent where checks cannot be measured: each is then stored as not measured.
    pub(crate) checker: Option<Arc<dyn Checker>>,
    pub(crate) events: Option<crate::feed::Events>,
}

impl fmt::Debug for Pipelines {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pipelines").finish_non_exhaustive()
    }
}

impl Pipelines {
    /// The pipelines in `store`, whose rights `holds` decides and whose folders `storage` gives.
    #[must_use]
    pub fn new(store: Store, holds: Arc<dyn HoldsCheck>, storage: Arc<dyn Storage>) -> Self {
        Self {
            store,
            holds,
            storage,
            most_stored: MAX_STORED_BYTES,
            deploys: None,
            copy_schemas: None,
            copying: None,
            runs: None,
            calendar: None,
            checker: None,
            events: None,
        }
    }

    /// The same, with the checks of runs measured by `checker`.
    #[must_use]
    pub fn with_checker(mut self, checker: Arc<dyn Checker>) -> Self {
        self.checker = Some(checker);
        self
    }

    /// The same with `schemas` to drop and bring back the schemas of copies.
    #[must_use]
    pub fn with_copies(mut self, schemas: Arc<dyn CopySchemas>) -> Self {
        self.copy_schemas = Some(schemas);
        self
    }

    /// The same with at most `bytes` of files in a workspace, in place of [`MAX_STORED_BYTES`].
    #[must_use]
    pub fn with_most_stored(mut self, bytes: i64) -> Self {
        self.most_stored = bytes;
        self
    }

    pub(crate) async fn holds(
        &self,
        caller: &Caller,
        verb: &'static str,
        ws: Uuid,
    ) -> Result<bool, ApiError> {
        let params = [("ws".to_owned(), WorkspaceId::from_uuid(ws).to_string())];
        self.holds.holds(caller, verb, "pipeline", &params).await
    }

    /// Whether `caller` may `verb` a pipeline of `owner`: its owner may, anyone else as [`Self::holds`].
    pub(crate) async fn may(
        &self,
        caller: &Caller,
        verb: &'static str,
        ws: Uuid,
        owner: Uuid,
    ) -> Result<bool, ApiError> {
        Ok(owner == caller.principal_id || self.holds(caller, verb, ws).await?)
    }

    /// The pipeline `text` names, where `caller` may read it; any other is not found.
    pub(crate) async fn readable(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        text: &str,
        which: Which,
    ) -> Result<Row, ApiError> {
        let Some(row) = find(tx, text, which).await? else {
            return Err(not_found(text));
        };
        if self.may(caller, "read", ws, row.owner).await? {
            Ok(row)
        } else {
            Err(not_found(text))
        }
    }

    pub(crate) async fn create(
        &self,
        by: By,
        ws: Uuid,
        body: &[u8],
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let body: CreatePipeline = object_body(body, "a pipeline")?;
        let key = name_key(&body.name)?;
        check_description(&body.description)?;
        let (files, named) = checked(body.files).await?;
        // Before the transaction: this takes a connection of its own, and `claim` runs under the organization's lock.
        // Only a folder the project file names can be another pipeline's.
        let reads_all = named.is_some() && self.holds(&by.caller, "read", ws).await?;
        let tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let new = New {
            name: &body.name,
            key: &key,
            description: &body.description,
            files,
            named,
            reads_all,
        };
        let made = self
            .create_in(attempt.tx(), &by, ws, new, reservation.as_ref())
            .await;
        let object = Object {
            kind: "pipeline",
            id: None,
            name: Some(&body.name),
        };
        let answer = by.end(attempt, &CREATE, object, made).await?;
        Ok(answer.into_response())
    }

    async fn create_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        new: New<'_>,
        reservation: Option<&idempotency::Reservation>,
    ) -> Result<StoredAnswer, ApiError> {
        let caller = &by.caller;
        lock(tx, "pipelines.workspace", ws).await?;
        room_for_one(tx).await?;
        let id = Uuid::now_v7();
        let (files, storage) = self
            .placed(tx, caller, ws, id, new.files, new.named, new.name)
            .await?;
        // Before the organization's lock on folders, which `claim` takes.
        let files = Hashed::of(files).await?;
        let version = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, description, owner_principal, \
                                    storage_uri, current_version_id, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $7)",
        )
        .bind(caller.org_id)
        .bind(ws)
        .bind(id)
        .bind(new.name)
        .bind(new.key)
        .bind(new.description)
        .bind(caller.principal_id)
        .bind(storage.as_str())
        .bind(version)
        .execute(&mut **tx)
        .await
        .map_err(|e| taken(e, new.name))?;
        self.claim(tx, caller, ws, id, &storage, new.reads_all)
            .await?;
        self.save(tx, caller, ws, (id, version, 1), &files).await?;
        let row = by_id(tx, id).await?;
        by.pipeline(tx, &CREATE, (id, new.name), &[], &[("files_version", "1")])
            .await?;
        let answer = stored(StatusCode::CREATED, &row.answer()?, ws, true)?;
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }

    /// The files and the folder of a new pipeline: the folder its project file names, where the caller may keep one
    /// there, or that of its id in the workspace's own storage.
    #[expect(clippy::too_many_arguments, reason = "one caller, right above")]
    async fn placed(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        id: Uuid,
        files: Option<Files>,
        named: Option<StorageUri>,
        name: &str,
    ) -> Result<(Files, StorageUri), ApiError> {
        let files = match (files, named) {
            (Some(files), Some(folder)) => {
                if !self.storage.may_keep(tx, caller, ws, &folder).await? {
                    return Err(ApiError::new(
                        ErrorCode::PermissionDenied,
                        "A pipeline's `storage` needs WRITE FILES on an external location that holds the folder.",
                    )
                    .with_hint("Leave `storage` out of the project file to use the workspace's own folder."));
                }
                return Ok((files, folder));
            }
            (files, _) => files,
        };
        let Some(root) = self.storage.managed(caller.org_id, ws)? else {
            return Err(wrong(
                "storage",
                "is needed: this installation has no storage of its own for pipelines",
            ));
        };
        let folder = root
            .child(&id.to_string())
            .map_err(|_| internal("the folder of a pipeline is not a storage address"))?;
        let files = match files {
            Some(files) => kept_at(files, folder.clone()).await?,
            None => starter(name, &folder),
        };
        Ok((files, folder))
    }

    /// Makes `folder` the pipeline's, unless it is, holds or lies in the folder of another of the organization. The
    /// refusal names that pipeline to its owner and, with `reads_all`, to a caller who may read every pipeline of the
    /// workspace.
    pub(crate) async fn claim(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        id: Uuid,
        folder: &StorageUri,
        reads_all: bool,
    ) -> Result<(), ApiError> {
        lock(tx, "pipelines.storage", caller.org_id).await?;
        // The claims are the organization's; `pipelines` shows only the rows of this workspace.
        let other = sqlx::query(
            "SELECT p.name, p.owner_principal, p.deleted_at IS NOT NULL AS deleted \
             FROM pipeline_storage_claims c \
             LEFT JOIN pipelines p ON p.org_id = c.org_id AND p.workspace_id = c.pipeline_workspace_id AND p.id = c.pipeline_id \
             WHERE c.storage_uri = ANY($1) OR starts_with(c.storage_uri, $2 || '/') \
             ORDER BY c.storage_uri LIMIT 1",
        )
        .bind(folder.and_parents())
        .bind(folder.as_str())
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
        if let Some(other) = other {
            let name: Option<String> = other.try_get("name").map_err(sql_error)?;
            let owner: Option<Uuid> = other.try_get("owner_principal").map_err(sql_error)?;
            let deleted: bool = other.try_get("deleted").map_err(sql_error)?;
            let known = match (name, owner) {
                (Some(name), Some(owner)) if reads_all || owner == caller.principal_id => {
                    Some(name)
                }
                _ => None,
            };
            return Err(claimed(known.as_deref(), deleted));
        }
        sqlx::query(
            "INSERT INTO pipeline_storage_claims (org_id, storage_uri, pipeline_workspace_id, pipeline_id) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(caller.org_id)
        .bind(folder.as_str())
        .bind(ws)
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        Ok(())
    }

    /// Saves `files` as the version `number` of `pipeline`, under the workspace's lock.
    pub(crate) async fn save(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        ws: Uuid,
        (pipeline, version, number): (Uuid, Uuid, i32),
        files: &Hashed,
    ) -> Result<(), ApiError> {
        // Each content once, in the order of the hashes.
        let by_hash: BTreeMap<&str, &[u8]> = files
            .kept
            .iter()
            .map(|file| file.hash.as_str())
            .zip(files.files.values().map(String::as_bytes))
            .collect();
        let (hashes, bytes): (Vec<&str>, Vec<&[u8]>) = by_hash.into_iter().unzip();
        let added = sqlx::query(
            "INSERT INTO pipeline_files (org_id, workspace_id, hash, bytes, size) \
             SELECT $1, $2, decode(f.hash, 'hex'), f.bytes, octet_length(f.bytes) \
             FROM unnest($3::text[], $4::bytea[]) AS f(hash, bytes) \
             ON CONFLICT DO NOTHING",
        )
        .bind(caller.org_id)
        .bind(ws)
        .bind(hashes)
        .bind(bytes)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?
        .rows_affected();
        if added > 0 {
            let stored: i64 =
                sqlx::query_scalar("SELECT coalesce(sum(size), 0)::bigint FROM pipeline_files")
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(sql_error)?;
            if stored > self.most_stored {
                return Err(ApiError::new(
                    ErrorCode::QuotaExceeded,
                    "The pipeline files of this workspace are at their limit.",
                )
                .with_class(LIMIT_EXCEEDED, None)
                .with_hint("Save smaller files: every version keeps its own."));
            }
        }
        let list = serde_json::to_value(&files.kept)
            .map_err(|_| internal("a list of files does not serialize"))?;
        sqlx::query(
            "INSERT INTO pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6, 'api', $7)",
        )
        .bind(caller.org_id)
        .bind(ws)
        .bind(version)
        .bind(pipeline)
        .bind(number)
        .bind(list)
        .bind(caller.principal_id)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        Ok(())
    }

    /// The pipeline, as its `GET` route answers it to this caller.
    ///
    /// # Errors
    ///
    /// `not_found` for a pipeline that is not there or that the caller may not read.
    pub async fn read_one(
        &self,
        caller: &Caller,
        ws: Uuid,
        pipeline: &str,
    ) -> Result<Pipeline, ApiError> {
        self.get(caller, ws, pipeline).await
    }

    /// One page of the pipelines this caller may read, as the list route answers it.
    ///
    /// # Errors
    ///
    /// A page size or page token that is not valid, and a failure of the store.
    pub async fn read_page(
        &self,
        caller: &Caller,
        ws: Uuid,
        page_size: Option<u32>,
        page_token: Option<PageToken>,
    ) -> Result<Page<Pipeline>, ApiError> {
        let query = ListQuery {
            page_size,
            page_token,
            ..ListQuery::default()
        };
        self.list(caller, ws, &query, None).await
    }

    pub(crate) async fn get(
        &self,
        caller: &Caller,
        ws: Uuid,
        pipeline: &str,
    ) -> Result<Pipeline, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let row = self
            .readable(&mut tx, caller, ws, pipeline, Which::Live)
            .await?;
        tx.rollback().await.map_err(store_error)?;
        row.answer()
    }

    pub(crate) async fn list(
        &self,
        caller: &Caller,
        ws: Uuid,
        query: &ListQuery,
        raw: Option<&str>,
    ) -> Result<Page<Pipeline>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let owner = match query.owner.as_deref() {
            None => None,
            Some("me") => Some(caller.principal_id),
            Some(text) => Some(
                principal_uuid(text)
                    .ok_or_else(|| bad_field("owner", "is `me` or a `usr_` or `sp_` id"))?,
            ),
        };
        let q = query.q.as_deref().map(searched).transpose()?;
        let filters = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            Some(token) => {
                let key = decode(token, &filters, now)?;
                Some(after_of(&key).ok_or_else(|| bad_field("page_token", "is not valid"))?)
            }
            None => None,
        };
        let only = if self.holds(caller, "read", ws).await? {
            None
        } else {
            Some(caller.principal_id)
        };
        let (after_us, after_id) = after.unzip();
        let state = if query.deleted {
            "IS NOT NULL"
        } else {
            "IS NULL"
        };
        let text = format!(
            "{ROW_SELECT} WHERE p.deleted_at {state} \
             AND ($1::uuid IS NULL OR p.owner_principal = $1) AND ($2::uuid IS NULL OR p.owner_principal = $2) \
             AND ($3::bigint IS NULL OR (p.created_at, p.id) < (to_timestamp($3::bigint / 1000000.0), $4::uuid)) \
             AND ($5::text IS NULL OR strpos(lower(p.name), lower($5)) > 0) \
             ORDER BY p.created_at DESC, p.id DESC LIMIT $6"
        );
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let mut rows = sqlx::query(sqlx::AssertSqlSafe(text))
            .bind(owner)
            .bind(only)
            .bind(after_us)
            .bind(after_id)
            .bind(q)
            .bind(i64::from(size) + 1)
            .fetch_all(&mut *tx)
            .await
            .map_err(sql_error)?
            .iter()
            .map(Row::of)
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        let more = rows.len() > size;
        rows.truncate(size);
        let token = rows.last().filter(|_| more).map(|last| {
            encode(
                vec![json!(last.created_us), json!(last.id.to_string())],
                &filters,
                now,
            )
        });
        let items = rows
            .into_iter()
            .map(Row::answer)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(match token {
            Some(token) => Page::with_next(items, token),
            None => Page::last(items),
        })
    }

    pub(crate) async fn patch(
        &self,
        by: By,
        ws: Uuid,
        pipeline: &str,
        if_match: &IfMatch,
        body: &[u8],
    ) -> Result<Pipeline, ApiError> {
        let body: PatchPipeline = object_body(body, "a change of a pipeline")?;
        let key = body.name.as_deref().map(name_key).transpose()?;
        body.description
            .as_deref()
            .map_or(Ok(()), check_description)?;
        let (files, named) = checked(body.files).await?;
        let new = Changes {
            name: body.name.zip(key),
            description: body.description,
            files,
            named,
        };
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, pipeline).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = self
            .patch_in(attempt.tx(), &by, ws, pipeline, if_match, new)
            .await;
        by.end(attempt, &PATCH, target.object(), made).await
    }

    async fn patch_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        pipeline: &str,
        if_match: &IfMatch,
        new: Changes,
    ) -> Result<Pipeline, ApiError> {
        let caller = &by.caller;
        let row = self
            .readable(tx, caller, ws, pipeline, Which::LiveLocked)
            .await?;
        if !self.may(caller, "write", ws, row.owner).await? {
            return Err(denied("Changing this pipeline needs WRITE on it."));
        }
        if_match
            .check(record_version(row.version)?)
            .map_err(|HttpError(e)| e)?;
        not_by_project(&row)?;
        lock(tx, "pipelines.workspace", ws).await?;
        let new_files = match new.files {
            Some(files) => changed_files(tx, &row, files, new.named).await?,
            None => None,
        };
        let new_name = new.name.filter(|(name, _)| *name != row.name);
        let new_description = new.description.filter(|text| *text != row.description);
        if new_files.is_none() && new_name.is_none() && new_description.is_none() {
            return row.answer();
        }
        let mut current = (row.current, row.number);
        if let Some(files) = &new_files {
            let number = next_number(tx, row.id).await?;
            current = (Uuid::now_v7(), number);
            self.save(tx, caller, ws, (row.id, current.0, number), files)
                .await?;
        }
        let (name, key) = new_name
            .as_ref()
            .map(|(name, key)| (name.as_str(), key.as_str()))
            .unzip();
        sqlx::query(
            "UPDATE pipelines SET name = coalesce($2, name), name_key = coalesce($3, name_key), \
             description = coalesce($4, description), current_version_id = $5, version = version + 1, updated_at = now() \
             WHERE id = $1",
        )
        .bind(row.id)
        .bind(name)
        .bind(key)
        .bind(new_description.as_deref())
        .bind(current.0)
        .execute(&mut **tx)
        .await
        .map_err(|e| taken(e, name.unwrap_or(&row.name)))?;
        touch(tx, row.id).await?;
        let (old_number, new_number) = (row.number.to_string(), current.1.to_string());
        let mut changes = Vec::new();
        let mut change = |field, before, after| {
            changes.push(Change {
                field,
                before: Some(before),
                after: Some(after),
                secret: false,
            });
        };
        if let Some(name) = name {
            change("name", row.name.as_str(), name);
        }
        if let Some(text) = new_description.as_deref() {
            change("description", row.description.as_str(), text);
        }
        if new_files.is_some() {
            change("files_version", old_number.as_str(), new_number.as_str());
        }
        by.pipeline(
            tx,
            &PATCH,
            (row.id, name.unwrap_or(&row.name)),
            &changes,
            &[],
        )
        .await?;
        by_id(tx, row.id).await?.answer()
    }

    pub(crate) async fn delete(
        &self,
        by: By,
        ws: Uuid,
        pipeline: &str,
        if_match: &IfMatch,
    ) -> Result<(), ApiError> {
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, pipeline).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let mut held = None;
        let made = self
            .delete_in(attempt.tx(), &by, ws, pipeline, if_match, &mut held)
            .await;
        let ended = by.end(attempt, &DELETE, target.object(), made).await;
        if let Some(lock) = held {
            lock.release().await;
        }
        ended
    }

    /// The deploy lock is left in `held` until the deletion is committed: a deploy would go live in a deleted pipeline.
    /// It is only tried, so holding the row while asking for it cannot deadlock with a deploy.
    async fn delete_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        pipeline: &str,
        if_match: &IfMatch,
        held: &mut Option<SessionLock>,
    ) -> Result<(), ApiError> {
        let caller = &by.caller;
        let row = self
            .readable(tx, caller, ws, pipeline, Which::LiveLocked)
            .await?;
        if !self.may(caller, "manage", ws, row.owner).await? {
            return Err(denied("Deleting this pipeline needs MANAGE on it."));
        }
        if_match
            .check(record_version(row.version)?)
            .map_err(|HttpError(e)| e)?;
        not_by_project(&row)?;
        *held = Some(self.free_of_deploys(row.id).await?);
        // A run starts under the lock of this row, so none can start before the deletion is committed.
        let runs: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM updates WHERE org_id = $1 AND workspace_id = $2 AND pipeline_id = $3 \
               AND ended_at IS NULL)",
        )
        .bind(caller.org_id)
        .bind(ws)
        .bind(row.id)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
        if runs {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "This pipeline has a run that is not over.",
            )
            .with_class(RUN_ACTIVE, None)
            .with_hint("Stop the run, or wait for its end, then delete the pipeline."));
        }
        sqlx::query(
            "UPDATE pipelines SET deleted_at = now(), deleted_by = $2, version = version + 1, updated_at = now() \
             WHERE id = $1",
        )
        .bind(row.id)
        .bind(caller.principal_id)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
        if row.copy.is_none() {
            return by
                .pipeline(tx, &DELETE, (row.id, &row.name), &[], &[])
                .await;
        }
        let schemas = self.drop_schemas(tx, row.id, caller.principal_id).await?;
        let details = [("schemas", schemas.as_str())];
        by.pipeline(tx, &DELETE, (row.id, &row.name), &[], &details)
            .await
    }

    pub(crate) async fn undelete(
        &self,
        by: By,
        ws: Uuid,
        pipeline: &str,
        reservation: Option<idempotency::Reservation>,
    ) -> Result<Response, ApiError> {
        let mut tx = self
            .store
            .workspace(by.caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let target = Target::read(&mut tx, pipeline).await?;
        let mut attempt = Attempt::begin(tx).await.map_err(|HttpError(e)| e)?;
        let made = self
            .undelete_in(attempt.tx(), &by, ws, pipeline, reservation.as_ref())
            .await;
        let answer = by.end(attempt, &UNDELETE, target.object(), made).await?;
        Ok(answer.into_response())
    }

    /// Brings a deleted pipeline back. There is no `If-Match`: a call for one that is not deleted changes nothing and
    /// answers with it, so a repeat is safe.
    async fn undelete_in(
        &self,
        tx: &mut TenantTx,
        by: &By,
        ws: Uuid,
        pipeline: &str,
        reservation: Option<&idempotency::Reservation>,
    ) -> Result<StoredAnswer, ApiError> {
        let caller = &by.caller;
        let mut row = self
            .readable(tx, caller, ws, pipeline, Which::AnyLocked)
            .await?;
        if !self.may(caller, "manage", ws, row.owner).await? {
            return Err(denied("Restoring this pipeline needs MANAGE on it."));
        }
        if let Some(deleted_us) = row.deleted_us {
            not_by_project(&row)?;
            lock(tx, "pipelines.workspace", ws).await?;
            room_for_one(tx).await?;
            if row.copy.is_some() {
                self.copy_returns(tx, &row, deleted_us).await?;
            }
            sqlx::query(
                "UPDATE pipelines SET deleted_at = NULL, deleted_by = NULL, version = version + 1, updated_at = now() \
                 WHERE id = $1",
            )
            .bind(row.id)
            .execute(&mut **tx)
            .await
            .map_err(|e| taken(e, &row.name))?;
            by.pipeline(tx, &UNDELETE, (row.id, &row.name), &[], &[])
                .await?;
            row = by_id(tx, row.id).await?;
        }
        let answer = stored(StatusCode::OK, &row.answer()?, ws, false)?;
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }

    pub(crate) async fn versions(
        &self,
        caller: &Caller,
        ws: Uuid,
        pipeline: &str,
        query: &PageQuery,
        raw: Option<&str>,
    ) -> Result<Page<PipelineVersion>, ApiError> {
        let size = PageSize::new(query.page_size)?.get();
        let filters = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = match &query.page_token {
            Some(token) => match decode(token, &filters, now)?.as_slice() {
                [Value::Number(n)] => n
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or_else(|| bad_field("page_token", "is not valid"))?,
                _ => return Err(bad_field("page_token", "is not valid")),
            },
            None => i32::MAX,
        };
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let row = self
            .readable(&mut tx, caller, ws, pipeline, Which::Live)
            .await?;
        let text = format!("{VERSION_SELECT} AND v.number < $2 ORDER BY v.number DESC LIMIT $3");
        let rows = sqlx::query(sqlx::AssertSqlSafe(text))
            .bind(row.id)
            .bind(after)
            .bind(i64::from(size) + 1)
            .fetch_all(&mut *tx)
            .await
            .map_err(sql_error)?;
        tx.rollback().await.map_err(store_error)?;
        let mut items = rows.iter().map(version_of).collect::<Result<Vec<_>, _>>()?;
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        let more = items.len() > size;
        items.truncate(size);
        let token = items
            .last()
            .filter(|_| more)
            .map(|last| encode(vec![json!(last.number)], &filters, now));
        Ok(match token {
            Some(token) => Page::with_next(items, token),
            None => Page::last(items),
        })
    }

    pub(crate) async fn version(
        &self,
        caller: &Caller,
        ws: Uuid,
        pipeline: &str,
        number: &str,
    ) -> Result<PipelineVersion, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, ws)
            .await
            .map_err(store_error)?;
        let row = self
            .readable(&mut tx, caller, ws, pipeline, Which::Live)
            .await?;
        let no_version = || {
            ApiError::not_found()
                .with_class(NOT_FOUND, None)
                .with_hint("List the versions of the pipeline to see their numbers.")
        };
        // Only the number as the list writes it: `+1` and `01` name no version.
        let number = number
            .parse::<i32>()
            .ok()
            .filter(|n| n.to_string() == number)
            .ok_or_else(no_version)?;
        let text = format!("{VERSION_SELECT} AND v.number = $2");
        let found = sqlx::query(sqlx::AssertSqlSafe(text))
            .bind(row.id)
            .bind(number)
            .fetch_optional(&mut *tx)
            .await
            .map_err(sql_error)?
            .ok_or_else(no_version)?;
        let mut version = version_of(&found)?;
        if self.may(caller, "write", ws, row.owner).await?
            || self.holds(caller, "manage", ws).await?
        {
            let list = found.try_get("files").map_err(sql_error)?;
            version.files = Some(contents(&mut tx, list).await?);
        }
        tx.rollback().await.map_err(store_error)?;
        Ok(version)
    }
}

/// A pipeline to make, checked.
struct New<'a> {
    name: &'a str,
    key: &'a str,
    description: &'a str,
    files: Option<Files>,
    /// The `storage` its project file names.
    named: Option<StorageUri>,
    /// Whether the caller may read every pipeline of the workspace; false where no folder is named.
    reads_all: bool,
}

/// The changes of a `PATCH`, checked: a name goes with its key.
struct Changes {
    name: Option<(String, String)>,
    description: Option<String>,
    files: Option<Files>,
    named: Option<StorageUri>,
}

/// Which pipelines a name or an id finds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Which {
    /// One that is not deleted.
    Live,
    /// The same, with its row locked.
    LiveLocked,
    /// A deleted one too, by its id only, with its row locked.
    AnyLocked,
}

fn id_of(text: &str) -> Option<Uuid> {
    text.parse::<PipelineId>().ok().map(|id| id.as_uuid())
}

pub(crate) async fn find(
    tx: &mut TenantTx,
    text: &str,
    which: Which,
) -> Result<Option<Row>, ApiError> {
    let (id, key) = (id_of(text), path_key(text));
    let filter = if which == Which::AnyLocked {
        "WHERE CASE WHEN $1::uuid IS NULL THEN p.name_key = $2 AND p.deleted_at IS NULL ELSE p.id = $1 END"
    } else {
        "WHERE CASE WHEN $1::uuid IS NULL THEN p.name_key = $2 ELSE p.id = $1 END AND p.deleted_at IS NULL"
    };
    if which != Which::Live {
        // The row first and alone: the select below then reads what the last holder of the lock left.
        let text = format!("SELECT p.id FROM pipelines p {filter} FOR UPDATE");
        sqlx::query(sqlx::AssertSqlSafe(text))
            .bind(id)
            .bind(key.as_deref())
            .fetch_optional(&mut **tx)
            .await
            .map_err(sql_error)?;
    }
    let found = sqlx::query(sqlx::AssertSqlSafe(format!("{ROW_SELECT} {filter}")))
        .bind(id)
        .bind(key.as_deref())
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_error)?;
    found.as_ref().map(Row::of).transpose().map_err(sql_error)
}

pub(crate) async fn by_id(tx: &mut TenantTx, id: Uuid) -> Result<Row, ApiError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!("{ROW_SELECT} WHERE p.id = $1")))
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
    Row::of(&row).map_err(sql_error)
}

/// Waits for the lock `what` of `id` until the transaction ends.
pub(crate) async fn lock(tx: &mut TenantTx, what: &str, id: Uuid) -> Result<(), ApiError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || ':' || $2::text, 0))")
        .bind(what)
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
    Ok(())
}

pub(crate) async fn room_for_one(tx: &mut TenantTx) -> Result<(), ApiError> {
    let live: i64 = sqlx::query_scalar("SELECT count(*) FROM pipelines WHERE deleted_at IS NULL")
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
    if live < MAX_PIPELINES {
        return Ok(());
    }
    Err(ApiError::new(
        ErrorCode::QuotaExceeded,
        format!("A workspace has at most {MAX_PIPELINES} pipelines."),
    )
    .with_class(LIMIT_EXCEEDED, None)
    .with_hint("Delete a pipeline you no longer need."))
}

/// The number of the next version of `pipeline`, whose row the caller has locked. It follows the highest one, which
/// need not be the current version's.
pub(crate) async fn next_number(tx: &mut TenantTx, pipeline: Uuid) -> Result<i32, ApiError> {
    let last: Option<i32> =
        sqlx::query_scalar("SELECT max(number) FROM pipeline_versions WHERE pipeline_id = $1")
            .bind(pipeline)
            .fetch_one(&mut **tx)
            .await
            .map_err(sql_error)?;
    last.unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| internal("a version number is out of range"))
}

/// `files` with the pipeline's own `storage`, or `None` where they are those of its newest version.
async fn changed_files(
    tx: &mut TenantTx,
    row: &Row,
    mut files: Files,
    named: Option<StorageUri>,
) -> Result<Option<Hashed>, ApiError> {
    match named {
        Some(folder) if folder.as_str() != row.storage => {
            return Err(wrong(
                "storage",
                "cannot change: it is the pipeline's identity. Create another pipeline for another folder",
            ));
        }
        Some(_) => {}
        None => {
            let folder = StorageUri::parse(&row.storage)
                .map_err(|_| internal("a stored folder is not a storage address"))?;
            files = kept_at(files, folder).await?;
        }
    }
    let now: Value = sqlx::query_scalar("SELECT files FROM pipeline_versions WHERE id = $1")
        .bind(row.current)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)?;
    let now: Vec<Kept> =
        serde_json::from_value(now).map_err(|_| internal("a stored list of files is not one"))?;
    let files = Hashed::of(files).await?;
    Ok((now != files.kept).then_some(files))
}

/// The files of a stored list with their text.
pub(crate) async fn contents(
    tx: &mut TenantTx,
    list: Value,
) -> Result<Vec<PipelineFile>, ApiError> {
    let list: Vec<Kept> =
        serde_json::from_value(list).map_err(|_| internal("a stored list of files is not one"))?;
    let hashes: Vec<&str> = list.iter().map(|file| file.hash.as_str()).collect();
    let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
        "SELECT encode(hash, 'hex'), bytes FROM pipeline_files \
         WHERE hash IN (SELECT decode(h, 'hex') FROM unnest($1::text[]) AS h)",
    )
    .bind(hashes)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    let by_hash: HashMap<String, Vec<u8>> = rows.into_iter().collect();
    list.into_iter()
        .map(|file| {
            let bytes = by_hash
                .get(&file.hash)
                .ok_or_else(|| internal("a file of a version is missing"))?;
            let content = String::from_utf8(bytes.clone())
                .map_err(|_| internal("a stored file is not UTF-8 text"))?;
            Ok(PipelineFile {
                path: file.path,
                content,
            })
        })
        .collect()
}

pub(crate) fn version_of(row: &PgRow) -> Result<PipelineVersion, ApiError> {
    let number = number_of(row.try_get("number").map_err(sql_error)?)?;
    let by: Uuid = row.try_get("created_by").map_err(sql_error)?;
    let kind: Option<String> = row.try_get("kind").map_err(sql_error)?;
    let engine: Option<i64> = row.try_get("engine_version").map_err(sql_error)?;
    Ok(PipelineVersion {
        id: PipelineVersionId::from_uuid(row.try_get("id").map_err(sql_error)?).to_string(),
        number,
        state: row.try_get("state").map_err(sql_error)?,
        engine_version: engine.and_then(|version| u64::try_from(version).ok()),
        source: row.try_get("source").map_err(sql_error)?,
        created_by: principal(by, kind.as_deref(), row.try_get("name").map_err(sql_error)?),
        created_at: time_text(row.try_get("created_us").map_err(sql_error)?)?,
        files: None,
    })
}

/// The files of a body, checked, and the `storage` that their project file names.
async fn checked(
    files: Option<Vec<PipelineFile>>,
) -> Result<(Option<Files>, Option<StorageUri>), ApiError> {
    let Some(files) = files else {
        return Ok((None, None));
    };
    off_thread(move || {
        let files = checked_files(files.into_iter().map(|file| (file.path, file.content)))?;
        let named = checked_project(&files)?;
        Ok((Some(files), named))
    })
    .await
}

/// `files` with `folder` as the `storage` of their project file, checked again.
async fn kept_at(mut files: Files, folder: StorageUri) -> Result<Files, ApiError> {
    off_thread(move || {
        with_storage(&mut files, &folder)?;
        checked_files(files)
    })
    .await
}

/// Runs `work` on a thread for blocking work: a version has up to 10 MiB of text to read or hash.
async fn off_thread<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| internal("the check of a pipeline's files stopped"))?
}

/// Files with the list that a version keeps of them, in the same order.
pub(crate) struct Hashed {
    files: Files,
    kept: Vec<Kept>,
}

impl Hashed {
    pub(crate) async fn of(files: Files) -> Result<Self, ApiError> {
        off_thread(move || {
            let kept = kept(&files);
            Ok(Self { files, kept })
        })
        .await
    }
}

/// The list of `files` that a version keeps, ordered by path.
fn kept(files: &Files) -> Vec<Kept> {
    files
        .iter()
        .map(|(path, content)| Kept {
            path: path.clone(),
            hash: Sha256::digest(content.as_bytes()).iter().fold(
                String::with_capacity(64),
                |mut text, byte| {
                    let _ = write!(text, "{byte:02x}");
                    text
                },
            ),
            size: content.len() as u64,
        })
        .collect()
}

fn check_description(text: &str) -> Result<(), ApiError> {
    if text.chars().count() > MAX_DESCRIPTION
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(bad_field(
            "description",
            "is at most 1,024 characters, with no control character but line breaks and tabs",
        ));
    }
    Ok(())
}

pub(crate) fn number_of(number: i32) -> Result<u32, ApiError> {
    u32::try_from(number).map_err(|_| internal("a stored number is out of range"))
}

pub(crate) fn record_version(version: i64) -> Result<u64, ApiError> {
    u64::try_from(version).map_err(|_| internal("a stored number is out of range"))
}

/// The answer of a `POST`, kept for a retry under its key.
pub(crate) fn stored(
    status: StatusCode,
    pipeline: &Pipeline,
    ws: Uuid,
    made: bool,
) -> Result<StoredAnswer, ApiError> {
    let body =
        serde_json::to_value(pipeline).map_err(|_| internal("a pipeline does not serialize"))?;
    let answer = StoredAnswer::new(status, body).etag(format!("\"{}\"", pipeline.version));
    Ok(if made {
        let ws = WorkspaceId::from_uuid(ws);
        answer.location(format!("/api/v1/w/{ws}/pipelines/{}", pipeline.id))
    } else {
        answer
    })
}

pub(crate) fn denied(message: &str) -> ApiError {
    ApiError::new(ErrorCode::PermissionDenied, message)
}

pub(crate) fn not_by_project(row: &Row) -> Result<(), ApiError> {
    if row.managed_by == "console" {
        return Ok(());
    }
    Err(ApiError::new(
        ErrorCode::Conflict,
        "A deployed project manages this pipeline.",
    )
    .with_class(MANAGED_BY_PROJECT, None)
    .with_hint("Change it in the project and deploy the project again."))
}

fn claimed(name: Option<&str>, deleted: bool) -> ApiError {
    let message = match (name, deleted) {
        (Some(name), true) => format!(
            "This folder belongs to the deleted pipeline `{name}`. Restore that pipeline, or set another `storage`."
        ),
        (Some(name), false) => {
            format!("This folder belongs to the pipeline `{name}`. Set another `storage`.")
        }
        (None, _) => "This folder belongs to another pipeline. Set another `storage`.".to_owned(),
    };
    ApiError::new(ErrorCode::Conflict, message).with_class(STORAGE_CLAIMED, None)
}

/// The error of a write that found `name` taken, or the database's own.
pub(crate) fn taken(error: sqlx::Error, name: &str) -> ApiError {
    if error
        .as_database_error()
        .is_some_and(|d| d.constraint() == Some("pipelines_live_name"))
    {
        return ApiError::new(
            ErrorCode::Conflict,
            format!("A pipeline named `{name}` exists in this workspace."),
        )
        .with_class(NAME_TAKEN, None)
        .with_hint("Choose another name, or rename that pipeline.");
    }
    sql_error(error)
}
