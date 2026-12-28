// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The platform MCP on the public listener: `/w/{workspace}/mcp`, `/w/{workspace}/mcp/c/{compute}`, the
//! protected-resource metadata and the authorization server's metadata, beside the API's router and in a frame of
//! its own.
//!
//! The role never touches the store or an engine. Its tokens are checked by [`McpTokens`], and a statement or a read goes
//! to a program-internal route as a request with this process's program identity, through the same router the
//! program-internal socket serves: the checks there hold whether or not the role shares the process.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Request};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::internal::UnixPeer;
use krishiv_platform_api::{FrameConfig, protocol_app};
use krishiv_platform_identity::auth::{AUTHORIZE, CLIENTS, MCP_TOKEN};
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_mcp::activity::ACTIVITY;
use krishiv_platform_mcp::internal::STATEMENTS;
use krishiv_platform_mcp::proposals::PROPOSALS;
use krishiv_platform_mcp::reads::READS;
use krishiv_platform_mcp::spool::{ActivitySink, Spool};
use krishiv_platform_mcp::{
    ActivityRequest, ActivityWritten, ConfigError, McpConfig, McpService, ProposeRequest,
    ReadAnswer, ReadRequest, StatementRequest, StatementRoute, StatementText, Vocabulary,
};
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::{ApiError, ErrorCode, ErrorEnvelope, SupportId};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::mcp_tokens::McpTokens;
use crate::serve::log;

/// The paths of the MCP, with their request deadlines: a tool call may wait for a statement, whose own deadline on
/// the internal route (45 s) ends first, so the caller reads its error and not the frame's.
const ROOTS: [(&str, Option<Duration>); 3] = [
    ("/w", Some(Duration::from_secs(50))),
    ("/.well-known/oauth-protected-resource", None),
    (AUTHORIZATION_SERVER_METADATA, None),
];

/// Where a client reads how to sign in (RFC 8414 section 3.1): the issuer [`config`] names is the console's origin
/// with the path `/auth`, which goes after the well-known part.
const AUTHORIZATION_SERVER_METADATA: &str = "/.well-known/oauth-authorization-server/auth";

/// The largest answer read from the internal route. Statements are cut far below it; it bounds a fault.
const ANSWER_LIMIT: usize = 16 * 1024 * 1024;

/// How often the spooled tool calls are sent to the store.
const DELIVERY_PAUSE: Duration = Duration::from_secs(5);

/// The role's configuration for the install at `console_url`: the console, the sign-in routes and the MCP share that
/// origin.
fn config(console_url: &str) -> Result<McpConfig, ConfigError> {
    let mut config = McpConfig::new(console_url, &format!("{console_url}/auth"))?;
    config.serve_run_query = true;
    Ok(config)
}

/// The route of the authorization server's metadata. A standard MCP client reads it after the protected-resource
/// metadata, and can neither register nor sign in without it.
fn authorization_server(console_url: &str, issuer: &str) -> Router {
    let origin = console_url.trim_end_matches('/');
    let body = json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{origin}{}", AUTHORIZE.path),
        "token_endpoint": format!("{origin}{}", MCP_TOKEN.path),
        "registration_endpoint": format!("{origin}{}", CLIENTS.path),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token", "client_credentials"],
        "code_challenge_methods_supported": ["S256"],
        // A registered client has no secret; an agent sends its credential's secret in the form.
        "token_endpoint_auth_methods_supported": ["none", "client_secret_post"],
    });
    Router::new().route(
        AUTHORIZATION_SERVER_METADATA,
        get(move || std::future::ready(axum::Json(body))),
    )
}

/// The default workspace's MCP address, for `platformd status`; `None` when `serve` mounts no MCP, because the
/// console's origin is plain `http` on a host that is not this machine (a token would cross the network in clear).
pub(crate) fn address(console_url: &str) -> Option<String> {
    config(console_url)
        .is_ok()
        .then(|| format!("{console_url}/w/default/mcp"))
}

/// The internal statement, read and activity routes, called inside this process.
struct InProcess {
    programs: Router,
}

impl InProcess {
    async fn call<T: DeserializeOwned>(
        programs: Router,
        path: &'static str,
        body: Result<Vec<u8>, serde_json::Error>,
    ) -> Result<T, ApiError> {
        let body =
            body.map_err(|_| failed().with_cause("the call could not be written as JSON"))?;
        let mut request = Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .map_err(|_| failed().with_cause("the internal request could not be built"))?;
        // What the socket's listener says of a connection from this process: the route's caller check reads it.
        request.extensions_mut().insert(ConnectInfo(UnixPeer {
            uid: Some(rustix::process::geteuid().as_raw()),
        }));
        let answer = match programs.oneshot(request).await {
            Ok(answer) => answer,
            Err(never) => match never {},
        };
        let status = answer.status();
        let body = to_bytes(answer.into_body(), ANSWER_LIMIT)
            .await
            .map_err(|_| failed().with_cause("the internal answer could not be read"))?;
        if status.is_success() {
            return serde_json::from_slice(&body)
                .map_err(|_| failed().with_cause("the internal answer is not the expected JSON"));
        }
        Err(match serde_json::from_slice::<ErrorEnvelope>(&body) {
            Ok(envelope) => ApiError::from_envelope(status.as_u16(), envelope),
            Err(_) => failed().with_cause("the internal error is not an envelope"),
        })
    }
}

