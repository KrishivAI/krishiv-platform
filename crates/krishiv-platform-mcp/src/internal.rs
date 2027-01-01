// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd`'s half of `run_query` in phase 1 (AO1-4): the program-internal entry `POST
//! /internal/v1/mcp/statements` and its handler. The MCP role calls it with its program certificate (on one
//! machine, the socket peer), naming the principal, the OAuth client and the token's `jti` of the token it
//! verified; it never forwards the token.
//!
//! The handler, in this order: the caller kind is checked by the frame ([`STATEMENTS`]'s callers); the arguments (a
//! non-finite `max_seconds`, an empty id); the live `mcp_token_ids` row of that `jti`, client, principal and
//! workspace ([`McpTokenRows`], identity), else `404 not_found` (hidden means absent, [`Object::CheckedByHandler`]);
//! the secret matcher again (the role refused already; a second role must not skip it); the compute, named or the
//! default ([`StatementComputes::resolve`]); `RUN` on it ([`StatementComputes::may_run`]); the statement in the
//! read-only Flight SQL session (ON-E1, [`StatementComputes::run`], HQ1-1's runner); the text rendering here; one
//! audit record `mcp_statement.run` ([`StatementAudit`]) whenever the token check passed, also for a refusal and for
//! a call the role gave up on (`cancelled`). No row is kept.
//!
//! This crate stays without the store: the three traits are implemented by `platformd` from the identity,
//! access, compute and records modules.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Extension;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use krishiv_platform_http::internal::{CallerKind, InternalCaller, Object, Program};
use krishiv_platform_http::openapi::{Answer, Doc, schema};
use krishiv_platform_http::{ApiJson, Audit, ErrorLine, HttpError, Listener, Method, RouteEntry};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PrincipalRef};
use serde::Serialize;
use tokio::sync::oneshot;

use crate::activity::McpActivity;
use crate::errors::{
    NO_COMPUTE, TOKEN_NOT_LIVE, invalid_argument, new_support_id, secret_in_argument,
};
use crate::proposals::McpProposals;
use crate::reads::McpReads;
use crate::secret::find_secret;
use crate::statement::{StatementForm, StatementRequest, StatementText};

/// The MCP role's name, on both programs that may run it (ARCH-CHANGE-1).
pub const MCP_ROLE: &str = "platform-mcp";

/// The audit action of one statement.
pub const AUDIT_ACTION: &str = "mcp_statement.run";

/// Most rows of an answer when the caller names fewer or none (the engine MCP's `DEFAULT_MAX_ROWS`).
pub const DEFAULT_MAX_ROWS: u64 = 1000;
/// Most bytes of an answer's table (the engine MCP's `DEFAULT_MAX_BYTES`).
pub const DEFAULT_MAX_BYTES: u64 = 200_000;
/// Most seconds a statement runs (the engine MCP's `DEFAULT_MAX_SECONDS`).
pub const DEFAULT_MAX_SECONDS: f64 = 30.0;
/// Most characters of one cell (the engine MCP's `DEFAULT_MAX_CELL_CHARS`).
pub const MAX_CELL_CHARS: usize = 500;

/// The statement's body limit: a statement and its ids (the engine MCP reads no larger statement either).
const BODY_LIMIT: usize = 256 * 1024;

/// The callers: the role in the data plane (ARCH-CHANGE-1, the container `--all-in-one` starts) and the role of
/// `platformd` itself (`--only platform-mcp`).
pub(crate) const CALLERS: &[CallerKind] = &[
    CallerKind::Program {
        program: Program::Dataplane,
        role: Some(MCP_ROLE),
    },
    CallerKind::Program {
        program: Program::Platformd,
        role: Some(MCP_ROLE),
    },
];

static ANSWERS: &[Answer] = &[Answer::json(
    200,
    "The rows as text; cuts said in words. For reading, not parsing.",
    schema::<StatementText>,
)];

/// The route's deadline: past the frame's 30 seconds, because a statement that runs into [`DEFAULT_MAX_SECONDS`]
/// still answers the rows it has.
const STATEMENT_DEADLINE: Duration = Duration::from_secs(45);

/// `POST /internal/v1/mcp/statements`.
pub static STATEMENTS: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/mcp/statements",
    Listener::ProgramInternal,
    CALLERS,
    Object::CheckedByHandler(
        "the principal, client and jti the platform MCP verified hold a live mcp_token_ids row of the workspace",
    ),
    Audit::Action(AUDIT_ACTION),
)
.body_limit(BODY_LIMIT)
.deadline(STATEMENT_DEADLINE)
.phase(1)
.doc(Doc {
    operation_id: "mcp_run_statement",
    summary: "Runs one read-only statement for the platform MCP's run_query as the verified principal.",
    request: Some(schema::<StatementRequest>),
    answers: ANSWERS,
});

/// The entries of this module, for `platformd`'s table.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &STATEMENTS,
        &crate::reads::READS,
        &crate::activity::ACTIVITY,
        &crate::proposals::PROPOSALS,
    ]
}

/// A future the backends return.
pub type BackendFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ApiError>> + Send + 'a>>;

/// The identity module's `mcp_token_ids`.
pub trait McpTokenRows: Send + Sync + 'static {
    /// Whether `jti` is a live row (issued, not revoked, not expired) of `client_id`, `principal`, `workspace_id`
    /// and `org_id`, all four compared.
    fn live<'a>(&'a self, request: &'a StatementRequest) -> BackendFuture<'a, bool>;
}

