// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A workspace's members over HTTP (`/w/{ws}/members`): the list's order, pages and filters; adds of a person, a
//! team and a service principal; a removal that takes the member's grants, role bindings and preferences in that
//! workspace only, raises its permission version and announces `membership.ended`; the refusal, counted once a
//! minute, of an admin whose right ended after the gate; the audit records and a replayed add; and the search of
//! principals (`/w/{ws}/principals`): its two scopes, its refusals and its limit; through the frame
//! against a migrated database. The decisions are fakes here: the real ones are the access crate's. Needs
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use jiff::Timestamp;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::idempotency::{IDEMPOTENCY_KEY, IDEMPOTENCY_REPLAYED, Idempotency};
use krishiv_platform_api::member_step::{Joined, MemberStep};
use krishiv_platform_api::workspace_admin::{MayManage, WorkspaceAdmin};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::throttle::{Limit, PICKER_PER_PRINCIPAL, PickerLimits};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::workspace_member_routes::{
    self, ADMIN_ONLY, WORKSPACE_MEMBER_EXISTS,
};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{
    ApiError, ErrorCode, PersonId, PlatformId as _, ServicePrincipalId, TeamId, WorkspaceId,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const CONSOLE: &str = "https://krishiv.example.com";

/// Lets `admin` through, refuses anyone else, and lets everyone use the workspace.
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

/// The decision, under the lock and without: what the flag says. The access crate's own tests cover the real one.
#[derive(Debug)]
struct Decides(Arc<AtomicBool>);

impl WorkspaceAdmin for Decides {
    fn may_manage<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: Caller,
        _workspace: Uuid,
    ) -> MayManage<'a> {
        Box::pin(async move { Ok(self.0.load(Ordering::SeqCst)) })
    }

    fn manages<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: Caller,
        workspace: Uuid,
    ) -> MayManage<'a> {
        self.may_manage(tx, caller, workspace)
    }
}

/// Keeps who the member step ran for.
#[derive(Debug, Default)]
struct Steps(Mutex<Vec<(Uuid, Uuid)>>);

impl MemberStep for Steps {
    fn joined<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _org: Uuid,
        workspace: Uuid,
        principal: Uuid,
    ) -> Joined<'a> {
        Box::pin(async move {
            if let Ok(mut steps) = self.0.lock() {
                steps.push((workspace, principal));
            }
            Ok(())
        })
    }
}

struct World {
    steps: Arc<Steps>,
    db: TestDb,
    still_admin: Arc<AtomicBool>,
    app: Router,
    org: Uuid,
    asha: Uuid,
}

struct Answer {
    status: StatusCode,
    location: Option<String>,
    replayed: bool,
    body: Value,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        Self::with_searches(PICKER_PER_PRINCIPAL).await
    }

    /// [`Self::new`] with `searches` as the limit of the principal search.
    async fn with_searches(searches: Limit) -> Result<Self, Box<dyn Error>> {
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

        let still_admin = Arc::new(AtomicBool::new(true));
        let steps = Arc::new(Steps::default());
        let api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0")
            .with_member_step(Arc::<Steps>::clone(&steps))
            .with_workspace_admin(Arc::new(Decides(Arc::clone(&still_admin))))
            .with_picker_limits(PickerLimits::new(searches));
        let table = RouteTable::new(workspace_member_routes::entries())
            .map_err(|p| format!("the table is valid: {p:?}"))?;
        let clock = Arc::new(ManualClock::at(Timestamp::now()));
        let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
            .idempotency(Idempotency::new(db.store.clone(), clock.clone()))
            .denials(Denials::new(db.store.clone(), clock))
            .access(Arc::new(AdminOnly(asha)))
            .authenticate(axum::middleware::from_fn_with_state(
                api.clone(),
                authenticate,
            ));
        let app = workspace_member_routes::mount(router)?.finish(
            api,
            FrameConfig {
                allowed_origins: vec![HeaderValue::from_static(CONSOLE)],
                ..FrameConfig::default()
            },
        )?;
        Ok(Self {
            steps,
            db,
            still_admin,
            app,
            org,
            asha,
        })
    }

    /// A personal token of Asha's with `scope`; its text.
    async fn token(&self, scope: TokenScope) -> Result<String, Box<dyn Error>> {
        self.token_of(self.asha, scope).await
    }

    /// A personal token of the person `who` with `scope`; its text.
    async fn token_of(&self, who: Uuid, scope: TokenScope) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let made = token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: who,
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
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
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

    /// `(outcome, object_id)` of the workspace's audit records with `action`, oldest first.
    async fn records(
        &self,
        ws: Uuid,
        action: &str,
    ) -> Result<Vec<(String, Option<String>)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, ws).await?;
        let rows = sqlx::query_as(
            "SELECT outcome::text, object_id FROM audit_records WHERE action = $1 ORDER BY at, id",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }

    /// Adds the principal `id` to `ws` over HTTP.
    async fn add(&self, token: &str, ws: Uuid, id: &str) -> Result<Answer, Box<dyn Error>> {
        self.call(
            token,
            "POST",
            &members(ws),
            Some(json!({ "principal": id })),
        )
        .await
    }
}