impl StatementRoute for InProcess {
    fn run(
        &self,
        request: StatementRequest,
    ) -> impl Future<Output = Result<StatementText, ApiError>> + Send {
        let body = serde_json::to_vec(&request);
        Self::call(self.programs.clone(), STATEMENTS.path, body)
    }

    fn read(
        &self,
        request: ReadRequest,
    ) -> impl Future<Output = Result<ReadAnswer, ApiError>> + Send {
        let body = serde_json::to_vec(&request);
        Self::call(self.programs.clone(), READS.path, body)
    }

    fn propose(
        &self,
        request: ProposeRequest,
    ) -> impl Future<Output = Result<ReadAnswer, ApiError>> + Send {
        let body = serde_json::to_vec(&request);
        Self::call(self.programs.clone(), PROPOSALS.path, body)
    }
}

impl ActivitySink for InProcess {
    fn deliver(
        &self,
        org_id: String,
        workspace_id: String,
        rows: Vec<Value>,
    ) -> impl Future<Output = Result<(), ApiError>> + Send {
        let body = serde_json::to_vec(&ActivityRequest {
            org_id,
            workspace_id,
            rows,
        });
        let call = Self::call::<ActivityWritten>(self.programs.clone(), ACTIVITY.path, body);
        async move { call.await.map(|_| ()) }
    }
}

/// Sends the spooled tool calls to the activity route until `stop` ends, then once more. A delivery that fails keeps
/// its rows, so the next turn or the next start sends them. With no spool it only waits for `stop`.
pub(crate) async fn deliver_activity(
    activity: Option<(Arc<Spool>, Router)>,
    stop: impl Future<Output = ()> + Send,
) {
    let Some((spool, programs)) = activity else {
        return stop.await;
    };
    let sink = InProcess { programs };
    let mut stop = std::pin::pin!(stop);
    loop {
        let stopped = tokio::select! {
            () = &mut stop => true,
            () = tokio::time::sleep(DELIVERY_PAUSE) => false,
        };
        let mut now = Timestamp::now();
        if stopped {
            // Refusals are counted by the minute: the last turn takes the minute that has not ended.
            now = now.checked_add(SignedDuration::from_mins(1)).unwrap_or(now);
        }
        if let Err(e) = spool.deliver(&sink, now).await {
            log("mcp_activity_failed", e.message());
        }
        if stopped {
            return;
        }
    }
}

fn failed() -> ApiError {
    ApiError::new(ErrorCode::Internal, "The call could not be run.")
}

/// An error the frame makes for an MCP path (its deadline, a failure): plain text, as the role's own refusals.
fn write_error(error: &ApiError, support_id: SupportId) -> Response {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (
        status,
        format!("{} (support id {support_id})", error.message()),
    )
        .into_response()
}

