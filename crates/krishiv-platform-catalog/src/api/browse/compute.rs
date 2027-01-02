// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The foreign catalogs as an engine reads them, on the compute-internal listener: the schemas and tables that the
//! person of a statement may see, and for each session that reads a table, the database's address and password
//! ([`crate::connections::reads`]).
//!
//! Every path is `{ws}/{catalog}/...` by name, as the engine's `warehouse` setting has it. The workspace is the
//! token's, so any other name in the path is not there. The layer in front puts two values in the request: the
//! [`Caller`] the member acts for, and the [`Reader`]. Without them every route answers `401`.
//!
//! **Errors** are flat: `{"code", "message", "details"}`. What is missing and what the person may not see are the same
//! `404`. An engine waits and asks again on `429` `cap_busy`.
//!
//! A read that is refused to a person who sees the catalog or the table is in the audit log, as `table.read`.

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{ApiQuery, Caller, HttpError};
use krishiv_platform_store::Store;
use krishiv_platform_types::{ApiError, ErrorCode, PageToken, SupportId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

use super::super::refusal::Refusal;
use super::super::wire::SecurableKind;
use super::database::{ByName, Database, READ_TABLE};
use super::foreign::Stored;
use super::{BrowseRoutes, Need, PageQuery, Stop, unrecorded};
use crate::Name;
use crate::connections::external::ConnectionSecrets;
use crate::connections::listing::{ListedKind, ListedSchema};
use crate::connections::object::object_in;
use crate::connections::reads::{ASK_AGAIN, Finished, NoGrant, Reader, Reads, Wanted};
use crate::connections::tasks::BUSY;
use crate::connections::{db_failed, store_failed};
use crate::context::store::Tenant;

/// The largest body a route here reads.
pub const BODY_LIMIT: usize = 16 * 1024;

/// The end of a path that tells how a session ended.
pub const FINISH: &str = ":finish";

/// The state of the routes.
#[derive(Debug, Clone)]
pub struct ForeignReads {
    browse: BrowseRoutes,
    reads: Reads,
}

impl ForeignReads {
    /// The routes over `browse`, whose rights and listings they share, with the passwords that `secrets` opens.
    #[must_use]
    pub fn new(browse: BrowseRoutes, secrets: Arc<dyn ConnectionSecrets>) -> Self {
        Self {
            reads: Reads::new(browse.store.clone(), secrets),
            browse,
        }
    }

    /// The store of the routes.
    #[must_use]
    pub const fn store(&self) -> &Store {
        &self.browse.store
    }
}

/// The routes, below the root that the listener nests them under.
pub fn routes(state: ForeignReads) -> Router {
    Router::new()
        .route("/{ws}/{catalog}/schemas", get(schemas))
        .route("/{ws}/{catalog}/schemas/{schema}/tables", get(tables))
        .route("/{ws}/{catalog}/reads", post(read))
        .route("/{ws}/{catalog}/reads/{call}", post(finish))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(state)
}

/// An error that the API frame makes for one of these routes, in their own body.
#[must_use]
pub fn frame_error(error: &ApiError, support_id: SupportId) -> Response {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut body = flat(error.code().as_str(), error.message(), json!({}));
    if let Some(body) = body.as_object_mut() {
        body.insert("support_id".to_owned(), support_id.to_string().into());
    }
    let mut response = (status, Json(body)).into_response();
    if let Some(seconds) = error.retry_after() {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, seconds.into());
    }
    response
}

fn flat(code: &str, message: &str, details: Value) -> Value {
    json!({"code": code, "message": message, "details": details})
}

/// The object id of a grant on the table (`ForeignObject` in the access crate), so that a record names it alike.
fn granted_as(catalog: Uuid, schema: &str, table: &str) -> String {
    let escape = |name: &str| name.replace('%', "%25").replace('/', "%2F");
    format!("{catalog}/{}/{}", escape(schema), escape(table))
}

/// Why a route does not answer what was asked.
enum Refused {
    Api(HttpError),
    /// Every session of the connection is taken.
    Busy,
    /// More than one name differs from the one asked for only by case.
    Ambiguous(Vec<String>),
}

impl From<ApiError> for Refused {
    fn from(error: ApiError) -> Self {
        // The listing of the database waits for a session too.
        if error.class() == Some(BUSY) {
            Self::Busy
        } else {
            Self::Api(HttpError(error))
        }
    }
}

impl From<Stop> for Refused {
    fn from(stop: Stop) -> Self {
        unrecorded(stop).0.into()
    }
}

