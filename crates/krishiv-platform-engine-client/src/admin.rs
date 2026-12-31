// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The member's admin service (`krishiv.admin.v1`, gRPC on the engine's admin port), for the compute manager: the
//! readiness probe's two calls (`GetReadiness`, `/readyz`'s answer; `GetVersion`), the idle stop's `ListQueries`,
//! the limits' `GetResourceGroupConfig` and `ReplaceResourceGroupConfig`, the agent sweeper's and the sessions list's
//! `ListSessions` and `KillSession`, and the workload view's `ListResourceGroups`,
//! and the runs of pipelines (`GetPipeline`, `RunPipeline`, `GetPipelineRun`, `ListPipelineRuns`, `StopPipeline`,
//! `ResumePipeline`). The cancel of one query is the engine's console route on the same port, as `CancelQuery` takes no
//! session and a query id is unique only within one. The channel and its TLS are the statement path's ([`TlsMaterial`]: `platformd`'s program
//! certificate presented, the member's server certificate checked under the install root and the member's own
//! name). No act-as metadata: the program certificate calls as itself.

use http::uri::PathAndQuery;
use http_body_util::{BodyExt as _, Limited};
use tonic::body::Body;
use tonic::client::Grpc;
use tonic::transport::Channel;
use tower_service::Service as _;

use krishiv_platform_types::log::Cause;

use crate::client::{CallError, EngineError, MAX_RESPONSE, TlsMaterial, endpoint, no_value};
use crate::codec::ProstCodec;
use crate::proto::{
    AdminQuery, AdminSession, GetPipelineRequest, GetPipelineResponse, GetPipelineRunRequest,
    GetPipelineRunResponse, GetReadinessRequest, GetReadinessResponse,
    GetResourceGroupConfigRequest, GetResourceGroupConfigResponse, GetVersionRequest,
    GetVersionResponse, KillSessionRequest, KillSessionResponse, ListPipelineRunsRequest,
    ListPipelineRunsResponse, ListQueriesRequest, ListQueriesResponse, ListResourceGroupsRequest,
    ListResourceGroupsResponse, ListSessionsRequest, ListSessionsResponse, MEMBER_ID_REVISION,
    PIPELINES_REVISION, Pipeline, PipelineRun, PipelineStateRequest, PipelineStateResponse,
    ReplaceResourceGroupConfigRequest, ReplaceResourceGroupConfigResponse, RunPipelineRequest,
    RunPipelineResponse,
};

const SERVICE: &str = "/krishiv.admin.v1.AdminService/";

/// The engine console's queries; one is cancelled at `<id>/cancel?session=<session>`.
const QUERIES_PATH: &str = "/api/internal/queries/";
/// The error of a cancel of a query that the session does not run (any more).
const NOT_RUNNING: &str = "not_running";
/// The longest answer of a cancel that is read.
const CANCEL_ANSWER: usize = 64 << 10;
/// The page size of [`AdminClient::queries`].
const QUERIES_PAGE: i32 = 1_000;
/// The page size of `ListQueries`: one query is enough to say the member is busy.
const BUSY_PAGE: i32 = 1;

/// The page size of `ListSessions`, the most the engine gives.
const SESSIONS_PAGE: i32 = 1_000;

/// What the engine answers for a session it does not hold.
const NO_SESSION: &str = "INVALID_HANDLE.SESSION_NOT_FOUND";

/// What the engine answers for a pipeline or a run it does not have, or that the caller may not see.
pub const NO_PIPELINE: &str = "KRISHIV_PIPELINE_NOT_FOUND";

/// The class of a request the admin service cannot read: of a list, a page token it did not write.
pub const INVALID_REQUEST: &str = "KRISHIV_ADMIN_INVALID_REQUEST";

/// The state of a session that can still run statements.
const OPEN: &str = "open";

/// The class of a replace whose etag is no longer the one in force, or whose file was edited since it was loaded:
/// read again. An edited file keeps refusing until it is loaded ([`GroupConfig::file_etag`] tells).
pub const PRECONDITION_FAILED: &str = "KRISHIV_ADMIN_PRECONDITION_FAILED";

