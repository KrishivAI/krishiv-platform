// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes of the connections.
//!
//! A connection's password goes where its host says. So whoever sends it to another host must be allowed to read it:
//! a change of the host, the port, the TLS mode or the replica needs `READ` on every stored secret, or a new secret
//! that the caller may read, on top of `MANAGE` on the connection.

use std::collections::BTreeMap;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::idempotency::{self, IdempotentRequest, Reservation, StoredAnswer};
use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::operation_routes::{no_fields, signed_in, workspace_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Audit, Caller, Credential, ETag, HttpError, IfMatch, Method,
    MountError, RouteEntry, VersionField, page,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{Change, Object, RecordTable};
use krishiv_platform_types::{
    ApiError, ConnectionId, ErrorCode, Page, PageToken, PlatformId, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

use super::check::{self, Checked, Manifest, Options, SecretNames};
use super::connectors::{GET_CONNECTOR_MANIFEST, LIST_CONNECTORS};
use super::store::{self, ConnectionRow, READ_DEFAULT_INDEX};
use super::{
    Connections, Need, ROUND, ROUNDS, Right, RightsView, db_failed, field, internal, store_failed,
};
use crate::api::securable::securables;
use crate::api::wire::SecurableKind;
use crate::context::paging::Paging;
use crate::context::reads::{parts, quoted};
use crate::context::store::{Author, Tenant};
use crate::iceberg::store::is_unique_violation;
use crate::names::Name;

/// The class of the refusal to delete a connection that a foreign catalog reads through.
pub const FOREIGN_CATALOG_IN_USE: &str = "KRISHIV_FOREIGN_CATALOG_IN_USE";

/// The options of a connection of kind `postgres`. An option that is not given has its default.
///
/// This is the shape that the API's document shows. A request's options are read as a map and checked against the
/// kind's manifest, which can tell an absent option from `null`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionOptions {
    /// The name or the IP address of the server, with no scheme, user or port. Required for a new connection.
    pub host: Option<String>,
    /// The port: 5432 unless it is given.
    #[schema(minimum = 1, maximum = 65535)]
    pub port: Option<u16>,
    /// The database. Required for a new connection.
    pub database: Option<String>,
    /// The user to sign in as. Required for a new connection. An answer shows it to a caller with `MANAGE` only, as
    /// it does with every option below.
    pub user: Option<String>,
    /// The role that follows changes, for a change stream. It is never the `user` above, as it may drop any replication
    /// slot of the server. None unless it is given.
    pub replication_user: Option<String>,
    /// How the server's certificate is checked: `verify-full` (the default) or `verify-ca`.
    pub tls: Option<String>,
    /// The sessions that the workspace opens at once at most: 1 to 64, and 4 unless it is given.
    #[serde(rename = "read.max_sessions")]
    #[schema(minimum = 1, maximum = 64)]
    pub read_max_sessions: Option<u32>,
    /// The seconds after which the server ends a statement: 300 unless it is given.
    #[serde(rename = "read.statement_timeout_seconds")]
    #[schema(minimum = 1, maximum = 86400)]
    pub read_statement_timeout_seconds: Option<u32>,
    /// Always true: a connection reads and does not write.
    #[serde(rename = "read.read_only")]
    pub read_read_only: Option<bool>,
    /// A replica to read from in place of the host. None unless it is given.
    #[serde(rename = "read.replica_host")]
    pub read_replica_host: Option<String>,
    /// The most rows that a scan may be estimated to read: 10,000,000 unless it is given.
    #[serde(rename = "read.max_estimated_rows")]
    #[schema(minimum = 1)]
    pub read_max_estimated_rows: Option<i64>,
    /// The rows from which a table is read in parts at once: 1,000,000 unless it is given.
    #[serde(rename = "read.parallel_min_rows")]
    #[schema(minimum = 1)]
    pub read_parallel_min_rows: Option<i64>,
    /// Whether a table is read in parts from the primary too, and not from a replica alone. False unless it is given.
    #[serde(rename = "read.parallel_on_primary")]
    pub read_parallel_on_primary: Option<bool>,
    /// Who is told to import a table in place of reading it whole: `managers` (the default) or `everyone`.
    #[serde(rename = "read.large_scan_hint")]
    pub read_large_scan_hint: Option<String>,
}

/// A new connection.
#[derive(Debug, Clone, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateConnection {
    /// Its name, unique in the workspace.
    pub name: String,
    /// What it connects to: `postgres`.
    pub kind: String,
    /// Where it connects and how it reads.
    #[schema(value_type = ConnectionOptions)]
    pub options: Value,
    /// The secret of each slot of the kind, by the slot's name: the full name of a secret (`catalog.schema.secret`),
    /// never its value. The kind's manifest names the slots. The caller needs `READ` on each secret.
    #[schema(value_type = BTreeMap<String, String>)]
    pub secret_refs: Value,
}

