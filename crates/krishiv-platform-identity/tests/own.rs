// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The caller's sessions and tokens over HTTP (section 8 row 6 first half): the authentication layer finds the
//! cookie or the bearer token on every request; sign-out, the session list and delete, sign out everywhere, and
//! the personal token list, create and delete, through the frame against a migrated database. Needs
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use krishiv_platform_api::{
    ApiRouter, CSRF_HEADER, EXPECTED_PERSON_HEADER, FrameConfig, Listener, OTHER_PERSON, RouteTable,
};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::credential::recovery;
use krishiv_platform_identity::own::{self, OwnPrincipal, SESSION_REQUIRED, TOKEN_SCOPE};
use krishiv_platform_identity::routes::{self, AuthApi};
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{NoticeId, PersonId, PlatformId};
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
    /// The setup link's restricted (`enrol`) session.
    enrol_cookie: String,
}

/// One answer: status, `Set-Cookie` values, body.
struct Answer {
    status: StatusCode,
    cookies: Vec<String>,
    body: Value,
}

/// What a request presents.
#[derive(Clone, Copy)]
enum As<'a> {
    Nobody,
    Cookie(&'a str),
    Bearer(&'a str),
}

impl World {
    /// The routes of [`routes`] and [`own`] behind the authentication layer, and an organization whose first person
    /// redeemed the setup link (which leaves an `enrol` session).
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0");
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
        let enrol = session::open(
            &mut made.tx,
            made.org_id,
            made.principal_id,
            Stage::Enrol,
            &origin,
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

    /// A full session of the person, as a second step would open it; its cookie text.
    async fn full_session(&self, client: &str) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let origin = Origin {
            client: Some(client),
            address: Some("192.0.2.7"),
        };
        let opened = session::open(&mut tx, self.org, self.person, Stage::Full, &origin).await?;
        tx.commit().await?;
        Ok(opened.text.expose().to_owned())
    }

    /// A token of `kind` and `scope` for the person, made by the library; its text.
    async fn token(&self, kind: TokenKind, scope: TokenScope) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let made = token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind,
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
    ) -> Result<Answer, Box<dyn Error>> {
        self.call_for(&[], method, uri, who, body).await
    }

    /// [`Self::call`] with an [`EXPECTED_PERSON_HEADER`] of each of `expected`.
    async fn call_for(
        &self,
        expected: &[&str],
        method: &str,
        uri: &str,
        who: As<'_>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::USER_AGENT, "own-test/1");
        for person in expected {
            request = request.header(EXPECTED_PERSON_HEADER, *person);
        }
        match who {
            As::Nobody => {}
            As::Cookie(text) => {
                request = request
                    .header(
                        header::COOKIE,
                        format!("other=1; {}={text}", session::COOKIE),
                    )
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

    /// `(action, object_id, details)` of the organization's allowed audit records with `action`, oldest first.
    async fn records(
        &self,
        action: &str,
    ) -> Result<Vec<(String, Option<String>, Option<Value>)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows = sqlx::query_as(
            "SELECT action, object_id, details FROM org_audit_records WHERE action = $1 AND outcome = 'allowed' ORDER BY at, id",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }

    /// `(outcome, reason_class, object_id)` of the organization's audit records with `action` that are not allowed
    /// ones, oldest first.
    async fn refusals(
        &self,
        action: &str,
    ) -> Result<Vec<(String, Option<String>, Option<String>)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows = sqlx::query_as(
            "SELECT outcome, reason_class, object_id FROM org_audit_records \
             WHERE action = $1 AND outcome <> 'allowed' ORDER BY at, id",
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

/// The cookie was removed (`Max-Age=0`).
fn clears(answer: &Answer) -> bool {
    answer
        .cookies
        .iter()
        .any(|c| c.starts_with(&format!("{}=;", session::COOKIE)) && c.contains("Max-Age=0"))
}

#[tokio::test]
async fn a_deleted_token_fails_on_the_next_request() -> TestResult {
    let world = World::new().await?;
    let cookie = world.full_session("browser").await?;
    let made = world
        .call(
            "POST",
            "/api/v1/me/tokens",
            As::Cookie(&cookie),
            Some(json!({"name": "airflow", "scope": "write"})),
        )
        .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let secret = made.body["secret"].as_str().ok_or("a secret")?.to_owned();
    let id = made.body["token"]["id"].as_str().ok_or("an id")?.to_owned();
    assert!(secret.starts_with("kpat_"));

    let listed = world
        .call("GET", "/api/v1/me/tokens", As::Bearer(&secret), None)
        .await?;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body["items"][0]["id"], id.as_str());
    assert!(listed.body["items"][0].get("secret").is_none());

    let deleted = world
        .call(
            "DELETE",
            &format!("/api/v1/me/tokens/{id}"),
            As::Cookie(&cookie),
            None,
        )
        .await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);

    let after = world
        .call("GET", "/api/v1/me/tokens", As::Bearer(&secret), None)
        .await?;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
    assert_eq!(code(&after.body), Some("unauthenticated"));

    let again = world
        .call(
            "DELETE",
            &format!("/api/v1/me/tokens/{id}"),
            As::Cookie(&cookie),
            None,
        )
        .await?;
    assert_eq!(again.status, StatusCode::NOT_FOUND);

    let created = world.records("token.create").await?;
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].1.as_deref(), Some(id.as_str()));
    assert_eq!(
        created[0].2,
        Some(json!({"kind": "personal", "scope": "write"}))
    );
    let deletes = world.records("token.delete").await?;
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0].1.as_deref(), Some(id.as_str()));
    let mut tx = world.db.store.organization(world.org).await?;
    let (client, token_id): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT client, token_id FROM org_audit_records WHERE action = 'token.delete'",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(client.as_deref(), Some("console"));
    assert_eq!(token_id, None);
    Ok(())
}

