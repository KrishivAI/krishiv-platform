// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog rows behind the Iceberg REST surface: the warehouse's workspace and catalog, namespaces (schemas)
//! and the Iceberg tables in them. Each function runs in the caller's transaction: an organization's root for
//! [`resolve_workspace`], the workspace's for the rest, so the store's wall (row security) scopes every
//! statement.
//!
//! Visibility is the caller's: lists take it as a filter and a page counts after it; a lookup answers the row and
//! the caller answers a hidden one as absent. Rows whose name starts `__` are hidden here, whoever asks.
//!
//! **Writes lock the live rows they hang under** ([`lock_live_catalog`], [`lock_live_schema`]: `FOR SHARE`, the
//! row re-tested after a running drop commits), since the caller's row was read earlier in a `READ COMMITTED`
//! transaction and a soft-deleted parent still satisfies the foreign key. A drop's own `UPDATE` waits for those
//! locks and then sees what was written under them. CT-T4's create and register take the same lock.
//!
//! A refusal that comes from a unique violation (`NamespaceExists`, `TableExists`) leaves the transaction aborted:
//! a route that writes an audit row for it needs a new transaction or a savepoint around the statement.
//!
//! Client text that reaches a `text` or `jsonb` value is checked for U+0000 first (Postgres refuses it there; a
//! `400`, never a store failure).

use std::collections::BTreeMap;

use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::iceberg::address::{CatalogRef, PageToken};
use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::Children;
use crate::iceberg::helpers::{self, PipelineRun};
use crate::iceberg::wire::UpdateNamespacePropertiesResponse;
use crate::names::{Name, NameLevel};
use crate::trash::{Level, Trash};

/// The namespace property kept in `schemas.comment`, not in `properties` (Spark's `COMMENT ON NAMESPACE`).
pub const COMMENT_PROPERTY: &str = "comment";

/// Candidates a list reads per statement, whatever the page size (`api.md` item 3's lists by visibility).
pub const LIST_ROUND: i64 = 250;
/// Statements a list reads at most per page. A page not full by then ends short: with a token after its last
/// returned row, or, when it returned none, without a token and with [`Page::truncated`] set (the Iceberg form of
/// `api.md` item 3's bound).
pub const LIST_ROUNDS: usize = 4;

/// SQLSTATE of a unique violation.
const UNIQUE_VIOLATION: &str = "23505";

/// A workspace named in a warehouse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceLookup {
    /// A live workspace of the name.
    Live {
        /// Its id.
        id: Uuid,
    },
    /// The name was this workspace's until a rename less than 90 days ago. Only a caller who can see the
    /// workspace gets [`IcebergError::WarehouseRenamed`]; anyone else gets the plain `404`.
    Renamed {
        /// The workspace's id.
        id: Uuid,
        /// Its name now.
        name: String,
    },
    /// No workspace has or had the name.
    Absent,
}

/// Finds the workspace of a warehouse, in a transaction of the organization's root.
///
/// # Errors
/// The store failed.
pub async fn resolve_workspace(
    conn: &mut PgConnection,
    workspace: &str,
) -> Result<WorkspaceLookup, sqlx::Error> {
    let Some(name) = Name::lookup(workspace) else {
        return Ok(WorkspaceLookup::Absent);
    };
    let live: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM workspaces WHERE name_key = $1 AND deleted_at IS NULL AND state = 'active'",
    )
    .bind(&name.key)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(id) = live {
        return Ok(WorkspaceLookup::Live { id });
    }
    let renamed: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT w.id, w.name FROM workspace_old_names o \
         JOIN workspaces w ON w.org_id = o.org_id AND w.id = o.renamed_workspace_id \
         WHERE o.name_key = $1 AND o.until > now() AND w.deleted_at IS NULL AND w.state = 'active'",
    )
    .bind(&name.key)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(renamed.map_or(WorkspaceLookup::Absent, |(id, name)| {
        WorkspaceLookup::Renamed { id, name }
    }))
}

/// Whether the transaction's workspace is live: not deleted and `active` (the warehouse's rule of
/// [`resolve_workspace`], for a call that names the workspace by id).
///
/// # Errors
/// The store failed.
pub async fn workspace_live(conn: &mut PgConnection, id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM workspaces WHERE id = $1 AND deleted_at IS NULL AND state = 'active')",
    )
    .bind(id)
    .fetch_one(&mut *conn)
    .await
}

