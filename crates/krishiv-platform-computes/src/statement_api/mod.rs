// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The temporary statement routes (task HQ1-1 slice 2): run, state, one JSON page of the result, cancel.
//! Removed with [`crate::statements`] when a branch of the statement API lands.
//!
//! **What a call does:** the authentication layer has put the [`Caller`] in the request (none is `401`), and the
//! router's access check has decided `USE` on the path's workspace (every route, `WORKSPACE_USE`); the run
//! route resolves the compute by name, asks [`StatementAccess::run`] for `RUN` on it (hidden means absent: `404`;
//! denied `403`), commits the row `pending` ([`crate::statements::insert`]; a repeat finds it), then runs the start
//! gate, whose refusal ends a row that names no member with the refusal's class and a fixed text, so a
//! repeat answers it (a row with a member may have run and is answered as it is; and a repeat past the window's
//! edge, one submit's bound before its end, asks no gate and submits nothing). Then it hands the submit to a task
//! of its own, which submits at once to a serving
//! member or waits for the start (polling [`crate::statements::waiting_for_start`], no write a poll) and ends the
//! row `KRISHIV_STATEMENT_NOT_RUN`, or with the start queue's class, before the resubmit window closes ([`crate::statements::not_run`]). The task
//! outlives the request, so the console's `wait_timeout: 0` answers the id at once; it keeps the text in memory
//! only, so a replica that dies before the submit leaves a row with no member, which the housekeeping ends
//! `NOT_RUN`. The other routes read only the caller's own rows (another person's id is `404`).
//!
//! **`Idempotency-Key`:** the frame's middleware reserves it (a second request while the first runs is `409`); the
//! route never commits it there, so the middleware frees it after the answer and a repeat reaches the route, where
//! the row is the key's record (and submit again with the same ids inside the window, unless its session may write:
//! **a statement that may have been sent in a writing session is never sent again**, only followed; another request
//! `422 idempotency_mismatch`). A run without the header gets a fresh key: it can never be repeated.
//!
//! **No rows are kept**: a page goes from the engine to the answer; the row keeps the cursor. The engine's
//! message is answered and never put on the row (`EngineFailure::message`; `query_errors` keeps it for the query
//! record); one of a submit the engine refused is also held in
//! this process's memory for some minutes, because the engine keeps nothing of it and the console's run does not
//! wait.
//!
//! **The engine:** [`ConnectEngine`] is [`StatementEngine`] over Spark Connect (Flight SQL mints the operation
//! ids itself, so it cannot repeat or reattach under the row's ids; `krishiv-platform-engine-client`).
//! [`EngineReattach`] is the housekeeping's [`Reattach`](crate::statements::Reattach) over the same engine.
//!
//! **Not here yet** (later slices of HQ1-1): Arrow IPC pages (and [`ConnectEngine`]'s `page`), `:estimate`, `:complete`, the `statement.state` event.
//! `platformd` mounts these routes once its [`StatementAccess`] exists over the decision function (ID1-6).

mod alerts;
mod budget_stop;
mod connect;
mod cursor;
mod definite;
mod download;
mod engine;
mod housekeeping;
mod load;
mod mcp;
mod one_query;
mod params;
mod read;
mod refusals;
mod rows;
mod run;
mod session_mode;
mod start_row;
mod starts;
mod task_output;
mod task_sessions;
mod turns;
mod wire;

use std::sync::Arc;
use std::time::Duration;

use axum::extract::FromRef;
use axum::extract::rejection::PathRejection;
use axum::{Extension, extract::Path};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, CallerSession, CallerToken, Credential, HttpError, Method,
    MountError, QueryKind, QueryParam, RouteEntry,
    openapi::{Answer, Doc, schema},
    store_cause,
};
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, StatementId, WorkspaceId};
use serde_json::Value;
use uuid::Uuid;

