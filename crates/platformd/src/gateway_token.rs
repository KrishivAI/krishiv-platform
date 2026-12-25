// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The AI gateway's token for an open session (`ai-gateway.md` section 4.0a): a compute's member exchanges the grant
//! of a session (`crate::session_grants`) for a short token of the session's principal, for one query, with
//! [`GATEWAY_TOKEN`] on the compute-internal listener. The token is [`GatewayClaims`]: only the gateway takes it.
//!
//! **Who it is for** is in the grant's own row, never in the request: the principal, the `actor` and `delegated_by`.
//! The member proves itself with its token, and the session with the grant, of which only the SHA-256 is compared.
//!
//! **Every exchange decides again**, in this order: the principal is active and still in the workspace
//! (`deactivated`), a program's session is still signed in to its client (`token_not_live`), `RUN` on the compute
//! (`no_run`), the grant is not closed and was renewed within [`SESSION_GRANT_KEPT`] (`unknown_grant`). Each is a
//! final `403` with the reason in `details.reason`; a grant that names no session of the member is `unknown_grant` at
//! once. A grant not renewed for [`LIFETIME_SECONDS`] is `409`: a renewal makes it good again.
//!
//! **The record:** an exchange that reached a decision writes exactly one `token.gateway` record, with the ids of the
//! session and the query and, for a refusal, the reason as its class. It never holds the grant or the token. `RUN` is
//! therefore decided without a record of its own ([`DecisionStatements::decide_unrecorded_in`]). A failure gives no
//! token and writes nothing.

use std::time::{Duration, SystemTime};

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderName, header};
use krishiv_platform_access::grant_routes::principal_party;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::internal::{CallerKind, InternalCaller, Object, TokenCaller};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::workspace_token::{GatewayClaims, GatewayPrincipal, Subject};
use krishiv_platform_api::{ApiJson, Audit, HttpError, Listener, Method, RouteEntry};
use krishiv_platform_computes::statement_api::RunDecision;
use krishiv_platform_identity::signer::WORKSPACE_TOKEN_LIFE;
use krishiv_platform_store::queue::housekeeping::SESSION_GRANT_KEPT;
use krishiv_platform_store::records::audit::{
    self, AuditRecord, Outcome, Party, RecordTable, write_record,
};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, PlatformId as _, Secret, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::access_check::{BODY_LIMIT, SessionAccess, is_signed_in, member_of};
use crate::session_grants::{Bound, LIFETIME_SECONDS, Named};
use crate::statement_access::{DecisionStatements, failure};

const ACTION: &str = "token.gateway";
/// The longest `query_id`.
const QUERY_ID_LIMIT: usize = 128;
/// The refusal that is not final: the record's class, and the reason of the `409`.
const NOT_RENEWED: &str = "grant_not_renewed";

static ANSWERS: &[Answer] = &[Answer::json(
    200,
    "The token, and how long it lives. A 403 is final and names its reason in `details.reason`; a 409 asks for a \
     renewal of the grant.",
    schema::<GatewayTokenAnswer>,
)];

/// `POST /internal/compute/v1/identity/gateway-token`.
pub(crate) static GATEWAY_TOKEN: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/compute/v1/identity/gateway-token",
    Listener::ComputeInternal,
    &[CallerKind::Compute { workload: None }],
    Object::Itself,
    Audit::Action(ACTION),
)
.records_own_denials()
.body_limit(BODY_LIMIT)
.phase(1)
.doc(Doc {
    operation_id: "create_gateway_token",
    summary: "Exchange the grant of a session open on the calling compute for a token of the AI gateway.",
    request: Some(schema::<GatewayTokenRequest>),
    answers: ANSWERS,
});

/// The session, its grant and the query the token is for.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewayTokenRequest {
    /// The calling member's compute, `<workspace id>/<compute id>`.
    pub compute_id: String,
    /// The session the grant was opened for.
    pub session_id: String,
    /// The grant's id.
    pub grant_id: Secret,
    /// The query that calls the gateway, for the record: 1 to 128 visible ASCII characters.
    pub query_id: String,
    /// How long the token is wanted for, at least 1; the token may live shorter.
    pub lifetime_seconds: u32,
}

/// The token.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct GatewayTokenAnswer {
    /// The bearer token for the AI gateway.
    pub token: Secret,
    /// How long it lives from this answer.
    pub expires_in_seconds: u32,
}

/// Why an exchange gives no token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    Deactivated,
    TokenNotLive,
    NoRun,
    UnknownGrant,
    NotRenewed,
}

