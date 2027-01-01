// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /api/v1/auth/mcp-token` ([`auth::MCP_TOKEN`]): an MCP client trades a person's code, or its last refresh
//! token, for an access token of one workspace's MCP address (RFC 6749 sections 4.1.3 and 6, RFC 8707). An agent
//! trades a credential of its own (section 4.4).
//!
//! **Its own route.** The CLI's token route speaks this API's JSON; an MCP client library speaks OAuth's: a form in,
//! [`McpToken`] out, and [`McpTokenError`] for every fault, the frame's too (`refusal`).
//!
//! **One transaction** spends the code or the refresh token, asks again whether the person may use the workspace,
//! and writes the token's live row and its audit record. A crash leaves none of them, and a token whose row is not
//! there is refused. A refusal that ends a consent is committed as well.
//!
//! **An agent** signs in with a credential's id and secret, in a workspace where it holds a role. Its token ends no
//! later than the credential does and has no refresh token: the agent asks again. Revoking the credential, suspending
//! or deleting the agent ends the tokens at once.
//!
//! **The token** is signed by the install's `platform` key ([`crate::signer`]), which `platformd` loads for its local
//! computes; before that there is no key and the route answers `503`.

use std::net::SocketAddr;
use std::time::SystemTime;

use axum::Extension;
use axum::extract::State;
use axum::extract::connect_info::ConnectInfo;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::onboarding::announce;
use krishiv_platform_api::{ApiForm, ApiJson, HttpError};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::onboarding::{PersonStep, turns_done};
use krishiv_platform_store::records::audit::{
    self, AuditRecord, Object, Outcome as RecordOutcome, Party, PrincipalKind, RecordTable,
    write_record,
};
use krishiv_platform_types::{
    AgentCredentialId, ApiError, ErrorCode, McpClientId, PersonId, PlatformId as _, Secret,
    ServicePrincipalId, SupportId, WorkspaceId,
};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::agent;
use crate::auth::{self, McpToken, McpTokenError, McpTokenRequest};
use crate::device_routes::{
    INVALID_GRANT, UNSUPPORTED_GRANT_TYPE, device_failure, grant_error, not_ready, public_record,
};
use crate::mcp_routes::{Target, UNKNOWN_CLIENT, database, member_of, workspace_at};
use crate::mcp_sign_in::{self, CODE_PREFIX, Grant, REFRESH_PREFIX, Spent};
use crate::own::open;
use crate::routes::{AuthApi, Caller as From, commit, internal, store_failure};
use crate::signer::{MCP_TOKEN_LIFE, McpHolder, McpSubject, Signer};

/// The class of a request whose `resource` is not the MCP address of a workspace here.
pub const INVALID_TARGET: &str = "KRISHIV_INVALID_TARGET";

/// The reason in the audit record of a code or a refresh token used a second time.
const REUSED: &str = "reused";

/// The answer to a code or a refresh token that buys nothing. One sentence for every reason, so a thief learns none.
const REFUSED: &str = "This sign-in is not valid or has ended. Sign in again.";

/// Writes an error of the route in RFC 6749 section 5.2's body.
pub(crate) fn refusal(error: &ApiError, _support: SupportId) -> Response {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let code = match error.class() {
        Some(INVALID_GRANT) => "invalid_grant",
        Some(UNSUPPORTED_GRANT_TYPE) => "unsupported_grant_type",
        Some(UNKNOWN_CLIENT) => "invalid_client",
        Some(INVALID_TARGET) => "invalid_target",
        _ => match error.status() {
            429 | 503 => "temporarily_unavailable",
            500.. => "server_error",
            _ => "invalid_request",
        },
    };
    let body = McpTokenError {
        error: code.to_owned(),
        error_description: error.message().to_owned(),
    };
    (status, ApiJson(body)).into_response()
}

