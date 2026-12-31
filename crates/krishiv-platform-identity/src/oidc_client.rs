// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The [`OidcClient`] that reaches a provider (ID1-4 part 1b): discovery, the key set and the token exchange,
//! each request through `krishiv-platform-outbound`, so every address a provider's documents name is checked
//! before it is reached.
//!
//! **Discovery** (OpenID Connect Discovery 1.0 section 4): `GET {issuer}/.well-known/openid-configuration` (one
//! trailing `/` of the issuer dropped), whose `issuer` must equal the provider's byte for byte, naming
//! `authorization_endpoint`, `token_endpoint` and `jwks_uri`. It is kept [`DISCOVERY_TTL_SECONDS`] per issuer.
//!
//! **The key set** is fetched with the discovery and kept as long. A token whose key is not in it (a provider that
//! rotated) fetches it again, at most once per [`REFETCH_SECONDS`] per issuer, so tokens naming unknown keys do not
//! turn into a request each.
//!
//! **The token exchange** (Core section 3.1.3.1, RFC 7636): a form `POST` of the code, the redirect address and
//! the `code_verifier`, the client authenticated with HTTP Basic (`client_secret_basic`, RFC 6749 section 2.3.1:
//! each part form-encoded), the secret read at the call from its reference ([`crate::secret_ref`]). The answer's
//! `id_token` is checked by [`crate::jose::verify_id_token`].
//!
//! **What an error says.** [`OidcClientError::Unreachable`] for a provider that did not answer or answered an
//! error status, [`OidcClientError::Refused`] for an answer that fails a check. The text never holds the code, the
//! verifier, the secret or a token; a provider's error body is cut to [`OIDC_ERROR_TEXT_MAX`] bytes.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::Bytes;
use axum::http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jiff::Timestamp;
use krishiv_platform_outbound::{
    Client, Egress, Http, Limits, OutboundError, Request, Response, Rules,
};
use krishiv_platform_types::clock::Clock;
use serde_json::{Map, Value};
use url::form_urlencoded;

use crate::jose::{self, Expected, JoseError, Jwk};
use crate::oidc_sign_in::{
    ClientFuture, IdClaims, OIDC_ERROR_TEXT_MAX, OidcClient, OidcClientError, ProviderCheck,
    TokenRequest,
};
use crate::secret_ref::{EnvOrFile, SecretSource};

/// How long a discovery document and its key set are kept.
pub const DISCOVERY_TTL_SECONDS: i64 = 3_600;

/// The least time between two fetches of an issuer's key set for an unknown key.
pub const REFETCH_SECONDS: i64 = 60;

/// The most issuers kept; past it the cache starts again empty.
pub const MAX_ISSUERS: usize = 1_024;

/// What a fetch answers.
pub type FetchFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Response, OutboundError>> + Send + 'a>>;

/// Sends a request to an address from data: [`Client`], or a fake in tests.
pub trait Fetch: Send + Sync + fmt::Debug {
    /// Sends `request` once (no redirect followed).
    fn fetch(&self, request: Request) -> FetchFuture<'_>;
}

impl Fetch for Client {
    fn fetch(&self, request: Request) -> FetchFuture<'_> {
        Box::pin(async move { self.send(&request).await })
    }
}

/// A provider's discovery, as kept.
#[derive(Debug, Clone)]
struct Provider {
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    keys: Arc<[Jwk]>,
    fetched: Timestamp,
    keys_fetched: Timestamp,
}

/// The [`OidcClient`] over `krishiv-platform-outbound`.
pub struct OutboundOidcClient {
    fetch: Arc<dyn Fetch>,
    secrets: Arc<dyn SecretSource>,
    clock: Arc<dyn Clock>,
    cache: Mutex<HashMap<String, Provider>>,
}

impl fmt::Debug for OutboundOidcClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutboundOidcClient")
            .field("fetch", &self.fetch)
            .field("secrets", &self.secrets)
            .finish_non_exhaustive()
    }
}

fn unreachable(error: &OutboundError) -> OidcClientError {
    match error {
        OutboundError::BadUrl(_) | OutboundError::Refused { .. } | OutboundError::TooLarge(_) => {
            OidcClientError::Refused(error.to_string())
        }
        _ => OidcClientError::Unreachable(error.to_string()),
    }
}

fn refused(what: impl fmt::Display) -> OidcClientError {
    OidcClientError::Refused(what.to_string())
}

/// `text` cut to at most [`OIDC_ERROR_TEXT_MAX`] bytes on a character boundary.
fn cut(text: &str) -> &str {
    &text[..text.floor_char_boundary(OIDC_ERROR_TEXT_MAX)]
}

/// The body of a `200` answer as a JSON object; another status is the provider's error.
fn json_object(answer: &Response, what: &str) -> Result<Map<String, Value>, OidcClientError> {
    if !answer.status.is_success() {
        return Err(OidcClientError::Unreachable(format!(
            "the {what} answered {}: {}",
            answer.status,
            cut(&String::from_utf8_lossy(&answer.body))
        )));
    }
    match serde_json::from_slice(&answer.body) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(refused(format_args!("the {what} is not a JSON object"))),
    }
}

