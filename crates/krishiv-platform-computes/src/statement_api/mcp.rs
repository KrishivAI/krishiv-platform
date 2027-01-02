// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The runner of the platform MCP's `run_query` and of a view's lineage analysis ([`ReadFor`]): one statement in a
//! read-only engine session of its own, answered in one call with at most the caller's rows, bytes and seconds.
//!
//! Who may run on the compute is decided by the caller, before. The statement is a row of `console_statements` with
//! origin `mcp` or `lineage`: the public statement routes never show it, and nothing is kept to read later.
//!
//! Every statement goes to the member over Spark Connect, in a session of its own that carries its owner's rights mark.
//! An engine client may answer a person's `run_query` over Flight SQL instead ([`AgentQuery`]), as their agent: one call
//! whose rows are taken as they arrive, up to the statement's bounds, and which the engine stops when the call is
//! dropped, so it leaves no session to release. `platformd`'s does not: the engine takes no groups on that service, so
//! nothing would carry the mark.
//!
//! `run_query` asks for the compute's start and waits for it; its owner's rights are then read again ([`renew`]).
//! An analysis does not wait: on a compute that serves nothing at that moment it answers
//! [`McpRefused::NotServing`] and leaves no row open.
//!
//! The work is a task of its own, so a client that hangs up stops nothing half way. Every end does the same three
//! things: cancel what still runs, write the row's end, release the engine session. Rows read so far are answered
//! **before** these steps. The row says that the statement ended only when the engine has said so: a cancel without an
//! answer leaves it open, and the housekeeping stops it, as it does what a task lost with its process leaves behind.

use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep, sleep_until, timeout, timeout_at};
use uuid::Uuid;

use krishiv_platform_api::{TraceContext, trace};
use krishiv_platform_engine_client::flight::Named;
use krishiv_platform_engine_client::{Parameters, SessionMode};
use krishiv_platform_store::rights_session;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};

use super::engine::{
    ActAs, AgentQuery, CANCEL_CALL, CancelAnswer, EngineFailure, NoAnswer, PageLimits, PageRead,
    Progress, Queried, Submission, Submitted, Target,
};
use super::housekeeping::end_of;
use super::read::release;
use super::rows::{self, RowError};
use super::session_mode::{ENGINE_NOT_READ_ONLY, OPERATION_CANCELED, READ_ONLY};
use super::start_row::{
    NotAsked, NotRenewed, ask_start, end_unsubmitted, not_run, renew, stopped_before,
};
use super::{AgentCall, RefusalRecord, RestsOn, StatementApi, internal, store_internal};
use crate::claims::ComputeKey;
use crate::start::Outside;
use crate::statement_history::keep_error;
use crate::statements::{
    self, End, ErrorDetail, Inserted, MCP_CALLS_AT_ONCE, NewStatement, NotRun, OUTCOME_UNKNOWN,
    OUTCOME_UNKNOWN_MESSAGE, Origin, Owner, Sqlstate, StatementError, Submitting, Waiting,
};

/// What a page call may take past the statement's time: the engine answers with the rows it has at that time, and
/// the answer still has to arrive.
const PAGE_SLACK: Duration = Duration::from_secs(2);

/// The most bytes of Arrow a Flight SQL result is read for. Well past the most an answer shows, since a batch is
/// larger in Arrow than the rows taken from it.
const FLIGHT_BYTES: usize = 8 << 20;

/// What ends an Arrow IPC stream.
const IPC_END: [u8; 8] = [0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0];

/// What a statement is read for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadFor {
    /// The platform MCP's `run_query`.
    Tool {
        /// The agent's call: its token and its tool.
        call: AgentCall,
        /// The agent's client id, when a person's agent calls; `None` when the principal calls itself.
        actor: Option<String>,
    },
    /// The analysis of a view for its lineage. It never starts a compute.
    Lineage {
        /// The view's catalog, the session's current one.
        catalog: String,
        /// The view's schema, the session's current one.
        schema: String,
    },
    /// The counting query of a pipeline's checks. It never starts a compute.
    Check,
}

/// One statement, already decided.
#[derive(Clone)]
pub struct McpStatement {
    /// The organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// Whom it runs as.
    pub principal: Uuid,
    /// What it is read for.
    pub read_for: ReadFor,
    /// The compute.
    pub compute_id: Uuid,
    /// The statement.
    pub text: String,
    /// What the start gate reads of the organization.
    pub outside: Outside,
    /// Rows answered at most.
    pub max_rows: u32,
    /// Bytes of rows read at most.
    pub max_bytes: u64,
    /// The time for everything: the compute's start, the submit and the rows. Less than
    /// [`MCP_LIFE`](crate::statements::MCP_LIFE), at which the housekeeping ends the statement.
    pub time: Duration,
}

