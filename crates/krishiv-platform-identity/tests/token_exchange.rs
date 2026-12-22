// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The token exchange over HTTP (RFC 8693; ID2-1, the token exchange design sections 5 to 9): `/auth/token` with
//! the token-exchange grant against a fake issuer (no network) and a migrated database. A matching subject token
//! gets an opaque `kxat_` token of the service principal, recorded as `token.exchange`; every refusal is the one
//! `invalid_request` answer, a wider scope `invalid_scope`, an issuer without keys `503`; a Kubernetes rule's pasted
//! keys are used without a fetch; an unknown key is fetched again once a minute at most. Needs
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::collections::HashMap;
use std::error::Error;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::connect_info::ConnectInfo;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, RouteTable};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::exchange_keys::{
    ExchangeKeys as _, FAILURE_SECONDS, OutboundExchangeKeys, REFETCH_SECONDS,
};
use krishiv_platform_identity::oidc_client::{Fetch, FetchFuture};
use krishiv_platform_identity::org::Named;
use krishiv_platform_identity::own::{self, OwnPrincipal};
use krishiv_platform_identity::routes::{self, AuthApi};
use krishiv_platform_identity::service_principal;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::throttle::{ExchangeLimits, Limit};
use krishiv_platform_identity::token_exchange::{
    ACCESS_TOKEN_TYPE, INVALID_SCOPE, INVALID_SUBJECT_TOKEN, JWT_TYPE,
};
use krishiv_platform_outbound::{OutboundError, Response};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{OrgId, PlatformId as _, ServicePrincipalId, TrustRuleId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const CONSOLE: &str = "https://krishiv.example.com";
const GITHUB: &str = "https://token.actions.githubusercontent.com";
const DISCOVERY: &str =
    "https://token.actions.githubusercontent.com/.well-known/openid-configuration";
const JWKS: &str = "https://token.actions.githubusercontent.com/.well-known/jwks";
const CLUSTER: &str = "https://kubernetes.default.svc.cluster.local";
const GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";

/// Answers by URL; counts what was asked.
#[derive(Debug, Default)]
struct Issuer {
    answers: Mutex<HashMap<String, (StatusCode, String)>>,
    asked: Mutex<Vec<String>>,
}

impl Issuer {
    fn answer(&self, url: &str, status: StatusCode, body: impl Into<String>) {
        if let Ok(mut answers) = self.answers.lock() {
            answers.insert(url.to_owned(), (status, body.into()));
        }
    }

    fn keys(&self, keys: &[&Key]) {
        let set = json!({"keys": keys.iter().map(|k| k.jwk()).collect::<Vec<_>>()});
        self.answer(JWKS, StatusCode::OK, set.to_string());
    }

    fn count(&self, url: &str) -> usize {
        self.asked
            .lock()
            .map(|a| a.iter().filter(|u| *u == url).count())
            .unwrap_or_default()
    }

    fn asked(&self) -> usize {
        self.asked.lock().map(|a| a.len()).unwrap_or_default()
    }
}

impl Fetch for Issuer {
    fn fetch(&self, request: krishiv_platform_outbound::Request) -> FetchFuture<'_> {
        let answer = self
            .answers
            .lock()
            .ok()
            .and_then(|a| a.get(&request.url).cloned());
        if let Ok(mut asked) = self.asked.lock() {
            asked.push(request.url.clone());
        }
        Box::pin(async move {
            // Long enough that concurrent callers overlap.
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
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
        json!({"kty": "EC", "crv": "P-256", "kid": self.kid, "alg": "ES256", "use": "sig",
               "x": URL_SAFE_NO_PAD.encode(&point[1..33]), "y": URL_SAFE_NO_PAD.encode(&point[33..65])})
    }

    fn sign(&self, claims: &Value) -> Result<String, Box<dyn Error>> {
        let header = json!({"alg": "ES256", "kid": self.kid, "typ": "JWT"});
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
    db: TestDb,
    app: Router,
    org: Uuid,
    asha: Uuid,
    sp: ServicePrincipalId,
    issuer: Arc<Issuer>,
    clock: Arc<ManualClock>,
    /// Each call comes from its own address, so that refusals do not reach the peer limit.
    next_peer: AtomicU8,
}

impl World {
    async fn new(keys: &[&Key]) -> Result<Self, Box<dyn Error>> {
        Self::with_limits(keys, ExchangeLimits::default()).await
    }

    /// A world whose exchanges are limited by `limits`.
    async fn with_limits(keys: &[&Key], limits: ExchangeLimits) -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let mut tx = db.store.cross_organization().await?;
        let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
        let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
        tx.commit().await?;
        let made = redeem(
            &db.store,
            &SetupRequest {
                code: &link.secret,
                organization: Some("Acme"),
                name: "Asha Rao",
                email: "asha@example.com",
                password: "a long enough password",
            },
        )
        .await?;
        let (org, asha) = (made.org_id, made.principal_id);
        made.tx.commit().await?;
        let mut tx = db.store.organization(org).await?;
        let sp = service_principal::create(
            &mut tx,
            org,
            &Named {
                name: "deployer".to_owned(),
            },
        )
        .await?
        .map_err(|r| format!("made: {r:?}"))?;
        tx.commit().await?;

        let issuer = Arc::new(Issuer::default());
        issuer.answer(
            DISCOVERY,
            StatusCode::OK,
            json!({"issuer": GITHUB, "jwks_uri": JWKS}).to_string(),
        );
        issuer.keys(keys);
        let clock = Arc::new(ManualClock::at(Timestamp::now()));
        let api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0")
            .with_origin(CONSOLE)
            .with_clock(clock.clone())
            .with_exchange_keys(Arc::new(OutboundExchangeKeys::new(
                issuer.clone(),
                clock.clone(),
            )))
            .with_exchange_limits(limits);
        let app = app(api)?;
        Ok(Self {
            db,
            app,
            org,
            asha,
            sp: sp.id,
            issuer,
            clock,
            next_peer: AtomicU8::new(1),
        })
    }

    fn audience(&self) -> String {
        format!("{CONSOLE}/org/{}", OrgId::from_uuid(self.org))
    }

    /// A rule of the service principal; its id. The clock is set 2 s past the row's own `created_at`, so that a
    /// token made after it is not from before the rule.
    async fn rule(
        &self,
        provider: &str,
        issuer: &str,
        claims: &Value,
        keys: Option<&Value>,
        scope: &str,
    ) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.organization(self.org).await?;
        let made_us: i64 = sqlx::query_scalar(
            "INSERT INTO trust_rules (org_id, id, principal_id, provider, issuer, claims, keys, scope, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             RETURNING (extract(epoch FROM created_at) * 1000000)::bigint",
        )
        .bind(self.org)
        .bind(id)
        .bind(self.sp.as_uuid())
        .bind(provider)
        .bind(issuer)
        .bind(claims)
        .bind(keys)
        .bind(scope)
        .bind(self.asha)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        self.clock
            .set(Timestamp::from_microsecond(made_us)? + SignedDuration::from_secs(2));
        Ok(id)
    }

    /// A GitHub Actions job's claims for this installation, issued now.
    fn github(&self) -> Value {
        let now = krishiv_platform_types::clock::Clock::now(&*self.clock).as_second();
        json!({"iss": GITHUB, "aud": self.audience(), "sub": "repo:acme/app:ref:refs/heads/main",
               "repository": "acme/app", "event_name": "push", "ref": "refs/heads/main",
               "jti": "jti-1", "run_id": "42", "iat": now, "exp": now + 300})
    }

    /// The request body exchanging `subject`, with `extra` members over it.
    fn body(&self, subject: &str, extra: &Value) -> Value {
        let mut body = json!({
            "grant_type": GRANT,
            "subject_token": subject,
            "subject_token_type": JWT_TYPE,
            "client_id": self.sp.to_string(),
            "audience": self.audience(),
        });
        if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            for (name, value) in extra {
                body.insert(name.clone(), value.clone());
            }
        }
        body
    }

    async fn exchange(&self, body: &Value) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let peer = self.next_peer.fetch_add(1, Ordering::Relaxed);
        let request = Request::builder()
            .method("POST")
            .uri("/api/v1/auth/token")
            .header(header::USER_AGENT, "exchange-test/1")
            .header(header::CONTENT_TYPE, "application/json")
            .extension(ConnectInfo(SocketAddr::from(([203, 0, 113, peer], 50_000))))
            .body(Body::from(body.to_string()))?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, value))
    }

    /// The organization's `token.exchange` records: outcome and details, oldest first.
    async fn records(&self) -> Result<Vec<(String, Value)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows: Vec<(String, Value)> = sqlx::query_as(
            "SELECT outcome, details FROM org_audit_records \
             WHERE org_id = $1 AND action = 'token.exchange' ORDER BY at, id",
        )
        .bind(self.org)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }

    async fn exchange_tokens(&self) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let (n,): (i64,) = sqlx::query_as(
            "SELECT count(*) FROM api_tokens WHERE org_id = $1 AND kind = 'exchange'",
        )
        .bind(self.org)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(n)
    }
}

