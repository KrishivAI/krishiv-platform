// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The calls: one method per Spark Connect RPC the statement path uses, over one member's channel. Every call is
//! bounded by its caller; a call that gets no engine answer is [`CallError::NoAnswer`], never taken for one.
//!
//! **Every call asks for a session that only reads** ([`READ_ONLY`]): the engine then refuses reads by path, writes
//! and session changes, and shows a person their own rows of the system tables. An engine that does not know the
//! header ignores it and runs the statement with the caller's full role, so every answer must confirm it
//! ([`CallError::NotConfirmed`]), and a plan is sent only after an answer to a call that carries none has.

use crate::codec::ProstCodec;
use crate::params::{Parameters, SqlProto};
use std::time::Duration;

use http::uri::PathAndQuery;
use krishiv_platform_types::log::Cause;
use prost::Message as _;
use tonic::client::Grpc;
use tonic::codec::Streaming;
use tonic::metadata::{MetadataMap, MetadataValue};
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};

use crate::load::{LoadPlan, LoadStep};
use crate::proto::{
    CONTEXT_TYPE_SQL, Catalog, Command, ConfigGetOption, ConfigOperation, ConfigRequest,
    ConfigResponse, ERROR_INFO_TYPE_URL, ErrorInfo, ExecutePlanRequest, ExecutePlanResponse,
    FetchErrorDetailsRequest, FetchErrorDetailsResponse, GetStatusRequest, GetStatusResponse,
    INTERRUPT_TYPE_OPERATION_ID, InterruptRequest, InterruptResponse, OperationStatusRequest,
    PipelineCommand, Plan, ReattachExecuteRequest, ReattachOptions, Relation, ReleaseAll,
    ReleaseExecuteRequest, ReleaseExecuteResponse, ReleaseSessionRequest, ReleaseSessionResponse,
    ReleaseUntil, RequestOption, RpcStatus, SetCurrentCatalog, SqlCommand, UserContext,
};

/// The `client_type` every request names.
pub const CLIENT_TYPE: &str = "krishiv-platform";

/// The engine's largest message (`max_inbound_message_size`, 128 MiB; the stock clients' limit too): tonic's
/// default of 4 MiB would fail a full batch.
pub const MAX_RESPONSE: usize = 128 << 20;

const CONNECT: Duration = Duration::from_secs(10);
const KEEP_ALIVE: Duration = Duration::from_secs(30);

const SERVICE: &str = "/spark.connect.SparkConnectService/";

/// The ids a call is about: the session and operation `platformd` chose, and the principal the session is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ids<'a> {
    /// The session id.
    pub session_id: &'a str,
    /// The operation id.
    pub operation_id: &'a str,
    /// The principal: who every call acts as (`x-krishiv-act-as-user`), and `UserContext.user_id`, which the engine
    /// takes as an unverified label only.
    pub user_id: &'a str,
    /// The groups it acts with (`x-krishiv-act-as-groups`). The engine binds a session to them: every call of one
    /// session sends the same.
    pub groups: &'a [&'a str],
    /// One more group of the same kind, whose name is made for the session: a mark of what the principal may do, so that
    /// the engine does not serve it what it kept for the principal under other rights.
    pub rights_group: Option<&'a str>,
    /// What the session may do. The engine binds a session to it as to the groups.
    pub mode: SessionMode,
    /// The statement's signed act-as assertion ([`ACT_AS_TOKEN`]), on a member whose catalogs act for the statement
    /// (C-6). Sent on every call when present: the engine keeps the credential of a session's latest call, and a call
    /// with only the plain act-as metadata clears it. The engine checks the plain metadata, still sent, against it.
    pub assertion: Option<&'a str>,
    /// The engine's own id of the session ([`EngineClient::open_session`]). With it, a call reaches that session or
    /// none: the engine refuses it (`INVALID_HANDLE.SESSION_*`) when the session was closed or the engine restarted,
    /// and runs nothing.
    pub observed: Option<&'a str>,
    /// The W3C `traceparent` of the request the call is made for, so the engine's trace continues ours; `None` for a
    /// call no request waits for.
    pub traceparent: Option<&'a str>,
}

/// What a session may do. Every call of a statement asks the engine for one of the first two and uses no answer that
/// does not confirm it, so no statement ever runs in a plain session. Only `platformd`'s own loads do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionMode {
    /// It only reads ([`READ_ONLY`]).
    Read,
    /// It may write under its principal's grants, and names every table: no path, no client code, no change of the
    /// session ([`NO_PATHS`]).
    Write,
    /// A table load's own session, which reads a file by its path: no header, so the engine refuses nothing by mode. It
    /// takes a [`LoadPlan`] of its step and never a text ([`CallError::OtherSession`]).
    Load(LoadStep),
}

