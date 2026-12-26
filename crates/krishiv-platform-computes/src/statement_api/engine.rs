// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the statement routes ask of a member's engine: submit an operation under ids `platformd` chose, follow
//! it, read one page of its result, cancel it. The client over the engine's internal path is
//! [`ConnectEngine`](super::ConnectEngine) (Spark Connect to the member's in-cell `address` with the member
//! certificate); the routes and their tests use this trait, so the route rules hold whatever the wire.
//!
//! **Never the compute's endpoint:** every call names one member ([`Target`]), the one the row recorded, since after
//! a replace's switch the endpoint would reach a member that never saw the operation.
//!
//! **The engine's message** (`EngineFailure::message`) is answered to the statement's owner while the member
//! holds the result and is **never stored**; the row keeps the class, the SQLSTATE and the position
//! ([`crate::statements::ErrorDetail`]).

use std::time::{Duration, SystemTime};

use arrow_array::RecordBatch;
use krishiv_platform_engine_client::load::LoadPlan;
use krishiv_platform_engine_client::{Parameters, SessionMode};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_types::log::Cause;
use serde_json::Value;
use uuid::Uuid;

use super::rows::ResultTypes;
use super::session_mode::OPERATION_CANCELED;
use crate::statements::{End, ErrorDetail, Sqlstate};

/// A submit's edge: a repeat submits only while the resubmit window has more left than this. Not the end of the
/// wait for the answer: the submit's task takes a later one too, and a row it has not answered by the window's end
/// is ended by the housekeeping's reattach.
pub const SUBMIT_CALL: Duration = Duration::from_secs(10);

/// One cancel's bound.
pub const CANCEL_CALL: Duration = Duration::from_secs(10);

/// One release's bound.
pub const RELEASE_CALL: Duration = Duration::from_secs(5);

/// One page read's bound (the frame's request deadline is 30 s).
pub const PAGE_CALL: Duration = Duration::from_secs(20);

/// The operation a call is about, on the one member that has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The member the row recorded.
    pub member_id: Uuid,
    /// Its in-cell address (`compute_members.address`).
    pub address: String,
    /// The person the session is for: the statement's owner (`platformd` checked `RUN` on the compute for them;
    /// the member's own check names this principal, never the certificate's subject). Every call names it: the
    /// engine keys a session by its user and id.
    pub principal: Uuid,
    /// The engine session id `platformd` chose.
    pub session_id: Uuid,
    /// The engine operation id `platformd` chose.
    pub operation_id: Uuid,
    /// What the session may do, as the row keeps it: every call of a session names the same. A statement started as one
    /// that only reads has [`SessionMode::Read`], whatever its owner may.
    pub mode: SessionMode,
    /// The engine's handle from the submit's answer, when it gave one.
    pub engine_handle: Option<String>,
    /// What the statement's act-as assertion is made from, when its member's catalogs act for the statement
    /// (`compute_members.act_as_path = 'statement'`, C-6); `None` on a `member_token` member. The engine signs one
    /// for every call ([`StatementSigner`]): the member keeps the latest call's credential, and a call without one
    /// clears it.
    pub act_as: Option<ActAs>,
}

/// The statement a [`Target`]'s calls act for (C-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActAs {
    /// The statement's row id: the assertion's `scope` and `jti`.
    pub statement_id: Uuid,
    /// The row's `created_at`: the assertion's `iat`, so every call of the statement sends the same one. A row is
    /// submitted within the resubmit window of it, so the assertion's 24 h outlast the statement's time limit.
    pub submitted: SystemTime,
}

impl ActAs {
    /// The statement `statement_id` created at `created_at`, when its member's catalog calls take a statement's
    /// assertion (`act_as_statement`); `None` on a `member_token` member.
    #[must_use]
    pub fn on(
        act_as_statement: bool,
        statement_id: Uuid,
        created_at: jiff::Timestamp,
    ) -> Option<Self> {
        act_as_statement.then(|| Self {
            statement_id,
            submitted: SystemTime::from(created_at),
        })
    }
}

/// Signs a statement's act-as assertion (`design/platform-c6-act-as-statement.md`).
pub trait StatementSigner: Send + Sync {
    /// The assertion member `member_id` takes for `principal` in `groups` acting for `act_as`; `None` when none can
    /// be signed now (no key yet, or the listener is not bound). The call then carries no token and the member's
    /// catalogs refuse it: a statement never reads as the member.
    fn assertion(
        &self,
        member_id: Uuid,
        principal: Uuid,
        groups: &[&str],
        act_as: ActAs,
    ) -> Option<String>;
}

/// One statement to submit. Its `Debug` leaves the text out (the text is never logged: it can hold literals).
#[derive(Clone, PartialEq)]
pub struct Submission {
    /// Where, under which ids, and for whom.
    pub target: Target,
    /// The statement.
    pub text: String,
    /// The session's current catalog, if the request named one.
    pub catalog: Option<String>,
    /// The session's current schema, if the request named one.
    pub schema: Option<String>,
    /// The statement's parameters, checked (their `Debug` shows names and types, never values).
    pub parameters: Parameters,
}

