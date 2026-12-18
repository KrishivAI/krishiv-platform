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
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use krishiv_platform_engine_client::{
    CallError, EngineClient, EngineError, ErrorKept, Ids, OperationState, SessionMode, TlsMaterial,
};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_types::log::Cause;
use tokio::time::Instant;
use uuid::Uuid;

use super::engine::{
    CancelAnswer, EngineFailure, NoAnswer, Page, PageLimits, PageRead, Progress, StatementEngine,
    Submission, Submitted, Target,
};
use super::rows::{self, ResultTypes, RowError};
use crate::statements::Sqlstate;

/// How often `progress` asks again while it waits.
pub const POLL: Duration = Duration::from_millis(200);

/// How often a followed operation is attached again: several times within the engine's 5 min.
pub const KEEP_EVERY: Duration = Duration::from_secs(60);

/// How long an ended operation is kept after its last use here.
const RESULT_LIFE: Duration = Duration::from_secs(60 * 60);

/// A member's client unused this long is dropped (members come and go with every start on demand).
const CLIENT_IDLE: Duration = Duration::from_secs(10 * 60);

/// The groups the calls of a statement that only reads act with. The engine binds a session to them, so they never change in a
/// row's life: they follow the row's mode ([`groups`]), not the person's teams. The member's configuration (`platformd` writes it)
/// allows the platform's principal to act for this group and maps it to the role `RUN` gives; what the person may read
/// is checked by name.
pub const STATEMENT_GROUPS: &[&str] = &["krishiv-platform-statements"];

/// The groups of a statement that may write: only ever with [`SessionMode::Write`].
pub const WRITE_GROUPS: &[&str] = &["krishiv-platform-writes"];

/// The groups of a session of `mode`.
#[must_use]
pub const fn groups(mode: SessionMode) -> &'static [&'static str] {
    match mode {
        SessionMode::Read => STATEMENT_GROUPS,
        SessionMode::Write => WRITE_GROUPS,
    }
}

/// The class of a statement the engine says failed and whose error it no longer has.
pub const ERROR_LOST: &str = "KRISHIV_STATEMENT_ERROR_LOST";

/// The class of a statement refused because its session only reads (the engine's
/// `KRISHIV_MCP_STATEMENT_NOT_ALLOWED`, whose name and text are not for a person here).
pub const READ_ONLY: &str = "KRISHIV_STATEMENT_READ_ONLY";

/// What a [`READ_ONLY`] refusal says.
pub const READ_ONLY_MESSAGE: &str = "This statement ran in a session that only reads tables by name. Reading a file \
     path, writing, creating or dropping objects, SET and temporary views are refused. Writing needs the role operator \
     or admin in the workspace, and a compute whose engine takes writes: restart a compute that was started before the \
     last upgrade. Each statement runs in a session of its own, so a setting or a temporary view would not last to the \
     next statement.";

/// The class of a statement refused because its session, which may write, names every table (the engine's
/// `KRISHIV_SESSION_MODE_NOT_ALLOWED`, whose text names the engine's header).
pub const NOT_BY_NAME: &str = "KRISHIV_STATEMENT_NOT_ALLOWED";

/// What a [`NOT_BY_NAME`] refusal says.
pub const NOT_BY_NAME_MESSAGE: &str = "A statement reads and writes tables by name. A file path, a LOCATION, client \
     code, SET and temporary views are refused. Each statement runs in a session of its own, so a setting or a \
     temporary view would not last to the next statement.";

/// What the refusal of a request's `catalog` with a `schema` says: the engine sets them with a `USE`, which it does
/// not support of a namespace in a declared catalog, as every workspace catalog is.
const POSITION_MESSAGE: &str = "In this release a statement cannot start in a schema of a workspace catalog. Leave \
     out `schema`, and name each table with its schema: schema.table, or catalog.schema.table.";

/// What a [`READ_ONLY`] refusal of a request's `catalog` or `schema` says: the engine (0.3.2) refuses to set them in a
/// session that only reads.
pub const READ_ONLY_POSITION_MESSAGE: &str = "The compute's engine version takes no `catalog` or `schema` with a \
     statement. Leave both out, and name each table in full: catalog.schema.table.";

/// The class of a statement refused because its compute's engine does not confirm the session's mode.
pub const ENGINE_NOT_READ_ONLY: &str = "KRISHIV_COMPUTE_ENGINE_NOT_READ_ONLY";

/// What an [`ENGINE_NOT_READ_ONLY`] refusal says.
pub const ENGINE_NOT_READ_ONLY_MESSAGE: &str = "The compute's engine version does not support read-only sessions, \
     which every statement needs, so the statement was refused. Whoever runs this Krishiv installation must upgrade \
     its engine.";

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
        Self::with(Some(tls), keep_every, RESULT_LIFE, PAGE_WAIT)
    }

    /// Plain gRPC, for tests: a member takes act-as over it from a loopback peer only.
    #[must_use]
    pub fn plain(keep_every: Duration) -> Self {
        Self::with(None, keep_every, RESULT_LIFE, PAGE_WAIT)
    }

    fn with(
        tls: Option<TlsSource>,
        keep_every: Duration,
        result_life: Duration,
        page_wait: Duration,
    ) -> Self {
        Self(Arc::new(Inner {
            tls,
            keep_every,
            result_life,
            page_wait,
            clients: Mutex::new(HashMap::new()),
            kept: Mutex::new(HashMap::new()),
        }))
    }

    fn client(&self, target: &Target) -> Result<EngineClient, NoAnswer> {
        let tls = match &self.0.tls {
            Some(source) => Some(source(target.member_id)?),
            None => None,
        };
        let address = target.address.as_str();
        cached(&mut lock(&self.0.clients), address, tls, |tls| {
            EngineClient::connect_lazy(address, tls)
        })
        .map_err(no_answer)
    }

    /// Keeps the operation attached from now on (one task an operation; a use moves its end).
    fn keep(&self, target: &Target) {
        let now = Instant::now();
        let mut kept = lock(&self.0.kept);
        if let Some(k) = kept.get_mut(&target.operation_id) {
            k.used = now;
        } else {
            let task = Uuid::now_v7();
            kept.insert(
                target.operation_id,
                Kept {
                    task,
                    used: now,
                    ended: None,
                },
            );
            tokio::spawn(self.clone().keep_task(target.clone(), task));
        }
    }

    /// Ends the keep that read `read`: forgets the operation, unless it was used since (its end moved, so the keep
    /// goes on: `false`) or another task keeps it now.
    fn end_keep(&self, target: &Target, read: Kept) -> bool {
        let mut kept = lock(&self.0.kept);
        match kept.get(&target.operation_id) {
            Some(k) if k.task != read.task => true,
            Some(k) if k.used > read.used => false,
            _ => {
                kept.remove(&target.operation_id);
                true
            }
        }
    }

    async fn keep_task(self, target: Target, task: Uuid) {
        let owned = OwnedIds::of(&target);
        loop {
            tokio::time::sleep(self.0.keep_every).await;
            let Some(kept) = lock(&self.0.kept)
                .get(&target.operation_id)
                .filter(|k| k.task == task)
                .copied()
            else {
                return;
            };
            let over = kept.over(self.0.result_life);
            let Ok(client) = self.client(&target) else {
                if over && self.end_keep(&target, kept) {
                    return;
                }
                continue;
            };
            let bound = self.0.keep_every.max(Duration::from_secs(1));
            let state = tokio::time::timeout(bound, client.status(owned.ids())).await;
            let gone = match state {
                Ok(Ok(OperationState::Running | OperationState::Terminating)) => false,
                Ok(Ok(OperationState::Succeeded | OperationState::Failed)) => {
                    // The result's life counts from its end at the earliest, however long ago the last use was.
                    kept.ended.is_some() && over
                }
                Ok(Ok(OperationState::Cancelled | OperationState::Unknown)) => true,
                // No answer, or a refusal that may pass: ask again, until the result's life is over.
                Ok(Err(CallError::Engine(ref e))) => session_unknown(e) || over,
                Ok(Err(CallError::NoAnswer(_) | CallError::NotConfirmed(_))) | Err(_) => over,
            };
            if matches!(
                state,
                Ok(Ok(OperationState::Succeeded | OperationState::Failed))
            ) && let Some(k) = lock(&self.0.kept).get_mut(&target.operation_id)
            {
                k.ended.get_or_insert_with(Instant::now);
            }
            if gone && self.end_keep(&target, kept) {
                return;
            }
            // The stream is dropped at once; an answer that is an error is read at the next status.
            let _ = tokio::time::timeout(bound, client.reattach(owned.ids(), None)).await;
        }
    }
}

