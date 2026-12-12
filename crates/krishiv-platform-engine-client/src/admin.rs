// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The member's admin service (`krishiv.admin.v1`, gRPC on the engine's admin port), for the compute manager: the
//! readiness probe's two calls (`GetReadiness`, `/readyz`'s answer; `GetVersion`) and the idle stop's
//! `ListQueries`. The channel and its TLS are the statement path's ([`TlsMaterial`]: `platformd`'s program
//! certificate presented, the member's server certificate checked under the install root and the member's own
//! name). No act-as metadata: the program certificate calls as itself.

use http::uri::PathAndQuery;
use tonic::client::Grpc;
use tonic::transport::Channel;

use crate::client::{CallError, MAX_RESPONSE, TlsMaterial, endpoint, no_value};
use crate::codec::ProstCodec;
use crate::proto::{
    GetReadinessRequest, GetReadinessResponse, GetVersionRequest, GetVersionResponse,
    ListQueriesRequest, ListQueriesResponse, MEMBER_ID_REVISION,
};

const SERVICE: &str = "/krishiv.admin.v1.AdminService/";

/// The page size of `ListQueries`: one query is enough to say the member is busy.
const BUSY_PAGE: i32 = 1;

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
}
