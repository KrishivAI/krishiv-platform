// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The engine session of one task attempt: the trait through which the
//! scheduler sends a SQL task's statements. The module that reaches the engines answers it; `platformd` gives the one
//! to the other, so neither crate depends on the other.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// What the engine that opened a session calls it. A session opened again under the same [`TaskSession::session_id`],
/// after a restart or on another member, has another one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineSession {
    /// The engine's own id of the session.
    pub server_id: String,
    /// The compute's member that holds it.
    pub member_id: Uuid,
}

/// The session of one attempt: its id was chosen and stored before the first call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSession {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The compute whose engine holds the session.
    pub compute_id: Uuid,
    /// The session's id.
    pub session_id: Uuid,
    /// What [`TaskSessions::open`] answered, stored before the first statement was sent. `None`: none was.
    pub engine: Option<EngineSession>,
    /// The principal its statements act as.
    pub run_as: Uuid,
    /// The tags every statement of the session carries, by name.
    pub tags: BTreeMap<&'static str, String>,
}

/// How much of a statement's result is kept: whole rows, until either limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capture {
    /// The most rows.
    pub max_rows: usize,
    /// The most bytes of the rows' JSON text.
    pub max_bytes: u64,
}

/// One column of a kept result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CapturedColumn {
    /// The column's name.
    pub name: String,
    /// The Spark SQL type name (`bigint`, `decimal(10,2)`).
    #[serde(rename = "type")]
    pub type_name: String,
}

/// What was kept of a statement's result: its columns and first rows, each cell as a statement result page has it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Captured {
    /// The columns; none for a command.
    pub columns: Vec<CapturedColumn>,
    /// The first rows, up to the [`Capture`] limits.
    pub rows: Vec<Vec<Value>>,
    /// The rows of the whole result.
    pub row_count: u64,
    /// The bytes of the kept rows' JSON text.
    pub bytes: u64,
    /// Whether rows were left out.
    pub truncated: bool,
}

/// Counts only: the names and the rows are data a log must not hold.
impl fmt::Debug for Captured {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Captured")
            .field("row_count", &self.row_count)
            .field("bytes", &self.bytes)
            .field("truncated", &self.truncated)
            .finish_non_exhaustive()
    }
}

/// One statement.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TaskStatement<'a> {
    /// Its query id, chosen and stored before the first call.
    pub query_id: &'a str,
    /// The text, as the job's author wrote it.
    pub sql: &'a str,
    /// The run's parameters, bound by name and never pasted into the text. A statement need not use them all.
    pub parameters: &'a BTreeMap<String, String>,
    /// Only the first call for a statement sends it. `true` follows a query that was sent before and never starts one.
    pub follow: bool,
    /// Keep this much of its result: a statement that succeeds then answers [`EngineAnswer::Captured`] or
    /// [`EngineAnswer::NotCaptured`] instead of [`EngineAnswer::Done`].
    pub capture: Option<Capture>,
}

/// The query id only: the text and the parameters may hold what a log must not.
impl fmt::Debug for TaskStatement<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskStatement")
            .field("query_id", &self.query_id)
            .finish_non_exhaustive()
    }
}

/// What the engine answered to an open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenAnswer {
    /// The session is open.
    Open(EngineSession),
    /// Refused by the engine, or by the platform because the run-as identity may not run there.
    Failed {
        /// The error class of who refused it.
        class: String,
        /// The message. The engine's is cut to a length and without the statement's text. It can still quote a value of the
        /// data. It is stored on the attempt.
        message: String,
    },
    /// The compute is gone.
    Gone,
    /// The engine did not answer. The call may be made again.
    NoAnswer,
}

/// What the engine answered to a statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineAnswer {
    /// The statement succeeded.
    Done,
    /// The statement succeeded and this was kept of its result ([`TaskStatement::capture`]).
    Captured(Box<Captured>),
    /// The statement succeeded, and its result could not be kept ([`TaskStatement::capture`]): why, naming no value.
    NotCaptured(String),
    /// The statement failed **and certainly wrote nothing**: a retry may follow. An error that leaves a doubt is
    /// [`EngineAnswer::OutcomeUnknown`].
    Failed {
        /// The engine's error class.
        class: String,
        /// The engine's message, cut to a length and without the statement's text. It can still quote a value of the
        /// data. It is stored on the attempt.
        message: String,
    },
    /// The session is not open in the engine and is never opened again: it was closed, the engine restarted, or the
    /// compute is gone. Whether the statement ran before that is not known.
    SessionNotOpen,
    /// The statement was sent, and whether it took effect is not known.
    OutcomeUnknown {
        /// The engine's error class and message when it gave one; the message as in [`EngineAnswer::Failed`].
        reason: Option<String>,
    },
    /// The engine did not answer. The call may be made again, only to follow the statement.
    NoAnswer,
}

/// The future a [`TaskSessions`] call answers with.
pub type SessionFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The engine sessions of task attempts. **Every call may be repeated, also by another copy**, except the one that sends
/// a statement. A dropped future may stop the statement in the engine or leave it running: its end is then not known.
pub trait TaskSessions: Send + Sync + 'static {
    /// Opens the session under its id and runs nothing in it. Opening one that is open answers the same
    /// [`EngineSession`]. It is called only while no statement was sent.
    fn open<'a>(&'a self, session: &'a TaskSession) -> SessionFuture<'a, OpenAnswer>;

    /// Sends the statement, or follows it ([`TaskStatement::follow`]), to its end. **A statement is sent at most once**:
    /// an implementation never sends it again by itself, and a query to follow that the engine does not know is
    /// [`EngineAnswer::OutcomeUnknown`]. It reaches [`TaskSession::engine`] or no session, and opens none.
    fn run<'a>(
        &'a self,
        session: &'a TaskSession,
        statement: TaskStatement<'a>,
    ) -> SessionFuture<'a, EngineAnswer>;

    /// Asks the engine to stop the query. Nothing is confirmed: [`TaskSessions::close`] is what keeps it from going on.
    fn cancel<'a>(&'a self, session: &'a TaskSession, query_id: &'a str) -> SessionFuture<'a, ()>;

    /// Closes the session for good, also one that was never opened. `true` once no statement of it can start any more: the
    /// engine confirmed it for [`TaskSession::engine`], or the compute is gone. With no such session none was sent.
    fn close<'a>(&'a self, session: &'a TaskSession) -> SessionFuture<'a, bool>;
}

impl fmt::Debug for dyn TaskSessions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TaskSessions")
    }
}