fn members(ws: Uuid) -> String {
    format!("/api/v1/w/{}/members", WorkspaceId::from_uuid(ws))
}

/// The search of `ws` with the query `query`.
fn principals(ws: Uuid, query: &str) -> String {
    format!(
        "/api/v1/w/{}/principals?{query}",
        WorkspaceId::from_uuid(ws)
    )
}

fn class(body: &Value) -> Option<&str> {
    body.pointer("/error/class").and_then(Value::as_str)
}

/// The object ids of the `records` with `outcome`.
fn with<'a>(
    records: &'a [(String, Option<String>)],
    outcome: &'a str,
) -> impl Iterator<Item = Option<&'a str>> {
    records
        .iter()
        .filter(move |(of, _)| of == outcome)
        .map(|(_, id)| id.as_deref())
}

fn names(page: &Value) -> Vec<&str> {
    page["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["name"].as_str())
        .collect()
}

const HELD: [&str; 4] = [
    "SELECT count(*) FROM workspace_members WHERE org_id = $1 AND principal_id = $2",
    "SELECT count(*) FROM grants WHERE org_id = $1 AND grantee_id = $2",
    "SELECT count(*) FROM role_bindings WHERE org_id = $1 AND principal_id = $2",
    "SELECT count(*) FROM member_preferences WHERE org_id = $1 AND principal_id = $2",
];

#[tokio::test]
async fn an_admin_adds_lists_and_filters_members_of_every_kind() -> TestResult {
    let w = World::new().await?;
    let token = w.token(TokenScope::Write).await?;
    let ws = w.workspace("sales").await?;
    let ravi = PersonId::from_uuid(w.principal("person", "Ravi").await?).to_string();
    let data = TeamId::from_uuid(w.principal("team", "data").await?).to_string();
    let loader = ServicePrincipalId::from_uuid(w.principal("service", "loader").await?).to_string();
    let agent = ServicePrincipalId::from_uuid(w.principal("agent", "helper").await?).to_string();

    let before = w.version(ws).await?;
    for (id, kind) in [
        (&ravi, "person"),
        (&data, "team"),
        (&loader, "service_principal"),
        (&agent, "service_principal"),
    ] {
        let made = w.add(&token, ws, id).await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        assert_eq!(made.location, Some(format!("{}/{id}", members(ws))));
        assert_eq!(made.body["id"], json!(id));
        assert_eq!(made.body["principal"]["kind"], json!(kind));
        assert_eq!(made.body["email"].is_string(), kind == "person");
    }
    assert_eq!(w.version(ws).await?, before + 4);
    let stepped = w.steps.0.lock().map_err(|e| e.to_string())?.clone();
    assert_eq!(stepped.len(), 4, "once for each add");
    assert!(stepped.iter().all(|(at, _)| *at == ws));
    let again = w.add(&token, ws, &data).await?;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(class(&again.body), Some(WORKSPACE_MEMBER_EXISTS));
    assert_eq!(w.version(ws).await?, before + 4);
    let records = w.records(ws, "workspace.member_add").await?;
    assert_eq!(with(&records, "allowed").count(), 4, "{records:?}");
    let failed: Vec<_> = with(&records, "failed").collect();
    assert_eq!(failed, [Some(data.as_str())], "the 409 leaves a record");

    let all = w.call(&token, "GET", &members(ws), None).await?;
    assert_eq!(all.status, StatusCode::OK, "{}", all.body);
    assert_eq!(names(&all.body), ["data", "helper", "loader", "Ravi"]);
    for (query, expected) in [
        ("kind=service_principal", vec!["helper", "loader"]),
        ("kind=team", vec!["data"]),
        ("q=RAVI%40ex", vec!["Ravi"]),
        ("q=H", vec!["helper"]),
        ("q=elper", vec![]),
    ] {
        let uri = format!("{}?{query}", members(ws));
        let got = w.call(&token, "GET", &uri, None).await?;
        assert_eq!(got.status, StatusCode::OK, "{query}: {}", got.body);
        assert_eq!(names(&got.body), expected, "{query}");
    }
    let nul = format!("{}?q=a%00", members(ws));
    let refused = w.call(&token, "GET", &nul, None).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);

    let first = w
        .call(&token, "GET", &format!("{}?page_size=3", members(ws)), None)
        .await?;
    assert_eq!(names(&first.body), ["data", "helper", "loader"]);
    let next = first.body["next_page_token"].as_str().ok_or("a token")?;
    let uri = format!("{}?page_size=3&page_token={next}", members(ws));
    let second = w.call(&token, "GET", &uri, None).await?;
    assert_eq!(names(&second.body), ["Ravi"]);
    assert!(second.body["next_page_token"].is_null());
    let other = format!("{}?kind=team&page_token={next}", members(ws));
    let refused = w.call(&token, "GET", &other, None).await?;
    assert_eq!(
        refused.status,
        StatusCode::BAD_REQUEST,
        "another list's token"
    );

    // The other workspace has none of them.
    let hr = w.workspace("hr").await?;
    let empty = w.call(&token, "GET", &members(hr), None).await?;
    assert!(names(&empty.body).is_empty());
    Ok(())
}

