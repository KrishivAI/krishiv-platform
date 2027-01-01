// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Iceberg REST routes under `/iceberg/v1/` (CT-T3a part 2): exactly the operations of [`crate::iceberg::ENDPOINTS`], over the store's
//! rows ([`store`]) and the caller's access ([`crate::iceberg::gate`]). The root is the protocol's own, so these routes are not entries of
//! the API's route table and answer the specification's error body ([`IcebergError::body`]) with our class and the support id.
//!
//! **What a call does:** the authentication layer `platformd` puts in front has inserted the [`Caller`] (none is
//! `401`); the prefix names the workspace and the catalog ([`Prefix`]); [`Gate::view`] answers the caller's view
//! of the workspace, and a workspace, catalog, namespace or table the caller does not see is the same `404` as one
//! that does not exist. A visible object without the verb the operation needs is `403`. Every call runs in one
//! transaction of the workspace (the store's wall scopes it to the caller's organization), committed only by a
//! write that succeeded.
//!
//! **Verbs:** a list or a load needs only visibility; a namespace create `CREATE SCHEMA` on the catalog; a
//! properties update and the drops `MANAGE` on the object; a rename `MANAGE` on the table and `CREATE TABLE` on
//! the target namespace; a commit `WRITE` on the table. Those of the views are in [`crate::iceberg::views`].
//!
//! **Not here yet, and each is owed before `platformd` mounts this router** (it mounts it once its [`Gate`]
//! exists over the decision function, ID1-6):
//! - the decision's chain in the record of a refused write: [`View::may`] answers
//!   the decision then, not a `bool`;
//! - the audited read of another person's personal schema: `loadNamespace`, `HEAD` and the table list
//!   of a schema whose `personal_of` is not the caller (AU-T4b's writer);
//! - the request metrics, which read [`IcebergState::truncated_lists`] (OBS-A).
//!
//! Every write of a namespace, a table or a view leaves an audit record and an event, and its refusal a record, as a load's
//! refusal does (`trace.rs`). So does a `404` of theirs that hides something (`Want`); a list, a `HEAD`, `getConfig` and
//! a namespace's load leave none.
//!
//! Later rows: a table's register; keys (CT-T3b). A commit is [`crate::iceberg::commit::route`], a load
//! [`crate::iceberg::load`], a create [`crate::iceberg::create_table`].

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path, Query, Request, State};
use axum::http::Extensions;
use axum::http::header::{RETRY_AFTER, USER_AGENT};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use krishiv_platform_api::internal::{InternalCaller, TokenKind};
use krishiv_platform_api::{
    Caller, CallerClient, CallerToken, ErrorLine, ErrorLog, REQUEST_ID, TokenCap, database_cause,
    new_support_id, store_cause,
};
use krishiv_platform_store::records::audit::{Client, RecordTable};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::clock::{Clock, SystemClock};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, SupportId};
use serde::Serialize;
use uuid::Uuid;

use crate::branches::store::BranchKey;
use crate::branches::{self, Branch, BranchScope, BranchState, BranchTable};
use crate::iceberg::address::CatalogRef;
use crate::iceberg::address::{
    PageToken, Prefix, Warehouse, existing_namespace, levels_of_table, namespace_from_levels,
    namespace_of_table, page_size,
};
use crate::iceberg::cap::{Cap, Sent};
use crate::iceberg::commit::route::{
    CHECK_WITHIN, CommitLimits, Commits, WRITE_WITHIN, update_table,
};
use crate::iceberg::commit::swap::COMMIT_WITHIN;
use crate::iceberg::commit::transaction::commit_transaction;
use crate::iceberg::create_table::create_table;
use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::{Gate, Kind, Object, Verb, View};
use crate::iceberg::helpers::{self, PipelineRun};
use crate::iceberg::keys::load_credentials;
use crate::iceberg::load::load_table;
use crate::iceberg::metrics::{MAX_REPORT, report_metrics};
use crate::iceberg::register::register_table;
use crate::iceberg::store::{self, CatalogRow, SchemaRow, TableRow, Writer};
use crate::iceberg::trace::{self, Act, Subject};
use crate::iceberg::views;
use crate::iceberg::wire::{
    CreateNamespaceRequest, ErrorModel, ErrorResponse, ListNamespacesResponse, ListTablesResponse,
    NamespaceResponse, RenameTableRequest, TableIdentifier, UpdateNamespacePropertiesRequest,
};
use crate::trash::Trash;
use crate::{Name, NameLevel};

/// The protocol's root on `platformd`'s host.
pub const ROOT: &str = "/iceberg";

/// The request deadline under [`ROOT`]: an `updateTable` must reach its own definite answers (steps 3 to 5 within
/// [`CHECK_WITHIN`], the write within [`WRITE_WITHIN`], `COMMIT` sent within [`COMMIT_WITHIN`] of the write's start)
/// before the API frame cuts the request off with a `503` (an unknown commit state to a client). So it is their sum
/// and a 15 s margin, not the frame's 30 s. The write lies inside `COMMIT_WITHIN` (counted from its start), so the
/// sum is generous by `WRITE_WITHIN`; keep it: the time before step 3 (the body read, `resolve`) and the `COMMIT`
/// round trip, which no limit bounds, come out of what is left.
pub const DEADLINE: Duration = Duration::from_secs(
    CHECK_WITHIN.as_secs() + WRITE_WITHIN.as_secs() + COMMIT_WITHIN.as_secs() + 15,
);

/// The request body limit under [`ROOT`]: 2 MiB, the catalog's limit before it moved inside the frame (axum's
/// default), not the API's 1 MiB.
pub const BODY_LIMIT: usize = 2 * 1024 * 1024;

/// The trash period of the open edition, in microseconds: 7 days. The cloud's plan period comes with
/// billing's plan rows and is passed in [`IcebergState::trash_micros`].
pub const OPEN_TRASH_MICROS: i64 = 7 * 24 * 3600 * 1_000_000;

/// Where a server-side failure is written: the frame's [`ErrorLine`], one per failed request.
pub type FailureLog = Arc<dyn Fn(&ErrorLine) + Send + Sync>;

/// Where a notice that is not a failure is written.
pub type NoticeLog = Arc<dyn Fn(&Notice) + Send + Sync>;

/// A notice that is not a failure: what happened and the ids that find it, never a name a customer chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// What happened, a fixed word (`iceberg.list_truncated`): the start of the line's `cause`.
    pub event: &'static str,
    /// The workspace, when the notice has one.
    pub workspace_id: Option<uuid::Uuid>,
    /// The support id of the request or operation, when there is one.
    pub trace_id: Option<String>,
    /// The error class, when the notice is of a refusal.
    pub class: Option<&'static str>,
    /// What it concerns, in words that hold no value.
    pub cause: Cause,
}

/// The default [`FailureLog`]: a line of the program's log format, always at `error` ([`ErrorLog::failure`]):
/// a server failure is logged here even when it answers below `500` (an object store that did not answer is a
/// `409` `CommitFailedException`), so the frame's status rule does not apply.
#[must_use]
pub fn frame_failure_log() -> FailureLog {
    let log = ErrorLog::failure();
    Arc::new(move |line: &ErrorLine| log.write(line))
}