/// Without the statement's text.
impl std::fmt::Debug for McpStatement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpStatement")
            .field("workspace_id", &self.workspace_id)
            .field("compute_id", &self.compute_id)
            .field("time", &self.time)
            .finish_non_exhaustive()
    }
}

/// What a statement answered within its bounds.
#[derive(Clone, PartialEq, Eq)]
pub struct McpRows {
    /// The statement's id.
    pub query_id: Uuid,
    /// The columns' names; empty when the time was up before the first page.
    pub columns: Vec<String>,
    /// The rows' texts, `None` for null.
    pub rows: Vec<Vec<Option<String>>>,
    /// There are more rows than `max_rows`.
    pub more: bool,
    /// The read stopped at `max_bytes`.
    pub bytes_cut: bool,
    /// The read stopped at the statement's time.
    pub timed_out: bool,
}

/// Without the rows.
impl std::fmt::Debug for McpRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpRows")
            .field("query_id", &self.query_id)
            .field("rows", &self.rows.len())
            .field("more", &self.more)
            .field("bytes_cut", &self.bytes_cut)
            .field("timed_out", &self.timed_out)
            .finish_non_exhaustive()
    }
}

/// Why a statement answered no rows.
#[derive(Debug)]
pub enum McpRefused {
    /// The compute was still starting at the statement's time: never submitted. The start goes on.
    Starting,
    /// The compute serves no statement now and was not asked to start ([`ReadFor::Lineage`]): never submitted.
    NotServing,
    /// The engine did not confirm a read-only session: nothing ran.
    NotReadOnly,
    /// The read-only session refused the statement.
    NotAllowed(EngineFailure),
    /// The statement failed.
    Engine(EngineFailure),
    /// A column's type has no text here.
    NotShown(String),
    /// The platform's own answer: the start gate, a deleted compute, the store.
    Api(Box<ApiError>),
    /// The engine did not answer: the outcome is not known.
    NoAnswer(Cause),
}

impl McpRefused {
    fn api(error: ApiError) -> Self {
        Self::Api(Box::new(error))
    }

    fn store(error: krishiv_platform_store::StoreError) -> Self {
        Self::api(store_internal(error).0)
    }

    fn engine(failure: EngineFailure) -> Self {
        match failure.class.as_str() {
            ENGINE_NOT_READ_ONLY => Self::NotReadOnly,
            READ_ONLY => Self::NotAllowed(failure),
            _ => Self::Engine(failure),
        }
    }
}

/// The class of a refused call over one of the limits on tool calls.
const LIMIT_EXCEEDED: &str = "KRISHIV_AGENT_LIMIT_EXCEEDED";

/// The principal has [`MCP_CALLS_AT_ONCE`] statements open: this one did not run.
fn too_many_at_once() -> ApiError {
    let mut facts = serde_json::Map::new();
    facts.insert("limit".to_owned(), "calls_at_once".into());
    facts.insert("value".to_owned(), MCP_CALLS_AT_ONCE.into());
    ApiError::new(
        ErrorCode::RateLimited,
        format!(
            "You have {MCP_CALLS_AT_ONCE} `run_query` calls running in this workspace, which is the limit. This \
             statement did not run."
        ),
    )
    .with_facts(facts)
    .with_class(LIMIT_EXCEEDED, None)
    .with_hint("Wait until one of them has answered, then call again.")
}

type Answer = oneshot::Sender<Answered>;

/// What the task answers its caller.
struct Answered {
    result: Result<McpRows, McpRefused>,
    /// A refusal whose record is the caller's to write.
    refusal: Option<Box<UnreadRefusal>>,
}

impl From<Result<McpRows, McpRefused>> for Answered {
    fn from(result: Result<McpRows, McpRefused>) -> Self {
        Self {
            result,
            refusal: None,
        }
    }
}

/// Why a statement has no member to go to.
struct NotReached {
    why: McpRefused,
    /// As [`Answered::refusal`].
    refusal: Option<Box<UnreadRefusal>>,
}

impl From<McpRefused> for NotReached {
    fn from(why: McpRefused) -> Self {
        Self { why, refusal: None }
    }
}

