// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The schemas and tables of a foreign catalog, as its database has them ([`crate::connections::listing`]).
//!
//! **What a caller sees.** The listing holds what the connection's user may read, and everyone shares it. So each
//! answer is cut to the caller's grants, which are read after the wait for the database and not before it. A schema or
//! a table that the caller may not see, one the catalog does not show and one that is not there have the same `404`.
//!
//! **Names, not ids.** Nothing in the database has an id here: `{sch}` and `{tbl}` are its names, percent-encoded.

use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, RawQuery};
use krishiv_platform_api::operation_routes::{signed_in, workspace_of};
use krishiv_platform_api::{ApiQuery, ApiRouter, Caller, HttpError, MountError, page, time_text};
use krishiv_platform_types::{ApiError, ErrorCode, Page, PageToken};
use serde_json::Value;
use uuid::Uuid;

use super::super::trash_gate::{Need, Step};
use super::super::wire::{
    ForeignColumn, ForeignTable, ForeignTableDetail, ForeignTableList, SchemaItem, SecurableKind,
};
use super::super::{routes, trash_routes::id_of};
use super::foreign::{NO_USE, Stored};
use super::{
    BYTE_ORDER, BrowseRoutes, Level, ListRequest, Of, PageQuery, Rights, Row, Stop, Who, bad_token,
    listed, seen, size_of, unrecorded,
};
use crate::connections::foreign::ForeignOptions;
use crate::connections::listing::{ListedSchema, ListedTable, Listing};
use crate::context::store::Tenant;

/// The action of a refused read. A list's refusal is not recorded; that of an engine's read is.
pub(super) const READ_TABLE: &str = "table.read";

/// One page of a list by name.
pub(super) struct ByName {
    size: usize,
    after: Option<String>,
    filters: String,
}

impl ByName {
    pub(super) fn new(
        browse: &BrowseRoutes,
        raw: Option<&str>,
        q: &PageQuery,
    ) -> Result<Self, ApiError> {
        let filters = page::filters_of(raw);
        let after = match &q.page_token {
            None => None,
            Some(token) => match page::decode(token, &filters, browse.clock.now())?.as_slice() {
                [Value::String(order), Value::String(name)] if order == BYTE_ORDER => {
                    Some(name.clone())
                }
                _ => return Err(bad_token()),
            },
        };
        Ok(Self {
            size: size_of(q.page_size)?,
            after,
            filters,
        })
    }

    /// The next of `all`, which is sorted by name, that `shown` lets through, and the last one's name when more of
    /// them follow. A name that the page does not show is in no token.
    pub(super) fn cut<'a, T>(
        &self,
        all: &'a [T],
        name: impl Fn(&T) -> &str,
        shown: impl Fn(&T) -> bool,
    ) -> (Vec<&'a T>, Option<String>) {
        let from = self
            .after
            .as_deref()
            .map_or(0, |after| all.partition_point(|item| name(item) <= after));
        let mut rest = all.iter().skip(from).filter(|item| shown(item));
        let items: Vec<&T> = rest.by_ref().take(self.size).collect();
        let next = items
            .last()
            .filter(|_| rest.next().is_some())
            .map(|item| name(item).to_owned());
        (items, next)
    }

    pub(super) fn token(&self, browse: &BrowseRoutes, next: Option<String>) -> Option<PageToken> {
        next.map(|name| {
            let key = vec![BYTE_ORDER.into(), name.into()];
            page::encode(key, &self.filters, browse.clock.now())
        })
    }
}

/// A foreign catalog's database, and what the caller may see of it.
pub(super) struct Database {
    pub(super) row: Row,
    pub(super) catalog: Step,
    pub(super) options: ForeignOptions,
    pub(super) rights: Rights,
    pub(super) listing: Arc<Listing>,
}

impl Database {
    pub(super) fn shows(&self, schema: &str) -> bool {
        self.options.shows(schema)
            && self
                .rights
                .may_foreign(Need::See, &self.catalog, schema, None)
    }