/// The name of the organization's workspace `id`, and whether it is not deleted; `None` when it has no such workspace.
///
/// # Errors
/// The store failed.
pub async fn workspace_named(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> Result<Option<(String, bool)>, sqlx::Error> {
    sqlx::query_as("SELECT name, deleted_at IS NULL FROM workspaces WHERE org_id = $1 AND id = $2")
        .bind(org_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
}

/// A live catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogRow {
    /// Its id: the warehouse's `prefix`.
    pub id: Uuid,
    /// Its name.
    pub name: String,
    /// `managed`, `external`, `foreign`, `system` or `shared_in`.
    pub kind: String,
    /// `workspace`, `users`, `admin`, `system` for the defaults.
    pub role: Option<String>,
    /// Its owner.
    pub owner_id: Uuid,
}

impl CatalogRow {
    /// The `system` catalog takes no write. When `foreign` and `shared_in` catalogs are made, a namespace create
    /// in them must not write a `schemas` row either: this check widens then.
    #[must_use]
    pub fn read_only(&self) -> bool {
        self.kind == "system"
    }
}

macro_rules! catalog_columns {
    () => {
        "id, name, kind, role, owner_id"
    };
}

fn catalog_row(row: &sqlx::postgres::PgRow) -> Result<CatalogRow, sqlx::Error> {
    Ok(CatalogRow {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        kind: row.try_get("kind")?,
        role: row.try_get("role")?,
        owner_id: row.try_get("owner_id")?,
    })
}

/// Finds a live catalog of the transaction's workspace by name or alias (`me` the `users` catalog).
///
/// # Errors
/// The store failed.
pub async fn resolve_catalog(
    conn: &mut PgConnection,
    catalog: &CatalogRef,
) -> Result<Option<CatalogRow>, sqlx::Error> {
    let row = match catalog {
        CatalogRef::Workspace | CatalogRef::Me => {
            let role = if *catalog == CatalogRef::Workspace {
                "workspace"
            } else {
                "users"
            };
            sqlx::query(concat!(
                "SELECT ",
                catalog_columns!(),
                " FROM catalogs WHERE role = $1 AND deleted_at IS NULL"
            ))
            .bind(role)
            .fetch_optional(&mut *conn)
            .await?
        }
        CatalogRef::Named(name) => {
            let Some(name) = Name::lookup(name) else {
                return Ok(None);
            };
            sqlx::query(concat!(
                "SELECT ",
                catalog_columns!(),
                " FROM catalogs WHERE name_key = $1 AND deleted_at IS NULL"
            ))
            .bind(&name.key)
            .fetch_optional(&mut *conn)
            .await?
        }
    };
    row.as_ref().map(catalog_row).transpose()
}

/// Finds a live catalog of the transaction's workspace by id (the `prefix` of every call after `getConfig`).
///
/// # Errors
/// The store failed.
pub async fn catalog_by_id(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<CatalogRow>, sqlx::Error> {
    let row = sqlx::query(concat!(
        "SELECT ",
        catalog_columns!(),
        " FROM catalogs WHERE id = $1 AND deleted_at IS NULL"
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(catalog_row).transpose()
}

/// Creates a managed catalog of the writer's workspace, owned by the writer, with no role and no storage location
/// of its own (its tables go under the workspace's managed root). The sample install's catalog (AO1-5); the
/// person's `POST /catalogs` is CT-T6. A live catalog of the same name key is [`IcebergError::CatalogExists`].
///
/// # Errors
///
/// A name `Name::new` refuses, the name taken, or the database.
pub async fn create_managed_catalog(
    conn: &mut PgConnection,
    writer: Writer,
    name: &str,
) -> Result<CatalogRow, IcebergError> {
    let name = Name::new(NameLevel::Catalog, name)?;
    let created = sqlx::query(concat!(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, $4, 'managed', $5, $5) RETURNING ",
        catalog_columns!()
    ))
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(&name.name)
    .bind(&name.key)
    .bind(writer.principal)
    .fetch_one(&mut *conn)
    .await;
    match created {
        Ok(row) => Ok(catalog_row(&row)?),
        Err(e) if is_unique_violation(&e) => Err(IcebergError::CatalogExists(name.name)),
        Err(e) => Err(e.into()),
    }
}

/// A live schema: an Iceberg namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaRow {
    /// Its id.
    pub id: Uuid,
    /// Its catalog.
    pub catalog_id: Uuid,
    /// Its name.
    pub name: String,
    /// Its key.
    pub name_key: String,
    /// Its owner.
    pub owner_id: Uuid,
    /// The person whose schema it is.
    pub personal_of: Option<Uuid>,
    /// Its properties, the comment as [`COMMENT_PROPERTY`].
    pub properties: BTreeMap<String, String>,
}

macro_rules! schema_columns {
    () => {
        "id, catalog_id, name, name_key, owner_id, personal_of, properties::text AS properties, comment"
    };
}

fn schema_row(row: &sqlx::postgres::PgRow) -> Result<SchemaRow, sqlx::Error> {
    let mut properties = properties_of(&row.try_get::<String, _>("properties")?)?;
    if let Some(comment) = row.try_get::<Option<String>, _>("comment")? {
        properties.insert(COMMENT_PROPERTY.to_owned(), comment);
    }
    Ok(SchemaRow {
        id: row.try_get("id")?,
        catalog_id: row.try_get("catalog_id")?,
        name: row.try_get("name")?,
        name_key: row.try_get("name_key")?,
        owner_id: row.try_get("owner_id")?,
        personal_of: row.try_get("personal_of")?,
        properties,
    })
}

/// A `properties` object as strings: a value of another JSON type is answered as its JSON text.
fn properties_of(text: &str) -> Result<BTreeMap<String, String>, sqlx::Error> {
    let object: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(text).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
    Ok(object
        .into_iter()
        .map(|(k, v)| match v {
            serde_json::Value::String(s) => (k, s),
            other => (k, other.to_string()),
        })
        .collect())
}

fn properties_json(properties: &BTreeMap<String, String>) -> Result<String, sqlx::Error> {
    serde_json::to_string(properties).map_err(|e| sqlx::Error::Encode(Box::new(e)))
}

/// One page of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<T> {
    /// The visible rows of the page, in key order.
    pub items: Vec<T>,
    /// The token of the next page.
    pub next: Option<String>,
    /// The bound of [`LIST_ROUNDS`] ended the list before a visible row was found: the answer is final although
    /// candidates may follow. The route logs and counts it.
    pub truncated: bool,
}

impl<T> Page<T> {
    /// The page of a caller who sees nothing below the object: complete, not cut.
    pub(crate) fn empty() -> Self {
        Self {
            items: Vec::new(),
            next: None,
            truncated: false,
        }
    }
}

/// Fills a page from rounds of candidates in key order (`api.md` item 3): at most [`LIST_ROUNDS`] rounds of
/// [`LIST_ROUND`]; a token only after a returned row, and only when another visible row follows or the bound ended the
/// search for one, so hidden rows behind a full page do not show.
pub(crate) async fn paged<T, F>(
    conn: &mut PgConnection,
    scope: Uuid,
    after: Option<String>,
    size: usize,
    visible: &(dyn Fn(&T) -> bool + Sync),
    key: impl Fn(&T) -> &str,
    mut round: F,
) -> Result<Page<T>, sqlx::Error>
where
    F: for<'c> FnMut(
        &'c mut PgConnection,
        Option<String>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<T>, sqlx::Error>> + Send + 'c>,
    >,
{
    let token = |last: &T| {
        PageToken {
            scope,
            after: key(last).to_owned(),
        }
        .encode()
    };
    let mut items: Vec<T> = Vec::new();
    let mut position = after;
    for _ in 0..LIST_ROUNDS {
        let candidates = round(conn, position.clone()).await?;
        let full_round = candidates.len() == usize::try_from(LIST_ROUND).unwrap_or(usize::MAX);
        for candidate in candidates {
            position = Some(key(&candidate).to_owned());
            if !visible(&candidate) {
                continue;
            }
            if items.len() == size {
                return Ok(Page {
                    next: items.last().map(token),
                    items,
                    truncated: false,
                });
            }
            items.push(candidate);
        }
        if !full_round {
            return Ok(Page {
                items,
                next: None,
                truncated: false,
            });
        }
    }
    // The bound: the page ends as it is, with a token only after a returned row (a token never holds a hidden row's
    // key); with none returned it is final and marked truncated.
    let next = items.last().map(token);
    let truncated = next.is_none();
    Ok(Page {
        items,
        next,
        truncated,
    })
}

/// A round of [`list_schemas`]: `$1` the catalog, `$2` the key to go on after, `$3` the round's rows. `$only` is the
/// filter of [`Children::Only`], a statement of its own so that each keeps a plan that fits it.
macro_rules! list_schemas_sql {
    ($only:literal) => {
        concat!(
            "SELECT ",
            schema_columns!(),
            " FROM schemas \
             WHERE catalog_id = $1 AND deleted_at IS NULL AND NOT starts_with(name_key, '__') ",
            $only,
            " AND ($2::text IS NULL OR name_key COLLATE \"C\" > $2 COLLATE \"C\") \
             ORDER BY name_key COLLATE \"C\" LIMIT $3"
        )
    };
}

/// Every schema of the catalog.
#[doc(hidden)]
pub const LIST_SCHEMAS: &str = list_schemas_sql!("");

/// The schemas with an id of `$4`, and those `$5` owns.
#[doc(hidden)]
pub const LIST_ONLY_SCHEMAS: &str = list_schemas_sql!("AND (id = ANY($4) OR owner_id = $5)");

/// What a list binds for [`Children::Only`].
pub(crate) fn only(reads: &Children) -> Option<(Vec<Uuid>, Option<Uuid>)> {
    match reads {
        Children::Only { ids, owner } => Some((ids.clone(), *owner)),
        Children::All | Children::None => None,
    }
}

/// A page of the catalog's live, unhidden schemas after `after` (a key), filtered by `visible`. Only the rows of
/// `reads` are read, so the bound counts none that the caller cannot see for want of any grant.
///
/// # Errors
/// The store failed.
pub async fn list_schemas(
    conn: &mut PgConnection,
    catalog_id: Uuid,
    after: Option<String>,
    size: usize,
    reads: &Children,
    visible: &(dyn Fn(&SchemaRow) -> bool + Sync),
) -> Result<Page<SchemaRow>, sqlx::Error> {
    if *reads == Children::None {
        return Ok(Page::empty());
    }
    let only = only(reads);
    paged(
        conn,
        catalog_id,
        after,
        size,
        visible,
        |s| s.name_key.as_str(),
        move |conn, position| {
            let only = only.clone();
            Box::pin(async move {
                let sql = if only.is_some() {
                    LIST_ONLY_SCHEMAS
                } else {
                    LIST_SCHEMAS
                };
                let mut query = sqlx::query(sql)
                    .bind(catalog_id)
                    .bind(position)
                    .bind(LIST_ROUND);
                if let Some((ids, owner)) = only {
                    query = query.bind(ids).bind(owner);
                }
                let rows = query.fetch_all(&mut *conn).await?;
                rows.iter().map(schema_row).collect()
            })
        },
    )
    .await
}

/// The catalog's live, unhidden schema of the name.
///
/// # Errors
/// The store failed.
pub async fn find_schema(
    conn: &mut PgConnection,
    catalog_id: Uuid,
    name: &str,
) -> Result<Option<SchemaRow>, sqlx::Error> {
    let Some(name) = Name::lookup(name) else {
        return Ok(None);
    };
    let row = sqlx::query(concat!(
        "SELECT ", schema_columns!(), " FROM schemas \
         WHERE catalog_id = $1 AND name_key = $2 AND deleted_at IS NULL AND NOT starts_with(name_key, '__')"
    ))
    .bind(catalog_id)
    .bind(&name.key)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(schema_row).transpose()
}

/// Locks the catalog's row while it is live (`FOR SHARE`), so a drop of it waits for this transaction.
///
/// # Errors
/// [`IcebergError::NoSuchWarehouse`] when it was dropped meanwhile; the store failed.
pub async fn lock_live_catalog(
    conn: &mut PgConnection,
    catalog: &CatalogRow,
) -> Result<(), IcebergError> {
    let live: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM catalogs WHERE id = $1 AND deleted_at IS NULL FOR SHARE",
    )
    .bind(catalog.id)
    .fetch_optional(&mut *conn)
    .await?;
    live.map(|_| ())
        .ok_or_else(|| IcebergError::NoSuchWarehouse(catalog.name.clone()))
}

