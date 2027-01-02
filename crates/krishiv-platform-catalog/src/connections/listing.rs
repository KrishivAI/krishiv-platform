// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a foreign catalog's database holds: its schemas, tables and columns. The data plane reads them with the
//! connection's user, in a task that everyone who waits for the same catalog shares, and they are kept here in memory
//! for [`KEPT_FOR`]. No name from a customer's database is written to the store, the log or an audit record.
//!
//! A listing holds all that the connection's user may read. Which of it one caller may see is asked after it, on every
//! read: nothing here knows the caller's grants.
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
use super::check::Manifest;
use super::external::STATEMENT_TIMEOUT;
use super::foreign::{ForeignOptions, hidden_schema, is_name};
use super::tasks::{self, Kind, NewTask, Place, QUEUED, RUNS};
use super::test_route::too_many;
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

/// The longest comment that is kept, in characters.
const MAX_COMMENT: usize = 4_096;

/// How long a failed listing answers for the next ones, so that a page that asks again does not sign in again.
const FAILED_FOR: Duration = Duration::from_secs(10);

/// The listings that a workspace may begin in a minute. One that is kept, or that others wait for, is not begun.
pub const PER_MINUTE: i64 = 20;

/// The listings over one connection that may wait at once.
pub const WAITING: i64 = 4;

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
    /// The columns that the connection's user may read, in the table's order.
    pub columns: Vec<ListedColumn>,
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
    /// Why there are none: one of the words the platform knows.
    #[serde(default)]
    pub reason: Option<String>,
    /// The SQLSTATE of the server's refusal, when there was one.
    #[serde(default)]
    pub sqlstate: Option<String>,
    /// The `receipt` that came with the password. A listing cannot have schemas without it; a failure needs none.
    #[serde(default)]
    pub receipt: Option<String>,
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

/// Puts what was reported in order and within `share` bytes, and answers it with its bytes.
fn ordered(mut schemas: Vec<ListedSchema>, share: usize) -> (Listing, usize) {
    schemas.retain(|s| is_name(&s.name) && !hidden_schema(&s.name));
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
            for column in &mut table.columns {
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
        "cap_busy" => (
            ErrorCode::NotReady,
            tasks::BUSY,
            "The connection's sessions are all in use.",
            "Try again, or raise `read.max_sessions`.",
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
    since: Instant,
    bytes: usize,
    listing: Arc<Listing>,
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
    told: Arc<Notify>,
}

impl std::fmt::Debug for Listings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Listings").finish_non_exhaustive()
    }
}

/// What a listing is read from: the catalog's generation and its connection's version.
type Source = (i64, i64);

/// What a round of [`Listings::get`] came to.
enum Asked {
    Here(Arc<Listing>),
    /// The task may be one from before the connection changed.
    Wait(Place),
    /// A look that begins nothing found no listing of the source as it is now.
    Nothing(Source),
}