impl SessionMode {
    /// The header that asks for the mode, and confirms it in the answer; a load has none.
    #[must_use]
    pub const fn header(self) -> Option<&'static str> {
        match self {
            Self::Read => Some(READ_ONLY),
            Self::Write => Some(NO_PATHS),
            Self::Load(_) => None,
        }
    }

    /// Whether a text, or a change of the session's position, may go into it.
    const fn takes_text(self) -> bool {
        match self {
            Self::Read | Self::Write => true,
            Self::Load(_) => false,
        }
    }
}

/// Who a call acts for, as the engine reads it.
pub const ACT_AS_USER: &str = "x-krishiv-act-as-user";
/// The groups it acts with, comma separated.
pub const ACT_AS_GROUPS: &str = "x-krishiv-act-as-groups";
/// The W3C trace context of a call ([`Ids::traceparent`]).
const TRACEPARENT: &str = "traceparent";
/// A signed act-as assertion (`krishiv.auth.impersonation.signedAssertion`): a compact JWS, sent as it is.
pub const ACT_AS_TOKEN: &str = "x-krishiv-act-as-token";

/// Asks for a session that only reads (`true`); the engine's answer carries it as [`APPLIED`].
pub const READ_ONLY: &str = "x-krishiv-read-only";
/// Asks for a session that may write and never by a path (`true`); the engine's answer carries it as [`APPLIED`].
pub const NO_PATHS: &str = "x-krishiv-no-paths";
/// The answer's value of the header that asked ([`SessionMode::header`]): the session has the mode.
pub const APPLIED: &str = "applied";

/// Whether the engine confirmed the session's mode: exactly one value of its header, [`APPLIED`]. A load asked for none,
/// so an answer that names one is of another session.
fn confirms(mode: SessionMode, metadata: &MetadataMap) -> bool {
    let Some(header) = mode.header() else {
        return !metadata.contains_key(READ_ONLY) && !metadata.contains_key(NO_PATHS);
    };
    let mut values = metadata.get_all(header).iter();
    values.next().is_some_and(|v| v == APPLIED) && values.next().is_none()
}

/// The engine's answer, once it confirms the session's mode. A refusal of the caller itself
/// ([`EngineError::refuses_caller`]) comes before any session and stays as it is.
fn confirmed<T>(
    mode: SessionMode,
    answer: Result<tonic::Response<T>, tonic::Status>,
) -> Result<T, CallError> {
    match answer {
        Ok(answer) if confirms(mode, answer.metadata()) => Ok(answer.into_inner()),
        Ok(_) => Err(CallError::NotConfirmed(mode)),
        Err(status) => {
            let confirms = confirms(mode, status.metadata());
            Err(match CallError::from(status) {
                CallError::Engine(e) if !confirms && !e.refuses_caller() => {
                    CallError::NotConfirmed(mode)
                }
                e => e,
            })
        }
    }
}

/// URL-encodes what is not an unreserved character.
pub(crate) fn encoded(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

impl Ids<'_> {
    fn observed(&self) -> Option<String> {
        self.observed.map(str::to_owned)
    }

    fn user(&self) -> Option<UserContext> {
        Some(UserContext {
            user_id: self.user_id.to_owned(),
            user_name: String::new(),
        })
    }

    /// The request with the act-as metadata, without which the engine runs the call as the certificate's principal,
    /// and the header that asks for the session's mode, if it has one ([`SessionMode::header`]).
    fn act_as<T>(&self, message: T) -> Result<tonic::Request<T>, CallError> {
        let mut request = tonic::Request::new(message);
        let groups: Vec<String> = self
            .groups
            .iter()
            .copied()
            .chain(self.rights_group)
            .map(encoded)
            .collect();
        let who = [
            (ACT_AS_USER, encoded(self.user_id)),
            (ACT_AS_GROUPS, groups.join(",")),
        ];
        let mode = self.mode.header().map(|name| (name, "true".to_owned()));
        for (name, value) in who.into_iter().chain(mode) {
            let value = MetadataValue::try_from(value)
                .map_err(|e| CallError::NoAnswer(no_value(name, &e)))?;
            request.metadata_mut().insert(name, value);
        }
        // A trace is never worth a statement: a value that is no header value is left out.
        if let Some(value) = self.traceparent.and_then(|t| t.parse().ok()) {
            request.metadata_mut().insert(TRACEPARENT, value);
        }
        if let Some(assertion) = self.assertion {
            let value = MetadataValue::try_from(assertion)
                .map_err(|e| CallError::NoAnswer(no_value(ACT_AS_TOKEN, &e)))?;
            request.metadata_mut().insert(ACT_AS_TOKEN, value);
        }
        Ok(request)
    }
}

