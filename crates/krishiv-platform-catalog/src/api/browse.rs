// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The reads of live catalogs, schemas and objects, `GET /lookup` and `GET /search`, a table's commits, and `PATCH` of an object
//! (the access rules are in [`super::routes`]).
//!
//! **Hidden means absent**. Every route decides on the whole path of the rows it read, from one read of the
//! caller's grants in its transaction. A schema or object whose key starts with `__` is the platform's own and absent
//! to everyone.
//!
//! **A list** reads only the rows the caller's grants can show ([`Children`]), in rounds of `ROUND_ROWS`, and still
//! decides on each. It keeps the visible ones until the page is full and reads on to the next visible one: only that
//! gives a full page a token. A token is readable by its holder, so it names a row of its page and no other. The
//! statement may read a few rows too many, so a page also ends after `ROUNDS` rounds: with a token after its last row,
//! or, when it holds none, as the end of the list, and the server logs that.
//!
//! **A table's metadata file** holds its columns and its snapshots' operations, so they take `READ` on the table, as
//! `loadTable` does. It is read after the transaction ends, for [`METADATA_WITHIN`] at most. When it cannot be read the
//! answer leaves them out and the server logs why: what the catalog's own rows say is still true.
//!
//! **A `PATCH` that was allowed and then fails** (a stale `If-Match`, a lock that waited too long) takes the change back
//! and leaves one `failed` record ([`Attempt`]).
//!
//! Not here yet: the audited read of another person's personal schema (AU-T4b), as for `loadTable`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::extract::{Path, RawQuery};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::IdempotentRequest;
use krishiv_platform_api::operation_routes::{signed_in, workspace_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Caller, ETag, HttpError, IfMatch, MountError, RouteEntry, page,
    time_text,
};
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::records::audit::{Object, PrincipalKind, RecordTable};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::{Clock, SystemClock};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ConnectionId, ErrorCode, FieldProblem, Page, PageSize, PageToken, PlatformId as _,
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use self::search::SearchQuery;
use super::refusal::Refusal;
use super::trash_gate::{Children, Need, Step, TrashGate, TrashRights};
use super::trash_routes::{LOCK_WAIT, failure, id_of, internal};
use super::wire::{
    CatalogCreate, CatalogItem, CommitItem, LookupAnswer, LookupItem, ObjectItem, ObjectPatch,
    RenameRequest, SchemaCreate, SchemaItem, SecurableKind, VolumeCreate, dotted,
};
use super::{columns, routes};
use crate::Name;
use crate::connections::listing::Listings;
use crate::iceberg::address::CatalogRef;
use crate::iceberg::commit::metadata::TableMetadata;
use crate::iceberg::commit::route::{Commits, stored};
use crate::iceberg::commit::swap::Committer;
use crate::iceberg::routes::log_cause;
use crate::iceberg::store::{TableRow, resolve_catalog, table_by_id};
use crate::names::name_key;
use crate::trash::Trash;

mod database;
mod events;
mod foreign;
mod health;
mod maintenance;
mod search;
mod stats;
mod writes;

/// The rows one round of a list reads.
const ROUND_ROWS: usize = 1_000;
/// The rounds of one page.
const ROUNDS: usize = 10;
/// The longest an answer waits for a table's metadata file.
pub const METADATA_WITHIN: Duration = Duration::from_secs(5);
/// The longest comment, in characters.
pub const MAX_COMMENT: usize = 4_000;

/// The state of the browse routes.
#[derive(Clone)]
pub struct BrowseRoutes {
    store: Store,
    gate: Arc<dyn TrashGate>,
    files: Arc<dyn Commits>,
    clock: Arc<dyn Clock>,
    trash: Trash,
    listings: Listings,
    /// Who may read the workspace's alerts; without it only an alert's creator sees its events' subject.
    holds: Option<Arc<dyn HoldsCheck>>,
}

/// A `commit_log` row: its number, snapshot and time, and the principal or the work that committed.
type LogRow = (i64, Option<i64>, i64, Option<Uuid>, Option<String>);

impl std::fmt::Debug for BrowseRoutes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowseRoutes").finish_non_exhaustive()
    }
}

/// Microseconds since the epoch of a column.
macro_rules! micros {
    ($column:literal) => {
        concat!("(extract(epoch FROM ", $column, ") * 1000000)::bigint AS ")
    };
}

/// A live catalog's row ([`Row`]), with the `$tail`s after the conditions.
macro_rules! catalogs {
    ($($tail:literal)+) => {
        concat!(
            "SELECT c.kind, c.id, c.name_key, c.comment, c.version, ",
            micros!("c.created_at"),
            "created_at, ",
            micros!("c.updated_at"),
            "updated_at, NULL::uuid AS personal_of, \
             CASE WHEN c.kind = 'foreign' THEN jsonb_build_object('connection', c.connection_id, \
                 'options', c.options, 'refreshed_at', (extract(epoch FROM c.refreshed_at) * 1000000)::bigint \
             )::text ELSE '{}' END AS details, NULL::text AS secured, \
             c.id AS c_id, c.owner_id AS c_owner, c.name AS c_name, c.kind AS c_kind, \
             NULL::uuid AS s_id, NULL::uuid AS s_owner, NULL::text AS s_name, \
             NULL::uuid AS o_owner, NULL::text AS o_name \
             FROM catalogs c WHERE c.deleted_at IS NULL ",
            $($tail),+
        )
    };
}

/// A live schema's row, in a live catalog.
macro_rules! schemas {
    ($($tail:literal)+) => {
        concat!(
            "SELECT 'schema' AS kind, s.id, s.name_key, s.comment, s.version, ",
            micros!("s.created_at"),
            "created_at, ",
            micros!("s.updated_at"),
            "updated_at, s.personal_of, '{}' AS details, NULL::text AS secured, \
             c.id AS c_id, c.owner_id AS c_owner, c.name AS c_name, c.kind AS c_kind, \
             s.id AS s_id, s.owner_id AS s_owner, s.name AS s_name, \
             NULL::uuid AS o_owner, NULL::text AS o_name \
             FROM schemas s JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id \
                                           AND c.id = s.catalog_id \
             WHERE s.deleted_at IS NULL AND c.deleted_at IS NULL AND NOT starts_with(s.name_key, '__') ",
            $($tail),+
        )
    };
}

/// A live object's row, in a live schema. `details` are for who sees the object, `secured` for who may read it.
macro_rules! objects {
    (list $($tail:literal)+) => {
        objects!(@ "NULL::text", $($tail)+)
    };
    ($($tail:literal)+) => {
        objects!(@ "(CASE o.kind \
                WHEN 'view' THEN jsonb_build_object('dialects', w.dialects, 'schema', w.schema_json) \
                WHEN 'function' THEN jsonb_build_object('signature', f.signature, 'body', f.body) \
                WHEN 'metric_view' THEN jsonb_strip_nulls(jsonb_build_object( \
                    'source', jsonb_build_object('type', m.source_type, 'text', m.source_text), \
                    'filter', m.fields -> 'filter', 'dimensions', m.fields -> 'dimensions', \
                    'measures', m.fields -> 'measures', 'yaml', m.yaml, 'schema', m.schema_json)) \
                END)::text", $($tail)+)
    };
    (@ $secured:literal, $($tail:literal)+) => {
        concat!(
            "SELECT o.kind, o.id, o.name_key, o.comment, o.version, ",
            micros!("o.created_at"),
            "created_at, ",
            micros!("o.updated_at"),
            "updated_at, NULL::uuid AS personal_of, \
             (CASE o.kind \
                WHEN 'table' THEN jsonb_build_object('format', t.format, 'location', t.location, \
                                                     'managed', t.managed, 'stored_bytes', t.stored_bytes) \
                WHEN 'volume' THEN jsonb_build_object('kind', v.kind, 'versions', v.versions) \
                WHEN 'view' THEN jsonb_build_object('security', w.security) \
                WHEN 'function' THEN jsonb_build_object('language', f.language, 'security', f.security) \
                WHEN 'metric_view' THEN jsonb_build_object('spec_version', m.spec_version, \
                    'dimension_count', jsonb_array_length(m.fields -> 'dimensions'), \
                    'measure_count', jsonb_array_length(m.fields -> 'measures')) \
                ELSE '{}' END)::text AS details, ",
            $secured,
            " AS secured, \
             c.id AS c_id, c.owner_id AS c_owner, c.name AS c_name, c.kind AS c_kind, \
             s.id AS s_id, s.owner_id AS s_owner, s.name AS s_name, o.owner_id AS o_owner, o.name AS o_name \
             FROM objects o \
             JOIN schemas s ON s.org_id = o.org_id AND s.workspace_id = o.workspace_id AND s.id = o.schema_id \
             JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id \
             LEFT JOIN tables t ON t.org_id = o.org_id AND t.workspace_id = o.workspace_id AND t.object_id = o.id \
             LEFT JOIN volumes v ON v.org_id = o.org_id AND v.workspace_id = o.workspace_id AND v.object_id = o.id \
             LEFT JOIN views w ON w.org_id = o.org_id AND w.workspace_id = o.workspace_id AND w.object_id = o.id \
             LEFT JOIN functions f ON f.org_id = o.org_id AND f.workspace_id = o.workspace_id \
                                  AND f.object_id = o.id \
             LEFT JOIN metric_views m ON m.org_id = o.org_id AND m.workspace_id = o.workspace_id \
                                     AND m.object_id = o.id \
             WHERE o.deleted_at IS NULL AND o.state = 'live' AND s.deleted_at IS NULL AND c.deleted_at IS NULL \
               AND NOT starts_with(o.name_key, '__') AND NOT starts_with(s.name_key, '__') ",
            $($tail),+
        )
    };
}