/// The auth and own routes over `api`, as `platformd serve` mounts them.
fn app(api: AuthApi) -> Result<Router, Box<dyn Error>> {
    let mut entries = routes::entries();
    entries.extend(own::entries());
    let table = RouteTable::new(entries).map_err(|p| format!("the table is valid: {p:?}"))?;
    let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
        .access(Arc::new(OwnPrincipal))
        .authenticate(axum::middleware::from_fn_with_state(
            api.clone(),
            authenticate,
        ));
    Ok(own::mount(routes::mount(router)?)?.finish(
        api,
        FrameConfig {
            allowed_origins: vec![HeaderValue::from_static(CONSOLE)],
            ..FrameConfig::default()
        },
    )?)
}

fn class(body: &Value) -> Option<&str> {
    body.pointer("/error/class").and_then(Value::as_str)
}

fn repository(name: &str) -> Value {
    json!({ "repository": name })
}

/// A matching GitHub token gets a `kxat_` token of the rule's scope and minutes, recorded with the job's claims;
/// the same token's second exchange is another token (no replay store: the subject token's own life bounds it).
#[tokio::test]
async fn a_matching_token_is_exchanged_and_recorded() -> TestResult {
    let key = Key::new("k1")?;
    let w = World::new(&[&key]).await?;
    let rule = w
        .rule("github", GITHUB, &repository("acme/app"), None, "run")
        .await?;
    let subject = key.sign(&w.github())?;

    let (status, body) = w.exchange(&w.body(&subject, &json!({}))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let token = body["access_token"].as_str().unwrap_or_default();
    assert!(token.starts_with("kxat_"), "{body}");
    assert_eq!(body["token_type"], "Bearer", "{body}");
    assert_eq!(body["expires_in"], 15 * 60, "{body}");
    assert_eq!(body["issued_token_type"], ACCESS_TOKEN_TYPE, "{body}");
    assert_eq!(body["scope"], "run", "{body}");
    assert_eq!(w.exchange_tokens().await?, 1);

    let records = w.records().await?;
    assert_eq!(records.len(), 1, "{records:?}");
    let (outcome, details) = &records[0];
    assert_eq!(outcome, "allowed");
    assert_eq!(
        details["rule"],
        TrustRuleId::from_uuid(rule).to_string(),
        "{details}"
    );
    assert_eq!(details["issuer"], GITHUB, "{details}");
    assert_eq!(details["jti"], "jti-1", "{details}");
    assert_eq!(details["run_id"], "42", "{details}");
    let claims: Value = serde_json::from_str(details["claims"].as_str().unwrap_or_default())?;
    assert_eq!(claims, repository("acme/app"), "{details}");
    assert!(
        !details.to_string().contains(&subject),
        "the record holds no subject token"
    );

    // A narrower scope is given as asked.
    let (status, body) = w
        .exchange(&w.body(&subject, &json!({"scope": "read"})))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["scope"], "read", "{body}");
    assert_eq!(w.exchange_tokens().await?, 2);
    // The keys were fetched once.
    assert_eq!(w.issuer.count(JWKS), 1);
    Ok(())
}

