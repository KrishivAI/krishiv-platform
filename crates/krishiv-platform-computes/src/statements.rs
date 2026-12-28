// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The temporary statement routes' metadata row (task HQ1-1): the store side of `console_statements`, the start
//! gate for a statement, and the housekeeping work that ends and removes rows. Removed with the routes when a
//! statement API branch lands.
//!
//! A row holds a statement's metadata, never its data. The route chooses the engine session id and the operation
//! id, commits the row `pending` with them and the `Idempotency-Key` ([`insert`]), records the member
//! ([`submitting`]) and only then submits; the submit's answer makes it `running` ([`submitted`]), the engine's
//! end makes it final ([`finish`]), and each page read moves the cursor and the row's expiry ([`page_read`]). A
//! repeat with the same key and request answers the stored row; one that only reads may submit again with the same ids
//! while [`Statement::may_submit`] (the resubmit window, [`RESUBMIT_WINDOW`] from the row's commit). Every time is the
//! caller's clock (one clock per decision): the window, the expiry and the housekeeping all compare readings of
//! it.
//!
//! [`StatementHousekeeping`] runs every 60 s in the install's housekeeping loop, one workspace a step: it removes
//! final rows past `expires_at` (and frees what their members still hold for them), ends a `running` row whose
//! member is gone with [`MEMBER_LOST`], asks the engine about the other `running` rows, and the `succeeded`
//! ones inside their hour, every [`FOLLOW_EVERY`] (so an operation or a result whose replica ended is kept, and a
//! running row ends as it did), and hands each
//! `pending` row past the window to a [`Reattach`] (which never submits) and ends it as that answers, or with
//! [`OUTCOME_UNKNOWN`] ([`NOT_RUN`] when the route never recorded a member to submit to, [`submitting`]).

use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_engine_client::SessionMode;
use krishiv_platform_engine_client::load::LoadStep;
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use serde_json::Value;
use uuid::Uuid;

use crate::ParseError;
use crate::admission::Admission;
use crate::claims::{ComputeKey, opt_time, time};
use crate::refusal::{KRISHIV_COMPUTE_START_QUEUE_FULL, KRISHIV_COMPUTE_START_QUEUE_TIMEOUT};
use crate::start::{AskError, Asked, AskedStart, Gate, Outside, ask_start, gate_unlocked};
use crate::start_queue::{self, EndedAs};
use crate::statement_history::{Ends, record_ends};

/// How long after the row's commit a repeat may submit again with the same ids (well inside the engine's 30
/// min memory of an operation id).
pub const RESUBMIT_WINDOW: SignedDuration = SignedDuration::from_mins(5);

/// A result's life: a row is removed this long after it finished or after its last page read, whichever is later.
pub const RESULT_LIFE: SignedDuration = SignedDuration::from_hours(1);

/// The housekeeping work's period.
pub const HOUSEKEEPING_PERIOD: SignedDuration = SignedDuration::from_secs(60);

/// Submitted, its end unknown: it may have run.
pub const OUTCOME_UNKNOWN: &str = "KRISHIV_STATEMENT_OUTCOME_UNKNOWN";
/// A `pending` row past the window that names no member: the route never submitted it, so it did not run and
/// is safe to run again.
pub const NOT_RUN: &str = "KRISHIV_STATEMENT_NOT_RUN";
/// A running statement whose member is gone.
pub const MEMBER_LOST: &str = "KRISHIV_STATEMENT_MEMBER_LOST";
/// A page read of a removed, or finished and member-gone, statement: `410`.
pub const EXPIRED: &str = "KRISHIV_STATEMENT_EXPIRED";
/// A row over the console's 64 MiB: `422`, and the statement `failed` with it.
pub const ROW_TOO_LARGE: &str = "KRISHIV_STATEMENT_ROW_TOO_LARGE";
/// The class of a statement still open at [`STATEMENT_TIME_LIMIT`]: the housekeeping ends its row so, then cancels
/// it in the engine. (The name is proposed; it is settled with the statement API's owner.)
pub const TIME_LIMIT: &str = "KRISHIV_STATEMENT_TIME_LIMIT";

/// How long a statement may stay open (`pending` or `running`), from its submission or, never submitted, its
/// creation: queue time counts. The token route and the catalog's acting check read a row older than this as
/// closed already, so a statement token never outlives its statement's limit.
pub const STATEMENT_TIME_LIMIT: SignedDuration = SignedDuration::from_hours(23);

/// Final rows a housekeeping step removes at most.
const BATCH: i64 = 100;

/// `pending` rows past the window a housekeeping step hands to the [`Reattach`] at most (`Step::More` brings
/// the rest).
pub const PENDING_BATCH: i64 = 10;

/// One [`Reattach`] call's bound: a call that runs out is [`Reattached::Unknown`]. Far below the housekeeping
/// lease (30 s), which is also the fenced transaction's `idle_in_transaction_session_timeout`.
pub const REATTACH_CALL: Duration = Duration::from_secs(5);

/// The engine calls of one step, together, at most: a row the budget leaves out stays `pending` for the next
/// step (it is not ended). Half the lease, so a step's calls never outlast it; the first call always has
/// [`REATTACH_CALL`] whole, so every step makes progress.
pub const REATTACH_BUDGET: Duration = Duration::from_secs(15);

/// How long after its insert a `run_query` row still open is ended by the housekeeping and stopped on its member:
/// far past the tool's longest answer, so only a process that ended left it. Nobody reads such a row again, so it
/// is never reattached.
pub const MCP_LIFE: SignedDuration = SignedDuration::from_mins(2);

/// How long after a `running` or `succeeded` row's last write the housekeeping asks the engine about it: under the housekeeping's
/// period, so every row is asked each period, and far under the engine's 5 min without a stream.
pub const FOLLOW_EVERY: SignedDuration = SignedDuration::from_secs(45);

/// Such rows a housekeeping step asks about at most, all at once and within one [`REATTACH_CALL`].
pub const FOLLOW_BATCH: i64 = 50;

/// `console_statements.state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatementState {
    /// The row is committed; not yet submitted, or the compute is starting.
    Pending,
    /// Submitted to its member.
    Running,
    /// Finished with a result.
    Succeeded,
    /// Finished with an error class.
    Failed,
    /// Cancelled.
    Cancelled,
    /// The MCP route's: never submitted ("The platform MCP's statement route").
    NotStarted,
}

impl StatementState {
    /// Every state.
    pub const ALL: [Self; 6] = [
        Self::Pending,
        Self::Running,
        Self::Succeeded,
        Self::Failed,
        Self::Cancelled,
        Self::NotStarted,
    ];

    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::NotStarted => "not_started",
        }
    }

    /// A final state: the row has a `finished_at` and only expires.
    #[must_use]
    pub const fn is_final(self) -> bool {
        !matches!(self, Self::Pending | Self::Running)
    }
}

impl std::str::FromStr for StatementState {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|c| c.as_str() == s)
            .ok_or_else(|| ParseError::new("statement state", s))
    }
}

/// Where a statement came from: the key's scope.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Origin {
    /// The console's SQL editor routes.
    Console,
    /// The platform MCP's route, with its token's `jti`.
    Mcp {
        /// The token's `jti` (not empty).
        jti: String,
    },
    /// A table load, which `platformd` runs itself. Its session may read by path, so the statement routes read no such row.
    Load,
    /// The analysis of a view for its lineage, which `platformd` runs itself as the view's owner. It only reads, and
    /// one that its process lost is ended as `run_query`'s are.
    Lineage,
}

impl Origin {
    const fn word(&self) -> &'static str {
        match self {
            Self::Console => "console",
            Self::Mcp { .. } => "mcp",
            Self::Load => "load",
            Self::Lineage => "lineage",
        }
    }

    fn jti(&self) -> Option<&str> {
        match self {
            Self::Console | Self::Load | Self::Lineage => None,
            Self::Mcp { jti } => Some(jti),
        }
    }

    fn read(word: &str, jti: Option<String>) -> Result<Self, StoreError> {
        match (word, jti) {
            ("console", None) => Ok(Self::Console),
            ("mcp", Some(jti)) => Ok(Self::Mcp { jti }),
            ("load", None) => Ok(Self::Load),
            ("lineage", None) => Ok(Self::Lineage),
            (w, _) => Err(StoreError::Refused(format!(
                "console_statements: origin {w:?} with that jti"
            ))),
        }
    }
}

/// The person a statement is theirs, in their workspace: every call reads and writes only their rows, so another
/// person's id reads as none (`404`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Owner {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The owner principal.
    pub principal: Uuid,
}

/// A statement to commit `pending`, before the engine is called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewStatement {
    /// Its id.
    pub id: Uuid,
    /// Where it came from.
    pub origin: Origin,
    /// The compute it runs on.
    pub compute_id: Uuid,
    /// The engine session id `platformd` chose.
    pub session_id: Uuid,
    /// The engine operation id `platformd` chose.
    pub operation_id: Uuid,
    /// The `Idempotency-Key` (1 to 255 characters).
    pub idempotency_key: String,
    /// SHA-256 of the request as the route canonicalises it.
    pub request_hash: [u8; 32],
    /// Its session is to be one that may write, if the member takes such sessions. [`submitting`] records what it is.
    pub may_write: bool,
    /// The caller's clock at the commit: the resubmit window's start.
    pub created_at: Timestamp,
}

