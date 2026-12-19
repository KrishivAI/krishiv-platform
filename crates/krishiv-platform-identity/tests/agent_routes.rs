// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's agents over HTTP (`/org/agents`, `/w/{ws}/agents`; AM-T1): who may make, read, change, hand on
//! and delete one; its two live credentials; admission to a workspace and leaving it; what a delete takes with it; and
//! that the service principal routes do not answer for an agent. Through the frame against a migrated database. The
//! access decision is the access crate's: here a check that lets the organization's first person do everything and
//! anyone else only what needs `use`. Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use jiff::Timestamp;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::{IDEMPOTENCY_KEY, IDEMPOTENCY_REPLAYED, Idempotency};
use krishiv_platform_api::{
    ApiRouter, CSRF_HEADER, Caller, FrameConfig, Listener, RouteEntry, RouteTable,
};
use krishiv_platform_identity::agent_routes::{self, AGENT_CREDENTIAL_LIMIT, AGENT_NAME_TAKEN};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_identity::{service_principal_routes, team_routes};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::owned::OwnedKind;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{
    ApiError, ErrorCode, PersonId, PlatformId as _, ServicePrincipalId, TeamId, WorkspaceId,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const BASE: &str = "/api/v1/org/agents";

/// The owned kind these tests register: the catalog's `catalogs`, as `krishiv-platform-catalog` registers it.
const CATALOGS: OwnedKind = OwnedKind {
    table: "catalogs",
    kind: "'catalog'",
    owner: "owner_id",
    touch: "version = version + 1, updated_at = now()",
};

const CONSOLE: &str = "https://krishiv.example.com";

/// Lets `admin` through, and anyone else where the route needs only `use`.
#[derive(Debug)]
struct AdminOnly(Uuid);

impl AccessCheck for AdminOnly {
    fn check<'a>(
        &'a self,
        caller: &'a Caller,
        verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async move {
            if caller.principal_id == self.0 || verb == "use" {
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

        let api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0")
            .with_owned_kinds([CATALOGS]);
        let table = RouteTable::new(
            [
                agent_routes::entries(),
                service_principal_routes::entries(),
                team_routes::entries(),
            ]
            .concat(),
        )
        .map_err(|p| format!("the table is valid: {p:?}"))?;
        let clock = Arc::new(ManualClock::at(Timestamp::now()));
        let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
            .idempotency(Idempotency::new(db.store.clone(), clock))
            .access(Arc::new(AdminOnly(asha)))
            .authenticate(axum::middleware::from_fn_with_state(
                api.clone(),
                authenticate,
            ));
        let app = team_routes::mount(service_principal_routes::mount(agent_routes::mount(
            router,
        )?)?)?
        .finish(
            api,
            FrameConfig {
                allowed_origins: vec![HeaderValue::from_static(CONSOLE)],
                ..FrameConfig::default()
            },
        )?;
        Ok(Self { db, app, org, asha })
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

    /// A full console session of `principal`; its cookie text.
    async fn session(&self, principal: Uuid) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let origin = Origin {
            client: Some("browser"),
            address: Some("192.0.2.7"),
        };
        let opened = session::open(&mut tx, self.org, principal, Stage::Full, &origin).await?;
        tx.commit().await?;
        let text = opened.text.expose().to_owned();
        assert!(text.starts_with("kses_"), "a session's text form");
        Ok(text)
    }

    /// A token of Asha's with `scope`.
    async fn token(&self, scope: TokenScope) -> Result<String, Box<dyn Error>> {
        self.token_of(self.asha, TokenKind::Personal, scope).await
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

    /// Runs `sql` with `binds` in a transaction of the workspace `ws` (`None`: of the organization).
    async fn exec(&self, ws: Option<Uuid>, sql: &'static str, binds: &[Uuid]) -> TestResult {
        let mut tx = match ws {
            Some(ws) => self.db.store.workspace(self.org, ws).await?,
            None => self.db.store.organization(self.org).await?,
        };
        let mut query = sqlx::query(sql);
        for b in binds {
            query = query.bind(*b);
        }
        query.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The count `sql` (binds `org`, `principal`) answers in the workspace `ws` (`None`: the organization).
    async fn count(
        &self,
        ws: Option<Uuid>,
        sql: &'static str,
        principal: Uuid,
    ) -> Result<i64, Box<dyn Error>> {
        let mut tx = match ws {
            Some(ws) => self.db.store.workspace(self.org, ws).await?,
            None => self.db.store.organization(self.org).await?,
        };
        let (n,): (i64,) = sqlx::query_as(sql)
            .bind(self.org)
            .bind(principal)
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(n)
    }

    /// An MCP token id of `principal` in `ws`.
    async fn mcp_token(&self, ws: Uuid, principal: Uuid) -> TestResult {
        self.exec(
            Some(ws),
            "INSERT INTO mcp_token_ids (org_id, workspace_id, jti, principal_id, client_id, expires_at) \
             VALUES ($1, $2, gen_random_uuid()::text, $3, 'client', now() + interval '1 hour')",
            &[self.org, ws, principal],
        )
        .await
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
        let mut request = Request::builder().method(method).uri(uri);
        // A session's text goes in the cookie, as the console sends it; any other text is a bearer token.
        request = if token.starts_with("kses_") {
            request
                .header(header::COOKIE, format!("{}={token}", session::COOKIE))
                .header(header::ORIGIN, CONSOLE)
                .header(CSRF_HEADER, "1")
        } else {
            request.header(header::AUTHORIZATION, format!("Bearer {token}"))
        };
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

    /// The permission version of `ws` (0 when it has no row).
    async fn version(&self, ws: Uuid) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, ws).await?;
        let (v,): (i64,) = sqlx::query_as(
            "SELECT coalesce(max(version), 0) FROM workspace_permission_versions \
             WHERE org_id = $1 AND workspace_id = $2",
        )
        .bind(self.org)
        .bind(ws)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(v)
    }

    /// `(object_id, object_name)` of the organization's audit records of `action` that was done, oldest first.
    async fn records(
        &self,
        action: &str,
    ) -> Result<Vec<(Option<String>, Option<String>)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows = sqlx::query_as(
            "SELECT object_id, object_name FROM org_audit_records WHERE action = $1 AND outcome = 'allowed' ORDER BY at, id",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }

    /// A principal of `kind` (`principals.kind`) named `name`; its id.
    async fn principal(&self, kind: &str, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, $3, $4, lower($4), \
                     CASE WHEN $3 = 'person' THEN lower($4) || '@example.com' END, \
                     CASE WHEN $3 = 'person' THEN lower($4) || '@example.com' END)",
        )
        .bind(self.org)
        .bind(id)
        .bind(kind)
        .bind(name)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// The details of the organization's audit records of `action` that was done, oldest first.
    async fn details(&self, action: &str) -> Result<Vec<Value>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows: Vec<(Option<String>,)> = sqlx::query_as(
            "SELECT details::text FROM org_audit_records WHERE action = $1 AND outcome = 'allowed' ORDER BY at, id",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.into_iter()
            .map(|(d,)| {
                Ok(d.map(|d| serde_json::from_str(&d))
                    .transpose()?
                    .unwrap_or(Value::Null))
            })
            .collect()
    }
}

fn class(answer: &Answer) -> Option<&str> {
    answer.body.pointer("/error/class").and_then(Value::as_str)
}

fn field(answer: &Answer) -> Option<&str> {
    answer
        .body
        .pointer("/error/details/0/field")
        .and_then(Value::as_str)
}

fn person(id: Uuid) -> Value {
    json!({"kind": "person", "id": PersonId::from_uuid(id).to_string()})
}

fn team(id: Uuid) -> Value {
    json!({"kind": "team", "id": TeamId::from_uuid(id).to_string()})
}

fn names(answer: &Answer) -> Vec<&str> {
    answer.body["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["name"].as_str())
        .collect()
}

/// An agent made over HTTP: its wire id, its principal id and its path.
struct Made {
    wire: String,
    id: Uuid,
    uri: String,
}

impl World {
    /// Asha makes an agent named `name` that `owner` answers for.
    async fn agent(&self, name: &str, owner: Value) -> Result<Made, Box<dyn Error>> {
        let t = self.token(TokenScope::Write).await?;
        let body = json!({"name": name, "owner": owner, "purpose": "Answers questions."});
        let made = self.call(&t, "POST", BASE, None, Some(body)).await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        let wire = made.body["id"].as_str().ok_or("an id")?.to_owned();
        Ok(Made {
            id: wire.parse::<ServicePrincipalId>()?.as_uuid(),
            uri: format!("{BASE}/{wire}"),
            wire,
        })
    }

    /// Asha admits `agent` to `ws`.
    async fn admit(&self, ws: Uuid, agent: &Made) -> Result<Answer, Box<dyn Error>> {
        let t = self.token(TokenScope::Write).await?;
        let body = json!({"agent": agent.wire});
        self.call(&t, "POST", &in_ws(ws), None, Some(body)).await
    }

    /// `(action, details)` of the audit records of what was done in `ws`, oldest first.
    async fn workspace_records(&self, ws: Uuid) -> Result<Vec<(String, Value)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, ws).await?;
        let rows: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT action, details::text FROM audit_records WHERE outcome = 'allowed' ORDER BY at, id")
                .fetch_all(&mut *tx)
                .await?;
        tx.rollback().await?;
        rows.into_iter()
            .map(|(action, d)| {
                Ok((
                    action,
                    serde_json::from_str(d.as_deref().unwrap_or("null"))?,
                ))
            })
            .collect()
    }
}

/// The agents of the workspace `ws`.
fn in_ws(ws: Uuid) -> String {
    format!("/api/v1/w/{}/agents", WorkspaceId::from_uuid(ws))
}

#[tokio::test]
async fn an_admin_makes_agents_owned_by_a_person_or_a_team() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let zoe = w.principal("person", "Zoe").await?;
    let data = w.principal("team", "Data").await?;
    let body = json!({"name": " Support  desk ", "owner": person(zoe), "purpose": "Answers.", "software": "Acme 2"});
    let made = w
        .keyed(&t, "POST", BASE, None, Some("k-1"), Some(body.clone()))
        .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let wire = made.body["id"].as_str().ok_or("an id")?;
    assert_eq!(made.location.as_deref(), Some(&*format!("{BASE}/{wire}")));
    assert_eq!(made.etag.as_deref(), Some("\"1\""));
    assert_eq!(made.body["owner"]["kind"], "person");
    assert_eq!(made.body["owner"]["name"], "Zoe");
    assert_eq!(made.body["software"], "Acme 2");
    assert_eq!(made.body["state"], "active");
    assert!(!made.replayed);

    let again = w
        .keyed(&t, "POST", BASE, None, Some("k-1"), Some(body))
        .await?;
    assert!(again.replayed);
    assert_eq!((again.status, &again.body), (made.status, &made.body));
    let details = w.details("agent.create").await?;
    assert_eq!(details.len(), 1, "the replay makes no second agent");
    assert_eq!(details[0]["owner_kind"], "person");

    let of_team = w.agent("Reports", team(data)).await?;
    let read = w.call(&t, "GET", &of_team.uri, None, None).await?;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.body["owner"]["kind"], "team");
    assert_eq!(read.etag.as_deref(), Some("\"1\""));
    // It starts with no workspace and no credential.
    let none = w
        .count(
            None,
            "SELECT count(*) FROM agent_credentials WHERE org_id = $1 AND agent_id = $2",
            of_team.id,
        )
        .await?;
    assert_eq!(none, 0);
    Ok(())
}

