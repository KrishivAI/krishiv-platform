// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of `:undrop` and `:purge` on catalogs, schemas and objects, and of `GET /dropped` (`list`)
//! (the access rules are in [`super::routes`]).
//!
//! **One transaction, its locks in one order.** The caller's rights are read under the workspace's permission lock
//! ([`TrashGate::rights`]), then the trash locks its rows from the top ([`Trash`]). The audit record, the event and
//! the request's idempotency answer commit with the change. A lock waits [`LOCK_WAIT`] at most; that and a deadlock
//! answer `503 unavailable`, after which nothing was changed and the request may be sent again.
//!
//! **What was decided is what is changed.** The row is read for the decision before the trash locks it, so the change
//! is kept only when the row's version says nobody wrote it in between; else the answer is that `503` too.
//!
//! **A failure is recorded.** Once the caller sees the row, the change runs in an [`Attempt`]: a refusal leaves its
//! `denied` record, a `404` none, and any other failure (a name taken, a parent in the trash, that `503`) takes the
//! change back and leaves one `failed` record.
//!
//! The handler's body runs as a task of its own, so a client that goes away does not cut it short.

use std::future::Future;
use std::sync::Arc;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::operation_routes::{no_fields, signed_in, workspace_of};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, Caller, HttpError, MountError, RouteEntry, store_cause,
};
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::records::audit::{Object, PrincipalKind, RecordTable};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::{Clock, SystemClock};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem};
use uuid::Uuid;

use super::refusal::Refusal;
use super::routes;
use super::trash_gate::{Step, TrashGate, TrashRights};
use super::wire::{PurgeAnswer, SecurableKind, UndropAnswer, UndropRequest, dotted};
use crate::trash::{Level, PurgeRefused, Purger, STOP_BYTES, STOP_OBJECTS, Trash, TrashError};
use crate::{Name, NameLevel};

mod list;

/// The longest wait for one lock.
pub const LOCK_WAIT: &str = "2s";

/// The class of a purge above the safety stop.
pub const PURGE_TOO_LARGE: &str = "KRISHIV_PURGE_TOO_LARGE";

/// The state of the trash's routes.
#[derive(Clone)]
pub struct TrashRoutes {
    store: Store,
    trash: Trash,
    gate: Arc<dyn TrashGate>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for TrashRoutes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrashRoutes").finish_non_exhaustive()
    }
}

/// The row in the trash a request names, with the securables it lies in.
struct Dropped {
    /// The path from the catalog down to the row itself.
    path: Vec<Step>,
    /// The bare names along `path`.
    names: Vec<String>,
    deleted_by: Option<Uuid>,
    version: i64,
}

impl Dropped {
    /// The row `id` of kind `word` under `catalog` and, for a row below it, `schema`, each its id, owner and name;
    /// `object` is the row's own owner and name when it is neither of them.
    fn new(
        word: &str,
        (catalog, owner, name): (Uuid, Uuid, String),
        schema: Option<((Uuid, Uuid), String)>,
        object: Option<(Uuid, String)>,
        id: Uuid,
        deleted_by: Option<Uuid>,
        version: i64,
    ) -> Result<Self, ApiError> {
        let kind = SecurableKind::from_word(word)
            .ok_or_else(|| internal(Cause::new("a row in the trash has an unknown kind")))?;
        let mut path = vec![Step {
            kind: SecurableKind::Catalog,
            id: catalog,
            owner,
        }];
        let mut names = vec![name];
        if let Some(((id, owner), name)) = schema {
            path.push(Step {
                kind: SecurableKind::Schema,
                id,
                owner,
            });
            names.push(name);
        }
        if let Some((owner, name)) = object {
            path.push(Step { kind, id, owner });
            names.push(name);
        }
        Ok(Self {
            path,
            names,
            deleted_by,
            version,
        })
    }

    fn kind(&self) -> Option<SecurableKind> {
        self.path.last().map(|s| s.kind)
    }

    /// The securable the row lies in, `None` for a catalog.
    fn parent(&self) -> Option<&Step> {
        self.path.iter().rev().nth(1)
    }

