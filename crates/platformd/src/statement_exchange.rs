// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The statement token exchange of the compute-internal listener (C-6, design "The two new routes"), under
//! [`STATEMENT_ROOT`]: a member trades the act-as assertion the program signed for one statement
//! (`krishiv_platform_identity::signer::statement`) for a 15-minute statement token (RFC 8693), and reads the
//! key set that assertion and token are checked with.
//!
//! - `POST /token`: a form of `grant_type` (token exchange), `subject_token` (the assertion) and
//!   `subject_token_type` (`jwt`); `audience` and `scope` may be sent and are not read. The statement, the member and
//!   the owner come only from the verified assertion, never from the request. The statement's row must be open
//!   (`pending` or `running`), on that member, owned by that principal and younger than 23 hours (a row past the
//!   time limit is closed even when the housekeeping pass is late).
//! - `GET /keys`: the `platform` issuer's public keys as a JWK set.
//!
//! **Outside the bearer check:** the assertion is the proof; the routes take no member token.
//!
//! **Refusals:** every refusal is the same `400 {"error":"invalid_grant"}`; its cause is a fixed text the frame
//! logs under the support id (the verifier's reason is not kept). A failure of platformd (the database, no signing
//! key yet) is `500 {"error":"server_error"}`.
//!
//! **Limits and records:** a source-address limit is taken before the assertion is read and before any database
//! read; a verified assertion gives its try back and takes one of its member's. A request over a limit is refused,
//! counted in `krishiv_platform_statement_exchanges_limited_total` and not recorded. Every other exchange writes
//! one `token.act_as` record: in the statement's organization when its row was found, else an install record (an
//! unverified one names no person).

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::SystemTime;

use axum::Router;
use axum::body::to_bytes;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use krishiv_platform_api::store_cause;
use krishiv_platform_api::{HttpError, Protocol};
use krishiv_platform_identity::compute_token::SignerSlot;
use krishiv_platform_identity::signer::statement::AssertedStatement;
use krishiv_platform_identity::throttle::{ExchangeLimit, ExchangeLimits};
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome, Party, PrincipalKind, RecordTable, write_cross_org_record,
};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::SupportId;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::json;
use uuid::Uuid;

/// The SQL condition on a `console_statements` row that is still open for its member's catalog calls: `pending` or
/// `running`, and submitted (or, not yet submitted, created) less than 23 hours ago. A row past the statement time
/// limit is closed here even before the housekeeping pass ends it, so a late pass never lengthens the limit. One
/// literal for the token route and [`crate::act_as`], so the two never disagree.
macro_rules! open_statement {
    () => {
        "state IN ('pending', 'running') AND coalesce(submitted_at, created_at) > now() - interval '23 hours'"
    };
}
pub(crate) use open_statement;

/// The exchange's root on the compute-internal listener.
pub const STATEMENT_ROOT: &str = "/internal/compute/v1/statement";

/// The largest exchange request body, in bytes: an assertion and four short fields.
pub const BODY_LIMIT: usize = 16 * 1024;

/// How long a statement token lives, in seconds (the `expires_in` of the answer).
pub const TOKEN_SECONDS: u64 = 15 * 60;

const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const SUBJECT_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:jwt";
const ISSUED_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
const ACTION: &str = "token.act_as";

/// What the exchange needs: the store, the key set and the signer of the `platform` issuer, the issuer the
/// assertion must name (the listener's root URL, `http://<address>`), the limits and the metric registry.
#[derive(Clone)]
pub struct Exchange {
    /// The store: the statement's row and the record.
    pub store: Store,
    /// The key set the assertion is verified with, and `GET /keys` renders.
    pub keys: PlatformKeys,
    /// The signer of the statement token (empty before `init`: a `500`).
    pub signer: SignerSlot,
    /// The `iss` the assertion must carry.
    pub issuer: Arc<str>,
    /// The source-address and member limits.
    pub limits: Arc<ExchangeLimits>,
    /// Counts the requests refused over a limit.
    pub metrics: Arc<Metrics>,
}

impl std::fmt::Debug for Exchange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Exchange")
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

/// The exchange's protocol root for `ApiRouter::protocol`.
#[must_use]
pub fn protocol(exchange: Exchange) -> Protocol {
    let router = Router::new()
        .route("/token", post(token))
        .route("/keys", get(keys))
        .with_state(exchange);
    Protocol::new(STATEMENT_ROOT, router, frame_error).body_limit(BODY_LIMIT)
}

/// The frame's errors in the exchange's body: `invalid_grant` for a `400`, `server_error` for a `5xx`,
/// `invalid_request` for any other (a path the root does not route, a method, a body over the limit).
pub fn frame_error(error: &ApiError, _support_id: SupportId) -> Response {
    let code = match error.status() {
        400 => "invalid_grant",
        500..=599 => "server_error",
        _ => "invalid_request",
    };
    oauth_body(error.status(), code)
}

