// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a foreign catalog's database holds: its schemas, tables and columns. The data plane reads them with the
//! connection's user, in a task that everyone who waits for the same catalog shares, and they are kept here in memory
//! for [`KEPT_FOR`]. No name from a customer's database is written to the store, the log or an audit record.
//!
//! A listing holds all that the connection's user may read. Which of it one caller may see is asked after it, on every
//! read: nothing here knows the caller's grants.
//!
//! A catalog's server that answers for one table at a time is asked for the names alone. What one table has is read
//! when somebody opens it ([`Listings::table`]), in a task of its own. Its row does not say which table it is for: that
//! too is in memory only, and is told to the data plane when it takes the address and the secret.
//!
//! The memory is one process's. With more than one `platformd`, a listing may be answered to another one than the
//! one that waits, which then says so (`409`).

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use krishiv_platform_store::Store;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, Row};
use tokio::sync::Notify;
use tokio::time::{Instant, timeout, timeout_at};
use utoipa::ToSchema;
use uuid::Uuid;

use super::binding::BindingKind;
use super::check::{Holds, Manifest, Options};
use super::external::STATEMENT_TIMEOUT;
use super::foreign::{ForeignOptions, hidden_schema, is_name};
use super::store::ConnectionRow;
use super::tasks::{self, Kind, NewTask, Place, QUEUED, RUNS};
use super::verdict::{is_sqlstate, words};
use super::{db_failed, field, internal, store};
use crate::context::store::Tenant;

/// How long a listing is shown before the database is asked again.
pub const KEPT_FOR: Duration = Duration::from_secs(5 * 60);

/// The most bytes of all the listings that are kept.
pub const MAX_BYTES: usize = 64 * 1024 * 1024;

/// The most bytes of one catalog's listing. What is over it is left out, and the listing says so.
pub const CATALOG_BYTES: usize = 16 * 1024 * 1024;

/// The most bytes of a listing's body. JSON has more of them than what it holds.
pub const BODY_LIMIT: usize = 32 * 1024 * 1024;

/// The most bytes of all the tables that were opened one by one and are kept.
const TABLE_BYTES: usize = 16 * 1024 * 1024;

/// The tables of one catalog that are asked for at once. Each has to wait for a place at the catalog's server.
const OPENING: usize = 16;

/// The longest comment that is kept, in characters.
const MAX_COMMENT: usize = 4_096;

/// How long a failed listing answers for the next ones, so that a page that asks again does not sign in again.
const FAILED_FOR: Duration = Duration::from_secs(10);

/// How often a waiting request looks at its task's row when nothing woke it.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// The longest a request waits for a listing.
pub const WAITS: Duration = Duration::from_secs(QUEUED.as_secs() + RUNS.as_secs() + 2);

/// The class of a listing that no instance of the data plane took.
pub const NO_WORKER: &str = "KRISHIV_FOREIGN_NO_WORKER";

/// The class of a listing that the database or the way to it did not allow.
pub const FAILED: &str = "KRISHIV_FOREIGN_LISTING_FAILED";

/// What a relation of the database is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ListedKind {
    /// An ordinary table.
    Table,
    /// A table split into partitions.
    Partitioned,
    /// A view.
    View,
    /// A materialized view.
    MaterializedView,
    /// A foreign table of that database.
    Foreign,
}

/// One column.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListedColumn {
    /// The name in the database.
    pub name: String,
    /// The type, as the database writes it.
    pub data_type: String,
    /// Whether it may hold null.
    pub nullable: bool,
    /// The owner's comment.
    #[serde(default)]
    pub comment: Option<String>,
}

/// One table or view.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListedTable {
    /// The name in the database.
    pub name: String,
    /// What it is.
    pub kind: ListedKind,
    /// The owner's comment.
    #[serde(default)]
    pub comment: Option<String>,
    /// The planner's estimate; left out for a table that was never analyzed.
    #[serde(default)]
    pub estimated_rows: Option<u64>,
    /// The names of the key's columns, in the key's order.
    #[serde(default)]
    pub primary_key: Vec<String>,
    /// The columns that the connection's user may read, in the table's order. Left out when they were not read, as in
    /// the listing of a server that tells them for one table at a time; the key and the comment are then not known
    /// either.
    #[serde(default)]
    pub columns: Option<Vec<ListedColumn>>,
}

/// One schema.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListedSchema {
    /// The name in the database.
    pub name: String,
    /// The owner's comment.
    #[serde(default)]
    pub comment: Option<String>,
    /// Whether tables of it were left out.
    #[serde(default)]
    pub truncated: bool,
    /// Its tables and views.
    pub tables: Vec<ListedTable>,
}

/// What an instance of the data plane read for a listing, or why it could not.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListingReport {
    /// The instance that claimed the listing.
    pub instance: String,
    /// The schemas. Exactly one of this and `reason` is there.
    #[serde(default)]
    pub schemas: Option<Vec<ListedSchema>>,
    /// Whether whole schemas were left out.
    #[serde(default)]
    pub truncated: bool,
    /// Why there are none: one of the words the platform knows.
    #[serde(default)]
    pub reason: Option<String>,
    /// The SQLSTATE of the server's refusal, when there was one.
    #[serde(default)]
    pub sqlstate: Option<String>,
}

/// It holds names from a customer's database, so it prints none.
impl std::fmt::Debug for ListingReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListingReport").finish_non_exhaustive()
    }
}