/// What the client hands in.
#[derive(Clone, Copy)]
enum Asked<'a> {
    /// The proof that a person signed in.
    Person(Proof<'a>),
    /// The secret of an agent's credential.
    Agent(&'a str),
}

/// What a person's sign-in left with the client.
#[derive(Clone, Copy)]
enum Proof<'a> {
    Code {
        code: &'a str,
        redirect_uri: &'a str,
        verifier: &'a str,
    },
    Refresh(&'a str),
}

impl<'a> Asked<'a> {
    fn of(form: &'a McpTokenRequest) -> Result<Self, HttpError> {
        match required("grant_type", form.grant_type.as_deref())? {
            "authorization_code" => Ok(Self::Person(Proof::Code {
                code: required("code", form.code.as_ref().map(Secret::expose))?,
                redirect_uri: required("redirect_uri", form.redirect_uri.as_deref())?,
                verifier: required(
                    "code_verifier",
                    form.code_verifier.as_ref().map(Secret::expose),
                )?,
            })),
            "refresh_token" => Ok(Self::Person(Proof::Refresh(required(
                "refresh_token",
                form.refresh_token.as_ref().map(Secret::expose),
            )?))),
            "client_credentials" => Ok(Self::Agent(required(
                "client_secret",
                form.client_secret.as_ref().map(Secret::expose),
            )?)),
            _ => Err(grant_error(
                UNSUPPORTED_GRANT_TYPE,
                "The grant type must be authorization_code, refresh_token or client_credentials.",
            )),
        }
    }

    /// The organization the credential names.
    fn org(&self) -> Option<Uuid> {
        match self {
            Self::Person(Proof::Code { code, .. }) => mcp_sign_in::org_of(CODE_PREFIX, code),
            Self::Person(Proof::Refresh(text)) => mcp_sign_in::org_of(REFRESH_PREFIX, text),
            Self::Agent(secret) => {
                crate::opaque::split(agent::SECRET_PREFIX, secret).map(|(org, _)| org)
            }
        }
    }

    const fn grant_type(&self) -> &'static str {
        match self {
            Self::Person(Proof::Code { .. }) => "authorization_code",
            Self::Person(Proof::Refresh(_)) => "refresh_token",
            Self::Agent(_) => "client_credentials",
        }
    }
}

/// A parameter; one sent empty counts as not sent (RFC 6749 section 3.2).
fn required<'a>(name: &str, value: Option<&'a str>) -> Result<&'a str, HttpError> {
    value.filter(|v| !v.is_empty()).ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::InvalidRequest,
            format!("The parameter {name} is missing."),
        ))
    })
}

