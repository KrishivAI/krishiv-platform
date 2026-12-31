// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's teams over HTTP (`/org/teams`; ID1-5): the answers' statuses and `ETag`s, `If-Match`, the name rule (unique by fold among teams), the
//! audit records (none for a no-op), member adds and removals with their `team.member_removed` event and the
//! permission version raises, a team's direct workspaces with the strongest role, a delete that takes the team's
//! memberships, grants and bindings with it and is refused while the team is bound to the organization admin
//! role, replays under one `Idempotency-Key`, and a `read` token's refusal; through the frame against a migrated
//! database. The access decision is the access crate's (here a check that lets the organization's first person
//! through and refuses anyone else). Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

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
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::directory::MANAGED_BY_DIRECTORY;
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::service_principal_routes::PRINCIPAL_IN_USE;
use krishiv_platform_identity::session;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::team_routes::{self, TEAM_MEMBER_EXISTS, TEAM_NAME_TAKEN};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{
    ApiError, ErrorCode, PersonId, PlatformId as _, ServicePrincipalId, TeamId,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const BASE: &str = "/api/v1/org/teams";

const CONSOLE: &str = "https://krishiv.example.com";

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

struct Answer {
    status: StatusCode,
    etag: Option<String>,
    location: Option<String>,
    replayed: bool,
    body: Value,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        Self::built(&[]).await
    }

    /// [`Self::new`] for a program with the plug-ins `sources`.
    async fn built(sources: &[&str]) -> Result<Self, Box<dyn Error>> {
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

        let store = db.store.clone().with_directory_sources(sources)?;
        let api = AuthApi::new(store, "krishiv.example.com", "0.1.0");
        let table = RouteTable::new(team_routes::entries())
            .map_err(|p| format!("the table is valid: {p:?}"))?;
        let clock = Arc::new(ManualClock::at(Timestamp::now()));
        let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
            .idempotency(Idempotency::new(db.store.clone(), clock))
            .access(Arc::new(AdminOnly(asha)))
            .authenticate(axum::middleware::from_fn_with_state(
                api.clone(),
                authenticate,
            ));
        let app = team_routes::mount(router)?.finish(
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

    /// A grant on the workspace `ws` that `principal` held until an hour ago, not swept yet.
    async fn lapsed_grant(&self, ws: Uuid, principal: Uuid) -> TestResult {
        self.exec(
            Some(ws),
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
                                 granted_by, granted_at, expires_at) \
             VALUES ($1, $2, gen_random_uuid(), 'workspace', $2::text, 'USE', '', $3, $4, \
                     now() - interval '2 hours', now() - interval '1 hour')",
            &[self.org, ws, principal, self.asha],
        )
        .await?;
        assert_eq!(self.grants_kept(principal).await?, 1);
        Ok(())
    }

    /// The rows of `grants` that name `principal`, the lapsed ones too, which only a superuser sees.
    async fn grants_kept(&self, principal: Uuid) -> Result<i64, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(
            sqlx::query_scalar("SELECT count(*) FROM grants WHERE grantee_id = $1")
                .bind(principal)
                .fetch_one(&mut admin)
                .await?,
        )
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

    /// `(object_id, object_name)` of the organization's audit records of changes made with `action`,
    /// oldest first.
    async fn records(
        &self,
        action: &str,
    ) -> Result<Vec<(Option<String>, Option<String>)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows = sqlx::query_as(
            "SELECT object_id, object_name FROM org_audit_records \
             WHERE action = $1 AND outcome = 'allowed' ORDER BY at, id",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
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
}

fn class(body: &Value) -> Option<&str> {
    body.pointer("/error/class").and_then(Value::as_str)
}

impl World {
    /// A person of the organization, active; its id.
    async fn person(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        self.principal("person", name).await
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

    /// `(type, seq, data)` of the organization's outbox events whose subject is `principal`, in order.
    async fn events(&self, principal: Uuid) -> Result<Vec<(String, i64, Value)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows: Vec<(String, i64, Option<Uuid>, String)> = sqlx::query_as(
            "SELECT type, seq, workspace_id, data::text FROM outbox \
             WHERE subject_type = 'principal' AND subject_id = $1 ORDER BY seq",
        )
        .bind(principal)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.into_iter()
            .map(|(kind, seq, ws, data)| {
                assert_eq!(ws, None, "an organization event");
                Ok((kind, seq, serde_json::from_str(&data)?))
            })
            .collect()
    }

    /// The details of the organization's audit records with `action`, oldest first.
    async fn details(&self, action: &str) -> Result<Vec<Value>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows: Vec<(Option<String>,)> = sqlx::query_as(
            "SELECT details::text FROM org_audit_records \
             WHERE action = $1 AND outcome = 'allowed' ORDER BY at, id",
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

    /// Makes a team named `name` over HTTP; its wire id and principal id.
    async fn team(&self, token: &str, name: &str) -> Result<(String, Uuid), Box<dyn Error>> {
        let made = self
            .call(token, "POST", BASE, None, Some(json!({ "name": name })))
            .await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        let wire = made.body["id"].as_str().ok_or("an id")?.to_owned();
        let id = wire.parse::<TeamId>()?.as_uuid();
        Ok((wire, id))
    }
}

fn person_wire(id: Uuid) -> String {
    PersonId::from_uuid(id).to_string()
}

fn sp_wire(id: Uuid) -> String {
    ServicePrincipalId::from_uuid(id).to_string()
}

fn names(body: &Value) -> Vec<&str> {
    body["items"]
        .as_array()
        .map(|items| items.iter().filter_map(|i| i["name"].as_str()).collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn a_team_keeps_a_name_older_than_the_rules() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let made = w
        .call(&t, "POST", BASE, None, Some(json!({"name": "loader"})))
        .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let id = made.body["id"].as_str().ok_or("an id")?.to_owned();
    w.exec(
        None,
        "UPDATE principals SET name = 'Nightly loader', name_key = 'nightly loader' \
         WHERE org_id = $1 AND name_key = 'loader' AND id <> $2",
        &[w.org, Uuid::nil()],
    )
    .await?;

    // The same legacy name again writes nothing; another one of that form is refused.
    let url = format!("{BASE}/{id}");
    let legacy = json!({"name": "Nightly loader"});
    let same = w
        .call(&t, "PATCH", &url, Some("\"1\""), Some(legacy))
        .await?;
    assert_eq!(same.status, StatusCode::OK, "{}", same.body);
    assert_eq!(same.etag.as_deref(), Some("\"1\""));
    let bad = json!({"name": "two words"});
    let refused = w.call(&t, "PATCH", &url, Some("\"1\""), Some(bad)).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    assert!(w.records("team.update").await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_admin_makes_reads_pages_renames_and_deletes_teams() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;

    let made = w
        .call(&t, "POST", BASE, None, Some(json!({"name": "Data"})))
        .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let id = made.body["id"].as_str().ok_or("an id")?.to_owned();
    assert!(id.starts_with("team_"), "{id}");
    assert_eq!(made.location.as_deref(), Some(&*format!("{BASE}/{id}")));
    assert_eq!(made.etag.as_deref(), Some("\"1\""));
    assert_eq!(made.body["member_count"], json!(0));
    assert_eq!(made.body["workspaces"], json!([]));
    assert_eq!(
        w.records("team.create").await?,
        [(Some(id.clone()), Some("Data".to_owned()))]
    );
    w.team(&t, "alpha").await?;

    // A name another team has, by its fold, is 409; a blank one 400.
    let taken = w
        .call(&t, "POST", BASE, None, Some(json!({"name": "DATA"})))
        .await?;
    assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);
    assert_eq!(class(&taken.body), Some(TEAM_NAME_TAKEN));
    let blank = w
        .call(&t, "POST", BASE, None, Some(json!({"name": " "})))
        .await?;
    assert_eq!(blank.status, StatusCode::BAD_REQUEST, "{}", blank.body);
    // A person may share a team's name.
    w.person("Data").await?;

    // Pages of one by name fold: "alpha" before "Data".
    let page = w
        .call(&t, "GET", &format!("{BASE}?page_size=1"), None, None)
        .await?;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert_eq!(names(&page.body), ["alpha"]);
    let next = page.body["next_page_token"].as_str().ok_or("a next page")?;
    let rest = w
        .call(
            &t,
            "GET",
            &format!("{BASE}?page_size=1&page_token={next}"),
            None,
            None,
        )
        .await?;
    assert_eq!(names(&rest.body), ["Data"]);
    assert!(
        rest.body.get("next_page_token").is_none_or(Value::is_null),
        "{}",
        rest.body
    );

    let one = w
        .call(&t, "GET", &format!("{BASE}/{id}"), None, None)
        .await?;
    assert_eq!(one.status, StatusCode::OK);
    assert_eq!(one.etag.as_deref(), Some("\"1\""));
    for missing in ["team_nope", "sp_nope", &format!("{BASE}x")] {
        let gone = w
            .call(&t, "GET", &format!("{BASE}/{missing}"), None, None)
            .await?;
        assert_eq!(gone.status, StatusCode::NOT_FOUND, "{missing}");
    }

    // Rename: a stale If-Match is 412, the same name writes nothing, a taken name 409.
    let stale = w
        .call(
            &t,
            "PATCH",
            &format!("{BASE}/{id}"),
            Some("\"9\""),
            Some(json!({"name": "x"})),
        )
        .await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let same = w
        .call(
            &t,
            "PATCH",
            &format!("{BASE}/{id}"),
            Some("\"1\""),
            Some(json!({"name": "Data"})),
        )
        .await?;
    assert_eq!(
        (same.status, same.etag.as_deref()),
        (StatusCode::OK, Some("\"1\""))
    );
    let clash = w
        .call(
            &t,
            "PATCH",
            &format!("{BASE}/{id}"),
            Some("\"1\""),
            Some(json!({"name": "ALPHA"})),
        )
        .await?;
    assert_eq!(class(&clash.body), Some(TEAM_NAME_TAKEN), "{}", clash.body);
    let renamed = w
        .call(
            &t,
            "PATCH",
            &format!("{BASE}/{id}"),
            Some("\"1\""),
            Some(json!({"name": "Data-eng"})),
        )
        .await?;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(renamed.etag.as_deref(), Some("\"2\""));
    assert_eq!(renamed.body["name"], json!("Data-eng"));
    assert_eq!(w.records("team.update").await?.len(), 1);
    assert_eq!(w.failed("team.update").await?, 2);

    let gone = w
        .call(&t, "DELETE", &format!("{BASE}/{id}"), Some("\"2\""), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    assert_eq!(
        w.records("team.delete").await?,
        [(Some(id.clone()), Some("Data-eng".to_owned()))]
    );
    let after = w
        .call(&t, "GET", &format!("{BASE}/{id}"), None, None)
        .await?;
    assert_eq!(after.status, StatusCode::NOT_FOUND);
    // Its name is free again.
    w.team(&t, "data-eng").await?;
    Ok(())
}

#[tokio::test]
async fn members_are_added_listed_and_removed_with_events_and_version_raises() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let (ws_a, ws_b) = (w.workspace("a").await?, w.workspace("b").await?);
    let (team, team_id) = w.team(&t, "Data").await?;
    let members = format!("{BASE}/{team}/members");
    let zoe = w.person("Zoe").await?;
    let bot = w.principal("service", "bot").await?;
    let other_team = w.principal("team", "Other").await?;
    let agent = w.principal("agent", "helper").await?;

    let added = w
        .call(
            &t,
            "POST",
            &members,
            None,
            Some(json!({"principal": person_wire(zoe)})),
        )
        .await?;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    assert_eq!(added.body["id"], json!(person_wire(zoe)));
    assert_eq!(
        added.body["principal"],
        json!({"kind": "person", "id": person_wire(zoe)})
    );
    assert_eq!(added.body["email"], json!("zoe@example.com"));
    assert_eq!(
        added.location.as_deref(),
        Some(&*format!("{members}/{}", person_wire(zoe)))
    );
    assert_eq!((w.version(ws_a).await?, w.version(ws_b).await?), (1, 1));
    let sp = w
        .call(
            &t,
            "POST",
            &members,
            None,
            Some(json!({"principal": sp_wire(bot)})),
        )
        .await?;
    assert_eq!(sp.status, StatusCode::CREATED, "{}", sp.body);
    assert_eq!(sp.body["principal"]["kind"], json!("service_principal"));
    assert_eq!(sp.body.get("email"), None);

    // Twice is 409; a team, an agent, an unknown id and a malformed one are 400 on `principal`.
    let twice = w
        .call(
            &t,
            "POST",
            &members,
            None,
            Some(json!({"principal": person_wire(zoe)})),
        )
        .await?;
    assert_eq!(twice.status, StatusCode::CONFLICT, "{}", twice.body);
    assert_eq!(class(&twice.body), Some(TEAM_MEMBER_EXISTS));
    for bad in [
        TeamId::from_uuid(other_team).to_string(),
        sp_wire(agent),
        person_wire(Uuid::new_v4()),
        "nobody".to_owned(),
    ] {
        let refused = w
            .call(&t, "POST", &members, None, Some(json!({"principal": bad})))
            .await?;
        assert_eq!(
            refused.status,
            StatusCode::BAD_REQUEST,
            "{bad}: {}",
            refused.body
        );
        assert_eq!(
            refused.body.pointer("/error/details/0/field"),
            Some(&json!("principal")),
            "{}",
            refused.body
        );
    }
    assert_eq!(w.records("team.member_add").await?.len(), 2);
    assert_eq!(w.failed("team.member_add").await?, 5);
    assert_eq!(
        w.details("team.member_add").await?,
        [
            json!({"principal": person_wire(zoe)}),
            json!({"principal": sp_wire(bot)})
        ]
    );

    // The team counts both; its version rose by one per add.
    let one = w
        .call(&t, "GET", &format!("{BASE}/{team}"), None, None)
        .await?;
    assert_eq!(one.body["member_count"], json!(2));
    assert_eq!(one.etag.as_deref(), Some("\"3\""));

    // Listed by name fold, a page of one at a time.
    let page = w
        .call(&t, "GET", &format!("{members}?page_size=1"), None, None)
        .await?;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert_eq!(names(&page.body), ["bot"]);
    let next = page.body["next_page_token"].as_str().ok_or("a next page")?;
    let rest = w
        .call(
            &t,
            "GET",
            &format!("{members}?page_size=1&page_token={next}"),
            None,
            None,
        )
        .await?;
    assert_eq!(names(&rest.body), ["Zoe"]);
    let none = w
        .call(&t, "GET", &format!("{BASE}/team_nope/members"), None, None)
        .await?;
    assert_eq!(none.status, StatusCode::NOT_FOUND);

    // Remove: 204, an event, the versions raised; again (or a non-member) is 404 and writes nothing.
    let removed = w
        .call(
            &t,
            "DELETE",
            &format!("{members}/{}", person_wire(zoe)),
            None,
            None,
        )
        .await?;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    assert_eq!((w.version(ws_a).await?, w.version(ws_b).await?), (3, 3));
    assert_eq!(
        w.events(team_id).await?,
        [(
            "team.member_removed".to_owned(),
            1,
            json!({"team_id": team_id.to_string(), "principal_id": zoe.to_string()})
        )]
    );
    for again in [
        person_wire(zoe),
        // A member's id with the other kind's prefix names no member.
        person_wire(bot),
        person_wire(Uuid::new_v4()),
        "x".to_owned(),
    ] {
        let gone = w
            .call(&t, "DELETE", &format!("{members}/{again}"), None, None)
            .await?;
        assert_eq!(gone.status, StatusCode::NOT_FOUND, "{again}");
    }
    assert_eq!(w.events(team_id).await?.len(), 1);
    assert_eq!((w.version(ws_a).await?, w.version(ws_b).await?), (3, 3));
    assert_eq!(
        w.details("team.member_remove").await?,
        [json!({"principal": person_wire(zoe)})]
    );
    Ok(())
}

#[tokio::test]
async fn a_team_shows_its_direct_workspaces_with_the_strongest_role() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let (ws_a, ws_b) = (w.workspace("alpha").await?, w.workspace("beta").await?);
    w.workspace("gamma").await?;
    let (team, team_id) = w.team(&t, "Data").await?;
    for ws in [ws_a, ws_b] {
        w.exec(
            Some(ws),
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
            &[w.org, ws, team_id, w.asha],
        )
        .await?;
    }
    for role in [
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
                  VALUES ($1, $2, $3, 'viewer', $4)",
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
                  VALUES ($1, $2, $3, 'admin', $4)",
    ] {
        w.exec(Some(ws_a), role, &[w.org, ws_a, team_id, w.asha])
            .await?;
    }
    let one = w
        .call(&t, "GET", &format!("{BASE}/{team}"), None, None)
        .await?;
    assert_eq!(
        one.body["workspaces"],
        json!([
            {"id": krishiv_platform_types::WorkspaceId::from_uuid(ws_a).to_string(), "name": "alpha", "role": "admin"},
            {"id": krishiv_platform_types::WorkspaceId::from_uuid(ws_b).to_string(), "name": "beta", "role": "member"},
        ])
    );
    let listed = w.call(&t, "GET", BASE, None, None).await?;
    assert_eq!(
        listed.body["items"][0]["workspaces"],
        one.body["workspaces"]
    );
    Ok(())
}

#[tokio::test]
async fn a_delete_takes_the_teams_memberships_grants_and_bindings_with_it() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let ws = w.workspace("a").await?;
    let (team, team_id) = w.team(&t, "Data").await?;
    let (zoe, yan) = (w.person("Zoe").await?, w.person("Yan").await?);
    for p in [zoe, yan] {
        let added = w
            .call(
                &t,
                "POST",
                &format!("{BASE}/{team}/members"),
                None,
                Some(json!({"principal": person_wire(p)})),
            )
            .await?;
        assert_eq!(added.status, StatusCode::CREATED);
    }
    w.exec(
        Some(ws),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
        &[w.org, ws, team_id, w.asha],
    )
    .await?;
    w.exec(
        Some(ws),
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) VALUES ($1, $2, $3, 'operator', $4)",
        &[w.org, ws, team_id, w.asha],
    )
    .await?;
    w.exec(
        Some(ws),
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         VALUES ($1, $2, gen_random_uuid(), 'workspace', $2::text, 'USE', '', $3, $4)",
        &[w.org, ws, team_id, w.asha],
    )
    .await?;
    w.exec(
        Some(ws),
        "INSERT INTO grant_versions (org_id, workspace_id, object_type, object_id, version) \
         VALUES ($1, $2, 'workspace', $2::text, 4)",
        &[w.org, ws],
    )
    .await?;
    // MANAGE on the team (held by Zoe) and a grant the team holds on a service principal.
    let bot = w.principal("service", "bot").await?;
    w.exec(
        None,
        "INSERT INTO org_grants (org_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         VALUES ($1, gen_random_uuid(), 'team', $2::text, 'MANAGE', '', $3, $4), \
                ($1, gen_random_uuid(), 'service_principal', $5::text, 'MANAGE', '', $2, $4)",
        &[w.org, team_id, zoe, w.asha, bot],
    )
    .await?;
    let before = w.version(ws).await?;

    let gone = w
        .call(&t, "DELETE", &format!("{BASE}/{team}"), Some("\"3\""), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    for (ws, sql) in [
        (
            None,
            "SELECT count(*) FROM team_members WHERE org_id = $1 AND team_id = $2",
        ),
        (
            None,
            "SELECT count(*) FROM org_grants WHERE org_id = $1 AND (grantee_id = $2 OR object_id = $2::text)",
        ),
        (
            Some(ws),
            "SELECT count(*) FROM workspace_members WHERE org_id = $1 AND principal_id = $2",
        ),
        (
            Some(ws),
            "SELECT count(*) FROM role_bindings WHERE org_id = $1 AND principal_id = $2",
        ),
        (
            Some(ws),
            "SELECT count(*) FROM grants WHERE org_id = $1 AND grantee_id = $2",
        ),
        (
            None,
            "SELECT count(*) FROM principals WHERE org_id = $1 AND id = $2",
        ),
    ] {
        assert_eq!(w.count(ws, sql, team_id).await?, 0, "{sql}");
    }
    assert!(w.version(ws).await? > before);
    // The workspace's grant went: its object's grant version is raised, and the record counts what went.
    assert_eq!(
        w.count(
            Some(ws),
            "SELECT version FROM grant_versions WHERE org_id = $1 AND object_id = $2::text",
            ws,
        )
        .await?,
        5
    );
    assert_eq!(
        w.details("team.delete").await?,
        [json!({
            "members": "2",
            "org_grants": "2",
            "grants": "1",
            "role_bindings": "1",
            "workspace_memberships": "1",
            "workspace_defaults": "0",
            "workspace_jobs": "0"
        })]
    );
    // The events went out before the row: one per member (by id), then the state change.
    let mut removed = [zoe, yan];
    removed.sort_unstable();
    let mut outbox = Vec::new();
    let mut tx = w.db.store.organization(w.org).await?;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT type, data::text FROM outbox WHERE subject_type = 'principal' AND subject_id = $1 ORDER BY seq",
    )
    .bind(team_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    for (kind, data) in rows {
        outbox.push((kind, serde_json::from_str::<Value>(&data)?));
    }
    assert_eq!(
        outbox,
        [
            (
                "team.member_removed".to_owned(),
                json!({"team_id": team_id.to_string(), "principal_id": removed[0].to_string()})
            ),
            (
                "team.member_removed".to_owned(),
                json!({"team_id": team_id.to_string(), "principal_id": removed[1].to_string()})
            ),
            (
                "principal.state_changed".to_owned(),
                json!({"principal_id": team_id.to_string(), "state": "removed"})
            ),
        ]
    );
    Ok(())
}

/// The foreign key still sees a lapsed grant that the server's role does not: the row must not hold up the delete.
#[tokio::test]
async fn a_lapsed_grant_does_not_hold_up_a_teams_delete() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let ws = w.workspace("a").await?;
    let (team, team_id) = w.team(&t, "Data").await?;
    w.lapsed_grant(ws, team_id).await?;

    let gone = w
        .call(&t, "DELETE", &format!("{BASE}/{team}"), Some("\"1\""), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    assert_eq!(w.grants_kept(team_id).await?, 0);
    // It was a grant no longer, so the record does not count it.
    let details = w.details("team.delete").await?;
    assert_eq!(
        details.first().and_then(|d| d.get("grants")),
        Some(&json!("0"))
    );
    Ok(())
}

#[tokio::test]
async fn a_team_bound_to_the_organization_admin_role_is_not_deleted() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let (team, team_id) = w.team(&t, "Admins").await?;
    w.exec(
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $3)",
        &[w.org, team_id, w.asha],
    )
    .await?;
    let refused = w
        .call(&t, "DELETE", &format!("{BASE}/{team}"), Some("\"1\""), None)
        .await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(class(&refused.body), Some(PRINCIPAL_IN_USE));
    assert_eq!(
        refused.body.pointer("/error/details/holdings"),
        Some(&json!(["org_role_bindings"]))
    );
    // The sentence names the access in plain words; the table names stay in `details.holdings` (ux A20).
    assert_eq!(
        refused.body.pointer("/error/message"),
        Some(&json!(
            "This team still has access that must be removed first: organization roles."
        ))
    );
    assert!(w.events(team_id).await?.is_empty());
    assert!(w.records("team.delete").await?.is_empty());
    assert_eq!(w.failed("team.delete").await?, 1);
    let still = w
        .call(&t, "GET", &format!("{BASE}/{team}"), None, None)
        .await?;
    assert_eq!(still.status, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn a_team_that_costs_are_charged_to_is_not_deleted() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let (team, team_id) = w.team(&t, "Data").await?;
    let uri = format!("{BASE}/{team}");
    let (sales, gone) = (w.workspace("sales").await?, w.workspace("gone").await?);
    for ws in [sales, gone] {
        w.exec(
            Some(ws),
            "INSERT INTO jobs (org_id, workspace_id, id, name, name_key, owner_principal, run_as_principal, \
                               created_by, owner_team_id) \
             VALUES ($1, $2, gen_random_uuid(), 'secret', 'secret', $3, $3, $3, $4)",
            &[w.org, ws, w.asha, team_id],
        )
        .await?;
    }
    let mut tx = w.db.store.workspace(w.org, sales).await?;
    sqlx::query(
        "INSERT INTO workspace_settings (org_id, workspace_id, key, value) \
         VALUES ($1, $2, 'owner_team.default', $3)",
    )
    .bind(w.org)
    .bind(sales)
    .bind(json!(team).to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let delete_workspace = "UPDATE workspaces SET state = 'deleting', deleted_at = now() WHERE org_id = $1 AND id = $2";
    w.exec(None, delete_workspace, &[w.org, gone]).await?;

    // The job of the deleted workspace does not count.
    let refused = w.call(&t, "DELETE", &uri, Some("\"1\""), None).await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(class(&refused.body), Some(PRINCIPAL_IN_USE));
    assert_eq!(
        refused.body.pointer("/error/message"),
        Some(&json!(
            "Costs are charged to this team: 1 job and 1 workspace default."
        ))
    );
    // Counts only: whoever deletes a team may not see the workspaces.
    let text = refused.body.to_string();
    assert!(
        !text.contains("secret") && !text.contains("sales"),
        "{text}"
    );
    assert_eq!(w.failed("team.delete").await?, 1);

    // The default alone holds the team, until its workspace is deleted.
    w.exec(
        Some(sales),
        "DELETE FROM jobs WHERE org_id = $1 AND workspace_id = $2",
        &[w.org, sales],
    )
    .await?;
    let refused = w.call(&t, "DELETE", &uri, Some("\"1\""), None).await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    w.exec(None, delete_workspace, &[w.org, sales]).await?;
    let deleted = w.call(&t, "DELETE", &uri, Some("\"1\""), None).await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);

    // The default went with the team, so the workspace names no team that is gone when it is restored.
    let mut tx = w.db.store.workspace(w.org, sales).await?;
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM workspace_settings WHERE key = 'owner_team.default'",
    )
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(left, 0);
    drop(tx);

    // So did the owner team of the deleted workspace's job. The job is there after a restore, at a new version.
    w.exec(
        None,
        "UPDATE workspaces SET state = 'active', deleted_at = NULL WHERE org_id = $1 AND id = $2",
        &[w.org, gone],
    )
    .await?;
    let mut tx = w.db.store.workspace(w.org, gone).await?;
    let jobs: Vec<(Option<Uuid>, i64)> = sqlx::query_as("SELECT owner_team_id, version FROM jobs")
        .fetch_all(&mut *tx)
        .await?;
    assert_eq!(jobs, [(None, 2)]);
    let details = w.details("team.delete").await?;
    let [details] = details.as_slice() else {
        return Err(format!("one team.delete record, not {details:?}").into());
    };
    assert_eq!(details.get("workspace_jobs"), Some(&json!("1")));
    assert_eq!(details.get("workspace_defaults"), Some(&json!("1")));
    Ok(())
}