// Declared here: it uses the macro above.
pub mod agent;

/// The live objects with one of the ids `$1`.
const OBJECTS_BY_IDS: &str = objects!("AND o.id = ANY($1)");

/// One live securable with the securables it lies in.
#[derive(sqlx::FromRow)]
pub(super) struct Row {
    /// An object's kind, `schema`, or a catalog's own kind (`managed`, `foreign`).
    kind: String,
    pub(super) id: Uuid,
    name_key: String,
    comment: Option<String>,
    version: i64,
    created_at: i64,
    updated_at: i64,
    personal_of: Option<Uuid>,
    pub(super) details: String,
    secured: Option<String>,
    c_id: Uuid,
    c_owner: Uuid,
    c_name: String,
    c_kind: String,
    s_id: Option<Uuid>,
    s_owner: Option<Uuid>,
    s_name: Option<String>,
    o_owner: Option<Uuid>,
    o_name: Option<String>,
    /// The caller may not manage the foreign catalog this is, so its answer leaves out how it is set up.
    #[sqlx(skip)]
    outline: bool,
}

impl Row {
    pub(super) fn kind(&self) -> Result<SecurableKind, ApiError> {
        if self.s_id.is_none() {
            return Ok(SecurableKind::Catalog);
        }
        SecurableKind::from_word(&self.kind)
            .ok_or_else(|| internal(Cause::new("a live row has an unknown kind")))
    }

    fn path(&self) -> Result<Vec<Step>, ApiError> {
        let mut path = vec![Step {
            kind: SecurableKind::Catalog,
            id: self.c_id,
            owner: self.c_owner,
        }];
        path.extend(self.s_id.zip(self.s_owner).map(|(id, owner)| Step {
            kind: SecurableKind::Schema,
            id,
            owner,
        }));
        if let Some(owner) = self.o_owner {
            path.push(Step {
                kind: self.kind()?,
                id: self.id,
                owner,
            });
        }
        Ok(path)
    }

    pub(super) fn may(&self, rights: &dyn TrashRights, need: Need) -> Result<bool, ApiError> {
        Ok(rights.may(need, &self.path()?, self.c_kind == "foreign"))
    }

    /// Notes whether the caller sees how a foreign catalog is set up.
    fn outlined(&mut self, rights: &dyn TrashRights) -> Result<(), ApiError> {
        let catalog = self.c_kind == "foreign" && self.s_id.is_none();
        self.outline = catalog && !self.may(rights, Need::Manage)?;
        Ok(())
    }

    /// The row filters and column masks that apply to the caller's read of it.
    async fn policed(
        &self,
        gate: &dyn TrashGate,
        tx: &mut TenantTx,
        caller: &Caller,
        workspace: Uuid,
    ) -> Result<Vec<Uuid>, Stop> {
        let path = self.path()?;
        let foreign = self.c_kind == "foreign";
        Ok(gate.policed(tx, caller, workspace, &path, foreign).await?)
    }

    fn full_name(&self) -> String {
        let parts: Vec<String> = std::iter::once(&self.c_name)
            .chain(&self.s_name)
            .chain(&self.o_name)
            .cloned()
            .collect();
        dotted(&parts)
    }

    fn catalog(self) -> Result<CatalogItem, ApiError> {
        let foreign = (self.c_kind == "foreign")
            .then(|| foreign::Stored::read(&self.details))
            .transpose()?;
        let (connection, mut options, refreshed) = foreign.map_or((None, None, None), |f| {
            (Some(f.connection), Some(f.options), f.refreshed_at)
        });
        // The schemas it names are there whether or not the caller may see each.
        if self.outline
            && let Some(options) = &mut options
        {
            options.schemas = None;
            options.settings = BTreeMap::new();
        }
        Ok(CatalogItem {
            connection: connection.map(|c| ConnectionId::from_uuid(c).to_string()),
            options,
            refreshed_at: refreshed.map(time_text).transpose()?,
            id: self.id.to_string(),
            name: self.c_name,
            kind: self.c_kind,
            owner: self.c_owner.to_string(),
            comment: self.comment,
            created_at: time_text(self.created_at)?,
            version: self.version,
        })
    }

    fn schema(self) -> Result<SchemaItem, ApiError> {
        let (Some(name), Some(owner)) = (self.s_name, self.s_owner) else {
            return Err(internal(Cause::new("a schema's row has no schema")));
        };
        Ok(SchemaItem {
            id: self.id.to_string(),
            catalog_id: self.c_id.to_string(),
            name,
            personal_of: self.personal_of.map(|p| p.to_string()),
            owner: owner.to_string(),
            comment: self.comment,
            created_at: time_text(self.created_at)?,
            version: self.version,
        })
    }

    fn object(self) -> Result<ObjectItem, ApiError> {
        let (kind, full_name) = (self.kind()?, self.full_name());
        let (Some(schema), Some(name), Some(owner)) = (self.s_id, self.o_name, self.o_owner) else {
            return Err(internal(Cause::new("an object's row has no object")));
        };
        Ok(ObjectItem {
            id: self.id.to_string(),
            schema_id: schema.to_string(),
            kind,
            name,
            full_name,
            owner: owner.to_string(),
            comment: self.comment,
            created_at: time_text(self.created_at)?,
            updated_at: time_text(self.updated_at)?,
            version: self.version,
            columns: None,
            details: json(&self.details)?,
        })
    }
}

fn json(text: &str) -> Result<Value, ApiError> {
    serde_json::from_str(text).map_err(|_| internal(Cause::new("a stored document is not JSON")))
}

/// The level of a securable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Level {
    Catalog,
    Schema,
    Object,
}

/// What a list lists.
#[derive(Debug, Clone, Copy)]
enum Of {
    Catalogs,
    Schemas(Uuid),
    Objects(Uuid),
}

/// Where a list goes on: after the key and id of a row.
type After = (String, Uuid);

/// The first value of a list token's key: the list was in the order of its names' bytes. A token from before that order
/// has only the key and id, and going on from it could skip rows without a word, so it is refused.
const BYTE_ORDER: &str = "bytes";

/// `?page_size=&page_token=`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// `?kind=&page_size=&page_token=`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ObjectsQuery {
    kind: Option<String>,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// `?name=&kind=`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LookupQuery {
    name: String,
    kind: Option<String>,
}

/// One list's request, read.
struct ListRequest {
    of: Of,
    kind: Option<String>,
    size: usize,
    after: Option<After>,
    /// The filters a token is good for.
    filters: String,
}

