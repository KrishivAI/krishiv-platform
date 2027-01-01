// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The CLI's device sign-in over HTTP (section 8's device page row; RFC 8628; queue row ID1-9): `/auth/device`,
//! the poll at `/auth/token`, and the device page's `GET`, `:approve` and `:deny`, through the frame against a
//! migrated database. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::http::{HeaderValue, Request, StatusCode, header};
use krishiv_platform_api::{ApiRouter, CSRF_HEADER, FrameConfig, Listener, RouteTable};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::device_routes::{
    ACCESS_DENIED, AUTHORIZATION_PENDING, EXPIRED_TOKEN, INVALID_GRANT, SLOW_DOWN,
    UNSUPPORTED_GRANT_TYPE,
};
use krishiv_platform_identity::own::{
    self, NOT_A_TOKEN, OwnPrincipal, SESSION_REQUIRED, TOKEN_SCOPE,
};
use krishiv_platform_identity::password_change;
use krishiv_platform_identity::routes::{self, AuthApi};
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::throttle::{DEVICE_PER_PEER, DeviceLimits, Limit};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope, device};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const CONSOLE: &str = "https://krishiv.example.com";

struct World {
    db: TestDb,
    app: Router,
    org: Uuid,
    person: Uuid,
    /// A full session of the person.
    cookie: String,
    /// The setup link's `enrol` session.
    enrol_cookie: String,
    /// The peer address every request comes from.
    peer: SocketAddr,
}

