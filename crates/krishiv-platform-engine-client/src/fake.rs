// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An in-process Spark Connect server over the same messages, for tests (feature `fake`; never in a product
//! build). The SQL text picks the behaviour: `SELEX 1` (and schema `refused`) is refused (`PARSE_SYNTAX_ERROR`,
//! position 0..4 by `FetchErrorDetails`, after one in a view's text), `NO INFO` answers a status without `ErrorInfo`, `RUNNING` stays running until
//! interrupted, `FAIL LATER` is accepted and fails (a reattach ends with `DIVIDE_BY_ZERO`), `CANCELLED LATE` the same
//! with `OPERATION_CANCELED` (a cancel that met the statement's end), `CUT` cuts its first
//! stream after one response, `SLOW` answers its first response after [`SLOW`] (and is cancelled when the call is
//! dropped before it), `READ PATH` (and the catalog or schema `readonly`) is refused as a read-only session refuses, ``USE `lake`.`sales` `` as of a
//! declared catalog (and ``USE SCHEMA `unsupported` `` the same), `LONG ERROR` is refused without `errorClass`, `BIG` sends a 5 MiB batch; anything else succeeds with two batches and `result_complete`. A repeat of a held
//! operation id attaches when its text is the same, else answers `OPERATION_ALREADY_EXISTS`; of a released one,
//! `OPERATION_ABANDONED`.
//!
//! The admin service's `GetVersion`, `GetReadiness`, `ListQueries`, `GetResourceGroupConfig` and
//! `ReplaceResourceGroupConfig` (the compute manager's calls) answer [`State::admin`], with `ListQueries` counting
//! the running operations. The console's cancel route cancels a running operation of the session it names; `ListSessions` and `KillSession` read and change [`State::admin_sessions`], two sessions
//! a page. `ListResourceGroups` answers [`State::resource_groups`], two a page too, and refuses a page token it did
//! not give.

pub mod flight;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use crate::client::{ACT_AS_GROUPS, ACT_AS_TOKEN, ACT_AS_USER, APPLIED, NO_PATHS, READ_ONLY};
use crate::codec::ProstCodec;
use crate::proto::{
    AdminQuery, AdminSession, Any, ArrowBatch, ConfigRequest, ConfigResponse,
    CreateDataflowGraphResult, ERROR_INFO_TYPE_URL, ErrorDetails, ErrorInfo, ExecutePlanRequest,
    ExecutePlanResponse, FetchErrorDetailsRequest, FetchErrorDetailsResponse, GetReadinessRequest,
    GetReadinessResponse, GetResourceGroupConfigRequest, GetResourceGroupConfigResponse,
    GetStatusRequest, GetStatusResponse, GetVersionRequest, GetVersionResponse, InterruptRequest,
    InterruptResponse, KillSessionRequest, KillSessionResponse, ListQueriesRequest,
    ListQueriesResponse, ListResourceGroupsRequest, ListResourceGroupsResponse,
    ListSessionsRequest, ListSessionsResponse, OPERATION_STATE_CANCELLED, OPERATION_STATE_FAILED,
    OPERATION_STATE_RUNNING, OPERATION_STATE_SUCCEEDED, OperationStatus, PipelineCommand,
    PipelineCommandResult, PipelineEvent, PipelineEventResult, Plan, QueryContext,
    ReattachExecuteRequest, Relation, ReleaseExecuteRequest, ReleaseExecuteResponse,
    ReleaseSessionRequest, ReleaseSessionResponse, ReplaceResourceGroupConfigRequest,
    ReplaceResourceGroupConfigResponse, ResourceGroup, ResultComplete, RpcStatus, SparkThrowable,
    SqlCommandResult,
};
use prost::Message as _;
use tonic::body::Body;
use tonic::metadata::MetadataMap;
use tonic::server::{Grpc, NamedService, ServerStreamingService, UnaryService};
use tonic::{Code, Request, Response, Status};

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type Responses =
    Pin<Box<dyn tokio_stream::Stream<Item = Result<ExecutePlanResponse, Status>> + Send>>;

/// One operation the fake engine holds.
#[derive(Debug, Clone)]
pub struct Op {
    /// Its SQL text.
    pub text: String,
    /// Its responses, in order.
    pub responses: Vec<ExecutePlanResponse>,
    /// Its `OPERATION_STATE_*`.
    pub state: i32,
    /// Released (`ReleaseExecute` all).
    pub released: bool,
    /// The class and SQLSTATE a reattach ends with (a failed operation).
    pub error: Option<(String, String)>,
    /// Its session.
    pub session: String,
    /// When its last stream ended (every stream here ends at once, unless `open`).
    pub detached: Instant,
    /// The engine's retry buffer in bytes (`None`: every response is kept). As the engine's (`replay.rs`
    /// `evict_before`), a response taken from a stream drops the responses before it past this many bytes; one
    /// dropped is `INVALID_CURSOR.POSITION_NOT_AVAILABLE` to a reattach.
    pub retry_buffer: Option<usize>,
    /// The index of its first response still held.
    pub first: usize,
    /// A reattach's stream stays open after its responses while the operation runs, as the engine's waits for the
    /// next one (`false`: it ends at once).
    pub open: bool,
}

impl Op {
    /// Its responses from `from` on, as a stream would send them, ending with its error.
    fn items(&mut self, from: usize) -> Vec<Result<ExecutePlanResponse, Status>> {
        self.detached = Instant::now();
        if from < self.first {
            return vec![Err(engine_error(
                "INVALID_CURSOR.POSITION_NOT_AVAILABLE",
                "HY109",
                "the response is no longer held",
            ))];
        }
        let mut items: Vec<_> = self.responses[from..].iter().cloned().map(Ok).collect();
        if let Some((class, state)) = &self.error {
            items.truncate(1);
            items.push(Err(engine_error(class, state, "division by zero")));
        }
        items
    }

    /// The response at `index` was taken from a stream: the ones before it past the retry buffer are dropped.
    fn consumed(&mut self, index: usize) {
        let Some(buffer) = self.retry_buffer else {
            return;
        };
        let mut total = 0;
        let mut i = index;
        while i > self.first && total < buffer {
            i -= 1;
            total += self.responses[i].encoded_len();
        }
        if total >= buffer {
            self.first = self.first.max(i);
        }
    }
}