/// Every refusal is one answer, `invalid_request` with one class and message, so that a caller learns nothing of
/// which check failed; a refusal of a known service principal is recorded with its reason.
#[tokio::test]
async fn refusals_are_one_answer() -> TestResult {
    let key = Key::new("k1")?;
    let other = Key::new("k2")?;
    let w = World::new(&[&key]).await?;

    // No rule for the issuer: nothing is fetched.
    let subject = key.sign(&w.github())?;
    let (status, body) = w.exchange(&w.body(&subject, &json!({}))).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(INVALID_SUBJECT_TOKEN)),
        "{body}"
    );
    let message = body.pointer("/error/message").cloned();
    assert_eq!(w.issuer.asked(), 0, "no rule, no fetch");
    // A long issuer is recorded cut.
    let mut claims = w.github();
    claims["iss"] = json!(format!("{GITHUB}/{}", "a".repeat(5_000)));
    let long = key.sign(&claims)?;
    let (status, _) = w.exchange(&w.body(&long, &json!({}))).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        w.records().await?.iter().any(|(_, d)| d["issuer"]
            .as_str()
            .is_some_and(|issuer| issuer.len() == 200)),
        "the long issuer is cut"
    );

    w.rule("github", GITHUB, &repository("acme/app"), None, "read")
        .await?;
    let good = w.github();
    let mut cases: Vec<(&str, Value)> = Vec::new();
    // Another repository.
    let mut claims = good.clone();
    claims["repository"] = json!("acme/other");
    cases.push((
        "another repository",
        w.body(&key.sign(&claims)?, &json!({})),
    ));
    // An event outside GitHub's default list.
    let mut claims = good.clone();
    claims["event_name"] = json!("pull_request_target");
    cases.push((
        "pull_request_target",
        w.body(&key.sign(&claims)?, &json!({})),
    ));
    // Signed by a key the issuer does not have.
    cases.push(("unknown key", w.body(&other.sign(&good)?, &json!({}))));
    // The token's audience is not this installation.
    let mut claims = good.clone();
    claims["aud"] = json!("https://elsewhere.example.com/org/x");
    cases.push(("token audience", w.body(&key.sign(&claims)?, &json!({}))));
    // The request's audience is not this installation's organization.
    let subject = key.sign(&good)?;
    cases.push((
        "request audience",
        w.body(&subject, &json!({"audience": format!("{CONSOLE}/org/x")})),
    ));
    // Another service principal's id, and not an id at all.
    cases.push((
        "unknown principal",
        w.body(
            &subject,
            &json!({"client_id": ServicePrincipalId::from_uuid(Uuid::new_v4()).to_string()}),
        ),
    ));
    cases.push((
        "not an id",
        w.body(&subject, &json!({"client_id": "deployer"})),
    ));
    // Expired.
    let mut claims = good.clone();
    claims["iat"] = json!(good["iat"].as_i64().unwrap_or_default() - 600);
    claims["exp"] = json!(good["iat"].as_i64().unwrap_or_default() - 300);
    cases.push(("expired", w.body(&key.sign(&claims)?, &json!({}))));
    // Not a token.
    cases.push(("not a token", w.body("not.a.token", &json!({}))));
    // An issuer no rule can have.
    let mut claims = good.clone();
    claims["iss"] = json!(format!("{GITHUB}\u{0}"));
    cases.push(("a NUL issuer", w.body(&key.sign(&claims)?, &json!({}))));

    for (name, request) in &cases {
        let (status, body) = w.exchange(request).await?;
        assert_eq!(
            (status, class(&body)),
            (StatusCode::BAD_REQUEST, Some(INVALID_SUBJECT_TOKEN)),
            "{name}: {body}"
        );
        assert_eq!(
            body.pointer("/error/message").cloned(),
            message,
            "{name}: one message"
        );
    }
    assert_eq!(w.exchange_tokens().await?, 0);

    let records = w.records().await?;
    assert!(
        records.iter().all(|(outcome, _)| outcome == "denied"),
        "{records:?}"
    );
    assert!(
        records.iter().all(|(_, d)| d["issuer"]
            .as_str()
            .is_some_and(|issuer| issuer.starts_with(GITHUB))),
        "{records:?}"
    );
    let reasons: Vec<&str> = records
        .iter()
        .filter_map(|(_, d)| d["reason"].as_str())
        .collect();
    assert!(
        reasons.contains(&"no trust rule for the issuer"),
        "{reasons:?}"
    );
    assert!(
        reasons.contains(&"no trust rule matches the subject token"),
        "{reasons:?}"
    );
    Ok(())
}

