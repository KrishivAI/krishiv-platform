// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The JSON bodies of the catalog's platform API (`catalog.md` §11; 0.2 bundle C1, draft): the browse answers the
//! console's catalog pages read (U1, krishiv-platform #174 follows these) and the trash's "Recently deleted" list,
//! `UNDROP` and purge (§10, journey J17 "Recover and copy").
//!
//! Times are RFC 3339 strings and ids the rows' UUIDs as strings, as the rest of the API answers them.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// What a securable of the catalog is: the three containers and the object kinds of §10's table that a person can
/// see in a list. An unknown value is kept as text, so a newer server's kind does not break an older client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecurableKind {
    /// A catalog (`catalogs`).
    Catalog,
    /// A schema (`schemas`).
    Schema,
    /// A table, managed or external.
    Table,
    /// A view.
    View,
    /// A function.
    Function,
    /// A volume, managed or external.
    Volume,
    /// A registered model.
    RegisteredModel,
    /// A metric view.
    MetricView,
}

/// `GET /catalogs` item (§11): a catalog the caller may `USE`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CatalogItem {
    /// The catalog's id.
    pub id: String,
    /// Its name as created (the case kept).
    pub name: String,
    /// `managed` (ours) or `foreign` (a connection's, §5.6).
    pub kind: String,
    /// Its owner's principal id.
    pub owner: String,
    /// The comment, if any.
    pub comment: Option<String>,
    /// When it was created.
    pub created_at: String,
    /// The row's version (`ETag`, TA4.5).
    pub version: i64,
}

/// `GET /catalogs/{cat}/schemas` item (§11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SchemaItem {
    /// The schema's id.
    pub id: String,
    /// The catalog's id.
    pub catalog_id: String,
    /// Its name as created.
    pub name: String,
    /// The principal whose personal schema this is (§4.2), else `null`.
    pub personal_of: Option<String>,
    /// Its owner's principal id.
    pub owner: String,
    /// The comment, if any.
    pub comment: Option<String>,
    /// When it was created.
    pub created_at: String,
    /// The row's version.
    pub version: i64,
}

/// `GET /schemas/{sch}/objects` item and `GET /objects/{id}` answer (§11): any object, its kind-specific fields in
/// `details` (a table's format, location and managed flag; a volume's kind; a view's dialects).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ObjectItem {
    /// The object's id.
    pub id: String,
    /// The schema's id.
    pub schema_id: String,
    /// The kind.
    pub kind: SecurableKind,
    /// Its name as created.
    pub name: String,
    /// The dotted name, `catalog.schema.name`.
    pub full_name: String,
    /// Its owner's principal id.
    pub owner: String,
    /// The comment, if any.
    pub comment: Option<String>,
    /// When it was created.
    pub created_at: String,
    /// When it last changed.
    pub updated_at: String,
    /// The row's version.
    pub version: i64,
    /// The kind's own fields.
    #[schema(value_type = Object)]
    pub details: serde_json::Value,
}

/// `PATCH /objects/{id}` body (§11): a JSON merge patch of the comment. Takes `If-Match`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ObjectPatch {
    /// The new comment; `null` removes it.
    pub comment: Option<String>,
}

/// `GET /lookup?name=` answer (§11, §3.2 alias rules).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LookupAnswer {
    /// The securable's id.
    pub id: String,
    /// Its kind.
    pub kind: SecurableKind,
    /// The dotted name the lookup resolved to (an alias resolved to its target).
    pub full_name: String,
}

/// `GET /tables/{id}/commits` item (§11, §8.3): one row of the table's `commit_log`, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CommitItem {
    /// The commit's sequence number on the table (`commit_log.seq`): the list's order.
    pub id: i64,
    /// The snapshot it made, `null` for a commit that made none (a schema or property change).
    pub snapshot_id: Option<i64>,
    /// When.
    pub committed_at: String,
    /// Who (principal id; the platform's service principal for maintenance).
    pub committed_by: String,
    /// The snapshot's Iceberg operation (`append`, `overwrite`, `delete`, `replace`), from its summary; `null`
    /// without a snapshot.
    pub operation: Option<String>,
    /// The SQL that restores the table to this snapshot (`RESTORE TABLE ... TO VERSION AS OF <snapshot_id>`), for
    /// the console's copy button (ui-1's proposal); `null` without a snapshot.
    pub restore_statement: Option<String>,
}

/// `GET /dropped` item: one soft-deleted securable the caller may undrop (its owner or a workspace admin), as the
/// console's "Recently deleted" and the engine's `SHOW ... DROPPED` (UNDROP-SQL1) show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DroppedObject {
    /// The row's id: what `UNDROP ... WITH ID` and the `:undrop` path take.
    pub id: String,
    /// The kind.
    pub kind: SecurableKind,
    /// The dotted name at the drop.
    pub name: String,
    /// When it was dropped (`deleted_at`).
    pub dropped_at: String,
    /// Who dropped it (principal id), `null` when unknown (a drop before the column existed).
    pub dropped_by: Option<String>,
    /// Their display name, when still a principal of the organization.
    pub dropped_by_name: Option<String>,
    /// Fixed at the drop (§10); `UNDROP` answers `404` from then on.
    pub purge_after: String,
    /// The dropped schema or catalog this went with in one `CASCADE` (same `dropped_at`), so a list can group it;
    /// `null` for the root of a drop.
    pub within: Option<String>,
    /// Objects dropped with it (a schema's or catalog's tree), restored by its `UNDROP` unless past their own
    /// `purge_after`.
    pub children: i64,
    /// Direct grants on it that `UNDROP` brings back.
    pub grants: i64,
    /// A live securable holds the name now: `UNDROP` needs `as_name`.
    pub name_taken: bool,
}

/// `GET /dropped` answer: a TA4.3 page, newest drop first, and the workspace's period.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DroppedList {
    /// The page's rows.
    pub items: Vec<DroppedObject>,
    /// The next page's token, or `null` on the last page.
    pub next_page_token: Option<String>,
    /// The workspace's trash period in days (7 in the open edition, §10).
    pub retention_days: i64,
}

/// `POST /{catalogs|schemas|objects}/{id}:undrop` body.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UndropRequest {
    /// The new last name part, after a `409` for a reused name (`UNDROP ... AS new_name`); `null` keeps the name.
    #[serde(default)]
    pub as_name: Option<String>,
}

/// `POST /{catalogs|schemas|objects}/{id}:undrop` answer: what came back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UndropAnswer {
    /// The securable's id (unchanged by `UNDROP`).
    pub id: String,
    /// Its kind.
    pub kind: SecurableKind,
    /// Its dotted name now.
    pub full_name: String,
    /// Objects restored with it.
    pub restored_children: i64,
    /// Children left in the trash because their own `purge_after` had passed (§10 `CASCADE`).
    pub expired_children: i64,
    /// Direct grants restored.
    pub grants: i64,
    /// The row's version after the undrop.
    pub version: i64,
}
