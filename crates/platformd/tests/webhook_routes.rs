// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The webhook routes as `platformd` serves them (`api.md` section 8a): the answers, the address and owner rules,
//! pause and resume, the delivery list, and what each change leaves in the audit log.

use std::collections::HashMap;
use std::error::Error;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteTable};
use krishiv_platform_outbound::resolve::{Resolve, ResolveFuture};
use krishiv_platform_outbound::{Egress, Rules};
use krishiv_platform_secrets::file_root::create_root_key_file;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{
    PersonId, PlatformId, Secret, ServicePrincipalId, WebhookId, WorkspaceId,
};
use platformd::root_key::{RootKeyFiles, RootKeys};
use platformd::webhook_routes::{
    MintFuture, MintSecrets, Minted, NoSecrets, Webhooks, entries, mount,
};
use platformd::webhook_secrets::RootSigning;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const SHOWN: &str = "whsec_test";

#[derive(Debug)]
struct Fixed(HashMap<&'static str, IpAddr>);

impl Resolve for Fixed {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a> {
        let found = self.0.get(host).map(|ip| vec![SocketAddr::new(*ip, port)]);
        Box::pin(async move {
            found.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown name"))
        })
    }
}

#[derive(Debug)]
struct Made;

impl MintSecrets for Made {
    fn mint(&self, _: Uuid, _: Uuid, id: Uuid) -> MintFuture<'_> {
        Box::pin(async move {
            Ok(Minted {
                sealed: id.as_bytes().to_vec(),
                org_key_version: 1,
                generation: 1,
                shown: Secret::new(SHOWN),
            })
        })
    }
}