/// A scope wider than the rule's, or not a scope, is `invalid_scope`; a deactivated service principal is refused
/// as any other, and a token from before its reactivation stays refused after it.
#[tokio::test]
async fn scope_and_deactivation() -> TestResult {
    let key = Key::new("k1")?;
    let w = World::new(&[&key]).await?;
    w.rule("github", GITHUB, &repository("acme/app"), None, "read")
        .await?;
    let subject = key.sign(&w.github())?;
    for scope in ["run", "write", "admin"] {
        let (status, body) = w
            .exchange(&w.body(&subject, &json!({"scope": scope})))
            .await?;
        assert_eq!(
            (status, class(&body)),
            (StatusCode::BAD_REQUEST, Some(INVALID_SCOPE)),
            "{scope}: {body}"
        );
    }

    let mut tx = w.db.store.organization(w.org).await?;
    service_principal::deactivate(&mut tx, w.org, w.sp, w.asha)
        .await?
        .map_err(|r| format!("deactivated: {r:?}"))?;
    tx.commit().await?;
    let (status, body) = w.exchange(&w.body(&subject, &json!({}))).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(INVALID_SUBJECT_TOKEN)),
        "deactivated: {body}"
    );

    let mut tx = w.db.store.organization(w.org).await?;
    service_principal::reactivate(&mut tx, w.org, w.sp, w.asha)
        .await?
        .map_err(|r| format!("reactivated: {r:?}"))?;
    // The reactivation's time 10 s ahead, so that the token above, issued 2 s ahead, is from before it.
    let reactivated_us: i64 = sqlx::query_scalar(
        "UPDATE principals SET reactivated_at = now() + interval '10 seconds' WHERE org_id = $1 AND id = $2 \
         RETURNING (extract(epoch FROM reactivated_at) * 1000000)::bigint",
    )
    .bind(w.org)
    .bind(w.sp.as_uuid())
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    w.clock
        .set(Timestamp::from_microsecond(reactivated_us)? + SignedDuration::from_secs(2));
    let (status, body) = w.exchange(&w.body(&subject, &json!({}))).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(INVALID_SUBJECT_TOKEN)),
        "a token from before the reactivation: {body}"
    );
    let fresh = key.sign(&w.github())?;
    let (status, body) = w.exchange(&w.body(&fresh, &json!({}))).await?;
    assert_eq!(status, StatusCode::OK, "a token from after it: {body}");
    assert_eq!(w.exchange_tokens().await?, 1);
    Ok(())
}

