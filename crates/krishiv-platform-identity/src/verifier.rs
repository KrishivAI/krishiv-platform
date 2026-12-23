// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `platform` issuer's token verifier (ID0-1), the production [`VerifyToken`] of the compute-internal listener
//! (J6-E4): it checks what [`crate::signer::Signer`] signs.
//!
//! **The checks**: a compact JWS of three base64url parts; the header's `alg` is `ES256` and nothing else, its `kid`
//! is present and names a key of the set, `typ` (when present) is `JWT`, and it has no `crit`; the signature is the
//! two raw 32-byte numbers and verifies under that key; the claims are an object whose `iss` is [`PLATFORM_ISSUER`]
//! (no other issuer is configured here, rule 3), with a `sub` and integer `iat` and `exp`; `exp` is not past and
//! `iat` (and `nbf` when present) not ahead, each by more than [`SKEW`]. The audience and the kind-specific claims
//! are the caller's to read (`krishiv_platform_api::internal::InternalClaims::caller` for this listener): a verifier
//! answers whether the `platform` issuer signed a live token, not what it may do.
//!
//! **The key set** ([`PlatformKeys`]) holds the issuer's published keys (`signing_keys` rows in `next`, `current` and
//! `previous`). Its owner reloads it at least every [`RELOAD_EVERY`] ([`PlatformKeys::run`]), and a token naming a
//! `kid` the set lacks asks for a reload, at most once per [`RELOAD_AT_MOST`]; that token is refused, the holder's
//! next try sees the new set. The ask needs no valid signature (without the key nothing can be checked), so anyone
//! can make it: hence the bound. The owner's own ask after it publishes a key ([`PlatformKeys::reload_soon`]) is
//! trusted and loads at once. Empty (before the first load, or before `init` publishes a key), every token is
//! refused.
//!
//! **The statement assertion** (C-6) is checked here too, by [`PlatformKeys::verify_assertion_at`]: the same key set
//! and checks, its own `typ` and issuer, so neither kind of token passes as the other.
//!
//! *Readings mine (J6-E4):* names `krishiv-jose` for checking; that crate is not in this repository, so this is the
//! platform's check until it is, on the RustCrypto `p256` the signer uses (no new dependency). The skew is's 60
//! seconds.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use krishiv_platform_api::internal::VerifyToken;
use krishiv_platform_api::store_cause;
use krishiv_platform_store::Store;
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use serde_json::Value;
use tokio::sync::Notify;
use uuid::Uuid;

use crate::authority::AuthorityError;
use crate::signer::statement::{
    ASSERTION_LIFE, ASSERTION_TYPE, AssertedStatement, audience_member, scope_statement,
};
use crate::signer::{PLATFORM_ISSUER, key_jwk};

/// The clock skew a token's times are allowed.
pub const SKEW: Duration = Duration::from_secs(60);
/// The longest a loaded key set is used without a reload.
pub const RELOAD_EVERY: Duration = Duration::from_secs(5 * 60);
/// The shortest time between two reloads asked for by unknown `kid`s.
pub const RELOAD_AT_MOST: Duration = Duration::from_secs(60);

/// The `platform` issuer's verification keys, shared by the verifier and the task that loads them (see the module
/// doc). Cloning shares the set.
#[derive(Clone, Default)]
pub struct PlatformKeys {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    keys: RwLock<BTreeMap<String, VerifyingKey>>,
    /// The owner's ask ([`PlatformKeys::reload_soon`]): loads at once.
    owner: Notify,
    /// An unknown `kid`'s ask: at most once per [`RELOAD_AT_MOST`].
    unknown: Notify,
}

impl std::fmt::Debug for PlatformKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kids: Vec<String> = self.read().keys().cloned().collect();
        f.debug_struct("PlatformKeys").field("kids", &kids).finish()
    }
}

impl PlatformKeys {
    /// An empty set: every token is refused until [`Self::replace`] or [`Self::run`] fills it.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<String, VerifyingKey>> {
        self.inner
            .keys
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Replaces the set with `keys` (`kid`, SEC1 public key). A key that does not decode is left out and named in
    /// the answer; the others are kept.
    pub fn replace(&self, keys: impl IntoIterator<Item = (String, Vec<u8>)>) -> Vec<String> {
        let mut set = BTreeMap::new();
        let mut bad = Vec::new();
        for (kid, sec1) in keys {
            match VerifyingKey::from_sec1_bytes(&sec1) {
                Ok(key) => {
                    set.insert(kid, key);
                }
                Err(_) => bad.push(kid),
            }
        }
        *self
            .inner
            .keys
            .write()
            .unwrap_or_else(PoisonError::into_inner) = set;
        bad
    }