/// The class of a replace on a member started without a group file, or with one it cannot write. Trying again does
/// not help.
pub const GROUPS_READ_ONLY: &str = "KRISHIV_RESOURCE_GROUP_CONFIG_READ_ONLY";

/// The `krishiv-error-domain` of an error the admin service itself answered.
const ERROR_DOMAIN: &str = "krishiv.admin.v1";

/// An admin call's error. The admin service sends its class in metadata (`krishiv-error-*`), not in the
/// `ErrorInfo` of Spark Connect's errors; a status without its domain is no answer of it.
fn refused(status: tonic::Status) -> CallError {
    let sent = |key: &str| {
        let value = status.metadata().get(key)?.to_str().ok()?;
        Some(value.to_owned())
    };
    if sent("krishiv-error-domain").as_deref() != Some(ERROR_DOMAIN) {
        return status.into();
    }
    CallError::Engine(EngineError {
        code: status.code(),
        class: sent("krishiv-error-class"),
        sqlstate: sent("krishiv-sql-state"),
        error_id: None,
        message: status.message().to_owned(),
    })
}

/// `text` as one part of a path or of a query string.
fn encoded(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The answer of a call about a pipeline, or `None` where the engine has no such pipeline or run.
fn there<T>(answer: Result<T, CallError>) -> Result<Option<T>, CallError> {
    match answer {
        Ok(answer) => Ok(Some(answer)),
        Err(CallError::Engine(e)) if e.is(NO_PIPELINE) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The member's resource groups, as `GetResourceGroupConfig` answers them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupConfig {
    /// The document in force, in the engine's canonical form; empty when the member has no group file.
    pub document: String,
    /// Follows the content of `document`: what [`AdminClient::replace_resource_groups`] takes.
    pub etag: String,
    /// The same of the file on disk; another value than `etag` when the file was edited since it was loaded, empty
    /// when it cannot be read.
    pub file_etag: String,
}

/// What `GetVersion` says of the member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// The engine's version.
    pub version: String,
    /// The admin surface's revision.
    pub admin_v1_revision: i64,
    /// The member id the engine reports: `None` below [`MEMBER_ID_REVISION`] (the field does not exist there);
    /// from it, the text it answered, empty included.
    pub member_id: Option<String>,
}

impl Version {
    /// Whether the engine has the pipeline calls.
    #[must_use]
    pub const fn has_pipelines(&self) -> bool {
        self.admin_v1_revision >= PIPELINES_REVISION
    }
}

/// One member's admin client. Cloning shares the channel.
#[derive(Debug, Clone)]
pub struct AdminClient {
    channel: Channel,
}

impl AdminClient {
    /// A client of the admin service at `address` (`host:port`, the member's admin port). It connects at the first
    /// call; with `tls` the program certificate is presented and the member's is checked.
    ///
    /// # Errors
    /// [`CallError::NoAnswer`] when the address or the TLS material cannot be used.
    pub fn connect_lazy(address: &str, tls: Option<&TlsMaterial>) -> Result<Self, CallError> {
        Ok(Self {
            channel: endpoint(address, tls)?.connect_lazy(),
        })
    }

    /// A client over a channel built elsewhere (tests).
    #[must_use]
    pub fn from_channel(channel: Channel) -> Self {
        Self { channel }
    }

    async fn unary<Req, Resp>(&self, method: &'static str, request: Req) -> Result<Resp, CallError>
    where
        Req: prost::Message + Send + Sync + 'static,
        Resp: prost::Message + Default + Send + Sync + 'static,
    {
        let path = PathAndQuery::try_from(format!("{SERVICE}{method}"))
            .map_err(|e| CallError::NoAnswer(no_value(method, &e)))?;
        let mut grpc = Grpc::new(self.channel.clone())
            .max_decoding_message_size(MAX_RESPONSE)
            .max_encoding_message_size(MAX_RESPONSE);
        grpc.ready()
            .await
            .map_err(|e| CallError::NoAnswer(no_value("connect", &e)))?;
        let answer = grpc
            .unary(
                tonic::Request::new(request),
                path,
                ProstCodec::<Req, Resp>::default(),
            )
            .await
            .map_err(refused)?;
        Ok(answer.into_inner())
    }

    /// `GetReadiness`: whether the member can plan a query (what `/readyz` answers).
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn ready(&self) -> Result<bool, CallError> {
        let answer: GetReadinessResponse =
            self.unary("GetReadiness", GetReadinessRequest {}).await?;
        Ok(answer.ready)
    }

    /// `GetVersion`: the member's version and, from [`MEMBER_ID_REVISION`], the member id it was started with.
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn version(&self) -> Result<Version, CallError> {
        let answer: GetVersionResponse = self.unary("GetVersion", GetVersionRequest {}).await?;
        Ok(Version {
            member_id: (answer.admin_v1_revision >= MEMBER_ID_REVISION).then_some(answer.member_id),
            version: answer.version,
            admin_v1_revision: answer.admin_v1_revision,
        })
    }

    /// `ListQueries` of the running and queued queries: whether any is there.
    ///
    /// Every listed query counts as work, whatever its `statement_class` (CG-1): the engine's `SESSION` class holds
    /// `CACHE TABLE`, which scans, and `READ` holds `SHOW` and `DESCRIBE`, which do not, so the class cannot tell
    /// metadata from work. The health calls ([`Self::ready`], [`Self::version`]) and the session list run no query and
    /// are never counted, and an open session that runs nothing is in no list. Leaving metadata statements out waits
    /// for the engine to report a query's kind (K2-E1).
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn busy(&self) -> Result<bool, CallError> {
        let answer: ListQueriesResponse = self
            .unary(
                "ListQueries",
                ListQueriesRequest {
                    page_size: BUSY_PAGE,
                    page_token: String::new(),
                },
            )
            .await?;
        Ok(!answer.queries.is_empty())
    }

    /// `ListQueries`, every page: the running and queued queries of everybody the engine serves.
    ///
    /// # Errors
    /// As [`Self::open_sessions`].
    pub async fn queries(&self) -> Result<Vec<AdminQuery>, CallError> {
        let mut queries = Vec::new();
        let mut page_token = String::new();
        loop {
            let page: ListQueriesResponse = self
                .unary(
                    "ListQueries",
                    ListQueriesRequest {
                        page_size: QUERIES_PAGE,
                        page_token: page_token.clone(),
                    },
                )
                .await?;
            if !page.next_page_token.is_empty() && page.next_page_token == page_token {
                return Err(CallError::NoAnswer(Cause::new(
                    "ListQueries repeated its page token",
                )));
            }
            queries.extend(page.queries);
            if page.next_page_token.is_empty() {
                return Ok(queries);
            }
            page_token = page.next_page_token;
        }
    }

    /// Cancels the running or queued query `query_id` of the session `session_id`, and no other session's. Whether it
    /// was there to cancel.
    ///
    /// # Errors
    /// [`CallError::NoAnswer`] when there is no answer, or another one than the two of this route: an engine without
    /// the route answers with a success status too.
    pub async fn cancel_query(&self, session_id: &str, query_id: &str) -> Result<bool, CallError> {
        const WHAT: &str = "the cancel of a query";
        let failed = |e: &dyn std::fmt::Display| CallError::NoAnswer(no_value(WHAT, &e));
        let request = http::Request::post(format!(
            "{QUERIES_PATH}{}/cancel?session={}",
            encoded(query_id),
            encoded(session_id)
        ))
        .body(Body::empty())
        .map_err(|e| failed(&e))?;
        let mut channel = self.channel.clone();
        std::future::poll_fn(|cx| channel.poll_ready(cx))
            .await
            .map_err(|e| CallError::NoAnswer(no_value("connect", &e)))?;
        let answer = channel.call(request).await.map_err(|e| failed(&e))?;
        let status = answer.status();
        let body = Limited::new(answer.into_body(), CANCEL_ANSWER)
            .collect()
            .await
            .map_err(|e| failed(&e))?
            .to_bytes();
        let said: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        let field = |name: &str| said.get(name);
        if status == http::StatusCode::OK
            && field("cancelled").and_then(serde_json::Value::as_bool) == Some(true)
        {
            Ok(true)
        } else if status == http::StatusCode::NOT_FOUND
            && field("error").and_then(serde_json::Value::as_str) == Some(NOT_RUNNING)
        {
            Ok(false)
        } else {
            Err(CallError::NoAnswer(
                Cause::new(WHAT)
                    .words(": another answer than this route's, HTTP status ")
                    .plain(status.as_str()),
            ))
        }
    }

    /// `ListSessions`, every page: the open sessions of everybody the engine serves.
    ///
    /// # Errors
    /// The engine's refusal of a call, or no answer. A page token that comes back unchanged ends the list with
    /// [`CallError::NoAnswer`], because the rest of it cannot be read.
    pub async fn open_sessions(&self) -> Result<Vec<AdminSession>, CallError> {
        let mut open = Vec::new();
        let mut page_token = String::new();
        loop {
            let (sessions, next) = self.open_sessions_page(&page_token).await?;
            open.extend(sessions);
            if next.is_empty() {
                return Ok(open);
            }
            page_token = next;
        }
    }

    /// `ListSessions`, one page: its open sessions and the token of the next page, empty after the last. `page_token`
    /// is empty for the first page.
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer. A next token equal to `page_token` is [`CallError::NoAnswer`],
    /// because the rest of the list cannot be read.
    pub async fn open_sessions_page(
        &self,
        page_token: &str,
    ) -> Result<(Vec<AdminSession>, String), CallError> {
        let page: ListSessionsResponse = self
            .unary(
                "ListSessions",
                ListSessionsRequest {
                    page_size: SESSIONS_PAGE,
                    page_token: page_token.to_owned(),
                },
            )
            .await?;
        if !page.next_page_token.is_empty() && page.next_page_token == page_token {
            return Err(CallError::NoAnswer(Cause::new(
                "ListSessions repeated its page token",
            )));
        }
        let open = page.sessions.into_iter().filter(|s| s.state == OPEN);
        Ok((open.collect(), page.next_page_token))
    }

    /// `ListResourceGroups`, one page in the engine's order (a parent before its subgroups). `page_token` is empty for
    /// the first page; the answer's is empty after the last.
    ///
    /// # Errors
    /// The engine's refusal of the call ([`INVALID_REQUEST`] for a token it did not write), or no answer.
    pub async fn resource_groups_page(
        &self,
        page_size: i32,
        page_token: &str,
    ) -> Result<ListResourceGroupsResponse, CallError> {
        self.unary(
            "ListResourceGroups",
            ListResourceGroupsRequest {
                page_size,
                page_token: page_token.to_owned(),
            },
        )
        .await
    }

    /// `KillSession`: ends the session and cancels its queries. Whether it was there to end; `request_id` names the
    /// call in the engine's records.
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn kill_session(
        &self,
        session_id: &str,
        request_id: &str,
    ) -> Result<bool, CallError> {
        let answer: Result<KillSessionResponse, CallError> = self
            .unary(
                "KillSession",
                KillSessionRequest {
                    session_id: session_id.to_owned(),
                    request_id: request_id.to_owned(),
                },
            )
            .await;
        match answer {
            Ok(_) => Ok(true),
            Err(CallError::Engine(e)) if e.is(NO_SESSION) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// `GetPipeline`: the pipeline, or `None` where the member has none of that id.
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn pipeline(&self, pipeline_id: &str) -> Result<Option<Pipeline>, CallError> {
        let answer: Result<GetPipelineResponse, CallError> = self
            .unary(
                "GetPipeline",
                GetPipelineRequest {
                    pipeline_id: pipeline_id.to_owned(),
                },
            )
            .await;
        Ok(there(answer)?.and_then(|answer| answer.pipeline))
    }

    /// `RunPipeline`: queues a run and answers with its id.
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer: a run may have been queued then.
    pub async fn run_pipeline(&self, ask: RunPipelineRequest) -> Result<String, CallError> {
        let answer: RunPipelineResponse = self.unary("RunPipeline", ask).await?;
        Ok(answer.run_id)
    }

    /// `GetPipelineRun`: the run, or `None` where the member has no record of it.
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn pipeline_run(
        &self,
        pipeline_id: &str,
        run_id: &str,
    ) -> Result<Option<PipelineRun>, CallError> {
        let answer: Result<GetPipelineRunResponse, CallError> = self
            .unary(
                "GetPipelineRun",
                GetPipelineRunRequest {
                    pipeline_id: pipeline_id.to_owned(),
                    run_id: run_id.to_owned(),
                },
            )
            .await;
        Ok(there(answer)?.and_then(|answer| answer.run))
    }

    /// `ListPipelineRuns`: the newest `page_size` runs of the pipeline, newest first.
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn newest_pipeline_runs(
        &self,
        pipeline_id: &str,
        page_size: i32,
    ) -> Result<Vec<PipelineRun>, CallError> {
        let answer: ListPipelineRunsResponse = self
            .unary(
                "ListPipelineRuns",
                ListPipelineRunsRequest {
                    pipeline_id: pipeline_id.to_owned(),
                    page_size,
                    page_token: String::new(),
                },
            )
            .await?;
        Ok(answer.runs)
    }

    /// `StopPipeline`: a run at work ends before its next dataset, and none starts until [`Self::resume_pipeline`].
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn stop_pipeline(
        &self,
        pipeline_id: &str,
        request_id: &str,
    ) -> Result<(), CallError> {
        self.pipeline_state("StopPipeline", pipeline_id, request_id)
            .await
    }

    /// `ResumePipeline`: lets a stopped pipeline run again.
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn resume_pipeline(
        &self,
        pipeline_id: &str,
        request_id: &str,
    ) -> Result<(), CallError> {
        self.pipeline_state("ResumePipeline", pipeline_id, request_id)
            .await
    }

    async fn pipeline_state(
        &self,
        method: &'static str,
        pipeline_id: &str,
        request_id: &str,
    ) -> Result<(), CallError> {
        let _: PipelineStateResponse = self
            .unary(
                method,
                PipelineStateRequest {
                    pipeline_id: pipeline_id.to_owned(),
                    request_id: request_id.to_owned(),
                },
            )
            .await?;
        Ok(())
    }

    /// `GetResourceGroupConfig`: the resource groups in force.
    ///
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn resource_groups(&self) -> Result<GroupConfig, CallError> {
        let answer: GetResourceGroupConfigResponse = self
            .unary("GetResourceGroupConfig", GetResourceGroupConfigRequest {})
            .await?;
        Ok(GroupConfig {
            document: answer.document,
            etag: answer.etag,
            file_etag: answer.file_etag,
        })
    }

    /// `ReplaceResourceGroupConfig`: puts `document` in force for every session, open ones included, and writes it
    /// over the member's group file. `etag` is the one read; `request_id` makes a repeat of this call one change.
    /// Answers the new etag.
    ///
    /// # Errors
    /// The engine's refusal of the call ([`PRECONDITION_FAILED`], [`GROUPS_READ_ONLY`], or an invalid document), and
    /// then nothing has changed; or no answer, and then it may have.
    pub async fn replace_resource_groups(
        &self,
        document: &str,
        etag: &str,
        request_id: &str,
    ) -> Result<String, CallError> {
        let request = ReplaceResourceGroupConfigRequest {
            document: document.to_owned(),
            etag: etag.to_owned(),
            request_id: request_id.to_owned(),
        };
        let answer: ReplaceResourceGroupConfigResponse =
            self.unary("ReplaceResourceGroupConfig", request).await?;
        Ok(answer.etag)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_id_stays_one_part_of_the_address() {
        assert_eq!(super::encoded("a-Z_0.~"), "a-Z_0.~");
        assert_eq!(
            super::encoded("a/../b?c=d&e#f% é"),
            "a%2F..%2Fb%3Fc%3Dd%26e%23f%25%20%C3%A9"
        );
    }
}
