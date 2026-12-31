// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/org/overview` (`/org`) through the frame against a migrated database: each number counts what the
//! page it links to lists, another organization's rows and a deleted workspace count nowhere, the attention lines
//! follow the numbers, `system` is absent where the install gives no health, and a caller the access check refuses
//! gets `403`. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::org::Edition;
use krishiv_platform_identity::overview::{self, Install};
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, CLI_IDLE_DAYS, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::{Value, json};
use sqlx::PgConnection;
use tower::ServiceExt as _;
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

struct World {
    db: TestDb,
    app: Router,
    org: Uuid,
    asha: Uuid,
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

        let store = db.store.clone().with_sign_in_methods(&["test"])?;
        let api = AuthApi::new(store, "krishiv.example.com", "0.1.0");
        let table = RouteTable::new(overview::entries())
            .map_err(|p| format!("the table is valid: {p:?}"))?;
        let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
            .access(Arc::new(AdminOnly(asha)))
            .authenticate(axum::middleware::from_fn_with_state(
                api.clone(),
                authenticate,
            ));
        let install = Install {
            edition: Edition::Open,
            version: "0.2.0".to_owned(),
            health: None,
        };
        let app = overview::mount(router, install)?.finish(
            api,
            FrameConfig {
                allowed_origins: vec![HeaderValue::from_static("https://krishiv.example.com")],
                ..FrameConfig::default()
            },
        )?;
        Ok(Self { db, app, org, asha })
    }

    /// A personal token of `principal`; its text.
    async fn token(&self, principal: Uuid) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let made = token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: principal,
                name: "script",
                scope: TokenScope::Read,
                expiry: Expiry::Longest,
                workspaces: &[],
            },
        )
        .await?
        .map_err(|r| format!("the token is made: {r:?}"))?;
        tx.commit().await?;
        Ok(made.text.expose().to_owned())
    }

    async fn overview(&self, bearer: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let request = Request::get("/api/v1/org/overview")
            .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
            .body(Body::empty())?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }
}

/// A principal of `org`; its id.
async fn principal(
    admin: &mut PgConnection,
    org: Uuid,
    kind: &str,
    name: &str,
    state: &str,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
         VALUES ($1, $2, $3, $4, lower($4), \
                 CASE WHEN $3 = 'person' THEN lower($4) || '@example.com' END, \
                 CASE WHEN $3 = 'person' THEN lower($4) || '@example.com' END, $5)",
    )
    .bind(org)
    .bind(id)
    .bind(kind)
    .bind(name)
    .bind(state)
    .execute(admin)
    .await?;
    Ok(id)
}

/// An unused invitation of `person` that ends `hours` from now (negative: ended).
async fn invitation(
    admin: &mut PgConnection,
    org: Uuid,
    person: Uuid,
    hours: i32,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO invitations (org_id, hash, kind, principal_id, invited_by, expires_at) \
         VALUES ($1, $2, 'invite', $3, $3, now() + make_interval(hours => $4))",
    )
    .bind(org)
    .bind(Uuid::new_v4().as_bytes().as_slice())
    .bind(person)
    .bind(hours)
    .execute(admin)
    .await?;
    Ok(())
}

/// A workspace of `org`, deleted or not.
async fn workspace(
    admin: &mut PgConnection,
    org: Uuid,
    name: &str,
    deleted: bool,
) -> Result<(), sqlx::Error> {
    let id = Uuid::new_v4();
    let label = format!("l{}", id.simple());
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('eu-1', $1)")
        .bind(&label)
        .execute(&mut *admin)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, deleted_at) \
         VALUES ($1, $2, $3, $3, $4, 'eu-1', CASE WHEN $5 THEN now() END)",
    )
    .bind(org)
    .bind(id)
    .bind(name)
    .bind(&label)
    .bind(deleted)
    .execute(admin)
    .await?;
    Ok(())
}