    /// The set as a JWK Set (RFC 7517 §5), every key it verifies with, rotated-out keys included: what the
    /// compute-internal listener serves for an engine that checks the statement assertion (C-6). Empty before the
    /// first load.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when a key cannot be encoded (a P-256 key always can).
    pub fn jwks(&self) -> Result<Value, AuthorityError> {
        let keys = self
            .read()
            .iter()
            .map(|(kid, key)| key_jwk(kid, key))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(serde_json::json!({ "keys": keys }))
    }

    /// The owner's ask: [`Self::run`] reloads at once, not bound by [`RELOAD_AT_MOST`] (that bound is for the asks of
    /// unknown `kid`s, which anyone can make). The compute loop calls it after it publishes the signer's key, so the
    /// first member token is not refused for an unknown `kid`.
    pub fn reload_soon(&self) {
        self.inner.owner.notify_one();
    }

    /// Loads the set from `store` now, then again every [`RELOAD_EVERY`], at once on [`Self::reload_soon`], and on an
    /// unknown `kid`'s ask no sooner than [`RELOAD_AT_MOST`] after the last load. Never returns: the caller drops it
    /// with its listener. A failed load keeps the set it had and is reported to `log`.
    pub async fn run(self, store: Store, log: impl Fn(&str) + Send) -> Infallible {
        self.run_every(store, RELOAD_EVERY, RELOAD_AT_MOST, log)
            .await
    }

    /// [`Self::run`] with its two times given (tests use short ones).
    pub async fn run_every(
        self,
        store: Store,
        every: Duration,
        at_most: Duration,
        log: impl Fn(&str) + Send,
    ) -> Infallible {
        self.run_with(
            move || {
                let store = store.clone();
                async move {
                    store
                        .verification_keys(PLATFORM_ISSUER)
                        .await
                        .map_err(|e| store_cause(&e).as_str().to_owned())
                }
            },
            every,
            at_most,
            log,
        )
        .await
    }

    /// [`Self::run_every`] over any `load` of the `platform` issuer's published keys (`kid`, SEC1 public key).
    pub async fn run_with<F, Fut>(
        self,
        mut load: F,
        every: Duration,
        at_most: Duration,
        log: impl Fn(&str) + Send,
    ) -> Infallible
    where
        F: FnMut() -> Fut + Send,
        Fut: Future<Output = Result<Vec<(String, Vec<u8>)>, String>> + Send,
    {
        loop {
            let started = Instant::now();
            match load().await {
                Ok(rows) => {
                    for kid in self.replace(rows) {
                        log(&format!("platform key {kid} does not decode; left out"));
                    }
                }
                Err(e) => log(&format!("the platform keys were not reloaded: {e}")),
            }
            tokio::select! {
                () = tokio::time::sleep(every) => {}
                () = self.inner.owner.notified() => {}
                () = self.inner.unknown.notified() => {
                    tokio::select! {
                        () = tokio::time::sleep(at_most.saturating_sub(started.elapsed())) => {}
                        () = self.inner.owner.notified() => {}
                    }
                }
            }
        }
    }

    /// The claims of `token` when the `platform` issuer signed it and it is live at `now` (see the module doc).
    ///
    /// # Errors
    /// Why it is refused; never the answer. `BearerTokens` logs a fixed cause in its place, not this text.
    pub fn verify_at(&self, token: &str, now: SystemTime) -> Result<Value, String> {
        self.checked(token, Type::Internal, PLATFORM_ISSUER, now)
            .map(Value::Object)
    }

    /// What the statement assertion `token` says, when the `platform` key signed it as one for the listener whose
    /// root URL is `issuer` and it is live at `now` ([`crate::signer::statement`]'s module doc). Every check of
    /// [`Self::verify_at`] but the type and the issuer is made; the type is `at+jwt`, never absent, and then: no
    /// `kind`; the audience one member's; `sub` a principal id; `act.sub` a name; `scope` and `jti` the one statement;
    /// no longer a life than [`ASSERTION_LIFE`].
    ///
    /// # Errors
    /// Why it is refused; the token route answers `invalid_grant` in its place, not this text.
    pub fn verify_assertion_at(
        &self,
        token: &str,
        issuer: &str,
        now: SystemTime,
    ) -> Result<AssertedStatement, String> {
        let body = self.checked(token, Type::Assertion, issuer, now)?;
        if body.contains_key("kind") {
            return Err("an assertion has no `kind`".to_owned());
        }
        let member_id = body
            .get("aud")
            .and_then(Value::as_str)
            .and_then(audience_member)
            .ok_or("the audience names no member")?;
        let principal_id = body
            .get("sub")
            .and_then(Value::as_str)
            .and_then(|sub| Uuid::try_parse(sub).ok())
            .ok_or("the `sub` is not a principal id")?;
        if body
            .get("act")
            .and_then(|act| act.get("sub"))
            .and_then(Value::as_str)
            .is_none()
        {
            return Err("the assertion names no `act.sub`".to_owned());
        }
        let statement_id = body
            .get("scope")
            .and_then(Value::as_str)
            .and_then(scope_statement)
            .ok_or("the scope names no statement")?;
        if body.get("jti").and_then(Value::as_str) != Some(statement_id.to_string().as_str()) {
            return Err("the `jti` is not the scope's statement".to_owned());
        }
        let secs = |name: &str| body.get(name).and_then(Value::as_u64).unwrap_or(0);
        if secs("exp").saturating_sub(secs("iat")) > ASSERTION_LIFE.as_secs() {
            return Err("the assertion lives longer than a statement may".to_owned());
        }
        Ok(AssertedStatement {
            member_id,
            principal_id,
            statement_id,
        })
    }