#[tokio::test]
async fn an_agent_is_not_made_by_a_non_admin_or_for_an_owner_who_cannot_answer_for_it() -> TestResult
{
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let zoe = w.principal("person", "Zoe").await?;
    let bot = w.principal("service", "bot").await?;
    let first = w.agent("First", person(w.asha)).await?;
    let body = |owner: Value| json!({"name": "Second", "owner": owner, "purpose": "Answers."});

    let hers = w
        .token_of(zoe, TokenKind::Personal, TokenScope::Write)
        .await?;
    let refused = w
        .call(&hers, "POST", BASE, None, Some(body(person(zoe))))
        .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    let read_only = w.token(TokenScope::Read).await?;
    let refused = w
        .call(&read_only, "POST", BASE, None, Some(body(person(zoe))))
        .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);

    // The request knows no other kind of owner.
    for owner in [
        json!({"kind": "service_principal", "id": ServicePrincipalId::from_uuid(bot).to_string()}),
        json!({"kind": "agent", "id": first.wire}),
    ] {
        let refused = w
            .call(&t, "POST", BASE, None, Some(body(owner.clone())))
            .await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{owner}");
    }
    for owner in [
        person(Uuid::new_v4()),
        // A person's id under the other kind.
        team(zoe),
        json!({"kind": "person", "id": "nonsense"}),
    ] {
        let refused = w
            .call(&t, "POST", BASE, None, Some(body(owner.clone())))
            .await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{owner}");
        assert_eq!(field(&refused), Some("owner"), "{owner}: {}", refused.body);
    }
    for (name, value) in [
        ("name", json!("")),
        ("purpose", json!("  ")),
        ("purpose", json!("a\nb")),
        ("software", json!("x".repeat(201))),
    ] {
        let mut bad = body(person(zoe));
        bad[name] = value.clone();
        let refused = w.call(&t, "POST", BASE, None, Some(bad)).await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{name}: {value}");
        assert_eq!(field(&refused), Some(name), "{}", refused.body);
    }
    assert_eq!(w.records("agent.create").await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_name_is_taken_until_its_agent_is_deleted() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let first = w.agent("Support", person(w.asha)).await?;
    let body = json!({"name": "SUPPORT", "owner": person(w.asha), "purpose": "Answers."});
    let taken = w.call(&t, "POST", BASE, None, Some(body.clone())).await?;
    assert_eq!(taken.status, StatusCode::CONFLICT);
    assert_eq!(class(&taken), Some(AGENT_NAME_TAKEN));
    let gone = w
        .call(&t, "DELETE", &first.uri, Some("\"1\""), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    let free = w.call(&t, "POST", BASE, None, Some(body)).await?;
    assert_eq!(free.status, StatusCode::CREATED, "{}", free.body);
    assert_ne!(free.body["id"], first.wire);
    Ok(())
}

#[tokio::test]
async fn only_its_owner_the_owning_team_and_admins_see_an_agent() -> TestResult {
    let w = World::new().await?;
    let zoe = w.principal("person", "Zoe").await?;
    let sam = w.principal("person", "Sam").await?;
    let kim = w.principal("person", "Kim").await?;
    let data = w.principal("team", "Data").await?;
    w.exec(
        None,
        "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
        &[w.org, data, sam],
    )
    .await?;
    let hers = w.agent("Hers", person(zoe)).await?;
    let teams = w.agent("Teams", team(data)).await?;
    let credential = format!("{}/credentials", hers.uri);

    let stranger = w.session(kim).await?;
    let change = json!({"purpose": "Mine now."});
    for (method, uri, if_match, body) in [
        ("GET", hers.uri.clone(), None, None),
        ("GET", teams.uri.clone(), None, None),
        (
            "PATCH",
            hers.uri.clone(),
            Some("\"1\""),
            Some(change.clone()),
        ),
        ("GET", credential.clone(), None, None),
        ("POST", credential.clone(), None, Some(json!({}))),
        (
            "DELETE",
            format!(
                "{credential}/{}",
                krishiv_platform_types::AgentCredentialId::from_uuid(zoe)
            ),
            None,
            None,
        ),
    ] {
        let hidden = w.call(&stranger, method, &uri, if_match, body).await?;
        assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{method} {uri}");
    }
    let t = w.token(TokenScope::Read).await?;
    for (principal, seen, hidden) in [(zoe, &hers, &teams), (sam, &teams, &hers)] {
        let session = w.session(principal).await?;
        let read = w.call(&session, "GET", &seen.uri, None, None).await?;
        assert_eq!(read.status, StatusCode::OK);
        let changed = w
            .call(
                &session,
                "PATCH",
                &seen.uri,
                Some("\"1\""),
                Some(change.clone()),
            )
            .await?;
        assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
        let other = w.call(&session, "GET", &hidden.uri, None, None).await?;
        assert_eq!(other.status, StatusCode::NOT_FOUND);
        // What only an admin does.
        let delete = w
            .call(&session, "DELETE", &seen.uri, Some("\"2\""), None)
            .await?;
        assert_eq!(delete.status, StatusCode::FORBIDDEN);
        let transfer = w
            .call(
                &session,
                "POST",
                &format!("{}:transfer", seen.uri),
                None,
                Some(json!({"owner": person(principal)})),
            )
            .await?;
        assert_eq!(transfer.status, StatusCode::FORBIDDEN);
        let list = w.call(&session, "GET", BASE, None, None).await?;
        assert_eq!(names(&list).len(), 1, "{}", list.body);
        assert_eq!(list.body["items"][0]["id"], seen.wire.as_str());
    }
    let none = w.call(&stranger, "GET", BASE, None, None).await?;
    assert!(names(&none).is_empty());
    let all = w.call(&t, "GET", BASE, None, None).await?;
    assert_eq!(names(&all), ["Hers", "Teams"]);
    Ok(())
}

#[tokio::test]
async fn a_change_of_a_stale_version_is_refused_and_one_that_changes_nothing_writes_nothing()
-> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let agent = w.agent("Support", person(w.asha)).await?;
    let body = json!({"purpose": "Answers tickets.", "software": "Acme 2"});
    let stale = w
        .call(&t, "PATCH", &agent.uri, Some("\"7\""), Some(body.clone()))
        .await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let changed = w
        .call(&t, "PATCH", &agent.uri, Some("\"1\""), Some(body.clone()))
        .await?;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(changed.etag.as_deref(), Some("\"2\""));
    assert_eq!(changed.body["purpose"], "Answers tickets.");
    let same = w
        .call(&t, "PATCH", &agent.uri, Some("\"2\""), Some(body))
        .await?;
    assert_eq!(same.etag.as_deref(), Some("\"2\""));
    let cleared = w
        .call(
            &t,
            "PATCH",
            &agent.uri,
            // No version: the last write wins.
            None,
            Some(json!({"software": ""})),
        )
        .await?;
    assert_eq!(cleared.etag.as_deref(), Some("\"3\""));
    assert!(cleared.body.get("software").is_none(), "{}", cleared.body);
    assert_eq!(cleared.body["purpose"], "Answers tickets.");
    assert_eq!(w.records("agent.update").await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_transfer_gives_the_agent_another_owner() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let zoe = w.principal("person", "Zoe").await?;
    let data = w.principal("team", "Data").await?;
    let agent = w.agent("Support", person(zoe)).await?;
    let uri = format!("{}:transfer", agent.uri);
    let hers = w.session(zoe).await?;
    let credentials = format!("{}/credentials", agent.uri);
    let made = w
        .call(&hers, "POST", &credentials, None, Some(json!({})))
        .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let ws = w.workspace("sales").await?;
    w.admit(ws, &agent).await?;
    w.mcp_token(ws, agent.id).await?;
    let live = "SELECT count(*) FROM agent_credentials \
                WHERE org_id = $1 AND agent_id = $2 AND revoked_at IS NULL";
    // The owner it has already: nothing ends.
    let kept = w
        .call(&t, "POST", &uri, None, Some(json!({"owner": person(zoe)})))
        .await?;
    assert_eq!(kept.etag.as_deref(), Some("\"1\""));
    assert_eq!(w.count(None, live, agent.id).await?, 1);
    assert_eq!(w.count(Some(ws), TOKENS, agent.id).await?, 1);
    let moved = w
        .call(&t, "POST", &uri, None, Some(json!({"owner": team(data)})))
        .await?;
    assert_eq!(moved.status, StatusCode::OK, "{}", moved.body);
    assert_eq!(moved.body["owner"]["name"], "Data");
    assert_eq!(moved.etag.as_deref(), Some("\"2\""));
    let lost = w.call(&hers, "GET", &agent.uri, None, None).await?;
    assert_eq!(lost.status, StatusCode::NOT_FOUND);
    // The secret she knows signs nothing in, and the agent stays in its workspace.
    assert_eq!(w.count(None, live, agent.id).await?, 0);
    assert_eq!(w.count(Some(ws), TOKENS, agent.id).await?, 0);
    assert_eq!(w.count(Some(ws), ROLES, agent.id).await?, 1);
    let same = w
        .call(&t, "POST", &uri, None, Some(json!({"owner": team(data)})))
        .await?;
    assert_eq!(same.etag.as_deref(), Some("\"2\""));
    let refused = w
        .call(
            &t,
            "POST",
            &uri,
            None,
            Some(json!({"owner": person(Uuid::new_v4())})),
        )
        .await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    let details = w.details("agent.transfer").await?;
    assert_eq!(details.len(), 1);
    assert_eq!(details[0]["owner_kind"], "team");
    Ok(())
}

#[tokio::test]
async fn an_agent_has_two_live_credentials_at_most_and_shows_a_secret_once() -> TestResult {
    let w = World::new().await?;
    let zoe = w.principal("person", "Zoe").await?;
    let agent = w.agent("Support", person(zoe)).await?;
    let uri = format!("{}/credentials", agent.uri);
    let hers = w.session(zoe).await?;

    // A token cannot make a credential: what leaks with it would outlive it.
    let token = w
        .token_of(zoe, TokenKind::Personal, TokenScope::Write)
        .await?;
    let refused = w.call(&token, "POST", &uri, None, Some(json!({}))).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);

    for expires_at in [
        Timestamp::now() - jiff::SignedDuration::from_hours(1),
        Timestamp::now() + jiff::SignedDuration::from_hours(24 * 400),
    ] {
        let refused = w
            .call(
                &hers,
                "POST",
                &uri,
                None,
                Some(json!({"expires_at": expires_at.to_string()})),
            )
            .await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{expires_at}");
        assert_eq!(field(&refused), Some("expires_at"), "{}", refused.body);
    }

    let first = w.call(&hers, "POST", &uri, None, Some(json!({}))).await?;
    assert_eq!(first.status, StatusCode::CREATED, "{}", first.body);
    let secret = first.body["client_secret"].as_str().ok_or("a secret")?;
    assert!(secret.starts_with("kags"), "the secret's text form");
    let id = first.body["id"].as_str().ok_or("an id")?;
    assert_eq!(first.body["client_id"], id);
    let second = w.call(&hers, "POST", &uri, None, Some(json!({}))).await?;
    assert_eq!(second.status, StatusCode::CREATED);
    assert_ne!(second.body["client_secret"], first.body["client_secret"]);
    let third = w.call(&hers, "POST", &uri, None, Some(json!({}))).await?;
    assert_eq!(third.status, StatusCode::CONFLICT);
    assert_eq!(class(&third), Some(AGENT_CREDENTIAL_LIMIT));

    let list = w.call(&hers, "GET", &uri, None, None).await?;
    assert_eq!(list.body["items"].as_array().map(Vec::len), Some(2));
    assert_eq!(list.body["items"][0]["id"], id, "the oldest first");
    assert!(!list.body.to_string().contains("client_secret"));

    // One that expired holds no place; one that is deleted neither.
    w.exec(
        None,
        "UPDATE agent_credentials SET expires_at = now() - interval '1 minute' \
         WHERE org_id = $1 AND id = (SELECT id FROM agent_credentials WHERE agent_id = $2 \
                                     ORDER BY created_at LIMIT 1)",
        &[w.org, agent.id],
    )
    .await?;
    let expired = w.call(&hers, "GET", &uri, None, None).await?;
    assert_eq!(expired.body["items"].as_array().map(Vec::len), Some(1));
    let next = w.call(&hers, "POST", &uri, None, Some(json!({}))).await?;
    assert_eq!(next.status, StatusCode::CREATED, "{}", next.body);
    let second_uri = format!("{uri}/{}", second.body["id"].as_str().ok_or("an id")?);
    let gone = w.call(&hers, "DELETE", &second_uri, None, None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT);
    let twice = w.call(&hers, "DELETE", &second_uri, None, None).await?;
    assert_eq!(twice.status, StatusCode::NOT_FOUND);
    let next = w.call(&hers, "POST", &uri, None, Some(json!({}))).await?;
    assert_eq!(next.status, StatusCode::CREATED, "{}", next.body);

    assert_eq!(w.records("agent_credential.create").await?.len(), 4);
    let deleted = w.details("agent_credential.delete").await?;
    assert_eq!(deleted.len(), 1);
    assert_eq!(deleted[0]["agent"], agent.wire.as_str());
    Ok(())
}