/// What a request presents.
#[derive(Clone, Copy)]
enum As<'a> {
    Nobody,
    Cookie(&'a str),
    Bearer(&'a str),
}

/// The device and own routes over `db`'s store, as `platformd serve` mounts them.
fn app(
    db: &TestDb,
    limits: DeviceLimits,
    origin: Option<&'static str>,
) -> Result<Router, Box<dyn Error>> {
    let mut api =
        AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0").with_device_limits(limits);
    if let Some(origin) = origin {
        api = api.with_origin(origin);
    }
    let mut entries = routes::entries();
    entries.extend(own::entries());
    let table = RouteTable::new(entries).map_err(|p| format!("the table is valid: {p:?}"))?;
    let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
        .access(Arc::new(OwnPrincipal))
        .authenticate(axum::middleware::from_fn_with_state(
            api.clone(),
            authenticate,
        ));
    let app = own::mount(routes::mount(router)?)?.finish(
        api,
        FrameConfig {
            allowed_origins: vec![HeaderValue::from_static(CONSOLE)],
            ..FrameConfig::default()
        },
    )?;
    Ok(app)
}

/// Before `platformd init`, and between `init` and the setup link's redeem (the organization has no row yet), a
/// device start is `409 not_ready`, the same in both (as sign-in treats both alike); it was a `500` from the audit
/// record's organization key after `init` (found on the owner test instance, 12-09).
#[tokio::test]
async fn a_device_start_before_setup_is_not_ready() -> Result<(), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let app = app(&db, DeviceLimits::default(), None)?;
    let start = || {
        Request::builder()
            .method("POST")
            .uri("/api/v1/auth/device")
            .header(header::USER_AGENT, "device-test/1")
            .header(header::CONTENT_TYPE, "application/json")
            .extension(ConnectInfo(SocketAddr::from(([203, 0, 113, 7], 50_000))))
            .body(Body::from(json!({"client_name": "krishiv"}).to_string()))
    };
    let before = app.clone().oneshot(start()?).await?;
    assert_eq!(before.status(), StatusCode::CONFLICT, "before init");
    let mut tx = db.store.cross_organization().await?;
    init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    tx.commit().await?;
    let after = app.oneshot(start()?).await?;
    assert_eq!(
        after.status(),
        StatusCode::CONFLICT,
        "after init, before setup"
    );
    let bytes = axum::body::to_bytes(after.into_body(), usize::MAX).await?;
    let body: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(body["error"]["code"], "not_ready", "{body}");
    Ok(())
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        Self::with(DeviceLimits::default()).await
    }

    async fn with(limits: DeviceLimits) -> Result<Self, Box<dyn Error>> {
        Self::build(limits, None).await
    }

    /// A world whose `platformd` is configured with the console origin `origin`.
    async fn at(origin: &'static str) -> Result<Self, Box<dyn Error>> {
        Self::build(DeviceLimits::default(), Some(origin)).await
    }

    async fn build(
        limits: DeviceLimits,
        origin: Option<&'static str>,
    ) -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let app = app(&db, limits, origin)?;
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
                password: "a long enough password",
            },
        )
        .await?;
        let origin = Origin {
            client: None,
            address: None,
        };
        let (org, person) = (made.org_id, made.principal_id);
        let enrol = session::open(&mut made.tx, org, person, Stage::Enrol, &origin).await?;
        let full = session::open(&mut made.tx, org, person, Stage::Full, &origin).await?;
        made.tx.commit().await?;
        Ok(Self {
            db,
            app,
            org,
            person,
            cookie: full.text.expose().to_owned(),
            enrol_cookie: enrol.text.expose().to_owned(),
            peer: SocketAddr::from(([203, 0, 113, 7], 50_000)),
        })
    }

    async fn token(&self, scope: TokenScope) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let made = token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: self.person,
                name: "script",
                scope,
                expiry: Expiry::Longest,
                workspaces: &[],
            },
        )
        .await?
        .map_err(|r| format!("the token is made: {r:?}"))?;
        tx.commit().await?;
        Ok(made.text.expose().to_owned())
    }

    async fn call(
        &self,
        method: &str,
        uri: &str,
        who: As<'_>,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::USER_AGENT, "device-test/1")
            .extension(ConnectInfo(self.peer));
        match who {
            As::Nobody => {}
            As::Cookie(text) => {
                request = request
                    .header(header::COOKIE, format!("{}={text}", session::COOKIE))
                    .header(header::ORIGIN, CONSOLE)
                    .header(CSRF_HEADER, "1");
            }
            As::Bearer(text) => {
                request = request.header(header::AUTHORIZATION, format!("Bearer {text}"));
            }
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
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, body))
    }

    /// `POST /auth/device`: `(device_code, user_code)`.
    async fn start(&self) -> Result<(String, String), Box<dyn Error>> {
        let (status, body) = self
            .call(
                "POST",
                "/api/v1/auth/device",
                As::Nobody,
                Some(json!({"client_name": "krishiv on build-7"})),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let text = |name: &str| {
            body[name]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{name} in {body}"))
        };
        Ok((text("device_code")?, text("user_code")?))
    }

    async fn poll(&self, device_code: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.call(
            "POST",
            "/api/v1/auth/token",
            As::Nobody,
            Some(json!({"grant_type": "device_code", "device_code": device_code})),
        )
        .await
    }

    async fn page(
        &self,
        method: &str,
        user_code: &str,
        suffix: &str,
        who: As<'_>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!("/api/v1/me/device-requests/{user_code}{suffix}");
        self.call(method, &uri, who, None).await
    }

    /// Lets the next poll pass the interval.
    async fn age_polls(&self) -> TestResult {
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query("UPDATE device_requests SET polled_at = polled_at - interval '10 seconds'")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Makes the next poll of every request too soon, whatever the wall clock did since the last one.
    async fn rush_polls(&self) -> TestResult {
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "UPDATE device_requests SET polled_at = clock_timestamp() + interval '1 minute'",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The number of the organization's audit records with `action`.
    async fn records(&self, action: &str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let (n,): (i64,) =
            sqlx::query_as("SELECT count(*) FROM org_audit_records WHERE action = $1")
                .bind(action)
                .fetch_one(&mut *tx)
                .await?;
        tx.rollback().await?;
        Ok(n)
    }

    async fn cli_tokens(&self) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM api_tokens WHERE kind = 'cli'")
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(n)
    }
}

fn class(body: &Value) -> Option<&str> {
    body.pointer("/error/class").and_then(Value::as_str)
}

/// An error answer without its `support_id`, which differs per request.
fn shape(body: &Value) -> Value {
    let mut body = body.clone();
    if let Some(error) = body.get_mut("error").and_then(Value::as_object_mut) {
        error.remove("support_id");
    }
    body
}

#[tokio::test]
async fn a_device_is_approved_once_and_its_token_works() -> TestResult {
    let w = World::new().await?;
    let (device_code, user_code) = w.start().await?;
    assert!(device_code.starts_with("kdev_"), "{device_code}");
    assert_eq!(user_code.len(), 9);

    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(AUTHORIZATION_PENDING)),
        "{body}"
    );
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(SLOW_DOWN)),
        "{body}"
    );

    // The page shows the request, by the code typed in lower case and without its dash too.
    let typed = user_code.replace('-', "").to_lowercase();
    let (status, body) = w.page("GET", &typed, "", As::Cookie(&w.cookie)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["client_name"], "krishiv on build-7");
    assert_eq!(body["address"], "203.0.113.7");

    let (status, body) = w
        .page("POST", &user_code, ":approve", As::Cookie(&w.cookie))
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    // Approved: the next poll redeems, whatever the interval.
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["token_type"], "Bearer");
    let expires_in = body["expires_in"].as_u64().ok_or("expires_in")?;
    assert!(
        (89 * 86_400..=90 * 86_400).contains(&expires_in),
        "{expires_in}"
    );
    let cli = body["access_token"]
        .as_str()
        .ok_or("access_token")?
        .to_owned();
    assert!(cli.starts_with("kcli_"), "{cli}");
    let (status, body) = w
        .call("GET", "/api/v1/me/tokens", As::Bearer(&cli), None)
        .await?;
    assert_eq!(status, StatusCode::OK, "the CLI token signs in: {body}");

    // Once: the code is spent for the device and for the page.
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(INVALID_GRANT)),
        "{body}"
    );
    let (status, _) = w.page("GET", &user_code, "", As::Cookie(&w.cookie)).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = w
        .page("POST", &user_code, ":approve", As::Cookie(&w.cookie))
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    assert_eq!(w.records("session.device_start").await?, 1);
    assert_eq!(w.records("token.device_approve").await?, 1);
    assert_eq!(w.records("token.issue").await?, 1);
    assert_eq!(w.cli_tokens().await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_denied_request_ends_the_poll_and_a_token_approves_nothing() -> TestResult {
    let w = World::new().await?;
    let (device_code, user_code) = w.start().await?;
    let write = w.token(TokenScope::Write).await?;
    let read = w.token(TokenScope::Read).await?;

    let (status, body) = w
        .page("POST", &user_code, ":approve", As::Bearer(&write))
        .await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::FORBIDDEN, Some(SESSION_REQUIRED)),
        "{body}"
    );
    let (status, body) = w
        .page("POST", &user_code, ":deny", As::Bearer(&read))
        .await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::FORBIDDEN, Some(TOKEN_SCOPE)),
        "{body}"
    );
    // An enrol session reaches none of the three.
    for (method, suffix) in [("GET", ""), ("POST", ":approve"), ("POST", ":deny")] {
        let (status, body) = w
            .page(method, &user_code, suffix, As::Cookie(&w.enrol_cookie))
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {suffix}: {body}");
    }
    let (status, body) = w.page("GET", &user_code, "", As::Bearer(&read)).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "a read token reads the request: {body}"
    );

    let (status, body) = w
        .page("POST", &user_code, ":deny", As::Bearer(&write))
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(ACCESS_DENIED)),
        "{body}"
    );
    let (status, _) = w
        .page("POST", &user_code, ":approve", As::Cookie(&w.cookie))
        .await?;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a denied request is never approved"
    );
    assert_eq!(w.records("token.device_deny").await?, 1);
    assert_eq!(w.cli_tokens().await?, 0);
    Ok(())
}