#[tokio::test]
async fn a_token_makes_no_token_and_a_read_token_changes_nothing() -> TestResult {
    let world = World::new().await?;
    let write = world.token(TokenKind::Personal, TokenScope::Write).await?;
    let read = world.token(TokenKind::Personal, TokenScope::Read).await?;

    let minted = world
        .call(
            "POST",
            "/api/v1/me/tokens",
            As::Bearer(&write),
            Some(json!({"name": "wider", "scope": "write"})),
        )
        .await?;
    assert_eq!(minted.status, StatusCode::FORBIDDEN, "{}", minted.body);
    assert_eq!(class(&minted.body), Some(SESSION_REQUIRED));

    let listed = world
        .call("GET", "/api/v1/me/tokens", As::Bearer(&read), None)
        .await?;
    assert_eq!(listed.status, StatusCode::OK);
    let mine = listed.body["items"]
        .as_array()
        .ok_or("items")?
        .iter()
        .filter_map(|t| t["id"].as_str())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(mine.len(), 2);

    for (method, uri) in [
        ("DELETE", format!("/api/v1/me/tokens/{}", mine[0])),
        ("POST", "/api/v1/me/sessions:revoke-all".to_owned()),
    ] {
        let refused = world.call(method, &uri, As::Bearer(&read), None).await?;
        assert_eq!(
            refused.status,
            StatusCode::FORBIDDEN,
            "{uri}: {}",
            refused.body
        );
        assert_eq!(class(&refused.body), Some(TOKEN_SCOPE));
    }
    // A write token may take power away: its own deletion ends it.
    let own_id = listed.body["items"]
        .as_array()
        .ok_or("items")?
        .iter()
        .find(|t| t["scope"] == "write")
        .and_then(|t| t["id"].as_str())
        .ok_or("the write token")?
        .to_owned();
    let gone = world
        .call(
            "DELETE",
            &format!("/api/v1/me/tokens/{own_id}"),
            As::Bearer(&write),
            None,
        )
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    let after = world
        .call("GET", "/api/v1/me/tokens", As::Bearer(&write), None)
        .await?;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
async fn no_or_a_malformed_credential_is_no_caller() -> TestResult {
    let world = World::new().await?;
    let cookie = world.full_session("browser").await?;
    for who in [
        As::Nobody,
        As::Bearer("kpat_not-a-token"),
        As::Bearer(&cookie),
        As::Cookie("kses_not-a-session"),
    ] {
        let answer = world.call("GET", "/api/v1/me/sessions", who, None).await?;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{}", answer.body);
    }
    // A bearer header wins over a good cookie: the cookie is never read beside it.
    let request = Request::builder()
        .method("GET")
        .uri("/api/v1/me/sessions")
        .header(header::COOKIE, format!("{}={cookie}", session::COOKIE))
        .header(header::AUTHORIZATION, "Bearer nothing")
        .body(Body::empty())?;
    let response = world.app.clone().oneshot(request).await?;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
async fn the_session_list_marks_this_one_and_a_delete_ends_one() -> TestResult {
    let world = World::new().await?;
    let first = world.full_session("browser one").await?;
    let second = world.full_session("browser two").await?;

    let listed = world
        .call("GET", "/api/v1/me/sessions", As::Cookie(&first), None)
        .await?;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let items = listed.body["items"].as_array().ok_or("items")?;
    // The setup link's enrol session is the person's too.
    assert_eq!(items.len(), 3);
    let current: Vec<&Value> = items.iter().filter(|s| s["current"] == true).collect();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0]["client"], "browser one");
    assert_eq!(current[0]["address"], "192.0.2.7");
    let other = items
        .iter()
        .find(|s| s["client"] == "browser two")
        .and_then(|s| s["id"].as_str())
        .ok_or("the second session")?
        .to_owned();

    let ended = world
        .call(
            "DELETE",
            &format!("/api/v1/me/sessions/{other}"),
            As::Cookie(&first),
            None,
        )
        .await?;
    assert_eq!(ended.status, StatusCode::NO_CONTENT, "{}", ended.body);
    assert!(
        !clears(&ended),
        "another session's delete keeps this cookie"
    );
    let gone = world
        .call("GET", "/api/v1/me/sessions", As::Cookie(&second), None)
        .await?;
    assert_eq!(gone.status, StatusCode::UNAUTHORIZED);
    let unknown = world
        .call(
            "DELETE",
            &format!("/api/v1/me/sessions/{other}"),
            As::Cookie(&first),
            None,
        )
        .await?;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    let malformed = world
        .call(
            "DELETE",
            "/api/v1/me/sessions/nothing",
            As::Cookie(&first),
            None,
        )
        .await?;
    assert_eq!(malformed.status, StatusCode::NOT_FOUND);

    let this = current[0]["id"].as_str().ok_or("this session")?.to_owned();
    let own = world
        .call(
            "DELETE",
            &format!("/api/v1/me/sessions/{this}"),
            As::Cookie(&first),
            None,
        )
        .await?;
    assert_eq!(own.status, StatusCode::NO_CONTENT);
    assert!(clears(&own), "ending this session clears its cookie");
    let records = world.records("session.delete").await?;
    assert_eq!(records.len(), 2);
    assert_eq!(records[1].2, Some(json!({"current": "true"})));
    Ok(())
}

