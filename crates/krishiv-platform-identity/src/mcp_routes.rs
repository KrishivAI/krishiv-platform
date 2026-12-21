// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of a person's sign-in from an MCP client, over [`crate::mcp_sign_in`]: the client registers itself
//! (`POST /api/v1/auth/clients`, [`auth::CLIENTS`]), sends the browser to `GET /api/v1/auth/authorize`
//! ([`auth::AUTHORIZE`]), the console's consent page reads what is asked (`GET /api/v1/me/client-consent`,
//! [`me::CLIENT_CONSENT`]) and sends the person's answer (`POST` on the same path, [`me::CLIENT_DECIDE`]).
//!
//! **Nothing is kept between the authorize request and the answer.** The browser carries the request in its
//! address, so every one of the three routes runs the same checks on it (`checked`), and a page that was changed on
//! the way is refused like a bad client.
//!
//! **Where a fault goes** (RFC 6749 section 4.1.2.1). A request whose client or redirect address is unknown is
//! answered here and never sent on: the address is not proven to be the client's. Every later fault goes to the
//! client, as `error` on its redirect address. The console's two routes answer both kinds as a `400`.
//!
//! **The code goes out only after a person said yes** in a full console session, to a workspace they are a member
//! of. A token cannot consent (`403 session_required`): it would make itself a longer life. The code is answered to the
//! console, which sends the browser on.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::State;
use axum::extract::connect_info::ConnectInfo;
use axum::http::header::LOCATION;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{ApiJson, ApiQuery, HttpError};
use krishiv_platform_store::records::audit::{self, Object, write_record};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::names::name_key;
use krishiv_platform_types::{ApiError, McpClientId, PlatformId, Secret, SupportId, WorkspaceId};
use sqlx::PgConnection;
use url::Url;
use uuid::Uuid;

use crate::auth::{ClientRegistration, ClientRequest, RegisteredClient};
use crate::authn::Signed;
use crate::device::{self, DeviceError};
use crate::device_routes::{device_failure, field, grant_error, not_ready, public_record};
use crate::mcp_sign_in::{self, Client, Consent};
use crate::me::{ClientConsent, ClientDecided, ClientDecision};
use crate::own::{Context, open, session_required, signed};
use crate::routes::{AuthApi, Caller as From, commit, internal, store_failure};
use crate::{auth, me, principal_state};

/// The class of a registration whose redirect addresses are not all on the client's own machine (RFC 7591
/// `invalid_redirect_uri`), and of a request for an address the client did not register.
pub const INVALID_REDIRECT_URI: &str = "KRISHIV_INVALID_REDIRECT_URI";
/// The class of a request naming a client that is not registered, or was removed.
pub const UNKNOWN_CLIENT: &str = "KRISHIV_UNKNOWN_CLIENT";
/// The class of the console's two routes for any other fault of the request.
pub const INVALID_CLIENT_REQUEST: &str = "KRISHIV_INVALID_CLIENT_REQUEST";

/// The longest `state` sent back.
const STATE_BYTES: usize = 2048;

/// Mounts the public three ([`auth::CLIENTS`], [`auth::AUTHORIZE`], [`auth::MCP_TOKEN`]).
///
/// # Errors
/// [`krishiv_platform_api::MountError`] as [`krishiv_platform_api::ApiRouter::mount`].
pub fn mount_auth<S>(
    router: krishiv_platform_api::ApiRouter<S>,
) -> Result<krishiv_platform_api::ApiRouter<S>, krishiv_platform_api::MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: axum::extract::FromRef<S>,
{
    router
        .mount(&auth::CLIENTS, register)?
        .mount(&auth::AUTHORIZE, authorize)?
        .mount(&auth::MCP_TOKEN, crate::mcp_token::issue)
}

/// Mounts the consent page's two ([`me::CLIENT_CONSENT`], [`me::CLIENT_DECIDE`]).
///
/// # Errors
/// [`krishiv_platform_api::MountError`] as [`krishiv_platform_api::ApiRouter::mount`].
pub fn mount_me<S>(
    router: krishiv_platform_api::ApiRouter<S>,
) -> Result<krishiv_platform_api::ApiRouter<S>, krishiv_platform_api::MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: axum::extract::FromRef<S>,
{
    router
        .mount(&me::CLIENT_CONSENT, get_consent)?
        .mount(&me::CLIENT_DECIDE, decide)
}

