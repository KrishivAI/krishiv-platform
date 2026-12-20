// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The alert rule API over HTTP on a real Postgres (OP-1 piece 5; `KRISHIV_PLATFORM_TEST_DATABASE_URL`): create,
//! read, list across pages, change and delete, each change recorded once with its fields; a change that changes
//! nothing keeps the version and records nothing; the answer's state follows the open events; a compute the caller
//! does not manage is hidden, and kept by a change that leaves it out; the refusals name their field; a pool of one
//! connection serves every route, the managed computes asked before the request's transaction.

use std::error::Error;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::openapi::{Surface, document};
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_records::alert_routes::{AlertRules, alert_rule_entries, mount_alert_rules};
use krishiv_platform_records::queries::{FixedManaged, ManagedComputes, ManagedFuture};
use krishiv_platform_store::roles::Role;
use krishiv_platform_store::{Store, StoreConfig};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode, PersonId, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Fixture {
    db: TestDb,
    caller: Caller,
    workspace: Uuid,
}

impl Fixture {
    fn base(&self) -> String {
        format!(
            "/api/v1/w/{}/alert-rules",
            WorkspaceId::from_uuid(self.workspace)
        )
    }

    /// The records of alert rule actions, oldest first: `(action, outcome, object name, changes)`.
    async fn records(&self) -> Result<Vec<(String, String, String, Value)>, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.caller.org_id, self.workspace)
            .await?;
        let rows: Vec<(String, String, Option<String>, Option<Value>)> = sqlx::query_as(
            "SELECT action, outcome, object_name, changes FROM audit_records \
             WHERE action LIKE 'alert_rule.%' ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(a, o, n, c)| (a, o, n.unwrap_or_default(), c.unwrap_or(Value::Null)))
            .collect())
    }
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let caller = Caller {
        org_id: Uuid::new_v4(),
        principal_id: Uuid::new_v4(),
    };
    let workspace = Uuid::new_v4();
    let mut tx = db.store.organization(caller.org_id).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(caller.org_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'p', 'p', 'p@example.com', 'p@example.com')",
    )
    .bind(caller.org_id)
    .bind(caller.principal_id)
    .execute(&mut *tx)
    .await?;
    let label = format!("l{}", &workspace.simple().to_string()[..12]);
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(caller.org_id)
    .bind(workspace)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Fixture {
        db,
        caller,
        workspace,
    })
}

/// Allows every request: the role check is the access module's, not under test here.
struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

fn app(f: &Fixture, caller: Option<Caller>, managed: &[String]) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(alert_rule_entries()).map_err(|p| format!("{p:?}"))?;
    let mut router = ApiRouter::new(table, Listener::Public).access(Arc::new(Allow));
    if let Some(c) = caller {
        router = router.authenticate(Extension(c));
    }
    let rules = AlertRules::new(f.db.store.clone(), Arc::new(FixedManaged(managed.to_vec())));
    Ok(mount_alert_rules(router, &rules)?.finish((), FrameConfig::default())?)
}

struct Answer {
    status: StatusCode,
    etag: Option<String>,
    location: Option<String>,
    body: Value,
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    if_match: Option<u64>,
    body: Option<Value>,
) -> Result<Answer, Box<dyn Error>> {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(v) = if_match {
        request = request.header(header::IF_MATCH, format!("\"{v}\""));
    }
    let request = match body {
        Some(b) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string()))?,
        None => request.body(Body::empty())?,
    };
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let text = |name| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let (etag, location) = (text(header::ETAG), text(header::LOCATION));
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok(Answer {
        status,
        etag,
        location,
        body,
    })
}

fn slow(name: &str) -> Value {
    json!({"name": name, "kind": "query_long", "params": {"seconds": 60}})
}