/// The ids of a call, owned (the client borrows them).
struct OwnedIds {
    session: String,
    operation: String,
    user: String,
    mode: SessionMode,
}

impl OwnedIds {
    fn of(target: &Target) -> Self {
        Self {
            session: target.session_id.to_string(),
            operation: target.operation_id.to_string(),
            user: target.principal.to_string(),
            mode: target.mode,
        }
    }

    fn with_operation(&self, operation: Uuid) -> Self {
        Self {
            session: self.session.clone(),
            operation: operation.to_string(),
            user: self.user.clone(),
            mode: self.mode,
        }
    }

    fn ids(&self) -> Ids<'_> {
        Ids {
            session_id: &self.session,
            operation_id: &self.operation,
            user_id: &self.user,
            groups: groups(self.mode),
            mode: self.mode,
        }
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
        CallError::Engine(e) => NoAnswer(match &e.class {
            Some(class) => Cause::new("unexpected engine answer ").plain(class),
            None => Cause::new("unexpected engine answer without a class"),
        }),
    }
}

/// The refusal of a statement whose compute's engine does not confirm its session's mode: its text was not sent
/// (the client asks first), or its answer was dropped unread.
fn not_confirmed() -> Submitted {
    Submitted::Refused(EngineFailure {
        class: ENGINE_NOT_READ_ONLY.to_owned(),
        sqlstate: None,
        start: None,
        stop: None,
        message: ENGINE_NOT_READ_ONLY_MESSAGE.to_owned(),
    })
}

/// The session is gone or was never opened (`INVALID_HANDLE.SESSION_NOT_FOUND`, `.SESSION_CLOSED`, ...).
fn session_unknown(e: &EngineError) -> bool {
    e.class
        .as_deref()
        .is_some_and(|c| c.starts_with("INVALID_HANDLE.SESSION_"))
}

/// How many times one page read attaches again after a stream ended early or was taken over.
const PAGE_ATTACHES: u32 = 4;

/// The engine responses one page reads at most once it has rows (the last may pass it): under the engine's
/// 10 MiB retry buffer, with room for what the engine sends ahead of a reader, so the last page read can be read
/// again.
pub const PAGE_RESPONSE_BUDGET: usize = 4 << 20;

/// How long one page read waits in all for the engine's responses (a running statement's next batch) before it
/// answers the rows it has, maybe none, with the next page at the same place. A finished result is all held, so its
/// read never waits that long.
pub const PAGE_WAIT: Duration = Duration::from_secs(5);

/// Where a page starts: after the response `after` (`None`: the first), `skip` rows into the next batch.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PageCursor {
    after: Option<String>,
    skip: usize,
}

impl PageCursor {
    /// `None` for a token this engine never gave.
    fn parse(token: &str) -> Option<Self> {
        let (skip, after) = token.split_once('.')?;
        if skip.is_empty() || !skip.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(Self {
            after: (!after.is_empty()).then(|| after.to_owned()),
            skip: skip.parse().ok()?,
        })
    }

    fn token(&self) -> String {
        format!(
            "{}.{}",
            self.skip,
            self.after.as_deref().unwrap_or_default()
        )
    }
}

/// What a page read answers for `e`, when the engine no longer holds the result or the position asked for.
fn result_gone(e: &EngineError) -> Option<PageRead> {
    if e.is("INVALID_CURSOR.POSITION_NOT_AVAILABLE") {
        Some(PageRead::PositionGone)
    } else if e.is("INVALID_HANDLE") || e.is("INVALID_CURSOR.POSITION_NOT_FOUND") {
        Some(PageRead::Gone)
    } else {
        None
    }
}

/// What sets the session's position for a request's catalog and schema.
#[derive(Debug, PartialEq, Eq)]
enum Position {
    /// SQL: both names, or a schema alone with the keyword (a bare `USE x` takes a catalog named `x` first).
    Sql(String),
    /// A catalog alone: the catalog call, which never sets a namespace.
    Catalog(String),
}

fn position(catalog: Option<&str>, schema: Option<&str>) -> Option<Position> {
    let quote = |s: &str| format!("`{}`", s.replace('`', "``"));
    match (catalog, schema) {
        (Some(c), Some(s)) => Some(Position::Sql(format!("USE {}.{}", quote(c), quote(s)))),
        (None, Some(s)) => Some(Position::Sql(format!("USE SCHEMA {}", quote(s)))),
        (Some(c), None) => Some(Position::Catalog(c.to_owned())),
        (None, None) => None,
    }
}

impl ConnectEngine {
    /// The engine's error as the row's failure: class, SQLSTATE, position and message. The class is the status's,
    /// or (long parameters leave it out there) the one the engine kept under the `errorId`.
    /// A refusal of the session's mode has the platform's own class and words.
    async fn failure(client: &EngineClient, ids: Ids<'_>, e: EngineError) -> EngineFailure {
        let mut failure = Self::engine_failure(client, ids, e).await;
        if failure.class == "KRISHIV_MCP_STATEMENT_NOT_ALLOWED" {
            READ_ONLY.clone_into(&mut failure.class);
            READ_ONLY_MESSAGE.clone_into(&mut failure.message);
        } else if failure.class == "KRISHIV_SESSION_MODE_NOT_ALLOWED" {
            NOT_BY_NAME.clone_into(&mut failure.class);
            NOT_BY_NAME_MESSAGE.clone_into(&mut failure.message);
        }
        failure
    }