/// Changes to a connection. What is not given stays.
#[derive(Debug, Clone, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateConnection {
    /// The new name.
    #[serde(default)]
    pub name: Option<String>,
    /// The options to change. `null` puts an option back to its default.
    #[serde(default)]
    #[schema(value_type = Option<ConnectionOptions>)]
    pub options: Option<Value>,
    /// The slots to change: the full name of another secret, on which the caller needs `READ`, or `null` to empty a
    /// slot that the kind does not require. A slot that is not named keeps its secret.
    #[serde(default)]
    #[schema(value_type = Option<BTreeMap<String, Option<String>>>)]
    pub secret_refs: Option<Value>,
}

/// A connection.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Connection {
    /// Its id.
    pub id: ConnectionId,
    /// Its name.
    pub name: String,
    /// What it connects to.
    pub kind: String,
    /// Its options, defaults included. A caller without `MANAGE` sees the host, the port and the database.
    #[schema(value_type = ConnectionOptions)]
    pub options: Options,
    /// The full name of the secret in each slot that has one. A name is null when the caller does not see the secret
    /// and when the secret is gone. A caller without `MANAGE` on the connection gets an empty object.
    pub secret_refs: BTreeMap<String, Option<String>>,
    /// The id of the principal who owns it.
    pub owner: String,
    /// When it was made.
    #[schema(value_type = String, format = DateTime)]
    pub created_at: String,
    /// Its version, for `If-Match`.
    pub version: u64,
}

const LIST_PATH: &str = "/api/v1/w/{ws}/connections";
const ONE_PATH: &str = "/api/v1/w/{ws}/connections/{con}";

pub(crate) const WS_USER: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};
pub(crate) const USER: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "connection",
};
pub(crate) const MANAGER: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "connection",
};

/// Lists the connections.
pub static LIST_CONNECTIONS: RouteEntry =
    RouteEntry::new(Method::Get, LIST_PATH, WS_USER, Audit::ReadNotRecorded)
        .phase(2)
        .lists(&["name", "id"])
        .doc(Doc {
            operation_id: "list_connections",
            summary: "Lists the connections that the caller may use. A page can hold fewer connections than asked \
                      for, or none, and still name a next page.",
            request: None,
            answers: &[Answer::json(200, "The connections.", page_of::<Connection>)],
        });

/// Makes a connection.
pub static CREATE_CONNECTION: RouteEntry = RouteEntry::new(
    Method::Post,
    LIST_PATH,
    WS_USER,
    Audit::Action("connection.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_connection",
    summary: "Makes a connection to a database outside the platform. Needs `CREATE CONNECTION` on the workspace and \
              `READ` on every secret that it names. Nothing connects to the database yet.",
    request: Some(schema::<CreateConnection>),
    answers: &[Answer::json(201, "The connection.", schema::<Connection>)],
});

/// Shows a connection.
pub static GET_CONNECTION: RouteEntry =
    RouteEntry::new(Method::Get, ONE_PATH, USER, Audit::ReadNotRecorded)
        .phase(2)
        .doc(Doc {
            operation_id: "get_connection",
            summary: "Shows a connection.",
            request: None,
            answers: &[Answer::json(200, "The connection.", schema::<Connection>)],
        });

/// Changes a connection.
pub static UPDATE_CONNECTION: RouteEntry = RouteEntry::new(
    Method::Patch,
    ONE_PATH,
    MANAGER,
    Audit::Action("connection.update"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "update_connection",
    summary: "Changes a connection. A change of the host, the port, the TLS mode or the replica also needs `READ` \
              on every stored secret that the request does not replace, because the passwords are sent there. A \
              secret that the request names needs `READ` too.",
    request: Some(schema::<UpdateConnection>),
    answers: &[Answer::json(200, "The connection.", schema::<Connection>)],
});

/// Deletes a connection.
pub static DELETE_CONNECTION: RouteEntry = RouteEntry::new(
    Method::Delete,
    ONE_PATH,
    MANAGER,
    Audit::Action("connection.delete"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "delete_connection",
    summary: "Deletes a connection and the grants on it, for good. Refused while a foreign catalog reads through it; \
              `details` names the ones that the caller may see. The secrets stay.",
    request: None,
    answers: &[Answer::empty(204, "It is deleted.")],
});