impl From<NoGrant> for Refused {
    fn from(why: NoGrant) -> Self {
        match why {
            NoGrant::Busy => Self::Busy,
            NoGrant::Failed(error) => error.into(),
        }
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        match self {
            Self::Api(error) => error.into_response(),
            Self::Busy => (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, ASK_AGAIN.to_string())],
                Json(flat(
                    "cap_busy",
                    "Every session of this connection is in use.",
                    json!({}),
                )),
            )
                .into_response(),
            Self::Ambiguous(names) => (
                StatusCode::BAD_REQUEST,
                Json(flat(
                    ErrorCode::InvalidRequest.as_str(),
                    "More than one name differs from this one only by case. Write the name as the database has it.",
                    json!({"names": names}),
                )),
            )
                .into_response(),
        }
    }
}

/// Who calls.
#[derive(Clone, Copy)]
struct Who {
    caller: Caller,
    reader: Reader,
}

impl Who {
    fn of(
        caller: Option<Extension<Caller>>,
        reader: Option<Extension<Reader>>,
    ) -> Result<Self, ApiError> {
        match (caller, reader) {
            (Some(Extension(caller)), Some(Extension(reader))) => Ok(Self { caller, reader }),
            _ => Err(ApiError::new(
                ErrorCode::Unauthenticated,
                "This needs the token of a compute's member.",
            )),
        }
    }

    fn tenant(&self) -> Tenant {
        Tenant {
            org_id: self.caller.org_id,
            workspace_id: self.reader.workspace,
        }
    }
}

/// The one of `names` that is `wanted`: letter for letter, else the only one that differs by case alone.
fn pick<'a>(
    names: impl Iterator<Item = &'a str>,
    wanted: &str,
) -> Result<Option<&'a str>, Refused> {
    let folded = wanted.to_lowercase();
    let mut near = Vec::new();
    for name in names {
        if name == wanted {
            return Ok(Some(name));
        }
        if name.to_lowercase() == folded {
            near.push(name);
        }
    }
    match near.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(one)),
        _ => Err(Refused::Ambiguous(
            near.into_iter().map(str::to_owned).collect(),
        )),
    }
}

impl Database {
    /// The schema's name in the database, among the ones the caller sees. A listing that was cut short does not prove
    /// that a name is not there, so then the name counts as it is written.
    fn schema_named(&self, wanted: &str) -> Result<String, Refused> {
        let seen = self.listing.schemas.iter().map(|s| s.name.as_str());
        if let Some(name) = pick(seen.filter(|s| self.shows(s)), wanted)? {
            return Ok(name.to_owned());
        }
        if self.listing.truncated && self.shows(wanted) {
            return Ok(wanted.to_owned());
        }
        Err(ApiError::not_found().into())
    }

    fn sees(&self, schema: &str, table: &str) -> bool {
        self.rights
            .may_foreign(Need::See, &self.catalog, schema, Some(table))
    }

    /// The table's name in the database, as [`Self::schema_named`] finds a schema's.
    fn table_named(&self, schema: &str, wanted: &str) -> Result<String, Refused> {
        let listed: Option<&ListedSchema> = self.listing.schema(schema);
        let seen = listed
            .into_iter()
            .flat_map(|s| &s.tables)
            .map(|t| t.name.as_str());
        if let Some(name) = pick(seen.filter(|t| self.sees(schema, t)), wanted)? {
            return Ok(name.to_owned());
        }
        let cut = listed.map_or(self.listing.truncated, |s| s.truncated);
        if cut && self.sees(schema, wanted) {
            return Ok(wanted.to_owned());
        }
        Err(ApiError::not_found().into())
    }
}

