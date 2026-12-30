// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What has one full name (`catalog.schema.name`) in a workspace, and whether a caller may see it: for the platform's
//! features that name tables without going through the Iceberg routes.

use krishiv_platform_api::Caller;
use krishiv_platform_types::ApiError;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::iceberg::address::CatalogRef;
use crate::iceberg::cap::Cap;
use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::{Object, View};
use crate::iceberg::routes::{self, IcebergState};
use crate::iceberg::store::{self, CatalogRow, SchemaRow, TableRow};
use crate::iceberg::views::store::{ViewRow, find_view};

/// What has the name.
#[derive(Debug)]
pub enum Occupant {
    /// A live Iceberg table.
    Table(Box<TableRow>),
    /// A live view.
    View(Box<ViewRow>),
}

/// The catalog and schema of a full name, and what has the name in them.
#[derive(Debug)]
pub struct Named {
    /// The catalog.
    pub catalog: CatalogRow,
    /// The schema.
    pub schema: SchemaRow,
    /// The table or view of the name; `None` when the name is free.
    pub occupant: Option<Occupant>,
}

impl Named {
    /// The table of the name, when it is one and `view` shows it.
    #[must_use]
    pub fn seen_table(&self, view: &dyn View) -> Option<&TableRow> {
        let Some(Occupant::Table(table)) = &self.occupant else {
            return None;
        };
        let object = Object::Table {
            catalog: &self.catalog,
            schema: &self.schema,
            table,
        };
        view.sees(object).then_some(table)
    }
}

/// Looks `[catalog, schema, name]` up in the transaction's workspace. `None` when the catalog or the schema does not
/// exist. It checks no right.
///
/// # Errors
/// The store failed.
pub async fn named(
    conn: &mut PgConnection,
    [catalog, schema, name]: [&str; 3],
) -> Result<Option<Named>, sqlx::Error> {
    let catalog = CatalogRef::Named(catalog.to_owned());
    let Some(catalog) = store::resolve_catalog(conn, &catalog).await? else {
        return Ok(None);
    };
    let Some(schema) = store::find_schema(conn, catalog.id, schema).await? else {
        return Ok(None);
    };
    let occupant = if let Some(table) = store::find_table(conn, schema.id, name).await? {
        Some(Occupant::Table(Box::new(table)))
    } else {
        find_view(conn, schema.id, name)
            .await?
            .map(|view| Occupant::View(Box::new(view)))
    };
    Ok(Some(Named {
        catalog,
        schema,
        occupant,
    }))
}

/// Locks the catalog row of the object with this id against a change or a drop until `conn`'s transaction ends.
/// `false` when there is none.
///
/// # Errors
/// The store failed.
pub async fn hold_object(conn: &mut PgConnection, id: Uuid) -> Result<bool, sqlx::Error> {
    let found: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM objects WHERE id = $1 AND deleted_at IS NULL FOR SHARE")
            .bind(id)
            .fetch_optional(conn)
            .await?;
    Ok(found.is_some())
}

/// What `caller` may see and do in the workspace; `None` when they are no member of it.
///
/// # Errors
/// The grants could not be read.
pub async fn sight(
    state: &IcebergState,
    caller: &Caller,
    workspace_id: Uuid,
) -> Result<Option<Box<dyn View>>, IcebergError> {
    routes::view(state, caller, &Cap::default(), workspace_id).await
}

/// A catalog refusal as the platform's API answers it.
#[must_use]
pub fn refusal(error: IcebergError) -> ApiError {
    crate::table_loads::table::api_error(error)
}
