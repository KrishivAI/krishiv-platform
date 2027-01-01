// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The JSON bodies of the catalog's platform API (0.2 bundle C1, draft): the browse answers the
//! console's catalog pages read (U1, krishiv-platform #174 follows these) and the trash's "Recently deleted" list,
//! `UNDROP` and purge (journey J17 "Recover and copy").
//!
//! Times are RFC 3339 strings and ids the rows' UUIDs as strings, as the rest of the API answers them. An Iceberg
//! snapshot id is a decimal string too: it is 64-bit, and a JSON number loses digits past 2^53 in a browser.
//!
//! **Dotted names** (`full_name`, [`DroppedObject::name`], `GET /lookup?name=`) are written as SQL writes them: a
//! part that is not a plain identifier (letters, digits and `_`, no digit first) stands in backquotes, a backquote
//! in it doubled. A name may hold a `.`, so only this form says where a part ends. `name` fields hold one
//! bare part, never quoted.

use std::collections::BTreeMap;

use krishiv_platform_types::PageToken;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::connections::foreign::ForeignOptions;
use crate::connections::listing::ListedKind;
use crate::connections::object::object_or_null;

/// What a securable of the catalog is: the two containers and every kind of the `objects` table (its `CHECK`; a test
/// compares the two). The list is closed: a new kind is a new value here and in `openapi.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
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
    /// A metric view.
    MetricView,
    /// A materialized view.
    MaterializedView,
    /// A streaming table.
    StreamingTable,
    /// A function.
    Function,
    /// A volume, managed or external.
    Volume,
    /// A registered model.
    RegisteredModel,
    /// A vector index.
    Index,
    /// A `MODEL` (an AI gateway's). Deleted hard, so never in the trash.
    Model,
    /// An `MCP SERVICE`. Deleted hard.
    McpService,
    /// A `SPACE`. Deleted hard.
    Space,
    /// A secret (its name and kind only, never a value). Deleted hard.
    Secret,
}

impl SecurableKind {
    /// The kind as the wire, the `objects` table and an audit record write it.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Catalog => "catalog",
            Self::Schema => "schema",
            Self::Table => "table",
            Self::View => "view",
            Self::MetricView => "metric_view",
            Self::MaterializedView => "materialized_view",
            Self::StreamingTable => "streaming_table",
            Self::Function => "function",
            Self::Volume => "volume",
            Self::RegisteredModel => "registered_model",
            Self::Index => "index",
            Self::Model => "model",
            Self::McpService => "mcp_service",
            Self::Space => "space",
            Self::Secret => "secret",
        }
    }

    /// The kind that [`word`](Self::word) writes as `word`.
    #[must_use]
    pub fn from_word(word: &str) -> Option<Self> {
        [
            Self::Catalog,
            Self::Schema,
            Self::Table,
            Self::View,
            Self::MetricView,
            Self::MaterializedView,
            Self::StreamingTable,
            Self::Function,
            Self::Volume,
            Self::RegisteredModel,
            Self::Index,
            Self::Model,
            Self::McpService,
            Self::Space,
            Self::Secret,
        ]
        .into_iter()
        .find(|k| k.word() == word)
    }
}

/// `parts` as one dotted name (module doc).
#[must_use]
pub fn dotted(parts: &[String]) -> String {
    let quoted: Vec<String> = parts
        .iter()
        .map(|part| {
            let plain = !part.is_empty()
                && !part.starts_with(|c: char| c.is_ascii_digit())
                && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if plain {
                part.clone()
            } else {
                format!("`{}`", part.replace('`', "``"))
            }
        })
        .collect();
    quoted.join(".")
}