/// `POST /api/v1/auth/clients`.
async fn register(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<ClientRegistration>,
) -> Result<Response, HttpError> {
    let from = From::of(&headers, peer);
    if let Err(refused) = api.limits().peer(auth::CLIENTS.path, from.address) {
        return Ok(refused.into_response());
    }
    if device::client_name(&body.client_name).is_none() {
        return Err(field(
            "client_name",
            "must be 1 to 200 characters with no control character",
            "The client name must be 1 to 200 characters, with no control characters.",
        ));
    }
    let Some(identity) = api
        .store()
        .install_identity()
        .await
        .map_err(|e| store_failure(&e))?
    else {
        return Err(not_ready());
    };
    let address = from.address.map(|a| a.to_string());
    let mut tx = open(&api, identity.org_id).await?;
    if !device::set_up(&mut tx, identity.org_id)
        .await
        .map_err(device_failure)?
    {
        return Err(not_ready());
    }
    let made = mcp_sign_in::register(
        &mut tx,
        identity.org_id,
        &body.client_name,
        &body.redirect_uris,
        address.as_deref(),
    )
    .await
    .map_err(database)?;
    let Some(made) = made else {
        return Err(grant_error(
            INVALID_REDIRECT_URI,
            "Give 1 to 8 redirect addresses on this machine, such as http://127.0.0.1/callback.",
        ));
    };
    let client_id = McpClientId::from_uuid(made.id);
    let id = client_id.to_string();
    let support = support.map(|Extension(s)| s.to_string());
    let mut record = public_record(&auth::CLIENTS, &from, support.as_deref());
    record.client = Some(audit::Client::Mcp);
    record.object = Some(Object {
        kind: "mcp_client",
        id: Some(&id),
        name: Some(&made.name),
    });
    write_record(&mut tx, &record)
        .await
        .map_err(|e| store_failure(&e))?;
    commit(tx).await?;
    let answer = RegisteredClient {
        client_id,
        client_name: made.name,
        redirect_uris: made.redirect_uris,
        token_endpoint_auth_method: "none".to_owned(),
        grant_types: vec!["authorization_code".to_owned(), "refresh_token".to_owned()],
        response_types: vec!["code".to_owned()],
    };
    Ok((StatusCode::CREATED, ApiJson(answer)).into_response())
}

/// `GET /api/v1/auth/authorize`.
async fn authorize(
    State(api): State<AuthApi>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiQuery(request): ApiQuery<ClientRequest>,
) -> Result<Response, HttpError> {
    let from = From::of(&headers, peer);
    if let Err(refused) = api.limits().peer(auth::AUTHORIZE.path, from.address) {
        return Ok(refused.into_response());
    }
    let Some(identity) = api
        .store()
        .install_identity()
        .await
        .map_err(|e| store_failure(&e))?
    else {
        return Err(not_ready());
    };
    let mut tx = open(&api, identity.org_id).await?;
    let found = checked(&api, &mut tx, identity.org_id, &request).await;
    commit(tx).await?;
    match found {
        Ok(_) => see_other(consent_page(&api, &request)?.as_str()),
        Err(Fault::Client { error, redirect }) => {
            see_other(answered(redirect, &[("error", error)], request.state.as_deref()).as_str())
        }
        Err(Fault::Here(refused)) => Err(refused),
    }
}

