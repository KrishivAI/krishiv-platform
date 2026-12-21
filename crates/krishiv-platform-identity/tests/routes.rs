// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The public sign-in routes over HTTP: `GET /auth/setup/{code}`, `POST /auth/setup` and `POST /auth/password`
//! through the frame, against a migrated database. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use jiff::Timestamp;
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, RouteTable};
use krishiv_platform_identity::routes::{self, AuthApi, FAILED_SIGN_IN};
use krishiv_platform_identity::setup::SetupCompute;
use krishiv_platform_identity::throttle::{Limit, SignInLimits};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Setup's compute maker: reads the new workspace in the redeem's transaction (uncommitted, so only that
/// transaction sees it) and records what it was asked, or fails when told to.
#[derive(Debug, Default)]
struct Maker {
    fail: AtomicBool,
    made: Mutex<Vec<(Uuid, Uuid, Uuid, String)>>,
}

impl Maker {
    fn made(&self) -> Vec<(Uuid, Uuid, Uuid, String)> {
        self.made
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl SetupCompute for Maker {
    fn make<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        org_id: Uuid,
        workspace_id: Uuid,
        owner: Uuid,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async move {
            let name: String =
                sqlx::query_scalar("SELECT name FROM workspaces WHERE org_id = $1 AND id = $2")
                    .bind(org_id)
                    .bind(workspace_id)
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::Internal, e.to_string()))?;
            if self.fail.load(Ordering::SeqCst) {
                return Err(ApiError::new(ErrorCode::Internal, "no compute today"));
            }
            self.made
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((org_id, workspace_id, owner, name));
            Ok(())
        })
    }
}

const PASSWORD: &str = "a long enough password";

struct World {
    db: TestDb,
    app: Router,
    /// The peer address the listener gives each request, as `into_make_service_with_connect_info` does.
    peer: Option<SocketAddr>,
}

