// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's settings over HTTP: the
//! defaults at version 0, a write and its `ETag`, `If-Match`, an unknown key, a value out of range, the `409` that
//! names each admin a `sign_in.methods` change would leave without a way in (also beside a credential delete that
//! runs at the same time, in both orders), the audit records, a `read` token's
//! refusal, and another organization left at its default; through the frame against a migrated database. The access
//! decision is the access crate's (here a check that lets the organization's first person through and refuses anyone
//! else). Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_identity::Presented;
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::credential::{self, DeleteRefused};
use krishiv_platform_identity::me::CredentialKind;
use krishiv_platform_identity::org_setting_routes::{self, ADMINS_WOULD_LOSE_ACCESS};
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::ways_in;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{
    ApiError, CredentialId, ErrorCode, PersonId, PlatformId as _, SessionId,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Lets the admins through and refuses anyone else.
#[derive(Debug)]
struct AdminsOnly(Vec<Uuid>);

impl AccessCheck for AdminsOnly {
    fn check<'a>(
        &'a self,
        caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async move {
            if self.0.contains(&caller.principal_id) {
                Ok(())
            } else {
                Err(ApiError::new(ErrorCode::PermissionDenied, "Not an admin."))
            }
        })
    }
}

/// One organization and its first person (an organization admin with a password, inside the enrolment window).
struct Org {
    id: Uuid,
    asha: Uuid,
}

struct World {
    db: TestDb,
    app: Router,
    a: Org,
    b: Org,
}

struct Answer {
    status: StatusCode,
    etag: Option<String>,
    body: Value,
}

async fn org(db: &TestDb, email: &str) -> Result<Org, Box<dyn Error>> {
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
            email,
            password: "a long enough password",
        },
    )
    .await?;
    let org = Org {
        id: made.org_id,
        asha: made.principal_id,
    };
    made.tx.commit().await?;
    Ok(org)
}

/// A second organization with one person (`init` makes one organization an install, so it is made here).
async fn bare_org(db: &TestDb) -> Result<Org, Box<dyn Error>> {
    let org = Org {
        id: Uuid::new_v4(),
        asha: Uuid::new_v4(),
    };
    let mut admin = db.connect_admin().await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'Other', 'other')")
        .bind(org.id)
        .execute(&mut admin)
        .await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'Asha Rao', 'asha rao', 'asha@b.example.com', 'asha@b.example.com')",
    )
    .bind(org.id)
    .bind(org.asha)
    .execute(&mut admin)
    .await?;
    Ok(org)
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let a = org(&db, "asha@a.example.com").await?;
        let b = bare_org(&db).await?;
        let api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0");
        let table = RouteTable::new(org_setting_routes::entries())
            .map_err(|p| format!("the table is valid: {p:?}"))?;
        let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
            .access(Arc::new(AdminsOnly(vec![a.asha, b.asha])))
            .authenticate(axum::middleware::from_fn_with_state(
                api.clone(),
                authenticate,
            ));
        let app = org_setting_routes::mount(router)?.finish(api, FrameConfig::default())?;
        Ok(Self { db, app, a, b })
    }

    /// A token of `of`'s first person with `scope`; its text.
    async fn token(&self, of: &Org, scope: TokenScope) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(of.id).await?;
        let made = token::create(
            &mut tx,
            of.id,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: of.asha,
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
        key: &str,
        if_match: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/org/settings/{key}"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        if let Some(tag) = if_match {
            request = request.header(header::IF_MATCH, tag);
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
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok(Answer { status, etag, body })
    }

    /// `(outcome, reason_class, object_id, details)` of `of`'s audit records of `org_setting.set`, oldest first.
    async fn records(
        &self,
        of: &Org,
    ) -> Result<Vec<(String, Option<String>, Option<String>, Option<Value>)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(of.id).await?;
        let rows = sqlx::query_as(
            "SELECT outcome, reason_class, object_id, details FROM org_audit_records \
             WHERE action = 'org_setting.set' ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }

    /// Ends `of`'s first person's enrolment window, so a password alone is no way in under
    /// `password_and_second_step`.
    async fn end_enrolment(&self, of: &Org) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        sqlx::query("UPDATE principals SET enrol_until = now() - interval '1 minute' WHERE org_id = $1 AND id = $2")
            .bind(of.id)
            .bind(of.asha)
            .execute(&mut admin)
            .await?;
        Ok(())
    }
}

