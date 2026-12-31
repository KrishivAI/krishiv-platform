// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Sign-in through an organization's OIDC provider, its first half (section 6 the `:begin` and callback rows and
//! `GET /auth/methods`, section 6a rule 5 (d); ID1-4 part 1a slice 2): what the sign-in page offers
//! ([`auth::METHODS`]) and the start of a sign-in ([`auth::OIDC_BEGIN`]). The callback, which checks what `:begin`
//! sets up and binds the subject, is [`crate::oidc_callback`].
//!
//! **Tied to the browser that began (D 5).** `:begin` draws two random values: the cookie's, which goes to the
//! browser as `__Host-krishiv_oidc` ([`set_cookie`]: `HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/`, no `Domain`, 10
//! minutes), and the nonce, which goes to the provider in the authorization address and comes back inside its ID
//! token. The `state` parameter carries the SHA-256 of each, the organization, the provider, the page to return to
//! and the expiry, signed with HMAC-SHA256 under the install's key (`install_settings` `oidc.state_key`, drawn by
//! `platformd init`; [`krishiv_platform_store::Store::oidc_state_key`]), so every `platformd` process of the
//! install checks what any of them signed. Neither value is stored: the callback finds both hashes in a `state`
//! only this install could sign, and refuses unless the cookie it is sent hashes to the one there.
//!
//! **PKCE as well (RFC 7636, S256):** the cookie's value is the `code_verifier` (43 characters of base64url) and
//! its hash in `state` is the `code_challenge`, byte for byte, so the code is tied to the browser at the provider
//! too; the callback sends the cookie's value in the token exchange. No state is added.
//!
//! **What the callback must not take on the MAC alone.** The key is a row of `install_settings` the application
//! role reads, so a reader of the database can sign a `state`. Such a `state` still needs a code the provider
//! issued for its nonce and a browser holding a cookie of its hash, which no other host can plant; what the forger
//! does choose is `next`, the organization and the provider. So the callback runs [`check_next`] again
//! before it redirects, takes the provider from its own path and refuses a `state` that names another, and takes
//! the organization by `tenancy.md` section 4 rule 7 and refuses a `state` of another one.
//!
//! **The body is optional:** a `POST` with no `Content-Type` and no content is `next` absent; anything else must be
//! the JSON of [`OidcBegin`]. It is read after the per-peer count, so a malformed body counts against the limit.
//!
//! **The provider is reached only through [`OidcClient`]**, so this module makes no network call of its own and its
//! tests use a fake. The real client is [`crate::oidc_client::OutboundOidcClient`] (discovery, the key set, the
//! token exchange through `krishiv-platform-outbound`), given with [`crate::routes::AuthApi::with_oidc`]; without
//! it [`NoOidcClient`] answers every call with "cannot be reached", so `:begin` answers `503` and nothing is
//! written.
//!
//! **`GET /auth/methods` names no person** and, before the organization exists, answers the default set.

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::HeaderMap;
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE, TRANSFER_ENCODING};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use krishiv_platform_api::{ApiJson, HttpError, RouteEntry};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome as RecordOutcome, RecordTable, write_record,
};
use krishiv_platform_store::ways_in;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ErrorCode, OidcProviderId, OrgId, PlatformId as _, SignInProviderId, SupportId,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::auth::{self, OidcBegin, OidcChoice, ProviderChoice, Redirect, SignInMethods};
use crate::credential::passkey::OIDC_ONLY;
use crate::credential::random_bytes;
pub use crate::org::ProviderCheck;
use crate::passkey_routes::append_cookie;
use crate::routes::{AuthApi, Caller, action, commit, field, internal, store_failure};
use crate::sign_in::PASSWORD_METHOD;

/// The cookie that ties a sign-in to the browser that began it (section 6, the callback row).
pub const COOKIE: &str = "__Host-krishiv_oidc";

/// How long a begun sign-in lasts, the cookie and the `state` alike: 10 minutes.
pub const LIFETIME_SECONDS: i64 = 600;

