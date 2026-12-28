// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /internal/compute/v1/access:check` (ACC-1): a compute asks whether a session may open on it.
//!
//! **The caller** is a member with its compute-internal token. It asks about one compute only, its own: the body's
//! `compute_id` must be `<workspace>/<compute>` of the token's live member, compared whole; another one is `403`.
//!
//! **The subject** is the principal the session would run as, by its id. Two cases:
//! - `token`: the compute proved the subject itself. Allowed only for a platform bearer token (`method` `oidc`) with no
//!   `delegated_by`, or for a certificate (`mtls`) with `delegated_by` this install's own statements program. Any
//!   other way of proving it, a missing `method` included, is `unknown_subject`. `subject.tenant` decides nothing: the
//!   workspace is the member's own.
//! - `program`: the platform MCP's certificate and what it says about a person: the subject, the `actor` (the OAuth
//!   client) and the `jti`. The token must be live in `mcp_token_ids` for that principal and client, with MCP on in the
//!   workspace; revoking a token deletes its row. The answer names the principal; its tenant is the organization.
//!   The program is known by its name only: its certificate's fingerprint must be well formed and goes into the
//!   record of a refusal, but it is not compared with the certificates this install issued.
//!
//! The principal's state, the token's row and `RUN` on the compute are read in one transaction.
//!
//! **A refusal** is `200` with `allowed: false` and a `reason`. One for `RUN` is counted and recorded as the statement
//! route's is (`crate::statement_access`); a refusal that cannot be recorded is `503`, which a compute never reads
//! as allowed. A compute hidden from the principal is `no_run` too, recorded with no chain, as the statement route's
//! access check records it. `token_not_live` and `actor_mismatch` are recorded the same way, under their own reason:
//! the principal is known by then. `unknown_subject` and `program_not_allowed` have no principal to record against.
//! `deactivated` is recorded only when the `RUN` check is what found it.
//! Every refusal's reason goes to the compute, never to a person, and is counted by reason in
//! `krishiv_platform_access_check_refused_total`.
//!
//! The compute names the principal, so a compute that lies can use up that principal's denial caps for a minute
//! (10 a key, 100 a principal, `crate::statement_access`): denials past a cap are counted, not recorded. Its token
//! reaches no principal outside its own organization.
//!
//! A record names the session and, for `program`, the token and the fingerprint. For `token` its token id is empty:
//! the token of the request is the compute's, not the person's. The address and user agent are the compute's.
//!
//! **With `grant: true`** an allowed session gets a grant (`crate::session_grants`), and the answer names the principal
//! for both kinds and what the request sent of `actor`, `delegated_by` and `acting_app`, refused or not. A principal
//! known here that is deactivated, deleted or gone from the workspace is then `deactivated`. The token of a `program`
//! session whose grant is known was checked at its open and is not checked again, nor named in a record: a client's
//! token ends long before its session. What the token came from is checked instead, there and at every renewal: the
//! person's sign-in to the client, with MCP on in the workspace (`is_signed_in`). Without `grant: true` the answer
//! is what it was before there were grants.
//!
//! `groups` is empty: the store has no groups of a principal yet. The role is always `user`.

use std::sync::Arc;

use axum::Extension;
use axum::extract::State;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::internal::{
    CallerKind, InternalCaller, Object, Program, TokenCaller, TokenKind,
};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::workspace_token::compute_name;
use krishiv_platform_api::{ApiJson, Audit, HttpError, Listener, Method, RouteEntry, store_cause};
use krishiv_platform_computes::statement_api::{RUN_ACTION, RunDecision};
use krishiv_platform_identity::authority::ROLE_STATEMENTS;
use krishiv_platform_identity::compute_token::SignerSlot;
use krishiv_platform_mcp::internal::MCP_ROLE;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, McpClientId, OrgId, PlatformId as _, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::act_as::principal_uuid;
use crate::install_authority::InstallAuthority;
use crate::serve::ServeError;
use crate::session_grants::{Bound, Named, SessionGrant};
use crate::statement_access::{DecisionStatements, SessionAsked, commit, failure};

/// The engine's word for a platform bearer token it verified.
const METHOD_BEARER: &str = "oidc";
/// The engine's word for a client certificate.
const METHOD_CERTIFICATE: &str = "mtls";
/// The body's limit: ids and short names.
pub(crate) const BODY_LIMIT: usize = 16 * 1024;
/// The most characters of an id that a record keeps.
const ID_LIMIT: usize = 256;