/// The member certificate and the cell's roots. The key is never in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct TlsMaterial {
    /// The roots the member's server certificate chains to, PEM.
    pub ca_pem: String,
    /// The client certificate, PEM.
    pub cert_pem: String,
    /// Its key, PEM, wiped when dropped (every copy: the material is asked for at each call).
    pub key_pem: zeroize::Zeroizing<String>,
    /// The name the member's certificate carries.
    pub domain: String,
}

impl std::fmt::Debug for TlsMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsMaterial")
            .field("domain", &self.domain)
            .finish_non_exhaustive()
    }
}

/// An error the engine answered (its `google.rpc.Status` carried an `ErrorInfo`). The message is never in `Debug`:
/// it can quote a value.
#[derive(Clone, PartialEq, Eq)]
pub struct EngineError {
    /// The gRPC code.
    pub code: tonic::Code,
    /// `errorClass` (Spark's or `KRISHIV_*`), when sent.
    pub class: Option<String>,
    /// `sqlState`, when sent.
    pub sqlstate: Option<String>,
    /// `errorId`: the key of [`EngineClient::error_details`].
    pub error_id: Option<String>,
    /// The message.
    pub message: String,
}

impl std::fmt::Debug for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineError")
            .field("code", &self.code)
            .field("class", &self.class)
            .field("sqlstate", &self.sqlstate)
            .field("error_id", &self.error_id)
            .field("message_len", &self.message.len())
            .finish()
    }
}

impl EngineError {
    /// The engine has no such call: it is older than the call.
    #[must_use]
    pub fn is_unknown_call(&self) -> bool {
        self.code == tonic::Code::Unimplemented
    }

    /// The engine refused the call for what it asks, so the same call gets the same answer.
    #[must_use]
    pub fn is_refusal(&self) -> bool {
        matches!(
            self.code,
            tonic::Code::InvalidArgument
                | tonic::Code::NotFound
                | tonic::Code::AlreadyExists
                | tonic::Code::PermissionDenied
                | tonic::Code::FailedPrecondition
        )
    }

    /// The class is `class` or one of its subclasses (`INVALID_HANDLE` matches `INVALID_HANDLE.SESSION_CLOSED`).
    #[must_use]
    pub fn is(&self, class: &str) -> bool {
        self.class.as_deref().is_some_and(|c| {
            c == class
                || c.strip_prefix(class)
                    .is_some_and(|rest| rest.starts_with('.'))
        })
    }

    /// The engine refused the caller (its certificate or its act-as), before any session was looked at.
    #[must_use]
    pub fn refuses_caller(&self) -> bool {
        self.class
            .as_deref()
            .is_some_and(|c| c.starts_with("KRISHIV_AUTH_"))
    }
}

/// A call's failure.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallError {
    /// The engine answered with an error.
    #[error("the engine answered {}", .0.class.as_deref().unwrap_or("an error without a class"))]
    Engine(EngineError),
    /// No answer of the engine: unreachable, a cut connection, or a status without the engine's `ErrorInfo`.
    /// Its cause holds no text of the other side, only its length: that text can name a value of the statement.
    #[error("the member's engine did not answer: {}", .0.as_str())]
    NoAnswer(Cause),
    /// The engine answered without confirming the session's mode: it does not know the header that asks for it
    /// ([`READ_ONLY`] before 0.3.2, [`NO_PATHS`] before 0.4.0), so what it answered is not used.
    #[error("the member's engine did not confirm the header {}", .0.header().unwrap_or("of a session without one"))]
    NotConfirmed(SessionMode),
    /// Refused here, before anything was sent: a text for a load's session, or a load for a session that is not its
    /// step's own.
    #[error("a session takes only the plans of its own kind")]
    OtherSession,
}