impl ForeignReads {
    /// The id of the foreign catalog `catalog` of the token's workspace, which `ws` has to name.
    async fn catalog(&self, who: &Who, ws: &str, catalog: &str) -> Result<Uuid, ApiError> {
        let Tenant {
            org_id,
            workspace_id,
        } = who.tenant();
        let name = Name::lookup(catalog).ok_or_else(ApiError::not_found)?;
        let mut tx = self
            .store()
            .workspace(org_id, workspace_id)
            .await
            .map_err(store_failed)?;
        let id: Option<Uuid> = sqlx::query_scalar(
            "SELECT c.id FROM catalogs c JOIN workspaces w ON w.org_id = c.org_id AND w.id = c.workspace_id \
             WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.name_key = $3 AND c.kind = 'foreign' \
             AND c.deleted_at IS NULL AND w.name = $4 AND w.deleted_at IS NULL",
        )
        .bind(org_id)
        .bind(workspace_id)
        .bind(name.key)
        .bind(ws)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_failed)?;
        tx.commit().await.map_err(store_failed)?;
        id.ok_or_else(ApiError::not_found)
    }

    async fn database(&self, who: &Who, ws: &str, catalog: &str) -> Result<(Uuid, Database), Stop> {
        let id = self.catalog(who, ws, catalog).await?;
        let database = self
            .browse
            .database(&who.caller, who.reader.workspace, id)
            .await?;
        Ok((id, database))
    }

    /// Refuses the caller whom a row filter or a column mask applies to: the engine would read past it.
    async fn no_policy(&self, who: &Who, database: &Database) -> Result<(), Stop> {
        let (mut tx, _) = self.browse.open(&who.caller, who.reader.workspace).await?;
        let gate = self.browse.gate.as_ref();
        let workspace = who.reader.workspace;
        let policies = database
            .row
            .policed(gate, &mut tx, &who.caller, workspace)
            .await?;
        tx.commit().await.map_err(store_failed)?;
        if policies.is_empty() {
            return Ok(());
        }
        let (id, kind) = database.rights.party();
        Err(Stop::Denied {
            message: "A row filter or a column mask applies to your reads of this catalog, and a table that is read \
                      in place cannot apply it.",
            action: READ_TABLE,
            privilege: "READ",
            policies,
            party: (id.to_owned(), kind),
            kind: SecurableKind::Table.word(),
            on: None,
        })
    }

    /// The answer to `stop`, whose refusal on `object` is in the audit log first.
    async fn refused(&self, who: &Who, recorder: &Recorder, object: &str, stop: Stop) -> Refused {
        if let Stop::Denied {
            action,
            privilege,
            policies,
            party,
            kind,
            ..
        } = &stop
        {
            let recorded = Refusal {
                org: who.caller.org_id,
                workspace: who.reader.workspace,
                action,
                privilege: Some(privilege),
                policies,
                party,
                kind,
                id: object,
                recorder,
            }
            .record(self.store(), self.browse.clock.now())
            .await;
            if let Err(error) = recorded {
                return store_failed(error).into();
            }
        }
        stop.into()
    }
}

#[derive(Serialize)]
struct SchemaName<'a> {
    name: &'a str,
}

#[derive(Serialize)]
struct Schemas<'a> {
    items: Vec<SchemaName<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_page_token: Option<PageToken>,
}

async fn schemas(
    State(state): State<ForeignReads>,
    caller: Option<Extension<Caller>>,
    reader: Option<Extension<Reader>>,
    Path((ws, catalog)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
    ApiQuery(q): ApiQuery<PageQuery>,
) -> Result<Response, Refused> {
    let who = Who::of(caller, reader)?;
    let request = ByName::new(&state.browse, raw.as_deref(), &q)?;
    let (_, database) = state.database(&who, &ws, &catalog).await?;
    let (items, next) = request.cut(
        &database.listing.schemas,
        |s| &s.name,
        |s| database.shows(&s.name),
    );
    let page = Schemas {
        items: items
            .into_iter()
            .map(|s| SchemaName { name: &s.name })
            .collect(),
        next_page_token: request.token(&state.browse, next),
    };
    Ok(Json(page).into_response())
}

#[derive(Serialize)]
struct TableName<'a> {
    name: &'a str,
    kind: ListedKind,
    comment: Option<&'a str>,
}

#[derive(Serialize)]
struct Tables<'a> {
    items: Vec<TableName<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_page_token: Option<PageToken>,
    /// A name that is not in the list may be in the database still.
    truncated: bool,
}

async fn tables(
    State(state): State<ForeignReads>,
    caller: Option<Extension<Caller>>,
    reader: Option<Extension<Reader>>,
    Path((ws, catalog, schema)): Path<(String, String, String)>,
    RawQuery(raw): RawQuery,
    ApiQuery(q): ApiQuery<PageQuery>,
) -> Result<Response, Refused> {
    let who = Who::of(caller, reader)?;
    let request = ByName::new(&state.browse, raw.as_deref(), &q)?;
    let (_, database) = state.database(&who, &ws, &catalog).await?;
    let schema = database.schema_named(&schema)?;
    let listed = database.listing.schema(&schema);
    let (items, next) = request.cut(
        listed.map_or(&[][..], |s| &s.tables),
        |t| &t.name,
        |t| database.sees(&schema, &t.name),
    );
    let page = Tables {
        items: items
            .into_iter()
            .map(|t| TableName {
                name: &t.name,
                kind: t.kind,
                comment: t.comment.as_deref(),
            })
            .collect(),
        next_page_token: request.token(&state.browse, next),
        truncated: listed.is_none_or(|s| s.truncated),
    };
    Ok(Json(page).into_response())
}

