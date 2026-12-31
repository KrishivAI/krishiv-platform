// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Sign-in through an organization's OIDC provider, its second half (section 6 the callback row, section 6a rule 5
//! (d); ID1-4 part 1a slice 2b): `GET /api/v1/auth/oidc/{provider}/callback` ([`auth::OIDC_CALLBACK`]), where the
//! provider sends the browser back with a code.
//!
//! **What is checked before the provider is asked**, each a refusal of its own ([`Refusal`]): a `state` this
//! install signed and that has not lapsed ([`open_state`]); its organization the install's (`tenancy.md` section 4
//! rule 7; the open edition has one); its provider the one of the path; the `__Host-krishiv_oidc` cookie present and
//! hashing to the one in `state` (D 5); its `next` passing [`check_next`] again (a reader of `install_settings` can
//! sign a `state`, so nothing in it is taken on the MAC alone; [`crate::oidc_sign_in`]'s module doc); no `error`
//! from the provider and a `code`; the provider still enabled (read once here, before the exchange, as the spec
//! row words it; a provider disabled during the exchange is not read again by the bind).
//!
//! **Then the token exchange** ([`OidcClient::redeem`](crate::oidc_sign_in::OidcClient::redeem), with the cookie's
//! value as the PKCE `code_verifier`), and two checks of the answer here, whatever the client checked: `iss` is the
//! provider's issuer and the nonce hashes to the one in `state`.
//!
//! **Then the platform's part** ([`crate::provider_sign_in`]): the bind to a person, the session, the record and the
//! redirect, the same for every sign-in method.
//!
//! **What a refusal tells the browser.** `/login?error=not_added` for a subject that binds to no person and for a
//! deactivated person, `/login?error=unavailable` when the provider does not answer, and `/login?error=start_again`
//! for every other refusal, a token the client refuses included ([`Refusal::TokenRefused`]: a bad signature or a
//! token of another client is no outage). The client's error behind `unavailable` or `token_refused` (a wrong client
//! secret, a used code) is never sent: the frame logs it beside the support id
//! ([`AnswerCause`](krishiv_platform_api::AnswerCause)). An unknown or malformed provider id, and an install before
//! `init`, are `404` as at `:begin`.

use std::net::SocketAddr;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::{ApiQuery, HttpError};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, OidcProviderId, PlatformId as _, SupportId};
use serde::Deserialize;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::auth;
use crate::authn::cookie;
use crate::oidc_sign_in::{
    COOKIE, IdClaims, OidcClientError, TokenRequest, check_next, clear_cookie, hash, open_state,
    redirect_uri,
};
use crate::org::OidcProvider;
use crate::provider_sign_in::{self, Attempt, Identity, Prover, Stop};
pub use crate::provider_sign_in::{NOT_ADDED, Refusal, START_AGAIN, Signed, UNAVAILABLE};
use crate::routes::{AuthApi, Caller, commit, internal, store_failure};

/// The query the provider sends back (OpenID Connect Core 1.0 sections 3.1.2.5 and 3.1.2.6). Other parameters
/// (`iss`, `scope`, `session_state`, ...) are ignored.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// What a callback that got as far as the provider learned: the provider row and the checked claims.
struct Redeemed {
    provider: OidcProvider,
    claims: IdClaims,
    next: Option<String>,
}

/// `GET /api/v1/auth/oidc/{provider}/callback` (the module doc).
pub(crate) async fn callback(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    query: Result<ApiQuery<CallbackQuery>, HttpError>,
) -> Result<Response, HttpError> {
    let from = Caller::of(&headers, peer);
    if let Err(refused) = api.limits().peer(auth::OIDC_CALLBACK.path, from.address) {
        return Ok(refused.into_response());
    }
    let not_found = || HttpError(ApiError::not_found());
    let provider_id: OidcProviderId = path
        .ok()
        .and_then(|Path(text)| text.parse().ok())
        .ok_or_else(not_found)?;
    let org_id = api
        .store()
        .install_identity()
        .await
        .map_err(|e| store_failure(&e))?
        .ok_or_else(not_found)?
        .org_id;
    let support = support.map(|Extension(s)| s.to_string());
    let query = query.map(|ApiQuery(q)| q).ok();

    let attempt = Attempt {
        api: &api,
        org_id,
        entry: &auth::OIDC_CALLBACK,
        method: "oidc",
        provider_kind: "oidc_provider",
        provider_id: provider_id.to_string(),
        clear_cookie: clear_cookie(),
        from: &from,
        support: support.as_deref(),
    };
    let redeemed = match redeem(&api, org_id, provider_id, &headers, query).await {
        Ok(redeemed) => redeemed,
        Err(stop) => return attempt.stopped(stop).await,
    };
    let provider = &redeemed.provider;
    let prover = Prover {
        name: &provider.name,
        issuer: &provider.issuer,
        owns_email_domains: provider.owns_email_domains,
    };
    attempt
        .finish(
            &prover,
            &identity(&redeemed.claims),
            redeemed.next.as_deref(),
        )
        .await
}