#[tokio::test]
async fn a_rule_is_made_read_changed_and_deleted_and_each_change_is_recorded() -> TestResult {
    let f = fixture().await?;
    let app = app(&f, Some(f.caller), &[])?;
    let base = f.base();

    let made = call(&app, "POST", &base, None, Some(slow("Slow queries"))).await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let id = made.body["id"].as_str().unwrap_or_default().to_owned();
    assert!(id.starts_with("alr_"), "{id}");
    assert_eq!(made.location, Some(format!("{base}/{id}")));
    assert_eq!(made.etag.as_deref(), Some("\"1\""));
    assert_eq!(made.body["state"], "ok");
    assert_eq!(made.body["enabled"], true);
    assert_eq!(made.body["for_seconds"], 0);
    assert_eq!(made.body["destinations"], json!([]));
    assert_eq!(
        made.body["created_by"],
        PersonId::from_uuid(f.caller.principal_id).to_string()
    );
    assert_eq!(made.body.get("params_hidden"), None);
    assert_eq!(made.body.get("last_fired_at"), None);

    let read = call(&app, "GET", &format!("{base}/{id}"), None, None).await?;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.body, made.body);

    // A change that changes nothing keeps the version and records nothing.
    let same = call(
        &app,
        "PATCH",
        &format!("{base}/{id}"),
        Some(1),
        Some(json!({"name": "Slow queries"})),
    )
    .await?;
    assert_eq!(same.status, StatusCode::OK, "{}", same.body);
    assert_eq!(same.body["version"], 1);

    let stale = call(
        &app,
        "PATCH",
        &format!("{base}/{id}"),
        Some(7),
        Some(json!({"enabled": false})),
    )
    .await?;
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );

    let off = call(
        &app,
        "PATCH",
        &format!("{base}/{id}"),
        Some(1),
        Some(json!({"enabled": false, "name": "Slow"})),
    )
    .await?;
    assert_eq!(off.status, StatusCode::OK, "{}", off.body);
    assert_eq!(off.etag.as_deref(), Some("\"2\""));
    assert_eq!(off.body["state"], "disabled");
    assert_eq!(off.body["name"], "Slow");

    let gone = call(&app, "DELETE", &format!("{base}/{id}"), Some(2), None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    let again = call(&app, "GET", &format!("{base}/{id}"), None, None).await?;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
    let twice = call(&app, "DELETE", &format!("{base}/{id}"), None, None).await?;
    assert_eq!(twice.status, StatusCode::NOT_FOUND);

    let records = f.records().await?;
    let successes: Vec<(&str, &str)> = records
        .iter()
        .filter(|(_, o, _, _)| o == "allowed")
        .map(|(a, _, n, _)| (a.as_str(), n.as_str()))
        .collect();
    assert_eq!(
        successes,
        [
            ("alert_rule.create", "Slow queries"),
            ("alert_rule.update", "Slow queries"),
            ("alert_rule.delete", "Slow"),
        ]
    );
    let created = &records[0].3;
    assert!(
        created.to_string().contains(r#"\"seconds\":60"#),
        "{created}"
    );
    let updated = records
        .iter()
        .find(|(a, o, _, _)| a == "alert_rule.update" && o == "allowed")
        .map(|r| r.3.to_string())
        .unwrap_or_default();
    assert!(
        updated.contains("enabled") && updated.contains("name"),
        "{updated}"
    );
    assert!(!updated.contains("params"), "{updated}");
    Ok(())
}

#[tokio::test]
async fn the_list_pages_by_id_and_shows_what_the_evaluator_wrote() -> TestResult {
    let f = fixture().await?;
    let app = app(&f, Some(f.caller), &[])?;
    let base = f.base();
    let mut ids = Vec::new();
    for n in 0..5 {
        let made = call(&app, "POST", &base, None, Some(slow(&format!("r{n}")))).await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        ids.push(made.body["id"].as_str().unwrap_or_default().to_owned());
    }
    ids.sort();

    let mut admin = f.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, subject_kind, \
         subject_id, figures) VALUES ($1, $2, $3, 'r', 'query_long', now(), 'workspace', 'w', '{}')",
    )
    .bind(f.caller.org_id)
    .bind(f.workspace)
    .bind(&ids[0])
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "UPDATE alert_rule_state SET last_fired_at = '2026-12-20T10:00:00Z' WHERE org_id = $1 AND rule_id = $2",
    )
    .bind(f.caller.org_id)
    .bind(&ids[0])
    .execute(&mut admin)
    .await?;

    let mut seen = Vec::new();
    let mut uri = format!("{base}?page_size=2");
    for _ in 0..5 {
        let page = call(&app, "GET", &uri, None, None).await?;
        assert_eq!(page.status, StatusCode::OK, "{}", page.body);
        for item in page.body["items"].as_array().cloned().unwrap_or_default() {
            seen.push(item);
        }
        match page.body["next_page_token"].as_str() {
            Some(t) => uri = format!("{base}?page_size=2&page_token={t}"),
            None => break,
        }
    }
    let seen_ids: Vec<&str> = seen.iter().filter_map(|i| i["id"].as_str()).collect();
    assert_eq!(seen_ids, ids.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(seen[0]["state"], "firing");
    assert_eq!(seen[0]["last_fired_at"], "2026-12-20T10:00:00Z");
    assert_eq!(seen[1]["state"], "ok");

    let bad = call(&app, "GET", &format!("{base}?page_token=nope"), None, None).await?;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.body);
    Ok(())
}