/// The request's shape: a missing or wrong field is the usual `400` naming it, an actor token is refused, and a
/// requested token type other than an access token too.
#[tokio::test]
async fn the_request_shape() -> TestResult {
    let key = Key::new("k1")?;
    let w = World::new(&[&key]).await?;
    w.rule("github", GITHUB, &repository("acme/app"), None, "read")
        .await?;
    let subject = key.sign(&w.github())?;
    let cases = [
        ("subject_token_type", json!({"subject_token_type": "urn:x"})),
        ("actor_token", json!({"actor_token": subject})),
        (
            "requested_token_type",
            json!({"requested_token_type": JWT_TYPE}),
        ),
    ];
    for (field, extra) in &cases {
        let (status, body) = w.exchange(&w.body(&subject, extra)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {body}");
        assert!(body.to_string().contains(field), "{field} is named: {body}");
    }
    for missing in ["subject_token", "client_id", "audience"] {
        let mut body = w.body(&subject, &json!({}));
        if let Some(object) = body.as_object_mut() {
            object.remove(missing);
        }
        let (status, body) = w.exchange(&body).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{missing}: {body}");
        assert!(body.to_string().contains(missing), "{missing}: {body}");
    }
    // The ID token type is accepted as a JWT.
    let (status, body) = w
        .exchange(&w.body(
            &subject,
            &json!({"subject_token_type": "urn:ietf:params:oauth:token-type:id_token",
                    "requested_token_type": ACCESS_TOKEN_TYPE}),
        ))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

/// An issuer that does not answer with its keys is `503` when no other rule matched; a Kubernetes rule's pasted
/// keys are used without any fetch.
#[tokio::test]
async fn keys_unavailable_and_pasted_keys() -> TestResult {
    let key = Key::new("k1")?;
    let w = World::new(&[&key]).await?;
    w.issuer
        .answer(JWKS, StatusCode::INTERNAL_SERVER_ERROR, "{}");
    w.rule("github", GITHUB, &repository("acme/app"), None, "read")
        .await?;
    let (status, body) = w
        .exchange(&w.body(&key.sign(&w.github())?, &json!({})))
        .await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");

    let cluster = Key::new("c1")?;
    let pasted = json!({"keys": [cluster.jwk()]});
    w.rule(
        "kubernetes",
        CLUSTER,
        &json!({"sub": "system:serviceaccount:ci:deploy", "uid": "5c1f-77"}),
        Some(&pasted),
        "write",
    )
    .await?;
    let asked = w.issuer.asked();
    let now = krishiv_platform_types::clock::Clock::now(&*w.clock).as_second();
    let claims = json!({"iss": CLUSTER, "aud": w.audience(), "sub": "system:serviceaccount:ci:deploy",
                        "kubernetes.io": {"namespace": "ci",
                                          "serviceaccount": {"name": "deploy", "uid": "5c1f-77"}},
                        "iat": now, "exp": now + 600});
    let (status, body) = w
        .exchange(&w.body(&cluster.sign(&claims)?, &json!({"scope": "write"})))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["scope"], "write", "{body}");
    assert_eq!(w.issuer.asked(), asked, "pasted keys need no fetch");

    // Another service account of the same cluster.
    let mut other = claims.clone();
    other["kubernetes.io"]["serviceaccount"]["uid"] = json!("9a0e-01");
    let (status, body) = w
        .exchange(&w.body(&cluster.sign(&other)?, &json!({})))
        .await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(INVALID_SUBJECT_TOKEN)),
        "{body}"
    );
    Ok(())
}