/// The default [`NoticeLog`]: a `warn` event of the program's log, its `cause` the notice's event and cause.
#[must_use]
pub fn event_notice_log() -> NoticeLog {
    Arc::new(|notice: &Notice| {
        tracing::warn!(
            workspace_id = notice.workspace_id.as_ref().map(tracing::field::display),
            trace_id = notice.trace_id.as_deref(),
            class = notice.class,
            cause = %Cause::new("").words(notice.event).words(": ").cause(&notice.cause),
            "a route notice"
        );
    })
}

/// What the routes share.
#[derive(Clone)]
pub struct IcebergState {
    /// The store.
    pub store: Store,
    /// The access checker's side.
    pub gate: Arc<dyn Gate>,
    /// What a commit asks of other modules.
    pub commits: Arc<dyn Commits>,
    /// How long a dropped namespace or managed table stays in the trash, in microseconds.
    pub trash_micros: i64,
    /// The trash, whose hooks run when an external table is deleted.
    pub trash: Trash,
    /// Where a `5xx`'s cause goes (the answer never carries it).
    pub failures: FailureLog,
    /// Lists that ended at the rounds' bound with no visible row. The request metrics read it when they come
    /// (OBS-A).
    pub truncated_lists: Arc<AtomicU64>,
    /// Where such a list is logged: [`Notice::event`] `iceberg.list_truncated`, its cause the list and its scope
    /// id (not the position the page started after: that is a name a customer chose).
    pub notices: NoticeLog,
    /// The bounds of a commit (`updateTable`).
    pub commit_limits: CommitLimits,
    /// Whose minutes the refusals are counted in.
    pub clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for IcebergState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IcebergState")
            .field("store", &self.store)
            .field("trash_micros", &self.trash_micros)
            .field("truncated_lists", &self.truncated_lists)
            .finish_non_exhaustive()
    }
}

impl IcebergState {
    /// With the program's trash, its hooks registered.
    #[must_use]
    pub fn with_trash(mut self, trash: Trash) -> Self {
        self.trash = trash;
        self
    }

    /// The state with the open edition's trash period, failures and notices in the program's log
    /// ([`frame_failure_log`], [`event_notice_log`]) and a new counter.
    #[must_use]
    pub fn new(store: Store, gate: Arc<dyn Gate>, commits: Arc<dyn Commits>) -> Self {
        Self {
            store,
            gate,
            commits,
            trash_micros: OPEN_TRASH_MICROS,
            trash: Trash::default(),
            failures: frame_failure_log(),
            truncated_lists: Arc::new(AtomicU64::new(0)),
            notices: event_notice_log(),
            commit_limits: CommitLimits::default(),
            clock: Arc::new(SystemClock),
        }
    }

    /// Counts and logs a list the rounds' bound ended with no visible row.
    pub(crate) fn truncated(&self, list: &'static str, scope: uuid::Uuid, support_id: SupportId) {
        self.truncated_lists.fetch_add(1, Ordering::Relaxed);
        (self.notices)(&Notice {
            event: "iceberg.list_truncated",
            workspace_id: None,
            trace_id: Some(support_id.to_string()),
            class: None,
            cause: Cause::new("")
                .words(list)
                .words(" in ")
                .plain(&scope.to_string()),
        });
    }

    /// The answer of a refusal made in front of the routes (a layer that refuses before any route runs, as the
    /// compute-internal acting-principal check): the same body, header and failure line as a route's refusal,
    /// under the request's support id (the frame's, or one made and kept in `extensions` as `Call` does).
    #[must_use]
    pub fn refuse(&self, extensions: &mut Extensions, error: IcebergError) -> Response {
        let support_id = support_id_of(extensions);
        self.answer_as(&support_id.to_string(), Err(error))
    }

    /// The answer of a call: its own, or the specification's error body under the call's support id ([`Call`]). A
    /// `5xx` and a failed object store write their cause to [`IcebergState::failures`] under that id.
    pub(crate) fn answer_as(
        &self,
        support_id: &str,
        result: Result<Response, IcebergError>,
    ) -> Response {
        let error = match result {
            Ok(response) => return response,
            Err(error) => error,
        };
        let status = error.status();
        if status >= 500 || matches!(error.root(), IcebergError::ObjectStore(_)) {
            let cause = log_cause(&error);
            (self.failures)(&ErrorLine {
                support_id: support_id.to_owned(),
                status,
                code: error.kind(),
                cause,
                ..ErrorLine::default()
            });
        }
        let code = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut response = (code, Json(error.body(support_id))).into_response();
        // Outside the frame the header is this; inside it the frame writes the same id (the call's is the frame's).
        if let Ok(value) = HeaderValue::from_str(support_id) {
            response.headers_mut().insert(REQUEST_ID, value);
        }
        if let Some(wait) = error.retry_after() {
            let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from(seconds.max(1)));
        }
        response
    }
}

/// What a log may hold of `error`: the kind, and of the store's failures their own value-free cause; of an object
/// store's message only its length (its text can name a key, and a key such as `payroll.parquet` has an id's form).
pub(crate) fn log_cause(error: &IcebergError) -> Cause {
    let cause = Cause::new("").words(error.kind());
    match error.root() {
        IcebergError::Store(e) => cause.words(": ").cause(&database_cause(e)),
        IcebergError::Transaction(e) => cause.words(": ").cause(&store_cause(e)),
        IcebergError::ObjectStore(message) => cause.words(": object store: ").length_of(message),
        IcebergError::KeysUnavailable(e) => cause.words(": ").cause(e),
        _ => cause,
    }
}

/// An error the API frame makes for a request under [`ROOT`] (the deadline, a path or method no route takes, a
/// failure of the authentication layer), in the specification's error body: the frame's
/// [`krishiv_platform_api::ProtocolErrors`] for [`ROOT`] (`ApiRouter::protocol`).
#[must_use]
pub fn frame_error(error: &ApiError, support_id: SupportId) -> Response {
    let status = error.status();
    let kind = match status {
        401 => "NotAuthorizedException",
        403 => "ForbiddenException",
        404 => "NotFoundException",
        503 => "ServiceUnavailableException",
        500..=599 => "ServiceFailureException",
        _ => "BadRequestException",
    };
    let support_id = support_id.to_string();
    let body = ErrorResponse {
        error: ErrorModel {
            message: error.message().to_owned(),
            kind: kind.to_owned(),
            code: status,
            krishiv_error_class: None,
            details: BTreeMap::new(),
            support_id,
        },
    };
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (code, Json(body)).into_response()
}

/// The router of [`crate::iceberg::ENDPOINTS`] and `GET /v1/config`, under [`ROOT`].
pub fn router(state: IcebergState) -> Router {
    Router::new().nest(ROOT, routes(state))
}

