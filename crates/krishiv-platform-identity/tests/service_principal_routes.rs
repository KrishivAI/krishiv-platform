// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's service principals over HTTP (`/org/service-principals`;
//! ID1-5): the answers' statuses and `ETag`s, `If-Match`, the audit records (none for a
//! no-op), an add's `Location` and its replay under one `Idempotency-Key`, deactivate deleting the tokens and the
//! MCP token ids of every workspace, the `409` of a delete while a grant, role binding or membership is held, the
//! workspace setting put back, and a `read` token's refusal; through the frame against a migrated database. The
//! access decision is the access crate's (here a check that lets the organization's first person through and
//! refuses anyone else). Needs `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use jiff::Timestamp;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::{IDEMPOTENCY_KEY, IDEMPOTENCY_REPLAYED, Idempotency};
use krishiv_platform_api::{
    ApiRouter, CSRF_HEADER, Caller, FrameConfig, IfMatch, Listener, RouteEntry, RouteTable,
};
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::service_principal::{self, Refused};
use krishiv_platform_identity::service_principal_routes::PRINCIPAL_DEACTIVATED;
use krishiv_platform_identity::service_principal_routes::{
    self, PRINCIPAL_IN_USE, SERVICE_PRINCIPAL_NAME_TAKEN,
};
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::owned::OwnedKind;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId as _, ServicePrincipalId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const BASE: &str = "/api/v1/org/service-principals";

/// The owned kind these tests register: the catalog's `catalogs`, as `krishiv-platform-catalog` registers it.
const CATALOGS: OwnedKind = OwnedKind {
    table: "catalogs",
    kind: "'catalog'",
    owner: "owner_id",
    touch: "version = version + 1, updated_at = now()",
    live: "deleted_at IS NULL",
};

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
        let table = RouteTable::new(service_principal_routes::entries())
            .map_err(|p| format!("the table is valid: {p:?}"))?;
        let clock = Arc::new(ManualClock::at(Timestamp::now()));
        let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
            .idempotency(Idempotency::new(db.store.clone(), clock))
            .access(Arc::new(AdminOnly(asha)))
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

    /// A full console session of Asha's; its cookie text.
    async fn session(&self) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let origin = Origin {
            client: Some("browser"),
            address: Some("192.0.2.7"),
        };
        let opened = session::open(&mut tx, self.org, self.asha, Stage::Full, &origin).await?;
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

    /// `(seq, workspace_id, data, actor)` of the `principal.state_changed` events of `principal`, in order.
    async fn state_events(
        &self,
        principal: Uuid,
    ) -> Result<Vec<(i64, Option<Uuid>, Value, Value)>, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows: Vec<(i64, Option<Uuid>, String, String)> = sqlx::query_as(
            "SELECT seq, workspace_id, data::text, actor::text FROM outbox \
             WHERE type = 'principal.state_changed' AND subject_type = 'principal' AND subject_id = $1 \
             ORDER BY seq",
        )
        .bind(principal)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.into_iter()
            .map(|(seq, ws, data, actor)| {
                Ok((
                    seq,
                    ws,
                    serde_json::from_str(&data)?,
                    serde_json::from_str(&actor)?,
                ))
            })
            .collect()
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

fn id_of(body: &Value) -> Result<Uuid, Box<dyn Error>> {
    let text = body["id"].as_str().ok_or("an id")?;
    Ok(text.parse::<ServicePrincipalId>()?.as_uuid())
}