/// A down issuer is asked once: not once per rule, nor per concurrent or later token until the failure time ends.
#[tokio::test]
async fn a_down_issuer_is_asked_once() -> TestResult {
    let key = Key::new("k1")?;
    let w = World::new(&[&key]).await?;
    w.issuer
        .answer(JWKS, StatusCode::INTERNAL_SERVER_ERROR, "{}");
    for _ in 0..20 {
        w.rule("github", GITHUB, &repository("acme/app"), None, "read")
            .await?;
    }
    let body = w.body(&key.sign(&w.github())?, &json!({}));
    let answers = tokio::try_join!(w.exchange(&body), w.exchange(&body), w.exchange(&body))?;
    for (status, body) in [answers.0, answers.1, answers.2] {
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    }
    assert_eq!(w.issuer.count(JWKS), 1);

    // The issuer is back: asked again once the failure time has passed.
    w.issuer.keys(&[&key]);
    let (status, _) = w.exchange(&body).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(w.issuer.count(JWKS), 1);
    w.clock.advance(SignedDuration::from_secs(FAILURE_SECONDS));
    let (status, answer) = w.exchange(&body).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(w.issuer.count(JWKS), 2);
    Ok(())
}

/// Concurrent callers share one fetch, and one refetch of a rotated set.
#[tokio::test]
async fn concurrent_callers_share_a_fetch() -> TestResult {
    let old = Key::new("old")?;
    let new = Key::new("new")?;
    let issuer = Arc::new(Issuer::default());
    let discovery = json!({"issuer": GITHUB, "jwks_uri": JWKS}).to_string();
    issuer.answer(
        &format!("{GITHUB}/.well-known/openid-configuration"),
        StatusCode::OK,
        discovery,
    );
    issuer.keys(&[&old]);
    let clock = Arc::new(ManualClock::at(Timestamp::from_second(1_800_000_000)?));
    let keys = OutboundExchangeKeys::new(issuer.clone(), clock.clone());
    let (held, other) = tokio::try_join!(keys.keys(GITHUB), keys.keys(GITHUB))?;
    assert_eq!((held.len(), other.len()), (1, 1));
    assert_eq!(issuer.count(JWKS), 1);

    issuer.keys(&[&old, &new]);
    clock.advance(SignedDuration::from_secs(REFETCH_SECONDS));
    let (a, b) = tokio::try_join!(keys.refetch(GITHUB, &held), keys.refetch(GITHUB, &held))?;
    let lengths = (a.map(|k| k.len()), b.map(|k| k.len()));
    assert_eq!(lengths, (Some(2), Some(2)), "both see the new key");
    assert_eq!(issuer.count(JWKS), 2);
    Ok(())
}