    async fn engine_failure(client: &EngineClient, ids: Ids<'_>, e: EngineError) -> EngineFailure {
        let kept = match &e.error_id {
            Some(id) => client.error_details(ids, id).await.unwrap_or_default(),
            None => ErrorKept::default(),
        };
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

    async fn takes_writes_inner(&self, target: &Target) -> Result<bool, NoAnswer> {
        let client = self.client(target)?;
        let writes = OwnedIds {
            mode: SessionMode::Write,
            ..OwnedIds::of(target)
        };
        match client.confirm_mode(writes.ids()).await {
            Ok(()) => Ok(true),
            // An engine without the mode; a member that does not know the writes group refuses the caller.
            Err(CallError::NotConfirmed(_) | CallError::Engine(_)) => Ok(false),
            Err(e @ CallError::NoAnswer(_)) => Err(no_answer(e)),
        }
    }

    async fn submit_inner(&self, submission: &Submission) -> Result<Submitted, NoAnswer> {
        let target = &submission.target;
        let client = self.client(target)?;
        let owned = OwnedIds::of(target);
        if let Some(position) =
            position(submission.catalog.as_deref(), submission.schema.as_deref())
        {
            let own = owned.with_operation(Uuid::now_v7());
            let answered = match &position {
                Position::Sql(sql) => client.execute_sql(own.ids(), sql, false).await,
                Position::Catalog(name) => client.set_current_catalog(own.ids(), name).await,
            };
            let drained = match answered {
                Ok(mut stream) => loop {
                    match stream.message().await {
                        Ok(Some(_)) => {}
                        Err(status) => break Err(CallError::from(status)),
                        Ok(None) => break Ok(()),
                    }
                },
                Err(e) => Err(e),
            };
            match drained {
                Ok(()) => {}
                Err(CallError::Engine(e)) => {
                    let mut failure = Self::failure(&client, own.ids(), e).await;
                    // Its position is in the `USE`, a text the caller never sent.
                    (failure.start, failure.stop) = (None, None);
                    match failure.class.as_str() {
                        "KRISHIV_UNSUPPORTED_FEATURE"
                            if submission.catalog.is_some() && submission.schema.is_some() =>
                        {
                            POSITION_MESSAGE.clone_into(&mut failure.message);
                        }
                        READ_ONLY => {
                            READ_ONLY_POSITION_MESSAGE.clone_into(&mut failure.message);
                        }
                        _ => {}
                    }
                    return Ok(Submitted::Refused(failure));
                }
                Err(CallError::NotConfirmed(_)) => return Ok(not_confirmed()),
                Err(e) => return Err(no_answer(e)),
            }
        }
        let first = match client
            .execute_sql(owned.ids(), &submission.text, true)
            .await
        {
            Ok(mut stream) => match stream.message().await {
                Err(status) => Err(CallError::from(status)),
                Ok(Some(_) | None) => Ok(()),
            },
            Err(e) => Err(e),
        };
        match first {
            Ok(()) => {
                self.keep(target);
                Ok(Submitted::Accepted {
                    engine_handle: None,
                })
            }
            Err(CallError::Engine(e)) if e.is("INVALID_HANDLE.OPERATION_ALREADY_EXISTS") => {
                Ok(Submitted::Known)
            }
            Err(CallError::Engine(e)) if e.is("INVALID_HANDLE.OPERATION_ABANDONED") => {
                Ok(Submitted::Abandoned)
            }
            Err(CallError::Engine(e)) => Ok(Submitted::Refused(
                Self::failure(&client, owned.ids(), e).await,
            )),
            Err(CallError::NotConfirmed(_)) => Ok(not_confirmed()),
            Err(e) => Err(no_answer(e)),
        }
    }

    /// The failed operation's error: reattaches replay what the engine holds and end with it. An engine that no
    /// longer has it (the operation was abandoned or released since) still said `FAILED`: [`ERROR_LOST`].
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
            Some(CallError::Engine(e)) if !e.is("INVALID_HANDLE") && !e.is("INVALID_CURSOR") => Ok(
                Progress::Failed(Self::failure(client, owned.ids(), e).await),
            ),
            Some(e @ (CallError::NoAnswer(_) | CallError::NotConfirmed(_))) => Err(no_answer(e)),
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
        let owned = OwnedIds::of(target);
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

    async fn page_inner(
        &self,
        target: &Target,
        cursor: Option<&str>,
        known: Option<&ResultTypes>,
        limits: PageLimits,
    ) -> Result<PageRead, NoAnswer> {
        let start = match cursor {
            None => PageCursor {
                after: None,
                skip: 0,
            },
            Some(token) => match PageCursor::parse(token) {
                Some(c) => c,
                None => return Ok(PageRead::Gone),
            },
        };
        let client = self.client(target)?;
        // A read is a use: the result's life counts from it.
        self.keep(target);
        let owned = OwnedIds::of(target);
        let mut last = start.after;
        let mut skip = start.skip;
        let mut filling = Filling::default();
        let mut read_bytes = 0usize;
        let mut attaches = 0;
        // Only the time spent waiting for the engine counts, not converting what it sent.
        let mut waited = Duration::ZERO;
        // The result's schema comes once, in its first response: read here only by a page that starts there.
        let mut read_types: Option<ResultTypes> = None;
        let page = |filling: Filling, next: Option<PageCursor>, types: Option<ResultTypes>| {
            Ok(PageRead::Page(Page {
                columns: filling.columns.unwrap_or_default(),
                rows: filling.rows,
                next_cursor: next.map(|c| c.token()),
                oversized_row: filling.oversized_row,
                types,
            }))
        };
        'attach: loop {
            attaches += 1;
            let attach = client.reattach(owned.ids(), last.as_deref());
            let attached = if attaches == 1 {
                // The first attach is the read itself: the caller's bound ends it, and that is no answer.
                attach.await
            } else {
                // A later one takes from the page's wait, so a slow engine cannot hold back the rows it has sent.
                let patience = filling.patience(limits, self.0.page_wait.saturating_sub(waited));
                let asked = Instant::now();
                let attached = tokio::time::timeout(patience, attach).await;
                waited += asked.elapsed();
                let Ok(attached) = attached else {
                    let next = PageCursor {
                        after: last.clone(),
                        skip,
                    };
                    return page(filling, Some(next), read_types);
                };
                attached
            };
            let mut stream = match attached {
                Ok(stream) => stream,
                Err(CallError::Engine(e)) => match stream_error(&e, attaches)? {
                    Some(answer) => return Ok(answer),
                    None => continue 'attach,
                },
                Err(e) => return Err(no_answer(e)),
            };
            loop {
                // A full page waits for nothing more: it takes only a response the stream already has (the end of
                // the result, so a last page names no next one).
                let patience = filling.patience(limits, self.0.page_wait.saturating_sub(waited));
                let asked = Instant::now();
                let message = tokio::time::timeout(patience, stream.message()).await;
                waited += asked.elapsed();
                let Ok(message) = message else {
                    // Nothing more yet: the rows so far, the next page from here.
                    let next = PageCursor {
                        after: last.clone(),
                        skip,
                    };
                    return page(filling, Some(next), read_types);
                };
                let response = match message {
                    Ok(Some(r)) => r,
                    Ok(None) if attaches < PAGE_ATTACHES => continue 'attach,
                    Ok(None) => {
                        return Err(NoAnswer(
                            "the engine ended the result's stream before its end".into(),
                        ));
                    }
                    Err(status) => match CallError::from(status) {
                        CallError::Engine(e) => match stream_error(&e, attaches)? {
                            Some(answer) => return Ok(answer),
                            None => continue 'attach,
                        },
                        e => return Err(no_answer(e)),
                    },
                };
                if response.result_complete.is_some() {
                    return page(filling, None, read_types);
                }
                if !filling.rows.is_empty() && read_bytes >= PAGE_RESPONSE_BUDGET {
                    let next = PageCursor {
                        after: last.clone(),
                        skip: 0,
                    };
                    return page(filling, Some(next), read_types);
                }
                read_bytes = read_bytes.saturating_add(response.size());
                if let Some(schema) = &response.schema {
                    read_types = Some(ResultTypes::of(schema));
                }
                let Some(batch) = response.arrow_batch else {
                    last = Some(response.response_id);
                    continue;
                };
                if filling.full(limits) && batch.row_count > 0 {
                    // A full page reads only to see whether the result ends here: a batch with rows is the next
                    // page's, not decoded for this one (a batch that says it has none is decoded, as any other).
                    let next = PageCursor {
                        after: last.clone(),
                        skip,
                    };
                    return page(filling, Some(next), read_types);
                }
                // Decoding and converting rows is CPU work: off the async workers.
                let types = read_types.clone().or_else(|| known.cloned());
                let mut taking = std::mem::take(&mut filling);
                let (taken, stop) = tokio::task::spawn_blocking(move || {
                    let stop = taking.take(&batch.data, types.as_ref(), skip, limits);
                    (taking, stop)
                })
                .await
                .map_err(|e| {
                    NoAnswer(
                        Cause::new("a page's conversion did not finish: ")
                            .length_of(&e.to_string()),
                    )
                })?;
                filling = taken;
                match stop {
                    Err(e) => return row_failed(e),
                    Ok(Some(Stop::TooLarge(bytes))) => return Ok(PageRead::RowTooLarge { bytes }),
                    Ok(Some(Stop::Full(k))) => {
                        let next = PageCursor {
                            after: last.clone(),
                            skip: k,
                        };
                        return page(filling, Some(next), read_types);
                    }
                    Ok(None) => {}
                }
                last = Some(response.response_id);
                skip = 0;
            }
        }
    }