fn get(url: &str) -> Request {
    let mut request = Request::get(url);
    request
        .headers
        .insert(ACCEPT, HeaderValue::from_static("application/json"));
    request
}

impl OutboundOidcClient {
    /// A client sending through `fetch`, reading client secrets from `secrets`.
    #[must_use]
    pub fn new(
        fetch: Arc<dyn Fetch>,
        secrets: Arc<dyn SecretSource>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            fetch,
            secrets,
            clock,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// The client `platformd serve` gives the sign-in routes: `https` only, `egress` as the address policy,
    /// [`Limits::default`], the system resolver and the webpki roots, client secrets from `secrets`.
    ///
    /// # Errors
    /// As [`Client::with_tls12`] (the TLS configuration).
    pub fn for_install(
        egress: Egress,
        secrets: EnvOrFile,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, OutboundError> {
        let rules = Rules {
            egress,
            http: Http::Never,
        };
        // A customer's identity provider may have nothing newer than TLS 1.2.
        let client = Client::with_tls12(rules, Limits::default())?;
        Ok(Self::new(Arc::new(client), Arc::new(secrets), clock))
    }

    fn kept(&self, issuer: &str) -> Option<Provider> {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.clock.now().as_second();
        cache
            .get(issuer)
            .filter(|p| now - p.fetched.as_second() < DISCOVERY_TTL_SECONDS)
            .cloned()
    }

    fn keep(&self, issuer: &str, provider: Provider) {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= MAX_ISSUERS && !cache.contains_key(issuer) {
            cache.clear();
        }
        cache.insert(issuer.to_owned(), provider);
    }

    /// The provider's discovery and key set, kept or fetched.
    async fn provider(&self, issuer: &str) -> Result<Provider, OidcClientError> {
        if let Some(kept) = self.kept(issuer) {
            return Ok(kept);
        }
        let address = format!(
            "{}/.well-known/openid-configuration",
            issuer.strip_suffix('/').unwrap_or(issuer)
        );
        let answer = self
            .fetch
            .fetch(get(&address))
            .await
            .map_err(|e| unreachable(&e))?;
        let doc = json_object(&answer, "discovery document")?;
        if doc.get("issuer").and_then(Value::as_str) != Some(issuer) {
            return Err(refused("the discovery document names another issuer"));
        }
        let member = |name: &str| {
            doc.get(name)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| refused(format_args!("the discovery document has no {name}")))
        };
        let jwks_uri = member("jwks_uri")?;
        let now = self.clock.now();
        let provider = Provider {
            authorization_endpoint: member("authorization_endpoint")?,
            token_endpoint: member("token_endpoint")?,
            keys: self.keys(&jwks_uri).await?,
            jwks_uri,
            fetched: now,
            keys_fetched: now,
        };
        self.keep(issuer, provider.clone());
        Ok(provider)
    }

    async fn keys(&self, jwks_uri: &str) -> Result<Arc<[Jwk]>, OidcClientError> {
        let answer = self
            .fetch
            .fetch(get(jwks_uri))
            .await
            .map_err(|e| unreachable(&e))?;
        if !answer.status.is_success() {
            json_object(&answer, "key set")?;
        }
        Ok(jose::parse_jwks(&answer.body).map_err(refused)?.into())
    }

    /// The key set fetched again for an unknown key, unless it was fetched less than [`REFETCH_SECONDS`] ago.
    async fn refetched(
        &self,
        issuer: &str,
        provider: &Provider,
    ) -> Result<Option<Arc<[Jwk]>>, OidcClientError> {
        let now = self.clock.now();
        {
            let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            let last = cache
                .get(issuer)
                .map_or(provider.keys_fetched, |p| p.keys_fetched);
            if now.as_second() - last.as_second() < REFETCH_SECONDS {
                return Ok(None);
            }
            // Claimed before the fetch, so concurrent tokens with unknown keys make one request; an issuer the
            // cache let go (the `MAX_ISSUERS` clear) is kept again with the claim.
            if let Some(kept) = cache.get_mut(issuer) {
                kept.keys_fetched = now;
            } else {
                if cache.len() >= MAX_ISSUERS {
                    cache.clear();
                }
                let mut claimed = provider.clone();
                claimed.keys_fetched = now;
                cache.insert(issuer.to_owned(), claimed);
            }
        }
        let keys = self.keys(&provider.jwks_uri).await?;
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(kept) = cache.get_mut(issuer) {
            kept.keys = keys.clone();
        }
        Ok(Some(keys))
    }

    async fn exchange(
        &self,
        request: &TokenRequest<'_>,
        provider: &Provider,
    ) -> Result<String, OidcClientError> {
        let secret = self
            .secrets
            .read(request.org_id, request.client_secret_ref)
            .await
            .map_err(refused)?;
        let encode =
            |text: &str| form_urlencoded::byte_serialize(text.as_bytes()).collect::<String>();
        let basic = STANDARD.encode(format!(
            "{}:{}",
            encode(request.client_id),
            encode(secret.expose())
        ));
        let body = form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", request.code)
            .append_pair("redirect_uri", request.redirect_uri)
            .append_pair("code_verifier", request.code_verifier)
            .finish();
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        let mut authorization = HeaderValue::from_str(&format!("Basic {basic}"))
            .map_err(|_| refused("the client credentials are not a header value"))?;
        authorization.set_sensitive(true);
        headers.insert(AUTHORIZATION, authorization);
        let answer = self
            .fetch
            .fetch(Request {
                method: Method::POST,
                url: provider.token_endpoint.clone(),
                headers,
                body: Bytes::from(body),
            })
            .await
            .map_err(|e| unreachable(&e))?;
        // RFC 6749 section 5.2: a 4xx is the provider refusing the code or the client (`invalid_grant` for a
        // replayed or expired code, `invalid_client` for a wrong secret), not an outage; but `408` and `429` are
        // the provider being busy, so they stay an outage, as a 5xx is.
        if answer.status.is_client_error()
            && answer.status != StatusCode::REQUEST_TIMEOUT
            && answer.status != StatusCode::TOO_MANY_REQUESTS
        {
            return Err(refused(format_args!(
                "the token endpoint answered {}: {}",
                answer.status,
                cut(&String::from_utf8_lossy(&answer.body))
            )));
        }
        let doc = json_object(&answer, "token endpoint")?;
        doc.get("id_token")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| refused("the token endpoint's answer has no id_token"))
    }
}