static ANSWERS: &[Answer] = &[Answer::json(
    200,
    "Whether the session may open; when not, why.",
    schema::<AccessAnswer>,
)];

/// `POST /internal/compute/v1/access:check`.
pub static ACCESS_CHECK: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/compute/v1/access:check",
    Listener::ComputeInternal,
    &[CallerKind::Compute { workload: None }],
    Object::Itself,
    Audit::Action(RUN_ACTION),
)
.records_own_denials()
.body_limit(BODY_LIMIT)
.phase(1)
.doc(Doc {
    operation_id: "check_compute_access",
    summary: "Whether a principal may open a session on the calling compute.",
    request: Some(schema::<AccessRequest>),
    answers: ANSWERS,
});

/// How the compute proved who asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccessKind {
    /// The compute proved the subject: a platform token, or `platformd`'s own certificate acting for them.
    Token,
    /// A program whose sessions `platformd` confirms one by one.
    Program,
}

/// The privilege asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
pub enum AccessVerb {
    /// Running statements on the compute.
    #[serde(rename = "RUN")]
    Run,
}

/// The principal the session would run as.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AccessSubject {
    /// The principal's id.
    pub name: String,
    /// The tenant the compute read; it decides nothing.
    #[serde(default)]
    pub tenant: Option<String>,
    /// How the compute proved it; `token` only.
    #[serde(default)]
    pub method: Option<String>,
}

/// The program that asks for the subject.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AccessProgram {
    /// `<program>/<role>` of the certificate.
    pub name: String,
    /// The certificate's SHA-256 fingerprint: 64 hexadecimal digits.
    pub sha256: String,
}

/// One session about to open. `actor`, `jti` and `program` are present exactly when `kind` is `program`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AccessRequest {
    /// How the compute proved who asks.
    pub kind: AccessKind,
    /// The calling compute: `<workspace>/<compute>`.
    pub compute_id: String,
    /// The privilege asked about.
    pub verb: AccessVerb,
    /// The session about to open: 1 to 256 characters, no control character.
    pub session_id: String,
    /// Who it would run as.
    pub subject: AccessSubject,
    /// The certificate's name that acted for the subject; `token` only.
    #[serde(default)]
    pub delegated_by: Option<String>,
    /// The OAuth client acting for the subject.
    #[serde(default)]
    pub actor: Option<String>,
    /// The id of the token the program verified: 1 to 256 characters, no control character.
    #[serde(default)]
    pub jti: Option<String>,
    /// The program.
    #[serde(default)]
    pub program: Option<AccessProgram>,
    /// Whether the compute asks for a grant of the session.
    #[serde(default)]
    pub grant: bool,
    /// The app the session is for, recorded with the grant; it decides nothing.
    #[serde(default)]
    pub acting_app: Option<String>,
}

/// Why a session may not open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccessReason {
    /// The principal holds no `RUN` on the compute.
    NoRun,
    /// No active principal, or not proven in a way `platformd` takes.
    UnknownSubject,
    /// The token is unknown, revoked or expired, or MCP is off. Of a session whose grant is known: the person's
    /// sign-in to the client has ended, or MCP is off.
    TokenNotLive,
    /// The token belongs to another client.
    ActorMismatch,
    /// This program may not open sessions.
    ProgramNotAllowed,
    /// The principal is known here and is deactivated, deleted or no member of the workspace any more; only when a
    /// grant is asked for or renewed.
    Deactivated,
    /// A renewal of a grant that is unknown, closed, another session's or too long not renewed.
    UnknownGrant,
}

impl AccessReason {
    /// The reason of a refused `RUN`; `left`: the principal is no member of the workspace any more.
    pub(crate) const fn no_run(left: bool) -> Self {
        if left { Self::Deactivated } else { Self::NoRun }
    }

    /// The reason as the answer writes it, for the counter's label.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::NoRun => "no_run",
            Self::UnknownSubject => "unknown_subject",
            Self::TokenNotLive => "token_not_live",
            Self::ActorMismatch => "actor_mismatch",
            Self::ProgramNotAllowed => "program_not_allowed",
            Self::Deactivated => "deactivated",
            Self::UnknownGrant => "unknown_grant",
        }
    }
}