/// A token signed with a key the cached set lacks gets the set fetched again, at most once a minute: the issuer
/// rotated its key.
#[tokio::test]
async fn a_rotated_key_is_fetched_again_once_a_minute() -> TestResult {
    let old = Key::new("old")?;
    let new = Key::new("new")?;
    let w = World::new(&[&old]).await?;
    w.rule("github", GITHUB, &repository("acme/app"), None, "read")
        .await?;
    let (status, body) = w
        .exchange(&w.body(&old.sign(&w.github())?, &json!({})))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(w.issuer.count(JWKS), 1);

    w.issuer.keys(&[&old, &new]);
    // Within the minute: no second fetch, refused.
    let (status, body) = w
        .exchange(&w.body(&new.sign(&w.github())?, &json!({})))
        .await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(INVALID_SUBJECT_TOKEN)),
        "{body}"
    );
    assert_eq!(w.issuer.count(JWKS), 1);

    w.clock.advance(SignedDuration::from_secs(61));
    let (status, body) = w
        .exchange(&w.body(&new.sign(&w.github())?, &json!({})))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(w.issuer.count(JWKS), 2);
    Ok(())
}

#[tokio::test]
async fn a_limited_exchange_is_refused_and_recorded() -> TestResult {
    let key = Key::new("k1")?;
    let limits = ExchangeLimits::new(Limit {
        tries: 1,
        // The limiter runs on the monotonic clock: a day, so that no stall between the two exchanges ends it.
        window: std::time::Duration::from_secs(24 * 60 * 60),
    });
    let w = World::with_limits(&[&key], limits).await?;
    w.rule("github", GITHUB, &repository("acme/app"), None, "read")
        .await?;
    let subject = key.sign(&w.github())?;
    let (status, body) = w.exchange(&w.body(&subject, &json!({}))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = w.exchange(&w.body(&subject, &json!({}))).await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(w.exchange_tokens().await?, 1);

    let records = w.records().await?;
    assert_eq!(records.len(), 2, "{records:?}");
    let (outcome, details) = &records[1];
    assert_eq!(outcome, "denied");
    assert_eq!(
        details["reason"], "the service principal's exchange limit is reached",
        "{details}"
    );
    assert_eq!(details["issuer"], GITHUB, "{details}");
    Ok(())
}

/// The previous release runs on this schema during a rollout and deletes a service principal without knowing of
/// rules: the delete still succeeds, and the principal's rules and exchange tokens go with it.
#[tokio::test]
async fn a_principal_deleted_by_the_previous_release_takes_its_rules() -> TestResult {
    let key = Key::new("k1")?;
    let w = World::new(&[&key]).await?;
    w.rule("github", GITHUB, &repository("acme/app"), None, "run")
        .await?;
    let subject = key.sign(&w.github())?;
    let (status, body) = w.exchange(&w.body(&subject, &json!({}))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The previous release's delete, which knows no rules: the tokens, then the principal.
    let mut tx = w.db.store.organization(w.org).await?;
    for statement in [
        "DELETE FROM api_tokens WHERE org_id = $1 AND principal_id = $2",
        "DELETE FROM principals WHERE org_id = $1 AND id = $2 AND kind = 'service'",
    ] {
        sqlx::query(statement)
            .bind(w.org)
            .bind(w.sp.as_uuid())
            .execute(&mut *tx)
            .await?;
    }
    let (rules,): (i64,) =
        sqlx::query_as("SELECT count(*) FROM trust_rules WHERE org_id = $1 AND principal_id = $2")
            .bind(w.org)
            .bind(w.sp.as_uuid())
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    assert_eq!(rules, 0);
    assert_eq!(w.exchange_tokens().await?, 0);
    Ok(())
}