pub use budget_stop::BudgetStops;
pub use connect::{ConnectEngine, KEEP_EVERY, PAGE_RESPONSE_BUDGET, PAGE_WAIT, POLL, TlsSource};
pub use download::{NO_COLUMNS, START_GONE, TOO_LARGE};
pub use engine::{
    ActAs, AgentQuery, CANCEL_CALL, CONSOLE_PAGE, CancelAnswer, Column, EngineFailure, NoAnswer,
    PAGE_CALL, Page, PageLimits, PageRead, Progress, Queried, RELEASE_CALL, SUBMIT_CALL,
    StatementEngine, StatementSigner, Submission, Submitted, Target,
};
pub use housekeeping::EngineReattach;
pub use load::{
    LOAD_START_MAX, LoadEnd, LoadPlace, TableLoad, load_place, load_submitted, run_load,
};
pub use mcp::{McpRefused, McpRows, McpStatement, ReadFor, run_read_only};
pub use one_query::is_one_query;
pub use read::{
    CANCELLED, NOT_FINISHED, PAGE_GONE, TYPE_NOT_SHOWN, load_page, share_page, share_source,
};
#[cfg(feature = "bench")]
#[doc(hidden)]
pub use rows::convert_all;
pub use rows::{ResultTypes, STORED_TYPES_MAX};
pub use session_mode::{
    ENGINE_NOT_READ_ONLY, ENGINE_NOT_READ_ONLY_MESSAGE, ERROR_LOST, NO_PATH_GRANT_MESSAGE,
    NOT_BY_NAME, NOT_BY_NAME_MESSAGE, READ_ONLY, READ_ONLY_MESSAGE, READ_ONLY_POSITION_MESSAGE,
    RIGHTS_GROUP, STATEMENT_GROUPS, WRITE_GROUPS, groups, rights_group, session_groups,
};
pub use starts::KRISHIV_COMPUTE_NOT_FOUND;
pub use task_sessions::{
    ConnectSessions, GraphAnswer, GraphText, RUN_AS_NOT_ALLOWED, TASK_COMPUTE_GONE,
};
pub use wire::{
    DownloadFormat, ResultColumn, ResultLimits, ResultPage, ResultQuery, RunRequest, StateQuery,
    StatementBody, StatementFailure, StatementPosition, StoppedByBudget, WireState,
};

use crate::admission::Admission;
use crate::start::Outside;
use crate::statements::{
    self, MEMBER_LOST, NOT_RUN, OUTCOME_UNKNOWN, Owner, ROW_TOO_LARGE, Statement, StatementState,
};

/// A wait's longest (`wait_timeout`, HQ4).
pub const MAX_WAIT_SECONDS: u32 = 30;

/// The run route's wait when the request names none (HQ4).
pub const DEFAULT_RUN_WAIT_SECONDS: u32 = 10;

/// A wait is cut here, inside the frame's 30 s request deadline, so the answer is the route's and not the
/// deadline's.
pub const WAIT_CAP: Duration = Duration::from_secs(25);

/// How often a waiting call reads its row again (the route table's "at most 1 a second").
pub const ROW_POLL: Duration = Duration::from_secs(1);

/// How often the submit task asks whether the compute it waits on serves.
pub const START_POLL: Duration = Duration::from_secs(1);

/// The longest page token taken (a token is the engine's cursor, as the last page answered it).
pub const MAX_PAGE_TOKEN: usize = 1024;

/// The ended statements of one person on one compute whose sessions are kept, so their results can be read again.
///
/// A result exists only in its engine session, so a session cannot be released when the result was read and still
/// serve a second read (a reload, a dashboard, a notebook). The engine allows 100 sessions a person
/// (`krishiv.connect.maxSessionsPerPrincipal`), so the last used results are kept and older ones, read or not, are
/// released before the next statement is submitted. The rest of the 100 is for running statements and job tasks,
/// whose sessions end with their task ([`ConnectSessions`]).
pub const KEPT_RESULTS: i64 = 50;

/// The caller's `RUN` on a compute, as the access checker answers.
#[derive(Debug, Clone, PartialEq)]
pub enum RunDecision {
    /// The caller holds `RUN` on the compute.
    Allowed {
        /// The caller's statements may write, under its own grants: a workspace operator or admin, never an agent.
        may_write: bool,
    },
    /// The caller does not see the compute (or its workspace): answered as absent.
    Hidden,
    /// The caller sees the compute but lacks `RUN`: the checker's chain.
    Denied {
        /// Why (the access checker's chain).
        chain: Value,
    },
}

/// Who writes the audit record when [`StatementAccess::run_again`] refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalRecord {
    /// The decision does, with its answer: nothing else records the statement's end.
    Decision,
    /// The caller does, as the one record of its call: the decision writes none.
    Caller,
}