/// The scopes asked for: the subject (`openid`) and the address the bind compares (`email`, section 2 rule 3).
pub const SCOPE: &str = "openid email";

/// The longest `next`, in bytes.
pub const MAX_NEXT_BYTES: usize = 2_048;

/// The most providers `/auth/methods` lists.
const MAX_CHOICES: i64 = 100;

/// What a call to a provider answers.
pub type ClientFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, OidcClientError>> + Send + 'a>>;

/// The calls `platformd` makes to an organization's provider. Part 1b's client makes them through
/// `krishiv-platform-outbound`; tests give a fake.
pub trait OidcClient: Send + Sync + fmt::Debug {
    /// The provider's `authorization_endpoint`, from the discovery document at the issuer (OpenID Connect
    /// Discovery 1.0 section 4), whose `issuer` the client has checked equals `issuer` byte for byte.
    fn authorization_endpoint<'a>(&'a self, issuer: &'a str) -> ClientFuture<'a, String>;

    /// The token exchange (OpenID Connect Core 1.0 section 3.1.3, with RFC 7636's `code_verifier`) and the ID
    /// token's checks of section 3.1.3.7: its signature under the issuer's key set, `iss` equal to `issuer`, `aud`
    /// holding the client id (and `azp` the client id when present), `exp` not passed. The claims the callback reads
    /// are answered; the nonce and the bind are the callback's. A token without a non-empty `sub` is
    /// [`OidcClientError::Refused`]: the bind keys the person by it.
    fn redeem<'a>(&'a self, request: &'a TokenRequest<'a>) -> ClientFuture<'a, IdClaims>;

    /// The checks of `POST /org/oidc-providers/{id}:test`: `discovery`, then `key_set`, each `ok` or a reason
    /// word, fetched afresh (nothing kept is used or changed). This default asks
    /// [`OidcClient::authorization_endpoint`] for the first and leaves the key set `not_checked`.
    fn probe<'a>(&'a self, issuer: &'a str) -> ClientFuture<'a, Vec<ProviderCheck>> {
        Box::pin(async move {
            let discovery = match self.authorization_endpoint(issuer).await {
                Ok(_) => "ok",
                Err(OidcClientError::Unreachable(_)) => "unreachable",
                Err(OidcClientError::Refused(_)) => "refused",
            };
            Ok(vec![
                ProviderCheck::new("discovery", discovery),
                ProviderCheck::new("key_set", "not_checked"),
            ])
        })
    }
}

/// What the token exchange sends besides the provider's endpoints.
#[derive(Debug, Clone, Copy)]
pub struct TokenRequest<'a> {
    /// The organization whose provider this is: its client secret is read in the organization's namespace.
    pub org_id: OrgId,
    /// The provider's issuer, whose discovery names the token endpoint and the key set.
    pub issuer: &'a str,
    /// The client id.
    pub client_id: &'a str,
    /// The client secret's reference in the secrets store; the client reads the secret.
    pub client_secret_ref: &'a str,
    /// The code from the callback's query.
    pub code: &'a str,
    /// The callback's address, the same as the authorization request's.
    pub redirect_uri: &'a str,
    /// The PKCE `code_verifier`: the cookie's value.
    pub code_verifier: &'a str,
}

/// The claims of a checked ID token that the callback reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdClaims {
    /// `iss`.
    pub issuer: String,
    /// `sub`.
    pub subject: String,
    /// `nonce`, when the token has one.
    pub nonce: Option<String>,
    /// `email`, when the token has one.
    pub email: Option<String>,
    /// `email_verified`, when the token has it.
    pub email_verified: Option<bool>,
}

/// The most bytes of a provider's error body an [`OidcClientError`]'s text carries; a client cuts on a character
/// boundary at or before it (`str::floor_char_boundary`), never mid-character.
pub const OIDC_ERROR_TEXT_MAX: usize = 512;