/// What the database holds, sorted by name in byte order, without what is never shown.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Listing {
    /// The schemas.
    pub schemas: Vec<ListedSchema>,
    /// Whether whole schemas were left out.
    pub truncated: bool,
}

impl Listing {
    /// The schema of exactly this name.
    #[must_use]
    pub fn schema(&self, name: &str) -> Option<&ListedSchema> {
        let at = self
            .schemas
            .binary_search_by(|s| s.name.as_str().cmp(name))
            .ok()?;
        self.schemas.get(at)
    }
}

impl ListedSchema {
    /// The table of exactly this name.
    #[must_use]
    pub fn table(&self, name: &str) -> Option<&ListedTable> {
        let at = self
            .tables
            .binary_search_by(|t| t.name.as_str().cmp(name))
            .ok()?;
        self.tables.get(at)
    }
}

fn cut(comment: &mut Option<String>) {
    if let Some(text) = comment
        && let Some((end, _)) = text.char_indices().nth(MAX_COMMENT)
    {
        text.truncate(end);
        text.shrink_to_fit();
    }
}

fn long(comment: Option<&String>) -> usize {
    comment.map_or(0, String::len)
}

fn bytes_of(table: &ListedTable) -> usize {
    let columns: usize = table
        .columns
        .iter()
        .flatten()
        .map(|c| {
            size_of::<ListedColumn>() + c.name.len() + c.data_type.len() + long(c.comment.as_ref())
        })
        .sum();
    let key: usize = table
        .primary_key
        .iter()
        .map(|name| size_of::<String>() + name.len())
        .sum();
    size_of::<ListedTable>() + table.name.len() + long(table.comment.as_ref()) + columns + key
}

/// Puts what was reported in order and within `share` bytes, and answers it with its bytes. `databases` says whether
/// the server has databases, some of whose schemas are its own.
fn ordered(mut schemas: Vec<ListedSchema>, databases: bool, share: usize) -> (Listing, usize) {
    schemas.retain(|s| is_name(&s.name) && !(databases && hidden_schema(&s.name)));
    schemas.sort_by(|a, b| a.name.cmp(&b.name));
    schemas.dedup_by(|a, b| a.name == b.name);
    let mut listing = Listing::default();
    let mut used = 0_usize;
    // The schemas first: a table that finds no room is told on its schema.
    for schema in &mut schemas {
        cut(&mut schema.comment);
        let bytes = size_of::<ListedSchema>() + schema.name.len() + long(schema.comment.as_ref());
        if used + bytes > share {
            listing.truncated = true;
            break;
        }
        used += bytes;
        listing.schemas.push(ListedSchema {
            name: std::mem::take(&mut schema.name),
            comment: schema.comment.take(),
            truncated: schema.truncated,
            tables: std::mem::take(&mut schema.tables),
        });
    }
    let mut full = false;
    for schema in &mut listing.schemas {
        schema.tables.retain(|t| is_name(&t.name));
        schema.tables.sort_by(|a, b| a.name.cmp(&b.name));
        schema.tables.dedup_by(|a, b| a.name == b.name);
        let mut fits = 0;
        for table in &mut schema.tables {
            cut(&mut table.comment);
            for column in table.columns.iter_mut().flatten() {
                cut(&mut column.comment);
            }
            let bytes = bytes_of(table);
            full = full || used + bytes > share;
            if full {
                break;
            }
            used += bytes;
            fits += 1;
        }
        if fits < schema.tables.len() {
            schema.tables.truncate(fits);
            schema.truncated = true;
        }
        schema.tables.shrink_to_fit();
    }
    (listing, used)
}

/// Reads the body of a report. The text of a refusal repeats nothing of it.
///
/// # Errors
/// `400` when it is no report, or has not exactly one of the schemas and a reason that is known.
pub(super) async fn report_of(body: Bytes) -> Result<ListingReport, ApiError> {
    let read = move || serde_json::from_slice::<ListingReport>(&body).ok();
    let report = tokio::task::spawn_blocking(read)
        .await
        .map_err(|_| internal("the reader of a listing stopped".into()))?
        .ok_or_else(|| field("body", "This is no listing."))?;
    if report.truncated && report.schemas.is_none() {
        return Err(field("truncated", "It says something about schemas only."));
    }
    if report.schemas.is_some() == report.reason.is_some() {
        return Err(field("schemas", "Send the schemas or a reason."));
    }
    if report.reason.as_deref().is_some_and(|r| words(r).is_none()) {
        return Err(field("reason", "The reason is not known."));
    }
    if let Some(state) = &report.sqlstate
        && (report.reason.is_none() || !is_sqlstate(state))
    {
        return Err(field(
            "sqlstate",
            "A SQLSTATE is five capital letters or digits, and comes with a reason.",
        ));
    }
    Ok(report)
}

