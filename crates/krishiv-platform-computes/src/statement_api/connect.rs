// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`StatementEngine`] over Spark Connect (`krishiv-platform-engine-client`): the member's in-cell address with the
//! member certificate, the session and operation ids the row holds. **Every call acts as the statement's owner** (the
//! engine's `x-krishiv-act-as-*`): the certificate says who calls, the metadata says for whom, and the engine
//! authorizes and caps sessions by the latter. The member must hold an `impersonate` right for the platform's
//! principal; one without authentication refuses every call.
//!
//! **Every statement's session has one of two modes**, the row's ([`Target::mode`]), and an engine that does not confirm
//! it is sent no statement ([`ENGINE_NOT_READ_ONLY`]):
//!
//! | Mode | Header | Group | What the engine refuses in it |
//! |---|---|---|---|
//! | [`SessionMode::Read`] | `x-krishiv-read-only` | [`STATEMENT_GROUPS`] | [`READ_ONLY`] |
//! | [`SessionMode::Write`] | `x-krishiv-no-paths` | [`WRITE_GROUPS`] | [`NOT_BY_NAME`] |
//!
//! The writes group's engine role may also run client code and write outside the workspace's catalogs, which only the
//! no-paths session refuses: the two always go together ([`groups`]), and the mode is confirmed before every plan.
//! **A person's agent** reads over the member's Flight SQL instead ([`StatementEngine::agent_query`]): the
//! platform's MCP server's certificate, one read-only call, no operation to keep or release.
//!
//! A table load's session ([`SessionMode::Load`]) has neither refusal. It is no statement's: the client sends no text into
//! one, and only a load's own row names one ([`crate::statements::submitting`]), which no statement route reads.
//!
//! - **submit:** the current catalog and schema first when the request named them (their own operations, not
//!   reattachable), then `ExecutePlan` reattachable under the row's operation id. The first response (or error)
//!   answers: an error with the engine's class is [`Submitted::Refused`], except
//!   `INVALID_HANDLE.OPERATION_ALREADY_EXISTS` ([`Submitted::Known`]: another text under the id; the engine attaches
//!   the same text to its operation, which is accepted again) and `.OPERATION_ABANDONED`
//!   ([`Submitted::Abandoned`]). **Until its first response the engine cancels an operation whose call is
//!   dropped**, so the call runs in its own task and a caller that stops waiting drops nothing; after it, a
//!   reattachable operation outlives its stream.
//! - **kept:** the engine abandons an operation with no stream attached for `krishiv.connect.execute
//!   .detachedTimeout` (5 min): it cancels a running one and frees a finished one's result. Each operation this
//!   process submitted or followed is therefore attached again every [`KEEP_EVERY`] (a reattach whose stream is
//!   dropped at once: it restarts the engine's clock and reads nothing here), until it ended and
//!   [`RESULT_LIFE`] passed since its last use here. Keeping never releases the session: another replica may have
//!   read the result since, or not yet written the row's end, so the routes and the housekeeping's removal of the
//!   row do ([`EngineReattach`](super::EngineReattach)). The task is this process's: after a replica ends, the
//!   housekeeping's next turn (or a progress call on any replica) keeps its running operations again. A result
//!   whose row had already ended by then is kept again only by its next use, within the engine's 5 min.
//! - **progress:** `GetStatus`, polled every [`POLL`] within `wait`. A failed operation's error comes from a
//!   reattach (`GetStatus` carries none); when the engine no longer has it, the class is [`ERROR_LOST`] (also when
//!   over 10 MiB of result precede the error and a first read was cut, until the pages keep a cursor). A session
//!   the engine does not know (`INVALID_HANDLE.SESSION_*`) is [`Progress::Unknown`].
//! - **cancel:** `Interrupt` by the operation id; when it reached nothing, `GetStatus` says whether the operation
//!   is being cancelled, ended or is unknown.
//! - **release:** `ReleaseSession` (one session a statement; the engine caps live sessions per principal).
//! - **page:** `ReattachExecute` after the cursor's response, each `ArrowBatch` read into JSON rows
//!   ([`super::rows`], on a blocking thread) until the page's rows or bytes are full or `result_complete`, or the
//!   engine sent nothing for [`PAGE_WAIT`] in all (a running statement: the rows so far, maybe none, and the next
//!   page from there); a page full at a batch's end takes only a response the stream already has, never waits. A
//!   page is cut on a row boundary, inside an engine batch where the limit falls there. The cursor is the member's
//!   position, `<rows to skip>.<the last response read whole>` (empty: from the first). **Pages are read forward
//!   and only the last one can be read again:** the engine keeps the responses before the one it last sent while they
//!   fit its retry buffer (10 MiB), so a page stops taking a new response once it has rows and has read
//!   [`PAGE_RESPONSE_BUDGET`] of responses, which leaves its start in the buffer while the next page is read and
//!   the engine runs ahead of it. A stream the engine ends without `result_complete` is attached again after the
//!   last response read; one taken over by another attach (`INVALID_CURSOR.DISCONNECTED`, a keep's) too. An
//!   operation the engine no longer holds, or a position it never sent, is [`PageRead::Gone`]; a position it sent
//!   and dropped since (`INVALID_CURSOR.POSITION_NOT_AVAILABLE`) is [`PageRead::PositionGone`]; any other error
//!   of the engine's is the operation's own (it failed or was cancelled while read), [`PageRead::Ended`].
//!
//! Every call but the submit is bounded by its caller; the submit ends with its answer or its connection.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use arrow_array::RecordBatch;
use krishiv_platform_api::trace;
use krishiv_platform_engine_client::flight::{Named, QueryClient, QueryError};
use krishiv_platform_engine_client::load::LoadPlan;
use krishiv_platform_engine_client::{
    CallError, EngineClient, EngineError, ErrorKept, Ids, OperationState, Release, SessionMode,
    TlsMaterial,
};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_types::log::Cause;
use tokio::sync::mpsc;
use tokio::time::Instant;
use uuid::Uuid;

