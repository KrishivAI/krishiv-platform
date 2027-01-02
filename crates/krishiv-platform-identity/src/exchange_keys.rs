// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The key sets of the issuers a token exchange trusts (token exchange note section 4): [`ExchangeKeys`], and
//! [`OutboundExchangeKeys`] that fetches them through `krishiv-platform-outbound`, so every address an issuer's
//! documents name passes the egress policy, over `https` only.
//!
//! **Discovery** is `GET {issuer}/.well-known/openid-configuration` (one trailing `/` of the issuer dropped), whose
//! `issuer` must equal the rule's byte for byte, naming `jwks_uri`. Only those two members are read: a cluster's
//! discovery has no `authorization_endpoint`. The discovery and its key set are kept [`DISCOVERY_TTL_SECONDS`],
//! keyed by the exact issuer text.
//!
//! **A key the set lacks** (an issuer that rotated) fetches the set again, at most once per [`REFETCH_SECONDS`] per
//! issuer, claimed before the fetch.
//!
//! **One request at a time per issuer.** Concurrent tokens wait for the first one's fetch and use what it found. An
//! issuer that did not answer is not asked again for [`FAILURE_SECONDS`]: until then its keys are unavailable at
//! once, so a down issuer costs one request's time-out, not one per token.
//!
//! A Kubernetes rule's pasted keys never pass here: they verify their own rule only ([`crate::jose::parse_pasted_jwks`]).

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use axum::http::HeaderValue;
use axum::http::header::ACCEPT;
use jiff::Timestamp;
use krishiv_platform_outbound::{Client, Egress, Http, Limits, OutboundError, Request, Rules};
use krishiv_platform_types::clock::Clock;
use serde_json::Value;

use crate::jose::{self, Jwk};
use crate::oidc_client::Fetch;

/// How long a discovery document and its key set are kept.
pub const DISCOVERY_TTL_SECONDS: i64 = 3_600;

/// The least time between two fetches of an issuer's key set for an unknown key.
pub const REFETCH_SECONDS: i64 = 60;

/// How long an issuer that did not answer is not asked again.
pub const FAILURE_SECONDS: i64 = 15;

/// The most issuers kept; past it the cache starts again empty.
pub const MAX_ISSUERS: usize = 1_024;

/// Why an issuer's keys are not at hand: the issuer did not answer, answered an error, named another issuer, or its
/// address is refused by the egress policy. The text is for the log, never for the caller of the exchange.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the issuer's keys are unavailable: {0}")]
pub struct KeysUnavailable(pub String);

/// What a key lookup answers.
pub type KeysFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, KeysUnavailable>> + Send + 'a>>;

/// The key sets of exchange issuers: [`OutboundExchangeKeys`], or a fake in tests.
pub trait ExchangeKeys: Send + Sync + fmt::Debug {
    /// The issuer's key set, kept or fetched.
    fn keys<'a>(&'a self, issuer: &'a str) -> KeysFuture<'a, Arc<[Jwk]>>;

    /// A newer key set than `lacking`, which [`ExchangeKeys::keys`] answered and which lacks a token's key: the one
    /// a concurrent caller fetched, or fetched now; `None` when the set was fetched less than [`REFETCH_SECONDS`]
    /// ago, so `lacking` is all there is.
    fn refetch<'a>(
        &'a self,
        issuer: &'a str,
        lacking: &'a Arc<[Jwk]>,
    ) -> KeysFuture<'a, Option<Arc<[Jwk]>>>;
}

/// An issuer's discovery, as kept.
#[derive(Debug, Clone)]
struct Issuer {
    jwks_uri: String,
    keys: Arc<[Jwk]>,
    fetched: Timestamp,
    keys_fetched: Timestamp,
}