/// The body of `POST reads`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadRequest {
    read_id: Uuid,
    schema: String,
    table: String,
}

fn malformed() -> ApiError {
    ApiError::new(
        ErrorCode::InvalidRequest,
        "The body is not what this route takes.",
    )
}

async fn read(
    State(state): State<ForeignReads>,
    caller: Option<Extension<Caller>>,
    reader: Option<Extension<Reader>>,
    recorder: Recorder,
    Path((ws, catalog)): Path<(String, String)>,
    body: Bytes,
) -> Result<Response, Refused> {
    let who = Who::of(caller, reader)?;
    let asked: ReadRequest = object_in(&body).map_err(|_| malformed())?;
    let id = state.catalog(&who, &ws, &catalog).await?;
    let database = state.browse.database(&who.caller, who.reader.workspace, id);
    let database = match database.await {
        Ok(database) => database,
        Err(stop) => {
            return Err(state.refused(&who, &recorder, &id.to_string(), stop).await);
        }
    };
    let schema = database.schema_named(&asked.schema)?;
    let table = database.table_named(&schema, &asked.table)?;
    let rights = database.rights.as_ref();
    let allowed = if rights.may_foreign(Need::Read, &database.catalog, &schema, Some(&table)) {
        state.no_policy(&who, &database).await
    } else {
        Err(Stop::denied(
            rights,
            SecurableKind::Table,
            READ_TABLE,
            "READ",
            "You need `READ` on this table.",
        ))
    };
    if let Err(stop) = allowed {
        let object = granted_as(id, &schema, &table);
        return Err(state.refused(&who, &recorder, &object, stop).await);
    }
    let stored = Stored::read(&database.row.details)?;
    let wanted = Wanted {
        read: asked.read_id,
        principal: who.caller.principal_id,
        catalog: id,
        connection: stored.connection,
        options: &stored.options,
        schema: &schema,
        table: &table,
    };
    let granted = state.reads.grant(who.tenant(), who.reader, &wanted).await?;
    Ok(granted.into_response())
}

async fn finish(
    State(state): State<ForeignReads>,
    caller: Option<Extension<Caller>>,
    reader: Option<Extension<Reader>>,
    Path((ws, catalog, call)): Path<(String, String, String)>,
    body: Bytes,
) -> Result<StatusCode, Refused> {
    let who = Who::of(caller, reader)?;
    let read = call
        .strip_suffix(FINISH)
        .and_then(|id| Uuid::try_parse(id).ok())
        .ok_or_else(ApiError::not_found)?;
    let how: Finished = object_in(&body).map_err(|_| malformed())?;
    let id = state.catalog(&who, &ws, &catalog).await?;
    let principal = who.caller.principal_id;
    state
        .reads
        .finish(who.tenant(), who.reader, principal, id, read, &how)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    #![expect(clippy::panic, reason = "tests")]

    use super::*;

    fn picked(names: &[&str], wanted: &str) -> Result<Option<String>, Vec<String>> {
        match pick(names.iter().copied(), wanted) {
            Ok(name) => Ok(name.map(str::to_owned)),
            Err(Refused::Ambiguous(names)) => Err(names),
            Err(_) => panic!("only an ambiguous name is refused"),
        }
    }

    #[test]
    fn a_name_is_found_as_written_first_and_then_by_its_only_other_case() {
        assert_eq!(
            picked(&["Orders", "orders"], "orders"),
            Ok(Some("orders".into()))
        );
        assert_eq!(
            picked(&["Orders", "items"], "ORDERS"),
            Ok(Some("Orders".into()))
        );
        assert_eq!(picked(&["Ärger"], "ärger"), Ok(Some("Ärger".into())));
        assert_eq!(picked(&["items"], "orders"), Ok(None));
        assert_eq!(
            picked(&["Orders", "orders"], "ORDERS"),
            Err(vec!["Orders".into(), "orders".into()])
        );
    }

    #[test]
    fn a_full_connection_asks_to_come_again() {
        let busy = ApiError::new(ErrorCode::Unavailable, "busy").with_class(BUSY, None);
        let response = Refused::from(busy).into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()[header::RETRY_AFTER], "2");
    }
}