/// Why a call to a provider gave nothing.
///
/// The text of either variant is written to the log (by `:begin` and the callback), never sent. A client writes it
/// so that it never holds the authorization code, the `code_verifier`, the client secret or a token, and cuts a
/// provider's error body in it to at most [`OIDC_ERROR_TEXT_MAX`] bytes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OidcClientError {
    /// The provider did not answer, or answered with an error (`503`).
    #[error("the provider cannot be reached: {0}")]
    Unreachable(String),
    /// The provider answered something that is refused, such as a discovery document of another issuer (`503`).
    #[error("the provider's answer is refused: {0}")]
    Refused(String),
}

/// The client of a state given no other (`AuthApi::new`): every call is [`OidcClientError::Unreachable`].
#[derive(Debug, Clone, Copy, Default)]
pub struct NoOidcClient;

impl OidcClient for NoOidcClient {
    fn authorization_endpoint<'a>(&'a self, _issuer: &'a str) -> ClientFuture<'a, String> {
        Box::pin(async {
            Err(OidcClientError::Unreachable(
                "this build has no OIDC client".to_owned(),
            ))
        })
    }

    fn redeem<'a>(&'a self, _request: &'a TokenRequest<'a>) -> ClientFuture<'a, IdClaims> {
        Box::pin(async {
            Err(OidcClientError::Unreachable(
                "this build has no OIDC client".to_owned(),
            ))
        })
    }
}

/// What a signed `state` carries. The ids are their text (hyphenated UUIDs); the hashes are SHA-256 in unpadded
/// base64url.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateClaims {
    /// The organization (`tenancy.md` section 4 rule 7: the callback takes it from here).
    #[serde(rename = "o")]
    pub org_id: String,
    /// The provider the sign-in began with; the callback's path must name the same one.
    #[serde(rename = "p")]
    pub provider_id: String,
    /// The hash of the cookie's value.
    #[serde(rename = "c")]
    pub cookie_hash: String,
    /// The hash of the nonce sent to the provider.
    #[serde(rename = "n")]
    pub nonce_hash: String,
    /// The page to return to, checked by [`check_next`] at `:begin`.
    #[serde(rename = "x", default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    /// When the sign-in lapses, in seconds since the Unix epoch.
    #[serde(rename = "e")]
    pub expires: i64,
}

/// The form's version, the first part of every `state`.
const STATE_VERSION: &str = "v1";

/// What the MAC covers before the payload, so a MAC of this key over another kind of text never passes here.
const STATE_DOMAIN: &[u8] = b"krishiv.oidc.state.v1\0";

/// Why a `state` could not be signed (neither happens: the claims are plain JSON, and HMAC takes a key of any
/// length).
#[derive(Debug, thiserror::Error)]
pub enum SignError {
    /// The claims could not be written as JSON.
    #[error("the state's claims: {0}")]
    Json(#[from] serde_json::Error),
    /// The MAC refused the key.
    #[error("the state key is refused")]
    Key,
}

fn state_mac(domain: &[u8], key: &[u8; 32], payload: &str) -> Option<Hmac<Sha256>> {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).ok()?;
    mac.update(domain);
    mac.update(payload.as_bytes());
    Some(mac)
}

/// The `state` text: `v1.<payload>.<MAC>`, the payload the claims' JSON and both parts unpadded base64url.
///
/// # Errors
/// [`SignError`] (never in practice).
pub fn sign_state(key: &[u8; 32], claims: &StateClaims) -> Result<String, SignError> {
    sign(STATE_DOMAIN, key, claims)
}

/// [`sign_state`] for any claims; `domain` ends in a zero byte and is of this kind of claims alone.
pub(crate) fn sign<T: Serialize>(
    domain: &[u8],
    key: &[u8; 32],
    claims: &T,
) -> Result<String, SignError> {
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims)?);
    let mac = state_mac(domain, key, &payload).ok_or(SignError::Key)?;
    let tag = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    Ok(format!("{STATE_VERSION}.{payload}.{tag}"))
}

