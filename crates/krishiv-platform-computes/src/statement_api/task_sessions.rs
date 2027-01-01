// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`TaskSessions`] over Spark Connect: the engine session of a job's SQL task, on one member of the task's compute.
//!
//! - **One session, never another.** `open` answers the engine's own id of the session. Every later call names it, so it
//!   reaches that session or none: after a close or a restart the engine refuses the call and runs nothing.
//! - **The run-as identity is asked at each open.** One that was deactivated, or lost `RUN` on the compute, since the
//!   run was placed gets no session ([`RUN_AS_NOT_ALLOWED`]). The refusal is in the audit trail, also for an identity
//!   that no longer sees the compute at all; one that cannot be recorded is no answer.
//! - **A statement is sent once.** `run` sends it only when the caller does not say [`TaskStatement::follow`], and only
//!   after the member answered a call that carries no statement. From then on it only reattaches, however often the
//!   connection breaks.
//! - **A query takes a second call.** The engine runs a command at once and answers a query unrun. The query then runs
//!   under an operation id made from its query id ([`query_operation`]), so every copy finds the same one. It writes
//!   nothing: however it fails, the failure is definite.
//! - **Errors.** After a statement was sent, an error is [`EngineAnswer::Failed`] only when [`definite`](super::definite)
//!   lists it; every other one is [`EngineAnswer::OutcomeUnknown`].
//! - **Close** is confirmed by the stored id in the release's answer, by the member's refusal of that id, or by the end of
//!   the member itself. Silence confirms nothing.
//!
//! The session has the mode [`SessionMode::Write`]: it names every table, and the engine checks each with the grants of the
//! principal it acts as.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_api::Caller;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::task_session::{
    EngineAnswer, EngineSession, OpenAnswer, SessionFuture, TaskSession, TaskSessions,
    TaskStatement,
};
use krishiv_platform_engine_client::{
    CallError, EngineClient, EngineError, Ids, ParamValue, Parameters, SessionMode, is_query,
};
use krishiv_platform_store::{Store, StoreError};
use sha2::{Digest as _, Sha256};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

use super::connect::{ConnectEngine, session_unknown};
use super::definite::wrote_nothing;
use super::session_mode::{
    ENGINE_NOT_READ_ONLY, ENGINE_NOT_READ_ONLY_MESSAGE, NOT_BY_NAME, groups,
};
use super::task_output::Collector;
use super::{RunDecision, StatementAccess};
use crate::claims::ComputeKey;
use crate::member::{MemberState, StateReason};
use crate::statements::serving_member;

mod graph;

pub use graph::{GraphAnswer, GraphText};

/// The class of a query whose compute ended while it ran.
pub const TASK_COMPUTE_GONE: &str = "KRISHIV_JOB_COMPUTE_GONE";

/// The class of an open whose run-as identity may not run statements on the compute (any more).
pub const RUN_AS_NOT_ALLOWED: &str = "KRISHIV_JOB_RUN_AS_NOT_ALLOWED";

/// What [`RUN_AS_NOT_ALLOWED`] says. A compute the identity does not see is not told apart from one it may not run on.
const RUN_AS_NOT_ALLOWED_MESSAGE: &str =
    "The identity the job runs as is not active, or may not run statements on this compute.";

/// Before the engine's message when a query's result could not be read. The query itself may have succeeded.
const RESULT_UNREAD: &str = "The query was started, but its result could not be read.";

/// What [`NOT_BY_NAME`] says in a job.
const TASK_NOT_BY_NAME: &str = "A job's statement reads and writes tables by name. A file path, a LOCATION, client code, \
     SET and temporary views are refused.";

/// One call that runs no statement.
const CALL: Duration = Duration::from_secs(10);
/// The wait before a member that did not answer is asked again.
const AGAIN: Duration = Duration::from_secs(1);
/// The characters of the engine's message that are kept.
const MESSAGE_MAX: usize = 2000;

/// The engine sessions of SQL tasks, over the clients of a [`ConnectEngine`].
#[derive(Clone)]
pub struct ConnectSessions {
    store: Store,
    engine: ConnectEngine,
    access: Arc<dyn StatementAccess>,
}