#[tokio::test]
async fn unknown_expired_and_used_codes_answer_alike() -> TestResult {
    let w = World::new().await?;
    let (used_device, used) = w.start().await?;
    w.page("POST", &used, ":approve", As::Cookie(&w.cookie))
        .await?;
    w.poll(&used_device).await?;
    let (expired_device, expired) = w.start().await?;
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query(
        "UPDATE device_requests SET requested_at = now() - interval '11 minutes', \
         expires_at = now() - interval '1 minute' WHERE state = 'pending'",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let (_, unknown) = w
        .page("GET", "BCDF-GHJK", "", As::Cookie(&w.cookie))
        .await?;
    for code in [used.as_str(), expired.as_str(), "not-a-code"] {
        let (status, body) = w.page("GET", code, "", As::Cookie(&w.cookie)).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{code}: {body}");
        assert_eq!(shape(&body), shape(&unknown), "{code}");
    }
    let (status, body) = w.poll(&expired_device).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(EXPIRED_TOKEN)),
        "{body}"
    );
    let (status, body) = w.poll("kdev_nonsense").await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(INVALID_GRANT)),
        "{body}"
    );
    Ok(())
}

#[tokio::test]
async fn the_sixth_failed_lookup_of_a_principal_is_429_even_for_a_good_code() -> TestResult {
    let w = World::new().await?;
    let (_, user_code) = w.start().await?;
    // A found lookup does not count.
    for _ in 0..3 {
        let (status, _) = w.page("GET", &user_code, "", As::Cookie(&w.cookie)).await?;
        assert_eq!(status, StatusCode::OK);
    }
    for n in 1..=5 {
        let (status, _) = w
            .page("GET", "BCDF-GHJK", "", As::Cookie(&w.cookie))
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "failed lookup {n}");
    }
    for suffix in ["", ":approve"] {
        let method = if suffix.is_empty() { "GET" } else { "POST" };
        let (status, body) = w
            .page(method, &user_code, suffix, As::Cookie(&w.cookie))
            .await?;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{suffix}: {body}");
        assert_eq!(
            body.pointer("/error/details/reason"),
            Some(&json!("principal")),
            "{body}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn the_twenty_first_failed_lookup_from_one_address_is_429() -> TestResult {
    let w = World::with(DeviceLimits::new(
        Limit {
            tries: 100,
            window: Duration::from_secs(600),
        },
        DEVICE_PER_PEER,
    ))
    .await?;
    for n in 1..=20 {
        let (status, _) = w
            .page("GET", "BCDF-GHJK", "", As::Cookie(&w.cookie))
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "failed lookup {n}");
    }
    let (status, body) = w
        .page("GET", "BCDF-GHJK", "", As::Cookie(&w.cookie))
        .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(
        body.pointer("/error/details/reason"),
        Some(&json!("peer_address")),
        "{body}"
    );
    Ok(())
}

