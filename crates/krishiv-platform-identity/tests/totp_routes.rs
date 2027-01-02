// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The authenticator app over HTTP (ID1-2c): enrolment from the setup link's restricted session, its refusals
//! (a wrong code leaves it open, a second app, a second step the organization does not allow, an install without a
//! secrets store), and the code as the second step after a password: it signs in once, a used code and another
//! seed's code are refused, the fifth wrong code ends the step, and a person's tries are throttled. Through the
//! frame against a migrated database; needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.
//!
//! The app's code is computed here from the seed `:begin` answered (RFC 6238, SHA-1, six digits, 30 seconds).

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use aws_lc_rs::hmac;
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use jiff::Timestamp;
use krishiv_platform_api::{ApiRouter, CSRF_HEADER, FrameConfig, Listener, RouteTable};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::credential::totp::{
    SeedFuture, SeedOf, SeedSealer, SeedUnavailable,
};
use krishiv_platform_identity::own::{self, OwnPrincipal};
use krishiv_platform_identity::recovery_routes;
use krishiv_platform_identity::routes::{self, AuthApi};
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::sign_in::STEP_COOKIE;
use krishiv_platform_identity::throttle::{Limit, SignInLimits};
use krishiv_platform_identity::totp_routes;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::ways_in;
use krishiv_platform_testkit::{ManualClock, TestDb};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;
use zeroize::Zeroizing;

type TestResult = Result<(), Box<dyn Error>>;

const PASSWORD: &str = "a long enough password";
const CONSOLE: &str = "https://krishiv.example";
const BEGIN: &str = "/api/v1/me/credentials/totp:begin";
const FINISH: &str = "/api/v1/me/credentials/totp:finish";
const SECOND: &str = "/api/v1/auth/totp";

/// A sealer that keeps the seed behind its owner's id, and opens it only for that owner.
#[derive(Debug)]
struct OwnerSealer;

impl SeedSealer for OwnerSealer {
    fn seal<'a>(&'a self, of: SeedOf, seed: &'a [u8]) -> SeedFuture<'a, Vec<u8>> {
        Box::pin(async move { Ok([of.principal_id.as_bytes().as_slice(), seed].concat()) })
    }

    fn open<'a>(&'a self, of: SeedOf, sealed: &'a [u8]) -> SeedFuture<'a, Zeroizing<Vec<u8>>> {
        Box::pin(async move {
            sealed
                .strip_prefix(of.principal_id.as_bytes().as_slice())
                .map(|seed| Zeroizing::new(seed.to_vec()))
                .ok_or_else(|| SeedUnavailable("another person's seed".to_owned()))
        })
    }
}

/// The code an authenticator app shows for `seed` in the 30-second `step`.
fn code(seed: &[u8], step: u64) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, seed);
    let tag = hmac::sign(&key, &step.to_be_bytes());
    let tag = tag.as_ref();
    let at = usize::from(tag[tag.len() - 1] & 0x0f);
    let word = u32::from_be_bytes([tag[at] & 0x7f, tag[at + 1], tag[at + 2], tag[at + 3]]);
    format!("{:06}", word % 1_000_000)
}

/// A code the server does not take in `step`: none of the window's three.
fn wrong_code(seed: &[u8], step: u64) -> String {
    let right = [code(seed, step - 1), code(seed, step), code(seed, step + 1)];
    (0..)
        .map(|n: u32| format!("{n:06}"))
        .find(|typed| !right.contains(typed))
        .unwrap_or_default()
}

/// The bytes of an unpadded RFC 4648 base 32 text.
fn base32_decode(text: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let (mut held, mut bits, mut out) = (0_u32, 0_u32, Vec::new());
    for c in text.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'2'..=b'7' => c - b'2' + 26,
            _ => return Err("not base 32".into()),
        };
        held = ((held << 5) | u32::from(value)) & 0xffff;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((held >> bits) & 0xff)?);
        }
    }
    Ok(out)
}