#[tokio::test]
async fn a_credential_is_not_reached_through_another_agent() -> TestResult {
    let w = World::new().await?;
    let zoe = w.principal("person", "Zoe").await?;
    let hers = w.agent("Hers", person(zoe)).await?;
    let other = w.agent("Other", person(w.asha)).await?;
    let admin = w.session(w.asha).await?;
    let made = w
        .call(
            &admin,
            "POST",
            &format!("{}/credentials", other.uri),
            None,
            Some(json!({})),
        )
        .await?;
    let id = made.body["id"].as_str().ok_or("an id")?;
    let crossed = w
        .call(
            &w.session(zoe).await?,
            "DELETE",
            &format!("{}/credentials/{id}", hers.uri),
            None,
            None,
        )
        .await?;
    assert_eq!(crossed.status, StatusCode::NOT_FOUND);
    let live = w
        .count(
            None,
            "SELECT count(*) FROM agent_credentials WHERE org_id = $1 AND agent_id = $2 AND revoked_at IS NULL",
            other.id,
        )
        .await?;
    assert_eq!(live, 1);
    Ok(())
}

const ROLES: &str = "SELECT count(*) FROM role_bindings WHERE org_id = $1 AND principal_id = $2";
const TOKENS: &str = "SELECT count(*) FROM mcp_token_ids WHERE org_id = $1 AND principal_id = $2";
const LEAVING: &str = "SELECT count(*) FROM agent_workspace_limits \
                       WHERE org_id = $1 AND agent_id = $2 AND leaves_at IS NOT NULL";