#[tokio::test]
async fn two_polls_at_once_redeem_one_token() -> TestResult {
    let w = World::new().await?;
    let (device_code, user_code) = w.start().await?;
    w.page("POST", &user_code, ":approve", As::Cookie(&w.cookie))
        .await?;
    let (first, second) = tokio::join!(w.poll(&device_code), w.poll(&device_code));
    let mut statuses = [first?.0, second?.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::BAD_REQUEST]);
    assert_eq!(w.cli_tokens().await?, 1);
    assert_eq!(w.records("token.issue").await?, 1);
    Ok(())
}

#[tokio::test]
async fn bad_requests_are_400_and_a_pending_poll_after_the_interval_is_pending() -> TestResult {
    let w = World::new().await?;
    // A name nobody knows is an unsupported grant; no name at all is a malformed body.
    for (body, expected) in [
        (
            json!({"grant_type": "password"}),
            Some(UNSUPPORTED_GRANT_TYPE),
        ),
        (json!({"device_code": "x"}), None),
        (json!({"grant_type": 7}), None),
    ] {
        let (status, answer) = w
            .call("POST", "/api/v1/auth/token", As::Nobody, Some(body))
            .await?;
        assert_eq!(
            (status, class(&answer)),
            (StatusCode::BAD_REQUEST, expected),
            "{answer}"
        );
    }
    for name in ["", "   ", &"x".repeat(201)] {
        let (status, body) = w
            .call(
                "POST",
                "/api/v1/auth/device",
                As::Nobody,
                Some(json!({"client_name": name})),
            )
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let (status, body) = w
        .call(
            "POST",
            "/api/v1/auth/token",
            As::Nobody,
            Some(json!({"grant_type": "authorization_code", "code": "c", "code_verifier": "v"})),
        )
        .await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(UNSUPPORTED_GRANT_TYPE)),
        "{body}"
    );
    let (status, body) = w
        .call(
            "POST",
            "/api/v1/auth/token",
            As::Nobody,
            Some(json!({"grant_type": "device_code"})),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (device_code, _) = w.start().await?;
    w.poll(&device_code).await?;
    w.age_polls().await?;
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(AUTHORIZATION_PENDING)),
        "{body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_cli_token_idle_thirty_days_signs_in_no_more() -> TestResult {
    let w = World::new().await?;
    let (device_code, user_code) = w.start().await?;
    w.page("POST", &user_code, ":approve", As::Cookie(&w.cookie))
        .await?;
    let (_, body) = w.poll(&device_code).await?;
    let cli = body["access_token"]
        .as_str()
        .ok_or("access_token")?
        .to_owned();
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query(
        "UPDATE api_tokens SET created_at = now() - interval '31 days', \
         last_used_at = now() - interval '30 days 1 minute' WHERE kind = 'cli'",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (status, body) = w
        .call("GET", "/api/v1/me/tokens", As::Bearer(&cli), None)
        .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    Ok(())
}

