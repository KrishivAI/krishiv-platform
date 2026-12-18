// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The OIDC client against a fake provider (no network): discovery checked and kept, the token exchange's form and
//! client authentication, the ID token checked under the key set, a rotated key fetched again at most once a
//! minute, and errors that hold no code, verifier or secret.

use std::collections::HashMap;
use std::error::Error;
use std::sync::{Arc, Mutex};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use axum::body::Bytes;
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, Method, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_identity::oidc_client::{
    DISCOVERY_TTL_SECONDS, Fetch, FetchFuture, OutboundOidcClient, REFETCH_SECONDS,
};
use krishiv_platform_identity::oidc_sign_in::{OidcClient, OidcClientError, TokenRequest};
use krishiv_platform_identity::secret_ref::{EnvOrFile, SecretError, SecretFuture, SecretSource};
use krishiv_platform_outbound::{Cidr, Egress, OutboundError, Request, Response};
use krishiv_platform_testkit::ManualClock;
use krishiv_platform_types::{OrgId, PlatformId as _, Secret};
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn Error>>;

const ISSUER: &str = "https://idp.test/realms/acme";
const DISCOVERY: &str = "https://idp.test/realms/acme/.well-known/openid-configuration";
const JWKS: &str = "https://idp.test/realms/acme/certs";
const TOKEN: &str = "https://idp.test/realms/acme/token";
const CODE: &str = "the-code-0123";
const VERIFIER: &str = "the-verifier-abcdefghijklmnopqrstuvwxyz0123456789";
const SECRET: &str = "s3cret:with&odd=chars";

#[derive(Debug, Clone)]
struct Sent {
    method: Method,
    url: String,
    headers: HeaderMap,
    body: Bytes,
}

/// Answers by URL; keeps what was sent.
#[derive(Debug, Default)]
struct Provider {
    answers: Mutex<HashMap<String, (StatusCode, String)>>,
    sent: Mutex<Vec<Sent>>,
}

impl Provider {
    fn answer(&self, url: &str, status: StatusCode, body: impl Into<String>) {
        if let Ok(mut answers) = self.answers.lock() {
            answers.insert(url.to_owned(), (status, body.into()));
        }
    }

    fn sent(&self) -> Vec<Sent> {
        self.sent.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn count(&self, url: &str) -> usize {
        self.sent().iter().filter(|s| s.url == url).count()
    }
}

impl Fetch for Provider {
    fn fetch(&self, request: Request) -> FetchFuture<'_> {
        let answer = self
            .answers
            .lock()
            .ok()
            .and_then(|a| a.get(&request.url).cloned());
        if let Ok(mut sent) = self.sent.lock() {
            sent.push(Sent {
                method: request.method.clone(),
                url: request.url.clone(),
                headers: request.headers.clone(),
                body: request.body.clone(),
            });
        }
        Box::pin(async move {
            let (status, body) =
                answer.ok_or_else(|| OutboundError::Connect("no such address".to_owned()))?;
            Ok(Response {
                status,
                headers: HeaderMap::new(),
                body: Bytes::from(body),
                url: url::Url::parse(&request.url)
                    .map_err(|e| OutboundError::BadUrl(e.to_string()))?,
            })
        })
    }
}

#[derive(Debug)]
struct Secrets;

impl SecretSource for Secrets {
    fn read<'a>(&'a self, _org: OrgId, reference: &'a str) -> SecretFuture<'a> {
        Box::pin(async move {
            if reference == "env:OIDC_SECRET" {
                Ok(Secret::new(SECRET))
            } else {
                Err(SecretError::Unreadable {
                    reference: reference.to_owned(),
                    reason: "not set",
                })
            }
        })
    }
}

struct Key {
    kid: &'static str,
    pair: EcdsaKeyPair,
}

impl Key {
    fn new(kid: &'static str) -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            kid,
            pair: EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING)?,
        })
    }

    fn jwk(&self) -> Value {
        let point = self.pair.public_key().as_ref();
        json!({"kty": "EC", "crv": "P-256", "kid": self.kid, "alg": "ES256",
               "x": URL_SAFE_NO_PAD.encode(&point[1..33]), "y": URL_SAFE_NO_PAD.encode(&point[33..65])})
    }

    fn id_token(&self, now: Timestamp) -> Result<String, Box<dyn Error>> {
        let header = json!({"alg": "ES256", "kid": self.kid});
        let claims = json!({"iss": ISSUER, "aud": "krishiv", "sub": "u-1", "nonce": "n-1",
                            "email": "asha@acme.example", "email_verified": true,
                            "iat": now.as_second(), "exp": now.as_second() + 300});
        let input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let sig = self.pair.sign(&SystemRandom::new(), input.as_bytes())?;
        Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref())))
    }
}