/// A statement row as the routes read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    /// `org_id`.
    pub org_id: Uuid,
    /// `workspace_id`.
    pub workspace_id: Uuid,
    /// `id`.
    pub id: Uuid,
    /// `owner_principal`.
    pub owner_principal: Uuid,
    /// `origin` and `jti`.
    pub origin: Origin,
    /// `compute_id`.
    pub compute_id: Uuid,
    /// `member_id`: the member it was submitted to, the one every later call connects to.
    pub member_id: Option<Uuid>,
    /// `session_id`.
    pub session_id: Uuid,
    /// `operation_id`.
    pub operation_id: Uuid,
    /// `writes`: what its session may do, once it names a member; before that what it is to be
    /// ([`NewStatement::may_write`]).
    pub mode: SessionMode,
    /// `engine_handle`.
    pub engine_handle: Option<String>,
    /// `page_cursor`.
    pub page_cursor: Option<String>,
    /// `result_types`: the result's Spark types as the engine's schema states them, kept by the first page for the
    /// later ones (never a value of the result).
    pub result_types: Option<Value>,
    /// `state`.
    pub state: StatementState,
    /// `error_class` (a `failed` statement's).
    pub error_class: Option<String>,
    /// `error`: SQLSTATE and position (`{"sqlstate", "start", "stop"}`), or one of the platform's fixed messages
    /// (`{"message"}`); never the engine's message ([`ErrorDetail`]).
    pub error: Option<Value>,
    /// `cancel_detail`: the budget that stopped a cancelled statement, as `{"id", "name", "month"}`; null for every
    /// other end.
    pub cancel_detail: Option<Value>,
    /// `created_at`.
    pub created_at: Timestamp,
    /// `submitted_at`.
    pub submitted_at: Option<Timestamp>,
    /// `finished_at`.
    pub finished_at: Option<Timestamp>,
    /// `expires_at`.
    pub expires_at: Timestamp,
}

impl Statement {
    /// A repeat may submit again with the stored ids: the row is `pending` and inside the resubmit window. Past it
    /// a repeat answers the stored state and submits nothing.
    #[must_use]
    pub fn may_submit(&self, now: Timestamp) -> bool {
        self.state == StatementState::Pending
            && self
                .created_at
                .checked_add(RESUBMIT_WINDOW)
                .is_ok_and(|end| now < end)
    }
}

/// What [`insert`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inserted {
    /// The row was committed `pending`: submit it.
    New,
    /// The same owner sent the same key with the same request before: the stored row.
    Repeat(Box<Statement>),
}

/// A SQLSTATE: five ASCII letters or digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sqlstate([u8; 5]);

impl Sqlstate {
    /// `None` unless `s` is five ASCII letters or digits.
    #[must_use]
    pub fn new(s: &str) -> Option<Self> {
        let b: [u8; 5] = s.as_bytes().try_into().ok()?;
        b.iter().all(u8::is_ascii_alphanumeric).then_some(Self(b))
    }

    /// The five characters.
    #[must_use]
    pub fn as_str(&self) -> &str {
        // Five ASCII bytes, checked by `new`.
        std::str::from_utf8(&self.0).unwrap_or_default()
    }
}

/// A failed statement's error object as the row keeps it: **never the engine's message**, which can quote a value.
/// The type has no field for one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorDetail {
    /// The engine's error: its SQLSTATE and the position in the statement's text (0-based UTF-8 bytes).
    Engine {
        /// The SQLSTATE, if the engine sent one.
        sqlstate: Option<Sqlstate>,
        /// The error's first byte in the statement.
        start: Option<u32>,
        /// Its last byte.
        stop: Option<u32>,
    },
    /// One of the platform's fixed messages (the housekeeping's ends).
    Platform(&'static str),
}

impl ErrorDetail {
    /// The stored object: `{"sqlstate", "start", "stop"}` (each when present) or `{"message"}`.
    #[must_use]
    pub fn to_value(&self) -> Value {
        match self {
            Self::Engine {
                sqlstate,
                start,
                stop,
            } => {
                let mut o = serde_json::Map::new();
                if let Some(s) = sqlstate {
                    o.insert("sqlstate".to_owned(), s.as_str().into());
                }
                if let Some(v) = start {
                    o.insert("start".to_owned(), (*v).into());
                }
                if let Some(v) = stop {
                    o.insert("stop".to_owned(), (*v).into());
                }
                Value::Object(o)
            }
            Self::Platform(m) => serde_json::json!({ "message": m }),
        }
    }
}

/// How a statement ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// With a result.
    Succeeded,
    /// Cancelled by a person, an agent or a timeout: a budget's mark on the row goes.
    Cancelled,
    /// Cancelled as the engine says when asked, or by a budget: a budget's mark on the row stays.
    EngineCancelled,
    /// With an error class and its object.
    Failed {
        /// The engine's class, or a `KRISHIV_STATEMENT_*` one.
        class: String,
        /// SQLSTATE and position, or a platform message; never the engine's message.
        error: Option<ErrorDetail>,
    },
    /// The MCP route's: never submitted (refused for a console row).
    NotStarted,
}

impl End {
    const fn state(&self) -> StatementState {
        match self {
            Self::Succeeded => StatementState::Succeeded,
            Self::Cancelled | Self::EngineCancelled => StatementState::Cancelled,
            Self::Failed { .. } => StatementState::Failed,
            Self::NotStarted => StatementState::NotStarted,
        }
    }

    /// Someone else than a budget ended the statement, so the row must not name one.
    const fn clears_mark(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    fn class(&self) -> Option<&str> {
        match self {
            Self::Failed { class, .. } => Some(class),
            _ => None,
        }
    }

    fn error(&self) -> Option<Value> {
        match self {
            Self::Failed { error, .. } => error.as_ref().map(ErrorDetail::to_value),
            _ => None,
        }
    }
}

/// Why a statement call changed nothing.
#[derive(Debug, thiserror::Error)]
pub enum StatementError {
    /// The owner sent this `Idempotency-Key` before with another request: the route answers `422`, code
    /// `idempotency_mismatch` (api.md rule 4).
    #[error("the Idempotency-Key was used with another request")]
    KeyMismatch,
    /// The principal has [`MCP_CALLS_AT_ONCE`] MCP statements that have not ended in this workspace. Nothing was
    /// written.
    #[error("too many MCP statements at once")]
    TooManyAtOnce,
    /// The database.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for StatementError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(StoreError::Database(e))
    }
}

/// The row as a query reads it (every select names the same columns).
struct Raw {
    org_id: Uuid,
    workspace_id: Uuid,
    id: Uuid,
    owner_principal: Uuid,
    origin: String,
    jti: Option<String>,
    compute_id: Uuid,
    member_id: Option<Uuid>,
    session_id: Uuid,
    operation_id: Uuid,
    writes: bool,
    engine_handle: Option<String>,
    page_cursor: Option<String>,
    result_types: Option<Value>,
    request_hash: Vec<u8>,
    state: String,
    error_class: Option<String>,
    error: Option<Value>,
    cancel_detail: Option<Value>,
    created_us: i64,
    submitted_us: Option<i64>,
    finished_us: Option<i64>,
    expires_us: i64,
}

impl Raw {
    fn statement(self) -> Result<Statement, StoreError> {
        Ok(Statement {
            org_id: self.org_id,
            workspace_id: self.workspace_id,
            id: self.id,
            owner_principal: self.owner_principal,
            mode: mode(self.origin == LOAD, self.writes),
            origin: Origin::read(&self.origin, self.jti)?,
            compute_id: self.compute_id,
            member_id: self.member_id,
            session_id: self.session_id,
            operation_id: self.operation_id,
            engine_handle: self.engine_handle,
            page_cursor: self.page_cursor,
            result_types: self.result_types,
            state: self
                .state
                .parse()
                .map_err(|e| StoreError::Refused(format!("console_statements: {e}")))?,
            error_class: self.error_class,
            error: self.error,
            cancel_detail: self.cancel_detail,
            created_at: time(self.created_us, "created_at")?,
            submitted_at: opt_time(self.submitted_us, "submitted_at")?,
            finished_at: opt_time(self.finished_us, "finished_at")?,
            expires_at: time(self.expires_us, "expires_at")?,
        })
    }
}

/// How many `run_query` statements of one principal may be open at once in one workspace.
pub const MCP_CALLS_AT_ONCE: i64 = 4;

/// The first key of the two-key advisory lock that serialises one principal's MCP statements in one workspace: the
/// bytes of `mcpq`. The two-key locks are a key space of their own.
const MCP_CALLS_LOCK: i32 = 0x6d63_7071;

/// Whether the owner has no room for one more MCP statement. The lock lasts to the transaction's end, so two calls
/// at once, on any replica, never both take the last place. Two principals whose hashes are equal only wait for
/// each other.
async fn mcp_full(tx: &mut TenantTx, owner: &Owner) -> Result<bool, sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2))")
        .bind(MCP_CALLS_LOCK)
        .bind(format!("{}:{}", owner.workspace_id, owner.principal))
        .execute(&mut **tx)
        .await?;
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM console_statements \
         WHERE org_id = $1 AND workspace_id = $2 AND owner_principal = $3 AND origin = 'mcp' \
           AND state IN ('pending', 'running')",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(owner.principal)
    .fetch_one(&mut **tx)
    .await?;
    Ok(open >= MCP_CALLS_AT_ONCE)
}

/// `console_statements.origin` of a table load.
const LOAD: &str = "load";

/// Whether a row of `mode` is a table load's, and its `writes`: what [`mode`] reads back.
const fn kind(mode: SessionMode) -> (bool, bool) {
    match mode {
        SessionMode::Read => (false, false),
        SessionMode::Write => (false, true),
        SessionMode::Load(LoadStep::Preview) => (true, false),
        SessionMode::Load(LoadStep::Append) => (true, true),
    }
}

/// The mode of a row: a table load's or a statement's, with its `writes`.
const fn mode(load: bool, writes: bool) -> SessionMode {
    match (load, writes) {
        (false, false) => SessionMode::Read,
        (false, true) => SessionMode::Write,
        (true, false) => SessionMode::Load(LoadStep::Preview),
        (true, true) => SessionMode::Load(LoadStep::Append),
    }
}

fn later(at: Timestamp, by: SignedDuration) -> Result<Timestamp, StoreError> {
    at.checked_add(by)
        .map_err(|e| StoreError::Refused(format!("console_statements: {at} + {by}: {e}")))
}