/// A request approved on the page, ready for the device's next poll.
async fn approved(w: &World) -> Result<String, Box<dyn Error>> {
    let (device_code, user_code) = w.start().await?;
    let (status, body) = w
        .page("POST", &user_code, ":approve", As::Cookie(&w.cookie))
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    Ok(device_code)
}

#[tokio::test]
async fn a_cli_polling_at_the_interval_for_the_whole_ten_minutes_is_never_429() -> TestResult {
    // The default limits: 50 requests a route per peer in 10 minutes, a code good 10 minutes, a poll every 5 s.
    let w = World::new().await?;
    let (device_code, user_code) = w.start().await?;
    let polls = device::EXPIRES_SECONDS / device::INTERVAL_SECONDS;
    assert!(polls > 50, "{polls} polls outrun the peer limit");
    for n in 0..polls {
        w.age_polls().await?;
        let (status, body) = w.poll(&device_code).await?;
        assert_eq!(
            (status, class(&body)),
            (StatusCode::BAD_REQUEST, Some(AUTHORIZATION_PENDING)),
            "poll {n}: {body}"
        );
    }
    w.page("POST", &user_code, ":approve", As::Cookie(&w.cookie))
        .await?;
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

#[tokio::test]
async fn polls_too_soon_spend_the_peer_limit() -> TestResult {
    let w = World::new().await?;
    let (device_code, _) = w.start().await?;
    // The first poll is pending (taken back); the 50 after it are too soon (`slow_down`) and use the 50. Each is
    // made too soon on purpose, so a slow test machine's gap of 5 s cannot turn one into a pending poll.
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(AUTHORIZATION_PENDING)),
        "{body}"
    );
    for n in 0..50 {
        w.rush_polls().await?;
        let (status, body) = w.poll(&device_code).await?;
        assert_eq!(
            (status, class(&body)),
            (StatusCode::BAD_REQUEST, Some(SLOW_DOWN)),
            "poll {n}: {body}"
        );
    }
    w.rush_polls().await?;
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    Ok(())
}

#[tokio::test]
async fn polls_of_an_unknown_code_spend_the_peer_limit() -> TestResult {
    let w = World::new().await?;
    let (device_code, _) = w.start().await?;
    let mut unknown = device_code.clone();
    let last = if unknown.ends_with('A') { 'B' } else { 'A' };
    unknown.pop();
    unknown.push(last);
    for n in 0..50 {
        let (status, body) = w.poll(&unknown).await?;
        assert_eq!(
            (status, class(&body)),
            (StatusCode::BAD_REQUEST, Some(INVALID_GRANT)),
            "poll {n}: {body}"
        );
    }
    let (status, body) = w.poll(&unknown).await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    Ok(())
}