/// The principal of a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AccessPrincipal {
    /// The principal's id.
    pub name: String,
    /// The organization's id.
    pub tenant: String,
    /// Its groups; none yet.
    pub groups: Vec<String>,
    /// Always `user`.
    pub role: String,
}

impl AccessPrincipal {
    pub(crate) fn of(org_id: Uuid, principal: Uuid) -> Self {
        Self {
            name: principal.to_string(),
            tenant: OrgId::from_uuid(org_id).to_string(),
            groups: Vec::new(),
            role: "user".to_owned(),
        }
    }
}

/// The answer: `reason` when not allowed; `principal` and `actor` when a `program` session is. With a grant asked for
/// or renewed, `principal` whenever it is known, and `actor`, `delegated_by` and `acting_app` as sent.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AccessAnswer {
    /// Whether the session may open.
    pub allowed: bool,
    /// Why not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<AccessReason>,
    /// Who the session runs as.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal: Option<AccessPrincipal>,
    /// The OAuth client acting for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// The certificate's name that acted for the subject.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegated_by: Option<String>,
    /// The app the session is for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acting_app: Option<String>,
    /// The session's grant, when it was asked for or renewed and the session is allowed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant: Option<SessionGrant>,
}

impl AccessAnswer {
    pub(crate) const fn allowed() -> Self {
        Self {
            allowed: true,
            reason: None,
            principal: None,
            actor: None,
            delegated_by: None,
            acting_app: None,
            grant: None,
        }
    }

    pub(crate) const fn refused(reason: AccessReason) -> Self {
        Self {
            allowed: false,
            reason: Some(reason),
            principal: None,
            actor: None,
            delegated_by: None,
            acting_app: None,
            grant: None,
        }
    }
}

/// What the route reads.
#[derive(Clone)]
pub(crate) struct SessionAccess {
    store: Store,
    pub(crate) decisions: DecisionStatements,
    authority: Option<Arc<InstallAuthority>>,
    metrics: Arc<Metrics>,
    /// Signs the gateway's tokens (`crate::gateway_token`); empty until [`Self::with_signer`] and before `init`.
    pub(crate) signer: SignerSlot,
}

impl SessionAccess {
    /// Counts `answer` if it refuses, for a check and for a renewal.
    pub(crate) fn count_refusal(&self, answer: &AccessAnswer) {
        if let Some(reason) = answer.reason {
            self.metrics.access_check_refused(reason.as_str());
        }
    }
}

impl SessionAccess {
    /// Over `store`, with denials counted in the minutes of `clock`, trusting the statements program
    /// of `authority` to act for principals; without one no certificate does. Refusals are counted in `metrics`.
    pub(crate) fn new(
        store: Store,
        clock: Arc<dyn Clock>,
        authority: Option<Arc<InstallAuthority>>,
        metrics: Arc<Metrics>,
    ) -> Self {
        Self {
            decisions: DecisionStatements::new(store.clone(), clock),
            store,
            authority,
            metrics,
            signer: SignerSlot::default(),
        }
    }

    /// With the signer in `signer` for the gateway's tokens.
    pub(crate) fn with_signer(self, signer: SignerSlot) -> Self {
        Self { signer, ..self }
    }

    /// The name of this install's statements program; `None` before `init` or without an authority.
    async fn statements_program(&self) -> Result<Option<String>, ApiError> {
        let Some(authority) = &self.authority else {
            return Ok(None);
        };
        let certificate = authority.statements_certificate().await.map_err(|e| {
            ApiError::new(
                ErrorCode::Unavailable,
                "The access check is not available right now; try again.",
            )
            .with_cause(match &e {
                ServeError::Store(e) => store_cause(e),
                ServeError::Timeout(_) => {
                    Cause::new("the install authority: a store step timed out")
                }
                ServeError::AuthorityMismatch { .. } => {
                    Cause::new("the install authority is not the recorded one")
                }
                _ => Cause::new("the install authority cannot be read"),
            })
        })?;
        Ok(certificate.map(|c| {
            c.authority()
                .program_uri(Program::Platformd, ROLE_STATEMENTS)
        }))
    }