/// The checks before the bind (the module doc's first two paragraphs), in their order.
async fn redeem(
    api: &AuthApi,
    org_id: Uuid,
    provider_id: OidcProviderId,
    headers: &HeaderMap,
    query: Option<CallbackQuery>,
) -> Result<Redeemed, Stop> {
    let query = query.ok_or(Refusal::State)?;
    let key = api
        .store()
        .oidc_state_key()
        .await
        .map_err(|e| Stop::Failed(store_failure(&e)))?
        .ok_or(Refusal::State)?;
    let state = query.state.as_deref().ok_or(Refusal::State)?;
    let claims =
        open_state(&key, state, jiff::Timestamp::now().as_second()).ok_or(Refusal::State)?;
    if claims.org_id != org_id.to_string() {
        return Err(Refusal::Organization.into());
    }
    if claims.provider_id != provider_id.as_uuid().to_string() {
        return Err(Refusal::Provider.into());
    }
    let verifier = cookie(headers, COOKIE)
        .filter(|value| hash(value) == claims.cookie_hash)
        .ok_or(Refusal::Cookie)?;
    if claims
        .next
        .as_deref()
        .is_some_and(|next| check_next(next).is_err())
    {
        return Err(Refusal::Next.into());
    }
    if query.error.is_some() {
        return Err(Refusal::ProviderError.into());
    }
    let code = query.code.as_deref().ok_or(Refusal::NoCode)?;

    let mut tx = api
        .store()
        .organization(org_id)
        .await
        .map_err(|e| Stop::Failed(store_failure(&e)))?;
    let provider = crate::oidc_provider::get(&mut tx, org_id, provider_id)
        .await
        .map_err(|_| Stop::Failed(internal("the provider did not load")))?;
    commit(tx).await.map_err(Stop::Failed)?;
    let provider = provider.filter(|p| p.enabled).ok_or(Refusal::ProviderOff)?;

    // The organization's transaction is closed while the provider is asked.
    let redirect = redirect_uri(&api.origin(), provider_id);
    let request = TokenRequest {
        org_id: krishiv_platform_types::OrgId::from_uuid(org_id),
        issuer: &provider.issuer,
        client_id: &provider.client_id,
        client_secret_ref: &provider.client_secret_ref,
        code,
        redirect_uri: &redirect,
        code_verifier: verifier,
    };
    let id = api.oidc().redeem(&request).await.map_err(|e| {
        // Only the length of the client's word: it can carry a provider's text, which can have an id's form.
        let (refusal, cause) = match &e {
            OidcClientError::Unreachable(why) => (
                Refusal::Unreachable,
                Cause::new("the provider cannot be reached: ").length_of(why),
            ),
            OidcClientError::Refused(why) => (
                Refusal::TokenRefused,
                Cause::new("the provider's answer is refused: ").length_of(why),
            ),
        };
        Stop::RefusedFor(refusal, cause)
    })?;
    if id.issuer != provider.issuer {
        return Err(Refusal::Issuer.into());
    }
    if id.nonce.as_deref().map(hash).as_deref() != Some(claims.nonce_hash.as_str()) {
        return Err(Refusal::Nonce.into());
    }
    Ok(Redeemed {
        provider,
        claims: id,
        next: claims.next,
    })
}

/// The person an ID token's claims name.
fn identity(claims: &IdClaims) -> Identity {
    Identity {
        subject: claims.subject.clone(),
        email: claims.email.clone(),
        email_verified: claims.email_verified,
    }
}

/// [`provider_sign_in::bind`] for an OIDC provider, under the provider row's issuer, which `redeem` checked the
/// token's against: a later caller cannot bind under an issuer the provider row does not have.
///
/// # Errors
/// A database refusal.
pub async fn bind(
    conn: &mut PgConnection,
    org_id: Uuid,
    provider: &OidcProvider,
    claims: &IdClaims,
) -> Result<Result<Signed, Refusal>, sqlx::Error> {
    provider_sign_in::bind(
        conn,
        org_id,
        &provider.issuer,
        provider.owns_email_domains,
        &identity(claims),
    )
    .await
}