/// One answer: status, `Set-Cookie` values, body.
struct Answer {
    status: StatusCode,
    cookies: Vec<String>,
    retry_after: Option<String>,
    body: Value,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        Self::limited(SignInLimits::default()).await
    }

    async fn limited(limits: SignInLimits) -> Result<Self, Box<dyn Error>> {
        Self::built(limits, None).await
    }

    /// With setup's compute maker.
    async fn making(maker: Arc<Maker>) -> Result<Self, Box<dyn Error>> {
        Self::built(SignInLimits::default(), Some(maker)).await
    }

    async fn built(
        limits: SignInLimits,
        maker: Option<Arc<Maker>>,
    ) -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let table =
            RouteTable::new(routes::entries()).map_err(|p| format!("the table is valid: {p:?}"))?;
        let mut api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0")
            .with_limits(limits)
            // Denials are counted in this clock's minute: pinned, so a slow case never splits over two.
            .with_clock(Arc::new(ManualClock::at(Timestamp::now())));
        if let Some(maker) = maker {
            api = api.with_setup_compute(maker);
        }
        let app = routes::mount(ApiRouter::<AuthApi>::new(table, Listener::Public))?
            .finish(api, FrameConfig::default())?;
        Ok(Self {
            db,
            app,
            peer: None,
        })
    }

    /// What `platformd init` does: the install identity (once) and one link.
    async fn init(&self, kind: LinkKind) -> Result<(Uuid, String), Box<dyn Error>> {
        let mut tx = self.db.store.cross_organization().await?;
        let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
        let link = mint_link(&mut tx, identity.org_id, kind).await?;
        tx.commit().await?;
        Ok((identity.org_id, link.secret))
    }

    async fn call(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::USER_AGENT, "routes-test/1");
        let body = match body {
            Some(v) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        if let Some(peer) = self.peer {
            request = request.extension(ConnectInfo(peer));
        }
        let response = self.app.clone().oneshot(request.body(body)?).await?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(header::RETRY_AFTER)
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
            retry_after,
            body,
        })
    }

    async fn setup(
        &self,
        code: &str,
        organization: Option<&str>,
        email: &str,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut body =
            json!({"code": code, "name": "Asha Rao", "email": email, "password": PASSWORD});
        if let Some(o) = organization {
            body["organization"] = json!(o);
        }
        self.call("POST", "/api/v1/auth/setup", Some(body)).await
    }

    async fn password(&self, email: &str, password: &str) -> Result<Answer, Box<dyn Error>> {
        self.call(
            "POST",
            "/api/v1/auth/password",
            Some(json!({"email": email, "password": password})),
        )
        .await
    }

    /// `(action, outcome, reason_class, principal_id, details)` of the organization's audit records, oldest first.
    async fn records(
        &self,
        org: Uuid,
    ) -> Result<
        Vec<(
            String,
            String,
            Option<String>,
            Option<String>,
            Option<Value>,
        )>,
        Box<dyn Error>,
    > {
        let mut tx = self.db.store.organization(org).await?;
        let rows = sqlx::query_as(
            "SELECT action, outcome, reason_class, principal_id, details FROM org_audit_records ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }

    async fn scalar(&self, org: Uuid, sql: &'static str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.organization(org).await?;
        let n: i64 = sqlx::query_scalar(sql).fetch_one(&mut *tx).await?;
        tx.rollback().await?;
        Ok(n)
    }
}

/// An error body without its per-request support id.
fn error(body: &Value) -> Value {
    let mut body = body.clone();
    if let Some(e) = body.get_mut("error").and_then(Value::as_object_mut) {
        e.remove("support_id");
    }
    if let Some(e) = body.as_object_mut() {
        e.remove("support_id");
    }
    body
}

fn code(body: &Value) -> Option<&str> {
    body.pointer("/error/code")
        .or_else(|| body.get("code"))
        .and_then(Value::as_str)
}

#[tokio::test]
async fn the_setup_page_reads_a_live_link_and_one_404_for_every_other_code() -> TestResult {
    let world = World::new().await?;
    let before_init = world
        .call("GET", "/api/v1/auth/setup/nothing-yet", None)
        .await?;
    assert_eq!(before_init.status, StatusCode::NOT_FOUND);

    let (_, code_text) = world.init(LinkKind::Setup).await?;
    let live = world
        .call("GET", &format!("/api/v1/auth/setup/{code_text}"), None)
        .await?;
    assert_eq!(live.status, StatusCode::OK, "{}", live.body);
    assert_eq!(live.body["kind"], "setup");
    assert_eq!(live.body["host"], "krishiv.example.com");
    assert_eq!(live.body["version"], "0.1.0");
    assert!(
        live.body["expires_at"]
            .as_str()
            .is_some_and(|t| t.ends_with('Z'))
    );
    // Reading the link leaves it live.
    let again = world
        .call("GET", &format!("/api/v1/auth/setup/{code_text}"), None)
        .await?;
    assert_eq!(again.status, StatusCode::OK);

    let unknown = world
        .call("GET", "/api/v1/auth/setup/not-a-code", None)
        .await?;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(error(&unknown.body), error(&before_init.body));
    assert!(
        world
            .setup(&code_text, Some("Acme"), "asha@example.com")
            .await?
            .status
            .is_success()
    );
    let used = world
        .call("GET", &format!("/api/v1/auth/setup/{code_text}"), None)
        .await?;
    assert_eq!(used.status, StatusCode::NOT_FOUND);
    assert_eq!(error(&used.body), error(&unknown.body));
    Ok(())
}

#[tokio::test]
async fn setup_answers_the_restricted_session_once_and_records_it() -> TestResult {
    let world = World::new().await?;
    let (org, code_text) = world.init(LinkKind::Setup).await?;

    let made = world
        .setup(&code_text, Some("  Acme "), "Asha@Example.com")
        .await?;
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    assert_eq!(made.body, json!({"state": "enrol"}));
    assert_eq!(made.cookies.len(), 1);
    let cookie = &made.cookies[0];
    assert!(cookie.starts_with("krishiv_session=kses_"), "{cookie}");
    assert!(
        cookie.contains("HttpOnly") && cookie.contains("Secure") && cookie.contains("Max-Age=900"),
        "{cookie}"
    );
    assert_eq!(
        world
            .scalar(org, "SELECT count(*) FROM sessions WHERE stage = 'enrol'")
            .await?,
        1
    );

    let records = world.records(org).await?;
    assert_eq!(records.len(), 1, "{records:?}");
    let (action, outcome, reason, principal, details) = &records[0];
    assert_eq!(action, "organization.setup");
    assert_eq!(outcome, "allowed");
    assert_eq!(reason, &None);
    assert!(
        principal.as_deref().is_some_and(|p| p.starts_with("usr_")),
        "{principal:?}"
    );
    assert_eq!(details, &Some(json!({"link": "setup"})));
    let mut tx = world.db.store.organization(org).await?;
    let (object, object_name, principal_name, agent): (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT object_id, object_name, principal_name, user_agent FROM org_audit_records",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert!(object.is_some_and(|o| o.starts_with("org_")));
    assert_eq!(object_name.as_deref(), Some("Acme"));
    assert_eq!(principal_name.as_deref(), Some("Asha Rao"));
    assert_eq!(agent.as_deref(), Some("routes-test/1"));

    // The link works once.
    let second = world
        .setup(&code_text, Some("Acme"), "ravi@example.com")
        .await?;
    assert_eq!(second.status, StatusCode::NOT_FOUND);
    assert!(second.cookies.is_empty());
    assert_eq!(world.records(org).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_refused_setup_leaves_the_link_unused() -> TestResult {
    let world = World::new().await?;
    let (org, code_text) = world.init(LinkKind::Setup).await?;

    let no_org = world.setup(&code_text, None, "asha@example.com").await?;
    assert_eq!(no_org.status, StatusCode::BAD_REQUEST, "{}", no_org.body);
    assert_eq!(code(&no_org.body), Some("invalid_request"));
    assert!(
        no_org.body.to_string().contains("organization"),
        "{}",
        no_org.body
    );

    let bad_email = world.setup(&code_text, Some("Acme"), "no-at-sign").await?;
    assert_eq!(
        bad_email.status,
        StatusCode::BAD_REQUEST,
        "{}",
        bad_email.body
    );
    assert!(
        bad_email.body.to_string().contains("\"email\""),
        "{}",
        bad_email.body
    );

    let short = world
        .call(
            "POST",
            "/api/v1/auth/setup",
            Some(json!({"code": code_text, "organization": "Acme", "name": "Asha", "email": "a@example.com", "password": "short"})),
        )
        .await?;
    assert_eq!(short.status, StatusCode::BAD_REQUEST, "{}", short.body);
    assert!(
        short.body.to_string().contains("\"password\""),
        "{}",
        short.body
    );
    assert!(short.cookies.is_empty());

    let unknown_field = world
        .call(
            "POST",
            "/api/v1/auth/setup",
            Some(json!({"code": code_text, "organization": "Acme", "name": "A", "email": "a@example.com", "password": PASSWORD, "role": "x"})),
        )
        .await?;
    assert_eq!(unknown_field.status, StatusCode::BAD_REQUEST);

    assert!(world.records(org).await?.is_empty());
    let made = world
        .setup(&code_text, Some("Acme"), "asha@example.com")
        .await?;
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    Ok(())
}

#[tokio::test]
async fn a_recover_link_for_an_active_address_is_409_and_stays_unused() -> TestResult {
    let world = World::new().await?;
    let (org, setup_code) = world.init(LinkKind::Setup).await?;
    assert!(
        world
            .setup(&setup_code, Some("Acme"), "asha@example.com")
            .await?
            .status
            .is_success()
    );
    let (_, recover_code) = world.init(LinkKind::Recover).await?;

    let named = world
        .setup(&recover_code, Some("Acme"), "ravi@example.com")
        .await?;
    assert_eq!(named.status, StatusCode::BAD_REQUEST, "{}", named.body);
    let taken = world.setup(&recover_code, None, "ASHA@example.com").await?;
    assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);
    assert_eq!(code(&taken.body), Some("conflict"));

    let recovered = world.setup(&recover_code, None, "ravi@example.com").await?;
    assert_eq!(recovered.status, StatusCode::OK, "{}", recovered.body);
    let records = world.records(org).await?;
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[1].4, Some(json!({"link": "recover"})));
    Ok(())
}

#[tokio::test]
async fn setup_makes_its_compute_in_the_redeem_and_a_failure_undoes_it_all() -> TestResult {
    let maker = Arc::new(Maker::default());
    let world = World::making(maker.clone()).await?;
    let (org, code_text) = world.init(LinkKind::Setup).await?;

    maker.fail.store(true, Ordering::SeqCst);
    let failed = world
        .setup(&code_text, Some("Acme"), "asha@example.com")
        .await?;
    assert_eq!(
        failed.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{}",
        failed.body
    );
    assert!(failed.cookies.is_empty());
    assert!(world.records(org).await?.is_empty());
    assert!(maker.made().is_empty());

    // The link stayed unused: setup works once the maker does, in the redeem's own transaction.
    maker.fail.store(false, Ordering::SeqCst);
    let made = world
        .setup(&code_text, Some("Acme"), "asha@example.com")
        .await?;
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    let asked = maker.made();
    assert_eq!(asked.len(), 1, "{asked:?}");
    let (asked_org, ws, owner, name) = &asked[0];
    assert_eq!((asked_org, name.as_str()), (&org, "default"));
    let mut tx = world.db.store.workspace(org, *ws).await?;
    let admin: Uuid =
        sqlx::query_scalar("SELECT principal_id FROM workspace_members WHERE workspace_id = $1")
            .bind(ws)
            .fetch_one(&mut *tx)
            .await?;
    tx.rollback().await?;
    assert_eq!(owner, &admin);

    // A recover link makes no compute.
    let (_, recover_code) = world.init(LinkKind::Recover).await?;
    let recovered = world.setup(&recover_code, None, "ravi@example.com").await?;
    assert_eq!(recovered.status, StatusCode::OK, "{}", recovered.body);
    assert_eq!(maker.made().len(), 1);
    Ok(())
}

/// A row of `install_audit_records`: action, outcome, reason, principal, `details.state`, client address.
type InstallRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

#[tokio::test]
async fn every_failed_password_sign_in_answers_the_same_and_records_its_reason() -> TestResult {
    let mut world = World::new().await?;
    // A peer address, so every failure goes through section 5.4's counters as served.
    world.peer = Some("203.0.113.7:40000".parse()?);
    let before_init = world.password("asha@example.com", PASSWORD).await?;
    assert_eq!(before_init.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        before_init
            .body
            .pointer("/error/message")
            .or(before_init.body.get("message")),
        Some(&json!(FAILED_SIGN_IN))
    );
    // Section 2 item 5: a failed sign-in with no organization is a row of `install_audit_records`, with no
    // principal, counted under the install's three keys (section 5.4).
    let mut admin = world.db.connect_admin().await?;
    let install: Vec<InstallRow> = sqlx::query_as(
        "SELECT action, outcome, reason_class, principal_id, details->>'state', host(client_ip) \
             FROM install_audit_records ORDER BY at, id",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(
        install,
        [(
            "session.sign_in".to_owned(),
            "denied".to_owned(),
            Some("unknown_address".to_owned()),
            None,
            Some("failed".to_owned()),
            Some("203.0.113.7".to_owned()),
        )]
    );
    let counted: Vec<(String, i64)> =
        sqlx::query_as("SELECT key_level, count FROM install_denial_counts ORDER BY key_level")
            .fetch_all(&mut admin)
            .await?;
    assert_eq!(
        counted,
        [
            ("identical".to_owned(), 1),
            ("install".to_owned(), 1),
            ("source_address".to_owned(), 1),
        ]
    );

    let (org, code_text) = world.init(LinkKind::Setup).await?;
    // After `init`, before the link is redeemed: no organization row yet, the same answer (it was a 500: the
    // record had no organization to belong to).
    let before_setup = world.password("asha@example.com", PASSWORD).await?;
    assert_eq!(
        before_setup.status,
        StatusCode::UNAUTHORIZED,
        "{}",
        before_setup.body
    );
    assert_eq!(error(&before_setup.body), error(&before_init.body));
    // Section 2 item 5's second entry point: a row of `install_audit_records` too.
    let install_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM install_audit_records WHERE action = 'session.sign_in' \
         AND reason_class = 'unknown_address'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(install_rows, 2);
    assert!(
        world
            .setup(&code_text, Some("Acme"), "asha@example.com")
            .await?
            .status
            .is_success()
    );

    let wrong = world
        .password("asha@example.com", "not the password at all")
        .await?;
    let unknown = world.password("nobody@example.com", PASSWORD).await?;
    for answer in [&wrong, &unknown] {
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{}", answer.body);
        assert!(answer.cookies.is_empty());
        assert_eq!(error(&answer.body), error(&before_init.body));
    }

    // Inside the window a right password opens a restricted session.
    let right = world.password("ASHA@example.com", PASSWORD).await?;
    assert_eq!(right.status, StatusCode::OK, "{}", right.body);
    assert_eq!(right.body, json!({"state": "enrol"}));
    assert!(right.cookies[0].starts_with("krishiv_session=kses_"));

    // Outside it, the same answer as a wrong password.
    let mut tx = world.db.store.organization(org).await?;
    sqlx::query("UPDATE principals SET enrol_until = clock_timestamp() - interval '1 second'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let closed = world.password("asha@example.com", PASSWORD).await?;
    assert_eq!(closed.status, StatusCode::UNAUTHORIZED);
    assert_eq!(error(&closed.body), error(&wrong.body));

    let records = world.records(org).await?;
    let sign_ins: Vec<_> = records
        .iter()
        .filter(|r| r.0 == "session.sign_in")
        .map(|r| (r.1.as_str(), r.2.as_deref(), r.3.is_some()))
        .collect();
    assert_eq!(
        sign_ins,
        [
            // Section 5.1 rule 3: a failed sign-in stores no principal, even when the address is a person's.
            ("denied", Some("wrong_password"), false),
            ("denied", Some("unknown_address"), false),
            ("allowed", None, true),
            ("denied", Some("second_factor_missing"), false),
        ]
    );
    Ok(())
}

/// The identical key's counter row: `(count, rows_written)`.
type Counted = Vec<(String, i64, i64)>;

/// Section 5.4 past a cap: eleven wrong tries at one address from one peer in one minute answer the same eleven
/// times, write ten `session.sign_in` rows and only count the eleventh, on the path before any organization
/// (`install_denial_counts`) and inside one (`org_audit_denial_counts`); each summary the sweep writes carries the
/// rows' action, so a reader filtering by action sees every denial in a row or a summary.
#[tokio::test]
async fn past_the_cap_a_failed_sign_in_is_counted_and_its_summary_has_the_rows_action() -> TestResult
{
    let mut world = World::limited(limits(100, 100)).await?;
    world.peer = Some("203.0.113.7:40000".parse()?);
    let mut admin = world.db.connect_admin().await?;

    // Before `init` a try counts on the install path (`install_denial_count`), which reads the database's minute,
    // not `AuthApi`'s clock: frozen, so the 11 tries cannot split over a minute edge.
    world.db.freeze_denial_minute().await?;
    let first = world.password("asha@example.com", PASSWORD).await?;
    for _ in 0..10 {
        let again = world.password("asha@example.com", PASSWORD).await?;
        assert_eq!(again.status, StatusCode::UNAUTHORIZED);
        assert_eq!(error(&again.body), error(&first.body));
    }
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM install_audit_records WHERE action = 'session.sign_in' \
         AND reason_class = 'unknown_address'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(rows, 10);
    let identical: Counted = sqlx::query_as(
        "SELECT key_level, count, rows_written FROM install_denial_counts WHERE key_level = 'identical'",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(identical, [("identical".to_owned(), 11, 10)]);
    sqlx::query("UPDATE install_denial_counts SET minute = minute - interval '10 minutes'")
        .execute(&mut admin)
        .await?;
    let swept: i32 = sqlx::query_scalar("SELECT install_denial_sweep(100)")
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(swept, 3);
    let summaries: Vec<(String, Option<i64>)> = sqlx::query_as(
        "SELECT action, repeat_count FROM install_audit_records WHERE reason_class = 'many_attempts'",
    )
    .fetch_all(&mut admin)
    .await?;
    assert!(!summaries.is_empty());
    for summary in &summaries {
        assert_eq!(summary, &("session.sign_in".to_owned(), Some(1)));
    }

    let (org, code_text) = world.init(LinkKind::Setup).await?;
    assert!(
        world
            .setup(&code_text, Some("Acme"), "asha@example.com")
            .await?
            .status
            .is_success()
    );
    let wrong = "not the password at all";
    for _ in 0..11 {
        let answer = world.password("asha@example.com", wrong).await?;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
        assert_eq!(error(&answer.body), error(&first.body));
    }
    let wrong_rows = world
        .records(org)
        .await?
        .iter()
        .filter(|r| r.0 == "session.sign_in" && r.2.as_deref() == Some("wrong_password"))
        .count();
    assert_eq!(wrong_rows, 10);
    let identical: Counted = sqlx::query_as(
        "SELECT key_level, count, rows_written FROM org_audit_denial_counts WHERE key_level = 'identical'",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(identical, [("identical".to_owned(), 11, 10)]);
    sqlx::query("UPDATE org_audit_denial_counts SET minute = minute - interval '10 minutes'")
        .execute(&mut admin)
        .await?;
    let mut tx = world.db.store.cross_organization().await?;
    while krishiv_platform_store::records::denials::sweep_denials(&mut tx, 100).await? > 0 {}
    tx.commit().await?;
    let summaries: Vec<String> = world
        .records(org)
        .await?
        .into_iter()
        .filter(|r| r.4.as_ref().is_some_and(|d| d.get("minute").is_some()))
        .map(|r| r.0)
        .collect();
    assert!(!summaries.is_empty());
    assert!(
        summaries.iter().all(|a| a == "session.sign_in"),
        "{summaries:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_person_with_a_second_step_gets_the_step_cookie() -> TestResult {
    let world = World::new().await?;
    let (org, code_text) = world.init(LinkKind::Setup).await?;
    assert!(
        world
            .setup(&code_text, Some("Acme"), "asha@example.com")
            .await?
            .status
            .is_success()
    );
    let mut tx = world.db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
         SELECT org_id, gen_random_uuid(), id, 'totp', '\\x00' FROM principals",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let step = world.password("asha@example.com", PASSWORD).await?;
    assert_eq!(step.status, StatusCode::OK, "{}", step.body);
    assert_eq!(
        step.body,
        json!({"state": "second_step", "second_steps": ["totp"]})
    );
    assert_eq!(step.cookies.len(), 1);
    assert!(
        step.cookies[0].starts_with("krishiv_step=kstp_"),
        "{}",
        step.cookies[0]
    );
    Ok(())
}

#[tokio::test]
async fn password_sign_in_off_is_403_with_its_class() -> TestResult {
    let world = World::new().await?;
    let (org, code_text) = world.init(LinkKind::Setup).await?;
    assert!(
        world
            .setup(&code_text, Some("Acme"), "asha@example.com")
            .await?
            .status
            .is_success()
    );
    let mut conn = world.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', to_jsonb('passkey_only'::text)::text)",
    )
    .bind(org)
    .execute(&mut conn)
    .await?;

    let off = world.password("asha@example.com", PASSWORD).await?;
    assert_eq!(off.status, StatusCode::FORBIDDEN, "{}", off.body);
    assert!(
        off.body
            .to_string()
            .contains("KRISHIV_PASSWORD_SIGN_IN_OFF"),
        "{}",
        off.body
    );
    // Section 5.1 rule 3: the refused method is a sign-in attempt and is recorded, with no principal.
    let records = world.records(org).await?;
    let refused: Vec<_> = records
        .iter()
        .filter(|r| r.0 == "session.sign_in")
        .map(|r| (r.1.as_str(), r.2.as_deref(), r.3.is_some(), r.4.clone()))
        .collect();
    assert_eq!(
        refused,
        [(
            "denied",
            Some("password_sign_in_off"),
            false,
            Some(json!({"method": "password", "state": "failed"}))
        )]
    );
    Ok(())
}

fn limits(per_peer: u32, per_address: u32) -> SignInLimits {
    let window = Duration::from_secs(600);
    SignInLimits::new(
        Limit {
            tries: per_peer,
            window,
        },
        Limit {
            tries: per_address,
            window,
        },
    )
}

#[tokio::test]
async fn the_tries_at_one_address_are_limited_alike_known_or_not_and_a_sign_in_clears_them()
-> TestResult {
    let world = World::limited(limits(100, 2)).await?;
    let (org, code_text) = world.init(LinkKind::Setup).await?;
    assert!(
        world
            .setup(&code_text, Some("Acme"), "asha@example.com")
            .await?
            .status
            .is_success()
    );

    // A right password clears the address's tries: two more wrong ones are still 401.
    assert_eq!(
        world.password("asha@example.com", "wrong").await?.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        world.password("asha@example.com", PASSWORD).await?.status,
        StatusCode::OK
    );
    for _ in 0..2 {
        assert_eq!(
            world.password("Asha@Example.com", "wrong").await?.status,
            StatusCode::UNAUTHORIZED
        );
    }
    // The third try is refused before the password is read, a right one too.
    let known = world.password("asha@example.com", PASSWORD).await?;
    assert_eq!(
        known.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        known.body
    );
    assert!(known.cookies.is_empty());
    let wait: u64 = known
        .retry_after
        .as_deref()
        .ok_or("no Retry-After")?
        .parse()?;
    assert!((1..=600).contains(&wait), "{wait}");
    assert_eq!(code(&known.body), Some("rate_limited"));
    assert_eq!(
        known.body.pointer("/error/details/reason"),
        Some(&json!("address_tried"))
    );

    // An address nobody has is limited the same way and answers the same.
    for _ in 0..2 {
        assert_eq!(
            world.password("nobody@example.com", PASSWORD).await?.status,
            StatusCode::UNAUTHORIZED
        );
    }
    let unknown = world.password("nobody@example.com", PASSWORD).await?;
    assert_eq!(unknown.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(error(&unknown.body), error(&known.body));

    // A refused try reads nothing and records nothing: six tries were answered, two refused.
    let recorded = world
        .records(org)
        .await?
        .iter()
        .filter(|r| r.0 == "session.sign_in")
        .count();
    assert_eq!(recorded, 6);
    Ok(())
}

#[tokio::test]
async fn each_route_limits_the_requests_of_one_peer_address() -> TestResult {
    let mut world = World::limited(limits(3, 100)).await?;
    let (_, code_text) = world.init(LinkKind::Setup).await?;
    world.peer = Some("192.0.2.7:40000".parse()?);
    for _ in 0..3 {
        let answer = world
            .call("GET", "/api/v1/auth/setup/ksl_unknown", None)
            .await?;
        assert_eq!(answer.status, StatusCode::NOT_FOUND);
    }
    let refused = world
        .call("GET", "/api/v1/auth/setup/ksl_unknown", None)
        .await?;
    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(refused.retry_after.is_some());
    assert_eq!(
        refused.body.pointer("/error/details/reason"),
        Some(&json!("peer_address"))
    );
    // A live code is refused too: the limit comes first.
    let live = format!("/api/v1/auth/setup/{code_text}");
    assert_eq!(
        world.call("GET", &live, None).await?.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    // Another route has its own count, as has another peer.
    let other_route = world.password("asha@example.com", PASSWORD).await?;
    assert_eq!(
        other_route.status,
        StatusCode::UNAUTHORIZED,
        "{}",
        other_route.body
    );
    world.peer = Some("192.0.2.8:40000".parse()?);
    assert_eq!(world.call("GET", &live, None).await?.status, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn setup_tries_at_one_address_are_limited() -> TestResult {
    let world = World::limited(limits(100, 2)).await?;
    let (org, code_text) = world.init(LinkKind::Setup).await?;
    for _ in 0..2 {
        let wrong = world
            .setup("ksl_not_the_code", Some("Acme"), "asha@example.com")
            .await?;
        assert!(wrong.status.is_client_error(), "{}", wrong.body);
        assert_ne!(wrong.status, StatusCode::TOO_MANY_REQUESTS);
    }
    let refused = world
        .setup(&code_text, Some("Acme"), "asha@example.com")
        .await?;
    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS);
    // The right code was never read: the link is still live for another address.
    assert!(
        world
            .setup(&code_text, Some("Acme"), "ravi@example.com")
            .await?
            .status
            .is_success()
    );
    assert_eq!(
        world
            .scalar(org, "SELECT count(*) FROM principals WHERE kind = 'person'")
            .await?,
        1
    );
    Ok(())
}

/// The set holds the `platform` keys that still verify and nothing else; it needs no caller and works before setup.
#[tokio::test]
async fn the_key_set_holds_the_live_platform_keys_only() -> TestResult {
    let world = World::new().await?;
    let empty = world.call("GET", "/api/v1/auth/keys", None).await?;
    assert_eq!(empty.status, StatusCode::OK, "{}", empty.body);
    assert_eq!(empty.body, json!({"keys": []}));

    let mut admin = world.db.connect_admin().await?;
    for (seed, issuer, kid, state) in [
        (1_u8, "platform", "b-current", "current"),
        (2, "platform", "a-next", "next"),
        (3, "platform", "c-previous", "previous"),
        (4, "platform", "d-retired", "retired"),
        (5, "app-identity", "e-app", "current"),
    ] {
        let key = p256::ecdsa::SigningKey::from_slice(&[seed; 32])?;
        sqlx::query("INSERT INTO signing_keys VALUES ($1, $2, $3, $4, now(), NULL)")
            .bind(issuer)
            .bind(kid)
            .bind(key.verifying_key().to_sec1_bytes().into_vec())
            .bind(state)
            .execute(&mut admin)
            .await?;
    }
    let set = world.call("GET", "/api/v1/auth/keys", None).await?;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    let keys = set.body["keys"].as_array().ok_or("keys")?;
    let kids: Vec<&Value> = keys.iter().map(|k| &k["kid"]).collect();
    assert_eq!(kids, ["a-next", "b-current", "c-previous"]);
    for key in keys {
        let mut members: Vec<&str> = key
            .as_object()
            .ok_or("a key")?
            .keys()
            .map(String::as_str)
            .collect();
        members.sort_unstable();
        // The public members only: no `d`.
        assert_eq!(members, ["alg", "crv", "kid", "kty", "use", "x", "y"]);
    }

    // A broken row is an error, not a set with a key missing.
    sqlx::query("UPDATE signing_keys SET public_key = '\\x00' WHERE kid = 'a-next'")
        .execute(&mut admin)
        .await?;
    let broken = world.call("GET", "/api/v1/auth/keys", None).await?;
    assert_eq!(broken.status, StatusCode::INTERNAL_SERVER_ERROR);
    Ok(())
}