/// [`router`]'s routes below [`ROOT`], for a listener that nests them under it itself (the API frame's protocol
/// root, `krishiv_platform_api::Protocol`).
pub fn routes(state: IcebergState) -> Router {
    Router::new()
        .route("/v1/config", get(get_config))
        .route(
            "/v1/{prefix}/namespaces",
            get(list_namespaces).post(create_namespace),
        )
        .route(
            "/v1/{prefix}/namespaces/{namespace}",
            get(load_namespace)
                .head(namespace_exists)
                .delete(drop_namespace),
        )
        .route(
            "/v1/{prefix}/namespaces/{namespace}/properties",
            post(update_properties),
        )
        .route(
            "/v1/{prefix}/namespaces/{namespace}/tables",
            get(list_tables).post(create_table),
        )
        .route(
            "/v1/{prefix}/namespaces/{namespace}/register",
            post(register_table),
        )
        .route(
            "/v1/{prefix}/namespaces/{namespace}/tables/{table}",
            get(load_table)
                .head(table_exists)
                .post(update_table)
                .delete(drop_table),
        )
        .route(
            "/v1/{prefix}/namespaces/{namespace}/tables/{table}/credentials",
            get(load_credentials),
        )
        .route(
            "/v1/{prefix}/namespaces/{namespace}/tables/{table}/metrics",
            post(report_metrics).layer(DefaultBodyLimit::max(MAX_REPORT)),
        )
        .route("/v1/{prefix}/tables/rename", post(rename_table))
        .route(
            "/v1/{prefix}/namespaces/{namespace}/views",
            get(views::list_views).post(views::create_view),
        )
        .route(
            "/v1/{prefix}/namespaces/{namespace}/views/{view}",
            get(views::load_view)
                .head(views::view_exists)
                .post(views::replace_view)
                .delete(views::drop_view),
        )
        .route("/v1/{prefix}/views/rename", post(views::rename_view))
        .route("/v1/{prefix}/transactions/commit", post(commit_transaction))
        .route_layer(axum::middleware::from_fn_with_state(state.clone(), admit))
        .with_state(state)
}

/// A call's support id: the API frame's (in the request's extensions), so the header, the body, the log lines and
/// `commit_log.support_id` name one id; outside the frame ([`router`] alone) a new one, kept in the extensions so
/// every reader of the call sees the same.
pub(crate) struct Call(pub(crate) SupportId);

impl<S: Send + Sync> FromRequestParts<S> for Call {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        Ok(Self(support_id_of(&mut parts.extensions)))
    }
}

fn support_id_of(extensions: &mut Extensions) -> SupportId {
    if let Some(id) = extensions.get::<SupportId>() {
        return *id;
    }
    let id = new_support_id();
    extensions.insert(id);
    id
}

/// Every route needs a caller: a request without one is answered `401` here, before a handler reads its body (a
/// request under the root may hold its connection for [`DEADLINE`], so an anonymous upload ends at once).
async fn admit(State(state): State<IcebergState>, mut request: Request, next: Next) -> Response {
    let support_id = support_id_of(request.extensions_mut());
    if request.extensions().get::<Caller>().is_none() {
        return state.answer_as(&support_id.to_string(), Err(IcebergError::NotAuthorized));
    }
    next.run(request).await
}

/// The caller and its token's cap, as the authentication layer left them in the request.
pub(crate) struct Caught {
    caller: Option<Caller>,
    cap: Option<TokenCap>,
    token: Option<CallerToken>,
    sent: Sent,
    /// One of our computes makes the call, for itself or for a statement's owner. A program, a collector and a
    /// sandbox do not count: a sandbox runs its user's code, which is a client like any other.
    engine: bool,
    /// The run of a pipeline that makes the call, if one does.
    run: Option<PipelineRun>,
}

impl Caught {
    /// Whether our engine makes the call.
    pub(crate) const fn is_engine(&self) -> bool {
        self.engine
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Caught {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self {
            caller: parts.extensions.get::<Caller>().copied(),
            cap: parts.extensions.get::<TokenCap>().cloned(),
            token: parts.extensions.get::<CallerToken>().copied(),
            run: parts.extensions.get::<PipelineRun>().cloned(),
            engine: matches!(
                parts.extensions.get::<InternalCaller>(),
                Some(InternalCaller::Token(token))
                    if matches!(token.kind, TokenKind::Compute | TokenKind::Statement)
            ),
            sent: Sent {
                client: parts.extensions.get::<CallerClient>().map(|c| match c {
                    CallerClient::Console => Client::Console,
                    CallerClient::Cli => Client::Cli,
                    CallerClient::Api => Client::Api,
                }),
                address: parts
                    .extensions
                    .get::<ConnectInfo<SocketAddr>>()
                    .map(|c| c.0.ip()),
                user_agent: parts
                    .headers
                    .get(USER_AGENT)
                    .and_then(|v| v.to_str().ok())
                    .map(Arc::from),
            },
        })
    }
}
pub(crate) type Params = Query<BTreeMap<String, String>>;

/// The caller, with its token's [`Cap`] (none for a caller with its holder's grants).
pub(crate) fn caller(caught: Caught) -> Result<(Caller, Cap), IcebergError> {
    let caller = caught.caller.ok_or(IcebergError::NotAuthorized)?;
    let cap = Cap::new(caught.cap)
        .with_token(caught.token)
        .with_sent(caught.sent)
        .with_run(caught.run);
    Ok((caller, cap))
}

/// The caller's view of the workspace, under its token's cap: a workspace outside the token's limit is one the
/// caller does not see, whatever the gate would answer.
pub(crate) async fn view(
    state: &IcebergState,
    caller: &Caller,
    cap: &Cap,
    workspace_id: uuid::Uuid,
) -> Result<Option<Box<dyn View>>, IcebergError> {
    if !cap.admits(workspace_id) {
        return Ok(None);
    }
    state.gate.view(caller, workspace_id).await
}

pub(crate) fn params(
    raw: Result<Params, QueryRejection>,
) -> Result<BTreeMap<String, String>, IcebergError> {
    raw.map(|Query(q)| q)
        .map_err(|r| IcebergError::BadRequest(r.body_text()))
}

pub(crate) fn path<T>(path: Result<Path<T>, PathRejection>) -> Result<T, IcebergError> {
    path.map(|Path(p)| p)
        .map_err(|r| IcebergError::BadRequest(r.body_text()))
}

pub(crate) fn body<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, IcebergError> {
    body.map(|Json(b)| b)
        .map_err(|r| IcebergError::BadRequest(r.body_text()))
}

pub(crate) fn json(value: impl Serialize) -> Response {
    Json(value).into_response()
}

pub(crate) fn no_content() -> Response {
    StatusCode::NO_CONTENT.into_response()
}

/// A call's workspace transaction, the caller's view and the prefix's catalog, which the caller sees.
pub(crate) struct Scope {
    pub(crate) tx: TenantTx,
    /// The live branch the catalog is seen through, if the prefix names one.
    pub(crate) branch: Option<Branch>,
    pub(crate) view: Box<dyn View>,
    cap: Cap,
    pub(crate) catalog: CatalogRow,
    pub(crate) writer: Writer,
}

/// Opens a call that a branch does not serve: every route but those of [`crate::iceberg::BRANCH_ENDPOINTS`], which use
/// [`open_any`]. So a route that was not written for a branch can never act on the table behind it.
pub(crate) async fn open(
    state: &IcebergState,
    caller: Caller,
    cap: &Cap,
    prefix: &str,
) -> Result<Scope, IcebergError> {
    if Prefix::parse(prefix)?.branch_id.is_some() {
        return Err(IcebergError::NotOffered("this operation through a branch"));
    }
    open_any(state, caller, cap, prefix).await
}

/// Opens a call on a catalog or on a branch of it. [`Scope::table`] finds only what the branch holds; the caller answers
/// the table as the branch has it ([`Scope::held`]).
pub(crate) async fn open_any(
    state: &IcebergState,
    caller: Caller,
    cap: &Cap,
    prefix: &str,
) -> Result<Scope, IcebergError> {
    look(state, caller, cap, &Prefix::parse(prefix)?)
        .await?
        .map_err(|_| IcebergError::NoSuchWarehouse(prefix.to_owned()))
}

