// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An MCP client's sign-in over HTTP: registration, the authorize request, the consent page's read and the person's
//! answer, through the frame against a migrated database. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::sync::Arc;
use std::time::SystemTime;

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
use krishiv_platform_identity::routes::{self, AuthApi, McpSigner};
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::signer::{McpClaims, Signer};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{McpClientId, PersonId, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use url::Url;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const CONSOLE: &str = "https://krishiv.example.com";
const CLIENTS: &str = "/api/v1/auth/clients";
const AUTHORIZE: &str = "/api/v1/auth/authorize";
const TOKEN: &str = "/api/v1/auth/mcp-token";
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
    signer: McpSigner,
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
        let signer = McpSigner::default();
        let api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0")
            .with_mcp_signer(signer.clone());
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
            signer,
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

    /// Loads a new signer, as the local compute loop does; a token of it verifies with the keys returned.
    fn load_signer(&self) -> Result<PlatformKeys, Box<dyn Error>> {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("krishiv-mcp-keys-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let made = Signer::load_or_create(&dir, SystemTime::now());
        std::fs::remove_dir_all(&dir)?;
        let (signer, _) = made?;
        let keys = PlatformKeys::new();
        keys.replace([(signer.kid().to_owned(), signer.public_key().to_vec())]);
        self.signer.put(Arc::new(signer));
        Ok(keys)
    }

    /// The code of a sign-in of `client` the person allowed.
    async fn code(&self, client: &str) -> Result<String, Box<dyn Error>> {
        let cookie = self.session(Stage::Full).await?;
        let body = json!({"request": self.request(client), "allow": true});
        let answer = self
            .call("POST", CONSENT, As::Cookie(&cookie), Some(body))
            .await?;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        Ok(parameter(text(&answer.body, "redirect_to")?, "code")?.ok_or("a code")?)
    }

    /// The form that redeems `code`.
    fn redeem(&self, client: &str, code: &str) -> Value {
        json!({
            "grant_type": "authorization_code",
            "client_id": client,
            "resource": resource(self.ws),
            "code": code,
            "redirect_uri": REDIRECT,
            "code_verifier": VERIFIER,
        })
    }

    /// The form that trades `refresh` for the next pair.
    fn refresh(&self, client: &str, refresh: &str) -> Value {
        json!({
            "grant_type": "refresh_token",
            "client_id": client,
            "resource": resource(self.ws),
            "refresh_token": refresh,
        })
    }

    /// The token route's status and body for `form`.
    async fn exchange(&self, form: &Value) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let query = with_query(TOKEN, form)?;
        let (_, form) = query.split_once('?').ok_or("a form")?;
        self.post_form("application/x-www-form-urlencoded", form.to_owned())
            .await
    }

    async fn post_form(
        &self,
        media_type: &str,
        body: String,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let request = Request::builder()
            .method("POST")
            .uri(TOKEN)
            .header(header::CONTENT_TYPE, media_type)
            .body(Body::from(body))?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    /// How many live tokens the workspace has.
    async fn live_tokens(&self) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let n = sqlx::query_scalar("SELECT count(*) FROM mcp_token_ids")
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(n)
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

/// The OAuth error of a refused exchange.
fn refused(answer: &(StatusCode, Value)) -> (u16, Option<&str>) {
    (
        answer.0.as_u16(),
        answer.1.get("error").and_then(Value::as_str),
    )
}

#[tokio::test]
async fn a_code_buys_a_token_and_each_refresh_token_the_next_one() -> TestResult {
    let w = World::new().await?;
    let keys = w.load_signer()?;
    let client = w.client().await?;
    let code = w.code(&client).await?;

    let (status, first) = w.exchange(&w.redeem(&client, &code)).await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(text(&first, "token_type")?, "Bearer");
    assert_eq!(first.get("expires_in"), Some(&json!(900)));
    let claims: McpClaims =
        serde_json::from_value(keys.verify_at(text(&first, "access_token")?, SystemTime::now())?)?;
    assert_eq!(
        claims.aud,
        format!("krishiv:ws:{}:mcp", WorkspaceId::from_uuid(w.ws))
    );
    assert_eq!(
        (claims.sub, claims.org_id, claims.workspace_id),
        (w.person, w.org, w.ws)
    );
    assert_eq!(claims.client_id.to_string(), client);
    assert_eq!(claims.exp - claims.iat, 900);

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let row: (Uuid, String, f64) = sqlx::query_as(
        "SELECT principal_id, client_id, extract(epoch FROM expires_at)::float8 FROM mcp_token_ids WHERE jti = $1",
    )
    .bind(&claims.jti)
    .fetch_one(&mut *tx)
    .await?;
    let record: (Option<String>, Option<String>, Option<Value>) = sqlx::query_as(
        "SELECT principal_id, token_id, details FROM audit_records WHERE action = 'mcp_token.issue'",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!((row.0, row.1), (w.person, client.clone()));
    #[expect(
        clippy::cast_precision_loss,
        reason = "unix seconds of this century are exact"
    )]
    let apart = (row.2 - claims.exp as f64).abs();
    assert!(apart < 5.0, "the row and the token end together: {apart}");
    assert_eq!(
        (record.0, record.1.as_deref()),
        (
            Some(PersonId::from_uuid(w.person).to_string()),
            Some(claims.jti.as_str())
        )
    );
    let grant = record.2.as_ref().and_then(|d| d.get("grant_type"));
    assert_eq!(grant, Some(&json!("authorization_code")));

    let used = text(&first, "refresh_token")?;
    let (status, second) = w.exchange(&w.refresh(&client, used)).await?;
    assert_eq!(status, StatusCode::OK, "{second}");
    let next = text(&second, "refresh_token")?;
    assert_ne!(next, used);
    assert_eq!(w.live_tokens().await?, 2);

    // The person's first token turned a setup step, the second one did not.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let turned: Vec<Value> = sqlx::query_scalar(
        "SELECT data FROM outbox WHERE type = 'onboarding.changed' AND subject_id = $1",
    )
    .bind(w.person)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(turned.len(), 1, "{turned:?}");
    assert_eq!(
        turned[0].pointer("/steps/2/done"),
        Some(&json!(true)),
        "{turned:?}"
    );

    // A second use of a refresh token: one of the two users is a thief, so the sign-in and its tokens end.
    let again = w.exchange(&w.refresh(&client, used)).await?;
    assert_eq!(refused(&again), (400, Some("invalid_grant")), "{}", again.1);
    assert_eq!(w.live_tokens().await?, 0);
    let after = w.exchange(&w.refresh(&client, next)).await?;
    assert_eq!(refused(&after), (400, Some("invalid_grant")), "{}", after.1);
    Ok(())
}