fn class(body: &Value) -> Option<&str> {
    body.pointer("/error/class").and_then(Value::as_str)
}

#[tokio::test]
async fn unset_keys_read_their_defaults_and_a_write_moves_the_version() -> TestResult {
    let world = World::new().await?;
    let token = world.token(&world.a, TokenScope::Write).await?;
    for (key, value) in [
        ("sign_in.methods", json!("password_and_second_step")),
        ("session.idle_minutes", json!(720)),
        ("token.max_days", json!(365)),
        ("analytics.events", json!("off")),
        ("analytics.retention_days", json!(90)),
        (
            "sign_in.second_steps",
            json!(["passkey", "totp", "recovery"]),
        ),
    ] {
        let read = world.call(&token, "GET", key, None, None).await?;
        assert_eq!(read.status, StatusCode::OK, "{key}: {}", read.body);
        assert_eq!(read.etag.as_deref(), Some("\"0\""), "{key}");
        assert_eq!(read.body["key"], json!(key));
        assert_eq!(read.body["value"], value, "{key}");
        assert_eq!(read.body["version"], json!(0), "{key}");
    }

    let set = world
        .call(
            &token,
            "PUT",
            "token.max_days",
            Some("\"0\""),
            Some(json!({"value": 90})),
        )
        .await?;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.etag.as_deref(), Some("\"1\""));
    assert_eq!(
        (&set.body["value"], &set.body["version"]),
        (&json!(90), &json!(1))
    );
    // Without If-Match: the last write wins.
    let again = world
        .call(
            &token,
            "PUT",
            "token.max_days",
            None,
            Some(json!({"value": 30})),
        )
        .await?;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(again.etag.as_deref(), Some("\"2\""));
    let read = world
        .call(&token, "GET", "token.max_days", None, None)
        .await?;
    assert_eq!(
        (&read.body["value"], read.etag.as_deref()),
        (&json!(30), Some("\"2\""))
    );

    // A stale If-Match: 412, nothing changes.
    let stale = world
        .call(
            &token,
            "PUT",
            "token.max_days",
            Some("\"1\""),
            Some(json!({"value": 7})),
        )
        .await?;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );
    let read = world
        .call(&token, "GET", "token.max_days", None, None)
        .await?;
    assert_eq!(read.body["value"], json!(30));

    // Identity reads the stored value (the token ceiling reads `token.max_days` with the same reader).
    let mut tx = world.db.store.organization(world.a.id).await?;
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT value::jsonb #>> '{}' FROM org_settings WHERE org_id = $1 AND key = 'token.max_days'",
    )
    .bind(world.a.id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(stored.as_deref(), Some("30"));

    let records = world.records(&world.a).await?;
    let allowed: Vec<_> = records.iter().filter(|r| r.0 == "allowed").collect();
    assert_eq!(allowed.len(), 2, "{records:?}");
    assert_eq!(allowed[0].2.as_deref(), Some("token.max_days"));
    assert_eq!(
        allowed[0].3.as_ref().and_then(|d| d.get("value")),
        Some(&json!("90")),
        "{records:?}"
    );

    // The other organization still reads its default.
    let theirs = world.token(&world.b, TokenScope::Write).await?;
    let read = world
        .call(&theirs, "GET", "token.max_days", None, None)
        .await?;
    assert_eq!(
        (&read.body["value"], read.etag.as_deref()),
        (&json!(365), Some("\"0\""))
    );
    Ok(())
}

