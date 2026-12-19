// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An MCP client's sign-in over HTTP: registration, the authorize request, the consent page's read and the person's
//! answer, through the frame against a migrated database. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use krishiv_platform_api::{ApiRouter, CSRF_HEADER, FrameConfig, Listener, RouteTable};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::mcp_routes::{
    INVALID_CLIENT_REQUEST, INVALID_REDIRECT_URI, UNKNOWN_CLIENT,
};
use krishiv_platform_identity::mcp_sign_in::{Spent, redeem_code};
use krishiv_platform_identity::own::{self, OwnPrincipal, SESSION_REQUIRED};
use krishiv_platform_identity::routes::{self, AuthApi};
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{McpClientId, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use url::Url;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const CONSOLE: &str = "https://krishiv.example.com";
const CLIENTS: &str = "/api/v1/auth/clients";
const AUTHORIZE: &str = "/api/v1/auth/authorize";
const CONSENT: &str = "/api/v1/me/client-consent";
/// What the client registers, and what it asks for at a sign-in: the port differs.
const REGISTERED: &str = "http://127.0.0.1/callback";
const REDIRECT: &str = "http://127.0.0.1:50123/callback";
// RFC 7636, appendix B.
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

/// An organization with two workspaces, of which the person is a member of the first only.
struct World {
    db: TestDb,
    app: Router,
    org: Uuid,
    person: Uuid,
    ws: Uuid,
    closed: Uuid,
}

struct Answer {
    status: StatusCode,
    location: Option<String>,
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
        let (org, person) = (made.org_id, made.principal_id);
        made.tx.commit().await?;

        let (ws, closed) = (Uuid::new_v4(), Uuid::new_v4());
        let mut admin = db.connect_admin().await?;
        for (id, name) in [(ws, "sales"), (closed, "payroll")] {
            let label = format!("{name}-1");
            sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('eu-1', $1)")
                .bind(&label)
                .execute(&mut admin)
                .await?;
            sqlx::query(
                "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
                 VALUES ($1, $2, $3, $3, $4, 'eu-1', 'active')",
            )
            .bind(org)
            .bind(id)
            .bind(name)
            .bind(&label)
            .execute(&mut admin)
            .await?;
        }
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(person)
        .execute(&mut admin)
        .await?;
        Ok(Self {
            db,
            app,
            org,
            person,
            ws,
            closed,
        })
    }

    /// The cookie text of a new session of the person.
    async fn session(&self, stage: Stage) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let origin = Origin {
            client: None,
            address: None,
        };
        let opened = session::open(&mut tx, self.org, self.person, stage, &origin).await?;
        tx.commit().await?;
        Ok(opened.text.expose().to_owned())
    }

    /// A personal token limited to `workspaces` (none: every workspace of the person).
    async fn token(&self, workspaces: &[Uuid]) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let made = token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: self.person,
                name: "script",
                scope: TokenScope::Write,
                expiry: Expiry::Longest,
                workspaces,
            },
        )
        .await?
        .map_err(|r| format!("the token is made: {r:?}"))?;
        tx.commit().await?;
        Ok(made.text.expose().to_owned())
    }

    /// The id of a client registered over HTTP.
    async fn client(&self) -> Result<String, Box<dyn Error>> {
        let body = json!({"client_name": "Editor", "redirect_uris": [REGISTERED]});
        let answer = self.call("POST", CLIENTS, As::Nobody, Some(body)).await?;
        assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
        Ok(text(&answer.body, "client_id")?.to_owned())
    }

    /// The request a client makes for the person's workspace.
    fn request(&self, client: &str) -> Value {
        json!({
            "response_type": "code",
            "client_id": client,
            "redirect_uri": REDIRECT,
            "code_challenge": CHALLENGE,
            "code_challenge_method": "S256",
            "resource": resource(self.ws),
            "state": "a&b c",
        })
    }

    async fn call(
        &self,
        method: &str,
        uri: &str,
        who: As<'_>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::USER_AGENT, "mcp-routes-test/1");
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
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()?;
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok(Answer {
            status,
            location,
            body,
        })
    }

    /// `(action, object_id, details)` of the organization's audit records with `action`, oldest first.
    async fn records(
        &self,
        action: &str,
    ) -> Result<Vec<(String, Option<String>, Option<Value>)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows = sqlx::query_as(
            "SELECT action, object_id, details FROM org_audit_records \
             WHERE org_id = $1 AND action = $2 ORDER BY at, id",
        )
        .bind(self.org)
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