/// The person's full session (the World's cookie).
async fn full_session(w: &World) -> Result<Uuid, Box<dyn Error>> {
    let mut tx = w.db.store.organization(w.org).await?;
    let (id,): (Uuid,) =
        sqlx::query_as("SELECT id FROM sessions WHERE principal_id = $1 AND stage = 'full'")
            .bind(w.person)
            .fetch_one(&mut *tx)
            .await?;
    tx.rollback().await?;
    Ok(id)
}

type SendResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

/// Waits, for at most 10 s, until the backend `pid` waits on a lock (`pg_stat_activity.wait_event_type = 'Lock'`):
/// the proof that a spawned transaction is blocked on the test's held one, where a sleep only hopes it is.
async fn blocked_on_a_lock(w: &World, pid: i32) -> TestResult {
    let mut admin = w.db.connect_admin().await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE pid = $1 AND wait_event_type = 'Lock')",
        )
        .bind(pid)
        .fetch_one(&mut admin)
        .await?;
        if waiting {
            return Ok(());
        }
        if tokio::time::Instant::now() > deadline {
            return Err(format!("backend {pid} never waited on a lock within 10 s").into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn an_approval_waiting_on_a_sign_out_everywhere_finds_no_session() -> TestResult {
    let w = World::new().await?;
    let (device_code, user_code) = w.start().await?;
    let plain = device::plain_user_code(&user_code).ok_or("user code")?;
    let session = full_session(&w).await?;
    // The sign-out deletes the session and holds its transaction open.
    let mut out = w.db.store.organization(w.org).await?;
    session::end_all(&mut out, w.org, w.person).await?;
    // The approval starts meanwhile and waits on the session row.
    let (store, org, person) = (w.db.store.clone(), w.org, w.person);
    let (pid_tx, pid_rx) = tokio::sync::oneshot::channel();
    let approval = tokio::spawn(async move {
        let mut tx = store.organization(org).await?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await?;
        let _ = pid_tx.send(pid);
        let decided = device::decide(&mut tx, org, &plain, person, Some(session))
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await?;
        SendResult::Ok(decided.is_some())
    });
    blocked_on_a_lock(&w, pid_rx.await?).await?;
    assert!(
        !approval.is_finished(),
        "the approval did not wait on the sign-out"
    );
    out.commit().await?;
    assert!(
        !approval.await?.map_err(|e| e.to_string())?,
        "an approval after the sign-out was made"
    );
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(AUTHORIZATION_PENDING)),
        "{body}"
    );
    assert_eq!(w.cli_tokens().await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_sign_out_everywhere_waits_for_the_person_before_it_ends_a_session() -> TestResult {
    let w = World::new().await?;
    let session = full_session(&w).await?;
    // A password change holds the person's row, and then deletes the person's other sessions.
    let mut change = w.db.store.organization(w.org).await?;
    sqlx::query("SELECT 1 FROM principals WHERE org_id = $1 AND id = $2 FOR NO KEY UPDATE")
        .bind(w.org)
        .bind(w.person)
        .execute(&mut *change)
        .await?;
    let (store, org, person) = (w.db.store.clone(), w.org, w.person);
    let (pid_tx, pid_rx) = tokio::sync::oneshot::channel();
    let out = tokio::spawn(async move {
        let mut tx = store.organization(org).await?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await?;
        let _ = pid_tx.send(pid);
        let ended = session::end_all(&mut tx, org, person)
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await?;
        SendResult::Ok(ended)
    });
    blocked_on_a_lock(&w, pid_rx.await?).await?;
    // The waiting sign-out holds no session, so the change gets each of them.
    let free: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM sessions WHERE org_id = $1 AND id = $2 FOR UPDATE SKIP LOCKED",
    )
    .bind(w.org)
    .bind(session)
    .fetch_optional(&mut *change)
    .await?;
    assert_eq!(free, Some(1), "the waiting sign-out holds the session");
    change.commit().await?;
    assert!(out.await?.map_err(|e| e.to_string())? >= 1);
    Ok(())
}

#[tokio::test]
async fn a_sign_out_everywhere_waiting_on_an_approval_denies_it() -> TestResult {
    let w = World::new().await?;
    let (device_code, user_code) = w.start().await?;
    let plain = device::plain_user_code(&user_code).ok_or("user code")?;
    let session = full_session(&w).await?;
    // The approval holds its session row and its transaction open.
    let mut approval = w.db.store.organization(w.org).await?;
    let decided = device::decide(&mut approval, w.org, &plain, w.person, Some(session)).await?;
    assert!(decided.is_some());
    // The sign-out starts meanwhile and waits on the session row.
    let (store, org, person) = (w.db.store.clone(), w.org, w.person);
    let (pid_tx, pid_rx) = tokio::sync::oneshot::channel();
    let out = tokio::spawn(async move {
        let mut tx = store.organization(org).await?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await?;
        let _ = pid_tx.send(pid);
        session::end_all(&mut tx, org, person)
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await?;
        SendResult::Ok(())
    });
    blocked_on_a_lock(&w, pid_rx.await?).await?;
    assert!(
        !out.is_finished(),
        "the sign-out did not wait on the approval"
    );
    approval.commit().await?;
    out.await?.map_err(|e| e.to_string())?;
    // The sign-out read the committed approval and denied it: the device gets no token.
    w.age_polls().await?;
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(ACCESS_DENIED)),
        "{body}"
    );
    assert_eq!(w.cli_tokens().await?, 0);
    Ok(())
}