    /// `GET /dropped` shows the row to this caller: its owner, a workspace admin, or the one who dropped it and
    /// still may. An agent manages nothing, what it owns included (rule 8), so its
    /// ownership shows it nothing here: it could purge for good what it may not even drop.
    fn shown_to(&self, caller: &Caller, rights: &dyn TrashRights) -> bool {
        rights.admin()
            || (rights.party().1 != PrincipalKind::Agent
                && self
                    .path
                    .last()
                    .is_some_and(|s| s.owner == caller.principal_id))
            || (self.deleted_by == Some(caller.principal_id) && rights.may_drop(&self.path, false))
    }
}

/// Why a change stopped: an answer, or a refusal of a caller who sees the row, which is recorded.
enum Stop {
    Answer(ApiError),
    Denied {
        error: ApiError,
        privilege: &'static str,
        party: (String, PrincipalKind),
        kind: SecurableKind,
    },
}

impl From<ApiError> for Stop {
    fn from(e: ApiError) -> Self {
        Self::Answer(e)
    }
}

impl From<StoreError> for Stop {
    fn from(e: StoreError) -> Self {
        Self::Answer(failure(&e))
    }
}

impl From<sqlx::Error> for Stop {
    fn from(e: sqlx::Error) -> Self {
        StoreError::from(e).into()
    }
}

/// What a request changes.
enum Change {
    Undrop(Option<Name>),
    Purge,
}

/// One request, read.
struct Request {
    caller: Caller,
    recorder: Recorder,
    workspace: Uuid,
    level: Level,
    id: Uuid,
    entry: &'static RouteEntry,
    change: Change,
}

impl TrashRoutes {
    /// The routes over `trash`, with the caller's rights from `gate`.
    #[must_use]
    pub fn new(store: Store, trash: Trash, gate: Arc<dyn TrashGate>) -> Self {
        Self {
            store,
            trash,
            gate,
            clock: Arc::new(SystemClock),
        }
    }

    /// The same routes on `clock`.
    #[must_use]
    pub fn with_clock(self, clock: Arc<dyn Clock>) -> Self {
        Self { clock, ..self }
    }

    async fn answer(
        &self,
        request: &Request,
        reservation: Option<&Reservation>,
    ) -> Result<Response, ApiError> {
        match self.change(request, reservation).await {
            Ok(response) => Ok(response),
            Err(Stop::Answer(e)) => Err(e),
            Err(Stop::Denied {
                error,
                privilege,
                party,
                kind,
            }) => {
                self.denied(request, privilege, &party, kind)
                    .await
                    .map_err(|e| failure(&e))?;
                Err(error)
            }
        }
    }