impl std::fmt::Debug for ConnectSessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectSessions").finish_non_exhaustive()
    }
}

/// Where a member is.
enum Place {
    /// At this address.
    At(String),
    /// Its process has ended.
    Ended,
    /// Nobody can say.
    Unknown,
}

/// What the next call for an operation is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    /// Send the statement.
    Command,
    /// Run the query.
    Query,
    /// Attach to the operation.
    Follow,
}

/// How an operation ended here.
enum Ended {
    /// With its result; `query`: the statement is a query and was not run.
    Complete { query: bool },
    /// With an error of the engine's, after it was sent.
    Engine(EngineClient, EngineError),
    /// Refused before it was sent.
    NotSent(CallError),
    /// The engine stopped confirming the session's mode.
    NotConfirmed,
    /// The member's process ended.
    Gone,
}

/// The ids and the text of one operation.
struct Call<'a> {
    session: &'a TaskSession,
    engine: &'a EngineSession,
    session_id: String,
    run_as: String,
    sql: &'a str,
    parameters: Parameters,
    tags: Vec<String>,
}

impl Call<'_> {
    fn ids<'b>(&'b self, operation_id: &'b str) -> Ids<'b> {
        ids(
            &self.session_id,
            operation_id,
            &self.run_as,
            Some(&self.engine.server_id),
        )
    }
}

fn ids<'a>(
    session_id: &'a str,
    operation_id: &'a str,
    user_id: &'a str,
    observed: Option<&'a str>,
) -> Ids<'a> {
    Ids {
        session_id,
        operation_id,
        user_id,
        groups: groups(SessionMode::Write),
        mode: SessionMode::Write,
        // An attempt has no signed assertion: on a member that asks for one, its catalog calls are refused.
        assertion: None,
        observed,
        // A job runs without a request that waits for it.
        traceparent: None,
    }
}

/// The operation id a query runs under, made from its statement's.
fn query_operation(query_id: &str) -> String {
    let digest = Sha256::digest(format!("krishiv-task-query:{query_id}"));
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes)
        .into_uuid()
        .to_string()
}

/// The engine's message as it is stored: without the piece of the statement's text it quotes, and cut to a length.
fn text(message: &str) -> String {
    let message = message.split("\n== SQL").next().unwrap_or(message);
    message
        .trim_end()
        .chars()
        .map(|c| if c == '\0' { '\u{FFFD}' } else { c })
        .take(MESSAGE_MAX)
        .collect()
}

/// Whether `e` says that a query's run is out of reach, and nothing about how the query itself ended.
fn result_unread(e: &EngineError) -> bool {
    session_unknown(e)
        || [
            "INVALID_HANDLE.OPERATION_ABANDONED",
            "INVALID_HANDLE.OPERATION_ALREADY_EXISTS",
            "INVALID_CURSOR",
        ]
        .iter()
        .any(|class| e.is(class))
}

fn key(session: &TaskSession) -> ComputeKey {
    ComputeKey {
        org_id: session.org_id,
        workspace_id: session.workspace_id,
        compute_id: session.compute_id,
    }
}

/// The answer to a run-as identity without `RUN`.
fn not_allowed() -> OpenAnswer {
    OpenAnswer::Failed {
        class: RUN_AS_NOT_ALLOWED.to_owned(),
        message: RUN_AS_NOT_ALLOWED_MESSAGE.to_owned(),
    }
}

/// The refusal of an engine that does not confirm the session's mode, as class and message.
fn not_confirmed() -> (String, String) {
    (
        ENGINE_NOT_READ_ONLY.to_owned(),
        ENGINE_NOT_READ_ONLY_MESSAGE.to_owned(),
    )
}

impl ConnectSessions {
    /// Over the clients of `engine`; `access` decides whether a run-as identity may have a session.
    #[must_use]
    pub fn new(store: Store, engine: ConnectEngine, access: Arc<dyn StatementAccess>) -> Self {
        Self {
            store,
            engine,
            access,
        }
    }