#[tokio::test]
async fn sign_out_everywhere_denies_an_approved_request() -> TestResult {
    let w = World::new().await?;
    let device_code = approved(&w).await?;
    let (status, body) = w
        .call(
            "POST",
            "/api/v1/me/sessions:revoke-all",
            As::Cookie(&w.cookie),
            None,
        )
        .await?;
    assert!(status.is_success(), "{status} {body}");
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(ACCESS_DENIED)),
        "{body}"
    );
    assert_eq!(w.cli_tokens().await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_password_change_denies_an_approved_request() -> TestResult {
    let w = World::new().await?;
    let device_code = approved(&w).await?;
    let mut tx = w.db.store.organization(w.org).await?;
    let live = session::find(&mut tx, &w.cookie)
        .await?
        .ok_or("the session is live")?;
    tx.rollback().await?;
    let changed = password_change::change(
        &w.db.store,
        w.org,
        w.person,
        live.id,
        "a long enough password",
        "another long enough password",
    )
    .await?;
    changed.tx.commit().await?;
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(ACCESS_DENIED)),
        "{body}"
    );
    assert_eq!(w.cli_tokens().await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_person_no_longer_active_gets_no_cli_token() -> TestResult {
    let w = World::new().await?;
    let device_code = approved(&w).await?;
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE principals SET state = 'deactivated' WHERE id = $1")
        .bind(w.person)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(ACCESS_DENIED)),
        "{body}"
    );
    assert_eq!(w.cli_tokens().await?, 0);
    // Active again, the request stays denied.
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE principals SET state = 'active' WHERE id = $1")
        .bind(w.person)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(class(&body), Some(ACCESS_DENIED), "{status} {body}");
    Ok(())
}