struct World {
    provider: Arc<Provider>,
    clock: Arc<ManualClock>,
    client: OutboundOidcClient,
}

impl World {
    fn new(keys: &[&Key]) -> Self {
        let provider = Arc::new(Provider::default());
        provider.answer(
            DISCOVERY,
            StatusCode::OK,
            json!({"issuer": ISSUER, "authorization_endpoint": "https://idp.test/realms/acme/auth",
                   "token_endpoint": TOKEN, "jwks_uri": JWKS})
            .to_string(),
        );
        let world_keys = json!({"keys": keys.iter().map(|k| k.jwk()).collect::<Vec<_>>()});
        provider.answer(JWKS, StatusCode::OK, world_keys.to_string());
        let clock = Arc::new(ManualClock::at(Timestamp::now()));
        let client = OutboundOidcClient::new(provider.clone(), Arc::new(Secrets), clock.clone());
        Self {
            provider,
            clock,
            client,
        }
    }

    fn token_answer(&self, key: &Key) -> Result<(), Box<dyn Error>> {
        let token = key.id_token(self.clock_now())?;
        self.provider.answer(
            TOKEN,
            StatusCode::OK,
            json!({"access_token": "at", "token_type": "Bearer", "id_token": token}).to_string(),
        );
        Ok(())
    }

    fn clock_now(&self) -> Timestamp {
        krishiv_platform_types::clock::Clock::now(self.clock.as_ref())
    }

    fn keys(&self, keys: &[&Key]) {
        let set = json!({"keys": keys.iter().map(|k| k.jwk()).collect::<Vec<_>>()});
        self.provider.answer(JWKS, StatusCode::OK, set.to_string());
    }

    async fn redeem(
        &self,
        secret_ref: &str,
    ) -> Result<krishiv_platform_identity::oidc_sign_in::IdClaims, OidcClientError> {
        self.client
            .redeem(&TokenRequest {
                org_id: OrgId::from_uuid(uuid::Uuid::nil()),
                issuer: ISSUER,
                client_id: "krishiv",
                client_secret_ref: secret_ref,
                code: CODE,
                redirect_uri: "https://krishiv.example.com/api/v1/auth/oidc/p/callback",
                code_verifier: VERIFIER,
            })
            .await
    }
}

fn holds_nothing_secret(text: &str) {
    for value in [CODE, VERIFIER, SECRET, "s3cret"] {
        assert!(!text.contains(value), "{text}");
    }
}

#[tokio::test]
async fn discovery_is_checked_and_kept() -> TestResult {
    let key = Key::new("k1")?;
    let world = World::new(&[&key]);
    let endpoint = world.client.authorization_endpoint(ISSUER).await?;
    assert_eq!(endpoint, "https://idp.test/realms/acme/auth");
    world.client.authorization_endpoint(ISSUER).await?;
    assert_eq!(world.provider.count(DISCOVERY), 1);
    assert_eq!(world.provider.count(JWKS), 1);

    world
        .clock
        .advance(SignedDuration::from_secs(DISCOVERY_TTL_SECONDS));
    world.client.authorization_endpoint(ISSUER).await?;
    assert_eq!(world.provider.count(DISCOVERY), 2);

    // A trailing slash of the issuer is dropped from the address but kept in the comparison.
    let slash = format!("{ISSUER}/");
    let other = world.client.authorization_endpoint(&slash).await;
    assert!(
        matches!(other, Err(OidcClientError::Refused(_))),
        "{other:?}"
    );
    assert_eq!(world.provider.count(DISCOVERY), 3);
    Ok(())
}

#[tokio::test]
async fn a_provider_that_answers_badly_is_named_so() -> TestResult {
    let world = World::new(&[]);
    world.provider.answer(
        DISCOVERY,
        StatusCode::SERVICE_UNAVAILABLE,
        "é".repeat(2_000),
    );
    let down = world.client.authorization_endpoint(ISSUER).await;
    match down {
        Err(OidcClientError::Unreachable(text)) => assert!(text.len() < 700, "{}", text.len()),
        other => return Err(format!("{other:?}").into()),
    }
    world.provider.answer(
        DISCOVERY,
        StatusCode::OK,
        json!({"issuer": ISSUER}).to_string(),
    );
    let partial = world.client.authorization_endpoint(ISSUER).await;
    assert!(
        matches!(partial, Err(OidcClientError::Refused(_))),
        "{partial:?}"
    );
    let unknown = world
        .client
        .authorization_endpoint("https://nowhere.test")
        .await;
    assert!(
        matches!(unknown, Err(OidcClientError::Unreachable(_))),
        "{unknown:?}"
    );
    Ok(())
}