/// Locks the schema's row while it is live (`FOR SHARE`), so a drop of it waits for this transaction and then
/// counts what was written under it.
///
/// # Errors
/// [`IcebergError::NoSuchNamespace`] when it was dropped meanwhile; the store failed.
pub async fn lock_live_schema(
    conn: &mut PgConnection,
    schema: &SchemaRow,
) -> Result<(), IcebergError> {
    let live: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM schemas WHERE id = $1 AND deleted_at IS NULL FOR SHARE")
            .bind(schema.id)
            .fetch_optional(&mut *conn)
            .await?;
    live.map(|_| ())
        .ok_or_else(|| IcebergError::NoSuchNamespace(schema.name.clone()))
}

/// Refuses U+0000 in client text bound for `text` or `jsonb`.
pub(crate) fn no_nul<'a>(
    what: &str,
    texts: impl IntoIterator<Item = &'a String>,
) -> Result<(), IcebergError> {
    if texts.into_iter().any(|t| t.contains('\0')) {
        return Err(IcebergError::BadRequest(format!("{what} hold no U+0000")));
    }
    Ok(())
}

/// Who asks, for the rows a write makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Writer {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The principal: owner and creator of what it makes, `deleted_by` of what it drops.
    pub principal: Uuid,
}

/// Creates a schema (Iceberg `createNamespace`) under a lock of the live catalog. The name passes's create
/// check. A `NamespaceExists` refusal leaves the transaction aborted (module doc).
///
/// # Errors
/// [`IcebergError::ReadOnlyCatalog`] in `system`; [`IcebergError::BadName`]; [`IcebergError::BadRequest`] for
/// U+0000 in a property; [`IcebergError::NoSuchWarehouse`] when the catalog was dropped meanwhile;
/// [`IcebergError::NamespaceExists`] when a live schema has the key; the store failed.
pub async fn create_schema(
    conn: &mut PgConnection,
    writer: Writer,
    catalog: &CatalogRow,
    name: &str,
    mut properties: BTreeMap<String, String>,
) -> Result<SchemaRow, IcebergError> {
    if catalog.read_only() {
        return Err(IcebergError::ReadOnlyCatalog);
    }
    let name = Name::new(NameLevel::Schema, name)?;
    no_nul("property keys", properties.keys())?;
    no_nul("property values", properties.values())?;
    lock_live_catalog(conn, catalog).await?;
    let comment = properties.remove(COMMENT_PROPERTY);
    let created = sqlx::query(concat!(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, properties, comment, \
         created_by) VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $6, $7::text::jsonb, $8, $6) \
         RETURNING ", schema_columns!()
    ))
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(catalog.id)
    .bind(&name.name)
    .bind(&name.key)
    .bind(writer.principal)
    .bind(properties_json(&properties)?)
    .bind(comment)
    .fetch_one(&mut *conn)
    .await;
    match created {
        Ok(row) => Ok(schema_row(&row)?),
        Err(e) if is_unique_violation(&e) => Err(IcebergError::NamespaceExists(name.name)),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn is_unique_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some(UNIQUE_VIOLATION))
}