    /// The workspace of `member`, and its compute, which must be the one `compute_id` names.
    pub(crate) async fn begin(
        &self,
        member: &TokenCaller,
        compute_id: &str,
    ) -> Result<(TenantTx, Uuid), ApiError> {
        let mut tx = self
            .store
            .workspace(member.org_id, member.workspace_id)
            .await
            .map_err(|e| failure(&e))?;
        let compute = own_compute(&mut tx, member).await?;
        if compute_id
            != compute_name(
                WorkspaceId::from_uuid(member.workspace_id),
                ComputeId::from_uuid(compute),
            )
        {
            return Err(not_this_compute());
        }
        Ok((tx, compute))
    }

    /// `RUN` on `compute` for `principal`; a refusal is recorded in `tx`, which the caller commits before it answers.
    pub(crate) async fn decide(
        &self,
        tx: &mut TenantTx,
        principal: Uuid,
        recorder: &Recorder,
        asked: Option<&SessionAsked<'_>>,
        member: &TokenCaller,
        compute: Uuid,
    ) -> Result<RunDecision, ApiError> {
        let decision = self
            .decisions
            .decide_and_record(tx, principal, recorder, asked, member.workspace_id, compute)
            .await?;
        if matches!(decision, RunDecision::Hidden) {
            self.decisions
                .record_hidden(tx, principal, recorder, asked, compute)
                .await?;
        }
        Ok(decision)
    }

    async fn check(
        &self,
        caller: &InternalCaller,
        recorder: &Recorder,
        request: &AccessRequest,
    ) -> Result<AccessAnswer, ApiError> {
        let member = member_of(caller)?;
        let program = program_fields(request)?;
        let bound = bound(member, request)?;
        well_formed(request)?;
        // Read before the transaction: the first read after a start may make the certificate.
        let trusted = match (&program, request.subject.method.as_deref()) {
            (None, Some(METHOD_CERTIFICATE)) => self.statements_program().await?,
            _ => None,
        };
        let refused = |reason, principal| {
            let answer = AccessAnswer::refused(reason);
            Ok(match &bound {
                Some(bound) => bound.answer(answer, principal),
                None => answer,
            })
        };
        let (mut tx, compute) = self.begin(member, &request.compute_id).await?;
        if let Some((_, _, name)) = program {
            if name != confirmed_program() {
                return refused(AccessReason::ProgramNotAllowed, None);
            }
        } else if !proven(request, trusted.as_deref()) {
            return refused(AccessReason::UnknownSubject, None);
        }
        let named = match &bound {
            Some(bound) => bound.named(&mut tx, &request.subject.name).await?,
            None => active_principal(&mut tx, member.org_id, &request.subject.name)
                .await?
                .map_or(Named::Unknown, Named::Active),
        };
        let principal = match named {
            Named::Active(id) => id,
            Named::Ended(id) => return refused(AccessReason::Deactivated, Some(id)),
            Named::Unknown => return refused(AccessReason::UnknownSubject, None),
        };
        // Allowed for the grant the session has, not for its token.
        let mut known = false;
        // The token a refusal's record names: only one that was checked.
        let mut checked = None;
        if let Some((actor, jti, _)) = program {
            known = match &bound {
                Some(bound) => bound.is_known(&mut tx, principal).await?,
                None => false,
            };
            let refusal = if known {
                (!is_signed_in(&mut tx, member, principal, actor).await?)
                    .then_some(AccessReason::TokenNotLive)
            } else {
                checked = Some(jti);
                token_refusal(&mut tx, member, principal, actor, jti).await?
            };
            if let Some(reason) = refusal {
                self.decisions
                    .record_refused(
                        &mut tx,
                        principal,
                        recorder,
                        Some(&asked(request, checked)),
                        reason.as_str(),
                        compute,
                    )
                    .await?;
                commit(tx, true).await?;
                return refused(reason, Some(principal));
            }
        }
        let asked = asked(request, checked);
        let decision = self
            .decide(&mut tx, principal, recorder, Some(&asked), member, compute)
            .await?;
        if !matches!(decision, RunDecision::Allowed { .. }) {
            let left = match &bound {
                Some(bound) if matches!(decision, RunDecision::Hidden) => {
                    bound.has_left(&mut tx, principal).await?
                }
                _ => false,
            };
            commit(tx, true).await?;
            return refused(AccessReason::no_run(left), Some(principal));
        }
        if let Some(bound) = &bound {
            let grant = bound.open(&mut tx, principal, known).await?;
            commit(tx, false).await?;
            let answer = AccessAnswer {
                grant: Some(grant),
                ..AccessAnswer::allowed()
            };
            return Ok(bound.answer(answer, Some(principal)));
        }
        commit(tx, false).await?;
        Ok(match program {
            None => AccessAnswer::allowed(),
            Some((actor, _, _)) => AccessAnswer {
                principal: Some(AccessPrincipal::of(member.org_id, principal)),
                actor: Some(actor.to_owned()),
                ..AccessAnswer::allowed()
            },
        })
    }
}