/// A workspace with an admin, a plain member and a person who is not in it.
struct World {
    db: Arc<TestDb>,
    org: Uuid,
    ws: Uuid,
    admin: Uuid,
    member: Uuid,
    outsider: Uuid,
    secrets: Arc<dyn MintSecrets>,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let [org, ws, admin, member, outsider] = std::array::from_fn(|_| Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(ws.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'a', 'a', $2::text, 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    for (id, name) in [(admin, "admin"), (member, "member"), (outsider, "outsider")] {
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $3, $3, $3 || '@example.com', $3 || '@example.com')",
        )
        .bind(org)
        .bind(id)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    for id in [admin, member] {
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         VALUES ($1, $2, $3, 'admin', $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(World {
        db: Arc::new(db),
        org,
        ws,
        admin,
        member,
        outsider,
        secrets: Arc::new(Made),
    })
}

/// The status, the `ETag` and the body (`Null` when empty).
struct Answered {
    status: StatusCode,
    etag: Option<String>,
    body: Value,
}

impl World {
    fn app(&self, who: Uuid) -> Result<Router, Box<dyn Error>> {
        let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
        let ip = |text: &str| text.parse::<IpAddr>();
        let resolver = Fixed(HashMap::from([
            ("hooks.example.com", ip("93.184.216.34")?),
            ("named.internal", ip("10.0.0.5")?),
            ("inner.example.com", ip("10.0.0.6")?),
        ]));
        let egress = Egress {
            allow_private_hosts: vec!["named.internal".to_owned()],
            ..Egress::default()
        };
        let webhooks = Webhooks::new(
            self.db.store.clone(),
            Rules {
                egress,
                allow_http: false,
            },
            Arc::new(resolver),
            Arc::clone(&self.secrets),
        );
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(RoleCheck::new(self.db.store.clone())))
            .authenticate(Extension(Caller {
                org_id: self.org,
                principal_id: who,
            }));
        Ok(mount(router)?.finish(webhooks, FrameConfig::default())?)
    }

    async fn call(
        &self,
        who: Uuid,
        method: &str,
        path: &str,
        if_match: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answered, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/w/{ws}/{path}"));
        if let Some(tag) = if_match {
            request = request.header("if-match", tag);
        }
        let body = match body {
            Some(b) => {
                request = request.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let response = self.app(who)?.oneshot(request.body(body)?).await?;
        let status = response.status();
        let etag = response
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok(Answered { status, etag, body })
    }

    /// A service principal or agent that is an admin of the workspace.
    async fn machine(&self, kind: &str, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, $3, $4, $4)",
        )
        .bind(self.org)
        .bind(id)
        .bind(kind)
        .bind(name)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        for statement in [
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, 'admin', $4)",
        ] {
            sqlx::query(statement)
                .bind(self.org)
                .bind(self.ws)
                .bind(id)
                .bind(self.admin)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(id)
    }

    /// A second workspace of the organization, with the same admin.
    async fn other_workspace(&self) -> Result<World, Box<dyn Error>> {
        let ws = Uuid::new_v4();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(ws.to_string())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'b', 'b', $2::text, 'local')",
        )
        .bind(self.org)
        .bind(ws)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = self.db.store.workspace(self.org, ws).await?;
        for statement in [
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             VALUES ($1, $2, $3, 'admin', $3)",
        ] {
            sqlx::query(statement)
                .bind(self.org)
                .bind(ws)
                .bind(self.admin)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(World {
            db: Arc::clone(&self.db),
            org: self.org,
            ws,
            admin: self.admin,
            member: self.member,
            outsider: self.outsider,
            secrets: Arc::clone(&self.secrets),
        })
    }

    async fn create(&self, name: &str, url: &str) -> Result<Answered, Box<dyn Error>> {
        let body = json!({"name": name, "url": url, "events": ["compute.state", "object.altered"]});
        self.call(self.admin, "POST", "webhooks", None, Some(body))
            .await
    }

    /// The id of a new webhook.
    async fn made(&self, name: &str) -> Result<String, Box<dyn Error>> {
        let answered = self.create(name, "https://hooks.example.com/in").await?;
        assert_eq!(answered.status, StatusCode::CREATED, "{}", answered.body);
        Ok(answered.body["id"].as_str().ok_or("no id")?.to_owned())
    }

    async fn patch(&self, id: &str, body: Value) -> Result<Answered, Box<dyn Error>> {
        self.call(
            self.admin,
            "PATCH",
            &format!("webhooks/{id}"),
            None,
            Some(body),
        )
        .await
    }

    /// The records of webhook actions, oldest first: `(action, outcome, changes)`.
    async fn records(&self) -> Result<Vec<(String, String, String)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_as(
            "SELECT action, outcome, coalesce(changes::text, '') FROM audit_records \
             WHERE action LIKE 'webhook.%' ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?)
    }

    async fn sql(&self, statement: &'static str, id: &str) -> TestResult {
        let id = id.parse::<WebhookId>()?.as_uuid();
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(statement).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

#[tokio::test]
async fn a_webhook_is_made_read_and_listed_and_its_secret_is_shown_once() -> TestResult {
    let w = world().await?;
    let made = w.create("orders", "https://hooks.example.com/in").await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    assert_eq!(made.body["signing_secret"], SHOWN);
    assert_eq!(made.body["state"], "active");
    assert_eq!(made.body["owner"], PersonId::from_uuid(w.admin).to_string());
    assert_eq!(made.etag.as_deref(), Some("\"1\""));
    let id = made.body["id"].as_str().ok_or("no id")?;
    w.made("audit").await?;

    let read = w
        .call(w.admin, "GET", &format!("webhooks/{id}"), None, None)
        .await?;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["name"], "orders");
    assert!(read.body.get("signing_secret").is_none(), "{}", read.body);

    let first = w
        .call(w.admin, "GET", "webhooks?page_size=1", None, None)
        .await?;
    assert_eq!(first.body["items"][0]["name"], "audit", "{}", first.body);
    let token = first.body["next_page_token"].as_str().ok_or("no token")?;
    let second = w
        .call(
            w.admin,
            "GET",
            &format!("webhooks?page_size=1&page_token={token}"),
            None,
            None,
        )
        .await?;
    assert_eq!(second.body["items"][0]["name"], "orders", "{}", second.body);
    assert!(second.body["next_page_token"].is_null(), "{}", second.body);

    let records = w.records().await?;
    assert_eq!(records.len(), 2, "{records:?}");
    let (action, outcome, changes) = &records[0];
    assert_eq!(
        (action.as_str(), outcome.as_str()),
        ("webhook.create", "allowed")
    );
    assert!(changes.contains("orders"), "{changes}");
    assert!(!changes.contains("hooks.example.com"), "{changes}");
    assert!(!changes.contains(SHOWN), "{changes}");
    Ok(())
}

#[tokio::test]
async fn a_create_is_refused_for_a_bad_name_address_or_event_type_and_leaves_a_record() -> TestResult
{
    let w = world().await?;
    for url in [
        "http://hooks.example.com/in",
        "https://user:pw@hooks.example.com/in",
        "https://inner.example.com/in",
        "https://127.0.0.1/in",
        "https://nowhere.example.com/in",
        "not a url",
        "HTTPS://hooks.example.com/in",
        " https://hooks.example.com/in",
        "https://@hooks.example.com/in",
        "https:hooks.example.com/in",
        "https://hooks.example.com/i\u{0}n",
    ] {
        let answered = w.create("orders", url).await?;
        assert_eq!(
            answered.status,
            StatusCode::BAD_REQUEST,
            "{url} {}",
            answered.body
        );
    }
    let named = w.create("named", "http://named.internal/in").await?;
    assert_eq!(named.status, StatusCode::CREATED, "{}", named.body);

    for (name, events) in [
        ("1st", json!(["compute.state"])),
        ("orders", json!([])),
        ("orders", json!(["compute"])),
        ("orders", json!(["Compute.State"])),
        ("orders", json!(["compute.state", "onboarding.changed"])),
    ] {
        let body = json!({"name": name, "url": "https://hooks.example.com/in", "events": events});
        let answered = w
            .call(w.admin, "POST", "webhooks", None, Some(body))
            .await?;
        assert_eq!(
            answered.status,
            StatusCode::BAD_REQUEST,
            "{}",
            answered.body
        );
    }
    let nul =
        json!({"name": "a\u{0}b", "url": "https://hooks.example.com/in", "events": ["a\u{0}.b"]});
    let answered = w.call(w.admin, "POST", "webhooks", None, Some(nul)).await?;
    assert_eq!(
        answered.status,
        StatusCode::BAD_REQUEST,
        "{}",
        answered.body
    );
    let taken = w.create("NAMED", "https://hooks.example.com/in").await?;
    assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);
    let records = w.records().await?;
    let failed = records.iter().filter(|r| r.1 == "failed").count();
    assert_eq!(failed, 18, "{records:?}");
    Ok(())
}

#[tokio::test]
async fn without_a_root_key_a_create_is_503_and_stores_nothing() -> TestResult {
    let mut w = world().await?;
    w.secrets = Arc::new(NoSecrets);
    let answered = w.create("orders", "https://hooks.example.com/in").await?;
    assert_eq!(
        answered.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        answered.body
    );
    let listed = w.call(w.admin, "GET", "webhooks", None, None).await?;
    assert_eq!(listed.body["items"], json!([]));
    Ok(())
}

#[tokio::test]
async fn a_real_secret_is_in_the_create_s_answer_and_nowhere_else() -> TestResult {
    let mut w = world().await?;
    let dir = tempfile::tempdir()?;
    let current = dir.path().join("root.key");
    create_root_key_file(&current)?;
    let files = RootKeyFiles {
        current,
        old: Vec::new(),
    };
    let keys = RootKeys::new(w.db.store.clone(), files, Arc::new(Metrics::new()));
    w.secrets = Arc::new(RootSigning(Arc::new(keys)));
    let made = w.create("orders", "https://hooks.example.com/in").await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let secret = made.body["signing_secret"].as_str().ok_or("no secret")?;
    assert!(secret.starts_with("whsec_"));
    let id = made.body["id"].as_str().ok_or("no id")?;

    for path in ["webhooks".to_owned(), format!("webhooks/{id}")] {
        let read = w.call(w.admin, "GET", &path, None, None).await?;
        assert_eq!(read.status, StatusCode::OK);
        assert!(!read.body.to_string().contains(secret), "{path}");
        assert!(!read.body.to_string().contains("sealed"), "{path}");
    }
    let mut admin = w.db.connect_admin().await?;
    for (table, sql) in [
        (
            "webhook_endpoints",
            "SELECT count(*) FROM webhook_endpoints t \
             WHERE t::text LIKE '%' || $1 || '%' OR position(convert_to($1, 'UTF8') IN signing_sealed) > 0",
        ),
        (
            "audit_records",
            "SELECT count(*) FROM audit_records t WHERE t::text LIKE '%' || $1 || '%'",
        ),
        (
            "outbox",
            "SELECT count(*) FROM outbox t WHERE t::text LIKE '%' || $1 || '%'",
        ),
    ] {
        let found: i64 = sqlx::query_scalar(sql)
            .bind(secret)
            .fetch_one(&mut admin)
            .await?;
        assert_eq!(found, 0, "{table}");
    }
    Ok(())
}

#[tokio::test]
async fn a_member_who_is_not_an_admin_is_refused_every_route() -> TestResult {
    let w = world().await?;
    let id = w.made("orders").await?;
    let new = json!({"name": "x", "url": "https://hooks.example.com/in", "events": ["a.b"]});
    for (method, path, body) in [
        ("GET", "webhooks".to_owned(), None),
        ("POST", "webhooks".to_owned(), Some(new)),
        ("GET", format!("webhooks/{id}"), None),
        (
            "PATCH",
            format!("webhooks/{id}"),
            Some(json!({"state": "paused"})),
        ),
        ("DELETE", format!("webhooks/{id}"), None),
        ("GET", format!("webhooks/{id}/deliveries"), None),
    ] {
        let answered = w.call(w.member, method, &path, None, body).await?;
        assert_eq!(
            answered.status,
            StatusCode::FORBIDDEN,
            "{method} {path} {}",
            answered.body
        );
    }
    let read = w
        .call(w.admin, "GET", &format!("webhooks/{id}"), None, None)
        .await?;
    assert_eq!(read.body["version"], 1, "{}", read.body);
    Ok(())
}

#[tokio::test]
async fn a_change_pauses_resumes_renames_and_keeps_to_the_version_it_names() -> TestResult {
    let w = world().await?;
    let id = w.made("orders").await?;
    w.made("audit").await?;
    w.sql(
        "UPDATE webhook_endpoints SET failing_since = now() WHERE id = $1",
        &id,
    )
    .await?;

    let paused = w.patch(&id, json!({"state": "paused"})).await?;
    assert_eq!(paused.status, StatusCode::OK, "{}", paused.body);
    assert_eq!(paused.body["state"], "paused");
    assert_eq!(paused.etag.as_deref(), Some("\"2\""));
    let resumed = w.patch(&id, json!({"state": "active"})).await?;
    assert_eq!(resumed.body["state"], "active", "{}", resumed.body);

    // A stopped endpoint loses its reason when it is resumed.
    w.sql(
        "UPDATE webhook_endpoints SET state = 'failing', state_reason = 'retries_exhausted' WHERE id = $1",
        &id,
    )
    .await?;
    let resumed = w.patch(&id, json!({"state": "active"})).await?;
    assert!(resumed.body["state_reason"].is_null(), "{}", resumed.body);

    let stale = w
        .call(
            w.admin,
            "PATCH",
            &format!("webhooks/{id}"),
            Some("\"1\""),
            Some(json!({"name": "late"})),
        )
        .await?;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );

    let renamed = w
        .patch(
            &id,
            json!({"name": "Orders", "url": "https://hooks.example.com/two", "events": ["b.c", "a.b", "b.c"]}),
        )
        .await?;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(renamed.body["events"], json!(["a.b", "b.c"]));
    let version = renamed.body["version"].clone();
    let same = w.patch(&id, json!({"name": "Orders"})).await?;
    assert_eq!(same.body["version"], version, "{}", same.body);

    let taken = w.patch(&id, json!({"name": "audit"})).await?;
    assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);
    for body in [
        json!({"state": "failing"}),
        json!({"url": "https://inner.example.com/"}),
        json!({"events": []}),
        json!({"name": "a b"}),
    ] {
        let refused = w.patch(&id, body).await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    }
    let updates: Vec<_> = w
        .records()
        .await?
        .into_iter()
        .filter(|r| r.0 == "webhook.update")
        .collect();
    assert_eq!(
        updates.iter().filter(|r| r.1 == "allowed").count(),
        4,
        "{updates:?}"
    );
    assert_eq!(
        updates.iter().filter(|r| r.1 == "failed").count(),
        6,
        "{updates:?}"
    );
    Ok(())
}

#[tokio::test]
async fn the_owner_is_changed_to_a_member_only() -> TestResult {
    let w = world().await?;
    let id = w.made("orders").await?;
    let of = |id: Uuid| PersonId::from_uuid(id).to_string();
    for owner in [of(w.outsider), of(Uuid::new_v4()), "nobody".to_owned()] {
        let refused = w.patch(&id, json!({"owner": owner})).await?;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    }
    let changed = w.patch(&id, json!({"owner": of(w.member)})).await?;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(changed.body["owner"], of(w.member));
    let records = w.records().await?;
    let last = records.last().ok_or("no record")?;
    assert!(
        last.2.contains(&of(w.admin)) && last.2.contains(&of(w.member)),
        "{last:?}"
    );
    Ok(())
}