/// `GET /api/v1/me/client-consent`.
async fn get_consent(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    ApiQuery(request): ApiQuery<ClientRequest>,
) -> Result<Response, HttpError> {
    let signed = signed(signed_in)?;
    let mut tx = open(&api, signed.org_id).await?;
    let asked = checked(&api, &mut tx, signed.org_id, &request)
        .await
        .map_err(Fault::shown)?;
    let workspace = workspace_at(&mut tx, signed.org_id, &asked.target)
        .await
        .map_err(database)?;
    let workspace_id = workspace.ok_or_else(|| HttpError(ApiError::not_found()))?;
    // A token limited to workspaces names no other one. The access gate does not apply that limit here: the route acts
    // on the caller, not on a workspace.
    if !signed.workspaces.is_empty() && !signed.workspaces.contains(&workspace_id.as_uuid()) {
        return Err(HttpError(ApiError::not_found()));
    }
    let workspace_name = usable(&mut tx, signed.org_id, workspace_id, signed.principal_id).await?;
    commit(tx).await?;
    Ok(ApiJson(ClientConsent {
        client_name: asked.client.name,
        redirect_uri: asked.redirect_uri.to_owned(),
        workspace_id,
        workspace_name,
    })
    .into_response())
}

/// `POST /api/v1/me/client-consent`.
async fn decide(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<ClientDecision>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    let Some(session) = context.signed.session() else {
        return Err(session_required());
    };
    let mut attempt = context.attempt(&api).await?;
    let made = decided(&api, &context, session.as_uuid(), attempt.tx(), &body).await;
    // The record of a failure names no client: the request may name one that is not there.
    let object = Object {
        kind: "mcp_client",
        id: None,
        name: None,
    };
    let (asked, code) = context
        .end(attempt, &me::CLIENT_DECIDE, object, &[], made)
        .await?;
    let outcome = match &code {
        Some(code) => ("code", code.expose()),
        None => ("error", "access_denied"),
    };
    let to = answered(asked.redirect, &[outcome], body.request.state.as_deref());
    Ok(ApiJson(ClientDecided {
        redirect_to: Secret::new(String::from(to)),
    })
    .into_response())
}

/// The change of [`decide`] in `tx`: the checks, the code of an allowed request and the record.
async fn decided<'a>(
    api: &AuthApi,
    context: &Context,
    session: Uuid,
    tx: &mut TenantTx,
    body: &'a ClientDecision,
) -> Result<(Asked<'a>, Option<Secret>), HttpError> {
    let (org_id, principal) = (context.signed.org_id, context.signed.principal_id);
    let asked = checked(api, tx, org_id, &body.request)
        .await
        .map_err(Fault::shown)?;
    let workspace = workspace_at(tx, org_id, &asked.target)
        .await
        .map_err(database)?;
    let code = if body.allow {
        let workspace = workspace.ok_or_else(|| HttpError(ApiError::not_found()))?;
        // The code's redeem asks again.
        usable(tx, org_id, workspace, principal).await?;
        let consent = Consent {
            client: asked.client.id,
            redirect_uri: asked.redirect_uri,
            challenge: asked.challenge,
            workspace: workspace.as_uuid(),
            principal,
            session,
        };
        let code = mcp_sign_in::issue_code(tx, org_id, &consent)
            .await
            .map_err(|e| device_failure(DeviceError::Credential(e)))?;
        // The session ended, or the client was removed, since the request was read.
        Some(code.ok_or_else(session_required)?)
    } else {
        None
    };
    let id = McpClientId::from_uuid(asked.client.id).to_string();
    let workspace = workspace.map(|w| w.to_string());
    let mut details = vec![("decision", if body.allow { "allow" } else { "deny" })];
    // A refusal is good for an address that names no workspace, and says nothing of that.
    details.extend(workspace.as_deref().map(|w| ("workspace", w)));
    context
        .record(
            tx,
            &me::CLIENT_DECIDE,
            Object {
                kind: "mcp_client",
                id: Some(&id),
                name: Some(&asked.client.name),
            },
            &details,
        )
        .await?;
    Ok((asked, code))
}

/// A request that passed every check.
struct Asked<'a> {
    client: Client,
    /// The redirect address as the client wrote it, which the code's redeem compares.
    redirect_uri: &'a str,
    redirect: Url,
    challenge: &'a str,
    target: Target,
}

