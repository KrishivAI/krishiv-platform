// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of the CLI's device sign-in (RFC 8628; queue row ID1-9), over [`crate::device`]: `POST
//! /api/v1/auth/device` ([`auth::DEVICE`]), `POST /api/v1/auth/token` ([`auth::TOKEN`]) and the device page's
//! `GET /api/v1/me/device-requests/{user_code}`, `:approve` and `:deny` ([`me::DEVICE_REQUEST`],
//! [`me::DEVICE_APPROVE`], [`me::DEVICE_DENY`]).
//!
//! **The public two** take the per-peer limit of every public `/auth/*` route ([`crate::throttle`]) and work in
//! the install's organization (`tenancy.md` section 4 rule 7); before `init` they are `409 not_ready`, and so is
//! `/auth/device` after `init` until the setup link is redeemed ([`device::set_up`]).
//! `/auth/device` takes a client name of 1 to 200 characters (`400` on `client_name`) and records
//! `session.device_start`. `/auth/token` with `grant_type` `device_code` answers RFC 8628 section 3.5's errors as
//! `400 invalid_request` with a class of their own (the error codes are a closed list, so the RFC's word is the
//! class; *mine*): [`AUTHORIZATION_PENDING`], [`SLOW_DOWN`], [`ACCESS_DENIED`], [`EXPIRED_TOKEN`], and
//! [`INVALID_GRANT`] for a code of no request, of another organization, or already redeemed. A poll is not
//! recorded; the redeem is, as `token.issue` with the person and the new token. `authorization_code` is `400`
//! [`UNSUPPORTED_GRANT_TYPE`] until the browser flow is built.
//!
//! **The device page's three** are a signed-in person's (an `enrol` session never reaches them: the frame refuses
//! it on every route that is not an enrolment's). Each goes through one lookup by the typed code, limited by
//! [`crate::throttle::DeviceLimits`] per principal and per peer address (failed lookups only); an unknown,
//! malformed, expired or decided code is the same `404`. `:approve` takes a console session only (a token is
//! `403 session_required`: it would mint a CLI token, section 3), `:deny` a session or a `write` token; each
//! records its action (`token.device_approve`, `token.device_deny`) with the request as the object.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{ApiJson, HttpError, RouteEntry};
use krishiv_platform_store::records::audit::{
    AuditRecord, Client, Object, Outcome as RecordOutcome, Party, PrincipalKind, RecordTable,
    write_record,
};
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, PersonId, PlatformId, Secret, SupportId,
};
use uuid::Uuid;

use crate::auth::{DeviceCode, DeviceStart, GrantType, IssuedToken, TokenRequest};
use crate::authn::Signed;
use crate::device::{self, DeviceError, Poll};
use crate::me::DeviceRequest;
use crate::own::{Context, may_change, open, session_required, signed};
use crate::routes::{AuthApi, Caller as From, action, commit, internal, store_failure};
use crate::token::Refused;
use crate::{auth, me, opaque};

/// RFC 8628 `authorization_pending`: the person has not decided yet; poll again after the interval.
pub const AUTHORIZATION_PENDING: &str = "KRISHIV_AUTHORIZATION_PENDING";
/// RFC 8628 `slow_down`: polled sooner than the interval.
pub const SLOW_DOWN: &str = "KRISHIV_SLOW_DOWN";
/// RFC 8628 `access_denied`: the person denied the request.
pub const ACCESS_DENIED: &str = "KRISHIV_ACCESS_DENIED";
/// RFC 8628 `expired_token`: the codes ended unused.
pub const EXPIRED_TOKEN: &str = "KRISHIV_EXPIRED_TOKEN";
/// RFC 6749 `invalid_grant`: no such device code, or one already redeemed.
pub const INVALID_GRANT: &str = "KRISHIV_INVALID_GRANT";
/// RFC 6749 `unsupported_grant_type`: a grant this install does not redeem yet.
pub const UNSUPPORTED_GRANT_TYPE: &str = "KRISHIV_UNSUPPORTED_GRANT_TYPE";

/// Mounts the public two ([`auth::DEVICE`], [`auth::TOKEN`]).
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
        .mount(&auth::DEVICE, start)?
        .mount(&auth::TOKEN, issue)
}

/// Mounts the device page's three ([`me::DEVICE_REQUEST`], [`me::DEVICE_APPROVE`], [`me::DEVICE_DENY`]).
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
        .mount(&me::DEVICE_REQUEST, get_request)?
        .mount(&me::DEVICE_APPROVE, approve)?
        .mount(&me::DEVICE_DENY, deny)
}