/// The cause of a status without the engine's `ErrorInfo`: its code and its message's length, and for one the
/// connection made here (it has a source; one the other side sent has none) what failed in the connection.
fn status_cause(status: &tonic::Status) -> Cause {
    let mut cause = Cause::new("gRPC status ")
        .plain(&format!("{:?}", status.code()))
        .words(", its message ")
        .length_of(status.message());
    let mut source = std::error::Error::source(status);
    while let Some(e) = source {
        if let Some(io) = e.downcast_ref::<std::io::Error>() {
            cause = cause.words(", connection: ").io_kind(io.kind());
        }
        // rustls's fixed words for a refused server certificate, the last error of its chain.
        if e.source().is_none() {
            let text = e.to_string();
            if text.contains("certificate not valid for name") {
                cause = cause.words(CERTIFICATE_NAME);
            } else if text.contains("invalid peer certificate") {
                cause = cause.words(CERTIFICATE_REFUSED);
            }
        }
        source = e.source();
    }
    cause
}

/// In a [`CallError::NoAnswer`]: the member's certificate does not carry the member's name.
pub const CERTIFICATE_NAME: &str = ", the member's certificate is not valid for its name";
/// In a [`CallError::NoAnswer`]: the member's certificate was refused for another reason.
pub const CERTIFICATE_REFUSED: &str = ", the member's certificate was refused";

/// What failed, and only the length of the error's own text.
pub(crate) fn no_value(what: &'static str, e: &impl std::fmt::Display) -> Cause {
    Cause::new(what).words(": ").length_of(&e.to_string())
}

impl From<tonic::Status> for CallError {
    fn from(status: tonic::Status) -> Self {
        match error_info(&status) {
            Some(info) => {
                let mut metadata = info.metadata;
                Self::Engine(EngineError {
                    code: status.code(),
                    class: metadata.remove("errorClass"),
                    sqlstate: metadata.remove("sqlState"),
                    error_id: metadata.remove("errorId"),
                    message: status.message().to_owned(),
                })
            }
            None => Self::NoAnswer(status_cause(&status)),
        }
    }
}

/// The `ErrorInfo` in a status's details, when the engine packed one.
fn error_info(status: &tonic::Status) -> Option<ErrorInfo> {
    let rpc = RpcStatus::decode(status.details()).ok()?;
    rpc.details
        .iter()
        .find(|any| any.type_url == ERROR_INFO_TYPE_URL)
        .and_then(|any| ErrorInfo::decode(any.value.as_slice()).ok())
}

/// What a `ReleaseExecute` frees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release<'a> {
    /// The operation and every response it holds.
    All,
    /// Every response up to and including this one.
    Until(&'a str),
}

/// `GetStatus`'s answer for one operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationState {
    /// Running.
    Running,
    /// Interrupted, not stopped yet.
    Terminating,
    /// Ended with its result.
    Succeeded,
    /// Ended with an error (the error itself comes with a reattach).
    Failed,
    /// Cancelled.
    Cancelled,
    /// The session does not know it.
    Unknown,
}

impl OperationState {
    fn from_wire(state: i32) -> Self {
        use crate::proto::{
            OPERATION_STATE_CANCELLED, OPERATION_STATE_FAILED, OPERATION_STATE_RUNNING,
            OPERATION_STATE_SUCCEEDED, OPERATION_STATE_TERMINATING,
        };
        match state {
            OPERATION_STATE_RUNNING => Self::Running,
            OPERATION_STATE_TERMINATING => Self::Terminating,
            OPERATION_STATE_SUCCEEDED => Self::Succeeded,
            OPERATION_STATE_FAILED => Self::Failed,
            OPERATION_STATE_CANCELLED => Self::Cancelled,
            _ => Self::Unknown,
        }
    }
}

/// One member's Spark Connect client. Cloning shares the channel.
#[derive(Debug, Clone)]
pub struct EngineClient {
    channel: Channel,
}

impl EngineClient {
    /// A client of the member at `address` (`host:port`, the in-cell address). It connects at the first call, so
    /// building it never waits; with `tls` the member certificate is presented and the member's is checked.
    ///
    /// # Errors
    /// [`CallError::NoAnswer`] when the address or the TLS material cannot be used.
    pub fn connect_lazy(address: &str, tls: Option<&TlsMaterial>) -> Result<Self, CallError> {
        Ok(Self::from_channel(endpoint(address, tls)?.connect_lazy()))
    }

    /// A client over a channel built elsewhere (tests, a shared channel).
    #[must_use]
    pub fn from_channel(channel: Channel) -> Self {
        Self { channel }
    }

    async fn grpc(&self) -> Result<Grpc<Channel>, CallError> {
        let mut grpc = Grpc::new(self.channel.clone())
            .max_decoding_message_size(MAX_RESPONSE)
            .max_encoding_message_size(MAX_RESPONSE);
        grpc.ready()
            .await
            .map_err(|e| CallError::NoAnswer(no_value("connect", &e)))?;
        Ok(grpc)
    }