#[tokio::test]
async fn the_exchange_sends_the_form_and_checks_the_token() -> TestResult {
    let key = Key::new("k1")?;
    let world = World::new(&[&key]);
    world.token_answer(&key)?;
    let claims = world.redeem("env:OIDC_SECRET").await?;
    assert_eq!(claims.subject, "u-1");
    assert_eq!(claims.nonce.as_deref(), Some("n-1"));

    let sent = world.provider.sent();
    let post = sent
        .iter()
        .find(|s| s.url == TOKEN)
        .ok_or("a token request")?;
    assert_eq!(post.method, Method::POST);
    let form: HashMap<String, String> = url::form_urlencoded::parse(&post.body)
        .into_owned()
        .collect();
    assert_eq!(
        form.get("grant_type").map(String::as_str),
        Some("authorization_code")
    );
    assert_eq!(form.get("code").map(String::as_str), Some(CODE));
    assert_eq!(
        form.get("code_verifier").map(String::as_str),
        Some(VERIFIER)
    );
    assert!(form.contains_key("redirect_uri") && !form.contains_key("client_secret"));
    let basic = post
        .headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        .ok_or("basic authentication")?;
    let decoded = String::from_utf8(STANDARD.decode(basic).map_err(|e| e.to_string())?)?;
    assert_eq!(decoded, "krishiv:s3cret%3Awith%26odd%3Dchars");
    assert!(
        post.headers
            .get(AUTHORIZATION)
            .is_some_and(|v| v.is_sensitive())
    );
    Ok(())
}