/// A refusal on its way to the caller, who records it with its call. Dropped before the caller has it, because the
/// client hung up at any moment until then, it is recorded here instead: the call's own record then says cancelled.
struct UnreadRefusal {
    api: StatementApi,
    owner: Owner,
    compute_id: Uuid,
    /// The record's reason and chain, as they were decided.
    unread: Option<(&'static str, Option<Value>)>,
}

impl UnreadRefusal {
    /// The caller has the refusal.
    fn read(mut self) {
        self.unread = None;
    }
}

impl Drop for UnreadRefusal {
    fn drop(&mut self) {
        if let Some((reason, chain)) = self.unread.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let (api, owner, compute_id) = (self.api.clone(), self.owner, self.compute_id);
            runtime.spawn(async move {
                let recorded =
                    api.access
                        .record_refusal(&owner, compute_id, reason, chain.as_ref());
                if let Err(error) = recorded.await {
                    tracing::warn!(
                        cause = error.cause().map(tracing::field::display),
                        "the refusal of a statement whose client hung up was not recorded"
                    );
                }
            });
        }
    }
}

/// Runs one statement and answers its rows. Dropping this future (the client hung up) cancels the statement.
///
/// # Errors
/// [`McpRefused`].
pub async fn run_read_only(
    api: &StatementApi,
    statement: McpStatement,
) -> Result<McpRows, McpRefused> {
    let until = Instant::now() + statement.time;
    let session_id = rights_session::new(
        &api.store,
        statement.org_id,
        statement.workspace_id,
        statement.principal,
    )
    .await
    .map_err(McpRefused::store)?;
    let (answer, answered) = oneshot::channel();
    let work = Work {
        api: api.clone(),
        owner: Owner {
            org_id: statement.org_id,
            workspace_id: statement.workspace_id,
            principal: statement.principal,
        },
        compute: ComputeKey {
            org_id: statement.org_id,
            workspace_id: statement.workspace_id,
            compute_id: statement.compute_id,
        },
        until,
        id: Uuid::now_v7(),
        session_id,
        operation_id: Uuid::now_v7(),
        trace: trace::current(),
        statement,
    };
    tokio::spawn(work.drive(answer));
    let Ok(Answered { result, refusal }) = answered.await else {
        return Err(McpRefused::NoAnswer(Cause::new(
            "the statement's task ended without an answer",
        )));
    };
    // From here to the record of the call nothing waits, so its client cannot hang up in between.
    if let Some(refusal) = refusal {
        refusal.read();
    }
    result
}

/// How a submitted statement stopped.
enum Stopped {
    /// The engine has nothing of it running: the row's end.
    Ended(End),
    /// It may still run: cancel it first.
    Running,
    /// It may still run and what became of it is not known.
    Unknown,
}

struct Work {
    api: StatementApi,
    owner: Owner,
    compute: ComputeKey,
    statement: McpStatement,
    until: Instant,
    id: Uuid,
    session_id: Uuid,
    operation_id: Uuid,
    /// The trace of the tool call, taken before the task leaves its request.
    trace: Option<TraceContext>,
}

/// The member a statement goes to, which its row names.
struct Reached {
    member_id: Uuid,
    address: String,
    /// The session to submit in.
    session_id: Uuid,
    act_as: Option<ActAs>,
}