/// The handler of [`ACCESS_CHECK`].
pub(crate) async fn check_access(
    State(state): State<SessionAccess>,
    Extension(caller): Extension<InternalCaller>,
    recorder: Recorder,
    ApiJson(request): ApiJson<AccessRequest>,
) -> Result<ApiJson<AccessAnswer>, HttpError> {
    let answer = state
        .check(&caller, &recorder, &request)
        .await
        .map_err(HttpError)?;
    state.count_refusal(&answer);
    Ok(ApiJson(answer))
}

/// The one program whose sessions are confirmed here: the data plane's platform MCP.
pub(crate) fn confirmed_program() -> String {
    format!("{}/{MCP_ROLE}", Program::Dataplane.as_str())
}

/// The `actor`, `jti` and program name of a `program` request, `None` for a `token` one; `400` when the fields
/// are not the kind's.
fn program_fields(request: &AccessRequest) -> Result<Option<(&str, &str, &str)>, ApiError> {
    let fields = (
        request.actor.as_deref(),
        request.jti.as_deref(),
        request.program.as_ref(),
    );
    match (request.kind, fields) {
        (AccessKind::Token, (None, None, None)) => Ok(None),
        (AccessKind::Program, (Some(actor), Some(jti), Some(program)))
            if request.delegated_by.is_none() =>
        {
            Ok(Some((actor, jti, &program.name)))
        }
        _ => Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "`actor`, `jti` and `program` go with the kind `program` and only with it; `delegated_by` with `token`.",
        )),
    }
}

/// What the grant of the session is bound to, when one is asked for; `400` when it cannot be.
fn bound<'a>(
    member: &'a TokenCaller,
    request: &'a AccessRequest,
) -> Result<Option<Bound<'a>>, ApiError> {
    if !request.grant {
        return match request.acting_app {
            None => Ok(None),
            Some(_) => Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "`acting_app` goes with `grant` only.",
            )),
        };
    }
    Bound::new(
        member,
        &request.session_id,
        request.actor.as_deref(),
        request.delegated_by.as_deref(),
        request.acting_app.as_deref(),
    )
    .map(Some)
}

/// What a refusal's record says was asked; `token_id`: the token, when it was checked.
fn asked<'a>(request: &'a AccessRequest, token_id: Option<&'a str>) -> SessionAsked<'a> {
    SessionAsked {
        token_id,
        session_id: &request.session_id,
        program_sha256: request.program.as_ref().map(|p| p.sha256.as_str()),
    }
}

/// `400` when what a refusal's record keeps cannot be an id or a fingerprint.
fn well_formed(request: &AccessRequest) -> Result<(), ApiError> {
    let id = |text: &str| {
        (1..=ID_LIMIT).contains(&text.chars().count()) && !text.chars().any(char::is_control)
    };
    let fingerprint = |text: &str| text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit());
    let message = if !id(&request.session_id) {
        "`session_id` is 1 to 256 characters with no control character."
    } else if !request.jti.as_deref().is_none_or(id) {
        "`jti` is 1 to 256 characters with no control character."
    } else if !request
        .program
        .as_ref()
        .is_none_or(|program| fingerprint(&program.sha256))
    {
        "`program.sha256` is 64 hexadecimal digits."
    } else {
        return Ok(());
    };
    Err(ApiError::new(ErrorCode::InvalidRequest, message))
}

/// Whether a `token` request's subject was proven in a way `platformd` takes; `trusted`: its statements program's name.
fn proven(request: &AccessRequest, trusted: Option<&str>) -> bool {
    match (
        request.subject.method.as_deref(),
        request.delegated_by.as_deref(),
    ) {
        (Some(METHOD_BEARER), None) => true,
        (Some(METHOD_CERTIFICATE), Some(by)) => trusted == Some(by),
        _ => false,
    }
}