/// [`open`] for a call whose refusal is recorded: a workspace or a catalog that the caller does not see leaves the
/// record of `want`.
pub(crate) async fn open_for(
    want: &Want<'_>,
    caller: Caller,
    cap: &Cap,
    prefix: &str,
) -> Result<Scope, IcebergError> {
    if Prefix::parse(prefix)?.branch_id.is_some() {
        return Err(IcebergError::NotOffered("this operation through a branch"));
    }
    open_any_for(want, caller, cap, prefix).await
}

/// [`open_any`], as [`open_for`] is [`open`].
pub(crate) async fn open_any_for(
    want: &Want<'_>,
    caller: Caller,
    cap: &Cap,
    prefix: &str,
) -> Result<Scope, IcebergError> {
    let parsed = Prefix::parse(prefix)?;
    let unseen = match look(want.state, caller, cap, &parsed).await? {
        Ok(scope) => return Ok(scope),
        Err(unseen) => unseen,
    };
    let (tx, table, hidden) = match unseen {
        Unseen::Workspace => hidden_workspace(want.state, &caller, parsed.workspace_id).await?,
        Unseen::Inside(tx, hidden) => (tx, RecordTable::Workspace, hidden),
    };
    let by = trace::By {
        writer: writer(&caller, parsed.workspace_id),
        token: cap.token(),
        sent: cap.sent().clone(),
        support_id: want.support_id,
    };
    let absent = IcebergError::NoSuchWarehouse(prefix.to_owned());
    Err(want.unseen((tx, table), by, hidden, absent).await)
}

/// Why a prefix opened no scope.
enum Unseen {
    /// The caller has no view of the workspace, which may be there or not.
    Workspace,
    /// The catalog, when it is there and hidden; `None` when it, its branch or the workspace is not there.
    Inside(TenantTx, Option<Subject>),
}

/// The scope of a prefix, or why there is none.
async fn look(
    state: &IcebergState,
    caller: Caller,
    cap: &Cap,
    parsed: &Prefix,
) -> Result<Result<Scope, Unseen>, IcebergError> {
    let Some(view) = view(state, &caller, cap, parsed.workspace_id).await? else {
        return Ok(Err(Unseen::Workspace));
    };
    let mut tx = state
        .store
        .workspace(caller.org_id, parsed.workspace_id)
        .await?;
    helpers::open(&mut tx, cap.run()).await?;
    // The prefix holds ids, kept across renames, so it outlives a deleted workspace: its rows (and grants) stay
    // until the purge, and a write must not land in them.
    if !store::workspace_live(&mut tx, parsed.workspace_id).await? {
        return Ok(Err(Unseen::Inside(tx, None)));
    }
    let Some(catalog) = store::catalog_by_id(&mut tx, parsed.catalog_id).await? else {
        return Ok(Err(Unseen::Inside(tx, None)));
    };
    if !view.sees(Object::Catalog(&catalog)) {
        return Ok(Err(Unseen::Inside(tx, Some(Subject::catalog(&catalog)))));
    }
    let branch = match parsed.branch_id {
        Some(id) => {
            let Some(branch) = live_branch(state, &mut tx, &BranchKey::Id(id)).await? else {
                return Ok(Err(Unseen::Inside(tx, None)));
            };
            // As `getConfig` answers: a table branch is a warehouse only in its table's catalog, for a caller who
            // sees it.
            if !shows(&mut tx, &*view, &catalog, &branch).await? {
                return Ok(Err(Unseen::Inside(tx, None)));
            }
            Some(branch)
        }
        None => None,
    };
    Ok(Ok(Scope {
        tx,
        branch,
        view,
        cap: cap.clone(),
        catalog,
        writer: writer(&caller, parsed.workspace_id),
    }))
}

/// Opens the workspace's catalog of `name`, for a route that names a catalog
/// and no prefix. A catalog the caller cannot see is [`IcebergError::NoSuchWarehouse`].
pub(crate) async fn open_named_for(
    want: &Want<'_>,
    caller: Caller,
    cap: &Cap,
    workspace_id: uuid::Uuid,
    name: &str,
) -> Result<Scope, IcebergError> {
    let absent = IcebergError::NoSuchWarehouse(name.to_owned());
    let state = want.state;
    let writer = writer(&caller, workspace_id);
    let (tx, table, hidden) = match view(state, &caller, cap, workspace_id).await? {
        None => hidden_workspace(state, &caller, workspace_id).await?,
        Some(view) => {
            let mut tx = state.store.workspace(caller.org_id, workspace_id).await?;
            let catalog = if store::workspace_live(&mut tx, workspace_id).await? {
                let named = CatalogRef::Named(name.to_owned());
                store::resolve_catalog(&mut tx, &named).await?
            } else {
                None
            };
            let hidden = match catalog {
                Some(catalog) if view.sees(Object::Catalog(&catalog)) => {
                    return Ok(Scope {
                        tx,
                        branch: None,
                        view,
                        cap: cap.clone(),
                        catalog,
                        writer,
                    });
                }
                Some(catalog) => Some(Subject::catalog(&catalog)),
                None => None,
            };
            (tx, RecordTable::Workspace, hidden)
        }
    };
    let by = trace::By {
        writer,
        token: cap.token(),
        sent: cap.sent().clone(),
        support_id: want.support_id,
    };
    Err(want.unseen((tx, table), by, hidden, absent).await)
}

fn writer(caller: &Caller, workspace_id: uuid::Uuid) -> Writer {
    Writer {
        org_id: caller.org_id,
        workspace_id,
        principal: caller.principal_id,
    }
}

/// The workspace `id`, of which the caller has no view: the transaction its record goes in, the record's table, and the
/// workspace itself when it is one of the caller's organization that is not deleted.
async fn hidden_workspace(
    state: &IcebergState,
    caller: &Caller,
    id: uuid::Uuid,
) -> Result<(TenantTx, RecordTable, Option<Subject>), IcebergError> {
    let mut tx = state.store.workspace(caller.org_id, id).await?;
    if let Some((name, live)) = store::workspace_named(&mut tx, caller.org_id, id).await? {
        let hidden = live.then(|| Subject::workspace(id, &name));
        return Ok((tx, RecordTable::Workspace, hidden));
    }
    // No record can be of a workspace that is not the organization's.
    tx.rollback().await?;
    let tx = state.store.organization(caller.org_id).await?;
    Ok((tx, RecordTable::Organization, None))
}

/// What a call wants, for the record of a `404` that hides something.
pub(crate) struct Want<'a> {
    pub(crate) state: &'a IcebergState,
    pub(crate) support_id: &'a str,
    pub(crate) act: Act,
    /// The verb that the call needs on what it asks for.
    pub(crate) verb: Verb,
}

impl Want<'_> {
    /// The `404` `absent`, once the record of `hidden` is committed, or, with nothing hidden, rolled back; or why it
    /// could not be written.
    async fn unseen(
        &self,
        (tx, table): (TenantTx, RecordTable),
        by: trace::By<'_>,
        hidden: Option<Subject>,
        absent: IcebergError,
    ) -> IcebergError {
        let privilege = verb_name(self.verb);
        let now = self.state.clock.now();
        match trace::unseen(tx, table, by, self.act, hidden, privilege, now).await {
            Ok(()) => absent,
            Err(e) => e.into(),
        }
    }
}

/// What a lookup by name found.
pub(crate) enum Found<T> {
    Seen(T),
    /// It is there and the caller does not see it.
    Hidden(Subject),
    Absent,
}