/// Why a request stopped: an answer, or a refusal of a caller who sees the object, which is recorded.
pub(super) enum Stop {
    Answer(HttpError),
    Denied {
        message: &'static str,
        action: &'static str,
        privilege: &'static str,
        /// The policies that made it, when the caller has the right.
        policies: Vec<Uuid>,
        party: (String, PrincipalKind),
        /// The refused object's kind word ([`Refusal::kind`]).
        kind: &'static str,
    },
}

impl Stop {
    fn denied(
        rights: &dyn TrashRights,
        kind: SecurableKind,
        action: &'static str,
        privilege: &'static str,
        message: &'static str,
    ) -> Self {
        let (id, principal) = rights.party();
        Self::Denied {
            message,
            action,
            privilege,
            policies: Vec::new(),
            party: (id.to_owned(), principal),
            kind: kind.word(),
        }
    }

    /// The refusal of a caller who may read the object, but not past the row filters and column masks `policies`.
    fn policed(
        rights: &dyn TrashRights,
        kind: SecurableKind,
        action: &'static str,
        privilege: &'static str,
        policies: Vec<Uuid>,
    ) -> Self {
        let (id, principal) = rights.party();
        Self::Denied {
            message: "A row filter or a column mask applies to your reads of this table, so its statistics are not shown.",
            action,
            privilege,
            policies,
            party: (id.to_owned(), principal),
            kind: kind.word(),
        }
    }
}

impl From<ApiError> for Stop {
    fn from(e: ApiError) -> Self {
        Self::Answer(HttpError(e))
    }
}

impl From<HttpError> for Stop {
    fn from(e: HttpError) -> Self {
        Self::Answer(e)
    }
}

impl From<StoreError> for Stop {
    fn from(e: StoreError) -> Self {
        failure(&e).into()
    }
}

impl From<sqlx::Error> for Stop {
    fn from(e: sqlx::Error) -> Self {
        StoreError::from(e).into()
    }
}

type Rights = Box<dyn TrashRights>;

impl BrowseRoutes {
    /// The routes over `store`, with the caller's rights from `gate` and the tables' metadata files from `files`.
    #[must_use]
    pub fn new(store: Store, gate: Arc<dyn TrashGate>, files: Arc<dyn Commits>) -> Self {
        Self {
            listings: Listings::new(store.clone()),
            store,
            gate,
            files,
            clock: Arc::new(SystemClock),
            trash: Trash::default(),
            holds: None,
        }
    }

    /// The same routes, showing the alerts' events to whoever `holds` says may read alerts.
    #[must_use]
    pub fn with_holds(self, holds: Arc<dyn HoldsCheck>) -> Self {
        Self {
            holds: Some(holds),
            ..self
        }
    }

    /// What these routes know of the databases of the foreign catalogs. The routes to which the data plane answers
    /// have to share it.
    #[must_use]
    pub fn listings(&self) -> Listings {
        self.listings.clone()
    }

    /// These routes with the `listings` that others share.
    #[must_use]
    pub fn with_listings(self, listings: Listings) -> Self {
        Self { listings, ..self }
    }

    /// The same routes, dropping by `trash`'s rules and hooks.
    #[must_use]
    pub fn with_trash(self, trash: Trash) -> Self {
        Self { trash, ..self }
    }

    /// The same routes on `clock`.
    #[must_use]
    pub fn with_clock(self, clock: Arc<dyn Clock>) -> Self {
        Self { clock, ..self }
    }

    /// A transaction for a read, and the caller's rights in it.
    async fn open(&self, caller: &Caller, workspace: Uuid) -> Result<(TenantTx, Rights), Stop> {
        let mut tx = self.store.workspace(caller.org_id, workspace).await?;
        let rights = self
            .gate
            .rights_unlocked(&mut tx, caller, workspace)
            .await?
            .ok_or_else(ApiError::not_found)?;
        Ok((tx, rights))
    }

