// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The network allowlist's routes (`router.md` §10) through the API frame, against a migrated Postgres: the default
//! before the first save, a save with its version, router rows and audit record, every refusal, and `:test`.

use std::collections::HashSet;
use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::compute_api::{
    self, ComputeAccess, ComputeApi, ComputePrincipal, ComputeRules, Privilege,
};
use krishiv_platform_computes::router_table;
use krishiv_platform_computes::settings::{IdleRange, WorkspaceDefaults};
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_computes::start::Outside;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{ApiError, PersonId, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;
type Answer = (StatusCode, HeaderMap, Value);

/// Lets through a route that asks `manage` on the workspace, and no other.
struct ManagesWorkspace;

impl AccessCheck for ManagesWorkspace {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async move {
            if (verb, resource_kind) == ("manage", "workspace") {
                Ok(())
            } else {
                Err(ApiError::permission_denied("no", json!([])))
            }
        })
    }
}

/// The allowlist's routes ask nothing here.
struct Unasked;

impl ComputeAccess for Unasked {
    fn name_key(&self, name: &str) -> String {
        name.to_owned()
    }

    fn privileges<'a>(
        &'a self,
        _caller: &'a Caller,
        _workspace_id: Uuid,
        _compute_id: Uuid,
    ) -> BoxFuture<'a, Result<Vec<Privilege>, ApiError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn principal<'a>(
        &'a self,
        _org_id: Uuid,
        _principal_id: Uuid,
    ) -> BoxFuture<'a, Result<ComputePrincipal, ApiError>> {
        Box::pin(async { Err(ApiError::not_found()) })
    }

    fn agents<'a>(
        &'a self,
        _org_id: Uuid,
        _principals: &'a [Uuid],
    ) -> BoxFuture<'a, Result<HashSet<Uuid>, ApiError>> {
        Box::pin(async { Ok(HashSet::new()) })
    }

    fn outside<'a>(&'a self, _caller: &'a Caller) -> BoxFuture<'a, Result<Outside, ApiError>> {
        Box::pin(async { Err(ApiError::not_found()) })
    }
}

struct World {
    db: TestDb,
    caller: Caller,
    ws: Uuid,
    app: Router,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'wslabel')")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', 'wslabel', 'local')",
        )
        .bind(org)
        .bind(ws)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let caller = Caller {
            org_id: org,
            principal_id: Uuid::new_v4(),
        };
        let api = ComputeApi::new(
            db.store.clone(),
            Arc::new(Unasked),
            ComputeRules {
                sizes: SizeList::open_default(),
                idle: IdleRange::up_to(86_400)?,
                idle_defaults: WorkspaceDefaults::default(),
                engines: None,
                backends: vec!["local".to_owned()],
                spark_version: "4.1".to_owned(),
                label: String::new,
                admission: Admission::default(),
            },
        );
        let table = RouteTable::new(compute_api::entries())
            .map_err(|p| format!("the table is valid: {p:?}"))?;
        let authenticate = move |mut request: Request, next: Next| async move {
            request.extensions_mut().insert(caller);
            let answer: Response = next.run(request).await;
            answer
        };
        let app = compute_api::mount(
            ApiRouter::<ComputeApi>::new(table, Listener::Public)
                .authenticate(axum::middleware::from_fn(authenticate))
                .access(Arc::new(ManagesWorkspace))
                .idempotency(Idempotency::new(db.store.clone(), Arc::new(SystemClock))),
        )?
        .finish(api, FrameConfig::default())?;
        Ok(Self {
            db,
            caller,
            ws,
            app,
        })
    }

    async fn call(
        &self,
        method: &str,
        action: &str,
        if_match: Option<&str>,
        body: Option<Value>,
    ) -> Result<Answer, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.ws);
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/w/{ws}/network/allowlist{action}"))
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(tag) = if_match {
            request = request.header(header::IF_MATCH, tag);
        }
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        let response = self.app.clone().oneshot(request.body(body)?).await?;
        let (status, headers) = (response.status(), response.headers().clone());
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok((status, headers, serde_json::from_slice(&bytes)?))
    }

    async fn put(&self, if_match: Option<&str>, body: Value) -> Result<Answer, Box<dyn Error>> {
        self.call("PUT", "", if_match, Some(body)).await
    }

    /// A compute with its router rows written.
    async fn compute_with_rows(&self) -> TestResult {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.workspace(self.caller.org_id, self.ws).await?;
        sqlx::query(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
             backend, spark_version, owner_principal, created_by) \
             VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', \
             '4.1', $4, $4)",
        )
        .bind(self.caller.org_id)
        .bind(self.ws)
        .bind(id)
        .bind(self.caller.principal_id)
        .execute(&mut *tx)
        .await?;
        let key = ComputeKey {
            org_id: self.caller.org_id,
            workspace_id: self.ws,
            compute_id: id,
        };
        router_table::publish(&mut tx, &key).await?;
        tx.commit().await?;
        Ok(())
    }

    /// `allowlist_ref` of every router row of the workspace.
    async fn router_refs(&self) -> Result<Vec<Value>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.caller.org_id, self.ws).await?;
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT (content->'allowlist_ref')::text FROM router_rows")
                .fetch_all(&mut *tx)
                .await?;
        rows.iter().map(|r| Ok(serde_json::from_str(r)?)).collect()
    }

    /// Every audit record of a save, oldest first.
    async fn records(&self) -> Result<Vec<Value>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.caller.org_id, self.ws).await?;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT jsonb_build_object('principal', principal_id, 'object', object_id, 'outcome', outcome, \
             'changes', changes, 'details', details)::text FROM audit_records \
             WHERE action = 'network.allowlist.update' ORDER BY at",
        )
        .fetch_all(&mut *tx)
        .await?;
        rows.iter().map(|r| Ok(serde_json::from_str(r)?)).collect()
    }
}