impl Work {
    async fn drive(self, mut answer: Answer) {
        let Reached {
            member_id,
            address,
            session_id,
            act_as,
        } = match self.reach(&mut answer).await {
            Ok(reached) => reached,
            Err(NotReached { why, refusal }) => {
                let result = Err(why);
                let _ = answer.send(Answered { result, refusal });
                return;
            }
        };
        if let ReadFor::Tool {
            call,
            actor: Some(actor),
        } = &self.statement.read_for
            && act_as.is_none()
        {
            let user = self.owner.principal.to_string();
            let who = Named {
                user_id: &user,
                actor,
                token_id: &call.jti,
            };
            let text = &self.statement.text;
            // One message waits at most, so the engine sends no faster than the rows are taken.
            let (messages, arrived) = mpsc::channel(1);
            if let Some(query) =
                self.api
                    .engine
                    .agent_query(member_id, &address, who, text, FLIGHT_BYTES, messages)
            {
                self.over_flight(member_id, query, arrived, answer).await;
                return;
            }
        }
        let (catalog, schema) = match &self.statement.read_for {
            ReadFor::Tool { .. } | ReadFor::Check => (None, None),
            ReadFor::Lineage { catalog, schema } => (Some(catalog.clone()), Some(schema.clone())),
        };
        let submission = Submission {
            target: Target {
                member_id,
                address,
                principal: self.owner.principal,
                session_id,
                operation_id: self.operation_id,
                engine_handle: None,
                mode: SessionMode::Read,
                act_as,
            },
            text: self.statement.text.clone(),
            catalog,
            schema,
            parameters: Parameters::default(),
            trace: self.trace,
        };
        let mut submit = self.api.engine.submit(&submission);
        let submitted = tokio::select! {
            biased;
            submitted = &mut submit => submitted,
            () = self.over(&mut answer) => {
                // The answer does not wait for the submit. The submit is followed to its end all the same: only
                // then is there something to cancel, an end to write and a session to release.
                let _ = answer.send(Ok(self.nothing_in_time()).into());
                let submitted = submit.await;
                let mut target = submission.target;
                let stopped = match submitted {
                    Ok(Submitted::Refused(_) | Submitted::Abandoned) => {
                        Stopped::Ended(End::Cancelled)
                    }
                    Ok(Submitted::Accepted { engine_handle }) => {
                        target.engine_handle = engine_handle;
                        Stopped::Running
                    }
                    Ok(Submitted::Known) | Err(NoAnswer(_)) => Stopped::Running,
                };
                self.close(&target, stopped).await;
                return;
            }
        };
        drop(submit);
        let mut target = submission.target;
        let (result, stopped) = match submitted {
            Ok(Submitted::Accepted { engine_handle }) => {
                target.engine_handle = engine_handle;
                self.accepted(&target, &mut answer).await
            }
            // Nothing else submits this row's operation; should the engine know it, it is this statement.
            Ok(Submitted::Known) => self.accepted(&target, &mut answer).await,
            Ok(Submitted::Abandoned) => (
                Err(McpRefused::NoAnswer(Cause::new(
                    "the engine gave the operation up",
                ))),
                Stopped::Ended(outcome_unknown()),
            ),
            Ok(Submitted::Refused(failure)) => self.failed(self.kept(failure)).await,
            Err(NoAnswer(cause)) => (Err(McpRefused::NoAnswer(cause)), Stopped::Unknown),
        };
        let _ = answer.send(result.into());
        self.close(&target, stopped).await;
    }

    /// Runs the statement over Flight SQL and answers. The call is sent only once the row says `running`, and
    /// dropping it ends the statement, so nothing is left to cancel or release. It is dropped as soon as the answer
    /// has every row it shows; when the time is up first, the answer has the rows that arrived.
    async fn over_flight(
        &self,
        member_id: Uuid,
        mut query: AgentQuery<'_>,
        mut arrived: mpsc::Receiver<Vec<u8>>,
        mut answer: Answer,
    ) {
        let recorded = statements::submitted(
            &self.api.store,
            &self.owner,
            self.id,
            member_id,
            None,
            self.api.clock.now(),
        )
        .await;
        match recorded {
            Ok(true) => {}
            Ok(false) => {
                let _ = answer.send(
                    Err(McpRefused::NoAnswer(Cause::new(
                        "the statement was ended while it was submitted",
                    )))
                    .into(),
                );
                return;
            }
            Err(e) => {
                let _ = answer.send(Err(McpRefused::store(e)).into());
                self.finish(&End::NotStarted).await;
                return;
            }
        }
        let mut rows = FlightRows {
            read: self.nothing_in_time(),
            schema: Vec::new(),
            used: 0,
            max_rows: usize::try_from(self.statement.max_rows).unwrap_or(usize::MAX),
            max_bytes: self.statement.max_bytes,
        };
        let queried = loop {
            tokio::select! {
                biased;
                Some(message) = arrived.recv() => match rows.take(&message) {
                    Ok(false) => {}
                    ended => break Read::Shown(ended),
                },
                queried = &mut query => break Read::Answered(queried),
                () = self.over(&mut answer) => break Read::TimeUp,
            }
        };
        drop(query);
        // One message can still wait here.
        let queried = match (queried, arrived.try_recv()) {
            (queried @ (Read::TimeUp | Read::Answered(Ok(Queried::Rows { .. }))), Ok(message)) => {
                match rows.take(&message) {
                    Ok(false) => queried,
                    ended => Read::Shown(ended),
                }
            }
            (queried, _) => queried,
        };
        let mut read = rows.read;
        read.timed_out = matches!(queried, Read::TimeUp);
        let (result, end) = match queried {
            Read::TimeUp => (Ok(read), End::Cancelled),
            Read::Shown(Ok(_)) => (Ok(read), End::Succeeded),
            Read::Shown(Err(e)) => {
                let refused = match e {
                    RowError::NotShown(what) => McpRefused::NotShown(what),
                    RowError::Broken(cause) => McpRefused::NoAnswer(cause),
                };
                (Err(refused), End::Cancelled)
            }
            Read::Answered(Ok(Queried::Rows { cut })) => {
                read.bytes_cut = cut;
                (Ok(read), End::Succeeded)
            }
            Read::Answered(Ok(Queried::TooLarge)) => {
                read.bytes_cut = true;
                (Ok(read), End::Cancelled)
            }
            Read::Answered(Ok(Queried::Refused(failure))) => {
                let failure = self.kept(failure);
                keep_error(&self.api.store, &self.owner, self.id, &failure).await;
                let end = failure.end();
                (Err(McpRefused::engine(failure)), end)
            }
            Read::Answered(Err(NoAnswer(cause))) => {
                (Err(McpRefused::NoAnswer(cause)), outcome_unknown())
            }
        };
        let _ = answer.send(result.into());
        self.finish(&end).await;
    }