#[tokio::test]
async fn a_service_principal_keeps_a_name_older_than_the_rules() -> TestResult {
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
    assert!(w.records("service_principal.update").await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_admin_makes_reads_pages_renames_and_deletes_service_principals() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;

    let made = w
        .call(
            &t,
            "POST",
            BASE,
            None,
            Some(json!({"name": "Nightly-loader"})),
        )
        .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let id = made.body["id"].as_str().ok_or("an id")?.to_owned();
    assert_eq!(made.location.as_deref(), Some(&*format!("{BASE}/{id}")));
    assert_eq!(made.etag.as_deref(), Some("\"1\""));
    assert_eq!(made.body["deactivated"], json!(false));
    assert_eq!(
        w.records("service_principal.create").await?,
        [(Some(id.clone()), Some("Nightly-loader".to_owned()))]
    );
    let second = w
        .call(&t, "POST", BASE, None, Some(json!({"name": "alpha"})))
        .await?;
    assert_eq!(second.status, StatusCode::CREATED);

    // A name in the wrong form, in an id's form or reserved is a field problem.
    for bad in [
        "  ".to_owned(),
        "two words".to_owned(),
        "sp_01arz3ndektsv4rrffq69g5fav".to_owned(),
        "Admin".to_owned(),
    ] {
        let refused = w
            .call(&t, "POST", BASE, None, Some(json!({"name": bad})))
            .await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    }
    // A name another service principal has, by its fold, is 409: on a create and on a rename.
    for (method, path, version) in [
        ("POST", BASE.to_owned(), None),
        ("PATCH", format!("{BASE}/{id}"), Some("\"1\"")),
    ] {
        let taken = w
            .call(&t, method, &path, version, Some(json!({"name": "ALPHA"})))
            .await?;
        assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);
        assert_eq!(class(&taken.body), Some(SERVICE_PRINCIPAL_NAME_TAKEN));
    }
    // Each refusal left one failed record.
    assert_eq!(w.failed("service_principal.create").await?, 5);
    assert_eq!(w.failed("service_principal.update").await?, 1);

    // One page of one, by name fold: "alpha" before "Nightly-loader".
    let page = w
        .call(&t, "GET", &format!("{BASE}?page_size=1"), None, None)
        .await?;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert_eq!(page.body["items"][0]["name"], json!("alpha"));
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
    assert_eq!(rest.body["items"][0]["name"], json!("Nightly-loader"));
    assert!(rest.body.get("next_page_token").is_none_or(Value::is_null));

    let one = w
        .call(&t, "GET", &format!("{BASE}/{id}"), None, None)
        .await?;
    assert_eq!(one.status, StatusCode::OK);
    assert_eq!(one.etag.as_deref(), Some("\"1\""));
    for bad in ["nope", &Uuid::new_v4().to_string()] {
        let missing = w
            .call(&t, "GET", &format!("{BASE}/{bad}"), None, None)
            .await?;
        assert_eq!(missing.status, StatusCode::NOT_FOUND, "{bad}");
    }

    // A rename at another version is 412; the same name writes nothing.
    let stale = w
        .call(
            &t,
            "PATCH",
            &format!("{BASE}/{id}"),
            Some("\"7\""),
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
            Some(json!({"name": "Nightly-loader"})),
        )
        .await?;
    assert_eq!(same.status, StatusCode::OK);
    assert_eq!(same.etag.as_deref(), Some("\"1\""));
    assert!(w.records("service_principal.update").await?.is_empty());
    assert_eq!(w.failed("service_principal.update").await?, 2);
    let renamed = w
        .call(
            &t,
            "PATCH",
            &format!("{BASE}/{id}"),
            Some("\"1\""),
            Some(json!({"name": "Loader"})),
        )
        .await?;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(renamed.etag.as_deref(), Some("\"2\""));
    assert_eq!(
        w.records("service_principal.update").await?,
        [(Some(id.clone()), Some("Loader".to_owned()))]
    );

    // A delete needs the version.
    let stale = w
        .call(&t, "DELETE", &format!("{BASE}/{id}"), Some("\"1\""), None)
        .await?;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let gone = w
        .call(&t, "DELETE", &format!("{BASE}/{id}"), Some("\"2\""), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    assert_eq!(
        w.records("service_principal.delete").await?,
        [(Some(id.clone()), Some("Loader".to_owned()))]
    );
    assert_eq!(w.failed("service_principal.delete").await?, 1);
    let after = w
        .call(&t, "GET", &format!("{BASE}/{id}"), None, None)
        .await?;
    assert_eq!(after.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn deactivate_deletes_tokens_and_mcp_ids_in_every_workspace_and_reactivate_keeps_them_gone()
-> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let (ws_a, ws_b) = (w.workspace("a").await?, w.workspace("b").await?);
    let made = w
        .call(&t, "POST", BASE, None, Some(json!({"name": "bot"})))
        .await?;
    let sp = id_of(&made.body)?;
    let id = made.body["id"].as_str().ok_or("an id")?.to_owned();
    w.token_of(sp, TokenKind::Service, TokenScope::Write)
        .await?;
    w.mcp_token(ws_a, sp).await?;
    w.mcp_token(ws_b, sp).await?;
    // Asha's own token and MCP id are not the service principal's: they stay.
    w.mcp_token(ws_a, w.asha).await?;

    let tokens = "SELECT count(*) FROM api_tokens WHERE org_id = $1 AND principal_id = $2";
    let mcp = "SELECT count(*) FROM mcp_token_ids WHERE org_id = $1 AND principal_id = $2";
    assert_eq!(w.count(None, tokens, sp).await?, 1);

    let off = w
        .call(&t, "POST", &format!("{BASE}/{id}:deactivate"), None, None)
        .await?;
    assert_eq!(off.status, StatusCode::OK, "{}", off.body);
    assert_eq!(off.body["deactivated"], json!(true));
    assert_eq!(off.etag.as_deref(), Some("\"2\""));
    assert_eq!(w.count(None, tokens, sp).await?, 0);
    assert_eq!(w.count(Some(ws_a), mcp, sp).await?, 0);
    assert_eq!(w.count(Some(ws_b), mcp, sp).await?, 0);
    assert_eq!(w.count(None, tokens, w.asha).await?, 1);
    assert_eq!(w.count(Some(ws_a), mcp, w.asha).await?, 1);
    assert_eq!(w.records("service_principal.deactivate").await?.len(), 1);

    // Again: the row as it is, no record.
    let again = w
        .call(&t, "POST", &format!("{BASE}/{id}:deactivate"), None, None)
        .await?;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.etag.as_deref(), Some("\"2\""));
    assert_eq!(w.records("service_principal.deactivate").await?.len(), 1);

    let on = w
        .call(&t, "POST", &format!("{BASE}/{id}:reactivate"), None, None)
        .await?;
    assert_eq!(on.status, StatusCode::OK, "{}", on.body);
    assert_eq!(on.body["deactivated"], json!(false));
    assert_eq!(on.etag.as_deref(), Some("\"3\""));
    assert_eq!(w.count(None, tokens, sp).await?, 0);
    let on_again = w
        .call(&t, "POST", &format!("{BASE}/{id}:reactivate"), None, None)
        .await?;
    assert_eq!(on_again.etag.as_deref(), Some("\"3\""));
    assert_eq!(w.records("service_principal.reactivate").await?.len(), 1);

    let missing = w
        .call(
            &t,
            "POST",
            &format!("{BASE}/{}:deactivate", Uuid::new_v4()),
            None,
            None,
        )
        .await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn each_state_change_writes_principal_state_changed_and_raises_every_workspace_version()
-> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let (ws_a, ws_b) = (w.workspace("a").await?, w.workspace("b").await?);
    // Workspace a has a version row already; b has none (reads as 0). Neither is one the principal belongs to.
    w.exec(
        Some(ws_a),
        "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) VALUES ($1, $2, 5)",
        &[w.org, ws_a],
    )
    .await?;
    let made = w
        .call(&t, "POST", BASE, None, Some(json!({"name": "bot"})))
        .await?;
    let sp = id_of(&made.body)?;
    let id = made.body["id"].as_str().ok_or("an id")?.to_owned();
    assert!(
        w.state_events(sp).await?.is_empty(),
        "a create is no state change"
    );

    let state = |seq: i64, word: &str| {
        (
            seq,
            None,
            json!({"principal_id": sp.to_string(), "state": word}),
            json!({"principal_id": w.asha.to_string()}),
        )
    };
    let off = w
        .call(&t, "POST", &format!("{BASE}/{id}:deactivate"), None, None)
        .await?;
    assert_eq!(off.status, StatusCode::OK, "{}", off.body);
    assert_eq!(w.state_events(sp).await?, vec![state(1, "deactivated")]);
    assert_eq!((w.version(ws_a).await?, w.version(ws_b).await?), (6, 1));

    // A no-op writes no event and raises nothing.
    w.call(&t, "POST", &format!("{BASE}/{id}:deactivate"), None, None)
        .await?;
    assert_eq!(w.state_events(sp).await?.len(), 1);
    assert_eq!((w.version(ws_a).await?, w.version(ws_b).await?), (6, 1));

    let on = w
        .call(&t, "POST", &format!("{BASE}/{id}:reactivate"), None, None)
        .await?;
    assert_eq!(on.status, StatusCode::OK, "{}", on.body);
    w.call(&t, "POST", &format!("{BASE}/{id}:reactivate"), None, None)
        .await?;
    assert_eq!(
        w.state_events(sp).await?,
        vec![state(1, "deactivated"), state(2, "active")]
    );
    assert_eq!((w.version(ws_a).await?, w.version(ws_b).await?), (7, 2));

    // A refused delete (stale If-Match) writes nothing.
    let stale = w
        .call(&t, "DELETE", &format!("{BASE}/{id}"), Some("\"1\""), None)
        .await?;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );
    assert_eq!(w.state_events(sp).await?.len(), 2);
    assert_eq!((w.version(ws_a).await?, w.version(ws_b).await?), (7, 2));

    let gone = w
        .call(&t, "DELETE", &format!("{BASE}/{id}"), Some("\"3\""), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    assert_eq!(
        w.state_events(sp).await?,
        vec![
            state(1, "deactivated"),
            state(2, "active"),
            state(3, "removed")
        ]
    );
    assert_eq!((w.version(ws_a).await?, w.version(ws_b).await?), (8, 3));
    Ok(())
}

#[tokio::test]
async fn a_delete_is_refused_while_a_membership_or_grant_is_held() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let ws = w.workspace("a").await?;
    let made = w
        .call(&t, "POST", BASE, None, Some(json!({"name": "bot"})))
        .await?;
    let sp = id_of(&made.body)?;
    let id = made.body["id"].as_str().ok_or("an id")?.to_owned();
    w.token_of(sp, TokenKind::Service, TokenScope::Write)
        .await?;
    w.exec(
        Some(ws),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
        &[w.org, ws, sp, w.asha],
    )
    .await?;

    let refused = w
        .call(&t, "DELETE", &format!("{BASE}/{id}"), Some("\"1\""), None)
        .await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(class(&refused.body), Some(PRINCIPAL_IN_USE));
    assert_eq!(
        refused.body.pointer("/error/details/holdings"),
        Some(&json!(["workspace_members"]))
    );
    // The sentence names the access in plain words; the table names stay in `details.holdings` (ux A20).
    assert_eq!(
        refused.body.pointer("/error/message"),
        Some(&json!(
            "This service principal still has access that must be removed first: workspace memberships."
        ))
    );
    // Nothing went: the row and its token are there, and the only record is the refusal's.
    let still = w
        .call(&t, "GET", &format!("{BASE}/{id}"), None, None)
        .await?;
    assert_eq!(still.status, StatusCode::OK);
    let tokens = "SELECT count(*) FROM api_tokens WHERE org_id = $1 AND principal_id = $2";
    assert_eq!(w.count(None, tokens, sp).await?, 1);
    assert!(w.records("service_principal.delete").await?.is_empty());
    assert_eq!(w.failed("service_principal.delete").await?, 1);

    w.exec(
        Some(ws),
        "DELETE FROM workspace_members WHERE org_id = $1 AND principal_id = $2",
        &[w.org, sp],
    )
    .await?;
    let gone = w
        .call(&t, "DELETE", &format!("{BASE}/{id}"), Some("\"1\""), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    assert_eq!(w.count(None, tokens, sp).await?, 0);
    Ok(())
}

/// A lapsed grant is no holding: it neither refuses the delete nor, hidden from the server's role, fails it.
#[tokio::test]
async fn a_lapsed_grant_does_not_hold_up_a_delete() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let ws = w.workspace("a").await?;
    let made = w
        .call(&t, "POST", BASE, None, Some(json!({"name": "bot"})))
        .await?;
    let sp = id_of(&made.body)?;
    let id = made.body["id"].as_str().ok_or("an id")?.to_owned();
    w.lapsed_grant(ws, sp).await?;

    let gone = w
        .call(&t, "DELETE", &format!("{BASE}/{id}"), Some("\"1\""), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    assert_eq!(w.grants_kept(sp).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_delete_is_refused_while_it_owns_an_object_and_takes_the_grants_on_it() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let ws = w.workspace("a").await?;
    let made = w
        .call(&t, "POST", BASE, None, Some(json!({"name": "bot"})))
        .await?;
    let sp = id_of(&made.body)?;
    let id = made.body["id"].as_str().ok_or("an id")?.to_owned();
    let catalog = Uuid::new_v4();
    w.exec(
        Some(ws),
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, $3, 'c', 'c', 'managed', $4, $4)",
        &[w.org, ws, catalog, sp],
    )
    .await?;
    // Asha holds `MANAGE` on the service principal: an organization grant whose object it is.
    w.exec(
        None,
        "INSERT INTO org_grants (org_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         VALUES ($1, gen_random_uuid(), 'service_principal', $2::text, 'MANAGE', '', $3, $3)",
        &[w.org, sp, w.asha],
    )
    .await?;
    let on_it = "SELECT count(*) FROM org_grants WHERE org_id = $1 \
                 AND object_type = 'service_principal' AND object_id = $2::text";

    let refused = w
        .call(&t, "DELETE", &format!("{BASE}/{id}"), Some("\"1\""), None)
        .await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(class(&refused.body), Some(PRINCIPAL_IN_USE));
    assert_eq!(
        refused.body.pointer("/error/details/holdings"),
        Some(&json!(["owned"]))
    );
    assert_eq!(
        refused.body.pointer("/error/message"),
        Some(&json!(
            "This service principal still has access that must be removed first: objects it owns."
        ))
    );
    assert_eq!(w.count(None, on_it, sp).await?, 1);

    // In the trash the catalog keeps its owner and no longer holds the delete.
    w.exec(
        Some(ws),
        "UPDATE catalogs SET deleted_at = now(), purge_after = now() + interval '7 days' \
         WHERE org_id = $1 AND id = $2",
        &[w.org, catalog],
    )
    .await?;
    let gone = w
        .call(&t, "DELETE", &format!("{BASE}/{id}"), Some("\"1\""), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    assert_eq!(w.count(None, on_it, sp).await?, 0);
    Ok(())
}

/// No route reaches a deleted workspace, so what the service principal holds there goes with it and what it owns
/// there keeps its id.
#[tokio::test]
async fn a_delete_is_not_held_up_by_a_deleted_workspace() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let ws = w.workspace("a").await?;
    let made = w
        .call(&t, "POST", BASE, None, Some(json!({"name": "bot"})))
        .await?;
    let sp = id_of(&made.body)?;
    let id = made.body["id"].as_str().ok_or("an id")?.to_owned();
    for sql in [
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         VALUES ($1, $2, $3, 'viewer', $4)",
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         VALUES ($1, $2, gen_random_uuid(), 'workspace', $2::text, 'USE', '', $3, $4)",
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), 'c', 'c', 'managed', $3, $4)",
    ] {
        w.exec(Some(ws), sql, &[w.org, ws, sp, w.asha]).await?;
    }
    w.exec(
        None,
        "UPDATE workspaces SET deleted_at = now(), purge_after = now() + interval '7 days' \
         WHERE org_id = $1 AND id = $2",
        &[w.org, ws],
    )
    .await?;
    let gone = w
        .call(&t, "DELETE", &format!("{BASE}/{id}"), Some("\"1\""), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    for (sql, left) in [
        (
            "SELECT count(*) FROM grants WHERE org_id = $1 AND grantee_id = $2",
            0,
        ),
        (
            "SELECT count(*) FROM role_bindings WHERE org_id = $1 AND principal_id = $2",
            0,
        ),
        (
            "SELECT count(*) FROM workspace_members WHERE org_id = $1 AND principal_id = $2",
            0,
        ),
        (
            "SELECT count(*) FROM catalogs WHERE org_id = $1 AND owner_id = $2",
            1,
        ),
    ] {
        assert_eq!(w.count(Some(ws), sql, sp).await?, left, "{sql}");
    }
    Ok(())
}