/// A refusal of a statement or a load that waited for its compute.
#[derive(Debug)]
pub struct RefusedAgain {
    /// The answer.
    pub answer: ApiError,
    /// Why, as its audit record says it.
    pub reason: &'static str,
    /// The access checker's chain, when it has one.
    pub chain: Option<Value>,
}

/// What a statement or a load was allowed by besides its owner's `RUN`, as its request had it. All of it can end while
/// the compute starts ([`StatementAccess::still_rests`]). The default names nothing, as for an alert's query.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestsOn {
    /// The API token the request came with.
    pub token: Option<CallerToken>,
    /// The browser session the request came with.
    pub session: Option<CallerSession>,
    /// The agent's call that the statement answers.
    pub agent: Option<AgentCall>,
    /// The volume whose file a load reads.
    pub volume: Option<Uuid>,
}

impl RestsOn {
    /// Whether there is nothing to ask again.
    #[must_use]
    pub const fn is_nothing(&self) -> bool {
        self.token.is_none()
            && self.session.is_none()
            && self.agent.is_none()
            && self.volume.is_none()
    }
}

/// The tool call of an agent that a statement answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCall {
    /// The `jti` of the agent's token.
    pub jti: String,
    /// The client the token was given to.
    pub client_id: String,
    /// The tool's name.
    pub tool: &'static str,
}

/// What the statement routes ask outside the compute manager: the decision function (identity's, a module crate
/// this one never depends on), the catalog's name key, and the start gate's outside causes. `platformd` implements
/// it; the tests over a fixed list.
pub trait StatementAccess: Send + Sync {
    /// The key a compute name is unique by.
    fn name_key(&self, name: &str) -> String;

    /// The caller's `RUN` on the compute. A [`RunDecision::Denied`] answer has been recorded (the `compute.run`
    /// `denied` audit record, with what `recorder` holds of the request); when it cannot
    /// be, the answer is an `unavailable` error. A [`RunDecision::Hidden`] one has not: the route's access check
    /// records it, and a caller with no route records it with [`Self::record_hidden`].
    fn run<'a>(
        &'a self,
        caller: &'a Caller,
        recorder: &'a Recorder,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>>;

    /// Records the refusal of a [`RunDecision::Hidden`] answer that no route's access check records, as a `denied`
    /// one is; when it cannot be, the answer is an `unavailable` error.
    fn record_hidden<'a>(
        &'a self,
        caller: &'a Caller,
        recorder: &'a Recorder,
        workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<(), ApiError>>;

    /// The `RUN` of a row's owner on the compute, and whether its statements may write, as they are now: for a statement
    /// that waited for its compute after [`Self::run`] allowed it. With [`RefusalRecord::Decision`] a refusal,
    /// [`RunDecision::Hidden`] too, has been recorded as [`Self::run`] records a denied one; when it cannot be, the
    /// answer is an `unavailable` error.
    fn run_again<'a>(
        &'a self,
        owner: &'a Owner,
        compute_id: Uuid,
        record: RefusalRecord,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>>;

    /// Whether what the request was allowed by besides `RUN` still holds, for a statement or a load that waited for its
    /// compute: `None` when it does, else the refusal to answer. With [`RefusalRecord::Decision`] the refusal has been
    /// recorded; when it cannot be, the answer is an `unavailable` error.
    fn still_rests<'a>(
        &'a self,
        owner: &'a Owner,
        compute_id: Uuid,
        rests: &'a RestsOn,
        record: RefusalRecord,
    ) -> BoxFuture<'a, Result<Option<RefusedAgain>, ApiError>>;

    /// Records a refusal that was decided already, with its `reason` and `chain`, whatever holds by now: of an agent's
    /// call that [`Self::run_again`] or [`Self::still_rests`] answered with [`RefusalRecord::Caller`], when the caller
    /// did not come to record it, and of an append whose owner may run but not write any more. The record names the
    /// compute, so it is not for a load's volume.
    fn record_refusal<'a>(
        &'a self,
        owner: &'a Owner,
        compute_id: Uuid,
        reason: &'static str,
        chain: Option<&'a Value>,
    ) -> BoxFuture<'a, Result<(), ApiError>>;

    /// The start gate's outside causes for the organization: the admin run state, the
    /// certificate, the operations workspace.
    fn outside(&self, org_id: Uuid) -> BoxFuture<'_, Result<Outside, ApiError>>;
}