#[tokio::test]
async fn a_removal_takes_the_members_access_in_that_workspace_only() -> TestResult {
    let w = World::new().await?;
    let token = w.token(TokenScope::Write).await?;
    let (sales, hr) = (w.workspace("sales").await?, w.workspace("hr").await?);
    let id = w.principal("person", "Ravi").await?;
    let ravi = PersonId::from_uuid(id).to_string();
    for ws in [sales, hr] {
        assert_eq!(w.add(&token, ws, &ravi).await?.status, StatusCode::CREATED);
        w.exec(
            Some(ws),
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
             VALUES ($1, $2, gen_random_uuid(), 'workspace', $2::text, 'USE', '', $3, $4)",
            &[w.org, ws, id, w.asha],
        )
        .await?;
        w.exec(
            Some(ws),
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, 'viewer', $4)",
            &[w.org, ws, id, w.asha],
        )
        .await?;
        w.exec(
            Some(ws),
            "INSERT INTO member_preferences (org_id, workspace_id, principal_id, key, value) \
             VALUES ($1, $2, $3, 'theme', '1')",
            &[w.org, ws, id],
        )
        .await?;
    }
    for sql in HELD {
        assert_eq!(w.count(Some(sales), sql, id).await?, 1, "{sql}");
    }
    let before = (w.version(sales).await?, w.version(hr).await?);

    let uri = format!("{}/{ravi}", members(sales));
    let gone = w.call(&token, "DELETE", &uri, None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    for sql in HELD {
        assert_eq!(w.count(Some(sales), sql, id).await?, 0, "{sql}");
        assert_eq!(w.count(Some(hr), sql, id).await?, 1, "{sql}");
    }
    let after = w.version(sales).await?;
    assert_eq!((after, w.version(hr).await?), (before.0 + 1, before.1));

    let mut tx = w.db.store.workspace(w.org, sales).await?;
    let events: Vec<(Option<Uuid>, Uuid, i64, String)> = sqlx::query_as(
        "SELECT workspace_id, subject_id, seq, data::text FROM outbox WHERE type = 'membership.ended'",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let [(ws, subject, seq, data)] = events.as_slice() else {
        return Err(format!("one event: {events:?}").into());
    };
    assert_eq!((*ws, *subject, *seq), (Some(sales), sales, after));
    let data: Value = serde_json::from_str(data)?;
    assert_eq!(data, json!({ "principal_id": id.to_string() }));
    assert_eq!(
        w.records(sales, "workspace.member_remove").await?,
        [("allowed".to_owned(), Some(ravi.clone()))]
    );

    let again = w.call(&token, "DELETE", &uri, None).await?;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
    assert_eq!(w.version(sales).await?, after);
    Ok(())
}

#[tokio::test]
async fn an_admin_whose_right_ended_after_the_gate_changes_nothing() -> TestResult {
    let w = World::new().await?;
    let token = w.token(TokenScope::Write).await?;
    let ws = w.workspace("sales").await?;
    let member = w.principal("person", "Ravi").await?;
    let ravi = PersonId::from_uuid(member).to_string();
    assert_eq!(w.add(&token, ws, &ravi).await?.status, StatusCode::CREATED);
    let zoe = PersonId::from_uuid(w.principal("person", "Zoe").await?).to_string();
    let version = w.version(ws).await?;

    w.still_admin.store(false, Ordering::SeqCst);
    let uri = format!("{}/{ravi}", members(ws));
    let refused = w.call(&token, "DELETE", &uri, None).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    for _ in 0..2 {
        let refused = w.add(&token, ws, &zoe).await?;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    }
    // A principal that does not exist is refused alike: the answer tells a former admin nothing.
    let nobody = PersonId::from_uuid(Uuid::new_v4()).to_string();
    let refused = w.add(&token, ws, &nobody).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);

    assert_eq!(w.version(ws).await?, version);
    assert_eq!(w.count(Some(ws), HELD[0], member).await?, 1);
    assert_eq!(
        w.records(ws, "workspace.member_remove").await?,
        [("denied".to_owned(), Some(ravi))]
    );
    // The path of an add names the workspace only, so each of the three refusals is recorded on it.
    let records = w.records(ws, "workspace.member_add").await?;
    let denied: Vec<_> = with(&records, "denied").collect();
    let workspace = WorkspaceId::from_uuid(ws).to_string();
    assert_eq!(denied, [Some(workspace.as_str()); 3], "{records:?}");
    Ok(())
}