/// Why a listing has no answer, from the word in its task's row.
fn failed(failure: &str) -> ApiError {
    let (reason, state) = failure
        .split_once(':')
        .map_or((failure, None), |(reason, state)| (reason, Some(state)));
    let (code, class, message, hint) = match reason {
        "no_worker" => (
            ErrorCode::NotReady,
            NO_WORKER,
            "The platform's data plane is not running.",
            "Ask your administrator to start it.",
        ),
        "changed" => (
            ErrorCode::Conflict,
            tasks::CHANGED,
            "The connection or its secret changed while the database was read.",
            "Try again.",
        ),
        "secret_unavailable" => (
            ErrorCode::Unavailable,
            tasks::SECRET_UNAVAILABLE,
            "The connection's secret could not be opened.",
            "Ask the platform's administrator to look at the secret store.",
        ),
        "addresses_unknown" => (
            ErrorCode::Unavailable,
            tasks::ADDRESSES_UNKNOWN,
            "The platform could not look up its own addresses, which a connection never goes to.",
            "Ask the platform's administrator to look at `platformd`'s log.",
        ),
        "worker_lost" => (
            ErrorCode::Unavailable,
            FAILED,
            "The data plane stopped while it read the database.",
            "Try again.",
        ),
        "server_error" => (
            ErrorCode::Unavailable,
            FAILED,
            "The server refused the request.",
            "Look up the SQLSTATE, and the server's log at this time.",
        ),
        other => {
            let (message, hint) = words(other).unwrap_or((
                "The database could not be read.",
                "Test the connection to see why.",
            ));
            (ErrorCode::Unavailable, FAILED, message, hint)
        }
    };
    ApiError::new(code, message)
        .with_class(class, state.map(str::to_owned))
        .with_hint(hint)
}

/// The organization, the workspace and the catalog.
type Key = (Uuid, Uuid, Uuid);

struct Kept {
    generation: i64,
    connection_version: i64,
    /// The schemas that were asked for alone; `None` for all of them. A catalog may show others since.
    only: Option<Vec<String>>,
    since: Instant,
    bytes: usize,
    listing: Arc<Listing>,
}

/// Which table a task reads.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Opening {
    pub(super) schema: String,
    pub(super) name: String,
    /// Whether the listing has it as a view.
    pub(super) view: bool,
}

/// A table that somebody waits for, or whose failure is still told.
struct Asking {
    key: Key,
    source: Source,
    table: Opening,
    until: Instant,
}

struct KeptTable {
    source: Source,
    since: Instant,
    bytes: usize,
    table: Arc<ListedTable>,
}

/// The tables that are opened one by one.
#[derive(Default)]
struct Tables {
    /// By the id of its task.
    asked: HashMap<Uuid, Asking>,
    kept: HashMap<(Key, Opening), KeptTable>,
}

impl Tables {
    fn here(&self, key: Key, source: Source, table: &Opening) -> Option<Arc<ListedTable>> {
        self.kept
            .get(&(key, table.clone()))
            .filter(|k| k.source == source && k.since.elapsed() < KEPT_FOR)
            .map(|k| Arc::clone(&k.table))
    }

    /// Keeps a table, and drops what is too old and then the oldest until it fits.
    fn keep(&mut self, key: Key, name: Opening, new: KeptTable) {
        self.kept
            .retain(|_, k| new.since.saturating_duration_since(k.since) < KEPT_FOR);
        self.kept.remove(&(key, name.clone()));
        let mut held: usize = self.kept.values().map(|k| k.bytes).sum();
        while held + new.bytes > TABLE_BYTES
            && let Some(oldest) = self
                .kept
                .iter()
                .min_by_key(|(_, k)| k.since)
                .map(|(at, _)| at.clone())
        {
            held -= self.kept.remove(&oldest).map_or(0, |k| k.bytes);
        }
        self.kept.insert((key, name), new);
    }
}

/// Drops what is too old, and then the oldest until `room` more bytes fit.
fn make_room(kept: &mut HashMap<Key, Kept>, now: Instant, room: usize) {
    kept.retain(|_, k| now.saturating_duration_since(k.since) < KEPT_FOR);
    let mut held: usize = kept.values().map(|k| k.bytes).sum();
    let mut by_age: Vec<(Reverse<Instant>, Key)> = kept
        .iter()
        .map(|(key, k)| (Reverse(k.since), *key))
        .collect();
    by_age.sort_unstable();
    while held + room > MAX_BYTES
        && let Some((_, key)) = by_age.pop()
    {
        held -= kept.remove(&key).map_or(0, |k| k.bytes);
    }
}

/// The listings of the foreign catalogs that this process has. Clones share them.
#[derive(Clone)]
pub struct Listings {
    store: Store,
    kept: Arc<Mutex<HashMap<Key, Kept>>>,
    tables: Arc<Mutex<Tables>>,
    told: Arc<Notify>,
}

impl std::fmt::Debug for Listings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Listings").finish_non_exhaustive()
    }
}

/// What a listing is read from: the catalog's generation and its connection's version.
type Source = (i64, i64);

/// A task's kind, catalog, generation and connection's version, whether its server has databases, and the schemas that
/// it reads alone, as JSON.
type TaskOf = (String, Uuid, i64, i64, bool, Option<String>);

/// What a report has that is no failure.
enum Read {
    Names(Listing, usize),
    Table(Opening, ListedTable),
}

/// What [`Listings::ask_table`] came to.
enum AskedTable {
    Here(Arc<ListedTable>),
    Wait(Place, Source),
}

/// What a round of [`Listings::get`] came to. What is waited for has the source as it is now; the task itself may be
/// one from before the connection changed.
enum Asked {
    Here(Arc<Listing>),
    Wait(Place, Source),
}