struct World {
    db: TestDb,
    app: Router,
    org: Uuid,
    /// The `Cookie` header of the setup link's restricted (`enrol`) session.
    enrol: String,
    clock: Arc<ManualClock>,
}

/// One answer: status, `Set-Cookie` values, body.
struct Answer {
    status: StatusCode,
    cookies: Vec<String>,
    body: Value,
}

impl Answer {
    fn cookie(&self, name: &str) -> Option<&str> {
        self.cookies.iter().find_map(|c| {
            c.split(';')
                .next()
                .and_then(|pair| pair.strip_prefix(name))
                .and_then(|rest| rest.strip_prefix('='))
        })
    }
}

/// An enrolment as `:begin` answered it.
struct Pending {
    challenge: String,
    seed: Vec<u8>,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        Self::made(true, SignInLimits::default()).await
    }

    /// The routes of [`routes`], [`own`], [`recovery_routes`] and [`totp_routes`] behind the authentication layer,
    /// with a secrets store when `sealed`, and an organization whose first person redeemed the setup link.
    async fn made(sealed: bool, limits: SignInLimits) -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let clock = Arc::new(ManualClock::at(Timestamp::now()));
        let mut api = AuthApi::new(db.store.clone(), "krishiv.example", "0.1.0")
            .with_clock(clock.clone())
            .with_limits(limits);
        if sealed {
            api = api.with_seed_sealer(Arc::new(OwnerSealer));
        }
        let mut entries = routes::entries();
        entries.extend(own::entries());
        entries.extend(recovery_routes::entries());
        entries.extend(totp_routes::entries());
        let table = RouteTable::new(entries).map_err(|p| format!("the table is valid: {p:?}"))?;
        let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
            .access(Arc::new(OwnPrincipal))
            .authenticate(axum::middleware::from_fn_with_state(
                api.clone(),
                authenticate,
            ));
        let router =
            totp_routes::mount(recovery_routes::mount(own::mount(routes::mount(router)?)?)?)?;
        let app = router.finish(
            api,
            FrameConfig {
                allowed_origins: vec![HeaderValue::from_static(CONSOLE)],
                ..FrameConfig::default()
            },
        )?;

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
        let org = made.org_id;
        made.tx.commit().await?;
        Ok(Self {
            db,
            app,
            org,
            enrol: format!("{}={}", session::COOKIE, enrol.text.expose()),
            clock,
        })
    }

    async fn post(
        &self,
        uri: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut request = Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::ORIGIN, CONSOLE)
            .header(CSRF_HEADER, "1");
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

    /// The 30-second step of the routes' clock.
    fn step(&self) -> Result<u64, Box<dyn Error>> {
        Ok(u64::try_from(
            krishiv_platform_types::clock::Clock::now(&*self.clock).as_second() / 30,
        )?)
    }

    /// Moves the routes' clock one step on.
    fn tick(&self) -> TestResult {
        let now = krishiv_platform_types::clock::Clock::now(&*self.clock);
        self.clock
            .set(now.checked_add(jiff::SignedDuration::from_secs(30))?);
        Ok(())
    }

    async fn begin(&self) -> Result<Pending, Box<dyn Error>> {
        let begin = self.post(BEGIN, Some(&self.enrol), None).await?;
        assert_eq!(begin.status, StatusCode::OK, "{}", begin.body);
        Ok(Pending {
            challenge: begin.body["challenge_id"]
                .as_str()
                .ok_or("no challenge")?
                .to_owned(),
            seed: base32_decode(begin.body["secret"].as_str().ok_or("no seed")?)?,
        })
    }

    async fn finish(&self, pending: &Pending, typed: &str) -> Result<Answer, Box<dyn Error>> {
        self.post(
            FINISH,
            Some(&self.enrol),
            Some(json!({"challenge_id": pending.challenge, "code": typed})),
        )
        .await
    }

    /// Enrols the app; the seed, with the clock one step past the code the enrolment used.
    async fn enrolled(&self) -> Result<Vec<u8>, Box<dyn Error>> {
        let pending = self.begin().await?;
        let finish = self
            .finish(&pending, &code(&pending.seed, self.step()?))
            .await?;
        assert_eq!(finish.status, StatusCode::CREATED, "{}", finish.body);
        self.tick()?;
        Ok(pending.seed)
    }

    /// `authenticator_app` of `GET /auth/methods`.
    async fn app_offered(&self) -> Result<Value, Box<dyn Error>> {
        let request = Request::builder()
            .uri("/api/v1/auth/methods")
            .body(Body::empty())?;
        let response = self.app.clone().oneshot(request).await?;
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let body: Value = serde_json::from_slice(&bytes)?;
        Ok(body["authenticator_app"].clone())
    }

    /// A password sign-in of the first person: the `Cookie` header of its live step.
    async fn step_cookie(&self) -> Result<String, Box<dyn Error>> {
        let password = self
            .post(
                "/api/v1/auth/password",
                None,
                Some(json!({"email": "asha@example.com", "password": PASSWORD})),
            )
            .await?;
        assert_eq!(password.status, StatusCode::OK, "{}", password.body);
        assert_eq!(password.body["state"], "second_step");
        let step = password.cookie(STEP_COOKIE).ok_or("no step cookie")?;
        Ok(format!("{STEP_COOKIE}={step}"))
    }

    async fn second(&self, step: &str, typed: &str) -> Result<Answer, Box<dyn Error>> {
        self.post(SECOND, Some(step), Some(json!({"code": typed})))
            .await
    }

    async fn allow_second_steps(&self, kinds: &str) -> TestResult {
        let mut conn = self.db.connect_admin().await?;
        sqlx::query(
            "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.second_steps', $2) \
             ON CONFLICT (org_id, key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(self.org)
        .bind(kinds)
        .execute(&mut conn)
        .await?;
        Ok(())
    }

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

    /// Every notice written: its kind and subject.
    async fn notices(&self) -> Result<Vec<(String, String)>, Box<dyn Error>> {
        let mut conn = self.db.connect_admin().await?;
        Ok(sqlx::query_as("SELECT kind, subject_id FROM notices")
            .fetch_all(&mut conn)
            .await?)
    }

    async fn apps(&self) -> Result<i64, Box<dyn Error>> {
        let mut conn = self.db.connect_admin().await?;
        Ok(
            sqlx::query_scalar("SELECT count(*) FROM credentials WHERE kind = 'totp'")
                .fetch_one(&mut conn)
                .await?,
        )
    }
}