#[tokio::test]
async fn a_compute_the_caller_does_not_manage_is_hidden_and_kept() -> TestResult {
    let f = fixture().await?;
    let compute = Uuid::new_v4();
    let wire = ComputeId::from_uuid(compute).to_string();
    let manager = app(&f, Some(f.caller), &[compute.to_string()])?;
    let other = app(&f, Some(f.caller), &[])?;
    let base = f.base();
    let made = call(
        &manager,
        "POST",
        &base,
        None,
        Some(
            json!({"name": "c", "kind": "query_long", "params": {"seconds": 60, "compute": wire}}),
        ),
    )
    .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    assert_eq!(made.body["params"]["compute"], wire.as_str());
    let id = made.body["id"].as_str().unwrap_or_default().to_owned();

    let hidden = call(&other, "GET", &format!("{base}/{id}"), None, None).await?;
    assert_eq!(hidden.body["params"], json!({"seconds": 60}));
    assert_eq!(hidden.body["params_hidden"], json!(["compute"]));

    // A change without `params` keeps the hidden compute.
    let renamed = call(
        &other,
        "PATCH",
        &format!("{base}/{id}"),
        None,
        Some(json!({"name": "d"})),
    )
    .await?;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    let kept = call(&manager, "GET", &format!("{base}/{id}"), None, None).await?;
    assert_eq!(kept.body["params"]["compute"], wire.as_str());

    // So does a change that sends back the `params` it was shown, with a new threshold: the rule is not widened to
    // the whole workspace.
    let raised = call(
        &other,
        "PATCH",
        &format!("{base}/{id}"),
        None,
        Some(json!({"params": {"seconds": 90}})),
    )
    .await?;
    assert_eq!(raised.status, StatusCode::OK, "{}", raised.body);
    assert_eq!(raised.body["params"], json!({"seconds": 90}));
    assert_eq!(raised.body["params_hidden"], json!(["compute"]));
    let kept = call(&manager, "GET", &format!("{base}/{id}"), None, None).await?;
    assert_eq!(kept.body["params"], json!({"seconds": 90, "compute": wire}));

    // A caller who sees the compute may take it out.
    let widened = call(
        &manager,
        "PATCH",
        &format!("{base}/{id}"),
        None,
        Some(json!({"params": {"seconds": 90}})),
    )
    .await?;
    assert_eq!(widened.status, StatusCode::OK, "{}", widened.body);
    assert_eq!(widened.body["params"], json!({"seconds": 90}));
    assert!(
        widened.body.get("params_hidden").is_none(),
        "{}",
        widened.body
    );
    Ok(())
}

/// Answers no compute, after a transaction of its own on the store, as `platformd`'s `AdminManaged` does.
struct OpensItsOwn(Store);

impl ManagedComputes for OpensItsOwn {
    fn managed<'a>(&'a self, caller: &'a Caller, workspace: Uuid) -> ManagedFuture<'a> {
        Box::pin(async move {
            let tx = self
                .0
                .workspace(caller.org_id, workspace)
                .await
                .map_err(|e| ApiError::new(ErrorCode::Internal, e.to_string()))?;
            tx.rollback()
                .await
                .map_err(|e| ApiError::new(ErrorCode::Internal, e.to_string()))?;
            Ok(Vec::new())
        })
    }
}