/// The MCP's router, to merge into the public one; `None`, with a log line, when the install's address cannot carry
/// it ([`address`]) or the tool list does not load. `programs` is the program-internal router; without `spool`, no
/// tool call is recorded.
pub(crate) fn router(
    console_url: &str,
    keys: PlatformKeys,
    store: Store,
    clock: Arc<dyn Clock>,
    programs: Router,
    frame: FrameConfig,
    spool: Option<Arc<Spool>>,
) -> Option<Router> {
    let config = match config(console_url) {
        Ok(config) => config,
        Err(e) => {
            log("mcp", &format!("off: {e}"));
            return None;
        }
    };
    let vocabulary = match Vocabulary::load() {
        Ok(vocabulary) => vocabulary,
        Err(e) => {
            log("mcp", &format!("off: {e}"));
            return None;
        }
    };
    let metadata = authorization_server(console_url, &config.authorization_server);
    let service = McpService::new(
        config,
        vocabulary,
        McpTokens::new(keys, store, clock),
        InProcess { programs },
    );
    let service = match spool {
        Some(spool) => service.with_activity(spool),
        None => service,
    };
    Some(protocol_app(
        service.router().merge(metadata),
        &ROOTS,
        write_error,
        frame,
    ))
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "a failed expectation is the test's failure"
    )]

    use axum::Json;
    use axum::routing::post;

    use super::*;

    fn statement() -> StatementRequest {
        serde_json::from_value(json!({
            "org_id": "o", "workspace_id": "w", "principal": {"kind": "person", "id": "p"},
            "client_id": "c", "jti": "j", "sql": "SELECT 1"
        }))
        .expect("a statement request")
    }

    #[test]
    fn the_address_is_named_for_https_and_for_this_machine_only() {
        assert_eq!(
            address("http://localhost:8470").as_deref(),
            Some("http://localhost:8470/w/default/mcp")
        );
        assert_eq!(
            address("https://console.example.com").as_deref(),
            Some("https://console.example.com/w/default/mcp")
        );
        assert_eq!(address("http://console.example.com"), None);
    }

    #[tokio::test]
    async fn the_sign_in_metadata_names_the_issuer_and_the_three_endpoints() {
        let console = "http://localhost:8470";
        let issuer = config(console).expect("a config").authorization_server;
        let app = protocol_app(
            authorization_server(console, &issuer),
            &ROOTS,
            write_error,
            FrameConfig::default(),
        );
        let request = Request::get("/.well-known/oauth-authorization-server/auth")
            .body(Body::empty())
            .expect("a request");
        let answer = app.oneshot(request).await.expect("an answer");
        assert_eq!(answer.status(), StatusCode::OK);
        let body = to_bytes(answer.into_body(), ANSWER_LIMIT)
            .await
            .expect("a body");
        let body: Value = serde_json::from_slice(&body).expect("JSON");
        assert_eq!(body["issuer"], "http://localhost:8470/auth");
        assert_eq!(
            body["authorization_endpoint"],
            "http://localhost:8470/api/v1/auth/authorize"
        );
        assert_eq!(
            body["token_endpoint"],
            "http://localhost:8470/api/v1/auth/mcp-token"
        );
        assert_eq!(
            body["registration_endpoint"],
            "http://localhost:8470/api/v1/auth/clients"
        );
        assert_eq!(body["code_challenge_methods_supported"], json!(["S256"]));
    }

    #[tokio::test]
    async fn a_statement_carries_this_process_s_identity_and_its_answer_comes_back() {
        let programs = Router::new().route(
            STATEMENTS.path,
            post(
                |ConnectInfo(peer): ConnectInfo<UnixPeer>,
                 Json(request): Json<StatementRequest>| async move {
                    assert_eq!(peer.uid, Some(rustix::process::geteuid().as_raw()));
                    Json(StatementText {
                        text: request.sql,
                        result: None,
                    })
                },
            ),
        );
        let answer = InProcess { programs }.run(statement()).await;
        assert_eq!(answer.expect("an answer").text, "SELECT 1");
    }

    #[tokio::test]
    async fn a_refusal_keeps_its_status_class_and_message() {
        let programs = Router::new().route(
            STATEMENTS.path,
            post(|| async {
                let error = ApiError::unprocessable("No compute is chosen.")
                    .with_class("KRISHIV_MCP_NO_COMPUTE", None);
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(error.into_envelope(krishiv_platform_api::new_support_id())),
                )
            }),
        );
        let error = InProcess { programs }
            .run(statement())
            .await
            .expect_err("a refusal");
        assert_eq!(error.status(), 422);
        assert_eq!(error.class(), Some("KRISHIV_MCP_NO_COMPUTE"));
        assert_eq!(error.message(), "No compute is chosen.");
    }

    /// A statement stopped at its time is an answer, and the frame's own deadline leaves it time to arrive.
    #[tokio::test(start_paused = true)]
    async fn the_answer_of_a_statement_stopped_at_its_time_passes_the_frame() {
        const TEXT: &str = "Stopped after 30 seconds (max_seconds).";
        let programs = Router::new().route(
            STATEMENTS.path,
            post(|| async {
                // The internal route's own deadline.
                tokio::time::sleep(Duration::from_secs(45)).await;
                Json(StatementText {
                    text: TEXT.into(),
                    result: None,
                })
            }),
        );
        let role = Arc::new(InProcess { programs });
        let mcp = Router::new().route(
            "/w/{workspace}/mcp",
            post(move || {
                let role = Arc::clone(&role);
                async move {
                    match role.run(statement()).await {
                        Ok(answer) => answer.text,
                        Err(e) => e.message().to_owned(),
                    }
                }
            }),
        );
        let app = protocol_app(mcp, &ROOTS, write_error, FrameConfig::default());
        let request = Request::post("/w/default/mcp")
            .body(Body::empty())
            .expect("a request");
        let answer = app.oneshot(request).await.expect("an answer");
        assert_eq!(answer.status(), StatusCode::OK);
        let body = to_bytes(answer.into_body(), ANSWER_LIMIT)
            .await
            .expect("a body");
        assert_eq!(body, TEXT);
    }

    #[tokio::test]
    async fn an_answer_that_is_no_envelope_is_an_internal_error() {
        let programs =
            Router::new().route(STATEMENTS.path, post(|| async { StatusCode::BAD_GATEWAY }));
        let error = InProcess { programs }
            .run(statement())
            .await
            .expect_err("a failure");
        assert_eq!(error.status(), 500);
    }
}