/// Sets and removes a schema's properties (Iceberg `updateProperties`) in one statement on the row.
///
/// # Errors
/// [`IcebergError::ReadOnlyCatalog`] in `system`; [`IcebergError::UpdatedAndRemoved`] when a key is in both
/// lists (the specification's `422`); [`IcebergError::BadRequest`] for U+0000 in a key or value;
/// [`IcebergError::NoSuchNamespace`] when the schema went meanwhile; the store failed.
pub async fn update_schema_properties(
    conn: &mut PgConnection,
    catalog: &CatalogRow,
    schema: &SchemaRow,
    mut updates: BTreeMap<String, String>,
    removals: Vec<String>,
) -> Result<UpdateNamespacePropertiesResponse, IcebergError> {
    if catalog.read_only() {
        return Err(IcebergError::ReadOnlyCatalog);
    }
    no_nul("property keys", updates.keys().chain(removals.iter()))?;
    no_nul("property values", updates.values())?;
    let mut both: Vec<String> = removals
        .iter()
        .filter(|k| updates.contains_key(*k))
        .cloned()
        .collect();
    if !both.is_empty() {
        both.sort();
        both.dedup();
        return Err(IcebergError::UpdatedAndRemoved(both));
    }
    let mut removed = Vec::new();
    let mut missing = Vec::new();
    for key in removals {
        if schema.properties.contains_key(&key) {
            removed.push(key);
        } else {
            missing.push(key);
        }
    }
    removed.sort();
    removed.dedup();
    missing.sort();
    missing.dedup();
    let updated: Vec<String> = updates.keys().cloned().collect();
    // The comment lives in its own column: set, removed or kept.
    let comment_set = updates.remove(COMMENT_PROPERTY);
    let comment_removed = removed.iter().any(|k| k == COMMENT_PROPERTY);
    let plain_removed: Vec<&String> = removed.iter().filter(|k| *k != COMMENT_PROPERTY).collect();
    let done = sqlx::query(
        "UPDATE schemas SET properties = (properties - $2::text[]) || $3::text::jsonb, \
         comment = CASE WHEN $4::text IS NOT NULL THEN $4 WHEN $5 THEN NULL ELSE comment END, \
         updated_at = now(), version = version + 1 \
         WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(schema.id)
    .bind(plain_removed)
    .bind(properties_json(&updates)?)
    .bind(comment_set)
    .bind(comment_removed)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 0 {
        return Err(IcebergError::NoSuchNamespace(schema.name.clone()));
    }
    Ok(UpdateNamespacePropertiesResponse {
        updated,
        removed,
        missing: Some(missing),
    })
}

/// The version of a live schema's row, for the event of a write the transaction holds its row for.
pub(crate) async fn schema_version(conn: &mut PgConnection, id: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT version FROM schemas WHERE id = $1")
        .bind(id)
        .fetch_one(conn)
        .await
}

/// Drops an empty schema to the trash (soft, `purge_after` fixed at the drop from `trash_micros`); answers the
/// row's version after it.
///
/// # Errors
/// [`IcebergError::ReadOnlyCatalog`] in `system`; [`IcebergError::NamespaceNotEmpty`] while a live object is in
/// it, staged creates and hidden (`__`) objects included, so a namespace whose table list is empty can answer
/// this until a stage expires; [`IcebergError::NoSuchNamespace`] when it went meanwhile; the store failed.
pub async fn drop_schema(
    conn: &mut PgConnection,
    writer: Writer,
    catalog: &CatalogRow,
    schema: &SchemaRow,
    trash_micros: i64,
) -> Result<i64, IcebergError> {
    if catalog.read_only() {
        return Err(IcebergError::ReadOnlyCatalog);
    }
    // The row lock first. A writer that took `lock_live_schema` (or inserted under the key) before it makes this
    // wait and is then counted; a writer after it waits for this drop and finds the schema gone.
    let locked: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM schemas WHERE id = $1 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(schema.id)
    .fetch_optional(&mut *conn)
    .await?;
    if locked.is_none() {
        return Err(IcebergError::NoSuchNamespace(schema.name.clone()));
    }
    let occupied: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM objects WHERE schema_id = $1 AND deleted_at IS NULL)",
    )
    .bind(schema.id)
    .fetch_one(&mut *conn)
    .await?;
    if occupied {
        return Err(IcebergError::NamespaceNotEmpty(schema.name.clone()));
    }
    Ok(sqlx::query_scalar(
        "UPDATE schemas SET deleted_at = now(), deleted_by = $3, purge_after = now() + $2 * interval '1 microsecond', \
         updated_at = now(), version = version + 1 WHERE id = $1 RETURNING version",
    )
    .bind(schema.id)
    .bind(trash_micros)
    .bind(writer.principal)
    .fetch_one(&mut *conn)
    .await?)
}