/// Why a request is refused, by who is told.
enum Fault {
    /// The client or its address is not known, or the store failed.
    Here(HttpError),
    /// The client is told, at its own address: RFC 6749's `error`.
    Client { error: &'static str, redirect: Url },
}

impl Fault {
    /// The answer of a route that sends nobody on.
    fn shown(self) -> HttpError {
        match self {
            Self::Here(error) => error,
            Self::Client { .. } => grant_error(
                INVALID_CLIENT_REQUEST,
                "The program's sign-in request is not valid. Start again from the program.",
            ),
        }
    }
}

/// The checks of a request, the client and its redirect address first.
async fn checked<'a>(
    api: &AuthApi,
    conn: &mut PgConnection,
    org_id: Uuid,
    request: &'a ClientRequest,
) -> Result<Asked<'a>, Fault> {
    let known = match request
        .client_id
        .as_deref()
        .and_then(|id| id.parse::<McpClientId>().ok())
    {
        Some(id) => mcp_sign_in::client(conn, org_id, id.as_uuid())
            .await
            .map_err(|e| Fault::Here(database(e)))?,
        None => None,
    };
    let Some(client) = known else {
        return Err(Fault::Here(grant_error(
            UNKNOWN_CLIENT,
            "This program is not registered here. Remove the sign-in kept in it and start again.",
        )));
    };
    let allowed = request
        .redirect_uri
        .as_deref()
        .filter(|asked| mcp_sign_in::redirect_allowed(&client.redirect_uris, asked))
        .and_then(|asked| Some((asked, Url::parse(asked).ok()?)));
    let Some((redirect_uri, redirect)) = allowed else {
        return Err(Fault::Here(grant_error(
            INVALID_REDIRECT_URI,
            "The program asks to be answered at an address it did not register.",
        )));
    };
    match rest(api, request) {
        Ok((challenge, target)) => Ok(Asked {
            client,
            redirect_uri,
            redirect,
            challenge,
            target,
        }),
        Err(error) => Err(Fault::Client { error, redirect }),
    }
}

/// The checks whose fault goes to the client: the challenge and the workspace, or RFC 6749's (RFC 8707's) `error`.
fn rest<'a>(api: &AuthApi, request: &'a ClientRequest) -> Result<(&'a str, Target), &'static str> {
    if request
        .state
        .as_ref()
        .is_some_and(|s| s.len() > STATE_BYTES)
    {
        return Err("invalid_request");
    }
    match request.response_type.as_deref() {
        Some("code") => {}
        Some(_) => return Err("unsupported_response_type"),
        None => return Err("invalid_request"),
    }
    let challenge = request
        .code_challenge
        .as_deref()
        .filter(|c| mcp_sign_in::is_challenge(c))
        .filter(|_| request.code_challenge_method.as_deref() == Some("S256"))
        .ok_or("invalid_request")?;
    let target = request
        .resource
        .as_deref()
        .and_then(|r| Target::of(&api.origin(), r))
        .ok_or("invalid_target")?;
    Ok((challenge, target))
}

/// The workspace an MCP address names. The shape alone is checked here; [`workspace_at`] looks the name up.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Id(WorkspaceId),
    /// The key of the name.
    Name(String),
}

impl Target {
    /// The workspace named by `resource`, an MCP address at the console's `origin`: `/w/{workspace}/mcp`, or
    /// `/w/{workspace}/mcp/c/{compute}`, which only chooses where the statements run. A program sends the address
    /// that the MCP server's metadata names, which is the one the person gave it.
    pub(crate) fn of(origin: &str, resource: &str) -> Option<Self> {
        let path = resource.strip_prefix(origin)?.strip_prefix("/w/")?;
        if path.contains(['?', '#']) {
            return None;
        }
        let segments: Vec<&str> = path.split('/').collect();
        let workspace = match segments.as_slice() {
            [workspace, "mcp"] => workspace,
            [workspace, "mcp", "c", compute] if !decoded(compute)?.is_empty() => workspace,
            _ => return None,
        };
        let workspace = decoded(workspace).filter(|w| !w.is_empty())?;
        Some(
            workspace
                .parse()
                .map_or_else(|_| Self::Name(name_key(&workspace)), Self::Id),
        )
    }
}