    async fn list(
        &self,
        caller: &Caller,
        workspace: Uuid,
        request: ListRequest,
    ) -> Result<(Vec<Row>, Option<PageToken>), Stop> {
        let (mut tx, rights) = self.open(caller, workspace).await?;
        // What is listed lies in something the caller must see, also when there is nothing in it.
        let parent = match request.of {
            Of::Catalogs => None,
            Of::Schemas(id) => Some(seen(&mut tx, rights.as_ref(), Level::Catalog, id).await?),
            Of::Objects(id) => Some(seen(&mut tx, rights.as_ref(), Level::Schema, id).await?),
        };
        let reads = rights.children(
            &parent.as_ref().map_or_else(|| Ok(Vec::new()), Row::path)?,
            parent.as_ref().is_some_and(|p| p.c_kind == "foreign"),
            &request.kinds(),
        );
        let mut after = request.after.clone();
        let mut kept: Vec<Row> = Vec::new();
        // Whether a visible row lies behind the page, or may: the rounds ran out before the end of the list.
        let mut more = true;
        'page: for _ in 0..ROUNDS {
            let mut round = round(&mut tx, &request, &reads, after.as_ref()).await?;
            // One row past the round says whether the list goes on.
            let ended = round.len() <= ROUND_ROWS;
            round.truncate(ROUND_ROWS);
            for mut row in round {
                after = Some((row.name_key.clone(), row.id));
                if row.may(rights.as_ref(), Need::See)? {
                    row.outlined(rights.as_ref())?;
                    if kept.len() == request.size {
                        break 'page;
                    }
                    kept.push(row);
                }
            }
            if ended {
                more = false;
                break;
            }
        }
        tx.commit().await?;
        if more && kept.is_empty() {
            tracing::warn!("a list of the catalog ended before all of its rows were read");
        }
        // The next page goes on after a row of this one, so a token holds nothing the page does not.
        let next = kept.last().filter(|_| more).map(|row| {
            let key = vec![
                BYTE_ORDER.into(),
                row.name_key.clone().into(),
                row.id.to_string().into(),
            ];
            page::encode(key, &request.filters, self.clock.now())
        });
        Ok((kept, next))
    }

    /// The live securable `id` of `level` the caller sees.
    async fn one(
        &self,
        caller: &Caller,
        workspace: Uuid,
        level: Level,
        id: Uuid,
    ) -> Result<Row, Stop> {
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let row = seen(&mut tx, rights.as_ref(), level, id).await?;
        tx.commit().await?;
        Ok(row)
    }

    async fn object(&self, caller: &Caller, workspace: Uuid, id: Uuid) -> Result<ObjectItem, Stop> {
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let row = seen(&mut tx, rights.as_ref(), Level::Object, id).await?;
        self.item(tx, caller, row, rights.as_ref()).await
    }

    /// The whole answer for an object, ending `tx`. What it says takes `READ` on it. A function has no `READ`: its
    /// signature is for who may `RUN` it, its body for who has `MANAGE`.
    async fn item(
        &self,
        mut tx: TenantTx,
        caller: &Caller,
        row: Row,
        rights: &dyn TrashRights,
    ) -> Result<ObjectItem, Stop> {
        let loaded = loaded(&mut tx, &row, rights).await?;
        tx.commit().await?;
        self.shown(caller, row, rights, loaded).await
    }

    /// The item of `row` as `rights` show it, with what [`loaded`] read for it.
    async fn shown(
        &self,
        caller: &Caller,
        row: Row,
        rights: &dyn TrashRights,
        loaded: Loaded,
    ) -> Result<ObjectItem, Stop> {
        let function = row.kind()? == SecurableKind::Function;
        let reads = row.may(rights, if function { Need::Run } else { Need::Read })?;
        let body = function && row.may(rights, Need::Manage)?;
        let secured = row
            .secured
            .as_deref()
            .filter(|_| reads)
            .map(json)
            .transpose()?;
        let mut item = row.object()?;
        if let (Some(Value::Object(secured)), Some(details)) =
            (secured, item.details.as_object_mut())
        {
            for (key, mut value) in secured {
                if key == "schema" {
                    item.columns = columns::of_schema(&value);
                } else if key != "body" || body {
                    // A metric view's source names the objects of it the caller sees.
                    if key == "source"
                        && let (Some(source), Some(objects)) =
                            (value.as_object_mut(), &loaded.sources)
                    {
                        source.insert("objects".to_owned(), objects.clone());
                    }
                    details.insert(key, value);
                }
            }
        }
        if item.kind == SecurableKind::MetricView
            && let Some(columns) = item.columns.as_mut()
        {
            columns::name_fields(columns, &item.details);
        }
        if let Some(table) = loaded.table {
            let metadata = self.metadata(caller, &table).await;
            item.columns = metadata.as_ref().and_then(columns::of_table);
        }
        Ok(item)
    }

    /// The table's current metadata file; `None`, logged, when it cannot be read.
    async fn metadata(&self, caller: &Caller, table: &TableRow) -> Option<TableMetadata> {
        let location = table.metadata_location.as_deref()?;
        let files = self
            .files
            .files(caller.org_id, &Committer::caller(caller, None), table);
        let cause = match tokio::time::timeout(METADATA_WITHIN, stored(&*files, location)).await {
            Ok(Ok(metadata)) => return Some(metadata),
            Ok(Err(e)) => log_cause(&e),
            Err(_) => Cause::new("the read took too long"),
        };
        tracing::warn!(
            cause = %Cause::new("table ").plain(&table.id.to_string()).words(": ").cause(&cause),
            "a table's metadata file was not read"
        );
        None
    }

    async fn lookup(
        &self,
        caller: &Caller,
        workspace: Uuid,
        query: &LookupQuery,
    ) -> Result<LookupAnswer, Stop> {
        if let Some(kind) = &query.kind
            && !routes::LOOKUP_KINDS.contains(&kind.as_str())
        {
            return Err(refused("kind", "is not a kind of the catalog").into());
        }
        let parts = parts(&query.name)
            .filter(|p| p.len() <= 3)
            .ok_or_else(|| refused("name", "is not one to three dotted parts"))?;
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let mut found = named(&mut tx, caller, &parts).await?;
        tx.commit().await?;
        let rank = |row: &Row| {
            routes::LOOKUP_KINDS
                .iter()
                .position(|k| *k == row.kind)
                .unwrap_or(0)
        };
        found.sort_by_key(rank);
        let mut items = Vec::new();
        for row in found {
            let kind = row.kind()?;
            if query.kind.as_deref().is_none_or(|k| k == kind.word())
                && row.may(rights.as_ref(), Need::See)?
            {
                items.push(LookupItem {
                    id: row.id.to_string(),
                    kind,
                    full_name: row.full_name(),
                });
            }
        }
        if items.is_empty() {
            return Err(ApiError::not_found().into());
        }
        Ok(LookupAnswer { items })
    }

    async fn commits(
        &self,
        caller: &Caller,
        workspace: Uuid,
        id: Uuid,
        raw: Option<&str>,
        query: PageQuery,
    ) -> Result<Page<CommitItem>, Stop> {
        let now = self.clock.now();
        let size = size_of(query.page_size)?;
        let filters = page::filters_of(raw);
        let before = query
            .page_token
            .map(|token| {
                let key = page::decode(&token, &filters, now)?;
                match key.as_slice() {
                    [seq] => seq.as_i64(),
                    _ => None,
                }
                .ok_or_else(bad_token)
            })
            .transpose()?;
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let row = seen(&mut tx, rights.as_ref(), Level::Object, id).await?;
        let kind = row.kind()?;
        if kind != SecurableKind::Table {
            return Err(ApiError::not_found().into());
        }
        if !row.may(rights.as_ref(), Need::Read)? {
            return Err(Stop::denied(
                rights.as_ref(),
                kind,
                "table.read",
                "READ",
                "You may not read this table, so not its commits either.",
            ));
        }
        let mut commits: Vec<LogRow> = sqlx::query_as(
            "SELECT seq, snapshot_id, (extract(epoch FROM at) * 1000000)::bigint, committed_by, committed_by_work \
             FROM commit_log \
             WHERE org_id = $1 AND workspace_id = $2 AND table_id = $3 AND ($4::bigint IS NULL OR seq < $4) \
             ORDER BY seq DESC LIMIT $5",
        )
        .bind(caller.org_id)
        .bind(workspace)
        .bind(id)
        .bind(before)
        .bind(limit(size))
        .fetch_all(&mut *tx)
        .await?;
        let table = table_by_id(&mut tx, id).await?;
        tx.commit().await?;

        let more = commits.len() > size;
        commits.truncate(size);
        let next = commits
            .last()
            .filter(|_| more)
            .map(|(seq, ..)| page::encode(vec![(*seq).into()], &filters, now));
        let operations = match table {
            Some(table) if commits.iter().any(|(_, snapshot, ..)| snapshot.is_some()) => self
                .metadata(caller, &table)
                .await
                .as_ref()
                .map(columns::operations)
                .unwrap_or_default(),
            _ => BTreeMap::new(),
        };
        let items = commits
            .into_iter()
            .map(|(seq, snapshot, at, by, work)| {
                Ok(CommitItem {
                    id: seq,
                    snapshot_id: snapshot.map(|s| s.to_string()),
                    committed_at: time_text(at)?,
                    committed_by: by.map(|id| id.to_string()),
                    committed_by_work: work,
                    operation: snapshot.and_then(|s| operations.get(&s).cloned()),
                    restore_statement: None,
                })
            })
            .collect::<Result<_, ApiError>>()?;
        Ok(Page {
            items,
            next_page_token: next,
        })
    }

    async fn patch(
        &self,
        caller: &Caller,
        workspace: Uuid,
        id: Uuid,
        patch: ObjectPatch,
        if_match: &IfMatch,
        recorder: &Recorder,
    ) -> Result<ObjectItem, Stop> {
        let comment = patch.comment;
        if let Some(Some(text)) = &comment
            && (text.contains('\0') || text.chars().count() > MAX_COMMENT)
        {
            return Err(refused("comment", "has at most 4,000 characters and no U+0000").into());
        }
        let mut tx = self.store.workspace(caller.org_id, workspace).await?;
        sqlx::query("SELECT set_config('lock_timeout', $1, true)")
            .bind(LOCK_WAIT)
            .execute(&mut *tx)
            .await?;
        let rights = self
            .gate
            .rights(&mut tx, caller, workspace)
            .await?
            .ok_or_else(ApiError::not_found)?;
        // A hidden object is absent also while another request holds its lock: the lock comes after this read.
        let mut row = seen(&mut tx, rights.as_ref(), Level::Object, id).await?;
        let kind = row.kind()?;
        // Nobody changes what lies in the `system` catalog, so no grant is missing and no owner can help.
        if row.c_kind == "system" {
            return Err(ApiError::new(
                ErrorCode::PermissionDenied,
                "Nobody changes what lies in the `system` catalog.",
            )
            .into());
        }
        if !row.may(rights.as_ref(), Need::Manage)? {
            return Err(Stop::denied(
                rights.as_ref(),
                kind,
                "object.update",
                "MANAGE",
                "You may not change this object.",
            ));
        }
        // Allowed: from here a failure takes the change back and leaves a `failed` record.
        let (id_text, name) = (row.id.to_string(), row.full_name());
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: kind.word(),
                id: Some(&id_text),
                name: Some(&name),
            },
            changes: &[],
            details: &[],
            compute_id: None,
        };
        let mut attempt = Attempt::begin(tx).await?;
        let made = async {
            let tx = attempt.tx();
            // Locked inside the attempt, so a lock that times out leaves a `failed` record, and the row read next
            // is the one that is changed.
            sqlx::query("SELECT 1 FROM objects WHERE id = $1 FOR UPDATE")
                .bind(id)
                .execute(&mut **tx)
                .await?;
            row = seen(tx, rights.as_ref(), Level::Object, id).await?;
            let current = u64::try_from(row.version)
                .map_err(|_| internal(Cause::new("a row's version is negative")))?;
            if_match.check(current)?;
            if let Some(comment) = comment {
                let (version, updated_at): (i64, i64) = sqlx::query_as(
                    "UPDATE objects SET comment = $2, updated_at = now(), version = version + 1 WHERE id = $1 \
                     RETURNING version, (extract(epoch FROM updated_at) * 1000000)::bigint",
                )
                .bind(id)
                .bind(&comment)
                .fetch_one(&mut **tx)
                .await?;
                row.comment = comment;
                row.version = version;
                row.updated_at = updated_at;
                altered(tx, caller, workspace, &row, kind, recorder).await?;
            }
            loaded(tx, &row, rights.as_ref()).await
        }
        .await
        .map_err(unrecorded);
        let loaded = attempt
            .end(recorder, &routes::OBJECT_PATCH, &on, made)
            .await?;
        self.shown(caller, row, rights.as_ref(), loaded).await
    }

    /// The answer of a request on `id`, its refusal recorded.
    async fn answered<T>(
        &self,
        result: Result<T, Stop>,
        caller: &Caller,
        workspace: Uuid,
        id: Uuid,
        recorder: &Recorder,
    ) -> Result<T, HttpError> {
        match result {
            Ok(answer) => Ok(answer),
            Err(Stop::Answer(e)) => Err(e),
            Err(Stop::Denied {
                message,
                action,
                privilege,
                policies,
                party,
                kind,
            }) => {
                Refusal {
                    org: caller.org_id,
                    workspace,
                    action,
                    privilege: Some(privilege),
                    policies: &policies,
                    party: &party,
                    kind,
                    id: &id.to_string(),
                    recorder,
                }
                .record(&self.store, self.clock.now())
                .await
                .map_err(|e| HttpError(failure(&e)))?;
                let hint = if policies.is_empty() {
                    format!("Ask its owner for {privilege} on it.")
                } else {
                    "Ask who manages the tag's policy to except one of your teams.".to_owned()
                };
                Err(HttpError(
                    ApiError::new(ErrorCode::PermissionDenied, message).with_hint(hint),
                ))
            }
        }
    }
}