#[tokio::test]
async fn bad_requests_are_refused_and_a_replayed_add_answers_the_same() -> TestResult {
    let w = World::new().await?;
    let token = w.token(TokenScope::Write).await?;
    let ws = w.workspace("sales").await?;
    let id = w.principal("person", "Ravi").await?;
    let ravi = PersonId::from_uuid(id).to_string();
    // No principal, another id's text, and a person's id under the team prefix.
    for text in [
        PersonId::from_uuid(Uuid::new_v4()).to_string(),
        "ravi".to_owned(),
        TeamId::from_uuid(id).to_string(),
    ] {
        let refused = w.add(&token, ws, &text).await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{text}");
        let uri = format!("{}/{text}", members(ws));
        let refused = w.call(&token, "DELETE", &uri, None).await?;
        assert_eq!(refused.status, StatusCode::NOT_FOUND, "{text}");
    }
    let uri = format!("{}?kind=agent", members(ws));
    let refused = w.call(&token, "GET", &uri, None).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);

    let read = w.token(TokenScope::Read).await?;
    assert_eq!(w.add(&read, ws, &ravi).await?.status, StatusCode::FORBIDDEN);

    let body = json!({ "principal": ravi });
    let key = Some("add-ravi");
    let uri = members(ws);
    let made = w
        .keyed(&token, "POST", &uri, key, Some(body.clone()))
        .await?;
    assert_eq!((made.status, made.replayed), (StatusCode::CREATED, false));
    let again = w.keyed(&token, "POST", &uri, key, Some(body)).await?;
    assert_eq!((again.status, again.replayed), (StatusCode::CREATED, true));
    assert_eq!(made.body, again.body);
    let records = w.records(ws, "workspace.member_add").await?;
    assert_eq!(with(&records, "allowed").count(), 1, "{records:?}");
    Ok(())
}

/// A deactivation holds the principal and then raises the workspace's permission version. An add waits for it
/// before it holds anything the deactivation needs.
#[tokio::test]
async fn an_add_waits_for_a_deactivation_before_it_raises_the_version() -> TestResult {
    let w = World::new().await?;
    let token = w.token(TokenScope::Write).await?;
    let ws = w.workspace("Data").await?;
    let ravi = w.principal("person", "Ravi").await?;
    let mut tx = w.db.store.workspace(w.org, ws).await?;
    sqlx::query("SELECT 1 FROM principals WHERE org_id = $1 AND id = $2 FOR NO KEY UPDATE")
        .bind(w.org)
        .bind(ravi)
        .execute(&mut *tx)
        .await?;
    let id = PersonId::from_uuid(ravi).to_string();
    let adding = w.add(&token, ws, &id);
    tokio::pin!(adding);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut adding)
            .await
            .is_err(),
        "the add did not wait for the deactivation"
    );
    tokio::time::timeout(
        Duration::from_secs(5),
        sqlx::query(
            "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) VALUES ($1, $2, 1) \
             ON CONFLICT (org_id, workspace_id) \
             DO UPDATE SET version = workspace_permission_versions.version + 1",
        )
        .bind(w.org)
        .bind(ws)
        .execute(&mut *tx),
    )
    .await??;
    tx.commit().await?;
    assert_eq!(adding.await?.status, StatusCode::CREATED);
    Ok(())
}