#[tokio::test]
async fn a_read_token_reads_and_changes_nothing() -> TestResult {
    let w = World::new().await?;
    let write = w.token(TokenScope::Write).await?;
    let read = w.token(TokenScope::Read).await?;
    let (team, _) = w.team(&write, "Data").await?;
    let zoe = person_wire(w.person("Zoe").await?);
    let listed = w.call(&read, "GET", BASE, None, None).await?;
    assert_eq!(listed.status, StatusCode::OK);
    for (method, uri, if_match, body) in [
        ("POST", BASE.to_owned(), None, Some(json!({"name": "x"}))),
        (
            "PATCH",
            format!("{BASE}/{team}"),
            Some("\"1\""),
            Some(json!({"name": "x"})),
        ),
        ("DELETE", format!("{BASE}/{team}"), Some("\"1\""), None),
        (
            "POST",
            format!("{BASE}/{team}/members"),
            None,
            Some(json!({"principal": zoe})),
        ),
        ("DELETE", format!("{BASE}/{team}/members/{zoe}"), None, None),
    ] {
        let answer = w.call(&read, method, &uri, if_match, body).await?;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{method} {uri}");
    }
    let one = w
        .call(&write, "GET", &format!("{BASE}/{team}"), None, None)
        .await?;
    assert_eq!(
        (one.etag.as_deref(), &one.body["member_count"]),
        (Some("\"1\""), &json!(0))
    );
    Ok(())
}