/// One path segment without its percent-encoding; `None` when that is broken or is not UTF-8.
fn decoded(segment: &str) -> Option<String> {
    let mut out = Vec::with_capacity(segment.len());
    let mut bytes = segment.bytes();
    while let Some(byte) = bytes.next() {
        out.push(if byte == b'%' {
            let mut digit = || char::from(bytes.next()?).to_digit(16);
            let (high, low) = (digit()?, digit()?);
            u8::try_from(high * 16 + low).ok()?
        } else {
            byte
        });
    }
    String::from_utf8(out).ok()
}

/// The id of the workspace `target` names, read in a transaction of the organization. An id is not looked up: the
/// caller asks for the member. Nobody but a signed-in person or the holder of a code may learn the answer.
pub(crate) async fn workspace_at(
    conn: &mut PgConnection,
    org_id: Uuid,
    target: &Target,
) -> Result<Option<WorkspaceId>, sqlx::Error> {
    let key = match target {
        Target::Id(id) => return Ok(Some(*id)),
        Target::Name(key) => key,
    };
    let found: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM workspaces WHERE org_id = $1 AND name_key = $2 AND deleted_at IS NULL",
    )
    .bind(org_id)
    .bind(key)
    .fetch_optional(conn)
    .await?;
    Ok(found.map(|(id,)| WorkspaceId::from_uuid(id)))
}

/// The name of `workspace` when it is live and the person is an active member, themselves or through an active team.
/// Anything else is one `404`, so nobody learns which workspaces there are. Read in the caller's transaction, whose
/// workspace setting is put back after.
async fn usable(
    conn: &mut PgConnection,
    org_id: Uuid,
    workspace: WorkspaceId,
    principal: Uuid,
) -> Result<String, HttpError> {
    let saved = principal_state::workspace_setting(conn)
        .await
        .map_err(database)?;
    principal_state::set_workspace(conn, &workspace.as_uuid().to_string())
        .await
        .map_err(database)?;
    let name = member_of(conn, org_id, workspace, principal).await?;
    principal_state::set_workspace(conn, &saved)
        .await
        .map_err(database)?;
    name.ok_or_else(|| HttpError(ApiError::not_found()))
}

/// The name of `workspace` when [`usable`]'s question is answered yes, read in the caller's transaction of it.
pub(crate) async fn member_of(
    conn: &mut PgConnection,
    org_id: Uuid,
    workspace: WorkspaceId,
    principal: Uuid,
) -> Result<Option<String>, HttpError> {
    let name: Option<(String,)> = sqlx::query_as(
        "SELECT w.name FROM workspaces w JOIN principals p ON p.org_id = w.org_id \
         WHERE w.org_id = $1 AND w.id = $2 AND w.deleted_at IS NULL AND p.id = $3 AND p.state = 'active' \
         AND EXISTS (SELECT 1 FROM workspace_members m WHERE m.org_id = w.org_id AND m.workspace_id = w.id \
           AND (m.principal_id = p.id OR EXISTS (SELECT 1 FROM team_members t \
             JOIN principals tm ON tm.org_id = t.org_id AND tm.id = t.team_id \
             WHERE t.org_id = p.org_id AND t.team_id = m.principal_id AND t.principal_id = p.id \
             AND tm.state = 'active')))",
    )
    .bind(org_id)
    .bind(workspace.as_uuid())
    .bind(principal)
    .fetch_optional(conn)
    .await
    .map_err(database)?;
    Ok(name.map(|(name,)| name))
}

/// The console's consent page with the whole request.
fn consent_page(api: &AuthApi, request: &ClientRequest) -> Result<Url, HttpError> {
    let mut page = Url::parse(&api.consent_page())
        .map_err(|_| internal("the console's origin is not an address"))?;
    let fields = [
        ("response_type", &request.response_type),
        ("client_id", &request.client_id),
        ("redirect_uri", &request.redirect_uri),
        ("code_challenge", &request.code_challenge),
        ("code_challenge_method", &request.code_challenge_method),
        ("resource", &request.resource),
        ("state", &request.state),
    ];
    page.query_pairs_mut().extend_pairs(
        fields
            .into_iter()
            .filter_map(|(name, value)| Some((name, value.as_deref()?))),
    );
    Ok(page)
}