#[tokio::test]
async fn the_data_layer_names_each_holding_and_puts_the_workspace_setting_back() -> TestResult {
    let w = World::new().await?;
    let ws = w.workspace("a").await?;
    let mut tx = w.db.store.organization(w.org).await?;
    let sp = service_principal::create(
        &mut tx,
        w.org,
        &krishiv_platform_identity::org::Named {
            name: "bot".to_owned(),
        },
    )
    .await?
    .map_err(|r| format!("made: {r:?}"))?;
    let team = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'team', 'T', 't')",
    )
    .bind(w.org)
    .bind(team)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)")
        .bind(w.org)
        .bind(team)
        .bind(sp.id.as_uuid())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    w.exec(
        Some(ws),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
        &[w.org, ws, sp.id.as_uuid(), w.asha],
    )
    .await?;

    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("SELECT set_config('krishiv.workspace_id', 'marker', true)")
        .execute(&mut *tx)
        .await?;
    let refused = service_principal::delete(
        &mut tx,
        w.org,
        sp.id,
        &IfMatch::parse(Some(&HeaderValue::from_static("\"1\"")))?,
        w.asha,
        &[CATALOGS],
    )
    .await?;
    assert_eq!(
        refused,
        Err(Refused::InUse(vec!["team_members", "workspace_members"]))
    );
    let (setting,): (String,) =
        sqlx::query_as("SELECT current_setting('krishiv.workspace_id', true)")
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(setting, "marker");
    let (off, wrote) = service_principal::deactivate(&mut tx, w.org, sp.id, w.asha)
        .await?
        .map_err(|r| format!("deactivated: {r:?}"))?;
    assert!(off.deactivated && wrote);
    let (setting,): (String,) =
        sqlx::query_as("SELECT current_setting('krishiv.workspace_id', true)")
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(setting, "marker");
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn a_read_token_reads_and_changes_nothing() -> TestResult {
    let w = World::new().await?;
    let write = w.token(TokenScope::Write).await?;
    let read = w.token(TokenScope::Read).await?;
    let made = w
        .call(&write, "POST", BASE, None, Some(json!({"name": "bot"})))
        .await?;
    let id = made.body["id"].as_str().ok_or("an id")?.to_owned();

    let listed = w.call(&read, "GET", BASE, None, None).await?;
    assert_eq!(listed.status, StatusCode::OK);
    for (method, uri, if_match, body) in [
        ("POST", BASE.to_owned(), None, Some(json!({"name": "x"}))),
        (
            "PATCH",
            format!("{BASE}/{id}"),
            Some("\"1\""),
            Some(json!({"name": "x"})),
        ),
        ("POST", format!("{BASE}/{id}:deactivate"), None, None),
        ("POST", format!("{BASE}/{id}:reactivate"), None, None),
        ("DELETE", format!("{BASE}/{id}"), Some("\"1\""), None),
    ] {
        let answer = w.call(&read, method, &uri, if_match, body).await?;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{method} {uri}");
    }
    let one = w
        .call(&write, "GET", &format!("{BASE}/{id}"), None, None)
        .await?;
    assert_eq!(one.etag.as_deref(), Some("\"1\""));
    Ok(())
}