use super::cursor::{PageCursor, Position, position};
use super::engine::{
    AgentQuery, CancelAnswer, EngineFailure, NoAnswer, Page, PageLimits, PageRead, Progress,
    Queried, StatementEngine, StatementSigner, Submission, Submitted, Target, own_task,
};
use super::kept::is_kept;
use super::rows::{self, ResultTypes, RowError};
use super::session_mode::{
    ENGINE_NOT_READ_ONLY, ENGINE_NOT_READ_ONLY_MESSAGE, ERROR_LOST, NO_PATH_GRANT_MESSAGE,
    NOT_BY_NAME, NOT_BY_NAME_MESSAGE, OPERATION_CANCELED, POSITION_MESSAGE, READ_ONLY,
    READ_ONLY_MESSAGE, READ_ONLY_POSITION_MESSAGE, groups,
};
use crate::statements::Sqlstate;

use super::engine;

mod keep;
mod page;
mod submit;

use keep::OwnedIds;
pub use page::{PAGE_RESPONSE_BUDGET, PAGE_WAIT};

/// How often `progress` asks again while it waits.
pub const POLL: Duration = Duration::from_millis(200);

/// How often a followed operation is attached again: several times within the engine's 5 min.
pub const KEEP_EVERY: Duration = Duration::from_secs(60);

/// How long an ended operation is kept after its last use here.
const RESULT_LIFE: Duration = Duration::from_secs(60 * 60);

/// A member's client unused this long is dropped (members come and go with every start on demand).
const CLIENT_IDLE: Duration = Duration::from_secs(10 * 60);

/// Where the TLS material for a member comes from: asked at each call with the member's id, so renewed material is
/// presented and the member's own server name is checked (`TlsMaterial::domain`). An error is the call's
/// [`NoAnswer`]: no member is called without the material.
pub type TlsSource = Arc<dyn Fn(Uuid) -> Result<TlsMaterial, NoAnswer> + Send + Sync>;

struct Cached {
    client: EngineClient,
    tls: Option<TlsMaterial>,
    used: Instant,
}

/// A kept operation.
#[derive(Debug, Clone, Copy)]
struct Kept {
    /// Which keep task is its own (one released and kept again has a new one).
    task: Uuid,
    /// Its last use here.
    used: Instant,
    /// When a turn first saw it ended.
    ended: Option<Instant>,
}

impl Kept {
    /// The result's life is over: it ended, and was last used, that long ago.
    fn over(&self, life: Duration) -> bool {
        self.ended.unwrap_or(self.used).max(self.used).elapsed() >= life
    }
}