/// What the fake engine holds and what it was sent.
#[derive(Debug, Default)]
pub struct State {
    /// The operations, by id.
    pub ops: HashMap<String, Op>,
    /// `(user_id, client_type, reattachable)` of every ExecutePlan.
    pub executes: Vec<(String, Option<String>, bool)>,
    /// The `traceparent` of each execute, in the same order.
    pub traces: Vec<Option<String>>,
    /// The `traceparent` of every call that names who it acts for, in the order they came.
    pub all_traces: Vec<Option<String>>,
    /// The sessions it holds.
    pub sessions: HashSet<String>,
    /// The engine's own id of each session, made when it is first needed.
    pub server_ids: HashMap<String, String>,
    /// The tags of every ExecutePlan, in order.
    pub tags: Vec<Vec<String>>,
    /// An ExecutePlan of this text is refused with this class.
    pub refuse_text: HashMap<String, String>,
    /// An ExecutePlan of this text is taken, and its answer is lost before the first response.
    pub lose_answer: HashSet<String>,
    /// The most sessions it holds (`None`: no limit); one more is `KRISHIV_SESSION_LIMIT`.
    pub session_limit: Option<usize>,
    /// How long an operation stays with no stream attached: past it, a running one is cancelled and any one is
    /// abandoned, as the engine's maintenance does (`None`: never).
    pub detached_timeout: Option<Duration>,
    /// Who each session is bound to: the act-as user and groups of the call that opened it.
    pub owners: HashMap<String, String>,
    /// The act-as identity (`user|groups`, as sent) of every call.
    pub identities: Vec<String>,
    /// An engine without read-only sessions (0.3.1): it ignores the request header and confirms nothing.
    pub no_read_only: bool,
    /// An engine without no-paths sessions (before 0.4.0): it ignores the request header and confirms nothing.
    pub without_no_paths: bool,
    /// The [`READ_ONLY`] value of every Spark Connect call, as sent.
    pub read_only: Vec<Option<String>>,
    /// The [`NO_PATHS`] value of every Spark Connect call, as sent.
    pub no_paths: Vec<Option<String>>,
    /// The [`ACT_AS_TOKEN`] value of every Spark Connect call, as sent.
    pub assertions: Vec<Option<String>>,
    /// `GetStatus` is refused (an engine error that names no session).
    pub refuse_status: bool,
    /// How many sessions' own ids were made.
    pub made: usize,
    /// Every session released.
    pub released_sessions: Vec<String>,
    /// Every catalog made current.
    pub catalogs: Vec<String>,
    /// The SQL text of every ExecutePlan.
    pub queries: Vec<String>,
    /// The `SQL` relation of every ExecutePlan that sent one, with its parameters.
    pub relations: Vec<crate::proto::Sql>,
    /// The plan of every `ExecutePlan` that carries neither a text nor a catalog call: a table load's.
    pub loads: Vec<Plan>,
    /// Every pipeline command, in order. Each graph gets the id `graph-1`.
    pub pipelines: Vec<PipelineCommand>,
    /// The event messages a `StartRun` sends.
    pub pipeline_events: Vec<String>,
    /// A pipeline command is refused with this class: a definition by its file's path, a `StartRun` (after its
    /// events) by the empty path.
    pub refuse_pipeline: HashMap<String, String>,
    /// The stream of a `StartRun` is cut after its events.
    pub cut_pipeline: bool,
    /// `last_response_id` of every reattach.
    pub reattaches: Vec<Option<String>>,
    /// A reattach after this response id is taken and never answered, as a stalled engine's.
    pub stalled_after: Option<String>,
    /// Every release: `None` for all, else the response id.
    pub releases: Vec<Option<String>>,
    /// The admin service's answers (`GetVersion`, `GetReadiness`; `ListQueries` counts the running operations).
    pub admin: Admin,
    /// The sessions `ListSessions` gives; `KillSession` makes an open one `killed`.
    pub admin_sessions: Vec<AdminSession>,
    /// More queries of `ListQueries`, beside the running operations. The cancel does not know them.
    pub admin_queries: Vec<AdminQuery>,
    /// Called before each answer of `ListQueries`, with how many it has answered: what changes between two lists.
    pub before_queries: Option<fn(&mut State, usize)>,
    /// The cancel of a query is done, and its answer is lost.
    pub cancel_unanswered: bool,
    /// The engine has no route for the cancel of a query.
    pub no_cancel_route: bool,
    /// How many `ListQueries` it has answered.
    pub queries_answered: usize,
    /// The groups `ListResourceGroups` lists, in this order.
    pub resource_groups: Vec<ResourceGroup>,
    /// The admin service never answers `ListSessions`, as a stalled engine's.
    pub stalled_sessions: bool,
}

impl State {
    /// The stream a pipeline command is answered with. As the engine's, it ends without a `ResultComplete`.
    fn pipeline(
        &mut self,
        op: &str,
        own: &str,
        command: PipelineCommand,
    ) -> Vec<Result<ExecutePlanResponse, Status>> {
        let bare = || ExecutePlanResponse {
            result_complete: None,
            server_side_session_id: own.to_owned(),
            ..response(op, "p1", None)
        };
        let mut items = Vec::new();
        let mut path = None;
        if command.create_dataflow_graph.is_some() {
            items.push(Ok(ExecutePlanResponse {
                pipeline_command_result: Some(PipelineCommandResult {
                    create_dataflow_graph_result: Some(CreateDataflowGraphResult {
                        dataflow_graph_id: Some("graph-1".to_owned()),
                    }),
                }),
                ..bare()
            }));
        } else if let Some(file) = &command.define_sql_graph_elements {
            path = file.sql_file_path.clone();
        } else if command.start_run.is_some() {
            path = Some(String::new());
            items.extend(self.pipeline_events.iter().map(|message| {
                Ok(ExecutePlanResponse {
                    pipeline_event_result: Some(PipelineEventResult {
                        event: Some(PipelineEvent {
                            message: Some(message.clone()),
                        }),
                    }),
                    ..bare()
                })
            }));
            if self.cut_pipeline {
                items.push(Err(Status::unavailable("stream cut")));
            }
        }
        if let Some(class) = path.and_then(|path| self.refuse_pipeline.get(&path)) {
            items.push(Err(engine_error(
                class,
                "42000",
                "refused\n== SQL ==\nthe text",
            )));
        }
        self.pipelines.push(command);
        items
    }
}

/// What the fake's admin service answers.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Admin {
    /// `GetVersion`'s `admin_v1_revision`.
    pub revision: i64,
    /// `GetVersion`'s `member_id`.
    pub member_id: String,
    /// `GetReadiness` answers not ready.
    pub not_ready: bool,
    /// The resource group document; `None` is a member started without a group file. Kept as it was sent, where
    /// the engine makes it canonical.
    pub groups: Option<String>,
    /// How many replacements of the document were taken.
    pub group_writes: usize,
}

/// The fake's etag of a group document: it follows the content, as the engine's does.
#[must_use]
pub fn group_etag(document: &str) -> String {
    let mut hasher = std::hash::DefaultHasher::new();
    std::hash::Hash::hash(document, &mut hasher);
    format!("{:016x}", std::hash::Hasher::finish(&hasher))
}