#[tokio::test]
async fn the_lists_page_by_their_token() -> TestResult {
    let world = World::new().await?;
    let cookie = world.full_session("browser").await?;
    let mut seen = Vec::new();
    let mut uri = "/api/v1/me/sessions?page_size=1".to_owned();
    loop {
        let page = world.call("GET", &uri, As::Cookie(&cookie), None).await?;
        assert_eq!(page.status, StatusCode::OK, "{}", page.body);
        let items = page.body["items"].as_array().ok_or("items")?;
        assert_eq!(items.len(), 1);
        seen.push(items[0]["id"].clone());
        match page.body["next_page_token"].as_str() {
            Some(next) => uri = format!("/api/v1/me/sessions?page_size=1&page_token={next}"),
            None => break,
        }
    }
    assert_eq!(seen.len(), 2);
    assert_ne!(seen[0], seen[1]);

    let foreign = world
        .call(
            "GET",
            "/api/v1/me/tokens?page_token=7b7d",
            As::Cookie(&cookie),
            None,
        )
        .await?;
    assert_eq!(foreign.status, StatusCode::BAD_REQUEST);
    let oversize = world
        .call(
            "GET",
            "/api/v1/me/tokens?page_size=100000",
            As::Cookie(&cookie),
            None,
        )
        .await?;
    assert_eq!(oversize.status, StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn sign_out_ends_this_session_full_or_restricted_and_clears_the_cookie() -> TestResult {
    let world = World::new().await?;
    let cookie = world.full_session("browser").await?;
    let out = world
        .call("POST", "/api/v1/auth/sign-out", As::Cookie(&cookie), None)
        .await?;
    assert_eq!(out.status, StatusCode::NO_CONTENT, "{}", out.body);
    assert!(clears(&out));
    let after = world
        .call("GET", "/api/v1/me/sessions", As::Cookie(&cookie), None)
        .await?;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);

    // An ended session, no session and a token sign out to the same answer and record nothing.
    let token = world.token(TokenKind::Personal, TokenScope::Write).await?;
    for who in [As::Cookie(&cookie), As::Nobody, As::Bearer(&token)] {
        let again = world
            .call("POST", "/api/v1/auth/sign-out", who, None)
            .await?;
        assert_eq!(again.status, StatusCode::NO_CONTENT);
        assert!(clears(&again));
    }
    let tokens = world
        .call("GET", "/api/v1/me/tokens", As::Bearer(&token), None)
        .await?;
    assert_eq!(tokens.status, StatusCode::OK, "sign-out leaves a token");

    // The restricted session reaches sign-out (section 6a rule 2); every other route here is a full-stage one.
    let enrol = world.enrol_cookie.clone();
    let blocked = world
        .call("GET", "/api/v1/me/sessions", As::Cookie(&enrol), None)
        .await?;
    assert_eq!(blocked.status, StatusCode::FORBIDDEN, "{}", blocked.body);
    assert_eq!(
        blocked.body.pointer("/error/class"),
        Some(&json!("KRISHIV_SECOND_FACTOR_REQUIRED"))
    );
    let out = world
        .call("POST", "/api/v1/auth/sign-out", As::Cookie(&enrol), None)
        .await?;
    assert_eq!(out.status, StatusCode::NO_CONTENT);
    let mut tx = world.db.store.organization(world.org).await?;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    assert_eq!(left, 0);

    let records = world.records("session.sign_out").await?;
    let stages: Vec<Option<Value>> = records.into_iter().map(|r| r.2).collect();
    assert_eq!(
        stages,
        vec![
            Some(json!({"stage": "full"})),
            Some(json!({"stage": "enrol"}))
        ]
    );
    Ok(())
}

#[tokio::test]
async fn sign_out_everywhere_ends_sessions_and_cli_tokens_and_keeps_personal_ones() -> TestResult {
    let world = World::new().await?;
    let here = world.full_session("browser one").await?;
    let there = world.full_session("browser two").await?;
    let cli = world.token(TokenKind::Cli, TokenScope::Write).await?;
    let personal = world.token(TokenKind::Personal, TokenScope::Read).await?;

    let out = world
        .call(
            "POST",
            "/api/v1/me/sessions:revoke-all",
            As::Cookie(&here),
            None,
        )
        .await?;
    assert_eq!(out.status, StatusCode::NO_CONTENT, "{}", out.body);
    assert!(clears(&out));
    for who in [As::Cookie(&here), As::Cookie(&there), As::Bearer(&cli)] {
        let after = world.call("GET", "/api/v1/me/tokens", who, None).await?;
        assert_eq!(after.status, StatusCode::UNAUTHORIZED);
    }
    let kept = world
        .call("GET", "/api/v1/me/tokens", As::Bearer(&personal), None)
        .await?;
    assert_eq!(kept.status, StatusCode::OK);
    // The setup's enrol session, two full sessions and the CLI token.
    let records = world.records("session.revoke_all").await?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].2, Some(json!({"ended": "4"})));

    // A write CLI token signs out everywhere too, itself included, and leaves no cookie to clear.
    let cli = world.token(TokenKind::Cli, TokenScope::Write).await?;
    let by_token = world
        .call(
            "POST",
            "/api/v1/me/sessions:revoke-all",
            As::Bearer(&cli),
            None,
        )
        .await?;
    assert_eq!(by_token.status, StatusCode::NO_CONTENT);
    assert!(!clears(&by_token));
    let after = world
        .call("GET", "/api/v1/me/tokens", As::Bearer(&cli), None)
        .await?;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