    async fn cancel_inner(&self, target: &Target) -> Result<CancelAnswer, NoAnswer> {
        let client = self.client(target)?;
        let owned = OwnedIds::of(target);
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

/// What an engine error met while reading a page answers; `Ok(None)`: attach again (the stream was taken over,
/// and attaches are left), no answer once they are not. A result the engine no longer holds is gone; any other
/// error of the engine's is the operation's own (it failed or was cancelled while its pages were read):
/// [`PageRead::Ended`], so the route asks the operation's end, never "no answer".
fn stream_error(e: &EngineError, attaches: u32) -> Result<Option<PageRead>, NoAnswer> {
    if let Some(gone) = result_gone(e) {
        return Ok(Some(gone));
    }
    if e.is("INVALID_CURSOR.DISCONNECTED") {
        return if attaches < PAGE_ATTACHES {
            Ok(None)
        } else {
            Err(NoAnswer(
                "the result's stream was taken over at every attach".into(),
            ))
        };
    }
    Ok(Some(PageRead::Ended(
        e.class
            .clone()
            .unwrap_or_else(|| format!("gRPC {:?}", e.code)),
    )))
}

/// A page as it fills: its columns (the first batch's), rows, their bytes, and whether its one row is over the
/// page's bytes.
#[derive(Debug, Default)]
struct Filling {
    columns: Option<Vec<super::engine::Column>>,
    rows: Vec<Vec<serde_json::Value>>,
    bytes: u64,
    oversized_row: bool,
}

/// Where [`Filling::take`] stopped inside a batch.
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    /// The page is full before row `k` of the batch: the next page starts there.
    Full(usize),
    /// The page's first row is over the row limit.
    TooLarge(u64),
}

impl Filling {
    /// No row fits any more, not even the smallest of these columns.
    fn full(&self, limits: PageLimits) -> bool {
        !self.fits(self.smallest_row(), limits)
    }

    /// Whether a row of `size` bytes fits: under the row cap, and within the bytes unless it is the first.
    fn fits(&self, size: u64, limits: PageLimits) -> bool {
        self.rows.len() < usize::try_from(limits.rows).unwrap_or(usize::MAX)
            && (self.rows.is_empty() || self.bytes.saturating_add(size) <= limits.bytes)
    }

    /// The fewest bytes a row of these columns takes as JSON: the brackets, a byte a value, the commas between.
    fn smallest_row(&self) -> u64 {
        let columns = self.columns.as_ref().map_or(0, Vec::len);
        let columns = u64::try_from(columns).unwrap_or(u64::MAX);
        columns
            .saturating_mul(2)
            .saturating_sub(1)
            .saturating_add(2)
    }

    /// How long the page still waits for the engine, `left` of its wait: a full one waits for nothing.
    fn patience(&self, limits: PageLimits, left: Duration) -> Duration {
        if self.full(limits) {
            Duration::ZERO
        } else {
            left
        }
    }