/// What the routes share.
#[derive(Clone)]
pub struct StatementApi {
    /// The store.
    pub store: Store,
    /// The access checker's side.
    pub access: Arc<dyn StatementAccess>,
    /// The members' engines.
    pub engine: Arc<dyn StatementEngine>,
    /// The clock of decisions (the window, the expiry).
    pub clock: Arc<dyn Clock>,
    /// [`START_POLL`]; shorter in tests.
    pub start_poll: Duration,
    /// [`ROW_POLL`]; shorter in tests.
    pub row_poll: Duration,
    /// The messages of the statements the engine refused; shared by the clones.
    refusals: Arc<refusals::Refusals>,
    /// Which task takes a pending row to its submit; shared by the clones.
    turns: Arc<turns::Turns>,
    /// The install's bounds and waits of the queue of starts; the defaults unless the mount sets them.
    pub admission: Admission,
    /// Counts the starts the full queue refused; its own registry unless the mount sets `serve`'s.
    pub metrics: Arc<Metrics>,
}

impl std::fmt::Debug for StatementApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatementApi")
            .field("store", &self.store)
            .field("clock", &self.clock)
            .field("start_poll", &self.start_poll)
            .field("row_poll", &self.row_poll)
            .finish_non_exhaustive()
    }
}

impl StatementApi {
    /// The routes' state with the default polls.
    #[must_use]
    pub fn new(
        store: Store,
        access: Arc<dyn StatementAccess>,
        engine: Arc<dyn StatementEngine>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store,
            access,
            engine,
            clock,
            start_poll: START_POLL,
            row_poll: ROW_POLL,
            refusals: Arc::default(),
            turns: Arc::default(),
            admission: Admission::default(),
            metrics: Arc::default(),
        }
    }
}

/// What the router's access check decides before every statement route (the api crate's
/// [`krishiv_platform_api::access::AccessCheck`] reads only the path, as its operations routes do): `use` on the path's
/// workspace. The finer decisions need what the path does not name, so the handlers make them after it: `RUN` on
/// the compute the body names ([`StatementAccess::run`]) and, for a statement, its own person only (anyone else
/// `404`, which is not a verb of the access model).
const WORKSPACE_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// The audit action of a statement run: `RUN` on the compute (a data decision's `<object_kind>.<privilege>`).
pub const RUN_ACTION: &str = "compute.run";

/// `POST /api/v1/w/{ws}/statements`. Its record is `compute.run`, written for a refusal only (`403`, by the
/// [`StatementAccess`] in the decision's transaction): an allowed run is a data access, recorded as its
/// `query_history` row, not in the audit log.
/// The registry of actions says so too (`AuditRecords::DeniedOnly`).
pub static RUN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/statements",
    WORKSPACE_USE,
    Audit::Action(RUN_ACTION),
)
.phase(1)
.records_own_denials()
.preview()
.cost(1, 8)
.doc(Doc {
    operation_id: "run_statement",
    summary: "Runs a statement on a compute, starting it when stopped (temporary: the statements API replaces it).",
    request: Some(schema::<RunRequest>),
    answers: &[Answer::json(
        200,
        "The statement, as it is when the wait ends.",
        schema::<StatementBody>,
    )],
});

/// `GET /api/v1/w/{ws}/statements/{statement}`.
pub static STATE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/statements/{statement}",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.preview()
.cost(1, 4)
.query(&[QueryParam {
    name: "wait_timeout",
    description: "How long to wait for a running statement to end, in seconds.",
    required: false,
    kind: QueryKind::Integer {
        minimum: 0,
        maximum: MAX_WAIT_SECONDS,
        default: 0,
    },
}])
.doc(Doc {
    operation_id: "get_statement",
    summary: "The statement's state; waits up to `wait_timeout` seconds for a running one to end (temporary: the statements API replaces it).",
    request: None,
    answers: &[Answer::json(200, "The statement.", schema::<StatementBody>)],
});