#[tokio::test]
async fn a_principal_the_check_refuses_gets_nothing() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let (team, _) = w.team(&t, "Data").await?;
    let bot = w.principal("service", "bot").await?;
    let own = w
        .token_of(bot, TokenKind::Service, TokenScope::Write)
        .await?;
    for (method, uri, body) in [
        ("GET", BASE.to_owned(), None),
        ("POST", BASE.to_owned(), Some(json!({"name": "x"}))),
        ("GET", format!("{BASE}/{team}/members"), None),
        (
            "POST",
            format!("{BASE}/{team}/members"),
            Some(json!({"principal": sp_wire(bot)})),
        ),
    ] {
        let answer = w.call(&own, method, &uri, None, body).await?;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{method} {uri}");
    }
    Ok(())
}

#[tokio::test]
async fn a_create_and_a_member_add_repeated_under_one_key_are_replayed() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let body = json!({"name": "Data"});
    let first = w
        .keyed(&t, "POST", BASE, None, Some("k-1"), Some(body.clone()))
        .await?;
    assert_eq!(first.status, StatusCode::CREATED);
    assert!(!first.replayed);
    let again = w
        .keyed(&t, "POST", BASE, None, Some("k-1"), Some(body))
        .await?;
    assert!(again.replayed);
    assert_eq!(
        (again.status, &again.body, &again.location, &again.etag),
        (first.status, &first.body, &first.location, &first.etag)
    );
    assert_eq!(w.records("team.create").await?.len(), 1);

    let team = first.body["id"].as_str().ok_or("an id")?;
    let zoe = json!({"principal": person_wire(w.person("Zoe").await?)});
    let uri = format!("{BASE}/{team}/members");
    let add = w
        .keyed(&t, "POST", &uri, None, Some("k-2"), Some(zoe.clone()))
        .await?;
    assert_eq!(add.status, StatusCode::CREATED, "{}", add.body);
    let replay = w
        .keyed(&t, "POST", &uri, None, Some("k-2"), Some(zoe))
        .await?;
    assert!(replay.replayed);
    assert_eq!(
        (replay.status, &replay.body),
        (StatusCode::CREATED, &add.body)
    );
    assert_eq!(w.records("team.member_add").await?.len(), 1);
    Ok(())
}