/// The routes.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    let mut entries: Vec<&'static RouteEntry> = vec![
        &LIST_CONNECTIONS,
        &CREATE_CONNECTION,
        &GET_CONNECTION,
        &UPDATE_CONNECTION,
        &DELETE_CONNECTION,
        &LIST_CONNECTORS,
        &GET_CONNECTOR_MANIFEST,
    ];
    // The slots of a connection are served with the connections.
    entries.extend(crate::slots::routes::entries());
    entries.extend(crate::slots::drop_routes::entries());
    entries.push(&crate::slots::script::CDC_SCRIPT);
    entries.push(&crate::slots::setup_check::CDC_CHECK);
    entries.push(&super::test_route::TEST_CONNECTION);
    entries
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListQuery {
    pub(crate) page_size: Option<u32>,
    pub(crate) page_token: Option<PageToken>,
}

pub(crate) fn connection_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<ConnectionId>()
        .map(|id| id.as_uuid())
        .map_err(|_| ApiError::not_found())
}

pub(super) fn version_of(row: &ConnectionRow) -> Result<u64, ApiError> {
    u64::try_from(row.version).map_err(|_| internal("a stored version is negative".into()))
}

pub(super) fn manifest_of(row: &ConnectionRow) -> Result<&'static Manifest, ApiError> {
    Manifest::of(&row.kind)
        .ok_or_else(|| internal("a stored connection has a kind that is not known".into()))
}

/// What a write that failed means. The two unique keys of the table have an answer each.
fn write_failed(error: sqlx::Error) -> ApiError {
    if !is_unique_violation(&error) {
        return db_failed(error);
    }
    let constraint = error.as_database_error().and_then(|d| d.constraint());
    let text = if constraint == Some(READ_DEFAULT_INDEX) {
        "Another connection to the same database was written at the same time. Send the request again."
    } else {
        "The workspace has a connection with this name."
    };
    ApiError::new(ErrorCode::Conflict, text)
}

/// Lets the caller go on, or answers what they may know.
pub(crate) fn allowed(right: Right) -> Result<(), ApiError> {
    match right {
        Right::Allowed => Ok(()),
        Right::Denied => Err(ApiError::new(
            ErrorCode::PermissionDenied,
            "This needs MANAGE on the connection.",
        )),
        Right::Hidden => Err(ApiError::hidden()),
    }
}

/// The live secrets of these ids: the caller's right to `READ` each, and its full name.
pub(super) async fn secrets(
    tx: &mut TenantTx,
    tenant: Tenant,
    view: &dyn RightsView,
    ids: &[Uuid],
) -> Result<BTreeMap<Uuid, (Right, String)>, ApiError> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let found = securables(tx, SecurableKind::Secret, ids, jiff::Timestamp::now())
        .await
        .map_err(store_failed)?;
    let names = store::secret_names(tx, tenant, ids)
        .await
        .map_err(db_failed)?;
    Ok(found
        .into_iter()
        .filter(|(_, secret)| secret.in_trash.is_none())
        .filter_map(|(id, secret)| {
            let [catalog, schema, name] = names.get(&id)?;
            let full = format!("{}.{}.{}", quoted(catalog), quoted(schema), quoted(name));
            Some((id, (view.secret(&secret.path), full)))
        })
        .collect())
}

/// Whether the caller may read every one of these secrets. One that is gone or in the trash is none they may read.
pub(super) async fn reads_all(
    tx: &mut TenantTx,
    tenant: Tenant,
    view: &dyn RightsView,
    ids: &[Uuid],
) -> Result<bool, ApiError> {
    let known = secrets(tx, tenant, view, ids).await?;
    Ok(ids
        .iter()
        .all(|id| matches!(known.get(id), Some((Right::Allowed, _)))))
}