/// What an object's answer reads beside its row, all of it for who has `READ`.
#[derive(Default)]
struct Loaded {
    /// The table's row, for its metadata file.
    table: Option<TableRow>,
    /// A metric view's `details.source.objects`: its sources that the caller sees.
    sources: Option<Value>,
}

/// What [`Loaded`] holds for `row`, read in `tx`, when `rights` let the caller read it and it is no function.
async fn loaded(tx: &mut TenantTx, row: &Row, rights: &dyn TrashRights) -> Result<Loaded, Stop> {
    let kind = row.kind()?;
    if kind == SecurableKind::Function || !row.may(rights, Need::Read)? {
        return Ok(Loaded::default());
    }
    let sources = match kind {
        SecurableKind::MetricView => Some(sources_of(tx, row.id, rights).await?),
        _ => None,
    };
    Ok(Loaded {
        table: table_by_id(tx, row.id).await?,
        sources,
    })
}

/// The sources of the metric view `id` that are live and that the caller sees, as `{id, full_name}`, in the order
/// they were written. One the caller does not see is left out, so its id is never handed out.
async fn sources_of(tx: &mut TenantTx, id: Uuid, rights: &dyn TrashRights) -> Result<Value, Stop> {
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT unnest(source_ids) FROM metric_views WHERE object_id = $1")
            .bind(id)
            .fetch_all(&mut **tx)
            .await?;
    let rows: Vec<Row> = sqlx::query_as(objects!("AND o.id = ANY($1)"))
        .bind(&ids)
        .fetch_all(&mut **tx)
        .await?;
    let mut seen = Vec::new();
    for source in &ids {
        if let Some(row) = rows.iter().find(|r| r.id == *source)
            && row.may(rights, Need::See)?
        {
            seen.push(
                serde_json::json!({ "id": row.id.to_string(), "full_name": row.full_name() }),
            );
        }
    }
    Ok(Value::Array(seen))
}