/// An error as the engine's admin service sends it: the class in metadata, no `ErrorInfo`.
fn admin_refusal(code: tonic::Code, class: &'static str) -> Status {
    let mut status = Status::new(code, format!("[{class}] refused"));
    for (key, value) in [
        ("krishiv-error-domain", "krishiv.admin.v1"),
        ("krishiv-error-class", class),
        ("krishiv-sql-state", "55000"),
    ] {
        status
            .metadata_mut()
            .insert(key, tonic::metadata::MetadataValue::from_static(value));
    }
    status
}

impl State {
    /// The engine's own id of the session `id`.
    fn server_id(&mut self, id: &str) -> String {
        let next = format!("server-{}", self.made);
        let made = &mut self.made;
        let own = self.server_ids.entry(id.to_owned()).or_insert_with(|| {
            *made += 1;
            next
        });
        own.clone()
    }

    /// The engine's check of a call that names the session's own id.
    fn observed(&self, id: &str, seen: Option<&String>) -> Result<(), Status> {
        let Some(seen) = seen else { return Ok(()) };
        let class = match self.server_ids.get(id) {
            Some(own) if own == seen => return Ok(()),
            Some(_) => "INVALID_HANDLE.SESSION_CHANGED",
            None if self.released_sessions.iter().any(|r| r == id) => {
                "INVALID_HANDLE.SESSION_CLOSED"
            }
            None => "INVALID_HANDLE.SESSION_NOT_FOUND",
        };
        Err(engine_error(class, "HY000", "another session"))
    }

    /// The engine process ends and starts again: no session and no operation is left.
    pub fn restart(&mut self) {
        self.sessions.clear();
        self.server_ids.clear();
        self.owners.clear();
        self.ops.clear();
    }

    /// The engine's maintenance, run before each call that looks at an operation.
    fn maintain(&mut self) {
        let Some(timeout) = self.detached_timeout else {
            return;
        };
        for op in self.ops.values_mut().filter(|o| !o.released) {
            if op.detached.elapsed() >= timeout {
                if op.state == OPERATION_STATE_RUNNING {
                    op.state = OPERATION_STATE_CANCELLED;
                }
                op.released = true;
            }
        }
    }
}

/// How late `SLOW` answers its first response.
pub const SLOW: Duration = Duration::from_millis(600);

/// The fake engine; clones share its state.
#[derive(Debug, Clone, Default)]
pub struct Fake(Arc<Mutex<State>>);

/// What a read-only session answers for a statement it does not take.
fn not_allowed() -> Status {
    engine_error(
        "KRISHIV_MCP_STATEMENT_NOT_ALLOWED",
        "42501",
        "this statement is of class READ of a path.",
    )
}

/// A status as the engine sends one: `ErrorInfo` with `errorClass`, `sqlState` and `errorId` `err-1`.
#[must_use]
pub fn engine_error(class: &str, sqlstate: &str, message: &str) -> Status {
    let mut metadata = BTreeMap::new();
    metadata.insert("errorClass".to_owned(), class.to_owned());
    metadata.insert("sqlState".to_owned(), sqlstate.to_owned());
    metadata.insert("errorId".to_owned(), "err-1".to_owned());
    let info = ErrorInfo {
        reason: "org.apache.spark.SparkSQLException".to_owned(),
        domain: "org.apache.spark".to_owned(),
        metadata,
    };
    let rpc = RpcStatus {
        code: Code::Internal as i32,
        message: message.to_owned(),
        details: vec![Any {
            type_url: ERROR_INFO_TYPE_URL.to_owned(),
            value: info.encode_to_vec(),
        }],
    };
    Status::with_details(Code::Internal, message, rpc.encode_to_vec().into())
}

/// An error whose parameters are too long for `ErrorInfo`: no `errorClass`; `FetchErrorDetails` of `err-2` has it.
fn long_error() -> Status {
    let info = ErrorInfo {
        metadata: BTreeMap::from([
            ("sqlState".to_owned(), "42703".to_owned()),
            ("errorId".to_owned(), "err-2".to_owned()),
        ]),
        ..ErrorInfo::default()
    };
    let rpc = RpcStatus {
        code: Code::Internal as i32,
        message: "long".to_owned(),
        details: vec![Any {
            type_url: ERROR_INFO_TYPE_URL.to_owned(),
            value: info.encode_to_vec(),
        }],
    };
    Status::with_details(Code::Internal, "long", rpc.encode_to_vec().into())
}

fn response(op: &str, id: &str, rows: Option<i64>) -> ExecutePlanResponse {
    ExecutePlanResponse {
        session_id: "s".to_owned(),
        operation_id: op.to_owned(),
        response_id: id.to_owned(),
        server_side_session_id: "server".to_owned(),
        arrow_batch: rows.map(|row_count| ArrowBatch {
            row_count,
            data: vec![1, 2, 3],
            start_offset: None,
        }),
        result_complete: rows.is_none().then_some(ResultComplete {}),
        sql_command_result: None,
        schema: None,
        ..ExecutePlanResponse::default()
    }
}

/// The act-as identity of a call: `user|groups`.
fn identity(metadata: &MetadataMap) -> Option<String> {
    let one = |name: &str| metadata.get(name).and_then(|v| v.to_str().ok());
    Some(format!("{}|{}", one(ACT_AS_USER)?, one(ACT_AS_GROUPS)?))
}

/// The `traceparent` a call carries.
fn sent_trace<T>(request: &Request<T>) -> Option<String> {
    let sent = request.metadata().get("traceparent")?;
    sent.to_str().ok().map(str::to_owned)
}

impl Fake {
    /// What the engine's layer decides before a call: a call acts for someone, a session belongs to who opened it,
    /// and a released session stays closed (`ReleaseSession` of it is no error).
    fn admit<T>(&self, request: &Request<T>, session: &str, releases: bool) -> Result<(), Status> {
        let Some(identity) = identity(request.metadata()) else {
            return Err(engine_error(
                "KRISHIV_AUTH_IMPERSONATION_DENIED",
                "42501",
                "no act-as metadata",
            ));
        };
        let mut st = self.lock();
        st.identities.push(identity.clone());
        st.all_traces.push(sent_trace(request));
        if !releases && st.released_sessions.iter().any(|s| s == session) {
            return Err(engine_error(
                "INVALID_HANDLE.SESSION_CLOSED",
                "HY000",
                "closed",
            ));
        }
        if st.owners.get(session).is_some_and(|o| *o != identity) {
            return Err(engine_error(
                "INVALID_HANDLE.SESSION_NOT_FOUND",
                "HY000",
                "not found",
            ));
        }
        Ok(())
    }