#[tokio::test]
async fn an_unknown_key_is_404_and_a_bad_value_400() -> TestResult {
    let world = World::new().await?;
    let token = world.token(&world.a, TokenScope::Write).await?;
    let unknown = world
        .call(&token, "GET", "theme.colour", None, None)
        .await?;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.body);
    let unknown = world
        .call(
            &token,
            "PUT",
            "theme.colour",
            None,
            Some(json!({"value": "red"})),
        )
        .await?;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.body);
    for (key, value) in [
        ("token.max_days", json!(0)),
        ("token.max_days", json!(366)),
        ("token.max_days", json!("30")),
        ("analytics.retention_days", json!(6)),
        ("analytics.retention_days", json!(396)),
        ("analytics.retention_days", json!("90")),
        ("session.idle_minutes", json!(14)),
        ("session.idle_minutes", json!(43_201)),
        ("sign_in.methods", json!("magic_link")),
        ("sign_in.methods", json!(1)),
    ] {
        let refused = world
            .call(&token, "PUT", key, None, Some(json!({"value": value})))
            .await?;
        assert_eq!(
            refused.status,
            StatusCode::BAD_REQUEST,
            "{key} {value}: {}",
            refused.body
        );
        let read = world.call(&token, "GET", key, None, None).await?;
        assert_eq!(read.etag.as_deref(), Some("\"0\""), "{key} {value}");
    }
    Ok(())
}

#[tokio::test]
async fn a_sign_in_change_that_leaves_an_admin_no_way_in_is_409_naming_them() -> TestResult {
    let world = World::new().await?;
    let token = world.token(&world.a, TokenScope::Write).await?;
    let asha = json!([{"id": PersonId::from_uuid(world.a.asha).to_string(), "name": "Asha Rao"}]);
    for methods in ["passkey_only", "oidc_only"] {
        let refused = world
            .call(
                &token,
                "PUT",
                "sign_in.methods",
                None,
                Some(json!({"value": methods})),
            )
            .await?;
        assert_eq!(
            refused.status,
            StatusCode::CONFLICT,
            "{methods}: {}",
            refused.body
        );
        assert_eq!(class(&refused.body), Some(ADMINS_WOULD_LOSE_ACCESS));
        assert_eq!(
            refused.body.pointer("/error/details/admins"),
            Some(&asha),
            "{methods}: {}",
            refused.body
        );
    }
    let read = world
        .call(&token, "GET", "sign_in.methods", None, None)
        .await?;
    assert_eq!(
        (&read.body["value"], read.etag.as_deref()),
        (&json!("password_and_second_step"), Some("\"0\""))
    );
    let records = world.records(&world.a).await?;
    assert_eq!(records.len(), 2, "{records:?}");
    for record in &records {
        assert_ne!(record.0, "allowed", "{records:?}");
        assert_eq!(record.1.as_deref(), Some(ADMINS_WOULD_LOSE_ACCESS));
    }

    // Asha signs in through the organization's provider: oidc_only keeps her a way in.
    let mut admin = world.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref) \
         VALUES ($1, $2, 'Okta', 'https://acme.okta.com', 'krishiv', 'env:OIDC')",
    )
    .bind(world.a.id)
    .bind(Uuid::new_v4())
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "INSERT INTO oidc_subjects (org_id, issuer, subject, principal_id) VALUES ($1, 'https://acme.okta.com', 'asha-sub', $2)",
    )
    .bind(world.a.id)
    .bind(world.a.asha)
    .execute(&mut admin)
    .await?;
    let set = world
        .call(
            &token,
            "PUT",
            "sign_in.methods",
            Some("\"0\""),
            Some(json!({"value": "oidc_only"})),
        )
        .await?;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.etag.as_deref(), Some("\"1\""));
    Ok(())
}