/// The [`ExchangeKeys`] over `krishiv-platform-outbound`.
pub struct OutboundExchangeKeys {
    fetch: Arc<dyn Fetch>,
    clock: Arc<dyn Clock>,
    cache: Mutex<HashMap<String, Issuer>>,
    /// The issuers that did not answer, and when.
    failed: Mutex<HashMap<String, (Timestamp, KeysUnavailable)>>,
    /// One per issuer being fetched, held during the fetch.
    gates: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl fmt::Debug for OutboundExchangeKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutboundExchangeKeys")
            .field("fetch", &self.fetch)
            .finish_non_exhaustive()
    }
}

fn unavailable(what: impl fmt::Display) -> KeysUnavailable {
    KeysUnavailable(what.to_string())
}

fn get(url: &str) -> Request {
    let mut request = Request::get(url);
    request
        .headers
        .insert(ACCEPT, HeaderValue::from_static("application/json"));
    request
}

impl OutboundExchangeKeys {
    /// Keys fetched through `fetch`.
    #[must_use]
    pub fn new(fetch: Arc<dyn Fetch>, clock: Arc<dyn Clock>) -> Self {
        Self {
            fetch,
            clock,
            cache: Mutex::new(HashMap::new()),
            failed: Mutex::new(HashMap::new()),
            gates: Mutex::new(HashMap::new()),
        }
    }

    /// The keys `platformd serve` gives the token route: `https` only, `egress` as the address policy,
    /// [`Limits::default`], the system resolver and the webpki roots.
    ///
    /// # Errors
    /// As [`Client::with_tls12`] (the TLS configuration).
    pub fn for_install(egress: Egress, clock: Arc<dyn Clock>) -> Result<Self, OutboundError> {
        let rules = Rules {
            egress,
            http: Http::Never,
        };
        // A customer's identity provider may have nothing newer than TLS 1.2.
        let client = Client::with_tls12(rules, Limits::default())?;
        Ok(Self::new(Arc::new(client), clock))
    }

    fn kept(&self, issuer: &str) -> Option<Issuer> {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.clock.now().as_second();
        cache
            .get(issuer)
            .filter(|i| now - i.fetched.as_second() < DISCOVERY_TTL_SECONDS)
            .cloned()
    }

    fn keep(&self, issuer: &str, kept: Issuer) {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= MAX_ISSUERS && !cache.contains_key(issuer) {
            cache.clear();
        }
        cache.insert(issuer.to_owned(), kept);
    }

    /// The issuer's gate. A gate nobody holds or waits at is dropped here, so the map is as large as the fetches
    /// under way.
    fn gate(&self, issuer: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut gates = self.gates.lock().unwrap_or_else(PoisonError::into_inner);
        gates.retain(|_, gate| Arc::strong_count(gate) > 1);
        gates.entry(issuer.to_owned()).or_default().clone()
    }

    /// Refuses an issuer that did not answer less than [`FAILURE_SECONDS`] ago.
    fn not_failed(&self, issuer: &str) -> Result<(), KeysUnavailable> {
        let failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.clock.now().as_second();
        match failed.get(issuer) {
            Some((at, error)) if now - at.as_second() < FAILURE_SECONDS => Err(error.clone()),
            _ => Ok(()),
        }
    }

    /// Notes whether the issuer answered, and passes its answer on.
    fn noted<T>(
        &self,
        issuer: &str,
        fetched: Result<T, KeysUnavailable>,
    ) -> Result<T, KeysUnavailable> {
        let mut failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
        match &fetched {
            Ok(_) => {
                failed.remove(issuer);
            }
            Err(error) => {
                if failed.len() >= MAX_ISSUERS && !failed.contains_key(issuer) {
                    failed.clear();
                }
                failed.insert(issuer.to_owned(), (self.clock.now(), error.clone()));
            }
        }
        fetched
    }

    async fn json(&self, url: &str, what: &str) -> Result<Vec<u8>, KeysUnavailable> {
        let answer = self.fetch.fetch(get(url)).await.map_err(unavailable)?;
        if !answer.status.is_success() {
            return Err(unavailable(format_args!(
                "the {what} answered {}",
                answer.status
            )));
        }
        Ok(answer.body.to_vec())
    }