/// Commits a statement `pending`. The same owner's same key (in the same origin, and for the MCP route the same
/// `jti`) with the same request hash answers the stored row; with another hash [`StatementError::KeyMismatch`].
/// Two people's equal keys never meet. The row expires [`RESULT_LIFE`] after `created_at` unless it is running
/// then (housekeeping removes only final rows). An MCP statement is refused while its owner has
/// [`MCP_CALLS_AT_ONCE`] open in the workspace.
///
/// # Errors
/// [`StatementError::KeyMismatch`], [`StatementError::TooManyAtOnce`], or the database (a compute not in the
/// workspace is refused by its key).
pub async fn insert(
    store: &Store,
    owner: &Owner,
    s: &NewStatement,
) -> Result<Inserted, StatementError> {
    let expires = later(s.created_at, RESULT_LIFE)?;
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    if matches!(s.origin, Origin::Mcp { .. }) && mcp_full(&mut tx, owner).await? {
        return Err(StatementError::TooManyAtOnce);
    }
    let done = sqlx::query!(
        "INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, jti, compute_id, \
                                         session_id, operation_id, idempotency_key, request_hash, created_at, \
                                         updated_at, expires_at, writes) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, to_timestamp($12::bigint / 1000000.0), \
                 to_timestamp($12::bigint / 1000000.0), to_timestamp($13::bigint / 1000000.0), $14) \
         ON CONFLICT (org_id, workspace_id, owner_principal, origin, coalesce(jti, ''), idempotency_key) DO NOTHING",
        owner.org_id,
        owner.workspace_id,
        s.id,
        owner.principal,
        s.origin.word(),
        s.origin.jti(),
        s.compute_id,
        s.session_id,
        s.operation_id,
        s.idempotency_key,
        &s.request_hash[..],
        s.created_at.as_microsecond(),
        expires.as_microsecond(),
        s.may_write,
    )
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 1 {
        tx.commit().await?;
        return Ok(Inserted::New);
    }
    let raw = sqlx::query_as!(
        Raw,
        "SELECT org_id, workspace_id, id, owner_principal, origin, jti, compute_id, member_id, session_id, \
                operation_id, writes, engine_handle, page_cursor, result_types, request_hash, state, error_class, error, \
                cancel_detail, \
                (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_us!\", \
                (extract(epoch FROM submitted_at) * 1000000)::bigint AS submitted_us, \
                (extract(epoch FROM finished_at) * 1000000)::bigint AS finished_us, \
                (extract(epoch FROM expires_at) * 1000000)::bigint AS \"expires_us!\" \
         FROM console_statements \
         WHERE org_id = $1 AND workspace_id = $2 AND owner_principal = $3 AND origin = $4 \
           AND coalesce(jti, '') = $5 AND idempotency_key = $6",
        owner.org_id,
        owner.workspace_id,
        owner.principal,
        s.origin.word(),
        s.origin.jti().unwrap_or(""),
        s.idempotency_key,
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        StoreError::Refused("console_statements: a key held by no row it can read".to_owned())
    })?;
    tx.commit().await?;
    if raw.request_hash != s.request_hash {
        return Err(StatementError::KeyMismatch);
    }
    Ok(Inserted::Repeat(Box::new(raw.statement()?)))
}

/// The owner's statement `id`; another person's reads as none.
///
/// # Errors
/// The database.
pub async fn get(store: &Store, owner: &Owner, id: Uuid) -> Result<Option<Statement>, StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let raw = sqlx::query_as!(
        Raw,
        "SELECT org_id, workspace_id, id, owner_principal, origin, jti, compute_id, member_id, session_id, \
                operation_id, writes, engine_handle, page_cursor, result_types, request_hash, state, error_class, error, \
                cancel_detail, \
                (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_us!\", \
                (extract(epoch FROM submitted_at) * 1000000)::bigint AS submitted_us, \
                (extract(epoch FROM finished_at) * 1000000)::bigint AS finished_us, \
                (extract(epoch FROM expires_at) * 1000000)::bigint AS \"expires_us!\" \
         FROM console_statements \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND owner_principal = $4",
        owner.org_id,
        owner.workspace_id,
        id,
        owner.principal,
    )
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    raw.map(Raw::statement).transpose()
}

/// Whether the console statement `id` of the workspace is there and another principal's: what hides it from `owner`.
///
/// # Errors
/// A store failure.
pub async fn belongs_to_another(
    store: &Store,
    owner: &Owner,
    id: Uuid,
) -> Result<bool, StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let there: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM console_statements \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND owner_principal <> $4 AND origin = 'console')",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(id)
    .bind(owner.principal)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(there)
}

/// What [`submitting`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Submitting {
    /// The row had no member: `member_id` and the session's mode are recorded now. Submit.
    Recorded,
    /// The row names this member already (a repeat to the same member). Submit again with the same ids: the
    /// engine attaches the same text to the operation it has and answers as the first submit. A refusal of the id
    /// means another text under it, which the platform never sends; the route's reattach then is a guard. The mode
    /// is the row's, whatever this call asked: the session was opened with it.
    Same(SessionMode),
    /// The row names another member: a row's member is written once, so the route **never submits** to the
    /// one it has; it reattaches at the stored member, and when that member is gone the row ends
    /// [`OUTCOME_UNKNOWN`]. With the row's mode.
    Other(Uuid, SessionMode),
    /// Not the owner's, not `pending`, or past the resubmit window by `at`: submit nothing, read the row again.
    Closed,
}