/// `GET /catalogs` item: a catalog the caller may `USE`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CatalogItem {
    /// The catalog's id.
    pub id: String,
    /// Its name as created (the case kept).
    pub name: String,
    /// `managed`, `external` (its files at the customer's location), `foreign` (a connection's), `system`, or
    /// `shared_in`.
    pub kind: String,
    /// Its owner's principal id.
    pub owner: String,
    /// The comment, if any.
    pub comment: Option<String>,
    /// When it was created.
    pub created_at: String,
    /// The row's version (`ETag`, TA4.5).
    pub version: i64,
    /// A foreign catalog's connection (`con_…`); `null` for every other kind.
    pub connection: Option<String>,
    /// What a foreign catalog shows and how it reads; `null` for every other kind.
    pub options: Option<ForeignOptions>,
    /// When a foreign catalog was last refreshed; `null` when it never was, and for every other kind.
    pub refreshed_at: Option<String>,
}

/// `GET /catalogs/{cat}/schemas` item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SchemaItem {
    /// The schema's id. A foreign catalog's schema has none, and this is its name in its source.
    pub id: String,
    /// The catalog's id.
    pub catalog_id: String,
    /// Its name as created. The owner, the time and the version of a foreign catalog's schema are its catalog's.
    pub name: String,
    /// The principal whose personal schema this is, else `null`.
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

/// `GET /schemas/{sch}/objects` item and `GET /objects/{id}` answer: any object, its kind-specific fields in
/// `details`: a table's `format`, `location`, `managed` and `stored_bytes`; a volume's `kind` and `versions`; a view's
/// `security`; a function's `language` and `security`. `GET /objects/{id}` adds what takes `READ` on the object: a view's
/// `dialects`; and of a function the `signature` for who may `RUN` it and the `body` for who has `MANAGE`. A snapshot id
/// in `details` is a string.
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
    /// The dotted name, `catalog.schema.name`, quoted as the module doc says.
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
    /// The columns of a table, view, metric view, materialized view or streaming table, in `GET /objects/{id}` only:
    /// absent (not `null`) from lists, for the other kinds, for a caller without `READ` on the object, for a table
    /// that is not Iceberg's, and while the table's metadata file cannot be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub columns: Option<Vec<CatalogColumn>>,
    /// The kind's own fields.
    #[schema(value_type = Object)]
    pub details: serde_json::Value,
}

/// One column of [`ObjectItem::columns`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CatalogColumn {
    /// Its name as created.
    pub name: String,
    /// Its type as Spark SQL writes it (`decimal(10,2)`, `array<string>`).
    #[serde(rename = "type")]
    pub data_type: String,
    /// Whether it may hold `NULL`.
    pub nullable: bool,
    /// The comment, if any.
    pub comment: Option<String>,
    /// A column mask applies for the caller.
    pub masked: bool,
    /// A metric view's column: the dimension or measure it is, by its name in the definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub field: Option<String>,
    /// A metric view's column is a measure. Left out of every other column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub measure: Option<bool>,
}

/// A merge patch's field that may be `null`: absent is `None`, `null` is `Some(None)`.
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// `PATCH /objects/{id}` body: a JSON merge patch; a field left out is unchanged, so `{}` changes nothing.
/// Takes `If-Match`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ObjectPatch {
    /// The new comment; `null` removes it; left out, it stays.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>, nullable = true)]
    pub comment: Option<Option<String>>,
}

/// `PATCH /catalogs/{cat}` body: a JSON merge patch; a field left out is unchanged. Takes `If-Match`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogPatch {
    /// The new comment; `null` removes it; left out, it stays.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>, nullable = true)]
    pub comment: Option<Option<String>>,
    /// A foreign catalog's options; no other kind has them.
    #[serde(
        default,
        deserialize_with = "object_or_null",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    pub options: Option<ForeignPatch>,
}

/// A change of a foreign catalog's options. What it was registered with, its database and its connection never change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ForeignPatch {
    /// The schemas it shows from now on; `null` shows all of them; left out, they stay.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<Vec<String>>, nullable = true)]
    pub schemas: Option<Option<Vec<String>>>,
    /// The `read.*` options to set; one that is `null` goes back to the connection's; one left out stays.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, Option<String>>,
}