    pub(super) fn may(&self, need: Need, schema: &ListedSchema, table: &ListedTable) -> bool {
        self.rights
            .may_foreign(need, &self.catalog, &schema.name, Some(&table.name))
    }

    /// Whether what the caller holds shows every table of the schema, by its name or not. No grant can name a table
    /// whose name is empty, so only what is granted on the schema or above it shows that one.
    fn shows_all(&self, schema: &ListedSchema) -> bool {
        self.rights
            .may_foreign(Need::See, &self.catalog, &schema.name, Some(""))
    }

    pub(super) fn schema(&self, name: &str) -> Result<&ListedSchema, ApiError> {
        self.listing
            .schema(name)
            .filter(|s| self.shows(&s.name))
            .ok_or_else(ApiError::not_found)
    }
}

/// Refuses a caller who sees the catalog through another verb than `USE`.
fn usable(row: &Row, rights: &Rights) -> Result<(), Stop> {
    if row.may(rights.as_ref(), Need::Use)? {
        return Ok(());
    }
    Err(Stop::denied(
        rights.as_ref(),
        SecurableKind::Catalog,
        READ_TABLE,
        "USE",
        NO_USE,
    ))
}

impl BrowseRoutes {
    /// The database of the foreign catalog `id`, which takes `USE` on the catalog before and after the wait for it.
    pub(super) async fn database(
        &self,
        caller: &Caller,
        workspace: Uuid,
        id: Uuid,
    ) -> Result<Database, Stop> {
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let row = seen(&mut tx, rights.as_ref(), Level::Catalog, id).await?;
        tx.commit().await?;
        if row.c_kind != "foreign" {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "This catalog is not a foreign one. List the objects of its schema by the schema's id.",
            )
            .into());
        }
        usable(&row, &rights)?;
        let tenant = Tenant {
            org_id: caller.org_id,
            workspace_id: workspace,
        };
        let listing = self.listings.get(tenant, id, caller.principal_id).await?;
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let row = seen(&mut tx, rights.as_ref(), Level::Catalog, id).await?;
        tx.commit().await?;
        usable(&row, &rights)?;
        let catalog = row.path()?.pop().ok_or_else(ApiError::not_found)?;
        Ok(Database {
            options: Stored::read(&row.details)?.options,
            catalog,
            row,
            rights,
            listing,
        })
    }
}

/// One page of the schemas of a catalog of either kind.
pub(super) async fn schemas(
    browse: &BrowseRoutes,
    caller: Option<Extension<Caller>>,
    ws: &str,
    id: &str,
    raw: Option<&str>,
    q: PageQuery,
) -> Result<axum::Json<Page<SchemaItem>>, HttpError> {
    let who = signed_in(caller).map_err(HttpError)?;
    let workspace = workspace_of(ws).map_err(HttpError)?;
    let id = id_of(id).map_err(HttpError)?;
    let catalog = browse.one(&who, workspace, Level::Catalog, id).await;
    if catalog.map_err(unrecorded)?.c_kind != "foreign" {
        let request = ListRequest::new(browse, Of::Schemas(id), raw, q.into());
        return listed(browse, caller, ws, request, Row::schema).await;
    }
    let request = ByName::new(browse, raw, &q).map_err(HttpError)?;
    let database = browse.database(&who, workspace, id).await;
    let database = database.map_err(unrecorded)?;
    let (schemas, next) = request.cut(
        &database.listing.schemas,
        |s| &s.name,
        |s| database.shows(&s.name),
    );
    if database.listing.truncated && next.is_none() {
        tracing::warn!(catalog_id = %id, "a database has more schemas than are listed");
    }
    let created_at = time_text(database.row.created_at).map_err(HttpError)?;
    let items = schemas
        .into_iter()
        .map(|schema| SchemaItem {
            id: schema.name.clone(),
            catalog_id: id.to_string(),
            name: schema.name.clone(),
            personal_of: None,
            owner: database.catalog.owner.to_string(),
            comment: schema.comment.clone(),
            created_at: created_at.clone(),
            version: database.row.version,
        })
        .collect();
    Ok(axum::Json(Page {
        items,
        next_page_token: request.token(browse, next),
    }))
}