fn tag(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::ETAG).and_then(|v| v.to_str().ok())
}

fn change(field: &str, before: Option<&str>, after: Option<&str>) -> Value {
    json!({"field": field, "before": before, "after": after})
}

#[tokio::test]
async fn a_save_answers_the_list_reaches_the_router_and_is_audited() -> TestResult {
    let w = World::new().await?;
    w.compute_with_rows().await?;
    let (status, headers, body) = w.call("GET", "", None, None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(tag(&headers), Some("\"0\""));
    assert_eq!(body, json!({"mode": "off", "entries": [], "version": 0}));
    assert_eq!(
        w.router_refs().await?,
        [Value::Null, Value::Null, Value::Null]
    );

    let list = json!({"mode": "allowlist", "entries": [
        {"cidr": "2001:db8::/32"}, {"cidr": "203.0.113.7", "label": "office"},
    ]});
    let (status, headers, saved) = w.put(Some("\"0\""), list.clone()).await?;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(tag(&headers), Some("\"1\""));
    assert_eq!(
        saved,
        json!({"mode": "allowlist", "version": 1, "entries": [
            {"cidr": "203.0.113.7/32", "label": "office"}, {"cidr": "2001:db8::/32", "label": ""},
        ]})
    );
    assert_eq!(w.call("GET", "", None, None).await?.2, saved);
    let refs = w.router_refs().await?;
    assert_eq!(refs.len(), 3);
    for r in &refs {
        assert_eq!(r["version"], 1);
        assert_eq!(r["mode"], "allowlist");
        assert_eq!(r["cidrs"], json!(["203.0.113.7/32", "2001:db8::/32"]));
    }

    // The same list again writes nothing.
    let (status, _, again) = w.put(None, list).await?;
    assert_eq!((status, again), (StatusCode::OK, saved));
    assert_eq!(w.records().await?.len(), 1);

    let relabelled = json!({"mode": "off", "entries": [{"cidr": "203.0.113.7/32", "label": "hq"}]});
    assert_eq!(w.put(Some("\"1\""), relabelled).await?.2["version"], 2);
    let record = |version: &str, changes: Value| {
        json!({
            "principal": PersonId::from_uuid(w.caller.principal_id).to_string(),
            "object": WorkspaceId::from_uuid(w.ws).to_string(),
            "outcome": "allowed",
            "changes": changes,
            "details": {"version": version},
        })
    };
    let first = json!([
        change("mode", Some("off"), Some("allowlist")),
        change("entries", None, Some("203.0.113.7/32 office")),
        change("entries", None, Some("2001:db8::/32")),
    ]);
    let second = json!([
        change("mode", Some("allowlist"), Some("off")),
        change(
            "entries",
            Some("203.0.113.7/32 office"),
            Some("203.0.113.7/32 hq")
        ),
        change("entries", Some("2001:db8::/32"), None),
    ]);
    assert_eq!(
        w.records().await?,
        [record("1", first), record("2", second)]
    );
    Ok(())
}

#[tokio::test]
async fn a_bad_list_names_every_bad_entry_and_writes_nothing() -> TestResult {
    let w = World::new().await?;
    let long = "x".repeat(101);
    let list = json!({"mode": "allowlist", "entries": [
        {"cidr": "10.0.0.0/8"}, {"cidr": "10.1.2.3/8"}, {"cidr": "10.0.0.0/8"}, {"cidr": "office"},
        {"cidr": "11.0.0.0/8", "label": long}, {"cidr": "12.0.0.0/8", "label": "a\u{0}b"},
    ]});
    let (status, _, body) = w.put(None, list).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["class"],
        compute_api::KRISHIV_NETWORK_ALLOWLIST_INVALID
    );
    let fields: Vec<_> = body["error"]["details"]
        .as_array()
        .ok_or("the problems")?
        .iter()
        .filter_map(|p| p["field"].as_str())
        .collect();
    assert_eq!(
        fields,
        [
            "entries[1].cidr",
            "entries[2].cidr",
            "entries[3].cidr",
            "entries[4].label",
            "entries[5].label"
        ]
    );

    let hosts = |n: usize| -> Vec<Value> {
        (0..n)
            .map(|i| json!({"cidr": format!("10.0.0.{i}")}))
            .collect()
    };
    let (status, _, body) = w
        .put(None, json!({"mode": "off", "entries": hosts(201)}))
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["class"],
        compute_api::KRISHIV_NETWORK_ALLOWLIST_INVALID
    );
    assert_eq!(w.call("GET", "", None, None).await?.2["version"], 0);
    assert!(w.records().await?.is_empty());

    let full = json!({"mode": "off", "entries": hosts(200)});
    assert_eq!(w.put(None, full).await?.0, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn an_empty_wall_needs_confirm_and_a_stale_version_is_412() -> TestResult {
    let w = World::new().await?;
    let (status, _, body) = w
        .put(None, json!({"mode": "allowlist", "entries": []}))
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["class"],
        compute_api::KRISHIV_NETWORK_ALLOWLIST_EMPTY_REFUSES_ALL
    );
    let confirmed = json!({"mode": "allowlist", "entries": [], "confirm": true});
    let (status, _, body) = w.put(Some("\"0\""), confirmed).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"mode": "allowlist", "entries": [], "version": 1})
    );

    let off = json!({"mode": "off", "entries": []});
    let (status, _, body) = w.put(Some("\"0\""), off.clone()).await?;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(
        body["error"]["class"],
        compute_api::KRISHIV_NETWORK_ALLOWLIST_VERSION_CONFLICT
    );
    assert_eq!(
        w.records().await?.len(),
        1,
        "a refused save is not a change"
    );
    assert_eq!(w.put(None, off).await?.2["version"], 2);
    Ok(())
}

#[tokio::test]
async fn the_test_answers_for_the_saved_list() -> TestResult {
    let w = World::new().await?;
    let ask = |address: &str| w.call("POST", ":test", None, Some(json!({"address": address})));
    let (status, _, body) = ask("198.51.100.1").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"address": "198.51.100.1", "allowed": true, "matched": null, "mode": "off", "version": 0})
    );
    let list = json!({"mode": "allowlist", "entries": [{"cidr": "203.0.113.0/24"}]});
    w.put(None, list).await?;
    assert_eq!(ask("198.51.100.1").await?.2["allowed"], false);
    // As the router reads it: an IPv4 address written as IPv6 is that IPv4 address.
    assert_eq!(
        ask("::ffff:203.0.113.9").await?.2,
        json!({"address": "203.0.113.9", "allowed": true, "matched": "203.0.113.0/24",
               "mode": "allowlist", "version": 1})
    );
    let (status, _, body) = ask("203.0.113.0/24").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["details"][0]["field"], "address");
    Ok(())
}