    async fn change(
        &self,
        request: &Request,
        reservation: Option<&Reservation>,
    ) -> Result<Response, Stop> {
        let now = self.clock.now();
        let mut tx = self
            .store
            .workspace(request.caller.org_id, request.workspace)
            .await?;
        sqlx::query("SELECT set_config('lock_timeout', $1, true)")
            .bind(LOCK_WAIT)
            .execute(&mut *tx)
            .await?;
        let rights = self
            .gate
            .rights(&mut tx, &request.caller, request.workspace)
            .await?
            .ok_or_else(ApiError::not_found)?;
        let row = dropped(&mut tx, request.level, request.id, now)
            .await?
            .filter(|row| row.shown_to(&request.caller, rights.as_ref()))
            .ok_or_else(ApiError::not_found)?;
        let kind = row.kind().ok_or_else(ApiError::not_found)?;
        // Seen: from here a failure takes the change back and leaves a `failed` record; a refusal leaves its own.
        let (id, name) = (request.id.to_string(), dotted(&row.names));
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: kind.word(),
                id: Some(&id),
                name: Some(&name),
            },
            changes: &[],
            details: &[],
            compute_id: None,
        };
        let mut attempt = Attempt::begin(tx).await.map_err(|e| e.0)?;
        let made = self
            .changed(
                attempt.tx(),
                request,
                reservation,
                rights.as_ref(),
                &row,
                kind,
                now,
            )
            .await;
        let (recorder, entry) = (&request.recorder, request.entry);
        match made {
            Ok(answer) => {
                attempt
                    .end(recorder, entry, &on, Ok(()))
                    .await
                    .map_err(|e| e.0)?;
                Ok(answer.into_response())
            }
            Err(Stop::Answer(e)) => Err(attempt
                .failed(recorder, entry, &on, HttpError(e))
                .await
                .0
                .into()),
            // Dropped, the attempt rolls back; the refusal is recorded on its own.
            Err(denied @ Stop::Denied { .. }) => Err(denied),
        }
    }

    /// The change of `row`, in `tx`: the request's answer, stored under its reservation, and its record and event.
    #[expect(
        clippy::too_many_arguments,
        reason = "the request's parts, each read once"
    )]
    async fn changed(
        &self,
        tx: &mut TenantTx,
        request: &Request,
        reservation: Option<&Reservation>,
        rights: &dyn TrashRights,
        row: &Dropped,
        kind: SecurableKind,
        now: Timestamp,
    ) -> Result<StoredAnswer, Stop> {
        let (status, body) = match &request.change {
            Change::Undrop(name) => {
                let answer = self
                    .undrop(tx, request, rights, row, kind, name.as_ref(), now)
                    .await?;
                (StatusCode::OK, serde_json::to_value(answer))
            }
            Change::Purge => {
                let answer = purge(tx, request, rights, kind, now).await?;
                (StatusCode::ACCEPTED, serde_json::to_value(answer))
            }
        };
        let body =
            body.map_err(|_| internal(Cause::new("an answer of the trash does not serialise")))?;
        // Under the row's lock since the change: one above the version decided on, or somebody wrote it in between.
        let version = version(tx, request.level, request.id).await?;
        if version != row.version + 1 {
            return Err(busy().into());
        }
        record(tx, request, kind, row, &body).await?;
        event(tx, request, row, version, &body).await?;
        let answer = StoredAnswer::new(status, body);
        idempotency::store_answer(tx, reservation, &answer).await?;
        Ok(answer)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the request's parts, each read once"
    )]
    async fn undrop(
        &self,
        tx: &mut TenantTx,
        request: &Request,
        rights: &dyn TrashRights,
        row: &Dropped,
        kind: SecurableKind,
        name: Option<&Name>,
        now: Timestamp,
    ) -> Result<UndropAnswer, Stop> {
        let parent = row.path.split_last().map_or(&[][..], |(_, above)| above);
        if !rights.admin() && !rights.may_create(parent, kind) {
            return Err(denied(
                rights,
                kind,
                "CREATE",
                "You may not create this kind of object where it was dropped.",
                "Ask someone who manages its parent for the right to create there, or a workspace admin to undrop it.",
            ));
        }
        let done = match request.level {
            Level::Catalog => {
                self.trash
                    .undrop_catalog(&mut *tx, request.id, name, now)
                    .await
            }
            Level::Schema => {
                self.trash
                    .undrop_schema(&mut *tx, request.id, name, now)
                    .await
            }
            Level::Object => {
                self.trash
                    .undrop_object(&mut *tx, request.id, name, now)
                    .await
            }
        }
        .map_err(|e| undrop_refused(&e))?;
        let mut names = row.names.clone();
        if let (Some(last), Some(name)) = (names.last_mut(), name) {
            last.clone_from(&name.name);
        }
        Ok(UndropAnswer {
            id: request.id.to_string(),
            kind,
            full_name: dotted(&names),
            restored_children: done.restored,
            expired_children: done.expired,
            grants: self
                .gate
                .direct_grants(&mut *tx, &request.caller, request.workspace, &[request.id])
                .await?
                .remove(&request.id)
                .unwrap_or(0),
            version: done.version,
        })
    }

    /// The record of a refusal.
    async fn denied(
        &self,
        request: &Request,
        privilege: &'static str,
        party: &(String, PrincipalKind),
        kind: SecurableKind,
    ) -> Result<(), StoreError> {
        Refusal {
            org: request.caller.org_id,
            workspace: request.workspace,
            action: action(request.entry),
            privilege: Some(privilege),
            policies: &[],
            party,
            kind: kind.word(),
            id: &request.id.to_string(),
            recorder: &request.recorder,
        }
        .record(&self.store, self.clock.now())
        .await
    }
}