#[tokio::test]
async fn a_principal_the_check_refuses_gets_nothing() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let made = w
        .call(&t, "POST", BASE, None, Some(json!({"name": "bot"})))
        .await?;
    let sp = id_of(&made.body)?;
    // The service principal's own token: the check refuses it.
    let own = w
        .token_of(sp, TokenKind::Service, TokenScope::Write)
        .await?;
    let listed = w.call(&own, "GET", BASE, None, None).await?;
    assert_eq!(listed.status, StatusCode::FORBIDDEN);
    let made = w
        .call(&own, "POST", BASE, None, Some(json!({"name": "x"})))
        .await?;
    assert_eq!(made.status, StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn an_add_repeated_under_one_key_is_replayed() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let body = json!({"name": "bot"});
    let first = w
        .keyed(&t, "POST", BASE, None, Some("k-1"), Some(body.clone()))
        .await?;
    assert_eq!(first.status, StatusCode::CREATED);
    assert!(!first.replayed);
    let again = w
        .keyed(&t, "POST", BASE, None, Some("k-1"), Some(body))
        .await?;
    assert_eq!(again.status, StatusCode::CREATED);
    assert!(again.replayed);
    assert_eq!(again.body, first.body);
    assert_eq!(again.location, first.location);
    assert_eq!(again.etag, first.etag);
    assert_eq!(w.records("service_principal.create").await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_admin_session_makes_lists_and_ends_service_tokens() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let console = w.session().await?;
    let made = w
        .call(&t, "POST", BASE, None, Some(json!({"name": "bot"})))
        .await?;
    let id = made.body["id"].as_str().ok_or("an id")?.to_owned();
    let tokens = format!("{BASE}/{id}/tokens");

    // A token, even a write one, makes no credential.
    let by_token = w
        .call(&t, "POST", &tokens, None, Some(json!({"name": "ci"})))
        .await?;
    assert_eq!(by_token.status, StatusCode::FORBIDDEN, "{}", by_token.body);

    let minted = w
        .call(
            &console,
            "POST",
            &tokens,
            None,
            Some(json!({"name": "ci", "scope": "run"})),
        )
        .await?;
    assert_eq!(minted.status, StatusCode::CREATED, "{}", minted.body);
    let secret = minted.body["secret"].as_str().ok_or("a secret")?.to_owned();
    assert!(secret.starts_with("ksat_"), "a service token's prefix");
    let token_id = minted.body["token"]["id"]
        .as_str()
        .ok_or("a token id")?
        .to_owned();
    let records = w.records("token.create").await?;
    assert_eq!(records, [(Some(token_id.clone()), Some("ci".to_owned()))]);

    let listed = w.call(&t, "GET", &tokens, None, None).await?;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(listed.body["items"][0]["id"], json!(token_id));
    assert_eq!(listed.body["items"][0]["scope"], json!("run"));

    // Another service principal does not see it, and cannot end it.
    let other = w
        .call(&t, "POST", BASE, None, Some(json!({"name": "other"})))
        .await?;
    let other_id = other.body["id"].as_str().ok_or("an id")?.to_owned();
    let theirs = w
        .call(&t, "GET", &format!("{BASE}/{other_id}/tokens"), None, None)
        .await?;
    assert_eq!(theirs.body["items"], json!([]));
    let wrong = w
        .call(
            &t,
            "DELETE",
            &format!("{BASE}/{other_id}/tokens/{token_id}"),
            None,
            None,
        )
        .await?;
    assert_eq!(wrong.status, StatusCode::NOT_FOUND);
    for bad in [
        format!("{BASE}/{}/tokens", Uuid::new_v4()),
        format!("{BASE}/nope/tokens"),
    ] {
        let missing = w.call(&t, "GET", &bad, None, None).await?;
        assert_eq!(missing.status, StatusCode::NOT_FOUND, "{bad}");
    }

    // A read token ends nothing.
    let read = w.token(TokenScope::Read).await?;
    let refused = w
        .call(&read, "DELETE", &format!("{tokens}/{token_id}"), None, None)
        .await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);

    let ended = w
        .call(&t, "DELETE", &format!("{tokens}/{token_id}"), None, None)
        .await?;
    assert_eq!(ended.status, StatusCode::NO_CONTENT, "{}", ended.body);
    assert_eq!(
        w.records("token.delete").await?,
        [(Some(token_id.clone()), Some("ci".to_owned()))]
    );
    let after = w.call(&t, "GET", &tokens, None, None).await?;
    assert_eq!(after.body["items"], json!([]));
    let again = w
        .call(&t, "DELETE", &format!("{tokens}/{token_id}"), None, None)
        .await?;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn a_deactivated_service_principal_gets_no_token() -> TestResult {
    let w = World::new().await?;
    let t = w.token(TokenScope::Write).await?;
    let console = w.session().await?;
    let made = w
        .call(&t, "POST", BASE, None, Some(json!({"name": "bot"})))
        .await?;
    let id = made.body["id"].as_str().ok_or("an id")?.to_owned();
    let off = w
        .call(&t, "POST", &format!("{BASE}/{id}:deactivate"), None, None)
        .await?;
    assert_eq!(off.status, StatusCode::OK);
    let refused = w
        .call(
            &console,
            "POST",
            &format!("{BASE}/{id}/tokens"),
            None,
            Some(json!({"name": "ci"})),
        )
        .await?;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(class(&refused.body), Some(PRINCIPAL_DEACTIVATED));
    assert!(w.records("token.create").await?.is_empty());
    assert_eq!(w.failed("token.create").await?, 1);
    let missing = w
        .call(
            &console,
            "POST",
            &format!("{BASE}/{}/tokens", Uuid::new_v4()),
            None,
            Some(json!({"name": "ci"})),
        )
        .await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    Ok(())
}