    /// Writes the row, asks for the compute's start and waits for a member: until the statement's time, or until
    /// the client hangs up. A row that gets no member ends here.
    async fn reach(&self, answer: &mut Answer) -> Result<Reached, NotReached> {
        let api = &self.api;
        let now = api.clock.now();
        let new = NewStatement {
            id: self.id,
            origin: match &self.statement.read_for {
                ReadFor::Tool { call, .. } => Origin::Mcp {
                    jti: call.jti.clone(),
                },
                ReadFor::Lineage { .. } => Origin::Lineage,
                ReadFor::Check => Origin::Check,
            },
            compute_id: self.statement.compute_id,
            session_id: self.session_id,
            operation_id: self.operation_id,
            // Never repeated: each call is a statement of its own.
            idempotency_key: self.id.to_string(),
            request_hash: request_hash(&self.statement),
            query_tag: None,
            may_write: false,
            created_at: now,
        };
        match statements::insert(&api.store, &self.owner, &new).await {
            Ok(Inserted::New) => {}
            Ok(Inserted::Repeat(_)) | Err(StatementError::KeyMismatch) => {
                return Err(
                    McpRefused::api(internal("a new statement's key was used already").0).into(),
                );
            }
            Err(StatementError::TooManyAtOnce) => {
                return Err(McpRefused::api(too_many_at_once()).into());
            }
            Err(StatementError::Store(e)) => return Err(McpRefused::store(e).into()),
        }
        let ((member_id, address, act_as_statement), session_id) = match &self.statement.read_for {
            ReadFor::Tool { call, .. } => {
                self.ask_start().await?;
                (
                    self.member(answer).await?,
                    self.still_allowed(answer, call).await?,
                )
            }
            // They wait for nothing since their caller decided.
            ReadFor::Lineage { .. } | ReadFor::Check => (self.member_now().await?, self.session_id),
        };
        // From here the row names its member: a row that ended meanwhile is never submitted.
        match statements::submitting(
            &api.store,
            &self.owner,
            self.id,
            member_id,
            session_id,
            SessionMode::Read,
            api.clock.now(),
        )
        .await
        {
            // The write may have waited past the statement's time, or its client's.
            Ok(Submitting::Recorded | Submitting::Same(_)) if self.is_over(answer) => {
                self.finish(&End::NotStarted).await;
                Err(McpRefused::Starting.into())
            }
            Ok(Submitting::Recorded | Submitting::Same(_)) => Ok(Reached {
                member_id,
                address,
                session_id,
                act_as: ActAs::on(act_as_statement, self.id, now),
            }),
            Ok(Submitting::Other(..) | Submitting::Closed) => Err(McpRefused::NoAnswer(
                Cause::new("the statement ended before its submit"),
            )
            .into()),
            Err(e) => {
                // Whether the member was recorded is not known; nothing was submitted.
                self.finish(&End::NotStarted).await;
                Err(McpRefused::store(e).into())
            }
        }
    }

    /// Asks for the compute's start. A row whose start is refused ends here.
    async fn ask_start(&self) -> Result<(), McpRefused> {
        ask_start(
            &self.api,
            &self.owner,
            &self.compute,
            self.id,
            &self.statement.outside,
        )
        .await
        .map_err(|e| match e {
            NotAsked::Refused(error) => McpRefused::api(error),
            NotAsked::Store(e) => McpRefused::store(e),
        })
    }

