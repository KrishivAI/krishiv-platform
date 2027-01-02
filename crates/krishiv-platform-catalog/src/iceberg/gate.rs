// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the Iceberg routes ask of the access checker: whether the caller sees an object (hidden means absent)
//! and whether it holds a verb on it. The decision function is identity's (ID1-6), a module crate this one never
//! depends on, so `platformd` implements [`Gate`] over it; the tests implement it over a fixed list.
//!
//! A [`View`] is made for one request and dropped with it: it never answers a later request, so a `MANAGE`
//! decision made through it is never one the checker's cache served across requests. Its methods are
//! synchronous because a list filters its candidates in rounds inside one statement loop; an implementation
//! reads the caller's grants on the workspace once, when [`Gate::view`] makes it (`decide_many`'s one read).
//!
//! A bearer token's cap (its scope and workspace limit) is not the gate's: the routes apply it before and beside
//! the view ([`crate::iceberg::cap`]), so a gate answers with the holder's grants and never widens a token.

use std::future::Future;
use std::pin::Pin;

use krishiv_platform_api::Caller;
use krishiv_platform_store::TenantTx;
use uuid::Uuid;

use crate::iceberg::error::IcebergError;
use crate::iceberg::store::{CatalogRow, SchemaRow, TableRow};
use crate::iceberg::views::ViewRow;

/// The kinds a `CREATE` verb names on this surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// `CREATE SCHEMA`, on a catalog.
    Schema,
    /// `CREATE TABLE`, on a schema.
    Table,
    /// `CREATE VIEW`, on a schema.
    View,
}

/// A verb of the access model that a route asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verb {
    /// `USE`.
    Use,
    /// `READ`.
    Read,
    /// `WRITE`.
    Write,
    /// `CREATE <kind>`.
    Create(Kind),
    /// `MANAGE`.
    Manage,
}

/// An object a route asks about, with the objects above it (visibility needs `USE` on each).
#[derive(Debug, Clone, Copy)]
pub enum Object<'a> {
    /// A catalog.
    Catalog(&'a CatalogRow),
    /// A schema in its catalog.
    Schema {
        /// The catalog.
        catalog: &'a CatalogRow,
        /// The schema.
        schema: &'a SchemaRow,
    },
    /// A table in its schema.
    Table {
        /// The catalog.
        catalog: &'a CatalogRow,
        /// The schema.
        schema: &'a SchemaRow,
        /// The table.
        table: &'a TableRow,
    },
    /// A view in its schema.
    View {
        /// The catalog.
        catalog: &'a CatalogRow,
        /// The schema.
        schema: &'a SchemaRow,
        /// The view.
        view: &'a ViewRow,
    },
    /// A metric view.
    MetricView {
        /// Its catalog.
        catalog: &'a CatalogRow,
        /// Its schema.
        schema: &'a SchemaRow,
        /// Its object id.
        id: uuid::Uuid,
        /// Its owner.
        owner_id: uuid::Uuid,
    },
}

/// Which rows a list below one object reads ([`View::children`]). It may be too wide, never too narrow: the list
/// puts it in its statement, and [`View::sees`] still decides each row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Children {
    /// Every row.
    All,
    /// Only the rows with one of these ids, and those `owner` owns.
    Only {
        /// The ids.
        ids: Vec<Uuid>,
        /// The caller; `None` for an agent, which sees nothing for owning it.
        owner: Option<Uuid>,
    },
    /// No row: the caller sees nothing below the object.
    None,
}

/// The caller's access in one workspace, for one request.
pub trait View: Send + Sync {
    /// Whether the caller sees the object: some verb on it and `USE` on every object above
    /// it. A hidden object is answered as absent.
    fn sees(&self, object: Object<'_>) -> bool;

    /// Whether the caller holds `verb` on the object (`MANAGE` covers the verbs below it, rule 3).
    fn may(&self, verb: Verb, object: Object<'_>) -> bool;

    /// Which rows a list of a catalog's schemas or of a schema's tables reads, so that a caller who sees three
    /// tables of a hundred thousand is not answered from the first thousand names. It never leaves out a row the
    /// caller sees; an implementation that cannot tell answers [`Children::All`].
    fn children(&self, _parent: Object<'_>) -> Children {
        Children::All
    }

    /// [`View::children`] for a list of a schema's views.
    fn views(&self, _schema: Object<'_>) -> Children {
        Children::All
    }

    /// The workspace's permission version the view was read at: a load's `ETag` covers it, so a grant change
    /// ends every `304`.
    fn permission_version(&self) -> i64;
}

/// A future that answers a [`View`].
pub type ViewFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Box<dyn View>>, IcebergError>> + Send + 'a>>;

/// A future that answers the ids of the policies on an object.
pub type PolicedFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<Uuid>, IcebergError>> + Send + 'a>>;

/// A future that ends when a move's consequences are written.
pub type MovedFuture<'a> = Pin<Box<dyn Future<Output = Result<(), IcebergError>> + Send + 'a>>;

/// Makes the caller's [`View`] of a workspace, and says which policies shape its reads there.
pub trait Gate: Send + Sync {
    /// The caller's view of the workspace for this request, or `None` when the caller does not see the
    /// workspace. The routes answer `None` as an absent warehouse, and refuse a workspace that is deleted or not
    /// `active` themselves, whatever this answers.
    ///
    /// **The view is built from a read made for this request** (the principal's and its teams' grants in the
    /// workspace), never from the replica's decision cache: [`View::may`] answers `MANAGE` decisions, which rule 8
    /// never serves from a cache, and the view cannot tell which verbs it will be asked.
    fn view<'a>(&'a self, caller: &'a Caller, workspace_id: Uuid) -> ViewFuture<'a>;

    /// The row filters and column masks that apply to the caller's read of the object, read in `tx`, the
    /// workspace's; none when the caller reads it as it is. An Iceberg client gets a table's files whole, so the
    /// routes refuse it the table when there is one.
    fn policed<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace_id: Uuid,
        object: Object<'a>,
    ) -> PolicedFuture<'a>;

    /// The row filters and column masks on the object, whoever reads it: also those that except the caller's teams.
    /// For a copy of the object, which has none of them.
    fn protected<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        workspace_id: Uuid,
        object: Object<'a>,
    ) -> PolicedFuture<'a>;

    /// Before the table moves to another schema: the policies that reach it where it is, for [`Gate::moved`]. Takes
    /// the lock that policies and runs share, so it comes before any lock on the table's row. An install without
    /// pipelines has nothing to do for either.
    fn moving<'a>(&'a self, _tx: &'a mut TenantTx, _table: Uuid) -> PolicedFuture<'a> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// After the principal `by` moved the table: what was made from its rows is blocked for each policy that reaches
    /// it only where it is now.
    fn moved<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _by: Uuid,
        _table: Uuid,
        _before: &'a [Uuid],
    ) -> MovedFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}