/// `POST /catalogs/{cat}:refresh` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CatalogRefresh {
    /// The number of the catalog's listing. The next look at its schemas or tables reads the
    /// source again.
    pub generation: i64,
    /// When it was last refreshed.
    pub refreshed_at: String,
    /// `false` when the last refresh is under 10 seconds old, and nothing changed.
    pub refreshed: bool,
}

/// `GET /catalogs/{cat}/schemas/{sch}/tables` answer: tables of one schema of a foreign catalog, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ForeignTableList {
    /// The tables and views of this page.
    pub items: Vec<ForeignTable>,
    /// The token for the next page; absent on the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub next_page_token: Option<PageToken>,
    /// The schema holds more than the platform lists, and some tables are left out of every page. A grant and a query
    /// still take their names.
    pub truncated: bool,
}

/// One table or view of a foreign catalog, as its source has it now. The list of an outside Iceberg catalog holds
/// names: the rest is read when the table is opened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ForeignTable {
    /// It has no id: this is its name in its source, as a foreign catalog's schema has it.
    pub id: String,
    /// Its name in its source, which is also its `{tbl}` in a path, percent-encoded.
    pub name: String,
    /// What it is in its source.
    pub kind: ListedKind,
    /// The comment in its source, if any. `null` in the list of an Iceberg catalog.
    pub comment: Option<String>,
    /// The database's own estimate; `null` for a table it never analyzed and for one of an Iceberg catalog.
    pub estimated_rows: Option<u64>,
    /// Whether it has a primary key. `false` in the list of an Iceberg catalog, which does not say.
    pub has_primary_key: bool,
}

/// `GET /catalogs/{cat}/schemas/{sch}/tables/{tbl}` answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ForeignTableDetail {
    /// It has no id: this is its name in its source, as a foreign catalog's schema has it.
    pub id: String,
    /// Its name in its source.
    pub name: String,
    /// What it is in its source.
    pub kind: ListedKind,
    /// The comment in its source, if any.
    pub comment: Option<String>,
    /// The database's own estimate; `null` for a table it never analyzed and for one of an Iceberg catalog.
    pub estimated_rows: Option<u64>,
    /// Whether it has a primary key; of an Iceberg table, whether it has identifier fields.
    pub has_primary_key: bool,
    /// The columns that the connection's user may read, in the table's order. Absent for a caller without `READ` on
    /// the table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub columns: Option<Vec<ForeignColumn>>,
}

/// One column of a [`ForeignTableDetail`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ForeignColumn {
    /// Its name in its source.
    pub name: String,
    /// Its type as its source writes it (`numeric(10,2)`, `timestamp with time zone`; of Iceberg, `decimal(10, 2)`).
    #[serde(rename = "type")]
    pub data_type: String,
    /// Whether it may hold `NULL`.
    pub nullable: bool,
    /// The comment in its source, if any.
    pub comment: Option<String>,
    /// Its place in the primary key, from 1; `null` for a column that is not in it.
    pub key_position: Option<u32>,
}

/// `GET /lookup?name=` answer: every visible securable of that name. A table and a function (and each other name
/// space) may share one name, so there can be more than one; `kind=` leaves at most one. No visible one is
/// `404`, never an empty list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LookupAnswer {
    /// The securables, relations (tables and views) first, then by kind.
    pub items: Vec<LookupItem>,
}

/// One securable of a [`LookupAnswer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LookupItem {
    /// The securable's id.
    pub id: String,
    /// Its kind.
    pub kind: SecurableKind,
    /// The dotted name the lookup resolved to (an alias resolved to its target), quoted as the module doc says.
    pub full_name: String,
}

/// `GET /search?q=` answer: the visible securables whose name matches, at most `page_size` of them. No visible match is
/// an empty list, whether or not there is one the caller may not see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SearchAnswer {
    /// The matches: the exact name first, then the names that start with the text, then the others, each by name.
    pub items: Vec<LookupItem>,
    /// Whether the caller may see more matches than these. A longer text finds them.
    pub more: bool,
}