/// The route is about to submit a `pending` row to `member_id`: written **before** the call, so a `pending` row
/// with no member was never submitted ([`NOT_RUN`] past the window) and the reattach has one member to ask. The
/// member and the session's `mode` are written **once**, together: a row that names one keeps both ([`Submitting::Same`] or [`Submitting::Other`]). The
/// store holds the window's edge: a row at or past [`RESUBMIT_WINDOW`] from its commit by `at` is
/// [`Submitting::Closed`]. The row is locked, so this and the housekeeping's end of the row are ordered: either
/// the member is recorded first (the housekeeping then never ends it [`NOT_RUN`]) or the end comes first and this
/// answers `Closed`.
///
/// # Errors
/// The database, and a `mode` of the other kind than the row's origin: a load's session for a statement's row would let
/// the statement's text read by path, so nothing is recorded.
pub async fn submitting(
    store: &Store,
    owner: &Owner,
    id: Uuid,
    member_id: Uuid,
    mode: SessionMode,
    at: Timestamp,
) -> Result<Submitting, StoreError> {
    let (load, writes) = kind(mode);
    let window_start = at
        .checked_sub(RESUBMIT_WINDOW)
        .map_err(|e| StoreError::Refused(format!("console_statements: {at} - window: {e}")))?;
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let row = sqlx::query!(
        "SELECT member_id, writes, origin, state = 'pending' AND created_at > to_timestamp($5::bigint / 1000000.0) AS \"open!\" \
         FROM console_statements \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND owner_principal = $4 FOR UPDATE",
        owner.org_id,
        owner.workspace_id,
        id,
        owner.principal,
        window_start.as_microsecond(),
    )
    .fetch_optional(&mut *tx)
    .await?;
    if row.as_ref().is_some_and(|r| (r.origin == LOAD) != load) {
        return Err(StoreError::Refused(
            "console_statements: the session is not of the row's kind".to_owned(),
        ));
    }
    let found = match row {
        Some(r) if r.open => match r.member_id {
            None => Submitting::Recorded,
            Some(m) if m == member_id => Submitting::Same(self::mode(load, r.writes)),
            Some(m) => Submitting::Other(m, self::mode(load, r.writes)),
        },
        _ => Submitting::Closed,
    };
    if found == Submitting::Recorded {
        sqlx::query!(
            "UPDATE console_statements SET member_id = $4, writes = $6, updated_at = to_timestamp($5::bigint / 1000000.0) \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND member_id IS NULL",
            owner.org_id,
            owner.workspace_id,
            id,
            member_id,
            at.as_microsecond(),
            writes,
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(found)
}

/// `pending` → `running` with the submit's answer: the member it was submitted to and the engine's handle.
/// `false` when the row is not the owner's, not `pending` (a repeat's submit that lost to the first, an end the
/// housekeeping wrote) or names another member (a row's member is written once, [`submitting`]): the caller
/// reads the row again, and cancels the operation it submitted when the row ended meanwhile.
///
/// # Errors
/// The database.
pub async fn submitted(
    store: &Store,
    owner: &Owner,
    id: Uuid,
    member_id: Uuid,
    engine_handle: Option<&str>,
    at: Timestamp,
) -> Result<bool, StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let done = sqlx::query!(
        "UPDATE console_statements SET state = 'running', member_id = $5, engine_handle = $6, \
             submitted_at = to_timestamp($7::bigint / 1000000.0), updated_at = to_timestamp($7::bigint / 1000000.0) \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND owner_principal = $4 AND state = 'pending' \
           AND (member_id IS NULL OR member_id = $5)",
        owner.org_id,
        owner.workspace_id,
        id,
        owner.principal,
        member_id,
        engine_handle,
        at.as_microsecond(),
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(done.rows_affected() == 1)
}

/// Ends a `pending` or `running` statement: `finished_at = at`, and the row expires [`RESULT_LIFE`] after `at` (or
/// later, if a page read put it later). `false` when the row is not the owner's or is final already.
///
/// # Errors
/// The database (a [`End::NotStarted`] of a console row is refused by the table).
pub async fn finish(
    store: &Store,
    owner: &Owner,
    id: Uuid,
    end: &End,
    at: Timestamp,
) -> Result<bool, StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let ended = finish_in(&mut tx, owner, id, end, at).await?;
    tx.commit().await?;
    Ok(ended)
}

/// [`finish`] in the caller's transaction, for an end that commits with something else.
///
/// # Errors
/// As [`finish`].
pub(crate) async fn finish_in(
    tx: &mut TenantTx,
    owner: &Owner,
    id: Uuid,
    end: &End,
    at: Timestamp,
) -> Result<bool, StoreError> {
    let expires = later(at, RESULT_LIFE)?;
    let done = sqlx::query!(
        "UPDATE console_statements SET state = $5, error_class = $6, error = $7, \
             finished_at = to_timestamp($8::bigint / 1000000.0), updated_at = to_timestamp($8::bigint / 1000000.0), \
             expires_at = greatest(expires_at, to_timestamp($9::bigint / 1000000.0)), \
             cancel_reason = CASE WHEN $10::boolean THEN NULL ELSE cancel_reason END, \
             cancel_detail = CASE WHEN $10::boolean THEN NULL ELSE cancel_detail END, \
             cancel_marked_at = CASE WHEN $10::boolean THEN NULL ELSE cancel_marked_at END \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND owner_principal = $4 \
           AND state IN ('pending', 'running')",
        owner.org_id,
        owner.workspace_id,
        id,
        owner.principal,
        end.state().as_str(),
        end.class(),
        end.error(),
        at.as_microsecond(),
        expires.as_microsecond(),
        end.clears_mark(),
    )
    .execute(&mut **tx)
    .await?;
    let ended = done.rows_affected() == 1;
    if ended {
        record_ends(tx, owner.org_id, owner.workspace_id, Ends::Ids(&[id])).await?;
    }
    Ok(ended)
}

/// Takes their sessions from the person's ended statements on `member_id`, all but the `keep` last used (by the
/// result's life, which a page read extends): the rows lose their member, so a later read of such a result answers
/// that it is no longer kept, and the caller releases the sessions returned. A row of one call (`mcp`, `lineage`) has
/// released its session already and is not counted.
///
/// # Errors
/// The database.
pub(crate) async fn take_sessions_beyond(
    store: &Store,
    owner: &Owner,
    member_id: Uuid,
    keep: i64,
) -> Result<Vec<TakenSession>, StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let taken = sqlx::query_as::<_, TakenSession>(
        "UPDATE console_statements SET member_id = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND id IN ( \
             SELECT id FROM console_statements \
             WHERE org_id = $1 AND workspace_id = $2 AND owner_principal = $3 AND member_id = $4 \
               AND state IN ('succeeded', 'failed') AND origin NOT IN ('mcp', 'lineage') \
             ORDER BY expires_at DESC, id DESC OFFSET $5) \
           AND member_id = $4 \
         RETURNING id, session_id, operation_id, writes, engine_handle, \
             (extract(epoch FROM created_at) * 1000000)::bigint AS created_us",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(owner.principal)
    .bind(member_id)
    .bind(keep)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(taken)
}

/// A statement whose session [`take_sessions_beyond`] took from it.
#[derive(sqlx::FromRow)]
pub(crate) struct TakenSession {
    pub(crate) id: Uuid,
    pub(crate) session_id: Uuid,
    pub(crate) operation_id: Uuid,
    pub(crate) writes: bool,
    pub(crate) engine_handle: Option<String>,
    pub(crate) created_us: i64,
}

/// A page is about to be read: the row lives [`RESULT_LIFE`] past `at` at least, which also makes its result the
/// most recent for [`take_sessions_beyond`].
///
/// # Errors
/// The database.
pub(crate) async fn reading(
    store: &Store,
    owner: &Owner,
    id: Uuid,
    at: Timestamp,
) -> Result<(), StoreError> {
    let expires = later(at, RESULT_LIFE)?;
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    sqlx::query(
        "UPDATE console_statements SET expires_at = greatest(expires_at, to_timestamp($5::bigint / 1000000.0)) \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND owner_principal = $4 AND state = 'succeeded' \
           AND member_id IS NOT NULL",
    )
    .bind(owner.org_id)
    .bind(owner.workspace_id)
    .bind(id)
    .bind(owner.principal)
    .bind(expires.as_microsecond())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// A page was read: the next page's cursor (`None` after the last page), the result's types when this page read
/// them (`None` keeps the stored ones), and the row lives [`RESULT_LIFE`] past `at` at least. `false` when the row
/// is not the owner's.
///
/// # Errors
/// The database.
pub async fn page_read(
    store: &Store,
    owner: &Owner,
    id: Uuid,
    cursor: Option<&str>,
    types: Option<&Value>,
    at: Timestamp,
) -> Result<bool, StoreError> {
    let expires = later(at, RESULT_LIFE)?;
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let done = sqlx::query!(
        "UPDATE console_statements SET page_cursor = $5, updated_at = to_timestamp($6::bigint / 1000000.0), \
             expires_at = greatest(expires_at, to_timestamp($7::bigint / 1000000.0)), \
             result_types = coalesce($8, result_types) \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND owner_principal = $4",
        owner.org_id,
        owner.workspace_id,
        id,
        owner.principal,
        cursor,
        at.as_microsecond(),
        expires.as_microsecond(),
        types,
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(done.rows_affected() == 1)
}

/// The row's fixed message of a [`NOT_RUN`] end.
pub const NOT_RUN_MESSAGE: &str =
    "the statement was never submitted: it did not run and is safe to run again";
/// The row's fixed message of an [`OUTCOME_UNKNOWN`] end.
pub const OUTCOME_UNKNOWN_MESSAGE: &str =
    "the statement was submitted and may have run: check its effect before running it again";
/// The row's fixed message of a [`MEMBER_LOST`] end.
pub const MEMBER_LOST_MESSAGE: &str = "the member that ran the statement is gone";
/// The row's fixed message of a [`TIME_LIMIT`] end.
pub const TIME_LIMIT_MESSAGE: &str =
    "the statement reached its 23-hour time limit and was cancelled: it may have run in part";
/// The row's fixed message of a [`ROW_TOO_LARGE`] end.
pub const ROW_TOO_LARGE_MESSAGE: &str = "a row of the result is larger than the console reads: read it through a \
                                         notebook or a client of the compute";

/// Why a statement was never submitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotRun {
    /// No member took sessions in time, or the compute is not asked to run any more: [`NOT_RUN`].
    NoMember,
    /// The compute's start got no start slot in time: `KRISHIV_COMPUTE_START_QUEUE_TIMEOUT`.
    QueueTimeout,
    /// The queue of starts was full, or the start lost its place in it: `KRISHIV_COMPUTE_START_QUEUE_FULL`.
    QueueFull,
}

impl NotRun {
    /// The row's class.
    #[must_use]
    pub const fn class(self) -> &'static str {
        match self {
            Self::NoMember => NOT_RUN,
            Self::QueueTimeout => KRISHIV_COMPUTE_START_QUEUE_TIMEOUT,
            Self::QueueFull => KRISHIV_COMPUTE_START_QUEUE_FULL,
        }
    }

    /// The row's fixed message.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::NoMember => NOT_RUN_MESSAGE,
            Self::QueueTimeout => {
                "the compute got no turn to start in time: the statement did not run and is safe to run again"
            }
            Self::QueueFull => {
                "too many computes wait to start: the statement did not run; send it again later with a new Idempotency-Key"
            }
        }
    }
}

impl From<EndedAs> for NotRun {
    fn from(why: EndedAs) -> Self {
        match why {
            EndedAs::Timeout => Self::QueueTimeout,
            EndedAs::OverShare => Self::QueueFull,
        }
    }
}

/// A `pending` row that names **no member** ends `failed` with `why`'s class (rather than submitting late). `false`
/// when the row is not the owner's, not `pending`, or names a member (a repeat on another replica recorded one and
/// submits): that row is not this caller's to end.
///
/// # Errors
/// The database.
pub async fn not_run(
    store: &Store,
    owner: &Owner,
    id: Uuid,
    why: NotRun,
    at: Timestamp,
) -> Result<bool, StoreError> {
    let end = End::Failed {
        class: why.class().to_owned(),
        error: Some(ErrorDetail::Platform(why.message())),
    };
    end_pending(store, owner, id, &end, at, Unsubmitted::Only).await
}

/// Which `pending` rows [`end_pending`] may end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsubmitted {
    /// Only a row that names no member: it was never submitted, so no operation can be running for it (a gate
    /// refusal, a cancel before the submit, `NOT_RUN`).
    Only,
    /// A row with or without a member (an engine's own answer to this row's submit).
    Any,
}

/// Ends a statement **only while it is `pending`** (and, with [`Unsubmitted::Only`], names no member): a row
/// another call moved to `running` meanwhile (a repeat's reattach) is not this caller's to end (2 and 5).
/// `false` when nothing was ended; the caller reads the row again.
///
/// # Errors
/// The database (a [`End::NotStarted`] of a console row is refused by the table).
pub async fn end_pending(
    store: &Store,
    owner: &Owner,
    id: Uuid,
    end: &End,
    at: Timestamp,
    which: Unsubmitted,
) -> Result<bool, StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let ended = end_pending_in(&mut tx, owner, id, end, at, which).await?;
    tx.commit().await?;
    Ok(ended)
}