/// The member that calls, `403` when the caller is none.
pub(crate) fn member_of(caller: &InternalCaller) -> Result<&TokenCaller, ApiError> {
    match caller {
        InternalCaller::Token(member) if member.kind == TokenKind::Compute => Ok(member),
        _ => Err(not_this_compute()),
    }
}

/// The compute of the token's member, `403` when the member is gone or has ended.
async fn own_compute(tx: &mut TenantTx, member: &TokenCaller) -> Result<Uuid, ApiError> {
    sqlx::query_scalar(
        "SELECT compute_id FROM compute_members WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
         AND state NOT IN ('stopped', 'failed')",
    )
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(member.holder_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| failure(&StoreError::Database(e)))?
    .ok_or_else(not_this_compute)
}

/// The active principal of `org_id` whose id is `name`, in lower case as the answer writes it; a team is none, since
/// nobody signs in as one.
async fn active_principal(
    tx: &mut TenantTx,
    org_id: Uuid,
    name: &str,
) -> Result<Option<Uuid>, ApiError> {
    let Some(id) = principal_uuid(name).filter(|id| id.to_string() == name) else {
        return Ok(None);
    };
    sqlx::query_scalar(
        "SELECT id FROM principals WHERE org_id = $1 AND id = $2 AND state = 'active' AND kind <> 'team'",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| failure(&StoreError::Database(e)))
}

/// Why the token `jti` may not act for `principal` through `actor`; `None` when it may.
async fn token_refusal(
    tx: &mut TenantTx,
    member: &TokenCaller,
    principal: Uuid,
    actor: &str,
    jti: &str,
) -> Result<Option<AccessReason>, ApiError> {
    // The live row of `crate::mcp_tokens`, with its client answered instead of asked for.
    let client: Option<String> = sqlx::query_scalar(
        "SELECT t.client_id::text FROM mcp_token_ids t \
         JOIN principals p ON p.org_id = t.org_id AND p.id = t.principal_id \
         JOIN workspaces w ON w.org_id = t.org_id AND w.id = t.workspace_id \
         LEFT JOIN workspace_agent_settings s \
           ON s.org_id = t.org_id AND s.workspace_id = t.workspace_id \
         WHERE t.org_id = $1 AND t.workspace_id = $2 AND t.jti = $3 AND t.principal_id = $4 \
           AND t.expires_at > now() AND p.kind = 'person' AND p.state = 'active' \
           AND w.deleted_at IS NULL AND coalesce(s.mcp_enabled, true)",
    )
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(jti)
    .bind(principal)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| failure(&StoreError::Database(e)))?;
    Ok(match client {
        None => Some(AccessReason::TokenNotLive),
        Some(client) if client != actor => Some(AccessReason::ActorMismatch),
        Some(_) => None,
    })
}

/// Whether `principal` is still signed in to the client `actor` in the member's workspace, with MCP on there: what a
/// session of kind `program` rests on once it is open. Ending the sign-in deletes its consent.
pub(crate) async fn is_signed_in(
    tx: &mut TenantTx,
    member: &TokenCaller,
    principal: Uuid,
    actor: &str,
) -> Result<bool, ApiError> {
    // A sign-in is always to a registered client.
    let Ok(client) = actor.parse::<McpClientId>() else {
        return Ok(false);
    };
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM oauth_consents c \
         JOIN workspaces w ON w.org_id = c.org_id AND w.id = c.workspace_id \
         LEFT JOIN workspace_agent_settings s \
           ON s.org_id = c.org_id AND s.workspace_id = c.workspace_id \
         WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.principal_id = $3 AND c.client_id = $4 \
           AND c.redeemed_at IS NOT NULL AND c.expires_at > now() \
           AND w.deleted_at IS NULL AND coalesce(s.mcp_enabled, true))",
    )
    .bind(member.org_id)
    .bind(member.workspace_id)
    .bind(principal)
    .bind(client.as_uuid())
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| failure(&StoreError::Database(e)))
}

fn not_this_compute() -> ApiError {
    ApiError::new(
        ErrorCode::PermissionDenied,
        "A compute asks only about itself.",
    )
}

#[cfg(test)]
mod tests;