fn text<'a>(body: &'a Value, field: &str) -> Result<&'a str, Box<dyn Error>> {
    body.get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("no {field} in {body}").into())
}

/// A workspace's MCP address.
fn resource(workspace: Uuid) -> String {
    format!("{CONSOLE}/w/{}/mcp", WorkspaceId::from_uuid(workspace))
}

/// `path` with `request` as its query.
fn with_query(path: &str, request: &Value) -> Result<String, Box<dyn Error>> {
    let mut url = Url::parse(CONSOLE)?;
    url.set_path(path);
    for (name, value) in request.as_object().ok_or("a request is an object")? {
        let value = value.as_str().ok_or("a field is text")?;
        url.query_pairs_mut().append_pair(name, value);
    }
    Ok(format!("{path}?{}", url.query().ok_or("a query")?))
}

/// `request` with `field` set, or left out.
fn changed(request: &Value, field: &str, value: Option<&str>) -> Value {
    let mut request = request.clone();
    if let Some(fields) = request.as_object_mut() {
        match value {
            Some(value) => fields.insert(field.to_owned(), json!(value)),
            None => fields.remove(field),
        };
    }
    request
}

/// The value of `name` in the query of `to`.
fn parameter(to: &str, name: &str) -> Result<Option<String>, Box<dyn Error>> {
    Ok(Url::parse(to)?
        .query_pairs()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.into_owned()))
}