/// [`end_pending`] in the caller's transaction, for an end that commits with something else.
///
/// # Errors
/// As [`end_pending`].
pub(crate) async fn end_pending_in(
    tx: &mut TenantTx,
    owner: &Owner,
    id: Uuid,
    end: &End,
    at: Timestamp,
    which: Unsubmitted,
) -> Result<bool, StoreError> {
    let expires = later(at, RESULT_LIFE)?;
    let done = sqlx::query!(
        "UPDATE console_statements SET state = $5, error_class = $6, error = $7, \
             finished_at = to_timestamp($8::bigint / 1000000.0), updated_at = to_timestamp($8::bigint / 1000000.0), \
             expires_at = greatest(expires_at, to_timestamp($9::bigint / 1000000.0)), \
             cancel_reason = CASE WHEN $11::boolean THEN NULL ELSE cancel_reason END, \
             cancel_detail = CASE WHEN $11::boolean THEN NULL ELSE cancel_detail END, \
             cancel_marked_at = CASE WHEN $11::boolean THEN NULL ELSE cancel_marked_at END \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND owner_principal = $4 \
           AND state = 'pending' AND (NOT $10::boolean OR member_id IS NULL)",
        owner.org_id,
        owner.workspace_id,
        id,
        owner.principal,
        end.state().as_str(),
        end.class(),
        end.error(),
        at.as_microsecond(),
        expires.as_microsecond(),
        which == Unsubmitted::Only,
        end.clears_mark(),
    )
    .execute(&mut **tx)
    .await?;
    let ended = done.rows_affected() == 1;
    if ended {
        record_ends(tx, owner.org_id, owner.workspace_id, Ends::Ids(&[id])).await?;
    }
    Ok(ended)
}

/// A page read found a row over the console's 64 MiB: the `succeeded` statement becomes `failed`
/// [`ROW_TOO_LARGE`] (Rows). `false` when the row is not the owner's or not `succeeded`. `finished_at` and the
/// expiry stay the end's.
///
/// # Errors
/// The database.
pub async fn row_too_large(
    store: &Store,
    owner: &Owner,
    id: Uuid,
    at: Timestamp,
) -> Result<bool, StoreError> {
    let error = ErrorDetail::Platform(ROW_TOO_LARGE_MESSAGE).to_value();
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let done = sqlx::query!(
        "UPDATE console_statements SET state = 'failed', error_class = $5, error = $6, \
             updated_at = to_timestamp($7::bigint / 1000000.0) \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND owner_principal = $4 AND state = 'succeeded'",
        owner.org_id,
        owner.workspace_id,
        id,
        owner.principal,
        ROW_TOO_LARGE,
        error,
        at.as_microsecond(),
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(done.rows_affected() == 1)
}

/// The live compute named by `name_key` in the workspace: its id and its name as written. `None` for no such
/// compute, or a deleted one.
///
/// # Errors
/// The database.
pub async fn compute_named(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    name_key: &str,
) -> Result<Option<(Uuid, String)>, StoreError> {
    let mut tx = store.workspace(org_id, workspace_id).await?;
    let row = sqlx::query!(
        "SELECT id, name FROM computes \
         WHERE org_id = $1 AND workspace_id = $2 AND name_key = $3 AND deleted_at IS NULL",
        org_id,
        workspace_id,
        name_key,
    )
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row.map(|r| (r.id, r.name)))
}

/// Where a statement's calls go: its compute's name (the answer's `compute`), and its member's in-cell address
/// while the member is not gone (no row, or `stopped`/`failed`: a draining member serves until its grace
/// ends).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    /// The compute's name (a deleted compute's too).
    pub compute_name: String,
    /// The member's address; `None` when the statement names no member or the member is gone.
    pub member_address: Option<String>,
    /// The member's catalog calls take a statement's signed assertion (`act_as_path = 'statement'`, C-6); `false`
    /// when the member is gone.
    pub member_act_as_statement: bool,
}

/// The [`Placement`] of a statement on `compute_id` with `member_id`. `None` when the compute row is gone.
///
/// # Errors
/// The database.
pub async fn placement(
    store: &Store,
    owner: &Owner,
    compute_id: Uuid,
    member_id: Option<Uuid>,
) -> Result<Option<Placement>, StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let row = sqlx::query!(
        "SELECT c.name, m.address, coalesce(m.act_as_path = 'statement', false) AS \"act_as_statement!\" \
         FROM computes c \
         LEFT JOIN compute_members m ON m.org_id = c.org_id AND m.workspace_id = c.workspace_id \
              AND m.compute_id = c.id AND m.id = $4 AND m.state NOT IN ('stopped', 'failed') \
         WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.id = $3",
        owner.org_id,
        owner.workspace_id,
        compute_id,
        member_id,
    )
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row.map(|r| Placement {
        compute_name: r.name,
        member_address: r.address,
        member_act_as_statement: r.act_as_statement,
    }))
}

/// What a statement route does with a compute before it submits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForStatement {
    /// A member takes sessions: submit to it, at its in-cell `address`.
    Serving {
        /// The member.
        member_id: Uuid,
        /// Its in-cell address.
        address: String,
        /// Its catalog calls take a statement's signed assertion (`act_as_path = 'statement'`, C-6).
        act_as_statement: bool,
    },
    /// No member takes sessions: the start gate passed and the compute is starting (the row stays `pending`).
    Starting(Asked),
}

/// The start gate for a statement, on every call: the compute row is read without a lock and, when it is live and
/// should run, the gate is asked on it and the outside causes; then a member that takes sessions answers at once
/// and nothing is written (a busy compute never takes a write and a pass per statement). A compute a person
/// stopped or deleted is never served by a member the reconcile has not stopped yet. Otherwise [`ask_start`] with
/// [`AskedStart::Statement`], whose locked read answers.
///
/// # Errors
/// [`AskError::Refused`] (the caller answers with [`crate::refusal::GateRefusal::error_class`]),
/// [`AskError::NotFound`], or the database.
pub async fn start_for_statement(
    store: &Store,
    key: &ComputeKey,
    outside: &Outside,
    admission: &Admission,
) -> Result<ForStatement, AskError> {
    let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
    if gate_unlocked(&mut tx, key, AskedStart::Statement, outside).await? != Gate::Open {
        tx.commit().await?;
        return Ok(ForStatement::Starting(
            ask_start(store, key, AskedStart::Statement, outside, admission).await?,
        ));
    }
    let serving = serving_member(&mut tx, key).await?;
    tx.commit().await?;
    if let Some(ServingMember {
        member_id,
        address,
        act_as_statement,
    }) = serving
    {
        return Ok(ForStatement::Serving {
            member_id,
            address,
            act_as_statement,
        });
    }
    Ok(ForStatement::Starting(
        ask_start(store, key, AskedStart::Statement, outside, admission).await?,
    ))
}

/// A member that takes sessions, as [`serving_member`] reads it.
pub(crate) struct ServingMember {
    pub(crate) member_id: Uuid,
    pub(crate) address: String,
    pub(crate) act_as_statement: bool,
}

/// The newest member of the compute that takes sessions, with its in-cell address and act-as path.
pub(crate) async fn serving_member(
    tx: &mut sqlx::PgConnection,
    key: &ComputeKey,
) -> Result<Option<ServingMember>, StoreError> {
    let serving = sqlx::query!(
        "SELECT id, address AS \"address!\", act_as_path = 'statement' AS \"act_as_statement!\" \
         FROM compute_members \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
           AND state = 'running' AND accepts_new AND address IS NOT NULL \
         ORDER BY created_at DESC, id LIMIT 1",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(StoreError::Database)?;
    Ok(serving.map(|m| ServingMember {
        member_id: m.id,
        address: m.address,
        act_as_statement: m.act_as_statement,
    }))
}

/// Where a start a statement waits on is, read **without writing**: the route that waits polls this, so a wait
/// never takes a write a poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Waiting {
    /// A member takes sessions: submit to it.
    Serving {
        /// The member.
        member_id: Uuid,
        /// Its in-cell address.
        address: String,
        /// Its catalog calls take a statement's signed assertion (`act_as_path = 'statement'`, C-6).
        act_as_statement: bool,
    },
    /// The compute should run and the gate passes, but no member takes sessions yet.
    Starting,
    /// The gate passes and the compute's start waits for a start slot.
    Queued,
    /// The compute is no longer asked to run (a person stopped or deleted it, it is gone, or its start got no start
    /// slot), or the gate refuses now: the statement will not run on this start.
    Off(NotRun),
}

/// The [`Waiting`] of a compute a statement waits on: the start gate on the unlocked compute row and the
/// outside causes, then the serving member.
///
/// # Errors
/// The database.
pub async fn waiting_for_start(
    store: &Store,
    key: &ComputeKey,
    outside: &Outside,
) -> Result<Waiting, StoreError> {
    let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
    let gate = match gate_unlocked(&mut tx, key, AskedStart::Statement, outside).await {
        Ok(gate) => gate,
        Err(
            AskError::Refused(_)
            | AskError::NotFound
            | AskError::NotRunning
            | AskError::Full(_)
            | AskError::Quota(_),
        ) => Gate::Closed,
        Err(AskError::Store(e)) => return Err(e),
    };
    let serving = if gate == Gate::Open {
        serving_member(&mut tx, key).await?
    } else {
        None
    };
    let ended = if gate == Gate::Closed {
        ended_turn(&mut tx, key).await?
    } else {
        None
    };
    tx.commit().await?;
    Ok(match (gate, serving) {
        (Gate::Closed, _) => Waiting::Off(ended.map_or(NotRun::NoMember, NotRun::from)),
        (Gate::Queued, _) => Waiting::Queued,
        (Gate::Open, None) => Waiting::Starting,
        (Gate::Open, Some(m)) => Waiting::Serving {
            member_id: m.member_id,
            address: m.address,
            act_as_statement: m.act_as_statement,
        },
    })
}

/// Why the compute's last asked start got no start slot, until the next start is asked.
async fn ended_turn(
    tx: &mut sqlx::PgConnection,
    key: &ComputeKey,
) -> Result<Option<EndedAs>, StoreError> {
    let stored = sqlx::query_scalar!(
        "SELECT start_ended_as FROM compute_claims \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
    start_queue::ended_as(stored.as_deref())
}

/// What a [`Reattach`] learned of a `pending` row past the resubmit window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reattached {
    /// The engine has the operation and runs it: the row becomes `running` on that member.
    Running {
        /// The member that runs it.
        member_id: Uuid,
        /// The engine's handle.
        engine_handle: Option<String>,
    },
    /// The engine has the operation and it ended.
    Ended(End),
    /// The engine does not have it, or released it (abandoned), or no member could be asked: the row ends
    /// `failed` [`OUTCOME_UNKNOWN`], or [`NOT_RUN`] when it names no member (never submitted).
    Unknown,
}