struct Inner {
    tls: Option<TlsSource>,
    /// The platform's MCP server's certificate, per member ([`ConnectEngine::with_agent_tls`]).
    agent_tls: OnceLock<TlsSource>,
    signer: Option<Arc<dyn StatementSigner>>,
    keep_every: Duration,
    result_life: Duration,
    page_wait: Duration,
    clients: Mutex<HashMap<String, Cached>>,
    /// The operations a keep task runs for.
    kept: Mutex<HashMap<Uuid, Kept>>,
}

/// The statement engine over Spark Connect, one channel per member address. Cloning shares it.
#[derive(Clone)]
pub struct ConnectEngine(Arc<Inner>);

impl std::fmt::Debug for ConnectEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectEngine")
            .field("tls", &self.0.tls.is_some())
            .field("signer", &self.0.signer.is_some())
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ConnectEngine {
    /// Presents `tls`'s material to every member, keeping operations every `keep_every` ([`KEEP_EVERY`]).
    #[must_use]
    pub fn new(tls: TlsSource, keep_every: Duration) -> Self {
        Self::with(Some(tls), None, keep_every, RESULT_LIFE, PAGE_WAIT)
    }

    /// As [`ConnectEngine::new`], and every call of a target with [`Target::act_as`] carries the assertion `signer`
    /// signs for it (C-6).
    #[must_use]
    pub fn signing(tls: TlsSource, signer: Arc<dyn StatementSigner>, keep_every: Duration) -> Self {
        Self::with(Some(tls), Some(signer), keep_every, RESULT_LIFE, PAGE_WAIT)
    }

    /// Plain gRPC, for tests: a member takes act-as over it from a loopback peer only.
    #[must_use]
    pub fn plain(keep_every: Duration) -> Self {
        Self::with(None, None, keep_every, RESULT_LIFE, PAGE_WAIT)
    }

    /// As [`ConnectEngine::plain`], signing as [`ConnectEngine::signing`] does, for tests.
    #[must_use]
    pub fn plain_signing(signer: Arc<dyn StatementSigner>, keep_every: Duration) -> Self {
        Self::with(None, Some(signer), keep_every, RESULT_LIFE, PAGE_WAIT)
    }

    fn with(
        tls: Option<TlsSource>,
        signer: Option<Arc<dyn StatementSigner>>,
        keep_every: Duration,
        result_life: Duration,
        page_wait: Duration,
    ) -> Self {
        Self(Arc::new(Inner {
            tls,
            agent_tls: OnceLock::new(),
            signer,
            keep_every,
            result_life,
            page_wait,
            clients: Mutex::new(HashMap::new()),
            kept: Mutex::new(HashMap::new()),
        }))
    }

    /// Runs [`StatementEngine::agent_query`] over Flight SQL, presenting `tls`'s material: the platform's MCP server's,
    /// the one caller the member takes an agent's name from. Set once; a second call changes nothing.
    #[must_use]
    pub fn with_agent_tls(self, tls: TlsSource) -> Self {
        let _ = self.0.agent_tls.set(tls);
        self
    }

    async fn query(
        tls: TlsMaterial,
        address: &str,
        who: Named<'_>,
        sql: &str,
        max_bytes: usize,
        messages: &mpsc::Sender<Vec<u8>>,
    ) -> Result<Queried, NoAnswer> {
        let client = QueryClient::connect_lazy(address, Some(&tls)).map_err(no_answer)?;
        Ok(match client.query(who, sql, max_bytes, messages).await {
            Ok(cut) => Queried::Rows { cut },
            Err(QueryError::TooLarge) => Queried::TooLarge,
            Err(QueryError::Call(CallError::NotConfirmed(_))) => {
                Queried::Refused(not_confirmed_failure())
            }
            Err(QueryError::Call(CallError::Engine(e))) => {
                Queried::Refused(platform_words(as_failure(e, ErrorKept::default())))
            }
            Err(QueryError::Call(e)) => return Err(no_answer(e)),
        })
    }

    fn client(&self, target: &Target) -> Result<EngineClient, NoAnswer> {
        self.client_of(target.member_id, &target.address)
    }

    /// The client of the member at `address`.
    pub(super) fn client_of(
        &self,
        member_id: Uuid,
        address: &str,
    ) -> Result<EngineClient, NoAnswer> {
        let tls = match &self.0.tls {
            Some(source) => Some(source(member_id)?),
            None => None,
        };
        cached(&mut lock(&self.0.clients), address, tls, |tls| {
            EngineClient::connect_lazy(address, tls)
        })
        .map_err(no_answer)
    }
}

