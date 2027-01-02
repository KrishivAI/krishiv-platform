// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the catalog API's routes ask about the caller: the port `platformd` implements over the access
//! module's decision, as it does the Iceberg gate. The catalog builds the path from its own rows, also the dropped
//! ones; the port answers on that path as if every row were live, since a grant outlives its object's drop.

use std::collections::BTreeMap;

use krishiv_platform_api::Caller;
use krishiv_platform_store::records::audit::PrincipalKind;
use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

use super::wire::SecurableKind;
use crate::connections::Right;
use crate::trash::BoxFuture;

/// One securable on a path, the catalog first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// What it is.
    pub kind: SecurableKind,
    /// Its row's id.
    pub id: Uuid,
    /// Its owner.
    pub owner: Uuid,
}

/// What a route asks about a live securable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// To see it: any verb on it, with `USE` above (`visible()`). Without it the securable is absent.
    See,
    /// `USE` on it, with `USE` above.
    Use,
    /// `READ` on it, with `USE` above.
    Read,
    /// `RUN` on it, with `USE` above.
    Run,
    /// `MANAGE` on it (its owner has it), with `USE` above.
    Manage,
}

/// Which rows a list below one securable reads ([`TrashRights::children`]). It may be too wide, never too narrow: the
/// list puts it in its statement, and [`TrashRights::may`] still decides each row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Children {
    /// Every row.
    All,
    /// Only the rows of these kinds, those with one of these ids, and those `owner` owns.
    Only {
        /// The kinds the caller sees every row of, as [`SecurableKind::word`] writes them; a foreign catalog's is
        /// `foreign`.
        kinds: Vec<&'static str>,
        /// The ids.
        ids: Vec<Uuid>,
        /// The caller; `None` for an agent, which sees nothing for owning it.
        owner: Option<Uuid>,
    },
    /// No row.
    None,
}

/// The caller's rights in one workspace, as read once in the route's transaction.
pub trait TrashRights: Send + Sync {
    /// The caller is an admin of the workspace. The organization admin role alone is not (it gives no data right).
    fn admin(&self) -> bool;

    /// The caller may drop the last step of `path` (`MANAGE` on it, with `USE` above); `foreign` is as in
    /// [`TrashRights::may`].
    fn may_drop(&self, path: &[Step], foreign: bool) -> bool;

    /// The caller's right to make a foreign catalog over the connection `id` (`CREATE FOREIGN CATALOG` on it).
    /// Making a catalog in the workspace is a right of its own.
    fn may_register(&self, id: Uuid, owner: Uuid) -> Right;

    /// The caller may create a `kind` in the last step of `parent` (in the workspace when it is empty), with `USE`
    /// above.
    fn may_create(&self, parent: &[Step], kind: SecurableKind) -> bool;

    /// The caller may create a workspace branch: `CREATE BRANCH` on the workspace (its admins have it).
    fn may_branch(&self) -> bool;

    /// The caller has `need` on the last step of `path`; `foreign` says the path's catalog is a foreign one. A
    /// securable of a kind no grant can name is there for who has `MANAGE` on what it lies in.
    fn may(&self, need: Need, path: &[Step], foreign: bool) -> bool;

    /// The caller has `need` on the schema `schema` of the foreign catalog `catalog`, or on its table `table`, with
    /// `USE` above. Neither has a row: a grant on one holds its name in the database, letter for letter.
    fn may_foreign(&self, need: Need, catalog: &Step, schema: &str, table: Option<&str>) -> bool;

    /// The rows of the kinds `kinds` the caller may see in the last step of `parent` (in the workspace when it is
    /// empty); `foreign` is as in [`TrashRights::may`].
    fn children(&self, parent: &[Step], foreign: bool, kinds: &[SecurableKind]) -> Children;

    /// The caller's wire id and kind, for the audit record.
    fn party(&self) -> (&str, PrincipalKind);
}

/// Reads [`TrashRights`].
pub trait TrashGate: Send + Sync {
    /// Whether a foreign catalog may set its `read.*` option `name` to `value` when its connection has `connection`
    /// for it: only a stricter value, or the same.
    ///
    /// # Errors
    /// Why not, in words that name neither value.
    fn check_setting(
        &self,
        name: &str,
        value: &str,
        connection: Option<&str>,
    ) -> Result<(), String>;

    /// Takes the locks that hold off every change of a right in `workspace` and of `caller` until `tx` ends, then
    /// reads the caller's rights in `tx`, so a decision on them and the write after it are one step. `None` when the
    /// caller does not see the workspace.
    fn rights<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
    ) -> BoxFuture<'a, Result<Option<Box<dyn TrashRights>>, StoreError>>;

    /// As [`TrashGate::rights`] without the locks, for a read: a right may change before the answer is sent.
    fn rights_unlocked<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
    ) -> BoxFuture<'a, Result<Option<Box<dyn TrashRights>>, StoreError>>;

    /// How many grants are on each of the securables `ids` itself, the inherited ones not counted; one without a
    /// grant is left out.
    fn direct_grants<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
        ids: &'a [Uuid],
    ) -> BoxFuture<'a, Result<BTreeMap<Uuid, i64>, StoreError>>;

    /// The row filters and column masks that apply to the caller's read of the last step of `path`; none when the
    /// caller reads it as it is. `foreign` is as in [`TrashRights::may`].
    fn policed<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
        path: &'a [Step],
        foreign: bool,
    ) -> BoxFuture<'a, Result<Vec<Uuid>, StoreError>>;

    /// The display names of the principals `ids`; one that is no longer in the organization is left out.
    fn names<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        ids: &'a [Uuid],
    ) -> BoxFuture<'a, Result<BTreeMap<Uuid, String>, StoreError>>;
}