/// A statement's operation as the housekeeping reads it: the ids a [`Reattach`] looks it up by, whose session it
/// is in and where, and nothing of the request (the loop's role reads only these columns of the table).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldOperation {
    /// `org_id`.
    pub org_id: Uuid,
    /// `workspace_id`.
    pub workspace_id: Uuid,
    /// `id`.
    pub id: Uuid,
    /// The row is a call that one process runs from its submit to its rows (`origin` `mcp` or `lineage`): nothing
    /// reattaches it, and only such a row may end [`End::NotStarted`].
    pub one_call: bool,
    /// `compute_id`.
    pub compute_id: Uuid,
    /// `member_id`, if the route recorded one.
    pub member_id: Option<Uuid>,
    /// That member's in-cell address, while it is not stopped or failed.
    pub address: Option<String>,
    /// That member's catalog calls take a statement's signed assertion (`act_as_path = 'statement'`, C-6).
    pub act_as_statement: bool,
    /// `created_at`: the time the statement's assertion is signed at.
    pub created_at: Timestamp,
    /// `owner_principal`: the session's user.
    pub owner_principal: Uuid,
    /// `session_id`.
    pub session_id: Uuid,
    /// `operation_id`.
    pub operation_id: Uuid,
    /// `writes`: what its session may do.
    pub mode: SessionMode,
    /// `engine_handle`.
    pub engine_handle: Option<String>,
}

/// Reattaches to a `pending` statement's operation by its stored ids. It **never submits**: a statement is
/// executed at most once whichever call a restart cuts.
///
/// The housekeeping calls it inside its fenced transaction, before the step's first write, one row after
/// another: each call is cut at [`REATTACH_CALL`] (and answers [`Reattached::Unknown`] then), and a step makes
/// at most [`PENDING_BATCH`] calls within [`REATTACH_BUDGET`]. An [`End::NotStarted`] answer for a console row
/// (which the table refuses) is taken as [`Reattached::Unknown`].
pub trait Reattach: Send + Sync {
    /// Looks the statement's operation up on the row's one member (`member_id`; a row with none is never handed
    /// to it). A [`Reattached::Running`] on another member is taken as [`Reattached::Unknown`].
    fn reattach<'a>(&'a self, statement: &'a HeldOperation) -> BoxFuture<'a, Reattached>;

    /// How a `running` row's operation ended (of a `succeeded` row only the keeping counts, its answer is not read): `None` while it runs, and when its member gave no answer (the row
    /// stays; the next turn asks again). A running operation asked about is kept from then on by this process.
    /// [`End::NotStarted`] is taken as `None`: a running row was started.
    fn follow<'a>(&'a self, statement: &'a HeldOperation) -> BoxFuture<'a, Option<End>>;

    /// Frees what the members hold for removed rows. Returns at once and is best effort: an engine frees an idle
    /// session by itself later.
    fn release(&self, removed: Vec<HeldOperation>);

    /// Cancels the operations of rows the step ended [`TIME_LIMIT`] (those that name a reachable member; never a
    /// `run_query` row, which [`MCP_LIFE`] ends first). Their sessions stay until the rows expire. Returns
    /// at once and is best effort, after the rows' final write: the engine's own limit stops what this misses. By
    /// default nothing, for a process with no engine.
    fn cancel(&self, timed_out: Vec<HeldOperation>) {
        let _ = timed_out;
    }

    /// Cancels `run_query` statements the housekeeping ended ([`MCP_LIFE`]) and frees their sessions. Returns at
    /// once and is best effort, as [`Self::release`].
    fn stop(&self, _ended: Vec<HeldOperation>) {}
}

/// A [`Reattach`] that finds nothing: every `pending` row past the window ends [`OUTCOME_UNKNOWN`]. For a process
/// with no engine client yet.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoReattach;

impl Reattach for NoReattach {
    fn reattach<'a>(&'a self, _statement: &'a HeldOperation) -> BoxFuture<'a, Reattached> {
        Box::pin(async { Reattached::Unknown })
    }

    fn follow<'a>(&'a self, _statement: &'a HeldOperation) -> BoxFuture<'a, Option<End>> {
        Box::pin(async { None })
    }

    fn release(&self, _removed: Vec<HeldOperation>) {}
}

/// A [`HeldOperation`] as its queries read it.
#[derive(sqlx::FromRow)]
struct HeldRow {
    org_id: Uuid,
    workspace_id: Uuid,
    id: Uuid,
    one_call: bool,
    load: bool,
    compute_id: Uuid,
    member_id: Option<Uuid>,
    address: Option<String>,
    act_as_statement: bool,
    created_us: i64,
    owner_principal: Uuid,
    session_id: Uuid,
    operation_id: Uuid,
    writes: bool,
    engine_handle: Option<String>,
}

impl From<HeldRow> for HeldOperation {
    fn from(r: HeldRow) -> Self {
        Self {
            org_id: r.org_id,
            workspace_id: r.workspace_id,
            id: r.id,
            one_call: r.one_call,
            compute_id: r.compute_id,
            member_id: r.member_id,
            address: r.address,
            act_as_statement: r.act_as_statement,
            // A time out of jiff's range (none Postgres writes for `now()`) signs an assertion already expired.
            created_at: Timestamp::from_microsecond(r.created_us).unwrap_or(Timestamp::UNIX_EPOCH),
            owner_principal: r.owner_principal,
            session_id: r.session_id,
            operation_id: r.operation_id,
            mode: mode(r.load, r.writes),
            engine_handle: r.engine_handle,
        }
    }
}

/// The open statements of a budget's stop, oldest first, without the ones in `tried`; with each, whether it is a
/// load's append, which a budget leaves alone. The platform's own reads of a view's lineage are not among them.
/// `dimension` and `value` are the budget's: the whole workspace, or one compute by its id.
///
/// # Errors
/// [`StoreError::Database`].
pub(crate) async fn open_in_scope(
    tx: &mut TenantTx,
    (org, workspace): (Uuid, Uuid),
    (dimension, value): (&str, &str),
    tried: &[Uuid],
    limit: i64,
) -> Result<Vec<(HeldOperation, bool)>, StoreError> {
    let rows = sqlx::query_as::<_, HeldRow>(
        "SELECT s.org_id, s.workspace_id, s.id, s.origin IN ('mcp', 'lineage') AS one_call, \
             s.origin = 'load' AS load, s.compute_id, \
             s.member_id, m.address, coalesce(m.act_as_path = 'statement', false) AS act_as_statement, \
             (extract(epoch FROM s.created_at) * 1000000)::bigint AS created_us, s.owner_principal, s.session_id, \
             s.operation_id, s.writes, s.engine_handle \
         FROM console_statements s \
         LEFT JOIN compute_members m ON m.org_id = s.org_id AND m.workspace_id = s.workspace_id \
             AND m.compute_id = s.compute_id AND m.id = s.member_id AND m.state NOT IN ('stopped', 'failed') \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.state IN ('pending', 'running') \
           AND s.origin <> 'lineage' \
           AND ($3 = 'workspace' OR ($3 = 'compute' AND s.compute_id::text = $4)) \
           AND s.id <> ALL($5) \
         ORDER BY s.created_at, s.id LIMIT $6",
    )
    .bind(org)
    .bind(workspace)
    .bind(dimension)
    .bind(value)
    .bind(tried)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await
    .map_err(StoreError::Database)?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let append = row.load && row.writes;
            (HeldOperation::from(row), append)
        })
        .collect())
}

/// The statements' housekeeping, registered in the install's housekeeping loop: every [`HOUSEKEEPING_PERIOD`],
/// one workspace a step, it removes final rows past `expires_at`, ends `running` rows whose member is gone (no
/// row, or `stopped`/`failed`: a draining member serves until its grace ends) with [`MEMBER_LOST`], and ends
/// each `pending` row past [`RESUBMIT_WINDOW`] as its [`Reattach`] answers, and ends each open row past
/// [`STATEMENT_TIME_LIMIT`] with [`TIME_LIMIT`], then cancels it in the engine.
#[derive(Clone)]
pub struct StatementHousekeeping {
    reattach: Arc<dyn Reattach>,
}

impl std::fmt::Debug for StatementHousekeeping {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatementHousekeeping")
            .finish_non_exhaustive()
    }
}

/// The statements' work, registered by every process that runs the housekeeping loop (as the records area's
/// `records_work`): one [`StatementHousekeeping`] with the engine's reattach.
#[must_use]
pub fn statements_work(reattach: Arc<dyn Reattach>) -> Vec<Arc<dyn Work>> {
    vec![Arc::new(StatementHousekeeping::new(reattach))]
}

impl StatementHousekeeping {
    /// With the engine's reattach.
    #[must_use]
    pub fn new(reattach: Arc<dyn Reattach>) -> Self {
        Self { reattach }
    }

    /// Asks the [`Reattach`] about each row, within [`REATTACH_CALL`] each and [`REATTACH_BUDGET`] together; the
    /// rows the budget leaves out are not answered.
    async fn ask(
        &self,
        pending: Vec<HeldOperation>,
    ) -> Result<Vec<(HeldOperation, Reattached)>, StoreError> {
        let deadline = tokio::time::Instant::now() + REATTACH_BUDGET;
        let mut answers = Vec::with_capacity(pending.len());
        for s in pending {
            // A row that names no member was never submitted: there is no one to ask.
            let Some(member) = s.member_id else {
                answers.push((s, Reattached::Unknown));
                continue;
            };
            if deadline.saturating_duration_since(tokio::time::Instant::now()) < REATTACH_CALL {
                break;
            }
            let answer = tokio::time::timeout(REATTACH_CALL, self.reattach.reattach(&s))
                .await
                .unwrap_or(Reattached::Unknown);
            let answer = match answer {
                Reattached::Ended(End::NotStarted) if !s.one_call => Reattached::Unknown,
                Reattached::Running { member_id, .. } if member_id != member => Reattached::Unknown,
                a => a,
            };
            answers.push((s, answer));
        }
        Ok(answers)
    }