async fn new_recovery_codes_need_a_session_and_a_second_step_and_end_the_old_ones() -> TestResult {
    let world = World::new().await?;
    let here = world.full_session("browser").await?;
    let uri = "/api/v1/me/credentials/recovery:regenerate";

    // Only a password: no second step for a code to replace.
    let none = world.call("POST", uri, As::Cookie(&here), None).await?;
    assert_eq!(none.status, StatusCode::CONFLICT, "{}", none.body);
    assert_eq!(class(&none.body), Some(own::NO_SECOND_STEP));

    let mut tx = world.db.store.organization(world.org).await?;
    sqlx::query(
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
         VALUES ($1, gen_random_uuid(), $2, 'totp', '\\x00')",
    )
    .bind(world.org)
    .bind(world.person)
    .execute(&mut *tx)
    .await?;
    let old = recovery::replace(&mut tx, world.org, world.person).await?;
    tx.commit().await?;

    // A token, even a write one, is refused: it must not trade itself for codes that outlive it.
    let token = world.token(TokenKind::Personal, TokenScope::Write).await?;
    let by_token = world.call("POST", uri, As::Bearer(&token), None).await?;
    assert_eq!(by_token.status, StatusCode::FORBIDDEN, "{}", by_token.body);
    assert_eq!(class(&by_token.body), Some(own::SESSION_REQUIRED));
    // The setup's restricted session does not reach a `full` route.
    let enrol = world
        .call("POST", uri, As::Cookie(&world.enrol_cookie), None)
        .await?;
    assert_eq!(enrol.status, StatusCode::FORBIDDEN, "{}", enrol.body);
    assert_eq!(
        enrol.body.pointer("/error/class"),
        Some(&json!("KRISHIV_SECOND_FACTOR_REQUIRED"))
    );

    let made = world.call("POST", uri, As::Cookie(&here), None).await?;
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    let codes: Vec<String> = made
        .body
        .get("recovery_codes")
        .and_then(Value::as_array)
        .ok_or("recovery_codes")?
        .iter()
        .filter_map(|c| c.as_str().map(str::to_owned))
        .collect();
    assert_eq!(codes.len(), recovery::COUNT);

    let mut tx = world.db.store.organization(world.org).await?;
    assert!(!recovery::redeem(&mut tx, world.org, world.person, old[0].expose()).await?);
    assert!(recovery::redeem(&mut tx, world.org, world.person, &codes[0]).await?);
    assert_eq!(
        recovery::remaining(&mut tx, world.org, world.person).await?,
        9
    );
    tx.commit().await?;

    // One record of the allowed change, one of the refused one. (The two `403`s are the access layer's to record.)
    assert_eq!(
        world.refusals("credential.update").await?,
        [(
            "failed".to_owned(),
            Some(own::NO_SECOND_STEP.to_owned()),
            Some(PersonId::from_uuid(world.person).to_string()),
        )]
    );
    let records = world.records("credential.update").await?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].2, Some(json!({"kind": "recovery"})));
    Ok(())
}