    /// The session to submit in, once the owner's rights were read again ([`renew`]). A statement that may not go on
    /// ends its row, and so does one whose time is up, or whose client hung up, when the rights are read.
    async fn still_allowed(&self, answer: &Answer, call: &AgentCall) -> Result<Uuid, NotReached> {
        let (owner, compute) = (&self.owner, self.compute.compute_id);
        let rests = RestsOn {
            agent: Some(call.clone()),
            ..RestsOn::default()
        };
        // The tool call has one record of its own, which says that it was refused if its client still waits.
        let record = RefusalRecord::Caller;
        let renewed = renew(
            &self.api,
            owner,
            compute,
            self.id,
            self.session_id,
            &rests,
            record,
        );
        match renewed.await {
            Ok(_) if self.is_over(answer) => {
                end_unsubmitted(&self.api, owner, self.id, &End::NotStarted).await;
                Err(McpRefused::Starting.into())
            }
            Ok(now) => Ok(now.session_id),
            Err(NotRenewed::Refused(refused)) => Err(NotReached {
                why: McpRefused::api(refused.answer),
                refusal: Some(Box::new(UnreadRefusal {
                    api: self.api.clone(),
                    owner: *owner,
                    compute_id: compute,
                    unread: Some((refused.reason, refused.chain)),
                })),
            }),
            Err(NotRenewed::Unanswered(error)) => {
                end_unsubmitted(&self.api, owner, self.id, &End::NotStarted).await;
                Err(McpRefused::api(error).into())
            }
        }
    }

    /// Waits for a member until the statement's time, or until the client hangs up.
    async fn member(&self, answer: &mut Answer) -> Result<(Uuid, String, bool), McpRefused> {
        loop {
            let waiting = self.waiting().await;
            if matches!(waiting, Ok(Waiting::Off(_))) {
                not_run(&self.api, &self.owner, self.id, NotRun::NoMember).await;
                return Err(McpRefused::api(stopped_before()));
            }
            if self.is_over(answer) {
                end_unsubmitted(&self.api, &self.owner, self.id, &End::NotStarted).await;
                return Err(McpRefused::Starting);
            }
            if let Ok(Waiting::Serving {
                member_id,
                address,
                act_as_statement,
            }) = waiting
            {
                return Ok((member_id, address, act_as_statement));
            }
            // A store error is retried at the next poll; the time bounds the retries.
            tokio::select! {
                () = sleep(self.api.start_poll) => {}
                () = self.over(answer) => {}
            }
        }
    }

    /// The member that serves now, for a statement that may start nothing.
    async fn member_now(&self) -> Result<(Uuid, String, bool), McpRefused> {
        let refused = match self.waiting().await {
            Ok(Waiting::Serving {
                member_id,
                address,
                act_as_statement,
            }) => return Ok((member_id, address, act_as_statement)),
            Ok(Waiting::Starting | Waiting::Queued | Waiting::Off(_)) => McpRefused::NotServing,
            Err(e) => McpRefused::store(e),
        };
        end_unsubmitted(&self.api, &self.owner, self.id, &End::NotStarted).await;
        Err(refused)
    }

    async fn waiting(&self) -> Result<Waiting, krishiv_platform_store::StoreError> {
        statements::waiting_for_start(&self.api.store, &self.compute, &self.statement.outside).await
    }

    /// Whether the statement's time is up, or the client hung up.
    fn is_over(&self, answer: &Answer) -> bool {
        answer.is_closed() || Instant::now() >= self.until
    }

    /// The statement's time is up, or the client hung up.
    async fn over(&self, answer: &mut Answer) {
        tokio::select! {
            () = sleep_until(self.until) => {}
            () = answer.closed() => {}
        }
    }

    /// Moves the row to `running` and reads the rows.
    async fn accepted(
        &self,
        target: &Target,
        answer: &mut Answer,
    ) -> (Result<McpRows, McpRefused>, Stopped) {
        let recorded = statements::submitted(
            &self.api.store,
            &self.owner,
            self.id,
            target.member_id,
            target.engine_handle.as_deref(),
            self.api.clock.now(),
        )
        .await;
        match recorded {
            Ok(true) => self.read(target, answer).await,
            Ok(false) => (
                Err(McpRefused::NoAnswer(Cause::new(
                    "the statement was ended while it was submitted",
                ))),
                Stopped::Running,
            ),
            Err(e) => (Err(McpRefused::store(e)), Stopped::Running),
        }
    }