/// The client of `address`: the cached one while the TLS material is the same, else a new one. A client unused for
/// [`CLIENT_IDLE`] is dropped.
fn cached(
    clients: &mut HashMap<String, Cached>,
    address: &str,
    tls: Option<TlsMaterial>,
    build: impl FnOnce(Option<&TlsMaterial>) -> Result<EngineClient, CallError>,
) -> Result<EngineClient, CallError> {
    let now = Instant::now();
    clients.retain(|_, c| now.duration_since(c.used) < CLIENT_IDLE);
    if let Some(c) = clients.get_mut(address).filter(|c| c.tls == tls) {
        c.used = now;
        return Ok(c.client.clone());
    }
    let client = build(tls.as_ref())?;
    clients.insert(
        address.to_owned(),
        Cached {
            client: client.clone(),
            tls,
            used: now,
        },
    );
    Ok(client)
}

fn no_answer(e: CallError) -> NoAnswer {
    match e {
        CallError::NoAnswer(m) => NoAnswer(m),
        CallError::NotConfirmed(_) => {
            NoAnswer("the engine did not confirm the session's mode".into())
        }
        CallError::OtherSession => NoAnswer("the plan is not of its session's kind".into()),
        CallError::Engine(e) => NoAnswer(match &e.class {
            Some(class) => Cause::new("unexpected engine answer ").plain(class),
            None => Cause::new("unexpected engine answer without a class"),
        }),
    }
}

/// The refusal of a statement whose compute's engine does not confirm its session's mode: its text was not sent
/// (the client asks first), or its answer was dropped unread.
fn not_confirmed() -> Submitted {
    Submitted::Refused(not_confirmed_failure())
}

fn not_confirmed_failure() -> EngineFailure {
    EngineFailure {
        class: ENGINE_NOT_READ_ONLY.to_owned(),
        sqlstate: None,
        start: None,
        stop: None,
        message: ENGINE_NOT_READ_ONLY_MESSAGE.to_owned(),
    }
}

/// The engine's error as a failure, with what it `kept` under the error's id.
fn as_failure(e: EngineError, kept: ErrorKept) -> EngineFailure {
    EngineFailure {
        class: e
            .class
            .or(kept.class)
            .unwrap_or_else(|| "INTERNAL_ERROR".to_owned()),
        sqlstate: e.sqlstate.as_deref().and_then(Sqlstate::new),
        start: kept.position.map(|p| p.0),
        stop: kept.position.map(|p| p.1),
        message: e.message,
    }
}

/// `failure` in the platform's words: a refusal of the session's mode has the platform's own class and message;
/// one of a place in the engine's files keeps its class.
fn platform_words(mut failure: EngineFailure) -> EngineFailure {
    if failure.class == "KRISHIV_MCP_STATEMENT_NOT_ALLOWED" {
        READ_ONLY.clone_into(&mut failure.class);
        READ_ONLY_MESSAGE.clone_into(&mut failure.message);
    } else if failure.class == "KRISHIV_SESSION_MODE_NOT_ALLOWED" {
        NOT_BY_NAME.clone_into(&mut failure.class);
        NOT_BY_NAME_MESSAGE.clone_into(&mut failure.message);
    } else if failure.class == "KRISHIV_SESSION_LIMIT" {
        SESSION_LIMIT_MESSAGE.clone_into(&mut failure.message);
    } else if failure.class == "KRISHIV_INSUFFICIENT_PERMISSIONS"
        && failure.message.contains(" on path '")
    {
        NO_PATH_GRANT_MESSAGE.clone_into(&mut failure.message);
    }
    failure
}

/// The session is gone or was never opened (`INVALID_HANDLE.SESSION_NOT_FOUND`, `.SESSION_CLOSED`, ...).
pub(super) fn session_unknown(e: &EngineError) -> bool {
    e.class
        .as_deref()
        .is_some_and(|c| c.starts_with("INVALID_HANDLE.SESSION_"))
}