/// The secret that a request names, when the caller may read it.
async fn named_secret(
    tx: &mut TenantTx,
    tenant: Tenant,
    view: &dyn RightsView,
    slot: &str,
    text: &str,
) -> Result<Uuid, ApiError> {
    // One answer for a name that is no name, a secret that is not there and one that the caller does not see. It
    // does not quote the text, which can be a password in the wrong field.
    let unknown = || {
        field(
            &format!("secret_refs.{slot}"),
            "It must be the full name (`catalog.schema.secret`) of a generic secret that you may read, not its value.",
        )
    };
    let names = parts(text).ok_or_else(unknown)?;
    let keys = names.each_ref().map(|name| Name::lookup(name));
    let [Some(catalog), Some(schema), Some(secret)] = &keys else {
        return Err(unknown());
    };
    let id = store::secret_named(tx, tenant, [&catalog.key, &schema.key, &secret.key])
        .await
        .map_err(db_failed)?
        .ok_or_else(unknown)?;
    match secrets(tx, tenant, view, &[id]).await?.get(&id) {
        Some((Right::Allowed, _)) => Ok(id),
        Some((Right::Denied, _)) => Err(ApiError::new(
            ErrorCode::PermissionDenied,
            "A connection can hold only a secret that you may read: this needs READ on the secret.",
        )),
        Some((Right::Hidden, _)) | None => Err(unknown()),
    }
}

/// Puts the secrets that a request names in their slots of `refs`, and empties the slots that it empties.
pub(super) async fn put_secrets(
    tx: &mut TenantTx,
    tenant: Tenant,
    view: &dyn RightsView,
    new: &Checked,
    refs: &mut BTreeMap<String, Uuid>,
) -> Result<(), ApiError> {
    for (slot, name) in &new.secrets {
        match name {
            Some(name) => {
                let id = named_secret(tx, tenant, view, slot, name).await?;
                refs.insert((*slot).to_owned(), id);
            }
            None => {
                refs.remove(*slot);
            }
        }
    }
    Ok(())
}

/// The rows as this caller sees them.
async fn answered(
    tx: &mut TenantTx,
    tenant: Tenant,
    view: &dyn RightsView,
    rows: Vec<ConnectionRow>,
) -> Result<Vec<Connection>, ApiError> {
    let manages =
        |row: &ConnectionRow| view.connection(row.id, row.owner_id, Need::Manage) == Right::Allowed;
    let mut ids: Vec<Uuid> = rows
        .iter()
        .filter(|row| manages(row))
        .flat_map(|row| row.secret_refs.values().copied())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    let secrets = secrets(tx, tenant, view, &ids).await?;
    rows.into_iter()
        .map(|row| {
            let (manifest, manages) = (manifest_of(&row)?, manages(&row));
            let name_of = |id| {
                let seen = secrets.get(id).filter(|(right, _)| *right != Right::Hidden);
                seen.map(|(_, name)| name.clone())
            };
            let secret_refs = row
                .secret_refs
                .iter()
                .filter(|_| manages)
                .map(|(slot, id)| (slot.clone(), name_of(id)))
                .collect();
            Ok(Connection {
                id: ConnectionId::from_uuid(row.id),
                options: manifest.answered(&row.options, manages),
                secret_refs,
                owner: row.owner(),
                version: version_of(&row)?,
                name: row.name,
                kind: row.kind,
                created_at: row.created_at,
            })
        })
        .collect()
}

async fn answered_one(
    tx: &mut TenantTx,
    tenant: Tenant,
    view: &dyn RightsView,
    row: ConnectionRow,
) -> Result<Connection, ApiError> {
    let mut shown = answered(tx, tenant, view, vec![row]).await?;
    shown.pop().ok_or_else(ApiError::not_found)
}

pub(super) fn object<'a>(id: Option<&'a str>, name: Option<&'a str>) -> Object<'a> {
    Object {
        kind: ConnectionId::KIND.name,
        id,
        name,
    }
}

pub(crate) const fn changed<'a>(object: Object<'a>, changes: &'a [Change<'a>]) -> Changed<'a> {
    Changed {
        table: RecordTable::Workspace,
        object,
        changes,
        details: &[],
        compute_id: None,
    }
}

/// What an update changed: field, before, after. A secret is told by its id, so the record of the workspace does not
/// name a secret that its reader does not see.
fn edits(
    old: &ConnectionRow,
    new: &Checked,
    refs: &BTreeMap<String, Uuid>,
) -> Vec<(&'static str, String, String)> {
    let options = |options: &Options| Value::Object(options.clone()).to_string();
    let secret = |refs: &BTreeMap<String, Uuid>| {
        let slots: Vec<String> = refs
            .iter()
            .map(|(slot, id)| format!("{slot}={id}"))
            .collect();
        slots.join(", ")
    };
    [
        ("name", old.name.clone(), new.name.clone()),
        ("options", options(&old.options), options(&new.options)),
        ("secret_refs", secret(&old.secret_refs), secret(refs)),
    ]
    .into_iter()
    .filter(|(_, before, after)| before != after)
    .collect()
}