    async fn unary<Req, Resp>(
        &self,
        method: &'static str,
        ids: Ids<'_>,
        request: Req,
    ) -> Result<Resp, CallError>
    where
        Req: prost::Message + Send + Sync + 'static,
        Resp: prost::Message + Default + Send + Sync + 'static,
    {
        let path = path(method)?;
        let request = ids.act_as(request)?;
        let answer = self
            .grpc()
            .await?
            .unary(request, path, ProstCodec::<Req, Resp>::default())
            .await;
        confirmed(ids.mode, answer)
    }

    async fn streaming<Req>(
        &self,
        method: &'static str,
        ids: Ids<'_>,
        request: Req,
    ) -> Result<Streaming<ExecutePlanResponse>, CallError>
    where
        Req: prost::Message + Send + Sync + 'static,
    {
        let path = path(method)?;
        let request = ids.act_as(request)?;
        let answer = self
            .grpc()
            .await?
            .server_streaming(
                request,
                path,
                ProstCodec::<Req, ExecutePlanResponse>::default(),
            )
            .await;
        confirmed(ids.mode, answer)
    }

    /// `ExecutePlan` of one SQL statement under `ids`; `reattachable` keeps the operation past this stream.
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn execute_sql(
        &self,
        ids: Ids<'_>,
        sql: &str,
        reattachable: bool,
    ) -> Result<Streaming<ExecutePlanResponse>, CallError> {
        self.execute_sql_with(ids, sql, &Parameters::None, reattachable)
            .await
    }

    /// [`EngineClient::execute_sql`] with the statement's parameters, which the engine binds as values.
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn execute_sql_with(
        &self,
        ids: Ids<'_>,
        sql: &str,
        parameters: &Parameters,
        reattachable: bool,
    ) -> Result<Streaming<ExecutePlanResponse>, CallError> {
        self.execute_text(ids, sql_relation(sql, parameters), reattachable, &[])
            .await
    }

    /// Opens the session of `ids`, or finds it, with a call that runs no statement, and answers the engine's own id of
    /// it (`Ids::observed`).
    ///
    /// # Errors
    /// The engine's refusal, or no answer.
    pub async fn open_session(&self, ids: Ids<'_>) -> Result<String, CallError> {
        self.confirm_mode(ids).await?;
        let request = ConfigRequest {
            session_id: ids.session_id.to_owned(),
            user_context: ids.user(),
            operation: Some(ConfigOperation {
                get_option: Some(ConfigGetOption {
                    keys: vec!["spark.sql.session.timeZone".to_owned()],
                }),
            }),
            client_type: Some(CLIENT_TYPE.to_owned()),
            client_observed_server_side_session_id: ids.observed(),
        };
        let answer: ConfigResponse = self.unary("Config", ids, request).await?;
        if answer.server_side_session_id.is_empty() {
            return Err(CallError::NoAnswer(
                "the engine named no session of its own".into(),
            ));
        }
        Ok(answer.server_side_session_id)
    }

    /// `ExecutePlan` of one statement as a `SqlCommand`, reattachable, its `:name` markers bound to `parameters`,
    /// under `tags` (a tag holds no comma). The engine runs a command at once and takes an operation id for it only once. **A query it only analyzes**: the
    /// answer then holds the query ([`is_query`]), and [`EngineClient::execute_query`] runs it.
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn execute_command(
        &self,
        ids: Ids<'_>,
        sql: &str,
        parameters: &Parameters,
        tags: &[String],
    ) -> Result<Streaming<ExecutePlanResponse>, CallError> {
        if !ids.mode.takes_text() {
            return Err(CallError::OtherSession);
        }
        let plan = Plan {
            root: None,
            command: Some(Command {
                write_operation_v2: None,
                pipeline_command: None,
                sql_command: Some(SqlCommand {
                    input: Some(sql_relation(sql, parameters)),
                }),
            }),
        };
        self.execute(ids, plan, true, tags).await
    }