/// `GET /tables/{id}/commits` item: one row of the table's `commit_log`, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CommitItem {
    /// The commit's sequence number on the table (`commit_log.seq`): the list's order.
    pub id: i64,
    /// The snapshot it made (its decimal id as a string), `null` for a commit that made none (a schema or property
    /// change).
    pub snapshot_id: Option<String>,
    /// When.
    pub committed_at: String,
    /// Who (principal id); `null` for a commit of the platform's own work.
    pub committed_by: Option<String>,
    /// The platform's work that committed (`catalog.branch_cleanup`); `null` for a principal's commit. Exactly one of
    /// the two is set.
    pub committed_by_work: Option<String>,
    /// The snapshot's Iceberg operation (`append`, `overwrite`, `delete`, `replace`), from its summary; `null`
    /// without a snapshot, and for one the table no longer keeps or whose metadata file cannot be read.
    pub operation: Option<String>,
    /// The SQL that restores the table to this snapshot (`RESTORE TABLE ... TO VERSION AS OF <snapshot_id>`), for
    /// the console's copy button; `null` without a snapshot, and always `null` until the engine parses
    /// `RESTORE TABLE`.
    pub restore_statement: Option<String>,
}

/// `GET /tables/{id}/stats` answer: the table's statistics trend, newest commit first, and whether it is muted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TableStats {
    /// When the table was muted (RFC 3339), `null` for a table that is not.
    pub muted_at: Option<String>,
    /// The commits that moved the head of `main`, newest first.
    pub items: Vec<StatsItem>,
    /// The token of the next page, `null` on the last.
    pub next_page_token: Option<PageToken>,
}

/// One commit of a [`TableStats`]: the numbers its snapshot's summary gave, each `null` when it gave none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct StatsItem {
    /// The commit's sequence number on the table (`commit_log.seq`): the list's order.
    pub id: i64,
    /// When.
    pub committed_at: String,
    /// The snapshot the head of `main` points at (its decimal id as a string).
    pub snapshot_id: String,
    /// `forward` or `rollback` for a commit that only moved the head to a snapshot the table had; `null` for a new
    /// snapshot.
    pub moved: Option<String>,
    /// The Iceberg operation of the snapshot (`append`, `overwrite`, `delete`, `replace`).
    pub operation: Option<String>,
    /// Rows in the table after the commit.
    pub total_records: Option<i64>,
    /// Rows the commit added.
    pub added_records: Option<i64>,
    /// Rows the commit deleted.
    pub deleted_records: Option<i64>,
    /// Position-delete rows after the commit.
    pub total_position_deletes: Option<i64>,
    /// Equality-delete rows after the commit.
    pub total_equality_deletes: Option<i64>,
    /// Bytes of the data files after the commit.
    pub total_bytes: Option<i64>,
    /// Data files after the commit; `null` too for a commit from before the platform kept this count.
    pub total_data_files: Option<i64>,
    /// Delete files after the commit; `null` as `total_data_files` is.
    pub total_delete_files: Option<i64>,
    /// `true` when the summary's numbers contradict each other, so they are not to be trusted.
    pub inconsistent: bool,
}

/// Where a maintenance setting that applies is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceSource {
    /// Nowhere: the default.
    Default,
    /// On the workspace.
    Workspace,
    /// On the table.
    Table,
}

/// A maintenance setting that is on or off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MaintenanceFlag {
    /// The value that applies.
    pub value: bool,
    /// Where it is set.
    pub source: MaintenanceSource,
    /// The value that applies when this level sets none.
    pub inherited: bool,
}