/// A result `sharer` shares with `people` in the workspace `ws`.
async fn share(w: &World, ws: Uuid, sharer: Uuid, people: &[Uuid]) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    w.exec(
        Some(ws),
        "INSERT INTO result_shares (org_id, workspace_id, id, sharer, statement_id, title, ends_at) \
         VALUES ($1, $2, $3, $4, gen_random_uuid(), 't', now() + interval '1 day')",
        &[w.org, ws, id, sharer],
    )
    .await?;
    for person in people {
        w.exec(
            Some(ws),
            "INSERT INTO result_share_people (org_id, workspace_id, share_id, principal) \
             VALUES ($1, $2, $3, $4)",
            &[w.org, ws, id, *person],
        )
        .await?;
    }
    Ok(id)
}

/// Why the shared result `id` ended (`None`: it is live), and how many people are on its list.
async fn shared(w: &World, ws: Uuid, id: Uuid) -> Result<(Option<String>, i64), Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, ws).await?;
    let found = sqlx::query_as(
        "SELECT s.end_reason, (SELECT count(*) FROM result_share_people r WHERE r.share_id = s.id) \
         FROM result_shares s WHERE s.id = $1 AND (s.state = 'ended') = (s.end_reason IS NOT NULL)",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(found)
}

/// Leaving a team, and the team's deletion, end the shared results of people who were members through it only.
/// Joining again brings none back.
#[tokio::test]
async fn leaving_a_team_or_its_deletion_settles_the_shared_results() -> TestResult {
    const JOIN: &str = "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
         VALUES ($1, $2, $3, $4)";
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let ws = w.workspace("a").await?;
    let (team, team_id) = w.team(&t, "Data").await?;
    let members = format!("{BASE}/{team}/members");
    let (zoe, yan, kim) = (
        w.person("Zoe").await?,
        w.person("Yan").await?,
        w.person("Kim").await?,
    );
    for id in [team_id, kim] {
        w.exec(Some(ws), JOIN, &[w.org, ws, id, w.asha]).await?;
    }
    for person in [zoe, yan, kim] {
        let body = json!({"principal": person_wire(person)});
        let added = w.call(&t, "POST", &members, None, Some(body)).await?;
        assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    }
    let zoes = share(&w, ws, zoe, &[kim]).await?;
    let yans = share(&w, ws, yan, &[zoe, kim]).await?;
    let kims = share(&w, ws, kim, &[yan]).await?;
    let both = share(&w, ws, kim, &[yan, kim]).await?;

    let uri = format!("{members}/{}", person_wire(zoe));
    let left = w.call(&t, "DELETE", &uri, None, None).await?;
    assert_eq!(left.status, StatusCode::NO_CONTENT, "{}", left.body);
    let body = json!({"principal": person_wire(zoe)});
    let back = w.call(&t, "POST", &members, None, Some(body)).await?;
    assert_eq!(back.status, StatusCode::CREATED, "{}", back.body);
    let gone = || Some("sharer_gone".to_owned());
    assert_eq!(shared(&w, ws, zoes).await?, (gone(), 1));
    assert_eq!(shared(&w, ws, yans).await?, (None, 1));
    assert_eq!(shared(&w, ws, kims).await?, (None, 1));

    let read = w
        .call(&t, "GET", &format!("{BASE}/{team}"), None, None)
        .await?;
    let tag = read.etag.as_deref();
    let deleted = w
        .call(&t, "DELETE", &format!("{BASE}/{team}"), tag, None)
        .await?;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert_eq!(shared(&w, ws, yans).await?, (gone(), 1));
    assert_eq!(
        shared(&w, ws, kims).await?,
        (Some("nobody_left".to_owned()), 0)
    );
    assert_eq!(shared(&w, ws, both).await?, (None, 1));
    Ok(())
}