    /// Reads pages until the result's end or the first bound.
    async fn read(
        &self,
        target: &Target,
        answer: &mut Answer,
    ) -> (Result<McpRows, McpRefused>, Stopped) {
        let max_rows = usize::try_from(self.statement.max_rows).unwrap_or(usize::MAX);
        let mut read = self.nothing_in_time();
        read.timed_out = false;
        let mut used = 0_u64;
        let mut cursor: Option<String> = None;
        let mut types = None;
        let mut asked_again = false;
        loop {
            let left = self.until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                read.timed_out = true;
                return (Ok(read), Stopped::Running);
            }
            let have = u32::try_from(read.rows.len()).unwrap_or(u32::MAX);
            let limits = PageLimits {
                // One more than asked for says whether there are more.
                rows: self
                    .statement
                    .max_rows
                    .saturating_add(1)
                    .saturating_sub(have)
                    .max(1),
                bytes: self.statement.max_bytes.saturating_sub(used).max(1),
                row_bytes: self.statement.max_bytes,
                wait: left,
            };
            let call = self
                .api
                .engine
                .page(target, cursor.as_deref(), types.as_ref(), limits);
            let page = tokio::select! {
                biased;
                page = timeout_at(self.until + PAGE_SLACK, call) => page,
                () = answer.closed() => return (Ok(read), Stopped::Running),
            };
            let Ok(page) = page else {
                read.timed_out = true;
                return (Ok(read), Stopped::Running);
            };
            let page = match page {
                Ok(PageRead::Page(page)) => page,
                Ok(PageRead::RowTooLarge { .. }) => {
                    read.bytes_cut = true;
                    return (Ok(read), Stopped::Running);
                }
                Ok(PageRead::Gone | PageRead::PositionGone) => {
                    return (
                        Err(McpRefused::NoAnswer(Cause::new(
                            "the engine no longer holds the statement",
                        ))),
                        Stopped::Unknown,
                    );
                }
                Ok(PageRead::NotShown(what)) => {
                    return (Err(McpRefused::NotShown(what)), Stopped::Running);
                }
                Ok(PageRead::Ended(_)) => return self.why_ended(target).await,
                Err(NoAnswer(cause)) => {
                    if asked_again {
                        return (Err(McpRefused::NoAnswer(cause)), Stopped::Unknown);
                    }
                    asked_again = true;
                    continue;
                }
            };
            asked_again = false;
            if read.columns.is_empty() {
                read.columns = page.columns.into_iter().map(|c| c.name).collect();
            }
            if page.types.is_some() {
                types = page.types;
            }
            for row in page.rows {
                used = used.saturating_add(size(&row));
                read.rows.push(row.into_iter().map(text).collect());
            }
            if read.rows.len() > max_rows {
                read.more = true;
                read.rows.truncate(max_rows);
                return (Ok(read), Stopped::Running);
            }
            if page.oversized_row {
                read.bytes_cut = true;
                return (Ok(read), Stopped::Running);
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => return (Ok(read), Stopped::Ended(End::Succeeded)),
            }
        }
    }

    /// The result broke off: the statement's own end says why.
    async fn why_ended(&self, target: &Target) -> (Result<McpRows, McpRefused>, Stopped) {
        let asked = timeout(
            CANCEL_CALL,
            self.api.engine.progress(target, Duration::ZERO),
        )
        .await;
        match asked {
            Ok(Ok(Progress::Failed(failure))) => self.failed(self.kept(failure)).await,
            // The caller did not cancel it, so it is told in the engine's class; the record says `cancelled`.
            Ok(Ok(Progress::Cancelled)) => (
                Err(McpRefused::Engine(EngineFailure {
                    class: OPERATION_CANCELED.to_owned(),
                    sqlstate: Sqlstate::new("HY008"),
                    start: None,
                    stop: None,
                    message: "The statement was cancelled.".to_owned(),
                })),
                Stopped::Ended(End::Cancelled),
            ),
            Ok(Err(NoAnswer(cause))) => (Err(McpRefused::NoAnswer(cause)), Stopped::Unknown),
            Ok(Ok(_)) | Err(_) => (
                Err(McpRefused::NoAnswer(Cause::new(
                    "the statement's result broke off",
                ))),
                Stopped::Unknown,
            ),
        }
    }

    /// The closing steps: cancel, the row's end, release. None of them is waited for by the caller, and a failed one
    /// does not stop the next. A cancel without an answer writes no end, for the statement may still run: the
    /// housekeeping stops and ends a row that kept its state.
    async fn close(&self, target: &Target, stopped: Stopped) {
        let end = match stopped {
            Stopped::Ended(end) => Some(end),
            Stopped::Running => match self.cancel(target).await {
                Some(CancelAnswer::AlreadyEnded) => Some(self.ended_before_cancel(target).await),
                Some(CancelAnswer::Cancelled | CancelAnswer::Unknown) => Some(End::Cancelled),
                None => None,
            },
            Stopped::Unknown => self.cancel(target).await.map(|_| outcome_unknown()),
        };
        if let Some(end) = end {
            self.finish(&end).await;
        }
        release(&self.api, target).await;
    }

    /// How a statement ended that the cancel came too late for. The cancel's answer does not say, so the engine is
    /// asked; without a clear answer the outcome is unknown, never a guessed success.
    async fn ended_before_cancel(&self, target: &Target) -> End {
        timeout(
            CANCEL_CALL,
            self.api.engine.progress(target, Duration::ZERO),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(end_of)
        .unwrap_or_else(outcome_unknown)
    }

    async fn cancel(&self, target: &Target) -> Option<CancelAnswer> {
        timeout(CANCEL_CALL, self.api.engine.cancel(target))
            .await
            .ok()?
            .ok()
    }

    /// The engine's failure as this work may keep or pass on. A pipeline's check reads other people's rows, and the
    /// engine's text can quote them: the class alone is left of a check's failure.
    fn kept(&self, failure: EngineFailure) -> EngineFailure {
        if !matches!(self.statement.read_for, ReadFor::Check) {
            return failure;
        }
        EngineFailure {
            class: failure.class,
            sqlstate: None,
            start: None,
            stop: None,
            message: String::new(),
        }
    }

    /// The engine's own failure: the answer and the row's end. Its message is kept before that end.
    async fn failed(&self, failure: EngineFailure) -> (Result<McpRows, McpRefused>, Stopped) {
        keep_error(&self.api.store, &self.owner, self.id, &failure).await;
        let end = failure.end();
        (Err(McpRefused::engine(failure)), Stopped::Ended(end))
    }

    /// Writes the row's end. A check's row never carries a detail, however its end was found (also by the closing
    /// steps).
    async fn finish(&self, end: &End) {
        let classed;
        let end = match (&self.statement.read_for, end) {
            (ReadFor::Check, End::Failed { class, .. }) => {
                classed = End::Failed {
                    class: class.clone(),
                    error: None,
                };
                &classed
            }
            _ => end,
        };
        let now = self.api.clock.now();
        let _ = statements::finish(&self.api.store, &self.owner, self.id, end, now).await;
    }

    const fn nothing_in_time(&self) -> McpRows {
        McpRows {
            query_id: self.id,
            columns: Vec::new(),
            rows: Vec::new(),
            more: false,
            bytes_cut: false,
            timed_out: true,
        }
    }
}