#[tokio::test]
async fn an_app_is_enrolled_by_its_code_and_only_once() -> TestResult {
    let w = World::new().await?;
    let pending = w.begin().await?;

    let wrong = w
        .finish(&pending, &wrong_code(&pending.seed, w.step()?))
        .await?;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST, "{}", wrong.body);
    assert_eq!(w.apps().await?, 0);

    // The enrolment stayed open.
    let done = w.finish(&pending, &code(&pending.seed, w.step()?)).await?;
    assert_eq!(done.status, StatusCode::CREATED, "{}", done.body);
    assert_eq!(done.body["credential"]["kind"], "totp");
    assert!(
        done.body["recovery_codes"]
            .as_array()
            .is_some_and(|codes| !codes.is_empty()),
        "{}",
        done.body
    );
    let session = done.cookie(session::COOKIE).ok_or("no session cookie")?;
    assert_eq!(w.apps().await?, 1);
    // The person is told of it, once: the wrong code wrote nothing.
    let credential = done.body["credential"]["id"].as_str().ok_or("an id")?;
    assert_eq!(
        w.notices().await?,
        [("credential.enrolled".to_owned(), credential.to_owned())]
    );

    let full = format!("{}={session}", session::COOKIE);
    let again = w.post(BEGIN, Some(&full), None).await?;
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.body);
    Ok(())
}