impl std::fmt::Debug for Submission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Submission")
            .field("target", &self.target)
            .field("text_len", &self.text.len())
            .field("catalog", &self.catalog)
            .field("schema", &self.schema)
            .field("parameters", &self.parameters)
            .finish()
    }
}

/// An error the engine answered for a statement. Its `Debug` leaves the message out.
#[derive(Clone, PartialEq, Eq)]
pub struct EngineFailure {
    /// The engine's error class (Spark's or `KRISHIV_*`).
    pub class: String,
    /// Its SQLSTATE, when the engine sent one.
    pub sqlstate: Option<Sqlstate>,
    /// The error's first byte in the statement's text, when the engine names one (0-based, UTF-8: the engine's
    /// unit).
    pub start: Option<u32>,
    /// Its last byte.
    pub stop: Option<u32>,
    /// The engine's message: answered, never stored.
    pub message: String,
}

impl std::fmt::Debug for EngineFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineFailure")
            .field("class", &self.class)
            .field("sqlstate", &self.sqlstate)
            .field("start", &self.start)
            .field("stop", &self.stop)
            .field("message_len", &self.message.len())
            .finish()
    }
}

impl EngineFailure {
    /// What the row keeps of it: the class's SQLSTATE and the position, never the message.
    #[must_use]
    pub fn detail(&self) -> ErrorDetail {
        ErrorDetail::Engine {
            sqlstate: self.sqlstate,
            start: self.start,
            stop: self.stop,
        }
    }

    /// The end of a statement that this error stopped: cancelled when a cancel did ([`OPERATION_CANCELED`]), else
    /// failed.
    pub(super) fn end(&self) -> End {
        if self.class == OPERATION_CANCELED {
            return End::Cancelled;
        }
        End::Failed {
            class: self.class.clone(),
            error: Some(self.detail()),
        }
    }
}

/// The engine's answer to a submit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Submitted {
    /// The engine took the operation, or attached a repeat of it to the one it has (it may already have ended: [`StatementEngine::progress`] says).
    Accepted {
        /// The engine's handle, if it gives one.
        engine_handle: Option<String>,
    },
    /// The session knows the operation id (`INVALID_HANDLE.OPERATION_ALREADY_EXISTS`): an earlier submit reached
    /// it. The route reattaches and follows it.
    Known,
    /// The session ran the operation and released it (`INVALID_HANDLE.OPERATION_ABANDONED`): it may have
    /// committed, so the row ends `KRISHIV_STATEMENT_OUTCOME_UNKNOWN`.
    Abandoned,
    /// The engine refused the statement before running it (a parse or analysis error, a missing grant), or a cancel
    /// met it there: [`EngineFailure::class`] is then `OPERATION_CANCELED`.
    Refused(EngineFailure),
}

/// Where an operation is, as the engine answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Still running.
    Running,
    /// Ended with a result.
    Succeeded {
        /// Rows in the result, when the engine knows.
        row_count: Option<u64>,
    },
    /// Ended with an error.
    Failed(EngineFailure),
    /// Cancelled.
    Cancelled,
    /// The session does not know the operation (never reached it, or released it): the end is unknown.
    Unknown,
}

/// A page's bounds, the console's: stated in the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageLimits {
    /// Rows a page holds at most.
    pub rows: u32,
    /// Bytes a page holds at most; a single row over it is a page of its own (`oversized_row`).
    pub bytes: u64,
    /// A row over this is never sent (`KRISHIV_STATEMENT_ROW_TOO_LARGE`).
    pub row_bytes: u64,
    /// How long one read waits for a running statement's rows before it answers with those it has; an engine may
    /// wait less ([`PAGE_WAIT`](super::PAGE_WAIT)).
    pub wait: Duration,
}

/// The console's page bounds: 10,000 rows or 16 MiB, a single row up to 64 MiB.
pub const CONSOLE_PAGE: PageLimits = PageLimits {
    rows: 10_000,
    bytes: 16 << 20,
    row_bytes: 64 << 20,
    wait: super::connect::PAGE_WAIT,
};

/// One result column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// The column's name.
    pub name: String,
    /// The Spark SQL type name (`bigint`, `decimal(10,2)`).
    pub type_name: String,
    /// Whether it may hold NULL.
    pub nullable: bool,
}