impl World {
    /// Adds a one-time code and a passkey to `of`'s first person, who has a password; the passkey's id.
    async fn code_and_passkey(&self, of: &Org) -> Result<Uuid, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        let passkey = Uuid::new_v4();
        for (id, kind) in [(Uuid::new_v4(), "totp"), (passkey, "passkey")] {
            sqlx::query(
                "INSERT INTO credentials (org_id, id, principal_id, kind, secret, credential_id) \
                 VALUES ($1, $2, $3, $4, '\\x00', CASE WHEN $4 = 'passkey' THEN uuid_send($2) END)",
            )
            .bind(of.id)
            .bind(id)
            .bind(of.asha)
            .bind(kind)
            .execute(&mut admin)
            .await?;
        }
        Ok(passkey)
    }

    /// Waits until a backend waits on a lock that the backend `holder` holds.
    async fn someone_waits_on(&self, holder: i32) -> TestResult {
        self.until(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid)))",
            holder,
        )
        .await
    }

    /// Waits until the backend `pid` waits on a lock.
    async fn waits(&self, pid: i32) -> TestResult {
        self.until("SELECT cardinality(pg_blocking_pids($1)) > 0", pid)
            .await
    }

    /// Asks `question` about the backend `pid` until it is true, for at most 10 s: the proof that a transaction is
    /// blocked, where a sleep only hopes it is.
    async fn until(&self, question: &'static str, pid: i32) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let waiting: bool = sqlx::query_scalar(question)
                .bind(pid)
                .fetch_one(&mut admin)
                .await?;
            if waiting {
                return Ok(());
            }
            if tokio::time::Instant::now() > deadline {
                return Err(format!("no lock wait at backend {pid} within 10 s").into());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// `(sign_in.methods, whether Asha has a passkey)` as committed.
    async fn methods_and_passkey(&self, token: &str) -> Result<(Value, bool), Box<dyn Error>> {
        let read = self
            .call(token, "GET", "sign_in.methods", None, None)
            .await?;
        let mut tx = self.db.store.organization(self.a.id).await?;
        let passkey = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM credentials \
             WHERE org_id = $1 AND principal_id = $2 AND kind = 'passkey')",
        )
        .bind(self.a.id)
        .bind(self.a.asha)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok((read.body["value"].clone(), passkey))
    }
}

async fn pid(conn: &mut PgConnection) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(conn)
        .await
}

fn console() -> Presented {
    Presented::Session(SessionId::from_uuid(Uuid::new_v4()))
}

impl World {
    /// A person with a live code of `kind`, and a password or none. Their id.
    async fn coded(&self, name: &str, kind: &str, password: bool) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let state = if kind == "invite" {
            "pending"
        } else {
            "active"
        };
        let mut admin = self.db.connect_admin().await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
             VALUES ($1, $2, 'person', $3, $3, $3 || '@a.example.com', $3 || '@a.example.com', $4)",
        )
        .bind(self.a.id)
        .bind(id)
        .bind(name)
        .bind(state)
        .execute(&mut admin)
        .await?;
        if password {
            sqlx::query(
                "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
                 VALUES ($1, $2, $3, 'password', '\\x00')",
            )
            .bind(self.a.id)
            .bind(Uuid::new_v4())
            .bind(id)
            .execute(&mut admin)
            .await?;
        }
        sqlx::query(
            "INSERT INTO invitations (org_id, hash, kind, principal_id, invited_by, expires_at) \
             VALUES ($1, sha256(uuid_send($2)), $3, $2, $4, now() + interval '7 days')",
        )
        .bind(self.a.id)
        .bind(id)
        .bind(kind)
        .bind(self.a.asha)
        .execute(&mut admin)
        .await?;
        Ok(id)
    }

    /// Whose codes are live.
    async fn live_codes(&self) -> Result<Vec<Uuid>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_scalar(
            "SELECT i.principal_id FROM invitations i JOIN principals p ON p.id = i.principal_id \
             WHERE i.org_id = $1 AND i.used_at IS NULL ORDER BY p.name",
        )
        .bind(self.a.id)
        .fetch_all(&mut admin)
        .await?)
    }
}