pub(crate) fn device_failure(error: DeviceError) -> HttpError {
    match error {
        DeviceError::Store(e) => store_failure(&krishiv_platform_store::StoreError::Database(e)),
        DeviceError::Credential(crate::credential::CredentialError::Store(e)) => {
            store_failure(&krishiv_platform_store::StoreError::Database(e))
        }
        DeviceError::Credential(crate::credential::CredentialError::Hash(_)) => {
            internal("hashing failed")
        }
        DeviceError::Credential(crate::credential::CredentialError::Random(_)) => {
            internal("no random bytes")
        }
        DeviceError::Credential(_) => internal("a device credential step failed"),
        DeviceError::NoFreeCode => internal("no free user code"),
        DeviceError::TokenRefused(refused) => internal(refused_cause(&refused)),
        DeviceError::Time => internal("the CLI token's end is out of range"),
    }
}

/// The log's cause for a refused CLI token: the kind of the refusal, never a value of it.
fn refused_cause(refused: &Refused) -> &'static str {
    match refused {
        Refused::EndsInThePast => "the CLI token was refused: its end is not in the future",
        Refused::PastLongest { .. } => {
            "the CLI token was refused: its end is past the longest lifetime"
        }
        Refused::NoEndForThisKind => "the CLI token was refused: its kind needs an end",
        Refused::NotATime => "the CLI token was refused: its end is not a time",
        Refused::Name => "the CLI token was refused: its name",
        Refused::UnknownWorkspace { .. } => "the CLI token was refused: an unknown workspace",
        Refused::SessionRequired => "the CLI token was refused: it needs a console session",
    }
}

pub(crate) fn not_ready() -> HttpError {
    HttpError(ApiError::new(
        ErrorCode::NotReady,
        "This install is not set up yet.",
    ))
}

/// A `400` of RFC 8628 section 3.5 (or RFC 6749 section 5.2) with its class.
pub(crate) fn grant_error(class: &'static str, message: &str) -> HttpError {
    HttpError(ApiError::new(ErrorCode::InvalidRequest, message).with_class(class, None))
}

pub(crate) fn field(name: &str, problem: &str, message: &str) -> HttpError {
    HttpError(ApiError::invalid_fields(
        message,
        vec![FieldProblem {
            field: name.to_owned(),
            problem: problem.to_owned(),
        }],
    ))
}

/// The record of a public route's change, with no principal (`session.device_start`) or with the person it acts
/// as (`token.issue`).
pub(crate) fn public_record<'a>(
    entry: &'static RouteEntry,
    from: &'a From,
    support: Option<&'a str>,
) -> AuditRecord<'a> {
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        action(entry),
        RecordOutcome::Allowed,
    );
    record.client = Some(Client::Cli);
    record.client_ip = from.address;
    record.user_agent = from.user_agent.as_deref();
    record.support_id = support;
    record
}

/// `POST /api/v1/auth/device`.
async fn start(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<DeviceStart>,
) -> Result<Response, HttpError> {
    let from = From::of(&headers, peer);
    if let Err(refused) = api.limits().peer(auth::DEVICE.path, from.address) {
        return Ok(refused.into_response());
    }
    let Some(name) = device::client_name(&body.client_name) else {
        return Err(field(
            "client_name",
            "must be 1 to 200 characters with no control character",
            "The client name must be 1 to 200 characters, with no control characters.",
        ));
    };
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
    // Between `platformd init` and the setup link's redeem there is no organization row to record against.
    if !device::set_up(&mut tx, identity.org_id)
        .await
        .map_err(device_failure)?
    {
        return Err(not_ready());
    }
    let started = device::start(&mut tx, identity.org_id, name, address.as_deref())
        .await
        .map_err(device_failure)?;
    let support = support.map(|Extension(s)| s.to_string());
    let mut record = public_record(&auth::DEVICE, &from, support.as_deref());
    record.object = Some(Object {
        kind: "device_request",
        id: None,
        name: Some(name),
    });
    write_record(&mut tx, &record)
        .await
        .map_err(|e| store_failure(&e))?;
    commit(tx).await?;
    let verification_uri = api.device_page();
    let verification_uri_complete = Secret::new(format!(
        "{verification_uri}?user_code={}",
        started.user_code.expose()
    ));
    Ok(ApiJson(DeviceCode {
        device_code: started.device_code,
        user_code: started.user_code,
        verification_uri,
        verification_uri_complete,
        expires_in: device::EXPIRES_SECONDS,
        interval: device::INTERVAL_SECONDS,
    })
    .into_response())
}