/// A deactivation raises the workspaces' permission versions and then suspends the agents of the one who left. An
/// add of such an agent that waits for a version must not hold the agent against that change.
#[tokio::test]
async fn an_add_of_an_agent_lets_a_deactivation_suspend_it() -> TestResult {
    let w = World::new().await?;
    let token = w.token(TokenScope::Write).await?;
    let ws = w.workspace("Data").await?;
    let agent = w.principal("agent", "Loader").await?;
    let mut tx = w.db.store.workspace(w.org, ws).await?;
    sqlx::query(
        "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) VALUES ($1, $2, 1) \
         ON CONFLICT (org_id, workspace_id) \
         DO UPDATE SET version = workspace_permission_versions.version + 1",
    )
    .bind(w.org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    let id = ServicePrincipalId::from_uuid(agent).to_string();
    let adding = w.add(&token, ws, &id);
    tokio::pin!(adding);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut adding)
            .await
            .is_err(),
        "the add did not wait for the version"
    );
    tokio::time::timeout(
        Duration::from_secs(5),
        sqlx::query(
            "UPDATE principals SET state = 'deactivated', version = version + 1 \
             WHERE org_id = $1 AND id = $2",
        )
        .bind(w.org)
        .bind(agent)
        .execute(&mut *tx),
    )
    .await??;
    tx.commit().await?;
    assert_eq!(adding.await?.status, StatusCode::CREATED);
    Ok(())
}

const PUT_IN_TEAM: &str =
    "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)";

/// The names of the teams `name` is a member of the workspace through, in `page`; `None` when the page has no `through`.
fn through<'a>(page: &'a Value, name: &str) -> Option<Vec<&'a str>> {
    page["items"]
        .as_array()?
        .iter()
        .find(|m| m["name"] == json!(name))?
        .get("through")?
        .as_array()?
        .iter()
        .map(|team| team["name"].as_str())
        .collect()
}

