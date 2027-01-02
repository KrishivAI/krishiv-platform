// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Connections: how a workspace reaches a database outside it. A connection holds the address and the read limits;
//! its passwords are secrets of the catalog, and the row holds only their ids.
//!
//! [`routes`] are the HTTP routes of the connections, [`binding`] says which of a connection's secrets a compute may
//! receive, [`check`] says what each kind of connection takes,
//! [`connectors`] shows that to clients, and [`store`] has the rows. [`test_route`] starts a test of a connection,
//! which the data plane runs: [`tasks`] has the rows of its tasks, [`external`] the routes it takes them from, and
//! [`verdict`] the words for what it found. [`rotate_route`] starts such a test with a new password, and [`rotation`]
//! keeps the password when it passed. [`listing`] has what a foreign catalog's database holds, which is such a task
//! too, and [`reads`] gives an engine what it reads such a database with. Who may do what is not decided here:
//! [`ConnectionRights`] answers it, read in the same transaction as the rows, so a grant that is taken away meanwhile
//! does not count.

pub mod binding;
pub mod check;
pub mod connectors;
pub mod external;
pub mod foreign;
pub mod listing;
pub(crate) mod object;
pub mod reads;
pub mod rotate_route;
pub mod rotation;
pub mod routes;
mod sessions;
pub mod store;
pub mod tasks;
pub mod test_route;
pub mod verdict;

use std::pin::Pin;
use std::sync::Arc;

use krishiv_platform_api::Caller;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::api::trash_gate::Step;

/// The rows that one round of a list reads.
pub(crate) const ROUND: i64 = 500;

/// The rounds of one list call. A list that hides this many rows answers a short page with a token to go on from.
pub(crate) const ROUNDS: usize = 20;

/// What a caller may do with one thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Right {
    /// They do not see that it exists.
    Hidden,
    /// They see it, and may not do this.
    Denied,
    /// They may do it.
    Allowed,
}

/// What a caller asks to do with a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// See it and read through it.
    Use,
    /// Change it and delete it.
    Manage,
}

/// A caller's rights in one workspace, as they were when they were read.
pub trait RightsView: Send + Sync {
    /// Whether the caller may make connections (`CREATE CONNECTION` on the workspace).
    fn may_create(&self) -> bool;
    /// Whether the caller may read the workspace's operations: a member, or the holder of a role there, themselves or
    /// through a team. Being an organization admin does not make them, nor does a grant of `USE` on the workspace.
    fn uses_workspace(&self) -> bool;
    /// The caller's right to a connection.
    fn connection(&self, id: Uuid, owner: Uuid, need: Need) -> Right;
    /// The caller's right to `READ` the secret at the end of this path, which starts at its catalog. Being an
    /// organization admin gives none.
    fn secret(&self, path: &[Step]) -> Right;
    /// The caller's right to give the secret at the end of this path a new value: `MANAGE`, or ownership. Being an
    /// organization admin gives none.
    fn may_rotate(&self, path: &[Step]) -> Right;
    /// Whether the caller sees a foreign catalog.
    fn sees_catalog(&self, id: Uuid, owner: Uuid) -> bool;
}

/// What a [`ConnectionRights`] call answers.
pub type RightsFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

/// The grants on connections. The access crate has them; this crate does not depend on it.
pub trait ConnectionRights: Send + Sync {
    /// Holds off every change of the workspace's grants, and of the caller, until the transaction ends. A write calls
    /// this before [`ConnectionRights::view`] and before it locks a connection, so a right that it was decided on is
    /// still held when it commits.
    fn hold<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace_id: Uuid,
    ) -> RightsFuture<'a, ()>;

    /// Reads the caller's rights in the transaction's workspace.
    fn view<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace_id: Uuid,
    ) -> RightsFuture<'a, Box<dyn RightsView>>;

    /// Removes the grants on a connection that is being deleted.
    fn purge<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        org_id: Uuid,
        workspace_id: Uuid,
        id: Uuid,
    ) -> RightsFuture<'a, ()>;
}

/// The connections of the workspaces.
#[derive(Clone)]
pub struct Connections {
    store: Store,
    rights: Arc<dyn ConnectionRights>,
    secrets: Option<Arc<dyn rotation::RotatedSecrets>>,
}

impl std::fmt::Debug for Connections {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connections").finish_non_exhaustive()
    }
}

impl Connections {
    /// The connections in `store`; `rights` says who may do what with them.
    #[must_use]
    pub fn new(store: Store, rights: Arc<dyn ConnectionRights>) -> Self {
        Self {
            store,
            rights,
            secrets: None,
        }
    }

    /// The same with the secrets store, which keeps the new passwords. Without one no password is rotated here.
    #[must_use]
    pub fn with_secrets(mut self, secrets: Arc<dyn rotation::RotatedSecrets>) -> Self {
        self.secrets = Some(secrets);
        self
    }

    /// A transaction in the workspace, as the caller's organization.
    pub(crate) async fn begin(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
    ) -> Result<TenantTx, ApiError> {
        self.store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(store_failed)
    }

    pub(crate) async fn view(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        workspace_id: Uuid,
    ) -> Result<Box<dyn RightsView>, ApiError> {
        self.rights
            .view(tx, caller, workspace_id)
            .await
            .map_err(store_failed)
    }

    /// The caller's rights for a write: they stay as they are until the transaction ends.
    pub(crate) async fn held_view(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        workspace_id: Uuid,
    ) -> Result<Box<dyn RightsView>, ApiError> {
        self.rights
            .hold(tx, caller, workspace_id)
            .await
            .map_err(store_failed)?;
        self.view(tx, caller, workspace_id).await
    }
}

pub(crate) fn internal(cause: Cause) -> ApiError {
    ApiError::new(ErrorCode::Internal, "The server failed to answer.").with_cause(cause)
}

pub(crate) fn field(name: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        "The request has a field that cannot be used.",
        vec![FieldProblem {
            field: name.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

pub(crate) fn store_failed(error: StoreError) -> ApiError {
    internal(krishiv_platform_api::store_cause(&error))
}

pub(crate) fn db_failed(error: sqlx::Error) -> ApiError {
    store_failed(error.into())
}