const LIMITS: &str =
    "SELECT count(*) FROM agent_workspace_limits WHERE org_id = $1 AND agent_id = $2";

#[tokio::test]
async fn an_agent_is_admitted_as_a_viewer_and_leaves_with_its_tokens_and_grants() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let (ws, other) = (w.workspace("sales").await?, w.workspace("ops").await?);
    let agent = w.agent("Support", person(w.asha)).await?;
    let before = w.version(ws).await?;

    let admitted = w.admit(ws, &agent).await?;
    assert_eq!(admitted.status, StatusCode::CREATED, "{}", admitted.body);
    assert_eq!(admitted.body["id"], agent.wire.as_str());
    assert_eq!(w.version(ws).await?, before + 1);
    let viewer = "SELECT count(*) FROM role_bindings \
                  WHERE org_id = $1 AND principal_id = $2 AND role = 'viewer'";
    assert_eq!(w.count(Some(ws), viewer, agent.id).await?, 1);
    let again = w.admit(ws, &agent).await?;
    assert_eq!(again.status, StatusCode::CREATED);
    assert_eq!(w.version(ws).await?, before + 1, "admitted already");
    let list = w.call(&t, "GET", &in_ws(ws), None, None).await?;
    assert_eq!(names(&list), ["Support"]);
    let elsewhere = w.call(&t, "GET", &in_ws(other), None, None).await?;
    assert!(names(&elsewhere).is_empty());

    w.admit(other, &agent).await?;
    for ws in [ws, other] {
        w.mcp_token(ws, agent.id).await?;
    }
    let one = format!("{}/{}", in_ws(ws), agent.wire);
    let removed = w.call(&t, "DELETE", &one, None, None).await?;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    for (sql, here, there) in [(ROLES, 0, 1), (TOKENS, 0, 1), (LEAVING, 1, 0)] {
        assert_eq!(w.count(Some(ws), sql, agent.id).await?, here, "{sql}");
        assert_eq!(w.count(Some(other), sql, agent.id).await?, there, "{sql}");
    }
    assert_eq!(w.version(ws).await?, before + 2);
    let twice = w.call(&t, "DELETE", &one, None, None).await?;
    assert_eq!(twice.status, StatusCode::NOT_FOUND);
    assert_eq!(w.version(ws).await?, before + 2);

    // It comes back with no limits of its own, but a compute may still hold its token from before, for an hour.
    w.admit(ws, &agent).await?;
    let held = "SELECT count(*) FROM agent_workspace_limits \
                WHERE org_id = $1 AND agent_id = $2 AND leaves_at > now() + interval '50 minutes' \
                  AND max_concurrent IS NULL AND version = 1";
    assert_eq!(w.count(Some(ws), held, agent.id).await?, 1);
    assert_eq!(w.count(Some(ws), LIMITS, agent.id).await?, 1);
    // With no token left it comes back to nothing.
    let home = format!("{}/{}", in_ws(other), agent.wire);
    w.exec(
        Some(other),
        "DELETE FROM mcp_token_ids WHERE org_id = $1 AND principal_id = $2",
        &[w.org, agent.id],
    )
    .await?;
    assert_eq!(w.count(Some(other), TOKENS, agent.id).await?, 0);
    w.call(&t, "DELETE", &home, None, None).await?;
    assert_eq!(w.count(Some(other), LEAVING, agent.id).await?, 1);
    w.admit(other, &agent).await?;
    assert_eq!(w.count(Some(other), LIMITS, agent.id).await?, 0);

    let actions: Vec<String> = w
        .workspace_records(ws)
        .await?
        .into_iter()
        .map(|(action, _)| action)
        .collect();
    assert_eq!(
        actions,
        [
            "agent_membership.create",
            "agent_membership.delete",
            "agent_membership.create"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn only_an_agent_is_admitted_and_only_by_the_workspace_admin() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let ws = w.workspace("sales").await?;
    let zoe = w.principal("person", "Zoe").await?;
    let bot = w.principal("service", "bot").await?;
    let agent = w.agent("Hers", person(zoe)).await?;
    for id in [bot, zoe, Uuid::new_v4()] {
        let body = json!({"agent": ServicePrincipalId::from_uuid(id).to_string()});
        let refused = w.call(&t, "POST", &in_ws(ws), None, Some(body)).await?;
        assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);
        assert_eq!(w.count(Some(ws), ROLES, id).await?, 0);
    }
    let hers = w.session(zoe).await?;
    let body = json!({"agent": agent.wire});
    let refused = w.call(&hers, "POST", &in_ws(ws), None, Some(body)).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn a_delete_ends_the_agents_tokens_and_credentials_and_takes_it_out_of_every_workspace()
-> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let admin = w.session(w.asha).await?;
    let (sales, ops) = (w.workspace("sales").await?, w.workspace("ops").await?);
    let agent = w.agent("Support", person(w.asha)).await?;
    let credentials = format!("{}/credentials", agent.uri);
    w.call(&admin, "POST", &credentials, None, Some(json!({})))
        .await?;
    for ws in [sales, ops] {
        w.admit(ws, &agent).await?;
        w.mcp_token(ws, agent.id).await?;
    }
    let (v_sales, v_ops) = (w.version(sales).await?, w.version(ops).await?);

    let stale = w
        .call(&t, "DELETE", &agent.uri, Some("\"9\""), None)
        .await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let gone = w
        .call(&t, "DELETE", &agent.uri, Some("\"1\""), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);

    for (ws, version) in [(sales, v_sales), (ops, v_ops)] {
        for (sql, left) in [(ROLES, 0), (TOKENS, 0), (LEAVING, 1)] {
            assert_eq!(w.count(Some(ws), sql, agent.id).await?, left, "{sql}");
        }
        assert!(w.version(ws).await? > version, "the permissions changed");
        let list = w.call(&t, "GET", &in_ws(ws), None, None).await?;
        assert!(names(&list).is_empty());
    }
    let live = "SELECT count(*) FROM agent_credentials \
                WHERE org_id = $1 AND agent_id = $2 AND revoked_at IS NULL";
    assert_eq!(w.count(None, live, agent.id).await?, 0);
    // Suspended as by an admin until the last token a compute holds (an hour, above) has expired.
    let held = "SELECT count(*) FROM agent_suspensions \
                WHERE org_id = $1 AND agent_id = $2 AND suspended_as = 'org_admin' AND resumed_at IS NULL \
                  AND tokens_end_at > now() + interval '50 minutes'";
    assert_eq!(w.count(None, held, agent.id).await?, 1);

    for (method, uri) in [
        ("GET", agent.uri.clone()),
        ("DELETE", agent.uri.clone()),
        ("GET", credentials),
    ] {
        let hidden = w.call(&t, method, &uri, Some("\"2\""), None).await?;
        assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{method} {uri}");
    }
    let back = w.admit(sales, &agent).await?;
    assert_eq!(back.status, StatusCode::NOT_FOUND);
    let all = w.call(&t, "GET", BASE, None, None).await?;
    assert!(names(&all).is_empty());
    assert_eq!(
        w.records("agent.delete").await?,
        [(Some(agent.wire), Some("Support".to_owned()))]
    );
    Ok(())
}