    /// Binds a session to who opened it.
    fn bind<T>(&self, request: &Request<T>, session: &str) {
        if let Some(identity) = identity(request.metadata()) {
            self.lock()
                .owners
                .entry(session.to_owned())
                .or_insert(identity);
        }
    }

    /// Its state, to read what was sent or to change what it holds.
    pub fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        match self.0.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn execute(&self, r: ExecutePlanRequest) -> Result<Responses, Status> {
        let mut st = self.lock();
        let seen = r.client_observed_server_side_session_id.as_ref();
        st.observed(&r.session_id, seen)?;
        let reattachable = r
            .request_options
            .iter()
            .any(|o| o.reattach_options.as_ref().is_some_and(|a| a.reattachable));
        let user = r
            .user_context
            .as_ref()
            .map(|u| u.user_id.clone())
            .unwrap_or_default();
        st.executes
            .push((user, r.client_type.clone(), reattachable));
        let op = r.operation_id.clone().unwrap_or_default();
        st.maintain();
        if !st.sessions.contains(&r.session_id)
            && st.session_limit.is_some_and(|n| st.sessions.len() >= n)
        {
            return Err(engine_error("KRISHIV_SESSION_LIMIT", "53000", "too many"));
        }
        st.sessions.insert(r.session_id.clone());
        let own = st.server_id(&r.session_id);
        let plan = r.plan.unwrap_or_default();
        if let Some(command) = plan
            .command
            .as_ref()
            .and_then(|c| c.pipeline_command.clone())
        {
            let items = st.pipeline(&op, &own, command);
            return Ok(Box::pin(tokio_stream::iter(items)));
        }
        let command = plan.command.as_ref().and_then(|c| c.sql_command.as_ref());
        let is_command = command.is_some();
        let root = command
            .and_then(|c| c.input.clone())
            .or_else(|| plan.root.clone())
            .unwrap_or_default();
        let load = !is_command && root.sql.is_none() && root.catalog.is_none();
        let query = match &root.sql {
            Some(sql) => sql.query.clone(),
            None => format!("{plan:?}"),
        };
        if let Some(known) = st.ops.get_mut(&op) {
            if known.released {
                return Err(engine_error(
                    "INVALID_HANDLE.OPERATION_ABANDONED",
                    "HY000",
                    "abandoned",
                ));
            }
            // The engine runs a command's operation id once, whatever a repeat says.
            if is_command || query != known.text {
                return Err(engine_error(
                    "INVALID_HANDLE.OPERATION_ALREADY_EXISTS",
                    "HY000",
                    "exists",
                ));
            }
            let items = known.items(0);
            return Ok(self.stream(op, 0, items, false));
        }
        if let Some(set) = root.catalog.and_then(|c| c.set_current_catalog) {
            let refused = set.catalog_name == "readonly";
            st.catalogs.push(set.catalog_name);
            if refused {
                return Err(not_allowed());
            }
            return Ok(Box::pin(tokio_stream::iter([Ok(response(
                &op, "c1", None,
            ))])));
        }
        if let Some(sql) = &root.sql {
            st.relations.push(sql.clone());
        }
        let sql = root.sql;
        if load {
            st.loads.push(plan);
        } else {
            st.queries.push(query.clone());
            st.tags.push(r.tags);
        }
        if let Some(class) = st.refuse_text.get(&query) {
            return Err(engine_error(class, "HY000", "refused\n== SQL ==\nthe text"));
        }
        match query.as_str() {
            "SELEX 1" | "USE SCHEMA `refused`" => {
                return Err(engine_error(
                    "PARSE_SYNTAX_ERROR",
                    "42601",
                    "syntax error at 'SELEX'",
                ));
            }
            "READ PATH" | "USE `readonly`.`sales`" | "USE SCHEMA `readonly`" => {
                return Err(not_allowed());
            }
            "USE `lake`.`sales`" | "USE SCHEMA `unsupported`" => {
                return Err(engine_error(
                    "KRISHIV_UNSUPPORTED_FEATURE",
                    "0A000",
                    "USE of a namespace in the declared catalog `lake` is not supported.",
                ));
            }
            "WRITE PATH" => {
                return Err(engine_error(
                    "KRISHIV_SESSION_MODE_NOT_ALLOWED",
                    "42501",
                    "The session mode no-paths does not allow a read or write by path.",
                ));
            }
            "WRITE OWN FILES" => {
                return Err(engine_error(
                    "KRISHIV_INSUFFICIENT_PERMISSIONS",
                    "42501",
                    "The principal `p` lacks the MODIFY privilege on path 'file:/srv/warehouse/mine'.",
                ));
            }
            "LONG ERROR" => return Err(long_error()),
            "NO INFO" => return Err(Status::unavailable("connection reset")),
            _ => {}
        }
        let mut responses = vec![
            response(&op, "r1", Some(2)),
            response(&op, "r2", Some(3)),
            response(&op, "r3", None),
        ];
        if is_command {
            let relation = Relation {
                // A query is only analyzed and comes back; a command's rows are an arm the client skips.
                sql: sql.filter(|_| query.starts_with("SELECT")),
                ..Relation::default()
            };
            let mut first = response(&op, "r1", None);
            first.result_complete = None;
            first.sql_command_result = Some(SqlCommandResult {
                relation: Some(relation),
            });
            responses = vec![first, response(&op, "r2", None)];
        }
        for response in &mut responses {
            response.server_side_session_id.clone_from(&own);
        }
        if query == "BIG"
            && let Some(batch) = responses.first_mut().and_then(|r| r.arrow_batch.as_mut())
        {
            batch.data = vec![7; 5 << 20];
        }
        let (state, error) = match query.as_str() {
            "RUNNING" | "SLOW" => (OPERATION_STATE_RUNNING, None),
            "FAIL LATER" => (
                OPERATION_STATE_FAILED,
                Some(("DIVIDE_BY_ZERO".to_owned(), "22012".to_owned())),
            ),
            "CANCELLED LATE" => (
                OPERATION_STATE_FAILED,
                Some(("OPERATION_CANCELED".to_owned(), "HY008".to_owned())),
            ),
            _ => (OPERATION_STATE_SUCCEEDED, None),
        };
        st.ops.insert(
            op,
            Op {
                text: query.clone(),
                responses: responses.clone(),
                state,
                released: false,
                error,
                session: r.session_id,
                detached: Instant::now(),
                retry_buffer: None,
                first: 0,
                open: false,
            },
        );
        if st.lose_answer.contains(&query) {
            return Err(Status::unavailable("the answer was lost"));
        }
        let items: Vec<Result<ExecutePlanResponse, Status>> = if query == "CUT" {
            vec![
                Ok(responses[0].clone()),
                Err(Status::unavailable("stream cut")),
            ]
        } else {
            responses.into_iter().map(Ok).collect()
        };
        Ok(Box::pin(tokio_stream::iter(items)))
    }