#[tokio::test]
async fn a_client_registers_with_addresses_on_the_persons_machine_only() -> TestResult {
    let w = World::new().await?;
    // RFC 7591: a field the server does not use is ignored.
    let body = json!({
        "client_name": "Editor", "redirect_uris": [REGISTERED], "scope": "all", "logo_uri": "https://x.example",
    });
    let made = w.call("POST", CLIENTS, As::Nobody, Some(body)).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let id = text(&made.body, "client_id")?;
    id.parse::<McpClientId>()?;
    assert_eq!(text(&made.body, "token_endpoint_auth_method")?, "none");
    assert!(made.body.get("client_secret").is_none(), "{}", made.body);
    assert!(made.body.get("logo_uri").is_none(), "{}", made.body);
    let records = w.records("client.register").await?;
    assert_eq!(records.len(), 1, "{records:?}");

    for (name, addresses, expected) in [
        ("", json!([REGISTERED]), None),
        ("a\u{7}b", json!([REGISTERED]), None),
        ("Editor", json!([]), Some(INVALID_REDIRECT_URI)),
        (
            "Editor",
            json!(["https://evil.example/cb"]),
            Some(INVALID_REDIRECT_URI),
        ),
        (
            "Editor",
            json!([REGISTERED, "http://127.0.0.1.evil.example/cb"]),
            Some(INVALID_REDIRECT_URI),
        ),
    ] {
        let body = json!({"client_name": name, "redirect_uris": addresses});
        let refused = w.call("POST", CLIENTS, As::Nobody, Some(body)).await?;
        assert_eq!(
            refused.status,
            StatusCode::BAD_REQUEST,
            "{name:?} {addresses}: {}",
            refused.body
        );
        if expected.is_some() {
            assert_eq!(class(&refused.body), expected, "{}", refused.body);
        }
    }
    assert_eq!(w.records("client.register").await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_unproven_address_is_never_sent_to() -> TestResult {
    let w = World::new().await?;
    let good = w.request(&w.client().await?);
    let nobody = McpClientId::from_uuid(Uuid::new_v4()).to_string();
    for (field, value, expected) in [
        ("client_id", Some(nobody.as_str()), UNKNOWN_CLIENT),
        ("client_id", Some("editor"), UNKNOWN_CLIENT),
        ("client_id", None, UNKNOWN_CLIENT),
        ("redirect_uri", None, INVALID_REDIRECT_URI),
        (
            "redirect_uri",
            Some("http://127.0.0.1:50123/other"),
            INVALID_REDIRECT_URI,
        ),
        (
            "redirect_uri",
            Some("https://evil.example/callback"),
            INVALID_REDIRECT_URI,
        ),
    ] {
        let uri = with_query(AUTHORIZE, &changed(&good, field, value))?;
        let answer = w.call("GET", &uri, As::Nobody, None).await?;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{uri}");
        assert_eq!(class(&answer.body), Some(expected), "{uri}");
        assert_eq!(answer.location, None, "{uri}");
    }
    Ok(())
}

#[tokio::test]
async fn a_later_fault_goes_to_the_client_and_a_good_request_to_the_consent_page() -> TestResult {
    let w = World::new().await?;
    let good = w.request(&w.client().await?);
    let elsewhere = resource(w.ws).replace("krishiv.", "evil.");
    for (field, value, error) in [
        ("response_type", None, "invalid_request"),
        ("response_type", Some("token"), "unsupported_response_type"),
        ("code_challenge", None, "invalid_request"),
        ("code_challenge", Some("short"), "invalid_request"),
        ("code_challenge_method", None, "invalid_request"),
        ("code_challenge_method", Some("plain"), "invalid_request"),
        ("resource", None, "invalid_target"),
        ("resource", Some(elsewhere.as_str()), "invalid_target"),
    ] {
        let uri = with_query(AUTHORIZE, &changed(&good, field, value))?;
        let answer = w.call("GET", &uri, As::Nobody, None).await?;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{uri}");
        let to = answer.location.ok_or("a redirect")?;
        assert!(to.starts_with(&format!("{REDIRECT}?")), "{to}");
        assert_eq!(parameter(&to, "error")?.as_deref(), Some(error), "{uri}");
        assert_eq!(parameter(&to, "state")?.as_deref(), Some("a&b c"), "{uri}");
        assert_eq!(parameter(&to, "code")?, None, "{uri}");
    }

    // Nothing is said here about the workspace: a closed one leads to the page too, which answers 404 once signed in.
    let closed = changed(&good, "resource", Some(&resource(w.closed)));
    for request in [&good, &closed] {
        let uri = with_query(AUTHORIZE, request)?;
        let answer = w.call("GET", &uri, As::Nobody, None).await?;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{uri}");
        let to = answer.location.ok_or("a redirect")?;
        assert!(to.starts_with(&format!("{CONSOLE}/authorize?")), "{to}");
        for (name, value) in request.as_object().ok_or("an object")? {
            assert_eq!(parameter(&to, name)?.as_deref(), value.as_str(), "{name}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn the_consent_page_shows_a_members_workspace_only() -> TestResult {
    let w = World::new().await?;
    let cookie = w.session(Stage::Full).await?;
    let good = w.request(&w.client().await?);
    let uri = with_query(CONSENT, &good)?;
    let shown = w.call("GET", &uri, As::Cookie(&cookie), None).await?;
    assert_eq!(shown.status, StatusCode::OK, "{}", shown.body);
    assert_eq!(text(&shown.body, "client_name")?, "Editor");
    assert_eq!(text(&shown.body, "redirect_uri")?, REDIRECT);
    assert_eq!(text(&shown.body, "workspace_name")?, "sales");

    for ws in [w.closed, Uuid::new_v4()] {
        let request = changed(&good, "resource", Some(&resource(ws)));
        let uri = with_query(CONSENT, &request)?;
        let hidden = w.call("GET", &uri, As::Cookie(&cookie), None).await?;
        assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.body);
        let body = json!({"request": request, "allow": true});
        let refused = w
            .call("POST", CONSENT, As::Cookie(&cookie), Some(body))
            .await?;
        assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);
    }
    let plain = with_query(
        CONSENT,
        &changed(&good, "code_challenge_method", Some("plain")),
    )?;
    let bad = w.call("GET", &plain, As::Cookie(&cookie), None).await?;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.body);
    assert_eq!(class(&bad.body), Some(INVALID_CLIENT_REQUEST));
    assert_eq!(bad.location, None);
    assert_eq!(w.records("client.consent").await?.len(), 0);
    Ok(())
}

#[tokio::test]
async fn a_token_limited_to_workspaces_reads_no_other_ones_name() -> TestResult {
    let w = World::new().await?;
    let uri = with_query(CONSENT, &w.request(&w.client().await?))?;
    for token in [w.token(&[]).await?, w.token(&[w.ws]).await?] {
        let shown = w.call("GET", &uri, As::Bearer(&token), None).await?;
        assert_eq!(shown.status, StatusCode::OK, "{}", shown.body);
        assert_eq!(text(&shown.body, "workspace_name")?, "sales");
    }
    let other = w.token(&[w.closed]).await?;
    let hidden = w.call("GET", &uri, As::Bearer(&other), None).await?;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.body);
    Ok(())
}

#[tokio::test]
async fn an_allowed_client_gets_a_code_that_redeems_and_a_denied_one_gets_none() -> TestResult {
    let w = World::new().await?;
    let cookie = w.session(Stage::Full).await?;
    let client = w.client().await?;
    let request = w.request(&client);

    let body = json!({"request": request, "allow": false});
    let denied = w
        .call("POST", CONSENT, As::Cookie(&cookie), Some(body))
        .await?;
    assert_eq!(denied.status, StatusCode::OK, "{}", denied.body);
    let to = text(&denied.body, "redirect_to")?;
    assert_eq!(parameter(to, "error")?.as_deref(), Some("access_denied"));
    assert_eq!(parameter(to, "code")?, None);

    let body = json!({"request": request, "allow": true});
    let allowed = w
        .call("POST", CONSENT, As::Cookie(&cookie), Some(body))
        .await?;
    assert_eq!(allowed.status, StatusCode::OK, "{}", allowed.body);
    let to = text(&allowed.body, "redirect_to")?;
    assert!(to.starts_with(&format!("{REDIRECT}?")), "{to}");
    assert_eq!(parameter(to, "state")?.as_deref(), Some("a&b c"));
    let code = parameter(to, "code")?.ok_or("a code")?;

    let records = w.records("client.consent").await?;
    let decisions: Vec<_> = records
        .iter()
        .map(|(_, _, details)| details.as_ref()?.get("decision")?.as_str())
        .collect();
    assert_eq!(decisions, [Some("deny"), Some("allow")], "{records:?}");
    assert!(
        records.iter().all(|r| !format!("{r:?}").contains(&code)),
        "the code is in no record"
    );

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let spent = redeem_code(
        &mut tx,
        w.org,
        w.ws,
        client.parse::<McpClientId>()?.as_uuid(),
        &code,
        REDIRECT,
        VERIFIER,
    )
    .await?;
    tx.commit().await?;
    assert!(matches!(spent, Spent::Good { .. }), "{spent:?}");
    Ok(())
}

#[tokio::test]
async fn only_a_full_console_session_decides() -> TestResult {
    let w = World::new().await?;
    let request = w.request(&w.client().await?);
    let body = json!({"request": request, "allow": true});
    let token = w.token(&[]).await?;
    let refused = w
        .call("POST", CONSENT, As::Bearer(&token), Some(body.clone()))
        .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(class(&refused.body), Some(SESSION_REQUIRED));
    let enrol = w.session(Stage::Enrol).await?;
    let refused = w
        .call("POST", CONSENT, As::Cookie(&enrol), Some(body.clone()))
        .await?;
    assert!(
        refused.status.is_client_error(),
        "{}: {}",
        refused.status,
        refused.body
    );
    let refused = w.call("POST", CONSENT, As::Nobody, Some(body)).await?;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{}", refused.body);
    let mut admin = w.db.connect_admin().await?;
    let consents: i64 = sqlx::query_scalar("SELECT count(*) FROM oauth_consents WHERE org_id = $1")
        .bind(w.org)
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(consents, 0);
    Ok(())
}