/// A second-step code asks for the password. A change to methods without passwords uses it up, for good; an
/// invitation and the code of a full reset stay.
#[tokio::test]
async fn a_change_to_methods_without_passwords_uses_up_the_second_step_codes() -> TestResult {
    let world = World::new().await?;
    let token = world.token(&world.a, TokenScope::Write).await?;
    world.code_and_passkey(&world.a).await?;
    let full = world.coded("full", "reset", false).await?;
    let invited = world.coded("invited", "invite", false).await?;
    let second = world.coded("second", "reset", true).await?;
    let set = async |value: &str| {
        let value = Some(json!({"value": value}));
        let set = world
            .call(&token, "PUT", "sign_in.methods", None, value)
            .await?;
        assert_eq!(set.status, StatusCode::OK, "{}", set.body);
        world.live_codes().await
    };
    assert_eq!(
        set("password_and_second_step").await?,
        [full, invited, second]
    );
    assert_eq!(set("passkey_only").await?, [full, invited]);
    assert_eq!(set("password_and_second_step").await?, [full, invited]);
    Ok(())
}

/// A change of the method ends every `enrol` session of the organization, whoever's it is; the same value again ends
/// none, and full sessions stay.
#[tokio::test]
async fn a_new_sign_in_method_ends_the_enrolment_sessions() -> TestResult {
    let world = World::new().await?;
    let token = world.token(&world.a, TokenScope::Write).await?;
    world.code_and_passkey(&world.a).await?;
    let mut admin = world.db.connect_admin().await?;
    // `oidc_only` asks that an admin can sign in with the provider.
    for sql in [
        "INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref, enabled) \
         VALUES ($1, $2, 'IdP', 'https://idp.example.com', 'client', 'env:OIDC', true)",
        "INSERT INTO oidc_subjects (org_id, issuer, subject, principal_id) \
         VALUES ($1, 'https://idp.example.com', 'asha', $2)",
    ] {
        sqlx::query(sql)
            .bind(world.a.id)
            .bind(world.a.asha)
            .execute(&mut admin)
            .await?;
    }
    // An invited person, one with an open reset link, and one whose link is used up; another organization's person.
    let invited = world.coded("invited", "invite", false).await?;
    let reset = world.coded("reset", "reset", false).await?;
    let started = world.coded("started", "reset", true).await?;
    sqlx::query("UPDATE invitations SET used_at = now() WHERE org_id = $1 AND principal_id = $2")
        .bind(world.a.id)
        .bind(started)
        .execute(&mut admin)
        .await?;
    let people = [
        (world.a.id, invited),
        (world.a.id, reset),
        (world.a.id, started),
        (world.b.id, world.b.asha),
    ];
    for (from, to, left) in [
        ("password_and_second_step", "password_and_second_step", 1),
        ("password_and_second_step", "passkey_only", 0),
        ("passkey_only", "passkey_only", 1),
        ("passkey_only", "oidc_only", 0),
        ("oidc_only", "oidc_only", 1),
        ("oidc_only", "password_and_second_step", 0),
    ] {
        sqlx::query("DELETE FROM sessions")
            .execute(&mut admin)
            .await?;
        for (org, person) in people {
            for stage in ["enrol", "full"] {
                sqlx::query(
                    "INSERT INTO sessions (org_id, id, hash, principal_id, stage, expires_at) \
                     VALUES ($1, gen_random_uuid(), sha256(uuid_send(gen_random_uuid())), $2, $3, \
                             now() + interval '1 hour')",
                )
                .bind(org)
                .bind(person)
                .bind(stage)
                .execute(&mut admin)
                .await?;
            }
        }
        let value = Some(json!({ "value": to }));
        let set = world
            .call(&token, "PUT", "sign_in.methods", None, value)
            .await?;
        assert_eq!(set.status, StatusCode::OK, "{}", set.body);
        for (org, person) in people {
            let found: (i64, i64) = sqlx::query_as(
                "SELECT count(*) FILTER (WHERE stage = 'enrol'), count(*) FILTER (WHERE stage = 'full') \
                 FROM sessions WHERE org_id = $1 AND principal_id = $2",
            )
            .bind(org)
            .bind(person)
            .fetch_one(&mut admin)
            .await?;
            let left = if org == world.a.id { left } else { 1 };
            assert_eq!(found, (left, 1), "{from} to {to}: {person}");
        }
    }
    Ok(())
}