/// A maintenance setting that is a number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MaintenanceNumber {
    /// The value that applies.
    pub value: i64,
    /// Where it is set.
    pub source: MaintenanceSource,
    /// The value that applies when this level sets none.
    pub inherited: i64,
    /// The lowest value it takes.
    pub floor: i64,
    /// The highest value it takes.
    pub ceiling: i64,
}

/// How long a table's old snapshots stay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MaintenanceExpiry {
    /// Whether old snapshots are removed.
    pub enabled: MaintenanceFlag,
    /// Days a snapshot stays.
    pub keep_days: MaintenanceNumber,
    /// The newest snapshots that stay whatever their age.
    pub keep_last: MaintenanceNumber,
}

/// What happens to files no snapshot refers to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MaintenanceOrphans {
    /// Whether such files are deleted.
    pub enabled: MaintenanceFlag,
    /// Days since such a file was written before it may go.
    pub older_than_days: MaintenanceNumber,
}

/// `GET` and `PUT` answer of `/maintenance` and `/tables/{id}/maintenance`: the settings as they apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Maintenance {
    /// The version of this level's own settings, for `If-Match`; 0 when it never set any.
    pub version: i64,
    /// Whether the caller may change them.
    pub can_change: bool,
    /// Whether Krishiv cleans this table; `false` for a foreign, an external and a system table. `true` for a
    /// workspace.
    pub applies: bool,
    /// Old snapshots.
    pub snapshot_expiry: MaintenanceExpiry,
    /// Files no snapshot refers to.
    pub orphans: MaintenanceOrphans,
}

/// `snapshot_expiry` of a [`MaintenanceUpdate`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceExpiryUpdate {
    /// Whether old snapshots are removed.
    pub enabled: Option<bool>,
    /// Days a snapshot stays.
    pub keep_days: Option<i64>,
    /// The newest snapshots that stay whatever their age.
    pub keep_last: Option<i64>,
}

/// `orphans` of a [`MaintenanceUpdate`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceOrphansUpdate {
    /// Whether files no snapshot refers to are deleted.
    pub enabled: Option<bool>,
    /// Days since such a file was written before it may go.
    pub older_than_days: Option<i64>,
}

/// `PUT /maintenance` and `PUT /tables/{id}/maintenance` body: all of this level's own settings. A key left out, or
/// `null`, is inherited. Takes `If-Match`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceUpdate {
    /// Old snapshots.
    #[serde(default)]
    pub snapshot_expiry: MaintenanceExpiryUpdate,
    /// Files no snapshot refers to.
    #[serde(default)]
    pub orphans: MaintenanceOrphansUpdate,
}

/// `GET /tables/{id}/health` answer: the health of the whole table, from the numbers of its last commit, its metadata
/// file and its manifest list. No data file is read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TableHealth {
    /// 100, less 8 for each check at `warning` and 20 for each at `critical`. `null` when a check is
    /// `unknown`, except for the cause `not_measured`: such a check takes nothing off, so the score is then the best
    /// the table can have.
    pub score: Option<i64>,
    /// The score's grade; `null` without a score.
    pub grade: Option<HealthGrade>,
    /// The snapshot the head of `main` points at (its decimal id as a string); `null` for a table without one, and
    /// when it is not known.
    pub snapshot_id: Option<String>,
    /// When the commit that moved the head there was made; `null` when it is not known.
    pub committed_at: Option<String>,
    /// Data files.
    pub data_files: Option<i64>,
    /// Delete files.
    pub delete_files: Option<i64>,
    /// Bytes of the data files and delete files.
    pub total_bytes: Option<i64>,
    /// Snapshots the table keeps.
    pub snapshots: Option<i64>,
    /// Manifests of the head's snapshot.
    pub manifests: Option<i64>,
    /// Every check, always all of them and in the same order.
    pub checks: Vec<HealthCheck>,
}

/// The grade of a [`TableHealth`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum HealthGrade {
    /// From 90.
    A,
    /// From 75.
    B,
    /// From 60.
    C,
    /// From 40.
    D,
    /// Below 40.
    F,
}

