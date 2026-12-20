// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The member's admin service (`krishiv.admin.v1`, gRPC on the engine's admin port), for the compute manager: the
//! readiness probe's two calls (`GetReadiness`, `/readyz`'s answer; `GetVersion`), the idle stop's `ListQueries` and
//! the limits' `GetResourceGroupConfig` and `ReplaceResourceGroupConfig`. The channel and its TLS are the statement
//! path's ([`TlsMaterial`]: `platformd`'s program certificate presented, the member's server certificate checked
//! under the install root and the member's own name). No act-as metadata: the program certificate calls as itself.

use http::uri::PathAndQuery;
use tonic::client::Grpc;
use tonic::transport::Channel;

use crate::client::{CallError, EngineError, MAX_RESPONSE, TlsMaterial, endpoint, no_value};
use crate::codec::ProstCodec;
use crate::proto::{
    GetReadinessRequest, GetReadinessResponse, GetResourceGroupConfigRequest,
    GetResourceGroupConfigResponse, GetVersionRequest, GetVersionResponse, ListQueriesRequest,
    ListQueriesResponse, MEMBER_ID_REVISION, ReplaceResourceGroupConfigRequest,
    ReplaceResourceGroupConfigResponse,
};

const SERVICE: &str = "/krishiv.admin.v1.AdminService/";

/// The page size of `ListQueries`: one query is enough to say the member is busy.
const BUSY_PAGE: i32 = 1;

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