async fn make_admin(admin: &mut PgConnection, org: Uuid, person: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) \
         VALUES ($1, $2, 'org_admin', $2)",
    )
    .bind(org)
    .bind(person)
    .execute(admin)
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_new_organization_has_one_administrator_to_attend_to() -> TestResult {
    let w = World::new().await?;
    let token = w.token(w.asha).await?;
    let (status, body) = w.overview(&token).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["organization"]["name"], "Acme");
    assert_eq!(body["organization"]["edition"], "open");
    assert_eq!(body["organization"]["version"], "0.2.0");
    assert_eq!(body["people"]["active"], 1);
    assert_eq!(body["people"]["active_tokens"], 1);
    assert_eq!(body["sign_in"]["oidc_providers"], json!([]));
    assert_eq!(body["sign_in"]["oidc_providers_total"], 0);
    assert_eq!(body["sign_in"]["providers"], json!([]));
    assert_eq!(body["sign_in"]["providers_total"], 0);
    assert_eq!(body["administrators"]["total"], 1);
    assert_eq!(body["administrators"]["items"][0]["name"], "Asha Rao");
    assert!(
        body.get("system").is_none(),
        "no health, no section: {body}"
    );
    let lines = body["attention"].as_array().ok_or("attention is a list")?;
    assert!(
        lines.contains(&json!({"kind": "single_administrator"})),
        "{body}"
    );
    Ok(())
}

/// The names of a list on the wire, in its order.
fn names(items: &Value) -> Result<Vec<&str>, Box<dyn Error>> {
    let items = items.as_array().ok_or("the items are a list")?;
    Ok(items.iter().filter_map(|i| i["name"].as_str()).collect())
}

#[tokio::test]
async fn the_numbers_count_this_organization_and_what_its_pages_list() -> TestResult {
    let w = World::new().await?;
    let token = w.token(w.asha).await?;
    let (_, before) = w.overview(&token).await?;
    let mut admin = w.db.connect_admin().await?;

    let ravi = principal(&mut admin, w.org, "person", "Ravi", "active").await?;
    make_admin(&mut admin, w.org, ravi).await?;
    let gone = principal(&mut admin, w.org, "person", "Gone", "deactivated").await?;
    make_admin(&mut admin, w.org, gone).await?;
    for (name, hours) in [("Late", -1), ("Soon", 24), ("Fresh", 160)] {
        let person = principal(&mut admin, w.org, "person", name, "pending").await?;
        invitation(&mut admin, w.org, person, hours).await?;
    }
    principal(&mut admin, w.org, "team", "Data", "active").await?;
    principal(&mut admin, w.org, "service", "etl", "active").await?;
    workspace(&mut admin, w.org, "sales", false).await?;
    workspace(&mut admin, w.org, "old", true).await?;
    sqlx::query(
        "INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref, enabled) \
         VALUES ($1, $2, 'IdP', 'https://idp.example.com', 'c', 'r', false)",
    )
    .bind(w.org)
    .bind(Uuid::new_v4())
    .execute(&mut admin)
    .await?;

    // The build has `test` and not `gone`.
    sqlx::query(
        "INSERT INTO sign_in_providers (org_id, id, method, issuer, name, enabled) \
         VALUES ($1, gen_random_uuid(), 'test', 'one', 'One', false), \
                ($1, gen_random_uuid(), 'test', 'two', 'another', true), \
                ($1, gen_random_uuid(), 'gone', 'one', 'Gone', true)",
    )
    .bind(w.org)
    .execute(&mut admin)
    .await?;

    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'Other', 'other')")
        .bind(other)
        .execute(&mut admin)
        .await?;
    let stranger = principal(&mut admin, other, "person", "Stranger", "active").await?;
    make_admin(&mut admin, other, stranger).await?;
    workspace(&mut admin, other, "theirs", false).await?;

    let (status, body) = w.overview(&token).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let resets = before["people"]["needs_reset"]
        .as_i64()
        .ok_or("needs_reset is a number")?;
    // Ravi is active and has no way to sign in.
    assert_eq!(
        body["people"],
        json!({
            "active": 2,
            "invited": 3,
            "invitations_expiring": 1,
            "invitations_expired": 1,
            "deactivated": 1,
            "needs_reset": resets + 1,
            "teams": 1,
            "service_principals": 1,
            "active_tokens": 1,
        })
    );
    assert_eq!(
        body["sign_in"]["oidc_providers"],
        json!([{"name": "IdP", "enabled": false}])
    );
    assert_eq!(body["sign_in"]["oidc_providers_total"], 1);
    assert_eq!(
        body["sign_in"]["providers"],
        json!([{"name": "another", "enabled": true}, {"name": "One", "enabled": false}])
    );
    assert_eq!(body["sign_in"]["providers_total"], 2);
    // Setup makes the first workspace; a deleted one and another organization's are left out.
    assert_eq!(body["workspaces"]["total"], 2);
    assert_eq!(names(&body["workspaces"]["items"])?, ["default", "sales"]);
    assert_eq!(
        body["administrators"]["total"], 2,
        "not the deactivated one"
    );
    assert_eq!(
        names(&body["administrators"]["items"])?,
        ["Asha Rao", "Ravi"]
    );
    assert_eq!(
        body["attention"],
        json!([
            {"kind": "needs_reset", "count": resets + 1},
            {"kind": "invitations_expired", "count": 1},
            {"kind": "invitations_expiring", "count": 1},
        ])
    );
    Ok(())
}

