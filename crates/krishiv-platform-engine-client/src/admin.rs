// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The member's admin service (`krishiv.admin.v1`, gRPC on the engine's admin port), for the compute manager: the
//! readiness probe's two calls (`GetReadiness`, `/readyz`'s answer; `GetVersion`), the idle stop's `ListQueries`,
//! and the agent sweeper's `ListSessions` and `KillSession`. The channel and its TLS are the statement path's
//! ([`TlsMaterial`]: `platformd`'s program certificate presented, the member's server certificate checked under the
//! install root and the member's own name). No act-as metadata: the program certificate calls as itself.

use http::uri::PathAndQuery;
use tonic::client::Grpc;
use tonic::transport::Channel;

use krishiv_platform_types::log::Cause;

use crate::client::{CallError, MAX_RESPONSE, TlsMaterial, endpoint, no_value};
use crate::codec::ProstCodec;
use crate::proto::{
    AdminSession, GetReadinessRequest, GetReadinessResponse, GetVersionRequest, GetVersionResponse,
    KillSessionRequest, KillSessionResponse, ListQueriesRequest, ListQueriesResponse,
    ListSessionsRequest, ListSessionsResponse, MEMBER_ID_REVISION,
};

const SERVICE: &str = "/krishiv.admin.v1.AdminService/";

/// The page size of `ListQueries`: one query is enough to say the member is busy.
const BUSY_PAGE: i32 = 1;

/// The page size of `ListSessions`, the most the engine gives.
const SESSIONS_PAGE: i32 = 1_000;

/// What the engine answers for a session it does not hold.
const NO_SESSION: &str = "INVALID_HANDLE.SESSION_NOT_FOUND";

/// The state of a session that can still run statements.
const OPEN: &str = "open";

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
            .await?;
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
    /// # Errors
    /// The engine's refusal of the call, or no answer.
    pub async fn busy(&self) -> Result<bool, CallError> {
        let answer: ListQueriesResponse = self
            .unary(
                "ListQueries",
                ListQueriesRequest {
                    page_size: BUSY_PAGE,
                },
            )
            .await?;
        Ok(!answer.queries.is_empty())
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
            let page: ListSessionsResponse = self
                .unary(
                    "ListSessions",
                    ListSessionsRequest {
                        page_size: SESSIONS_PAGE,
                        page_token: page_token.clone(),
                    },
                )
                .await?;
            open.extend(page.sessions.into_iter().filter(|s| s.state == OPEN));
            if page.next_page_token.is_empty() {
                return Ok(open);
            }
            if page.next_page_token == page_token {
                return Err(CallError::NoAnswer(Cause::new(
                    "ListSessions repeated its page token",
                )));
            }
            page_token = page.next_page_token;
        }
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
}