/// `redirect` with the answer's parameters and the client's own `state`, unless that is too long to send.
fn answered(mut redirect: Url, parameters: &[(&str, &str)], state: Option<&str>) -> Url {
    redirect
        .query_pairs_mut()
        .extend_pairs(parameters)
        .extend_pairs(
            state
                .filter(|s| s.len() <= STATE_BYTES)
                .map(|s| ("state", s)),
        );
    redirect
}

fn see_other(to: &str) -> Result<Response, HttpError> {
    let location =
        HeaderValue::from_str(to).map_err(|_| internal("the redirect is not a header value"))?;
    Ok((StatusCode::SEE_OTHER, [(LOCATION, location)]).into_response())
}

pub(crate) fn database(error: sqlx::Error) -> HttpError {
    store_failure(&StoreError::Database(error))
}

#[cfg(test)]
mod tests {
    use krishiv_platform_types::{PlatformId, WorkspaceId};
    use url::Url;
    use uuid::Uuid;

    use super::{STATE_BYTES, Target, answered};

    const ORIGIN: &str = "https://krishiv.example.com";

    #[test]
    fn a_resource_names_a_workspace_by_id_or_by_name_with_or_without_a_compute() {
        let workspace = WorkspaceId::from_uuid(Uuid::from_u128(7));
        let name = |key: &str| Some(Target::Name(key.to_owned()));
        for (path, target) in [
            (format!("{workspace}/mcp"), Some(Target::Id(workspace))),
            (
                format!("{workspace}/mcp/c/etl"),
                Some(Target::Id(workspace)),
            ),
            ("default/mcp".to_owned(), name("default")),
            ("Default/mcp/c/big%20one".to_owned(), name("default")),
            ("a%2Cb%3d%C3%89/mcp".to_owned(), name("a,b=\u{e9}")),
        ] {
            assert_eq!(
                Target::of(ORIGIN, &format!("{ORIGIN}/w/{path}")),
                target,
                "{path}"
            );
        }
    }

    #[test]
    fn a_resource_that_is_no_mcp_address_of_this_console_names_nothing() {
        let workspace = WorkspaceId::from_uuid(Uuid::from_u128(7));
        let address = format!("{ORIGIN}/w/{workspace}/mcp");
        for other in [
            format!("{address}/"),
            format!("{address}?x=1"),
            format!("{address}#x"),
            address.replace("https", "http"),
            address.replace("krishiv.", "evil."),
            address.replace(".com", ".com.evil.example"),
            address.to_uppercase(),
            format!("{ORIGIN}/w/{workspace}"),
            format!("{ORIGIN}/w//mcp"),
            format!("{ORIGIN}/w/x/w/{workspace}/mcp"),
            format!("{address}/c"),
            format!("{address}/c/"),
            format!("{address}/c/etl/more"),
            format!("{address}/d/etl"),
            format!("{ORIGIN}/w/a%2/mcp"),
            format!("{ORIGIN}/w/a%zz/mcp"),
            format!("{ORIGIN}/w/a%+1/mcp"),
            format!("{ORIGIN}/w/%FF/mcp"),
            String::new(),
        ] {
            assert_eq!(Target::of(ORIGIN, &other), None, "{other}");
        }
    }

    #[test]
    fn an_answer_keeps_the_clients_own_query_and_escapes_the_state() -> Result<(), url::ParseError>
    {
        let redirect = Url::parse("http://127.0.0.1:7/cb?tab=2")?;
        let to = answered(redirect.clone(), &[("code", "kmcc_a")], Some("a&code=b#c"));
        assert_eq!(
            to.as_str(),
            "http://127.0.0.1:7/cb?tab=2&code=kmcc_a&state=a%26code%3Db%23c"
        );
        let long = "s".repeat(STATE_BYTES + 1);
        let to = answered(redirect, &[("error", "invalid_request")], Some(&long));
        assert_eq!(
            to.as_str(),
            "http://127.0.0.1:7/cb?tab=2&error=invalid_request"
        );
        Ok(())
    }
}