#[tokio::test]
async fn an_idle_cli_token_is_not_listed() -> TestResult {
    let w = World::new().await?;
    let device_code = approved(&w).await?;
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = |body: &Value| {
        body["items"]
            .as_array()
            .map(|t| t.iter().filter(|t| t["kind"] == "cli").count())
    };
    let (_, body) = w
        .call("GET", "/api/v1/me/tokens", As::Cookie(&w.cookie), None)
        .await?;
    assert_eq!(listed(&body), Some(1), "{body}");
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query(
        "UPDATE api_tokens SET created_at = now() - interval '31 days', \
         last_used_at = now() - interval '30 days 1 minute' WHERE kind = 'cli'",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (_, body) = w
        .call("GET", "/api/v1/me/tokens", As::Cookie(&w.cookie), None)
        .await?;
    assert_eq!(listed(&body), Some(0), "{body}");
    Ok(())
}

/// The device answer's two links, from a world's `POST /auth/device`.
async fn links(w: &World) -> Result<(String, String, String), Box<dyn Error>> {
    let (status, body) = w
        .call(
            "POST",
            "/api/v1/auth/device",
            As::Nobody,
            Some(json!({"client_name": "krishiv on build-7"})),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let text = |name: &str| {
        body[name]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("{name} in {body}"))
    };
    Ok((
        text("user_code")?,
        text("verification_uri")?,
        text("verification_uri_complete")?,
    ))
}

#[tokio::test]
async fn the_device_links_start_with_the_configured_console_origin() -> TestResult {
    // A local install served over http on a port: the links are its own, not `https://<host>`.
    let w = World::at("http://localhost:8080").await?;
    let (user_code, uri, complete) = links(&w).await?;
    assert_eq!(uri, "http://localhost:8080/device");
    assert_eq!(
        complete,
        format!("http://localhost:8080/device?user_code={user_code}")
    );
    // The console page reads this exact form (`ui/apps/console/tests/device.spec.ts`, "the CLI's link fills the code
    // in"). The filled-in link approves nothing by itself: the request is still pending until the page's `:approve`.
    let (status, body) = w.page("GET", &user_code, "", As::Cookie(&w.cookie)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

#[tokio::test]
async fn the_device_links_are_https_on_the_host_without_a_configured_origin() -> TestResult {
    let w = World::new().await?;
    let (user_code, uri, complete) = links(&w).await?;
    assert_eq!(uri, "https://krishiv.example.com/device");
    assert_eq!(
        complete,
        format!("https://krishiv.example.com/device?user_code={user_code}")
    );
    Ok(())
}

#[tokio::test]
async fn the_cli_signs_out_by_ending_its_own_token() -> TestResult {
    let w = World::new().await?;
    let device_code = approved(&w).await?;
    let (status, body) = w.poll(&device_code).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let cli = body["access_token"]
        .as_str()
        .ok_or("access_token")?
        .to_owned();
    let other = w.token(TokenScope::Write).await?;

    let (status, body) = w
        .call(
            "DELETE",
            "/api/v1/me/tokens/current",
            As::Bearer(&cli),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    // The CLI's token is ended, the person's other token is not.
    let (status, _) = w
        .call("GET", "/api/v1/me/tokens", As::Bearer(&cli), None)
        .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = w
        .call("GET", "/api/v1/me/tokens", As::Bearer(&other), None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(w.records("token.delete").await?, 1);
    // Again with the ended token: not signed in.
    let (status, _) = w
        .call(
            "DELETE",
            "/api/v1/me/tokens/current",
            As::Bearer(&cli),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
async fn a_console_session_has_no_current_token_and_a_read_token_keeps_its_own() -> TestResult {
    let w = World::new().await?;
    let (status, body) = w
        .call(
            "DELETE",
            "/api/v1/me/tokens/current",
            As::Cookie(&w.cookie),
            None,
        )
        .await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::BAD_REQUEST, Some(NOT_A_TOKEN)),
        "{body}"
    );
    // Allowed and then failed: one record.
    assert_eq!(w.records("token.delete").await?, 1);
    // The session is untouched.
    let (status, body) = w
        .call("GET", "/api/v1/me/tokens", As::Cookie(&w.cookie), None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    // A `read` token changes nothing, its own end included (as `DELETE /me/tokens/{token}`).
    let read = w.token(TokenScope::Read).await?;
    let (status, body) = w
        .call(
            "DELETE",
            "/api/v1/me/tokens/current",
            As::Bearer(&read),
            None,
        )
        .await?;
    assert_eq!(
        (status, class(&body)),
        (StatusCode::FORBIDDEN, Some(TOKEN_SCOPE)),
        "{body}"
    );
    assert_eq!(w.records("token.delete").await?, 1, "no other");
    Ok(())
}
