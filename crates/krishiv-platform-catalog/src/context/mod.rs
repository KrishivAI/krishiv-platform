// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What people wrote about the workspace's data for agents and for each other: business terms, how tables join, and
//! questions with a statement that a person checked. Their home is the `context_items` table.
//!
//! [`routes`] are the four HTTP routes; [`reads`] answers the three MCP tools. Who sees an item is one rule for both: a workspace admin sees every item on the routes, drafts too; everybody else, and every tool, sees a
//! published item, and only when every table it names is live and the caller may see it. An item that is not shown is
//! absent: nothing says that it exists.

pub mod check;
pub mod paging;
pub mod reads;
pub mod routes;
pub mod store;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use krishiv_platform_api::Caller;
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem};
use uuid::Uuid;

use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::{Object, View};
use crate::iceberg::routes::IcebergState;
use crate::iceberg::store::{PlacedTable, tables_by_ids};
use store::{Filter, ItemRow, Position};

/// The rows that one round of a list reads.
const ROUND: i64 = 500;

/// The rounds of one list call. A list that hides this many rows answers a short page with a token to go on from.
const ROUNDS: usize = 20;

/// The context items of the workspaces.
#[derive(Clone)]
pub struct ContextItems {
    catalog: IcebergState,
    holds: Arc<dyn HoldsCheck>,
}

impl std::fmt::Debug for ContextItems {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContextItems").finish_non_exhaustive()
    }
}

impl ContextItems {
    /// The items in `catalog`'s store. `catalog` also says which tables a caller sees; `holds` who is an admin.
    #[must_use]
    pub fn new(catalog: IcebergState, holds: Arc<dyn HoldsCheck>) -> Self {
        Self { catalog, holds }
    }

    /// A transaction in the workspace, as the caller's organization.
    async fn begin(&self, caller: &Caller, workspace_id: Uuid) -> Result<TenantTx, ApiError> {
        self.catalog
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(|e| internal(db_cause(e)))
    }

    /// What the caller sees of the workspace's tables. A workspace that they do not see is not there.
    async fn view(&self, caller: &Caller, workspace_id: Uuid) -> Result<Box<dyn View>, ApiError> {
        self.catalog
            .gate
            .view(caller, workspace_id)
            .await
            .map_err(catalog_failed)?
            .ok_or_else(ApiError::not_found)
    }
}

/// One page of shown items, with the tables that they name.
struct Shown {
    rows: Vec<ItemRow>,
    tables: Tables,
    next: Option<Position>,
}

/// The live tables that items name, by id. An id that was looked up and is not live maps to `None`.
type Tables = BTreeMap<Uuid, Option<PlacedTable>>;

/// Adds the tables of `ids` that are not in `tables` yet.
async fn load_tables(
    tx: &mut TenantTx,
    tables: &mut Tables,
    ids: impl Iterator<Item = Uuid>,
) -> Result<(), ApiError> {
    let missing: BTreeSet<Uuid> = ids.filter(|id| !tables.contains_key(id)).collect();
    if missing.is_empty() {
        return Ok(());
    }
    let missing: Vec<Uuid> = missing.into_iter().collect();
    let found = tables_by_ids(tx, &missing).await.map_err(db_failed)?;
    tables.extend(missing.into_iter().map(|id| (id, None)));
    tables.extend(found.into_iter().map(|t| (t.table.id, Some(t))));
    Ok(())
}

/// Whether somebody who is no admin is shown the item: it is published, and they see every table it names.
fn shown(row: &ItemRow, tables: &Tables, view: &dyn View) -> bool {
    row.published
        && row.tables.iter().all(|id| {
            tables
                .get(id)
                .and_then(Option::as_ref)
                .is_some_and(|t| view.sees(object(t)))
        })
}

const fn object(placed: &PlacedTable) -> Object<'_> {
    Object::Table {
        catalog: &placed.catalog,
        schema: &placed.schema,
        table: &placed.table,
    }
}

/// Up to `size` items after `filter.after` that `keep` accepts, in the order of their names. With a `view`, only
/// items that its caller is shown.
async fn collect(
    tx: &mut TenantTx,
    mut filter: Filter<'_>,
    view: Option<&dyn View>,
    size: usize,
    keep: &(dyn Fn(&ItemRow) -> bool + Sync),
) -> Result<Shown, ApiError> {
    let mut rows: Vec<ItemRow> = Vec::new();
    let mut tables = Tables::new();
    for _ in 0..ROUNDS {
        let round = store::list(tx, &filter, ROUND).await.map_err(db_failed)?;
        let last = i64::try_from(round.len()).unwrap_or(i64::MAX) < ROUND;
        let scanned = round.last().map(ItemRow::position);
        if view.is_some() {
            let ids = round.iter().flat_map(|row| row.tables.iter().copied());
            load_tables(tx, &mut tables, ids).await?;
        }
        for row in round {
            if !keep(&row) || view.is_some_and(|view| !shown(&row, &tables, view)) {
                continue;
            }
            if rows.len() == size {
                let next = rows.last().map(ItemRow::position);
                return Ok(Shown { rows, tables, next });
            }
            rows.push(row);
        }
        if last {
            return Ok(Shown {
                rows,
                tables,
                next: None,
            });
        }
        filter.after = scanned;
    }
    Ok(Shown {
        rows,
        tables,
        next: filter.after,
    })
}

fn internal(cause: Cause) -> ApiError {
    ApiError::new(
        ErrorCode::Internal,
        "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
    )
    .with_cause(cause)
}

/// `400` on one field.
fn field(name: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        "The request has a field that cannot be used.",
        vec![FieldProblem {
            field: name.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

fn store_failed(error: StoreError) -> ApiError {
    internal(krishiv_platform_api::store_cause(&error))
}

fn db_cause(error: impl Into<StoreError>) -> Cause {
    krishiv_platform_api::store_cause(&error.into())
}

fn db_failed(error: sqlx::Error) -> ApiError {
    internal(db_cause(error))
}

/// A failure of the catalog's side. Its text can name a file or a table, so the cause names only the kind.
fn catalog_failed(error: IcebergError) -> ApiError {
    internal(match error {
        IcebergError::Store(e) => db_cause(e),
        IcebergError::Transaction(e) => krishiv_platform_api::store_cause(&e),
        IcebergError::ObjectStore(_) => Cause::from("the object store failed"),
        _ => Cause::from("the catalog failed"),
    })
}