/// The record and the event of a changed comment; neither holds its text.
async fn altered(
    tx: &mut TenantTx,
    caller: &Caller,
    workspace: Uuid,
    row: &Row,
    kind: SecurableKind,
    recorder: &Recorder,
) -> Result<(), Stop> {
    let (id, name) = (row.id.to_string(), row.full_name());
    recorder
        .record(
            tx,
            &routes::OBJECT_PATCH,
            &Changed {
                table: RecordTable::Workspace,
                object: Object {
                    kind: kind.word(),
                    id: Some(&id),
                    name: Some(&name),
                },
                changes: &[],
                details: &[("changed", "comment")],
                compute_id: None,
            },
        )
        .await
        .map_err(|e| e.0)?;
    let data = serde_json::json!({
        "id": id, "kind": kind.word(), "full_name": name, "changed": ["comment"],
    });
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: "object.altered".to_owned(),
            workspace_id: Some(workspace),
            subject_type: "object".to_owned(),
            subject_id: row.id,
            seq: row.version,
            actor: serde_json::json!({ "principal_id": caller.principal_id.to_string() })
                .to_string(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await?;
    Ok(())
}

/// The live securable `id` whatever the caller's rights: the answer of a write that just made or moved it, which
/// the caller may no longer see by the new path (a move out of the schema its right came from).
async fn live(tx: &mut TenantTx, level: Level, id: Uuid) -> Result<Row, Stop> {
    let row: Option<Row> = sqlx::query_as(match level {
        Level::Catalog => catalogs!("AND c.id = $1"),
        Level::Schema => schemas!("AND s.id = $1"),
        Level::Object => objects!("AND o.id = $1"),
    })
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    row.ok_or_else(|| internal(Cause::new("a row just written is not live")).into())
}

/// The live securable `id` the caller sees, else `404`.
pub(super) async fn seen(
    tx: &mut TenantTx,
    rights: &dyn TrashRights,
    level: Level,
    id: Uuid,
) -> Result<Row, Stop> {
    let row: Option<Row> = sqlx::query_as(match level {
        Level::Catalog => catalogs!("AND c.id = $1"),
        Level::Schema => schemas!("AND s.id = $1"),
        Level::Object => objects!("AND o.id = $1"),
    })
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    match row {
        Some(mut row) if row.may(rights, Need::See)? => {
            row.outlined(rights)?;
            Ok(row)
        }
        _ => Err(ApiError::not_found().into()),
    }
}

/// The binds of the list queries: the parent's id, an object kind, the key and id the round starts after, and the rows
/// of the round; then, where only some rows are read ([`Children::Only`]), their ids, the owner and the kinds. The names
/// go by their bytes (`COLLATE "C"`), as in the lists of the Iceberg REST catalog and in the indexes that serve both.
macro_rules! list_catalogs {
    ($only:literal) => {
        catalogs!(
            "AND $1::uuid IS NULL AND $2::text IS NULL \
             AND ($3::text IS NULL OR (c.name_key COLLATE \"C\", c.id) > ($3, $4::uuid)) "
            $only
            " ORDER BY c.name_key COLLATE \"C\", c.id LIMIT $5"
        )
    };
}

macro_rules! list_schemas {
    ($only:literal) => {
        schemas!(
            "AND s.catalog_id = $1 AND $2::text IS NULL \
             AND ($3::text IS NULL OR (s.name_key COLLATE \"C\", s.id) > ($3, $4::uuid)) "
            $only
            " ORDER BY s.name_key COLLATE \"C\", s.id LIMIT $5"
        )
    };
}

macro_rules! list_objects {
    ($only:literal) => {
        objects!(
            list "AND o.schema_id = $1 AND ($2::text IS NULL OR o.kind = $2) \
             AND ($3::text IS NULL OR (o.name_key COLLATE \"C\", o.id) > ($3, $4::uuid)) "
            $only
            " ORDER BY o.name_key COLLATE \"C\", o.id LIMIT $5"
        )
    };
}

const LIST_CATALOGS: &str = list_catalogs!("");
/// A workspace has few catalogs, so one statement serves with and without kinds.
const LIST_ONLY_CATALOGS: &str = list_catalogs!(
    "AND (c.id = ANY($6) OR c.owner_id = $7 \
          OR (CASE c.kind WHEN 'foreign' THEN 'foreign' ELSE 'catalog' END) = ANY($8))"
);

/// One round of a catalog's schemas; public for the test of its plan.
#[doc(hidden)]
pub const LIST_SCHEMAS: &str = list_schemas!("");
/// The same for a caller who sees some of them. They are of one kind, so `$8` is always empty.
#[doc(hidden)]
pub const LIST_ONLY_SCHEMAS: &str =
    list_schemas!("AND (s.id = ANY($6) OR s.owner_id = $7) AND cardinality($8::text[]) = 0");

/// One round of a schema's objects; public for the test of its plan.
#[doc(hidden)]
pub const LIST_OBJECTS: &str = list_objects!("");
/// The same for a caller who sees no whole kind of them: `$8` is empty, and the rows are found by the indexes.
#[doc(hidden)]
pub const LIST_ONLY_OBJECTS: &str =
    list_objects!("AND (o.id = ANY($6) OR o.owner_id = $7) AND cardinality($8::text[]) = 0");
/// The same for a caller who sees every object of the kinds `$8`, and some of the others.
const LIST_KINDS_OBJECTS: &str =
    list_objects!("AND (o.id = ANY($6) OR o.owner_id = $7 OR o.kind = ANY($8))");

/// One round of a list: the rows of `reads` after `after`, one more than [`ROUND_ROWS`] at most.
async fn round(
    tx: &mut TenantTx,
    request: &ListRequest,
    reads: &Children,
    after: Option<&After>,
) -> Result<Vec<Row>, Stop> {
    let parent = match request.of {
        Of::Catalogs => None,
        Of::Schemas(id) | Of::Objects(id) => Some(id),
    };
    let sql = match (reads, request.of) {
        (Children::None, _) => return Ok(Vec::new()),
        (Children::All, Of::Catalogs) => LIST_CATALOGS,
        (Children::All, Of::Schemas(_)) => LIST_SCHEMAS,
        (Children::All, Of::Objects(_)) => LIST_OBJECTS,
        (Children::Only { .. }, Of::Catalogs) => LIST_ONLY_CATALOGS,
        (Children::Only { .. }, Of::Schemas(_)) => LIST_ONLY_SCHEMAS,
        (Children::Only { kinds, .. }, Of::Objects(_)) if kinds.is_empty() => LIST_ONLY_OBJECTS,
        (Children::Only { .. }, Of::Objects(_)) => LIST_KINDS_OBJECTS,
    };
    let mut query = sqlx::query_as(sql)
        .bind(parent)
        .bind(&request.kind)
        .bind(after.map(|a| &a.0))
        .bind(after.map(|a| a.1))
        .bind(limit(ROUND_ROWS));
    if let Children::Only { kinds, ids, owner } = reads {
        query = query.bind(ids).bind(owner).bind(kinds);
    }
    Ok(query.fetch_all(&mut **tx).await?)
}

/// The live securables a dotted name names, visible or not. `workspace` in the first place is the workspace's default
/// catalog, `me` the caller's personal schema, so an object of it is `me.<object>`.
pub(super) async fn named(
    tx: &mut TenantTx,
    caller: &Caller,
    parts: &[String],
) -> Result<Vec<Row>, Stop> {
    let Some((first, below)) = parts.split_first() else {
        return Ok(Vec::new());
    };
    let mut below = below.iter();
    let schema = if name_key(first) == "me" {
        sqlx::query_as::<_, Row>(schemas!("AND s.personal_of = $1 AND c.role = 'users'"))
            .bind(caller.principal_id)
            .fetch_optional(&mut **tx)
            .await?
    } else {
        let catalog = if name_key(first) == "workspace" {
            CatalogRef::Workspace
        } else {
            CatalogRef::Named(first.clone())
        };
        let Some(catalog) = resolve_catalog(tx, &catalog).await? else {
            return Ok(Vec::new());
        };
        let Some(schema) = below.next() else {
            return Ok(sqlx::query_as(catalogs!("AND c.id = $1"))
                .bind(catalog.id)
                .fetch_all(&mut **tx)
                .await?);
        };
        let Some(schema) = Name::lookup(schema) else {
            return Ok(Vec::new());
        };
        sqlx::query_as(schemas!("AND s.catalog_id = $1 AND s.name_key = $2"))
            .bind(catalog.id)
            .bind(schema.key)
            .fetch_optional(&mut **tx)
            .await?
    };
    let Some(schema) = schema else {
        return Ok(Vec::new());
    };
    let Some(object) = below.next() else {
        return Ok(vec![schema]);
    };
    // `me.<object>.<more>` names nothing.
    let (None, Some(object)) = (below.next(), Name::lookup(object)) else {
        return Ok(Vec::new());
    };
    Ok(
        sqlx::query_as(objects!(list "AND o.schema_id = $1 AND o.name_key = $2"))
            .bind(schema.id)
            .bind(object.key)
            .fetch_all(&mut **tx)
            .await?,
    )
}

/// The parts of a dotted name as SQL writes it ([`dotted`]); `None` when it is not one. A part outside backquotes may
/// hold any character but a `.` and a backquote.
pub(super) fn parts(name: &str) -> Option<Vec<String>> {
    let mut parts = Vec::new();
    let mut rest = name;
    loop {
        let part;
        if let Some(mut quoted) = rest.strip_prefix('`') {
            let mut text = String::new();
            loop {
                let (head, tail) = quoted.split_once('`')?;
                text.push_str(head);
                match tail.strip_prefix('`') {
                    Some(more) => {
                        text.push('`');
                        quoted = more;
                    }
                    None => {
                        rest = tail;
                        break;
                    }
                }
            }
            part = text;
        } else {
            let end = rest.find('.').unwrap_or(rest.len());
            let (head, tail) = rest.split_at(end);
            part = head.to_owned();
            rest = tail;
            if part.contains('`') {
                return None;
            }
        }
        if part.is_empty() {
            return None;
        }
        parts.push(part);
        if rest.is_empty() {
            return Some(parts);
        }
        rest = rest.strip_prefix('.')?;
    }
}

pub(super) fn size_of(size: Option<u32>) -> Result<usize, ApiError> {
    Ok(usize::try_from(PageSize::new(size)?.get()).unwrap_or(usize::MAX))
}

/// `size` rows and the one after them.
fn limit(size: usize) -> i64 {
    i64::try_from(size).unwrap_or(i64::MAX).saturating_add(1)
}

pub(super) fn refused(field: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        "The request is not valid.",
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

pub(super) fn bad_token() -> ApiError {
    refused("page_token", "is not valid")
}

/// The key of a list's token; one this list did not write is refused. One of an earlier release is no longer valid:
/// from before [`BYTE_ORDER`], or without the name of its row.
fn after_of(key: &[Value]) -> Result<After, ApiError> {
    let (ordered, row) = match key {
        [Value::String(order), row @ ..] if order == BYTE_ORDER && row.len() == 2 => (true, row),
        _ => (false, key),
    };
    let (name, id) = match row {
        [Value::Null, Value::String(id)] => (None, id),
        [Value::String(name), Value::String(id)] if !name.contains('\0') => (Some(name), id),
        _ => return Err(bad_token()),
    };
    let id = Uuid::try_parse(id).map_err(|_| bad_token())?;
    name.filter(|_| ordered)
        .map(|name| (name.clone(), id))
        .ok_or_else(page::no_longer_valid)
}

impl ListRequest {
    /// The kinds of what it lists.
    fn kinds(&self) -> Vec<SecurableKind> {
        match self.of {
            Of::Catalogs => vec![SecurableKind::Catalog],
            Of::Schemas(_) => vec![SecurableKind::Schema],
            Of::Objects(_) => routes::KINDS
                .iter()
                .filter(|word| self.kind.as_deref().is_none_or(|kind| kind == **word))
                .filter_map(|word| SecurableKind::from_word(word))
                .collect(),
        }
    }

    fn new(
        routes: &BrowseRoutes,
        of: Of,
        raw: Option<&str>,
        query: ObjectsQuery,
    ) -> Result<Self, ApiError> {
        if let Some(kind) = &query.kind
            && !routes::KINDS.contains(&kind.as_str())
        {
            return Err(refused("kind", "is not a kind of object"));
        }
        let filters = page::filters_of(raw);
        let after = query
            .page_token
            .map(|token| after_of(&page::decode(&token, &filters, routes.clock.now())?))
            .transpose()?;
        Ok(Self {
            of,
            kind: query.kind,
            size: size_of(query.page_size)?,
            after,
            filters,
        })
    }
}

impl From<PageQuery> for ObjectsQuery {
    fn from(q: PageQuery) -> Self {
        Self {
            kind: None,
            page_size: q.page_size,
            page_token: q.page_token,
        }
    }
}

/// One page of a list, each row as `item` answers it.
async fn listed<T>(
    routes: &BrowseRoutes,
    caller: Option<Extension<Caller>>,
    ws: &str,
    request: Result<ListRequest, ApiError>,
    item: fn(Row) -> Result<T, ApiError>,
) -> Result<axum::Json<Page<T>>, HttpError> {
    let caller = signed_in(caller).map_err(HttpError)?;
    let workspace = workspace_of(ws).map_err(HttpError)?;
    let page = routes.list(&caller, workspace, request.map_err(HttpError)?);
    let (rows, next_page_token) = page.await.map_err(unrecorded)?;
    let items = rows
        .into_iter()
        .map(item)
        .collect::<Result<_, _>>()
        .map_err(HttpError)?;
    Ok(axum::Json(Page {
        items,
        next_page_token,
    }))
}

/// The answer of a read that refuses nobody who sees the securable.
pub(super) fn unrecorded(stop: Stop) -> HttpError {
    match stop {
        Stop::Answer(e) => e,
        Stop::Denied { message, .. } => {
            HttpError(ApiError::new(ErrorCode::PermissionDenied, message))
        }
    }
}

/// A body with its row's version as the `ETag`.
fn tagged<T: serde::Serialize>(version: i64, body: T) -> Response {
    let tag = ETag(u64::try_from(version).unwrap_or(0));
    (tag, axum::Json(body)).into_response()
}

/// The entries [`mount_browse`] mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &routes::CATALOGS,
        &routes::CATALOG,
        &routes::SCHEMAS,
        &routes::FOREIGN_TABLES,
        &routes::FOREIGN_TABLE,
        &routes::SCHEMA,
        &routes::OBJECTS,
        &routes::OBJECT,
        &routes::OBJECT_PATCH,
        &routes::LOOKUP,
        &routes::SEARCH,
        &routes::TABLE_COMMITS,
        &routes::TABLE_STATS,
        &routes::TABLE_HEALTH,
        &routes::TABLE_MAINTENANCE,
        &routes::TABLE_MAINTENANCE_PUT,
        &routes::WORKSPACE_MAINTENANCE,
        &routes::WORKSPACE_MAINTENANCE_PUT,
        &routes::TABLE_MUTE,
        &routes::TABLE_UNMUTE,
        &routes::ALERT_EVENTS,
        &routes::CATALOG_CREATE,
        &routes::CATALOG_PATCH,
        &routes::CATALOG_REFRESH,
        &routes::CATALOG_DELETE,
        &routes::SCHEMA_CREATE,
        &routes::SCHEMA_PATCH,
        &routes::SCHEMA_DELETE,
        &routes::VOLUME_CREATE,
        &routes::OBJECT_DELETE,
        &routes::OBJECT_RENAME,
    ]
}