/// People and service principals in only through a team are listed on request, with their teams; a membership of
/// one's own, an inactive team, a team that is no member and an agent add nothing.
#[tokio::test]
async fn the_list_can_include_the_members_of_the_workspaces_teams() -> TestResult {
    let w = World::new().await?;
    let token = w.token(TokenScope::Write).await?;
    let ws = w.workspace("sales").await?;
    let anil = w.principal("person", "Anil").await?;
    let ravi = w.principal("person", "Ravi").await?;
    let lena = w.principal("person", "Lena").await?;
    let mei = w.principal("person", "Mei").await?;
    let noor = w.principal("person", "Noor").await?;
    let export = w.principal("service", "export").await?;
    let helper = w.principal("agent", "helper").await?;
    let data = w.principal("team", "data").await?;
    let bi = w.principal("team", "bi").await?;
    let closed = w.principal("team", "closed").await?;
    let outside = w.principal("team", "outside").await?;
    for (team, principal) in [
        (data, anil),
        (data, ravi),
        (bi, ravi),
        (data, export),
        (data, helper),
        (bi, lena),
        (closed, mei),
        (outside, noor),
    ] {
        w.exec(None, PUT_IN_TEAM, &[w.org, team, principal]).await?;
    }
    for id in [
        PersonId::from_uuid(anil).to_string(),
        TeamId::from_uuid(data).to_string(),
        TeamId::from_uuid(bi).to_string(),
        TeamId::from_uuid(closed).to_string(),
    ] {
        let made = w.add(&token, ws, &id).await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    }
    w.exec(
        None,
        "UPDATE principals SET state = 'deactivated' WHERE org_id = $1 AND id = $2",
        &[w.org, closed],
    )
    .await?;

    let own = w.call(&token, "GET", &members(ws), None).await?;
    assert_eq!(names(&own.body), ["Anil", "bi", "closed", "data"]);
    assert_eq!(through(&own.body, "Anil"), None);

    let every = format!("{}?include=team_members", members(ws));
    let all = w.call(&token, "GET", &every, None).await?;
    assert_eq!(all.status, StatusCode::OK, "{}", all.body);
    assert_eq!(
        names(&all.body),
        ["Anil", "bi", "closed", "data", "export", "Lena", "Ravi"]
    );
    assert_eq!(through(&all.body, "Anil"), None, "a membership of its own");
    assert_eq!(through(&all.body, "Ravi"), Some(vec!["bi", "data"]));
    assert_eq!(through(&all.body, "Lena"), Some(vec!["bi"]));
    assert_eq!(through(&all.body, "export"), Some(vec!["data"]));

    for (query, expected) in [
        ("kind=person", vec!["Anil", "Lena", "Ravi"]),
        ("kind=service_principal", vec!["export"]),
        ("q=rav", vec!["Ravi"]),
    ] {
        let got = w
            .call(&token, "GET", &format!("{every}&{query}"), None)
            .await?;
        assert_eq!(names(&got.body), expected, "{query}");
    }

    let first = w
        .call(&token, "GET", &format!("{every}&page_size=5"), None)
        .await?;
    assert_eq!(
        names(&first.body),
        ["Anil", "bi", "closed", "data", "export"]
    );
    let next = first.body["next_page_token"].as_str().ok_or("a token")?;
    let uri = format!("{every}&page_size=5&page_token={next}");
    let second = w.call(&token, "GET", &uri, None).await?;
    assert_eq!(names(&second.body), ["Lena", "Ravi"]);
    assert!(second.body["next_page_token"].is_null());
    let other = format!("{}?page_size=5&page_token={next}", members(ws));
    let refused = w.call(&token, "GET", &other, None).await?;
    assert_eq!(
        refused.status,
        StatusCode::BAD_REQUEST,
        "another list's token"
    );

    let unknown = format!("{}?include=everyone", members(ws));
    let refused = w.call(&token, "GET", &unknown, None).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    Ok(())
}

/// A member who is no admin finds the workspace's active principals and nobody else; the organization is refused.
#[tokio::test]
async fn a_member_searches_the_workspace_and_only_an_admin_the_organization() -> TestResult {
    let w = World::new().await?;
    let admin = w.token(TokenScope::Write).await?;
    let ws = w.workspace("sales").await?;
    let ravi = w.principal("person", "ma-ravi").await?;
    let in_team = w.principal("person", "ma-tess").await?;
    let outside = w.principal("person", "ma-olga").await?;
    let pending = w.principal("person", "ma-pia").await?;
    let gone = w.principal("person", "ma-gus").await?;
    let data = w.principal("team", "ma-data").await?;
    let empty = w.principal("team", "ma-empty").await?;
    let loader = w.principal("service", "ma-loader").await?;
    let agent = w.principal("agent", "ma-agent").await?;
    for (team, who) in [(data, in_team), (empty, gone)] {
        w.exec(None, PUT_IN_TEAM, &[w.org, team, who]).await?;
    }
    for id in [
        PersonId::from_uuid(ravi).to_string(),
        PersonId::from_uuid(gone).to_string(),
        PersonId::from_uuid(pending).to_string(),
        TeamId::from_uuid(data).to_string(),
        TeamId::from_uuid(empty).to_string(),
        ServicePrincipalId::from_uuid(loader).to_string(),
        ServicePrincipalId::from_uuid(agent).to_string(),
    ] {
        let made = w.add(&admin, ws, &id).await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    }
    for (state, who) in [
        (
            "UPDATE principals SET state = 'pending' WHERE org_id = $1 AND id = $2",
            pending,
        ),
        (
            "UPDATE principals SET state = 'deactivated' WHERE org_id = $1 AND id = $2",
            gone,
        ),
    ] {
        w.exec(None, state, &[w.org, who]).await?;
    }

    w.still_admin.store(false, Ordering::SeqCst);
    let member = w.token_of(ravi, TokenScope::Read).await?;
    let found = w
        .call(&member, "GET", &principals(ws, "q=MA-"), None)
        .await?;
    assert_eq!(found.status, StatusCode::OK, "{}", found.body);
    assert_eq!(
        found.body,
        json!({ "items": [
            { "id": ServicePrincipalId::from_uuid(agent).to_string(), "kind": "service_principal", "name": "ma-agent" },
            { "id": TeamId::from_uuid(data).to_string(), "kind": "team", "name": "ma-data" },
            { "id": ServicePrincipalId::from_uuid(loader).to_string(), "kind": "service_principal", "name": "ma-loader" },
            { "id": PersonId::from_uuid(ravi).to_string(), "kind": "person", "name": "ma-ravi", "email": "ma-ravi@example.com" },
            { "id": PersonId::from_uuid(in_team).to_string(), "kind": "person", "name": "ma-tess", "email": "ma-tess@example.com" },
        ] })
    );
    for (query, expected) in [
        (
            "q=ma-&scope=workspace&kind=person",
            vec!["ma-ravi", "ma-tess"],
        ),
        ("q=ma-&kind=team", vec!["ma-data"]),
        (
            "q=ma-&kind=service_principal",
            vec!["ma-agent", "ma-loader"],
        ),
        ("q=ma-tess%40ex", vec!["ma-tess"]),
        ("q=ma-olga", vec![]),
    ] {
        let got = w.call(&member, "GET", &principals(ws, query), None).await?;
        assert_eq!(got.status, StatusCode::OK, "{query}: {}", got.body);
        assert_eq!(names(&got.body), expected, "{query}");
    }

    let all = principals(ws, "q=ma-&scope=organization&kind=person");
    let refused = w.call(&member, "GET", &all, None).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(class(&refused.body), Some(ADMIN_ONLY));
    assert!(
        !refused.body.to_string().contains("olga"),
        "{}",
        refused.body
    );
    let list = w.call(&member, "GET", &members(ws), None).await?;
    assert_eq!(
        list.status,
        StatusCode::FORBIDDEN,
        "the list stays an admin's"
    );

    w.still_admin.store(true, Ordering::SeqCst);
    let found = w.call(&admin, "GET", &all, None).await?;
    assert_eq!(found.status, StatusCode::OK, "{}", found.body);
    assert_eq!(names(&found.body), ["ma-olga", "ma-ravi", "ma-tess"]);
    assert_eq!(
        found.body["items"][0]["id"],
        json!(PersonId::from_uuid(outside).to_string())
    );
    Ok(())
}