/// `GET /api/v1/w/{ws}/statements/{statement}/result`: a page, or with `download` the whole result as a file. Only
/// the file is recorded.
pub static RESULT: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/statements/{statement}/result",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.preview()
.cost(1, 3)
.query(&[QueryParam::optional(
    "page_token",
    "The previous page's `next_page_token`; none for the first page.",
), QueryParam::optional_one_of(
    "download",
    "Answers the whole result as one file instead of a page; not together with `page_token`.",
    &["csv", "parquet"],
)])
.audited_with("download", &["csv", "parquet"], "result.download")
.doc(Doc {
    operation_id: "get_statement_result",
    summary: "One page of a succeeded statement's result, or the whole result as a file, read from its compute and never kept (temporary: the statements API replaces it).",
    request: None,
    answers: &[
        Answer::json(200, "The page.", schema::<ResultPage>),
        Answer::bytes(200, "With `download=csv`, the file.", "text/csv"),
        Answer::bytes(200, "With `download=parquet`, the file.", "application/vnd.apache.parquet"),
    ],
});

/// `GET /api/v1/w/{ws}/table-loads/{operation}/preview`: here because its rows are a statement's.
pub static LOAD_PREVIEW: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/table-loads/{operation}/preview",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.preview()
.cost(1, 3)
.query(&[QueryParam::optional(
    "page_token",
    "The previous page's `next_page_token`; none for the first page.",
)])
.doc(Doc {
    operation_id: "get_table_load_preview",
    summary: "One page of the rows of the caller's own table-load preview, read from its compute and never kept.",
    request: None,
    answers: &[Answer::json(200, "The page.", schema::<ResultPage>)],
});

/// `POST /api/v1/w/{ws}/statements/{statement}:cancel`.
pub static CANCEL: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/statements/{statement}:cancel",
    WORKSPACE_USE,
    Audit::Action("query.cancel"),
)
.phase(1)
.preview()
.cost(1, 3)
.doc(Doc {
    operation_id: "cancel_statement",
    summary: "Cancels the statement; a statement that has ended is answered as it is (temporary: the statements API replaces it).",
    request: None,
    answers: &[Answer::json(200, "The statement.", schema::<StatementBody>)],
});

/// The routes' entries, for the route table `platformd` assembles.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&RUN, &STATE, &RESULT, &CANCEL]
}

/// The table loads' own entry, for an install whose files the engine can read; mounted by [`mount_load_preview`].
#[must_use]
pub fn load_entries() -> Vec<&'static RouteEntry> {
    vec![&LOAD_PREVIEW]
}

/// Mounts [`load_entries`].
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_load_preview<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    StatementApi: FromRef<S>,
{
    router.mount(&LOAD_PREVIEW, read::load_preview)
}

/// Mounts the routes on a router whose state gives a [`StatementApi`].
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    StatementApi: FromRef<S>,
{
    router
        .mount(&RUN, run::run)?
        .mount(&STATE, read::state)?
        .mount(&RESULT, read::result)?
        .mount(&CANCEL, read::cancel)
}

type Caught = Option<Extension<Caller>>;

fn caller(caught: Caught) -> Result<Caller, HttpError> {
    caught.map(|Extension(c)| c).ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Sign in to run queries.",
        ))
    })
}

fn invalid(message: impl Into<String>) -> HttpError {
    HttpError(ApiError::new(ErrorCode::InvalidRequest, message))
}

/// A store's failure as `500 internal`, its cause without the store's text.
fn store_internal(error: StoreError) -> HttpError {
    internal(store_cause(&error))
}

fn internal(cause: impl Into<Cause>) -> HttpError {
    HttpError(
        ApiError::new(ErrorCode::Internal, "This did not finish. Try again. If it keeps happening, send the support id to your admin.").with_cause(cause),
    )
}

fn workspace(text: &str) -> Result<Uuid, HttpError> {
    text.parse::<WorkspaceId>()
        .map(|w| w.as_uuid())
        .map_err(|e| invalid(e.to_string()))
}

fn statement_id(text: &str) -> Result<Uuid, HttpError> {
    text.parse::<StatementId>()
        .map(|s| s.as_uuid())
        .map_err(|e| invalid(e.to_string()))
}