/// The compute a statement runs on, as [`StatementComputes::resolve`] found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputeRef {
    /// Its id (`cmp_…`), for the audit record.
    pub id: String,
}

/// The caps of one statement: the caller's, never above the defaults.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StatementCaps {
    /// Most rows.
    pub max_rows: u64,
    /// Most bytes of the rendered table.
    pub max_bytes: u64,
    /// Most seconds, starting the compute included.
    pub max_seconds: f64,
}

impl StatementCaps {
    /// The caps of `request`: each the smaller of the caller's and the default.
    ///
    /// # Errors
    /// `invalid_request` for a `max_seconds` that is not finite and positive, or a `max_rows` or `max_bytes` of 0.
    pub fn of(request: &StatementRequest) -> Result<Self, ApiError> {
        let max_seconds = match request.max_seconds {
            None => DEFAULT_MAX_SECONDS,
            Some(s) if s.is_finite() && s > 0.0 => s.min(DEFAULT_MAX_SECONDS),
            Some(_) => {
                return Err(invalid_argument(
                    "`max_seconds` must be positive".to_owned(),
                ));
            }
        };
        if request.max_rows == Some(0) || request.max_bytes == Some(0) {
            // An answer that can hold nothing is not run.
            return Err(invalid_argument(
                "`max_rows` and `max_bytes` must be positive".to_owned(),
            ));
        }
        Ok(Self {
            max_rows: request
                .max_rows
                .map_or(DEFAULT_MAX_ROWS, |n| n.min(DEFAULT_MAX_ROWS)),
            max_bytes: request
                .max_bytes
                .map_or(DEFAULT_MAX_BYTES, |n| n.min(DEFAULT_MAX_BYTES)),
            max_seconds,
        })
    }
}

/// What the read-only session gave back. Its `Debug` prints counts only.
#[derive(Clone, PartialEq, Eq)]
pub struct StatementRows {
    /// The engine's query id, for the audit record.
    pub query_id: String,
    /// The column names.
    pub columns: Vec<String>,
    /// At most `max_rows` rows of cells as text (`None`: SQL `NULL`), one cell a column.
    pub rows: Vec<Vec<Option<String>>>,
    /// More rows followed the last one given.
    pub more: bool,
    /// The read stopped because the rows reached `max_bytes`: `rows` is what came before.
    pub bytes_cut: bool,
    /// `max_seconds` ended while rows were still coming: `rows` is what came before.
    pub timed_out: bool,
}

impl fmt::Debug for StatementRows {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StatementRows")
            .field("query_id", &self.query_id)
            .field("columns", &self.columns.len())
            .field("rows", &self.rows.len())
            .field("more", &self.more)
            .field("bytes_cut", &self.bytes_cut)
            .field("timed_out", &self.timed_out)
            .finish()
    }
}

/// The compute manager, the access module and the statement runner (HQ1-1), as this route needs them.
pub trait StatementComputes: Send + Sync + 'static {
    /// The compute: `request.compute` (an id or a name of the workspace), else the agent's
    /// `default_compute_id`, else the workspace's `default_mcp_compute_id`.
    ///
    /// # Errors
    /// `KRISHIV_MCP_NO_COMPUTE` ([`no_compute`]) with none set; `404 not_found` for a named compute the
    /// principal may not see.
    fn resolve<'a>(&'a self, request: &'a StatementRequest) -> BackendFuture<'a, ComputeRef>;

    /// `Ok` when `request.principal` holds `RUN` on `compute`, which [`StatementComputes::resolve`] gave for the
    /// same request.
    ///
    /// # Errors
    /// `403 permission_denied` with its chain, which goes into the statement's audit record; `404 not_found` for a
    /// compute the principal may not see.
    fn may_run<'a>(
        &'a self,
        request: &'a StatementRequest,
        compute: &'a ComputeRef,
    ) -> BackendFuture<'a, ()>;

    /// Runs `sql` on `compute` in ON-E1's read-only Spark Connect session as `request.principal`, within `caps`:
    /// at most `caps.max_rows` rows, stopping at `caps.max_seconds`.
    ///
    /// # Errors
    /// `KRISHIV_MCP_STATEMENT_NOT_ALLOWED` for a statement the read-only session refuses;
    /// `KRISHIV_MCP_COMPUTE_STARTING` when the compute is still starting at `max_seconds`; an engine error with
    /// its class.
    fn run<'a>(
        &'a self,
        request: &'a StatementRequest,
        compute: &'a ComputeRef,
        caps: StatementCaps,
    ) -> BackendFuture<'a, StatementRows>;
}

/// How a statement ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StatementOutcome {
    /// Rows came back.
    Succeeded,
    /// The engine or the compute failed.
    Failed,
    /// A policy, a grant or the read-only session refused it.
    Refused,
    /// The role went away before the end, or the statement's time was up before its first rows.
    Cancelled,
}

/// One `mcp_statement.run` record: never the statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementRecord {
    /// The organization.
    pub org_id: String,
    /// The workspace.
    pub workspace_id: String,
    /// The actor.
    pub principal: PrincipalRef,
    /// The OAuth client.
    pub client_id: String,
    /// The token's `jti`.
    pub jti: String,
    /// The compute, once resolved.
    pub compute_id: Option<String>,
    /// The engine's query id, once the statement ran.
    pub query_id: Option<String>,
    /// How it ended.
    pub outcome: StatementOutcome,
    /// Why it did not succeed: the answer's error class, else its code (`refused` and `failed` only).
    pub reason_class: Option<String>,
    /// The chain of the access decision that refused it (`refused` for a missing grant only).
    pub chain: Option<serde_json::Value>,
}