    /// Asks about each running or succeeded row, all at once, within [`REATTACH_CALL`]: the ends that came.
    async fn follow(&self, running: Vec<HeldOperation>) -> Vec<(HeldOperation, End)> {
        let mut calls = tokio::task::JoinSet::new();
        for s in running {
            let reattach = Arc::clone(&self.reattach);
            calls.spawn(async move {
                let end = tokio::time::timeout(REATTACH_CALL, reattach.follow(&s)).await;
                (s, end.ok().flatten())
            });
        }
        let mut ends = Vec::new();
        while let Some(answer) = calls.join_next().await {
            // A call that panicked is a call with no answer.
            if let Ok((s, Some(end))) = answer
                && end != End::NotStarted
            {
                ends.push((s, end));
            }
        }
        ends
    }

    async fn step(&self, tx: &mut CrossOrgTx, now: Timestamp) -> Result<Step, StoreError> {
        let window_start = now
            .checked_sub(RESUBMIT_WINDOW)
            .map_err(|e| StoreError::Refused(format!("console_statements: {now} - window: {e}")))?;
        let follow_before = now
            .checked_sub(FOLLOW_EVERY)
            .map_err(|e| StoreError::Refused(format!("console_statements: {now} - follow: {e}")))?;
        let limit_start = now
            .checked_sub(STATEMENT_TIME_LIMIT)
            .map_err(|e| StoreError::Refused(format!("console_statements: {now} - limit: {e}")))?;
        let mcp_before = now.checked_sub(MCP_LIFE).map_err(|e| {
            StoreError::Refused(format!("console_statements: {now} - run_query: {e}"))
        })?;
        let expires = later(now, RESULT_LIFE)?;
        // No holder: the role reads every organization and writes nothing. Find one workspace with work.
        sqlx::query!(
            "SELECT set_config('krishiv.org_id', '', true) AS org, set_config('krishiv.workspace_id', '', true) AS ws"
        )
        .fetch_one(&mut **tx)
        .await?;
        let Some(holder) = sqlx::query!(
            "(SELECT org_id AS \"org_id!\", workspace_id AS \"workspace_id!\" FROM console_statements \
              WHERE finished_at IS NOT NULL AND expires_at <= to_timestamp($1::bigint / 1000000.0) LIMIT 1) \
             UNION ALL \
             (SELECT org_id, workspace_id FROM console_statements \
              WHERE state = 'pending' AND origin NOT IN ('mcp', 'lineage') AND created_at <= to_timestamp($2::bigint / 1000000.0) LIMIT 1) \
             UNION ALL \
             (SELECT s.org_id, s.workspace_id FROM console_statements s \
              WHERE s.state = 'running' AND NOT EXISTS ( \
                  SELECT 1 FROM compute_members m \
                  WHERE m.org_id = s.org_id AND m.workspace_id = s.workspace_id AND m.id = s.member_id \
                    AND m.state NOT IN ('stopped', 'failed')) \
              LIMIT 1) \
             UNION ALL \
             (SELECT org_id, workspace_id FROM console_statements \
              WHERE state IN ('pending', 'running') AND origin NOT IN ('mcp', 'lineage') \
                AND coalesce(submitted_at, created_at) <= to_timestamp($5::bigint / 1000000.0) LIMIT 1) \
             UNION ALL \
             (SELECT org_id, workspace_id FROM console_statements \
              WHERE (state = 'running' OR state = 'succeeded' AND expires_at > to_timestamp($1::bigint / 1000000.0)) \
                AND origin NOT IN ('mcp', 'lineage') AND updated_at <= to_timestamp($3::bigint / 1000000.0) \
              ORDER BY updated_at LIMIT 1) \
             UNION ALL \
             (SELECT org_id, workspace_id FROM console_statements \
              WHERE state IN ('pending', 'running') AND origin IN ('mcp', 'lineage') \
                AND created_at <= to_timestamp($4::bigint / 1000000.0) LIMIT 1) \
             LIMIT 1",
            now.as_microsecond(),
            window_start.as_microsecond(),
            follow_before.as_microsecond(),
            mcp_before.as_microsecond(),
            limit_start.as_microsecond(),
        )
        .fetch_optional(&mut **tx)
        .await?
        else {
            return Ok(Step::Done);
        };
        sqlx::query!(
            "SELECT set_config('krishiv.org_id', $1, true) AS org, set_config('krishiv.workspace_id', $2, true) AS ws",
            holder.org_id.to_string(),
            holder.workspace_id.to_string(),
        )
        .fetch_one(&mut **tx)
        .await?;
        let pending: Vec<HeldOperation> = sqlx::query_as!(
            HeldRow,
            "SELECT s.org_id, s.workspace_id, s.id, s.origin IN ('mcp', 'lineage') AS \"one_call!\", s.origin = 'load' AS \"load!\", s.compute_id, s.member_id, \
                    m.address AS \"address?\", coalesce(m.act_as_path = 'statement', false) AS \"act_as_statement!\", \
                    (extract(epoch FROM s.created_at) * 1000000)::bigint AS \"created_us!\", s.owner_principal, s.session_id, s.operation_id, s.writes, s.engine_handle \
             FROM console_statements s \
             LEFT JOIN compute_members m ON m.org_id = s.org_id AND m.workspace_id = s.workspace_id \
                  AND m.compute_id = s.compute_id AND m.id = s.member_id AND m.state NOT IN ('stopped', 'failed') \
             WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.state = 'pending' \
               AND s.origin NOT IN ('mcp', 'lineage') AND s.created_at <= to_timestamp($3::bigint / 1000000.0) \
             ORDER BY s.created_at, s.id LIMIT $4",
            holder.org_id,
            holder.workspace_id,
            window_start.as_microsecond(),
            PENDING_BATCH,
        )
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(HeldOperation::from)
        .collect();
        let due: Vec<HeldOperation> = sqlx::query_as!(
            HeldRow,
            "SELECT s.org_id, s.workspace_id, s.id, s.origin IN ('mcp', 'lineage') AS \"one_call!\", s.origin = 'load' AS \"load!\", s.compute_id, s.member_id, \
                    m.address AS \"address?\", coalesce(m.act_as_path = 'statement', false) AS \"act_as_statement!\", \
                    (extract(epoch FROM s.created_at) * 1000000)::bigint AS \"created_us!\", s.owner_principal, s.session_id, s.operation_id, s.writes, s.engine_handle \
             FROM console_statements s \
             LEFT JOIN compute_members m ON m.org_id = s.org_id AND m.workspace_id = s.workspace_id \
                  AND m.compute_id = s.compute_id AND m.id = s.member_id AND m.state NOT IN ('stopped', 'failed') \
             WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.updated_at <= to_timestamp($3::bigint / 1000000.0) \
               AND s.origin NOT IN ('mcp', 'lineage') AND (s.state = 'running' OR s.state = 'succeeded' AND s.expires_at > to_timestamp($5::bigint / 1000000.0)) \
             ORDER BY s.updated_at, s.id LIMIT $4",
            holder.org_id,
            holder.workspace_id,
            follow_before.as_microsecond(),
            FOLLOW_BATCH,
            now.as_microsecond(),
        )
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(HeldOperation::from)
        .collect();
        let followed: Vec<Uuid> = due.iter().map(|s| s.id).collect();
        // A row whose member is gone is ended below; one with no address yet waits for the next turn.
        let reachable = due.into_iter().filter(|s| s.address.is_some()).collect();
        // Ask the engine first, before this step's first write, so no row lock is held across a call. Each end below
        // holds only if the row still names the member read here: a route that recorded a member meanwhile
        // ([`submitting`]) keeps the row `pending` for the next step.
        let answers = self.ask(pending).await?;
        let ends = self.follow(reachable).await;
        let removed: Vec<HeldOperation> = sqlx::query_as!(
            HeldRow,
            "DELETE FROM console_statements s WHERE (s.org_id, s.workspace_id, s.id) IN ( \
                 SELECT org_id, workspace_id, id FROM console_statements \
                 WHERE org_id = $1 AND workspace_id = $2 AND finished_at IS NOT NULL \
                   AND expires_at <= to_timestamp($3::bigint / 1000000.0) \
                 LIMIT $4) \
             RETURNING s.org_id, s.workspace_id, s.id, s.origin IN ('mcp', 'lineage') AS \"one_call!\", s.origin = 'load' AS \"load!\", s.compute_id, s.member_id, \
                 (SELECT m.address FROM compute_members m \
                  WHERE m.org_id = s.org_id AND m.workspace_id = s.workspace_id AND m.compute_id = s.compute_id \
                    AND m.id = s.member_id AND m.state NOT IN ('stopped', 'failed')) AS \"address?\", \
                 coalesce((SELECT m.act_as_path = 'statement' FROM compute_members m \
                  WHERE m.org_id = s.org_id AND m.workspace_id = s.workspace_id AND m.compute_id = s.compute_id \
                    AND m.id = s.member_id AND m.state NOT IN ('stopped', 'failed')), false) AS \"act_as_statement!\", \
                 (extract(epoch FROM s.created_at) * 1000000)::bigint AS \"created_us!\", s.owner_principal, s.session_id, s.operation_id, s.writes, s.engine_handle",
            holder.org_id,
            holder.workspace_id,
            now.as_microsecond(),
            BATCH,
        )
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(HeldOperation::from)
        .collect();
        // Open rows past the time limit end first: no answer of this step's calls ends them otherwise (each end
        // below holds only for a row still open).
        let timed_out: Vec<HeldOperation> = sqlx::query_as!(
            HeldRow,
            "UPDATE console_statements s SET state = 'failed', error_class = $3, error = $4, \
                 finished_at = to_timestamp($5::bigint / 1000000.0), updated_at = to_timestamp($5::bigint / 1000000.0), \
                 expires_at = greatest(s.expires_at, to_timestamp($6::bigint / 1000000.0)) \
             WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.state IN ('pending', 'running') AND s.origin NOT IN ('mcp', 'lineage') \
               AND coalesce(s.submitted_at, s.created_at) <= to_timestamp($7::bigint / 1000000.0) \
             RETURNING s.org_id, s.workspace_id, s.id, s.origin IN ('mcp', 'lineage') AS \"one_call!\", s.origin = 'load' AS \"load!\", s.compute_id, s.member_id, \
                 (SELECT m.address FROM compute_members m \
                  WHERE m.org_id = s.org_id AND m.workspace_id = s.workspace_id AND m.compute_id = s.compute_id \
                    AND m.id = s.member_id AND m.state NOT IN ('stopped', 'failed')) AS \"address?\", \
                 coalesce((SELECT m.act_as_path = 'statement' FROM compute_members m \
                  WHERE m.org_id = s.org_id AND m.workspace_id = s.workspace_id AND m.compute_id = s.compute_id \
                    AND m.id = s.member_id AND m.state NOT IN ('stopped', 'failed')), false) AS \"act_as_statement!\", \
                 (extract(epoch FROM s.created_at) * 1000000)::bigint AS \"created_us!\", s.owner_principal, s.session_id, s.operation_id, s.writes, s.engine_handle",
            holder.org_id,
            holder.workspace_id,
            TIME_LIMIT,
            ErrorDetail::Platform(TIME_LIMIT_MESSAGE).to_value(),
            now.as_microsecond(),
            expires.as_microsecond(),
            limit_start.as_microsecond(),
        )
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(HeldOperation::from)
        .collect();
        let lost = ErrorDetail::Platform(MEMBER_LOST_MESSAGE).to_value();
        // The lost end names the rows it took (`RETURNING`, the role's `id` column grant; never a row's class), so
        // their queries' platform ends are exactly these, with the class this step writes (Fable 3e5d290 finding 1:
        // a locking read before it would miss rows that join the set between the two statements).
        let mut ended: Vec<(Uuid, Option<String>)> = sqlx::query_scalar::<_, Uuid>(
            "UPDATE console_statements s SET state = 'failed', error_class = $3, error = $4, \
                 finished_at = to_timestamp($5::bigint / 1000000.0), updated_at = to_timestamp($5::bigint / 1000000.0), \
                 expires_at = greatest(s.expires_at, to_timestamp($6::bigint / 1000000.0)) \
             WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.state = 'running' AND NOT EXISTS ( \
                 SELECT 1 FROM compute_members m \
                 WHERE m.org_id = s.org_id AND m.workspace_id = s.workspace_id AND m.id = s.member_id \
                   AND m.state NOT IN ('stopped', 'failed')) \
             RETURNING s.id",
        )
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .bind(MEMBER_LOST)
        .bind(&lost)
        .bind(now.as_microsecond())
        .bind(expires.as_microsecond())
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|id| (id, Some(MEMBER_LOST.to_owned())))
        .collect();
        ended.extend(
            timed_out
                .iter()
                .map(|s| (s.id, Some(TIME_LIMIT.to_owned()))),
        );
        // A `run_query` row no process answers any more. Its rows are read by nobody, so it is stopped, not followed.
        let stopped: Vec<HeldOperation> = sqlx::query_as::<_, HeldRow>(
            "UPDATE console_statements s SET \
                 state = CASE WHEN s.state = 'pending' AND s.member_id IS NULL THEN 'not_started' ELSE 'cancelled' END, \
                 finished_at = to_timestamp($4::bigint / 1000000.0), updated_at = to_timestamp($4::bigint / 1000000.0), \
                 expires_at = greatest(s.expires_at, to_timestamp($5::bigint / 1000000.0)), \
                 cancel_reason = NULL, cancel_detail = NULL, cancel_marked_at = NULL \
             WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.origin IN ('mcp', 'lineage') AND s.state IN ('pending', 'running') \
               AND s.created_at <= to_timestamp($3::bigint / 1000000.0) \
             RETURNING s.org_id, s.workspace_id, s.id, s.origin IN ('mcp', 'lineage') AS one_call, s.origin = 'load' AS load, s.compute_id, s.member_id, \
                 (SELECT m.address FROM compute_members m \
                  WHERE m.org_id = s.org_id AND m.workspace_id = s.workspace_id AND m.compute_id = s.compute_id \
                    AND m.id = s.member_id AND m.state NOT IN ('stopped', 'failed')) AS address, \
                 coalesce((SELECT m.act_as_path = 'statement' FROM compute_members m \
                  WHERE m.org_id = s.org_id AND m.workspace_id = s.workspace_id AND m.compute_id = s.compute_id \
                    AND m.id = s.member_id AND m.state NOT IN ('stopped', 'failed')), false) AS act_as_statement, \
                 (extract(epoch FROM s.created_at) * 1000000)::bigint AS created_us, \
                 s.owner_principal, s.session_id, s.operation_id, s.writes, s.engine_handle",
        )
        .bind(holder.org_id)
        .bind(holder.workspace_id)
        .bind(mcp_before.as_microsecond())
        .bind(now.as_microsecond())
        .bind(expires.as_microsecond())
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(HeldOperation::from)
        .collect();
        ended.extend(stopped.iter().map(|s| (s.id, None)));
        for (s, end) in ends {
            let done = sqlx::query!(
                "UPDATE console_statements SET state = $4, error_class = $5, error = $6, \
                     finished_at = to_timestamp($7::bigint / 1000000.0), \
                     updated_at = to_timestamp($7::bigint / 1000000.0), \
                     expires_at = greatest(expires_at, to_timestamp($8::bigint / 1000000.0)) \
                 WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state = 'running'",
                s.org_id,
                s.workspace_id,
                s.id,
                end.state().as_str(),
                end.class(),
                end.error(),
                now.as_microsecond(),
                expires.as_microsecond(),
            )
            .execute(&mut **tx)
            .await?;
            if done.rows_affected() == 1 {
                ended.push((s.id, end.class().map(str::to_owned)));
            }
        }
        // Asked, answered or not: not due again before the next turn (one silent member never holds the step).
        sqlx::query!(
            "UPDATE console_statements SET updated_at = to_timestamp($4::bigint / 1000000.0) \
             WHERE org_id = $1 AND workspace_id = $2 AND id = ANY($3) AND state IN ('running', 'succeeded')",
            holder.org_id,
            holder.workspace_id,
            &followed,
            now.as_microsecond(),
        )
        .execute(&mut **tx)
        .await?;
        for (s, answer) in answers {
            let end = match answer {
                Reattached::Running {
                    member_id,
                    engine_handle,
                } => {
                    sqlx::query!(
                        "UPDATE console_statements SET state = 'running', member_id = $4, engine_handle = $5, \
                             submitted_at = coalesce(submitted_at, to_timestamp($6::bigint / 1000000.0)), \
                             updated_at = to_timestamp($6::bigint / 1000000.0) \
                         WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state = 'pending' \
                           AND member_id IS NOT DISTINCT FROM $7",
                        s.org_id,
                        s.workspace_id,
                        s.id,
                        member_id,
                        engine_handle,
                        now.as_microsecond(),
                        s.member_id,
                    )
                    .execute(&mut **tx)
                    .await?;
                    continue;
                }
                Reattached::Ended(end) => end,
                Reattached::Unknown if s.member_id.is_none() => End::Failed {
                    class: NOT_RUN.to_owned(),
                    error: Some(ErrorDetail::Platform(NOT_RUN_MESSAGE)),
                },
                Reattached::Unknown => End::Failed {
                    class: OUTCOME_UNKNOWN.to_owned(),
                    error: Some(ErrorDetail::Platform(OUTCOME_UNKNOWN_MESSAGE)),
                },
            };
            let done = sqlx::query!(
                "UPDATE console_statements SET state = $4, error_class = $5, error = $6, \
                     finished_at = to_timestamp($7::bigint / 1000000.0), \
                     updated_at = to_timestamp($7::bigint / 1000000.0), \
                     expires_at = greatest(expires_at, to_timestamp($8::bigint / 1000000.0)) \
                 WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state = 'pending' \
                   AND member_id IS NOT DISTINCT FROM $9",
                s.org_id,
                s.workspace_id,
                s.id,
                end.state().as_str(),
                end.class(),
                end.error(),
                now.as_microsecond(),
                expires.as_microsecond(),
                s.member_id,
            )
            .execute(&mut **tx)
            .await?;
            if done.rows_affected() == 1 {
                ended.push((s.id, end.class().map(str::to_owned)));
            }
        }
        // Their queries' platform ends, in this transaction.
        record_ends(
            tx,
            holder.org_id,
            holder.workspace_id,
            Ends::Classed(&ended),
        )
        .await?;
        // Their rows read as gone already (`expires_at` is past), so a rolled back step loses nothing.
        self.reattach.release(
            removed
                .into_iter()
                .filter(|s| s.address.is_some())
                .collect(),
        );
        self.reattach.cancel(
            timed_out
                .into_iter()
                .filter(|s| s.address.is_some())
                .collect(),
        );
        // A rolled back step leaves the row open and the operation stopped: the next step ends the row.
        self.reattach.stop(
            stopped
                .into_iter()
                .filter(|s| s.address.is_some())
                .collect(),
        );
        Ok(Step::More)
    }
}

impl Work for StatementHousekeeping {
    fn name(&self) -> &'static str {
        "computes.statements"
    }

    fn period(&self) -> SignedDuration {
        HOUSEKEEPING_PERIOD
    }

    fn runs_while_held(&self) -> bool {
        true
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx, now))
    }
}

#[cfg(test)]
mod tests;