/// `POST /api/v1/auth/mcp-token`.
pub(crate) async fn issue(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiForm(form): ApiForm<McpTokenRequest>,
) -> Result<Response, HttpError> {
    let from = From::of(&headers, peer);
    let counted = match api.limits().peer(auth::MCP_TOKEN.path, from.address) {
        Ok(counted) => counted,
        Err(refused) => return Ok(refused.into_response()),
    };
    let asked = Asked::of(&form)?;
    let unknown = || grant_error(UNKNOWN_CLIENT, "This client is not registered here.");
    let client = required("client_id", form.client_id.as_deref())?;
    let client: McpHolder = match asked {
        Asked::Person(_) => client.parse::<McpClientId>().map(Into::into),
        Asked::Agent(_) => client.parse::<AgentCredentialId>().map(Into::into),
    }
    .map_err(|_| unknown())?;
    let target = Target::of(
        &api.origin(),
        required("resource", form.resource.as_deref())?,
    )
    .ok_or_else(|| {
        grant_error(
            INVALID_TARGET,
            "The resource is not the MCP address of a workspace here.",
        )
    })?;
    let refused = || grant_error(INVALID_GRANT, REFUSED);
    let Some(org_id) = asked.org() else {
        return Err(refused());
    };
    let Some(identity) = api
        .store()
        .install_identity()
        .await
        .map_err(|e| store_failure(&e))?
    else {
        return Err(not_ready());
    };
    if identity.org_id != org_id {
        return Err(refused());
    }
    // Before anything is spent: a client may try again when the key is there.
    let signer = api.mcp_signer().ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Unavailable,
            "This install cannot issue access tokens yet. Try again in a minute.",
        ))
    })?;

    let mut tx = open(&api, org_id).await?;
    let workspace = workspace_at(&mut tx, org_id, &target)
        .await
        .map_err(database)?;
    commit(tx).await?;
    // A name that is no workspace's answers as a bad code does, so the route tells no names.
    let workspace = workspace.ok_or_else(refused)?;
    let mut tx = api
        .store()
        .workspace(org_id, workspace.as_uuid())
        .await
        .map_err(|e| store_failure(&e))?;
    let grant_type = asked.grant_type();
    let support = support.map(|Extension(s)| s.to_string());
    let (proof, client) = match (asked, client) {
        (Asked::Person(proof), McpHolder::Client(client)) => (proof, client),
        (Asked::Agent(secret), McpHolder::Agent(credential)) => {
            let answer = agent_token(
                &mut tx,
                &signer,
                org_id,
                workspace,
                (credential, secret),
                &from,
                support.as_deref(),
            )
            .await?
            .ok_or_else(refused)?;
            commit(tx).await?;
            api.limits().peer_refund(counted);
            return Ok(ApiJson(answer).into_response());
        }
        _ => return Err(unknown()),
    };
    if mcp_sign_in::client(&mut tx, org_id, client.as_uuid())
        .await
        .map_err(database)?
        .is_none()
    {
        return Err(unknown());
    }
    let spent = match proof {
        Proof::Code {
            code,
            redirect_uri,
            verifier,
        } => {
            mcp_sign_in::redeem_code(
                &mut tx,
                org_id,
                workspace.as_uuid(),
                client.as_uuid(),
                code,
                redirect_uri,
                verifier,
            )
            .await
        }
        Proof::Refresh(text) => {
            mcp_sign_in::refresh(&mut tx, org_id, workspace.as_uuid(), client.as_uuid(), text).await
        }
    }
    .map_err(|e| device_failure(crate::device::DeviceError::Credential(e)))?;
    let client_id = client.to_string();
    let (grant, refresh) = match spent {
        Spent::Good { grant, refresh } => (grant, refresh),
        Spent::Refused => {
            commit(tx).await?;
            return Err(refused());
        }
        Spent::Reused(grant) => {
            // Once for each sign-in: it is gone, so a third use is an unknown one.
            let person = PersonId::from_uuid(grant.principal_id).to_string();
            let details = [
                ("kind", "mcp"),
                ("grant_type", grant_type),
                ("mcp_client", client_id.as_str()),
            ];
            let mut record = issue_record(
                &from,
                support.as_deref(),
                (PrincipalKind::Person, &person),
                &details,
            );
            record.outcome = RecordOutcome::Denied {
                chain: None,
                reason_class: Some(REUSED),
            };
            write_record(&mut tx, &record)
                .await
                .map_err(|e| store_failure(&e))?;
            commit(tx).await?;
            return Err(refused());
        }
    };
    // Dropping the transaction leaves the code or the refresh token unspent: a person who is let in again goes on.
    if member_of(&mut tx, org_id, workspace, grant.principal_id)
        .await?
        .is_none()
    {
        return Err(refused());
    }

    let jti = Uuid::new_v4();
    let token = signer
        .mcp_token(
            &McpSubject {
                org_id,
                workspace_id: workspace,
                principal_id: grant.principal_id,
                client_id: client.into(),
            },
            jti,
            SystemTime::now(),
            None,
        )
        .map_err(crate::routes::not_signed(
            "the access token could not be signed",
        ))?
        .token;
    let jti = jti.to_string();
    record_live(&mut tx, org_id, &grant, client, &jti)
        .await
        .map_err(database)?;

    let person = PersonId::from_uuid(grant.principal_id).to_string();
    let details = [
        ("kind", "mcp"),
        ("grant_type", grant_type),
        ("mcp_client", client_id.as_str()),
    ];
    let mut record = issue_record(
        &from,
        support.as_deref(),
        (PrincipalKind::Person, &person),
        &details,
    );
    record.token_id = Some(&jti);
    record.object = Some(Object {
        kind: "token",
        id: Some(&jti),
        name: None,
    });
    let first = turns_done(&mut tx, &person, PersonStep::McpConnected)
        .await
        .map_err(|e| store_failure(&e))?;
    write_record(&mut tx, &record)
        .await
        .map_err(|e| store_failure(&e))?;
    if first {
        announce(&mut tx, workspace.as_uuid(), grant.principal_id)
            .await
            .map_err(|e| store_failure(&e))?;
    }
    commit(tx).await?;
    // A good request is bounded by its code or its refresh token, and many people may share an address.
    api.limits().peer_refund(counted);
    Ok(ApiJson(McpToken {
        access_token: token,
        token_type: "Bearer".to_owned(),
        expires_in: MCP_TOKEN_LIFE.as_secs(),
        refresh_token: Some(refresh),
    })
    .into_response())
}