/// How a Flight SQL read ended.
enum Read {
    /// The rows reached the statement's bounds, or one of them cannot be shown.
    Shown(Result<bool, RowError>),
    /// The call ended.
    Answered(Result<Queried, NoAnswer>),
    /// The statement's time was up, or the client hung up.
    TimeUp,
}

/// The rows taken so far from a Flight SQL result, within the statement's bounds.
struct FlightRows {
    read: McpRows,
    /// The stream's first message, which every batch is read with.
    schema: Vec<u8>,
    used: u64,
    max_rows: usize,
    max_bytes: u64,
}

impl FlightRows {
    /// Takes the stream's next message. `true` once a row is past a bound: no later message changes the answer.
    fn take(&mut self, message: &[u8]) -> Result<bool, RowError> {
        let batch = rows::decode(&[&self.schema, message, &IPC_END].concat(), None)?;
        if self.schema.is_empty() {
            self.schema = message.to_vec();
            self.read.columns = batch.columns.iter().map(|c| c.name.clone()).collect();
        }
        for k in 0..batch.len() {
            if self.read.rows.len() == self.max_rows {
                self.read.more = true;
                return Ok(true);
            }
            let Some(row) = batch.row(k) else {
                break;
            };
            let (row, _) = row?;
            self.used = self.used.saturating_add(size(&row));
            if self.used > self.max_bytes {
                self.read.bytes_cut = true;
                return Ok(true);
            }
            self.read.rows.push(row.into_iter().map(text).collect());
        }
        Ok(false)
    }
}

pub(super) fn outcome_unknown() -> End {
    End::Failed {
        class: OUTCOME_UNKNOWN.to_owned(),
        error: Some(ErrorDetail::Platform(OUTCOME_UNKNOWN_MESSAGE)),
    }
}

/// A cell's text: a JSON string as it is, null as none, any other value as its JSON.
fn text(value: Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => Some(s),
        other => Some(other.to_string()),
    }
}

/// A row's size, as the engine client counts a page's: its JSON.
fn size(row: &[Value]) -> u64 {
    serde_json::to_vec(row).map_or(0, |v| u64::try_from(v.len()).unwrap_or(u64::MAX))
}

fn request_hash(statement: &McpStatement) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(statement.compute_id.as_bytes());
    if let ReadFor::Lineage { catalog, schema } = &statement.read_for {
        // Each with its length, so two pairs of names never read as one.
        for name in [catalog, schema] {
            hash.update(u64::try_from(name.len()).unwrap_or(u64::MAX).to_be_bytes());
            hash.update(name.as_bytes());
        }
    }
    hash.update(statement.text.as_bytes());
    hash.finalize().into()
}