    /// Converts the batch's rows from `skip` on until the page is full; rows before the skip and after the page
    /// cost nothing, however many the batch has. `Some` where it stopped inside the batch.
    fn take(
        &mut self,
        data: &[u8],
        types: Option<&ResultTypes>,
        skip: usize,
        limits: PageLimits,
    ) -> Result<Option<Stop>, RowError> {
        let mut decoded = rows::decode(data, types)?;
        let end = decoded.len();
        self.columns
            .get_or_insert(std::mem::take(&mut decoded.columns));
        for k in skip..end {
            // Before the conversion: a row the page cannot take is the next page's, and so is its error.
            if self.full(limits) {
                return Ok(Some(Stop::Full(k)));
            }
            let Some(converted) = decoded.row(k) else {
                break;
            };
            let (row, size) = converted?;
            if size > limits.row_bytes {
                return Ok(Some(if self.rows.is_empty() {
                    Stop::TooLarge(size)
                } else {
                    Stop::Full(k)
                }));
            }
            if !self.fits(size, limits) {
                return Ok(Some(Stop::Full(k)));
            }
            self.oversized_row = size > limits.bytes;
            self.bytes = self.bytes.saturating_add(size);
            self.rows.push(row);
        }
        Ok(None)
    }
}

/// A row the page cannot show is a definite answer naming its type; a batch that does not read is no answer.
fn row_failed(e: RowError) -> Result<PageRead, NoAnswer> {
    match e {
        RowError::NotShown(what) => Ok(PageRead::NotShown(what)),
        RowError::Broken(cause) => Err(NoAnswer(cause)),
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
        // Its own task: a caller that stops waiting must not drop the call (see the module's "submit").
        let task = tokio::spawn({
            let (engine, submission) = (self.clone(), submission.clone());
            async move { engine.submit_inner(&submission).await }
        });
        Box::pin(async move {
            task.await.unwrap_or_else(|e| {
                Err(NoAnswer(
                    Cause::new("submit task: ").length_of(&e.to_string()),
                ))
            })
        })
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
            // Not answered: the engine frees the idle session itself.
            let _ = client.release_session(OwnedIds::of(target).ids()).await;
        })
    }

    fn cancel<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<CancelAnswer, NoAnswer>> {
        Box::pin(self.cancel_inner(target))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Duration;

    use krishiv_platform_engine_client::fake::{self, Fake, Op};
    use krishiv_platform_engine_client::proto::{
        OPERATION_STATE_CANCELLED, OPERATION_STATE_SUCCEEDED,
    };
    use krishiv_platform_engine_client::{CallError, EngineClient, TlsMaterial};
    use uuid::Uuid;

    use super::{
        CLIENT_IDLE, ConnectEngine, Filling, Instant, Kept, Mutex, NoAnswer, PageCursor,
        PageLimits, PageRead, Position, Progress, ResultTypes, RowError, StatementEngine, Stop,
        Submission, Target, cached, lock, position,
    };

    const KEEP: Duration = Duration::from_millis(50);
    const LIFE: Duration = Duration::from_secs(2);
    const WAIT: Duration = Duration::from_millis(300);

    async fn running() -> Result<(Fake, ConnectEngine, Target), Box<dyn std::error::Error>> {
        running_waiting(WAIT).await
    }

    /// [`running`] with the engine's page wait `wait`.
    async fn running_waiting(
        wait: Duration,
    ) -> Result<(Fake, ConnectEngine, Target), Box<dyn std::error::Error>> {
        let (fake, address) = fake::serve().await?;
        let target = Target {
            member_id: Uuid::now_v7(),
            address: address.to_string(),
            principal: Uuid::now_v7(),
            session_id: Uuid::now_v7(),
            operation_id: Uuid::now_v7(),
            mode: krishiv_platform_engine_client::SessionMode::Read,
            engine_handle: None,
        };
        let engine = ConnectEngine::with(None, KEEP, LIFE, wait);
        let submission = Submission {
            target: target.clone(),
            text: "RUNNING".to_owned(),
            catalog: None,
            schema: None,
        };
        engine.submit(&submission).await?;
        Ok((fake, engine, target))
    }

    fn set(fake: &Fake, target: &Target, state: i32) {
        if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
            op.state = state;
        }
    }

    #[tokio::test]
    async fn a_result_lives_from_its_end_however_long_ago_its_last_use()
    -> Result<(), Box<dyn std::error::Error>> {
        let (fake, engine, target) = running().await?;
        tokio::time::sleep(LIFE * 2).await;
        set(&fake, &target, OPERATION_STATE_SUCCEEDED);
        tokio::time::sleep(KEEP * 3).await;
        assert!(lock(&engine.0.kept).contains_key(&target.operation_id));
        assert_eq!(
            engine.progress(&target, Duration::ZERO).await?,
            Progress::Succeeded { row_count: None }
        );
        // Then the keep ends by itself, and leaves the session to the row's removal.
        for _ in 0..100 {
            if lock(&engine.0.kept).is_empty() {
                break;
            }
            tokio::time::sleep(KEEP).await;
        }
        assert!(lock(&engine.0.kept).is_empty());
        assert!(fake.lock().released_sessions.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn a_cancel_on_the_engines_side_is_answered_as_one()
    -> Result<(), Box<dyn std::error::Error>> {
        let (fake, engine, target) = running().await?;
        set(&fake, &target, OPERATION_STATE_CANCELLED);
        tokio::time::sleep(KEEP * 4).await;
        assert!(lock(&engine.0.kept).is_empty());
        assert_eq!(
            engine.progress(&target, Duration::ZERO).await?,
            Progress::Cancelled
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_keep_that_is_always_refused_ends() -> Result<(), Box<dyn std::error::Error>> {
        let (fake, engine, target) = running().await?;
        fake.lock().refuse_status = true;
        tokio::time::sleep(KEEP * 3).await;
        assert!(
            lock(&engine.0.kept).contains_key(&target.operation_id),
            "not yet"
        );
        tokio::time::sleep(LIFE * 2).await;
        assert!(lock(&engine.0.kept).is_empty());
        Ok(())
    }

    #[test]
    fn a_keep_ends_unless_used_since_and_never_another_tasks() {
        let engine = ConnectEngine::with(None, KEEP, LIFE, WAIT);
        let target = Target {
            member_id: Uuid::nil(),
            address: "127.0.0.1:1".to_owned(),
            principal: Uuid::nil(),
            session_id: Uuid::nil(),
            operation_id: Uuid::nil(),
            mode: krishiv_platform_engine_client::SessionMode::Read,
            engine_handle: None,
        };
        let read = Kept {
            task: Uuid::now_v7(),
            used: Instant::now(),
            ended: None,
        };
        let used = Kept {
            used: read.used + KEEP,
            ..read
        };
        let insert = |k| lock(&engine.0.kept).insert(target.operation_id, k);
        insert(used);
        assert!(!engine.end_keep(&target, read), "used since the read");
        assert!(engine.end_keep(&target, used));
        assert!(lock(&engine.0.kept).is_empty());
        let other = Kept {
            task: Uuid::now_v7(),
            ..used
        };
        insert(other);
        assert!(engine.end_keep(&target, read), "the old task ends");
        assert!(
            !lock(&engine.0.kept).is_empty(),
            "the new one's entry stays"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_keep_whose_client_cannot_be_built_ends() {
        let source: super::TlsSource = std::sync::Arc::new(|_| Ok(material("not PEM")));
        let engine = ConnectEngine::with(Some(source), KEEP, LIFE, WAIT);
        engine.keep(&Target {
            member_id: Uuid::nil(),
            address: "127.0.0.1:1".to_owned(),
            principal: Uuid::nil(),
            session_id: Uuid::nil(),
            operation_id: Uuid::nil(),
            mode: krishiv_platform_engine_client::SessionMode::Read,
            engine_handle: None,
        });
        tokio::time::sleep(LIFE / 2).await;
        assert!(!lock(&engine.0.kept).is_empty());
        tokio::time::sleep(LIFE).await;
        assert!(lock(&engine.0.kept).is_empty());
    }

    #[tokio::test]
    async fn the_source_is_asked_for_the_targets_member_and_its_refusal_is_the_answer() {
        let asked = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&asked);
        let source: super::TlsSource = std::sync::Arc::new(move |member| {
            lock(&seen).push(member);
            Err(NoAnswer("no program certificate".into()))
        });
        let engine = ConnectEngine::with(Some(source), KEEP, LIFE, WAIT);
        let member = Uuid::new_v4();
        let target = Target {
            member_id: member,
            address: "127.0.0.1:1".to_owned(),
            principal: Uuid::nil(),
            session_id: Uuid::nil(),
            operation_id: Uuid::nil(),
            mode: krishiv_platform_engine_client::SessionMode::Read,
            engine_handle: None,
        };
        let answer = engine.cancel(&target).await;
        assert_eq!(
            answer,
            Err(NoAnswer("no program certificate".into())),
            "no call is made without the material"
        );
        assert_eq!(*lock(&asked), vec![member]);
        assert!(lock(&engine.0.clients).is_empty(), "no client was built");
    }

    fn material(cert: &str) -> TlsMaterial {
        TlsMaterial {
            ca_pem: String::new(),
            cert_pem: cert.to_owned(),
            key_pem: String::new().into(),
            domain: "member".to_owned(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn renewed_material_replaces_a_client_and_an_idle_one_is_dropped() -> Result<(), CallError>
    {
        let built = std::cell::Cell::new(0);
        let mut clients = HashMap::new();
        let get = |clients: &mut HashMap<_, _>, address: &str, cert: &str| {
            cached(clients, address, Some(material(cert)), |tls| {
                assert!(tls.is_some_and(|t| t.cert_pem == cert));
                built.set(built.get() + 1);
                EngineClient::connect_lazy("127.0.0.1:1", None)
            })
            .map(|_| built.get())
        };
        assert_eq!(get(&mut clients, "a", "old")?, 1);
        assert_eq!(get(&mut clients, "a", "old")?, 1, "the cached one");
        assert_eq!(get(&mut clients, "a", "new")?, 2, "renewed");
        assert_eq!(get(&mut clients, "a", "new")?, 2);
        tokio::time::advance(CLIENT_IDLE / 2).await;
        assert_eq!(get(&mut clients, "b", "new")?, 3);
        assert_eq!(clients.len(), 2);
        tokio::time::advance(CLIENT_IDLE / 2).await;
        assert_eq!(get(&mut clients, "b", "new")?, 3);
        assert!(!clients.contains_key("a"), "idle");
        Ok(())
    }

    /// One engine batch: an IPC stream of `n` rows, `id` from `first`, `text` `"x"` repeated `width` times.
    fn batch(first: i64, n: i64, width: usize) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
        use arrow_schema::{DataType, Field, Schema};
        let schema = std::sync::Arc::new(Schema::new(vec![
            Field::new("id", DataType::Int64, false),
            Field::new("text", DataType::Utf8, true),
        ]));
        let ids: ArrayRef = std::sync::Arc::new(Int64Array::from_iter_values(first..first + n));
        let texts: ArrayRef = std::sync::Arc::new(StringArray::from_iter_values(
            (0..n).map(|_| "x".repeat(width)),
        ));
        let batch = RecordBatch::try_new(std::sync::Arc::clone(&schema), vec![ids, texts])?;
        let mut out = Vec::new();
        let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut out, &schema)?;
        writer.write(&batch)?;
        writer.finish()?;
        drop(writer);
        Ok(out)
    }

    /// A succeeded operation whose responses are these batches (`(first id, rows, text width)`), then the end.
    async fn result(
        batches: &[(i64, i64, usize)],
    ) -> Result<(Fake, ConnectEngine, Target), Box<dyn std::error::Error>> {
        use krishiv_platform_engine_client::proto::{
            ArrowBatch, ExecutePlanResponse, ResultComplete,
        };
        let (fake, engine, target) = running().await?;
        let mut responses = Vec::new();
        for (k, (first, n, width)) in batches.iter().enumerate() {
            responses.push(ExecutePlanResponse {
                response_id: format!("r{k}"),
                arrow_batch: Some(ArrowBatch {
                    row_count: *n,
                    data: batch(*first, *n, *width)?,
                    start_offset: None,
                }),
                ..ExecutePlanResponse::default()
            });
        }
        responses.push(ExecutePlanResponse {
            response_id: "end".to_owned(),
            result_complete: Some(ResultComplete {}),
            ..ExecutePlanResponse::default()
        });
        if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
            op.state = OPERATION_STATE_SUCCEEDED;
            op.responses = responses;
        }
        Ok((fake, engine, target))
    }

    const ROWS_2: PageLimits = PageLimits {
        rows: 2,
        bytes: 1 << 20,
        row_bytes: 2 << 20,
    };

    fn ids(read: &PageRead) -> (Vec<String>, Option<String>) {
        match read {
            PageRead::Page(p) => (
                p.rows
                    .iter()
                    .map(|r| r.first().map(ToString::to_string).unwrap_or_default())
                    .collect(),
                p.next_cursor.clone(),
            ),
            other => (vec![format!("{other:?}")], None),
        }
    }

    /// The rows from the cursor `next` to the end of the result. A full page sees the end only when its response is
    /// there already, so a test follows the cursors and never asserts that a full page names none.
    async fn rest(
        engine: &ConnectEngine,
        target: &Target,
        mut next: Option<String>,
        limits: PageLimits,
    ) -> Result<Vec<String>, NoAnswer> {
        let mut all = Vec::new();
        for _ in 0..10 {
            let Some(cursor) = next else {
                return Ok(all);
            };
            let (rows, after) = ids(&engine.page(target, Some(&cursor), None, limits).await?);
            all.extend(rows);
            next = after;
        }
        Err(NoAnswer("the cursors do not end".into()))
    }

    #[tokio::test]
    async fn pages_are_cut_on_row_boundaries_inside_batches_and_can_be_read_again()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_fake, engine, target) = result(&[(0, 3, 1), (3, 3, 1)]).await?;
        let first = engine.page(&target, None, None, ROWS_2).await?;
        let PageRead::Page(page) = &first else {
            return Err(format!("{first:?}").into());
        };
        assert_eq!(
            page.columns
                .iter()
                .map(|c| (c.name.as_str(), c.type_name.as_str(), c.nullable))
                .collect::<Vec<_>>(),
            [("id", "bigint", false), ("text", "string", true)]
        );
        assert_eq!(
            page.rows[0],
            [serde_json::json!("0"), serde_json::json!("x")]
        );
        assert!(!page.oversized_row);
        let (rows, next) = ids(&first);
        assert_eq!(
            (rows, next.as_deref()),
            (vec!["\"0\"".into(), "\"1\"".into()], Some("2."))
        );
        let second = engine.page(&target, next.as_deref(), None, ROWS_2).await?;
        let (rows, next2) = ids(&second);
        assert_eq!(
            (rows, next2.as_deref()),
            (vec!["\"2\"".into(), "\"3\"".into()], Some("1.r0"))
        );
        assert_eq!(
            engine.page(&target, next.as_deref(), None, ROWS_2).await?,
            second,
            "read again"
        );
        assert_eq!(
            rest(&engine, &target, next2, ROWS_2).await?,
            ["\"4\"", "\"5\""],
            "the cursors end with the result"
        );
        Ok(())
    }

    #[tokio::test]
    async fn pages_cut_at_batch_ends_pass_an_empty_batch_and_end()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_fake, engine, target) = result(&[(0, 2, 1), (2, 0, 1), (2, 2, 1)]).await?;
        let (rows, next) = ids(&engine.page(&target, None, None, ROWS_2).await?);
        assert_eq!(rows, ["\"0\"", "\"1\""]);
        assert_eq!(
            rest(&engine, &target, next, ROWS_2).await?,
            ["\"2\"", "\"3\""],
            "the empty batch adds no row"
        );
        Ok(())
    }

    #[test]
    fn a_full_page_converts_no_row_of_the_next_one() -> Result<(), Box<dyn std::error::Error>> {
        use arrow_array::{ArrayRef, RecordBatch, TimestampMicrosecondArray};
        let times: ArrayRef =
            std::sync::Arc::new(TimestampMicrosecondArray::from(vec![0, 1, i64::MAX]));
        let batch = RecordBatch::try_from_iter([("t", times)])?;
        let mut data = Vec::new();
        let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut data, &batch.schema())?;
        writer.write(&batch)?;
        writer.finish()?;
        drop(writer);
        let mut page = Filling::default();
        assert_eq!(page.take(&data, None, 0, ROWS_2), Ok(Some(Stop::Full(2))));
        assert_eq!(page.rows.len(), 2, "the rows before the one it cannot show");
        let next = Filling::default().take(&data, None, 2, ROWS_2);
        assert!(matches!(next, Err(RowError::NotShown(_))), "{next:?}");
        Ok(())
    }

    #[test]
    fn a_page_is_full_once_its_smallest_row_does_not_fit() {
        let column = |name: &str| super::super::engine::Column {
            name: name.to_owned(),
            type_name: "int".to_owned(),
            nullable: true,
        };
        // The smallest row of two columns is `[1,2]`.
        let page = |bytes| Filling {
            columns: Some(vec![column("a"), column("b")]),
            rows: vec![vec![]],
            bytes,
            oversized_row: false,
        };
        let limits = PageLimits {
            rows: 10,
            bytes: 100,
            row_bytes: 100,
        };
        assert!(!page(95).full(limits));
        assert!(page(96).full(limits));
        assert!(!Filling::default().full(PageLimits { bytes: 0, ..limits }));
    }

    #[tokio::test]
    async fn an_attach_the_engine_stalls_does_not_hold_back_the_rows_read()
    -> Result<(), Box<dyn std::error::Error>> {
        let (fake, engine, target) = result(&[(0, 1, 1), (1, 1, 1)]).await?;
        {
            // The first stream ends after `r0`; the attach after it is never answered.
            let mut st = fake.lock();
            st.stalled_after = Some("r0".to_owned());
            if let Some(op) = st.ops.get_mut(&target.operation_id.to_string()) {
                op.responses.truncate(1);
            }
        }
        let limits = PageLimits { rows: 10, ..ROWS_2 };
        let read = engine.page(&target, None, None, limits);
        let (rows, next) = ids(&tokio::time::timeout(Duration::from_secs(30), read).await??);
        assert_eq!(
            (rows, next.as_deref()),
            (vec!["\"0\"".to_owned()], Some("0.r0"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_row_over_the_page_bytes_is_a_page_alone_and_one_over_the_row_limit_is_refused()
    -> Result<(), Box<dyn std::error::Error>> {
        let limits = PageLimits {
            rows: 100,
            bytes: 100,
            row_bytes: 1000,
        };
        let (_fake, engine, target) =
            result(&[(0, 1, 10), (1, 1, 500), (2, 1, 10), (3, 1, 2000)]).await?;
        let (rows, next) = ids(&engine.page(&target, None, None, limits).await?);
        assert_eq!((rows.len(), next.as_deref()), (1, Some("0.r0")));
        let big = engine.page(&target, next.as_deref(), None, limits).await?;
        let PageRead::Page(page) = &big else {
            return Err(format!("{big:?}").into());
        };
        assert!(page.oversized_row);
        assert_eq!(
            (page.rows.len(), page.next_cursor.as_deref()),
            (1, Some("0.r1"))
        );
        let (rows, next) = ids(&engine.page(&target, Some("0.r1"), None, limits).await?);
        assert_eq!(
            (rows.len(), next.as_deref()),
            (1, Some("0.r2")),
            "stops before the huge row"
        );
        assert!(matches!(
            engine.page(&target, next.as_deref(), None, limits).await?,
            PageRead::RowTooLarge { bytes } if bytes > 2000
        ));
        Ok(())
    }

    #[tokio::test]
    async fn a_result_the_engine_no_longer_holds_is_gone() -> Result<(), Box<dyn std::error::Error>>
    {
        let (fake, engine, target) = result(&[(0, 3, 1)]).await?;
        assert_eq!(
            engine
                .page(&target, Some("0.nowhere"), None, ROWS_2)
                .await?,
            PageRead::Gone
        );
        assert_eq!(
            engine.page(&target, Some("not ours"), None, ROWS_2).await?,
            PageRead::Gone
        );
        if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
            op.released = true;
        }
        assert_eq!(
            engine.page(&target, None, None, ROWS_2).await?,
            PageRead::Gone
        );
        Ok(())
    }

    #[tokio::test]
    async fn pages_read_forward_within_the_response_budget_and_an_earlier_one_dropped_is_position_gone()
    -> Result<(), Box<dyn std::error::Error>> {
        // Twenty responses of one 1 MiB row each, under the engine's 10 MiB retry buffer.
        let batches: Vec<_> = (0..20).map(|k| (k, 1, 1 << 20)).collect();
        let (fake, engine, target) = result(&batches).await?;
        if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
            op.retry_buffer = Some(10 << 20);
        }
        let limits = PageLimits {
            rows: 10_000,
            bytes: 64 << 20,
            row_bytes: 2 << 20,
        };
        let (rows, next) = ids(&engine.page(&target, None, None, limits).await?);
        assert_eq!(
            (rows.len(), next.as_deref()),
            (4, Some("0.r3")),
            "a page stops at the budget, not at its rows or bytes"
        );
        let second = engine.page(&target, next.as_deref(), None, limits).await?;
        let (rows, next2) = ids(&second);
        assert_eq!(
            (rows, next2.as_deref()),
            (
                vec![
                    "\"4\"".into(),
                    "\"5\"".into(),
                    "\"6\"".into(),
                    "\"7\"".into()
                ],
                Some("0.r7")
            )
        );
        let third = engine.page(&target, next2.as_deref(), None, limits).await?;
        assert_eq!(ids(&third).0.len(), 4);
        assert_eq!(
            engine.page(&target, next2.as_deref(), None, limits).await?,
            third,
            "the last page is read again"
        );
        assert_eq!(
            engine.page(&target, None, None, limits).await?,
            PageRead::PositionGone,
            "the first page's responses were dropped"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_running_statements_page_answers_the_rows_it_has_after_the_wait()
    -> Result<(), Box<dyn std::error::Error>> {
        use krishiv_platform_engine_client::proto::{
            ArrowBatch, ExecutePlanResponse, ResultComplete,
        };
        let response = |id: &str, first: i64, n: i64| -> Result<_, Box<dyn std::error::Error>> {
            Ok(ExecutePlanResponse {
                response_id: id.to_owned(),
                arrow_batch: Some(ArrowBatch {
                    row_count: n,
                    data: batch(first, n, 1)?,
                    start_offset: None,
                }),
                ..ExecutePlanResponse::default()
            })
        };
        let (fake, engine, target) = running().await?;
        let op_id = target.operation_id.to_string();
        let edit = |f: &mut dyn FnMut(&mut Op)| {
            if let Some(op) = fake.lock().ops.get_mut(&op_id) {
                f(op);
            }
        };
        edit(&mut |op| {
            op.open = true;
            op.responses.clear();
        });
        let limits = PageLimits {
            rows: 10_000,
            bytes: 64 << 20,
            row_bytes: 2 << 20,
        };
        let started = Instant::now();
        let (rows, next) = ids(&engine.page(&target, None, None, limits).await?);
        assert_eq!(
            (rows.len(), next.as_deref()),
            (0, Some("0.")),
            "nothing yet"
        );
        assert!(started.elapsed() >= WAIT, "it waited for a response");

        let first = response("r0", 0, 2)?;
        edit(&mut |op| op.responses.push(first.clone()));
        let (rows, next) = ids(&engine.page(&target, next.as_deref(), None, limits).await?);
        assert_eq!(
            (rows.len(), next.as_deref()),
            (2, Some("0.r0")),
            "the rows so far, the next page after them"
        );

        let second = response("r1", 2, 1)?;
        edit(&mut |op| {
            op.responses.push(second.clone());
            op.responses.push(ExecutePlanResponse {
                response_id: "end".to_owned(),
                result_complete: Some(ResultComplete {}),
                ..ExecutePlanResponse::default()
            });
            op.state = OPERATION_STATE_SUCCEEDED;
        });
        let (rows, next) = ids(&engine.page(&target, next.as_deref(), None, limits).await?);
        assert_eq!((rows, next), (vec!["\"2\"".to_owned()], None), "the end");
        Ok(())
    }

    #[tokio::test]
    async fn a_finished_results_page_does_not_wait() -> Result<(), Box<dyn std::error::Error>> {
        use krishiv_platform_engine_client::proto::{ExecutePlanResponse, ResultComplete};
        // A long wait, so a slow runner cannot pass the bound: only a page that waits for nothing does.
        let (fake, engine, target) =
            open_after_one_batch_waiting(1, Duration::from_secs(120)).await?;
        if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
            op.responses.push(ExecutePlanResponse {
                response_id: "end".to_owned(),
                result_complete: Some(ResultComplete {}),
                ..ExecutePlanResponse::default()
            });
        }
        let limits = PageLimits { rows: 10, ..ROWS_2 };
        let read = engine.page(&target, None, None, limits);
        let (rows, next) = ids(&tokio::time::timeout(Duration::from_secs(60), read).await??);
        assert_eq!((rows, next), (vec!["\"0\"".to_owned()], None));
        Ok(())
    }

    /// An open stream whose operation answered `r0` (`n` rows) and runs on.
    async fn open_after_one_batch(
        n: i64,
    ) -> Result<(Fake, ConnectEngine, Target), Box<dyn std::error::Error>> {
        open_after_one_batch_waiting(n, WAIT).await
    }

    /// [`open_after_one_batch`] with the engine's page wait `wait`.
    async fn open_after_one_batch_waiting(
        n: i64,
        wait: Duration,
    ) -> Result<(Fake, ConnectEngine, Target), Box<dyn std::error::Error>> {
        use krishiv_platform_engine_client::proto::{ArrowBatch, ExecutePlanResponse};
        let (fake, engine, target) = running_waiting(wait).await?;
        let r0 = ExecutePlanResponse {
            response_id: "r0".to_owned(),
            arrow_batch: Some(ArrowBatch {
                row_count: n,
                data: batch(0, n, 1)?,
                start_offset: None,
            }),
            ..ExecutePlanResponse::default()
        };
        if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
            op.open = true;
            op.responses = vec![r0];
        }
        Ok((fake, engine, target))
    }

    #[tokio::test]
    async fn a_page_full_at_a_batch_end_answers_without_waiting_for_the_next()
    -> Result<(), Box<dyn std::error::Error>> {
        // A long wait, so a slow runner cannot pass the bound: only a page that waits for nothing does.
        let (fake, engine, target) =
            open_after_one_batch_waiting(2, Duration::from_secs(30)).await?;
        let started = Instant::now();
        let (rows, next) = ids(&engine.page(&target, None, None, ROWS_2).await?);
        assert_eq!((rows.len(), next.as_deref()), (2, Some("0.r0")));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "a full page waited {:?}",
            started.elapsed()
        );

        // A batch that is ready when the page is full is the next page's: answered at once, read by the next.
        drop((fake, engine));
        let (fake, engine, target) =
            open_after_one_batch_waiting(2, Duration::from_secs(30)).await?;
        if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
            let mut r1 = op.responses[0].clone();
            r1.response_id = "r1".to_owned();
            if let Some(b) = r1.arrow_batch.as_mut() {
                b.data = batch(2, 2, 1)?;
            }
            op.responses.push(r1);
        }
        let started = Instant::now();
        let (rows, next) = ids(&engine.page(&target, None, None, ROWS_2).await?);
        assert_eq!((rows.len(), next.as_deref()), (2, Some("0.r0")));
        let (rows, _) = ids(&engine.page(&target, next.as_deref(), None, ROWS_2).await?);
        assert_eq!(rows.len(), 2, "the next page reads the ready batch");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "a full page waited {:?}",
            started.elapsed()
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_operation_that_fails_while_its_pages_are_read_is_ended_not_no_answer()
    -> Result<(), Box<dyn std::error::Error>> {
        let (fake, engine, target) = open_after_one_batch(2).await?;
        let (rows, next) = ids(&engine.page(&target, None, None, ROWS_2).await?);
        assert_eq!((rows.len(), next.as_deref()), (2, Some("0.r0")));
        if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
            op.error = Some(("DIVIDE_BY_ZERO".to_owned(), "22012".to_owned()));
            op.open = false;
        }
        assert_eq!(
            engine.page(&target, next.as_deref(), None, ROWS_2).await?,
            PageRead::Ended("DIVIDE_BY_ZERO".to_owned())
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_batch_that_is_not_arrow_is_no_answer() -> Result<(), Box<dyn std::error::Error>> {
        let (fake, engine, target) = result(&[(0, 1, 1)]).await?;
        if let Some(b) = fake
            .lock()
            .ops
            .get_mut(&target.operation_id.to_string())
            .and_then(|op| op.responses.first_mut())
            .and_then(|r| r.arrow_batch.as_mut())
        {
            b.data = vec![1, 2, 3];
        }
        let answer = engine.page(&target, None, None, ROWS_2).await;
        assert!(
            matches!(&answer, Err(NoAnswer(m)) if m.as_str().contains("not an Arrow IPC stream")),
            "{answer:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn the_first_page_reads_the_results_types_and_later_pages_use_the_kept_ones()
    -> Result<(), Box<dyn std::error::Error>> {
        use krishiv_platform_engine_client::proto::{
            DataType, ExecutePlanResponse, StringType, StructField, StructType,
        };
        let (fake, engine, target) = result(&[(0, 2, 1), (2, 2, 1)]).await?;
        let field = |name: &str, collation: &str| StructField {
            name: name.to_owned(),
            data_type: Some(Box::new(DataType {
                string: Some(StringType {
                    collation: collation.to_owned(),
                }),
                ..DataType::default()
            })),
        };
        let schema = DataType {
            r#struct: Some(StructType {
                fields: vec![field("id", ""), field("text", "UTF8_LCASE")],
            }),
            ..DataType::default()
        };
        let expected = ResultTypes::of(&schema);
        if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
            op.responses.insert(
                0,
                ExecutePlanResponse {
                    response_id: "schema".to_owned(),
                    schema: Some(schema),
                    ..ExecutePlanResponse::default()
                },
            );
        }
        let type_of = |read: &PageRead| match read {
            PageRead::Page(p) => (
                p.columns.get(1).map(|c| c.type_name.clone()),
                p.types.clone(),
            ),
            _ => (None, None),
        };
        let first = engine.page(&target, None, None, ROWS_2).await?;
        assert_eq!(
            type_of(&first),
            (
                Some("string collate UTF8_LCASE".to_owned()),
                Some(expected.clone())
            )
        );
        let (_, next) = ids(&first);
        // A later page starts past the schema: without the kept types its columns read as their Arrow types.
        let bare = engine.page(&target, next.as_deref(), None, ROWS_2).await?;
        assert_eq!(type_of(&bare), (Some("string".to_owned()), None));
        let kept = engine
            .page(&target, next.as_deref(), Some(&expected), ROWS_2)
            .await?;
        assert_eq!(
            type_of(&kept),
            (Some("string collate UTF8_LCASE".to_owned()), None)
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_type_the_page_does_not_show_is_named_not_no_answer()
    -> Result<(), Box<dyn std::error::Error>> {
        use arrow_array::types::IntervalDayTime;
        use arrow_array::{ArrayRef, IntervalDayTimeArray, RecordBatch};
        let (fake, engine, target) = result(&[(0, 1, 1)]).await?;
        let a: ArrayRef =
            std::sync::Arc::new(IntervalDayTimeArray::from(vec![IntervalDayTime::new(1, 2)]));
        let batch = RecordBatch::try_from_iter([("i", a)])?;
        let mut data = Vec::new();
        let mut writer = arrow_ipc::writer::StreamWriter::try_new(&mut data, &batch.schema())?;
        writer.write(&batch)?;
        writer.finish()?;
        drop(writer);
        if let Some(b) = fake
            .lock()
            .ops
            .get_mut(&target.operation_id.to_string())
            .and_then(|op| op.responses.first_mut())
            .and_then(|r| r.arrow_batch.as_mut())
        {
            b.data = data;
        }
        let answer = engine.page(&target, None, None, ROWS_2).await?;
        assert!(
            matches!(&answer, PageRead::NotShown(m) if m.as_str().contains("Interval(DayTime)")),
            "{answer:?}"
        );
        Ok(())
    }

    /// The response ids the reattaches resumed after (a keep's attach, from the start, is not one).
    fn resumes(fake: &Fake) -> Vec<String> {
        fake.lock().reattaches.iter().flatten().cloned().collect()
    }

    /// Sets the error each attach of the operation ends with, after its first response.
    fn fail_attaches(fake: &Fake, target: &Target, class: &str) {
        if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
            op.error = Some((class.to_owned(), "HY000".to_owned()));
        }
    }

    #[tokio::test]
    async fn a_disconnected_stream_is_attached_again_from_its_last_response()
    -> Result<(), Box<dyn std::error::Error>> {
        let (fake, engine, target) = result(&[(0, 1, 1), (1, 1, 1)]).await?;
        fail_attaches(&fake, &target, "INVALID_CURSOR.DISCONNECTED");
        let limits = PageLimits { rows: 10, ..ROWS_2 };
        assert_eq!(
            ids(&engine.page(&target, None, None, limits).await?),
            (vec!["\"0\"".into(), "\"1\"".into()], None)
        );
        assert_eq!(
            resumes(&fake),
            ["r0", "r1"],
            "each attach resumes after the last batch read"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_stream_that_keeps_breaking_or_ending_early_is_no_answer_a_lost_one_gone_an_error_ended()
    -> Result<(), Box<dyn std::error::Error>> {
        let limits = PageLimits { rows: 10, ..ROWS_2 };
        let five = [(0, 1, 1), (1, 1, 1), (2, 1, 1), (3, 1, 1), (4, 1, 1)];
        let (fake, engine, target) = result(&five).await?;
        fail_attaches(&fake, &target, "INVALID_CURSOR.DISCONNECTED");
        let answer = engine.page(&target, None, None, limits).await;
        assert!(matches!(answer, Err(NoAnswer(_))), "{answer:?}");
        assert_eq!(
            resumes(&fake),
            ["r0", "r1", "r2"],
            "four attaches, then no answer"
        );

        let (fake, engine, target) = result(&[(0, 1, 1), (1, 1, 1)]).await?;
        // The operation's own error is an answer: the route asks its end.
        fail_attaches(&fake, &target, "DIVIDE_BY_ZERO");
        assert_eq!(
            engine.page(&target, None, None, limits).await?,
            PageRead::Ended("DIVIDE_BY_ZERO".to_owned())
        );

        let (fake, engine, target) = result(&[(0, 1, 1), (1, 1, 1)]).await?;
        fail_attaches(&fake, &target, "INVALID_HANDLE.OPERATION_NOT_FOUND");
        assert_eq!(
            engine.page(&target, None, None, limits).await?,
            PageRead::Gone
        );

        let (fake, engine, target) = result(&[(0, 1, 1)]).await?;
        if let Some(op) = fake.lock().ops.get_mut(&target.operation_id.to_string()) {
            op.responses.pop();
        }
        let answer = engine.page(&target, None, None, limits).await;
        assert!(
            matches!(&answer, Err(NoAnswer(m)) if m.as_str().contains("before its end")),
            "{answer:?}"
        );
        assert_eq!(
            resumes(&fake),
            ["r0", "r0", "r0"],
            "four attaches, then no answer"
        );
        Ok(())
    }

    #[test]
    fn a_cursor_reads_back_and_a_foreign_one_is_refused() {
        let c = PageCursor {
            after: Some("r.7".to_owned()),
            skip: 12,
        };
        assert_eq!(PageCursor::parse(&c.token()), Some(c));
        assert_eq!(
            PageCursor::parse("0."),
            Some(PageCursor {
                after: None,
                skip: 0
            })
        );
        for bad in ["", ".r1", "x.r1", "r1", "-1.r1"] {
            assert_eq!(PageCursor::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_position_quotes_names_and_never_reads_one_as_the_other() {
        let sql = |s: &str| Some(Position::Sql(s.to_owned()));
        assert_eq!(
            position(Some("main"), Some("sales")),
            sql("USE `main`.`sales`")
        );
        assert_eq!(position(None, Some("a`b")), sql("USE SCHEMA `a``b`"));
        assert_eq!(
            position(Some("c"), None),
            Some(Position::Catalog("c".to_owned()))
        );
        assert_eq!(position(None, None), None);
    }
}