#[tokio::test]
async fn a_bad_search_is_refused_and_one_answer_has_at_most_twenty() -> TestResult {
    let w = World::new().await?;
    let token = w.token(TokenScope::Read).await?;
    let ws = w.workspace("sales").await?;
    for (query, field) in [
        ("", "q"),
        ("q=", "q"),
        ("q=%20%20", "q"),
        ("q=a%00b", "q"),
        ("q=a&kind=agent", "kind"),
        ("q=a&scope=everyone", "scope"),
    ] {
        let refused = w.call(&token, "GET", &principals(ws, query), None).await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(
            refused.body["error"]["details"][0]["field"],
            json!(field),
            "{query}: {}",
            refused.body
        );
    }
    let long = format!("q={}", "a".repeat(321));
    let refused = w.call(&token, "GET", &principals(ws, &long), None).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "too long");
    assert_eq!(refused.body["error"]["details"][0]["field"], json!("q"));
    // 320 two-byte characters: the limit counts characters, not bytes.
    let longest = format!("q={}", "%C3%A9".repeat(320));
    let found = w
        .call(&token, "GET", &principals(ws, &longest), None)
        .await?;
    assert_eq!(found.status, StatusCode::OK, "{}", found.body);
    let refused = w
        .call(&token, "GET", &principals(ws, "q=a&page_size=3"), None)
        .await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "it has no pages");
    let refused = w
        .call(&token, "GET", "/api/v1/w/sales/principals?q=a", None)
        .await?;
    assert_eq!(refused.status, StatusCode::NOT_FOUND);

    for n in 0..21 {
        w.principal("service", &format!("bot-{n:02}")).await?;
    }
    let found = w
        .call(
            &token,
            "GET",
            &principals(ws, "q=bot-&scope=organization"),
            None,
        )
        .await?;
    assert_eq!(names(&found.body).len(), 20, "{}", found.body);
    assert!(found.body.get("next_page_token").is_none());

    let spaced = principals(ws, "q=%20bot-07%20&scope=organization");
    let found = w.call(&token, "GET", &spaced, None).await?;
    assert_eq!(names(&found.body), ["bot-07"], "the ends are trimmed");
    Ok(())
}

