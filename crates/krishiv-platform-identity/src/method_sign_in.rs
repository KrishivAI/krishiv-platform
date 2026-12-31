// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Sign-in through a provider of an added method ([`SignInMethod`]), over HTTP: `:begin`
//! ([`auth::PROVIDER_BEGIN`]) and the callback, as a `GET` ([`auth::PROVIDER_CALLBACK`]) or as a form that the
//! provider's page posts ([`auth::PROVIDER_CALLBACK_FORM`]). OpenID Connect has its own routes
//! ([`crate::oidc_sign_in`]).
//!
//! **The browser's cookie is the state.** `:begin` sets `__Host-krishiv_sign_in` ([`COOKIE`]) for 10 minutes: the
//! organization, the provider, a hash of the sign-in's reference, a secret for the method, the page to return to and the
//! expiry, signed as OpenID Connect's `state` is, for this use only. The provider gets the reference
//! alone and gives it back in its signed answer. So a callback needs the cookie of the browser that began, and an
//! answer to the request that this browser was sent with: a person's browser that is made to post another person's
//! answer is refused.
//!
//! **The form comes from another site,** so the browser sends the cookie only when it says `SameSite=None`; a method
//! that answers with a redirect gets `Lax`. The frame lets such a form in at this one route
//! ([`cross_site_form`](krishiv_platform_api::RouteEntry::cross_site_form)); the handler reads no session.
//!
//! **What the callback checks,** each with a [`Refusal`] of its own: the cookie; its signature and time; its
//! organization and provider; its `next`, again, since a reader of the database can sign one; the provider, still
//! enabled and of a method this build has; the HTTP method, the one the sign-in method answers with. Then the method
//! checks the answer, and the reference in it must be the cookie's. The end is [`crate::provider_sign_in`]'s, and so is
//! what a refusal tells the browser. A malformed provider id and an install before `init` are `404`.
//!
//! **An answer used twice** is refused by the method ([`crate::sign_in_method`]); the first callback also takes the
//! cookie away.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRequest as _, FromRequestParts as _, Path, Request, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use krishiv_platform_api::{ApiForm, ApiJson, ApiQuery, HttpError, RouteEntry};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, PlatformId as _, SignInProviderId, SupportId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::{self, OidcBegin, Redirect};
use crate::authn::cookie;
use crate::credential::random_bytes;
use crate::oidc_sign_in::{
    Begun, LIFETIME_SECONDS, Started, bodiless, check_next, endpoint_ok, hash, open_signed,
    record_begin, sign, state_key, unreachable,
};
use crate::passkey_routes::append_cookie;
use crate::provider_sign_in::{Attempt, Identity, Prover, Refusal, Stop};
use crate::routes::{AuthApi, Caller, commit, field, internal, store_failure};
use crate::sign_in_method::{
    Answer, BeginRequest, FinishRequest, MAX_SUBJECT_BYTES, MethodError, ProvenIdentity,
    SignInMethod,
};
use crate::sign_in_provider::{self, SignInProvider, subject_issuer};

/// The cookie that holds a begun sign-in.
pub const COOKIE: &str = "__Host-krishiv_sign_in";

/// What the MAC covers before the claims, so OpenID Connect's `state` never passes as this cookie, or the reverse.
const STATE_DOMAIN: &[u8] = b"krishiv.sign_in.state.v1\0";

/// The longest `Set-Cookie` value: a browser drops a cookie of more than 4,096 bytes.
const MAX_COOKIE_BYTES: usize = 4_000;

/// The object kind of a provider in the records.
const PROVIDER_KIND: &str = "sign_in_provider";

/// What the cookie carries. The ids are hyphenated UUIDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claims {
    #[serde(rename = "o")]
    org_id: String,
    #[serde(rename = "p")]
    provider_id: String,
    /// The hash of the reference.
    #[serde(rename = "r")]
    reference_hash: String,
    /// [`BeginRequest::verifier`].
    #[serde(rename = "v")]
    verifier: String,
    #[serde(rename = "x", default, skip_serializing_if = "Option::is_none")]
    next: Option<String>,
    /// In seconds since the Unix epoch.
    #[serde(rename = "e")]
    expires: i64,
}

/// The attributes of the cookie. A browser takes `SameSite=None` only with `Secure`, which it has.
fn set_cookie(value: &str, answer: Answer, seconds: i64) -> String {
    let same_site = match answer {
        Answer::Query => "Lax",
        Answer::Form => "None",
    };
    format!("{COOKIE}={value}; Path=/; HttpOnly; Secure; SameSite={same_site}; Max-Age={seconds}")
}