/// `POST /api/v1/auth/token`.
async fn issue(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<TokenRequest>,
) -> Result<Response, HttpError> {
    let from = From::of(&headers, peer);
    let counted = match api.limits().peer(auth::TOKEN.path, from.address) {
        Ok(counted) => counted,
        Err(refused) => return Ok(refused.into_response()),
    };
    if body.grant_type == Some(GrantType::TokenExchange) {
        let support = support.map(|Extension(id)| id.to_string());
        return crate::token_exchange::exchange(&api, support.as_deref(), &from, counted, &body)
            .await;
    }
    if body.grant_type.is_none() {
        return Err(grant_error(
            UNSUPPORTED_GRANT_TYPE,
            "This server does not know that grant_type.",
        ));
    }
    if body.grant_type == Some(GrantType::AuthorizationCode) {
        return Err(grant_error(
            UNSUPPORTED_GRANT_TYPE,
            "This install does not redeem a browser flow's code yet; use the device flow.",
        ));
    }
    let Some(code) = body.device_code.as_ref().map(Secret::expose) else {
        return Err(field(
            "device_code",
            "is required with grant_type device_code",
            "The device code is missing.",
        ));
    };
    let invalid = || {
        grant_error(
            INVALID_GRANT,
            "This sign-in code is not valid or was already used. Run “krishiv login” again.",
        )
    };
    let Some((org_id, _)) = opaque::split(device::PREFIX, code) else {
        return Err(invalid());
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
        return Err(invalid());
    }
    let mut tx = open(&api, org_id).await?;
    let polled = device::poll(&mut tx, org_id, code)
        .await
        .map_err(device_failure)?;
    // A poll that found its live request at the interval is bounded by the request (one poll in 5 seconds, 120 in
    // its 10 minutes, more than the peer's 50): it is taken back from the peer's count. A `slow_down`, a denied,
    // ended, unknown or used code and a malformed body stay counted (section 6); the CLI stops at the first
    // terminal answer.
    if matches!(polled, Poll::Issued { .. } | Poll::Pending) {
        api.limits().peer_refund(counted);
    }
    let refusal = match polled {
        Poll::Issued {
            made,
            expires_in,
            request,
            principal_id,
        } => {
            let support = support.map(|Extension(s)| s.to_string());
            let person = PersonId::from_uuid(principal_id).to_string();
            let token = made.id.to_string();
            let request = request.to_string();
            let mut record = public_record(&auth::TOKEN, &from, support.as_deref());
            record.principal = Some(Party {
                id: &person,
                name: None,
                kind: PrincipalKind::Person,
            });
            record.token_id = Some(&token);
            record.object = Some(Object {
                kind: "token",
                id: Some(&token),
                name: None,
            });
            let details = [
                ("kind", "cli"),
                ("grant_type", "device_code"),
                ("device_request", request.as_str()),
            ];
            record.details = &details;
            write_record(&mut tx, &record)
                .await
                .map_err(|e| store_failure(&e))?;
            commit(tx).await?;
            return Ok(ApiJson(IssuedToken {
                access_token: made.text,
                token_type: "Bearer".to_owned(),
                expires_in,
                issued_token_type: None,
                scope: None,
            })
            .into_response());
        }
        Poll::Pending => grant_error(
            AUTHORIZATION_PENDING,
            "The request is not approved yet. Poll again after the interval.",
        ),
        Poll::SlowDown => grant_error(
            SLOW_DOWN,
            "Polled sooner than the interval. Wait 5 seconds longer between polls.",
        ),
        Poll::Denied => grant_error(
            ACCESS_DENIED,
            "The sign-in was denied in the console. Run “krishiv login” to try again.",
        ),
        Poll::Expired => grant_error(
            EXPIRED_TOKEN,
            "The sign-in code expired. Run “krishiv login” again.",
        ),
        Poll::Unknown => invalid(),
    };
    // The poll's time is kept for the next `slow_down`.
    commit(tx).await?;
    Err(refusal)
}

/// The typed code of the path, counted as a lookup of the caller: `Ok(None)` for one of no form (a failed lookup,
/// `404` as an unknown one), `Err` for the `429`.
fn looked_up(
    api: &AuthApi,
    context: &Context,
    path: Result<Path<String>, PathRejection>,
) -> Result<Option<String>, Box<Response>> {
    api.device_limits()
        .lookup(context.signed.principal_id, context.from.address)
        .map_err(|limited| Box::new(limited.into_response()))?;
    Ok(path
        .ok()
        .and_then(|Path(typed)| device::plain_user_code(&typed)))
}

fn answer(found: device::Pending) -> DeviceRequest {
    DeviceRequest {
        client_name: found.client_name,
        address: found.address.unwrap_or_default(),
        requested_at: found.requested_at,
        expires_at: found.expires_at,
    }
}

/// `GET /api/v1/me/device-requests/{user_code}`.
async fn get_request(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    let plain = match looked_up(&api, &context, path) {
        Ok(Some(plain)) => plain,
        Ok(None) => return Err(HttpError(ApiError::not_found())),
        Err(refused) => return Ok(*refused),
    };
    let found = async {
        let mut tx = open(&api, context.signed.org_id).await?;
        let found = device::pending(&mut tx, context.signed.org_id, &plain)
            .await
            .map_err(device_failure)?;
        commit(tx).await?;
        Ok(found)
    }
    .await
    .inspect_err(|_: &HttpError| un_count(&api, &context))?;
    let Some(found) = found else {
        return Err(HttpError(ApiError::not_found()));
    };
    un_count(&api, &context);
    Ok(ApiJson(answer(found)).into_response())
}