impl Listings {
    /// No listing yet; the tasks are rows of `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self {
            store,
            kept: Arc::default(),
            told: Arc::default(),
        }
    }

    fn kept(&self) -> MutexGuard<'_, HashMap<Key, Kept>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends a claimed listing with what its instance reported. The listing is there before its task has ended, so
    /// whoever sees the end finds it.
    pub(super) async fn take(&self, at: Place, report: ListingReport) -> Result<(), ApiError> {
        let Place { tenant, id } = at;
        let read = match report.schemas {
            None => None,
            Some(schemas) => Some(
                tokio::task::spawn_blocking(move || ordered(schemas, CATALOG_BYTES))
                    .await
                    .map_err(|_| internal("the sorter of a listing stopped".into()))?,
            ),
        };
        let mut tx = tasks::begin(&self.store, tenant).await?;
        tasks::hold(&mut tx, at, &report.instance)
            .await
            .map_err(db_failed)?
            .ok_or_else(ApiError::not_found)?;
        if read.is_some() {
            let given = tasks::receipt(&mut tx, at).await.map_err(db_failed)?;
            if given.is_none() || given != report.receipt {
                return Err(ApiError::new(
                    ErrorCode::Conflict,
                    "A listing cannot have schemas without the receipt that came with its secret.",
                ));
            }
        }
        let failure = report.reason.map(|reason| match report.sqlstate {
            Some(state) => format!("{reason}:{state}"),
            None => reason,
        });
        if let Some((listing, bytes)) = read {
            let (catalog, generation, connection_version): (Uuid, i64, i64) = sqlx::query_as(
                "SELECT catalog_id, generation, connection_version FROM connection_tasks \
                 WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            )
            .bind(tenant.org_id)
            .bind(tenant.workspace_id)
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_failed)?;
            self.keep(
                (tenant.org_id, tenant.workspace_id, catalog),
                Kept {
                    generation,
                    connection_version,
                    since: Instant::now(),
                    bytes,
                    listing: Arc::new(listing),
                },
            );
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
    /// plane runs, and when another `platformd` got the answer; `429` when too many were begun or wait; `503` when
    /// the database could not be read.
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
            let at = match self.ask(tenant, catalog, Some(by)).await? {
                Asked::Here(listing) => return Ok(listing),
                Asked::Wait(at) => at,
                Asked::Nothing(_) => break,
            };
            why = match timeout_at(until, self.ended(at)).await {
                Ok(ended) => ended?,
                Err(_) => return Err(failed("worker_lost")),
            };
        }
        match self.ask(tenant, catalog, None).await? {
            Asked::Here(listing) => Ok(listing),
            Asked::Wait(_) => Err(internal("a look at a listing began one".into())),
            // The failure of a read from before a change says nothing about what is there now.
            Asked::Nothing(now) => Err(why.filter(|(_, of)| *of == now).map_or_else(
                || {
                    ApiError::new(
                        ErrorCode::Conflict,
                        "The database was read, but its answer is not here: the catalog changed meanwhile, or \
                         another `platformd` got it.",
                    )
                    .with_hint("Try again. Browsing a database needs an install with one `platformd`.")
                },
                |(why, _)| failed(&why),
            )),
        }
    }

    /// Looks in memory, and otherwise finds or makes the task that everyone waits for. Without `by` it only looks.
    async fn ask(
        &self,
        tenant: Tenant,
        catalog: Uuid,
        by: Option<Uuid>,
    ) -> Result<Asked, ApiError> {
        let mut tx = tasks::begin(&self.store, tenant).await?;
        let row: Option<(Uuid, String, i64)> = sqlx::query_as(
            "SELECT connection_id, options::text, generation FROM catalogs WHERE org_id = $1 AND workspace_id = $2 \
             AND id = $3 AND kind = 'foreign' AND deleted_at IS NULL",
        )
        .bind(tenant.org_id)
        .bind(tenant.workspace_id)
        .bind(catalog)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_failed)?;
        let (connection, options, generation) = row.ok_or_else(ApiError::not_found)?;
        let foreign: ForeignOptions = serde_json::from_str(&options)
            .map_err(|_| internal("a foreign catalog's options cannot be read".into()))?;
        let gone = |what: &str| ApiError::new(ErrorCode::Conflict, what);
        let row = store::get(&mut tx, tenant, connection)
            .await
            .map_err(db_failed)?
            .ok_or_else(|| gone("The catalog's connection is gone."))?;
        let key = (tenant.org_id, tenant.workspace_id, catalog);
        let here = || {
            self.kept().get(&key).and_then(|k| {
                (k.generation == generation
                    && k.connection_version == row.version
                    && k.since.elapsed() < KEPT_FOR)
                    .then(|| Arc::clone(&k.listing))
            })
        };
        if let Some(listing) = here() {
            return Ok(Asked::Here(listing));
        }
        let Some(by) = by else {
            return Ok(Asked::Nothing((generation, row.version)));
        };
        let manifest = Manifest::of(&row.kind)
            .ok_or_else(|| internal("a connection has a kind that is none".into()))?;
        let (slot, secret) = manifest
            .secrets
            .iter()
            .filter(|s| BindingKind::Listing.may_have(s))
            .find_map(|s| Some((s.name, *row.secret_refs.get(s.name)?)))
            .ok_or_else(|| gone("The catalog's connection has no secret to sign in with."))?;
        let secret_version = store::secret_version(&mut tx, tenant, secret)
            .await
            .map_err(db_failed)?
            .ok_or_else(|| gone("The secret of the catalog's connection is gone."))?;
        let mut options = manifest.answered(&row.options, true);
        options.insert("database".to_owned(), foreign.database.into());
        // The only setting of the catalog's own that a listing reads with. The connection's may have become the
        // stricter one since.
        if let Some(own) = foreign.settings.get(STATEMENT_TIMEOUT) {
            let own: u64 = own
                .parse()
                .map_err(|_| internal("a foreign catalog's time limit is no number".into()))?;
            let held = options.get(STATEMENT_TIMEOUT).and_then(Value::as_u64);
            let least = held.map_or(own, |held| held.min(own));
            options.insert(STATEMENT_TIMEOUT.to_owned(), least.into());
        }
        let task = NewTask {
            kind: Kind::Listing {
                catalog,
                generation,
            },
            id: Uuid::now_v7(),
            connection,
            connection_version: row.version,
            options: &options,
            slot,
            secret,
            secret_version,
            rotates: false,
            by,
        };
        tasks::count_alone(&mut tx, tenant, Kind::LISTING)
            .await
            .map_err(db_failed)?;
        let mut open = opened(&mut tx, tenant, catalog, generation)
            .await
            .map_err(db_failed)?;
        if open.is_none() {
            // One that was open may have ended since the first look. What it read is kept before it ends, so it is
            // here by now, and so is its failure.
            if let Some(listing) = here() {
                return Ok(Asked::Here(listing));
            }
            if let Some(failure) = lately(&mut tx, tenant, &task, catalog, generation)
                .await
                .map_err(db_failed)?
            {
                return Err(failed(&failure));
            }
            may_begin(&mut tx, tenant, connection).await?;
            tasks::insert(&mut tx, tenant, &task)
                .await
                .map_err(db_failed)?;
            open = opened(&mut tx, tenant, catalog, generation)
                .await
                .map_err(db_failed)?;
        }
        tasks::commit(tx).await?;
        // Without an open one, the one that was in the way ended just now.
        let id = open.unwrap_or(task.id);
        Ok(Asked::Wait(Place { tenant, id }))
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