/// A live Iceberg table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableRow {
    /// The object's id.
    pub id: Uuid,
    /// Its schema.
    pub schema_id: Uuid,
    /// Its name.
    pub name: String,
    /// Its key.
    pub name_key: String,
    /// Its owner.
    pub owner_id: Uuid,
    /// The table's folder.
    pub location: String,
    /// The current metadata file; `None` before the first commit.
    pub metadata_location: Option<String>,
    /// Bumped by a row filter or column mask change.
    pub policy_version: i64,
    /// A managed table (dropped to the trash) or an external one (only the row goes).
    pub managed: bool,
}

macro_rules! table_columns {
    () => {
        "o.id, o.schema_id, o.name, o.name_key, o.owner_id, t.location, t.metadata_location, t.policy_version, \
         t.managed"
    };
}

/// The live, committed Iceberg tables: staged creates and other formats are not on this surface.
macro_rules! table_from {
    () => {
        "FROM objects o JOIN tables t ON t.object_id = o.id AND t.org_id = o.org_id \
                          AND t.workspace_id = o.workspace_id \
                          WHERE o.kind = 'table' AND o.state = 'live' AND o.deleted_at IS NULL \
                            AND t.format = 'iceberg' AND NOT starts_with(o.name_key, '__')"
    };
    // Also the helper table of an AUTO CDC dataset, which the database shows only to a run that may use it.
    (with helpers) => {
        "FROM objects o JOIN tables t ON t.object_id = o.id AND t.org_id = o.org_id \
                          AND t.workspace_id = o.workspace_id \
                          WHERE o.kind = 'table' AND o.state = 'live' AND o.deleted_at IS NULL \
                            AND t.format = 'iceberg' \
                            AND (o.helper_of IS NOT NULL OR NOT starts_with(o.name_key, '__'))"
    };
}

fn table_row(row: &sqlx::postgres::PgRow) -> Result<TableRow, sqlx::Error> {
    Ok(TableRow {
        id: row.try_get("id")?,
        schema_id: row.try_get("schema_id")?,
        name: row.try_get("name")?,
        name_key: row.try_get("name_key")?,
        owner_id: row.try_get("owner_id")?,
        location: row.try_get("location")?,
        metadata_location: row.try_get("metadata_location")?,
        policy_version: row.try_get("policy_version")?,
        managed: row.try_get("managed")?,
    })
}