impl<T> Found<T> {
    fn seen(self) -> Option<T> {
        match self {
            Self::Seen(row) => Some(row),
            Self::Hidden(_) | Self::Absent => None,
        }
    }
}

impl Scope {
    /// The token the call was sent with; `None` for a session.
    pub(crate) fn token(&self) -> Option<CallerToken> {
        self.cap.token()
    }

    /// The run of a pipeline that makes the call, if one does.
    pub(crate) fn run(&self) -> Option<&PipelineRun> {
        self.cap.run()
    }

    /// How the call was sent, for its records.
    pub(crate) fn sent(&self) -> Sent {
        self.cap.sent().clone()
    }

    /// The catalog's namespace of the name, when the caller sees it.
    pub(crate) async fn schema(&mut self, namespace: &str) -> Result<SchemaRow, IcebergError> {
        self.look_schema(namespace)
            .await?
            .seen()
            .ok_or_else(|| IcebergError::NoSuchNamespace(namespace.to_owned()))
    }

    async fn look_schema(&mut self, namespace: &str) -> Result<Found<SchemaRow>, IcebergError> {
        let found = store::find_schema(&mut self.tx, self.catalog.id, namespace).await?;
        let catalog = &self.catalog;
        Ok(match found {
            None => Found::Absent,
            Some(schema) => {
                let object = Object::Schema {
                    catalog,
                    schema: &schema,
                };
                if self.view.sees(object) {
                    Found::Seen(schema)
                } else {
                    Found::Hidden(Subject::schema(catalog, &schema))
                }
            }
        })
    }

    /// [`Scope::schema`] for a call whose refusal is recorded. It takes the scope, as [`Scope::refused`] does, and gives
    /// it back with the namespace.
    pub(crate) async fn schema_for(
        mut self,
        want: &Want<'_>,
        namespace: &str,
    ) -> Result<(Self, SchemaRow), IcebergError> {
        let hidden = match self.look_schema(namespace).await? {
            Found::Seen(schema) => return Ok((self, schema)),
            Found::Hidden(subject) => Some(subject),
            Found::Absent => None,
        };
        let absent = IcebergError::NoSuchNamespace(namespace.to_owned());
        Err(self.missing(want, hidden, absent).await)
    }

    /// The `404` `absent` of a call whose refusal is recorded: a `hidden` object leaves its record.
    pub(crate) async fn missing(
        self,
        want: &Want<'_>,
        hidden: Option<Subject>,
        absent: IcebergError,
    ) -> IcebergError {
        let by = self.by(want.support_id);
        want.unseen((self.tx, RecordTable::Workspace), by, hidden, absent)
            .await
    }

    /// What the call's branch holds of the table; `None` without a branch.
    pub(crate) async fn held(
        &mut self,
        table: &TableRow,
    ) -> Result<Option<BranchTable>, IcebergError> {
        match &self.branch {
            Some(branch) => {
                let held = branches::store::on_table(&mut self.tx, branch.id, table.id).await?;
                // [`Scope::table`] found it there in this transaction; a purge may have taken it since.
                Ok(Some(held.ok_or_else(|| {
                    IcebergError::NoSuchTable(table.name.clone())
                })?))
            }
            None => Ok(None),
        }
    }

    /// The namespace's table of the name, when the caller sees it and the call's branch, if there is one, holds it.
    pub(crate) async fn table(
        &mut self,
        schema: &SchemaRow,
        name: &str,
    ) -> Result<TableRow, IcebergError> {
        self.look_table(schema, name)
            .await?
            .seen()
            .ok_or_else(|| no_table(schema, name))
    }

    /// The namespace's table of the name; one that the call's branch does not hold is absent.
    pub(crate) async fn look_table(
        &mut self,
        schema: &SchemaRow,
        name: &str,
    ) -> Result<Found<TableRow>, IcebergError> {
        let Some(table) = store::find_table(&mut self.tx, schema.id, name).await? else {
            return Ok(Found::Absent);
        };
        if let Some(branch) = &self.branch
            && branches::store::on_table(&mut self.tx, branch.id, table.id)
                .await?
                .is_none()
        {
            return Ok(Found::Absent);
        }
        let object = Object::Table {
            catalog: &self.catalog,
            schema,
            table: &table,
        };
        Ok(if self.view.sees(object) {
            Found::Seen(table)
        } else {
            Found::Hidden(Subject::table(&self.catalog, schema, &table))
        })
    }

    /// [`Scope::table`], as [`Scope::schema_for`] is [`Scope::schema`].
    pub(crate) async fn table_for(
        mut self,
        want: &Want<'_>,
        schema: &SchemaRow,
        name: &str,
    ) -> Result<(Self, TableRow), IcebergError> {
        let hidden = match self.look_table(schema, name).await? {
            Found::Seen(table) => return Ok((self, table)),
            Found::Hidden(subject) => Some(subject),
            Found::Absent => None,
        };
        Err(self.missing(want, hidden, no_table(schema, name)).await)
    }

    /// The workspace's permission version the caller's view was read at, for a load's `ETag`.
    pub(crate) fn permission_version(&self) -> i64 {
        self.view.permission_version()
    }

    /// Refuses with `403` unless the caller's token covers `verb` and the caller holds it on `object`.
    pub(crate) fn require(
        &self,
        verb: Verb,
        object: Object<'_>,
        what: &str,
    ) -> Result<(), IcebergError> {
        if !self.cap.covers(verb) {
            return Err(IcebergError::Forbidden(format!(
                "{what} needs {}, which this token's scope does not cover",
                verb_name(verb)
            )));
        }
        if self.view.may(verb, object) {
            Ok(())
        } else {
            Err(IcebergError::Forbidden(format!(
                "{what} needs {} on it",
                verb_name(verb)
            )))
        }
    }
}

/// What a call asks for, for the record of its refusal.
pub(crate) struct Asked {
    pub(crate) act: Act,
    pub(crate) verb: Verb,
    pub(crate) subject: Subject,
}

impl Scope {
    pub(crate) fn by<'a>(&self, support_id: &'a str) -> trace::By<'a> {
        trace::By {
            writer: self.writer,
            token: self.token(),
            sent: self.cap.sent().clone(),
            support_id,
        }
    }

    /// The refusal `refused` of a write, once its record is committed; or why it could not be recorded. It takes the
    /// scope: a refused call reads and writes nothing more.
    pub(crate) async fn refused(
        self,
        state: &IcebergState,
        support_id: &str,
        asked: &Asked,
        refused: IcebergError,
    ) -> IcebergError {
        self.refused_for(state, support_id, asked, &[], refused)
            .await
    }

    /// Refuses `table` when a row filter or a column mask applies to the caller's read of it: the answer would
    /// hand out its files, which no Iceberg client reads through a policy. The record names the policies.
    pub(crate) async fn unpoliced(
        mut self,
        state: &IcebergState,
        caller: &Caller,
        support_id: &str,
        asked: &Asked,
        (schema, table): (&SchemaRow, &TableRow),
    ) -> Result<Self, IcebergError> {
        let object = Object::Table {
            catalog: &self.catalog,
            schema,
            table,
        };
        let workspace = self.writer.workspace_id;
        let policies = state
            .gate
            .policed(&mut self.tx, caller, workspace, object)
            .await?;
        if policies.is_empty() {
            return Ok(self);
        }
        let no = IcebergError::PolicyRequiresEngine(format!("{}.{}", schema.name, table.name));
        Err(self
            .refused_for(state, support_id, asked, &policies, no)
            .await)
    }

    async fn refused_for(
        self,
        state: &IcebergState,
        support_id: &str,
        asked: &Asked,
        policies: &[Uuid],
        refused: IcebergError,
    ) -> IcebergError {
        let by = self.by(support_id);
        let recorded = trace::denied(
            self.tx,
            by,
            asked.act,
            &asked.subject,
            verb_name(asked.verb),
            policies,
            state.clock.now(),
        )
        .await;
        match recorded {
            Ok(()) => refused,
            Err(e) => e.into(),
        }
    }
}