/// The claims of a `state` this key signed that has not lapsed at `now` (seconds since the epoch); `None` for any
/// other text.
#[must_use]
pub fn open_state(key: &[u8; 32], text: &str, now: i64) -> Option<StateClaims> {
    open_signed(STATE_DOMAIN, key, text).filter(|claims: &StateClaims| now < claims.expires)
}

/// The claims of a text [`sign`] made with this domain and key, whatever their expiry. The MAC is compared in constant
/// time before the payload is read.
pub(crate) fn open_signed<T: DeserializeOwned>(
    domain: &[u8],
    key: &[u8; 32],
    text: &str,
) -> Option<T> {
    let mut parts = text.split('.');
    let (Some(STATE_VERSION), Some(payload), Some(tag), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
    state_mac(domain, key, payload)?.verify_slice(&tag).ok()?;
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()
}

/// The SHA-256 of a value in unpadded base64url, as a `state` holds it.
#[must_use]
pub fn hash(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(value.as_bytes()))
}

/// Checks a `next`: a path of this origin. It starts with one `/` and the next character is neither `/` nor `\`
/// (`//host` and `/\host` name another host), and nothing in it is a `\`, a control character or white space
/// (a browser drops a tab or a line break inside an address, so `/<tab>/host` would become `//host`; it reads `\`
/// as `/`). At most [`MAX_NEXT_BYTES`].
///
/// # Errors
/// The problem, for the `400`.
pub fn check_next(next: &str) -> Result<(), &'static str> {
    if next.len() > MAX_NEXT_BYTES {
        return Err("is longer than 2,048 bytes");
    }
    let Some(rest) = next.strip_prefix('/') else {
        return Err("is not a path of this origin (it must start with `/`)");
    };
    if rest.starts_with('/') {
        return Err("names another host (`//`)");
    }
    if next
        .chars()
        .any(|c| c == '\\' || c.is_control() || c.is_whitespace())
    {
        return Err("holds a `\\`, a control character or white space");
    }
    Ok(())
}

/// A value of a query: every byte but RFC 3986's unreserved ones percent-encoded.
fn query_value(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    out
}

/// What an authorization request carries besides the endpoint.
#[derive(Debug, Clone, Copy)]
pub struct AuthorizationRequest<'a> {
    /// The provider's client id for this install.
    pub client_id: &'a str,
    /// The callback's address.
    pub redirect_uri: &'a str,
    /// The signed `state`.
    pub state: &'a str,
    /// The nonce.
    pub nonce: &'a str,
    /// The PKCE `code_challenge` (S256 of the verifier, unpadded base64url).
    pub code_challenge: &'a str,
}

/// The authorization request (OpenID Connect Core 1.0 section 3.1.2.1, the code flow, with RFC 7636's S256
/// challenge): `response_type=code`, the client, the redirect address, [`SCOPE`], `state`, the nonce and the
/// challenge, added to any query the endpoint has.
#[must_use]
pub fn authorization_url(endpoint: &str, request: &AuthorizationRequest<'_>) -> String {
    let joiner = if endpoint.contains('?') { '&' } else { '?' };
    format!(
        "{endpoint}{joiner}response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&nonce={}\
         &code_challenge={}&code_challenge_method=S256",
        query_value(request.client_id),
        query_value(request.redirect_uri),
        query_value(SCOPE),
        query_value(request.state),
        query_value(request.nonce),
        query_value(request.code_challenge),
    )
}

/// The `Set-Cookie` value `:begin` sends.
#[must_use]
pub fn set_cookie(value: &str) -> String {
    format!("{COOKIE}={value}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={LIFETIME_SECONDS}")
}

/// The `Set-Cookie` value that removes the cookie (the callback's).
#[must_use]
pub fn clear_cookie() -> String {
    format!("{COOKIE}=; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=0")
}

