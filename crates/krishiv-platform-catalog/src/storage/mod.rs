// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A customer's own storage: the storage credentials, which name a cloud identity and hold no key, and the external
//! locations, which are folders that such an identity reaches.
//!
//! [`credentials`] and [`locations`] are the five HTTP routes of each, [`check`] says what their fields take, and
//! [`store`] has the rows. Who may do what is not decided here: [`StorageRights`] answers it, read in the same
//! transaction as the rows. Nothing here assumes an identity or reads a bucket.

pub mod check;
pub mod credentials;
pub mod locations;
pub mod store;

use std::sync::Arc;

use krishiv_platform_api::{Caller, RouteEntry};
use krishiv_platform_store::records::audit::{Change, Object};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::connections::{Right, RightsFuture, db_failed, store_failed};
use crate::iceberg::store::is_unique_violation;
use crate::location::Location;

/// The class of the refusal to delete or move something that others need.
pub const OBJECT_IN_USE: &str = "KRISHIV_OBJECT_IN_USE";

/// The class of the refusal of a location that shares files with another one.
pub const LOCATION_OVERLAP: &str = "KRISHIV_EXTERNAL_LOCATION_OVERLAP";

/// The two kinds of this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageKind {
    /// A storage credential.
    Credential,
    /// An external location.
    Location,
}

/// What a caller asks to do with a storage credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialNeed {
    /// See it.
    Use,
    /// Make a location that it reaches (`CREATE EXTERNAL LOCATION`).
    CreateLocation,
    /// Change it and delete it.
    Manage,
}

/// What a caller asks to do with an external location.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationNeed {
    /// See it.
    Use,
    /// Change it and delete it.
    Manage,
}

/// A caller's rights in one workspace, as they were when they were read.
pub trait StorageView: Send + Sync {
    /// Whether the caller may make storage credentials (`CREATE STORAGE CREDENTIAL` on the workspace).
    fn may_create_credential(&self) -> bool;
    /// The caller's right to a storage credential.
    fn credential(&self, id: Uuid, owner: Uuid, need: CredentialNeed) -> Right;
    /// The caller's right to an external location.
    fn location(&self, id: Uuid, owner: Uuid, need: LocationNeed) -> Right;
    /// Whether the caller sees a catalog.
    fn sees_catalog(&self, id: Uuid, owner: Uuid) -> bool;
}

/// The grants on storage credentials and external locations. The access crate has them; this crate does not depend on
/// it.
pub trait StorageRights: Send + Sync {
    /// Holds off every change of the workspace's grants, and of the caller, until the transaction ends, and every
    /// other holder in the workspace. A write calls this before [`StorageRights::view`] and before it reads a row: a
    /// right that it was decided on is still held when it commits, and no other location is made while it compares
    /// its own with those that exist.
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
    ) -> RightsFuture<'a, Box<dyn StorageView>>;

    /// Removes the grants on an object that is being deleted.
    fn purge<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        org_id: Uuid,
        workspace_id: Uuid,
        kind: StorageKind,
        id: Uuid,
    ) -> RightsFuture<'a, ()>;
}

/// The storage credentials and external locations of the workspaces.
#[derive(Clone)]
pub struct Storage {
    store: Store,
    rights: Arc<dyn StorageRights>,
    lake: Option<Location>,
}

impl std::fmt::Debug for Storage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Storage").finish_non_exhaustive()
    }
}

impl Storage {
    /// The storage objects in `store`; `rights` says who may do what with them. `lake` is the
    /// install's own bucket, where the managed files of every organization are; no external location may touch it.
    #[must_use]
    pub fn new(store: Store, rights: Arc<dyn StorageRights>, lake: Option<Location>) -> Self {
        Self {
            store,
            rights,
            lake,
        }
    }

    /// A transaction in the workspace, as the caller's organization.
    async fn begin(&self, caller: &Caller, workspace_id: Uuid) -> Result<TenantTx, ApiError> {
        self.store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(store_failed)
    }

    async fn view(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        workspace_id: Uuid,
    ) -> Result<Box<dyn StorageView>, ApiError> {
        self.rights
            .view(tx, caller, workspace_id)
            .await
            .map_err(store_failed)
    }

    /// The caller's rights for a write: they stay as they are until the transaction ends.
    async fn held_view(
        &self,
        tx: &mut TenantTx,
        caller: &Caller,
        workspace_id: Uuid,
    ) -> Result<Box<dyn StorageView>, ApiError> {
        self.rights
            .hold(tx, caller, workspace_id)
            .await
            .map_err(store_failed)?;
        self.view(tx, caller, workspace_id).await
    }
}

/// The routes.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    [credentials::entries(), locations::entries()].concat()
}

/// Lets the caller go on, or answers what they may know; `needs` is the right that they lack.
fn allowed(right: Right, needs: &str) -> Result<(), ApiError> {
    match right {
        Right::Allowed => Ok(()),
        Right::Denied => Err(ApiError::new(
            ErrorCode::PermissionDenied,
            format!("This needs {needs}."),
        )),
        Right::Hidden => Err(ApiError::hidden()),
    }
}

/// What a write that failed means; `taken` is the answer when the name is taken.
fn write_failed(error: sqlx::Error, taken: &str) -> ApiError {
    if is_unique_violation(&error) {
        ApiError::new(ErrorCode::Conflict, taken)
    } else {
        db_failed(error)
    }
}

const fn object<'a>(kind: &'a str, id: Option<&'a str>, name: Option<&'a str>) -> Object<'a> {
    Object { kind, id, name }
}

/// What an update changed: field, before, after.
type Edits = Vec<(&'static str, String, String)>;

fn changes(edits: &Edits) -> Vec<Change<'_>> {
    edits
        .iter()
        .map(|(field, before, after)| Change {
            field,
            before: Some(before),
            after: Some(after),
            secret: false,
        })
        .collect()
}

/// A refusal that names other objects under `key`: the names in `seen`, of `all` that there are. Those that the caller
/// does not see are told as "others", without their number.
fn refused_for((class, text): (&str, &str), key: &str, seen: Vec<String>, all: usize) -> ApiError {
    let others = seen.len() < all;
    let facts = serde_json::Map::from_iter([
        (key.to_owned(), seen.into()),
        ("others".to_owned(), others.into()),
    ]);
    ApiError::new(ErrorCode::Conflict, text)
        .with_class(class, None)
        .with_facts(facts)
}
