// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Which jobs a caller reaches by a grant: the seam between this crate and the access module, which holds the grants.
//!
//! A job's owner and whoever holds the verb on every job of the workspace are answered in `jobs`; a [`JobGrants`]
//! answers for everyone else.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use krishiv_platform_api::Caller;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::ApiError;
use uuid::Uuid;

use crate::jobs::checks::path_key;
use crate::managed::OF_THE_USER;

/// The jobs of a workspace a caller holds a verb on by grants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Granted {
    /// Every job: a grant on the workspace reaches them all.
    All,
    /// These jobs, by id. Empty when no grant reaches the caller.
    Only(Vec<Uuid>),
}

/// What [`JobGrants::granted`] returns.
pub type GrantedFuture<'a> = Pin<Box<dyn Future<Output = Result<Granted, ApiError>> + Send + 'a>>;

/// What [`JobGrants::forget`] returns.
pub type ForgetFuture<'a> = Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>>;

/// The grants on jobs.
pub trait JobGrants: Send + Sync + 'static {
    /// The jobs of `workspace` on which `caller` holds `verb` (`read`, `run`, `write` or `manage`) by a grant.
    fn granted<'a>(
        &'a self,
        caller: &'a Caller,
        verb: &'static str,
        workspace: Uuid,
    ) -> GrantedFuture<'a>;

    /// Removes the grants on a job that is deleted, in the delete's transaction.
    fn forget<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        org: Uuid,
        workspace: Uuid,
        job: Uuid,
    ) -> ForgetFuture<'a>;
}

impl fmt::Debug for dyn JobGrants {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JobGrants")
    }
}

/// A job as a grant names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantedJob {
    /// Its name.
    pub name: String,
    /// The principal that owns it.
    pub owner: Uuid,
}

/// The id of the job of `workspace` that `name` names, whatever its case.
///
/// # Errors
/// The store failed.
pub async fn job_named(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
    name: &str,
) -> Result<Option<Uuid>, StoreError> {
    let Some(key) = path_key(name) else {
        return Ok(None);
    };
    let mut tx = store.workspace(org, workspace).await?;
    let id = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM jobs j WHERE name_key = $1 AND {OF_THE_USER}"
    )))
    .bind(key)
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(id)
}

/// The jobs of `workspace` among `ids`.
///
/// # Errors
/// The store failed.
pub async fn jobs_by_id(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
    ids: &[Uuid],
) -> Result<BTreeMap<Uuid, GrantedJob>, StoreError> {
    let mut tx = store.workspace(org, workspace).await?;
    let rows: Vec<(Uuid, String, Uuid)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT id, name, owner_principal FROM jobs j WHERE id = ANY($1) AND {OF_THE_USER}"
    )))
    .bind(ids)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, owner)| (id, GrantedJob { name, owner }))
        .collect())
}