/// A CLI token counts until it is idle too long, from its last use or, never used, from its making; a personal token
/// has no such limit.
#[tokio::test]
async fn a_cli_token_idle_too_long_is_not_an_active_one() -> TestResult {
    let w = World::new().await?;
    let token = w.token(w.asha).await?;
    let mut admin = w.db.connect_admin().await?;
    for (name, kind, made, used) in [
        ("fresh", "cli", 1, None),
        ("used", "cli", CLI_IDLE_DAYS + 9, Some(1)),
        ("idle", "cli", CLI_IDLE_DAYS + 9, Some(CLI_IDLE_DAYS + 1)),
        ("never used", "cli", CLI_IDLE_DAYS + 1, None),
        ("script", "personal", CLI_IDLE_DAYS + 9, None),
    ] {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO api_tokens SELECT (jsonb_populate_record(t, jsonb_build_object( \
                 'id', gen_random_uuid(), 'name', $2::text, 'kind', $3::text, \
                 'hash', '\\x' || encode(sha256(convert_to($2, 'UTF8')), 'hex'), \
                 'created_at', now() - make_interval(days => $4), \
                 'last_used_at', now() - make_interval(days => $5), \
                 'expires_at', now() + interval '1 day'))).* \
             FROM api_tokens t WHERE t.org_id = $1 AND t.name = 'script' AND t.principal_id = $6 LIMIT 1 \
             RETURNING id",
        )
        .bind(w.org)
        .bind(name)
        .bind(kind)
        .bind(made)
        .bind(used)
        .bind(w.asha)
        .fetch_one(&mut admin)
        .await?;
        assert_ne!(id, Uuid::nil());
    }
    let (status, body) = w.overview(&token).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The caller's own, `fresh`, `used` and `script`.
    assert_eq!(body["people"]["active_tokens"], 4, "{body}");
    Ok(())
}

#[tokio::test]
async fn a_long_list_of_identity_providers_is_cut_and_says_how_many_there_are() -> TestResult {
    let w = World::new().await?;
    let token = w.token(w.asha).await?;
    let mut admin = w.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref, enabled) \
         SELECT $1, gen_random_uuid(), 'IdP ' || to_char(n, 'FM00'), 'https://idp' || n || '.example.com', 'c', 'r', \
                true \
         FROM generate_series(1, 23) n",
    )
    .bind(w.org)
    .execute(&mut admin)
    .await?;
    let (status, body) = w.overview(&token).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sign_in"]["oidc_providers_total"], 23);
    let listed = names(&body["sign_in"]["oidc_providers"])?;
    assert_eq!(listed.len(), 20);
    assert_eq!(listed.first(), Some(&"IdP 01"));
    Ok(())
}

#[tokio::test]
async fn a_caller_who_is_not_an_admin_is_refused() -> TestResult {
    let w = World::new().await?;
    let mut admin = w.db.connect_admin().await?;
    let ravi = principal(&mut admin, w.org, "person", "Ravi", "active").await?;
    let token = w.token(ravi).await?;
    let (status, body) = w.overview(&token).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.get("people").is_none(), "{body}");
    Ok(())
}
