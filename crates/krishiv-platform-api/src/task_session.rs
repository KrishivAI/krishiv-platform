// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The engine session of one task attempt: the trait through which the
//! scheduler sends a SQL task's statements. The module that reaches the engines answers it; `platformd` gives the one
//! to the other, so neither crate depends on the other.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use uuid::Uuid;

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
    /// The principal its statements act as.
    pub run_as: Uuid,
    /// The tags every statement of the session carries, by name.
    pub tags: BTreeMap<&'static str, String>,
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
}

/// The query id only: the text and the parameters may hold what a log must not.
impl fmt::Debug for TaskStatement<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskStatement")
            .field("query_id", &self.query_id)
            .finish_non_exhaustive()
    }
}

/// What the engine answered to an open or a statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineAnswer {
    /// The session is open, or the statement succeeded.
    Done,
    /// The engine refused the session, or the statement failed.
    Failed {
        /// The engine's error class.
        class: String,
        /// The engine's message, with secrets masked. It is stored on the attempt.
        message: String,
    },
    /// The session is not open in the engine and is never opened again: it was closed, the engine restarted, or the
    /// compute is gone.
    SessionNotOpen,
    /// The engine ran the statement and no longer knows how it ended.
    OutcomeUnknown,
    /// The engine did not answer. The same call may be made again.
    NoAnswer,
}

/// The future a [`TaskSessions`] call answers with.
pub type SessionFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The engine sessions of task attempts. **Every call may be repeated, also by another copy**, and a dropped future
/// stops nothing in the engine.
pub trait TaskSessions: Send + Sync + 'static {
    /// Opens the session under its id. Opening one that is open answers [`EngineAnswer::Done`].
    fn open<'a>(&'a self, session: &'a TaskSession) -> SessionFuture<'a, EngineAnswer>;

    /// Runs the statement to its end. **A query id runs at most once**: when the engine knows it already, this follows
    /// the query and answers its end, and never starts it again ([`EngineAnswer::OutcomeUnknown`] when the end cannot be
    /// told). It opens no session.
    fn run<'a>(
        &'a self,
        session: &'a TaskSession,
        statement: TaskStatement<'a>,
    ) -> SessionFuture<'a, EngineAnswer>;

    /// Asks the engine to stop the query. Nothing is confirmed: [`TaskSessions::close`] is what keeps it from going on.
    fn cancel<'a>(&'a self, session: &'a TaskSession, query_id: &'a str) -> SessionFuture<'a, ()>;

    /// Closes the session for good, also one that was never opened. `true` once no statement of it can run any more: the
    /// engine confirmed it, or the compute is gone.
    fn close<'a>(&'a self, session: &'a TaskSession) -> SessionFuture<'a, bool>;
}

impl fmt::Debug for dyn TaskSessions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TaskSessions")
    }
}