/// The records module's audit write.
pub trait StatementAudit: Send + Sync + 'static {
    /// Writes `record`.
    ///
    /// # Errors
    /// The store's error.
    fn record(&self, record: StatementRecord) -> BackendFuture<'_, ()>;
}

/// Where a record write that no answer carries any more is logged (the role went away, or the write was the
/// detached one of a cancel): an [`ErrorLine`], as the frame logs a handler's cause.
pub type LostWriteLog = Arc<dyn Fn(&ErrorLine) + Send + Sync>;

/// The route's state: the three backends.
#[derive(Clone)]
pub struct StatementBackends {
    pub(crate) tokens: Arc<dyn McpTokenRows>,
    pub(crate) reads: Option<Arc<dyn McpReads>>,
    pub(crate) activity: Option<Arc<dyn McpActivity>>,
    pub(crate) proposals: Option<Arc<dyn McpProposals>>,
    computes: Arc<dyn StatementComputes>,
    audit: Arc<dyn StatementAudit>,
    lost_writes: LostWriteLog,
}

impl fmt::Debug for StatementBackends {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StatementBackends")
    }
}

impl StatementBackends {
    /// The backends.
    #[must_use]
    pub fn new(
        tokens: Arc<dyn McpTokenRows>,
        computes: Arc<dyn StatementComputes>,
        audit: Arc<dyn StatementAudit>,
    ) -> Self {
        Self {
            tokens,
            reads: None,
            activity: None,
            proposals: None,
            computes,
            audit,
            lost_writes: frame_lost_write_log(),
        }
    }

    /// Answers the read tools with `reads`. Without it [`READS`](crate::reads::READS) answers `not_found`.
    #[must_use]
    pub fn with_reads(mut self, reads: Arc<dyn McpReads>) -> Self {
        self.reads = Some(reads);
        self
    }

    /// Keeps the delivered `agent_activity` rows in `activity`. Without it
    /// [`ACTIVITY`](crate::activity::ACTIVITY) answers `not_found`.
    #[must_use]
    pub fn with_activity(mut self, activity: Arc<dyn McpActivity>) -> Self {
        self.activity = Some(activity);
        self
    }

    /// Files `propose_change` calls with `proposals`. Without it [`PROPOSALS`](crate::proposals::PROPOSALS) answers
    /// `not_found`.
    #[must_use]
    pub fn with_proposals(mut self, proposals: Arc<dyn McpProposals>) -> Self {
        self.proposals = Some(proposals);
        self
    }

    /// Logs a lost record write with `log` instead of the frame's log.
    #[must_use]
    pub fn with_lost_write_log(mut self, log: LostWriteLog) -> Self {
        self.lost_writes = log;
        self
    }
}

/// The default [`LostWriteLog`]: a line of the program's log format, always at `error` (`ErrorLog::lost_record`:
/// the line carries the audit write's error, which may be below `500`), written on the calling thread. Not on a
/// spawned task: a runtime that is shutting down runs none, and shutdown is when the in-flight records are dropped
/// and a write is most likely to fail, so the line would go when it matters most.
fn frame_lost_write_log() -> LostWriteLog {
    let log = krishiv_platform_http::ErrorLog::lost_record();
    Arc::new(move |line| log.write(line))
}

/// `KRISHIV_MCP_NO_COMPUTE`, naming both ways to set one.
#[must_use]
pub fn no_compute() -> ApiError {
    ApiError::new(
        ErrorCode::InvalidRequest,
        "No compute is set for this agent: add `/c/<compute>` to the MCP address, or set the workspace's \
         default MCP compute in its settings.",
    )
    .with_class(NO_COMPUTE, None)
}

/// Writes the record once: at [`Pending::end`], or when the handler's future is dropped first (the role closed
/// the connection: `cancelled`; a backend panicked: `failed`).
///
/// Each write runs in its own task, so a drop of the handler's future while the store is slow cannot stop it: the
/// statement ran, and each end owes one record. A write's error that no answer carries any more goes to the
/// [`LostWriteLog`].
struct Pending {
    audit: Arc<dyn StatementAudit>,
    lost_writes: LostWriteLog,
    record: Option<StatementRecord>,
}

impl Pending {
    fn new(backends: &StatementBackends, request: &StatementRequest) -> Self {
        Self {
            audit: Arc::clone(&backends.audit),
            lost_writes: Arc::clone(&backends.lost_writes),
            record: Some(StatementRecord {
                org_id: request.org_id.clone(),
                workspace_id: request.workspace_id.clone(),
                principal: request.principal.clone(),
                client_id: request.client_id.clone(),
                jti: request.jti.clone(),
                compute_id: None,
                query_id: None,
                outcome: StatementOutcome::Cancelled,
                reason_class: None,
                chain: None,
            }),
        }
    }

    fn compute(&mut self, compute: &ComputeRef) {
        if let Some(r) = &mut self.record {
            r.compute_id = Some(compute.id.clone());
        }
    }