/// The live, committed Iceberg table with this id, whatever lies above it.
///
/// # Errors
/// The store failed.
pub async fn table_by_id(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<TableRow>, sqlx::Error> {
    sqlx::query(concat!(
        "SELECT ",
        table_columns!(),
        " ",
        table_from!(),
        " AND o.id = $1"
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .as_ref()
    .map(table_row)
    .transpose()
}

/// The live, committed Iceberg table with this id in an active workspace, also one with an internal name (`__...`), and
/// the names of its catalog and schema, which are not in the trash either.
///
/// # Errors
/// The store failed.
pub async fn committable(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<(TableRow, [String; 2])>, sqlx::Error> {
    let row = sqlx::query(concat!(
        "SELECT ",
        table_columns!(),
        ", c.name AS catalog_name, s.name AS schema_name FROM objects o \
         JOIN tables t ON t.object_id = o.id AND t.org_id = o.org_id AND t.workspace_id = o.workspace_id \
         JOIN schemas s ON s.org_id = o.org_id AND s.workspace_id = o.workspace_id AND s.id = o.schema_id \
         JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id \
         JOIN workspaces w ON w.org_id = o.org_id AND w.id = o.workspace_id \
         WHERE o.id = $1 AND o.kind = 'table' AND o.state = 'live' AND t.format = 'iceberg' \
           AND o.deleted_at IS NULL AND s.deleted_at IS NULL AND c.deleted_at IS NULL \
           AND w.deleted_at IS NULL AND w.state = 'active'"
    ))
    .bind(id)
    .fetch_optional(conn)
    .await?;
    row.map(|row| {
        let names = [row.try_get("catalog_name")?, row.try_get("schema_name")?];
        Ok((table_row(&row)?, names))
    })
    .transpose()
}

/// A round of [`list_tables`]: `$1` the schema, `$2` the key to go on after, `$3` the round's rows, `$4` the branch.
macro_rules! list_tables_sql {
    ($only:literal) => {
        concat!(
            "SELECT ", table_columns!(), " ", table_from!(), " AND o.schema_id = $1 ", $only,
            " AND ($4::uuid IS NULL OR EXISTS (SELECT 1 FROM branch_tables b \
                    WHERE b.org_id = o.org_id AND b.workspace_id = o.workspace_id AND b.branch_id = $4 \
                      AND b.table_id = o.id)) \
               AND ($2::text IS NULL OR o.name_key COLLATE \"C\" > $2 COLLATE \"C\") \
             ORDER BY o.name_key COLLATE \"C\" LIMIT $3"
        )
    };
}

/// Every Iceberg table of the schema.
#[doc(hidden)]
pub const LIST_TABLES: &str = list_tables_sql!("");

/// The Iceberg tables with an id of `$5`, and those `$6` owns.
#[doc(hidden)]
pub const LIST_ONLY_TABLES: &str = list_tables_sql!("AND (o.id = ANY($5) OR o.owner_id = $6)");

/// A page of a schema's Iceberg tables after `after` (a key), filtered by `visible`; with `branch`, only
/// those the branch holds. Only the rows of `reads` are read, as in [`list_schemas`].
///
/// # Errors
/// The store failed.
pub async fn list_tables(
    conn: &mut PgConnection,
    schema_id: Uuid,
    branch: Option<Uuid>,
    after: Option<String>,
    size: usize,
    reads: &Children,
    visible: &(dyn Fn(&TableRow) -> bool + Sync),
) -> Result<Page<TableRow>, sqlx::Error> {
    if *reads == Children::None {
        return Ok(Page::empty());
    }
    let only = only(reads);
    paged(
        conn,
        schema_id,
        after,
        size,
        visible,
        |t| t.name_key.as_str(),
        move |conn, position| {
            let only = only.clone();
            Box::pin(async move {
                let sql = if only.is_some() {
                    LIST_ONLY_TABLES
                } else {
                    LIST_TABLES
                };
                let mut query = sqlx::query(sql)
                    .bind(schema_id)
                    .bind(position)
                    .bind(LIST_ROUND)
                    .bind(branch);
                if let Some((ids, owner)) = only {
                    query = query.bind(ids).bind(owner);
                }
                let rows = query.fetch_all(&mut *conn).await?;
                rows.iter().map(table_row).collect()
            })
        },
    )
    .await
}

/// The schema's live Iceberg table of the name; the helper of an AUTO CDC dataset only in a transaction of a run that
/// may use it ([`helpers`]).
///
/// # Errors
/// The store failed.
pub async fn find_table(
    conn: &mut PgConnection,
    schema_id: Uuid,
    name: &str,
) -> Result<Option<TableRow>, sqlx::Error> {
    let Some(name) = Name::lookup(name) else {
        return Ok(None);
    };
    let row = sqlx::query(concat!(
        "SELECT ",
        table_columns!(),
        " ",
        table_from!(with helpers),
        " AND o.schema_id = $1 AND o.name_key = $2"
    ))
    .bind(schema_id)
    .bind(&name.key)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(table_row).transpose()
}

/// A live table with the schema and the catalog it is in.
#[derive(Debug, Clone)]
pub struct PlacedTable {
    /// The catalog.
    pub catalog: CatalogRow,
    /// The schema.
    pub schema: SchemaRow,
    /// The table.
    pub table: TableRow,
}

/// The live Iceberg tables of these ids, each with its schema and catalog, in no set order. An id of nothing, of a
/// dropped table, or of a table whose schema or catalog is dropped is left out.
///
/// # Errors
/// The store failed.
pub async fn tables_by_ids(
    conn: &mut PgConnection,
    ids: &[Uuid],
) -> Result<Vec<PlacedTable>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let tables = sqlx::query(concat!(
        "SELECT ",
        table_columns!(),
        " ",
        table_from!(),
        " AND o.id = ANY($1)"
    ))
    .bind(ids)
    .fetch_all(&mut *conn)
    .await?;
    let tables = tables
        .iter()
        .map(table_row)
        .collect::<Result<Vec<_>, _>>()?;
    let ids: Vec<Uuid> = tables.iter().map(|t| t.schema_id).collect();
    let rows = sqlx::query(concat!(
        "SELECT ",
        schema_columns!(),
        " FROM schemas \
         WHERE id = ANY($1) AND deleted_at IS NULL AND NOT starts_with(name_key, '__')"
    ))
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?;
    let schemas = rows
        .iter()
        .map(|row| schema_row(row).map(|s| (s.id, s)))
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let ids: Vec<Uuid> = schemas.values().map(|s| s.catalog_id).collect();
    let rows = sqlx::query(concat!(
        "SELECT ",
        catalog_columns!(),
        " FROM catalogs WHERE id = ANY($1) AND deleted_at IS NULL"
    ))
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?;
    let catalogs = rows
        .iter()
        .map(|row| catalog_row(row).map(|c| (c.id, c)))
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    Ok(tables
        .into_iter()
        .filter_map(|table| {
            let schema = schemas.get(&table.schema_id)?.clone();
            let catalog = catalogs.get(&schema.catalog_id)?.clone();
            Some(PlacedTable {
                catalog,
                schema,
                table,
            })
        })
        .collect())
}

/// The comment stored on a live object, or none.
///
/// # Errors
/// The store failed.
pub async fn object_comment(
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    let comment: Option<Option<String>> =
        sqlx::query_scalar("SELECT comment FROM objects WHERE id = $1 AND deleted_at IS NULL")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
    Ok(comment.flatten())
}

/// What the next commit of a table is named by, and whether the table is `reconciling`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NextCommit {
    /// The version the commit makes.
    pub version: i64,
    /// A new id for its metadata file.
    pub file_id: Uuid,
    /// The table is `reconciling` after a restore of the catalog.
    pub reconciling: bool,
}

/// The table's next commit; `None` when the table went.
///
/// # Errors
/// The store failed.
pub async fn next_commit(
    conn: &mut PgConnection,
    table_id: Uuid,
) -> Result<Option<NextCommit>, sqlx::Error> {
    let row: Option<(i64, Uuid, bool)> = sqlx::query_as(
        "SELECT coalesce(metadata_version, 0) + 1, gen_random_uuid(), reconciling FROM tables WHERE object_id = $1",
    )
    .bind(table_id)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|(version, file_id, reconciling)| NextCommit {
        version,
        file_id,
        reconciling,
    }))
}