#[tokio::test]
async fn a_team_that_owns_an_agent_is_not_deleted() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let data = w.principal("team", "Data").await?;
    let agent = w.agent("Reports", team(data)).await?;
    let uri = format!("/api/v1/org/teams/{}", TeamId::from_uuid(data));
    let read = w.call(&t, "GET", &uri, None, None).await?;
    let held = w
        .call(&t, "DELETE", &uri, read.etag.as_deref(), None)
        .await?;
    assert_eq!(held.status, StatusCode::CONFLICT, "{}", held.body);
    assert_eq!(
        held.body["error"]["details"]["holdings"],
        json!(["agents"]),
        "{}",
        held.body
    );
    w.call(
        &t,
        "POST",
        &format!("{}:transfer", agent.uri),
        None,
        Some(json!({"owner": person(w.asha)})),
    )
    .await?;
    let gone = w
        .call(&t, "DELETE", &uri, read.etag.as_deref(), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    Ok(())
}

#[tokio::test]
async fn a_team_whose_agent_was_deleted_stays_with_its_record() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let data = w.principal("team", "Data").await?;
    let agent = w.agent("Reports", team(data)).await?;
    let gone = w
        .call(&t, "DELETE", &agent.uri, Some("\"1\""), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    let uri = format!("/api/v1/org/teams/{}", TeamId::from_uuid(data));
    let read = w.call(&t, "GET", &uri, None, None).await?;
    let held = w
        .call(&t, "DELETE", &uri, read.etag.as_deref(), None)
        .await?;
    assert_eq!(held.status, StatusCode::CONFLICT, "{}", held.body);
    let hint = held.body["error"]["hint"].as_str().unwrap_or_default();
    assert!(
        hint.contains("was deleted while the team owned it"),
        "{}",
        held.body
    );
    Ok(())
}