/// The layer puts the request's token in the request as `CallerToken` (what an Iceberg commit's recheck reads):
/// a bearer request carries its token's id, a session's and an anonymous request carry none.
#[tokio::test]
async fn the_layer_carries_a_bearer_requests_token_id_and_no_other() -> TestResult {
    use axum::extract::Extension;
    use krishiv_platform_api::CallerToken;

    let world = World::new().await?;
    let mut tx = world.db.store.organization(world.org).await?;
    let made = token::create(
        &mut tx,
        world.org,
        &NewRow {
            kind: TokenKind::Personal,
            principal_id: world.person,
            name: "carried",
            scope: TokenScope::Write,
            expiry: Expiry::Longest,
            workspaces: &[],
        },
    )
    .await?
    .map_err(|r| format!("the token is made: {r:?}"))?;
    tx.commit().await?;
    let cookie = world.full_session("tester").await?;

    let api = AuthApi::new(world.db.store.clone(), "krishiv.example.com", "0.1.0");
    let app = Router::new()
        .route(
            "/",
            axum::routing::get(|token: Option<Extension<CallerToken>>| async move {
                format!("{:?}", token.map(|Extension(t)| t.0))
            }),
        )
        .layer(axum::middleware::from_fn_with_state(api, authenticate));
    let answer = |request: Request<Body>| {
        let app = app.clone();
        async move {
            let response = app.oneshot(request).await?;
            let body = axum::body::to_bytes(response.into_body(), 1 << 12).await?;
            Ok::<_, Box<dyn Error>>(String::from_utf8(body.to_vec())?)
        }
    };
    let bearer = Request::get("/")
        .header(
            header::AUTHORIZATION,
            format!("Bearer {}", made.text.expose()),
        )
        .body(Body::empty())?;
    assert_eq!(answer(bearer).await?, format!("{:?}", Some(made.id)));
    let session = Request::get("/")
        .header(header::COOKIE, format!("{}={cookie}", session::COOKIE))
        .body(Body::empty())?;
    assert_eq!(answer(session).await?, "None");
    assert_eq!(
        answer(Request::get("/").body(Body::empty())?).await?,
        "None"
    );
    Ok(())
}

impl World {
    /// `PATCH /api/v1/me` with `If-Match` when `version` is given.
    async fn patch_me(
        &self,
        who: As<'_>,
        version: Option<&str>,
        body: Value,
    ) -> Result<(StatusCode, Option<String>, Value), Box<dyn Error>> {
        let mut request = Request::builder()
            .method("PATCH")
            .uri("/api/v1/me")
            .header(header::CONTENT_TYPE, "application/json");
        request = match who {
            As::Nobody => request,
            As::Cookie(text) => request
                .header(header::COOKIE, format!("{}={text}", session::COOKIE))
                .header(header::ORIGIN, CONSOLE)
                .header(CSRF_HEADER, "1"),
            As::Bearer(text) => request.header(header::AUTHORIZATION, format!("Bearer {text}")),
        };
        if let Some(version) = version {
            request = request.header(header::IF_MATCH, version);
        }
        let request = request.body(Body::from(body.to_string()))?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let tag = response
            .headers()
            .get(header::ETAG)
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()?;
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok((status, tag, serde_json::from_slice(&bytes)?))
    }
}