/// A foreign catalog with its connection, as they are now.
struct Found {
    foreign: ForeignOptions,
    generation: i64,
    row: ConnectionRow,
    manifest: &'static Manifest,
}

impl Found {
    fn source(&self) -> Source {
        (self.generation, self.row.version)
    }

    /// The schemas to read alone, where each one costs a request of its own.
    fn only(&self) -> Option<&Vec<String>> {
        let each = self.manifest.holds == Holds::Namespaces;
        self.foreign.schemas.as_ref().filter(|_| each)
    }
}

fn gone(what: &str) -> ApiError {
    ApiError::new(ErrorCode::Conflict, what)
}

fn elsewhere() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "The database was read, but its answer is not here: the catalog changed meanwhile, or another `platformd` \
         got it.",
    )
    .with_hint("Try again. Browsing a database needs an install with one `platformd`.")
}

/// The one table of a report about `wanted`.
fn only_table(schemas: Vec<ListedSchema>, wanted: &Opening) -> Option<ListedTable> {
    let [schema] = <[ListedSchema; 1]>::try_from(schemas).ok()?;
    let [mut table] = <[ListedTable; 1]>::try_from(schema.tables).ok()?;
    if schema.name != wanted.schema || table.name != wanted.name {
        return None;
    }
    cut(&mut table.comment);
    for column in table.columns.as_mut()? {
        cut(&mut column.comment);
    }
    Some(table)
}