#[tokio::test]
async fn an_app_the_organization_does_not_allow_is_refused() -> TestResult {
    let w = World::new().await?;
    w.allow_second_steps(r#"["passkey","recovery"]"#).await?;
    let refused = w.post(BEGIN, Some(&w.enrol), None).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(w.apps().await?, 0);
    Ok(())
}

#[tokio::test]
async fn under_passkey_only_an_enrolment_session_takes_no_app() -> TestResult {
    let w = World::new().await?;
    let pending = w.begin().await?;
    assert_eq!(w.app_offered().await?, json!(true));
    w.set_methods("passkey_only").await?;
    assert_eq!(w.app_offered().await?, json!(false));

    let finish = w.finish(&pending, &code(&pending.seed, w.step()?)).await?;
    assert_eq!(finish.status, StatusCode::FORBIDDEN, "{}", finish.body);
    assert!(finish.cookies.is_empty());
    let begin = w.post(BEGIN, Some(&w.enrol), None).await?;
    assert_eq!(begin.status, StatusCode::FORBIDDEN, "{}", begin.body);
    assert_eq!(w.apps().await?, 0);
    Ok(())
}

/// Only the provider signs people in: an `enrol` session takes no app, also when it began one before. A full session
/// still does.
#[tokio::test]
async fn under_oidc_only_an_enrolment_session_takes_no_app() -> TestResult {
    let w = World::new().await?;
    let pending = w.begin().await?;
    w.set_methods("oidc_only").await?;

    let typed = code(&pending.seed, w.step()?);
    let finish = w.finish(&pending, &typed).await?;
    assert_eq!(finish.status, StatusCode::FORBIDDEN, "{}", finish.body);
    assert!(finish.cookies.is_empty());
    let begin = w.post(BEGIN, Some(&w.enrol), None).await?;
    assert_eq!(begin.status, StatusCode::FORBIDDEN, "{}", begin.body);
    assert_eq!(w.apps().await?, 0);

    let mut admin = w.db.connect_admin().await?;
    sqlx::query("UPDATE sessions SET stage = 'full'")
        .execute(&mut admin)
        .await?;
    let finish = w.finish(&pending, &typed).await?;
    assert_eq!(finish.status, StatusCode::CREATED, "{}", finish.body);
    assert_eq!(w.apps().await?, 1);
    Ok(())
}

/// The method changes and is not committed yet when an enrolment ends: the end waits, reads the new method and opens no
/// full session.
#[tokio::test]
async fn the_end_of_an_enrolment_waits_for_a_change_of_the_sign_in_method() -> TestResult {
    let w = World::new().await?;
    let pending = w.begin().await?;
    let typed = code(&pending.seed, w.step()?);
    let mut tx = w.db.store.organization(w.org).await?;
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await?;
    ways_in::lock_admins(&mut tx, w.org).await?;
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', '\"oidc_only\"')",
    )
    .bind(w.org)
    .execute(&mut *tx)
    .await?;

    let (finish, ()) = tokio::try_join!(w.finish(&pending, &typed), async {
        let mut admin = w.db.connect_admin().await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let waits: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid)))",
            )
            .bind(holder)
            .fetch_one(&mut admin)
            .await?;
            if waits {
                break;
            }
            if tokio::time::Instant::now() > deadline {
                return Err("the end of the enrolment did not wait within 10 s".into());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tx.commit().await?;
        Ok(())
    })?;
    assert_eq!(finish.status, StatusCode::FORBIDDEN, "{}", finish.body);
    assert!(finish.cookies.is_empty());
    assert_eq!(w.apps().await?, 0);
    Ok(())
}