/// A person who is in the workspace through a team is a member of it, for as long as the team is active.
#[tokio::test]
async fn the_owner_may_be_a_member_through_a_team() -> TestResult {
    let w = world().await?;
    let id = w.made("orders").await?;
    let team = w.machine("team", "analysts").await?;
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)")
        .bind(w.org)
        .bind(team)
        .bind(w.outsider)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let owner = PersonId::from_uuid(w.outsider).to_string();
    for (state, status) in [
        ("deactivated", StatusCode::BAD_REQUEST),
        ("active", StatusCode::OK),
    ] {
        let mut tx = w.db.store.organization(w.org).await?;
        sqlx::query("UPDATE principals SET state = $2 WHERE id = $1")
            .bind(team)
            .bind(state)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let answered = w.patch(&id, json!({"owner": owner})).await?;
        assert_eq!(answered.status, status, "{state}: {}", answered.body);
    }
    Ok(())
}

#[tokio::test]
async fn the_address_is_stored_in_one_spelling() -> TestResult {
    let w = world().await?;
    let made = w.create("orders", "https://HOOKS.example.com:443").await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    assert_eq!(made.body["url"], "https://hooks.example.com/");
    let id = made.body["id"].as_str().ok_or("no id")?;
    let same = w
        .patch(id, json!({"url": "https://Hooks.Example.com/"}))
        .await?;
    assert_eq!(same.status, StatusCode::OK, "{}", same.body);
    assert_eq!(same.etag.as_deref(), Some("\"1\""));
    Ok(())
}