impl Refusal {
    const fn reason(self) -> &'static str {
        match self {
            Self::Deactivated => "deactivated",
            Self::TokenNotLive => "token_not_live",
            Self::NoRun => "no_run",
            Self::UnknownGrant => "unknown_grant",
            Self::NotRenewed => NOT_RENEWED,
        }
    }

    fn error(self) -> ApiError {
        let (code, message) = match self {
            Self::NotRenewed => (
                ErrorCode::Conflict,
                "The session's grant was not renewed in time; renew it and ask again.",
            ),
            _ => (
                ErrorCode::PermissionDenied,
                "The session may not use the AI gateway any more.",
            ),
        };
        let facts = [("reason".to_owned(), self.reason().into())];
        ApiError::new(code, message).with_facts(facts.into_iter().collect())
    }
}

/// The session's row, found by its grant.
#[derive(sqlx::FromRow)]
struct Grant {
    principal_id: Uuid,
    actor: Option<String>,
    delegated_by: Option<String>,
    /// Not closed, and renewed within [`SESSION_GRANT_KEPT`].
    kept: bool,
    /// Renewed within [`LIFETIME_SECONDS`].
    live: bool,
    /// The kind of the principal; `None` when it is deleted.
    kind: Option<String>,
}

impl Grant {
    async fn find(
        tx: &mut TenantTx,
        member: &TokenCaller,
        request: &GatewayTokenRequest,
    ) -> Result<Option<Self>, ApiError> {
        sqlx::query_as(
            "SELECT g.principal_id, g.actor, g.delegated_by, \
             g.closed_at IS NULL AND g.renewed_at > now() - make_interval(secs => $6) AS kept, \
             g.renewed_at > now() - make_interval(secs => $7) AS live, p.kind \
             FROM session_grants g LEFT JOIN principals p ON p.org_id = g.org_id AND p.id = g.principal_id \
             WHERE g.org_id = $1 AND g.workspace_id = $2 AND g.member_id = $3 AND g.session_id = $4 \
             AND g.id_sha256 = $5",
        )
        .bind(member.org_id)
        .bind(member.workspace_id)
        .bind(member.holder_id)
        .bind(&request.session_id)
        .bind(Sha256::digest(request.grant_id.expose()).to_vec())
        .bind(SESSION_GRANT_KEPT.as_secs_f64())
        .bind(f64::from(LIFETIME_SECONDS))
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| failure(&StoreError::Database(e)))
    }

    /// Why the session gets no token now, in the order of the module documentation.
    async fn refusal(
        &self,
        tx: &mut TenantTx,
        bound: &Bound<'_>,
        member: &TokenCaller,
        compute: Uuid,
    ) -> Result<Option<Refusal>, ApiError> {
        let principal = self.principal_id;
        if !matches!(
            bound.named(tx, &principal.to_string()).await?,
            Named::Active(_)
        ) || bound.has_left(tx, principal).await?
        {
            return Ok(Some(Refusal::Deactivated));
        }
        if let Some(actor) = &self.actor
            && !is_signed_in(tx, member, principal, actor).await?
        {
            return Ok(Some(Refusal::TokenNotLive));
        }
        let decision =
            DecisionStatements::decide_unrecorded_in(tx, principal, member.workspace_id, compute)
                .await?;
        Ok(if !matches!(decision, RunDecision::Allowed { .. }) {
            Some(Refusal::NoRun)
        } else if !self.kept {
            Some(Refusal::UnknownGrant)
        } else if !self.live {
            Some(Refusal::NotRenewed)
        } else {
            None
        })
    }

    fn claims(&self, member: &TokenCaller) -> Result<GatewayClaims, ApiError> {
        let kind = match self.kind.as_deref() {
            Some("person") => GatewayPrincipal::Person,
            Some("service") => GatewayPrincipal::Service,
            Some("agent") => GatewayPrincipal::Agent,
            _ => return Err(no_token("the session's principal is of no kind that acts")),
        };
        let subject = Subject {
            org_id: member.org_id,
            workspace_id: WorkspaceId::from_uuid(member.workspace_id),
            principal_id: self.principal_id,
        };
        Ok(GatewayClaims::new(
            subject,
            kind,
            self.actor.clone(),
            self.delegated_by.clone(),
        ))
    }
}

