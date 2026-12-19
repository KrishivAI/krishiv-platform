// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's OIDC providers over HTTP (section 8 "An admin keeps a way in"): the answers' statuses and
//! `ETag`s, `If-Match`, the `409` classes with the admins a change would leave without a way in, the audit
//! records, an add's `Location` and its replay under one `Idempotency-Key`, and a `read` token's refusal; through
//! the frame against a migrated database. The access decision is the access crate's (here a check that lets the
//! organization's first person through and refuses anyone else). Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use jiff::Timestamp;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::{IDEMPOTENCY_KEY, IDEMPOTENCY_REPLAYED, Idempotency};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::oidc_provider_routes::{
    self, ADMINS_WOULD_LOSE_ACCESS, ISSUER_TAKEN,
};
use krishiv_platform_identity::oidc_sign_in::{
    ClientFuture, IdClaims, OidcClient, OidcClientError, TokenRequest,
};
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{ApiError, ErrorCode, OidcProviderId, PersonId, PlatformId as _};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Lets `admin` through and refuses anyone else.
#[derive(Debug)]
struct AdminOnly(Uuid);

impl AccessCheck for AdminOnly {
    fn check<'a>(
        &'a self,
        caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async move {
            if caller.principal_id == self.0 {
                Ok(())
            } else {
                Err(ApiError::new(ErrorCode::PermissionDenied, "Not an admin."))
            }
        })
    }
}

/// A client whose discovery answers for `https://acme.okta.com` only; `:test` uses the trait's default probe. Each
/// discovery counts the transactions that are open while it runs.
#[derive(Debug)]
struct Discovers {
    admin: tokio::sync::Mutex<sqlx::PgConnection>,
    asked: AtomicU32,
    open: AtomicI64,
}

impl OidcClient for Discovers {
    fn authorization_endpoint<'a>(&'a self, issuer: &'a str) -> ClientFuture<'a, String> {
        Box::pin(async move {
            let open: Result<i64, _> = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND state LIKE 'idle in transaction%'",
            )
            .fetch_one(&mut *self.admin.lock().await)
            .await;
            self.asked.fetch_add(1, Ordering::SeqCst);
            // A count that cannot be read fails the test too.
            self.open.fetch_add(open.unwrap_or(1), Ordering::SeqCst);
            if issuer == "https://acme.okta.com" {
                Ok(format!("{issuer}/authorize"))
            } else {
                Err(OidcClientError::Unreachable("no such host".to_owned()))
            }
        })
    }

    fn redeem<'a>(&'a self, _request: &'a TokenRequest<'a>) -> ClientFuture<'a, IdClaims> {
        Box::pin(async { Err(OidcClientError::Unreachable("not here".to_owned())) })
    }
}

struct World {
    db: TestDb,
    app: Router,
    client: Arc<Discovers>,
    org: Uuid,
    asha: Uuid,
}

struct Answer {
    status: StatusCode,
    etag: Option<String>,
    location: Option<String>,
    replayed: bool,
    body: Value,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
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