    async fn end(
        mut self,
        outcome: StatementOutcome,
        query_id: Option<String>,
        reason_class: Option<String>,
        chain: Option<serde_json::Value>,
    ) -> Result<(), ApiError> {
        let Some(mut record) = self.record.take() else {
            return Ok(());
        };
        record.outcome = outcome;
        record.query_id = query_id;
        record.reason_class = reason_class;
        record.chain = chain;
        let not_written = |cause: &'static str| {
            ApiError::new(
                ErrorCode::Internal,
                "The statement's audit record was not written.",
            )
            .with_cause(cause)
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return Err(not_written("no runtime for the audit write"));
        };
        let written = spawn_write(&self.audit, &self.lost_writes, record, &runtime);
        match written.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(unread)) => Err(unread.take()),
            Err(_) => Err(not_written("the audit write task ended without an answer")),
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(mut record) = self.record.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            if std::thread::panicking() {
                record.outcome = StatementOutcome::Failed;
            }
            // Nobody waits for this answer: a failure goes to the log.
            drop(spawn_write(
                &self.audit,
                &self.lost_writes,
                record,
                &runtime,
            ));
        }
    }
}

/// A write's error on its way to the handler. Unless the handler takes it ([`Unread::take`]), dropping it logs the
/// lost record: the receiver was gone before the send, or the handler's future was dropped after the send and
/// before it read the answer (a successful send is not a receipt).
struct Unread {
    error: Option<ApiError>,
    ids: Cause,
    log: LostWriteLog,
}

impl Unread {
    /// The error, now the handler's to report: dropping `self` afterwards logs nothing.
    fn take(mut self) -> ApiError {
        self.error.take().unwrap_or_else(|| {
            ApiError::new(
                ErrorCode::Internal,
                "The statement's audit record was not written.",
            )
        })
    }
}

impl Drop for Unread {
    fn drop(&mut self) {
        if let Some(error) = self.error.take() {
            (self.log)(&ErrorLine {
                support_id: new_support_id().to_string(),
                status: error.status(),
                code: error.code().as_str(),
                cause: Cause::new(AUDIT_ACTION)
                    .words(" record lost (")
                    .cause(&self.ids)
                    .words("): ")
                    .cause(&described(&error)),
                ..ErrorLine::default()
            });
        }
    }
}

/// Starts the write of `record` in its own task and gives its answer; an error that the handler never reads goes
/// to `log` instead ([`Unread`]).
fn spawn_write(
    audit: &Arc<dyn StatementAudit>,
    log: &LostWriteLog,
    record: StatementRecord,
    runtime: &tokio::runtime::Handle,
) -> oneshot::Receiver<Result<(), Unread>> {
    let (answer, written) = oneshot::channel();
    let audit = Arc::clone(audit);
    let log = Arc::clone(log);
    // The ids of a lost record: an operator can restore its row (the record has no statement text).
    let ids = Cause::new("org ")
        .plain(&record.org_id)
        .words(", workspace ")
        .plain(&record.workspace_id)
        .words(", jti ")
        .plain(&record.jti)
        .words(", query ")
        .plain(record.query_id.as_deref().unwrap_or("none"));
    drop(runtime.spawn(async move {
        let result = audit.record(record).await.map_err(|error| Unread {
            error: Some(error),
            ids,
            log,
        });
        // A refused send hands the answer back; dropping it logs an error nobody will read.
        drop(answer.send(result));
    }));
    written
}

/// An error's code and, when it kept one, its cause.
fn described(error: &ApiError) -> Cause {
    let code = Cause::new("").words(error.code().as_str());
    match error.cause() {
        Some(cause) => code.words(" (").cause(cause).words(")"),
        None => code,
    }
}

/// The outcome of a refusal or a failure, by its code: a policy, grant, argument or limit refusal is `refused`
/// (`rate_limited` and `quota_exceeded` are the codes of `KRISHIV_AGENT_LIMIT_EXCEEDED`), anything else
/// `failed`.
fn outcome_of(error: &ApiError) -> StatementOutcome {
    match error.code() {
        ErrorCode::InvalidRequest
        | ErrorCode::PermissionDenied
        | ErrorCode::NotFound
        | ErrorCode::RateLimited
        | ErrorCode::QuotaExceeded => StatementOutcome::Refused,
        _ => StatementOutcome::Failed,
    }
}

/// The chain of a `permission_denied`: only its answer's form holds it.
fn chain_of(error: &ApiError) -> Option<serde_json::Value> {
    if error.code() != ErrorCode::PermissionDenied {
        return None;
    }
    error.clone().into_envelope(new_support_id()).error.chain
}

/// The handler of [`STATEMENTS`]; mount it with [`StatementBackends`] as its state.
pub async fn run_statement(
    State(backends): State<StatementBackends>,
    Extension(caller): Extension<InternalCaller>,
    ApiJson(request): ApiJson<StatementRequest>,
) -> Response {
    match answer(&backends, &caller, &request).await {
        Ok(text) => ApiJson(text).into_response(),
        Err(error) => HttpError(error).into_response(),
    }
}