/// The listing of the catalog that is waiting or read now.
async fn opened(
    conn: &mut PgConnection,
    tenant: Tenant,
    catalog: Uuid,
    generation: i64,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM connection_tasks WHERE org_id = $1 AND workspace_id = $2 AND catalog_id = $3 \
         AND generation = $4 AND kind = 'listing' AND state IN ('queued', 'claimed')",
    )
    .bind(tenant.org_id)
    .bind(tenant.workspace_id)
    .bind(catalog)
    .bind(generation)
    .fetch_optional(&mut *conn)
    .await
}

/// Refuses a new listing over [`WAITING`] and [`PER_MINUTE`].
async fn may_begin(
    conn: &mut PgConnection,
    tenant: Tenant,
    connection: Uuid,
) -> Result<(), ApiError> {
    if let Some(seconds) = tasks::full_queue(conn, tenant, connection, Kind::LISTING, WAITING)
        .await
        .map_err(db_failed)?
    {
        return Err(too_many(
            seconds,
            "Four databases are waiting to be read over this connection already.",
        ));
    }
    if let Some(seconds) = tasks::full_minute(conn, tenant, Kind::LISTING, PER_MINUTE)
        .await
        .map_err(db_failed)?
    {
        return Err(too_many(
            seconds,
            "The workspace began to read 20 databases within a minute.",
        ));
    }
    Ok(())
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
            columns: Vec::new(),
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
        let (listing, _) = ordered(sent, CATALOG_BYTES);
        assert_eq!(names(&listing), ["B", "a_b", "b"]);
        assert!(!listing.truncated);
        let b = listing.schema("b");
        assert_eq!(b.map(|s| s.tables.len()), Some(2));
        assert!(b.is_some_and(|s| s.table("Z").is_some() && s.table("y").is_none()));
        // A name is one name, not a pattern.
        assert!(listing.schema("axb").is_none() && listing.schema("a%").is_none());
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
        let (all, bytes) = ordered(sent(), CATALOG_BYTES);
        let one = all.schema("a").and_then(|s| s.table("one"));
        let kept = one.and_then(|t| t.comment.as_ref());
        assert_eq!(kept.map(|c| c.chars().count()), Some(MAX_COMMENT));
        let (cut, used) = ordered(sent(), bytes - 1);
        assert!(used < bytes);
        let told: Vec<_> = cut
            .schemas
            .iter()
            .map(|s| (s.tables.len(), s.truncated))
            .collect();
        assert_eq!(told, [(2, false), (0, true), (0, false)]);
        let (none, used) = ordered(sent(), 10);
        assert!(none.schemas.is_empty() && none.truncated && used == 0);
    }

    fn kept(since: Instant, bytes: usize) -> Kept {
        Kept {
            generation: 1,
            connection_version: 1,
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
            r#"{"instance":"i","reason":"server_error","sqlstate":"53300"}"#,
        ] {
            assert!(report_of(Bytes::from(good)).await.is_ok(), "{good}");
        }
        for bad in [
            r#"{"instance":"i"}"#,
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