#[tokio::test]
async fn a_service_principal_owns_a_webhook_it_made_or_was_given() -> TestResult {
    let w = world().await?;
    let robot = w.machine("service", "robot").await?;
    let agent = w.machine("agent", "helper").await?;
    let sp = |id: Uuid| ServicePrincipalId::from_uuid(id).to_string();
    let body = json!({"name": "by-robot", "url": "https://hooks.example.com/in", "events": ["compute.state"]});
    let made = w
        .call(robot, "POST", "webhooks", None, Some(body.clone()))
        .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    assert_eq!(made.body["owner"], sp(robot));
    let id = made.body["id"].as_str().ok_or("no id")?;
    // Its own answer is taken back.
    let kept = w
        .patch(id, json!({"owner": sp(robot), "state": "paused"}))
        .await?;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    assert_eq!(kept.body["owner"], sp(robot));
    // An agent holds `viewer` at most, so it neither makes a webhook nor is given one.
    let refused = w.call(agent, "POST", "webhooks", None, Some(body)).await?;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let id = w.made("orders").await?;
    let person = PersonId::from_uuid(robot).to_string();
    let refused = w.patch(&id, json!({"owner": person})).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    let refused = w.patch(&id, json!({"owner": sp(agent)})).await?;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    let given = w.patch(&id, json!({"owner": sp(robot)})).await?;
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    assert_eq!(given.body["owner"], sp(robot));
    Ok(())
}