/// How long a staged create waits for its first commit.
pub const STAGE_SECONDS: i64 = 24 * 3600;

/// A staged create: the rows of a table before its first commit (`state = 'staged'`, no `metadata_location`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedTable {
    /// The object's id.
    pub id: Uuid,
    /// Its name.
    pub name: String,
    /// Its key.
    pub name_key: String,
    /// Who staged it, its owner.
    pub owner_id: Uuid,
    /// The table's Iceberg `table-uuid`.
    pub table_uuid: Uuid,
    /// The table's folder.
    pub location: String,
}

/// A managed table's folder: `<root>o/<org>/w/<ws>/c/<catalog>/t/<id>`, or
/// `<root>o/<org>/w/<ws>/users/<principal>/t/<id>` in a personal schema. Ids only, so a rename moves nothing. `root`
/// ends with `/`; the folder does not.
#[must_use]
pub fn managed_folder(root: &str, writer: Writer, schema: &SchemaRow, table_id: Uuid) -> String {
    let base = format!("{root}o/{}/w/{}", writer.org_id, writer.workspace_id);
    match schema.personal_of {
        Some(person) => format!("{base}/users/{person}/t/{table_id}"),
        None => format!("{base}/c/{}/t/{table_id}", schema.catalog_id),
    }
}

/// Stages a managed Iceberg table (Iceberg `createTable`, before its first commit) under a lock of the live schema:
/// the `objects` row (`staged`, expiring after [`STAGE_SECONDS`]) and the `tables` row with its folder under `root`
/// and a new `table-uuid`. The name passes's create check. The live-name index counts a stage, so a second create of
/// the name is `TableExists` until the first commits or is swept, an expired stage too. A `TableExists` refusal
/// leaves the transaction aborted (module doc).
///
/// `run` is the run of a pipeline that creates it, if one does: only such a run creates the helper of an AUTO CDC
/// dataset ([`helpers`]), and only of one that its pipeline fills.
///
/// # Errors
/// [`IcebergError::ReadOnlyCatalog`] in `system`; [`IcebergError::BadName`]; [`IcebergError::NoSuchNamespace`]
/// when the schema was dropped meanwhile; [`IcebergError::TableExists`] when a live or staged relation of the
/// schema has the key; the store failed.
pub async fn stage_table(
    conn: &mut PgConnection,
    writer: Writer,
    catalog: &CatalogRow,
    schema: &SchemaRow,
    name: &str,
    root: &str,
    run: Option<&PipelineRun>,
) -> Result<StagedTable, IcebergError> {
    if catalog.read_only() {
        return Err(IcebergError::ReadOnlyCatalog);
    }
    // Before the lock, so that a bad name is refused as such. A name with the helpers' prefix is a reserved one, unless
    // the run fills the target that it names.
    let checked = Name::new(NameLevel::Object, name);
    if run.is_none() {
        checked.clone()?;
    }
    lock_live_schema(conn, schema).await?;
    let (name, helper_of) = match helpers::named(conn, schema, name, run).await? {
        Some((name, target)) => (name, Some(target)),
        None => (checked?, None),
    };
    let staged: Result<Uuid, sqlx::Error> = sqlx::query_scalar(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
         state, expires_at, created_by, helper_of) VALUES ($1, $2, gen_random_uuid(), $3, 'table', 'relation', $4, \
         $5, $6, 'staged', now() + $7 * interval '1 second', $6, $8) RETURNING id",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(schema.id)
    .bind(&name.name)
    .bind(&name.key)
    .bind(writer.principal)
    .bind(STAGE_SECONDS)
    .bind(helper_of)
    .fetch_one(&mut *conn)
    .await;
    let id = match staged {
        Ok(id) => id,
        Err(e) if is_unique_violation(&e) => {
            return Err(IcebergError::TableExists(format!(
                "{}.{}",
                schema.name, name.name
            )));
        }
        Err(e) => return Err(e.into()),
    };
    let location = managed_folder(root, writer, schema, id);
    let table_uuid: Uuid = sqlx::query_scalar(
        "INSERT INTO tables (org_id, workspace_id, object_id, format, location, table_uuid, managed, created_by) \
         VALUES ($1, $2, $3, 'iceberg', $4, gen_random_uuid(), true, $5) RETURNING table_uuid",
    )
    .bind(writer.org_id)
    .bind(writer.workspace_id)
    .bind(id)
    .bind(&location)
    .bind(writer.principal)
    .fetch_one(&mut *conn)
    .await?;
    Ok(StagedTable {
        id,
        name: name.name,
        name_key: name.key,
        owner_id: writer.principal,
        table_uuid,
        location,
    })
}