/// Whether the address a provider's discovery or a sign-in method names is one the browser may be sent to: `https`, a
/// host, no fragment, nothing that is white space or a control character.
pub(crate) fn endpoint_ok(endpoint: &str) -> bool {
    endpoint
        .strip_prefix("https://")
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with(['/', '?', '#']))
        && !endpoint.contains('#')
        && !endpoint
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
}

/// `GET /api/v1/auth/methods`: by the organization's `sign_in.methods` (section 6a rule 3) and its enabled
/// providers of every method, by name. The default set before the organization exists (`password_and_second_step`, no
/// provider).
pub(crate) async fn methods(State(api): State<AuthApi>) -> Result<Response, HttpError> {
    let org = api
        .store()
        .install_identity()
        .await
        .map_err(|e| store_failure(&e))?;
    let answer = match org {
        None => SignInMethods {
            password: true,
            passkey: api.passkeys().is_some(),
            authenticator_app: api.seed_sealer().is_some(),
            oidc: Vec::new(),
            providers: Vec::new(),
            device: true,
        },
        Some(identity) => {
            let mut tx = api
                .store()
                .organization(identity.org_id)
                .await
                .map_err(|e| store_failure(&e))?;
            let (passkeys, apps) = (api.passkeys().is_some(), api.seed_sealer().is_some());
            let answer = sign_in_methods(&mut tx, identity.org_id, passkeys, apps)
                .await
                .map_err(|_| internal("the sign-in methods did not load"))?;
            commit(tx).await?;
            answer
        }
    };
    Ok(ApiJson(answer).into_response())
}

/// The organization's sign-in methods as `/auth/methods` answers them, read in `conn`'s organization
/// transaction: by `sign_in.methods` (section 6a rule 3) and the enabled providers, by name then id. `passkeys`
/// is whether the install has a relying party: one whose console address makes none answers `503` on the
/// passkey routes, so no button. `apps` is whether it can seal an authenticator app's seed.
///
/// # Errors
/// The database.
pub(crate) async fn sign_in_methods(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    passkeys: bool,
    apps: bool,
) -> Result<SignInMethods, sqlx::Error> {
    let (method, allowed) = ways_in::policy(conn, org_id).await?;
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, name FROM oidc_providers WHERE org_id = $1 AND enabled ORDER BY name, id LIMIT $2",
    )
    .bind(org_id)
    .bind(MAX_CHOICES)
    .fetch_all(&mut *conn)
    .await?;
    let oidc = rows
        .into_iter()
        .map(|(id, name)| OidcChoice {
            id: OidcProviderId::from_uuid(id),
            name,
        })
        .collect();
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, name, method FROM enabled_sign_in_providers \
         WHERE org_id = $1 AND method <> 'oidc' ORDER BY name, id LIMIT $2",
    )
    .bind(org_id)
    .bind(MAX_CHOICES)
    .fetch_all(&mut *conn)
    .await?;
    let providers = rows
        .into_iter()
        .map(|(id, name, method)| ProviderChoice {
            id: SignInProviderId::from_uuid(id),
            name,
            method,
        })
        .collect();
    Ok(SignInMethods {
        password: method == PASSWORD_METHOD,
        passkey: method != OIDC_ONLY && passkeys && allowed.passkey,
        authenticator_app: method == PASSWORD_METHOD && apps && allowed.totp,
        oidc,
        providers,
        device: true,
    })
}

/// Whether a request has no body: no `Content-Type`, and a `Content-Length` of 0 or none (and no
/// `Transfer-Encoding`).
pub(crate) fn bodiless(headers: &HeaderMap) -> bool {
    !headers.contains_key(CONTENT_TYPE)
        && !headers.contains_key(TRANSFER_ENCODING)
        && headers
            .get(CONTENT_LENGTH)
            .is_none_or(|length| length.as_bytes() == b"0")
}