/// Mounts the reads of live securables, the lookup, a table's commits and the writes of live securables on
/// `router`. The router needs the access check and, for the requests' keys, the idempotency
/// middleware.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_browse<S>(
    router: ApiRouter<S>,
    browse: &BrowseRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let router = mount_lists(router, browse)?;
    let router = mount_items(router, browse)?;
    let router = mount_writes(router, browse)?;
    let router = foreign::mount(router, browse)?;
    let router = database::mount(router, browse)?;
    maintenance::mount(router, browse)
}

type Who = Option<Extension<Caller>>;

fn mount_lists<S>(router: ApiRouter<S>, browse: &BrowseRoutes) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (catalogs, schemas, objects, commits, stats, health, events) = (
        browse.clone(),
        browse.clone(),
        browse.clone(),
        browse.clone(),
        browse.clone(),
        browse.clone(),
        browse.clone(),
    );
    router
        .mount(
            &routes::CATALOGS,
            move |caller: Who,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(q): ApiQuery<PageQuery>| async move {
                let request = ListRequest::new(&catalogs, Of::Catalogs, raw.as_deref(), q.into());
                listed(&catalogs, caller, &ws, request, Row::catalog).await
            },
        )?
        .mount(
            &routes::SCHEMAS,
            move |caller: Who,
                  Path((ws, id)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(q): ApiQuery<PageQuery>| async move {
                database::schemas(&schemas, caller, &ws, &id, raw.as_deref(), q).await
            },
        )?
        .mount(
            &routes::OBJECTS,
            move |caller: Who,
                  Path((ws, id)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(q): ApiQuery<ObjectsQuery>| async move {
                let request = id_of(&id)
                    .and_then(|id| ListRequest::new(&objects, Of::Objects(id), raw.as_deref(), q));
                listed(&objects, caller, &ws, request, Row::object).await
            },
        )?
        .mount(
            &routes::TABLE_COMMITS,
            move |caller: Who,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(q): ApiQuery<PageQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                let page = commits
                    .commits(&caller, workspace, id, raw.as_deref(), q)
                    .await;
                commits
                    .answered(page, &caller, workspace, id, &recorder)
                    .await
                    .map(axum::Json)
            },
        )?
        .mount(
            &routes::TABLE_STATS,
            move |caller: Who,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(q): ApiQuery<PageQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                let answer = stats.stats(&caller, workspace, id, raw.as_deref(), q).await;
                stats
                    .answered(answer, &caller, workspace, id, &recorder)
                    .await
                    .map(axum::Json)
            },
        )?
        .mount(
            &routes::TABLE_HEALTH,
            move |caller: Who, recorder: Recorder, Path((ws, id)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                let answer = health.health(&caller, workspace, id).await;
                health
                    .answered(answer, &caller, workspace, id, &recorder)
                    .await
                    .map(axum::Json)
            },
        )?
        .mount(
            &routes::ALERT_EVENTS,
            move |caller: Who,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(q): ApiQuery<events::EventsQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                events
                    .events(&caller, workspace, raw.as_deref(), q)
                    .await
                    .map(axum::Json)
                    .map_err(unrecorded)
            },
        )
}

fn mount_items<S>(router: ApiRouter<S>, browse: &BrowseRoutes) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let (catalog, schema, object, patch, lookup, search) = (
        browse.clone(),
        browse.clone(),
        browse.clone(),
        browse.clone(),
        browse.clone(),
        browse.clone(),
    );
    router
        .mount(
            &routes::CATALOG,
            move |caller: Who, Path((ws, id)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                let row = catalog.one(&caller, workspace, Level::Catalog, id).await;
                let item = row.map_err(unrecorded)?.catalog().map_err(HttpError)?;
                Ok::<_, HttpError>(tagged(item.version, item))
            },
        )?
        .mount(
            &routes::SCHEMA,
            move |caller: Who, Path((ws, id)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                let row = schema.one(&caller, workspace, Level::Schema, id).await;
                let item = row.map_err(unrecorded)?.schema().map_err(HttpError)?;
                Ok::<_, HttpError>(tagged(item.version, item))
            },
        )?
        .mount(
            &routes::OBJECT,
            move |caller: Who, Path((ws, id)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                let item = object.object(&caller, workspace, id).await;
                let item = item.map_err(unrecorded)?;
                Ok::<_, HttpError>(tagged(item.version, item))
            },
        )?
        .mount(
            &routes::OBJECT_PATCH,
            move |caller: Who,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  if_match: IfMatch,
                  ApiJson(body): ApiJson<ObjectPatch>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                let item = patch
                    .patch(&caller, workspace, id, body, &if_match, &recorder)
                    .await;
                let item = patch
                    .answered(item, &caller, workspace, id, &recorder)
                    .await?;
                Ok::<_, HttpError>(tagged(item.version, item))
            },
        )?
        .mount(
            &routes::LOOKUP,
            move |caller: Who, Path(ws): Path<String>, ApiQuery(q): ApiQuery<LookupQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let answer = lookup.lookup(&caller, workspace, &q).await;
                answer.map(axum::Json).map_err(unrecorded)
            },
        )?
        .mount(
            &routes::SEARCH,
            move |caller: Who, Path(ws): Path<String>, ApiQuery(q): ApiQuery<SearchQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let answer = search.search(&caller, workspace, &q).await;
                answer.map(axum::Json).map_err(unrecorded)
            },
        )
}