/// A request's place and what records it.
pub(crate) struct Asked<'a> {
    pub(crate) caller: &'a Caller,
    pub(crate) workspace_id: Uuid,
    pub(crate) recorder: &'a Recorder,
}

impl Asked<'_> {
    /// The workspace the request's statements are kept to.
    pub(crate) fn tenant(&self) -> Tenant {
        Tenant {
            org_id: self.caller.org_id,
            workspace_id: self.workspace_id,
        }
    }
}

impl Connections {
    async fn list(
        &self,
        caller: &Caller,
        workspace_id: Uuid,
        paging: &Paging,
    ) -> Result<Page<Connection>, ApiError> {
        let mut tx = self.begin(caller, workspace_id).await?;
        let view = self.view(&mut tx, caller, workspace_id).await?;
        let mut after = paging.after.clone();
        let mut rows: Vec<ConnectionRow> = Vec::new();
        let mut more = true;
        'rounds: for _ in 0..ROUNDS {
            let round = store::list(
                &mut tx,
                Tenant {
                    org_id: caller.org_id,
                    workspace_id,
                },
                after.as_ref(),
                ROUND,
            )
            .await
            .map_err(db_failed)?;
            let last = i64::try_from(round.len()).unwrap_or(i64::MAX) < ROUND;
            for row in round {
                let seen = view.connection(row.id, row.owner_id, Need::Use) != Right::Hidden;
                if seen && rows.len() == paging.size {
                    after = rows.last().map(ConnectionRow::list_position);
                    break 'rounds;
                }
                after = Some(row.list_position());
                if seen {
                    rows.push(row);
                }
            }
            if last {
                more = false;
                break;
            }
        }
        let items = answered(
            &mut tx,
            Tenant {
                org_id: caller.org_id,
                workspace_id,
            },
            view.as_ref(),
            rows,
        )
        .await?;
        tx.rollback().await.map_err(store_failed)?;
        Ok(match after.filter(|_| more) {
            Some(next) => Page::with_next(items, paging.token(&next)),
            None => Page::last(items),
        })
    }

    async fn get(
        &self,
        caller: &Caller,
        (workspace_id, id): (Uuid, Uuid),
    ) -> Result<Connection, ApiError> {
        let mut tx = self.begin(caller, workspace_id).await?;
        let view = self.view(&mut tx, caller, workspace_id).await?;
        let row = store::get(
            &mut tx,
            Tenant {
                org_id: caller.org_id,
                workspace_id,
            },
            id,
        )
        .await
        .map_err(db_failed)?;
        let row = row
            .filter(|row| view.connection(row.id, row.owner_id, Need::Use) != Right::Hidden)
            .ok_or_else(ApiError::not_found)?;
        let shown = answered_one(
            &mut tx,
            Tenant {
                org_id: caller.org_id,
                workspace_id,
            },
            view.as_ref(),
            row,
        )
        .await?;
        tx.rollback().await.map_err(store_failed)?;
        Ok(shown)
    }

    async fn create(
        &self,
        asked: &Asked<'_>,
        item: CreateConnection,
        reservation: Option<&Reservation>,
    ) -> Result<Response, HttpError> {
        let new = check::new(&item.name, &item.kind, item.options, &item.secret_refs)
            .map_err(HttpError)?;
        let tx = self
            .begin(asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = self.create_in(attempt.tx(), asked, &new, reservation).await;
        let on = changed(object(None, Some(&new.name)), &[]);
        let answer = attempt
            .end(asked.recorder, &CREATE_CONNECTION, &on, made)
            .await?;
        Ok(answer.into_response())
    }

    async fn create_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        new: &Checked,
        reservation: Option<&Reservation>,
    ) -> Result<StoredAnswer, HttpError> {
        let (caller, workspace_id) = (asked.caller, asked.workspace_id);
        let view = self
            .held_view(tx, caller, workspace_id)
            .await
            .map_err(HttpError)?;
        if !view.may_create() {
            return Err(HttpError(ApiError::new(
                ErrorCode::PermissionDenied,
                "This needs CREATE CONNECTION on the workspace.",
            )));
        }
        let mut refs = BTreeMap::new();
        put_secrets(tx, asked.tenant(), view.as_ref(), new, &mut refs)
            .await
            .map_err(HttpError)?;
        let author = Author {
            org_id: caller.org_id,
            workspace_id,
            principal_id: caller.principal_id,
        };
        let row = store::insert(tx, author, new, &refs)
            .await
            .map_err(|e| HttpError(write_failed(e)))?;
        let tag = ETag(version_of(&row).map_err(HttpError)?).text();
        let shown = answered_one(tx, asked.tenant(), view.as_ref(), row)
            .await
            .map_err(HttpError)?;
        let id = shown.id.to_string();
        let on = changed(object(Some(&id), Some(&shown.name)), &[]);
        asked.recorder.record(tx, &CREATE_CONNECTION, &on).await?;
        let body = serde_json::to_value(&shown)
            .map_err(|_| HttpError(internal("a connection is not JSON".into())))?;
        let ws = WorkspaceId::from_uuid(workspace_id);
        let answer = StoredAnswer::new(StatusCode::CREATED, body)
            .location(format!("/api/v1/w/{ws}/connections/{id}"))
            .etag(tag);
        idempotency::store_answer(tx, reservation, &answer)
            .await
            .map_err(HttpError)?;
        Ok(answer)
    }

    /// The connection, locked, for a caller who manages it, at the version that they name.
    async fn locked(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        id: Uuid,
        if_match: &IfMatch,
    ) -> Result<(ConnectionRow, Box<dyn RightsView>), HttpError> {
        // The rights are held first and the row second: the order of a grant on the connection.
        let view = self
            .held_view(tx, asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let row = store::lock(tx, asked.tenant(), id)
            .await
            .map_err(|e| HttpError(db_failed(e)))?
            .ok_or_else(|| HttpError(ApiError::not_found()))?;
        allowed(view.connection(row.id, row.owner_id, Need::Manage)).map_err(HttpError)?;
        if_match.check(version_of(&row).map_err(HttpError)?)?;
        Ok((row, view))
    }

    async fn update(
        &self,
        asked: &Asked<'_>,
        id: Uuid,
        item: UpdateConnection,
        if_match: &IfMatch,
    ) -> Result<Response, HttpError> {
        let tx = self
            .begin(asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = self
            .update_in(attempt.tx(), asked, id, item, if_match)
            .await;
        let id = ConnectionId::from_uuid(id).to_string();
        let on = changed(object(Some(&id), None), &[]);
        let shown = attempt
            .end(asked.recorder, &UPDATE_CONNECTION, &on, made)
            .await?;
        Ok((ETag(shown.version), ApiJson(shown)).into_response())
    }

    async fn update_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        id: Uuid,
        item: UpdateConnection,
        if_match: &IfMatch,
    ) -> Result<Connection, HttpError> {
        let (old, view) = self.locked(tx, asked, id, if_match).await?;
        let manifest = manifest_of(&old).map_err(HttpError)?;
        let before = Checked {
            name: old.name.clone(),
            name_key: old.name_key.clone(),
            manifest,
            options: old.options.clone(),
            secrets: SecretNames::new(),
        };
        let new = check::changed(
            before,
            item.name.as_deref(),
            item.options,
            item.secret_refs.as_ref(),
        )
        .map_err(HttpError)?;
        let mut refs = old.secret_refs.clone();
        put_secrets(tx, asked.tenant(), view.as_ref(), &new, &mut refs)
            .await
            .map_err(HttpError)?;
        if manifest.moves_secret(&old.options, &new.options) {
            // Every secret goes to the new place, so a new one in one slot does not excuse the one kept in another.
            let ids: Vec<Uuid> = refs
                .iter()
                .filter(|(slot, _)| !new.secrets.contains_key(slot.as_str()))
                .map(|(_, id)| *id)
                .collect();
            if !reads_all(tx, asked.tenant(), view.as_ref(), &ids)
                .await
                .map_err(HttpError)?
            {
                // One answer for a secret that is gone, hidden or not readable.
                return Err(HttpError(ApiError::new(
                    ErrorCode::PermissionDenied,
                    "This change sends the connection's secrets to another place, so it needs READ on each of them. \
                     Name secrets that you may read in `secret_refs`, or ask someone who may read these.",
                )));
            }
        }
        let edits = edits(&old, &new, &refs);
        if edits.is_empty() {
            return answered_one(tx, asked.tenant(), view.as_ref(), old)
                .await
                .map_err(HttpError);
        }
        let moved = manifest.address(&old.options) != manifest.address(&new.options);
        // The connection's row is locked, so no slot is recorded between this question and the change.
        if moved
            && store::has_managed_slots(tx, asked.tenant(), id)
                .await
                .map_err(|e| HttpError(db_failed(e)))?
        {
            return Err(HttpError(
                ApiError::new(
                    ErrorCode::Conflict,
                    "A pipeline reads changes through this connection with a replication slot on its server, so the \
                     address cannot change.",
                )
                .with_hint(
                    "Make a new connection for the new address. Or remove the change streams first, and wait until \
                     their slot is dropped.",
                ),
            ));
        }
        let row = store::update(tx, asked.tenant(), id, &new, &refs, moved)
            .await
            .map_err(|e| HttpError(write_failed(e)))?;
        let changes: Vec<Change<'_>> = edits
            .iter()
            .map(|(field, before, after)| Change {
                field,
                before: Some(before),
                after: Some(after),
                secret: false,
            })
            .collect();
        let id = ConnectionId::from_uuid(id).to_string();
        let on = changed(object(Some(&id), Some(&row.name)), &changes);
        asked.recorder.record(tx, &UPDATE_CONNECTION, &on).await?;
        answered_one(tx, asked.tenant(), view.as_ref(), row)
            .await
            .map_err(HttpError)
    }

    async fn delete(
        &self,
        asked: &Asked<'_>,
        id: Uuid,
        if_match: &IfMatch,
    ) -> Result<StatusCode, HttpError> {
        let tx = self
            .begin(asked.caller, asked.workspace_id)
            .await
            .map_err(HttpError)?;
        let mut attempt = Attempt::begin(tx).await?;
        let made = self.delete_in(attempt.tx(), asked, id, if_match).await;
        let id = ConnectionId::from_uuid(id).to_string();
        let on = changed(object(Some(&id), None), &[]);
        attempt
            .end(asked.recorder, &DELETE_CONNECTION, &on, made)
            .await?;
        Ok(StatusCode::NO_CONTENT)
    }

    async fn delete_in(
        &self,
        tx: &mut TenantTx,
        asked: &Asked<'_>,
        id: Uuid,
        if_match: &IfMatch,
    ) -> Result<(), HttpError> {
        let (old, view) = self.locked(tx, asked, id, if_match).await?;
        let catalogs = store::catalogs_of(tx, asked.tenant(), id)
            .await
            .map_err(|e| HttpError(db_failed(e)))?;
        if !catalogs.is_empty() {
            return Err(HttpError(in_use(&catalogs, view.as_ref())));
        }
        if store::has_slots(tx, asked.tenant(), id)
            .await
            .map_err(|e| HttpError(db_failed(e)))?
        {
            return Err(HttpError(ApiError::new(
                ErrorCode::Conflict,
                "A replication slot is recorded on this connection. Stop watching or drop it first.",
            )));
        }
        self.rights
            .purge(tx, asked.caller.org_id, asked.workspace_id, id)
            .await
            .map_err(|e| HttpError(store_failed(e)))?;
        store::delete(tx, asked.tenant(), id)
            .await
            .map_err(|e| HttpError(db_failed(e)))?;
        let id = ConnectionId::from_uuid(id).to_string();
        let on = changed(object(Some(&id), Some(&old.name)), &[]);
        asked.recorder.record(tx, &DELETE_CONNECTION, &on).await
    }
}