/// The engine's own message names a session release and an engine key, neither usable from the console.
const SESSION_LIMIT_MESSAGE: &str = "This compute holds as many sessions of yours as it allows: wait for your \
    running statements and job tasks to end, or cancel some, then run this again.";

impl ConnectEngine {
    /// The engine's error as the row's failure: class, SQLSTATE, position and message, in the platform's words
    /// ([`platform_words`]). The class is the status's, or (long parameters leave it out there) the one the engine
    /// kept under the `errorId`.
    pub(super) async fn failure(
        client: &EngineClient,
        ids: Ids<'_>,
        e: EngineError,
    ) -> EngineFailure {
        let kept = match &e.error_id {
            Some(id) => client.error_details(ids, id).await.unwrap_or_default(),
            None => ErrorKept::default(),
        };
        platform_words(as_failure(e, kept))
    }

    /// The failed operation's error: reattaches replay what the engine holds and end with it. An engine that no
    /// longer has it (the operation was abandoned or released since) still said `FAILED`: [`ERROR_LOST`].
    /// An operation that a cancel stopped can end `FAILED` with [`OPERATION_CANCELED`]: that one is cancelled.
    async fn failed(&self, client: &EngineClient, owned: &OwnedIds) -> Result<Progress, NoAnswer> {
        let mut last: Option<String> = None;
        let error = loop {
            let mut moved = false;
            let ended = match client.reattach(owned.ids(), last.as_deref()).await {
                Ok(mut stream) => loop {
                    match stream.message().await {
                        Ok(Some(r)) => {
                            moved = true;
                            last = Some(r.response_id);
                        }
                        Err(status) => break Some(CallError::from(status)),
                        Ok(None) => break None,
                    }
                },
                Err(e) => Some(e),
            };
            match ended {
                Some(e) => break Some(e),
                // The engine cuts a long stream without an error: go on after the last response.
                None if moved => {}
                None => break None,
            }
        };
        match error {
            // Another reader (or a keep) took the stream over: ask again.
            Some(CallError::Engine(e)) if e.is("INVALID_CURSOR.DISCONNECTED") => Err(NoAnswer(
                "another stream of the operation was attached".into(),
            )),
            // The cancel won over the statement's end, and the engine recorded it as the error: nothing failed. A
            // killed or limited query has another class.
            Some(CallError::Engine(e)) if e.is(OPERATION_CANCELED) => Ok(Progress::Cancelled),
            Some(CallError::Engine(e)) if !e.is("INVALID_HANDLE") && !e.is("INVALID_CURSOR") => Ok(
                Progress::Failed(Self::failure(client, owned.ids(), e).await),
            ),
            Some(
                e @ (CallError::NoAnswer(_) | CallError::NotConfirmed(_) | CallError::OtherSession),
            ) => Err(no_answer(e)),
            Some(CallError::Engine(_)) | None => Ok(Progress::Failed(EngineFailure {
                class: ERROR_LOST.to_owned(),
                sqlstate: None,
                start: None,
                stop: None,
                message: "The statement failed; the compute no longer has its error.".to_owned(),
            })),
        }
    }

