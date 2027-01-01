// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The start of an OIDC sign-in over HTTP (section 8 "OIDC": the `Set-Cookie` of `:begin` has the `__Host-` name and
//! no `Domain`, E 2): what the sign-in page is offered, `:begin`'s authorization address, signed `state` and cookie,
//! and the callback (section 8 "OIDC": a callback with a valid `state` and no cookie, or another browser's cookie,
//! is refused, D 5; a pending person is not bound by a token with `email_verified: false`, is bound by one with
//! `true`, and a second subject with the same email is refused, F 19; a subject change), against a migrated database
//! and a fake provider; the module `keycloak` runs them against a real one. Needs
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use jiff::Timestamp;
use krishiv_platform_api::{ApiRouter, ErrorLine, ErrorLog, FrameConfig, Listener, RouteTable};
use krishiv_platform_identity::credential::passkey::Party;
use krishiv_platform_identity::oidc_callback::{
    NOT_ADDED, Refusal, START_AGAIN, Signed, UNAVAILABLE, bind,
};
use krishiv_platform_identity::oidc_provider;
use krishiv_platform_identity::oidc_sign_in::{
    ClientFuture, IdClaims, OidcClient, OidcClientError, StateClaims, TokenRequest, hash,
    open_state, sign_state,
};
use krishiv_platform_identity::org::{NewOidcProvider, OidcProviderPatch};
use krishiv_platform_identity::routes::{self, AuthApi};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::throttle::{Limit, SignInLimits};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{OidcProviderId, PersonId, PlatformId as _};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

#[path = "oidc_sign_in/keycloak.rs"]
mod keycloak;

type TestResult = Result<(), Box<dyn Error>>;

const ENDPOINT: &str = "https://idp.example.com/authorize?tenant=acme";

/// A provider whose discovery answers [`ENDPOINT`], or what `answer` is set to; it keeps the issuers asked. Its
/// token exchange answers `claims` (unreachable when unset) and keeps each request.
#[derive(Debug, Default)]
struct Fake {
    answer: Mutex<Option<Result<String, OidcClientError>>>,
    asked: Mutex<Vec<String>>,
    claims: Mutex<Option<Result<IdClaims, OidcClientError>>>,
    redeemed: Mutex<Vec<Redeemed>>,
}

/// What a token exchange was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Redeemed {
    issuer: String,
    client_secret_ref: String,
    code: String,
    redirect_uri: String,
    code_verifier: String,
}

impl OidcClient for Fake {
    fn authorization_endpoint<'a>(&'a self, issuer: &'a str) -> ClientFuture<'a, String> {
        Box::pin(async move {
            if let Ok(mut asked) = self.asked.lock() {
                asked.push(issuer.to_owned());
            }
            self.answer
                .lock()
                .ok()
                .and_then(|a| a.clone())
                .unwrap_or_else(|| Ok(ENDPOINT.to_owned()))
        })
    }

    fn redeem<'a>(&'a self, request: &'a TokenRequest<'a>) -> ClientFuture<'a, IdClaims> {
        Box::pin(async move {
            if let Ok(mut redeemed) = self.redeemed.lock() {
                redeemed.push(Redeemed {
                    issuer: request.issuer.to_owned(),
                    client_secret_ref: request.client_secret_ref.to_owned(),
                    code: request.code.to_owned(),
                    redirect_uri: request.redirect_uri.to_owned(),
                    code_verifier: request.code_verifier.to_owned(),
                });
            }
            self.claims
                .lock()
                .ok()
                .and_then(|c| c.clone())
                .unwrap_or_else(|| Err(OidcClientError::Unreachable("unset".to_owned())))
        })
    }
}

struct World {
    db: TestDb,
    app: Router,
    fake: Arc<Fake>,
    /// The frame's logged causes.
    lines: Arc<Mutex<Vec<ErrorLine>>>,
}

struct Answer {
    status: StatusCode,
    cookies: Vec<String>,
    body: Value,
    location: Option<String>,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        Self::limited(SignInLimits::default()).await
    }

    async fn limited(limits: SignInLimits) -> Result<Self, Box<dyn Error>> {
        Self::built(limits, None, None).await
    }

    /// A world whose console is configured at `origin` (`AuthApi::with_origin`).
    async fn at(origin: &str) -> Result<Self, Box<dyn Error>> {
        Self::built(SignInLimits::default(), Some(origin), None).await
    }

    /// A world whose sign-ins go through `client`, or through [`Fake`] without one.
    async fn built(
        limits: SignInLimits,
        origin: Option<&str>,
        client: Option<Arc<dyn OidcClient>>,
    ) -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let fake = Arc::new(Fake::default());
        let client = client.unwrap_or_else(|| Arc::clone(&fake) as Arc<dyn OidcClient>);
        let lines: Arc<Mutex<Vec<ErrorLine>>> = Arc::default();
        let kept = Arc::clone(&lines);
        let table =
            RouteTable::new(routes::entries()).map_err(|p| format!("the table is valid: {p:?}"))?;
        let mut api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0");
        if let Some(origin) = origin {
            api = api.with_origin(origin);
        }
        let app = routes::mount(ApiRouter::<AuthApi>::new(table, Listener::Public))?.finish(
            api
                // A relying party, so `GET /auth/methods` offers the passkey where the setting allows it.
                .with_passkeys(Party::new(
                    "krishiv.example.com",
                    "https://krishiv.example.com",
                    "Krishiv",
                )?)
                .with_oidc(client)
                .with_limits(limits)
                // Denials are counted in this clock's minute: pinned, so a slow case never splits over two.
                .with_clock(Arc::new(ManualClock::at(Timestamp::now()))),
            FrameConfig {
                error_log: ErrorLog::new(move |line| {
                    if let Ok(mut lines) = kept.lock() {
                        lines.push(line.clone());
                    }
                }),
                ..FrameConfig::default()
            },
        )?;
        Ok(Self {
            db,
            app,
            fake,
            lines,
        })
    }

    /// The organization of a setup link, with its first person.
    async fn organization(&self) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.cross_organization().await?;
        let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
        let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
        tx.commit().await?;
        let made = redeem(
            &self.db.store,
            &SetupRequest {
                code: &link.secret,
                organization: Some("Acme"),
                name: "Asha Rao",
                email: "asha@example.com",
                password: "a long enough password",
            },
        )
        .await?;
        let org = made.org_id;
        made.tx.commit().await?;
        Ok(org)
    }

    async fn provider(
        &self,
        org: Uuid,
        name: &str,
        issuer: &str,
        enabled: bool,
    ) -> Result<OidcProviderId, Box<dyn Error>> {
        let mut tx = self.db.store.organization(org).await?;
        let made = oidc_provider::create(
            &mut tx,
            org,
            &NewOidcProvider {
                name: name.to_owned(),
                issuer: issuer.to_owned(),
                client_id: "krishiv/console".to_owned(),
                client_secret_ref: "env:OIDC".to_owned(),
                owns_email_domains: false,
            },
        )
        .await??;
        if !enabled {
            let patch = OidcProviderPatch {
                name: None,
                client_secret_ref: None,
                owns_email_domains: None,
                enabled: Some(false),
            };
            oidc_provider::update(&mut tx, org, made.id, &Default::default(), &patch).await??;
        }
        tx.commit().await?;
        Ok(made.id)
    }

    async fn setting(&self, org: Uuid, methods: &str) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        sqlx::query(
            "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', to_jsonb($2::text)::text)",
        )
        .bind(org)
        .bind(methods)
        .execute(&mut admin)
        .await?;
        Ok(())
    }

    async fn call(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        self.call_with(method, uri, body, None).await
    }

    async fn call_with(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
        cookie: Option<&str>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::USER_AGENT, "oidc-test/1");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        let body = match body {
            Some(v) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        request = request.extension(ConnectInfo(SocketAddr::from(([203, 0, 113, 7], 50_000))));
        let response = self.app.clone().oneshot(request.body(body)?).await?;
        let status = response.status();
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()?;
        let cookies = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().map(str::to_owned))
            .collect::<Result<_, _>>()?;
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok(Answer {
            status,
            cookies,
            body,
            location,
        })
    }

    async fn begin(&self, provider: &str, body: Value) -> Result<Answer, Box<dyn Error>> {
        self.call(
            "POST",
            &format!("/api/v1/auth/oidc/{provider}:begin"),
            Some(body),
        )
        .await
    }

    /// The organization's `session.oidc_begin` records: object id and name, user agent.
    async fn begins(
        &self,
        org: Uuid,
    ) -> Result<Vec<(Option<String>, Option<String>, Option<String>)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(org).await?;
        let rows = sqlx::query_as(
            "SELECT object_id, object_name, user_agent FROM org_audit_records \
             WHERE action = 'session.oidc_begin' ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }
}