#[tokio::test]
async fn an_install_without_a_secrets_store_answers_unavailable() -> TestResult {
    let w = World::made(false, SignInLimits::default()).await?;
    assert_eq!(w.app_offered().await?, json!(false));
    let refused = w.post(BEGIN, Some(&w.enrol), None).await?;
    assert_eq!(
        refused.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        refused.body
    );
    Ok(())
}

#[tokio::test]
async fn a_code_signs_in_once() -> TestResult {
    let w = World::new().await?;
    let seed = w.enrolled().await?;
    let typed = code(&seed, w.step()?);

    let step = w.step_cookie().await?;
    let signed_in = w.second(&step, &typed).await?;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
    assert_eq!(signed_in.body["state"], "signed_in");
    assert!(signed_in.cookie(session::COOKIE).is_some());

    let step = w.step_cookie().await?;
    let replayed = w.second(&step, &typed).await?;
    assert_eq!(
        replayed.status,
        StatusCode::UNAUTHORIZED,
        "{}",
        replayed.body
    );
    assert!(replayed.cookie(session::COOKIE).is_none());
    Ok(())
}

#[tokio::test]
async fn the_code_the_enrolment_used_does_not_sign_in() -> TestResult {
    let w = World::new().await?;
    let pending = w.begin().await?;
    let typed = code(&pending.seed, w.step()?);
    let done = w.finish(&pending, &typed).await?;
    assert_eq!(done.status, StatusCode::CREATED, "{}", done.body);

    let step = w.step_cookie().await?;
    let replayed = w.second(&step, &typed).await?;
    assert_eq!(
        replayed.status,
        StatusCode::UNAUTHORIZED,
        "{}",
        replayed.body
    );
    Ok(())
}

#[tokio::test]
async fn the_fifth_wrong_code_ends_the_step() -> TestResult {
    let w = World::new().await?;
    let seed = w.enrolled().await?;
    let now = w.step()?;
    let step = w.step_cookie().await?;

    // Another seed's code is one wrong code; a seed whose code the window also takes is passed over.
    let right = [code(&seed, now - 1), code(&seed, now), code(&seed, now + 1)];
    let others = (1_u8..)
        .map(|n| code(&[n; 20], now))
        .find(|typed| !right.contains(typed))
        .ok_or("no other code")?;
    let first = w.second(&step, &others).await?;
    assert_eq!(first.status, StatusCode::UNAUTHORIZED, "{}", first.body);
    assert!(
        first.cookie(STEP_COOKIE).is_none(),
        "the step is still live"
    );

    let wrong = wrong_code(&seed, now);
    for _ in 0..3 {
        let answer = w.second(&step, &wrong).await?;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{}", answer.body);
    }
    let fifth = w.second(&step, &wrong).await?;
    assert_eq!(fifth.status, StatusCode::UNAUTHORIZED, "{}", fifth.body);
    assert_eq!(fifth.cookie(STEP_COOKIE), Some(""), "{:?}", fifth.cookies);

    let late = w.second(&step, &code(&seed, now)).await?;
    assert_eq!(late.status, StatusCode::UNAUTHORIZED, "{}", late.body);
    assert!(late.cookie(session::COOKIE).is_none());
    Ok(())
}

#[tokio::test]
async fn a_persons_tries_are_throttled() -> TestResult {
    let minute = Duration::from_secs(600);
    let w = World::made(
        true,
        SignInLimits::new(
            Limit {
                tries: 100,
                window: minute,
            },
            Limit {
                tries: 3,
                window: minute,
            },
        ),
    )
    .await?;
    let seed = w.enrolled().await?;
    let now = w.step()?;
    let step = w.step_cookie().await?;
    let wrong = wrong_code(&seed, now);
    for _ in 0..3 {
        let answer = w.second(&step, &wrong).await?;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{}", answer.body);
    }
    let throttled = w.second(&step, &code(&seed, now)).await?;
    assert_eq!(
        throttled.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        throttled.body
    );
    Ok(())
}
