// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the workspace routes ask the catalog about a workspace's name (`tenancy.md` section 3 rule 6; `catalog.md`
//! section 3.2): a workspace's default catalog takes its name, and a renamed workspace's old name is held for it.
//!
//! The tenancy module and the catalog are module crates that do not depend on each other, so the question goes
//! through this trait: the catalog implements it, and `platformd` hands it to the tenancy module's mount.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use krishiv_platform_types::ApiError;
use sqlx::PgConnection;
use uuid::Uuid;

/// The future [`CatalogNames::named`] and [`CatalogNames::made`] answer with.
pub type NamedFuture<'a> = Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>>;

/// A workspace's name as it was just written.
#[derive(Debug, Clone, Copy)]
pub struct WorkspaceNamed<'a> {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The name as the caller wrote it, for the refusal's text.
    pub name: &'a str,
    /// The `name_key` it had before; `None` for a new workspace.
    pub old_key: Option<&'a str>,
    /// The `name_key` it has now.
    pub new_key: &'a str,
}

/// A workspace that was just made.
#[derive(Debug, Clone, Copy)]
pub struct WorkspaceMade<'a> {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The name as the caller wrote it.
    pub name: &'a str,
    /// Who made it.
    pub owner_id: Uuid,
}

/// The catalog's part of a workspace's name.
pub trait CatalogNames: Send + Sync + 'static {
    /// Whether the catalog reserves `name_key` (`reserved_catalog_name`). Asked before any write.
    fn reserved(&self, name_key: &str) -> bool;

    /// The hook of a workspace's create, rename and restore. Called in the change's own transaction (of the
    /// organization) **after** the workspace's row is written: its entry in the unique index then keeps every
    /// other workspace off the name until the transaction ends, so a name that another workspace left a moment
    /// ago is seen as held. It holds the old name for the workspace, and lets a workspace take its own back.
    ///
    /// # Errors
    /// `400 invalid_request` with class `KRISHIV_NAME_RESERVED` when the name is held for another workspace of the
    /// organization; the store's failure. The caller rolls back.
    fn named<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        named: WorkspaceNamed<'a>,
    ) -> NamedFuture<'a>;

    /// The hook of a workspace's create: makes its default catalogs (`catalog.md` section 4.1) in the create's own
    /// transaction, of the organization or of that workspace, **after** the workspace's row is written. The
    /// transaction is left scoped to the organization or the workspace as it was.
    ///
    /// # Errors
    /// The store's failure. The caller rolls back.
    fn made<'a>(&'a self, conn: &'a mut PgConnection, made: WorkspaceMade<'a>) -> NamedFuture<'a>;
}

impl fmt::Debug for dyn CatalogNames {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CatalogNames")
    }
}