    /// `ExecutePlan` of one pipeline command (a graph's definition or its dry run), not reattachable. It holds the
    /// text of the pipeline's files, so it never goes into a session that reads by path.
    ///
    /// # Errors
    /// [`CallError::OtherSession`] for such a session, the engine's refusal of the call, or no answer.
    pub async fn execute_pipeline(
        &self,
        ids: Ids<'_>,
        command: PipelineCommand,
    ) -> Result<Streaming<ExecutePlanResponse>, CallError> {
        if !ids.mode.takes_text() {
            return Err(CallError::OtherSession);
        }
        let plan = Plan {
            root: None,
            command: Some(Command {
                pipeline_command: Some(command),
                ..Command::default()
            }),
        };
        self.execute(ids, plan, false, &[]).await
    }

    /// `ExecutePlan` of a query with `parameters`, reattachable: the second half of [`EngineClient::execute_command`].
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn execute_query(
        &self,
        ids: Ids<'_>,
        sql: &str,
        parameters: &Parameters,
        tags: &[String],
    ) -> Result<Streaming<ExecutePlanResponse>, CallError> {
        self.execute_text(ids, sql_relation(sql, parameters), true, tags)
            .await
    }

    /// `ExecutePlan` of a table load in its own session ([`SessionMode::Load`] of the plan's step), reattachable.
    ///
    /// # Errors
    /// [`CallError::OtherSession`] for any other session, the engine's refusal of the call, or no answer.
    pub async fn execute_load(
        &self,
        ids: Ids<'_>,
        load: LoadPlan,
    ) -> Result<Streaming<ExecutePlanResponse>, CallError> {
        if ids.mode != SessionMode::Load(load.step()) {
            return Err(CallError::OtherSession);
        }
        self.execute(ids, load.into_plan(), true, &[]).await
    }

    /// `ExecutePlan` of the catalog call that makes `catalog` the session's current catalog (never a namespace,
    /// as a bare `USE` may), not reattachable.
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn set_current_catalog(
        &self,
        ids: Ids<'_>,
        catalog: &str,
    ) -> Result<Streaming<ExecutePlanResponse>, CallError> {
        let relation = Relation {
            catalog: Some(Catalog {
                set_current_catalog: Some(SetCurrentCatalog {
                    catalog_name: catalog.to_owned(),
                }),
            }),
            ..Relation::default()
        };
        self.execute_text(ids, relation, false, &[]).await
    }

    /// Asks the engine for a session of the ids' mode with a call that carries no plan (`GetStatus`; an unknown
    /// session is answered too, and opens none). Asked before every plan: the member behind an address can be another
    /// one since the last call.
    ///
    /// # Errors
    /// [`CallError::NotConfirmed`] when the engine does not know the mode, its refusal of the caller, or no answer.
    pub async fn confirm_mode(&self, ids: Ids<'_>) -> Result<(), CallError> {
        match self.status(ids).await {
            Err(CallError::Engine(e)) if !e.refuses_caller() => Ok(()),
            answer => answer.map(|_| ()),
        }
    }

    /// A statement's plan, which never goes into a session that reads by path.
    async fn execute_text(
        &self,
        ids: Ids<'_>,
        relation: Relation,
        reattachable: bool,
        tags: &[String],
    ) -> Result<Streaming<ExecutePlanResponse>, CallError> {
        if !ids.mode.takes_text() {
            return Err(CallError::OtherSession);
        }
        self.execute(ids, root(relation), reattachable, tags).await
    }

    async fn execute(
        &self,
        ids: Ids<'_>,
        plan: Plan,
        reattachable: bool,
        tags: &[String],
    ) -> Result<Streaming<ExecutePlanResponse>, CallError> {
        // An observed session was confirmed when it was opened, and the plan reaches no other one.
        if ids.observed.is_none() {
            self.confirm_mode(ids).await?;
        }
        let request_options = if reattachable {
            vec![RequestOption {
                reattach_options: Some(ReattachOptions { reattachable: true }),
            }]
        } else {
            Vec::new()
        };
        let request = ExecutePlanRequest {
            session_id: ids.session_id.to_owned(),
            user_context: ids.user(),
            plan: Some(plan),
            client_type: Some(CLIENT_TYPE.to_owned()),
            request_options,
            operation_id: Some(ids.operation_id.to_owned()),
            tags: tags.to_vec(),
            client_observed_server_side_session_id: ids.observed(),
        };
        self.streaming("ExecutePlan", ids, request).await
    }