/// The delete of an admin's only passkey is not committed yet when `passkey_only` is asked for: the change waits
/// for it, sees the passkey gone and is refused.
#[tokio::test]
async fn a_sign_in_change_waits_for_a_credential_delete_and_is_refused() -> TestResult {
    let world = World::new().await?;
    let token = world.token(&world.a, TokenScope::Write).await?;
    let passkey = CredentialId::from_uuid(world.code_and_passkey(&world.a).await?);

    let mut tx = world.db.store.organization(world.a.id).await?;
    let holder = pid(&mut tx).await?;
    let deleted = credential::delete(&mut tx, world.a.id, world.a.asha, console(), passkey).await?;
    assert_eq!(deleted, Ok(CredentialKind::Passkey));
    let (change, ()) = tokio::try_join!(
        world.call(
            &token,
            "PUT",
            "sign_in.methods",
            None,
            Some(json!({"value": "passkey_only"})),
        ),
        async {
            world.someone_waits_on(holder).await?;
            tx.commit().await?;
            Ok(())
        }
    )?;
    assert_eq!(change.status, StatusCode::CONFLICT, "{}", change.body);
    assert_eq!(class(&change.body), Some(ADMINS_WOULD_LOSE_ACCESS));
    assert_eq!(
        world.methods_and_passkey(&token).await?,
        (json!("password_and_second_step"), false)
    );
    Ok(())
}

/// An admin who has a password alone, and no enrolment window (`enrol_until` is null), has no way in under
/// `password_and_second_step`.
#[tokio::test]
async fn an_admin_with_a_password_alone_has_no_way_in() -> TestResult {
    let world = World::new().await?;
    let token = world.token(&world.a, TokenScope::Write).await?;
    world.code_and_passkey(&world.a).await?;
    let ravi = Uuid::new_v4();
    let mut tx = world.db.store.organization(world.a.id).await?;
    for sql in [
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'Ravi', 'ravi', 'ravi@example.com', 'ravi@example.com')",
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret) \
         VALUES ($1, gen_random_uuid(), $2, 'password', 'x')",
    ] {
        sqlx::query(sql)
            .bind(world.a.id)
            .bind(ravi)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let value = json!({"value": "password_and_second_step"});
    let refused = world
        .call(&token, "PUT", "sign_in.methods", None, Some(value))
        .await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(class(&refused.body), Some(ADMINS_WOULD_LOSE_ACCESS));
    assert_eq!(
        refused.body.pointer("/error/details/admins"),
        Some(&json!([{"id": PersonId::from_uuid(ravi).to_string(), "name": "Ravi"}])),
        "{}",
        refused.body
    );
    Ok(())
}

/// A new organization admin without a passkey is not committed yet when `passkey_only` is asked for: the change
/// waits for the grant, counts the new admin and is refused.
#[tokio::test]
async fn a_sign_in_change_waits_for_a_new_admin_and_is_refused() -> TestResult {
    let world = World::new().await?;
    let token = world.token(&world.a, TokenScope::Write).await?;
    world.code_and_passkey(&world.a).await?;
    let ravi = Uuid::new_v4();
    let mut tx = world.db.store.organization(world.a.id).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'Ravi', 'ravi', 'ravi@example.com', 'ravi@example.com')",
    )
    .bind(world.a.id)
    .bind(ravi)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let mut tx = world.db.store.organization(world.a.id).await?;
    let holder = pid(&mut tx).await?;
    let state = ways_in::lock_person(&mut tx, world.a.id, ravi).await?;
    assert_eq!(state.as_deref(), Some("active"));
    sqlx::query(
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $3)",
    )
    .bind(world.a.id)
    .bind(ravi)
    .bind(world.a.asha)
    .execute(&mut *tx)
    .await?;
    let (change, ()) = tokio::try_join!(
        world.call(
            &token,
            "PUT",
            "sign_in.methods",
            None,
            Some(json!({"value": "passkey_only"})),
        ),
        async {
            world.someone_waits_on(holder).await?;
            tx.commit().await?;
            Ok(())
        }
    )?;
    assert_eq!(change.status, StatusCode::CONFLICT, "{}", change.body);
    assert_eq!(class(&change.body), Some(ADMINS_WOULD_LOSE_ACCESS));
    assert_eq!(
        change.body["error"]["details"]["admins"][0]["name"], "Ravi",
        "{}",
        change.body
    );
    Ok(())
}