/// `POST /api/v1/auth/providers/{provider}:begin`: as OpenID Connect's `:begin`, for an enabled provider of a method
/// this build has. Any other provider is `404`.
pub(crate) async fn begin(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<Response, HttpError> {
    let from = Caller::of(&headers, peer);
    if let Err(refused) = api.limits().peer(auth::PROVIDER_BEGIN.path, from.address) {
        return Ok(refused.into_response());
    }
    let body = if bodiless(&headers) {
        OidcBegin::default()
    } else {
        let ApiJson(body) = ApiJson::<OidcBegin>::from_request(request, &()).await?;
        body
    };
    let provider_id = provider_id(path)?;
    if let Some(next) = body.next.as_deref() {
        check_next(next).map_err(refused_next)?;
    }
    let org_id = organization(&api).await?;
    let started = start(&api, org_id, provider_id, body.next).await?;
    let support = support.map(|Extension(s)| s.to_string());
    record_begin(
        &api,
        org_id,
        &Begun {
            entry: &auth::PROVIDER_BEGIN,
            provider_kind: PROVIDER_KIND,
            provider_id: &provider_id.to_string(),
            provider_name: &started.provider_name,
        },
        &from,
        support.as_deref(),
    )
    .await?;
    let mut response = ApiJson(Redirect {
        authorization_url: started.authorization_url,
    })
    .into_response();
    append_cookie(&mut response, &started.cookie)?;
    Ok(response)
}

/// Starts a sign-in at the provider `provider_id` of `org_id`; `next` is checked by the caller. Writes nothing. Shared
/// by `:begin` and an invitation's `:accept`.
pub(crate) async fn start(
    api: &AuthApi,
    org_id: Uuid,
    provider_id: SignInProviderId,
    next: Option<String>,
) -> Result<Started, HttpError> {
    let (provider, method) = usable(api, org_id, provider_id)
        .await?
        .ok_or_else(not_found)?;
    let key = state_key(api).await?;

    let drawn = random_bytes().map_err(|_| internal("no random bytes for the reference"))?;
    let reference = format!("k{:032x}", u128::from_be_bytes(drawn));
    let claims = Claims {
        org_id: org_id.to_string(),
        provider_id: provider_id.as_uuid().to_string(),
        reference_hash: hash(&reference),
        verifier: URL_SAFE_NO_PAD.encode(
            random_bytes::<32>().map_err(|_| internal("no random bytes for the verifier"))?,
        ),
        next,
        expires: jiff::Timestamp::now().as_second() + LIFETIME_SECONDS,
    };
    let state = sign(STATE_DOMAIN, &key, &claims)
        .map_err(|_| internal("the sign-in state was not signed"))?;
    let cookie = set_cookie(&state, method.answer(), LIFETIME_SECONDS);
    if cookie.len() > MAX_COOKIE_BYTES {
        // Only `next` has no fixed length.
        return Err(refused_next("is too long for this sign-in"));
    }

    let callback = callback_address(&api.origin(), provider_id);
    let address = method
        .begin(&BeginRequest {
            store: api.store(),
            org_id,
            provider: &provider,
            callback: &callback,
            reference: &reference,
            verifier: &claims.verifier,
        })
        .await
        .map_err(|error| match error {
            MethodError::Failed(why) => internal(cause(why)),
            MethodError::Unreachable(why) | MethodError::Refused(why) => unreachable(cause(why)),
            MethodError::Declined | MethodError::Used => {
                unreachable("the sign-in method refused to begin")
            }
        })?;
    if !endpoint_ok(&address) {
        return Err(unreachable(
            "the sign-in method's address is not an https address",
        ));
    }
    Ok(Started {
        authorization_url: address,
        cookie,
        provider_name: provider.name,
    })
}

/// `GET /api/v1/auth/providers/{provider}/callback`.
pub(crate) async fn callback(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<Response, HttpError> {
    let route = (&auth::PROVIDER_CALLBACK, Answer::Query);
    returned(&api, route, support, peer, &headers, path, request).await
}

/// `POST /api/v1/auth/providers/{provider}/callback`.
pub(crate) async fn callback_form(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<Response, HttpError> {
    let route = (&auth::PROVIDER_CALLBACK_FORM, Answer::Form);
    returned(&api, route, support, peer, &headers, path, request).await
}

/// A browser's return from a provider, by either route.
async fn returned(
    api: &AuthApi,
    (entry, sent): (&'static RouteEntry, Answer),
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: &HeaderMap,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<Response, HttpError> {
    let from = Caller::of(headers, peer);
    // One path, so one count for both.
    if let Err(refused) = api.limits().peer(entry.path, from.address) {
        return Ok(refused.into_response());
    }
    let provider_id = provider_id(path)?;
    let org_id = organization(api).await?;
    let support = support.map(|Extension(s)| s.to_string());
    let fields = fields(sent, request).await;
    let mut attempt = Attempt {
        api,
        org_id,
        entry,
        // Until the provider's row is read, its method is not known.
        method: "provider",
        provider_kind: PROVIDER_KIND,
        provider_id: provider_id.to_string(),
        clear_cookie: set_cookie("", sent, 0),
        from: &from,
        support: support.as_deref(),
    };
    let opened = match open(api, org_id, provider_id, headers).await {
        Ok(opened) => opened,
        Err(stop) => return attempt.stopped(stop).await,
    };
    attempt.method = opened.method.name();
    let proven = match prove(api, org_id, &opened, sent, fields).await {
        Ok(proven) => proven,
        Err(stop) => return attempt.stopped(stop).await,
    };
    let provider = &opened.provider;
    let prover = Prover {
        name: &provider.name,
        issuer: &subject_issuer(&provider.method, &provider.issuer),
        owns_email_domains: provider.owns_email_domains,
    };
    let identity = Identity {
        subject: proven.subject,
        email: proven.email,
        email_verified: proven.email_verified,
    };
    attempt
        .finish(&prover, &identity, opened.claims.next.as_deref())
        .await
}

/// A sign-in this browser began, with its provider.
struct Opened {
    claims: Claims,
    provider: SignInProvider,
    method: std::sync::Arc<dyn SignInMethod>,
}

/// The checks before the provider's answer is looked at (the module doc), in their order.
async fn open(
    api: &AuthApi,
    org_id: Uuid,
    provider_id: SignInProviderId,
    headers: &HeaderMap,
) -> Result<Opened, Stop> {
    let key = api
        .store()
        .oidc_state_key()
        .await
        .map_err(|e| Stop::Failed(store_failure(&e)))?
        .ok_or(Refusal::State)?;
    let state = cookie(headers, COOKIE)
        .filter(|value| !value.is_empty())
        .ok_or(Refusal::Cookie)?;
    let claims: Claims = open_signed(STATE_DOMAIN, &key, state).ok_or(Refusal::State)?;
    if jiff::Timestamp::now().as_second() >= claims.expires {
        return Err(Refusal::State.into());
    }
    if claims.org_id != org_id.to_string() {
        return Err(Refusal::Organization.into());
    }
    if claims.provider_id != provider_id.as_uuid().to_string() {
        return Err(Refusal::Provider.into());
    }
    let next = claims.next.as_deref();
    if next.is_some_and(|next| check_next(next).is_err()) {
        return Err(Refusal::Next.into());
    }
    let (provider, method) = usable(api, org_id, provider_id)
        .await
        .map_err(Stop::Failed)?
        .ok_or(Refusal::ProviderOff)?;
    Ok(Opened {
        claims,
        provider,
        method,
    })
}

/// Whom the provider's answer names: the method's checks, then the ones that hold for every method.
async fn prove(
    api: &AuthApi,
    org_id: Uuid,
    opened: &Opened,
    sent: Answer,
    fields: Option<Vec<(String, String)>>,
) -> Result<ProvenIdentity, Stop> {
    if opened.method.answer() != sent {
        return Err(Refusal::OtherVerb.into());
    }
    let refused = |why| Stop::RefusedFor(Refusal::AnswerRefused, cause(why));
    let fields = fields.ok_or_else(|| refused("the answer is no list of fields"))?;
    let callback = callback_address(&api.origin(), opened.provider.id);
    let proven = opened
        .method
        .finish(&FinishRequest {
            store: api.store(),
            org_id,
            provider: &opened.provider,
            callback: &callback,
            fields: &fields,
            verifier: &opened.claims.verifier,
        })
        .await
        .map_err(|error| match error {
            MethodError::Unreachable(why) => Stop::RefusedFor(Refusal::Unreachable, cause(why)),
            MethodError::Declined => Refusal::ProviderError.into(),
            MethodError::Used => Refusal::AnswerUsed.into(),
            MethodError::Refused(why) => refused(why),
            MethodError::Failed(why) => Stop::Failed(internal(cause(why))),
        })?;
    if hash(&proven.reference) != opened.claims.reference_hash {
        return Err(Refusal::Reference.into());
    }
    if proven.subject.is_empty()
        || proven.subject.len() > MAX_SUBJECT_BYTES
        || proven.subject.chars().any(char::is_control)
    {
        return Err(refused("the subject is empty, too long or no plain text"));
    }
    let email = proven.email.as_deref();
    if email.is_some_and(|email| email.chars().any(char::is_control)) {
        return Err(refused("the address is no plain text"));
    }
    Ok(proven)
}

/// The fields of the provider's answer; `None` when they cannot be read.
async fn fields(sent: Answer, request: Request) -> Option<Vec<(String, String)>> {
    match sent {
        Answer::Query => {
            let (mut parts, _) = request.into_parts();
            let query = ApiQuery::from_request_parts(&mut parts, &()).await;
            query.ok().map(|ApiQuery(fields)| fields)
        }
        Answer::Form => {
            let form = ApiForm::from_request(request, &()).await;
            form.ok().map(|ApiForm(fields)| fields)
        }
    }
}

/// The enabled provider and its method; `None` when it is unknown or off, or this build does not have its method.
async fn usable(
    api: &AuthApi,
    org_id: Uuid,
    provider_id: SignInProviderId,
) -> Result<Option<(SignInProvider, std::sync::Arc<dyn SignInMethod>)>, HttpError> {
    let mut tx = api
        .store()
        .organization(org_id)
        .await
        .map_err(|e| store_failure(&e))?;
    let provider = sign_in_provider::get(&mut tx, org_id, provider_id)
        .await
        .map_err(|_| internal("the provider did not load"))?;
    commit(tx).await?;
    Ok(provider.filter(|p| p.enabled).and_then(|provider| {
        let method = api.sign_in_method(&provider.method)?;
        Some((provider, method))
    }))
}

/// The callback's address at the console's origin, for a provider's registration too.
#[must_use]
pub fn callback_address(origin: &str, provider_id: SignInProviderId) -> String {
    let path = auth::PROVIDER_CALLBACK.path;
    format!(
        "{origin}{}",
        path.replace("{provider}", &provider_id.to_string())
    )
}

async fn organization(api: &AuthApi) -> Result<Uuid, HttpError> {
    let identity = api.store().install_identity().await;
    Ok(identity
        .map_err(|e| store_failure(&e))?
        .ok_or_else(not_found)?
        .org_id)
}

fn provider_id(path: Result<Path<String>, PathRejection>) -> Result<SignInProviderId, HttpError> {
    path.ok()
        .and_then(|Path(text)| text.parse().ok())
        .ok_or_else(not_found)
}

fn refused_next(problem: &'static str) -> HttpError {
    field("next", problem, "The page to return to is not accepted.")
}

fn cause(why: &'static str) -> Cause {
    Cause::new("the sign-in method: ").words(why)
}

fn not_found() -> HttpError {
    HttpError(ApiError::not_found())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_use_of_the_key_is_no_sign_in() -> Result<(), crate::oidc_sign_in::SignError> {
        let key = [7; 32];
        let claims = Claims {
            org_id: Uuid::nil().to_string(),
            provider_id: Uuid::max().to_string(),
            reference_hash: hash("k1"),
            verifier: "v".to_owned(),
            next: None,
            expires: 1,
        };
        let text = sign(STATE_DOMAIN, &key, &claims)?;
        assert_eq!(open_signed(STATE_DOMAIN, &key, &text), Some(claims.clone()));
        assert_eq!(open_signed::<Claims>(STATE_DOMAIN, &[8; 32], &text), None);
        let other = sign(b"krishiv.oidc.state.v1\0", &key, &claims)?;
        assert_eq!(open_signed::<Claims>(STATE_DOMAIN, &key, &other), None);
        Ok(())
    }

    #[test]
    fn only_a_form_from_another_site_gets_a_cross_site_cookie() {
        let form = set_cookie("x", Answer::Form, 600);
        assert_eq!(
            form,
            "__Host-krishiv_sign_in=x; Path=/; HttpOnly; Secure; SameSite=None; Max-Age=600"
        );
        assert!(set_cookie("x", Answer::Query, 600).contains("; SameSite=Lax;"));
    }
}
