// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A service principal's trust rules over HTTP (`/org/service-principals/{id}/trust-rules`; ID2-1 PR 2): a make
//! only from a console session, the organization admin's rules (another issuer, Kubernetes, no end), the body's
//! `400`s, the deactivated `409`, the cap of 20, the list with its maker, a delete cascading to the rule's
//! tokens, and the records `trust_rule.create` / `.delete` with their details; through the frame against a
//! migrated database. The access decision is the access crate's (here a check that lets the organization's first
//! person and a second one, standing in for a `MANAGE` holder, through). Needs
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use jiff::Timestamp;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::{IDEMPOTENCY_KEY, Idempotency};
use krishiv_platform_api::{
    ApiRouter, CSRF_HEADER, Caller, FrameConfig, Listener, RouteEntry, RouteTable,
};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::own;
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::service_principal_routes::{self, PRINCIPAL_DEACTIVATED};
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::trust_rule::{ENVIRONMENT_WARNING, GITHUB_ISSUER, MAX_RULES};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId as _, TrustRuleId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const BASE: &str = "/api/v1/org/service-principals";

const CONSOLE: &str = "https://krishiv.example.com";

/// Lets the principals it names through and refuses anyone else.
#[derive(Debug)]
struct Through(Vec<Uuid>);

impl AccessCheck for Through {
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
                Err(ApiError::new(
                    ErrorCode::PermissionDenied,
                    "Not let through.",
                ))
            }
        })
    }
}

struct World {
    db: TestDb,
    app: Router,
    org: Uuid,
    /// The organization admin.
    asha: Uuid,
    /// A person the check lets through who is not an organization admin: a `MANAGE` holder.
    ravi: Uuid,
}

struct Answer {
    status: StatusCode,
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

        let ravi = Uuid::new_v4();
        let mut tx = db.store.organization(org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'Ravi', 'ravi', 'ravi@example.com', 'ravi@example.com')",
        )
        .bind(org)
        .bind(ravi)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0");
        let table = RouteTable::new(service_principal_routes::entries())
            .map_err(|p| format!("the table is valid: {p:?}"))?;
        let clock = Arc::new(ManualClock::at(Timestamp::now()));
        let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
            .idempotency(Idempotency::new(db.store.clone(), clock))
            .access(Arc::new(Through(vec![asha, ravi])))
            .authenticate(axum::middleware::from_fn_with_state(
                api.clone(),
                authenticate,
            ));
        let app = service_principal_routes::mount(router)?.finish(
            api,
            FrameConfig {
                allowed_origins: vec![HeaderValue::from_static(CONSOLE)],
                ..FrameConfig::default()
            },
        )?;
        Ok(Self {
            db,
            app,
            org,
            asha,
            ravi,
        })
    }

    /// A token of `principal` of `kind` with `scope`; its text.
    async fn token_of(
        &self,
        principal: Uuid,
        kind: TokenKind,
        scope: TokenScope,
    ) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let made = token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind,
                principal_id: principal,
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

    /// A full console session of `principal`'s; its cookie text.
    async fn session_of(&self, principal: Uuid) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let origin = Origin {
            client: Some("browser"),
            address: Some("192.0.2.7"),
        };
        let opened = session::open(&mut tx, self.org, principal, Stage::Full, &origin).await?;
        tx.commit().await?;
        Ok(opened.text.expose().to_owned())
    }

    /// A live workspace of the organization; its id.
    async fn workspace(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let ws = Uuid::new_v4();
        let label = format!("l{}", ws.simple());
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('eu-1', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $4, 'eu-1')",
        )
        .bind(self.org)
        .bind(ws)
        .bind(name)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(ws)
    }

    async fn call(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        self.keyed(token, method, uri, None, body).await
    }

    /// [`Self::call`] with an `Idempotency-Key`.
    async fn keyed(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        key: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(key) = key {
            request = request.header(IDEMPOTENCY_KEY, key);
        }
        request = if token.starts_with("kses_") {
            request
                .header(header::COOKIE, format!("{}={token}", session::COOKIE))
                .header(header::ORIGIN, CONSOLE)
                .header(CSRF_HEADER, "1")
        } else {
            request.header(header::AUTHORIZATION, format!("Bearer {token}"))
        };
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
        Ok(Answer { status, body })
    }

    /// A service principal made by Asha; its id text.
    async fn service_principal(&self, name: &str) -> Result<String, Box<dyn Error>> {
        let t = self
            .token_of(self.asha, TokenKind::Personal, TokenScope::Write)
            .await?;
        let made = self
            .call(&t, "POST", BASE, Some(json!({"name": name})))
            .await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        Ok(made.body["id"].as_str().ok_or("an id")?.to_owned())
    }

    /// `(object_id, details)` of the organization's records of `action` that were done, oldest first.
    async fn records(&self, action: &str) -> Result<Vec<(Option<String>, Value)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT object_id, details::text FROM org_audit_records \
             WHERE action = $1 AND outcome = 'allowed' ORDER BY at, id",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.into_iter()
            .map(|(id, d)| {
                Ok((
                    id,
                    d.map(|d| serde_json::from_str(&d))
                        .transpose()?
                        .unwrap_or(Value::Null),
                ))
            })
            .collect()
    }

    /// How many records with `action` say that the change failed.
    async fn failed(&self, action: &str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let n = sqlx::query_scalar(
            "SELECT count(*) FROM org_audit_records WHERE action = $1 AND outcome = 'failed'",
        )
        .bind(action)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(n)
    }

    /// The rows of `table` (`trust_rules` or `api_tokens`) of `principal`.
    async fn rows(&self, table: &str, principal: Uuid) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let sql = if table == "trust_rules" {
            "SELECT count(*) FROM trust_rules WHERE org_id = $1 AND principal_id = $2"
        } else {
            "SELECT count(*) FROM api_tokens WHERE org_id = $1 AND principal_id = $2"
        };
        let n = sqlx::query_scalar(sql)
            .bind(self.org)
            .bind(principal)
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(n)
    }
}