impl Listings {
    /// No listing yet; the tasks are rows of `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self {
            store,
            kept: Arc::default(),
            tables: Arc::default(),
            told: Arc::default(),
        }
    }

    fn kept(&self) -> MutexGuard<'_, HashMap<Key, Kept>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tables(&self) -> MutexGuard<'_, Tables> {
        self.tables.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Which table the task reads, if it was asked for here.
    pub(super) fn opening(&self, task: Uuid) -> Option<Opening> {
        self.tables().asked.get(&task).map(|a| a.table.clone())
    }

    /// Ends a claimed listing with what its instance reported. The listing is there before its task has ended, so
    /// whoever sees the end finds it.
    pub(super) async fn take(&self, at: Place, report: ListingReport) -> Result<(), ApiError> {
        let Place { tenant, id } = at;
        let mut tx = tasks::begin(&self.store, tenant).await?;
        let task: Option<TaskOf> = sqlx::query_as(
            "SELECT kind, catalog_id, generation, connection_version, options -> 'database' IS NOT NULL, \
             (options -> 'schemas')::text FROM connection_tasks \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND kind <> 'test'",
        )
        .bind(tenant.org_id)
        .bind(tenant.workspace_id)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_failed)?;
        tasks::commit(tx).await?;
        let (kind, catalog, generation, connection_version, databases, only) =
            task.ok_or_else(ApiError::not_found)?;
        let (key, source) = (
            (tenant.org_id, tenant.workspace_id, catalog),
            (generation, connection_version),
        );
        let read = match report.schemas {
            None => None,
            Some(schemas) if kind == Kind::TABLE => {
                let wanted = self.opening(id).ok_or_else(ApiError::not_found)?;
                let table = only_table(schemas, &wanted)
                    .ok_or_else(|| field("schemas", "It is not the table that was asked for."))?;
                Some(Read::Table(wanted, table))
            }
            Some(schemas) => {
                let (mut listing, bytes) =
                    tokio::task::spawn_blocking(move || ordered(schemas, databases, CATALOG_BYTES))
                        .await
                        .map_err(|_| internal("the sorter of a listing stopped".into()))?;
                listing.truncated |= report.truncated;
                Some(Read::Names(listing, bytes))
            }
        };
        let mut tx = tasks::begin(&self.store, tenant).await?;
        let opened = tasks::hold(&mut tx, at, &report.instance)
            .await
            .map_err(db_failed)?
            .ok_or_else(ApiError::not_found)?;
        if read.is_some() && !opened {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                "A listing cannot have schemas before its secret was given out.",
            ));
        }
        let failure = report.reason.map(|reason| match report.sqlstate {
            Some(state) => format!("{reason}:{state}"),
            None => reason,
        });
        let since = Instant::now();
        match read {
            None => {}
            Some(Read::Names(listing, bytes)) => {
                let only = only
                    .map(|only| serde_json::from_str(&only))
                    .transpose()
                    .map_err(|_| internal("a listing's schemas cannot be read".into()))?;
                self.keep(
                    key,
                    Kept {
                        generation,
                        connection_version,
                        only,
                        since,
                        bytes,
                        listing: Arc::new(listing),
                    },
                );
            }
            Some(Read::Table(name, table)) => self.tables().keep(
                key,
                name,
                KeptTable {
                    source,
                    since,
                    bytes: bytes_of(&table),
                    table: Arc::new(table),
                },
            ),
        }
        tasks::close(&mut tx, at, "done", failure.as_deref())
            .await
            .map_err(db_failed)?;
        tasks::commit(tx).await?;
        self.told.notify_waiters();
        Ok(())
    }

    /// Keeps a listing, unless a later one of its catalog is there.
    fn keep(&self, key: Key, new: Kept) {
        let mut kept = self.kept();
        let age = |k: &Kept| (k.generation, k.connection_version);
        if kept.get(&key).is_some_and(|old| age(old) > age(&new)) {
            return;
        }
        kept.remove(&key);
        make_room(&mut kept, new.since, new.bytes);
        kept.insert(key, new);
    }

    /// What the foreign catalog's database holds, from memory or from the database. The caller has checked that `by`
    /// may see the catalog, and filters what comes back.
    ///
    /// # Errors
    /// `404` when there is no such foreign catalog; `409` when its connection or the secret is gone, when no data
    /// plane runs, and when another `platformd` got the answer; `503` when the database could not be read.
    pub async fn get(
        &self,
        tenant: Tenant,
        catalog: Uuid,
        by: Uuid,
    ) -> Result<Arc<Listing>, ApiError> {
        let until = Instant::now() + WAITS;
        let mut why: Option<(String, Source)> = None;
        // A second round when the catalog or its connection changed while the first one waited. A failure is told
        // only after another look: it may be that of a read from before the change.
        for _ in 0..2 {
            let at = match self.ask(tenant, catalog, by).await? {
                Asked::Here(listing) => return Ok(listing),
                Asked::Wait(at, _) => at,
            };
            why = match timeout_at(until, self.ended(at)).await {
                Ok(ended) => ended?,
                Err(_) => return Err(failed("worker_lost")),
            };
        }
        match self.ask(tenant, catalog, by).await? {
            Asked::Here(listing) => Ok(listing),
            // The failure of a read from before a change says nothing about what is there now.
            Asked::Wait(_, now) => Err(why
                .filter(|(_, of)| *of == now)
                .map_or_else(elsewhere, |(why, _)| failed(&why))),
        }
    }

    /// What one table of a listing has whose columns were not read with it. The caller has checked that `by` may read
    /// the table.
    ///
    /// # Errors
    /// As [`Self::get`], and `503` when the table is gone or too many others are asked for.
    pub async fn table(
        &self,
        tenant: Tenant,
        catalog: Uuid,
        by: Uuid,
        schema: &str,
        table: &ListedTable,
    ) -> Result<Arc<ListedTable>, ApiError> {
        let wanted = Opening {
            schema: schema.to_owned(),
            name: table.name.clone(),
            view: matches!(table.kind, ListedKind::View | ListedKind::MaterializedView),
        };
        let until = Instant::now() + WAITS;
        let key = (tenant.org_id, tenant.workspace_id, catalog);
        let (at, source) = match self.ask_table(tenant, catalog, by, &wanted).await? {
            AskedTable::Here(table) => return Ok(table),
            AskedTable::Wait(at, source) => (at, source),
        };
        match timeout_at(until, self.ended(at)).await {
            Err(_) => Err(failed("worker_lost")),
            Ok(ended) => match ended? {
                Some((why, _)) => {
                    // Whoever asks again in a moment is told the same, and after that it is read again.
                    let most = Instant::now() + FAILED_FOR;
                    if let Some(asked) = self.tables().asked.get_mut(&at.id) {
                        asked.until = asked.until.min(most);
                    }
                    Err(failed(&why))
                }
                None => {
                    let mut tables = self.tables();
                    tables.asked.remove(&at.id);
                    tables.here(key, source, &wanted).ok_or_else(elsewhere)
                }
            },
        }
    }

    /// Looks in memory, and otherwise finds or makes the task that reads the table.
    async fn ask_table(
        &self,
        tenant: Tenant,
        catalog: Uuid,
        by: Uuid,
        wanted: &Opening,
    ) -> Result<AskedTable, ApiError> {
        let mut tx = tasks::begin(&self.store, tenant).await?;
        // Until the commit, so that nobody waits for a task whose row is not there yet.
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('connection_tables:' || $1::uuid::text, 0))",
        )
        .bind(catalog)
        .execute(&mut *tx)
        .await
        .map_err(db_failed)?;
        let found = found(&mut tx, tenant, catalog).await?;
        if found.manifest.holds != Holds::Namespaces {
            return Err(internal("a database's listing has no columns".into()));
        }
        let (key, source) = (
            (tenant.org_id, tenant.workspace_id, catalog),
            found.source(),
        );
        let id = Uuid::now_v7();
        {
            let now = Instant::now();
            let mut tables = self.tables();
            if let Some(table) = tables.here(key, source, wanted) {
                return Ok(AskedTable::Here(table));
            }
            tables.asked.retain(|_, a| a.until > now);
            let of_this = |a: &&Asking| a.key == key;
            if let Some((id, _)) = tables
                .asked
                .iter()
                .find(|(_, a)| a.key == key && a.source == source && a.table == *wanted)
            {
                return Ok(AskedTable::Wait(Place { tenant, id: *id }, source));
            }
            if tables.asked.values().filter(of_this).count() >= OPENING {
                return Err(failed("cap_busy"));
            }
        }
        let options = found.manifest.answered(&found.row.options, true);
        let kind = Kind::Table {
            catalog,
            generation: found.generation,
        };
        let task = task_for(&mut tx, tenant, &found, kind, id, &options, by).await?;
        tasks::insert(&mut tx, tenant, &task)
            .await
            .map_err(db_failed)?;
        // Before the commit: an instance may take the task at once.
        self.tables().asked.insert(
            id,
            Asking {
                key,
                source,
                table: wanted.clone(),
                until: Instant::now() + WAITS,
            },
        );
        if let Err(e) = tasks::commit(tx).await {
            self.tables().asked.remove(&id);
            return Err(e);
        }
        Ok(AskedTable::Wait(Place { tenant, id }, source))
    }

    /// Looks in memory, and otherwise finds or makes the task that everyone waits for.
    async fn ask(&self, tenant: Tenant, catalog: Uuid, by: Uuid) -> Result<Asked, ApiError> {
        let mut tx = tasks::begin(&self.store, tenant).await?;
        let found = found(&mut tx, tenant, catalog).await?;
        let generation = found.generation;
        let key = (tenant.org_id, tenant.workspace_id, catalog);
        let here = self.kept().get(&key).and_then(|k| {
            ((k.generation, k.connection_version) == found.source()
                && k.only.as_ref() == found.only()
                && k.since.elapsed() < KEPT_FOR)
                .then(|| Arc::clone(&k.listing))
        });
        if let Some(listing) = here {
            return Ok(Asked::Here(listing));
        }
        let mut options = found.manifest.answered(&found.row.options, true);
        if let Some(only) = found.only() {
            options.insert("schemas".to_owned(), only.clone().into());
        }
        if let Some(database) = &found.foreign.database {
            options.insert("database".to_owned(), database.clone().into());
        }
        // The only setting of the catalog's own that a listing reads with. The connection's may have become the
        // stricter one since.
        if let Some(own) = found.foreign.settings.get(STATEMENT_TIMEOUT) {
            let own: u64 = own
                .parse()
                .map_err(|_| internal("a foreign catalog's time limit is no number".into()))?;
            let held = options.get(STATEMENT_TIMEOUT).and_then(Value::as_u64);
            let least = held.map_or(own, |held| held.min(own));
            options.insert(STATEMENT_TIMEOUT.to_owned(), least.into());
        }
        let kind = Kind::Listing {
            catalog,
            generation,
        };
        let task = task_for(&mut tx, tenant, &found, kind, Uuid::now_v7(), &options, by).await?;
        if let Some(failure) = lately(&mut tx, tenant, &task, catalog, generation)
            .await
            .map_err(db_failed)?
        {
            return Err(failed(&failure));
        }
        tasks::insert(&mut tx, tenant, &task)
            .await
            .map_err(db_failed)?;
        let open: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 AND catalog_id = $3 \
             AND generation = $4 AND kind = 'listing' AND state IN ('queued', 'claimed')",
        )
        .bind(tenant.org_id)
        .bind(tenant.workspace_id)
        .bind(catalog)
        .bind(generation)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_failed)?;
        tasks::commit(tx).await?;
        // Without an open one, the one that was in the way ended just now.
        let id = open.unwrap_or(task.id);
        Ok(Asked::Wait(Place { tenant, id }, found.source()))
    }

    /// Waits until the task has ended, outside any transaction, and answers why it failed and what it read
    /// from, if it did.
    async fn ended(&self, at: Place) -> Result<Option<(String, Source)>, ApiError> {
        loop {
            let told = self.told.notified();
            tokio::pin!(told);
            told.as_mut().enable();
            let mut tx = tasks::begin(&self.store, at.tenant).await?;
            let row = sqlx::query(
                "SELECT state IN ('queued', 'claimed') AS open, deadline <= clock_timestamp() AS over, failure, \
                 generation, connection_version FROM connection_tasks \
                 WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            )
            .bind(at.tenant.org_id)
            .bind(at.tenant.workspace_id)
            .bind(at.id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_failed)?;
            tasks::commit(tx).await?;
            let Some(row) = row else { return Ok(None) };
            if !row.try_get::<bool, _>("open").map_err(db_failed)? {
                let Some(failure) = row.try_get("failure").map_err(db_failed)? else {
                    return Ok(None);
                };
                let generation = row.try_get("generation").map_err(db_failed)?;
                let version = row.try_get("connection_version").map_err(db_failed)?;
                return Ok(Some((failure, (generation, version))));
            }
            if row.try_get("over").map_err(db_failed)? {
                tasks::expire(&self.store, at).await?;
                self.told.notify_waiters();
                continue;
            }
            // Either way it looks again.
            let _ = timeout(LOOK_EVERY, told).await;
        }
    }
}