fn oauth_body(status: u16, code: &str) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(json!({ "error": code })),
    )
        .into_response()
}

/// A refusal: `400 invalid_grant`, its cause logged by the frame.
fn refused(cause: &'static str) -> Response {
    HttpError(
        ApiError::new(ErrorCode::InvalidRequest, "invalid_grant").with_cause(Cause::new(cause)),
    )
    .into_response()
}

/// A failure of platformd: `500 server_error`, its cause logged by the frame.
fn failed(cause: Cause) -> Response {
    HttpError(ApiError::new(ErrorCode::Internal, "server_error").with_cause(cause)).into_response()
}

async fn keys(State(exchange): State<Exchange>) -> Response {
    match exchange.keys.jwks() {
        Ok(set) => ([(header::CACHE_CONTROL, "no-store")], axum::Json(set)).into_response(),
        Err(_) => failed(Cause::new("the key set could not be rendered")),
    }
}

/// The form fields the exchange reads, each sent at most once.
#[derive(Debug, Default)]
struct Form {
    grant_type: Option<String>,
    subject_token: Option<String>,
    subject_token_type: Option<String>,
}

/// `application/x-www-form-urlencoded`: `None` when a field is badly escaped, not UTF-8 or sent twice.
fn parse_form(body: &[u8]) -> Option<Form> {
    let mut form = Form::default();
    for pair in body.split(|b| *b == b'&').filter(|p| !p.is_empty()) {
        let mut parts = pair.splitn(2, |b| *b == b'=');
        let name = decode(parts.next().unwrap_or_default())?;
        let value = decode(parts.next().unwrap_or_default())?;
        let slot = match name.as_str() {
            "grant_type" => &mut form.grant_type,
            "subject_token" => &mut form.subject_token,
            "subject_token_type" => &mut form.subject_token_type,
            _ => continue,
        };
        if slot.replace(value).is_some() {
            return None;
        }
    }
    Some(form)
}

fn decode(bytes: &[u8]) -> Option<String> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&b) = bytes.get(at) {
        match b {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = bytes.get(at + 1..at + 3)?;
                let text = std::str::from_utf8(hex).ok()?;
                out.push(u8::from_str_radix(text, 16).ok()?);
                at += 2;
            }
            _ => out.push(b),
        }
        at += 1;
    }
    String::from_utf8(out).ok()
}

/// The statement's open row, as the cross-organization role reads it.
struct Row {
    org_id: Uuid,
    workspace_id: Uuid,
    compute_id: Uuid,
}

async fn token(State(exchange): State<Exchange>, request: Request) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    let support_id = request
        .extensions()
        .get::<SupportId>()
        .map(ToString::to_string);
    if let Err(limit) = exchange.limits.peer(peer) {
        return over(&exchange, limit);
    }
    let Ok(body) = to_bytes(request.into_body(), BODY_LIMIT).await else {
        return unverified(
            &exchange,
            peer,
            support_id.as_deref(),
            "the body could not be read",
        )
        .await;
    };
    let Some(form) = parse_form(&body) else {
        return unverified(
            &exchange,
            peer,
            support_id.as_deref(),
            "the form is malformed",
        )
        .await;
    };
    if form.grant_type.as_deref() != Some(GRANT_TYPE)
        || form.subject_token_type.as_deref() != Some(SUBJECT_TOKEN_TYPE)
    {
        return unverified(
            &exchange,
            peer,
            support_id.as_deref(),
            "the grant or token type is not the exchange's",
        )
        .await;
    }
    let Some(assertion) = form.subject_token else {
        return unverified(
            &exchange,
            peer,
            support_id.as_deref(),
            "no assertion was sent",
        )
        .await;
    };
    let now = SystemTime::now();
    let Ok(asserted) = exchange
        .keys
        .verify_assertion_at(&assertion, &exchange.issuer, now)
    else {
        return unverified(
            &exchange,
            peer,
            support_id.as_deref(),
            "the assertion was refused",
        )
        .await;
    };
    if let Err(limit) = exchange.limits.verified(peer, asserted.member_id) {
        return over(&exchange, limit);
    }
    exchange_verified(&exchange, &asserted, peer, support_id.as_deref(), now).await
}

/// A request over a limit: refused, counted, not recorded.
fn over(exchange: &Exchange, limit: ExchangeLimit) -> Response {
    exchange.metrics.statement_exchange_limited(limit.as_str());
    refused(match limit {
        ExchangeLimit::PeerAddress => "the source address is over its exchange limit",
        ExchangeLimit::Member => "the member is over its exchange limit",
    })
}

/// A refusal before the assertion was verified: one install record that names no person.
async fn unverified(
    exchange: &Exchange,
    peer: Option<IpAddr>,
    support_id: Option<&str>,
    cause: &'static str,
) -> Response {
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        ACTION,
        Outcome::Denied {
            chain: None,
            reason_class: Some("assertion_refused"),
        },
    );
    record.client_ip = peer;
    record.support_id = support_id;
    match exchange.store.record_install_event(&record).await {
        Ok(()) => refused(cause),
        Err(error) => failed(store_cause(&error)),
    }
}