/// One check of a [`TableHealth`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct HealthCheck {
    /// What is checked.
    pub check: HealthCheckKind,
    /// How it is.
    pub level: HealthLevel,
    /// Why it is `unknown`; `null` for any other level.
    pub cause: Option<HealthUnknown>,
}

/// What a [`HealthCheck`] looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthCheckKind {
    /// Files of under 16 MiB on average: a warning over 1,000 files, critical over 10,000.
    SmallFiles,
    /// Data files: a warning over 500,000, critical over 1,000,000.
    ManyFiles,
    /// Delete files as a share of the data files: a warning over 10%, critical over 30%.
    DeleteFiles,
    /// Snapshots kept: a warning over 1,000, critical over 10,000.
    Snapshots,
    /// Manifests: a warning over 1,000, critical over 10,000.
    Manifests,
    /// Files no snapshot names, as a share of the table's bytes: a warning over 5%, critical over 20%.
    OrphanFiles,
}

/// The level of a [`HealthCheck`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthLevel {
    /// Nothing to do.
    Ok,
    /// 8 off the score.
    Warning,
    /// 20 off the score.
    Critical,
    /// The number is not known; `cause` says why. Not the same as `ok`.
    Unknown,
}

/// Why a [`HealthCheck`] is `unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthUnknown {
    /// The table's last commit has no such number on record. The next commit whose writer says it brings it.
    NotRecorded,
    /// The numbers of the last commit contradict each other.
    Inconsistent,
    /// The table's metadata file or manifest list could not be read, or is too large to read here.
    Unreadable,
    /// The platform has not measured it.
    NotMeasured,
}

/// `PUT` and `DELETE /tables/{id}/stats/mute` answer: the table's mute after the call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MuteAnswer {
    /// The table's id.
    pub id: String,
    /// When the table was muted (RFC 3339), `null` after an unmute.
    pub muted_at: Option<String>,
}

/// `GET /alert-events` item: one finding of an alert rule or of a table's freshness and volume rules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AlertEventItem {
    /// The event's id.
    pub id: i64,
    /// The rule that fired; the table's own id for a table rule, the alert's for an alert. `null` when it is a subject the caller may not see.
    pub rule_id: Option<String>,
    /// The rule's name (`Late`, `Volume drop` or `Small load` for a table rule, the alert's name for an alert), `null` as `rule_id` is.
    pub rule_name: Option<String>,
    /// What was found, such as `table_late`, `table_volume_drop`, `table_small_load`, or `chart` for an alert.
    pub kind: String,
    /// When (RFC 3339).
    pub fired_at: String,
    /// When it ended, `null` while it is open.
    pub resolved_at: Option<String>,
    /// What `subject_id` names: `table`, or for an alert `alert` (its condition triggered) or `alert_run_as` (who it
    /// runs as may not run it).
    pub subject_kind: String,
    /// What the event is about, `null` when the caller may not see it.
    pub subject_id: Option<String>,
    /// `true` when the caller may not see the subject: the event is listed without what would name it.
    pub subject_hidden: bool,
    /// The numbers the rule compared, by kind, none for an alert; `null` when the caller may not read them (a table's need `READ`,
    /// and no row filter or column mask that applies to the caller).
    #[schema(value_type = Option<Object>)]
    pub figures: Option<serde_json::Value>,
}

