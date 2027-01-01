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
//! holds the result. The statement's row never holds it: it keeps the class, the SQLSTATE and the position
//! ([`crate::statements::ErrorDetail`]). `query_errors` keeps it for the query record, which answers it to that
//! owner alone (`crate::statement_history::keep_error`).

use std::time::{Duration, SystemTime};

use arrow_array::RecordBatch;
use krishiv_platform_api::TraceContext;
use krishiv_platform_engine_client::flight::Named;
use krishiv_platform_engine_client::load::LoadPlan;
use krishiv_platform_engine_client::{Parameters, SessionMode};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_types::log::Cause;
use serde_json::Value;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::rows::ResultTypes;
use super::session_mode::OPERATION_CANCELED;
use crate::statements::{End, ErrorDetail, Sqlstate};

use super::connect;

mod page;
mod submit;

pub use page::{CONSOLE_PAGE, Column, Page, PageLimits, PageRead};
pub use submit::{EngineFailure, Progress, StatementSigner, Submission, Submitted};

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

/// What [`StatementEngine::agent_query`] answered.
#[derive(Debug)]
pub enum Queried {
    /// The whole result was handed over; `cut` when it stopped at the caller's bytes.
    Rows {
        /// There is more than was handed over.
        cut: bool,
    },
    /// The engine refused the statement, or did not confirm that its session only reads.
    Refused(EngineFailure),
    /// Not even the result's schema fits the caller's bytes.
    TooLarge,
}

/// An [`StatementEngine::agent_query`] not yet sent: nothing happens until it is polled, and dropping it ends the
/// statement, whatever it handed over before.
pub type AgentQuery<'a> = BoxFuture<'a, Result<Queried, NoAnswer>>;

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

    /// Opens, or finds, the kept session `target` names and answers the engine's own id of it.
    fn open_kept<'a>(&'a self, _target: &'a Target) -> BoxFuture<'a, Result<String, NoAnswer>> {
        Box::pin(async { Err(NoAnswer("this engine keeps no sessions".into())) })
    }

    /// [`Self::submit`] in an opened kept session, which the engine refuses if it is no longer `server_id`. The
    /// submission's position is set only when `moves`.
    fn submit_kept<'a>(
        &'a self,
        submission: &'a Submission,
        _server_id: &'a str,
        _moves: bool,
    ) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        self.submit(submission)
    }

    /// Ends the kept session `target` names, whose `operation_id` counts for nothing. Best effort, as
    /// [`Self::release`].
    fn close_kept<'a>(&'a self, _target: &'a Target) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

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

    /// One read-only statement of a person's agent over the member's Flight SQL, as `who`, its result bounded by
    /// `max_bytes` and handed to `messages` as it arrives: whole messages of one Arrow IPC stream, the schema first,
    /// without its end marker. Not bounded in time. `None`: this client has no Flight SQL, and the statement is submitted as
    /// any other. The member takes `who` from the platform's MCP server only, and no statement assertion with it.
    fn agent_query<'a>(
        &'a self,
        _member_id: Uuid,
        _address: &'a str,
        _who: Named<'a>,
        _sql: &'a str,
        _max_bytes: usize,
        _messages: mpsc::Sender<Vec<u8>>,
    ) -> Option<AgentQuery<'a>> {
        None
    }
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