/// The `404` of a table's name in `schema`.
pub(crate) fn no_table(schema: &SchemaRow, name: &str) -> IcebergError {
    IcebergError::NoSuchTable(format!("{}.{name}", schema.name))
}

fn verb_name(verb: Verb) -> &'static str {
    match verb {
        Verb::Use => "USE",
        Verb::Read => "READ",
        Verb::Write => "WRITE",
        Verb::Create(Kind::Schema) => "CREATE SCHEMA",
        Verb::Create(Kind::Table) => "CREATE TABLE",
        Verb::Create(Kind::View) => "CREATE VIEW",
        Verb::Manage => "MANAGE",
    }
}

/// `pageToken` and `pageSize`: the position after which the page starts, in the list's `scope`, and its size.
pub(crate) fn paging(
    query: &BTreeMap<String, String>,
    scope: uuid::Uuid,
) -> Result<(Option<String>, usize), IcebergError> {
    let asked = query
        .get("pageSize")
        .map(|v| v.parse::<i64>())
        .transpose()
        .map_err(|_| IcebergError::BadRequest("`pageSize` is a whole number".into()))?;
    let size = page_size(asked)?;
    let after = query
        .get("pageToken")
        .filter(|t| !t.is_empty())
        .map(|t| PageToken::decode(t, scope))
        .transpose()?
        .map(|t| t.after);
    Ok((after, size))
}

async fn get_config(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    raw: Result<Params, QueryRejection>,
) -> Response {
    let result = config(&state, caught, raw).await;
    state.answer_as(&support_id.to_string(), result)
}

async fn config(
    state: &IcebergState,
    caught: Caught,
    raw: Result<Params, QueryRejection>,
) -> Result<Response, IcebergError> {
    let (caller, cap) = caller(caught)?;
    let query = params(raw)?;
    let text = query.get("warehouse").ok_or_else(|| {
        IcebergError::BadRequest(
            "the `warehouse` parameter names the catalog: `<workspace>/<catalog>`".into(),
        )
    })?;
    let absent = || IcebergError::NoSuchWarehouse(text.clone());
    let (workspace, branch, catalog) = match Warehouse::parse(text)? {
        Warehouse::Catalog { workspace, catalog } => (workspace, None, catalog),
        Warehouse::Branch {
            workspace,
            branch,
            catalog,
        } => (workspace, Some(branch), catalog),
        // No share is served before.
        Warehouse::Share(_) => return Err(absent()),
    };
    let mut root = state.store.organization(caller.org_id).await?;
    let lookup = store::resolve_workspace(&mut root, &workspace).await?;
    root.commit().await?;
    let workspace_id = match lookup {
        store::WorkspaceLookup::Absent => return Err(absent()),
        store::WorkspaceLookup::Renamed { id, name } => {
            // Only a caller who sees the workspace learns its new name.
            if view(state, &caller, &cap, id).await?.is_none() {
                return Err(absent());
            }
            let asked = text.split_once('/').map_or("", |(_, c)| c);
            let through = branch.map_or_else(String::new, |b| format!("@{}", b.as_str()));
            return Err(IcebergError::WarehouseRenamed {
                old: text.clone(),
                new: format!("{name}{through}/{asked}"),
            });
        }
        store::WorkspaceLookup::Live { id } => id,
    };
    let view = view(state, &caller, &cap, workspace_id)
        .await?
        .ok_or_else(absent)?;
    let mut tx = state.store.workspace(caller.org_id, workspace_id).await?;
    let found = store::resolve_catalog(&mut tx, &catalog)
        .await?
        .filter(|c| view.sees(Object::Catalog(c)))
        .ok_or_else(absent)?;
    let branch_id = match branch {
        Some(name) => {
            let branch = live_branch(state, &mut tx, &BranchKey::Name(name))
                .await?
                .ok_or_else(absent)?;
            if !shows(&mut tx, &*view, &found, &branch).await? {
                return Err(absent());
            }
            Some(branch.id)
        }
        None => None,
    };
    tx.commit().await?;
    Ok(json(crate::iceberg::config(Prefix {
        workspace_id,
        catalog_id: found.id,
        branch_id,
    })))
}

/// The branch `key` names, while it is live and not past its end: the sweep discards an expired one only later. This
/// reads `platformd`'s clock; for a commit the swap is the authority, comparing with the database's clock.
async fn live_branch(
    state: &IcebergState,
    tx: &mut TenantTx,
    key: &BranchKey,
) -> Result<Option<Branch>, IcebergError> {
    let now = state.clock.now();
    Ok(branches::store::find(tx, key)
        .await?
        .filter(|b| b.state == BranchState::Live && b.expires_at > now))
}

/// Whether `catalog` has something of the branch to show. A workspace branch covers every catalog; a table branch only
/// its table's, for a caller who sees the table, so a name tells nothing of a branch of a hidden table.
async fn shows(
    tx: &mut TenantTx,
    view: &dyn View,
    catalog: &CatalogRow,
    branch: &Branch,
) -> Result<bool, IcebergError> {
    let BranchScope::Table { table_id } = branch.scope else {
        return Ok(true);
    };
    let Some([_, schema, _]) = branch.table.as_ref().map(|t| &t.names) else {
        return Ok(false);
    };
    let Some(table) = store::table_by_id(tx, table_id).await? else {
        return Ok(false);
    };
    Ok(store::find_schema(tx, catalog.id, schema)
        .await?
        .filter(|schema| schema.id == table.schema_id)
        .is_some_and(|schema| {
            view.sees(Object::Table {
                catalog,
                schema: &schema,
                table: &table,
            })
        }))
}

async fn list_namespaces(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    prefix: Result<Path<String>, PathRejection>,
    raw: Result<Params, QueryRejection>,
) -> Response {
    let result = async {
        let (caller, cap) = caller(caught)?;
        let mut scope = open_any(&state, caller, &cap, &path(prefix)?).await?;
        let query = params(raw)?;
        if let Some(parent) = query.get("parent").filter(|p| !p.is_empty()) {
            // One level: a namespace has no children, but an absent parent is still absent.
            let name = existing_namespace(parent)?;
            scope.schema(&name).await?;
            return Ok(json(ListNamespacesResponse {
                next_page_token: None,
                namespaces: Vec::new(),
            }));
        }
        let (after, size) = paging(&query, scope.catalog.id)?;
        let catalog = &scope.catalog;
        let view = &scope.view;
        let page = store::list_schemas(
            &mut scope.tx,
            catalog.id,
            after.clone(),
            size,
            &view.children(Object::Catalog(catalog)),
            &|schema| view.sees(Object::Schema { catalog, schema }),
        )
        .await?;
        if page.truncated {
            state.truncated("namespaces", catalog.id, support_id);
        }
        Ok(json(ListNamespacesResponse {
            next_page_token: page.next,
            namespaces: page.items.into_iter().map(|s| vec![s.name]).collect(),
        }))
    }
    .await;
    state.answer_as(&support_id.to_string(), result)
}