async fn purge(
    tx: &mut TenantTx,
    request: &Request,
    rights: &dyn TrashRights,
    kind: SecurableKind,
    now: Timestamp,
) -> Result<PurgeAnswer, Stop> {
    let by = Purger {
        principal: request.caller.principal_id,
        admin: rights.admin(),
    };
    match Trash::request_purge(&mut *tx, request.level, request.id, by, now).await {
        Ok(gone) => Ok(PurgeAnswer {
            id: request.id.to_string(),
            kind,
            purged_rows: gone.rows,
            purged_bytes: gone.bytes,
        }),
        Err(PurgeRefused::NotFound) => Err(ApiError::not_found().into()),
        Err(PurgeRefused::Files) => Err(denied(
            rights,
            kind,
            "MANAGE",
            "Only a workspace admin purges tables, volumes and other objects with files.",
            "Ask a workspace admin, or leave it: it is purged when its period ends.",
        )),
        Err(PurgeRefused::OthersRows) => Err(denied(
            rights,
            kind,
            "MANAGE",
            "Only a workspace admin purges what another principal owns.",
            "Ask a workspace admin, or purge only the objects you own.",
        )),
        Err(PurgeRefused::TooLarge { objects, bytes }) => {
            let facts = [
                ("objects", objects),
                ("bytes", bytes),
                ("limit_objects", STOP_OBJECTS),
                ("limit_bytes", STOP_BYTES),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.into()))
            .collect();
            Err(ApiError::new(
                ErrorCode::Conflict,
                "With the purges still running, this one is above the workspace's purge limit. Nothing was purged.",
            )
            .with_class(PURGE_TOO_LARGE, None)
            .with_hint("Wait for the running purges to end, or purge fewer objects at a time.")
            .with_facts(facts)
            .into())
        }
        Err(PurgeRefused::Store(e)) => Err(e.into()),
    }
}

fn undrop_refused(refused: &TrashError) -> ApiError {
    match refused {
        TrashError::NotFound | TrashError::NotEmpty(_) => ApiError::not_found(),
        TrashError::Conflict(_) => {
            ApiError::new(ErrorCode::Conflict, "A live securable has this name.")
                .with_hint("Send `as_name` with a free name, or rename the live one.")
        }
        TrashError::ParentInTrash(parent) => ApiError::new(
            ErrorCode::NotReady,
            format!("Its {parent} is in the trash too."),
        )
        .with_hint(format!("Undrop the {parent} first.")),
        TrashError::OverLimit { .. } => ApiError::new(
            ErrorCode::QuotaExceeded,
            format!("Not undropped: {refused}."),
        )
        .with_hint("Drop what is not needed there, then undrop again."),
        TrashError::OverQuota(_) => ApiError::new(
            ErrorCode::QuotaExceeded,
            format!("Not undropped: {refused}."),
        )
        .with_hint("Delete files in your personal schemas, or ask an admin for a higher limit."),
        TrashError::Store(e) => failure(e),
    }
}

fn denied(
    rights: &dyn TrashRights,
    kind: SecurableKind,
    privilege: &'static str,
    message: &str,
    hint: &str,
) -> Stop {
    let (id, principal) = rights.party();
    Stop::Denied {
        error: ApiError::new(ErrorCode::PermissionDenied, message).with_hint(hint),
        privilege,
        party: (id.to_owned(), principal),
        kind,
    }
}

/// The row `id` of `level` in the trash and before its `purge_after`, with the rows above it, live or dropped.
async fn dropped(
    tx: &mut TenantTx,
    level: Level,
    id: Uuid,
    now: Timestamp,
) -> Result<Option<Dropped>, Stop> {
    /// Catalog, schema and object: id, owner and name; then the row's kind, `deleted_by` and `version`.
    type Row = (
        Uuid,
        Uuid,
        String,
        Option<Uuid>,
        Option<Uuid>,
        Option<String>,
        Option<Uuid>,
        Option<String>,
        String,
        Option<Uuid>,
        i64,
    );
    let sql = match level {
        Level::Catalog => {
            "SELECT c.id, c.owner_id, c.name, NULL::uuid, NULL::uuid, NULL::text, NULL::uuid, NULL::text, \
                    'catalog', c.deleted_by, c.version \
             FROM catalogs c WHERE c.id = $1 AND c.deleted_at IS NOT NULL \
               AND c.purge_after > timestamptz 'epoch' + $2::bigint * interval '1 microsecond'"
        }
        Level::Schema => {
            "SELECT c.id, c.owner_id, c.name, s.id, s.owner_id, s.name, NULL::uuid, NULL::text, \
                    'schema', s.deleted_by, s.version \
             FROM schemas s JOIN catalogs c ON c.id = s.catalog_id WHERE s.id = $1 AND s.deleted_at IS NOT NULL \
               AND s.purge_after > timestamptz 'epoch' + $2::bigint * interval '1 microsecond'"
        }
        Level::Object => {
            "SELECT c.id, c.owner_id, c.name, s.id, s.owner_id, s.name, o.owner_id, o.name, \
                    o.kind, o.deleted_by, o.version \
             FROM objects o JOIN schemas s ON s.id = o.schema_id JOIN catalogs c ON c.id = s.catalog_id \
             WHERE o.id = $1 AND o.deleted_at IS NOT NULL \
               AND o.purge_after > timestamptz 'epoch' + $2::bigint * interval '1 microsecond'"
        }
    };
    let row: Option<Row> = sqlx::query_as(sql)
        .bind(id)
        .bind(now.as_microsecond())
        .fetch_optional(&mut **tx)
        .await?;
    let Some((catalog, owner, name, schema, s_owner, s_name, o_owner, o_name, kind, by, version)) =
        row
    else {
        return Ok(None);
    };
    Dropped::new(
        &kind,
        (catalog, owner, name),
        schema.zip(s_owner).zip(s_name),
        o_owner.zip(o_name),
        id,
        by,
        version,
    )
    .map(Some)
    .map_err(Stop::from)
}