#[tokio::test]
async fn a_token_endpoint_error_or_a_bad_token_holds_no_secret() -> TestResult {
    let key = Key::new("k1")?;
    let world = World::new(&[&key]);

    let no_secret = world.redeem("env:UNSET").await;
    assert!(
        matches!(no_secret, Err(OidcClientError::Refused(_))),
        "{no_secret:?}"
    );
    assert_eq!(
        world.provider.count(TOKEN),
        0,
        "no exchange without the secret"
    );

    world.provider.answer(
        TOKEN,
        StatusCode::BAD_REQUEST,
        json!({"error": "invalid_grant"}).to_string(),
    );
    let refused = world.redeem("env:OIDC_SECRET").await;
    match &refused {
        Err(OidcClientError::Refused(text)) => {
            assert!(text.contains("invalid_grant"), "{text}");
            holds_nothing_secret(text);
        }
        other => return Err(format!("{other:?}").into()),
    }
    world.provider.answer(
        TOKEN,
        StatusCode::UNAUTHORIZED,
        json!({"error": "invalid_client"}).to_string(),
    );
    let wrong_secret = world.redeem("env:OIDC_SECRET").await;
    match &wrong_secret {
        Err(OidcClientError::Refused(text)) => holds_nothing_secret(text),
        other => return Err(format!("{other:?}").into()),
    }
    // Only a 5xx, a busy provider's 408 or 429 (or no answer) is an outage.
    for busy in [
        StatusCode::BAD_GATEWAY,
        StatusCode::REQUEST_TIMEOUT,
        StatusCode::TOO_MANY_REQUESTS,
    ] {
        world.provider.answer(TOKEN, busy, "busy".to_owned());
        let down = world.redeem("env:OIDC_SECRET").await;
        match &down {
            Err(OidcClientError::Unreachable(text)) => holds_nothing_secret(text),
            other => return Err(format!("{busy}: {other:?}").into()),
        }
    }

    let stranger = Key::new("k1")?;
    world.token_answer(&stranger)?;
    match world.redeem("env:OIDC_SECRET").await {
        Err(OidcClientError::Refused(text)) => holds_nothing_secret(&text),
        other => return Err(format!("{other:?}").into()),
    }
    world.provider.answer(
        TOKEN,
        StatusCode::OK,
        json!({"access_token": "at"}).to_string(),
    );
    let no_id_token = world.redeem("env:OIDC_SECRET").await;
    assert!(
        matches!(no_id_token, Err(OidcClientError::Refused(_))),
        "{no_id_token:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_rotated_key_is_fetched_again_at_most_once_a_minute() -> TestResult {
    let (old, new, newer) = (Key::new("k1")?, Key::new("k2")?, Key::new("k3")?);
    let world = World::new(&[&old]);
    world.client.authorization_endpoint(ISSUER).await?;
    world
        .clock
        .advance(SignedDuration::from_secs(REFETCH_SECONDS));

    // The provider rotated to k2: one fetch, then the token passes.
    world.keys(&[&old, &new]);
    world.token_answer(&new)?;
    assert_eq!(world.redeem("env:OIDC_SECRET").await?.subject, "u-1");
    assert_eq!(world.provider.count(JWKS), 2);

    // k3 within the minute: no fetch, refused; after it, fetched.
    world.keys(&[&old, &new, &newer]);
    world.token_answer(&newer)?;
    let early = world.redeem("env:OIDC_SECRET").await;
    assert!(
        matches!(early, Err(OidcClientError::Refused(_))),
        "{early:?}"
    );
    assert_eq!(world.provider.count(JWKS), 2);
    world
        .clock
        .advance(SignedDuration::from_secs(REFETCH_SECONDS));
    world.token_answer(&newer)?;
    assert_eq!(world.redeem("env:OIDC_SECRET").await?.subject, "u-1");
    assert_eq!(world.provider.count(JWKS), 3);

    // A known key needs no fetch.
    world.token_answer(&old)?;
    world.redeem("env:OIDC_SECRET").await?;
    assert_eq!(world.provider.count(JWKS), 3);
    Ok(())
}

#[tokio::test]
async fn a_probe_names_each_check_and_keeps_nothing() -> TestResult {
    let key = Key::new("k1")?;
    let world = World::new(&[&key]);
    let words = |checks: Vec<krishiv_platform_identity::oidc_sign_in::ProviderCheck>| {
        checks
            .into_iter()
            .map(|c| format!("{}={}", c.check, c.outcome))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        words(world.client.probe(ISSUER).await?),
        ["discovery=ok", "key_set=ok"]
    );
    assert_eq!(
        words(world.client.probe(ISSUER).await?),
        ["discovery=ok", "key_set=ok"]
    );
    assert_eq!(world.provider.count(DISCOVERY), 2, "a probe fetches afresh");

    world.provider.answer(
        JWKS,
        StatusCode::OK,
        json!({"keys": [{"kty": "oct", "k": "AA"}]}).to_string(),
    );
    assert_eq!(
        words(world.client.probe(ISSUER).await?),
        ["discovery=ok", "key_set=no_usable_key"]
    );
    world.provider.answer(JWKS, StatusCode::NOT_FOUND, "");
    assert_eq!(
        words(world.client.probe(ISSUER).await?),
        ["discovery=ok", "key_set=error_status"]
    );
    world.provider.answer(
        DISCOVERY,
        StatusCode::OK,
        json!({"issuer": "https://elsewhere.test"}).to_string(),
    );
    assert_eq!(
        words(world.client.probe(ISSUER).await?),
        ["discovery=issuer_mismatch", "key_set=not_checked"]
    );
    assert_eq!(
        words(world.client.probe("https://nowhere.test").await?),
        ["discovery=unreachable", "key_set=not_checked"]
    );
    // The probes left the sign-in's cache empty: the first sign-in call fetches.
    let before = world.provider.count(DISCOVERY);
    let _ = world.client.authorization_endpoint(ISSUER).await;
    assert_eq!(world.provider.count(DISCOVERY), before + 1);
    Ok(())
}

/// The install's client sends through the outbound client: `https` only, and the address policy holds (no request
/// leaves this machine: each refusal comes before any connection).
#[tokio::test]
async fn the_install_client_is_https_only_under_the_egress_policy() -> TestResult {
    let egress = Egress {
        cell_ranges: vec!["10.20.0.0/16".parse::<Cidr>()?],
        allow_private_hosts: vec!["10.20.0.5".to_owned()],
    };
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let client = OutboundOidcClient::for_install(egress, EnvOrFile::env_only(), clock)?;
    for issuer in [
        "http://idp.example",
        "https://127.0.0.1",
        "https://169.254.169.254",
        "https://10.20.0.5",
    ] {
        let answer = client.authorization_endpoint(issuer).await;
        assert!(
            matches!(answer, Err(OidcClientError::Refused(_))),
            "{issuer}: {answer:?}"
        );
    }
    Ok(())
}