fn table_item(table: &ListedTable) -> ForeignTable {
    ForeignTable {
        id: table.name.clone(),
        name: table.name.clone(),
        kind: table.kind,
        comment: table.comment.clone(),
        estimated_rows: table.estimated_rows,
        has_primary_key: !table.primary_key.is_empty(),
    }
}

fn columns_of(table: &ListedTable) -> Vec<ForeignColumn> {
    let place = |name: &str| {
        let at = table.primary_key.iter().position(|key| key == name)?;
        u32::try_from(at + 1).ok()
    };
    table
        .columns
        .iter()
        .map(|column| ForeignColumn {
            key_position: place(&column.name),
            name: column.name.clone(),
            data_type: column.data_type.clone(),
            nullable: column.nullable,
            comment: column.comment.clone(),
        })
        .collect()
}

/// Mounts the lists of a foreign catalog's tables and the read of one.
pub(super) fn mount<S>(
    router: ApiRouter<S>,
    browse: &BrowseRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (tables, table) = (browse.clone(), browse.clone());
    router
        .mount(
            &routes::FOREIGN_TABLES,
            move |caller: Who,
                  Path((ws, id, schema)): Path<(String, String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(q): ApiQuery<PageQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                let request = ByName::new(&tables, raw.as_deref(), &q).map_err(HttpError)?;
                let database = tables.database(&caller, workspace, id).await;
                let database = database.map_err(unrecorded)?;
                let schema = database.schema(&schema).map_err(HttpError)?;
                let (items, next) = request.cut(
                    &schema.tables,
                    |t| &t.name,
                    |t| database.may(Need::See, schema, t),
                );
                Ok::<_, HttpError>(axum::Json(ForeignTableList {
                    items: items.into_iter().map(table_item).collect(),
                    next_page_token: request.token(&tables, next),
                    truncated: schema.truncated && database.shows_all(schema),
                }))
            },
        )?
        .mount(
            &routes::FOREIGN_TABLE,
            move |caller: Who,
                  Path((ws, id, schema, name)): Path<(String, String, String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                let database = table.database(&caller, workspace, id).await;
                let database = database.map_err(unrecorded)?;
                let schema = database.schema(&schema).map_err(HttpError)?;
                let found = schema
                    .table(&name)
                    .filter(|t| database.may(Need::See, schema, t))
                    .ok_or_else(|| HttpError(ApiError::not_found()))?;
                let reads = database.may(Need::Read, schema, found);
                let ForeignTable {
                    id,
                    name,
                    kind,
                    comment,
                    estimated_rows,
                    has_primary_key,
                } = table_item(found);
                Ok::<_, HttpError>(axum::Json(ForeignTableDetail {
                    id,
                    name,
                    kind,
                    comment,
                    estimated_rows,
                    has_primary_key,
                    columns: reads.then(|| columns_of(found)),
                }))
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_goes_on_after_a_name_it_shows() {
        let all = ["A", "a", "b", "secret", "z"];
        let page = |size, after: Option<&str>| {
            let request = ByName {
                size,
                after: after.map(str::to_owned),
                filters: String::new(),
            };
            let (items, next) = request.cut(&all, |s| s, |s| *s != "secret");
            (items.into_iter().copied().collect::<Vec<_>>(), next)
        };
        assert_eq!(page(3, None), (vec!["A", "a", "b"], Some("b".to_owned())));
        assert_eq!(page(3, Some("b")), (vec!["z"], None));
        assert_eq!(page(4, None), (vec!["A", "a", "b", "z"], None));
        // The one it went on after may be gone.
        assert_eq!(page(1, Some("aa")), (vec!["b"], Some("b".to_owned())));
        assert_eq!(page(1, Some("zz")), (vec![], None));
    }
}