async fn exchange_verified(
    exchange: &Exchange,
    asserted: &AssertedStatement,
    peer: Option<IpAddr>,
    support_id: Option<&str>,
    now: SystemTime,
) -> Response {
    match issue(exchange, asserted, peer, support_id, now).await {
        Ok(Ok(token)) => (
            [(header::CACHE_CONTROL, "no-store")],
            axum::Json(json!({
                "access_token": token,
                "token_type": "Bearer",
                "expires_in": TOKEN_SECONDS,
                "issued_token_type": ISSUED_TOKEN_TYPE,
            })),
        )
            .into_response(),
        Ok(Err(cause)) => refused(cause),
        Err(cause) => failed(cause),
    }
}

/// The verified exchange: `Ok(Ok(token))`, `Ok(Err(cause))` for a refusal (recorded), `Err` for a failure.
async fn issue(
    exchange: &Exchange,
    asserted: &AssertedStatement,
    peer: Option<IpAddr>,
    support_id: Option<&str>,
    now: SystemTime,
) -> Result<Result<String, &'static str>, Cause> {
    let statement = asserted.statement_id.to_string();
    let principal = asserted.principal_id.to_string();
    let member = asserted.member_id.to_string();
    let details = [("member", member.as_str())];
    let mut tx = exchange
        .store
        .cross_organization()
        .await
        .map_err(|e| store_cause(&e))?;
    let row: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(concat!(
        "SELECT org_id, workspace_id, compute_id FROM console_statements WHERE id = $1 AND member_id = $2 \
         AND owner_principal = $3 AND ",
        open_statement!()
    ))
    .bind(asserted.statement_id)
    .bind(asserted.member_id)
    .bind(asserted.principal_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| store_cause(&StoreError::from(e)))?;
    let row = row.map(|(org_id, workspace_id, compute_id)| Row {
        org_id,
        workspace_id,
        compute_id,
    });
    // Of the organization of the statement, open or not; a principal it does not have is recorded as a person.
    let kind: Option<String> = sqlx::query_scalar(
        "SELECT p.kind FROM console_statements s JOIN principals p ON p.org_id = s.org_id AND p.id = $2 \
         WHERE s.id = $1",
    )
    .bind(asserted.statement_id)
    .bind(asserted.principal_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| store_cause(&StoreError::from(e)))?;
    let signed = match (&row, exchange.signer.get()) {
        (Some(_), None) => return Err(Cause::new("no statement token signer yet")),
        (Some(row), Some(signer)) => Some(
            signer
                .statement_token(
                    row.org_id,
                    row.workspace_id,
                    asserted.member_id,
                    asserted.statement_id,
                    asserted.principal_id,
                    now,
                )
                .map_err(|_| Cause::new("the statement token could not be signed"))?,
        ),
        (None, _) => None,
    };
    let outcome = match signed {
        Some(_) => Outcome::Allowed,
        None => Outcome::Denied {
            chain: None,
            reason_class: Some("statement_not_open"),
        },
    };
    let mut record = AuditRecord::new(Uuid::new_v4(), RecordTable::Organization, ACTION, outcome);
    record.principal = Some(Party {
        id: &principal,
        name: None,
        kind: match kind.as_deref() {
            Some("service") => PrincipalKind::Service,
            Some("agent") => PrincipalKind::Agent,
            _ => PrincipalKind::Person,
        },
    });
    record.object = Some(Object {
        kind: "statement",
        id: Some(&statement),
        name: None,
    });
    record.client_ip = peer;
    record.support_id = support_id;
    record.details = &details;
    let compute = row.as_ref().map(|r| r.compute_id.to_string());
    record.compute_id = compute.as_deref();
    match &row {
        Some(row) => {
            write_cross_org_record(&mut tx, row.org_id, &record)
                .await
                .map_err(|e| store_cause(&e))?;
            tx.commit().await.map_err(|e| store_cause(&e))?;
        }
        None => {
            tx.commit().await.map_err(|e| store_cause(&e))?;
            exchange
                .store
                .record_install_event(&record)
                .await
                .map_err(|e| store_cause(&e))?;
        }
    }
    Ok(signed.ok_or("the statement is not open on this member for this principal"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_is_decoded_and_a_repeated_field_refused() {
        let form = parse_form(b"grant_type=a%3Ab&subject_token=x.y+z&scope=s&audience=")
            .unwrap_or_default();
        assert_eq!(form.grant_type.as_deref(), Some("a:b"));
        assert_eq!(form.subject_token.as_deref(), Some("x.y z"));
        assert!(parse_form(b"grant_type=a&grant_type=b").is_none());
        assert!(parse_form(b"grant_type=%4").is_none());
        assert!(parse_form(b"grant_type=%zz").is_none());
        assert!(parse_form(b"grant_type=%ff").is_none());
    }
}