async fn answer(
    backends: &StatementBackends,
    caller: &InternalCaller,
    request: &StatementRequest,
) -> Result<StatementText, ApiError> {
    if !matches!(caller, InternalCaller::Program(_)) {
        // The frame admits programs only; a second wall for a table that lists another kind by mistake.
        return Err(ApiError::not_found().with_cause("not a program caller"));
    }
    let empty = [
        ("org_id", &request.org_id),
        ("workspace_id", &request.workspace_id),
        ("client_id", &request.client_id),
        ("jti", &request.jti),
        ("principal.id", &request.principal.id),
    ]
    .into_iter()
    .find(|(_, v)| v.is_empty());
    if let Some((field, _)) = empty {
        return Err(invalid_argument(format!("`{field}` must not be empty")));
    }
    let caps = StatementCaps::of(request)?;
    if !backends.tokens.live(request).await? {
        return Err(ApiError::not_found()
            .with_class(TOKEN_NOT_LIVE, None)
            .with_cause("no live mcp_token_ids row for the jti the role named"));
    }
    let mut pending = Pending::new(backends, request);
    match statement(backends, request, caps, &mut pending).await {
        Ok((text, query_id, outcome)) => {
            // Rows without their record are not given: the record is the onboarding step and the audit trail.
            pending.end(outcome, Some(query_id), None, None).await?;
            Ok(text)
        }
        Err(error) => {
            // The refusal stands whatever the write does; its failure is the cause of the log line only.
            let reason = error
                .class()
                .map_or_else(|| error.code().as_str().to_owned(), str::to_owned);
            let chain = chain_of(&error);
            match pending
                .end(outcome_of(&error), None, Some(reason), chain)
                .await
            {
                Ok(()) => Err(error),
                Err(write) => Err(with_lost_write(error, &write)),
            }
        }
    }
}

/// `error` with the failed write added to its cause: both stay in the log line.
fn with_lost_write(error: ApiError, write: &ApiError) -> ApiError {
    let lost = Cause::new("audit write failed: ").cause(&described(write));
    let cause = match error.cause() {
        Some(first) => first.clone().words("; ").cause(&lost),
        None => lost,
    };
    error.with_cause(cause)
}

async fn statement(
    backends: &StatementBackends,
    request: &StatementRequest,
    caps: StatementCaps,
    pending: &mut Pending,
) -> Result<(StatementText, String, StatementOutcome), ApiError> {
    if let Some(kind) = find_secret(&request.sql) {
        return Err(secret_in_argument("sql", kind, None));
    }
    let compute = backends.computes.resolve(request).await?;
    let allowed = backends.computes.may_run(request, &compute).await;
    // The record names the compute once the caller may see it: a hidden one leaves the record of an absent one.
    if !matches!(&allowed, Err(e) if e.code() == ErrorCode::NotFound) {
        pending.compute(&compute);
    }
    allowed?;
    let started = Instant::now();
    let rows = backends.computes.run(request, &compute, caps).await?;
    let (text, result) = match request.form {
        None => (render(&rows, caps), None),
        Some(form) => {
            let result = result_shape(&rows, started);
            let text = match form {
                // A plan is read whole: no cell cap, and its line breaks stay.
                StatementForm::Explain | StatementForm::ExplainAnalyze => plan_text(&rows),
                StatementForm::Sample => render(&rows, caps),
            };
            (text, Some(result))
        }
    };
    // No column is known when the time was up before the engine's first answer: nothing came back, so this is not
    // a query that ran (the onboarding counts those).
    let outcome = if rows.timed_out && rows.columns.is_empty() {
        StatementOutcome::Cancelled
    } else {
        StatementOutcome::Succeeded
    };
    Ok((StatementText { text, result }, rows.query_id, outcome))
}

/// The lines of a plan: the engine gives it in one column.
fn plan_text(rows: &StatementRows) -> String {
    let lines: Vec<&str> = rows
        .rows
        .iter()
        .flatten()
        .filter_map(Option::as_deref)
        .collect();
    let mut text = lines.join("\n");
    if rows.more || rows.bytes_cut || rows.timed_out {
        text.push_str("\nCut: a row, byte or time cap was reached.");
    }
    text
}

/// `rows` in the shape of the engine MCP's statement result. The runner gives no column types and no list of the
/// tables read: a column is `string` (its cells are text) and `tables` is empty.
fn result_shape(rows: &StatementRows, started: Instant) -> serde_json::Value {
    let status = if rows.timed_out {
        "time_cap"
    } else if rows.bytes_cut {
        "byte_cap"
    } else if rows.more {
        "row_cap"
    } else {
        "complete"
    };
    let complete = status == "complete";
    let columns: Vec<serde_json::Value> = rows
        .columns
        .iter()
        .map(|name| serde_json::json!({"name": name, "type": "string"}))
        .collect();
    serde_json::json!({
        "query_id": rows.query_id,
        "columns": columns,
        "rows": rows.rows,
        "status": status,
        "rows_shown": rows.rows.len(),
        "rows_total": rows.rows.len(),
        "total_exact": complete,
        "hash": null,
        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "tables": [],
    })
}