/// `GET /dropped` item: one soft-deleted securable, as the console's "Recently deleted" and the engine's
/// `SHOW ... DROPPED` show it. Shown to its owner, a workspace admin, and whoever dropped it while they still hold
/// the right they dropped it with; to anyone else it is absent here and `404` on `:undrop` and `:purge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DroppedObject {
    /// The row's id: what `UNDROP ... WITH ID` and the `:undrop` path take.
    pub id: String,
    /// The kind.
    pub kind: SecurableKind,
    /// The dotted name at the drop, quoted as the module doc says.
    pub name: String,
    /// The schema of an object, the catalog of a schema, `null` for a catalog.
    pub parent_id: Option<String>,
    /// That parent is in the trash itself: `:undrop` answers `409 not_ready` until the parent is undropped.
    pub parent_dropped: bool,
    /// When it was dropped (`deleted_at`).
    pub dropped_at: String,
    /// Who dropped it (principal id), `null` when unknown (a drop before the column existed).
    pub dropped_by: Option<String>,
    /// Their display name, when still a principal of the organization.
    pub dropped_by_name: Option<String>,
    /// Fixed at the drop; `UNDROP` answers `404` from then on.
    pub purge_after: String,
    /// The id of the root of the `CASCADE` this went with (the schema or catalog the drop named, so the catalog for
    /// an object two levels down); `null` for a root and for a row dropped alone, also when its parent was dropped
    /// later (`parent_dropped` says that).
    pub within: Option<String>,
    /// Objects (not schemas) dropped with it, a schema's or catalog's tree, restored by its `UNDROP` unless past
    /// their own `purge_after`.
    pub children: i64,
    /// What `:purge` would delete: every row in the trash under it, also those dropped before it on their own, and
    /// itself. The console's confirmation shows it.
    pub purge_rows: i64,
    /// The stored bytes of the tables among them.
    pub purge_bytes: i64,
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
    /// The next page's token, or `null` on the last page. A page may hold fewer rows than asked for, or none, and
    /// still have a token: go on until it is `null`.
    pub next_page_token: Option<String>,
    /// The trash period in days a drop gets now (7 in the open edition), for the page's text only: count down
    /// from each row's `purge_after`, which was fixed at its drop and differs by kind.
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
    /// Children left in the trash because their own `purge_after` had passed.
    pub expired_children: i64,
    /// Direct grants restored.
    pub grants: i64,
    /// The row's version after the undrop.
    pub version: i64,
}

/// `POST /{catalogs|schemas|objects}/{id}:purge` answer: what is gone for good. The rows are out of the trash for every
/// reader once this is answered; the sweeper deletes their files and rows after it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PurgeAnswer {
    /// The securable's id.
    pub id: String,
    /// Its kind.
    pub kind: SecurableKind,
    /// Rows purged: itself and every row in the trash under it.
    pub purged_rows: i64,
    /// The stored bytes of the tables among them.
    pub purged_bytes: i64,
}

/// What a branch covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BranchScopeWord {
    /// Every managed Iceberg table live at the create.
    Workspace,
    /// One table.
    Table,
}

/// A branch's life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BranchStateWord {
    /// In use until its `expires_at`.
    Live,
    /// Refused for reads and writes; its refs and files are being removed.
    Discarding,
}

/// `POST /branches` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BranchCreate {
    /// 1 to 63 ASCII letters, digits, `-` and `_`, starting with a letter.
    pub name: String,
    /// What it covers.
    pub scope: BranchScopeWord,
    /// The table's id or dotted name, for the scope `table` only.
    #[serde(default)]
    pub table: Option<String>,
    /// When it is discarded by itself: 14 days from now when absent, at most 90.
    #[serde(default)]
    #[schema(format = DateTime)]
    pub expires_at: Option<String>,
}

/// `GET /branches` item: a copy-on-write view of the workspace's managed Iceberg tables, or of one table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BranchItem {
    /// The branch's id (`br_...`).
    pub id: String,
    /// Its name, unique among the live branches of the workspace in any case.
    pub name: String,
    /// What it covers.
    pub scope: BranchScopeWord,
    /// The one table, `null` for a workspace branch.
    pub table_id: Option<String>,
    /// That table's dotted name now, quoted as the module doc says; `null` for a workspace branch.
    pub table_name: Option<String>,
    /// Its life. A branch past its `expires_at` is `live` until it is discarded, within minutes.
    pub state: BranchStateWord,
    /// The principal that created it.
    pub created_by: String,
    /// When it was created.
    pub created_at: String,
    /// When it is discarded by itself.
    pub expires_at: String,
    /// The warehouse an Iceberg client connects to, `<workspace>@<branch>/<catalog>`: the table's catalog, or for a
    /// workspace branch `workspace`, the workspace's default one. Another catalog's name in its place reads that.
    pub warehouse: String,
}