/// One page of a result, as JSON values (decimals, dates, times and timestamps as the engine's strings, nested
/// values as JSON text), cut on a row boundary by the client. Its `Debug` leaves the rows out (rows are never
/// logged, rule 5).
#[derive(Clone, PartialEq)]
pub struct Page {
    /// The columns.
    pub columns: Vec<Column>,
    /// The rows, values in column order.
    pub rows: Vec<Vec<Value>>,
    /// The engine's cursor of the next page; `None` after the last.
    pub next_cursor: Option<String>,
    /// This page is one row over [`PageLimits::bytes`].
    pub oversized_row: bool,
    /// The result's types, when this page read the result's schema (the first page): kept for the later pages.
    pub types: Option<ResultTypes>,
    /// The same rows as the engine's record batches, in order, for a download; a result without rows keeps one empty
    /// batch, which has its schema.
    pub arrow: Vec<RecordBatch>,
}

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Page")
            .field("columns", &self.columns)
            .field("rows", &self.rows.len())
            .field("next_cursor", &self.next_cursor.is_some())
            .field("oversized_row", &self.oversized_row)
            .field("types", &self.types.is_some())
            .finish()
    }
}

/// The engine's answer to a page read.
#[derive(Debug, Clone, PartialEq)]
pub enum PageRead {
    /// The page.
    Page(Page),
    /// The next row is over [`PageLimits::row_bytes`].
    RowTooLarge {
        /// The row's size.
        bytes: u64,
    },
    /// The member no longer holds the result (released, or the cursor is past its end).
    Gone,
    /// The operation lives but no longer holds the page's start: pages are read forward, and only the last one
    /// can be read again.
    PositionGone,
    /// The page's rows hold a type, or a value of one, the page does not show: the text names the type, never a
    /// value.
    NotShown(String),
    /// The result's stream ended with an error of the operation's own (it failed or was cancelled while its pages
    /// were read): ask the operation's end, as the state route does. The text is the error's class, for the log
    /// of a `503` when the engine still says the operation runs.
    Ended(String),
}

/// The engine's answer to a cancel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelAnswer {
    /// The engine has the cancel.
    Cancelled,
    /// The operation had ended before it.
    AlreadyEnded,
    /// The session does not know the operation.
    Unknown,
}

/// A call that got no answer: the member is unreachable, or the call ran out. The route answers what the row
/// says, and never takes it as an answer of the engine.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the member's engine did not answer: {}", .0.as_str())]
pub struct NoAnswer(pub Cause);

/// A member's engine, as the statement routes call it. Every call but the submits is bounded by its caller.
pub trait StatementEngine: Send + Sync {
    /// Whether the member gives `target`'s principal a session that may write, and never by a path
    /// ([`SessionMode::Write`]), asked without opening one. `false`: its engine does not know such sessions, or was
    /// started before the platform had a group for them; its statements only read.
    fn takes_writes<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<bool, NoAnswer>>;

    /// Opens (or finds) the session `submission.target.session_id` for `submission.target.principal` and submits the
    /// statement under `submission.target.operation_id`.
    fn submit<'a>(
        &'a self,
        submission: &'a Submission,
    ) -> BoxFuture<'a, Result<Submitted, NoAnswer>>;

    /// Opens (or finds) `target`'s session, a table load's ([`SessionMode::Load`] of the plan's step), and submits
    /// the load under `target.operation_id`. As [`Self::submit`], not bounded by its caller.
    fn submit_load<'a>(
        &'a self,
        target: &'a Target,
        plan: LoadPlan,
    ) -> BoxFuture<'a, Result<Submitted, NoAnswer>>;

    /// Where the operation is; waits up to `wait` for it to end (zero: answer at once).
    fn progress<'a>(
        &'a self,
        target: &'a Target,
        wait: Duration,
    ) -> BoxFuture<'a, Result<Progress, NoAnswer>>;

    /// One page of the operation's result, from `cursor` (`None`: the first page), its columns typed by `types`
    /// (what an earlier page read of the result's schema; the first page reads the schema itself).
    fn page<'a>(
        &'a self,
        target: &'a Target,
        cursor: Option<&'a str>,
        types: Option<&'a ResultTypes>,
        limits: PageLimits,
    ) -> BoxFuture<'a, Result<PageRead, NoAnswer>>;

    /// Frees what the engine holds for the statement: its session, the operation and its result. Called only after
    /// the row's final write (before it, another replica's progress call would read the operation as unknown and
    /// end the row so). Best effort: the engine frees an idle session by itself later.
    fn release<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, ()>;

    /// Cancels the operation.
    fn cancel<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<CancelAnswer, NoAnswer>>;
}

/// A submit in a task of its own: a caller that stops waiting must not drop the call (see `connect`'s "submit").
pub(super) fn own_task(
    submit: impl Future<Output = Result<Submitted, NoAnswer>> + Send + 'static,
) -> BoxFuture<'static, Result<Submitted, NoAnswer>> {
    let task = tokio::spawn(submit);
    Box::pin(async move {
        task.await.unwrap_or_else(|e| {
            Err(NoAnswer(
                Cause::new("submit task: ").length_of(&e.to_string()),
            ))
        })
    })
}