    /// Whether the call of `method` just taken is a reattach after [`State::stalled_after`].
    fn stalled(&self, method: &str) -> bool {
        let st = self.lock();
        method == "reattach"
            && st.stalled_after.is_some()
            && st.reattaches.last() == Some(&st.stalled_after)
    }

    fn reattach(&self, r: ReattachExecuteRequest) -> Result<Responses, Status> {
        let mut st = self.lock();
        st.maintain();
        let seen = r.client_observed_server_side_session_id.as_ref();
        st.observed(&r.session_id, seen)?;
        st.reattaches.push(r.last_response_id.clone());
        let Some(op) = st.ops.get_mut(&r.operation_id).filter(|o| !o.released) else {
            return Err(engine_error(
                "INVALID_HANDLE.OPERATION_NOT_FOUND",
                "HY000",
                "not found",
            ));
        };
        let from = match &r.last_response_id {
            None => 0,
            Some(id) => match op.responses.iter().position(|x| &x.response_id == id) {
                Some(i) => i + 1,
                None => {
                    return Err(engine_error(
                        "INVALID_CURSOR.POSITION_NOT_FOUND",
                        "HY109",
                        "never sent",
                    ));
                }
            },
        };
        let items = op.items(from);
        let open = op.open && op.state == OPERATION_STATE_RUNNING;
        drop(st);
        Ok(self.stream(r.operation_id, from, items, open))
    }

    /// `items`, the responses of `op` from `from` on: each one taken from the stream is consumed
    /// ([`Op::consumed`]). An `open` stream then waits, never ending.
    fn stream(
        &self,
        op: String,
        from: usize,
        items: Vec<Result<ExecutePlanResponse, Status>>,
        open: bool,
    ) -> Responses {
        use tokio_stream::StreamExt as _;
        let fake = self.clone();
        let sent = tokio_stream::iter(items.into_iter().enumerate()).map(move |(k, item)| {
            if item.is_ok()
                && let Some(o) = fake.lock().ops.get_mut(&op)
            {
                o.consumed(from + k);
            }
            item
        });
        if open {
            Box::pin(sent.chain(tokio_stream::pending()))
        } else {
            Box::pin(sent)
        }
    }
}

macro_rules! unary_svc {
    ($name:ident, $req:ty, $resp:ty, $body:expr) => {
        struct $name(Fake);
        impl UnaryService<$req> for $name {
            type Response = $resp;
            type Future = BoxFuture<Result<Response<$resp>, Status>>;
            fn call(&mut self, request: Request<$req>) -> Self::Future {
                let fake = self.0.clone();
                let f: fn(&Fake, $req) -> Result<$resp, Status> = $body;
                let releases = std::any::type_name::<$req>().ends_with("ReleaseSessionRequest");
                let opens = std::any::type_name::<$req>()
                    .ends_with("ConfigRequest")
                    .then(|| request.get_ref().session_id.clone())
                    .zip(identity(request.metadata()));
                let answer = fake
                    .admit(&request, &request.get_ref().session_id, releases)
                    .and_then(|()| f(&fake, request.into_inner()))
                    .map(Response::new);
                if let (Some((session, owner)), Ok(_)) = (opens, &answer) {
                    fake.lock().owners.entry(session).or_insert(owner);
                }
                Box::pin(async move { answer })
            }
        }
    };
}

macro_rules! stream_svc {
    ($name:ident, $req:ty, $method:ident) => {
        struct $name(Fake);
        impl ServerStreamingService<$req> for $name {
            type Response = ExecutePlanResponse;
            type ResponseStream = Responses;
            type Future = BoxFuture<Result<Response<Responses>, Status>>;
            fn call(&mut self, request: Request<$req>) -> Self::Future {
                let answer = self
                    .0
                    .admit(&request, &request.get_ref().session_id, false)
                    .and_then(|()| self.0.$method(request.into_inner()))
                    .map(Response::new);
                let stalled = self.0.stalled(stringify!($method));
                Box::pin(async move {
                    if stalled {
                        std::future::pending::<()>().await;
                    }
                    answer
                })
            }
        }
    };
}

/// Cancels and removes a `SLOW` operation whose call is dropped before its first response, as the engine's
/// registration does.
struct Registered(Fake, Option<String>);

impl Drop for Registered {
    fn drop(&mut self) {
        if let Some(id) = self.1.take()
            && let Some(op) = self.0.lock().ops.get_mut(&id)
        {
            op.state = OPERATION_STATE_CANCELLED;
            op.released = true;
        }
    }
}

struct ExecuteSvc(Fake);
impl ServerStreamingService<ExecutePlanRequest> for ExecuteSvc {
    type Response = ExecutePlanResponse;
    type ResponseStream = Responses;
    type Future = BoxFuture<Result<Response<Responses>, Status>>;
    fn call(&mut self, request: Request<ExecutePlanRequest>) -> Self::Future {
        let fake = self.0.clone();
        let admitted = fake.admit(&request, &request.get_ref().session_id, false);
        if admitted.is_ok() {
            fake.bind(&request, &request.get_ref().session_id);
            fake.lock().traces.push(sent_trace(&request));
        }
        let request = request.into_inner();
        let slow = request
            .plan
            .as_ref()
            .and_then(|p| p.root.as_ref())
            .and_then(|r| r.sql.as_ref())
            .is_some_and(|s| s.query == "SLOW");
        let op = request.operation_id.clone();
        Box::pin(async move {
            let answer = admitted
                .and_then(|()| fake.execute(request))
                .map(Response::new);
            if slow && answer.is_ok() {
                let mut registered = Registered(fake, op);
                tokio::time::sleep(SLOW).await;
                registered.1 = None;
            }
            answer
        })
    }
}