#[tokio::test]
async fn another_workspace_does_not_reach_a_webhook() -> TestResult {
    let w = world().await?;
    let id = w.made("orders").await?;
    let other = w.other_workspace().await?;
    let listed = other.call(w.admin, "GET", "webhooks", None, None).await?;
    assert_eq!(listed.body["items"], json!([]), "{}", listed.body);
    for (method, path, body) in [
        ("GET", format!("webhooks/{id}"), None),
        ("GET", format!("webhooks/{id}/deliveries"), None),
        (
            "PATCH",
            format!("webhooks/{id}"),
            Some(json!({"state": "paused"})),
        ),
        ("DELETE", format!("webhooks/{id}"), None),
    ] {
        let answered = other.call(w.admin, method, &path, None, body).await?;
        assert_eq!(answered.status, StatusCode::NOT_FOUND, "{method} {path}");
    }
    Ok(())
}

#[tokio::test]
async fn deliveries_are_listed_newest_first_and_go_with_their_webhook() -> TestResult {
    let w = world().await?;
    let id = w.made("orders").await?;
    let other = w.made("audit").await?;
    w.sql(
        "INSERT INTO webhook_deliveries (org_id, workspace_id, endpoint_id, event_id, attempt, status, \
                                         duration_ms, at) \
         SELECT org_id, workspace_id, id, gen_random_uuid(), n, CASE WHEN n < 3 THEN 500 END, n * 10, \
                now() - make_interval(secs => 100 - n) \
         FROM webhook_endpoints, generate_series(1, 3) AS n WHERE id = $1",
        &id,
    )
    .await?;

    let path = format!("webhooks/{id}/deliveries");
    let first = w
        .call(w.admin, "GET", &format!("{path}?page_size=2"), None, None)
        .await?;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(first.body["items"][0]["attempt"], 3, "{}", first.body);
    assert!(first.body["items"][0]["status"].is_null());
    assert_eq!(first.body["items"][1]["status"], 500);
    let token = first.body["next_page_token"].as_str().ok_or("no token")?;
    let second = w
        .call(
            w.admin,
            "GET",
            &format!("{path}?page_size=2&page_token={token}"),
            None,
            None,
        )
        .await?;
    assert_eq!(second.body["items"][0]["attempt"], 1, "{}", second.body);
    assert!(second.body["next_page_token"].is_null());
    let none = w
        .call(
            w.admin,
            "GET",
            &format!("webhooks/{other}/deliveries"),
            None,
            None,
        )
        .await?;
    assert_eq!(none.body["items"], json!([]));

    let stale = w
        .call(
            w.admin,
            "DELETE",
            &format!("webhooks/{id}"),
            Some("\"9\""),
            None,
        )
        .await?;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );
    let gone = w
        .call(w.admin, "DELETE", &format!("webhooks/{id}"), None, None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    for (method, path) in [
        ("GET", format!("webhooks/{id}")),
        ("DELETE", format!("webhooks/{id}")),
        ("PATCH", format!("webhooks/{id}")),
        ("GET", path),
        ("GET", "webhooks/nothing".to_owned()),
    ] {
        let body = (method == "PATCH").then(|| json!({}));
        let answered = w.call(w.admin, method, &path, None, body).await?;
        assert_eq!(
            answered.status,
            StatusCode::NOT_FOUND,
            "{method} {path} {}",
            answered.body
        );
    }
    Ok(())
}