/// The text of `rows`: a header line, then one line a row, cells split by ` | `; `NULL` for a SQL null; a cell
/// past [`MAX_CELL_CHARS`] cut with `…`; line breaks, tabs and `|` inside a cell escaped. The header and the
/// rows stop before the table passes `caps.max_bytes` (the column names are the table owner's data as much as the
/// cells): a header that does not fit gives the columns that do, and the rows those columns only. Every cut is
/// said in words at the end. At most `caps.max_rows` rows, whatever the runner gave. The count line before the
/// table and the notes after it (a few dozen bytes) are outside `max_bytes`. The role puts the data-framing
/// sentence before it.
#[must_use]
pub fn render(rows: &StatementRows, caps: StatementCaps) -> String {
    let max_bytes = usize::try_from(caps.max_bytes).unwrap_or(usize::MAX);
    let mut table = String::new();
    let mut shown = 0usize;
    for column in &rows.columns {
        let name = cell(Some(column));
        let sep = if shown == 0 { 0 } else { 3 };
        // The header's line break counts too.
        if table.len() + sep + name.len() + 1 > max_bytes {
            break;
        }
        if shown > 0 {
            table.push_str(" | ");
        }
        table.push_str(&name);
        shown += 1;
    }
    let columns_cut = shown < rows.columns.len();
    // With no column shown, no row can be.
    let no_room = columns_cut && shown == 0;
    if !no_room {
        table.push('\n');
    }
    let mut given = 0usize;
    let mut bytes_cut = rows.bytes_cut || (no_room && !rows.rows.is_empty());
    // The cap holds whatever the runner gave: a Spark Connect answer comes in whole batches.
    let max_rows = usize::try_from(caps.max_rows).unwrap_or(usize::MAX);
    let more = rows.more || rows.rows.len() > max_rows;
    for row in rows.rows.iter().take(max_rows).filter(|_| !no_room) {
        let line = row
            .iter()
            .take(shown)
            .map(|c| cell(c.as_deref()))
            .collect::<Vec<_>>()
            .join(" | ");
        if table.len() + line.len() + 1 > max_bytes {
            bytes_cut = true;
            break;
        }
        table.push_str(&line);
        table.push('\n');
        given += 1;
    }
    let mut notes = Vec::new();
    if columns_cut {
        notes.push(format!(
            "Cut at {shown} of {} columns: the header reached max_bytes ({}); {} columns left out.",
            rows.columns.len(),
            caps.max_bytes,
            rows.columns.len() - shown
        ));
    }
    if bytes_cut {
        notes.push(format!(
            "Cut at {}: the table reached max_bytes ({}).",
            rows_word(given),
            caps.max_bytes
        ));
    } else if more && !no_room {
        notes.push(format!(
            "Cut at {}: max_rows ({}).",
            rows_word(given),
            caps.max_rows
        ));
    }
    if rows.timed_out {
        notes.push(format!(
            "Stopped after {} seconds (max_seconds): the rows above came before.",
            caps.max_seconds
        ));
    }
    let mut text = format!("{}.\n{table}", rows_word(given));
    for note in notes {
        text.push_str(&note);
        text.push('\n');
    }
    text
}

fn rows_word(n: usize) -> String {
    if n == 1 {
        "1 row".to_owned()
    } else {
        format!("{n} rows")
    }
}