#[tokio::test]
async fn a_second_use_of_a_code_ends_the_sign_in() -> TestResult {
    let w = World::new().await?;
    w.load_signer()?;
    let client = w.client().await?;
    let form = w.redeem(&client, &w.code(&client).await?);
    let (status, body) = w.exchange(&form).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let again = w.exchange(&form).await?;
    assert_eq!(refused(&again), (400, Some("invalid_grant")), "{}", again.1);
    assert_eq!(w.live_tokens().await?, 0);

    // It leaves one record, however often the code comes back.
    let third = w.exchange(&form).await?;
    assert_eq!(refused(&third), (400, Some("invalid_grant")), "{}", third.1);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let records: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT principal_id, reason_class FROM audit_records \
         WHERE action = 'mcp_token.issue' AND outcome = 'denied'",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let person = PersonId::from_uuid(w.person).to_string();
    assert_eq!(records, [(Some(person), Some("reused".to_owned()))]);
    Ok(())
}

/// Whoever has the code and not the verifier stole the code: it buys nothing, then or later.
#[tokio::test]
async fn a_code_without_its_verifier_ends_the_sign_in() -> TestResult {
    let w = World::new().await?;
    w.load_signer()?;
    let client = w.client().await?;
    let form = w.redeem(&client, &w.code(&client).await?);
    for form in [changed(&form, "code_verifier", Some(CHALLENGE)), form] {
        let answer = w.exchange(&form).await?;
        assert_eq!(
            refused(&answer),
            (400, Some("invalid_grant")),
            "{}",
            answer.1
        );
    }
    assert_eq!(w.live_tokens().await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_person_put_out_of_the_workspace_gets_no_token_and_keeps_the_refresh_token() -> TestResult
{
    let w = World::new().await?;
    w.load_signer()?;
    let client = w.client().await?;
    let (_, first) = w
        .exchange(&w.redeem(&client, &w.code(&client).await?))
        .await?;
    let form = w.refresh(&client, text(&first, "refresh_token")?);
    let mut admin = w.db.connect_admin().await?;
    sqlx::query("DELETE FROM workspace_members WHERE principal_id = $1")
        .bind(w.person)
        .execute(&mut admin)
        .await?;
    let out = w.exchange(&form).await?;
    assert_eq!(refused(&out), (400, Some("invalid_grant")), "{}", out.1);
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.person)
    .execute(&mut admin)
    .await?;
    let (status, body) = w.exchange(&form).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

#[tokio::test]
async fn a_client_may_name_the_workspace_by_name_and_with_a_compute() -> TestResult {
    let w = World::new().await?;
    w.load_signer()?;
    let cookie = w.session(Stage::Full).await?;
    let client = w.client().await?;
    for address in ["/w/Sales/mcp", "/w/sales/mcp/c/etl"] {
        let named = format!("{CONSOLE}{address}");
        let request = changed(&w.request(&client), "resource", Some(&named));
        let page = w
            .call(
                "GET",
                &with_query(CONSENT, &request)?,
                As::Cookie(&cookie),
                None,
            )
            .await?;
        assert_eq!(page.status, StatusCode::OK, "{address}: {}", page.body);
        let body = json!({"request": request, "allow": true});
        let allowed = w
            .call("POST", CONSENT, As::Cookie(&cookie), Some(body))
            .await?;
        assert_eq!(
            allowed.status,
            StatusCode::OK,
            "{address}: {}",
            allowed.body
        );
        let code = parameter(text(&allowed.body, "redirect_to")?, "code")?.ok_or("a code")?;
        // The code is for the workspace, so any address of that workspace redeems it and another one's does not.
        let form = w.redeem(&client, &code);
        let elsewhere = format!("{CONSOLE}/w/payroll/mcp");
        let answer = w
            .exchange(&changed(&form, "resource", Some(&elsewhere)))
            .await?;
        assert_eq!(
            refused(&answer),
            (400, Some("invalid_grant")),
            "{}",
            answer.1
        );
        let (status, body) = w
            .exchange(&changed(&form, "resource", Some(&named)))
            .await?;
        assert_eq!(status, StatusCode::OK, "{address}: {body}");
    }
    Ok(())
}

#[tokio::test]
async fn an_unknown_workspace_name_gets_no_consent_and_no_token() -> TestResult {
    let w = World::new().await?;
    w.load_signer()?;
    let cookie = w.session(Stage::Full).await?;
    let client = w.client().await?;
    let unknown = format!("{CONSOLE}/w/nowhere/mcp");
    let request = changed(&w.request(&client), "resource", Some(&unknown));

    let page = w
        .call(
            "GET",
            &with_query(CONSENT, &request)?,
            As::Cookie(&cookie),
            None,
        )
        .await?;
    assert_eq!(page.status, StatusCode::NOT_FOUND, "{}", page.body);
    for (allow, status) in [(true, StatusCode::NOT_FOUND), (false, StatusCode::OK)] {
        let body = json!({"request": request, "allow": allow});
        let answer = w
            .call("POST", CONSENT, As::Cookie(&cookie), Some(body))
            .await?;
        assert_eq!(answer.status, status, "{}", answer.body);
    }
    let records = w.records("client.consent").await?;
    assert!(
        records.iter().all(|(_, _, details)| details
            .as_ref()
            .is_none_or(|d| d.get("workspace").is_none())),
        "{records:?}"
    );

    let form = w.redeem(&client, &w.code(&client).await?);
    let answer = w
        .exchange(&changed(&form, "resource", Some(&unknown)))
        .await?;
    assert_eq!(
        refused(&answer),
        (400, Some("invalid_grant")),
        "{}",
        answer.1
    );
    Ok(())
}

#[tokio::test]
async fn the_token_route_refuses_in_the_words_of_oauth() -> TestResult {
    let w = World::new().await?;
    let client = w.client().await?;
    let form = w.redeem(&client, &w.code(&client).await?);
    // No signer yet: nothing is spent, as the exchange at the end shows.
    let early = w.exchange(&form).await?;
    assert_eq!(
        refused(&early),
        (503, Some("temporarily_unavailable")),
        "{}",
        early.1
    );
    w.load_signer()?;

    let stranger = McpClientId::from_uuid(Uuid::new_v4()).to_string();
    let elsewhere = resource(w.closed);
    for (field, value, error) in [
        ("grant_type", None, "invalid_request"),
        ("grant_type", Some("password"), "unsupported_grant_type"),
        ("client_id", None, "invalid_request"),
        ("client_id", Some("editor"), "invalid_client"),
        ("client_id", Some(stranger.as_str()), "invalid_client"),
        ("resource", None, "invalid_request"),
        (
            "resource",
            Some("https://other.example/mcp"),
            "invalid_target",
        ),
        ("resource", Some(elsewhere.as_str()), "invalid_grant"),
        ("code", Some(""), "invalid_request"),
        ("code", Some("nonsense"), "invalid_grant"),
        ("redirect_uri", None, "invalid_request"),
        ("code_verifier", None, "invalid_request"),
    ] {
        let answer = w.exchange(&changed(&form, field, value)).await?;
        assert_eq!(
            refused(&answer),
            (400, Some(error)),
            "{field}={value:?}: {}",
            answer.1
        );
        assert!(answer.1.get("error_description").is_some(), "{}", answer.1);
    }
    // The frame's own refusals speak the same language.
    let json = w.post_form("application/json", form.to_string()).await?;
    assert_eq!(refused(&json).1, Some("invalid_request"), "{}", json.1);

    // RFC 6749 section 3.2: a parameter the server does not know is ignored.
    let (status, body) = w.exchange(&changed(&form, "audience", Some("x"))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

#[tokio::test]
async fn a_token_after_a_rotation_is_signed_by_the_new_key() -> TestResult {
    let w = World::new().await?;
    let old = w.load_signer()?;
    // The compute loop puts the next key in the same slot when it starts to sign.
    let new = w.load_signer()?;
    let client = w.client().await?;
    let code = w.code(&client).await?;

    let (status, answer) = w.exchange(&w.redeem(&client, &code)).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let token = text(&answer, "access_token")?;
    assert!(
        new.verify_at(token, SystemTime::now()).is_ok(),
        "the new key signed it"
    );
    assert!(
        old.verify_at(token, SystemTime::now()).is_err(),
        "the old key did not"
    );
    Ok(())
}