/// A GitHub rule on the main branch of repository 123.
fn github() -> Value {
    json!({
        "provider": "github",
        "claims": {"repository_id": "123", "repository_owner_id": "45", "ref": "refs/heads/main"},
        "scope": "run",
    })
}

fn field(body: &Value) -> Option<&str> {
    body.pointer("/error/details/0/field")
        .and_then(Value::as_str)
}

fn uuid_of(sp: &str) -> Result<Uuid, Box<dyn Error>> {
    Ok(sp
        .parse::<krishiv_platform_types::ServicePrincipalId>()?
        .as_uuid())
}

#[tokio::test]
async fn a_session_makes_lists_and_deletes_a_rule_with_its_records() -> TestResult {
    let w = World::new().await?;
    let sp = w.service_principal("deployer").await?;
    let rules = format!("{BASE}/{sp}/trust-rules");
    let console = w.session_of(w.asha).await?;
    let write = w
        .token_of(w.asha, TokenKind::Personal, TokenScope::Write)
        .await?;

    // A token, even a write one, makes no rule.
    let by_token = w.call(&write, "POST", &rules, Some(github())).await?;
    assert_eq!(by_token.status, StatusCode::FORBIDDEN, "{}", by_token.body);
    assert_eq!(
        by_token
            .body
            .pointer("/error/class")
            .and_then(Value::as_str),
        Some(own::SESSION_REQUIRED)
    );

    let made = w.call(&console, "POST", &rules, Some(github())).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let rule = &made.body["rule"];
    let rule_id = rule["id"].as_str().ok_or("a rule id")?.to_owned();
    assert!(rule_id.parse::<TrustRuleId>().is_ok(), "{rule_id}");
    assert_eq!(rule["issuer"], json!(GITHUB_ISSUER));
    assert_eq!(rule["scope"], json!("run"));
    assert_eq!(rule["token_minutes"], json!(15));
    assert!(rule["expires_at"].is_string(), "a rule ends by default");
    assert!(made.body.get("warning").is_none_or(Value::is_null));

    let records = w.records("trust_rule.create").await?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].0.as_deref(), Some(rule_id.as_str()));
    let details = &records[0].1;
    assert_eq!(details["issuer"], json!(GITHUB_ISSUER));
    assert_eq!(details["scope"], json!("run"));
    assert_eq!(details["service_principal"], json!(sp));
    let claims: Value = serde_json::from_str(details["claims"].as_str().ok_or("claims text")?)?;
    assert_eq!(claims["repository_id"], json!("123"));

    // A write token reads and deletes.
    let listed = w.call(&write, "GET", &rules, None).await?;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(listed.body["items"][0]["id"], json!(rule_id));
    assert_eq!(
        listed.body["items"][0]["created_by"]["name"],
        json!("Asha Rao")
    );

    // A rule's token goes with it.
    let sp_id = uuid_of(&sp)?;
    w.token_of(sp_id, TokenKind::Service, TokenScope::Run)
        .await?;
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query(
        "UPDATE api_tokens SET kind = 'exchange', rule_id = $3 WHERE org_id = $1 AND principal_id = $2",
    )
    .bind(w.org)
    .bind(sp_id)
    .bind(rule_id.parse::<TrustRuleId>()?.as_uuid())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(w.rows("api_tokens", sp_id).await?, 1);

    let read = w
        .token_of(w.asha, TokenKind::Personal, TokenScope::Read)
        .await?;
    let refused = w
        .call(&read, "DELETE", &format!("{rules}/{rule_id}"), None)
        .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);

    let gone = w
        .call(&write, "DELETE", &format!("{rules}/{rule_id}"), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    assert_eq!(w.rows("trust_rules", sp_id).await?, 0);
    assert_eq!(w.rows("api_tokens", sp_id).await?, 0);
    let deleted = w.records("trust_rule.delete").await?;
    assert_eq!(deleted.len(), 1);
    assert_eq!(deleted[0].0.as_deref(), Some(rule_id.as_str()));
    assert_eq!(deleted[0].1["issuer"], json!(GITHUB_ISSUER));

    let again = w
        .call(&write, "DELETE", &format!("{rules}/{rule_id}"), None)
        .await?;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn another_service_principal_s_rule_and_unknown_paths_answer_404() -> TestResult {
    let w = World::new().await?;
    let console = w.session_of(w.asha).await?;
    let sp = w.service_principal("one").await?;
    let other = w.service_principal("two").await?;
    let made = w
        .call(
            &console,
            "POST",
            &format!("{BASE}/{sp}/trust-rules"),
            Some(github()),
        )
        .await?;
    let rule_id = made.body["rule"]["id"]
        .as_str()
        .ok_or("a rule id")?
        .to_owned();
    let theirs = w
        .call(
            &console,
            "GET",
            &format!("{BASE}/{other}/trust-rules"),
            None,
        )
        .await?;
    assert_eq!(theirs.body["items"], json!([]));
    let wrong = w
        .call(
            &console,
            "DELETE",
            &format!("{BASE}/{other}/trust-rules/{rule_id}"),
            None,
        )
        .await?;
    assert_eq!(wrong.status, StatusCode::NOT_FOUND);
    for bad in [
        format!("{BASE}/nope/trust-rules"),
        format!("{BASE}/{}/trust-rules", Uuid::new_v4()),
    ] {
        let missing = w.call(&console, "GET", &bad, None).await?;
        assert_eq!(missing.status, StatusCode::NOT_FOUND, "{bad}");
        let missing = w.call(&console, "POST", &bad, Some(github())).await?;
        assert_eq!(missing.status, StatusCode::NOT_FOUND, "{bad}");
    }
    let malformed = w
        .call(
            &console,
            "DELETE",
            &format!("{BASE}/{sp}/trust-rules/nope"),
            None,
        )
        .await?;
    assert_eq!(malformed.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn only_an_org_admin_makes_kubernetes_other_issuer_and_endless_rules() -> TestResult {
    let w = World::new().await?;
    let sp = w.service_principal("deployer").await?;
    let rules = format!("{BASE}/{sp}/trust-rules");
    let admin = w.session_of(w.asha).await?;
    let holder = w.session_of(w.ravi).await?;

    // A `MANAGE` holder makes a github.com rule.
    let plain = w.call(&holder, "POST", &rules, Some(github())).await?;
    assert_eq!(plain.status, StatusCode::CREATED, "{}", plain.body);

    let mut endless = github();
    endless["never_expires"] = json!(true);
    let kubernetes = json!({
        "provider": "kubernetes",
        "issuer": "https://k8s.example.com",
        "claims": {"sub": "system:serviceaccount:ci:deployer"},
    });
    let mut enterprise = json!({
        "provider": "gitlab",
        "issuer": "https://gitlab.example.com",
        "claims": {"project_id": "7", "namespace_id": "8", "ref": "main", "ref_type": "branch"},
    });
    enterprise["scope"] = json!("read");
    for body in [endless, kubernetes, enterprise] {
        let refused = w.call(&holder, "POST", &rules, Some(body.clone())).await?;
        assert_eq!(
            refused.status,
            StatusCode::FORBIDDEN,
            "{body}: {}",
            refused.body
        );
        assert_eq!(
            refused.body.pointer("/error/code"),
            Some(&json!("permission_denied")),
            "{body}"
        );
        let made = w.call(&admin, "POST", &rules, Some(body.clone())).await?;
        assert_eq!(made.status, StatusCode::CREATED, "{body}: {}", made.body);
    }
    assert_eq!(w.records("trust_rule.create").await?.len(), 4);
    let listed = w.call(&admin, "GET", &rules, None).await?;
    let endless = listed.body["items"]
        .as_array()
        .ok_or("items")?
        .iter()
        .filter(|r| r["expires_at"].is_null())
        .count();
    assert_eq!(endless, 1, "{}", listed.body);
    Ok(())
}

/// A fresh P-256 public key as a JWK.
fn ec_jwk() -> Result<Value, Box<dyn Error>> {
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING)?;
    let point = pair.public_key().as_ref();
    let (x, y) = point
        .get(1..33)
        .zip(point.get(33..65))
        .ok_or("an uncompressed point")?;
    Ok(
        json!({"kty": "EC", "crv": "P-256", "kid": "k1", "x": URL_SAFE_NO_PAD.encode(x), "y": URL_SAFE_NO_PAD.encode(y)}),
    )
}

#[tokio::test]
async fn a_kubernetes_rule_keeps_its_pasted_keys_and_never_shows_them() -> TestResult {
    let w = World::new().await?;
    let sp = w.service_principal("deployer").await?;
    let rules = format!("{BASE}/{sp}/trust-rules");
    let admin = w.session_of(w.asha).await?;
    let key = ec_jwk()?;
    let body = json!({
        "provider": "kubernetes",
        "issuer": "https://k8s.internal.example.com",
        "claims": {"sub": "system:serviceaccount:ci:deployer"},
        "keys": {"keys": [key.clone()]},
    });
    let made = w.call(&admin, "POST", &rules, Some(body)).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let plain = w.call(&admin, "POST", &rules, Some(github())).await?;
    assert_eq!(plain.status, StatusCode::CREATED, "{}", plain.body);
    let listed = w.call(&admin, "GET", &rules, None).await?;
    let items = listed.body["items"].as_array().ok_or("items")?;
    let pasted: Vec<bool> = items
        .iter()
        .map(|r| {
            (
                r["provider"] == json!("kubernetes"),
                r["keys_pasted"] == json!(true),
            )
        })
        .map(|(k8s, pasted)| k8s == pasted)
        .collect();
    assert_eq!(pasted, [true, true], "{}", listed.body);
    assert!(
        !listed
            .body
            .to_string()
            .contains(key["x"].as_str().ok_or("x")?)
    );
    assert!(
        !made
            .body
            .to_string()
            .contains(key["x"].as_str().ok_or("x")?)
    );
    let mut tx = w.db.store.organization(w.org).await?;
    let stored: Option<String> =
        sqlx::query_scalar("SELECT keys::text FROM trust_rules WHERE provider = 'kubernetes'")
            .fetch_one(&mut *tx)
            .await?;
    tx.rollback().await?;
    let stored: Value = serde_json::from_str(&stored.ok_or("stored keys")?)?;
    assert_eq!(stored, json!({"keys": [key]}));
    Ok(())
}

#[tokio::test]
async fn a_refused_body_names_its_field() -> TestResult {
    let w = World::new().await?;
    let sp = w.service_principal("deployer").await?;
    let rules = format!("{BASE}/{sp}/trust-rules");
    let console = w.session_of(w.asha).await?;
    let ws = w.workspace("prod").await?;

    let mut by_name = github();
    by_name["claims"]["repository_id"] = json!("octo/repo");
    let mut short = github();
    short["token_minutes"] = json!(1);
    let mut past = github();
    past["expires_at"] = json!("2020-01-01T00:00:00Z");
    let mut far = github();
    far["expires_at"] = json!("2999-01-01T00:00:00Z");
    let mut not_a_time = github();
    not_a_time["expires_at"] = json!("tomorrow");
    let mut keys = github();
    keys["keys"] = json!({"keys": [ec_jwk()?]});
    let mut unknown = github();
    unknown["workspaces"] = json!([WorkspaceId::from_uuid(Uuid::new_v4()).to_string()]);
    for (body, name) in [
        (by_name, "claims"),
        (short, "token_minutes"),
        (past, "expires_at"),
        (far, "expires_at"),
        (not_a_time, "expires_at"),
        (unknown, "workspaces"),
        (keys, "keys"),
    ] {
        let refused = w.call(&console, "POST", &rules, Some(body.clone())).await?;
        assert_eq!(
            refused.status,
            StatusCode::BAD_REQUEST,
            "{body}: {}",
            refused.body
        );
        assert!(
            field(&refused.body).is_some_and(|f| f.starts_with(name)),
            "{name}: {}",
            refused.body
        );
    }
    let mut extra = github();
    extra["owner"] = json!("me");
    let unknown_field = w.call(&console, "POST", &rules, Some(extra)).await?;
    assert_eq!(unknown_field.status, StatusCode::BAD_REQUEST);
    assert!(w.records("trust_rule.create").await?.is_empty());

    // A live workspace, named twice, is kept once.
    let mut scoped = github();
    let ws_text = WorkspaceId::from_uuid(ws).to_string();
    scoped["workspaces"] = json!([ws_text, ws_text]);
    let made = w.call(&console, "POST", &rules, Some(scoped)).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    assert_eq!(made.body["rule"]["workspaces"], json!([ws_text]));
    let records = w.records("trust_rule.create").await?;
    assert_eq!(records[0].1["workspaces"], json!(ws_text));
    Ok(())
}

#[tokio::test]
async fn an_environment_rule_carries_the_warning() -> TestResult {
    let w = World::new().await?;
    let sp = w.service_principal("deployer").await?;
    let console = w.session_of(w.asha).await?;
    let body = json!({
        "provider": "github",
        "claims": {"repository_id": "123", "repository_owner_id": "45", "environment": "production"},
    });
    let made = w
        .call(
            &console,
            "POST",
            &format!("{BASE}/{sp}/trust-rules"),
            Some(body),
        )
        .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    assert_eq!(made.body["warning"], json!(ENVIRONMENT_WARNING));
    Ok(())
}

#[tokio::test]
async fn a_make_replays_under_one_idempotency_key() -> TestResult {
    let w = World::new().await?;
    let sp = w.service_principal("deployer").await?;
    let rules = format!("{BASE}/{sp}/trust-rules");
    let console = w.session_of(w.asha).await?;
    let body = json!({
        "provider": "github",
        "claims": {"repository_id": "123", "repository_owner_id": "45", "environment": "production"},
    });
    let first = w
        .keyed(&console, "POST", &rules, Some("rule-1"), Some(body.clone()))
        .await?;
    assert_eq!(first.status, StatusCode::CREATED, "{}", first.body);
    // A token of the same person gets the refusal, not the stored answer.
    let token = w
        .token_of(w.asha, TokenKind::Personal, TokenScope::Write)
        .await?;
    let by_token = w
        .keyed(&token, "POST", &rules, Some("rule-1"), Some(body.clone()))
        .await?;
    assert_eq!(by_token.status, StatusCode::FORBIDDEN, "{}", by_token.body);
    assert_eq!(
        by_token
            .body
            .pointer("/error/class")
            .and_then(Value::as_str),
        Some(own::SESSION_REQUIRED)
    );
    let again = w
        .keyed(&console, "POST", &rules, Some("rule-1"), Some(body))
        .await?;
    assert_eq!(again.status, StatusCode::CREATED, "{}", again.body);
    assert_eq!(
        again.body, first.body,
        "the stored answer, warning included"
    );
    assert_eq!(w.rows("trust_rules", uuid_of(&sp)?).await?, 1);
    assert_eq!(w.records("trust_rule.create").await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_deactivated_service_principal_gets_no_rule() -> TestResult {
    let w = World::new().await?;
    let sp = w.service_principal("deployer").await?;
    let console = w.session_of(w.asha).await?;
    let off = w
        .call(&console, "POST", &format!("{BASE}/{sp}:deactivate"), None)
        .await?;
    assert_eq!(off.status, StatusCode::OK, "{}", off.body);
    let refused = w
        .call(
            &console,
            "POST",
            &format!("{BASE}/{sp}/trust-rules"),
            Some(github()),
        )
        .await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(
        refused.body.pointer("/error/class").and_then(Value::as_str),
        Some(PRINCIPAL_DEACTIVATED)
    );
    assert_eq!(w.failed("trust_rule.create").await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_service_principal_has_at_most_twenty_rules_and_they_page() -> TestResult {
    let w = World::new().await?;
    let sp = w.service_principal("deployer").await?;
    let rules = format!("{BASE}/{sp}/trust-rules");
    let console = w.session_of(w.asha).await?;
    for n in 0..MAX_RULES {
        let mut body = github();
        body["claims"]["repository_id"] = json!(format!("{}", 100 + n));
        let made = w.call(&console, "POST", &rules, Some(body)).await?;
        assert_eq!(made.status, StatusCode::CREATED, "{n}: {}", made.body);
    }
    let over = w.call(&console, "POST", &rules, Some(github())).await?;
    assert_eq!(over.status, StatusCode::FORBIDDEN, "{}", over.body);
    assert_eq!(
        over.body.pointer("/error/code"),
        Some(&json!("quota_exceeded"))
    );

    let first = w
        .call(&console, "GET", &format!("{rules}?page_size=15"), None)
        .await?;
    assert_eq!(first.body["items"].as_array().map(Vec::len), Some(15));
    let next = first.body["next_page_token"]
        .as_str()
        .ok_or("a next page")?;
    let rest = w
        .call(
            &console,
            "GET",
            &format!("{rules}?page_size=15&page_token={next}"),
            None,
        )
        .await?;
    assert_eq!(rest.status, StatusCode::OK, "{}", rest.body);
    assert_eq!(rest.body["items"].as_array().map(Vec::len), Some(5));
    assert!(rest.body.get("next_page_token").is_none_or(Value::is_null));
    Ok(())
}