    /// `ReattachExecute`: the operation's responses after `last_response_id` (`None`: from the first one held).
    ///
    /// # Errors
    /// The engine's refusal (`INVALID_HANDLE.OPERATION_NOT_FOUND`, `INVALID_CURSOR.*`), or no answer.
    pub async fn reattach(
        &self,
        ids: Ids<'_>,
        last_response_id: Option<&str>,
    ) -> Result<Streaming<ExecutePlanResponse>, CallError> {
        let request = ReattachExecuteRequest {
            session_id: ids.session_id.to_owned(),
            user_context: ids.user(),
            operation_id: ids.operation_id.to_owned(),
            client_type: Some(CLIENT_TYPE.to_owned()),
            last_response_id: last_response_id.map(str::to_owned),
            client_observed_server_side_session_id: ids.observed(),
        };
        self.streaming("ReattachExecute", ids, request).await
    }

    /// `ReleaseExecute`: frees the responses up to `release` (or the whole operation).
    ///
    /// # Errors
    /// The engine's refusal, or no answer.
    pub async fn release(&self, ids: Ids<'_>, release: Release<'_>) -> Result<(), CallError> {
        let (release_all, release_until) = match release {
            Release::All => (Some(ReleaseAll {}), None),
            Release::Until(id) => (
                None,
                Some(ReleaseUntil {
                    response_id: id.to_owned(),
                }),
            ),
        };
        let request = ReleaseExecuteRequest {
            session_id: ids.session_id.to_owned(),
            user_context: ids.user(),
            operation_id: ids.operation_id.to_owned(),
            client_type: Some(CLIENT_TYPE.to_owned()),
            release_all,
            release_until,
            client_observed_server_side_session_id: ids.observed(),
        };
        let _: ReleaseExecuteResponse = self.unary("ReleaseExecute", ids, request).await?;
        Ok(())
    }

    /// `ReleaseSession`: the session, its operations and their responses are freed; the id cannot be used again.
    /// Answers the engine's own id of the session it released; `None`: it knew none, which is no error.
    ///
    /// # Errors
    /// The engine's refusal, or no answer.
    pub async fn release_session(&self, ids: Ids<'_>) -> Result<Option<String>, CallError> {
        let request = ReleaseSessionRequest {
            session_id: ids.session_id.to_owned(),
            user_context: ids.user(),
            client_type: Some(CLIENT_TYPE.to_owned()),
            allow_reconnect: false,
        };
        let answer: ReleaseSessionResponse = self.unary("ReleaseSession", ids, request).await?;
        Ok(Some(answer.server_side_session_id).filter(|id| !id.is_empty()))
    }

    /// `Interrupt` of the operation; `true` when it reached it running.
    ///
    /// # Errors
    /// The engine's refusal, or no answer.
    pub async fn interrupt(&self, ids: Ids<'_>) -> Result<bool, CallError> {
        let request = InterruptRequest {
            session_id: ids.session_id.to_owned(),
            user_context: ids.user(),
            client_type: Some(CLIENT_TYPE.to_owned()),
            interrupt_type: INTERRUPT_TYPE_OPERATION_ID,
            operation_id: Some(ids.operation_id.to_owned()),
            client_observed_server_side_session_id: ids.observed(),
        };
        let answer: InterruptResponse = self.unary("Interrupt", ids, request).await?;
        Ok(answer
            .interrupted_ids
            .iter()
            .any(|id| id == ids.operation_id))
    }

    /// `GetStatus` of the operation.
    ///
    /// # Errors
    /// The engine's refusal (`INVALID_HANDLE.SESSION_NOT_FOUND` when the session is gone), or no answer.
    pub async fn status(&self, ids: Ids<'_>) -> Result<OperationState, CallError> {
        let request = GetStatusRequest {
            session_id: ids.session_id.to_owned(),
            user_context: ids.user(),
            client_type: Some(CLIENT_TYPE.to_owned()),
            operation_status: Some(OperationStatusRequest {
                operation_ids: vec![ids.operation_id.to_owned()],
            }),
            client_observed_server_side_session_id: ids.observed(),
        };
        let answer: GetStatusResponse = self.unary("GetStatus", ids, request).await?;
        Ok(answer
            .operation_statuses
            .iter()
            .find(|s| s.operation_id == ids.operation_id)
            .map_or(OperationState::Unknown, |s| {
                OperationState::from_wire(s.state)
            }))
    }