#[tokio::test]
async fn me_answers_the_caller_also_to_an_enrol_session() -> TestResult {
    let world = World::new().await?;
    let full = world.full_session("browser").await?;
    let read = world.token(TokenKind::Personal, TokenScope::Read).await?;
    for who in [
        As::Cookie(&full),
        As::Cookie(&world.enrol_cookie),
        As::Bearer(&read),
    ] {
        let me = world.call("GET", "/api/v1/me", who, None).await?;
        assert_eq!(me.status, StatusCode::OK, "{}", me.body);
        assert_eq!(me.body["email"], "asha@example.com");
        assert_eq!(me.body["organization_admin"], true);
        assert_eq!(me.body["max_token_lifetime_days"], 365);
    }
    let nobody = world.call("GET", "/api/v1/me", As::Nobody, None).await?;
    assert_eq!(nobody.status, StatusCode::UNAUTHORIZED);
    let (status, _, body) = world
        .patch_me(As::Nobody, None, json!({"theme": "dark"}))
        .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    // The restricted session reads the caller and changes nothing.
    let (status, _, body) = world
        .patch_me(
            As::Cookie(&world.enrol_cookie),
            None,
            json!({"theme": "dark"}),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(class(&body), Some("KRISHIV_SECOND_FACTOR_REQUIRED"));
    Ok(())
}

#[tokio::test]
async fn me_changes_under_if_match_and_records_the_fields() -> TestResult {
    let world = World::new().await?;
    let full = world.full_session("browser").await?;
    let cookie = As::Cookie(&full);
    let before = world.call("GET", "/api/v1/me", cookie, None).await?;
    let version = before.body["version"].as_i64().ok_or("a version")?;
    let current = format!("\"{version}\"");
    let next = format!("\"{}\"", version + 1);

    let (status, tag, body) = world
        .patch_me(
            cookie,
            Some(&current),
            json!({"theme": "dark", "time_zone": "Asia/Kolkata"}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(tag.as_deref(), Some(next.as_str()));
    assert_eq!(body["theme"], "dark");
    assert_eq!(body["time_zone"], "Asia/Kolkata");

    let (status, _, body) = world
        .patch_me(cookie, Some(&current), json!({"theme": "light"}))
        .await?;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{body}");
    for refused in [
        json!({"theme": null}),
        json!({"name": null}),
        json!({"name": "  "}),
        json!({"time_zone": "Mars/Olympus"}),
        json!({"time_zone": "\u{0}"}),
        json!({"time_zone": "UTC\u{0}x"}),
        json!({"email": "other@example.com"}),
    ] {
        let (status, _, body) = world.patch_me(cookie, Some(&next), refused.clone()).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}: {body}");
    }
    let read = world.token(TokenKind::Personal, TokenScope::Read).await?;
    let (status, _, body) = world
        .patch_me(As::Bearer(&read), Some(&next), json!({"theme": "light"}))
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(class(&body), Some(TOKEN_SCOPE));
    // A patch of no field keeps the version and is not recorded.
    let (status, tag, body) = world.patch_me(cookie, Some(&next), json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(tag.as_deref(), Some(next.as_str()));

    let records = world.records("me.update").await?;
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].1.as_deref(), body["id"].as_str());
    assert_eq!(records[0].2, Some(json!({"fields": "theme,time_zone"})));
    // The stale patch and the refused values each left one failed record of the caller; a body that does not read
    // left none.
    let failed = world.refusals("me.update").await?;
    let reasons: Vec<_> = failed.iter().filter_map(|r| r.1.as_deref()).collect();
    assert_eq!(reasons[0], "conflict", "{reasons:?}");
    assert!(reasons.len() > 1, "{reasons:?}");
    assert!(
        reasons[1..].iter().all(|r| *r == "invalid_request"),
        "{reasons:?}"
    );
    assert!(
        failed
            .iter()
            .all(|r| r.0 == "failed" && r.2.as_deref() == body["id"].as_str()),
        "{failed:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_refused_token_leaves_one_failed_record_and_no_token() -> TestResult {
    let world = World::new().await?;
    let full = world.full_session("browser").await?;
    // The last name cannot be written to a text column: the record leaves it out and the answer stays `400`.
    for (body, name) in [
        (
            json!({"name": "late", "scope": "read", "expires_at": "2001-01-01T00:00:00Z"}),
            Some("late"),
        ),
        (json!({"name": "a\u{0}b", "scope": "read"}), None),
    ] {
        let made = world
            .call("POST", "/api/v1/me/tokens", As::Cookie(&full), Some(body))
            .await?;
        assert_eq!(made.status, StatusCode::BAD_REQUEST, "{}", made.body);
        let mut tx = world.db.store.organization(world.org).await?;
        let last: (String, Option<String>) = sqlx::query_as(
            "SELECT outcome, object_name FROM org_audit_records WHERE action = 'token.create' \
             ORDER BY at DESC, id DESC LIMIT 1",
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        assert_eq!(last, ("failed".to_owned(), name.map(str::to_owned)));
    }
    assert_eq!(world.refusals("token.create").await?.len(), 2);
    assert!(world.records("token.create").await?.is_empty());
    let listed = world
        .call("GET", "/api/v1/me/tokens", As::Cookie(&full), None)
        .await?;
    assert_eq!(listed.body["items"], json!([]));
    Ok(())
}

#[tokio::test]
async fn a_service_principal_changes_its_theme_and_not_its_name() -> TestResult {
    let world = World::new().await?;
    let robot = Uuid::new_v4();
    let mut tx = world.db.store.organization(world.org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'service', 'Robot', 'robot')",
    )
    .bind(world.org)
    .bind(robot)
    .execute(&mut *tx)
    .await?;
    let made = token::create(
        &mut tx,
        world.org,
        &NewRow {
            kind: TokenKind::Service,
            principal_id: robot,
            name: "robot",
            scope: TokenScope::Write,
            expiry: Expiry::Longest,
            workspaces: &[],
        },
    )
    .await?
    .map_err(|r| format!("the token is made: {r:?}"))?;
    tx.commit().await?;
    let robot = As::Bearer(made.text.expose());
    let (status, _, body) = world.patch_me(robot, None, json!({"name": "R2"})).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(class(&body), Some(own::NAME_ADMIN_ONLY));
    let (status, _, body) = world
        .patch_me(robot, None, json!({"theme": "dark"}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "Robot");
    let mut tx = world.db.store.organization(world.org).await?;
    let kind: Option<String> =
        sqlx::query_scalar("SELECT object_kind FROM org_audit_records WHERE action = 'me.update'")
            .fetch_one(&mut *tx)
            .await?;
    tx.rollback().await?;
    assert_eq!(kind.as_deref(), Some("service_principal"));
    Ok(())
}

/// A notice of `person` in `org`; its id as the API names it.
async fn notice(
    world: &World,
    org: Uuid,
    person: Uuid,
    subject: &str,
) -> Result<String, Box<dyn Error>> {
    use krishiv_platform_store::notices::{self, Kind, NewNotice};
    let mut tx = world.db.store.organization(org).await?;
    let new = NewNotice {
        kind: Kind::ShareReceived,
        workspace: None,
        subject_kind: "table",
        subject_id: subject,
        actor: "{}",
    };
    notices::write(&mut tx, &new, &[person]).await?;
    let made = notices::list(&mut tx, person, None, 1).await?;
    tx.commit().await?;
    Ok(NoticeId::from_uuid(made.first().ok_or("the notice")?.id).to_string())
}

/// Another person of the first organization, and one of a second organization.
async fn strangers(world: &World) -> Result<[(Uuid, Uuid); 2], Box<dyn Error>> {
    let other = Uuid::new_v4();
    let mut tx = world.db.store.organization(other).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'other', 'other')")
        .bind(other)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let made = [(world.org, Uuid::new_v4()), (other, Uuid::new_v4())];
    for (org, person) in made {
        let mut tx = world.db.store.organization(org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'ben', 'ben', 'ben@example.com', 'ben@example.com')",
        )
        .bind(org)
        .bind(person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }
    Ok(made)
}

#[tokio::test]
async fn a_person_lists_their_own_notices_newest_first() -> TestResult {
    let world = World::new().await?;
    let cookie = world.full_session("browser").await?;
    let first = notice(&world, world.org, world.person, "first").await?;
    let second = notice(&world, world.org, world.person, "second").await?;
    for (org, person) in strangers(&world).await? {
        notice(&world, org, person, "not yours").await?;
    }
    let get = |uri: String| {
        let (world, cookie) = (&world, &cookie);
        async move { world.call("GET", &uri, As::Cookie(cookie), None).await }
    };
    let all = get("/api/v1/me/notices".to_owned()).await?;
    assert_eq!(all.status, StatusCode::OK, "{}", all.body);
    let items = all.body["items"].as_array().ok_or("items")?;
    let ids: Vec<_> = items.iter().map(|i| i["id"].as_str()).collect();
    assert_eq!(ids, [Some(second.as_str()), Some(first.as_str())]);
    assert_eq!(items[0]["kind"], "share.received");
    assert_eq!(items[0]["subject_kind"], "table");
    assert_eq!(items[0]["subject_id"], "second");

    let page = get("/api/v1/me/notices?page_size=1".to_owned()).await?;
    assert_eq!(page.body["items"][0]["id"], second.as_str());
    let next = page.body["next_page_token"].as_str().ok_or("a next page")?;
    let last = get(format!("/api/v1/me/notices?page_size=1&page_token={next}")).await?;
    assert_eq!(last.body["items"][0]["id"], first.as_str());
    assert!(
        last.body.get("next_page_token").is_none_or(Value::is_null),
        "{}",
        last.body
    );

    let nobody = world
        .call("GET", "/api/v1/me/notices", As::Nobody, None)
        .await?;
    assert_eq!(nobody.status, StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
async fn a_person_dismisses_their_own_notice_only_and_once() -> TestResult {
    let world = World::new().await?;
    let cookie = world.full_session("browser").await?;
    let mine = notice(&world, world.org, world.person, "mine").await?;
    let mut refused = vec![NoticeId::from_uuid(Uuid::new_v4()).to_string()];
    for (org, person) in strangers(&world).await? {
        refused.push(notice(&world, org, person, "not yours").await?);
    }
    refused.push("nonsense".to_owned());
    let dismiss = |id: String, bearer: Option<String>| {
        let (world, cookie) = (&world, &cookie);
        async move {
            let who = bearer.as_deref().map_or(As::Cookie(cookie), As::Bearer);
            let uri = format!("/api/v1/me/notices/{id}:dismiss");
            world.call("POST", &uri, who, None).await
        }
    };
    for id in refused {
        let answer = dismiss(id.clone(), None).await?;
        assert_eq!(
            answer.status,
            StatusCode::NOT_FOUND,
            "{id}: {}",
            answer.body
        );
    }
    let read = world.token(TokenKind::Personal, TokenScope::Read).await?;
    let answer = dismiss(mine.clone(), Some(read)).await?;
    assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.body);
    assert_eq!(class(&answer.body), Some(TOKEN_SCOPE));

    let dismissed_at = || async {
        let list = world
            .call("GET", "/api/v1/me/notices", As::Cookie(&cookie), None)
            .await?;
        Ok::<_, Box<dyn Error>>(list.body["items"][0]["dismissed_at"].clone())
    };
    assert_eq!(dismissed_at().await?, Value::Null);
    let answer = dismiss(mine.clone(), None).await?;
    assert_eq!(answer.status, StatusCode::NO_CONTENT, "{}", answer.body);
    let first = dismissed_at().await?;
    assert!(first.is_string(), "{first}");
    let answer = dismiss(mine.clone(), None).await?;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    assert_eq!(
        dismissed_at().await?,
        first,
        "a repeat keeps the first time"
    );

    let records = world.records("notice.dismiss").await?;
    assert!(!records.is_empty());
    assert!(
        records
            .iter()
            .all(|r| r.1.as_deref() == Some(mine.as_str()))
    );
    Ok(())
}

#[tokio::test]
async fn a_write_made_for_another_person_is_refused_and_does_nothing() -> TestResult {
    let world = World::new().await?;
    let cookie = world.full_session("browser").await?;
    let asha = PersonId::from_uuid(world.person).to_string();
    let ben = PersonId::from_uuid(Uuid::new_v4()).to_string();
    let me = world
        .call("GET", "/api/v1/me", As::Cookie(&cookie), None)
        .await?;
    assert_eq!(me.body["id"], asha.as_str(), "the id a page sends");

    let token = || Some(json!({"name": "airflow", "scope": "read"}));
    let uuid = world.person.to_string();
    let wrong: [&[&str]; 5] = [
        &[&ben],
        &["somebody"],
        &[""],
        &[&uuid],
        // Every value counts: a second one cannot hide behind the first.
        &[&asha, &ben],
    ];
    for expected in wrong {
        let refused = world
            .call_for(
                expected,
                "POST",
                "/api/v1/me/tokens",
                As::Cookie(&cookie),
                token(),
            )
            .await?;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{expected:?}");
        assert_eq!(code(&refused.body), Some("permission_denied"));
        assert_eq!(class(&refused.body), Some(OTHER_PERSON));
        // The session is the other person's, and lives on.
        assert!(!clears(&refused), "{expected:?}");
    }
    assert!(world.records("token.create").await?.is_empty());
    let listed = world
        .call("GET", "/api/v1/me/tokens", As::Cookie(&cookie), None)
        .await?;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body["items"], json!([]));

    // For the person signed in, and for nobody in particular, it is made.
    for expected in [&[asha.as_str()][..], &[]] {
        let made = world
            .call_for(
                expected,
                "POST",
                "/api/v1/me/tokens",
                As::Cookie(&cookie),
                token(),
            )
            .await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    }
    assert_eq!(world.records("token.create").await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn an_enrolment_made_for_another_person_is_refused_too() -> TestResult {
    let world = World::new().await?;
    let ben = PersonId::from_uuid(Uuid::new_v4()).to_string();
    let refused = world
        .call_for(
            &[&ben],
            "POST",
            "/api/v1/me/credentials/passkey:begin",
            As::Cookie(&world.enrol_cookie),
            None,
        )
        .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(class(&refused.body), Some(OTHER_PERSON));
    Ok(())
}

#[tokio::test]
async fn reads_tokens_and_signing_out_do_not_ask_whom_a_request_is_for() -> TestResult {
    let world = World::new().await?;
    let cookie = world.full_session("browser").await?;
    let ben = PersonId::from_uuid(Uuid::new_v4()).to_string();

    let read = world
        .call_for(&[&ben], "GET", "/api/v1/me", As::Cookie(&cookie), None)
        .await?;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);

    let text = world.token(TokenKind::Personal, TokenScope::Write).await?;
    let id = world
        .call("GET", "/api/v1/me/tokens", As::Cookie(&cookie), None)
        .await?
        .body["items"][0]["id"]
        .as_str()
        .ok_or("the token's id")?
        .to_owned();
    let deleted = world
        .call_for(
            &[&ben],
            "DELETE",
            &format!("/api/v1/me/tokens/{id}"),
            As::Bearer(&text),
            None,
        )
        .await?;
    assert_ne!(class(&deleted.body), Some(OTHER_PERSON), "{}", deleted.body);

    let out = world
        .call_for(
            &[&ben],
            "POST",
            "/api/v1/auth/sign-out",
            As::Cookie(&cookie),
            None,
        )
        .await?;
    assert_eq!(out.status, StatusCode::NO_CONTENT, "{}", out.body);
    assert!(clears(&out));
    Ok(())
}