/// The foreign catalog and its connection.
async fn found(conn: &mut PgConnection, tenant: Tenant, catalog: Uuid) -> Result<Found, ApiError> {
    let row: Option<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT connection_id, options::text, generation FROM catalogs WHERE org_id = $1 AND workspace_id = $2 \
         AND id = $3 AND kind = 'foreign' AND deleted_at IS NULL",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(catalog)
    .fetch_optional(&mut *conn)
    .await
    .map_err(db_failed)?;
    let (connection, options, generation) = row.ok_or_else(ApiError::not_found)?;
    let foreign: ForeignOptions = serde_json::from_str(&options)
        .map_err(|_| internal("a foreign catalog's options cannot be read".into()))?;
    let row = store::get(conn, tenant, connection)
        .await
        .map_err(db_failed)?
        .ok_or_else(|| gone("The catalog's connection is gone."))?;
    let manifest = Manifest::of(&row.kind)
        .ok_or_else(|| internal("a connection has a kind that is none".into()))?;
    Ok(Found {
        foreign,
        generation,
        row,
        manifest,
    })
}

/// A task that reads the catalog with the secret that its connection has now.
async fn task_for<'a>(
    conn: &mut PgConnection,
    tenant: Tenant,
    found: &Found,
    kind: Kind,
    id: Uuid,
    options: &'a Options,
    by: Uuid,
) -> Result<NewTask<'a>, ApiError> {
    let (slot, secret) = found
        .manifest
        .secrets
        .iter()
        .filter(|s| BindingKind::Listing.may_have(s))
        .find_map(|s| Some((s.name, *found.row.secret_refs.get(s.name)?)))
        .ok_or_else(|| gone("The catalog's connection has no secret to sign in with."))?;
    let secret_version = store::secret_version(conn, tenant, secret)
        .await
        .map_err(db_failed)?
        .ok_or_else(|| gone("The secret of the catalog's connection is gone."))?;
    Ok(NewTask {
        kind,
        id,
        connection: found.row.id,
        connection_version: found.row.version,
        options,
        slot,
        secret,
        secret_version,
        by,
    })
}

