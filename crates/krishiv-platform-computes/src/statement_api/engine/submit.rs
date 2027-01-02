// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! What a submission carries and what comes back.

use super::*;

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
    /// The trace of the request that started it, which the engine's continues. `None` when no request did.
    pub trace: Option<TraceContext>,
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
    /// The engine's message: answered, and kept only in `query_errors`, for the principal who ran the statement.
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
    pub(in crate::statement_api) fn end(&self) -> End {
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
    /// it; or another attach took this submit's stream over. The route reattaches and follows it.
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