/// The most users of a connection that the refusal to delete it names.
const MAX_NAMED_USERS: usize = 20;

/// The refusal to delete a connection that these catalogs read through. It names at most [`MAX_NAMED_USERS`] of
/// those the caller sees. The rest are told as "others", without their number.
fn in_use(catalogs: &[store::ForeignCatalog], view: &dyn RightsView) -> ApiError {
    let (seen, others) = named_users(catalogs, |c| view.sees_catalog(c.id, c.owner_id));
    let facts = serde_json::Map::from_iter([
        ("catalogs".to_owned(), seen.into()),
        ("others".to_owned(), others.into()),
    ]);
    ApiError::new(
        ErrorCode::Conflict,
        "A foreign catalog reads through this connection. Delete the catalog first.",
    )
    .with_class(FOREIGN_CATALOG_IN_USE, None)
    .with_facts(facts)
}

/// The names to list, and whether any user is left out.
fn named_users(
    catalogs: &[store::ForeignCatalog],
    sees: impl Fn(&store::ForeignCatalog) -> bool,
) -> (Vec<serde_json::Value>, bool) {
    let seen: Vec<serde_json::Value> = catalogs
        .iter()
        .filter(|c| sees(c))
        .take(MAX_NAMED_USERS)
        .map(|c| c.name.clone().into())
        .collect();
    let others = seen.len() < catalogs.len();
    (seen, others)
}