#[tokio::test]
async fn the_service_principal_routes_do_not_answer_for_an_agent() -> TestResult {
    let w = World::new().await?;
    let t = w.session(w.asha).await?;
    let agent = w.agent("Support", person(w.asha)).await?;
    let base = "/api/v1/org/service-principals";
    let one = format!("{base}/{}", agent.wire);
    for (method, uri, body) in [
        ("GET", one.clone(), None),
        ("PATCH", one.clone(), Some(json!({"name": "Mine"}))),
        ("DELETE", one.clone(), None),
        ("POST", format!("{one}:deactivate"), None),
        ("POST", format!("{one}:reactivate"), None),
        ("GET", format!("{one}/tokens"), None),
    ] {
        let hidden = w.call(&t, method, &uri, Some("\"1\""), body).await?;
        assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{method} {uri}");
    }
    let list = w.call(&t, "GET", base, None, None).await?;
    assert!(names(&list).is_empty(), "{}", list.body);
    let read = w.call(&t, "GET", &agent.uri, None, None).await?;
    assert_eq!(read.body["state"], "active");
    Ok(())
}

#[tokio::test]
async fn agents_are_listed_by_name_in_pages() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Read).await?;
    let ws = w.workspace("sales").await?;
    for name in ["cedar", "Ash", "birch"] {
        let agent = w.agent(name, person(w.asha)).await?;
        w.admit(ws, &agent).await?;
    }
    for base in [BASE.to_owned(), in_ws(ws)] {
        let first = w
            .call(&t, "GET", &format!("{base}?page_size=2"), None, None)
            .await?;
        assert_eq!(names(&first), ["Ash", "birch"], "{base}");
        let next = first.body["next_page_token"].as_str().ok_or("a token")?;
        let last = w
            .call(
                &t,
                "GET",
                &format!("{base}?page_size=2&page_token={next}"),
                None,
                None,
            )
            .await?;
        assert_eq!(names(&last), ["cedar"], "{base}");
        assert!(last.body.get("next_page_token").is_none_or(Value::is_null));
    }
    Ok(())
}