impl SessionAccess {
    async fn gateway_token(
        &self,
        caller: &InternalCaller,
        recorder: &Recorder,
        request: &GatewayTokenRequest,
    ) -> Result<GatewayTokenAnswer, ApiError> {
        let member = member_of(caller)?;
        let bound = Bound::new(member, &request.session_id, None, None, None)?;
        check(request)?;
        let (mut tx, compute) = self.begin(member, &request.compute_id).await?;
        let grant = Grant::find(&mut tx, member, request).await?;
        let refusal = match &grant {
            Some(grant) => grant.refusal(&mut tx, &bound, member, compute).await?,
            None => Some(Refusal::UnknownGrant),
        };
        let answer = match (&grant, refusal) {
            (Some(grant), None) => Ok(self.sign(
                &grant.claims(member)?,
                request.lifetime_seconds,
                SystemTime::now(),
            )?),
            (_, refusal) => Err(refusal.unwrap_or(Refusal::UnknownGrant)),
        };
        let principal = grant.map(|g| g.principal_id);
        let refused = answer.as_ref().err().copied();
        record(
            &mut tx,
            recorder,
            principal,
            compute,
            request,
            refused,
        )
        .await?;
        tx.commit().await.map_err(|e| failure(&e))?;
        answer.map_err(Refusal::error)
    }

    fn sign(
        &self,
        claims: &GatewayClaims,
        lifetime_seconds: u32,
        now: SystemTime,
    ) -> Result<GatewayTokenAnswer, ApiError> {
        let signer = self
            .signer
            .get()
            .ok_or_else(|| no_token("no signer is loaded for the gateway's token"))?;
        let life = Duration::from_secs(lifetime_seconds.into()).min(WORKSPACE_TOKEN_LIFE);
        let minted = signer
            .gateway_token(claims, life, now)
            .map_err(|_| no_token("the gateway's token could not be signed"))?;
        Ok(GatewayTokenAnswer {
            token: minted.token,
            expires_in_seconds: u32::try_from(life.as_secs()).unwrap_or(lifetime_seconds),
        })
    }
}

/// `400` for a query id that no record can hold, or a token of no time.
fn check(request: &GatewayTokenRequest) -> Result<(), ApiError> {
    let id = &request.query_id;
    if !(1..=QUERY_ID_LIMIT).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "`query_id` is 1 to 128 visible ASCII characters.",
        ));
    }
    if request.lifetime_seconds == 0 {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "`lifetime_seconds` is at least 1.",
        ));
    }
    Ok(())
}

/// The one record of an exchange, in `tx`; `principal` is `None` for a grant that names no session.
async fn record(
    tx: &mut TenantTx,
    recorder: &Recorder,
    principal: Option<Uuid>,
    compute: Uuid,
    request: &GatewayTokenRequest,
    refused: Option<Refusal>,
) -> Result<(), ApiError> {
    let party = match principal {
        Some(id) => Some(principal_party(tx, id).await?),
        None => None,
    };
    let compute = ComputeId::from_uuid(compute).to_string();
    let outcome = refused.map_or(Outcome::Allowed, |refusal| Outcome::Denied {
        chain: None,
        reason_class: Some(refusal.reason()),
    });
    let mut record = AuditRecord::new(Uuid::new_v4(), RecordTable::Workspace, ACTION, outcome);
    recorder.fill(&mut record);
    record.principal = party.as_ref().map(|(id, kind)| Party {
        id,
        name: None,
        kind: *kind,
    });
    record.object = Some(audit::Object {
        kind: "compute",
        id: Some(&compute),
        name: None,
    });
    record.compute_id = Some(&compute);
    record.session_id = Some(&request.session_id);
    record.query_id = Some(&request.query_id);
    write_record(tx, &record)
        .await
        .map(|_| ())
        .map_err(|e| failure(&e))
}

fn no_token(cause: &'static str) -> ApiError {
    ApiError::new(
        ErrorCode::Unavailable,
        "The AI gateway's token is not available right now; try again.",
    )
    .with_cause(Cause::new(cause))
}

/// The handler of [`GATEWAY_TOKEN`].
pub(crate) async fn create_gateway_token(
    State(state): State<SessionAccess>,
    Extension(caller): Extension<InternalCaller>,
    recorder: Recorder,
    ApiJson(request): ApiJson<GatewayTokenRequest>,
) -> Result<([(HeaderName, &'static str); 1], ApiJson<GatewayTokenAnswer>), HttpError> {
    let answer = state
        .gateway_token(&caller, &recorder, &request)
        .await
        .map_err(HttpError)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], ApiJson(answer)))
}