#[tokio::test]
async fn a_pool_of_one_connection_serves_every_route() -> TestResult {
    let f = fixture().await?;
    let store = Store::connect_lazy(&StoreConfig {
        app: f.db.options(Role::App),
        cross_org: f.db.options(Role::CrossOrg),
        position: f.db.options(Role::Position),
        housekeeping: f.db.options(Role::Housekeeping),
        app_max_connections: 1,
        cross_org_max_connections: 1,
        acquire_timeout: std::time::Duration::from_secs(2),
    });
    let table = RouteTable::new(alert_rule_entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Allow))
        .authenticate(Extension(f.caller));
    let rules = AlertRules::new(store.clone(), Arc::new(OpensItsOwn(store)));
    let app = mount_alert_rules(router, &rules)?.finish((), FrameConfig::default())?;
    let base = f.base();
    let wire = ComputeId::from_uuid(Uuid::new_v4()).to_string();
    let made = call(
        &app,
        "POST",
        &base,
        None,
        Some(
            json!({"name": "c", "kind": "query_long", "params": {"seconds": 60, "compute": wire}}),
        ),
    )
    .await?;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    let one = format!("{base}/{}", made.body["id"].as_str().unwrap_or_default());
    for (method, uri, body) in [
        ("GET", base.as_str(), None),
        ("GET", one.as_str(), None),
        ("PATCH", one.as_str(), Some(json!({"name": "d"}))),
        ("DELETE", one.as_str(), None),
    ] {
        let answer = call(&app, method, uri, None, body).await?;
        assert!(
            answer.status.is_success(),
            "{method} {uri}: {} {}",
            answer.status,
            answer.body
        );
    }
    Ok(())
}

#[tokio::test]
async fn refusals_name_their_field() -> TestResult {
    let f = fixture().await?;
    let app = app(&f, Some(f.caller), &[])?;
    let base = f.base();
    for (body, field) in [
        (
            json!({"name": "", "kind": "query_long", "params": {"seconds": 60}}),
            "name",
        ),
        (json!({"name": "n", "kind": "nope"}), "kind"),
        (
            json!({"name": "n", "kind": "query_long", "params": {"seconds": 1}}),
            "params.seconds",
        ),
        (
            json!({"name": "n", "kind": "query_long", "params": {"seconds": 60}, "for_seconds": 5}),
            "for_seconds",
        ),
        (
            json!({"name": "n", "kind": "query_long", "params": {"seconds": 60}, "destinations": [{}]}),
            "destinations",
        ),
    ] {
        let refused = call(&app, "POST", &base, None, Some(body.clone())).await?;
        assert_eq!(
            refused.status,
            StatusCode::BAD_REQUEST,
            "{body}: {}",
            refused.body
        );
        assert_eq!(
            refused.body["error"]["details"][0]["field"], field,
            "{body}: {}",
            refused.body
        );
    }
    let unknown = call(
        &app,
        "POST",
        &base,
        None,
        Some(json!({"name": "n", "kind": "query_long", "x": 1})),
    )
    .await?;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST, "{}", unknown.body);
    let kind = call(
        &app,
        "PATCH",
        &format!("{base}/alr_0000000000000000000000000a"),
        None,
        Some(json!({"kind": "queue_wait"})),
    )
    .await?;
    assert_eq!(kind.status, StatusCode::BAD_REQUEST, "{}", kind.body);
    let not_an_id = call(&app, "GET", &format!("{base}/nope"), None, None).await?;
    assert_eq!(not_an_id.status, StatusCode::NOT_FOUND);
    let anonymous = self::app(&f, None, &[])?;
    let who = call(&anonymous, "GET", &base, None, None).await?;
    assert_eq!(who.status, StatusCode::UNAUTHORIZED);
    // Refused creates leave failure records without the refused fields.
    let records = f.records().await?;
    assert!(
        records
            .iter()
            .all(|(a, o, _, c)| a == "alert_rule.create" && o == "failed" && c.is_null()),
        "{records:?}"
    );
    Ok(())
}

#[test]
fn the_entries_make_a_public_document() -> Result<(), String> {
    let table = RouteTable::new(alert_rule_entries()).map_err(|p| format!("{p:?}"))?;
    let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    let rules = &doc["paths"]["/api/v1/w/{ws}/alert-rules"];
    assert!(rules["get"].is_object() && rules["post"].is_object());
    let rule = &doc["paths"]["/api/v1/w/{ws}/alert-rules/{rule}"];
    assert!(rule["get"].is_object() && rule["patch"].is_object() && rule["delete"].is_object());
    Ok(())
}