/// The kinds of catalog that can be made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NewCatalogKind {
    /// Its tables lie under the workspace's managed root.
    #[default]
    Managed,
    /// What a connection leads to: a database, or an outside Iceberg catalog.
    Foreign,
}

/// `POST /catalogs` body: a new catalog of the workspace, a managed one unless `kind` says otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CatalogCreate {
    /// Its name, by the rules of a catalog's name.
    pub name: String,
    /// Its comment, 4,000 characters at most.
    #[serde(default)]
    pub comment: Option<String>,
    /// What it is.
    #[serde(default)]
    pub kind: NewCatalogKind,
    /// A foreign catalog's connection (`con_…`), which it needs and no other kind takes.
    #[serde(default)]
    pub connection: Option<String>,
    /// A foreign catalog's options, which it needs and no other kind takes.
    #[serde(default, deserialize_with = "object_or_null")]
    pub options: Option<ForeignOptions>,
}

/// `POST /catalogs/{cat}/schemas` body: a new schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SchemaCreate {
    /// Its name, by the rules of a schema's name.
    pub name: String,
    /// Its comment, 4,000 characters at most.
    #[serde(default)]
    pub comment: Option<String>,
}

/// `POST /schemas/{sch}/volumes` body: a new managed volume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VolumeCreate {
    /// Its name, by the rules of an object's name.
    pub name: String,
    /// Its comment, 4,000 characters at most.
    #[serde(default)]
    pub comment: Option<String>,
    /// Keep old versions of its files (`WITH VERSIONS`).
    #[serde(default)]
    pub versions: bool,
}

/// `DELETE /{catalogs|schemas|objects}/{id}` answer: what was dropped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DropAnswer {
    /// The securable's id.
    pub id: String,
    /// Its kind.
    pub kind: SecurableKind,
    /// Its full name at the drop.
    pub full_name: String,
    /// It is in the trash until its period ends (`:undrop` brings it back); `false` when it is gone for good: an
    /// external table, a foreign catalog or a kind the trash does not keep.
    pub in_trash: bool,
}

/// `POST /objects/{id}:rename` body: the object's new name, in its schema or another of the same catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RenameRequest {
    /// The new last name part.
    pub name: String,
    /// The schema to move it to, of the same catalog; left out, it stays in its schema.
    #[serde(default)]
    pub schema_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{ObjectPatch, dotted};

    #[test]
    fn a_dotted_name_quotes_every_part_that_is_not_a_plain_identifier() {
        let name =
            |parts: &[&str]| dotted(&parts.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>());
        assert_eq!(name(&["main", "s_1", "T2"]), "main.s_1.T2");
        assert_eq!(name(&["a.b", "1st", "x`y", "é"]), "`a.b`.`1st`.`x``y`.`é`");
    }

    #[test]
    fn a_patch_keeps_absent_and_null_apart() -> Result<(), serde_json::Error> {
        let patch = |body: &str| serde_json::from_str::<ObjectPatch>(body);
        assert_eq!(patch("{}")?.comment, None);
        assert_eq!(patch(r#"{"comment":null}"#)?.comment, Some(None));
        assert_eq!(
            patch(r#"{"comment":"raw"}"#)?.comment,
            Some(Some("raw".into()))
        );
        assert!(patch(r#"{"owner":"x"}"#).is_err());
        assert_eq!(serde_json::to_string(&patch("{}")?)?, "{}");
        assert_eq!(
            serde_json::to_string(&patch(r#"{"comment":null}"#)?)?,
            r#"{"comment":null}"#
        );
        Ok(())
    }
}