    /// The newest member that takes sessions. `Ended`: the compute is gone or is not asked to run. A start that waits
    /// for its slot is asked, though `desired_state` stays `stopped` until it gets one ([`crate::start`]).
    async fn serving(&self, session: &TaskSession) -> Result<(Uuid, Place), StoreError> {
        let key = key(session);
        let mut tx = self.store.workspace(key.org_id, key.workspace_id).await?;
        let asked: Option<(bool, bool)> = sqlx::query_as(
            "SELECT desired_state = 'running', EXISTS ( \
                 SELECT 1 FROM compute_claims c \
                 WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.compute_id = $3 \
                   AND c.start_cause IS NOT NULL AND c.start_turn IS NOT NULL) \
             FROM computes \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL",
        )
        .bind(key.org_id)
        .bind(key.workspace_id)
        .bind(key.compute_id)
        .fetch_optional(&mut *tx)
        .await?;
        let member = serving_member(&mut tx, &key).await?;
        tx.commit().await?;
        Ok(match (asked, member) {
            (Some((true, _)), Some(member)) => (member.member_id, Place::At(member.address)),
            // A member seen while the start still waits is one of the last run, on its way out.
            (Some((true, _)), None) | (Some((false, true)), _) => (Uuid::nil(), Place::Unknown),
            _ => (Uuid::nil(), Place::Ended),
        })
    }

    /// Where the member that holds the session is. A store error is [`Place::Unknown`].
    async fn place(&self, session: &TaskSession, member_id: Uuid) -> Place {
        self.placed(session, member_id)
            .await
            .unwrap_or(Place::Unknown)
    }

    async fn placed(&self, session: &TaskSession, member_id: Uuid) -> Result<Place, StoreError> {
        let mut tx = self
            .store
            .workspace(session.org_id, session.workspace_id)
            .await?;
        let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT state, state_reason, address FROM compute_members \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND id = $4",
        )
        .bind(session.org_id)
        .bind(session.workspace_id)
        .bind(session.compute_id)
        .bind(member_id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some((state, reason, address)) = row else {
            return Ok(Place::Ended);
        };
        let ended = [MemberState::Stopped, MemberState::Failed]
            .iter()
            .any(|s| s.as_str() == state);
        // A member whose log writer was lost is given up while its engine may still run.
        let given_up = reason.as_deref() == Some(StateReason::LogWriterLost.as_str());
        Ok(match address {
            _ if ended && !given_up => Place::Ended,
            Some(address) => Place::At(address),
            None => Place::Unknown,
        })
    }