/// Mounts the routes.
///
/// # Errors
/// [`MountError`] when a route cannot be mounted.
pub fn mount_connections<S>(
    router: ApiRouter<S>,
    connections: &Connections,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let [list, create, get, update, delete, kinds, manifest] =
        std::array::from_fn(|_| connections.clone());
    let router = crate::slots::routes::mount(router, connections)?;
    let router = crate::slots::drop_routes::mount(router, connections)?;
    let router = crate::slots::script::mount(router, connections)?;
    let router = crate::slots::setup_check::mount(router, connections)?;
    let router = super::test_route::mount(router, connections)?;
    router
        .mount(
            &LIST_CONNECTIONS,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(query): ApiQuery<ListQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let filters = page::filters_of(raw.as_deref());
                let paging = Paging::new(filters, query.page_size, query.page_token.as_ref())
                    .map_err(HttpError)?;
                let page = list.list(&caller, ws, &paging).await;
                page.map(ApiJson).map_err(HttpError)
            },
        )?
        .mount(
            &CREATE_CONNECTION,
            move |caller: Option<Extension<Caller>>,
                  Path(ws): Path<String>,
                  recorder: Recorder,
                  IdempotentRequest(reservation): IdempotentRequest,
                  ApiJson(item): ApiJson<CreateConnection>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let asked = Asked {
                    caller: &caller,
                    workspace_id: workspace_of(&ws).map_err(HttpError)?,
                    recorder: &recorder,
                };
                create.create(&asked, item, reservation.as_ref()).await
            },
        )?
        .mount(
            &GET_CONNECTION,
            move |caller: Option<Extension<Caller>>, Path((ws, id)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let id = connection_of(&id).map_err(HttpError)?;
                let shown = get.get(&caller, (ws, id)).await.map_err(HttpError)?;
                Ok::<_, HttpError>((ETag(shown.version), ApiJson(shown)))
            },
        )?
        .mount(
            &UPDATE_CONNECTION,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, id)): Path<(String, String)>,
                  recorder: Recorder,
                  if_match: IfMatch,
                  ApiJson(item): ApiJson<UpdateConnection>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let asked = Asked {
                    caller: &caller,
                    workspace_id: workspace_of(&ws).map_err(HttpError)?,
                    recorder: &recorder,
                };
                let id = connection_of(&id).map_err(HttpError)?;
                update.update(&asked, id, item, &if_match).await
            },
        )?
        .mount(
            &DELETE_CONNECTION,
            move |caller: Option<Extension<Caller>>,
                  Path((ws, id)): Path<(String, String)>,
                  recorder: Recorder,
                  if_match: IfMatch,
                  body: Bytes| async move {
                no_fields(&body).map_err(HttpError)?;
                let caller = signed_in(caller).map_err(HttpError)?;
                let asked = Asked {
                    caller: &caller,
                    workspace_id: workspace_of(&ws).map_err(HttpError)?,
                    recorder: &recorder,
                };
                let id = connection_of(&id).map_err(HttpError)?;
                delete.delete(&asked, id, &if_match).await
            },
        )?
        .mount(
            &LIST_CONNECTORS,
            move |caller: Option<Extension<Caller>>, Path(ws): Path<String>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let page = kinds.connectors(&caller, ws).await;
                page.map(ApiJson).map_err(HttpError)
            },
        )?
        .mount(
            &GET_CONNECTOR_MANIFEST,
            move |caller: Option<Extension<Caller>>, Path((ws, kind)): Path<(String, String)>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let ws = workspace_of(&ws).map_err(HttpError)?;
                let shown = manifest.connector_manifest(&caller, ws, &kind).await;
                shown.map(ApiJson).map_err(HttpError)
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalogs(count: usize) -> Vec<store::ForeignCatalog> {
        (0..count)
            .map(|i| store::ForeignCatalog {
                id: Uuid::from_u128(i as u128),
                owner_id: Uuid::nil(),
                name: format!("c{i}"),
            })
            .collect()
    }

    #[test]
    fn a_refusal_names_at_most_twenty_users() {
        let (seen, others) = named_users(&catalogs(MAX_NAMED_USERS), |_| true);
        assert_eq!((seen.len(), others), (MAX_NAMED_USERS, false));
        let (seen, others) = named_users(&catalogs(MAX_NAMED_USERS + 1), |_| true);
        assert_eq!((seen.len(), others), (MAX_NAMED_USERS, true));
    }

    #[test]
    fn a_hidden_user_is_only_told_as_others() {
        let (seen, others) = named_users(&catalogs(2), |c| c.name != "c1");
        assert_eq!((seen, others), (vec!["c0".into()], true));
    }
}