stream_svc!(ReattachSvc, ReattachExecuteRequest, reattach);
unary_svc!(
    ReleaseSvc,
    ReleaseExecuteRequest,
    ReleaseExecuteResponse,
    |fake, r| {
        let mut st = fake.lock();
        st.observed(
            &r.session_id,
            r.client_observed_server_side_session_id.as_ref(),
        )?;
        st.releases
            .push(r.release_until.as_ref().map(|u| u.response_id.clone()));
        if r.release_all.is_some()
            && let Some(op) = st.ops.get_mut(&r.operation_id)
        {
            op.released = true;
        }
        Ok(ReleaseExecuteResponse {
            session_id: r.session_id,
            operation_id: Some(r.operation_id),
        })
    }
);
unary_svc!(
    InterruptSvc,
    InterruptRequest,
    InterruptResponse,
    |fake, r| {
        let mut st = fake.lock();
        st.observed(
            &r.session_id,
            r.client_observed_server_side_session_id.as_ref(),
        )?;
        let Some(id) = r.operation_id else {
            return Err(Status::invalid_argument("no operation id"));
        };
        let mut interrupted_ids = Vec::new();
        if let Some(op) = st
            .ops
            .get_mut(&id)
            .filter(|o| o.state == OPERATION_STATE_RUNNING)
        {
            op.state = OPERATION_STATE_CANCELLED;
            interrupted_ids.push(id);
        }
        Ok(InterruptResponse {
            session_id: r.session_id,
            interrupted_ids,
        })
    }
);
unary_svc!(
    SessionSvc,
    ReleaseSessionRequest,
    ReleaseSessionResponse,
    |fake, r| {
        let mut st = fake.lock();
        st.sessions.remove(&r.session_id);
        st.ops.retain(|_, op| op.session != r.session_id);
        st.released_sessions.push(r.session_id.clone());
        let own = st.server_ids.remove(&r.session_id);
        Ok(ReleaseSessionResponse {
            session_id: r.session_id,
            server_side_session_id: own.unwrap_or_default(),
        })
    }
);
unary_svc!(ConfigSvc, ConfigRequest, ConfigResponse, |fake, r| {
    let mut st = fake.lock();
    st.observed(
        &r.session_id,
        r.client_observed_server_side_session_id.as_ref(),
    )?;
    if !st.sessions.contains(&r.session_id)
        && st.session_limit.is_some_and(|n| st.sessions.len() >= n)
    {
        return Err(engine_error("KRISHIV_SESSION_LIMIT", "53000", "too many"));
    }
    st.sessions.insert(r.session_id.clone());
    let server_side_session_id = st.server_id(&r.session_id);
    Ok(ConfigResponse {
        session_id: r.session_id,
        server_side_session_id,
    })
});
unary_svc!(StatusSvc, GetStatusRequest, GetStatusResponse, |fake, r| {
    let mut st = fake.lock();
    if st.refuse_status {
        return Err(engine_error(
            "KRISHIV_AUTH_IMPERSONATION_DENIED",
            "42501",
            "refused",
        ));
    }
    st.observed(
        &r.session_id,
        r.client_observed_server_side_session_id.as_ref(),
    )?;
    st.maintain();
    let ids = r
        .operation_status
        .map(|s| s.operation_ids)
        .unwrap_or_default();
    let operation_statuses = ids
        .into_iter()
        .map(|id| {
            let state = st.ops.get(&id).map_or(1, |o| o.state);
            OperationStatus {
                operation_id: id,
                state,
            }
        })
        .collect();
    Ok(GetStatusResponse {
        session_id: r.session_id,
        operation_statuses,
    })
});
unary_svc!(
    DetailsSvc,
    FetchErrorDetailsRequest,
    FetchErrorDetailsResponse,
    |_, r| {
        let error_class = match r.error_id.as_str() {
            "err-1" => None,
            "err-2" => Some("UNRESOLVED_COLUMN.WITH_SUGGESTION".to_owned()),
            _ => return Ok(FetchErrorDetailsResponse::default()),
        };
        Ok(FetchErrorDetailsResponse {
            root_error_idx: Some(0),
            errors: vec![ErrorDetails {
                spark_throwable: Some(SparkThrowable {
                    error_class,
                    query_contexts: vec![
                        QueryContext {
                            object_type: "VIEW".to_owned(),
                            start_index: 70,
                            stop_index: 74,
                            context_type: 0,
                        },
                        QueryContext {
                            object_type: String::new(),
                            start_index: 0,
                            stop_index: 4,
                            context_type: 0,
                        },
                    ],
                }),
            }],
        })
    }
);

struct VersionSvc(Fake);
impl UnaryService<GetVersionRequest> for VersionSvc {
    type Response = GetVersionResponse;
    type Future = BoxFuture<Result<Response<GetVersionResponse>, Status>>;
    fn call(&mut self, _request: Request<GetVersionRequest>) -> Self::Future {
        let admin = self.0.lock().admin.clone();
        Box::pin(async move {
            Ok(Response::new(GetVersionResponse {
                version: "0.3.1".into(),
                admin_v1_revision: admin.revision,
                preview: true,
                member_id: admin.member_id,
            }))
        })
    }
}

struct ReadinessSvc(Fake);
impl UnaryService<GetReadinessRequest> for ReadinessSvc {
    type Response = GetReadinessResponse;
    type Future = BoxFuture<Result<Response<GetReadinessResponse>, Status>>;
    fn call(&mut self, _request: Request<GetReadinessRequest>) -> Self::Future {
        let ready = !self.0.lock().admin.not_ready;
        Box::pin(async move { Ok(Response::new(GetReadinessResponse { ready })) })
    }
}

struct QueriesSvc(Fake);
impl UnaryService<ListQueriesRequest> for QueriesSvc {
    type Response = ListQueriesResponse;
    type Future = BoxFuture<Result<Response<ListQueriesResponse>, Status>>;
    fn call(&mut self, request: Request<ListQueriesRequest>) -> Self::Future {
        let page = usize::try_from(request.get_ref().page_size).unwrap_or(0);
        let mut state = self.0.lock();
        state.maintain();
        if let Some(change) = state.before_queries {
            let answered = state.queries_answered;
            change(&mut state, answered);
        }
        state.queries_answered += 1;
        let mut running: Vec<AdminQuery> = state
            .ops
            .iter()
            .filter(|(_, o)| o.state == OPERATION_STATE_RUNNING)
            .map(|(id, o)| AdminQuery {
                query_id: id.clone(),
                session_id: o.session.clone(),
                // An owner is `user|groups`; the engine lists the user.
                principal: state.owners.get(&o.session).map_or_else(String::new, |of| {
                    of.split('|').next().unwrap_or_default().to_owned()
                }),
                state: "running".to_owned(),
                text: o.text.clone(),
                ..Default::default()
            })
            .chain(state.admin_queries.iter().cloned())
            .collect();
        running.sort_by(|a, b| a.query_id.cmp(&b.query_id));
        let from: usize = request.get_ref().page_token.parse().unwrap_or(0);
        let next = from.saturating_add(page);
        let next_page_token = if next < running.len() {
            next.to_string()
        } else {
            String::new()
        };
        let queries = running.into_iter().skip(from).take(page).collect();
        Box::pin(async move {
            Ok(Response::new(ListQueriesResponse {
                queries,
                next_page_token,
            }))
        })
    }
}

/// The sessions on a page of the fake's `ListSessions`: few, so a test sees more than one page.
const FAKE_SESSIONS_PAGE: usize = 2;