async fn create_namespace(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    prefix: Result<Path<String>, PathRejection>,
    request: Result<Json<CreateNamespaceRequest>, JsonRejection>,
) -> Response {
    let support_id = support_id.to_string();
    let result = async {
        let (caller, cap) = caller(caught)?;
        let want = Want {
            state: &state,
            support_id: &support_id,
            act: Act::CreateSchema,
            verb: Verb::Create(Kind::Schema),
        };
        let mut scope = open_for(&want, caller, &cap, &path(prefix)?).await?;
        let request = body(request)?;
        let name = namespace_from_levels(&request.namespace)?;
        if let Err(no) = scope.require(
            Verb::Create(Kind::Schema),
            Object::Catalog(&scope.catalog),
            "creating a namespace in this catalog",
        ) {
            let asked = Asked {
                act: Act::CreateSchema,
                verb: Verb::Create(Kind::Schema),
                subject: Subject::catalog(&scope.catalog),
            };
            return Err(scope.refused(&state, &support_id, &asked, no).await);
        }
        let row = store::create_schema(
            &mut scope.tx,
            scope.writer,
            &scope.catalog,
            &name,
            request.properties,
        )
        .await?;
        let version = store::schema_version(&mut scope.tx, row.id).await?;
        let by = scope.by(&support_id);
        trace::done(
            &mut scope.tx,
            by,
            Act::CreateSchema,
            &Subject::schema(&scope.catalog, &row),
            version,
            &[],
        )
        .await?;
        scope.tx.commit().await?;
        Ok(json(NamespaceResponse {
            namespace: vec![row.name],
            properties: row.properties,
        }))
    }
    .await;
    state.answer_as(&support_id, result)
}

async fn load_namespace(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segments: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let result = async {
        let (caller, cap) = caller(caught)?;
        let (prefix, namespace) = path(segments)?;
        let mut scope = open_any(&state, caller, &cap, &prefix).await?;
        let schema = scope.schema(&existing_namespace(&namespace)?).await?;
        Ok(json(NamespaceResponse {
            namespace: vec![schema.name],
            properties: schema.properties,
        }))
    }
    .await;
    state.answer_as(&support_id.to_string(), result)
}

async fn namespace_exists(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segments: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let result = async {
        let (caller, cap) = caller(caught)?;
        let (prefix, namespace) = path(segments)?;
        let mut scope = open_any(&state, caller, &cap, &prefix).await?;
        scope.schema(&existing_namespace(&namespace)?).await?;
        Ok(no_content())
    }
    .await;
    state.answer_as(&support_id.to_string(), result)
}

async fn drop_namespace(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segments: Result<Path<(String, String)>, PathRejection>,
) -> Response {
    let support_id = support_id.to_string();
    let result = async {
        let (caller, cap) = caller(caught)?;
        let (prefix, namespace) = path(segments)?;
        let want = Want {
            state: &state,
            support_id: &support_id,
            act: Act::DropSchema,
            verb: Verb::Manage,
        };
        let scope = open_for(&want, caller, &cap, &prefix).await?;
        let namespace = existing_namespace(&namespace)?;
        let (mut scope, schema) = scope.schema_for(&want, &namespace).await?;
        if let Err(no) = scope.require(
            Verb::Manage,
            Object::Schema {
                catalog: &scope.catalog,
                schema: &schema,
            },
            "dropping this namespace",
        ) {
            let asked = Asked {
                act: Act::DropSchema,
                verb: Verb::Manage,
                subject: Subject::schema(&scope.catalog, &schema),
            };
            return Err(scope.refused(&state, &support_id, &asked, no).await);
        }
        if schema.personal_of.is_some() {
            return Err(IcebergError::Forbidden(
                "A person's own schema is never dropped.".to_owned(),
            ));
        }
        let version = store::drop_schema(
            &mut scope.tx,
            scope.writer,
            &scope.catalog,
            &schema,
            state.trash_micros,
        )
        .await?;
        let by = scope.by(&support_id);
        trace::done(
            &mut scope.tx,
            by,
            Act::DropSchema,
            &Subject::schema(&scope.catalog, &schema),
            version,
            &[("in_trash", true.into())],
        )
        .await?;
        scope.tx.commit().await?;
        Ok(no_content())
    }
    .await;
    state.answer_as(&support_id, result)
}

async fn update_properties(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segments: Result<Path<(String, String)>, PathRejection>,
    request: Result<Json<UpdateNamespacePropertiesRequest>, JsonRejection>,
) -> Response {
    let support_id = support_id.to_string();
    let result = async {
        let (caller, cap) = caller(caught)?;
        let (prefix, namespace) = path(segments)?;
        let want = Want {
            state: &state,
            support_id: &support_id,
            act: Act::UpdateSchema,
            verb: Verb::Manage,
        };
        let scope = open_for(&want, caller, &cap, &prefix).await?;
        let namespace = existing_namespace(&namespace)?;
        let (mut scope, schema) = scope.schema_for(&want, &namespace).await?;
        let request = body(request)?;
        if let Err(no) = scope.require(
            Verb::Manage,
            Object::Schema {
                catalog: &scope.catalog,
                schema: &schema,
            },
            "changing this namespace's properties",
        ) {
            let asked = Asked {
                act: Act::UpdateSchema,
                verb: Verb::Manage,
                subject: Subject::schema(&scope.catalog, &schema),
            };
            return Err(scope.refused(&state, &support_id, &asked, no).await);
        }
        let answer = store::update_schema_properties(
            &mut scope.tx,
            &scope.catalog,
            &schema,
            request.updates,
            request.removals,
        )
        .await?;
        let version = store::schema_version(&mut scope.tx, schema.id).await?;
        let by = scope.by(&support_id);
        trace::done(
            &mut scope.tx,
            by,
            Act::UpdateSchema,
            &Subject::schema(&scope.catalog, &schema),
            version,
            &[
                ("properties_set", answer.updated.len().into()),
                ("properties_removed", answer.removed.len().into()),
            ],
        )
        .await?;
        scope.tx.commit().await?;
        Ok(json(answer))
    }
    .await;
    state.answer_as(&support_id, result)
}

async fn list_tables(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segments: Result<Path<(String, String)>, PathRejection>,
    raw: Result<Params, QueryRejection>,
) -> Response {
    let result = async {
        let (caller, cap) = caller(caught)?;
        let (prefix, namespace) = path(segments)?;
        let query = params(raw)?;
        let mut scope = open_any(&state, caller, &cap, &prefix).await?;
        let schema = scope.schema(&existing_namespace(&namespace)?).await?;
        let (after, size) = paging(&query, schema.id)?;
        let branch = scope.branch.as_ref().map(|b| b.id);
        let catalog = &scope.catalog;
        let view = &scope.view;
        let page = store::list_tables(
            &mut scope.tx,
            schema.id,
            branch,
            after.clone(),
            size,
            &view.children(Object::Schema {
                catalog,
                schema: &schema,
            }),
            &|table| {
                view.sees(Object::Table {
                    catalog,
                    schema: &schema,
                    table,
                })
            },
        )
        .await?;
        if page.truncated {
            state.truncated("tables", schema.id, support_id);
        }
        Ok(json(ListTablesResponse {
            next_page_token: page.next,
            identifiers: page
                .items
                .into_iter()
                .map(|t| TableIdentifier {
                    namespace: vec![schema.name.clone()],
                    name: t.name,
                })
                .collect(),
        }))
    }
    .await;
    state.answer_as(&support_id.to_string(), result)
}