/// The other order: `passkey_only` has passed its check and is not committed yet when the admin deletes their only
/// passkey. The delete waits for the change, reads the new setting and is refused.
#[tokio::test]
async fn a_credential_delete_waits_for_a_sign_in_change_and_is_refused() -> TestResult {
    let world = World::new().await?;
    let token = world.token(&world.a, TokenScope::Write).await?;
    let passkey = CredentialId::from_uuid(world.code_and_passkey(&world.a).await?);
    let first = world
        .call(
            &token,
            "PUT",
            "sign_in.methods",
            None,
            Some(json!({"value": "password_and_second_step"})),
        )
        .await?;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);

    // The change stops at the setting's row, which comes after its check: this transaction holds it.
    let mut row = world.db.store.organization(world.a.id).await?;
    let row_holder = pid(&mut row).await?;
    sqlx::query(
        "SELECT 1 FROM org_settings WHERE org_id = $1 AND key = 'sign_in.methods' FOR UPDATE",
    )
    .bind(world.a.id)
    .execute(&mut *row)
    .await?;
    let mut tx = world.db.store.organization(world.a.id).await?;
    let deleter = pid(&mut tx).await?;
    let (checked, wait_for_check) = tokio::sync::oneshot::channel();
    let (change, deleted, ()) = tokio::try_join!(
        world.call(
            &token,
            "PUT",
            "sign_in.methods",
            None,
            Some(json!({"value": "passkey_only"})),
        ),
        async {
            wait_for_check.await?;
            let done =
                credential::delete(&mut tx, world.a.id, world.a.asha, console(), passkey).await?;
            tx.commit().await?;
            Ok(done)
        },
        async {
            world.someone_waits_on(row_holder).await?;
            checked.send(()).map_err(|()| "the delete is gone")?;
            world.waits(deleter).await?;
            row.rollback().await?;
            Ok(())
        }
    )?;
    assert_eq!(change.status, StatusCode::OK, "{}", change.body);
    assert_eq!(deleted, Err(DeleteRefused::LastSecondStep));
    assert_eq!(
        world.methods_and_passkey(&token).await?,
        (json!("passkey_only"), true)
    );
    Ok(())
}

#[tokio::test]
async fn past_the_enrolment_window_a_password_alone_is_no_way_in() -> TestResult {
    let world = World::new().await?;
    let token = world.token(&world.a, TokenScope::Write).await?;
    let mut admin = world.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'sign_in.methods', '\"oidc_only\"')",
    )
    .bind(world.a.id)
    .execute(&mut admin)
    .await?;
    world.end_enrolment(&world.a).await?;
    let refused = world
        .call(
            &token,
            "PUT",
            "sign_in.methods",
            None,
            Some(json!({"value": "password_and_second_step"})),
        )
        .await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(class(&refused.body), Some(ADMINS_WOULD_LOSE_ACCESS));
    Ok(())
}

#[tokio::test]
async fn a_read_token_reads_and_changes_nothing() -> TestResult {
    let world = World::new().await?;
    let read = world.token(&world.a, TokenScope::Read).await?;
    let answer = world
        .call(&read, "GET", "token.max_days", None, None)
        .await?;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let refused = world
        .call(
            &read,
            "PUT",
            "token.max_days",
            None,
            Some(json!({"value": 30})),
        )
        .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let answer = world
        .call(&read, "GET", "token.max_days", None, None)
        .await?;
    assert_eq!(answer.etag.as_deref(), Some("\"0\""));
    Ok(())
}