struct SessionsSvc(Fake);
impl UnaryService<ListSessionsRequest> for SessionsSvc {
    type Response = ListSessionsResponse;
    type Future = BoxFuture<Result<Response<ListSessionsResponse>, Status>>;
    fn call(&mut self, request: Request<ListSessionsRequest>) -> Self::Future {
        let from: usize = request.get_ref().page_token.parse().unwrap_or(0);
        let state = self.0.lock();
        let stalled = state.stalled_sessions;
        let sessions: Vec<AdminSession> = state
            .admin_sessions
            .iter()
            .skip(from)
            .take(FAKE_SESSIONS_PAGE)
            .cloned()
            .collect();
        let next = from + sessions.len();
        let next_page_token = if next < state.admin_sessions.len() {
            next.to_string()
        } else {
            String::new()
        };
        Box::pin(async move {
            if stalled {
                std::future::pending::<()>().await;
            }
            Ok(Response::new(ListSessionsResponse {
                sessions,
                next_page_token,
            }))
        })
    }
}

struct ListGroupsSvc(Fake);
impl UnaryService<ListResourceGroupsRequest> for ListGroupsSvc {
    type Response = ListResourceGroupsResponse;
    type Future = BoxFuture<Result<Response<ListResourceGroupsResponse>, Status>>;
    fn call(&mut self, request: Request<ListResourceGroupsRequest>) -> Self::Future {
        let token = &request.get_ref().page_token;
        let from = if token.is_empty() {
            Some(0)
        } else {
            token.parse::<usize>().ok()
        };
        let state = self.0.lock();
        let answer = match from.filter(|from| *from <= state.resource_groups.len()) {
            None => Err(engine_error(
                crate::admin::INVALID_REQUEST,
                "22023",
                "The page token is not valid.",
            )),
            Some(from) => {
                let groups: Vec<ResourceGroup> = state
                    .resource_groups
                    .iter()
                    .skip(from)
                    .take(FAKE_SESSIONS_PAGE)
                    .cloned()
                    .collect();
                let next = from + groups.len();
                let next_page_token = if next < state.resource_groups.len() {
                    next.to_string()
                } else {
                    String::new()
                };
                Ok(Response::new(ListResourceGroupsResponse {
                    groups,
                    next_page_token,
                }))
            }
        };
        Box::pin(async move { answer })
    }
}

struct GroupsSvc(Fake);
impl UnaryService<GetResourceGroupConfigRequest> for GroupsSvc {
    type Response = GetResourceGroupConfigResponse;
    type Future = BoxFuture<Result<Response<GetResourceGroupConfigResponse>, Status>>;
    fn call(&mut self, _request: Request<GetResourceGroupConfigRequest>) -> Self::Future {
        let document = self.0.lock().admin.groups.clone();
        let file_etag = document.as_deref().map(group_etag).unwrap_or_default();
        let document = document.unwrap_or_default();
        let etag = group_etag(&document);
        Box::pin(async move {
            Ok(Response::new(GetResourceGroupConfigResponse {
                document,
                etag,
                file_etag,
            }))
        })
    }
}

/// The console's cancel of a query, `/api/internal/queries/<id>/cancel?session=<session>`.
#[derive(Clone)]
struct CancelRoute(Fake);

impl NamedService for CancelRoute {
    // A service is served under `/<name>/`: here the route's own prefix.
    const NAME: &'static str = "api/internal/queries";
}

impl CancelRoute {
    fn answer(&self, uri: &http::Uri) -> (http::StatusCode, &'static str) {
        const NOT_THERE: (http::StatusCode, &str) =
            (http::StatusCode::NOT_FOUND, r#"{"error":"not_running"}"#);
        let mut state = self.0.lock();
        if state.no_cancel_route {
            // What the engine's gRPC server answers for a path it does not serve, but for its `grpc-status`.
            return (http::StatusCode::OK, "");
        }
        let id = uri.path().rsplit('/').nth(1).unwrap_or_default();
        let session = uri.query().and_then(|q| q.strip_prefix("session="));
        let unanswered = state.cancel_unanswered;
        match state.ops.get_mut(id) {
            Some(op)
                if op.state == OPERATION_STATE_RUNNING && Some(op.session.as_str()) == session =>
            {
                op.state = OPERATION_STATE_CANCELLED;
                if unanswered {
                    (http::StatusCode::BAD_GATEWAY, "the answer is lost")
                } else {
                    (http::StatusCode::OK, r#"{"cancelled":true}"#)
                }
            }
            _ => NOT_THERE,
        }
    }
}

impl tower_service::Service<http::Request<Body>> for CancelRoute {
    type Response = http::Response<Body>;
    type Error = Infallible;
    type Future = BoxFuture<Result<http::Response<Body>, Infallible>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: http::Request<Body>) -> Self::Future {
        let (status, body) = self.answer(req.uri());
        let mut answer = http::Response::new(Body::new(body.to_owned()));
        *answer.status_mut() = status;
        Box::pin(async move { Ok(answer) })
    }
}

struct KillSvc(Fake);
impl UnaryService<KillSessionRequest> for KillSvc {
    type Response = KillSessionResponse;
    type Future = BoxFuture<Result<Response<KillSessionResponse>, Status>>;
    fn call(&mut self, request: Request<KillSessionRequest>) -> Self::Future {
        let id = &request.get_ref().session_id;
        let mut state = self.0.lock();
        let answer = match state
            .admin_sessions
            .iter_mut()
            .find(|s| s.session_id == *id)
        {
            Some(session) => {
                "killed".clone_into(&mut session.state);
                Ok(Response::new(KillSessionResponse {
                    queries_cancelled: 0,
                }))
            }
            None => Err(engine_error(
                "INVALID_HANDLE.SESSION_NOT_FOUND",
                "HY000",
                "The handle is invalid. Session not found.",
            )),
        };
        Box::pin(async move { answer })
    }
}

struct ReplaceGroupsSvc(Fake);
impl UnaryService<ReplaceResourceGroupConfigRequest> for ReplaceGroupsSvc {
    type Response = ReplaceResourceGroupConfigResponse;
    type Future = BoxFuture<Result<Response<ReplaceResourceGroupConfigResponse>, Status>>;
    fn call(&mut self, request: Request<ReplaceResourceGroupConfigRequest>) -> Self::Future {
        let request = request.into_inner();
        let admin = &mut self.0.lock().admin;
        let answer = match &mut admin.groups {
            None => Err(admin_refusal(
                tonic::Code::FailedPrecondition,
                crate::admin::GROUPS_READ_ONLY,
            )),
            Some(held) if group_etag(held) != request.etag => Err(admin_refusal(
                tonic::Code::FailedPrecondition,
                crate::admin::PRECONDITION_FAILED,
            )),
            Some(held) => {
                *held = request.document;
                admin.group_writes += 1;
                Ok(Response::new(ReplaceResourceGroupConfigResponse {
                    etag: group_etag(held),
                }))
            }
        };
        Box::pin(async move { answer })
    }
}

/// The fake's admin service: the same dispatch by method name, under `krishiv.admin.v1.AdminService`.
#[derive(Clone)]
struct AdminService(Fake);

impl NamedService for AdminService {
    const NAME: &'static str = "krishiv.admin.v1.AdminService";
}

impl tower_service::Service<http::Request<Body>> for AdminService {
    type Response = http::Response<Body>;
    type Error = Infallible;
    type Future = BoxFuture<Result<http::Response<Body>, Infallible>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, req: http::Request<Body>) -> Self::Future {
        self.0.call(req)
    }
}