    /// The checks every token of the `platform` key gets: the module doc's, with `typ` and the issuer given.
    fn checked(
        &self,
        token: &str,
        typ: Type,
        issuer: &str,
        now: SystemTime,
    ) -> Result<serde_json::Map<String, Value>, String> {
        let mut parts = token.split('.');
        let (Some(header), Some(claims), Some(signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err("not a compact JWS".to_owned());
        };
        let head = object(header, "header")?;
        if head.get("alg").and_then(Value::as_str) != Some("ES256") {
            return Err("the algorithm is not ES256".to_owned());
        }
        if head.contains_key("crit") {
            return Err("the header has `crit`".to_owned());
        }
        let head_typ = head.get("typ").map(Value::as_str);
        match typ {
            Type::Internal if head_typ.is_some_and(|t| t != Some("JWT")) => {
                return Err("the type is not JWT".to_owned());
            }
            Type::Assertion if head_typ != Some(Some(ASSERTION_TYPE)) => {
                return Err(format!("the type is not {ASSERTION_TYPE}"));
            }
            Type::Internal | Type::Assertion => {}
        }
        let kid = head
            .get("kid")
            .and_then(Value::as_str)
            .ok_or("the header has no `kid`")?;
        let signature = URL_SAFE_NO_PAD
            .decode(signature)
            .ok()
            .and_then(|bytes| Signature::from_slice(&bytes).ok())
            .ok_or("the signature is not two 32-byte numbers")?;
        {
            let keys = self.read();
            let Some(key) = keys.get(kid) else {
                drop(keys);
                self.inner.unknown.notify_one();
                return Err(format!("no `platform` key `{kid}`"));
            };
            let input = &token[..header.len() + 1 + claims.len()];
            key.verify(input.as_bytes(), &signature)
                .map_err(|_| "the signature does not verify".to_owned())?;
        }
        let body = object(claims, "claims")?;
        if body.get("iss").and_then(Value::as_str) != Some(issuer) {
            return Err(format!("the issuer is not `{issuer}`"));
        }
        if body.get("sub").and_then(Value::as_str).is_none() {
            return Err("the token has no `sub`".to_owned());
        }
        let time = |name: &str| {
            body.get(name)
                .map(|v| v.as_u64().ok_or(format!("`{name}` is not an integer")))
        };
        let now = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let skew = SKEW.as_secs();
        let exp = time("exp").ok_or("the token has no `exp`")??;
        let iat = time("iat").ok_or("the token has no `iat`")??;
        if exp.saturating_add(skew) < now {
            return Err("the token has expired".to_owned());
        }
        if iat > now.saturating_add(skew) {
            return Err("the token is issued in the future".to_owned());
        }
        if let Some(nbf) = time("nbf").transpose()?
            && nbf > now.saturating_add(skew)
        {
            return Err("the token is not valid yet".to_owned());
        }
        Ok(body)
    }
}

/// The header `typ` a token must have.
#[derive(Clone, Copy)]
enum Type {
    /// An internal token's: `JWT`, or none.
    Internal,
    /// A statement assertion's: [`ASSERTION_TYPE`], never none.
    Assertion,
}

impl VerifyToken for PlatformKeys {
    fn verify(&self, token: &str) -> Result<Value, String> {
        self.verify_at(token, SystemTime::now())
    }
}

fn object(part: &str, what: &str) -> Result<serde_json::Map<String, Value>, String> {
    let bytes = URL_SAFE_NO_PAD
        .decode(part)
        .map_err(|_| format!("the {what} is not base64url"))?;
    match serde_json::from_slice(&bytes) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(format!("the {what} is not a JSON object")),
    }
}