    async fn progress_inner(&self, target: &Target, wait: Duration) -> Result<Progress, NoAnswer> {
        let client = self.client(target)?;
        let owned = self.owned(target);
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let state = match client.status(owned.ids()).await {
                Ok(state) => state,
                Err(CallError::Engine(e)) if session_unknown(&e) => return Ok(Progress::Unknown),
                Err(e) => return Err(no_answer(e)),
            };
            match state {
                OperationState::Running | OperationState::Terminating => self.keep(target),
                OperationState::Succeeded => {
                    self.keep(target);
                    return Ok(Progress::Succeeded { row_count: None });
                }
                OperationState::Cancelled => return Ok(Progress::Cancelled),
                OperationState::Unknown => return Ok(Progress::Unknown),
                OperationState::Failed => return self.failed(&client, &owned).await,
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Ok(Progress::Running);
            }
            tokio::time::sleep(POLL.min(deadline - now)).await;
        }
    }

    async fn cancel_inner(&self, target: &Target) -> Result<CancelAnswer, NoAnswer> {
        let client = self.client(target)?;
        let owned = self.owned(target);
        match client.interrupt(owned.ids()).await {
            Ok(true) => return Ok(CancelAnswer::Cancelled),
            Ok(false) => {}
            Err(CallError::Engine(e)) if session_unknown(&e) => return Ok(CancelAnswer::Unknown),
            Err(e) => return Err(no_answer(e)),
        }
        match client.status(owned.ids()).await {
            Ok(OperationState::Unknown) => Ok(CancelAnswer::Unknown),
            // An earlier cancel's: the engine has it.
            Ok(OperationState::Terminating) => Ok(CancelAnswer::Cancelled),
            // Running here means the interrupt found it between states; ask again later (the route answers the
            // row): the engine did not say it has the cancel.
            Ok(OperationState::Running) => Err(NoAnswer(
                "the interrupt reached no running operation, yet it runs".into(),
            )),
            Ok(_) => Ok(CancelAnswer::AlreadyEnded),
            Err(CallError::Engine(e)) if session_unknown(&e) => Ok(CancelAnswer::Unknown),
            Err(e) => Err(no_answer(e)),
        }
    }
}

impl StatementEngine for ConnectEngine {
    fn takes_writes<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<bool, NoAnswer>> {
        Box::pin(self.takes_writes_inner(target))
    }

    fn submit<'a>(
        &'a self,
        submission: &'a Submission,
    ) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        let (engine, submission) = (self.clone(), submission.clone());
        own_task(async move { engine.submit_inner(&submission, None).await })
    }

    fn open_kept<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<String, NoAnswer>> {
        let (engine, target) = (self.clone(), target.clone());
        own_task(async move {
            let client = engine.client(&target)?;
            client
                .open_session(engine.owned(&target).ids())
                .await
                .map_err(no_answer)
        })
    }

    fn submit_kept<'a>(
        &'a self,
        submission: &'a Submission,
        server_id: &'a str,
        moves: bool,
    ) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        let (engine, submission) = (self.clone(), submission.clone());
        let server_id = server_id.to_owned();
        own_task(async move {
            engine
                .submit_inner(&submission, Some((&server_id, moves)))
                .await
        })
    }

    fn close_kept<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Ok(client) = self.client(target) {
                // Not answered: the engine ends the idle session itself.
                let _ = client.release_session(self.owned(target).ids()).await;
            }
        })
    }

    fn submit_load<'a>(
        &'a self,
        target: &'a Target,
        load: LoadPlan,
    ) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        let (engine, target) = (self.clone(), target.clone());
        own_task(async move { engine.submit_load_inner(&target, load).await })
    }

    fn progress<'a>(
        &'a self,
        target: &'a Target,
        wait: Duration,
    ) -> BoxFuture<'a, Result<Progress, NoAnswer>> {
        Box::pin(self.progress_inner(target, wait))
    }

    fn page<'a>(
        &'a self,
        target: &'a Target,
        cursor: Option<&'a str>,
        types: Option<&'a ResultTypes>,
        limits: PageLimits,
    ) -> BoxFuture<'a, Result<PageRead, NoAnswer>> {
        Box::pin(self.page_inner(target, cursor, types, limits))
    }

    fn release<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            lock(&self.0.kept).remove(&target.operation_id);
            let Ok(client) = self.client(target) else {
                return;
            };
            // Not answered: the engine frees the idle operation or session itself.
            let owned = self.owned(target);
            if is_kept(target.session_id) {
                let _ = client.release(owned.ids(), Release::All).await;
            } else {
                let _ = client.release_session(owned.ids()).await;
            }
        })
    }

    fn cancel<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<CancelAnswer, NoAnswer>> {
        Box::pin(self.cancel_inner(target))
    }

    fn agent_query<'a>(
        &'a self,
        member_id: Uuid,
        address: &'a str,
        who: Named<'a>,
        sql: &'a str,
        max_bytes: usize,
        messages: mpsc::Sender<Vec<u8>>,
    ) -> Option<AgentQuery<'a>> {
        let source = self.0.agent_tls.get()?;
        Some(Box::pin(async move {
            Self::query(source(member_id)?, address, who, sql, max_bytes, &messages).await
        }))
    }
}

#[cfg(test)]
mod tests;