/// `POST /api/v1/auth/oidc/{provider}:begin`: an enabled provider of the organization, its authorization address
/// with a signed `state`, a nonce and the PKCE challenge, and the cookie. An unknown, malformed or disabled
/// provider, and an install before `init`, are `404`; a provider that cannot be reached is `503` and nothing is
/// written. The body is optional (the module doc).
pub(crate) async fn begin(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<Response, HttpError> {
    let from = Caller::of(&headers, peer);
    if let Err(refused) = api.limits().peer(auth::OIDC_BEGIN.path, from.address) {
        return Ok(refused.into_response());
    }
    let body = if bodiless(&headers) {
        OidcBegin::default()
    } else {
        let ApiJson(body) = ApiJson::<OidcBegin>::from_request(request, &()).await?;
        body
    };
    let not_found = || HttpError(ApiError::not_found());
    let provider_id: OidcProviderId = path
        .ok()
        .and_then(|Path(text)| text.parse().ok())
        .ok_or_else(not_found)?;
    if let Some(next) = body.next.as_deref() {
        check_next(next)
            .map_err(|problem| field("next", problem, "The page to return to is not accepted."))?;
    }
    let identity = api
        .store()
        .install_identity()
        .await
        .map_err(|e| store_failure(&e))?
        .ok_or_else(not_found)?;
    let org_id = identity.org_id;
    let started = start(&api, org_id, provider_id, body.next).await?;

    let support = support.map(|Extension(s)| s.to_string());
    record_begin(
        &api,
        org_id,
        &Begun {
            entry: &auth::OIDC_BEGIN,
            provider_kind: "oidc_provider",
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

/// What the record of a `:begin` names.
pub(crate) struct Begun<'a> {
    pub(crate) entry: &'static RouteEntry,
    pub(crate) provider_kind: &'static str,
    pub(crate) provider_id: &'a str,
    pub(crate) provider_name: &'a str,
}

/// Writes the record of a `:begin`, in a transaction of its own.
pub(crate) async fn record_begin(
    api: &AuthApi,
    org_id: Uuid,
    begun: &Begun<'_>,
    from: &Caller,
    support: Option<&str>,
) -> Result<(), HttpError> {
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        action(begun.entry),
        RecordOutcome::Allowed,
    );
    record.object = Some(Object {
        kind: begun.provider_kind,
        id: Some(begun.provider_id),
        name: Some(begun.provider_name),
    });
    record.client_ip = from.address;
    record.user_agent = from.user_agent.as_deref();
    record.support_id = support;
    let mut tx = api
        .store()
        .organization(org_id)
        .await
        .map_err(|e| store_failure(&e))?;
    write_record(&mut tx, &record)
        .await
        .map_err(|e| store_failure(&e))?;
    commit(tx).await
}

/// The key that signs what a browser carries from `:begin` to the callback; `503` on an install that has none yet.
pub(crate) async fn state_key(api: &AuthApi) -> Result<[u8; 32], HttpError> {
    let key = api.store().oidc_state_key().await;
    key.map_err(|e| store_failure(&e))?.ok_or_else(|| {
        HttpError(
            ApiError::new(
                ErrorCode::Unavailable,
                "Single sign-on is not ready on this Krishiv yet.",
            )
            .with_hint("Your admin runs “krishiv admin init --no-link” once to finish it; it keeps the organization."),
        )
    })
}

/// A provider sign-in that is ready to be sent to the provider.
pub(crate) struct Started {
    /// The provider's page, with this sign-in's state, nonce and challenge.
    pub(crate) authorization_url: String,
    /// The `Set-Cookie` value that binds the state to this browser.
    pub(crate) cookie: String,
    /// The provider's name, for the audit record.
    pub(crate) provider_name: String,
}

/// Starts a sign-in at the enabled provider `provider_id` of `org_id`; `next` is checked by the caller. Writes
/// nothing. Shared by `:begin` and, where the provider is the only way in, an invitation's `:accept`.
pub(crate) async fn start(
    api: &AuthApi,
    org_id: Uuid,
    provider_id: OidcProviderId,
    next: Option<String>,
) -> Result<Started, HttpError> {
    let mut tx = api
        .store()
        .organization(org_id)
        .await
        .map_err(|e| store_failure(&e))?;
    let provider = crate::oidc_provider::get(&mut tx, org_id, provider_id)
        .await
        .map_err(|_| internal("the provider did not load"))?;
    commit(tx).await?;
    let provider = provider
        .filter(|p| p.enabled)
        .ok_or_else(|| HttpError(ApiError::not_found()))?;
    let key = state_key(api).await?;

    // The provider is asked before anything is drawn or written; the organization's transaction is closed.
    let endpoint = api
        .oidc()
        .authorization_endpoint(&provider.issuer)
        .await
        .map_err(|_| unreachable("the provider's discovery document did not load"))?;
    if !endpoint_ok(&endpoint) {
        return Err(unreachable(
            "the provider's authorization endpoint is not an https address",
        ));
    }

    let cookie = URL_SAFE_NO_PAD.encode(
        random_bytes::<32>().map_err(|_| internal("no random bytes for the state cookie"))?,
    );
    let nonce = URL_SAFE_NO_PAD
        .encode(random_bytes::<32>().map_err(|_| internal("no random bytes for the nonce"))?);
    let claims = StateClaims {
        org_id: org_id.to_string(),
        provider_id: provider_id.as_uuid().to_string(),
        cookie_hash: hash(&cookie),
        nonce_hash: hash(&nonce),
        next,
        expires: jiff::Timestamp::now().as_second() + LIFETIME_SECONDS,
    };
    let state =
        sign_state(&key, &claims).map_err(|_| internal("the sign-in state was not signed"))?;
    let redirect_uri = redirect_uri(&api.origin(), provider_id);
    let authorization_url = authorization_url(
        &endpoint,
        &AuthorizationRequest {
            client_id: &provider.client_id,
            redirect_uri: &redirect_uri,
            state: &state,
            nonce: &nonce,
            code_challenge: &claims.cookie_hash,
        },
    );
    Ok(Started {
        authorization_url,
        cookie: set_cookie(&cookie),
        provider_name: provider.name,
    })
}

/// The callback's address at the console's origin ([`AuthApi::origin`]), which the authorization request and the
/// token exchange both send; a provider compares it exactly with the one registered.
pub(crate) fn redirect_uri(origin: &str, provider_id: OidcProviderId) -> String {
    format!(
        "{origin}{}",
        auth::OIDC_CALLBACK
            .path
            .replace("{provider}", &provider_id.to_string())
    )
}

/// `503`: the provider gave nothing usable; the sign-in page says to try again.
pub(crate) fn unreachable(cause: impl Into<Cause>) -> HttpError {
    HttpError(
        ApiError::new(
            ErrorCode::Unavailable,
            "Your sign-in provider did not answer. Try again in a minute.",
        )
        .with_hint("If it keeps happening, ask your admin to test it in Organization, Sign-in.")
        .with_cause(cause),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims() -> StateClaims {
        StateClaims {
            org_id: Uuid::nil().to_string(),
            provider_id: Uuid::max().to_string(),
            cookie_hash: hash("cookie"),
            nonce_hash: hash("nonce"),
            next: Some("/w/default".to_owned()),
            expires: 1_000,
        }
    }

    #[test]
    fn a_state_opens_only_under_its_key_unchanged_and_in_time() -> Result<(), SignError> {
        let key = [7; 32];
        let state = sign_state(&key, &claims())?;
        assert!(state.starts_with("v1."));
        assert_eq!(open_state(&key, &state, 999), Some(claims()));
        // Lapsed at its expiry.
        assert_eq!(open_state(&key, &state, 1_000), None);
        // Another key.
        assert_eq!(open_state(&[8; 32], &state, 0), None);
        // Another payload under the same MAC.
        let mut other = claims();
        other.org_id = Uuid::max().to_string();
        let forged = sign_state(&key, &other)?;
        let (_, forged_payload) = forged.split_once('.').unwrap_or_default();
        let forged_payload = forged_payload.split('.').next().unwrap_or_default();
        let tag = state.rsplit('.').next().unwrap_or_default();
        assert_eq!(
            open_state(&key, &format!("v1.{forged_payload}.{tag}"), 0),
            None
        );
        // Another version, a missing or extra part, text that is not base64url.
        let body = state.strip_prefix("v1.").unwrap_or_default();
        for text in [
            format!("v2.{body}"),
            body.to_owned(),
            format!("{state}.x"),
            "v1.!.!".to_owned(),
            String::new(),
        ] {
            assert_eq!(open_state(&key, &text, 0), None, "{text}");
        }
        Ok(())
    }

    #[test]
    fn next_is_a_path_of_this_origin() {
        for good in ["/", "/w/default/q?x=1#top", "/a/%2F/b", "/men\u{fc}"] {
            assert_eq!(check_next(good), Ok(()), "{good}");
        }
        for bad in [
            "",
            "w/default",
            "https://evil.example",
            "//evil.example",
            "/\\evil.example",
            "/a\\b",
            "/\t/evil.example",
            "/a\nb",
            "/a b",
            "/\u{a0}",
        ] {
            assert!(check_next(bad).is_err(), "{bad:?}");
        }
        assert!(check_next(&format!("/{}", "a".repeat(MAX_NEXT_BYTES))).is_err());
        assert_eq!(
            check_next(&format!("/{}", "a".repeat(MAX_NEXT_BYTES - 1))),
            Ok(())
        );
    }

    #[test]
    fn the_authorization_address_encodes_each_value() {
        let url = authorization_url(
            "https://idp.example/authorize?tenant=a",
            &AuthorizationRequest {
                client_id: "client id&x=1",
                redirect_uri: "https://krishiv.example.com/api/v1/auth/oidc/p/callback",
                state: "v1.a-b_c.d",
                nonce: "n~",
                code_challenge: "c_-",
            },
        );
        assert_eq!(
            url,
            "https://idp.example/authorize?tenant=a&response_type=code&client_id=client%20id%26x%3D1\
             &redirect_uri=https%3A%2F%2Fkrishiv.example.com%2Fapi%2Fv1%2Fauth%2Foidc%2Fp%2Fcallback\
             &scope=openid%20email&state=v1.a-b_c.d&nonce=n~&code_challenge=c_-&code_challenge_method=S256"
        );
        let plain = AuthorizationRequest {
            client_id: "c",
            redirect_uri: "r",
            state: "s",
            nonce: "n",
            code_challenge: "x",
        };
        assert!(
            authorization_url("https://idp.example/a", &plain)
                .starts_with("https://idp.example/a?response_type")
        );
    }

    #[test]
    fn the_cookie_has_the_host_prefix_and_no_domain() {
        let set = set_cookie("v");
        assert!(set.starts_with("__Host-krishiv_oidc=v; Path=/;"));
        assert!(set.contains("; Secure;") && set.contains("; HttpOnly;"));
        assert!(set.contains("SameSite=Lax") && set.ends_with("Max-Age=600"));
        assert!(!set.to_ascii_lowercase().contains("domain"));
        assert!(clear_cookie().ends_with("Max-Age=0"));
    }

    #[test]
    fn only_an_https_endpoint_is_followed() {
        assert!(endpoint_ok("https://idp.example/authorize"));
        assert!(endpoint_ok("https://idp.example/authorize?tenant=a"));
        for bad in [
            "http://idp.example/authorize",
            "https://",
            "https:///path",
            "https://idp.example/a#f",
            "https://idp.example/a b",
            "javascript:alert(1)",
        ] {
            assert!(!endpoint_ok(bad), "{bad}");
        }
    }
}