#[tokio::test]
async fn searches_have_a_limit_of_their_own_per_principal() -> TestResult {
    let w = World::with_searches(Limit {
        tries: 1,
        window: Duration::from_secs(3600),
    })
    .await?;
    let token = w.token(TokenScope::Read).await?;
    let (sales, hr) = (w.workspace("sales").await?, w.workspace("hr").await?);
    let bad = w
        .call(&token, "GET", &principals(sales, "q="), None)
        .await?;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "not counted");
    let first = w
        .call(&token, "GET", &principals(sales, "q=a"), None)
        .await?;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    let second = w.call(&token, "GET", &principals(hr, "q=a"), None).await?;
    assert_eq!(
        second.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        second.body
    );
    let list = w.call(&token, "GET", &members(sales), None).await?;
    assert_eq!(list.status, StatusCode::OK, "another route");

    let ravi = w.principal("person", "ravi").await?;
    let other = w.token_of(ravi, TokenScope::Read).await?;
    let found = w
        .call(&other, "GET", &principals(sales, "q=a"), None)
        .await?;
    assert_eq!(found.status, StatusCode::OK, "another principal");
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

/// A removal ends what the member shared, takes them off the lists of the others' shares and ends a share with nobody
/// left. Adding the member again brings nothing back, and another workspace is not touched.
#[tokio::test]
async fn a_removal_settles_the_shared_results_for_good() -> TestResult {
    let w = World::new().await?;
    let token = w.token(TokenScope::Write).await?;
    let (sales, hr) = (w.workspace("sales").await?, w.workspace("hr").await?);
    let ravi = w.principal("person", "Ravi").await?;
    let mira = w.principal("person", "Mira").await?;
    let noor = w.principal("person", "Noor").await?;
    let mut shares = Vec::new();
    for ws in [sales, hr] {
        for id in [ravi, mira, noor] {
            let added = w
                .add(&token, ws, &PersonId::from_uuid(id).to_string())
                .await?;
            assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
        }
        shares.push([
            share(&w, ws, ravi, &[mira]).await?,
            share(&w, ws, mira, &[ravi, noor]).await?,
            share(&w, ws, mira, &[ravi]).await?,
        ]);
    }

    let id = PersonId::from_uuid(ravi).to_string();
    let uri = format!("{}/{id}", members(sales));
    let gone = w.call(&token, "DELETE", &uri, None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    for again in [false, true] {
        if again {
            let added = w.add(&token, sales, &id).await?;
            assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
        }
        let [own, kept, last] = shares[0];
        assert_eq!(
            shared(&w, sales, own).await?,
            (Some("sharer_gone".into()), 1)
        );
        assert_eq!(shared(&w, sales, kept).await?, (None, 1));
        assert_eq!(
            shared(&w, sales, last).await?,
            (Some("nobody_left".into()), 0)
        );
        let [own, kept, last] = shares[1];
        assert_eq!(shared(&w, hr, own).await?, (None, 1));
        assert_eq!(shared(&w, hr, kept).await?, (None, 2));
        assert_eq!(shared(&w, hr, last).await?, (None, 1));
    }
    Ok(())
}

/// Taking a team out of the workspace settles the shares of the people it brought in, not of those who are members
/// themselves too.
#[tokio::test]
async fn a_teams_removal_settles_the_shared_results_of_its_people() -> TestResult {
    let w = World::new().await?;
    let token = w.token(TokenScope::Write).await?;
    let sales = w.workspace("sales").await?;
    let team = w.principal("team", "Data").await?;
    let ravi = w.principal("person", "Ravi").await?;
    let mira = w.principal("person", "Mira").await?;
    for person in [ravi, mira] {
        w.exec(None, PUT_IN_TEAM, &[w.org, team, person]).await?;
    }
    let team = TeamId::from_uuid(team).to_string();
    for id in [&team, &PersonId::from_uuid(mira).to_string()] {
        let added = w.add(&token, sales, id).await?;
        assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    }
    let own = share(&w, sales, ravi, &[mira]).await?;
    let kept = share(&w, sales, mira, &[ravi, mira]).await?;
    let uri = format!("{}/{team}", members(sales));
    let gone = w.call(&token, "DELETE", &uri, None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    assert_eq!(
        shared(&w, sales, own).await?,
        (Some("sharer_gone".into()), 1)
    );
    assert_eq!(shared(&w, sales, kept).await?, (None, 1));
    Ok(())
}