/// Links the principal `$2`, a team, to the plug-in `test`, past the plug-in.
const LINK: &str = "INSERT INTO directory_links (org_id, principal_id, kind, source, external_id) \
     VALUES ($1, $2::uuid, 'team', 'test', $2::uuid::text)";

#[tokio::test]
async fn a_team_a_directory_manages_is_changed_there() -> TestResult {
    let w = World::built(&["test"]).await?;
    let write = w.token(TokenScope::Write).await?;
    let (team, id) = w.team(&write, "data").await?;
    let (bo, cy) = (
        person_wire(w.person("bo").await?),
        person_wire(w.person("cy").await?),
    );
    let uri = format!("{BASE}/{team}");
    let members = format!("{uri}/members");
    let member = |person: &str| Some(json!({ "principal": person }));
    let added = w.call(&write, "POST", &members, None, member(&bo)).await?;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    w.exec(None, LINK, &[w.org, id]).await?;

    let of_bo = format!("{members}/{bo}");
    for (method, uri, body) in [
        ("PATCH", &uri, Some(json!({"name": "insight"}))),
        ("POST", &members, member(&cy)),
        ("DELETE", &of_bo, None),
        ("DELETE", &uri, None),
    ] {
        let answer = w.call(&write, method, uri, None, body).await?;
        assert_eq!(answer.status, StatusCode::CONFLICT, "{method} {uri}");
        assert_eq!(class(&answer.body), Some(MANAGED_BY_DIRECTORY), "{method}");
    }
    let read = w.call(&write, "GET", &uri, None, None).await?;
    assert_eq!(read.body["name"], "data");
    assert_eq!(read.body["member_count"], 1);
    Ok(())
}
