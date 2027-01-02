// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The passkey routes over HTTP (section 6a rules 2 to 5; ID1-2b's passkey half): registration from the setup
//! link's restricted session, which becomes full; a passkey alone; the passkey as the second step after a
//! password, with the step's cookie; a refused finish answers the failed sign-in after its `denied` record; a
//! token cannot register; an install with no relying party answers `503` and offers no passkey; before setup both
//! `/auth/` routes answer the failed sign-in; `oidc_only` records its refused finish; a refused second step counts
//! a try (the fifth ends it and clears the cookie); a passkey alone signs in while a step's cookie is held; a
//! registration uses up the person's invitation. Through the frame against a migrated database; needs
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`.
//!
//! The authenticator is the one of `tests/passkey.rs` (P-256, attestation `none`, written from WebAuthn's byte
//! layouts).

use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::http::{HeaderValue, Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use krishiv_platform_api::{ApiRouter, CSRF_HEADER, FrameConfig, Listener, RouteTable};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::credential::passkey::Party;
use krishiv_platform_identity::own::{self, OwnPrincipal, SESSION_REQUIRED};
use krishiv_platform_identity::passkey_routes;
use krishiv_platform_identity::recovery_routes;
use krishiv_platform_identity::routes::{self, AuthApi};
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::sign_in::STEP_COOKIE;
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const PASSWORD: &str = "a long enough password";
const RP_ID: &str = "krishiv.example";
const CONSOLE: &str = "https://krishiv.example";

/// A software authenticator holding one P-256 key.
struct Authenticator {
    key: SigningKey,
    credential_id: Vec<u8>,
    counter: u32,
    user_handle: Vec<u8>,
}

impl Authenticator {
    fn new(seed: u8) -> Result<Self, Box<dyn Error>> {
        let mut scalar = [0x11_u8; 32];
        scalar[31] = seed;
        Ok(Self {
            key: SigningKey::from_slice(&scalar)?,
            credential_id: vec![seed; 16],
            counter: 0,
            user_handle: Vec::new(),
        })
    }

    fn client_data(kind: &str, options: &Value) -> Result<Vec<u8>, Box<dyn Error>> {
        let challenge = options["publicKey"]["challenge"]
            .as_str()
            .ok_or("no challenge")?;
        Ok(serde_json::to_vec(&json!({
            "type": kind,
            "challenge": challenge,
            "origin": CONSOLE,
            "crossOrigin": false,
        }))?)
    }

    /// Flags user present and verified, and attested data when registering.
    fn auth_data(&self, attested: bool) -> Vec<u8> {
        let mut data = Sha256::digest(RP_ID.as_bytes()).to_vec();
        data.push(if attested { 0x45 } else { 0x05 });
        data.extend_from_slice(&self.counter.to_be_bytes());
        if attested {
            data.extend_from_slice(&[0; 16]); // AAGUID
            let len = u16::try_from(self.credential_id.len()).unwrap_or(u16::MAX);
            data.extend_from_slice(&len.to_be_bytes());
            data.extend_from_slice(&self.credential_id);
            let point = self.key.verifying_key().to_sec1_bytes();
            data.extend_from_slice(&[0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20]);
            data.extend_from_slice(&point[1..33]);
            data.extend_from_slice(&[0x22, 0x58, 0x20]);
            data.extend_from_slice(&point[33..65]);
        }
        data
    }

    /// `navigator.credentials.create`'s answer to a `:begin`'s body.
    fn register(&mut self, begin: &Value) -> Result<Value, Box<dyn Error>> {
        let options = &begin["options"];
        self.user_handle = B64
            .decode(
                options["publicKey"]["user"]["id"]
                    .as_str()
                    .ok_or("no user id")?,
            )
            .map_err(|e| e.to_string())?;
        self.counter = 1;
        let auth_data = self.auth_data(true);
        let mut attestation = vec![0xa3];
        attestation.extend_from_slice(b"\x63fmt\x64none\x67attStmt\xa0\x68authData");
        attestation.push(0x58);
        attestation.push(u8::try_from(auth_data.len())?);
        attestation.extend_from_slice(&auth_data);
        let id = B64.encode(&self.credential_id);
        Ok(json!({
            "id": id,
            "rawId": id,
            "type": "public-key",
            "response": {
                "attestationObject": B64.encode(attestation),
                "clientDataJSON": B64.encode(Self::client_data("webauthn.create", options)?),
            },
            "clientExtensionResults": {},
        }))
    }

    /// `navigator.credentials.get`'s answer to a `:begin`'s body.
    fn assert(&mut self, begin: &Value) -> Result<Value, Box<dyn Error>> {
        self.counter += 1;
        let auth_data = self.auth_data(false);
        let client_data = Self::client_data("webauthn.get", &begin["options"])?;
        let mut signed = auth_data.clone();
        signed.extend_from_slice(&Sha256::digest(&client_data));
        let signature: Signature = self.key.sign(&signed);
        let id = B64.encode(&self.credential_id);
        Ok(json!({
            "id": id,
            "rawId": id,
            "type": "public-key",
            "response": {
                "authenticatorData": B64.encode(auth_data),
                "clientDataJSON": B64.encode(client_data),
                "signature": B64.encode(signature.to_der().as_bytes()),
                "userHandle": B64.encode(&self.user_handle),
            },
        }))
    }
}

/// The routes of [`routes`], [`own`] and [`passkey_routes`] behind the authentication layer, with a relying party
/// when `passkeys`.
fn app(db: &TestDb, passkeys: bool) -> Result<Router, Box<dyn Error>> {
    let mut api = AuthApi::new(db.store.clone(), RP_ID, "0.1.0");
    if passkeys {
        api = api.with_passkeys(Party::new(RP_ID, CONSOLE, "Krishiv")?);
    }
    let mut entries = routes::entries();
    entries.extend(own::entries());
    entries.extend(passkey_routes::entries());
    entries.extend(recovery_routes::entries());
    let table = RouteTable::new(entries).map_err(|p| format!("the table is valid: {p:?}"))?;
    let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
        .access(Arc::new(OwnPrincipal))
        .authenticate(axum::middleware::from_fn_with_state(
            api.clone(),
            authenticate,
        ));
    let router = passkey_routes::mount(own::mount(routes::mount(router)?)?)?;
    Ok(recovery_routes::mount(router)?.finish(
        api,
        FrameConfig {
            allowed_origins: vec![HeaderValue::from_static(CONSOLE)],
            ..FrameConfig::default()
        },
    )?)
}

struct World {
    db: TestDb,
    app: Router,
    org: Uuid,
    person: Uuid,
    /// The setup link's restricted (`enrol`) session.
    enrol_cookie: String,
}

/// One answer: status, `Set-Cookie` values, body.
struct Answer {
    status: StatusCode,
    cookies: Vec<String>,
    body: Value,
}

impl Answer {
    /// The value a `Set-Cookie` of the answer gives `name`.
    fn cookie(&self, name: &str) -> Option<&str> {
        self.cookies.iter().find_map(|c| {
            c.split(';')
                .next()
                .and_then(|pair| pair.strip_prefix(name))
                .and_then(|rest| rest.strip_prefix('='))
        })
    }
}

impl World {
    /// The routes of [`routes`], [`own`] and [`passkey_routes`] behind the authentication layer (with a relying
    /// party when `passkeys`), and an organization whose first person redeemed the setup link.
    async fn new(passkeys: bool) -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let app = app(&db, passkeys)?;

        let mut tx = db.store.cross_organization().await?;
        let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
        let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
        tx.commit().await?;
        let mut made = redeem(
            &db.store,
            &SetupRequest {
                code: &link.secret,
                organization: Some("Acme"),
                name: "Asha Rao",
                email: "asha@example.com",
                password: PASSWORD,
            },
        )
        .await?;
        let enrol = session::open(
            &mut made.tx,
            made.org_id,
            made.principal_id,
            Stage::Enrol,
            &Origin::default(),
        )
        .await?;
        let (org, person) = (made.org_id, made.principal_id);
        made.tx.commit().await?;
        Ok(Self {
            db,
            app,
            org,
            person,
            enrol_cookie: enrol.text.expose().to_owned(),
        })
    }

    /// `POST uri` with `cookie` (the whole `Cookie` header) and `body`, from the console's origin.
    async fn post(
        &self,
        uri: &str,
        cookie: Option<&str>,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        self.post_from(None, uri, cookie, bearer, body).await
    }

    /// [`World::post`] from the peer address `peer` (none: the request carries no address, and a refusal is
    /// written without being counted).
    async fn post_from(
        &self,
        peer: Option<SocketAddr>,
        uri: &str,
        cookie: Option<&str>,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut request = Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::USER_AGENT, "passkey-test/1")
            .header(header::ORIGIN, CONSOLE)
            .header(CSRF_HEADER, "1");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        if let Some(text) = bearer {
            request = request.header(header::AUTHORIZATION, format!("Bearer {text}"));
        }
        if let Some(peer) = peer {
            request = request.extension(ConnectInfo(peer));
        }
        let body = match body {
            Some(v) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let response = self.app.clone().oneshot(request.body(body)?).await?;
        let status = response.status();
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
        })
    }

    /// Registers `authenticator`'s passkey from the session `session_text`; the finish's answer.
    async fn register(
        &self,
        session_text: &str,
        authenticator: &mut Authenticator,
    ) -> Result<Answer, Box<dyn Error>> {
        let cookie = format!("{}={session_text}", session::COOKIE);
        let begin = self
            .post(
                "/api/v1/me/credentials/passkey:begin",
                Some(&cookie),
                None,
                None,
            )
            .await?;
        assert_eq!(begin.status, StatusCode::OK, "{}", begin.body);
        let credential = authenticator.register(&begin.body)?;
        self.post(
            "/api/v1/me/credentials/passkey:finish",
            Some(&cookie),
            None,
            Some(json!({
                "challenge_id": begin.body["challenge_id"],
                "credential": credential,
                "name": "Laptop",
            })),
        )
        .await
    }

    /// `GET uri` with no cookie.
    async fn get(&self, uri: &str) -> Result<Answer, Box<dyn Error>> {
        let request = Request::builder()
            .method("GET")
            .uri(uri)
            .header(header::ORIGIN, CONSOLE)
            .body(Body::empty())?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok(Answer {
            status,
            cookies: Vec::new(),
            body,
        })
    }

    /// Sets the organization's `sign_in.methods`.
    async fn set_methods(&self, methods: &str) -> TestResult {
        let mut conn = self.db.connect_admin().await?;
        sqlx::query(
            "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', to_jsonb($2::text)::text) \
             ON CONFLICT (org_id, key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(self.org)
        .bind(methods)
        .execute(&mut conn)
        .await?;
        Ok(())
    }

    /// A password sign-in of the first person: the `Cookie` header of its live step.
    async fn step_cookie(&self) -> Result<String, Box<dyn Error>> {
        let password = self
            .post(
                "/api/v1/auth/password",
                None,
                None,
                Some(json!({"email": "asha@example.com", "password": PASSWORD})),
            )
            .await?;
        assert_eq!(password.status, StatusCode::OK, "{}", password.body);
        assert_eq!(password.body["state"], "second_step");
        let step = password.cookie(STEP_COOKIE).ok_or("no step cookie")?;
        Ok(format!("{STEP_COOKIE}={step}"))
    }

    /// `(outcome, reason_class, details)` of the organization's audit records with `action`, oldest first.
    async fn records(
        &self,
        action: &str,
    ) -> Result<Vec<(String, Option<String>, Option<Value>)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows = sqlx::query_as(
            "SELECT outcome, reason_class, details FROM org_audit_records WHERE action = $1 ORDER BY at, id",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }
}

fn class(body: &Value) -> Option<&str> {
    body.pointer("/error/class")
        .or_else(|| body.get("class"))
        .and_then(Value::as_str)
}

fn code(body: &Value) -> Option<&str> {
    body.pointer("/error/code")
        .or_else(|| body.get("code"))
        .and_then(Value::as_str)
}

/// The way back in when the only admin lost the passkey (docs/reference/install.md): `init --recover`'s link makes a
/// second admin with a password, a later password sign-in opens the enrolment, and the new passkey ends it.
#[tokio::test]
async fn a_recover_link_lets_a_second_admin_in_by_password_then_passkey() -> TestResult {
    let world = World::new(true).await?;
    let mut lost = Authenticator::new(1)?;
    let enrolled = world.register(&world.enrol_cookie, &mut lost).await?;
    assert_eq!(enrolled.status, StatusCode::CREATED, "{}", enrolled.body);

    let mut tx = world.db.store.cross_organization().await?;
    let link = mint_link(&mut tx, world.org, LinkKind::Recover).await?;
    tx.commit().await?;
    let redeemed = world
        .post(
            "/api/v1/auth/setup",
            None,
            None,
            Some(
                json!({"code": link.secret, "name": "Asha Rao", "email": "asha+2@example.com",
                        "password": PASSWORD}),
            ),
        )
        .await?;
    assert_eq!(redeemed.status, StatusCode::OK, "{}", redeemed.body);
    assert_eq!(redeemed.body["state"], "enrol", "{}", redeemed.body);

    // Another browser, with nothing of that answer.
    let password = world
        .post(
            "/api/v1/auth/password",
            None,
            None,
            Some(json!({"email": "asha+2@example.com", "password": PASSWORD})),
        )
        .await?;
    assert_eq!(password.status, StatusCode::OK, "{}", password.body);
    assert_eq!(password.body["state"], "enrol", "{}", password.body);
    let restricted = password
        .cookie(session::COOKIE)
        .ok_or("no enrolment session")?;
    let mut key = Authenticator::new(2)?;
    let finish = world.register(restricted, &mut key).await?;
    assert_eq!(finish.status, StatusCode::CREATED, "{}", finish.body);

    let begin = world
        .post("/api/v1/auth/passkey:begin", None, None, None)
        .await?;
    let signed_in = world
        .post(
            "/api/v1/auth/passkey:finish",
            None,
            None,
            Some(json!({"challenge_id": begin.body["challenge_id"],
                        "credential": key.assert(&begin.body)?})),
        )
        .await?;
    assert_eq!(signed_in.body, json!({"state": "signed_in"}));
    Ok(())
}

#[tokio::test]
async fn register_from_the_restricted_session_then_a_passkey_alone_signs_in() -> TestResult {
    let world = World::new(true).await?;
    let mut key = Authenticator::new(1)?;
    let enrolled = world.register(&world.enrol_cookie, &mut key).await?;
    assert_eq!(enrolled.status, StatusCode::CREATED, "{}", enrolled.body);
    assert_eq!(enrolled.body["credential"]["kind"], "passkey");
    assert_eq!(enrolled.body["credential"]["name"], "Laptop");
    assert_eq!(
        enrolled.body["recovery_codes"].as_array().map(Vec::len),
        Some(10)
    );
    // The restricted session became a full one: a new cookie, and the old text is no session any more.
    let full = enrolled
        .cookie(session::COOKIE)
        .ok_or("no session cookie")?;
    assert_ne!(full, world.enrol_cookie);
    let old = format!("{}={}", session::COOKIE, world.enrol_cookie);
    let again = world
        .post(
            "/api/v1/me/credentials/passkey:begin",
            Some(&old),
            None,
            None,
        )
        .await?;
    assert_eq!(again.status, StatusCode::UNAUTHORIZED, "{}", again.body);
    let records = world.records("credential.enrol").await?;
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].0, "allowed");
    assert_eq!(world.records("credential.passkey_begin").await?.len(), 1);
    // The person is told of it, once.
    let mut tx = world.db.store.organization(world.org).await?;
    let told = krishiv_platform_store::notices::list(&mut tx, world.person, None, 10).await?;
    tx.rollback().await?;
    let told: Vec<_> = told
        .iter()
        .map(|n| {
            (
                n.kind.as_str(),
                n.subject_kind.as_str(),
                n.subject_id.as_str(),
            )
        })
        .collect();
    let credential = enrolled.body["credential"]["id"].as_str().ok_or("an id")?;
    assert_eq!(told, [("credential.enrolled", "credential", credential)]);

    // A passkey alone: no cookie at all.
    let begin = world
        .post("/api/v1/auth/passkey:begin", None, None, None)
        .await?;
    assert_eq!(begin.status, StatusCode::OK, "{}", begin.body);
    let answer = key.assert(&begin.body)?;
    let finish = world
        .post(
            "/api/v1/auth/passkey:finish",
            None,
            None,
            Some(json!({"challenge_id": begin.body["challenge_id"], "credential": answer})),
        )
        .await?;
    assert_eq!(finish.status, StatusCode::OK, "{}", finish.body);
    assert_eq!(finish.body, json!({"state": "signed_in"}));
    let text = finish.cookie(session::COOKIE).ok_or("no session cookie")?;
    let mut tx = world.db.store.organization(world.org).await?;
    let live = session::find(&mut tx, text).await?.ok_or("no session")?;
    tx.rollback().await?;
    assert_eq!((live.principal_id, live.stage), (world.person, Stage::Full));
    let signed = world.records("session.sign_in").await?;
    assert_eq!(signed.len(), 1, "{signed:?}");
    assert_eq!(signed[0].0, "allowed");
    assert_eq!(
        signed[0].2,
        Some(json!({"method": "passkey", "state": "signed_in"}))
    );
    Ok(())
}

#[tokio::test]
async fn the_passkey_is_the_second_step_after_a_password() -> TestResult {
    let world = World::new(true).await?;
    let mut key = Authenticator::new(2)?;
    let enrolled = world.register(&world.enrol_cookie, &mut key).await?;
    assert_eq!(enrolled.status, StatusCode::CREATED, "{}", enrolled.body);

    let password = world
        .post(
            "/api/v1/auth/password",
            None,
            None,
            Some(json!({"email": "asha@example.com", "password": PASSWORD})),
        )
        .await?;
    assert_eq!(password.status, StatusCode::OK, "{}", password.body);
    assert_eq!(password.body["state"], "second_step");
    let step = password.cookie(STEP_COOKIE).ok_or("no step cookie")?;
    let cookie = format!("{STEP_COOKIE}={step}");

    let begin = world
        .post("/api/v1/auth/passkey:begin", Some(&cookie), None, None)
        .await?;
    assert_eq!(begin.status, StatusCode::OK, "{}", begin.body);
    let answer = key.assert(&begin.body)?;
    let finish = world
        .post(
            "/api/v1/auth/passkey:finish",
            Some(&cookie),
            None,
            Some(json!({"challenge_id": begin.body["challenge_id"], "credential": answer})),
        )
        .await?;
    assert_eq!(finish.status, StatusCode::OK, "{}", finish.body);
    assert_eq!(finish.body["state"], "signed_in");
    assert!(
        finish.cookie(session::COOKIE).is_some(),
        "{:?}",
        finish.cookies
    );
    // The step's cookie is cleared; the step itself is used up.
    assert_eq!(finish.cookie(STEP_COOKIE), Some(""), "{:?}", finish.cookies);
    let reused = world
        .post("/api/v1/auth/passkey:begin", Some(&cookie), None, None)
        .await?;
    assert_eq!(reused.status, StatusCode::UNAUTHORIZED, "{}", reused.body);
    Ok(())
}

#[tokio::test]
async fn a_refused_finish_answers_the_failed_sign_in_after_its_record() -> TestResult {
    let world = World::new(true).await?;
    let mut key = Authenticator::new(3)?;
    let enrolled = world.register(&world.enrol_cookie, &mut key).await?;
    assert_eq!(enrolled.status, StatusCode::CREATED, "{}", enrolled.body);

    let begin = world
        .post("/api/v1/auth/passkey:begin", None, None, None)
        .await?;
    let answer = key.assert(&begin.body)?;
    // Another challenge's id: no live ceremony has it.
    let finish = world
        .post(
            "/api/v1/auth/passkey:finish",
            None,
            None,
            Some(json!({"challenge_id": Uuid::new_v4().to_string(), "credential": answer})),
        )
        .await?;
    assert_eq!(finish.status, StatusCode::UNAUTHORIZED, "{}", finish.body);
    assert!(finish.cookie(session::COOKIE).is_none());
    let records = world.records("session.sign_in").await?;
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        (records[0].0.as_str(), records[0].1.as_deref()),
        ("denied", Some("unknown_ceremony"))
    );

    // A malformed answer spends its ceremony: the right answer after it is refused.
    let malformed = world
        .post(
            "/api/v1/auth/passkey:finish",
            None,
            None,
            Some(json!({"challenge_id": begin.body["challenge_id"], "credential": {"id": 1}})),
        )
        .await?;
    assert_eq!(
        malformed.status,
        StatusCode::BAD_REQUEST,
        "{}",
        malformed.body
    );
    let late = world
        .post(
            "/api/v1/auth/passkey:finish",
            None,
            None,
            Some(json!({"challenge_id": begin.body["challenge_id"], "credential": key.assert(&begin.body)?})),
        )
        .await?;
    assert_eq!(late.status, StatusCode::UNAUTHORIZED, "{}", late.body);
    Ok(())
}

#[tokio::test]
async fn a_token_cannot_register_a_passkey() -> TestResult {
    let world = World::new(true).await?;
    let mut key = Authenticator::new(4)?;
    let enrolled = world.register(&world.enrol_cookie, &mut key).await?;
    let full = enrolled
        .cookie(session::COOKIE)
        .ok_or("no session cookie")?
        .to_owned();
    let mut tx = world.db.store.organization(world.org).await?;
    let made = token::create(
        &mut tx,
        world.org,
        &NewRow {
            kind: TokenKind::Personal,
            principal_id: world.person,
            name: "script",
            scope: TokenScope::Write,
            expiry: Expiry::Longest,
            workspaces: &[],
        },
    )
    .await?
    .map_err(|r| format!("the token is made: {r:?}"))?;
    tx.commit().await?;
    for uri in [
        "/api/v1/me/credentials/passkey:begin",
        "/api/v1/me/credentials/passkey:finish",
    ] {
        let body = uri
            .ends_with("finish")
            .then(|| json!({"challenge_id": Uuid::new_v4().to_string(), "credential": {}}));
        let answer = world
            .post(uri, None, Some(made.text.expose()), body)
            .await?;
        assert_eq!(
            answer.status,
            StatusCode::FORBIDDEN,
            "{uri}: {}",
            answer.body
        );
        assert_eq!(
            class(&answer.body),
            Some(SESSION_REQUIRED),
            "{}",
            answer.body
        );
    }
    // A full session registers a second passkey: no recovery codes the second time, no new cookie.
    let mut second = Authenticator::new(5)?;
    let again = world.register(&full, &mut second).await?;
    assert_eq!(again.status, StatusCode::CREATED, "{}", again.body);
    assert_eq!(again.body["recovery_codes"], json!([]));
    assert!(
        again.cookie(session::COOKIE).is_none(),
        "{:?}",
        again.cookies
    );
    // The same authenticator again: its key is in the options' `excludeCredentials`, so the finish is refused.
    let mut same = Authenticator::new(5)?;
    let twice = world.register(&full, &mut same).await?;
    assert_eq!(twice.status, StatusCode::BAD_REQUEST, "{}", twice.body);
    assert_eq!(
        class(&twice.body),
        Some(passkey_routes::PASSKEY_REFUSED),
        "{}",
        twice.body
    );
    // The refused finish left one failed record, and its ceremony stays used up.
    let last = world.records("credential.enrol").await?.pop();
    assert_eq!(
        last,
        Some((
            "failed".to_owned(),
            Some(passkey_routes::PASSKEY_REFUSED.to_owned()),
            Some(json!({"kind": "passkey"})),
        ))
    );
    let mut tx = world.db.store.organization(world.org).await?;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM passkey_ceremonies")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    assert_eq!(left, 0, "ceremonies left to use again");
    Ok(())
}

#[tokio::test]
async fn an_install_without_a_relying_party_answers_unavailable() -> TestResult {
    let world = World::new(false).await?;
    let cookie = format!("{}={}", session::COOKIE, world.enrol_cookie);
    for (uri, cookie) in [
        ("/api/v1/auth/passkey:begin", None),
        (
            "/api/v1/me/credentials/passkey:begin",
            Some(cookie.as_str()),
        ),
    ] {
        let answer = world.post(uri, cookie, None, None).await?;
        assert_eq!(
            answer.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{uri}: {}",
            answer.body
        );
        assert_eq!(code(&answer.body), Some("unavailable"));
    }
    // The sign-in page offers no passkey button whose every press would be `503` (Fable e853aec2d finding 6).
    let methods = world.get("/api/v1/auth/methods").await?;
    assert_eq!(methods.status, StatusCode::OK, "{}", methods.body);
    assert_eq!(methods.body["passkey"], json!(false), "{}", methods.body);
    Ok(())
}

#[tokio::test]
async fn an_install_with_a_relying_party_offers_the_passkey() -> TestResult {
    let world = World::new(true).await?;
    let methods = world.get("/api/v1/auth/methods").await?;
    assert_eq!(methods.body["passkey"], json!(true), "{}", methods.body);
    Ok(())
}

#[tokio::test]
async fn before_setup_both_sign_in_routes_answer_the_failed_sign_in() -> TestResult {
    // `init` has run, the setup link is not redeemed: the organization has no row yet (Fable e853aec2d finding 1).
    let db = TestDb::new().await?;
    let app = app(&db, true)?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
    tx.commit().await?;
    let world = World {
        db,
        app,
        org: identity.org_id,
        person: Uuid::nil(),
        enrol_cookie: String::new(),
    };
    let install_rows = || async {
        let mut admin = world.db.connect_admin().await?;
        let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT action, outcome, reason_class FROM install_audit_records ORDER BY at, id",
        )
        .fetch_all(&mut admin)
        .await?;
        Ok::<_, Box<dyn Error>>(rows)
    };
    let begin = world
        .post("/api/v1/auth/passkey:begin", None, None, None)
        .await?;
    assert_eq!(begin.status, StatusCode::UNAUTHORIZED, "{}", begin.body);
    assert!(install_rows().await?.is_empty());
    let finish = world
        .post(
            "/api/v1/auth/passkey:finish",
            None,
            None,
            Some(json!({"challenge_id": Uuid::new_v4().to_string(), "credential": {}})),
        )
        .await?;
    assert_eq!(finish.status, StatusCode::UNAUTHORIZED, "{}", finish.body);
    assert_eq!(
        install_rows().await?,
        [(
            "session.sign_in".to_owned(),
            "denied".to_owned(),
            Some("not_set_up".to_owned())
        )]
    );
    Ok(())
}

#[tokio::test]
async fn under_oidc_only_a_finish_is_recorded_before_its_403() -> TestResult {
    let world = World::new(true).await?;
    world.set_methods("oidc_only").await?;
    let begin = world
        .post("/api/v1/auth/passkey:begin", None, None, None)
        .await?;
    assert_eq!(begin.status, StatusCode::FORBIDDEN, "{}", begin.body);
    assert_eq!(
        class(&begin.body),
        Some(passkey_routes::PASSKEY_SIGN_IN_OFF)
    );
    // From a peer address, so the refusal is counted under (source address, passkey) as well as written (Fable
    // 7ed2cf7af nit 1).
    let finish = world
        .post_from(
            Some(SocketAddr::from(([203, 0, 113, 9], 50_000))),
            "/api/v1/auth/passkey:finish",
            None,
            None,
            Some(json!({"challenge_id": Uuid::new_v4().to_string(), "credential": {}})),
        )
        .await?;
    assert_eq!(finish.status, StatusCode::FORBIDDEN, "{}", finish.body);
    let mut admin = world.db.connect_admin().await?;
    let counted: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT count, rows_written FROM org_audit_denial_counts WHERE org_id = $1 AND key_level = 'identical'",
    )
    .bind(world.org)
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(counted, [(1, 1)]);
    assert_eq!(
        class(&finish.body),
        Some(passkey_routes::PASSKEY_SIGN_IN_OFF)
    );
    let records = world.records("session.sign_in").await?;
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        (records[0].0.as_str(), records[0].1.as_deref()),
        ("denied", Some("passkey_sign_in_off"))
    );
    assert_eq!(
        records[0].2,
        Some(json!({"method": "passkey", "state": "failed"}))
    );
    Ok(())
}

#[tokio::test]
async fn a_refused_second_step_counts_a_try_and_the_fifth_ends_the_step() -> TestResult {
    let world = World::new(true).await?;
    let mut key = Authenticator::new(6)?;
    let enrolled = world.register(&world.enrol_cookie, &mut key).await?;
    assert_eq!(enrolled.status, StatusCode::CREATED, "{}", enrolled.body);
    let cookie = world.step_cookie().await?;
    // The same credential id and user handle under another key: a signature that does not verify.
    let mut forged = Authenticator::new(7)?;
    forged.credential_id.clone_from(&key.credential_id);
    forged.user_handle.clone_from(&key.user_handle);
    forged.counter = key.counter;
    let tries = || async {
        let mut admin = world.db.connect_admin().await?;
        let tries: Vec<i16> =
            sqlx::query_scalar("SELECT tries FROM sign_in_steps WHERE org_id = $1")
                .bind(world.org)
                .fetch_all(&mut admin)
                .await?;
        Ok::<_, Box<dyn Error>>(tries)
    };
    for attempt in 1..=5_i16 {
        let begin = world
            .post("/api/v1/auth/passkey:begin", Some(&cookie), None, None)
            .await?;
        assert_eq!(begin.status, StatusCode::OK, "{attempt}: {}", begin.body);
        let finish = world
            .post(
                "/api/v1/auth/passkey:finish",
                Some(&cookie),
                None,
                Some(json!({"challenge_id": begin.body["challenge_id"], "credential": forged.assert(&begin.body)?})),
            )
            .await?;
        assert_eq!(
            finish.status,
            StatusCode::UNAUTHORIZED,
            "{attempt}: {}",
            finish.body
        );
        assert!(finish.cookie(session::COOKIE).is_none());
        if attempt < 5 {
            assert_eq!(tries().await?, [attempt]);
            assert_eq!(finish.cookie(STEP_COOKIE), None, "{:?}", finish.cookies);
        } else {
            // The fifth ends the step, and its dead cookie goes with the answer.
            assert!(tries().await?.is_empty());
            assert_eq!(finish.cookie(STEP_COOKIE), Some(""), "{:?}", finish.cookies);
        }
    }
    // The password sign-in's own record (`second_step`) comes first; the five passkey tries follow.
    let records: Vec<_> = world
        .records("session.sign_in")
        .await?
        .into_iter()
        .filter(|r| r.2.as_ref().and_then(|d| d.get("method")) == Some(&json!("passkey")))
        .collect();
    assert_eq!(records.len(), 5, "{records:?}");
    for record in &records {
        assert_eq!(
            (record.0.as_str(), record.1.as_deref()),
            ("denied", Some("passkey_refused"))
        );
        assert_eq!(
            record.2,
            Some(json!({"method": "passkey", "state": "failed", "kind": "second_step"}))
        );
    }
    let after = world
        .post("/api/v1/auth/passkey:begin", Some(&cookie), None, None)
        .await?;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED, "{}", after.body);
    Ok(())
}

#[tokio::test]
async fn a_passkey_alone_signs_in_while_a_steps_cookie_is_held() -> TestResult {
    // The person typed a password, saw the second step, went back and chose "Sign in with a passkey": the
    // `:begin` went without the cookie, the `:finish` (which must carry credentials) with it (finding 3).
    let world = World::new(true).await?;
    let mut key = Authenticator::new(8)?;
    let enrolled = world.register(&world.enrol_cookie, &mut key).await?;
    assert_eq!(enrolled.status, StatusCode::CREATED, "{}", enrolled.body);
    let cookie = world.step_cookie().await?;
    let begin = world
        .post("/api/v1/auth/passkey:begin", None, None, None)
        .await?;
    assert_eq!(begin.status, StatusCode::OK, "{}", begin.body);
    let finish = world
        .post(
            "/api/v1/auth/passkey:finish",
            Some(&cookie),
            None,
            Some(json!({"challenge_id": begin.body["challenge_id"], "credential": key.assert(&begin.body)?})),
        )
        .await?;
    assert_eq!(finish.status, StatusCode::OK, "{}", finish.body);
    assert_eq!(finish.body, json!({"state": "signed_in"}));
    assert!(
        finish.cookie(session::COOKIE).is_some(),
        "{:?}",
        finish.cookies
    );
    assert_eq!(finish.cookie(STEP_COOKIE), Some(""), "{:?}", finish.cookies);
    // The step ends with the sign-in, not five minutes later (Fable 7ed2cf7af nit 2).
    let mut admin = world.db.connect_admin().await?;
    let steps: i64 = sqlx::query_scalar("SELECT count(*) FROM sign_in_steps WHERE org_id = $1")
        .bind(world.org)
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(steps, 0);
    Ok(())
}

#[tokio::test]
async fn a_registration_uses_up_the_persons_invitation() -> TestResult {
    // Under the default setting too: the setting may change between `:accept` and the registration (finding 4).
    let world = World::new(true).await?;
    let mut admin = world.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO invitations (org_id, hash, kind, principal_id, invited_by, expires_at) \
         VALUES ($1, $2, 'invite', $3, $3, now() + interval '7 days')",
    )
    .bind(world.org)
    .bind(Uuid::new_v4().as_bytes().as_slice())
    .bind(world.person)
    .execute(&mut admin)
    .await?;
    let used = || async {
        let mut admin = world.db.connect_admin().await?;
        let used: Vec<bool> = sqlx::query_scalar(
            "SELECT used_at IS NOT NULL FROM invitations WHERE org_id = $1 AND principal_id = $2",
        )
        .bind(world.org)
        .bind(world.person)
        .fetch_all(&mut admin)
        .await?;
        Ok::<_, Box<dyn Error>>(used)
    };
    // A refused registration (the client data of an assertion, not a creation) leaves the code live.
    let cookie = format!("{}={}", session::COOKIE, world.enrol_cookie);
    let mut key = Authenticator::new(9)?;
    let begin = world
        .post(
            "/api/v1/me/credentials/passkey:begin",
            Some(&cookie),
            None,
            None,
        )
        .await?;
    assert_eq!(begin.status, StatusCode::OK, "{}", begin.body);
    let mut credential = key.register(&begin.body)?;
    credential["response"]["clientDataJSON"] = json!(B64.encode(Authenticator::client_data(
        "webauthn.get",
        &begin.body["options"]
    )?));
    let refused = world
        .post(
            "/api/v1/me/credentials/passkey:finish",
            Some(&cookie),
            None,
            Some(json!({"challenge_id": begin.body["challenge_id"], "credential": credential, "name": "Laptop"})),
        )
        .await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    assert_eq!(used().await?, [false]);
    let enrolled = world.register(&world.enrol_cookie, &mut key).await?;
    assert_eq!(enrolled.status, StatusCode::CREATED, "{}", enrolled.body);
    assert_eq!(used().await?, [true]);
    Ok(())
}

/// A live `kind` code for `person`, planted as the people routes store one.
async fn plant_code(world: &World, person: Uuid, kind: &str) -> Result<String, Box<dyn Error>> {
    let org =
        <krishiv_platform_types::OrgId as krishiv_platform_types::PlatformId>::from_uuid(world.org)
            .to_string();
    let code = format!(
        "kinv_{}_{}",
        org.strip_prefix("org_").ok_or("no prefix")?,
        "a".repeat(52)
    );
    let mut admin = world.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO invitations (org_id, hash, kind, principal_id, invited_by, expires_at) \
         VALUES ($1, $2, $3, $4, $5, now() + interval '7 days')",
    )
    .bind(world.org)
    .bind(krishiv_platform_identity::invitation::hash(&code).as_slice())
    .bind(kind)
    .bind(person)
    .bind(world.person)
    .execute(&mut admin)
    .await?;
    Ok(code)
}

/// `passkey_only`: the accept opens a restricted session and leaves the code live; the registration uses the code
/// up and makes the person active.
#[tokio::test]
async fn an_invited_person_registers_a_passkey_and_only_then_is_active() -> TestResult {
    let world = World::new(true).await?;
    world.set_methods("passkey_only").await?;
    let bo = Uuid::new_v4();
    let mut admin = world.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
         VALUES ($1, $2, 'person', 'Bo Li', 'bo li', 'bo@example.com', 'bo@example.com', 'pending')",
    )
    .bind(world.org)
    .bind(bo)
    .execute(&mut admin)
    .await?;
    let code = plant_code(&world, bo, "invite").await?;
    let uri = format!("/api/v1/auth/invitations/{code}:accept");
    let state = || async {
        let mut admin = world.db.connect_admin().await?;
        let row: (String, bool) = sqlx::query_as(
            "SELECT p.state, i.used_at IS NOT NULL FROM principals p \
             JOIN invitations i ON i.org_id = p.org_id AND i.principal_id = p.id WHERE p.id = $1",
        )
        .bind(bo)
        .fetch_one(&mut admin)
        .await?;
        Ok::<_, Box<dyn Error>>(row)
    };

    let password = world
        .post(&uri, None, None, Some(json!({"password": PASSWORD})))
        .await?;
    assert_eq!(
        password.status,
        StatusCode::BAD_REQUEST,
        "{}",
        password.body
    );
    assert!(password.cookies.is_empty());

    // The page closed after the first accept: the same link opens a second session.
    let first = world.post(&uri, None, None, None).await?;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(first.body, json!({"state": "enrol"}));
    let left = first.cookie(session::COOKIE).ok_or("no cookie")?.to_owned();
    let second = world.post(&uri, None, None, Some(json!({}))).await?;
    assert_eq!(second.status, StatusCode::OK, "{}", second.body);
    let held = second
        .cookie(session::COOKIE)
        .ok_or("no cookie")?
        .to_owned();
    assert_ne!(left, held);
    assert_eq!(state().await?, ("pending".to_owned(), false));

    let mut key = Authenticator::new(11)?;
    let enrolled = world.register(&held, &mut key).await?;
    assert_eq!(enrolled.status, StatusCode::CREATED, "{}", enrolled.body);
    assert_eq!(state().await?, ("active".to_owned(), true));
    // The registration ended the first accept's session too.
    let left = format!("{}={left}", session::COOKIE);
    let ended = world
        .post(
            "/api/v1/me/credentials/passkey:begin",
            Some(&left),
            None,
            None,
        )
        .await?;
    assert_eq!(ended.status, StatusCode::UNAUTHORIZED, "{}", ended.body);
    let used = world.post(&uri, None, None, None).await?;
    assert_eq!(used.status, StatusCode::NOT_FOUND, "{}", used.body);
    let records = world.records("person.accept").await?;
    assert_eq!(records.len(), 2);
    for (outcome, _, details) in records {
        assert_eq!(outcome, "allowed");
        assert_eq!(
            details,
            Some(json!({"purpose": "invite", "method": "passkey", "state": "enrol"}))
        );
    }
    Ok(())
}

/// `oidc_only`: the restricted session of an invited person registers no passkey, also when it began one before, and
/// the person stays pending. A full session still adds one.
#[tokio::test]
async fn under_oidc_only_an_enrolment_session_takes_no_passkey() -> TestResult {
    const BEGIN: &str = "/api/v1/me/credentials/passkey:begin";
    let world = World::new(true).await?;
    world.set_methods("passkey_only").await?;
    let bo = Uuid::new_v4();
    let mut admin = world.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
         VALUES ($1, $2, 'person', 'Bo Li', 'bo li', 'bo@example.com', 'bo@example.com', 'pending')",
    )
    .bind(world.org)
    .bind(bo)
    .execute(&mut admin)
    .await?;
    let code = plant_code(&world, bo, "invite").await?;
    let accepted = world
        .post(
            &format!("/api/v1/auth/invitations/{code}:accept"),
            None,
            None,
            None,
        )
        .await?;
    assert_eq!(accepted.status, StatusCode::OK, "{}", accepted.body);
    let held = accepted.cookie(session::COOKIE).ok_or("no cookie")?;
    let cookie = format!("{}={held}", session::COOKIE);
    let begun = world.post(BEGIN, Some(&cookie), None, None).await?;
    assert_eq!(begun.status, StatusCode::OK, "{}", begun.body);
    let credential = Authenticator::new(12)?.register(&begun.body)?;
    world.set_methods("oidc_only").await?;

    let finish = world
        .post(
            "/api/v1/me/credentials/passkey:finish",
            Some(&cookie),
            None,
            Some(json!({
                "challenge_id": begun.body["challenge_id"],
                "credential": credential,
                "name": "Laptop",
            })),
        )
        .await?;
    assert_eq!(finish.status, StatusCode::FORBIDDEN, "{}", finish.body);
    assert!(finish.cookies.is_empty());
    let begin = world.post(BEGIN, Some(&cookie), None, None).await?;
    assert_eq!(begin.status, StatusCode::FORBIDDEN, "{}", begin.body);
    let left: (String, i64) = sqlx::query_as(
        "SELECT p.state, (SELECT count(*) FROM credentials c WHERE c.principal_id = p.id) \
         FROM principals p WHERE p.id = $1",
    )
    .bind(bo)
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(left, ("pending".to_owned(), 0));

    // The first person's session, made a full one.
    sqlx::query("UPDATE sessions SET stage = 'full' WHERE principal_id = $1")
        .bind(world.person)
        .execute(&mut admin)
        .await?;
    let mut key = Authenticator::new(13)?;
    let added = world.register(&world.enrol_cookie, &mut key).await?;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    Ok(())
}

/// A pending person's restricted session is good only while their code is: a withdrawn invitation ends it.
#[tokio::test]
async fn a_pending_persons_session_ends_with_the_code() -> TestResult {
    let world = World::new(true).await?;
    world.set_methods("passkey_only").await?;
    let bo = Uuid::new_v4();
    let mut admin = world.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
         VALUES ($1, $2, 'person', 'Bo Li', 'bo li', 'bo@example.com', 'bo@example.com', 'pending')",
    )
    .bind(world.org)
    .bind(bo)
    .execute(&mut admin)
    .await?;
    let code = plant_code(&world, bo, "invite").await?;
    let opened = world
        .post(
            &format!("/api/v1/auth/invitations/{code}:accept"),
            None,
            None,
            None,
        )
        .await?;
    let held = opened
        .cookie(session::COOKIE)
        .ok_or("no cookie")?
        .to_owned();
    let cookie = format!("{}={held}", session::COOKIE);
    let begin = async || {
        world
            .post(
                "/api/v1/me/credentials/passkey:begin",
                Some(&cookie),
                None,
                None,
            )
            .await
    };
    let live = begin().await?;
    assert_eq!(live.status, StatusCode::OK, "{}", live.body);
    sqlx::query("UPDATE invitations SET expires_at = clock_timestamp() WHERE org_id = $1")
        .bind(world.org)
        .execute(&mut admin)
        .await?;
    let ended = begin().await?;
    assert_eq!(ended.status, StatusCode::UNAUTHORIZED, "{}", ended.body);
    Ok(())
}

/// Registers a first passkey; the recovery codes it made.
async fn recovery_codes(world: &World) -> Result<Vec<String>, Box<dyn Error>> {
    let mut key = Authenticator::new(20)?;
    let enrolled = world.register(&world.enrol_cookie, &mut key).await?;
    assert_eq!(enrolled.status, StatusCode::CREATED, "{}", enrolled.body);
    Ok(serde_json::from_value(
        enrolled.body["recovery_codes"].clone(),
    )?)
}

#[tokio::test]
async fn a_recovery_code_is_the_second_step_once() -> TestResult {
    let world = World::new(true).await?;
    let codes = recovery_codes(&world).await?;
    let code = codes.first().ok_or("no codes")?;
    let cookie = world.step_cookie().await?;
    let body = Some(json!({"code": code}));
    let used = world
        .post("/api/v1/auth/totp", Some(&cookie), None, body.clone())
        .await?;
    assert_eq!(used.status, StatusCode::OK, "{}", used.body);
    assert_eq!(used.body["state"], "signed_in");
    assert!(used.cookie(session::COOKIE).is_some(), "{:?}", used.cookies);
    assert_eq!(used.cookie(STEP_COOKIE), Some(""), "{:?}", used.cookies);

    let cookie = world.step_cookie().await?;
    let again = world
        .post("/api/v1/auth/totp", Some(&cookie), None, body)
        .await?;
    assert_eq!(again.status, StatusCode::UNAUTHORIZED, "{}", again.body);
    assert!(again.cookie(session::COOKIE).is_none());

    let records: Vec<_> = world
        .records("session.sign_in")
        .await?
        .into_iter()
        .filter(|r| r.2.as_ref().and_then(|d| d.get("method")) == Some(&json!("recovery_code")))
        .map(|r| (r.0, r.1))
        .collect();
    assert_eq!(
        records,
        [
            ("allowed".to_owned(), None),
            ("denied".to_owned(), Some("wrong_code".to_owned()))
        ]
    );
    Ok(())
}

#[tokio::test]
async fn five_wrong_codes_end_the_step_and_a_live_code_no_longer_opens_it() -> TestResult {
    let world = World::new(true).await?;
    let codes = recovery_codes(&world).await?;
    let code = codes.first().ok_or("no codes")?;
    let cookie = world.step_cookie().await?;
    for attempt in 1..=5 {
        let wrong = world
            .post(
                "/api/v1/auth/totp",
                Some(&cookie),
                None,
                Some(json!({"code": "123456"})),
            )
            .await?;
        assert_eq!(wrong.status, StatusCode::UNAUTHORIZED, "{}", wrong.body);
        let cleared = (attempt == 5).then_some("");
        assert_eq!(wrong.cookie(STEP_COOKIE), cleared, "{:?}", wrong.cookies);
    }
    let after = world
        .post(
            "/api/v1/auth/totp",
            Some(&cookie),
            None,
            Some(json!({"code": code})),
        )
        .await?;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED, "{}", after.body);
    assert!(after.cookie(session::COOKIE).is_none());
    Ok(())
}

#[tokio::test]
async fn a_recovery_code_is_refused_once_passwords_are_off() -> TestResult {
    let world = World::new(true).await?;
    let codes = recovery_codes(&world).await?;
    let cookie = world.step_cookie().await?;
    world.set_methods("passkey_only").await?;
    let refused = world
        .post(
            "/api/v1/auth/totp",
            Some(&cookie),
            None,
            Some(json!({"code": codes.first().ok_or("no codes")?})),
        )
        .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(class(&refused.body), Some("KRISHIV_PASSWORD_SIGN_IN_OFF"));
    Ok(())
}