async fn version(tx: &mut TenantTx, level: Level, id: Uuid) -> Result<i64, Stop> {
    Ok(sqlx::query_scalar(match level {
        Level::Catalog => "SELECT version FROM catalogs WHERE id = $1",
        Level::Schema => "SELECT version FROM schemas WHERE id = $1",
        Level::Object => "SELECT version FROM objects WHERE id = $1",
    })
    .bind(id)
    .fetch_one(&mut **tx)
    .await?)
}

/// The change's audit record: the securable by its name at the drop, with the answer's counts.
async fn record(
    tx: &mut TenantTx,
    request: &Request,
    kind: SecurableKind,
    row: &Dropped,
    answer: &serde_json::Value,
) -> Result<(), Stop> {
    let (id, name) = (request.id.to_string(), dotted(&row.names));
    let counts: Vec<(&str, String)> = [
        "restored_children",
        "expired_children",
        "grants",
        "purged_rows",
        "purged_bytes",
    ]
    .into_iter()
    .filter_map(|k| answer[k].as_i64().map(|v| (k, v.to_string())))
    .chain(
        answer["full_name"]
            .as_str()
            .filter(|now| *now != name)
            .map(|now| ("new_name", now.to_owned())),
    )
    .collect();
    let details: Vec<(&str, &str)> = counts.iter().map(|(k, v)| (*k, v.as_str())).collect();
    request
        .recorder
        .record(
            tx,
            request.entry,
            &Changed {
                table: RecordTable::Workspace,
                object: Object {
                    kind: kind.word(),
                    id: Some(&id),
                    name: Some(&name),
                },
                changes: &[],
                details: &details,
                compute_id: None,
            },
        )
        .await
        .map_err(|e| e.0)?;
    Ok(())
}

/// The change's event, `object.undropped` or `object.purged` for a root of any kind: one for the
/// securable the request names, with its name and the counts of what came or went with it.
async fn event(
    tx: &mut TenantTx,
    request: &Request,
    row: &Dropped,
    version: i64,
    answer: &serde_json::Value,
) -> Result<(), Stop> {
    let what = match request.change {
        Change::Undrop(_) => "object.undropped",
        Change::Purge => "object.purged",
    };
    // The answer's fields; a purge's holds no name.
    let mut data = answer.clone();
    if data.get("full_name").is_none() {
        data["full_name"] = dotted(&row.names).into();
    }
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: what.to_owned(),
            workspace_id: Some(request.workspace),
            subject_type: "object".to_owned(),
            subject_id: request.id,
            seq: version,
            actor: serde_json::json!({ "principal_id": request.caller.principal_id.to_string() })
                .to_string(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await?;
    Ok(())
}

fn action(entry: &'static RouteEntry) -> &'static str {
    match entry.audit {
        Audit::Action(action) | Audit::AuditedRead(action) => action,
        Audit::ReadNotRecorded => "",
    }
}

pub(super) fn busy() -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "Another change of the same objects is running. Nothing was changed.",
    )
    .with_hint("Send the request again.")
}

/// A lock waited for too long, a deadlock: [`busy`]; anything else is the server's failure.
pub(super) fn failure(error: &StoreError) -> ApiError {
    if let StoreError::Database(sqlx::Error::Database(db)) = error
        && matches!(db.code().as_deref(), Some("55P03" | "40P01"))
    {
        return busy().with_cause(store_cause(error));
    }
    internal(store_cause(error))
}