/// Why the same listing failed a moment ago, if it did. Another version of the connection or the secret is not the
/// same.
async fn lately(
    conn: &mut PgConnection,
    tenant: Tenant,
    task: &NewTask<'_>,
    catalog: Uuid,
    generation: i64,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT failure FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 AND catalog_id = $3 \
         AND generation = $4 AND kind = 'listing' AND connection_version = $5 AND secret_id = $6 \
         AND secret_version = $7 AND failure IS NOT NULL AND failure <> 'changed' \
         AND ended_at > clock_timestamp() - make_interval(secs => $8) ORDER BY ended_at DESC LIMIT 1",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(catalog)
    .bind(generation)
    .bind(task.connection_version)
    .bind(task.secret)
    .bind(task.secret_version)
    .bind(FAILED_FOR.as_secs_f64())
    .fetch_optional(&mut *conn)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(name: &str, comment: &str) -> ListedTable {
        ListedTable {
            name: name.to_owned(),
            kind: ListedKind::Table,
            comment: Some(comment.to_owned()),
            estimated_rows: None,
            primary_key: Vec::new(),
            columns: Some(Vec::new()),
        }
    }

    fn schema(name: &str, tables: Vec<ListedTable>) -> ListedSchema {
        ListedSchema {
            name: name.to_owned(),
            comment: None,
            truncated: false,
            tables,
        }
    }

    fn names(listing: &Listing) -> Vec<&str> {
        listing.schemas.iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn a_listing_is_in_byte_order_without_what_is_never_shown() {
        let sent = vec![
            schema("b", vec![table("z", ""), table("Z", ""), table("a\nb", "")]),
            schema("pg_catalog", vec![]),
            schema("a_b", vec![]),
            schema("B", vec![]),
            schema("_krishiv_sync", vec![]),
            schema("b", vec![]),
            schema("", vec![]),
        ];
        let (listing, _) = ordered(sent, true, CATALOG_BYTES);
        assert_eq!(names(&listing), ["B", "a_b", "b"]);
        assert!(!listing.truncated);
        let b = listing.schema("b");
        assert_eq!(b.map(|s| s.tables.len()), Some(2));
        assert!(b.is_some_and(|s| s.table("Z").is_some() && s.table("y").is_none()));
        // A name is one name, not a pattern.
        assert!(listing.schema("axb").is_none() && listing.schema("a%").is_none());
    }

    /// A schema of a database's own is hidden. A catalog service has no such schemas, so the name is an ordinary one.
    #[test]
    fn only_a_database_has_schemas_of_its_own() {
        let sent = || {
            vec![
                schema("pg_sales", vec![]),
                schema("information_schema", vec![]),
                schema("sales.eu", vec![]),
                schema("a\nb", vec![]),
            ]
        };
        let (listing, _) = ordered(sent(), false, CATALOG_BYTES);
        assert_eq!(
            names(&listing),
            ["information_schema", "pg_sales", "sales.eu"]
        );
        let (listing, _) = ordered(sent(), true, CATALOG_BYTES);
        assert_eq!(names(&listing), ["sales.eu"]);
    }

    fn opening(schema: &str, name: &str) -> Opening {
        Opening {
            schema: schema.to_owned(),
            name: name.to_owned(),
            view: false,
        }
    }

    #[test]
    fn a_read_of_a_table_is_of_the_one_that_was_asked_for() {
        let wanted = opening("sales", "orders");
        let sent = |name: &str, tables: Vec<ListedTable>| vec![schema(name, tables)];
        let found = only_table(sent("sales", vec![table("orders", "")]), &wanted);
        assert!(found.is_some_and(|t| t.name == "orders"));
        let bare = ListedTable {
            columns: None,
            ..table("orders", "")
        };
        for (wrong, why) in [
            (vec![], "no schema"),
            (sent("sales", vec![]), "no table"),
            (sent("sales", vec![table("other", "")]), "another table"),
            (sent("other", vec![table("orders", "")]), "another schema"),
            (
                sent("sales", vec![table("orders", ""), table("other", "")]),
                "two tables",
            ),
            (
                [
                    sent("sales", vec![table("orders", "")]),
                    sent("other", vec![]),
                ]
                .concat(),
                "two schemas",
            ),
            (sent("sales", vec![bare]), "no columns"),
        ] {
            assert!(only_table(wrong, &wanted).is_none(), "{why}");
        }
    }

    #[test]
    fn an_opened_table_is_kept_for_its_source_and_makes_room_for_later_ones() {
        let start = Instant::now();
        let key = (Uuid::nil(), Uuid::nil(), Uuid::from_u128(1));
        let new = |seconds, bytes| KeptTable {
            source: (1, 1),
            since: start + Duration::from_secs(seconds),
            bytes,
            table: Arc::new(table("t", "")),
        };
        let mut tables = Tables::default();
        tables.keep(key, opening("s", "a"), new(0, TABLE_BYTES / 2));
        tables.keep(key, opening("s", "b"), new(1, TABLE_BYTES / 2));
        assert!(tables.here(key, (1, 1), &opening("s", "a")).is_some());
        // Of a catalog that was refreshed since, or whose connection changed, it is another table.
        assert!(tables.here(key, (2, 1), &opening("s", "a")).is_none());
        assert!(tables.here(key, (1, 2), &opening("s", "a")).is_none());
        // The same one again takes its own place, and another one the place of the oldest.
        tables.keep(key, opening("s", "a"), new(2, TABLE_BYTES / 2));
        assert_eq!(tables.kept.len(), 2);
        tables.keep(key, opening("s", "c"), new(3, 1));
        assert!(tables.here(key, (1, 1), &opening("s", "b")).is_none());
        assert!(tables.here(key, (1, 1), &opening("s", "a")).is_some());
        assert!(tables.here(key, (1, 1), &opening("s", "c")).is_some());
    }

    #[test]
    fn what_finds_no_room_is_left_out_and_told() {
        let long = "é".repeat(MAX_COMMENT + 5);
        let sent = || {
            vec![
                schema("a", vec![table("one", &long), table("two", &long)]),
                schema("b", vec![table("three", "")]),
                schema("c", vec![]),
            ]
        };
        let (all, bytes) = ordered(sent(), true, CATALOG_BYTES);
        let one = all.schema("a").and_then(|s| s.table("one"));
        let kept = one.and_then(|t| t.comment.as_ref());
        assert_eq!(kept.map(|c| c.chars().count()), Some(MAX_COMMENT));
        let (cut, used) = ordered(sent(), true, bytes - 1);
        assert!(used < bytes);
        let told: Vec<_> = cut
            .schemas
            .iter()
            .map(|s| (s.tables.len(), s.truncated))
            .collect();
        assert_eq!(told, [(2, false), (0, true), (0, false)]);
        let (none, used) = ordered(sent(), true, 10);
        assert!(none.schemas.is_empty() && none.truncated && used == 0);
    }

    fn kept(since: Instant, bytes: usize) -> Kept {
        Kept {
            generation: 1,
            connection_version: 1,
            only: None,
            since,
            bytes,
            listing: Arc::default(),
        }
    }

    #[test]
    fn the_oldest_listings_make_room() {
        let start = Instant::now();
        let key = |n: u128| (Uuid::nil(), Uuid::nil(), Uuid::from_u128(n));
        let after = |seconds| start + Duration::from_secs(seconds);
        let mut all = HashMap::from([
            (key(1), kept(after(0), 1)),
            (key(2), kept(after(400), MAX_BYTES / 2)),
            (key(3), kept(after(410), MAX_BYTES / 4)),
        ]);
        make_room(&mut all, after(420), MAX_BYTES / 4);
        let mut left: Vec<_> = all.keys().copied().collect();
        left.sort_unstable();
        assert_eq!(left, [key(2), key(3)], "only the one past its time");
        make_room(&mut all, after(420), MAX_BYTES / 4 + 1);
        assert_eq!(all.keys().copied().collect::<Vec<_>>(), [key(3)]);
    }

    #[test]
    fn a_failure_is_told_in_the_platforms_words() {
        let error = failed("server_error:53300");
        assert_eq!(error.code(), ErrorCode::Unavailable);
        assert_eq!(failed("no_worker").code(), ErrorCode::NotReady);
        assert_eq!(failed("changed").code(), ErrorCode::Conflict);
        assert_eq!(failed("auth_failed").code(), ErrorCode::Unavailable);
    }

    #[tokio::test]
    async fn a_report_has_the_schemas_or_a_known_reason() {
        for good in [
            r#"{"instance":"i","schemas":[]}"#,
            r#"{"instance":"i","schemas":[],"truncated":true}"#,
            r#"{"instance":"i","schemas":[{"name":"s","tables":[{"name":"t","kind":"view"}]}]}"#,
            r#"{"instance":"i","reason":"server_error","sqlstate":"53300"}"#,
            r#"{"instance":"i","reason":"token_refused"}"#,
            r#"{"instance":"i","reason":"table_missing"}"#,
        ] {
            assert!(report_of(Bytes::from(good)).await.is_ok(), "{good}");
        }
        for bad in [
            r#"{"instance":"i"}"#,
            r#"{"instance":"i","reason":"auth_failed","truncated":true}"#,
            r#"{"instance":"i","schemas":[],"reason":"auth_failed"}"#,
            r#"{"instance":"i","reason":"marker"}"#,
            r#"{"instance":"i","reason":"server_error","sqlstate":"marker"}"#,
            r#"{"instance":"i","schemas":[],"sqlstate":"53300"}"#,
            r#"{"instance":"i","schemas":[],"marker":1}"#,
            "marker",
        ] {
            let refused = report_of(Bytes::from(bad)).await.err();
            assert!(
                refused.is_some_and(|e| !format!("{e:?}").contains("marker")),
                "{bad}"
            );
        }
    }
}