impl NamedService for Fake {
    const NAME: &'static str = "spark.connect.SparkConnectService";
}

impl tower_service::Service<http::Request<Body>> for Fake {
    type Response = http::Response<Body>;
    type Error = Infallible;
    type Future = BoxFuture<Result<http::Response<Body>, Infallible>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: http::Request<Body>) -> Self::Future {
        let fake = self.clone();
        Box::pin(async move {
            let method = req
                .uri()
                .path()
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_owned();
            // As the engine's layer: every answer to a request whose header was applied carries the confirmation.
            let connect = req.uri().path().starts_with("/spark.connect.");
            let (read_only, no_paths) = (sent(&req, READ_ONLY), sent(&req, NO_PATHS));
            let assertion = sent(&req, ACT_AS_TOKEN);
            let applied = if connect {
                let mut state = fake.lock();
                let on = |v: &Option<String>| v.as_deref() == Some("true");
                // As the engine: a call that asks for both only reads.
                let applied = if on(&read_only) {
                    (!state.no_read_only).then_some(READ_ONLY)
                } else {
                    (on(&no_paths) && !state.without_no_paths).then_some(NO_PATHS)
                };
                state.read_only.push(read_only);
                state.no_paths.push(no_paths);
                state.assertions.push(assertion);
                applied
            } else {
                None
            };
            let mut answer = match method.as_str() {
                "ExecutePlan" => {
                    Grpc::new(ProstCodec::default())
                        .server_streaming(ExecuteSvc(fake), req)
                        .await
                }
                "ReattachExecute" => {
                    Grpc::new(ProstCodec::default())
                        .server_streaming(ReattachSvc(fake), req)
                        .await
                }
                "ReleaseExecute" => {
                    Grpc::new(ProstCodec::default())
                        .unary(ReleaseSvc(fake), req)
                        .await
                }
                "Interrupt" => {
                    Grpc::new(ProstCodec::default())
                        .unary(InterruptSvc(fake), req)
                        .await
                }
                "GetStatus" => {
                    Grpc::new(ProstCodec::default())
                        .unary(StatusSvc(fake), req)
                        .await
                }
                "ReleaseSession" => {
                    Grpc::new(ProstCodec::default())
                        .unary(SessionSvc(fake), req)
                        .await
                }
                "Config" => {
                    Grpc::new(ProstCodec::default())
                        .unary(ConfigSvc(fake), req)
                        .await
                }
                "FetchErrorDetails" => {
                    Grpc::new(ProstCodec::default())
                        .unary(DetailsSvc(fake), req)
                        .await
                }
                "GetVersion" => {
                    Grpc::new(ProstCodec::default())
                        .unary(VersionSvc(fake), req)
                        .await
                }
                "GetReadiness" => {
                    Grpc::new(ProstCodec::default())
                        .unary(ReadinessSvc(fake), req)
                        .await
                }
                "ListQueries" => {
                    Grpc::new(ProstCodec::default())
                        .unary(QueriesSvc(fake), req)
                        .await
                }
                "ListSessions" => {
                    Grpc::new(ProstCodec::default())
                        .unary(SessionsSvc(fake), req)
                        .await
                }
                "ListResourceGroups" => {
                    Grpc::new(ProstCodec::default())
                        .unary(ListGroupsSvc(fake), req)
                        .await
                }
                "KillSession" => {
                    Grpc::new(ProstCodec::default())
                        .unary(KillSvc(fake), req)
                        .await
                }
                "GetResourceGroupConfig" => {
                    Grpc::new(ProstCodec::default())
                        .unary(GroupsSvc(fake), req)
                        .await
                }
                "ReplaceResourceGroupConfig" => {
                    Grpc::new(ProstCodec::default())
                        .unary(ReplaceGroupsSvc(fake), req)
                        .await
                }
                _ => Status::unimplemented(method).into_http(),
            };
            if let Some(applied) = applied {
                answer
                    .headers_mut()
                    .insert(applied, http::HeaderValue::from_static(APPLIED));
            }
            Ok(answer)
        })
    }
}

/// Serves a fresh fake on a loopback port over TLS: `chain_pem` and `key_pem` its server certificate, and client
/// certificates required under `client_ca_pem`. The server runs until the runtime ends.
///
/// # Errors
/// The port could not be bound, or the TLS material was refused.
pub async fn serve_tls(
    chain_pem: &str,
    key_pem: &str,
    client_ca_pem: &str,
) -> std::io::Result<(Fake, SocketAddr)> {
    use tonic::transport::{Certificate, Identity, ServerTlsConfig};
    let fake = Fake::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let tls = ServerTlsConfig::new()
        .identity(Identity::from_pem(chain_pem, key_pem))
        .client_ca_root(Certificate::from_pem(client_ca_pem));
    let mut builder = tonic::transport::Server::builder()
        .tls_config(tls)
        .map_err(std::io::Error::other)?;
    let svc = fake.clone();
    tokio::spawn(async move {
        builder
            .add_service(AdminService(svc.clone()))
            .add_service(CancelRoute(svc.clone()))
            .add_service(svc)
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
            .await
    });
    Ok((fake, address))
}

/// Serves a fresh fake on a loopback port; the server runs until the runtime ends.
///
/// # Errors
/// The port could not be bound.
pub async fn serve() -> std::io::Result<(Fake, SocketAddr)> {
    let fake = Fake::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let svc = fake.clone();
    tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(AdminService(svc.clone()))
            .add_service(CancelRoute(svc.clone()))
            .add_service(svc)
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
            .await
    });
    Ok((fake, address))
}

/// The header `name` of `request`, as sent.
fn sent<B>(request: &http::Request<B>, name: &str) -> Option<String> {
    let value = request.headers().get(name)?;
    value.to_str().ok().map(str::to_owned)
}