async fn table_exists(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segments: Result<Path<(String, String, String)>, PathRejection>,
) -> Response {
    let result = async {
        let (caller, cap) = caller(caught)?;
        let (prefix, namespace, table) = path(segments)?;
        let mut scope = open_any(&state, caller, &cap, &prefix).await?;
        let schema = scope
            .schema(&namespace_of_table(&namespace, &table)?)
            .await?;
        scope.table(&schema, &table).await?;
        Ok(no_content())
    }
    .await;
    state.answer_as(&support_id.to_string(), result)
}

async fn drop_table(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segments: Result<Path<(String, String, String)>, PathRejection>,
) -> Response {
    // `purgeRequested` is accepted and purges nothing: a managed table goes to the trash, an external one loses
    // only its row (SK3 finding 2).
    let support_id = support_id.to_string();
    let result = async {
        let (caller, cap) = caller(caught)?;
        let (prefix, namespace, name) = path(segments)?;
        let want = Want {
            state: &state,
            support_id: &support_id,
            act: Act::DropTable,
            verb: Verb::Manage,
        };
        let scope = open_for(&want, caller, &cap, &prefix).await?;
        let namespace = namespace_of_table(&namespace, &name)?;
        let (scope, schema) = scope.schema_for(&want, &namespace).await?;
        let (mut scope, table) = scope.table_for(&want, &schema, &name).await?;
        if let Err(no) = scope.require(
            Verb::Manage,
            Object::Table {
                catalog: &scope.catalog,
                schema: &schema,
                table: &table,
            },
            "dropping this table",
        ) {
            let asked = Asked {
                act: Act::DropTable,
                verb: Verb::Manage,
                subject: Subject::table(&scope.catalog, &schema, &table),
            };
            return Err(scope.refused(&state, &support_id, &asked, no).await);
        }
        let version = store::drop_table(
            &mut scope.tx,
            &state.trash,
            scope.writer,
            &scope.catalog,
            &table,
            state.trash_micros,
        )
        .await?;
        let by = scope.by(&support_id);
        trace::done(
            &mut scope.tx,
            by,
            Act::DropTable,
            &Subject::table(&scope.catalog, &schema, &table),
            version,
            &[("in_trash", table.managed.into())],
        )
        .await?;
        scope.tx.commit().await?;
        Ok(no_content())
    }
    .await;
    state.answer_as(&support_id, result)
}

async fn rename_table(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    prefix: Result<Path<String>, PathRejection>,
    request: Result<Json<RenameTableRequest>, JsonRejection>,
) -> Response {
    let support_id = support_id.to_string();
    let result = async {
        let (caller, cap) = caller(caught)?;
        let want = Want {
            state: &state,
            support_id: &support_id,
            act: Act::RenameTable,
            verb: Verb::Manage,
        };
        let scope = open_for(&want, caller, &cap, &path(prefix)?).await?;
        let request = body(request)?;
        let source = levels_of_table(&request.source.namespace, &request.source.name)?;
        let (scope, from) = scope.schema_for(&want, &source).await?;
        let (scope, table) = scope.table_for(&want, &from, &request.source.name).await?;
        if let Err(no) = scope.require(
            Verb::Manage,
            Object::Table {
                catalog: &scope.catalog,
                schema: &from,
                table: &table,
            },
            "renaming this table",
        ) {
            let asked = Asked {
                act: Act::RenameTable,
                verb: Verb::Manage,
                subject: Subject::table(&scope.catalog, &from, &table),
            };
            return Err(scope.refused(&state, &support_id, &asked, no).await);
        }
        let want = Want {
            verb: Verb::Create(Kind::Table),
            ..want
        };
        let destination = namespace_from_levels(&request.destination.namespace)?;
        let (mut scope, to) = scope.schema_for(&want, &destination).await?;
        if let Err(no) = scope.require(
            Verb::Create(Kind::Table),
            Object::Schema {
                catalog: &scope.catalog,
                schema: &to,
            },
            "moving a table into this namespace",
        ) {
            let asked = Asked {
                act: Act::RenameTable,
                verb: Verb::Create(Kind::Table),
                subject: Subject::schema(&scope.catalog, &to),
            };
            return Err(scope.refused(&state, &support_id, &asked, no).await);
        }
        let version = store::rename_table(
            &mut scope.tx,
            &scope.catalog,
            &table,
            &to,
            &request.destination.name,
        )
        .await?;
        let name = Name::new(NameLevel::Object, &request.destination.name)?;
        let by = scope.by(&support_id);
        trace::done(
            &mut scope.tx,
            by,
            Act::RenameTable,
            &Subject::table(&scope.catalog, &from, &table),
            version,
            &[(
                "new_name",
                trace::table_name(&scope.catalog, &to, &name.name).into(),
            )],
        )
        .await?;
        scope.tx.commit().await?;
        Ok(no_content())
    }
    .await;
    state.answer_as(&support_id, result)
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, PoisonError};

    use krishiv_platform_types::ErrorCode;
    use tracing_subscriber::layer::SubscriberExt as _;

    use super::*;

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// An object store that did not answer is a `409` `CommitFailedException`, and still a server failure: the
    /// default failure log writes it at `error`, not as a refusal.
    #[test]
    fn a_store_failure_below_500_is_logged_at_error() {
        let out = Buffer::default();
        let subscriber = tracing_subscriber::registry()
            .with(krishiv_platform_telemetry::JsonLines::new(out.clone()));
        tracing::subscriber::with_default(subscriber, || {
            (frame_failure_log())(&ErrorLine {
                support_id: "0123456789abcdef0123456789abcdef".to_owned(),
                status: 409,
                code: "CommitFailedException",
                cause: "CommitFailedException: object store: <text, 9 bytes>".into(),
                ..ErrorLine::default()
            });
        });
        let text = String::from_utf8_lossy(&out.0.lock().unwrap_or_else(PoisonError::into_inner))
            .into_owned();
        assert_eq!(text.lines().count(), 1, "{text}");
        for part in [
            r#""level":"error""#,
            r#""msg":"a request failed inside the server""#,
            r#""status":409"#,
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
        assert!(!text.contains("refused"), "{text}");
    }

    #[tokio::test]
    async fn a_frame_error_is_the_specifications_body_with_the_frames_id() -> Result<(), String> {
        let id = new_support_id();
        let sentence = |code| ApiError::new(code, "a sentence");
        for (error, kind) in [
            (
                sentence(ErrorCode::Unauthenticated),
                "NotAuthorizedException",
            ),
            (sentence(ErrorCode::PermissionDenied), "ForbiddenException"),
            (sentence(ErrorCode::NotFound), "NotFoundException"),
            (
                sentence(ErrorCode::Unavailable),
                "ServiceUnavailableException",
            ),
            (sentence(ErrorCode::Internal), "ServiceFailureException"),
            (ApiError::method_not_allowed(), "BadRequestException"),
        ] {
            let response = frame_error(&error, id);
            assert_eq!(response.status().as_u16(), error.status(), "{kind}");
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .map_err(|e| e.to_string())?;
            let body: ErrorResponse = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            assert_eq!(body.error.kind, kind);
            assert_eq!(body.error.code, error.status());
            assert_eq!(body.error.message, error.message());
            assert_eq!(body.error.support_id, id.to_string());
            assert_eq!(body.error.krishiv_error_class, None);
        }
        Ok(())
    }
}