/// `DELETE`'s query.
#[derive(Debug, Deserialize)]
struct DropQuery {
    #[serde(default)]
    cascade: Option<bool>,
}

fn mount_writes<S>(router: ApiRouter<S>, browse: &BrowseRoutes) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let mut router = router;
    for (entry, level) in [
        (&routes::CATALOG_DELETE, Level::Catalog),
        (&routes::SCHEMA_DELETE, Level::Schema),
        (&routes::OBJECT_DELETE, Level::Object),
    ] {
        let browse = browse.clone();
        router = router.mount(
            entry,
            move |caller: Who,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  ApiQuery(q): ApiQuery<DropQuery>,
                  if_match: IfMatch,
                  IdempotentRequest(reservation): IdempotentRequest| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                apart(async move {
                    let write = writes::Write {
                        caller: &caller,
                        workspace,
                        id,
                        entry,
                        recorder: &recorder,
                        reservation: reservation.as_ref(),
                    };
                    let done = browse.drop(&write, level, q.cascade, &if_match).await;
                    browse
                        .answered(done, &caller, workspace, id, &recorder)
                        .await
                })
                .await
            },
        )?;
    }
    {
        let (entry, browse) = (&routes::SCHEMA_PATCH, browse.clone());
        router = router.mount(
            entry,
            move |caller: Who,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  if_match: IfMatch,
                  ApiJson(body): ApiJson<ObjectPatch>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                apart(async move {
                    let write = writes::Write {
                        caller: &caller,
                        workspace,
                        id,
                        entry,
                        recorder: &recorder,
                        reservation: None,
                    };
                    let row = browse.comment(&write, body, &if_match).await;
                    let row = browse
                        .answered(row, &caller, workspace, id, &recorder)
                        .await?;
                    let version = row.version;
                    Ok(tagged(version, row.schema().map_err(HttpError)?))
                })
                .await
            },
        )?;
    }
    for (entry, mute) in [(&routes::TABLE_MUTE, true), (&routes::TABLE_UNMUTE, false)] {
        let browse = browse.clone();
        router = router.mount(
            entry,
            move |caller: Who,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                apart(async move {
                    let write = writes::Write {
                        caller: &caller,
                        workspace,
                        id,
                        entry,
                        recorder: &recorder,
                        reservation: reservation.as_ref(),
                    };
                    let done = browse.mute(&write, mute).await;
                    browse
                        .answered(done, &caller, workspace, id, &recorder)
                        .await
                })
                .await
            },
        )?;
    }
    let (catalog, create, rename) = (browse.clone(), browse.clone(), browse.clone());
    let volume = browse.clone();
    router
        .mount(
            &routes::CATALOG_CREATE,
            move |caller: Who,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  ApiJson(body): ApiJson<CatalogCreate>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let connection = body.connection.as_deref().and_then(|c| c.parse().ok());
                apart(async move {
                    let write = writes::Write {
                        caller: &caller,
                        workspace,
                        id: workspace,
                        entry: &routes::CATALOG_CREATE,
                        recorder: &recorder,
                        reservation: reservation.as_ref(),
                    };
                    let done = catalog.create_catalog(&write, body).await;
                    // A refusal names the workspace it was refused in, or the connection it was refused on.
                    let on = match (&done, connection) {
                        (Err(Stop::Denied { kind, .. }), Some(id))
                            if *kind == foreign::CONNECTION =>
                        {
                            ConnectionId::as_uuid(&id)
                        }
                        _ => workspace,
                    };
                    catalog
                        .answered(done, &caller, workspace, on, &recorder)
                        .await
                })
                .await
            },
        )?
        .mount(
            &routes::SCHEMA_CREATE,
            move |caller: Who,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  ApiJson(body): ApiJson<SchemaCreate>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                apart(async move {
                    let write = writes::Write {
                        caller: &caller,
                        workspace,
                        id,
                        entry: &routes::SCHEMA_CREATE,
                        recorder: &recorder,
                        reservation: reservation.as_ref(),
                    };
                    let done = create.create_schema(&write, body).await;
                    create
                        .answered(done, &caller, workspace, id, &recorder)
                        .await
                })
                .await
            },
        )?
        .mount(
            &routes::VOLUME_CREATE,
            move |caller: Who,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  ApiJson(body): ApiJson<VolumeCreate>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                apart(async move {
                    let write = writes::Write {
                        caller: &caller,
                        workspace,
                        id,
                        entry: &routes::VOLUME_CREATE,
                        recorder: &recorder,
                        reservation: reservation.as_ref(),
                    };
                    let done = volume.create_volume(&write, body).await;
                    volume
                        .answered(done, &caller, workspace, id, &recorder)
                        .await
                })
                .await
            },
        )?
        .mount(
            &routes::OBJECT_RENAME,
            move |caller: Who,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  if_match: IfMatch,
                  IdempotentRequest(reservation): IdempotentRequest,
                  ApiJson(body): ApiJson<RenameRequest>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                apart(async move {
                    let write = writes::Write {
                        caller: &caller,
                        workspace,
                        id,
                        entry: &routes::OBJECT_RENAME,
                        recorder: &recorder,
                        reservation: reservation.as_ref(),
                    };
                    let done = rename.rename(&write, body, &if_match).await;
                    rename
                        .answered(done, &caller, workspace, id, &recorder)
                        .await
                })
                .await
            },
        )
}

/// Runs a write's body as a task of its own, so a client that goes away does not cut it short.
async fn apart<F>(body: F) -> Result<Response, HttpError>
where
    F: std::future::Future<Output = Result<Response, HttpError>> + Send + 'static,
{
    tokio::spawn(body).await.map_err(|e| {
        HttpError(internal(Cause::new(if e.is_panic() {
            "a catalog write panicked"
        } else {
            "a catalog write was cancelled"
        })))
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dotted_name_is_read_as_it_is_written() {
        for name in [
            &["main"][..],
            &["main", "sales", "t"],
            &["a.b", "x`y", "``", "é"],
        ] {
            let name: Vec<String> = name.iter().map(|p| (*p).to_owned()).collect();
            assert_eq!(parts(&dotted(&name)), Some(name));
        }
        assert_eq!(parts("my-cat.é"), Some(vec!["my-cat".into(), "é".into()]));
        for bad in [
            "", ".", "a.", ".a", "a..b", "`a", "``", "`a`b", "a`b", "a.`",
        ] {
            assert_eq!(parts(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_token_of_another_list_is_refused() {
        let id = Uuid::from_u128(7).to_string();
        let key = |k: Value| after_of(k.as_array().map_or(&[][..], Vec::as_slice));
        let named = key(serde_json::json!(["bytes", "a", id]));
        assert!(named.is_ok_and(|a| a.0 == "a"));
        for bad in [
            serde_json::json!([]),
            serde_json::json!(["bytes"]),
            serde_json::json!(["bytes", 1, id]),
            serde_json::json!(["bytes", "a", "b"]),
            serde_json::json!(["bytes", "a\0", id]),
            serde_json::json!(["bytes", "a", id, id]),
            serde_json::json!(["other", "a", id]),
            serde_json::json!([1, id]),
            serde_json::json!(["a", "b"]),
        ] {
            assert!(key(bad).is_err_and(|e| e == bad_token()));
        }
    }

    #[test]
    fn a_token_of_an_earlier_release_says_to_start_again() {
        let id = Uuid::from_u128(7).to_string();
        let nameless = after_of(&["bytes".into(), Value::Null, id.clone().into()]);
        assert!(nameless.is_err_and(|e| e == page::no_longer_valid()));
        for name in [Value::Null, "a".into(), "bytes".into()] {
            let old = after_of(&[name, id.clone().into()]);
            assert!(old.is_err_and(|e| e == page::no_longer_valid()));
        }
    }
}