/// The schema's unexpired staged Iceberg table of the name: a stage's first commit finds it here.
///
/// # Errors
/// The store failed.
pub async fn find_staged(
    conn: &mut PgConnection,
    schema_id: Uuid,
    name: &str,
) -> Result<Option<StagedTable>, sqlx::Error> {
    let Some(name) = Name::lookup(name) else {
        return Ok(None);
    };
    let row: Option<(Uuid, String, String, Uuid, Option<Uuid>, String)> = sqlx::query_as(
        "SELECT o.id, o.name, o.name_key, o.owner_id, t.table_uuid, t.location FROM objects o JOIN tables t ON t.object_id = o.id \
           AND t.org_id = o.org_id AND t.workspace_id = o.workspace_id \
         WHERE o.schema_id = $1 AND o.name_key = $2 AND o.kind = 'table' AND o.state = 'staged' \
           AND o.deleted_at IS NULL AND o.expires_at > now() AND t.format = 'iceberg' \
           AND t.metadata_location IS NULL AND (o.helper_of IS NOT NULL OR NOT starts_with(o.name_key, '__'))",
    )
    .bind(schema_id)
    .bind(&name.key)
    .fetch_optional(conn)
    .await?;
    Ok(
        row.and_then(|(id, name, name_key, owner_id, table_uuid, location)| {
            table_uuid.map(|table_uuid| StagedTable {
                id,
                name,
                name_key,
                owner_id,
                table_uuid,
                location,
            })
        }),
    )
}

/// Removes a staged create whose first commit failed, so the name is free again; a stage that went live
/// meanwhile is kept. Answers whether a stage was removed.
///
/// # Errors
/// The store failed.
pub async fn unstage(conn: &mut PgConnection, id: Uuid) -> Result<bool, sqlx::Error> {
    let done = sqlx::query("DELETE FROM objects WHERE id = $1 AND state = 'staged'")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Drops a table (Iceberg `dropTable`): a managed one to the trash with `purge_after` fixed now; an external
/// one's rows only, with `trash`'s hooks (its grants go too), its files never touched. `purgeRequested` changes neither: the trash purges a managed table's
/// files after its period, and an external table's files are not ours (the SK3 finding 2: a plain drop never
/// purges). Answers the row's version after it, for an external table's deleted row the next one.
///
/// # Errors
/// [`IcebergError::ReadOnlyCatalog`] in `system`; [`IcebergError::NoSuchTable`] when it went meanwhile; the store
/// failed.
pub async fn drop_table(
    conn: &mut PgConnection,
    trash: &Trash,
    writer: Writer,
    catalog: &CatalogRow,
    table: &TableRow,
    trash_micros: i64,
) -> Result<i64, IcebergError> {
    if catalog.read_only() {
        return Err(IcebergError::ReadOnlyCatalog);
    }
    let version: Option<i64> = if table.managed {
        sqlx::query_scalar(
            "UPDATE objects SET deleted_at = now(), deleted_by = $3, purge_after = now() + $2 * interval '1 microsecond', \
             updated_at = now(), version = version + 1 WHERE id = $1 AND deleted_at IS NULL \
             RETURNING version",
        )
        .bind(table.id)
        .bind(trash_micros)
        .bind(writer.principal)
        .fetch_optional(&mut *conn)
        .await?
    } else {
        sqlx::query_scalar(
            "DELETE FROM objects WHERE id = $1 AND deleted_at IS NULL RETURNING version + 1",
        )
        .bind(table.id)
        .fetch_optional(&mut *conn)
        .await?
    };
    let Some(version) = version else {
        return Err(IcebergError::NoSuchTable(table.name.clone()));
    };
    if !table.managed {
        trash
            .run_hooks(
                conn,
                writer.org_id,
                writer.workspace_id,
                Level::Object,
                &[table.id],
            )
            .await?;
    }
    Ok(version)
}

/// Renames a table, into another schema of the same catalog too (Iceberg `renameTable`), under a lock of the live
/// target schema. The new name passes the create check; the id, and so every grant and edge, stays. Answers
/// the row's version after it. A `TableExists` refusal leaves the transaction aborted (module doc).
///
/// # Errors
/// [`IcebergError::ReadOnlyCatalog`] in `system`; [`IcebergError::BadName`]; [`IcebergError::NoSuchNamespace`]
/// when the target schema is of another catalog or was dropped meanwhile; [`IcebergError::TableExists`] when a
/// live relation of the target schema has the key; [`IcebergError::NoSuchTable`] when the table went meanwhile;
/// the store failed.
pub async fn rename_table(
    conn: &mut PgConnection,
    catalog: &CatalogRow,
    table: &TableRow,
    to_schema: &SchemaRow,
    to_name: &str,
) -> Result<i64, IcebergError> {
    if catalog.read_only() {
        return Err(IcebergError::ReadOnlyCatalog);
    }
    if to_schema.catalog_id != catalog.id {
        return Err(IcebergError::NoSuchNamespace(to_schema.name.clone()));
    }
    let name = Name::new(NameLevel::Object, to_name)?;
    lock_live_schema(conn, to_schema).await?;
    let done: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(
        "UPDATE objects SET schema_id = $2, name = $3, name_key = $4, updated_at = now(), version = version + 1 \
         WHERE id = $1 AND deleted_at IS NULL RETURNING version",
    )
    .bind(table.id)
    .bind(to_schema.id)
    .bind(&name.name)
    .bind(&name.key)
    .fetch_optional(&mut *conn)
    .await;
    match done {
        Ok(Some(version)) => Ok(version),
        Ok(None) => Err(IcebergError::NoSuchTable(table.name.clone())),
        Err(e) if is_unique_violation(&e) => Err(IcebergError::TableExists(format!(
            "{}.{}",
            to_schema.name, name.name
        ))),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_read_back_as_strings() -> Result<(), sqlx::Error> {
        let read = properties_of(r#"{"a":"1","b":2,"c":true,"d":null}"#)?;
        assert_eq!(read.get("a").map(String::as_str), Some("1"));
        assert_eq!(read.get("b").map(String::as_str), Some("2"));
        assert_eq!(read.get("c").map(String::as_str), Some("true"));
        assert_eq!(read.get("d").map(String::as_str), Some("null"));
        assert!(properties_of("[]").is_err());
        Ok(())
    }
}