/// What a `:begin` handed the browser and the provider.
struct Begun {
    /// The authorization address the browser is sent to.
    url: String,
    cookie: String,
    state: String,
    nonce: String,
}

const ISSUER: &str = "https://acme.okta.com";

fn id_claims(subject: &str, nonce: &str, email: Option<&str>, verified: Option<bool>) -> IdClaims {
    IdClaims {
        issuer: ISSUER.to_owned(),
        subject: subject.to_owned(),
        nonce: Some(nonce.to_owned()),
        email: email.map(str::to_owned),
        email_verified: verified,
    }
}

impl World {
    /// A `pending` person added by an admin, with a live invitation code.
    async fn pending(&self, org: Uuid, name: &str, email: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.organization(org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
             VALUES ($1, $2, 'person', $3, lower($3), $4, lower($4), 'pending')",
        )
        .bind(org)
        .bind(id)
        .bind(name)
        .bind(email)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO invitations (org_id, hash, kind, principal_id, invited_by, expires_at) \
             VALUES ($1, $2, 'invite', $3, $3, now() + interval '7 days')",
        )
        .bind(org)
        .bind(Uuid::new_v4().as_bytes().as_slice())
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A person's state, whether they have a live invitation, and their subjects.
    async fn person(
        &self,
        org: Uuid,
        id: Uuid,
    ) -> Result<(String, bool, Vec<String>), Box<dyn Error>> {
        let mut tx = self.db.store.organization(org).await?;
        let state: String = sqlx::query_scalar("SELECT state FROM principals WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        let invited: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM invitations WHERE principal_id = $1 AND used_at IS NULL)",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        let subjects: Vec<String> = sqlx::query_scalar(
            "SELECT subject FROM oidc_subjects WHERE principal_id = $1 ORDER BY subject",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok((state, invited, subjects))
    }

    async fn set_state(&self, org: Uuid, id: Uuid, state: &str) -> TestResult {
        let mut tx = self.db.store.organization(org).await?;
        sqlx::query("UPDATE principals SET state = $2 WHERE id = $1")
            .bind(id)
            .bind(state)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A `:begin` that passed, and what it handed out.
    async fn begun(&self, provider: &str, body: Value) -> Result<Begun, Box<dyn Error>> {
        let begin = self.begin(provider, body).await?;
        assert_eq!(begin.status, StatusCode::OK, "{}", begin.body);
        let url = begin.body["authorization_url"]
            .as_str()
            .ok_or("no authorization_url")?;
        let cookie = begin
            .cookies
            .iter()
            .find_map(|c| c.strip_prefix("__Host-krishiv_oidc="))
            .and_then(|c| c.split(';').next())
            .ok_or("no cookie")?;
        Ok(Begun {
            url: url.to_owned(),
            cookie: cookie.to_owned(),
            state: param(url, "state").ok_or("no state")?.to_owned(),
            nonce: param(url, "nonce").ok_or("no nonce")?.to_owned(),
        })
    }

    fn answer(&self, claims: Result<IdClaims, OidcClientError>) -> TestResult {
        *self.fake.claims.lock().map_err(|e| e.to_string())? = Some(claims);
        Ok(())
    }

    async fn callback(
        &self,
        provider: &str,
        query: &str,
        cookie: Option<&str>,
    ) -> Result<Answer, Box<dyn Error>> {
        self.call_with(
            "GET",
            &format!("/api/v1/auth/oidc/{provider}/callback?{query}"),
            None,
            cookie
                .map(|c| format!("other=1; __Host-krishiv_oidc={c}"))
                .as_deref(),
        )
        .await
    }

    /// The organization's `session.sign_in` records: outcome, reason, principal, details.
    async fn sign_ins(&self, org: Uuid) -> Result<Vec<SignInRow>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(org).await?;
        let rows = sqlx::query_as(
            "SELECT outcome, reason_class, principal_id, details FROM org_audit_records \
             WHERE action = 'session.sign_in' ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }
}

type SignInRow = (String, Option<String>, Option<String>, Option<Value>);

/// The value of a query parameter of `url`, decoded where the test needs it (`state` and the nonce are base64url
/// and `.`, which are never encoded).
fn param<'u>(url: &'u str, name: &str) -> Option<&'u str> {
    let (_, query) = url.split_once('?')?;
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
}

#[tokio::test]
async fn methods_follow_the_setting_and_list_the_enabled_providers_by_name() -> TestResult {
    let world = World::new().await?;
    // Before the organization exists: the default set.
    let before = world.call("GET", "/api/v1/auth/methods", None).await?;
    assert_eq!(before.status, StatusCode::OK);
    assert_eq!(
        before.body,
        json!({"password": true, "passkey": true, "authenticator_app": false, "oidc": [], "device": true,
            "setup_needed": true, "console_url": "https://krishiv.example.com"})
    );

    let org = world.organization().await?;
    let okta = world
        .provider(org, "Okta", "https://acme.okta.com", true)
        .await?;
    let entra = world
        .provider(
            org,
            "Entra",
            "https://login.microsoftonline.com/acme/v2.0",
            true,
        )
        .await?;
    world
        .provider(org, "Old", "https://old.example.com", false)
        .await?;
    let listed = json!([
        {"id": entra.to_string(), "name": "Entra"},
        {"id": okta.to_string(), "name": "Okta"},
    ]);
    let default = world.call("GET", "/api/v1/auth/methods", None).await?;
    assert_eq!(
        default.body,
        json!({"password": true, "passkey": true, "authenticator_app": false, "oidc": listed, "device": true,
            "console_url": "https://krishiv.example.com"})
    );

    world.setting(org, "oidc_only").await?;
    let oidc_only = world.call("GET", "/api/v1/auth/methods", None).await?;
    assert_eq!(
        oidc_only.body,
        json!({"password": false, "passkey": false, "authenticator_app": false, "oidc": listed, "device": true,
            "console_url": "https://krishiv.example.com"})
    );
    // The answer names no person.
    assert!(!oidc_only.body.to_string().contains("Asha"));
    Ok(())
}

#[tokio::test]
async fn methods_under_passkey_only_offer_no_password() -> TestResult {
    let world = World::new().await?;
    let org = world.organization().await?;
    world.setting(org, "passkey_only").await?;
    let answer = world.call("GET", "/api/v1/auth/methods", None).await?;
    assert_eq!(
        answer.body,
        json!({"password": false, "passkey": true, "authenticator_app": false, "oidc": [], "device": true,
            "console_url": "https://krishiv.example.com"})
    );
    Ok(())
}

#[tokio::test]
async fn methods_say_that_setup_is_needed_until_the_link_is_used() -> TestResult {
    let world = World::new().await?;
    let mut tx = world.db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
    tx.commit().await?;
    let waiting = world.call("GET", "/api/v1/auth/methods", None).await?;
    assert_eq!(waiting.status, StatusCode::OK);
    assert_eq!(waiting.body["setup_needed"], json!(true));
    let made = redeem(
        &world.db.store,
        &SetupRequest {
            code: &link.secret,
            organization: Some("Acme"),
            name: "Asha Rao",
            email: "asha@example.com",
            password: "a long enough password",
        },
    )
    .await?;
    made.tx.commit().await?;
    let done = world.call("GET", "/api/v1/auth/methods", None).await?;
    assert_eq!(done.body.get("setup_needed"), None, "{}", done.body);
    Ok(())
}

#[tokio::test]
async fn begin_signs_a_state_tied_to_the_cookie_and_the_nonce() -> TestResult {
    let world = World::new().await?;
    let org = world.organization().await?;
    let provider = world
        .provider(org, "Okta", "https://acme.okta.com", true)
        .await?;

    let answer = world
        .begin(&provider.to_string(), json!({"next": "/w/default"}))
        .await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let url = answer.body["authorization_url"]
        .as_str()
        .ok_or("no authorization_url")?;
    assert!(url.starts_with(&format!(
        "{ENDPOINT}&response_type=code&client_id=krishiv%2Fconsole&"
    )));
    let redirect = format!(
        "https%3A%2F%2Fkrishiv.example.com%2Fapi%2Fv1%2Fauth%2Foidc%2F{provider}%2Fcallback"
    );
    assert_eq!(param(url, "redirect_uri"), Some(redirect.as_str()));
    assert_eq!(param(url, "scope"), Some("openid%20email"));
    assert_eq!(
        world
            .fake
            .asked
            .lock()
            .map_err(|e| e.to_string())?
            .as_slice(),
        ["https://acme.okta.com"]
    );

    // E 2: the `__Host-` name, `Path=/`, no `Domain`, ten minutes.
    let [cookie] = answer.cookies.as_slice() else {
        return Err(format!("one cookie, not {:?}", answer.cookies).into());
    };
    assert!(cookie.starts_with("__Host-krishiv_oidc="), "{cookie}");
    assert!(cookie.contains("; Path=/;") && cookie.contains("; Secure;"));
    assert!(cookie.contains("; HttpOnly;") && cookie.contains("SameSite=Lax"));
    assert!(cookie.ends_with("Max-Age=600"));
    assert!(!cookie.to_ascii_lowercase().contains("domain"));
    let value = cookie
        .strip_prefix("__Host-krishiv_oidc=")
        .and_then(|rest| rest.split(';').next())
        .ok_or("no cookie value")?;

    // The state opens under the install's key and carries the hashes of the cookie and of the nonce sent.
    let key = world
        .db
        .store
        .oidc_state_key()
        .await?
        .ok_or("no state key")?;
    let state = param(url, "state").ok_or("no state")?;
    let nonce = param(url, "nonce").ok_or("no nonce")?;
    let now = jiff::Timestamp::now().as_second();
    let claims = open_state(&key, state, now).ok_or("the state does not open")?;
    assert_eq!(claims.org_id, org.to_string());
    assert_eq!(claims.provider_id, provider.as_uuid().to_string());
    assert_eq!(claims.cookie_hash, hash(value));
    assert_eq!(claims.nonce_hash, hash(nonce));
    // PKCE: the cookie's value is the verifier, its hash the S256 challenge.
    assert_eq!(
        param(url, "code_challenge"),
        Some(claims.cookie_hash.as_str())
    );
    assert_eq!(param(url, "code_challenge_method"), Some("S256"));
    assert_ne!(value, nonce);
    assert_eq!(claims.next.as_deref(), Some("/w/default"));
    assert!((now + 590..=now + 610).contains(&claims.expires));
    // The state names neither value itself.
    assert!(!state.contains(value) && !state.contains(nonce));

    // A second begin draws new values.
    let again = world.begin(&provider.to_string(), json!({})).await?;
    let again_url = again.body["authorization_url"].as_str().ok_or("no url")?;
    assert_ne!(param(again_url, "nonce"), Some(nonce));
    assert_ne!(again.cookies.first(), Some(cookie));
    let claims = open_state(&key, param(again_url, "state").ok_or("no state")?, now)
        .ok_or("the second state does not open")?;
    assert_eq!(claims.next, None);

    // Each begin is recorded against the provider.
    let name = Some("Okta".to_owned());
    let id = Some(provider.to_string());
    let agent = Some("oidc-test/1".to_owned());
    assert_eq!(
        world.begins(org).await?,
        [(id.clone(), name.clone(), agent.clone()), (id, name, agent)]
    );
    Ok(())
}

#[tokio::test]
async fn the_redirect_uri_starts_with_the_configured_console_origin() -> TestResult {
    // `platformd`'s default console is `http://localhost:8470`: the callback address a provider compares exactly is
    // the console's, scheme and port included (a trailing `/` on the setting adds none), in the authorization
    // request and in the token exchange alike.
    let world = World::at("http://localhost:8470/").await?;
    let org = world.organization().await?;
    let provider = world.provider(org, "Okta", ISSUER, true).await?.to_string();
    let answer = world.begin(&provider, json!({})).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let url = answer.body["authorization_url"]
        .as_str()
        .ok_or("no authorization_url")?;
    let redirect =
        format!("http%3A%2F%2Flocalhost%3A8470%2Fapi%2Fv1%2Fauth%2Foidc%2F{provider}%2Fcallback");
    assert_eq!(param(url, "redirect_uri"), Some(redirect.as_str()));

    let begun = world.begun(&provider, json!({})).await?;
    let query = format!("code=c-1&state={}", begun.state);
    world
        .callback(&provider, &query, Some(&begun.cookie))
        .await?;
    let sent: Vec<String> = world
        .fake
        .redeemed
        .lock()
        .map_err(|e| e.to_string())?
        .iter()
        .map(|r| r.redirect_uri.clone())
        .collect();
    assert_eq!(
        sent,
        [format!(
            "http://localhost:8470/api/v1/auth/oidc/{provider}/callback"
        )]
    );
    Ok(())
}

#[tokio::test]
async fn begin_refuses_an_unknown_or_disabled_provider_and_a_foreign_next() -> TestResult {
    let world = World::new().await?;
    // Before `init`: no organization, so no provider.
    let unknown = OidcProviderId::from_uuid(Uuid::new_v4()).to_string();
    assert_eq!(
        world.begin(&unknown, json!({})).await?.status,
        StatusCode::NOT_FOUND
    );

    let org = world.organization().await?;
    let off = world
        .provider(org, "Old", "https://old.example.com", false)
        .await?;
    let on = world
        .provider(org, "Okta", "https://acme.okta.com", true)
        .await?;
    for provider in [unknown.as_str(), &off.to_string(), "not-an-id"] {
        let answer = world.begin(provider, json!({})).await?;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{provider}");
        assert!(answer.cookies.is_empty());
    }

    for next in [
        "//evil.example",
        "https://evil.example",
        "/\\evil.example",
        "/\t/evil.example",
    ] {
        let answer = world.begin(&on.to_string(), json!({"next": next})).await?;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{next:?}");
        assert_eq!(
            answer.body["error"]["details"][0]["field"], "next",
            "{}",
            answer.body
        );
        assert!(answer.cookies.is_empty());
    }
    // Nothing was asked of the provider and nothing recorded.
    assert!(
        world
            .fake
            .asked
            .lock()
            .map_err(|e| e.to_string())?
            .is_empty()
    );
    assert!(world.begins(org).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_provider_that_cannot_be_reached_or_names_a_plain_endpoint_is_503() -> TestResult {
    let world = World::new().await?;
    let org = world.organization().await?;
    let provider = world
        .provider(org, "Okta", "https://acme.okta.com", true)
        .await?;
    for answer in [
        Err(OidcClientError::Unreachable("timed out".to_owned())),
        Ok("http://idp.example.com/authorize".to_owned()),
    ] {
        *world.fake.answer.lock().map_err(|e| e.to_string())? = Some(answer);
        let refused = world.begin(&provider.to_string(), json!({})).await?;
        assert_eq!(
            refused.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{}",
            refused.body
        );
        assert_eq!(refused.body["error"]["code"], "unavailable");
        assert!(refused.cookies.is_empty());
    }
    assert!(world.begins(org).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn begin_takes_a_bare_post_as_no_next() -> TestResult {
    let world = World::new().await?;
    let org = world.organization().await?;
    let provider = world
        .provider(org, "Okta", "https://acme.okta.com", true)
        .await?;
    let uri = format!("/api/v1/auth/oidc/{provider}:begin");
    let bare = world.call("POST", &uri, None).await?;
    assert_eq!(bare.status, StatusCode::OK, "{}", bare.body);
    assert_eq!(bare.cookies.len(), 1);
    let key = world
        .db
        .store
        .oidc_state_key()
        .await?
        .ok_or("no state key")?;
    let url = bare.body["authorization_url"].as_str().ok_or("no url")?;
    let claims = open_state(
        &key,
        param(url, "state").ok_or("no state")?,
        jiff::Timestamp::now().as_second(),
    )
    .ok_or("the state does not open")?;
    assert_eq!(claims.next, None);
    // A body that is not JSON is still refused.
    let request = Request::builder()
        .method("POST")
        .uri(&uri)
        .header(header::CONTENT_TYPE, "text/plain")
        .extension(ConnectInfo(SocketAddr::from(([203, 0, 113, 7], 50_000))))
        .body(Body::from("next=/x"))?;
    let refused = world.app.clone().oneshot(request).await?;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    // A JSON type with no content is not "no body": it is read, and empty JSON is refused (the module doc).
    let request = Request::builder()
        .method("POST")
        .uri(&uri)
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(SocketAddr::from(([203, 0, 113, 7], 50_000))))
        .body(Body::empty())?;
    let refused = world.app.clone().oneshot(request).await?;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn begin_past_the_peer_limit_is_429_and_without_the_key_503() -> TestResult {
    let window = Duration::from_secs(600);
    let world = World::limited(SignInLimits::new(
        Limit { tries: 2, window },
        Limit { tries: 10, window },
    ))
    .await?;
    let org = world.organization().await?;
    let provider = world
        .provider(org, "Okta", "https://acme.okta.com", true)
        .await?;

    // No key row (an install from before the key): 503 with the hint, nothing written.
    let mut admin = world.db.connect_admin().await?;
    sqlx::query("DELETE FROM install_settings WHERE key = 'oidc.state_key'")
        .execute(&mut admin)
        .await?;
    let keyless = world.begin(&provider.to_string(), json!({})).await?;
    assert_eq!(
        keyless.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        keyless.body
    );
    assert!(
        keyless.body["error"]["hint"]
            .as_str()
            .is_some_and(|h| h.contains("init --no-link"))
    );
    assert!(keyless.cookies.is_empty());
    assert!(world.begins(org).await?.is_empty());

    // The route's own count: the second try in the window still passes the limit, the third is 429.
    let second = world.begin(&provider.to_string(), json!({})).await?;
    assert_eq!(second.status, StatusCode::SERVICE_UNAVAILABLE);
    let third = world.begin(&provider.to_string(), json!({})).await?;
    assert_eq!(
        third.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        third.body
    );
    assert!(third.cookies.is_empty());
    // /auth/methods has no limit of its own: three calls under a peer limit of 2 all pass.
    for _ in 0..3 {
        assert_eq!(
            world
                .call("GET", "/api/v1/auth/methods", None)
                .await?
                .status,
            StatusCode::OK
        );
    }
    Ok(())
}

/// The callback's own per-peer count: past it the answer is `429`, before any check of `state`, and the cookie
/// is left as it is.
#[tokio::test]
async fn the_callback_past_the_peer_limit_is_429() -> TestResult {
    let window = Duration::from_secs(600);
    let world = World::limited(SignInLimits::new(
        Limit { tries: 2, window },
        Limit { tries: 10, window },
    ))
    .await?;
    let org = world.organization().await?;
    let provider = world.provider(org, "Okta", ISSUER, true).await?.to_string();
    for _ in 0..2 {
        let refused = world
            .callback(&provider, "code=c&state=forged", Some("x"))
            .await?;
        assert_eq!(refused.status, StatusCode::SEE_OTHER, "{}", refused.body);
    }
    let third = world
        .callback(&provider, "code=c&state=forged", Some("x"))
        .await?;
    assert_eq!(
        third.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        third.body
    );
    assert!(third.cookies.is_empty());
    Ok(())
}

/// The `Set-Cookie` values of a callback: the OIDC cookie cleared, and whether a session was set (and its stage).
fn cleared_and_session(answer: &Answer) -> (bool, Option<String>) {
    let cleared = answer
        .cookies
        .iter()
        .any(|c| c.starts_with("__Host-krishiv_oidc=;") && c.ends_with("Max-Age=0"));
    let session = answer
        .cookies
        .iter()
        .find(|c| c.contains("krishiv_session="))
        .cloned();
    (cleared, session)
}

#[tokio::test]
async fn a_verified_email_binds_the_pending_person_and_signs_them_in() -> TestResult {
    let world = World::new().await?;
    let org = world.organization().await?;
    let provider = world.provider(org, "Okta", ISSUER, true).await?.to_string();
    let bo = world.pending(org, "Bo Lee", "Bo@Example.com").await?;

    let begun = world
        .begun(&provider, json!({"next": "/w/default"}))
        .await?;
    world.answer(Ok(id_claims(
        "sub-bo",
        &begun.nonce,
        Some("bo@example.COM"),
        Some(true),
    )))?;
    let query = format!("code=c-1&state={}&iss=x&session_state=y", begun.state);
    let done = world
        .callback(&provider, &query, Some(&begun.cookie))
        .await?;
    assert_eq!(done.status, StatusCode::SEE_OTHER, "{}", done.body);
    assert_eq!(done.location.as_deref(), Some("/w/default"));
    let (cleared, session) = cleared_and_session(&done);
    assert!(cleared, "{:?}", done.cookies);
    let session = session.ok_or("no session cookie")?;
    // A full session (section 6a rule 4: an OIDC sign-in is never `enrol`): the cookie carries no stage, the row
    // does.
    assert!(session.contains("krishiv_session="), "{session}");
    let mut tx = world.db.store.organization(org).await?;
    let stages: Vec<String> =
        sqlx::query_scalar("SELECT stage FROM sessions WHERE principal_id = $1")
            .bind(bo)
            .fetch_all(&mut *tx)
            .await?;
    tx.commit().await?;
    assert_eq!(stages, ["full"]);
    // The token exchange sent the cookie's value as the verifier, the code and the same redirect address.
    let redeemed = world
        .fake
        .redeemed
        .lock()
        .map_err(|e| e.to_string())?
        .clone();
    assert_eq!(
        redeemed,
        [Redeemed {
            issuer: ISSUER.to_owned(),
            client_secret_ref: "env:OIDC".to_owned(),
            code: "c-1".to_owned(),
            redirect_uri: format!(
                "https://krishiv.example.com/api/v1/auth/oidc/{provider}/callback"
            ),
            code_verifier: begun.cookie.clone(),
        }]
    );
    // Bound: active, the subject written, the invitation code used.
    assert_eq!(
        world.person(org, bo).await?,
        ("active".to_owned(), false, vec!["sub-bo".to_owned()])
    );
    let records = world.sign_ins(org).await?;
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].0, "allowed");
    assert_eq!(records[0].2, Some(PersonId::from_uuid(bo).to_string()));
    assert_eq!(
        records[0].3,
        Some(json!({"method": "oidc", "state": "signed_in", "bound": "true"}))
    );

    // A changed email at the provider changes nothing: the subject signs Bo in, to `/` without a `next`.
    let again = world.begun(&provider, json!({})).await?;
    world.answer(Ok(id_claims(
        "sub-bo",
        &again.nonce,
        Some("bo@elsewhere.example"),
        Some(false),
    )))?;
    let done = world
        .callback(
            &provider,
            &format!("code=c-2&state={}", again.state),
            Some(&again.cookie),
        )
        .await?;
    assert_eq!(done.location.as_deref(), Some("/"));
    assert!(cleared_and_session(&done).1.is_some());
    let records = world.sign_ins(org).await?;
    assert_eq!(
        records[1].3,
        Some(json!({"method": "oidc", "state": "signed_in", "bound": "false"}))
    );
    Ok(())
}

#[tokio::test]
async fn rule_three_binds_only_a_verified_unbound_pending_person() -> TestResult {
    let world = World::new().await?;
    let org = world.organization().await?;
    let provider_id = world.provider(org, "Okta", ISSUER, true).await?;
    let provider = provider_id.to_string();
    let cy = world.pending(org, "Cy Das", "cy@example.com").await?;

    let sign_in = async |subject: &str, email: Option<&str>, verified: Option<bool>| {
        let begun = world.begun(&provider, json!({})).await?;
        world.answer(Ok(id_claims(subject, &begun.nonce, email, verified)))?;
        world
            .callback(
                &provider,
                &format!("code=c&state={}", begun.state),
                Some(&begun.cookie),
            )
            .await
    };

    // `email_verified: false`, absent, and no email at all: not bound, and told `not_added`.
    for (email, verified) in [
        (Some("cy@example.com"), Some(false)),
        (Some("cy@example.com"), None),
        (None, Some(true)),
    ] {
        let done = sign_in("sub-cy", email, verified).await?;
        assert_eq!(
            done.location.as_deref(),
            Some(NOT_ADDED),
            "{email:?} {verified:?}"
        );
        let (cleared, session) = cleared_and_session(&done);
        assert!(cleared && session.is_none());
    }
    // An address nobody was added with.
    let done = sign_in("sub-zed", Some("zed@example.com"), Some(true)).await?;
    assert_eq!(done.location.as_deref(), Some(NOT_ADDED));
    assert_eq!(world.person(org, cy).await?.0, "pending");

    // The provider owns its domains: an explicit `email_verified: false` still binds nobody (F 19), an absent
    // one binds.
    let mut admin = world.db.connect_admin().await?;
    sqlx::query("UPDATE oidc_providers SET owns_email_domains = true WHERE id = $1")
        .bind(provider_id.as_uuid())
        .execute(&mut admin)
        .await?;
    let done = sign_in("sub-cy", Some("cy@example.com"), Some(false)).await?;
    assert_eq!(done.location.as_deref(), Some(NOT_ADDED));
    assert_eq!(world.person(org, cy).await?.0, "pending");
    let done = sign_in("sub-cy", Some("CY@example.com"), None).await?;
    assert_eq!(done.location.as_deref(), Some("/"));
    assert_eq!(world.person(org, cy).await?.2, ["sub-cy"]);

    // A second subject with the same email is refused (F 19), and binds nothing.
    let done = sign_in("sub-cy-2", Some("cy@example.com"), Some(true)).await?;
    assert_eq!(done.location.as_deref(), Some(NOT_ADDED));
    assert_eq!(world.person(org, cy).await?.2, ["sub-cy"]);

    // A deactivated person's subject reads exactly as an unknown one.
    world.set_state(org, cy, "deactivated").await?;
    let done = sign_in("sub-cy", Some("cy@example.com"), Some(true)).await?;
    assert_eq!(done.location.as_deref(), Some(NOT_ADDED));
    assert!(cleared_and_session(&done).1.is_none());

    let reasons: Vec<_> = world
        .sign_ins(org)
        .await?
        .into_iter()
        .map(|(outcome, reason, principal, _)| (outcome, reason, principal.is_some()))
        .collect();
    let denied = |r: &str| ("denied".to_owned(), Some(r.to_owned()), false);
    assert_eq!(
        reasons,
        [
            denied("not_added"),
            denied("not_added"),
            denied("not_added"),
            denied("not_added"),
            denied("not_added"),
            ("allowed".to_owned(), None, true),
            denied("not_added"),
            denied("deactivated"),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_callback_is_tied_to_the_browser_and_checks_state_and_token() -> TestResult {
    let world = World::new().await?;
    // The cap of 10 records below is per minute; the world pins the denial clock, so the refusals share one.
    let org = world.organization().await?;
    let provider_id = world.provider(org, "Okta", ISSUER, true).await?;
    let provider = provider_id.to_string();
    let other = world
        .provider(org, "Entra", "https://login.example.net/t", true)
        .await?
        .to_string();
    let dee = world.pending(org, "Dee", "dee@example.com").await?;
    let begun = world.begun(&provider, json!({"next": "/w/x"})).await?;
    let good = id_claims("sub-dee", &begun.nonce, Some("dee@example.com"), Some(true));
    world.answer(Ok(good.clone()))?;
    let query = format!("code=c&state={}", begun.state);

    // Each refusal before the token: no cookie, another browser's cookie, no or a forged `state`, the path of
    // another provider, the provider's `error`, no `code`.
    let key = world.db.store.oidc_state_key().await?.ok_or("no key")?;
    let claims = open_state(&key, &begun.state, 0).ok_or("state opens")?;
    let signed = |change: &dyn Fn(&mut StateClaims)| -> Result<String, Box<dyn Error>> {
        let mut c = claims.clone();
        change(&mut c);
        Ok(sign_state(&key, &c)?)
    };
    let tampered = format!("{}x", begun.state);
    let cases: Vec<(String, String, Option<String>, &str)> = vec![
        (provider.clone(), query.clone(), None, "cookie_mismatch"),
        (
            provider.clone(),
            query.clone(),
            Some("another-browser".to_owned()),
            "cookie_mismatch",
        ),
        (
            provider.clone(),
            "code=c".to_owned(),
            Some(begun.cookie.clone()),
            "state_invalid",
        ),
        (
            provider.clone(),
            format!("code=c&state={tampered}"),
            Some(begun.cookie.clone()),
            "state_invalid",
        ),
        (
            other.clone(),
            query.clone(),
            Some(begun.cookie.clone()),
            "state_provider",
        ),
        (
            provider.clone(),
            format!("error=access_denied&state={}", begun.state),
            Some(begun.cookie.clone()),
            "provider_error",
        ),
        (
            provider.clone(),
            format!("state={}", begun.state),
            Some(begun.cookie.clone()),
            "no_code",
        ),
        // Signed by the install's own key (a reader of `install_settings` can): nothing in it is taken on the MAC.
        (
            provider.clone(),
            format!(
                "code=c&state={}",
                signed(&|c| c.org_id = Uuid::new_v4().to_string())?
            ),
            Some(begun.cookie.clone()),
            "state_organization",
        ),
        (
            provider.clone(),
            format!(
                "code=c&state={}",
                signed(&|c| c.provider_id = Uuid::new_v4().to_string())?
            ),
            Some(begun.cookie.clone()),
            "state_provider",
        ),
        (
            provider.clone(),
            format!(
                "code=c&state={}",
                signed(&|c| c.next = Some("//evil.example".to_owned()))?
            ),
            Some(begun.cookie.clone()),
            "next_refused",
        ),
        (
            provider.clone(),
            format!("code=c&state={}", signed(&|c| c.expires = 1)?),
            Some(begun.cookie.clone()),
            "state_invalid",
        ),
    ];
    for (path, query, cookie, reason) in &cases {
        let done = world.callback(path, query, cookie.as_deref()).await?;
        assert_eq!(
            done.status,
            StatusCode::SEE_OTHER,
            "{reason}: {}",
            done.body
        );
        assert_eq!(done.location.as_deref(), Some(START_AGAIN), "{reason}");
        let (cleared, session) = cleared_and_session(&done);
        assert!(cleared && session.is_none(), "{reason}");
    }
    assert!(
        world
            .fake
            .redeemed
            .lock()
            .map_err(|e| e.to_string())?
            .is_empty()
    );

    // After the token: another issuer, another nonce, no nonce; the provider unreachable; a token the client
    // refuses (a bad signature, another client's), which is no outage.
    let mut token_cases: Vec<(Result<IdClaims, OidcClientError>, &str, &str)> = Vec::new();
    let mut wrong_issuer = good.clone();
    wrong_issuer.issuer = "https://acme.okta.com/".to_owned();
    token_cases.push((Ok(wrong_issuer), START_AGAIN, "issuer_mismatch"));
    let mut wrong_nonce = good.clone();
    wrong_nonce.nonce = Some("another".to_owned());
    token_cases.push((Ok(wrong_nonce), START_AGAIN, "nonce_mismatch"));
    let mut no_nonce = good.clone();
    no_nonce.nonce = None;
    token_cases.push((Ok(no_nonce), START_AGAIN, "nonce_mismatch"));
    token_cases.push((
        Err(OidcClientError::Unreachable("down".to_owned())),
        UNAVAILABLE,
        "provider_unreachable",
    ));
    token_cases.push((
        Err(OidcClientError::Refused("signature".to_owned())),
        START_AGAIN,
        "token_refused",
    ));
    for (answer, location, reason) in token_cases.iter().cloned() {
        world.answer(answer)?;
        let done = world
            .callback(&provider, &query, Some(&begun.cookie))
            .await?;
        assert_eq!(done.location.as_deref(), Some(location), "{reason}");
        assert!(cleared_and_session(&done).1.is_none(), "{reason}");
    }
    // The client's error behind `unavailable` and `token_refused` is logged with the `303`, never sent.
    let logged: Vec<(u16, &str, String)> = world
        .lines
        .lock()
        .map_err(|e| e.to_string())?
        .iter()
        .map(|l| (l.status, l.code, l.cause.as_str().to_owned()))
        .collect();
    assert_eq!(
        logged,
        [
            (
                303,
                "provider_unreachable",
                "the provider cannot be reached: <text, 4 bytes>".to_owned()
            ),
            (
                303,
                "token_refused",
                "the provider's answer is refused: <text, 9 bytes>".to_owned()
            ),
        ]
    );
    assert_eq!(world.person(org, dee).await?.0, "pending");

    // A disabled provider, after `:begin`.
    world.answer(Ok(good.clone()))?;
    let mut admin = world.db.connect_admin().await?;
    sqlx::query("UPDATE oidc_providers SET enabled = false WHERE id = $1")
        .bind(provider_id.as_uuid())
        .execute(&mut admin)
        .await?;
    let done = world
        .callback(&provider, &query, Some(&begun.cookie))
        .await?;
    assert_eq!(done.location.as_deref(), Some(START_AGAIN));
    sqlx::query("UPDATE oidc_providers SET enabled = true WHERE id = $1")
        .bind(provider_id.as_uuid())
        .execute(&mut admin)
        .await?;

    // The right cookie, `state` and token: signed in, to the `next` of `:begin`.
    let done = world
        .callback(&provider, &query, Some(&begun.cookie))
        .await?;
    assert_eq!(done.location.as_deref(), Some("/w/x"));
    assert_eq!(world.person(org, dee).await?.0, "active");

    let mut expected: Vec<String> = cases.iter().map(|c| c.3.to_owned()).collect();
    expected.extend(token_cases.iter().map(|c| c.2.to_owned()));
    expected.push("provider_disabled".to_owned());
    let reasons: Vec<String> = world
        .sign_ins(org)
        .await?
        .into_iter()
        .filter_map(|(_, reason, _, _)| reason)
        .collect();
    // Section 5.4 counts the refusals of one source address under one key: the first 10 are written, the rest only
    // counted (the name tried is not known before the token).
    assert_eq!(reasons, expected[..10]);
    assert_eq!(expected.len(), 17);

    // A malformed provider id is 404, as at `:begin`; a well-formed one the `state` does not name is refused.
    let malformed = world.callback("nope", &query, Some(&begun.cookie)).await?;
    assert_eq!(malformed.status, StatusCode::NOT_FOUND);
    let unknown = world
        .callback(
            &OidcProviderId::from_uuid(Uuid::new_v4()).to_string(),
            &query,
            Some(&begun.cookie),
        )
        .await?;
    assert_eq!(unknown.location.as_deref(), Some(START_AGAIN));
    Ok(())
}

/// A sign-in through the provider ends the person's open reset link and the `enrol` session it opened; a callback
/// refused because the person is deactivated ends neither.
#[tokio::test]
async fn a_sign_in_of_a_bound_person_ends_an_open_reset_link() -> TestResult {
    let world = World::new().await?;
    let org = world.organization().await?;
    let provider = world.provider(org, "Okta", ISSUER, true).await?.to_string();
    let bo = world.pending(org, "Bo Lee", "bo@example.com").await?;
    let sign_in = async || -> Result<Answer, Box<dyn Error>> {
        let begun = world.begun(&provider, json!({})).await?;
        world.answer(Ok(id_claims(
            "sub-bo",
            &begun.nonce,
            Some("bo@example.com"),
            Some(true),
        )))?;
        let query = format!("code=c&state={}", begun.state);
        world.callback(&provider, &query, Some(&begun.cookie)).await
    };
    let stages = async || -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = world.db.store.organization(org).await?;
        let stages =
            sqlx::query_scalar("SELECT stage FROM sessions WHERE principal_id = $1 ORDER BY stage")
                .bind(bo)
                .fetch_all(&mut *tx)
                .await?;
        tx.rollback().await?;
        Ok(stages)
    };
    assert_eq!(sign_in().await?.location.as_deref(), Some("/"));

    // An admin's reset: the sessions end and a code is live.
    let text = krishiv_platform_types::OrgId::from_uuid(org).to_string();
    let code = format!(
        "kinv_{}_{}",
        text.strip_prefix("org_").ok_or("no prefix")?,
        "a".repeat(52)
    );
    let mut admin = world.db.connect_admin().await?;
    sqlx::query("DELETE FROM sessions WHERE principal_id = $1")
        .bind(bo)
        .execute(&mut admin)
        .await?;
    sqlx::query(
        "INSERT INTO invitations (org_id, hash, kind, principal_id, invited_by, expires_at) \
         VALUES ($1, $2, 'reset', $3, $3, now() + interval '7 days')",
    )
    .bind(org)
    .bind(krishiv_platform_identity::invitation::hash(&code).as_slice())
    .bind(bo)
    .execute(&mut admin)
    .await?;
    // With passkeys only, the link opens an `enrol` session and stays live until the passkey is registered.
    world.setting(org, "passkey_only").await?;
    let page = format!("/api/v1/auth/invitations/{code}");
    let accept = format!("{page}:accept");
    let opened = world.call("POST", &accept, None).await?;
    assert_eq!(opened.status, StatusCode::OK, "{}", opened.body);
    assert_eq!(stages().await?, ["enrol"]);

    world.set_state(org, bo, "deactivated").await?;
    assert_eq!(
        sign_in().await?.location.as_deref(),
        Some("/login?error=not_added")
    );
    world.set_state(org, bo, "active").await?;
    assert_eq!(world.call("GET", &page, None).await?.status, StatusCode::OK);
    assert_eq!(stages().await?, ["enrol"]);

    assert_eq!(sign_in().await?.location.as_deref(), Some("/"));
    assert_eq!(stages().await?, ["full"]);
    for (method, uri) in [("GET", &page), ("POST", &accept)] {
        let gone = world.call(method, uri, None).await?;
        assert_eq!(gone.status, StatusCode::NOT_FOUND, "{method} {}", gone.body);
        assert!(gone.cookies.is_empty());
    }
    Ok(())
}

/// The same new subject in two callbacks at once (one person finishing the first sign-in in two browsers): the
/// first binds; the second waits on the pending row's lock, finds the person no longer `pending` and, reading the
/// subject again, signs the person in rather than answering `not_added`.
#[tokio::test]
async fn the_same_new_subject_in_two_callbacks_binds_once_and_signs_in_both() -> TestResult {
    let world = World::new().await?;
    let org = world.organization().await?;
    let provider_id = world.provider(org, "Okta", ISSUER, true).await?;
    let ann = world.pending(org, "Ann Roe", "ann@example.com").await?;
    let mut tx = world.db.store.organization(org).await?;
    let provider = oidc_provider::get(&mut tx, org, provider_id)
        .await?
        .ok_or("no provider")?;
    tx.commit().await?;
    let claims = id_claims("sub-ann", "n", Some("ann@example.com"), Some(true));

    // The first callback binds and holds its transaction open.
    let mut first = world.db.store.organization(org).await?;
    let bound = bind(&mut first, org, &provider, &claims).await?;
    assert_eq!(
        bound,
        Ok(Signed {
            principal_id: ann,
            bound: true
        })
    );
    // The second starts meanwhile and waits on the pending row's lock.
    let store = world.db.store.clone();
    let (p2, c2) = (provider.clone(), claims.clone());
    let second = tokio::spawn(async move {
        let mut tx = store.organization(org).await?;
        let answer = bind(&mut tx, org, &p2, &c2).await?;
        tx.commit().await?;
        Ok::<_, Box<dyn Error + Send + Sync>>(answer)
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second bind did not wait on the lock"
    );
    first.commit().await?;
    let answer = second.await?.map_err(|e| e.to_string())?;
    assert_eq!(
        answer,
        Ok(Signed {
            principal_id: ann,
            bound: false
        })
    );
    assert_eq!(world.person(org, ann).await?.0, "active");
    Ok(())
}

#[tokio::test]
async fn two_subjects_with_one_address_at_once_bind_the_first_only() -> TestResult {
    let world = World::new().await?;
    let org = world.organization().await?;
    let provider_id = world.provider(org, "Okta", ISSUER, true).await?;
    let ann = world.pending(org, "Ann Roe", "ann@example.com").await?;
    let mut tx = world.db.store.organization(org).await?;
    let provider = oidc_provider::get(&mut tx, org, provider_id)
        .await?
        .ok_or("no provider")?;
    tx.commit().await?;

    // The first subject binds and holds its transaction open.
    let mut first = world.db.store.organization(org).await?;
    let a = id_claims("sub-a", "n", Some("ann@example.com"), Some(true));
    assert_eq!(
        bind(&mut first, org, &provider, &a).await?,
        Ok(Signed {
            principal_id: ann,
            bound: true
        })
    );
    // A second subject with the same address starts meanwhile and waits on the pending row's lock.
    let store = world.db.store.clone();
    let p2 = provider.clone();
    let b = id_claims("sub-b", "n", Some("ann@example.com"), Some(true));
    let second = tokio::spawn(async move {
        let mut tx = store.organization(org).await?;
        let answer = bind(&mut tx, org, &p2, &b).await?;
        tx.commit().await?;
        Ok::<_, Box<dyn Error + Send + Sync>>(answer)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second bind did not wait on the lock"
    );
    first.commit().await?;
    let answer = second.await?.map_err(|e| e.to_string())?;
    assert_eq!(answer, Err(Refusal::NotAdded));
    assert_eq!(world.person(org, ann).await?.2, ["sub-a"]);
    Ok(())
}

/// `oidc_only`: the accept sends the person to the provider with the state cookie, and the code stays live for the
/// sign-in there to use up.
#[tokio::test]
async fn an_accept_under_oidc_only_answers_the_providers_address() -> TestResult {
    let world = World::new().await?;
    let org = world.organization().await?;
    world.setting(org, "oidc_only").await?;
    let bo = world.pending(org, "Bo Li", "bo@example.com").await?;
    let text = krishiv_platform_types::OrgId::from_uuid(org).to_string();
    let code = format!(
        "kinv_{}_{}",
        text.strip_prefix("org_").ok_or("no prefix")?,
        "a".repeat(52)
    );
    let mut admin = world.db.connect_admin().await?;
    sqlx::query("UPDATE invitations SET hash = $2 WHERE principal_id = $1")
        .bind(bo)
        .bind(krishiv_platform_identity::invitation::hash(&code).as_slice())
        .execute(&mut admin)
        .await?;
    let uri = format!("/api/v1/auth/invitations/{code}:accept");

    // Before an admin switches a provider on there is nowhere to send the person.
    let none = world.call("POST", &uri, None).await?;
    assert_eq!(
        none.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        none.body
    );
    assert!(none.cookies.is_empty());

    world.provider(org, "Okta", ISSUER, true).await?;
    let password = world
        .call(
            "POST",
            &uri,
            Some(json!({"password": "correct horse battery"})),
        )
        .await?;
    assert_eq!(
        password.status,
        StatusCode::BAD_REQUEST,
        "{}",
        password.body
    );

    let answer = world.call("POST", &uri, None).await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert!(answer.body.get("state").is_none(), "{}", answer.body);
    let url = answer.body["authorization_url"]
        .as_str()
        .ok_or("no authorization_url")?;
    assert!(
        url.starts_with("https://idp.example.com/authorize?"),
        "{url}"
    );
    assert!(param(url, "state").is_some());
    assert_eq!(answer.cookies.len(), 1);

    let (state, live): (String, bool) = sqlx::query_as(
        "SELECT p.state, i.used_at IS NULL FROM principals p \
         JOIN invitations i ON i.org_id = p.org_id AND i.principal_id = p.id WHERE p.id = $1",
    )
    .bind(bo)
    .fetch_one(&mut admin)
    .await?;
    assert_eq!((state.as_str(), live), ("pending", true));
    let records: Vec<Option<Value>> =
        sqlx::query_scalar("SELECT details FROM org_audit_records WHERE action = 'person.accept'")
            .fetch_all(&mut admin)
            .await?;
    assert_eq!(
        records,
        [Some(
            json!({"purpose": "invite", "method": "oidc", "state": "redirect"})
        )]
    );
    Ok(())
}