    /// The operation to its end: `next` first, then attached again after its last response as often as needed. The
    /// caller bounds it by dropping it.
    async fn to_end(
        &self,
        call: &Call<'_>,
        operation_id: &str,
        mut next: Next,
        mut kept: Option<&mut Collector>,
    ) -> Ended {
        let ids = call.ids(operation_id);
        let (mut last, mut query): (Option<String>, bool) = (None, false);
        loop {
            let place = self.place(call.session, call.engine.member_id).await;
            let client = match place {
                Place::At(address) => self.engine.client_of(call.engine.member_id, &address).ok(),
                Place::Ended => return Ended::Gone,
                Place::Unknown => None,
            };
            let Some(client) = client else {
                sleep(AGAIN).await;
                continue;
            };
            if next != Next::Follow {
                // Nothing is sent yet, so a member that does not answer here leaves no doubt.
                match timeout(CALL, client.status(ids)).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(CallError::NoAnswer(_))) | Err(_) => {
                        sleep(AGAIN).await;
                        continue;
                    }
                    Ok(Err(refused)) => return Ended::NotSent(refused),
                }
            }
            let sent = std::mem::replace(&mut next, Next::Follow);
            let stream = match sent {
                Next::Command => {
                    client
                        .execute_command(ids, call.sql, &call.parameters, &call.tags)
                        .await
                }
                Next::Query => {
                    client
                        .execute_query(ids, call.sql, &call.parameters, &call.tags)
                        .await
                }
                Next::Follow => client.reattach(ids, last.as_deref()).await,
            };
            let error = match stream {
                Err(e) => Some(e),
                Ok(mut stream) => loop {
                    match stream.message().await {
                        Ok(Some(response)) => {
                            query |= is_query(&response);
                            if let Some(kept) = kept.as_deref_mut() {
                                kept.take(response.schema.as_ref(), response.arrow_batch)
                                    .await;
                            }
                            if response.result_complete.is_some() {
                                return Ended::Complete { query };
                            }
                            last = Some(response.response_id);
                        }
                        // The engine cuts a long stream without an error.
                        Ok(None) => break None,
                        Err(status) => break Some(CallError::from(status)),
                    }
                },
            };
            match error {
                // Another copy attached.
                Some(CallError::Engine(e)) if !e.is("INVALID_CURSOR.DISCONNECTED") => {
                    return Ended::Engine(client, e);
                }
                Some(CallError::NotConfirmed(_)) => return Ended::NotConfirmed,
                Some(CallError::Engine(_) | CallError::NoAnswer(_) | CallError::OtherSession)
                | None => {}
            }
            sleep(AGAIN).await;
        }
    }

    /// The engine's error as class and message.
    async fn failure(client: &EngineClient, ids: Ids<'_>, e: EngineError) -> (String, String) {
        let bare = e.clone();
        match timeout(CALL, ConnectEngine::failure(client, ids, e)).await {
            // Its message speaks of the console, where each statement has a session of its own.
            Ok(f) if f.class == NOT_BY_NAME => (f.class, TASK_NOT_BY_NAME.to_owned()),
            Ok(f) => (f.class, text(&f.message)),
            Err(_) => (
                bare.class.unwrap_or_else(|| "INTERNAL_ERROR".to_owned()),
                text(&bare.message),
            ),
        }
    }

    /// A refusal that came before the statement was sent.
    fn not_sent(refused: CallError) -> EngineAnswer {
        let (class, message) = match refused {
            CallError::Engine(e) if session_unknown(&e) => return EngineAnswer::SessionNotOpen,
            CallError::Engine(e) => (
                e.class.unwrap_or_else(|| "INTERNAL_ERROR".to_owned()),
                text(&e.message),
            ),
            CallError::NotConfirmed(_) => not_confirmed(),
            CallError::NoAnswer(_) | CallError::OtherSession => return EngineAnswer::NoAnswer,
        };
        EngineAnswer::Failed { class, message }
    }

    async fn run_inner(&self, session: &TaskSession, statement: TaskStatement<'_>) -> EngineAnswer {
        let Some(engine) = &session.engine else {
            return EngineAnswer::SessionNotOpen;
        };
        let call = Call {
            session,
            engine,
            session_id: session.session_id.to_string(),
            run_as: session.run_as.to_string(),
            sql: statement.sql,
            parameters: bound(statement.parameters),
            tags: session
                .tags
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                // The engine refuses a statement with such a tag.
                .filter(|tag| !tag.contains(','))
                .collect(),
        };
        let first = if statement.follow {
            Next::Follow
        } else {
            Next::Command
        };
        match self.to_end(&call, statement.query_id, first, None).await {
            // A command's rows are not read, as for a statement of the statement API: it keeps no columns.
            Ended::Complete { query: false } => match statement.capture {
                Some(_) => EngineAnswer::Captured(Box::default()),
                None => EngineAnswer::Done,
            },
            Ended::Complete { query: true } => self.query(&call, statement).await,
            Ended::NotSent(refused) => Self::not_sent(refused),
            Ended::Engine(_, e) if session_unknown(&e) => EngineAnswer::SessionNotOpen,
            Ended::Engine(client, e) => {
                let (class, message) =
                    Self::failure(&client, call.ids(statement.query_id), e).await;
                if wrote_nothing(Some(&class), statement.sql) {
                    EngineAnswer::Failed { class, message }
                } else {
                    EngineAnswer::OutcomeUnknown {
                        reason: Some(format!("{class}: {message}")),
                    }
                }
            }
            Ended::NotConfirmed => EngineAnswer::OutcomeUnknown {
                reason: Some(ENGINE_NOT_READ_ONLY_MESSAGE.to_owned()),
            },
            Ended::Gone => EngineAnswer::SessionNotOpen,
        }
    }

    /// Runs the query the engine answered unrun, or follows the run another call started.
    async fn query(&self, call: &Call<'_>, statement: TaskStatement<'_>) -> EngineAnswer {
        let operation = query_operation(statement.query_id);
        let mut next = if statement.follow {
            Next::Follow
        } else {
            Next::Query
        };
        let (class, message) = loop {
            let mut kept = statement.capture.map(Collector::new);
            match self.to_end(call, &operation, next, kept.as_mut()).await {
                Ended::Complete { .. } => {
                    return kept.map_or(EngineAnswer::Done, Collector::answer);
                }
                // It never reached the engine. Sending it again is safe: it writes nothing.
                Ended::Engine(_, e) if e.is("INVALID_HANDLE.OPERATION_NOT_FOUND") => {
                    sleep(AGAIN).await;
                    next = Next::Query;
                }
                Ended::Engine(client, e) => {
                    let unread = result_unread(&e);
                    let (class, message) = Self::failure(&client, call.ids(&operation), e).await;
                    let message = if unread {
                        text(&format!("{RESULT_UNREAD} {message}"))
                    } else {
                        message
                    };
                    break (class, message);
                }
                Ended::NotSent(refused) => return Self::not_sent(refused),
                Ended::NotConfirmed => break not_confirmed(),
                Ended::Gone => {
                    break (
                        TASK_COMPUTE_GONE.to_owned(),
                        "The compute ended while the query ran.".to_owned(),
                    );
                }
            }
        };
        EngineAnswer::Failed { class, message }
    }

    async fn open_inner(&self, session: &TaskSession) -> OpenAnswer {
        let (member_id, address) = match self.serving(session).await {
            Ok((id, Place::At(address))) => (id, address),
            Ok((_, Place::Ended)) => return OpenAnswer::Gone,
            Ok((_, Place::Unknown)) | Err(_) => return OpenAnswer::NoAnswer,
        };
        self.open_at(session, member_id, &address).await
    }

    /// Opens the session on the member `member_id` at `address`, also one that takes no session by itself yet.
    async fn open_at(&self, session: &TaskSession, member_id: Uuid, address: &str) -> OpenAnswer {
        let Ok(client) = self.engine.client_of(member_id, address) else {
            return OpenAnswer::NoAnswer;
        };
        let caller = Caller {
            org_id: session.org_id,
            principal_id: session.run_as,
        };
        let (workspace, compute) = (session.workspace_id, session.compute_id);
        let decision = self
            .access
            .run(&caller, &Recorder::default(), workspace, compute)
            .await;
        match decision {
            // `may_write` is for a person's console, which is read-only by default. A job's session writes, and the
            // grants of its identity decide each commit.
            Ok(RunDecision::Allowed { .. }) => {}
            Ok(RunDecision::Denied { .. }) => return not_allowed(),
            Ok(RunDecision::Hidden) => {
                let recorded = self
                    .access
                    .record_hidden(&caller, &Recorder::default(), workspace, compute)
                    .await;
                return match recorded {
                    Ok(()) => not_allowed(),
                    Err(_) => OpenAnswer::NoAnswer,
                };
            }
            // No decision is no permission.
            Err(_) => return OpenAnswer::NoAnswer,
        }
        let (id, run_as) = (session.session_id.to_string(), session.run_as.to_string());
        // `Config` and the mode's check name no operation that exists.
        let ids = ids(&id, &id, &run_as, None);
        let (class, message) = match timeout(CALL, client.open_session(ids)).await {
            Ok(Ok(server_id)) => {
                return OpenAnswer::Open(EngineSession {
                    server_id,
                    member_id,
                });
            }
            Ok(Err(CallError::NoAnswer(_) | CallError::OtherSession)) | Err(_) => {
                return OpenAnswer::NoAnswer;
            }
            // The id was closed for good.
            Ok(Err(CallError::Engine(e))) if session_unknown(&e) => return OpenAnswer::Gone,
            // Another member may take it.
            Ok(Err(CallError::Engine(e))) if e.is("KRISHIV_SERVER_DRAINING") => {
                return OpenAnswer::NoAnswer;
            }
            Ok(Err(CallError::Engine(e))) => Self::failure(&client, ids, e).await,
            Ok(Err(CallError::NotConfirmed(_))) => not_confirmed(),
        };
        OpenAnswer::Failed { class, message }
    }

    async fn cancel_inner(&self, session: &TaskSession, query_id: &str) {
        let Some(engine) = &session.engine else {
            return;
        };
        let Place::At(address) = self.place(session, engine.member_id).await else {
            return;
        };
        let Ok(client) = self.engine.client_of(engine.member_id, &address) else {
            return;
        };
        let (id, run_as) = (session.session_id.to_string(), session.run_as.to_string());
        let query = query_operation(query_id);
        for operation in [query_id, &query] {
            let ids = ids(&id, operation, &run_as, Some(&engine.server_id));
            let _ = timeout(CALL, client.interrupt(ids)).await;
        }
    }

    /// Frees what an open on the member `member_id` at `address` may have left when its answer was lost.
    async fn free(&self, session: &TaskSession, member_id: Uuid, address: &str) {
        let (id, run_as) = (session.session_id.to_string(), session.run_as.to_string());
        if let Ok(client) = self.engine.client_of(member_id, address) {
            let _ = timeout(CALL, client.release_session(ids(&id, &id, &run_as, None))).await;
        }
    }

    async fn close_inner(&self, session: &TaskSession) -> bool {
        let (id, run_as) = (session.session_id.to_string(), session.run_as.to_string());
        let Some(engine) = &session.engine else {
            // No statement was sent. An open whose answer was lost may have left a session: free it when it is reached.
            if let Ok((member_id, Place::At(address))) = self.serving(session).await {
                self.free(session, member_id, &address).await;
            }
            return true;
        };
        let address = match self.place(session, engine.member_id).await {
            Place::At(address) => address,
            Place::Ended => return true,
            Place::Unknown => return false,
        };
        let Ok(client) = self.engine.client_of(engine.member_id, &address) else {
            return false;
        };
        let ids = ids(&id, &id, &run_as, Some(&engine.server_id));
        if let Ok(Ok(Some(released))) = timeout(CALL, client.release_session(ids)).await
            && released == engine.server_id
        {
            return true;
        }
        // It was closed before, or the answer was lost: a call that names the engine's id and runs nothing tells.
        matches!(
            timeout(CALL, client.status(ids)).await,
            Ok(Err(CallError::Engine(e))) if session_unknown(&e)
        )
    }
}