fn cell(value: Option<&str>) -> String {
    let Some(value) = value else {
        return "NULL".to_owned();
    };
    let mut out = String::with_capacity(value.len().min(MAX_CELL_CHARS * 2));
    for (i, ch) in value.chars().enumerate() {
        if i == MAX_CELL_CHARS {
            out.push('…');
            break;
        }
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '|' => out.push_str("\\|"),
            '\\' => out.push_str("\\\\"),
            // C0 and C1 controls; the line and paragraph separators, which some clients break lines on; the bidi
            // controls, which reorder what a person reads in a transcript.
            c if c.is_control()
                || matches!(
                    c,
                    '\u{2028}' | '\u{2029}' | '\u{200E}' | '\u{200F}' | '\u{061C}'
                )
                || ('\u{202A}'..='\u{202E}').contains(&c)
                || ('\u{2066}'..='\u{2069}').contains(&c) =>
            {
                out.push('\u{FFFD}');
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use tracing_subscriber::layer::SubscriberExt as _;

    use super::*;

    /// A request of the test principal, without caps (as `statement.rs`'s tests have it).
    fn request() -> StatementRequest {
        StatementRequest {
            org_id: "org_1".into(),
            workspace_id: "ws_1".into(),
            principal: PrincipalRef {
                kind: krishiv_platform_types::PrincipalKind::Person,
                id: "usr_1".into(),
                name: None,
            },
            client_id: "cli_1".into(),
            jti: "jti-1".into(),
            compute: None,
            sql: "SELECT 1".into(),
            max_rows: None,
            max_bytes: None,
            max_seconds: None,
            allow_heavy: false,
            form: None,
        }
    }

    /// An audit that must not be asked: the test fails if a write starts.
    struct NoWrite;

    impl StatementAudit for NoWrite {
        fn record(&self, _record: StatementRecord) -> BackendFuture<'_, ()> {
            Box::pin(async { Err(ApiError::new(ErrorCode::Internal, "no write was expected")) })
        }
    }

    /// Opus review of af97e63, nit 2: ending a statement outside a runtime answers the error, never a panic, and
    /// starts no write.
    #[test]
    fn ending_without_a_runtime_is_an_error_not_a_panic() {
        let request = request();
        let pending = Pending {
            audit: Arc::new(NoWrite),
            lost_writes: Arc::new(|_: &ErrorLine| {}),
            record: Some(StatementRecord {
                org_id: request.org_id.clone(),
                workspace_id: request.workspace_id.clone(),
                principal: request.principal.clone(),
                client_id: request.client_id.clone(),
                jti: request.jti.clone(),
                compute_id: None,
                query_id: None,
                outcome: StatementOutcome::Cancelled,
                reason_class: None,
                chain: None,
            }),
        };
        let mut ended = Box::pin(pending.end(StatementOutcome::Succeeded, None, None, None));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let std::task::Poll::Ready(answer) = ended.as_mut().poll(&mut cx) else {
            unreachable!("ending without a runtime does not wait");
        };
        let Err(error) = answer else {
            unreachable!("ending without a runtime is an error");
        };
        assert_eq!(
            error.cause().map(Cause::as_str),
            Some("no runtime for the audit write")
        );
    }

    fn caps() -> StatementCaps {
        StatementCaps {
            max_rows: 2,
            max_bytes: 1000,
            max_seconds: 5.0,
        }
    }

    fn rows(cells: &[&[Option<&str>]]) -> StatementRows {
        StatementRows {
            query_id: "q1".to_owned(),
            columns: vec!["a".to_owned(), "b".to_owned()],
            rows: cells
                .iter()
                .map(|r| r.iter().map(|c| c.map(str::to_owned)).collect())
                .collect(),
            more: false,
            bytes_cut: false,
            timed_out: false,
        }
    }

    #[test]
    fn renders_a_header_rows_and_nulls() {
        let text = render(&rows(&[&[Some("1"), None]]), caps());
        assert_eq!(text, "1 row.\na | b\n1 | NULL\n");
    }

    #[test]
    fn escapes_cells_and_cuts_long_ones() {
        let long = "x".repeat(MAX_CELL_CHARS + 3);
        let text = render(&rows(&[&[Some("a|b\nc\\"), Some(&long)]]), caps());
        let line = text.lines().nth(2).unwrap_or_default();
        assert!(line.starts_with("a\\|b\\nc\\\\ | "), "{line}");
        assert!(line.ends_with('…'), "{line}");
        assert_eq!(line.chars().filter(|c| *c == 'x').count(), MAX_CELL_CHARS);
        assert_eq!(cell(Some("\u{7}")), "\u{FFFD}");
    }

    #[test]
    fn says_each_cut() {
        let mut more = rows(&[&[Some("1"), Some("2")], &[Some("3"), Some("4")]]);
        more.more = true;
        more.timed_out = true;
        let text = render(&more, caps());
        assert!(text.starts_with("2 rows.\n"), "{text}");
        assert!(text.contains("Cut at 2 rows: max_rows (2)."), "{text}");
        assert!(
            text.contains("Stopped after 5 seconds (max_seconds)"),
            "{text}"
        );

        let small = StatementCaps {
            max_bytes: 12,
            ..caps()
        };
        let text = render(
            &rows(&[&[Some("1"), Some("2")], &[Some("3"), Some("4")]]),
            small,
        );
        assert!(text.starts_with("1 row.\na | b\n1 | 2\n"), "{text}");
        assert!(
            text.contains("Cut at 1 row: the table reached max_bytes (12)."),
            "{text}"
        );
    }

    #[test]
    fn the_header_is_bounded_by_max_bytes() {
        let mut wide = rows(&[&[Some("1"), Some("2")]]);
        wide.columns = vec!["x".repeat(10), "y".repeat(10)];
        // The first name and its line break fit (11 bytes), the second does not.
        let small = StatementCaps {
            max_bytes: 15,
            ..caps()
        };
        let text = render(&wide, small);
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("1 row."), "{text}");
        assert_eq!(lines.next(), Some("xxxxxxxxxx"), "{text}");
        assert_eq!(lines.next(), Some("1"), "{text}");
        assert!(
            text.contains(
                "Cut at 1 of 2 columns: the header reached max_bytes (15); 1 columns left out."
            ),
            "{text}"
        );

        // Not even one name fits: no column, no row, both said.
        let tiny = StatementCaps {
            max_bytes: 5,
            ..caps()
        };
        let text = render(&wide, tiny);
        assert!(text.starts_with("0 rows.\nCut at 0 of 2 columns"), "{text}");
        assert!(
            text.contains("Cut at 0 rows: the table reached max_bytes (5)."),
            "{text}"
        );
        assert!(!text.contains("xxxxxxxxxx"), "{text}");
        // No column, no row given, more at the source: the header is the reason, not `max_rows`.
        wide.rows.clear();
        wide.more = true;
        let text = render(&wide, tiny);
        assert!(text.contains("Cut at 0 of 2 columns"), "{text}");
        assert!(!text.contains("max_rows"), "{text}");

        // A table without columns keeps its one empty header line.
        let none = StatementRows {
            columns: Vec::new(),
            rows: Vec::new(),
            ..rows(&[])
        };
        assert_eq!(render(&none, caps()), "0 rows.\n\n");
    }

    #[test]
    fn separators_and_bidi_controls_are_escaped() {
        for c in [
            '\u{2028}', '\u{2029}', '\u{202E}', '\u{2066}', '\u{200F}', '\u{061C}',
        ] {
            assert_eq!(cell(Some(&format!("a{c}b"))), "a\u{FFFD}b", "{:?}", c);
        }
        assert_eq!(cell(Some("é→")), "é→");
    }

    /// an error sent to a handler that is dropped before it reads the answer is logged; one the handler takes is
    /// not.
    #[test]
    fn an_unread_write_error_is_logged_and_a_taken_one_is_not() -> Result<(), String> {
        let lines: Arc<std::sync::Mutex<Vec<Cause>>> = Arc::default();
        let sink = Arc::clone(&lines);
        let log: LostWriteLog = Arc::new(move |line: &ErrorLine| {
            if let Ok(mut l) = sink.lock() {
                l.push(line.cause.clone());
            }
        });
        let unread = |log: &LostWriteLog| Unread {
            error: Some(ApiError::new(ErrorCode::Unavailable, "Store down.")),
            ids: "org o, workspace w, jti j, query none".into(),
            log: Arc::clone(log),
        };
        let (answer, written) = oneshot::channel::<Result<(), Unread>>();
        assert!(
            answer.send(Err(unread(&log))).is_ok(),
            "the receiver is alive"
        );
        drop(written);
        let (answer, mut written) = oneshot::channel::<Result<(), Unread>>();
        assert!(
            answer.send(Err(unread(&log))).is_ok(),
            "the receiver is alive"
        );
        let taken = match written.try_recv() {
            Ok(Err(unread)) => unread.take(),
            other => return Err(format!("expected the error, got ok: {:?}", other.is_ok())),
        };
        assert_eq!(taken.code(), ErrorCode::Unavailable);
        let lines = lines.lock().map(|l| l.clone()).unwrap_or_default();
        assert_eq!(
            lines,
            vec![
                Cause::new(AUDIT_ACTION)
                    .words(" record lost (org o, workspace w, jti j, query none): unavailable")
            ]
        );
        Ok(())
    }

    /// Fable review of 844609bca, finding 3: a line logged while the runtime shuts down (a dropped task's guard) is
    /// written. A writer the log writes into, read after.
    #[derive(Clone, Default)]
    struct Buffer(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_line_logged_during_runtime_shutdown_is_written() -> Result<(), String> {
        struct LogsOnDrop(LostWriteLog);
        impl Drop for LogsOnDrop {
            fn drop(&mut self) {
                (self.0)(&ErrorLine {
                    support_id: "s".to_owned(),
                    // The audit store's refusal is `invalid_request`: still a lost record, so `error`.
                    status: 400,
                    code: "invalid_request",
                    cause: "record lost at shutdown".into(),
                    ..ErrorLine::default()
                });
            }
        }
        let out = Buffer::default();
        let subscriber = tracing_subscriber::registry()
            .with(krishiv_platform_telemetry::JsonLines::new(out.clone()));
        tracing::subscriber::with_default(subscriber, || -> Result<(), String> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .map_err(|e| e.to_string())?;
            let guard = LogsOnDrop(frame_lost_write_log());
            drop(runtime.spawn(async move {
                let _guard = guard;
                std::future::pending::<()>().await;
            }));
            drop(runtime);
            Ok(())
        })?;
        let written = String::from_utf8(out.0.lock().map_err(|e| e.to_string())?.clone())
            .map_err(|e| e.to_string())?;
        assert!(
            written.contains(r#""cause":"record lost at shutdown""#),
            "{written:?}"
        );
        assert!(written.contains(r#""level":"error""#), "{written:?}");
        assert!(
            written.contains(r#""msg":"an audit record was lost""#),
            "{written:?}"
        );
        assert!(written.ends_with('\n'));
        Ok(())
    }

    #[test]
    fn a_lost_write_keeps_both_causes() {
        let refused = ApiError::new(ErrorCode::Unavailable, "The engine failed.")
            .with_cause("flight: stream reset");
        let write =
            ApiError::new(ErrorCode::Internal, "Write failed.").with_cause("pool timed out");
        let got = with_lost_write(refused, &write);
        assert_eq!(
            got.cause().map(Cause::as_str),
            Some("flight: stream reset; audit write failed: internal (pool timed out)")
        );
        let bare = with_lost_write(
            ApiError::not_found(),
            &ApiError::new(ErrorCode::Internal, "W."),
        );
        assert_eq!(
            bare.cause().map(Cause::as_str),
            Some("audit write failed: internal")
        );
    }

    #[test]
    fn limits_are_refusals() {
        for code in [ErrorCode::RateLimited, ErrorCode::QuotaExceeded] {
            assert_eq!(
                outcome_of(&ApiError::new(code, "Limit.")),
                StatementOutcome::Refused
            );
        }
        assert_eq!(
            outcome_of(&ApiError::new(ErrorCode::Internal, "x")),
            StatementOutcome::Failed
        );
    }

    #[test]
    fn max_rows_holds_whatever_the_runner_gave() {
        let three = rows(&[
            &[Some("1"), Some("2")],
            &[Some("3"), Some("4")],
            &[Some("5"), Some("6")],
        ]);
        let text = render(&three, caps());
        assert!(text.starts_with("2 rows.\na | b\n1 | 2\n3 | 4\n"), "{text}");
        assert!(text.contains("Cut at 2 rows: max_rows (2)."), "{text}");
        assert!(!text.contains('5'), "{text}");
    }

    #[test]
    fn caps_never_pass_the_defaults() {
        let mut request = request();
        request.max_rows = Some(5_000);
        request.max_bytes = Some(10);
        request.max_seconds = Some(90.0);
        let got = StatementCaps::of(&request).unwrap_or(caps());
        assert_eq!(got.max_rows, DEFAULT_MAX_ROWS);
        assert_eq!(got.max_bytes, 10);
        assert!((got.max_seconds - DEFAULT_MAX_SECONDS).abs() < f64::EPSILON);
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            request.max_seconds = Some(bad);
            assert!(StatementCaps::of(&request).is_err(), "{bad}");
        }
        request.max_seconds = None;
        request.max_rows = Some(0);
        assert!(StatementCaps::of(&request).is_err());
        request.max_rows = Some(1);
        request.max_bytes = Some(0);
        assert!(StatementCaps::of(&request).is_err());
        request.max_bytes = Some(10);
        request.max_seconds = None;
        request.max_rows = None;
        let got = StatementCaps::of(&request).unwrap_or(caps());
        assert_eq!(got.max_rows, DEFAULT_MAX_ROWS);
        assert!((got.max_seconds - DEFAULT_MAX_SECONDS).abs() < f64::EPSILON);
    }
}