    /// Fetches the issuer's discovery and key set, and keeps them.
    async fn discover(&self, issuer: &str) -> Result<Issuer, KeysUnavailable> {
        let address = format!(
            "{}/.well-known/openid-configuration",
            issuer.strip_suffix('/').unwrap_or(issuer)
        );
        let body = self.json(&address, "discovery document").await?;
        let Ok(Value::Object(doc)) = serde_json::from_slice::<Value>(&body) else {
            return Err(unavailable("the discovery document is not a JSON object"));
        };
        if doc.get("issuer").and_then(Value::as_str) != Some(issuer) {
            return Err(unavailable("the discovery document names another issuer"));
        }
        let jwks_uri = doc
            .get("jwks_uri")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| unavailable("the discovery document has no jwks_uri"))?;
        let now = self.clock.now();
        let kept = Issuer {
            keys: self.key_set(&jwks_uri).await?,
            jwks_uri,
            fetched: now,
            keys_fetched: now,
        };
        self.keep(issuer, kept.clone());
        Ok(kept)
    }

    async fn key_set(&self, jwks_uri: &str) -> Result<Arc<[Jwk]>, KeysUnavailable> {
        let body = self.json(jwks_uri, "key set").await?;
        Ok(jose::parse_jwks(&body).map_err(unavailable)?.into())
    }
}

impl ExchangeKeys for OutboundExchangeKeys {
    fn keys<'a>(&'a self, issuer: &'a str) -> KeysFuture<'a, Arc<[Jwk]>> {
        Box::pin(async move {
            if let Some(kept) = self.kept(issuer) {
                return Ok(kept.keys);
            }
            let gate = self.gate(issuer);
            let _held = gate.lock().await;
            // The caller before this one at the gate may have fetched them, or found the issuer down.
            if let Some(kept) = self.kept(issuer) {
                return Ok(kept.keys);
            }
            self.not_failed(issuer)?;
            let fetched = self.discover(issuer).await;
            Ok(self.noted(issuer, fetched)?.keys)
        })
    }

    fn refetch<'a>(
        &'a self,
        issuer: &'a str,
        lacking: &'a Arc<[Jwk]>,
    ) -> KeysFuture<'a, Option<Arc<[Jwk]>>> {
        Box::pin(async move {
            let gate = self.gate(issuer);
            let _held = gate.lock().await;
            let Some(mut known) = self.kept(issuer) else {
                // The kept set ended meanwhile: the whole discovery again.
                self.not_failed(issuer)?;
                let fetched = self.discover(issuer).await;
                return Ok(Some(self.noted(issuer, fetched)?.keys));
            };
            if !Arc::ptr_eq(&known.keys, lacking) {
                return Ok(Some(known.keys));
            }
            self.not_failed(issuer)?;
            let now = self.clock.now();
            if now.as_second() - known.keys_fetched.as_second() < REFETCH_SECONDS {
                return Ok(None);
            }
            // Claimed before the fetch: one that fails, or is dropped, counts too.
            known.keys_fetched = now;
            self.keep(issuer, known.clone());
            let fetched = self.key_set(&known.jwks_uri).await;
            known.keys = self.noted(issuer, fetched)?;
            self.keep(issuer, known.clone());
            Ok(Some(known.keys))
        })
    }
}

/// The [`ExchangeKeys`] of an `AuthApi` given none: every issuer's keys are unavailable, so only a Kubernetes
/// rule's pasted keys can verify a token.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoExchangeKeys;

impl ExchangeKeys for NoExchangeKeys {
    fn keys<'a>(&'a self, _issuer: &'a str) -> KeysFuture<'a, Arc<[Jwk]>> {
        Box::pin(async { Err(KeysUnavailable("no issuer keys are configured".to_owned())) })
    }

    fn refetch<'a>(
        &'a self,
        _issuer: &'a str,
        _lacking: &'a Arc<[Jwk]>,
    ) -> KeysFuture<'a, Option<Arc<[Jwk]>>> {
        Box::pin(async { Ok(None) })
    }
}