pub(super) fn internal(cause: Cause) -> ApiError {
    ApiError::new(
        ErrorCode::Internal,
        "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
    )
    .with_cause(cause)
}

/// The body's `as_name`, by a rename's rules.
fn new_name(level: Level, body: &UndropRequest) -> Result<Option<Name>, ApiError> {
    let level = match level {
        Level::Catalog => NameLevel::Catalog,
        Level::Schema => NameLevel::Schema,
        Level::Object => NameLevel::Object,
    };
    body.as_name
        .as_deref()
        .map(|name| Name::new(level, name))
        .transpose()
        .map_err(|e| {
            ApiError::invalid_fields(
                "The new name is not one a rename would take.",
                vec![FieldProblem {
                    field: "as_name".to_owned(),
                    problem: e.to_string(),
                }],
            )
        })
}

/// An id in a path; anything else names no securable.
pub(super) fn id_of(id: &str) -> Result<Uuid, ApiError> {
    Uuid::try_parse(id).map_err(|_| ApiError::not_found())
}

/// Runs a handler's body as a task of its own (module doc).
pub(super) async fn apart<F>(body: F) -> Result<Response, HttpError>
where
    F: Future<Output = Result<Response, ApiError>> + Send + 'static,
{
    tokio::spawn(body)
        .await
        .map_err(|e| {
            HttpError(internal(if e.is_panic() {
                Cause::new("a catalog handler panicked")
            } else {
                Cause::new("a catalog handler was cancelled")
            }))
        })?
        .map_err(HttpError)
}

/// The entries [`mount_trash`] mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    std::iter::once(&routes::DROPPED)
        .chain(UNDROPS.iter().chain(&PURGES).map(|(entry, _)| *entry))
        .collect()
}

static UNDROPS: [(&RouteEntry, Level); 3] = [
    (&routes::CATALOG_UNDROP, Level::Catalog),
    (&routes::SCHEMA_UNDROP, Level::Schema),
    (&routes::OBJECT_UNDROP, Level::Object),
];
static PURGES: [(&RouteEntry, Level); 3] = [
    (&routes::CATALOG_PURGE, Level::Catalog),
    (&routes::SCHEMA_PURGE, Level::Schema),
    (&routes::OBJECT_PURGE, Level::Object),
];

/// Mounts `GET /dropped` and the `:undrop` and `:purge` routes on `router`, answered from `trash`. The router needs the access check
/// and, for the requests' keys, the idempotency middleware.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_trash<S>(router: ApiRouter<S>, trash: &TrashRoutes) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let mut router = list::mount(router, trash)?;
    for (entry, level) in UNDROPS {
        let trash = trash.clone();
        router = router.mount(
            entry,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  ApiJson(body): ApiJson<UndropRequest>| async move {
                let request = Request {
                    caller: signed_in(caller).map_err(HttpError)?,
                    recorder,
                    workspace: workspace_of(&ws).map_err(HttpError)?,
                    level,
                    id: id_of(&id).map_err(HttpError)?,
                    entry,
                    change: Change::Undrop(new_name(level, &body).map_err(HttpError)?),
                };
                apart(async move { trash.answer(&request, reservation.as_ref()).await }).await
            },
        )?;
    }
    for (entry, level) in PURGES {
        let trash = trash.clone();
        router = router.mount(
            entry,
            move |caller: Option<Extension<Caller>>,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  IdempotentRequest(reservation): IdempotentRequest,
                  body: Bytes| async move {
                no_fields(&body).map_err(HttpError)?;
                let request = Request {
                    caller: signed_in(caller).map_err(HttpError)?,
                    recorder,
                    workspace: workspace_of(&ws).map_err(HttpError)?,
                    level,
                    id: id_of(&id).map_err(HttpError)?,
                    entry,
                    change: Change::Purge,
                };
                apart(async move { trash.answer(&request, reservation.as_ref()).await }).await
            },
        )?;
    }
    Ok(router)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_says_what_to_do_and_keeps_its_cause() {
        let error = internal(Cause::new("a cause"));
        assert_eq!(error.code(), ErrorCode::Internal);
        assert_eq!(
            error.message(),
            "This did not finish. Try again. If it keeps happening, send the support id to your admin."
        );
        assert_eq!(error.cause().map(Cause::as_str), Some("a cause"));
    }
}