/// The reason word of an outbound failure, as `:test` answers it.
fn word(error: &OutboundError) -> &'static str {
    match error {
        OutboundError::BadUrl(_) => "bad_address",
        OutboundError::Unresolved { .. } => "unresolved",
        OutboundError::Refused { .. } => "address_refused",
        OutboundError::Connect(_) => "unreachable",
        OutboundError::Tls(_) => "tls_failed",
        OutboundError::Http(_) => "http_failed",
        OutboundError::Deadline(_) => "timeout",
        OutboundError::TooLarge(_) => "too_large",
    }
}

impl OutboundOidcClient {
    /// `discovery`'s outcome and, when it passed, the key set's address.
    async fn probe_discovery(&self, issuer: &str) -> Result<String, &'static str> {
        let address = format!(
            "{}/.well-known/openid-configuration",
            issuer.strip_suffix('/').unwrap_or(issuer)
        );
        let answer = self
            .fetch
            .fetch(get(&address))
            .await
            .map_err(|e| word(&e))?;
        if !answer.status.is_success() {
            return Err("error_status");
        }
        let Ok(Value::Object(doc)) = serde_json::from_slice::<Value>(&answer.body) else {
            return Err("not_json");
        };
        if doc.get("issuer").and_then(Value::as_str) != Some(issuer) {
            return Err("issuer_mismatch");
        }
        let has = |name: &str| doc.get(name).and_then(Value::as_str);
        match (
            has("authorization_endpoint"),
            has("token_endpoint"),
            has("jwks_uri"),
        ) {
            (Some(_), Some(_), Some(jwks_uri)) => Ok(jwks_uri.to_owned()),
            _ => Err("incomplete"),
        }
    }

    async fn probe_keys(&self, jwks_uri: &str) -> &'static str {
        match self.fetch.fetch(get(jwks_uri)).await {
            Err(e) => word(&e),
            Ok(answer) if !answer.status.is_success() => "error_status",
            Ok(answer) => match jose::parse_jwks(&answer.body) {
                Err(_) => "not_a_key_set",
                Ok(keys) if keys.is_empty() => "no_usable_key",
                Ok(_) => "ok",
            },
        }
    }
}

impl OidcClient for OutboundOidcClient {
    fn probe<'a>(&'a self, issuer: &'a str) -> ClientFuture<'a, Vec<ProviderCheck>> {
        Box::pin(async move {
            let (discovery, key_set) = match self.probe_discovery(issuer).await {
                Ok(jwks_uri) => ("ok", self.probe_keys(&jwks_uri).await),
                Err(reason) => (reason, "not_checked"),
            };
            Ok(vec![
                ProviderCheck::new("discovery", discovery),
                ProviderCheck::new("key_set", key_set),
            ])
        })
    }

    fn authorization_endpoint<'a>(&'a self, issuer: &'a str) -> ClientFuture<'a, String> {
        Box::pin(async move { Ok(self.provider(issuer).await?.authorization_endpoint) })
    }

    fn redeem<'a>(&'a self, request: &'a TokenRequest<'a>) -> ClientFuture<'a, IdClaims> {
        Box::pin(async move {
            let provider = self.provider(request.issuer).await?;
            let token = self.exchange(request, &provider).await?;
            let expected = Expected {
                issuer: request.issuer,
                client_id: request.client_id,
                now: self.clock.now(),
            };
            match jose::verify_id_token(&token, &provider.keys, &expected) {
                Err(JoseError::NoKey) => match self.refetched(request.issuer, &provider).await? {
                    Some(keys) => jose::verify_id_token(&token, &keys, &expected).map_err(refused),
                    None => Err(refused(JoseError::NoKey)),
                },
                checked => checked.map_err(refused),
            }
        })
    }
}