    /// What the engine kept of an error, by its `errorId`: the class, and its position in the SQL text. The engine
    /// gives an error out once; an id it does not know is an empty answer.
    ///
    /// # Errors
    /// The engine's refusal, or no answer.
    pub async fn error_details(
        &self,
        ids: Ids<'_>,
        error_id: &str,
    ) -> Result<ErrorKept, CallError> {
        let request = FetchErrorDetailsRequest {
            session_id: ids.session_id.to_owned(),
            user_context: ids.user(),
            error_id: error_id.to_owned(),
            client_type: Some(CLIENT_TYPE.to_owned()),
            client_observed_server_side_session_id: ids.observed(),
        };
        let answer: FetchErrorDetailsResponse =
            self.unary("FetchErrorDetails", ids, request).await?;
        let root = answer
            .root_error_idx
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| answer.errors.get(i))
            .or_else(|| answer.errors.first())
            .and_then(|e| e.spark_throwable.as_ref());
        let position = root
            .and_then(|t| {
                t.query_contexts
                    .iter()
                    .find(|c| c.context_type == CONTEXT_TYPE_SQL && c.object_type.is_empty())
            })
            .and_then(|c| {
                Some((
                    u32::try_from(c.start_index).ok()?,
                    u32::try_from(c.stop_index).ok()?,
                ))
            });
        Ok(ErrorKept {
            class: root.and_then(|t| t.error_class.clone()),
            position,
        })
    }
}

/// Whether `response` answers a `SqlCommand` whose statement is a query: analyzed, not run
/// ([`EngineClient::execute_command`]).
#[must_use]
pub fn is_query(response: &ExecutePlanResponse) -> bool {
    response
        .sql_command_result
        .as_ref()
        .and_then(|r| r.relation.as_ref())
        .is_some_and(|r| r.sql.is_some())
}

fn root(relation: Relation) -> Plan {
    Plan {
        root: Some(relation),
        command: None,
    }
}

fn sql_relation(sql: &str, parameters: &Parameters) -> Relation {
    Relation {
        sql: Some(parameters.sql(sql)),
        ..Relation::default()
    }
}

/// [`EngineClient::error_details`]'s answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ErrorKept {
    /// The error class.
    pub class: Option<String>,
    /// `(start, stop)` in the statement's text: 0-based UTF-8 bytes (the engine's unit), the last one included.
    /// None for an error inside another text (a view's).
    pub position: Option<(u32, u32)>,
}

/// The endpoint of a member's port at `address`, with `tls`'s material when given (the admin client's too).
pub(crate) fn endpoint(address: &str, tls: Option<&TlsMaterial>) -> Result<Endpoint, CallError> {
    let scheme = if tls.is_some() { "https" } else { "http" };
    // The HTTP/2 pings end a call whose member died without closing the connection.
    let mut endpoint = Endpoint::from_shared(format!("{scheme}://{address}"))
        .map_err(|e| CallError::NoAnswer(no_value("the member's address", &e)))?
        .connect_timeout(CONNECT)
        .http2_keep_alive_interval(KEEP_ALIVE);
    if let Some(tls) = tls {
        let config = ClientTlsConfig::new()
            .ca_certificate(Certificate::from_pem(&tls.ca_pem))
            .identity(Identity::from_pem(&tls.cert_pem, &tls.key_pem))
            .domain_name(tls.domain.clone());
        endpoint = endpoint
            .tls_config(config)
            .map_err(|e| CallError::NoAnswer(no_value("TLS material", &e)))?;
    }
    Ok(endpoint)
}

fn path(method: &'static str) -> Result<PathAndQuery, CallError> {
    PathAndQuery::try_from(format!("{SERVICE}{method}"))
        .map_err(|e| CallError::NoAnswer(no_value(method, &e)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_status_without_error_info_keeps_its_code_and_no_text() {
        let status = tonic::Status::internal("bad value 'hunter2'");
        let error = super::CallError::from(status);
        assert_eq!(
            error.to_string(),
            "the member's engine did not answer: gRPC status Internal, its message <text, 19 bytes>"
        );
        assert!(!format!("{error:?}").contains("hunter2"));
    }

    #[test]
    fn a_failure_of_the_connection_names_its_kind() {
        let cause = |text: &'static str, kind| {
            let status = tonic::Status::from_error(Box::new(std::io::Error::new(kind, text)));
            super::CallError::from(status).to_string()
        };
        let refused = cause("no one there", std::io::ErrorKind::ConnectionRefused);
        assert!(
            refused.ends_with(", connection: connection refused"),
            "{refused}"
        );
        let name = cause(
            "invalid peer certificate: certificate not valid for name \"m-1\"",
            std::io::ErrorKind::InvalidData,
        );
        assert!(name.ends_with(super::CERTIFICATE_NAME), "{name}");
        let other = cause(
            "invalid peer certificate: Expired",
            std::io::ErrorKind::InvalidData,
        );
        assert!(other.ends_with(super::CERTIFICATE_REFUSED), "{other}");
    }
}