/// The access token an agent's credential `(id, secret)` buys in `workspace`, with its live row and its record
/// written; `None` for every reason it buys nothing. The caller commits, and drops the transaction on a refusal.
async fn agent_token(
    tx: &mut TenantTx,
    signer: &Signer,
    org_id: Uuid,
    workspace: WorkspaceId,
    (credential, secret): (AgentCredentialId, &str),
    from: &From,
    support: Option<&str>,
) -> Result<Option<McpToken>, HttpError> {
    let client_id = credential.to_string();
    let Some((agent, ends_by)) = use_credential(tx, org_id, workspace, &client_id, secret)
        .await
        .map_err(database)?
    else {
        return Ok(None);
    };
    let ends_by: Timestamp = ends_by
        .parse()
        .map_err(|_| internal("the end of an agent's credential could not be read"))?;
    let jti = Uuid::new_v4();
    let now = SystemTime::now();
    let minted = signer
        .mcp_token(
            &McpSubject {
                org_id,
                workspace_id: workspace,
                principal_id: agent,
                client_id: credential.into(),
            },
            jti,
            now,
            Some(ends_by),
        )
        .map_err(crate::routes::not_signed(
            "the access token could not be signed",
        ))?;
    let jti = jti.to_string();
    sqlx::query(
        "INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6::timestamptz)",
    )
    .bind(org_id)
    .bind(workspace.as_uuid())
    .bind(&jti)
    .bind(agent)
    .bind(&client_id)
    .bind(minted.expires_at.to_string())
    .execute(&mut **tx)
    .await
    .map_err(database)?;

    let agent = ServicePrincipalId::from_uuid(agent).to_string();
    let details = [
        ("kind", "mcp"),
        ("grant_type", "client_credentials"),
        ("mcp_client", client_id.as_str()),
    ];
    let mut record = issue_record(from, support, (PrincipalKind::Agent, &agent), &details);
    record.token_id = Some(&jti);
    record.object = Some(Object {
        kind: "token",
        id: Some(&jti),
        name: None,
    });
    write_record(tx, &record)
        .await
        .map_err(|e| store_failure(&e))?;
    let left =
        minted.expires_at.as_second() - Timestamp::try_from(now).map_or(0, Timestamp::as_second);
    Ok(Some(McpToken {
        access_token: minted.token,
        token_type: "Bearer".to_owned(),
        expires_in: u64::try_from(left).unwrap_or(0),
        refresh_token: None,
    }))
}

/// The agent a live credential belongs to and when the credential ends, with its use noted; `None` for another
/// secret, a credential that ended, an agent that is not active, and an agent with no role in the workspace.
///
/// The agent's row is locked first, as a suspension locks it, and then the credential's, as its revocation does: a
/// token is either written before those delete the agent's tokens or not at all.
async fn use_credential(
    conn: &mut PgConnection,
    org_id: Uuid,
    workspace: WorkspaceId,
    client_id: &str,
    secret: &str,
) -> Result<Option<(Uuid, String)>, sqlx::Error> {
    let agent: Option<Uuid> = sqlx::query_scalar(
        "SELECT a.id FROM agent_credentials c \
         JOIN agents a ON a.org_id = c.org_id AND a.id = c.agent_id AND a.deleted_at IS NULL \
         JOIN principals p ON p.org_id = a.org_id AND p.id = a.id AND p.kind = 'agent' AND p.state = 'active' \
         WHERE c.org_id = $1 AND c.client_id = $2 FOR SHARE OF p",
    )
    .bind(org_id)
    .bind(client_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(agent) = agent else {
        return Ok(None);
    };
    let ends_by: Option<String> = sqlx::query_scalar(
        "UPDATE agent_credentials c SET last_used_at = clock_timestamp() \
         WHERE c.org_id = $1 AND c.client_id = $2 AND c.secret_hash = $3 \
           AND c.revoked_at IS NULL AND c.expires_at > clock_timestamp() \
           AND EXISTS (SELECT 1 FROM role_bindings b \
                       JOIN workspaces w ON w.org_id = b.org_id AND w.id = b.workspace_id AND w.deleted_at IS NULL \
                       WHERE b.org_id = c.org_id AND b.workspace_id = $4 AND b.principal_id = c.agent_id) \
         RETURNING to_char(c.expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .bind(org_id)
    .bind(client_id)
    .bind(crate::token::hash(secret).to_vec())
    .bind(workspace.as_uuid())
    .fetch_optional(conn)
    .await?;
    Ok(ends_by.map(|at| (agent, at)))
}

/// The record of the route in the workspace's log, before its object or its refusal is filled in.
fn issue_record<'a>(
    from: &'a From,
    support: Option<&'a str>,
    (kind, id): (PrincipalKind, &'a str),
    details: &'a [(&'a str, &'a str)],
) -> AuditRecord<'a> {
    let mut record = public_record(&auth::MCP_TOKEN, from, support);
    record.table = RecordTable::Workspace;
    record.client = Some(audit::Client::Mcp);
    record.principal = Some(Party {
        id,
        name: None,
        kind,
    });
    record.details = details;
    record
}

/// The row that makes a token live; it goes with its consent.
async fn record_live(
    conn: &mut PgConnection,
    org_id: Uuid,
    grant: &Grant,
    client: McpClientId,
    jti: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, expires_at, consent_id) \
         VALUES ($1, $2, $3, $4, $5, clock_timestamp() + make_interval(secs => $6), $7)",
    )
    .bind(org_id)
    .bind(grant.workspace_id)
    .bind(jti)
    .bind(grant.principal_id)
    .bind(client.to_string())
    .bind(MCP_TOKEN_LIFE.as_secs_f64())
    .bind(grant.consent_id)
    .execute(conn)
    .await?;
    Ok(())
}