/// `POST …:approve` and `…:deny`: one decision of the request, recorded.
async fn decide(
    api: &AuthApi,
    context: &Context,
    path: Result<Path<String>, PathRejection>,
    entry: &'static RouteEntry,
    approve: bool,
) -> Result<Response, HttpError> {
    let plain = match looked_up(api, context, path) {
        Ok(Some(plain)) => plain,
        Ok(None) => return Err(HttpError(ApiError::not_found())),
        Err(refused) => return Ok(*refused),
    };
    let org_id = context.signed.org_id;
    // An approval holds its session (device::decide): it waits for, or is refused by, a sign-out everywhere.
    let approving = if approve {
        let Some(session) = context.signed.session() else {
            un_count(api, context);
            return Err(session_required());
        };
        Some(session.as_uuid())
    } else {
        None
    };
    let decided = async {
        let mut attempt = context.attempt(api).await?;
        let made = async {
            let tx = attempt.tx();
            let decided =
                device::decide(tx, org_id, &plain, context.signed.principal_id, approving)
                    .await
                    .map_err(device_failure)?;
            let Some(decided) = decided else {
                return Ok(false);
            };
            let id = decided.id.to_string();
            context
                .record(
                    tx,
                    entry,
                    Object {
                        kind: "device_request",
                        id: Some(&id),
                        name: Some(&decided.client_name),
                    },
                    &[],
                )
                .await?;
            Ok(true)
        }
        .await;
        // The code is a secret: the record of a failure names no request.
        let object = Object {
            kind: "device_request",
            id: None,
            name: None,
        };
        context.end(attempt, entry, object, &[], made).await
    }
    .await
    .inspect_err(|_: &HttpError| un_count(api, context))?;
    if !decided {
        return Err(HttpError(ApiError::not_found()));
    }
    un_count(api, context);
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The caller's lookup is taken back: it found its request, or it ended in a store failure (a `500` is no failed
/// lookup).
fn un_count(api: &AuthApi, context: &Context) {
    api.device_limits()
        .found(context.signed.principal_id, context.from.address);
}

/// `POST /api/v1/me/device-requests/{user_code}:approve`: a console session only.
async fn approve(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    if context.signed.session().is_none() {
        return Err(session_required());
    }
    decide(&api, &context, path, &me::DEVICE_APPROVE, true).await
}

/// `POST /api/v1/me/device-requests/{user_code}:deny`: a session or a `write` token.
async fn deny(
    State(api): State<AuthApi>,
    signed_in: Option<Extension<Signed>>,
    recorder: Recorder,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let context = Context::new(signed(signed_in)?, &headers, peer, recorder);
    may_change(&context.signed)?;
    decide(&api, &context, path, &me::DEVICE_DENY, false).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credential::CredentialError;

    fn cause(error: DeviceError) -> String {
        let HttpError(error) = device_failure(error);
        assert_eq!(error.code(), ErrorCode::Internal);
        error
            .cause()
            .map(|c| c.as_str().to_owned())
            .unwrap_or_default()
    }

    #[test]
    fn a_device_failure_names_its_step_and_no_value() {
        let secret = "value-of-a-person";
        for (error, text) in [
            (CredentialError::Hash(secret.to_owned()), "hashing failed"),
            (
                CredentialError::Random(secret.to_owned()),
                "no random bytes",
            ),
            (
                CredentialError::PasswordTooLong,
                "a device credential step failed",
            ),
        ] {
            assert_eq!(cause(error.into()), text);
        }
        assert_eq!(cause(DeviceError::NoFreeCode), "no free user code");
        assert_eq!(
            cause(DeviceError::Time),
            "the CLI token's end is out of range"
        );
    }

    #[test]
    fn each_refused_cli_token_has_a_cause_of_its_own() {
        let id = Uuid::new_v4();
        let causes: std::collections::BTreeSet<String> = [
            Refused::EndsInThePast,
            Refused::PastLongest { max_days: 731 },
            Refused::NoEndForThisKind,
            Refused::NotATime,
            Refused::Name,
            Refused::UnknownWorkspace { id },
            Refused::SessionRequired,
        ]
        .into_iter()
        .map(|refused| cause(DeviceError::TokenRefused(refused)))
        .collect();
        assert_eq!(causes.len(), 7, "{causes:?}");
        for cause in &causes {
            assert!(cause.starts_with("the CLI token was refused: "), "{cause}");
            assert!(
                !cause.contains("731") && !cause.contains(&id.to_string()),
                "{cause}"
            );
        }
    }
}