        let client = Arc::new(Discovers {
            admin: tokio::sync::Mutex::new(db.connect_admin().await?),
            asked: AtomicU32::new(0),
            open: AtomicI64::new(0),
        });
        let api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0")
            .with_oidc(client.clone());
        let table = RouteTable::new(oidc_provider_routes::entries())
            .map_err(|p| format!("the table is valid: {p:?}"))?;
        let clock = Arc::new(ManualClock::at(Timestamp::now()));
        let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
            .idempotency(Idempotency::new(db.store.clone(), clock))
            .access(Arc::new(AdminOnly(asha)))
            .authenticate(axum::middleware::from_fn_with_state(
                api.clone(),
                authenticate,
            ));
        let app = oidc_provider_routes::mount(router)?.finish(api, FrameConfig::default())?;
        Ok(Self {
            db,
            app,
            client,
            org,
            asha,
        })
    }

    /// A token of Asha's with `scope`; its text.
    async fn token(&self, scope: TokenScope) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let made = token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: self.asha,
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
        token: &str,
        method: &str,
        uri: &str,
        if_match: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        self.keyed(token, method, uri, if_match, None, body).await
    }

    /// [`Self::call`] with an `Idempotency-Key`.
    async fn keyed(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        if_match: Option<&str>,
        key: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        if let Some(tag) = if_match {
            request = request.header(header::IF_MATCH, tag);
        }
        if let Some(key) = key {
            request = request.header(IDEMPOTENCY_KEY, key);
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
        let etag = response
            .headers()
            .get(header::ETAG)
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()?;
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()?;
        let replayed = response
            .headers()
            .get(IDEMPOTENCY_REPLAYED)
            .is_some_and(|v| v.as_bytes() == b"true");
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok(Answer {
            status,
            etag,
            location,
            replayed,
            body,
        })
    }

    /// `(object_id, object_name, details)` of the organization's allowed audit records with `action`, oldest first.
    async fn records(
        &self,
        action: &str,
    ) -> Result<Vec<(Option<String>, Option<String>, Option<Value>)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows = sqlx::query_as(
            "SELECT object_id, object_name, details FROM org_audit_records WHERE action = $1 AND outcome = 'allowed' ORDER BY at, id",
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
    body.pointer("/error/class").and_then(Value::as_str)
}

fn provider(name: &str, issuer: &str) -> Value {
    json!({
        "name": name,
        "issuer": issuer,
        "client_id": "krishiv",
        "client_secret_ref": "env:OIDC",
        "owns_email_domains": false,
    })
}

#[tokio::test]
async fn an_admin_adds_reads_pages_changes_and_deletes_providers() -> TestResult {
    let world = World::new().await?;
    let token = world.token(TokenScope::Write).await?;
    const LIST: &str = "/api/v1/org/oidc-providers";

    let okta = world
        .call(
            &token,
            "POST",
            LIST,
            None,
            Some(provider("Okta", "https://acme.okta.com")),
        )
        .await?;
    assert_eq!(okta.status, StatusCode::CREATED, "{}", okta.body);
    assert_eq!(okta.etag.as_deref(), Some("\"1\""));
    assert_eq!(okta.body["enabled"], json!(true));
    let okta_id = okta.body["id"].as_str().ok_or("an id")?.to_owned();
    assert_eq!(okta.location, Some(format!("{LIST}/{okta_id}")));
    let google = world
        .call(
            &token,
            "POST",
            LIST,
            None,
            Some(provider("Google", "https://accounts.google.com")),
        )
        .await?;
    assert_eq!(google.status, StatusCode::CREATED, "{}", google.body);

    // One provider per issuer; a bad issuer names its field.
    let again = world
        .call(
            &token,
            "POST",
            LIST,
            None,
            Some(provider("Okta 2", "https://acme.okta.com")),
        )
        .await?;
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.body);
    assert_eq!(class(&again.body), Some(ISSUER_TAKEN));
    let bad = world
        .call(
            &token,
            "POST",
            LIST,
            None,
            Some(provider("Plain", "http://idp.example.com")),
        )
        .await?;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.body);
    assert_eq!(
        bad.body.pointer("/error/details/0/field"),
        Some(&json!("issuer"))
    );

    // By name, a page at a time.
    let first = world
        .call(&token, "GET", &format!("{LIST}?page_size=1"), None, None)
        .await?;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(first.body["items"][0]["name"], json!("Google"));
    let next = first.body["next_page_token"]
        .as_str()
        .ok_or("a next page")?;
    let second = world
        .call(
            &token,
            "GET",
            &format!("{LIST}?page_size=1&page_token={next}"),
            None,
            None,
        )
        .await?;
    assert_eq!(
        second.body["items"][0]["name"],
        json!("Okta"),
        "{}",
        second.body
    );
    assert_eq!(second.body.get("next_page_token"), None, "{}", second.body);

    // One by id, with its ETag; an unknown or malformed id is absent.
    let one = format!("{LIST}/{okta_id}");
    let read = world.call(&token, "GET", &one, None, None).await?;
    assert_eq!(
        (read.status, read.etag.as_deref()),
        (StatusCode::OK, Some("\"1\""))
    );
    let unknown = OidcProviderId::from_uuid(Uuid::new_v4());
    for absent in [
        format!("{LIST}/{unknown}"),
        format!("{LIST}/nope"),
        format!("{LIST}/{}", PersonId::from_uuid(world.asha)),
    ] {
        let answer = world.call(&token, "GET", &absent, None, None).await?;
        assert_eq!(
            answer.status,
            StatusCode::NOT_FOUND,
            "{absent}: {}",
            answer.body
        );
    }

    // A change takes If-Match; a stale one is 412; a patch of nothing keeps the version and records nothing.
    let renamed = world
        .call(
            &token,
            "PATCH",
            &one,
            Some("\"1\""),
            Some(json!({"name": "Okta SSO"})),
        )
        .await?;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(
        (renamed.etag.as_deref(), &renamed.body["name"]),
        (Some("\"2\""), &json!("Okta SSO"))
    );
    let stale = world
        .call(
            &token,
            "PATCH",
            &one,
            Some("\"1\""),
            Some(json!({"name": "Okta"})),
        )
        .await?;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );
    let same = world
        .call(
            &token,
            "PATCH",
            &one,
            None,
            Some(json!({"name": "Okta SSO"})),
        )
        .await?;
    assert_eq!(
        (same.status, same.etag.as_deref()),
        (StatusCode::OK, Some("\"2\""))
    );

    // A delete with a stale version deletes nothing; with the current one it goes.
    let stale = world
        .call(&token, "DELETE", &one, Some("\"1\""), None)
        .await?;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );
    let gone = world
        .call(&token, "DELETE", &one, Some("\"2\""), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    let after = world.call(&token, "GET", &one, None, None).await?;
    assert_eq!(after.status, StatusCode::NOT_FOUND);

    // One record a change, in the change's transaction: the object, its name and the issuer.
    let created = world.records("oidc_provider.create").await?;
    assert_eq!(created.len(), 2);
    assert_eq!(created[0].0.as_deref(), Some(okta_id.as_str()));
    assert_eq!(created[0].1.as_deref(), Some("Okta"));
    assert_eq!(
        created[0].2.as_ref().and_then(|d| d.get("issuer")),
        Some(&json!("https://acme.okta.com"))
    );
    let updated = world.records("oidc_provider.update").await?;
    assert_eq!(updated.len(), 1, "a patch of nothing has no record");
    assert_eq!(updated[0].1.as_deref(), Some("Okta SSO"));
    let deleted = world.records("oidc_provider.delete").await?;
    assert_eq!(deleted.len(), 1);
    assert_eq!(deleted[0].0.as_deref(), Some(okta_id.as_str()));

    // One failed record a refused change; nothing of the change is left.
    let failed = |reason: &str, id: Option<&str>| {
        (
            "failed".to_owned(),
            Some(reason.to_owned()),
            id.map(str::to_owned),
        )
    };
    assert_eq!(
        world.refusals("oidc_provider.create").await?,
        [failed(ISSUER_TAKEN, None), failed("invalid_request", None)]
    );
    for action in ["oidc_provider.update", "oidc_provider.delete"] {
        assert_eq!(
            world.refusals(action).await?,
            [failed("conflict", Some(&okta_id))],
            "{action}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn under_oidc_only_the_answer_names_the_admins_left_without_a_way_in() -> TestResult {
    let world = World::new().await?;
    let token = world.token(TokenScope::Write).await?;
    let made = world
        .call(
            &token,
            "POST",
            "/api/v1/org/oidc-providers",
            None,
            Some(provider("Okta", "https://acme.okta.com")),
        )
        .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let one = format!(
        "/api/v1/org/oidc-providers/{}",
        made.body["id"].as_str().ok_or("an id")?
    );
    let mut admin = world.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO oidc_subjects (org_id, issuer, subject, principal_id) VALUES ($1, $2, 'asha-sub', $3)",
    )
    .bind(world.org)
    .bind("https://acme.okta.com")
    .bind(world.asha)
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', to_jsonb('oidc_only'::text)::text) \
         ON CONFLICT (org_id, key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(world.org)
    .execute(&mut admin)
    .await?;

    let asha = json!([{"id": PersonId::from_uuid(world.asha).to_string(), "name": "Asha Rao"}]);
    for (method, body) in [("PATCH", Some(json!({"enabled": false}))), ("DELETE", None)] {
        let refused = world.call(&token, method, &one, None, body).await?;
        assert_eq!(
            refused.status,
            StatusCode::CONFLICT,
            "{method}: {}",
            refused.body
        );
        assert_eq!(class(&refused.body), Some(ADMINS_WOULD_LOSE_ACCESS));
        assert_eq!(
            refused.body.pointer("/error/details/admins"),
            Some(&asha),
            "{}",
            refused.body
        );
    }
    let still = world.call(&token, "GET", &one, None, None).await?;
    assert_eq!(
        (still.status, &still.body["enabled"]),
        (StatusCode::OK, &json!(true))
    );
    assert_eq!(still.etag.as_deref(), Some("\"1\""));
    assert!(world.records("oidc_provider.update").await?.is_empty());
    assert!(world.records("oidc_provider.delete").await?.is_empty());
    for action in ["oidc_provider.update", "oidc_provider.delete"] {
        let refused = world.refusals(action).await?;
        assert_eq!(refused.len(), 1, "{action}: {refused:?}");
        assert_eq!(refused[0].1.as_deref(), Some(ADMINS_WOULD_LOSE_ACCESS));
    }
    Ok(())
}

#[tokio::test]
async fn a_read_token_reads_and_changes_nothing() -> TestResult {
    let world = World::new().await?;
    let write = world.token(TokenScope::Write).await?;
    let read = world.token(TokenScope::Read).await?;
    let list = "/api/v1/org/oidc-providers";
    let made = world
        .call(
            &write,
            "POST",
            list,
            None,
            Some(provider("Okta", "https://acme.okta.com")),
        )
        .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let one = format!("{list}/{}", made.body["id"].as_str().ok_or("an id")?);

    assert_eq!(
        world.call(&read, "GET", list, None, None).await?.status,
        StatusCode::OK
    );
    // A malformed `If-Match` does not change the wire answer for a read token: `403`. These rows state the wire
    // behaviour only: the frame's scope cap refuses the token before any handler runs, so they do not pin the
    // handlers' own order of the scope check and the `If-Match` parse (nit).
    for (method, uri, if_match, body) in [
        (
            "POST",
            list,
            None,
            Some(provider("Google", "https://accounts.google.com")),
        ),
        ("PATCH", one.as_str(), None, Some(json!({"enabled": false}))),
        ("DELETE", one.as_str(), None, None),
        (
            "PATCH",
            one.as_str(),
            Some("not a tag"),
            Some(json!({"enabled": false})),
        ),
        ("DELETE", one.as_str(), Some("not a tag"), None),
    ] {
        let refused = world.call(&read, method, uri, if_match, body).await?;
        assert_eq!(
            refused.status,
            StatusCode::FORBIDDEN,
            "{method} {uri}: {}",
            refused.body
        );
    }
    let still = world.call(&read, "GET", &one, None, None).await?;
    assert_eq!(
        (still.status, &still.body["enabled"]),
        (StatusCode::OK, &json!(true))
    );
    assert_eq!(world.records("oidc_provider.create").await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_principal_the_check_refuses_gets_nothing() -> TestResult {
    let world = World::new().await?;
    // Asha's token, but the check lets another principal through.
    let token = world.token(TokenScope::Write).await?;
    let api = AuthApi::new(world.db.store.clone(), "krishiv.example.com", "0.1.0");
    let table = RouteTable::new(oidc_provider_routes::entries())
        .map_err(|p| format!("the table is valid: {p:?}"))?;
    let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
        .access(Arc::new(AdminOnly(Uuid::new_v4())))
        .authenticate(axum::middleware::from_fn_with_state(
            api.clone(),
            authenticate,
        ));
    let app = oidc_provider_routes::mount(router)?.finish(api, FrameConfig::default())?;
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/org/oidc-providers")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            provider("Okta", "https://acme.okta.com").to_string(),
        ))?;
    let response = app.oneshot(request).await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(world.records("oidc_provider.create").await?.is_empty());
    let mut tx = world.db.store.organization(world.org).await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM oidc_providers")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    assert_eq!(count, 0);
    Ok(())
}

#[tokio::test]
async fn an_add_repeated_under_one_key_is_replayed() -> TestResult {
    let world = World::new().await?;
    let token = world.token(TokenScope::Write).await?;
    const LIST: &str = "/api/v1/org/oidc-providers";
    let body = provider("Okta", "https://acme.okta.com");

    let first = world
        .keyed(
            &token,
            "POST",
            LIST,
            None,
            Some("add-okta"),
            Some(body.clone()),
        )
        .await?;
    assert_eq!(first.status, StatusCode::CREATED, "{}", first.body);
    assert!(!first.replayed);
    let again = world
        .keyed(&token, "POST", LIST, None, Some("add-okta"), Some(body))
        .await?;
    // The same answer, not `409 issuer_taken` for the provider this request made.
    assert_eq!(again.status, StatusCode::CREATED, "{}", again.body);
    assert!(again.replayed);
    assert_eq!(again.body, first.body);
    assert_eq!(again.etag, first.etag);
    assert_eq!(again.location, first.location);
    assert!(again.location.is_some());

    let listed = world.call(&token, "GET", LIST, None, None).await?;
    assert_eq!(listed.body["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(world.records("oidc_provider.create").await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_test_runs_the_probe_changes_nothing_and_is_recorded() -> TestResult {
    let world = World::new().await?;
    let token = world.token(TokenScope::Write).await?;
    const LIST: &str = "/api/v1/org/oidc-providers";
    let mut ids = Vec::new();
    for (name, issuer) in [
        ("Okta", "https://acme.okta.com"),
        ("Gone", "https://gone.example.com"),
    ] {
        let made = world
            .call(&token, "POST", LIST, None, Some(provider(name, issuer)))
            .await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        ids.push(made.body["id"].as_str().ok_or("an id")?.to_owned());
    }

    let ok = world
        .call(
            &token,
            "POST",
            &format!("{LIST}/{}:test", ids[0]),
            None,
            None,
        )
        .await?;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.body);
    assert_eq!(
        ok.body,
        json!({"checks": [{"check": "discovery", "outcome": "ok"},
                          {"check": "key_set", "outcome": "not_checked"}]})
    );
    let down = world
        .call(
            &token,
            "POST",
            &format!("{LIST}/{}:test", ids[1]),
            None,
            None,
        )
        .await?;
    assert_eq!(down.status, StatusCode::OK, "{}", down.body);
    assert_eq!(down.body["checks"][0]["outcome"], json!("unreachable"));
    // The provider may take long to answer: no transaction, and so no pooled connection, waits for it.
    assert_eq!(world.client.asked.load(Ordering::SeqCst), 2);
    assert_eq!(world.client.open.load(Ordering::SeqCst), 0);

    let records = world.records("oidc_provider.test").await?;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].0.as_deref(), Some(ids[0].as_str()));
    let okta = world
        .call(&token, "GET", &format!("{LIST}/{}", ids[0]), None, None)
        .await?;
    assert_eq!(okta.etag.as_deref(), Some("\"1\""), "nothing changed");

    let unknown = OidcProviderId::from_uuid(Uuid::new_v4()).to_string();
    let missing = world
        .call(
            &token,
            "POST",
            &format!("{LIST}/{unknown}:test"),
            None,
            None,
        )
        .await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);
    let read = world.token(TokenScope::Read).await?;
    let refused = world
        .call(
            &read,
            "POST",
            &format!("{LIST}/{}:test", ids[0]),
            None,
            None,
        )
        .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(world.records("oidc_provider.test").await?.len(), 2);
    Ok(())
}