impl TaskSessions for ConnectSessions {
    fn open<'a>(&'a self, session: &'a TaskSession) -> SessionFuture<'a, OpenAnswer> {
        Box::pin(self.open_inner(session))
    }

    fn run<'a>(
        &'a self,
        session: &'a TaskSession,
        statement: TaskStatement<'a>,
    ) -> SessionFuture<'a, EngineAnswer> {
        Box::pin(self.run_inner(session, statement))
    }

    fn cancel<'a>(&'a self, session: &'a TaskSession, query_id: &'a str) -> SessionFuture<'a, ()> {
        Box::pin(self.cancel_inner(session, query_id))
    }

    fn close<'a>(&'a self, session: &'a TaskSession) -> SessionFuture<'a, bool> {
        Box::pin(self.close_inner(session))
    }
}

/// The run's parameters, bound by name.
fn bound(parameters: &BTreeMap<String, String>) -> Parameters {
    if parameters.is_empty() {
        return Parameters::None;
    }
    Parameters::Named(
        parameters
            .iter()
            .map(|(name, value)| (name.clone(), ParamValue::String(value.clone())))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::{MESSAGE_MAX, query_operation, text};

    #[test]
    fn the_operation_id_of_a_query_is_its_own_and_always_the_same() {
        let id = "6c7a3dbf-f5fb-4280-8846-155ef27cd6b8";
        let own = query_operation(id);
        assert_eq!(own, query_operation(id));
        assert_ne!(own, id);
        assert!(uuid::Uuid::parse_str(&own).is_ok(), "{own}");
    }

    #[test]
    fn a_stored_message_quotes_no_statement_and_has_a_length() {
        assert_eq!(
            text("bad column\n== SQL (line 1) ==\nSELECT 'x'"),
            "bad column"
        );
        assert_eq!(text("a\0b"), "a\u{FFFD}b");
        assert_eq!(text(&"é".repeat(5000)).chars().count(), MESSAGE_MAX);
    }
}