/// The `{ws}` and `{statement}` of a statement's path, and the caller as the rows' owner.
fn statement_path(
    caught: Caught,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<(Owner, Uuid), HttpError> {
    let caller = caller(caught)?;
    let Path((ws, id)) = path.map_err(|r| invalid(r.body_text()))?;
    let owner = Owner {
        org_id: caller.org_id,
        workspace_id: workspace(&ws)?,
        principal: caller.principal_id,
    };
    Ok((owner, statement_id(&id)?))
}

/// A `wait_timeout` as a duration: 0 to [`MAX_WAIT_SECONDS`], cut at [`WAIT_CAP`].
fn wait(seconds: Option<u32>, default: u32) -> Result<Duration, HttpError> {
    let seconds = seconds.unwrap_or(default);
    if seconds > MAX_WAIT_SECONDS {
        return Err(invalid(format!(
            "wait_timeout is 0 to {MAX_WAIT_SECONDS} seconds."
        )));
    }
    Ok(Duration::from_secs(u64::from(seconds)).min(WAIT_CAP))
}

/// The platform's fixed sentence for a stored failure whose engine message is not at hand.
fn fixed_message(class: &str, error: Option<&Value>) -> String {
    if let Some(m) = error.and_then(|e| e.get("message")).and_then(Value::as_str) {
        return m.to_owned();
    }
    match class {
        OUTCOME_UNKNOWN => {
            "The statement was submitted and may have run: check its effect before running it \
                            again."
                .to_owned()
        }
        NOT_RUN => statements::NOT_RUN_MESSAGE.to_owned(),
        // The row does not say whether the text or the request's `catalog` or `schema` was refused.
        READ_ONLY => format!(
            "{READ_ONLY_MESSAGE} If the request had a `catalog` or a `schema`, that may be the cause. \
             {READ_ONLY_POSITION_MESSAGE}"
        ),
        NOT_BY_NAME => NOT_BY_NAME_MESSAGE.to_owned(),
        ENGINE_NOT_READ_ONLY => ENGINE_NOT_READ_ONLY_MESSAGE.to_owned(),
        MEMBER_LOST => "The compute member that ran the statement is gone.".to_owned(),
        ROW_TOO_LARGE => {
            "A row of the result is larger than the console reads; read it through a notebook or \
                          a client of the compute."
                .to_owned()
        }
        _ => "The statement failed on its compute; its message is no longer available.".to_owned(),
    }
}

/// The answer's error of a `failed` row: its class, SQLSTATE and position, and `message` when the engine's is at hand.
fn failure(s: &Statement, message: Option<String>) -> Option<StatementFailure> {
    if s.state != StatementState::Failed {
        return None;
    }
    let class = s.error_class.clone().unwrap_or_default();
    let sqlstate = s
        .error
        .as_ref()
        .and_then(|e| e.get("sqlstate"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let offset = |key: &str| {
        let value = s.error.as_ref()?.get(key)?.as_u64()?;
        u32::try_from(value).ok()
    };
    let position = offset("start")
        .zip(offset("stop"))
        .filter(|(start, stop)| start <= stop)
        .map(|(start, stop)| StatementPosition { start, stop });
    let message = message.unwrap_or_else(|| fixed_message(&class, s.error.as_ref()));
    Some(StatementFailure {
        class,
        sqlstate,
        position,
        message,
    })
}

const fn wire_state(state: StatementState) -> WireState {
    match state {
        StatementState::Pending => WireState::Pending,
        StatementState::Running => WireState::Running,
        StatementState::Succeeded => WireState::Succeeded,
        // A console row is never `not_started` (the table refuses it); the routes read console rows only.
        StatementState::Failed | StatementState::NotStarted => WireState::Failed,
        StatementState::Cancelled => WireState::Cancelled,
    }
}

/// What a route learned beyond the row: the engine's message of a failure, the result's row count.
#[derive(Debug, Default)]
struct Live {
    message: Option<String>,
    row_count: Option<u64>,
}

fn body(s: &Statement, compute: &str, live: Live) -> StatementBody {
    StatementBody {
        id: StatementId::from_uuid(s.id).to_string(),
        state: wire_state(s.state),
        compute: compute.to_owned(),
        submitted_at: s.created_at.to_string(),
        started_at: s.submitted_at.map(|t| t.to_string()),
        finished_at: s.finished_at.map(|t| t.to_string()),
        row_count: live.row_count,
        error: failure(s, live.message),
        stopped_by_budget: stopped_by_budget(s),
    }
}

/// The budget that stopped `s`, by its name and month and never by its id. A mark on a statement that is still open
/// is not its end yet.
fn stopped_by_budget(s: &Statement) -> Option<StoppedByBudget> {
    if s.state != StatementState::Cancelled {
        return None;
    }
    let detail = s.cancel_detail.as_ref()?;
    let text = |key: &str| Some(detail.get(key)?.as_str()?.to_owned());
    Some(StoppedByBudget {
        name: text("name")?,
        month: text("month")?,
    })
}

#[cfg(test)]
mod tests {
    use krishiv_platform_api::access::capped;
    use krishiv_platform_api::{CapScope, TokenCap};
    use krishiv_platform_engine_client::SessionMode;

    use super::*;
    use crate::statements::Origin;

    // A row read after its engine's message is gone: the whole text, as a person reads it.
    #[test]
    fn a_stored_read_only_refusal_names_both_causes() {
        assert_eq!(
            fixed_message(READ_ONLY, None),
            "This statement ran in a session that only reads tables by name. Reading a file path, writing, creating \
             or dropping objects, SET and temporary views are refused. Writing needs a request without `read_only`, \
             the role operator or admin in the workspace, the scope write when a token is used, and a compute whose \
             engine takes writes: restart a compute that was started before the last upgrade. Each statement runs in \
             a session of its own, so a setting or a temporary view would not last to the next statement. If the \
             request had a \
             `catalog` or a `schema`, that may be the cause. The compute's engine version takes no `catalog` or \
             `schema` with a statement. Leave both out, and name each table in full: catalog.schema.table."
        );
        let kept = serde_json::json!({ "message": "kept" });
        assert_eq!(fixed_message(READ_ONLY, Some(&kept)), "kept");
        assert_eq!(fixed_message(NOT_BY_NAME, None), NOT_BY_NAME_MESSAGE);
    }

    #[test]
    fn a_budgets_stop_answers_its_name_and_month_and_never_its_id() {
        let detail =
            serde_json::json!({ "id": "bud_1", "name": "Whole workspace", "month": "2026-12" });
        let mut s = statement(StatementState::Cancelled, Some(detail));
        let stopped = stopped_by_budget(&s);
        assert_eq!(
            serde_json::to_value(&stopped).ok(),
            Some(serde_json::json!({ "name": "Whole workspace", "month": "2026-12" }))
        );
        // The mark comes before the engine's answer: until the statement has ended by it, it says nothing.
        for state in [
            StatementState::Running,
            StatementState::Succeeded,
            StatementState::Failed,
        ] {
            s.state = state;
            assert_eq!(stopped_by_budget(&s), None, "{state:?}");
        }
        assert_eq!(
            stopped_by_budget(&statement(StatementState::Cancelled, None)),
            None
        );
    }

    fn statement(state: StatementState, cancel_detail: Option<serde_json::Value>) -> Statement {
        let at = jiff::Timestamp::UNIX_EPOCH;
        Statement {
            org_id: Uuid::nil(),
            workspace_id: Uuid::nil(),
            id: Uuid::nil(),
            owner_principal: Uuid::nil(),
            origin: Origin::Console,
            compute_id: Uuid::nil(),
            member_id: None,
            session_id: Uuid::nil(),
            operation_id: Uuid::nil(),
            mode: SessionMode::Read,
            engine_handle: None,
            page_cursor: None,
            result_types: None,
            state,
            error_class: None,
            error: None,
            cancel_detail,
            created_at: at,
            submitted_at: None,
            finished_at: None,
            expires_at: at,
        }
    }

    // The token rule knows the run and the cancel by their audit actions: a renamed action would shut out every token
    // without the scope `write`.
    #[test]
    fn a_token_of_every_scope_passes_the_gate_of_every_statement_route() {
        for scope in [CapScope::Read, CapScope::Run, CapScope::Write] {
            let cap = TokenCap {
                scope,
                workspaces: Arc::from([]),
            };
            for entry in entries() {
                let refused = capped(&cap, entry, "use", "workspace", &[]);
                assert!(refused.is_none(), "{scope:?} on {}", entry.path);
            }
        }
    }
}
