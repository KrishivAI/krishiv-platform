// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The compute reads (CM-T11 slice 1a) through the API frame, against a migrated Postgres, with a fixed access
//! list: the list's order, page, filters and hidden rows; one compute by name with its `ETag` and `no-store`;
//! state, the router-off endpoints and the registered form; the schema's names. The actions (slice 1b):
//! `:start`, `:stop` and `:restart` answer their operation, the same one while it is in flight, at once
//! `succeeded` where the compute is there already; a refusal writes nothing. The create (slice 1c): `201` with
//! the compute and its `Location`, its defaults, each refusal's class.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::operation::Outcome;
use krishiv_platform_api::task_session::{OpenAnswer, TaskSession, TaskSessions as _};
use krishiv_platform_api::{
    ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable, page,
};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::claims::{self, ComputeKey};
use krishiv_platform_computes::compute_api::{
    self, AdminMember, ComputeAccess, ComputeApi, ComputePrincipal, ComputeRules, JobRefused,
    MOST_JOB_COMPUTES, MemberAdmin, NewJobCompute, Privilege, SetupCompute, Started,
};
use krishiv_platform_computes::engine::{EngineCatalog, Version};
use krishiv_platform_computes::operations::{self, EndAnswer};
use krishiv_platform_computes::refusal::{GateRefusal, StartRefusal};
use krishiv_platform_computes::resource_groups::{self, MemberGroups};
use krishiv_platform_computes::settings::{IdleRange, Limits, WorkspaceDefaults};
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_computes::start::{Outside, ask_stop};
use krishiv_platform_computes::statement_api::{
    ConnectEngine, ConnectSessions, KEEP_EVERY, RefusalRecord, RefusedAgain, RestsOn, RunDecision,
    StatementAccess,
};
use krishiv_platform_engine_client::{AdminClient, fake, proto};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{
    ApiError, ComputeId, OperationId, PersonId, PlatformId, ReportTokenId, WorkspaceId,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Lets every route through (the router's `use` on the workspace).
struct Open;

impl AccessCheck for Open {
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

/// Rights by compute: absent means `USE`, `RUN` and `MANAGE`. The start gate's outside causes: none.
struct Access(Mutex<HashMap<Uuid, Vec<Privilege>>>, Mutex<Outside>);

impl Default for Access {
    fn default() -> Self {
        Self(
            Mutex::default(),
            Mutex::new(Outside {
                plan: false,
                spending_cap: false,
                quota: false,
                org_certificate_issued: true,
                in_operations_workspace: false,
            }),
        )
    }
}

impl Access {
    fn set(&self, compute: Uuid, rights: Vec<Privilege>) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(compute, rights);
    }

    fn outside_now(&self) -> Outside {
        *self
            .1
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl ComputeAccess for Access {
    fn name_key(&self, name: &str) -> String {
        name.to_lowercase()
    }

    fn privileges<'a>(
        &'a self,
        _caller: &'a Caller,
        _workspace_id: Uuid,
        compute_id: Uuid,
    ) -> BoxFuture<'a, Result<Vec<Privilege>, ApiError>> {
        Box::pin(async move {
            Ok(self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&compute_id)
                .cloned()
                .unwrap_or_else(|| vec![Privilege::Manage, Privilege::Run, Privilege::Use]))
        })
    }

    /// Every principal but the one of the sessions' test, [`AGENT`], is a person.
    fn agents<'a>(
        &'a self,
        _org_id: Uuid,
        principals: &'a [Uuid],
    ) -> BoxFuture<'a, Result<HashSet<Uuid>, ApiError>> {
        Box::pin(async move { Ok(principals.iter().copied().filter(|p| *p == AGENT).collect()) })
    }

    fn outside<'a>(&'a self, _caller: &'a Caller) -> BoxFuture<'a, Result<Outside, ApiError>> {
        Box::pin(async move { Ok(self.outside_now()) })
    }

    fn principal<'a>(
        &'a self,
        _org_id: Uuid,
        principal_id: Uuid,
    ) -> BoxFuture<'a, Result<ComputePrincipal, ApiError>> {
        Box::pin(async move {
            Ok(ComputePrincipal {
                kind: "person".to_owned(),
                id: PersonId::from_uuid(principal_id).to_string(),
                name: "Asha".to_owned(),
            })
        })
    }
}

/// The one agent.
const AGENT: Uuid = Uuid::from_u128(0xa9e7);

/// The members' admin service, at one address; none until a test sets it.
#[derive(Default)]
struct Engine(Mutex<Option<String>>);

impl Engine {
    /// A fake engine that every member now answers with.
    async fn serve(&self) -> Result<fake::Fake, Box<dyn Error>> {
        let (fake, address) = fake::serve().await?;
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(address.to_string());
        Ok(fake)
    }

    fn address(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl MemberAdmin for Engine {
    fn client<'a>(&'a self, _member: &'a AdminMember) -> BoxFuture<'a, Option<AdminClient>> {
        Box::pin(async move { AdminClient::connect_lazy(&self.address()?, None).ok() })
    }

    fn trust_roots(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move { self.address().map(|_| "the roots".to_owned()) })
    }
}

fn label() -> String {
    let mut n = Uuid::new_v4().as_u128();
    (0..26)
        .map(|_| {
            let c = b"abcdefghijklmnopqrstuvwxyz234567"[usize::try_from(n % 32).unwrap_or(0)];
            n /= 32;
            char::from(c)
        })
        .collect()
}

fn rules() -> Result<ComputeRules, Box<dyn Error>> {
    Ok(ComputeRules {
        sizes: SizeList::open_default(),
        idle: IdleRange::up_to(86_400)?,
        idle_defaults: WorkspaceDefaults::default(),
        engines: None,
        backends: vec!["local".to_owned(), "registered".to_owned()],
        spark_version: "4.1".to_owned(),
        label,
        admission: Admission::default(),
    })
}

struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    principal: Uuid,
    access: Arc<Access>,
    engine: Arc<Engine>,
    app: Router,
    metrics: Arc<Metrics>,
}

fn header_id(request: &Request, name: &str) -> Option<Uuid> {
    request
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<Uuid>().ok())
}

async fn authenticate(mut request: Request, next: Next) -> Response {
    let org = header_id(&request, "x-test-org");
    let principal = header_id(&request, "x-test-principal");
    if let (Some(org_id), Some(principal_id)) = (org, principal) {
        request.extensions_mut().insert(Caller {
            org_id,
            principal_id,
        });
    }
    next.run(request).await
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        Self::with(rules()?).await
    }

    async fn with(rules: ComputeRules) -> Result<Self, Box<dyn Error>> {
        Self::without_tables(rules, None).await
    }

    /// On an install whose computes reach no managed tables, for the reason `why`.
    async fn without_tables(
        rules: ComputeRules,
        why: Option<&'static str>,
    ) -> Result<Self, Box<dyn Error>> {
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
        let access = Arc::new(Access::default());
        let engine = Arc::new(Engine::default());
        let mut api = ComputeApi::new(db.store.clone(), access.clone(), rules);
        api.engine = Some(Arc::clone(&engine) as Arc<dyn MemberAdmin>);
        api.managed_tables_reason = why;
        let metrics = Arc::clone(&api.metrics);
        let table = RouteTable::new(compute_api::entries())
            .map_err(|p| format!("the table is valid: {p:?}"))?;
        let app = compute_api::mount(
            ApiRouter::<ComputeApi>::new(table, Listener::Public)
                .authenticate(axum::middleware::from_fn(authenticate))
                .access(Arc::new(Open))
                .denials(Denials::new(db.store.clone(), Arc::new(SystemClock)))
                .idempotency(Idempotency::new(db.store.clone(), Arc::new(SystemClock))),
        )?
        .finish(api, FrameConfig::default())?;
        Ok(Self {
            db,
            org,
            ws,
            principal: Uuid::new_v4(),
            access,
            engine,
            app,
            metrics,
        })
    }

    fn base(&self) -> String {
        format!("/api/v1/w/{}/computes", WorkspaceId::from_uuid(self.ws))
    }

    /// Inserts a compute; `label` is its 26-character endpoint label.
    async fn compute(&self, name: &str, kind: &str, label: char) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
             backend, spark_version, idle_timeout, limits, owner_principal, created_by) \
             VALUES ($1, $2, $3, $4, lower($4), $5, $6, 'small', 'sql', 'local', '4.1', 600, \
             '{\"concurrency\": 4}', $7, $7)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(name)
        .bind(label.to_string().repeat(26))
        .bind(kind)
        .bind(self.principal)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO compute_claims (org_id, workspace_id, compute_id, due_at) VALUES ($1, $2, $3, now())",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// The column of confirmed limits.
    async fn confirmed(&self, id: Uuid) -> Result<Limits, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let text: String =
            sqlx::query_scalar("SELECT limits_confirmed::text FROM computes WHERE id = $1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        Ok(Limits::from_json(&serde_json::from_str(&text)?)?)
    }

    async fn exec(&self, sql: &str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(self.org)
            .bind(self.ws)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A running member that takes new sessions, idle since a fixed time.
    async fn running_member(&self, compute: Uuid, endpoints: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
             accepts_new, engine_version, client_endpoints, started_at, ready_at, idle_since) \
             VALUES ($1, $2, gen_random_uuid(), $3, 'small', 'running', 'start', true, '0.4.0', $4::text::jsonb, \
             '2026-12-08T10:00:00Z', '2026-12-08T10:00:05Z', '2026-12-08T10:30:00Z')",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(compute)
        .bind(endpoints)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The pass wrote every member on `engine_version` the compute's group document of now.
    async fn hold_limits(&self, compute: Uuid, engine_version: &str) -> TestResult {
        let key = ComputeKey {
            org_id: self.org,
            workspace_id: self.ws,
            compute_id: compute,
        };
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let (document, _) = resource_groups::compute_document(&mut tx, &key, Some(engine_version))
            .await?
            .ok_or("a local compute takes groups")?;
        let stamp = MemberGroups {
            limits_version: resource_groups::version(&document),
            document,
        }
        .stamp();
        sqlx::query(
            "UPDATE compute_members SET groups_version = $4 WHERE org_id = $1 AND workspace_id = $2 \
             AND compute_id = $3 AND engine_version = $5",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(compute)
        .bind(stamp)
        .bind(engine_version)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn get(
        &self,
        uri: &str,
        principal: Option<Uuid>,
        extra: Option<(&str, &str)>,
    ) -> Result<(StatusCode, HeaderMap, Value), Box<dyn Error>> {
        self.call("GET", uri, principal, extra).await
    }

    async fn post(&self, uri: &str) -> Result<(StatusCode, HeaderMap, Value), Box<dyn Error>> {
        self.call("POST", uri, Some(self.principal), None).await
    }

    async fn call(
        &self,
        method: &str,
        uri: &str,
        principal: Option<Uuid>,
        extra: Option<(&str, &str)>,
    ) -> Result<(StatusCode, HeaderMap, Value), Box<dyn Error>> {
        self.send(method, uri, principal, extra, None).await
    }

    /// `method` with a JSON body as the principal.
    async fn json(
        &self,
        method: &str,
        uri: &str,
        body: &Value,
        extra: Option<(&str, &str)>,
    ) -> Result<(StatusCode, HeaderMap, Value), Box<dyn Error>> {
        self.send(method, uri, Some(self.principal), extra, Some(body))
            .await
    }

    async fn send(
        &self,
        method: &str,
        uri: &str,
        principal: Option<Uuid>,
        extra: Option<(&str, &str)>,
        json: Option<&Value>,
    ) -> Result<(StatusCode, HeaderMap, Value), Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-test-org", self.org.to_string());
        if let Some(p) = principal {
            request = request.header("x-test-principal", p.to_string());
        }
        if let Some((name, value)) = extra {
            request = request.header(name, value);
        }
        let body = match json {
            Some(v) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(serde_json::to_vec(v)?)
            }
            None => Body::empty(),
        };
        let response = self.app.clone().oneshot(request.body(body)?).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok((
            status,
            headers,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    }

    async fn read(&self, uri: &str) -> Result<(StatusCode, HeaderMap, Value), Box<dyn Error>> {
        self.get(uri, Some(self.principal), None).await
    }
}

fn names(body: &Value) -> Vec<&str> {
    body["items"]
        .as_array()
        .map(|items| items.iter().filter_map(|c| c["name"].as_str()).collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn the_list_is_by_name_skips_hidden_computes_and_pages() -> TestResult {
    let w = World::new().await?;
    w.compute("beta", "shared", 'b').await?;
    let hidden = w.compute("alpha", "shared", 'a').await?;
    w.compute("delta", "job", 'd').await?;
    w.compute("Charlie", "shared", 'c').await?;
    w.access.set(hidden, vec![Privilege::Run]);

    let (status, headers, body) = w.read(&w.base()).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    // Byte order: upper case first; `alpha` lacks USE and is absent.
    assert_eq!(names(&body), ["Charlie", "beta", "delta"]);
    assert_eq!(body["next_page_token"], Value::Null);

    let (_, _, first) = w.read(&format!("{}?page_size=2", w.base())).await?;
    assert_eq!(names(&first), ["Charlie", "beta"]);
    let token = first["next_page_token"].as_str().ok_or("a next page")?;
    let (status, _, second) = w
        .read(&format!("{}?page_size=2&page_token={token}", w.base()))
        .await?;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(names(&second), ["delta"]);
    assert_eq!(second["next_page_token"], Value::Null);

    let (_, _, jobs) = w.read(&format!("{}?kind=job", w.base())).await?;
    assert_eq!(names(&jobs), ["delta"]);
    let (_, _, usable) = w.read(&format!("{}?usable=1", w.base())).await?;
    assert_eq!(names(&usable), ["Charlie", "beta", "delta"]);
    // A token is bound to its filters.
    let (status, _, _) = w
        .read(&format!(
            "{}?page_size=2&kind=job&page_token={token}",
            w.base()
        ))
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn the_state_filter_reads_the_derived_state() -> TestResult {
    let w = World::new().await?;
    let up = w.compute("up", "shared", 'u').await?;
    w.compute("down", "shared", 'v').await?;
    w.running_member(
        up,
        r#"{"spark_connect": "db.example:15002", "flight_sql": "db.example:15003"}"#,
    )
    .await?;
    let (_, _, running) = w.read(&format!("{}?state=running", w.base())).await?;
    assert_eq!(names(&running), ["up"]);
    let (_, _, stopped) = w.read(&format!("{}?state=stopped", w.base())).await?;
    assert_eq!(names(&stopped), ["down"]);
    let (status, _, body) = w.read(&format!("{}?state=asleep", w.base())).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _, _) = w.read(&format!("{}?usable=yes", w.base())).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn one_compute_by_name_with_its_generation_and_no_cache() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("ETL", "shared", 'e').await?;
    w.access
        .set(id, vec![Privilege::Manage, Privilege::Use, Privilege::Run]);

    let uri = format!("{}/etl", w.base());
    let (status, headers, c) = w.read(&uri).await?;
    assert_eq!(status, StatusCode::OK, "{c}");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(headers[header::ETAG], "\"1\"");
    assert_eq!(c["name"], "ETL");
    assert!(c["id"].as_str().is_some_and(|i| i.starts_with("cmp_")));
    assert_eq!(c["state"], "stopped");
    assert_eq!(c["privileges"], serde_json::json!(["USE", "RUN", "MANAGE"]));
    assert_eq!(c["generation"], 1);
    assert_eq!(c["idle_timeout"], 600);
    assert_eq!(c["limits"]["concurrency"], 4);
    assert_eq!(c["limits"]["scan_bytes"], Value::Null);
    assert_eq!(c["endpoints"], Value::Null);
    assert_eq!(c["engine_version"], Value::Null);
    assert_eq!(c["running_since"], Value::Null);
    assert_eq!(c["idle_stop_at"], Value::Null);
    assert_eq!(c["wake"], Value::Null);
    assert_eq!(c["health_reason"], Value::Null);
    assert_eq!(c["owner_principal"]["name"], "Asha");
    assert!(c.get("month_credits").is_none());

    // `If-None-Match` of the current tag is ignored: never `304`.
    let (status, headers, _) = w
        .get(&uri, Some(w.principal), Some(("if-none-match", "\"1\"")))
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");

    // Hidden, unknown and deleted are all absent.
    w.access.set(id, vec![Privilege::Run]);
    assert_eq!(w.read(&uri).await?.0, StatusCode::NOT_FOUND);
    w.access.set(id, vec![Privilege::Use]);
    assert_eq!(
        w.read(&format!("{}/nope", w.base())).await?.0,
        StatusCode::NOT_FOUND
    );
    w.exec(
        "UPDATE computes SET deleted_at = now(), start_refusal = 'deleted' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    assert_eq!(w.read(&uri).await?.0, StatusCode::NOT_FOUND);
    // Without a caller: `401`.
    assert_eq!(w.get(&uri, None, None).await?.0, StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
async fn the_capabilities_follow_the_serving_members_engine_and_need_use() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    let uri = format!("{}/etl/capabilities", w.base());
    let views = |on: bool| {
        serde_json::json!({
            "advisor": {"available": false, "since": null},
            "sessions": {"available": on, "since": "0.3.0"},
            "workload": {"available": on, "since": "0.3.0"},
        })
    };

    // Stopped: no member answers for an engine.
    let (status, headers, body) = w
        .get(&uri, Some(w.principal), Some(("if-none-match", "*")))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(body["views"], views(false), "{body}");

    w.running_member(id, r#"{"spark_connect": "db.example:15002"}"#)
        .await?;
    let (_, _, body) = w.read(&uri).await?;
    assert_eq!(body["views"], views(true), "{body}");

    // An engine before 0.3 lists neither sessions nor resource groups.
    w.exec(
        "UPDATE compute_members SET engine_version = '0.2.1' \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        id,
    )
    .await?;
    let (_, _, body) = w.read(&uri).await?;
    assert_eq!(body["views"], views(false), "{body}");

    // Without `USE` the compute is absent; without a caller `401`.
    w.access.set(id, vec![Privilege::Run]);
    assert_eq!(w.read(&uri).await?.0, StatusCode::NOT_FOUND);
    assert_eq!(w.get(&uri, None, None).await?.0, StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
async fn a_running_compute_answers_its_serving_member() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    // Stopped: no member takes sessions, so the page starts the compute before it sends a statement.
    let (_, _, c) = w.read(&format!("{}/etl", w.base())).await?;
    assert_eq!(
        c["statements"],
        serde_json::json!({"available": false, "reason": "no_member"})
    );
    w.running_member(
        id,
        r#"{"spark_connect": "db.example:15002", "flight_sql": "db.example:15003"}"#,
    )
    .await?;
    let (_, _, c) = w.read(&format!("{}/etl", w.base())).await?;
    assert_eq!(c["state"], "running", "{c}");
    assert_eq!(c["engine_version"], "0.4.0");
    assert_eq!(c["running_since"], "2026-12-08T10:00:05Z");
    assert_eq!(c["idle_stop_at"], "2026-12-08T10:40:00Z");
    assert_eq!(
        c["endpoints"],
        serde_json::json!({"spark_connect": "db.example:15002", "flight_sql": "db.example:15003",
                           "port": null, "tls_root": "platform", "statements": null})
    );
    assert_eq!(c["endpoints_note"], Value::Null);
    // No member reports a statement surface yet: the page keeps `platformd`'s statement routes.
    assert_eq!(
        c["statements"],
        serde_json::json!({"available": false, "reason": "engine_has_no_statements"})
    );

    // A loopback member says so; a protocol with no address is `not_published`.
    let lo = w.compute("lo", "shared", 'l').await?;
    w.running_member(
        lo,
        r#"{"spark_connect": "127.0.0.1:15002", "flight_sql": null}"#,
    )
    .await?;
    let (_, _, c) = w.read(&format!("{}/lo", w.base())).await?;
    assert_eq!(c["endpoints_note"], "loopback_only");
    let half = w.compute("half", "shared", 'h').await?;
    w.running_member(half, r#"{"spark_connect": "db.example:15002"}"#)
        .await?;
    let (_, _, c) = w.read(&format!("{}/half", w.base())).await?;
    assert_eq!(c["endpoints"]["flight_sql"], Value::Null);
    assert_eq!(c["endpoints_note"], "not_published");
    // A wildcard bind without `compute.client_address`: neither protocol, `no_client_address`.
    let wild = w.compute("wild", "shared", 'w').await?;
    w.running_member(wild, r#"{"spark_connect": null, "flight_sql": null}"#)
        .await?;
    let (_, _, c) = w.read(&format!("{}/wild", w.base())).await?;
    assert_eq!(c["endpoints"]["spark_connect"], Value::Null);
    assert_eq!(c["endpoints"]["flight_sql"], Value::Null);
    assert_eq!(c["endpoints_note"], "no_client_address");

    // A job compute's run reaches its member directly: no endpoints.
    let job = w.compute("nightly", "job", 'n').await?;
    w.running_member(job, r#"{"spark_connect": "db.example:15002"}"#)
        .await?;
    let (_, _, c) = w.read(&format!("{}/nightly", w.base())).await?;
    assert_eq!(c["state"], "running");
    assert_eq!(c["endpoints"], Value::Null);
    assert_eq!(c["wake"], Value::Null);
    assert_eq!(c["statements"]["reason"], "job_compute");
    Ok(())
}

/// The events page: newest first by `seq`, only this compute's, the platform's own work without an actor and a
/// principal's with its name; `RUN` without `USE` is hidden, so absent.
#[tokio::test]
async fn events_are_paged_newest_first_and_a_hidden_compute_has_none() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    let other = w.compute("bi", "shared", 'f').await?;
    let uri = format!("{}/etl/events", w.base());
    let (status, _, page) = w.read(&uri).await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page, json!({"items": [], "next_page_token": null}));
    let person = Uuid::new_v4();
    let insert = format!(
        "INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, seq, reason, message, \
             actor, at) \
         SELECT $1, $2, gen_random_uuid(), $3, 'etl', n.seq, n.reason, n.message, n.actor, '2026-12-12T13:05:00Z' \
         FROM (VALUES (1, 'MemberCreated', 'member created (start)', 'platform'), \
             (2, 'MemberFailed', 'exited with status 1', 'platform'), \
             (3, 'MemberCreated', 'member created (start)', '{person}')) n (seq, reason, message, actor)"
    );
    w.exec(&insert, id).await?;
    w.exec(&insert, other).await?;
    let (_, _, page) = w.read(&format!("{uri}?page_size=2")).await?;
    assert_eq!(page["items"].as_array().map(Vec::len), Some(2), "{page}");
    assert_eq!(page["items"][0]["seq"], 3);
    assert_eq!(page["items"][0]["actor"]["name"], "Asha");
    assert_eq!(
        page["items"][0]["actor"]["id"],
        PersonId::from_uuid(person).to_string()
    );
    assert_eq!(
        page["items"][1],
        json!({"seq": 2, "reason": "MemberFailed", "message": "exited with status 1", "actor": null,
            "at": "2026-12-12T13:05:00Z"})
    );
    let token = page["next_page_token"].as_str().ok_or("a next page")?;
    let (_, _, last) = w
        .read(&format!("{uri}?page_size=2&page_token={token}"))
        .await?;
    assert_eq!(last["items"].as_array().map(Vec::len), Some(1), "{last}");
    assert_eq!(last["items"][0]["seq"], 1);
    assert_eq!(last["next_page_token"], Value::Null);

    w.access.set(id, vec![Privilege::Run]);
    let (status, _, _) = w.read(&uri).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = w.read(&format!("{}/none/events", w.base())).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

/// A failed compute says why: the newest member's word and its event's message; never once a member runs.
#[tokio::test]
async fn a_failed_compute_says_why() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    let uri = format!("{}/etl", w.base());
    assert_eq!(w.read(&uri).await?.2["last_failure"], Value::Null);
    w.exec(
        "UPDATE computes SET desired_state = 'running', stop_reason = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    w.exec(
        "WITH m AS (INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, state_reason, \
             start_cause, accepts_new) \
             VALUES ($1, $2, gen_random_uuid(), $3, 'small', 'failed', 'start_failed', 'start', false) RETURNING id) \
         INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, member_id, seq, reason, \
             message, actor, at) \
         SELECT $1, $2, gen_random_uuid(), $3, 'etl', m.id, n.seq, n.reason, n.message, 'platform', \
             '2026-12-12T13:05:00Z' \
         FROM m, (VALUES (1, 'MemberCreated', 'member created (start)'), \
             (2, 'MemberFailed', 'exited with status 1: no such config')) n (seq, reason, message)",
        id,
    )
    .await?;
    let (_, _, c) = w.read(&uri).await?;
    assert!(
        ["failed", "failed_restarting"].contains(&c["state"].as_str().unwrap_or_default()),
        "{c}"
    );
    assert_eq!(
        c["last_failure"],
        serde_json::json!({"reason": "start_failed", "message": "exited with status 1: no such config",
                           "at": "2026-12-12T13:05:00Z"})
    );
    let (_, _, list) = w.read(&w.base()).await?;
    assert_eq!(list["items"][0]["last_failure"], c["last_failure"]);

    w.running_member(id, "{}").await?;
    let (_, _, c) = w.read(&uri).await?;
    assert_eq!(c["state"], "running", "{c}");
    assert_eq!(c["last_failure"], Value::Null);
    Ok(())
}

/// A compute whose start is put off says what it waits for while that is its member's newest event, and no longer
/// once the start went on.
#[tokio::test]
async fn a_start_that_is_put_off_says_what_it_waits_for() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    let uri = format!("{}/etl", w.base());
    assert_eq!(w.read(&uri).await?.2["start_waiting"], Value::Null);
    w.exec(
        "UPDATE computes SET desired_state = 'running', stop_reason = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    w.exec(
        "WITH m AS (INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, \
             start_cause, accepts_new) \
             VALUES ($1, $2, gen_random_uuid(), $3, 'small', 'pending', 'start', true) RETURNING id) \
         INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, member_id, seq, reason, \
             message, actor, at) \
         SELECT $1, $2, gen_random_uuid(), $3, 'etl', m.id, n.seq, n.reason, n.message, 'platform', \
             '2026-12-12T13:05:00Z' \
         FROM m, (VALUES (1, 'MemberCreated', 'member created (start)'), \
             (2, 'MemberStartWaiting', 'the backend is unavailable: ports taken')) n (seq, reason, message)",
        id,
    )
    .await?;
    let (_, _, c) = w.read(&uri).await?;
    assert_eq!(c["state"], "starting", "{c}");
    assert_eq!(
        c["start_waiting"],
        json!({"reason": "backend_unavailable", "message": "the backend is unavailable: ports taken",
               "since": "2026-12-12T13:05:00Z"})
    );
    let (_, _, list) = w.read(&w.base()).await?;
    assert_eq!(list["items"][0]["start_waiting"], c["start_waiting"]);

    let word = |word: &str| {
        format!(
            "UPDATE compute_members SET {word} WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3"
        )
    };
    w.exec(&word("state_reason = 'local_user_freeing'"), id)
        .await?;
    let (_, _, c) = w.read(&uri).await?;
    assert_eq!(c["start_waiting"]["reason"], "local_user_freeing", "{c}");

    w.exec(
        "INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, member_id, seq, reason, \
             message, actor, at) \
         SELECT org_id, workspace_id, gen_random_uuid(), compute_id, 'etl', id, 3, 'MemberStarting', \
             'start accepted', 'platform', now() \
         FROM compute_members WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        id,
    )
    .await?;
    let (_, _, c) = w.read(&uri).await?;
    assert_eq!(c["start_waiting"], Value::Null, "{c}");
    Ok(())
}

/// The platform's own computes say why they reach no managed tables; a registered one never did.
#[tokio::test]
async fn a_compute_says_why_it_reaches_no_managed_tables() -> TestResult {
    for why in [None, Some("static_keys")] {
        let w = World::without_tables(rules()?, why).await?;
        w.compute("own", "shared", 'o').await?;
        let far = w.compute("far", "shared", 'f').await?;
        w.exec(
            "UPDATE computes SET backend = 'registered', url = 'sc://spark.example:15002/;use_ssl=true' \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            far,
        )
        .await?;
        for (name, expected) in [("own", why), ("far", None)] {
            let (status, _, c) = w.read(&format!("{}/{name}", w.base())).await?;
            assert_eq!(status, StatusCode::OK, "{c}");
            assert_eq!(c["managed_tables_reason"].as_str(), expected, "{name}: {c}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_registered_compute_is_running_only_while_its_check_is_fresh() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("ext", "shared", 'x').await?;
    w.exec(
        "UPDATE computes SET backend = 'registered', url = 'sc://spark.example:15002/;use_ssl=true' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    let uri = format!("{}/ext", w.base());
    let (_, _, c) = w.read(&uri).await?;
    assert_eq!(c["state"], "unreachable", "{c}");
    assert_eq!(c["health_reason"], "not_checked");
    assert_eq!(
        c["endpoints"],
        serde_json::json!({"spark_connect": "spark.example:15002", "flight_sql": null,
                           "port": null, "tls_root": "admin", "statements": null})
    );
    assert_eq!(c["statements"]["reason"], "registered");
    assert_eq!(c["endpoints_note"], "not_registered");

    w.exec(
        "UPDATE computes SET health_ok = true, health_checked_at = now(), \
         flight_sql_url = 'grpc+tls://spark.example:31337' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    let (_, _, c) = w.read(&uri).await?;
    assert_eq!(c["state"], "running");
    assert_eq!(c["health_reason"], Value::Null);
    assert_eq!(c["endpoints"]["flight_sql"], "spark.example:31337");
    assert_eq!(c["endpoints_note"], Value::Null);

    // A failed check that is fresh names its word; a stale one is `not_checked` again.
    w.exec(
        "UPDATE computes SET health_ok = false, health_reason = 'timeout' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    assert_eq!(w.read(&uri).await?.2["health_reason"], "timeout");
    w.exec(
        "UPDATE computes SET health_ok = true, health_checked_at = now() - interval '91 seconds' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    let (_, _, c) = w.read(&uri).await?;
    assert_eq!(c["state"], "unreachable");
    assert_eq!(c["health_reason"], "not_checked");
    Ok(())
}

/// list of the `Compute` object's fields, as the generated schema must name them.
#[test]
fn the_schema_names_the_specs_fields() -> TestResult {
    let schema = serde_json::to_value(<compute_api::Compute as utoipa::PartialSchema>::schema())?;
    let mut fields: Vec<&str> = schema["properties"]
        .as_object()
        .ok_or("an object schema")?
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    let mut spec = vec![
        "id",
        "name",
        "kind",
        "size",
        "profile",
        "backend",
        "workload",
        "state",
        "health_reason",
        "last_failure",
        "start_waiting",
        // : a registered compute's trust and its rotation mark, shown on its page (Fable b3a6c1fb3,
        // nit 3).
        "trusts_install_root",
        "trust_stale",
        "start_refusal",
        "floor_replace",
        "privileges",
        "endpoints",
        "endpoints_note",
        "enforcement",
        "statements",
        "wake",
        // OP1-e: why query records arrive late, while a member's collector buffer is full.
        "records_reason",
        // Why it reaches no managed tables in an object store.
        "managed_tables_reason",
        "engine_setting",
        "engine_fallback",
        "engine_version",
        "spark_version",
        "idle_timeout",
        "limits",
        // T8 K2.4.
        "mode",
        "auto",
        "pinned",
        "effective",
        "running_queries",
        "queued_queries",
        "running_since",
        "idle_stop_at",
        "generation",
        "created_at",
        "owner_principal",
    ];
    spec.sort_unstable();
    assert_eq!(fields, spec);
    Ok(())
}

impl World {
    /// The claim row's `start_cause` and `operation_id`, and the compute's `desired_state` and `generation`.
    async fn claim(
        &self,
        compute: Uuid,
    ) -> Result<(Option<String>, Option<Uuid>, String, i64), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let row = sqlx::query_as(
            "SELECT k.start_cause, k.operation_id, c.desired_state, c.generation \
             FROM compute_claims k \
             JOIN computes c ON c.org_id = k.org_id AND c.workspace_id = k.workspace_id AND c.id = k.compute_id \
             WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.id = $3",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(compute)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(row)
    }

    async fn operation_state(&self, id: &str) -> Result<String, Box<dyn Error>> {
        let id = id.parse::<OperationId>()?.as_uuid();
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let state: String = sqlx::query_scalar(
            "SELECT state FROM operations WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(state)
    }

    /// The claim row's `due_at`, in microseconds.
    async fn due_at(&self, compute: Uuid) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let due: i64 = sqlx::query_scalar(
            "SELECT (extract(epoch FROM due_at) * 1000000)::bigint FROM compute_claims \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(compute)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(due)
    }

    /// The `state` of each router row of `compute`.
    async fn router_states(&self, compute: Uuid) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let states: Vec<String> = sqlx::query_scalar(
            "SELECT content->>'state' FROM router_rows \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 ORDER BY name",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(compute)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(states)
    }

    /// What the pass does with an asked cause before it plans an end: it takes it (the member it inserts gets it).
    async fn take_cause(&self, compute: Uuid) -> TestResult {
        self.exec(
            "UPDATE compute_claims SET start_cause = NULL \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
            compute,
        )
        .await
    }

    /// A pass's claim of `compute` and the compute's generation now: what an end planned from a snapshot read now
    /// carries.
    async fn pass_fence(&self, compute: Uuid) -> Result<operations::EndFence, Box<dyn Error>> {
        // Each call a day later than the last, past every lease an earlier call took.
        static CALLS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);
        let days = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let later = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(24 * days);
        loop {
            let c = claims::claim(&self.db.store, Uuid::new_v4(), later, claims::LEASE)
                .await?
                .ok_or("a due claim")?;
            if c.key.compute_id == compute {
                return Ok(operations::EndFence {
                    holder: c.holder,
                    epoch: c.epoch,
                    generation: self.claim(compute).await?.3,
                    queued: false,
                });
            }
        }
    }

    fn key(&self, compute: Uuid) -> ComputeKey {
        ComputeKey {
            org_id: self.org,
            workspace_id: self.ws,
            compute_id: compute,
        }
    }
}

fn op_id(body: &Value) -> Result<String, Box<dyn Error>> {
    Ok(body["id"].as_str().ok_or("an operation id")?.to_owned())
}

#[tokio::test]
async fn a_start_answers_its_operation_and_a_second_start_the_same_one() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    let (_, _, _, generation) = w.claim(id).await?;

    let (status, headers, body) = w.post(&format!("{}/etl:start", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["kind"], "compute.start");
    assert_eq!(body["state"], "running");
    assert_eq!(body["target"]["type"], "compute");
    assert_eq!(body["progress"]["state"], "queued");
    assert_eq!(body["progress"]["class"], "interactive");
    let since = body["progress"]["queued_since"].as_str().ok_or("since")?;
    since.parse::<jiff::Timestamp>()?;
    let op = op_id(&body)?;
    assert_eq!(
        headers[header::LOCATION],
        format!("/api/v1/w/{}/operations/{op}", WorkspaceId::from_uuid(w.ws))
    );
    let (cause, held, desired, moved) = w.claim(id).await?;
    assert_eq!(cause.as_deref(), Some("start"));
    assert_eq!(
        held.map(|u| OperationId::from_uuid(u).to_string()),
        Some(op.clone())
    );
    assert_eq!(desired, "stopped", "until a pass gets its start slot");
    assert_eq!(moved, generation + 1);

    let (_, _, shown) = w
        .get(&format!("{}/ETL", w.base()), Some(w.principal), None)
        .await?;
    assert_eq!(shown["state"], "starting");

    // Still starting: the same operation.
    let (status, _, again) = w.post(&format!("{}/ETL:start", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{again}");
    assert_eq!(op_id(&again)?, op);
    assert_eq!(again["progress"], body["progress"], "waits since the first");

    // The pass ends it (here by hand, after it took the cause) and clears the column; a stale end ends nothing.
    let held = held.ok_or("held")?;
    w.take_cause(id).await?;
    let fence = w.pass_fence(id).await?;
    assert_eq!(
        operations::end(
            &w.db.store,
            &w.key(id),
            fence,
            held,
            &Outcome::Succeeded(None)
        )
        .await?,
        EndAnswer::Ended
    );
    assert_eq!(w.operation_state(&op).await?, "succeeded");
    assert_eq!(w.claim(id).await?.1, None);
    assert_eq!(
        operations::end(&w.db.store, &w.key(id), fence, held, &Outcome::Cancelled).await?,
        EndAnswer::Moved
    );
    assert_eq!(w.operation_state(&op).await?, "succeeded");
    Ok(())
}

/// Fable a0f785a75 finding 2: an end planned from a snapshot ends nothing once an ask came after it, though a
/// second ask of the same kind answers with the same id; nor from a pass that lost its claim.
#[tokio::test]
async fn an_end_planned_before_a_repeated_ask_or_by_a_lost_pass_ends_nothing() -> TestResult {
    let w = World::new().await?;
    // A: a restart whose new member serves; the pass plans `succeeded`, then a second `:restart` comes. The pass
    // took the cause, so the second one asks again (an edit made since applies, Fable d71230061 finding 1).
    let id = w.compute("etl", "shared", 'e').await?;
    w.exec(
        "UPDATE computes SET desired_state = 'running' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    w.running_member(id, "{}").await?;
    let (status, _, first) = w.post(&format!("{}/etl:restart", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    let restart = op_id(&first)?;
    w.take_cause(id).await?;
    let planned = w.pass_fence(id).await?;
    let (status, _, second) = w.post(&format!("{}/etl:restart", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{second}");
    assert_eq!(op_id(&second)?, restart);
    let held = w.claim(id).await?.1.ok_or("held")?;
    let succeeded = Outcome::Succeeded(None);
    assert_eq!(
        operations::end(&w.db.store, &w.key(id), planned, held, &succeeded).await?,
        EndAnswer::Moved
    );
    assert_eq!(w.operation_state(&restart).await?, "running");
    assert_eq!(w.claim(id).await?.1, Some(held));
    assert_eq!(w.claim(id).await?.0.as_deref(), Some("restart"));

    // B: a start the compute was stopped under; the pass plans `cancelled`, then a second `:start` comes.
    let other = w.compute("bi", "shared", 'b').await?;
    let (status, _, first) = w.post(&format!("{}/bi:start", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    let start = op_id(&first)?;
    w.take_cause(other).await?;
    w.exec(
        "UPDATE computes SET desired_state = 'stopped', stop_reason = 'IdleStop', generation = generation + 1 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        other,
    )
    .await?;
    let planned = w.pass_fence(other).await?;
    let (status, _, second) = w.post(&format!("{}/bi:start", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{second}");
    assert_eq!(op_id(&second)?, start);
    let held = w.claim(other).await?.1.ok_or("held")?;
    assert_eq!(
        operations::end(
            &w.db.store,
            &w.key(other),
            planned,
            held,
            &Outcome::Cancelled
        )
        .await?,
        EndAnswer::Moved
    );
    assert_eq!(w.operation_state(&start).await?, "running");

    // A pass that lost its claim ends nothing, even from a current snapshot.
    w.take_cause(other).await?;
    let current = w.pass_fence(other).await?;
    let lost = operations::EndFence {
        holder: Uuid::new_v4(),
        ..current
    };
    assert_eq!(
        operations::end(&w.db.store, &w.key(other), lost, held, &Outcome::Cancelled).await?,
        EndAnswer::Lost
    );
    let stale = operations::EndFence {
        epoch: current.epoch - 1,
        ..current
    };
    assert_eq!(
        operations::end(&w.db.store, &w.key(other), stale, held, &Outcome::Cancelled).await?,
        EndAnswer::Lost
    );
    assert_eq!(
        operations::end(&w.db.store, &w.key(other), current, held, &succeeded).await?,
        EndAnswer::Ended
    );
    assert_eq!(w.operation_state(&start).await?, "succeeded");
    Ok(())
}

#[tokio::test]
async fn a_start_of_a_served_compute_and_a_stop_of_an_idle_one_succeed_at_once() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    w.exec(
        "UPDATE computes SET desired_state = 'running' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    w.running_member(id, "{}").await?;
    let (status, _, body) = w.post(&format!("{}/etl:start", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["state"], "succeeded");
    assert_eq!(w.claim(id).await?.1, None);

    let idle = w.compute("idle", "shared", 'i').await?;
    let (status, _, body) = w.post(&format!("{}/idle:stop", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["kind"], "compute.stop");
    assert_eq!(body["state"], "succeeded");
    assert_eq!(w.claim(idle).await?.1, None);
    Ok(())
}

#[tokio::test]
async fn a_stop_with_a_live_member_waits_and_a_start_cancels_it() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    w.exec(
        "UPDATE computes SET desired_state = 'running' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    w.running_member(id, "{}").await?;
    let (status, _, stop) = w.post(&format!("{}/etl:stop", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{stop}");
    assert_eq!(stop["state"], "running");
    let (_, held, desired, _) = w.claim(id).await?;
    assert_eq!(desired, "stopped");
    assert!(held.is_some());

    let (status, _, start) = w.post(&format!("{}/etl:start", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{start}");
    assert_eq!(w.operation_state(&op_id(&stop)?).await?, "cancelled");
    // The member still runs and takes new sessions: the start is there at once.
    assert_eq!(start["state"], "succeeded");
    assert_eq!(w.claim(id).await?.1, None);
    Ok(())
}

#[tokio::test]
async fn a_resize_stores_the_size_and_answers_with_its_mode() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    let uri = format!("{}/etl:resize", w.base());
    let medium = json!({ "size": "M" });

    // Stopped: the size is written and the operation is done at once.
    let (status, headers, body) = w.json("POST", &uri, &medium, None).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert!(headers.contains_key(header::LOCATION));
    assert_eq!(body["kind"], "compute.resize");
    assert_eq!(body["state"], "succeeded");
    assert_eq!(body["progress"]["mode"], "stop_start");
    let (cause, held, desired, generation) = w.claim(id).await?;
    assert_eq!((cause, held, desired.as_str()), (None, None, "stopped"));

    // Running: the pass is left the cause, and the operation waits for a member of the new size.
    w.exec(
        "UPDATE computes SET desired_state = 'running' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    w.running_member(id, "{}").await?;
    w.exec(
        "UPDATE compute_members SET size = 'S' WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        id,
    )
    .await?;
    let (status, _, body) = w.json("POST", &uri, &json!({ "size": "S" }), None).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(
        body["state"], "succeeded",
        "the member has that size: {body}"
    );
    let (status, _, body) = w.json("POST", &uri, &json!({ "size": "L" }), None).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["state"], "running", "{body}");
    assert_eq!(body["progress"]["mode"], "stop_start");
    let resize = op_id(&body)?;
    let (cause, held, _, moved) = w.claim(id).await?;
    assert_eq!(cause.as_deref(), Some("resize"));
    assert!(held.is_some() && moved > generation);

    // The same ask and a `:start` answer the resize in flight.
    let (_, _, again) = w.json("POST", &uri, &json!({ "size": "L" }), None).await?;
    assert_eq!(op_id(&again)?, resize);
    let (_, _, start) = w.post(&format!("{}/etl:start", w.base())).await?;
    assert_eq!(op_id(&start)?, resize);
    assert_eq!(w.claim(id).await?.0.as_deref(), Some("resize"));
    Ok(())
}

/// A stop-then-start resize whose new member failed: asking for the stored size again does not say it is done.
#[tokio::test]
async fn a_resize_to_the_stored_size_with_no_member_of_it_does_not_succeed() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    let uri = format!("{}/etl:resize", w.base());
    let large = json!({ "size": "L" });
    w.json("POST", &uri, &large, None).await?;
    w.exec(
        "UPDATE computes SET desired_state = 'running' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    let (status, _, body) = w.json("POST", &uri, &large, None).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["state"], "running", "{body}");

    // With a start in flight the same ask answers with it, and does not cancel it.
    let other = w.compute("job", "shared", 'j').await?;
    w.exec(
        "UPDATE computes SET desired_state = 'running', size = 'S' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        other,
    )
    .await?;
    let (_, _, start) = w.post(&format!("{}/job:start", w.base())).await?;
    assert_eq!(start["state"], "running", "{start}");
    let stored = json!({ "size": "S" });
    let (_, _, same) = w
        .json("POST", &format!("{}/job:resize", w.base()), &stored, None)
        .await?;
    assert_eq!(op_id(&same)?, op_id(&start)?, "{same}");
    assert!(w.claim(other).await?.1.is_some());
    Ok(())
}

#[tokio::test]
async fn a_resize_past_the_owners_policy_is_refused_and_writes_nothing() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    a_person_under_a_policy(&w, 5).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE compute_policies SET max_size = 'M' WHERE workspace_id = $1")
        .bind(w.ws)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let uri = format!("{}/etl:resize", w.base());
    let before = w.claim(id).await?.3;
    let (status, _, answer) = w.json("POST", &uri, &json!({ "size": "L" }), None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert!(
        answer
            .to_string()
            .contains("KRISHIV_COMPUTE_POLICY_VIOLATION"),
        "{answer}"
    );
    assert_eq!(w.claim(id).await?.3, before);
    let (status, _, answer) = w.json("POST", &uri, &json!({ "size": "M" }), None).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    Ok(())
}

#[tokio::test]
async fn a_resize_refuses_a_bad_body_and_needs_manage() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    let uri = format!("{}/etl:resize", w.base());
    for body in [
        json!({}),
        json!({ "size": "huge" }),
        json!({ "size": "M", "x": 1 }),
    ] {
        let (status, _, answer) = w.json("POST", &uri, &body, None).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
    }
    w.access.set(id, vec![Privilege::Run, Privilege::Use]);
    let (status, _, answer) = w
        .json("POST", &uri, &json!({ "size": "medium" }), None)
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    Ok(())
}

#[tokio::test]
async fn a_restart_leaves_its_cause_and_a_stopped_compute_is_a_conflict() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    let (status, _, body) = w.post(&format!("{}/etl:restart", w.base())).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["error"]["class"], "KRISHIV_COMPUTE_STATE_CONFLICT",
        "{body}"
    );

    w.exec(
        "UPDATE computes SET desired_state = 'running' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    w.running_member(id, "{}").await?;
    // A resize undone before the pass left its cause; the restart replaces it (start.rs).
    w.exec(
        "UPDATE compute_claims SET start_cause = 'resize' WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        id,
    )
    .await?;
    let (_, _, _, generation) = w.claim(id).await?;
    let (status, _, body) = w.post(&format!("{}/etl:restart", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["kind"], "compute.restart");
    assert_eq!(body["state"], "running");
    let (cause, held, desired, moved) = w.claim(id).await?;
    assert_eq!(cause.as_deref(), Some("restart"));
    assert!(held.is_some());
    assert_eq!(desired, "running");
    assert_eq!(moved, generation + 1);

    // A `RUN` holder's `:start` before the pass drains keeps the restart: its cause stays and the answer is the
    // restart's operation, still running (Fable b3a6c1fb3, nit 7).
    let restart = op_id(&body)?;
    w.access.set(id, vec![Privilege::Run, Privilege::Use]);
    let (status, _, start) = w.post(&format!("{}/etl:start", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{start}");
    assert_eq!(op_id(&start)?, restart);
    assert_eq!(start["kind"], "compute.restart");
    assert_eq!(start["state"], "running");
    let (cause, again, _, _) = w.claim(id).await?;
    assert_eq!(cause.as_deref(), Some("restart"));
    assert_eq!(again, held);

    // While no pass took the cause, a second `:restart` answers the restart in flight and writes nothing: the
    // pending restart's member starts with the settings as they are then (start.rs).
    w.access
        .set(id, vec![Privilege::Manage, Privilege::Run, Privilege::Use]);
    let before = w.claim(id).await?;
    let (status, _, second) = w.post(&format!("{}/etl:restart", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{second}");
    assert_eq!(op_id(&second)?, restart);
    assert_eq!(second["state"], "running");
    assert_eq!(w.claim(id).await?, before);

    // The pass inserted the replacement (which clears the cause), then an edit came: a second `:restart` asks
    // again, so the member that starts has the edit; the answer is still the restart in flight (Fable d71230061,
    // finding 1, scenario A).
    w.take_cause(id).await?;
    let uri = format!("{}/etl", w.base());
    let (status, _, edited) = w
        .json(
            "PATCH",
            &uri,
            &serde_json::json!({ "engine_setting": "lts" }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{edited}");
    let (_, _, _, edited_generation) = w.claim(id).await?;
    let (status, _, third) = w.post(&format!("{}/etl:restart", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{third}");
    assert_eq!(op_id(&third)?, restart);
    let (cause, again, _, moved) = w.claim(id).await?;
    assert_eq!(cause.as_deref(), Some("restart"));
    assert_eq!(again, held);
    assert_eq!(moved, edited_generation + 1);

    // The loop stopped the compute while the restart was open: a `:restart` is a conflict, not the open restart
    // (scenario B), and writes nothing.
    w.exec(
        "UPDATE computes SET desired_state = 'stopped', stop_reason = 'CrashLoop', start_refusal = 'crash_loop' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    let before = w.claim(id).await?;
    let (status, _, stopped) = w.post(&format!("{}/etl:restart", w.base())).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{stopped}");
    assert_eq!(w.claim(id).await?, before);
    Ok(())
}

#[tokio::test]
async fn an_action_needs_its_right_and_a_refused_start_writes_nothing() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    w.access.set(id, vec![Privilege::Use]);
    let (status, _, body) = w.post(&format!("{}/etl:start", w.base())).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    w.access.set(id, vec![Privilege::Run, Privilege::Use]);
    let (status, _, body) = w.post(&format!("{}/etl:stop", w.base())).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, _, body) = w.post(&format!("{}/etl:restart", w.base())).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    w.access.set(id, vec![Privilege::Run]);
    let (status, _, body) = w.post(&format!("{}/etl:start", w.base())).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "hidden means absent: {body}");
    let (status, _, body) = w.post(&format!("{}/nope:start", w.base())).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    w.access.set(id, vec![Privilege::Run, Privilege::Use]);
    w.access
        .1
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .spending_cap = true;
    let before = w.claim(id).await?;
    let (status, _, body) = w.post(&format!("{}/etl:start", w.base())).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["class"], "KRISHIV_COMPUTE_STOPPED", "{body}");
    assert_eq!(w.claim(id).await?, before);
    Ok(())
}

#[tokio::test]
async fn a_change_of_a_hidden_compute_leaves_the_record_of_a_missing_one() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    // Every right but `USE`: the handlers hide the compute, the route's own check lets the calls in.
    w.access.set(id, vec![Privilege::Run, Privilege::Manage]);
    let before = w.claim(id).await?;
    let change = serde_json::json!({ "engine_setting": "lts" });
    for (method, act, body, action) in [
        ("POST", ":stop", &Value::Null, "compute.stop"),
        ("PATCH", "", &change, "compute.update"),
        ("DELETE", "", &Value::Null, "compute.delete"),
    ] {
        let left = audit(&w).await?.1.len();
        let mut answers = Vec::new();
        for name in ["nope", "etl"] {
            let uri = format!("{}/{name}{act}", w.base());
            let (status, _, mut answer) = if body.is_null() {
                w.call(method, &uri, Some(w.principal), None).await?
            } else {
                w.json(method, &uri, body, None).await?
            };
            answer["error"]["support_id"] = Value::Null;
            let all = audit(&w).await?.1;
            assert_eq!(all.len(), left + answers.len() + 1, "{method} {uri}");
            let record = all.last().ok_or("a record")?;
            // By name only, so the record holds no compute.
            assert_eq!(record["object"], serde_json::json!(["compute", null, null]));
            assert_eq!(record["compute"], Value::Null);
            answers.push((status, answer));
        }
        assert_eq!(answers[0], answers[1], "{action}");
        assert_eq!(answers[0].0, StatusCode::NOT_FOUND, "{action}");
        let refused = serde_json::json!([action, "denied", "permission_denied"]);
        assert!(audit(&w).await?.0.ends_with(&[refused.clone(), refused]));
    }
    assert_eq!(w.claim(id).await?, before, "and nothing changed");
    Ok(())
}

#[tokio::test]
async fn a_registered_compute_refuses_every_action_and_writes_nothing() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("ext", "shared", 'x').await?;
    w.exec(
        "UPDATE computes SET backend = 'registered', url = 'sc://spark.example:15002/;use_ssl=true' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    let before = w.claim(id).await?;
    for act in ["start", "stop", "restart"] {
        let (status, _, body) = w.post(&format!("{}/ext:{act}", w.base())).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{act}: {body}");
        assert_eq!(
            class(&body),
            "KRISHIV_COMPUTE_NOT_SUPPORTED_BY_BACKEND",
            "{act}: {body}"
        );
        assert_eq!(w.claim(id).await?, before, "{act} wrote nothing");
    }
    let refused = |act: &str| {
        let class = "KRISHIV_COMPUTE_NOT_SUPPORTED_BY_BACKEND";
        serde_json::json!([format!("compute.{act}"), "failed", class])
    };
    assert_eq!(
        audit(&w).await?.0,
        ["start", "stop", "restart"].map(refused),
        "but each leaves its audit record"
    );
    Ok(())
}

fn class(body: &Value) -> &str {
    body["error"]["class"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn a_create_answers_the_compute_with_its_defaults_and_location() -> TestResult {
    let w = World::new().await?;
    // The same fields by position are refused: a create takes a JSON object only (create.rs).
    let (status, _, refused) = w
        .json("POST", &w.base(), &serde_json::json!(["etl", "S"]), None)
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let body = serde_json::json!({ "name": "etl", "size": "S" });
    let (status, headers, made) = w
        .json("POST", &w.base(), &body, Some(("idempotency-key", "k1")))
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(headers[header::LOCATION], format!("{}/etl", w.base()));
    assert_eq!(made["name"], "etl");
    assert_eq!(made["kind"], "shared");
    assert_eq!(made["profile"], "sql");
    assert_eq!(made["backend"], "local");
    assert_eq!(made["size"], "S");
    assert_eq!(made["state"], "stopped");
    assert_eq!(made["engine_setting"], "stable");
    assert_eq!(made["spark_version"], "4.1");
    // The shipped `sql` rule: ten minutes.
    assert_eq!(made["idle_timeout"], 600);
    assert_eq!(made["generation"], 1);
    assert_eq!(
        made["privileges"],
        serde_json::json!(["USE", "RUN", "MANAGE"])
    );
    assert_eq!(made["owner_principal"]["name"], "Asha");

    // The read finds it, by any case of the name; the claim row is there for `:start`.
    let (status, _, read) = w.read(&format!("{}/etl", w.base())).await?;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["id"], made["id"]);
    let (status, _, op) = w.post(&format!("{}/etl:start", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{op}");

    // The same key answers the same compute again; another key finds the name taken.
    let (status, _, again) = w
        .json("POST", &w.base(), &body, Some(("idempotency-key", "k1")))
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{again}");
    assert_eq!(again["id"], made["id"]);
    let (status, _, taken) = w
        .json(
            "POST",
            &w.base(),
            &serde_json::json!({ "name": "etl", "size": "S" }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{taken}");
    assert_eq!(class(&taken), "KRISHIV_COMPUTE_NAME_TAKEN");
    // Fable a0f785a75 finding 6: a DNS label is lowercase.
    let (status, _, upper) = w
        .json(
            "POST",
            &w.base(),
            &serde_json::json!({ "name": "ETL", "size": "S" }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{upper}");
    assert!(
        upper["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("lowercase")),
        "{upper}"
    );
    Ok(())
}

#[tokio::test]
async fn a_create_takes_a_job_a_registered_server_and_always_on() -> TestResult {
    let w = World::new().await?;
    let (status, _, job) = w
        .json(
            "POST",
            &w.base(),
            &serde_json::json!({ "name": "nightly", "size": "XS", "kind": "job" }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{job}");
    assert_eq!(job["profile"], "batch");
    assert_eq!(job["idle_timeout"], Value::Null);

    let (status, _, on) = w
        .json(
            "POST",
            &w.base(),
            &serde_json::json!({ "name": "bi", "size": "M", "idle_timeout": null,
                                 "engine_setting": "0.4", "limits": { "concurrency": 8 } }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{on}");
    assert_eq!(on["idle_timeout"], Value::Null);
    assert_eq!(on["engine_setting"], "0.4");
    assert_eq!(on["limits"]["concurrency"], 8);

    let (status, _, reg) = w
        .json(
            "POST",
            &w.base(),
            &serde_json::json!({ "name": "theirs", "size": "S", "backend": "registered",
                                 "url": "sc://spark.example.com/;use_ssl=true" }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{reg}");
    assert_eq!(reg["backend"], "registered");
    assert_eq!(reg["endpoints"]["spark_connect"], "spark.example.com:15002");
    assert_eq!(reg["endpoints_note"], "not_registered");
    // Idle stop does not apply to a server we do not start: none stored, whatever the profile's default.
    assert_eq!(reg["idle_timeout"], Value::Null);
    assert_eq!(reg["trusts_install_root"], false);
    assert_eq!(reg["trust_stale"], false);
    assert_eq!(job["trusts_install_root"], Value::Null);
    assert_eq!(job["trust_stale"], Value::Null);
    Ok(())
}

/// The field a `400` names (`details[0].field`).
fn field(answer: &Value) -> &str {
    answer["error"]["details"][0]["field"]
        .as_str()
        .unwrap_or("")
}

/// Fable b3a6c1fb3, nits 1, 3, 5 and 7: a registered compute's `PATCH` and its read-back.
#[tokio::test]
async fn a_registered_patch_keeps_or_resets_its_check_and_reads_back_its_trust() -> TestResult {
    let w = World::new().await?;
    let (status, _, reg) = w
        .json(
            "POST",
            &w.base(),
            &serde_json::json!({ "name": "theirs", "size": "S", "backend": "registered",
                                 "url": "sc://spark.example.com/;use_ssl=true",
                                 "limits": { "concurrency": 2 } }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{reg}");
    assert_eq!(reg["enforcement"]["concurrency"], "not_applicable");
    assert_eq!(reg["enforcement"]["time_limit_seconds"], Value::Null);
    let id = reg["id"]
        .as_str()
        .ok_or("an id")?
        .parse::<ComputeId>()?
        .as_uuid();
    let healthy = || {
        w.exec(
            "UPDATE computes SET health_ok = true, health_checked_at = now(), health_reason = NULL              WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            id,
        )
    };
    healthy().await?;
    let uri = format!("{}/theirs", w.base());
    let (_, _, c) = w.read(&uri).await?;
    assert_eq!(c["state"], "running", "{c}");
    let generation = c["generation"].clone();

    // `{}` writes nothing.
    let (status, _, same) = w.json("PATCH", &uri, &serde_json::json!({}), None).await?;
    assert_eq!(status, StatusCode::OK, "{same}");
    assert_eq!(same["generation"], generation);

    // A body that is not an object is refused before serde reads it by position (`[null]` would be
    // `idle_timeout: null`), and writes nothing (edit.rs).
    let (status, _, refused) = w
        .json("PATCH", &uri, &serde_json::json!([null]), None)
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (_, _, after) = w.read(&uri).await?;
    assert_eq!(after["generation"], generation, "{after}");

    // The trust alone, and the same `url`, keep the check; `GET` reads the trust back.
    let (status, _, trusted) = w
        .json(
            "PATCH",
            &uri,
            &serde_json::json!({ "trusts_install_root": true,
                                 "url": "sc://spark.example.com/;use_ssl=true" }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{trusted}");
    assert_eq!(trusted["trusts_install_root"], true);
    assert_eq!(trusted["state"], "running");
    let (_, _, c) = w.read(&uri).await?;
    assert_eq!(c["trusts_install_root"], true);
    assert_eq!(c["trust_stale"], false);
    assert_eq!(c["state"], "running");

    // A new `url` has not answered yet: `unreachable`, `not_checked`.
    let (status, _, moved) = w
        .json(
            "PATCH",
            &uri,
            &serde_json::json!({ "url": "sc://other.example.com:443/;use_ssl=true" }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(moved["state"], "unreachable");
    assert_eq!(moved["health_reason"], "not_checked");
    assert_eq!(moved["endpoints"]["spark_connect"], "other.example.com:443");
    assert_eq!(moved["trusts_install_root"], true);

    // A limit 0.1 took is kept and says it never applies; `null` is accepted for the one that is refused.
    let (status, _, kept) = w
        .json(
            "PATCH",
            &uri,
            &serde_json::json!({ "limits": { "time_limit_seconds": 60, "max_queued": null } }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(
        kept["enforcement"],
        serde_json::json!({ "concurrency": "not_applicable", "memory_per_query_bytes": null,
                            "time_limit_seconds": "not_applicable", "max_queued": null })
    );

    // `limits: null` removes every limit.
    let (status, _, open) = w
        .json("PATCH", &uri, &serde_json::json!({ "limits": null }), None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{open}");
    assert_eq!(open["limits"]["concurrency"], Value::Null);

    // A `null` that cannot remove anything, and an idle timeout, are refused naming the field; nothing written.
    let (_, _, before) = w.read(&uri).await?;
    for (body, name, want) in [
        (serde_json::json!({ "url": null }), "url", ""),
        (serde_json::json!({ "profile": null }), "profile", ""),
        (
            serde_json::json!({ "limits": { "max_queued": 0 } }),
            "limits",
            "KRISHIV_COMPUTE_LIMIT_INVALID",
        ),
        (
            serde_json::json!({ "engine_setting": null }),
            "engine_setting",
            "",
        ),
        (
            serde_json::json!({ "trusts_install_root": null }),
            "trusts_install_root",
            "",
        ),
        (
            serde_json::json!({ "idle_timeout": 600 }),
            "idle_timeout",
            "KRISHIV_COMPUTE_IDLE_TIMEOUT_NOT_APPLICABLE",
        ),
    ] {
        let (status, _, answer) = w.json("PATCH", &uri, &body, None).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
        assert_eq!(field(&answer), name, "{body}: {answer}");
        assert_eq!(class(&answer), want, "{body}: {answer}");
    }
    let (_, _, after) = w.read(&uri).await?;
    assert_eq!(after["generation"], before["generation"]);

    // The trust is a registered compute's only.
    w.compute("etl", "shared", 'e').await?;
    let (status, _, answer) = w
        .json(
            "PATCH",
            &format!("{}/etl", w.base()),
            &serde_json::json!({ "trusts_install_root": true }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(field(&answer), "trusts_install_root");
    Ok(())
}

#[tokio::test]
async fn a_create_and_an_edit_refuse_an_engine_the_install_does_not_have() -> TestResult {
    let w = World::with(ComputeRules {
        engines: Some(EngineCatalog::installed(Version::parse("0.3.1")?)),
        ..rules()?
    })
    .await?;
    for (name, setting) in [("a", "stable"), ("b", "0.3"), ("c", "0.3.1")] {
        let body = serde_json::json!({ "name": name, "size": "S", "engine_setting": setting });
        let (status, _, made) = w.json("POST", &w.base(), &body, None).await?;
        assert_eq!(status, StatusCode::CREATED, "{setting}: {made}");
    }
    let one = format!("{}/a", w.base());
    for setting in ["lts", "preview", "0.4", "0.3.0"] {
        let create = serde_json::json!({ "name": "d", "size": "S", "engine_setting": setting });
        let edit = serde_json::json!({ "engine_setting": setting });
        for (method, uri, body) in [("POST", &w.base(), &create), ("PATCH", &one, &edit)] {
            let (status, _, answer) = w.json(method, uri, body, None).await?;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{method} {setting}: {answer}"
            );
            assert_eq!(class(&answer), "KRISHIV_COMPUTE_ENGINE_VERSION_NOT_ALLOWED");
            assert!(
                answer.to_string().contains("0.3.1"),
                "names what it has: {answer}"
            );
        }
    }
    let (_, _, kept) = w.call("GET", &one, Some(w.principal), None).await?;
    assert_eq!(kept["engine_setting"], "stable");
    Ok(())
}

#[tokio::test]
async fn a_new_compute_stays_on_the_shipped_line_only_on_a_new_install() -> TestResult {
    let shipped = |v: &str| -> Result<ComputeRules, Box<dyn Error>> {
        Ok(ComputeRules {
            engines: Some(EngineCatalog::installed(Version::parse(v)?)),
            ..rules()?
        })
    };
    let mark = "INSERT INTO install_settings (key, value) VALUES ('computes.new_engine', 'line')";
    for (version, new_install, setting) in [
        ("0.3.1", false, "stable"),
        ("0.3.1", true, "0.3"),
        ("0.4.0-rc.1", true, "0.4.0-rc.1"),
    ] {
        let w = World::with(shipped(version)?).await?;
        if new_install {
            let mut tx = w.db.store.cross_organization().await?;
            sqlx::query(mark).execute(&mut *tx).await?;
            tx.commit().await?;
        }
        let body = serde_json::json!({ "name": "a", "size": "S" });
        let (status, _, made) = w.json("POST", &w.base(), &body, None).await?;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        assert_eq!(made["engine_setting"], setting, "{version}");
        assert_eq!(made["engine_fallback"], serde_json::Value::Null, "{made}");
    }
    Ok(())
}

#[tokio::test]
async fn a_compute_set_to_a_version_the_release_lost_says_what_it_runs() -> TestResult {
    let w = World::with(ComputeRules {
        engines: Some(EngineCatalog::installed(Version::parse("0.5.1")?)),
        ..rules()?
    })
    .await?;
    let body = serde_json::json!({ "name": "a", "size": "S", "engine_setting": "0.5" });
    let (status, _, made) = w.json("POST", &w.base(), &body, None).await?;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    // As a release with engine 0.4 left it.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE computes SET engine_setting = '0.4'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let one = format!("{}/a", w.base());
    let (_, _, seen) = w.call("GET", &one, Some(w.principal), None).await?;
    assert_eq!(seen["engine_setting"], "0.4");
    assert_eq!(seen["engine_fallback"], "0.5.1");
    Ok(())
}

#[tokio::test]
async fn a_refused_create_names_its_class_and_writes_nothing() -> TestResult {
    let w = World::new().await?;
    let cases = [
        (
            serde_json::json!({ "name": "default", "size": "S" }),
            StatusCode::CONFLICT,
            "KRISHIV_COMPUTE_NAME_RESERVED",
        ),
        (
            serde_json::json!({ "name": "system", "size": "S" }),
            StatusCode::BAD_REQUEST,
            "KRISHIV_NAME_RESERVED",
        ),
        (
            serde_json::json!({ "name": "a", "size": "XXL" }),
            StatusCode::BAD_REQUEST,
            "KRISHIV_COMPUTE_SIZE_UNKNOWN",
        ),
        (
            serde_json::json!({ "name": "a", "size": "S", "engine_setting": "latest" }),
            StatusCode::BAD_REQUEST,
            "KRISHIV_COMPUTE_ENGINE_SETTING_INVALID",
        ),
        (
            serde_json::json!({ "name": "a", "size": "S", "idle_timeout": 5 }),
            StatusCode::BAD_REQUEST,
            "KRISHIV_COMPUTE_IDLE_TIMEOUT_OUT_OF_RANGE",
        ),
        (
            serde_json::json!({ "name": "a", "size": "S", "kind": "job", "idle_timeout": 600 }),
            StatusCode::BAD_REQUEST,
            "KRISHIV_COMPUTE_IDLE_TIMEOUT_NOT_APPLICABLE",
        ),
        (
            serde_json::json!({ "name": "a", "size": "S", "limits": { "scan_bytes": 1 } }),
            StatusCode::BAD_REQUEST,
            "KRISHIV_COMPUTE_LIMIT_INVALID",
        ),
        (
            serde_json::json!({ "name": "a", "size": "S", "limits": { "max_queued_time_s": 60 } }),
            StatusCode::BAD_REQUEST,
            "KRISHIV_COMPUTE_LIMIT_INVALID",
        ),
        (
            serde_json::json!({ "name": "a", "size": "S", "backend": "docker" }),
            StatusCode::BAD_REQUEST,
            "KRISHIV_COMPUTE_BACKEND_UNAVAILABLE",
        ),
        (
            serde_json::json!({ "name": "a", "size": "S", "backend": "registered",
                             "url": "sc://h:1/;use_ssl=true;token=x" }),
            StatusCode::BAD_REQUEST,
            "KRISHIV_COMPUTE_URL_INVALID",
        ),
        (
            serde_json::json!({ "name": "a", "size": "S", "url": "sc://h/;use_ssl=true" }),
            StatusCode::BAD_REQUEST,
            "",
        ),
        (
            serde_json::json!({ "name": "a", "size": "S", "backend": "registered", "kind": "job",
                             "url": "sc://h/;use_ssl=true" }),
            StatusCode::BAD_REQUEST,
            "",
        ),
        (
            serde_json::json!({ "name": "a", "size": "S", "backend": "registered", "idle_timeout": 600,
                             "url": "sc://h/;use_ssl=true" }),
            StatusCode::BAD_REQUEST,
            "KRISHIV_COMPUTE_IDLE_TIMEOUT_NOT_APPLICABLE",
        ),
        (
            serde_json::json!({ "name": "a", "size": "S", "backend": "registered", "limits": { "max_queued": 3 },
                             "url": "sc://h/;use_ssl=true" }),
            StatusCode::BAD_REQUEST,
            "KRISHIV_COMPUTE_LIMIT_INVALID",
        ),
        (
            serde_json::json!({ "name": "-a", "size": "S" }),
            StatusCode::BAD_REQUEST,
            "",
        ),
        (
            serde_json::json!({ "name": "a", "size": "S", "kind": "pipeline" }),
            StatusCode::BAD_REQUEST,
            "",
        ),
        (
            serde_json::json!({ "name": "a", "size": "S", "workload": "storage-meter" }),
            StatusCode::BAD_REQUEST,
            "",
        ),
    ];
    for (body, status, want) in cases {
        let (got, _, answer) = w.json("POST", &w.base(), &body, None).await?;
        assert_eq!(got, status, "{body}: {answer}");
        assert_eq!(class(&answer), want, "{body}: {answer}");
    }
    w.access
        .1
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .in_operations_workspace = true;
    let (got, _, answer) = w
        .json(
            "POST",
            &w.base(),
            &serde_json::json!({ "name": "a", "size": "S" }),
            None,
        )
        .await?;
    assert_eq!(got, StatusCode::CONFLICT, "{answer}");
    assert_eq!(class(&answer), "KRISHIV_COMPUTE_WORKLOAD_NOT_ALLOWED");
    let (_, _, list) = w.read(&w.base()).await?;
    assert_eq!(list["items"], serde_json::json!([]));
    Ok(())
}

#[tokio::test]
async fn a_limit_stored_by_0_1_is_confirmed_by_a_patch_that_names_it() -> TestResult {
    // `World::compute` writes the row as 0.1 does: `concurrency` 4, without the column of confirmed limits.
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    let uri = format!("{}/etl", w.base());
    assert_eq!(w.confirmed(id).await?, Limits::default());

    // Another field, and another limit, leave it unconfirmed.
    let mut want = Limits::default();
    for change in [
        serde_json::json!({ "idle_timeout": 1200 }),
        serde_json::json!({ "limits": { "max_queued": 3 } }),
    ] {
        let (status, _, answer) = w.json("PATCH", &uri, &change, None).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["limits"]["concurrency"], 4);
        want.max_queued = answer["limits"]["max_queued"]
            .as_u64()
            .map(u32::try_from)
            .transpose()?;
        assert_eq!(w.confirmed(id).await?, want);
    }

    // Its name confirms it, with the value it has; `null` takes a limit out of both.
    let (status, _, answer) = w
        .json(
            "PATCH",
            &uri,
            &serde_json::json!({ "limits": { "concurrency": 4, "max_queued": null } }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    want = Limits {
        concurrency: Some(4),
        ..Limits::default()
    };
    assert_eq!(w.confirmed(id).await?, want);
    let (status, _, answer) = w
        .json("PATCH", &uri, &serde_json::json!({ "limits": null }), None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(w.confirmed(id).await?, Limits::default());

    // A compute created now has its limits confirmed.
    let (status, _, made) = w
        .json(
            "POST",
            &w.base(),
            &serde_json::json!({ "name": "new", "size": "S", "limits": { "concurrency": 2 } }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let made: ComputeId = made["id"].as_str().ok_or("an id")?.parse()?;
    want.concurrency = Some(2);
    assert_eq!(w.confirmed(made.as_uuid()).await?, want);
    Ok(())
}

#[tokio::test]
async fn auto_never_holds_a_field_that_a_person_named() -> TestResult {
    let w = World::new().await?;
    let uri = format!("{}/etl", w.base());
    let body = serde_json::json!({ "name": "etl", "size": "S", "auto": { "concurrency_max": 6 } });
    let (status, _, made) = w.json("POST", &w.base(), &body, None).await?;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["mode"], "auto");
    assert_eq!(made["pinned"], serde_json::json!([]));
    assert_eq!(made["auto"]["concurrency_max"], 6);
    assert_eq!(made["limits"]["concurrency"], Value::Null);
    assert_eq!(
        made["effective"],
        serde_json::json!({ "idle_timeout": 600, "concurrency": 6 })
    );
    // RT2-c: a local compute's members get the platform's group document, so Auto's value is in force from the
    // start: the first value it applies is `concurrency_max`, here 6.
    assert_eq!(made["enforcement"]["concurrency"], "locked");

    let id = made["id"]
        .as_str()
        .ok_or("an id")?
        .parse::<ComputeId>()?
        .as_uuid();
    let chosen = "UPDATE computes SET auto_values = '{\"idle_timeout\": 300, \"concurrency\": 5}' \
                  WHERE org_id = $1 AND workspace_id = $2 AND id = $3";
    w.exec(chosen, id).await?;
    w.running_member(id, "{}").await?;
    let (_, _, c) = w.read(&uri).await?;
    assert_eq!(c["idle_timeout"], 600);
    assert_eq!(
        c["effective"],
        serde_json::json!({ "idle_timeout": 300, "concurrency": 5 })
    );
    assert_eq!(c["idle_stop_at"], "2026-12-08T10:35:00Z");

    let steps = [
        // Lower bounds hold at once, and a field that no one named keeps Auto's value.
        (
            serde_json::json!({ "auto": { "concurrency_max": 4 }, "engine_setting": "lts" }),
            serde_json::json!([]),
            serde_json::json!({ "idle_timeout": 300, "concurrency": 4 }),
        ),
        (
            serde_json::json!({ "idle_timeout": 900 }),
            serde_json::json!(["idle_timeout"]),
            serde_json::json!({ "idle_timeout": 900, "concurrency": 4 }),
        ),
        // Given free again, the person's value is the one Auto starts from; another limit pins nothing.
        (
            serde_json::json!({ "pinned": [], "limits": { "max_queued": 3 } }),
            serde_json::json!([]),
            serde_json::json!({ "idle_timeout": 900, "concurrency": 4 }),
        ),
        (
            serde_json::json!({ "limits": { "concurrency": 9 } }),
            serde_json::json!(["concurrency"]),
            serde_json::json!({ "idle_timeout": 900, "concurrency": 9 }),
        ),
        (
            serde_json::json!({ "pinned": ["idle_timeout"], "limits": null, "auto": null }),
            serde_json::json!(["idle_timeout", "concurrency"]),
            serde_json::json!({ "idle_timeout": 900, "concurrency": null }),
        ),
    ];
    for (change, pinned, effective) in steps {
        let (status, _, c) = w.json("PATCH", &uri, &change, None).await?;
        assert_eq!(status, StatusCode::OK, "{change}: {c}");
        assert_eq!(c["pinned"], pinned, "{change}");
        assert_eq!(c["effective"], effective, "{change}");
    }

    // `fixed` drops Auto's values, and they do not come back with `auto`.
    let (status, _, c) = w
        .json("PATCH", &uri, &serde_json::json!({ "pinned": [] }), None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{c}");
    w.exec(chosen, id).await?;
    for mode in ["fixed", "auto"] {
        let (status, _, c) = w
            .json("PATCH", &uri, &serde_json::json!({ "mode": mode }), None)
            .await?;
        assert_eq!(status, StatusCode::OK, "{c}");
        assert_eq!(c["mode"], mode);
        assert_eq!(
            c["effective"],
            serde_json::json!({ "idle_timeout": 900, "concurrency": null })
        );
    }

    for (change, field) in [
        (serde_json::json!({ "mode": "cost" }), "mode"),
        (serde_json::json!({ "mode": "fast" }), "mode"),
        (serde_json::json!({ "mode": null }), "mode"),
        (serde_json::json!({ "pinned": ["size"] }), "pinned"),
        (
            serde_json::json!({ "auto": { "concurrency_max": 0 } }),
            "auto",
        ),
    ] {
        let (status, _, answer) = w.json("PATCH", &uri, &change, None).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{change}: {answer}");
        assert!(
            answer.to_string().contains(&format!("\"{field}\"")),
            "{answer}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_compute_of_0_1_and_a_registered_one_are_fixed() -> TestResult {
    let w = World::new().await?;
    w.compute("old", "shared", 'o').await?;
    let (_, _, c) = w.read(&format!("{}/old", w.base())).await?;
    assert_eq!(c["mode"], "fixed");
    assert_eq!(
        c["effective"],
        serde_json::json!({ "idle_timeout": 600, "concurrency": 4 })
    );

    let mut body = serde_json::json!({ "name": "far", "size": "S", "backend": "registered",
                                       "url": "sc://h/;use_ssl=true" });
    let (status, _, c) = w.json("POST", &w.base(), &body, None).await?;
    assert_eq!(status, StatusCode::CREATED, "{c}");
    assert_eq!(c["mode"], "fixed");
    let auto = serde_json::json!({ "mode": "auto" });
    let (status, _, c) = w
        .json("PATCH", &format!("{}/far", w.base()), &auto, None)
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{c}");
    // Bounds would do nothing there, so they are refused as `mode: auto` is (review of #43, P3 3); an empty or
    // removed `auto` is not a bound.
    let bounds = serde_json::json!({ "auto": { "concurrency_max": 8 } });
    let (status, _, c) = w
        .json("PATCH", &format!("{}/far", w.base()), &bounds, None)
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{c}");
    assert!(c.to_string().contains("takes no `auto` bounds"), "{c}");
    for nothing in [
        serde_json::json!({ "auto": null }),
        serde_json::json!({ "auto": {} }),
    ] {
        let (status, _, c) = w
            .json("PATCH", &format!("{}/far", w.base()), &nothing, None)
            .await?;
        assert_eq!(status, StatusCode::OK, "{nothing}: {c}");
    }
    body["name"] = "bounded".into();
    body["auto"] = serde_json::json!({ "idle_timeout_min_s": 120 });
    let (status, _, c) = w.json("POST", &w.base(), &body, None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{c}");
    body.as_object_mut().ok_or("body")?.remove("auto");
    body["name"] = "further".into();
    body["mode"] = "auto".into();
    let (status, _, c) = w.json("POST", &w.base(), &body, None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{c}");
    Ok(())
}

#[tokio::test]
async fn the_limits_are_locked_only_while_every_running_member_holds_them() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    let uri = format!("{}/etl", w.base());
    let change = serde_json::json!({ "limits": { "time_limit_seconds": 60, "max_queued": 3 } });
    let (status, _, after) = w.json("PATCH", &uri, &change, None).await?;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(
        after["enforcement"]["time_limit_seconds"], "pending",
        "no member yet"
    );
    assert_eq!(after["enforcement"]["max_queued"], "locked", "{after}");

    // A member on engine 0.4 takes `perQueryExecutionTimeLimit`.
    w.running_member(id, r#"{"spark_connect": "db.example:15002"}"#)
        .await?;
    let (_, _, c) = w.read(&uri).await?;
    for limit in ["time_limit_seconds", "max_queued"] {
        assert_eq!(c["enforcement"][limit], "pending", "no document yet: {c}");
    }
    // The pass wrote it the group document.
    w.hold_limits(id, "0.4.0").await?;
    let (_, _, c) = w.read(&uri).await?;
    for limit in ["time_limit_seconds", "max_queued"] {
        assert_eq!(c["enforcement"][limit], "locked", "{c}");
    }

    // A limit is edited: the member holds the older document until the pass writes the new one.
    let change = serde_json::json!({ "limits": { "max_queued": 5 } });
    let (status, _, c) = w.json("PATCH", &uri, &change, None).await?;
    assert_eq!(status, StatusCode::OK, "{c}");
    assert_eq!(c["enforcement"]["max_queued"], "pending", "{c}");
    w.hold_limits(id, "0.4.0").await?;
    let (_, _, c) = w.read(&uri).await?;
    assert_eq!(c["enforcement"]["max_queued"], "locked", "{c}");

    // A second live member on 0.2 would refuse the key, so its document leaves the limit out.
    w.running_member(id, r#"{"spark_connect": "db.example:15012"}"#)
        .await?;
    w.exec(
        "UPDATE compute_members SET engine_version = '0.2.1' WHERE org_id = $1 AND workspace_id = $2 \
         AND id = (SELECT id FROM compute_members WHERE compute_id = $3 \
                   AND client_endpoints->>'spark_connect' = 'db.example:15012')",
        id,
    )
    .await?;
    w.hold_limits(id, "0.2.1").await?;
    let (_, _, c) = w.read(&uri).await?;
    assert_eq!(c["enforcement"]["time_limit_seconds"], "pending", "{c}");
    assert_eq!(c["enforcement"]["max_queued"], "locked", "{c}");
    Ok(())
}

#[tokio::test]
async fn a_patch_merges_its_fields_bumps_the_generation_and_checks_if_match() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    let uri = format!("{}/etl", w.base());
    let (_, headers, before) = w.read(&uri).await?;
    let tag = headers[header::ETAG].to_str()?.to_owned();
    assert_eq!(before["limits"]["concurrency"], 4);

    let change = serde_json::json!({ "idle_timeout": 1200, "engine_setting": "lts",
                                     "limits": { "time_limit_seconds": 60, "max_queued": 0 } });
    let (status, headers, after) = w
        .json("PATCH", &uri, &change, Some(("if-match", &tag)))
        .await?;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(after["idle_timeout"], 1200);
    assert_eq!(after["engine_setting"], "lts");
    assert_eq!(
        after["limits"]["concurrency"], 4,
        "a merge keeps the other limits"
    );
    assert_eq!(after["limits"]["time_limit_seconds"], 60);
    assert_eq!(after["limits"]["max_queued"], 0);
    assert_eq!(
        after["enforcement"],
        serde_json::json!({ "concurrency": "pending", "memory_per_query_bytes": null,
                            "time_limit_seconds": "pending", "max_queued": "locked" }),
        "the group document holds the limits an admin named (max_queued), not one stored by 0.1 (concurrency); \
         no member enforces a time limit yet"
    );
    assert_eq!(
        after["generation"],
        before["generation"].as_i64().ok_or("gen")? + 1
    );
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");

    // The old tag is stale now; `null` removes one limit; a start in between also moves the tag.
    let (status, _, stale) = w
        .json(
            "PATCH",
            &uri,
            &serde_json::json!({ "idle_timeout": null }),
            Some(("if-match", &tag)),
        )
        .await?;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{stale}");
    let (status, _, cleared) = w
        .json(
            "PATCH",
            &uri,
            &serde_json::json!({ "limits": { "concurrency": null } }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["limits"]["concurrency"], Value::Null);
    let tag = format!("\"{}\"", cleared["generation"]);
    w.post(&format!("{uri}:start")).await?;
    let (status, _, _) = w
        .json(
            "PATCH",
            &uri,
            &serde_json::json!({ "idle_timeout": 900 }),
            Some(("if-match", &tag)),
        )
        .await?;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);

    // A batch profile takes no idle timeout; refused fields name themselves.
    let (status, _, batch) = w
        .json(
            "PATCH",
            &uri,
            &serde_json::json!({ "profile": "batch" }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{batch}");
    assert_eq!(batch["idle_timeout"], Value::Null);
    for (body, want) in [
        (serde_json::json!({ "name": "x" }), ""),
        (serde_json::json!({ "size": "M" }), ""),
        (serde_json::json!({ "url": "sc://h/;use_ssl=true" }), ""),
        (
            serde_json::json!({ "engine_setting": "newest" }),
            "KRISHIV_COMPUTE_ENGINE_SETTING_INVALID",
        ),
        (
            serde_json::json!({ "idle_timeout": 600 }),
            "KRISHIV_COMPUTE_IDLE_TIMEOUT_NOT_APPLICABLE",
        ),
        (
            serde_json::json!({ "limits": { "result_bytes": 5 } }),
            "KRISHIV_COMPUTE_LIMIT_INVALID",
        ),
    ] {
        let (status, _, answer) = w.json("PATCH", &uri, &body, None).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
        assert_eq!(class(&answer), want, "{body}: {answer}");
    }

    // MANAGE is needed; without USE the compute is absent.
    w.access.set(id, vec![Privilege::Use, Privilege::Run]);
    let (status, _, _) = w.json("PATCH", &uri, &serde_json::json!({}), None).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    w.access.set(id, vec![]);
    let (status, _, _) = w.json("PATCH", &uri, &serde_json::json!({}), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn a_delete_is_absent_at_once_cancels_its_operation_and_frees_the_name() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    let uri = format!("{}/etl", w.base());
    let (_, _, op) = w.post(&format!("{uri}:start")).await?;
    let op = op_id(&op)?;

    let (status, _, _) = w
        .call(
            "DELETE",
            &uri,
            Some(w.principal),
            Some(("if-match", "\"1\"")),
        )
        .await?;
    assert_eq!(
        status,
        StatusCode::PRECONDITION_FAILED,
        "the start moved the generation"
    );
    w.access.set(id, vec![Privilege::Use, Privilege::Run]);
    let (status, _, _) = w.call("DELETE", &uri, Some(w.principal), None).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    w.access
        .set(id, vec![Privilege::Use, Privilege::Run, Privilege::Manage]);
    // A pass holds the claim while the delete commits.
    w.pass_fence(id).await?;
    let due_before = w.due_at(id).await?;
    assert!(
        !w.router_states(id).await?.is_empty(),
        "the start published its rows"
    );
    let (status, _, _) = w
        .call(
            "DELETE",
            &uri,
            Some(w.principal),
            Some(("if-match", "\"2\"")),
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // Fable a0f785a75 finding 3: due again past the pass in flight, and the router's rows follow at commit: a
    // deleted compute with no member left has its names removed (`deleted` while members drain).
    assert!(w.due_at(id).await? > due_before);
    assert_eq!(w.router_states(id).await?, Vec::<String>::new());

    let (status, _, _) = w.read(&uri).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (cause, held, desired, _) = w.claim(id).await?;
    assert_eq!((cause, held, desired.as_str()), (None, None, "stopped"));
    assert_eq!(w.operation_state(&op).await?, "cancelled");
    let (status, _, _) = w.call("DELETE", &uri, Some(w.principal), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, again) = w
        .json(
            "POST",
            &w.base(),
            &serde_json::json!({ "name": "etl", "size": "S" }),
            None,
        )
        .await?;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "the name is free again: {again}"
    );
    Ok(())
}

/// The workspace's MCP compute (`workspace_agent_settings.default_mcp_compute_id`), `None` without a row.
async fn mcp_compute(w: &World) -> Result<Option<Uuid>, Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let id: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT default_mcp_compute_id FROM workspace_agent_settings WHERE org_id = $1 AND workspace_id = $2",
    )
    .bind(w.org)
    .bind(w.ws)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id.flatten())
}

/// An agent whose own default compute is `compute`.
async fn agent_with_default(w: &World, compute: Uuid) -> Result<Uuid, Box<dyn Error>> {
    let agent = Uuid::new_v4();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'agent', 'report', 'report')",
    )
    .bind(w.org)
    .bind(agent)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO agents (org_id, id, name_key, owner_id, purpose, created_by) \
         VALUES ($1, $2, 'report', $2, 'x', $2)",
    )
    .bind(w.org)
    .bind(agent)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO agent_workspace_limits (org_id, workspace_id, agent_id, default_compute_id, set_by) \
         VALUES ($1, $2, $3, $4, $3)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(agent)
    .bind(compute)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(agent)
}

#[tokio::test]
async fn setup_makes_default_started_owned_named_for_the_mcp_and_audited() -> TestResult {
    let w = World::new().await?;
    let api = ComputeApi::new(w.db.store.clone(), w.access.clone(), rules()?);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let made = api.make_default(&mut tx, w.org, w.ws, w.principal).await?;
    tx.commit().await?;
    let SetupCompute::Made(id) = made else {
        return Err(format!("the install offers `local`: {made:?}").into());
    };

    let uri = format!("{}/default", w.base());
    let (status, _, body) = w.read(&uri).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], ComputeId::from_uuid(id).to_string());
    assert_eq!(
        (
            &body["size"],
            &body["profile"],
            &body["kind"],
            &body["backend"]
        ),
        (
            &Value::from("XS"),
            &Value::from("sql"),
            &Value::from("shared"),
            &Value::from("local")
        ),
    );
    assert_eq!(body["engine_setting"], "stable");
    assert_eq!(
        body["owner_principal"]["id"],
        PersonId::from_uuid(w.principal).to_string()
    );
    assert_eq!(body["idle_timeout"], 600);
    // Started at once as a person's `:start`, and the workspace's MCP compute.
    let (cause, _, desired, _) = w.claim(id).await?;
    assert_eq!(
        (cause.as_deref(), desired.as_str()),
        (Some("start"), "stopped")
    );
    assert_eq!(mcp_compute(&w).await?, Some(id));

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let records: Vec<(String, Option<String>, Value)> = sqlx::query_as(
        "SELECT outcome, principal_id, details FROM audit_records \
         WHERE org_id = $1 AND workspace_id = $2 AND action = 'compute.create' AND compute_id = $3",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(ComputeId::from_uuid(id).to_string())
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(records.len(), 1, "{records:?}");
    let (outcome, principal, details) = &records[0];
    assert_eq!((outcome.as_str(), principal), ("allowed", &None));
    assert_eq!(details["actor"], "system");
    assert_eq!(details["reason"], "setup");

    // An ordinary compute after that: its delete clears the MCP compute, and the default of an agent that names it.
    let agent = agent_with_default(&w, id).await?;
    let (status, _, _) = w.call("DELETE", &uri, Some(w.principal), None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(mcp_compute(&w).await?, None);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let held: (Option<Uuid>, i64) = sqlx::query_as(
        "SELECT default_compute_id, version FROM agent_workspace_limits \
         WHERE org_id = $1 AND workspace_id = $2 AND agent_id = $3",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(agent)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(held, (None, 2));
    Ok(())
}

#[tokio::test]
async fn setup_takes_the_first_backend_it_starts_and_the_first_available_size_without_xs()
-> TestResult {
    let w = World::new().await?;
    let mut rules = rules()?;
    // `registered` first: the install still offers `local`, which the platform starts.
    rules.backends = vec!["registered".to_owned(), "local".to_owned()];
    // `XS` closed to new computes: the first available size of the list is taken.
    let mut sizes = SizeList::open_default().all().to_vec();
    sizes[0].available = false;
    sizes[1].available = false;
    rules.sizes = SizeList::new(sizes)?;
    let api = ComputeApi::new(w.db.store.clone(), w.access.clone(), rules);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let made = api.make_default(&mut tx, w.org, w.ws, w.principal).await?;
    tx.commit().await?;
    let SetupCompute::Made(id) = made else {
        return Err(format!("the install offers `local`: {made:?}").into());
    };
    let (status, _, body) = w.read(&format!("{}/default", w.base())).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], ComputeId::from_uuid(id).to_string());
    assert_eq!(
        (&body["backend"], &body["size"]),
        (&Value::from("local"), &Value::from("M"))
    );
    Ok(())
}

#[tokio::test]
async fn setup_makes_no_compute_without_a_backend_it_starts() -> TestResult {
    let w = World::new().await?;
    let mut registered = rules()?;
    registered.backends = vec!["registered".to_owned()];
    let mut none = rules()?;
    none.backends = Vec::new();
    for rules in [registered, none] {
        let api = ComputeApi::new(w.db.store.clone(), w.access.clone(), rules);
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let made = api.make_default(&mut tx, w.org, w.ws, w.principal).await?;
        tx.commit().await?;
        assert_eq!(made, SetupCompute::NotOffered);
    }
    let (status, _, body) = w.read(&w.base()).await?;
    assert_eq!(status, StatusCode::OK);
    let items = body
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("the list has an `items` array: {body}"))?;
    assert!(items.is_empty(), "{body}");
    assert_eq!(mcp_compute(&w).await?, None);
    Ok(())
}

#[tokio::test]
async fn the_sizes_are_the_installs_list_in_order_with_availability() -> TestResult {
    let w = World::new().await?;
    let uri = format!("/api/v1/w/{}/compute-sizes", WorkspaceId::from_uuid(w.ws));
    let (status, _, body) = w.read(&uri).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let names: Vec<&str> = body["items"]
        .as_array()
        .ok_or("items")?
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert_eq!(names, ["XS", "S", "M", "L", "XL"]);
    let xs = &body["items"][0];
    assert_eq!(
        (&xs["cpu"], &xs["machines"]),
        (&Value::from(4), &Value::from(1))
    );
    assert_eq!(xs["memory_bytes"], 16_u64 << 30);
    assert_eq!(xs["available"], true);
    assert!(xs["credits_per_hour"].is_null());
    assert!(xs.get("cost_per_hour").is_none(), "{xs}");
    let (status, _, _) = w.get(&uri, None, None).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
async fn the_installs_admission_settings_bound_a_start() -> TestResult {
    let mut rules = rules()?;
    rules.admission.queue_max_per_workspace = 1;
    rules.admission.queue_max_wait_s = 20;
    let w = World::with(rules).await?;
    let first = w.compute("one", "shared", 'e').await?;
    w.compute("two", "shared", 'f').await?;

    let (status, _, body) = w.post(&format!("{}/one:start", w.base())).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let mut admin = w.db.connect_admin().await?;
    let (entry, operation): (f64, f64) = sqlx::query_as(
        "SELECT extract(epoch FROM q.deadline - q.queued_at)::float8, \
                extract(epoch FROM c.operation_deadline - q.queued_at)::float8 \
         FROM compute_start_queue q JOIN compute_claims c USING (org_id, workspace_id, compute_id) \
         WHERE q.compute_id = $1",
    )
    .bind(first)
    .fetch_one(&mut admin)
    .await?;
    assert!((entry - 20.0).abs() < 1.0, "the entry waits {entry} s");
    assert!(
        operation < 300.0,
        "the operation follows the setting: {operation} s"
    );

    let (status, _, body) = w.post(&format!("{}/two:start", w.base())).await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"]["class"], "KRISHIV_COMPUTE_START_QUEUE_FULL");
    assert_eq!(body["error"]["details"]["reason"], "over_share", "{body}");
    assert!(w.metrics.render().contains(
        "krishiv_platform_admission_refused_total{class=\"interactive\",reason=\"over_share\"} 1\n"
    ));
    Ok(())
}

/// Two callers of `:start` wait on one operation: it lasts as long as the later one's wait, as the entry does.
#[tokio::test]
async fn a_start_that_joins_a_waiting_one_gives_the_operation_its_deadline() -> TestResult {
    let w = World::new().await?;
    let key = w.compute("one", "shared", 'e').await?;
    let uri = format!("{}/one:start", w.base());
    let (status, _, first) = w.post(&uri).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    // 290 of the first one's 300 seconds have passed.
    let mut admin = w.db.connect_admin().await?;
    for past in [
        "UPDATE compute_claims SET operation_deadline = operation_deadline - interval '290 seconds' \
         WHERE compute_id = $1",
        "UPDATE compute_start_queue SET deadline = deadline - interval '290 seconds' WHERE compute_id = $1",
    ] {
        sqlx::query(past).bind(key).execute(&mut admin).await?;
    }
    let (status, _, second) = w.post(&uri).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{second}");
    assert_eq!(second["id"], first["id"]);
    let (left, apart): (f64, f64) = sqlx::query_as(
        "SELECT extract(epoch FROM c.operation_deadline - now())::float8, \
                extract(epoch FROM c.operation_deadline - q.deadline)::float8 \
         FROM compute_start_queue q JOIN compute_claims c USING (org_id, workspace_id, compute_id) \
         WHERE q.compute_id = $1",
    )
    .bind(key)
    .fetch_one(&mut admin)
    .await?;
    assert!(left > 200.0, "{left} s left");
    assert!(
        apart.abs() < 0.01,
        "the entry and the operation end {apart} s apart"
    );
    Ok(())
}

/// Every audit record of the workspace, oldest first: `[action, outcome, reason_class]`, and the whole record.
async fn audit(w: &World) -> Result<(Vec<Value>, Vec<Value>), Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT jsonb_build_object('action', action, 'outcome', outcome, 'reason', reason_class, \
                'principal', principal_id, 'object', jsonb_build_array(object_kind, object_id, object_name), \
                'compute', compute_id, 'changes', changes, 'details', details)::text \
         FROM audit_records WHERE org_id = $1 AND workspace_id = $2 ORDER BY at",
    )
    .bind(w.org)
    .bind(w.ws)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let all = rows
        .iter()
        .map(|r| serde_json::from_str(r))
        .collect::<Result<Vec<Value>, _>>()?;
    let short = all
        .iter()
        .map(|r| serde_json::json!([r["action"], r["outcome"], r["reason"]]))
        .collect();
    Ok((short, all))
}

#[tokio::test]
async fn a_create_a_change_and_a_delete_each_leave_one_record() -> TestResult {
    let w = World::new().await?;
    let create = serde_json::json!({ "name": "etl", "size": "S" });
    let replay = Some(("idempotency-key", "create-etl"));
    for _ in 0..2 {
        let (status, _, body) = w.json("POST", &w.base(), &create, replay).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    // The name is taken: refused, and recorded as failed under the name asked for.
    let (status, _, _) = w.json("POST", &w.base(), &create, None).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let uri = format!("{}/ETL", w.base());
    let (_, _, made) = w.read(&uri).await?;
    let id = made["id"].as_str().ok_or("an id")?.to_owned();
    let change = serde_json::json!({ "idle_timeout": null, "engine_setting": "stable",
                                     "limits": { "time_limit_seconds": 60 } });
    let (status, _, body) = w.json("PATCH", &uri, &change, None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, _) = w.json("PATCH", &uri, &serde_json::json!({}), None).await?;
    assert_eq!(status, StatusCode::OK);
    let stale = Some(("if-match", "\"99\""));
    let idle = serde_json::json!({ "idle_timeout": 60 });
    let (status, _, _) = w.json("PATCH", &uri, &idle, stale).await?;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    let (status, _, _) = w.call("DELETE", &uri, Some(w.principal), stale).await?;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    let (status, _, _) = w.call("DELETE", &uri, Some(w.principal), None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (short, mut all) = audit(&w).await?;
    assert_eq!(
        short,
        [
            serde_json::json!(["compute.create", "allowed", null]),
            serde_json::json!(["compute.create", "failed", "KRISHIV_COMPUTE_NAME_TAKEN"]),
            serde_json::json!(["compute.update", "allowed", null]),
            serde_json::json!(["compute.update", "failed", "conflict"]),
            serde_json::json!(["compute.delete", "failed", "conflict"]),
            serde_json::json!(["compute.delete", "allowed", null]),
        ],
        "{all:#?}"
    );
    let failed: Vec<Value> = all
        .iter()
        .filter(|r| r["outcome"] == "failed")
        .map(|r| r["object"].clone())
        .collect();
    assert_eq!(
        failed,
        [
            serde_json::json!(["compute", null, "etl"]),
            serde_json::json!(["compute", id, null]),
            serde_json::json!(["compute", id, null]),
        ]
    );
    all.retain(|r| r["outcome"] == "allowed");
    for r in &all {
        assert_eq!(
            r["object"],
            serde_json::json!(["compute", id, "etl"]),
            "{r}"
        );
        assert_eq!(r["compute"], id.as_str(), "{r}");
        assert_eq!(
            r["principal"],
            PersonId::from_uuid(w.principal).to_string(),
            "{r}"
        );
    }
    // Only what changed: the engine setting was `stable` already; the person's `idle_timeout` pins that knob.
    let fields: Vec<&Value> = all[1]["changes"]
        .as_array()
        .ok_or("changes")?
        .iter()
        .map(|c| &c["field"])
        .collect();
    assert_eq!(fields, ["idle_timeout", "limits", "pinned"], "{}", all[1]);
    assert_eq!(all[1]["changes"][2]["after"], "idle_timeout", "{}", all[1]);
    assert_eq!(all[1]["changes"][0]["before"], "600", "{}", all[1]);
    assert_eq!(all[1]["changes"][0]["after"], Value::Null, "{}", all[1]);
    Ok(())
}

#[tokio::test]
async fn an_action_leaves_a_record_at_its_accept_and_one_at_its_end() -> TestResult {
    let w = World::new().await?;
    let id = w.compute("etl", "shared", 'e').await?;
    let uri = format!("{}/etl", w.base());
    // Ended by the loop's own call, as a failure.
    let (_, _, first) = w.post(&format!("{uri}:start")).await?;
    let held = w.claim(id).await?.1.ok_or("held")?;
    w.take_cause(id).await?;
    let fence = w.pass_fence(id).await?;
    let failed = Outcome::Failed(operations::start_failed(Some("image_missing")));
    assert_eq!(
        operations::end(&w.db.store, &w.key(id), fence, held, &failed).await?,
        EndAnswer::Ended
    );
    // A second end ends nothing and records nothing.
    operations::end(&w.db.store, &w.key(id), fence, held, &failed).await?;
    // A start the stop replaces; the stop has no live member, so it ends at once.
    let (_, _, second) = w.post(&format!("{uri}:start")).await?;
    let (_, _, stop) = w.post(&format!("{uri}:stop")).await?;
    assert_eq!(stop["state"], "succeeded", "{stop}");
    // Refused: a restart of a stopped compute.
    let (status, _, refused) = w.post(&format!("{uri}:restart")).await?;
    assert_eq!(status, StatusCode::CONFLICT);

    let (short, mut all) = audit(&w).await?;
    assert_eq!(
        short,
        [
            serde_json::json!(["compute.start", "allowed", null]),
            serde_json::json!(["compute.start", "failed", "KRISHIV_COMPUTE_START_FAILED"]),
            serde_json::json!(["compute.start", "allowed", null]),
            serde_json::json!(["compute.start", "failed", "cancelled"]),
            serde_json::json!(["compute.stop", "allowed", null]),
            serde_json::json!(["compute.stop", "allowed", null]),
            serde_json::json!(["compute.restart", "failed", class(&refused)]),
        ],
        "{all:#?}"
    );
    let compute = ComputeId::from_uuid(id).to_string();
    let restart = all.pop().ok_or("the restart's record")?;
    assert_eq!(
        restart["object"],
        serde_json::json!(["compute", compute, null])
    );
    let (first, second, stop) = (op_id(&first)?, op_id(&second)?, op_id(&stop)?);
    let ties: Vec<(&Value, &Value)> = all
        .iter()
        .map(|r| (&r["details"]["operation"], &r["details"]["state"]))
        .collect();
    assert_eq!(
        ties,
        [
            (&Value::from(first.as_str()), &Value::from("accepted")),
            (&Value::from(first.as_str()), &Value::from("failed")),
            (&Value::from(second.as_str()), &Value::from("accepted")),
            (&Value::from(second.as_str()), &Value::from("cancelled")),
            (&Value::from(stop.as_str()), &Value::from("accepted")),
            (&Value::from(stop.as_str()), &Value::from("succeeded")),
        ]
    );
    for r in &all {
        assert_eq!(r["principal"], PersonId::from_uuid(w.principal).to_string());
        assert_eq!(r["object"], serde_json::json!(["compute", compute, "etl"]));
        assert_eq!(r["compute"], compute.as_str());
    }
    Ok(())
}

/// Auto's loop (RT2-a1): a compute in mode `auto` with its idle timeout free (600 s, no bounds), its evidence counted
/// from a fixed day, and the loop's clock on that day.
mod auto_loop {
    use jiff::{SignedDuration, Timestamp};
    use krishiv_platform_computes::auto_idle::Reason;
    use krishiv_platform_computes::auto_loop::{AutoSteps, DecisionsRemoval};
    use krishiv_platform_store::queue::housekeeping::Work;

    use super::*;

    const S: SignedDuration = SignedDuration::from_secs(120);

    fn at(text: &str) -> Result<Timestamp, Box<dyn Error>> {
        Ok(text.parse::<Timestamp>()?)
    }

    async fn auto_compute(
        w: &World,
        name: &str,
        label: char,
    ) -> Result<ComputeKey, Box<dyn Error>> {
        let id = w.compute(name, "shared", label).await?;
        w.exec(
            "UPDATE computes SET mode = 'auto', pinned = '{}', auto_since = '2026-12-10T00:00:00Z' \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            id,
        )
        .await?;
        Ok(ComputeKey {
            org_id: w.org,
            workspace_id: w.ws,
            compute_id: id,
        })
    }

    /// An interval of a new member that a person started at `from`, ended by `reason` at `to` (open when `None`).
    async fn interval(
        w: &World,
        key: &ComputeKey,
        from: &str,
        to: Option<&str>,
        kind: &str,
    ) -> TestResult {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        sqlx::query(
            "INSERT INTO compute_intervals (org_id, workspace_id, id, compute_id, compute_name, member_id, size, \
             started_at, stopped_at, stop_reason, billable, bill_reason, start_kind, start_path) \
             VALUES ($1, $2, gen_random_uuid(), $3, 'c', gen_random_uuid(), 'small', $4::timestamptz, \
             $5::timestamptz, CASE WHEN $5::timestamptz IS NULL THEN NULL ELSE 'IdleStop' END, true, 'normal', \
             $6, 'cold')",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(key.compute_id)
        .bind(from)
        .bind(to)
        .bind(kind)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn stored(w: &World, key: &ComputeKey) -> Result<(Value, Value, String), Box<dyn Error>> {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let row: (Value, Value, String) = sqlx::query_as(
            "SELECT auto_values, auto_bounds, auto_since::text FROM computes WHERE id = $1",
        )
        .bind(key.compute_id)
        .fetch_one(&mut *tx)
        .await?;
        Ok(row)
    }

    fn steps(w: &World, max: u32) -> Result<AutoSteps, Box<dyn Error>> {
        Ok(AutoSteps::new(
            w.db.store.clone(),
            IdleRange::up_to(max)?,
            S,
            None,
        ))
    }

    #[tokio::test]
    async fn three_unused_stops_shorten_once_and_a_return_lengthens_again() -> TestResult {
        let w = World::new().await?;
        let key = auto_compute(&w, "etl", 'a').await?;
        let loop_ = steps(&w, 86_400)?;
        for (from, to) in [
            ("2026-12-10T08:00:00Z", "2026-12-10T08:30:00Z"),
            ("2026-12-10T09:00:00Z", "2026-12-10T09:30:00Z"),
        ] {
            interval(&w, &key, from, Some(to), "person").await?;
        }
        // Two unused stops: nothing.
        assert_eq!(loop_.step(&key, at("2026-12-10T11:00:00Z")?).await?, None);
        interval(
            &w,
            &key,
            "2026-12-10T10:00:00Z",
            Some("2026-12-10T10:30:00Z"),
            "person",
        )
        .await?;
        // The third is pending until 10:42 (T 600 s + S 120 s).
        assert_eq!(loop_.step(&key, at("2026-12-10T10:41:00Z")?).await?, None);
        let d = loop_
            .step(&key, at("2026-12-10T11:00:00Z")?)
            .await?
            .ok_or("a decision")?;
        assert_eq!((d.from, d.to, d.reason), (600, 450, Reason::Unused));
        assert_eq!(
            stored(&w, &key).await?.0,
            serde_json::json!({ "idle_timeout": 450 })
        );
        // The same three stops do not shorten again, past the 15 minutes too.
        assert_eq!(loop_.step(&key, at("2026-12-10T12:00:00Z")?).await?, None);
        // A crash restart after a new stop is no return; a person's start within T + S (450 + 120 s) is.
        interval(
            &w,
            &key,
            "2026-12-10T12:10:00Z",
            Some("2026-12-10T12:20:00Z"),
            "person",
        )
        .await?;
        interval(
            &w,
            &key,
            "2026-12-10T12:21:00Z",
            Some("2026-12-10T12:22:00Z"),
            "crash",
        )
        .await?;
        interval(&w, &key, "2026-12-10T12:29:00Z", None, "person").await?;
        let d = loop_
            .step(&key, at("2026-12-10T12:30:00Z")?)
            .await?
            .ok_or("a decision")?;
        // Longer by a half (675 s), but never above the compute's own 600 s without a bound.
        assert_eq!((d.from, d.to, d.reason), (450, 600, Reason::Returned));

        let (status, _, page) = w
            .read(&format!("{}/etl/decisions?page_size=1", w.base()))
            .await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["items"][0]["reason"], "idle_returned");
        assert_eq!(page["items"][0]["from"], 450);
        assert_eq!(page["items"][0]["to"], 600);
        let token = page["next_page_token"].as_str().ok_or("a next page")?;
        let (_, _, next) = w
            .read(&format!(
                "{}/etl/decisions?page_size=1&page_token={token}",
                w.base()
            ))
            .await?;
        assert_eq!(next["items"][0]["reason"], "idle_unused");
        assert_eq!(next["next_page_token"], Value::Null);
        Ok(())
    }

    #[tokio::test]
    async fn the_interval_holds_a_second_change_and_the_install_maximum_does_not() -> TestResult {
        let w = World::new().await?;
        let key = auto_compute(&w, "etl", 'b').await?;
        for h in ["08", "09", "10"] {
            let from = format!("2026-12-10T{h}:00:00Z");
            let to = format!("2026-12-10T{h}:30:00Z");
            interval(&w, &key, &from, Some(&to), "person").await?;
        }
        let d = steps(&w, 86_400)?
            .step(&key, at("2026-12-10T11:00:00Z")?)
            .await?;
        assert_eq!(d.map(|d| d.to), Some(450));
        // A return at once: held by the 15 minutes.
        interval(
            &w,
            &key,
            "2026-12-10T11:01:00Z",
            Some("2026-12-10T11:02:00Z"),
            "person",
        )
        .await?;
        interval(&w, &key, "2026-12-10T11:05:00Z", None, "person").await?;
        assert_eq!(
            steps(&w, 86_400)?
                .step(&key, at("2026-12-10T11:10:00Z")?)
                .await?,
            None
        );
        // The install's maximum lowered under Auto's 450 s: cut at once, outside the interval.
        let d = steps(&w, 300)?
            .step(&key, at("2026-12-10T11:11:00Z")?)
            .await?
            .ok_or("a repair")?;
        assert_eq!((d.from, d.to, d.reason), (450, 300, Reason::InstallMax));
        Ok(())
    }

    #[tokio::test]
    async fn a_pinned_timeout_or_a_fixed_compute_never_moves() -> TestResult {
        let w = World::new().await?;
        let key = auto_compute(&w, "etl", 'c').await?;
        for h in ["08", "09", "10"] {
            let from = format!("2026-12-10T{h}:00:00Z");
            let to = format!("2026-12-10T{h}:30:00Z");
            interval(&w, &key, &from, Some(&to), "person").await?;
        }
        let now = at("2026-12-10T11:00:00Z")?;
        for change in [
            "UPDATE computes SET pinned = '{idle_timeout}' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            "UPDATE computes SET pinned = '{}', mode = 'fixed' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        ] {
            w.exec(change, key.compute_id).await?;
            assert_eq!(steps(&w, 86_400)?.step(&key, now).await?, None, "{change}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_patch_starts_the_evidence_again_and_keeps_a_later_releases_keys() -> TestResult {
        let w = World::new().await?;
        let key = auto_compute(&w, "etl", 'd').await?;
        let uri = format!("{}/etl", w.base());
        w.exec(
            "UPDATE computes SET auto_bounds = '{\"later_bound\": 7}', \
                    auto_values = '{\"idle_timeout\": 500, \"later_value\": 1}' \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            key.compute_id,
        )
        .await?;
        // A start or a stop leaves the reset point.
        interval(
            &w,
            &key,
            "2026-12-10T08:00:00Z",
            Some("2026-12-10T08:30:00Z"),
            "person",
        )
        .await?;
        let (_, _, before) = stored(&w, &key).await?;
        assert!(before.starts_with("2026-12-10 00:00:00"), "{before}");
        // A change of the bounds: the evidence starts again, and the keys this version does not know stay.
        let change = serde_json::json!({ "auto": { "idle_timeout_min_s": 120 } });
        let (status, _, c) = w.json("PATCH", &uri, &change, None).await?;
        assert_eq!(status, StatusCode::OK, "{c}");
        let (values, bounds, since) = stored(&w, &key).await?;
        assert!(!since.starts_with("2026-12-10"), "{since}");
        assert_eq!(
            bounds,
            serde_json::json!({ "later_bound": 7, "idle_timeout_min_s": 120 })
        );
        assert_eq!(
            values,
            serde_json::json!({ "idle_timeout": 500, "later_value": 1 })
        );
        // `auto: null` removes every bound; `fixed` every value.
        for change in [
            serde_json::json!({ "auto": null }),
            serde_json::json!({ "mode": "fixed" }),
        ] {
            let (status, _, c) = w.json("PATCH", &uri, &change, None).await?;
            assert_eq!(status, StatusCode::OK, "{c}");
        }
        let (values, bounds, _) = stored(&w, &key).await?;
        assert_eq!(
            (values, bounds),
            (serde_json::json!({}), serde_json::json!({}))
        );
        Ok(())
    }

    #[tokio::test]
    async fn decisions_past_30_days_are_removed_and_a_hidden_compute_has_none() -> TestResult {
        let w = World::new().await?;
        let key = auto_compute(&w, "etl", 'e').await?;
        let insert = "INSERT INTO compute_auto_decisions (org_id, workspace_id, id, compute_id, decided_at, knob, \
                      from_value, to_value, reason) VALUES ($1, $2, gen_random_uuid(), $3, now() - interval '31 days', \
                      'idle_timeout', 600, 450, 'idle_unused')";
        w.exec(insert, key.compute_id).await?;
        w.exec(&insert.replace("31 days", "1 day"), key.compute_id)
            .await?;
        let mut tx = w.db.store.cross_organization().await?;
        let work = DecisionsRemoval;
        while matches!(
            work.run(&mut tx, Timestamp::now()).await?,
            krishiv_platform_store::queue::housekeeping::Step::More
        ) {}
        tx.commit().await?;
        let (_, _, page) = w.read(&format!("{}/etl/decisions", w.base())).await?;
        assert_eq!(page["items"].as_array().map(Vec::len), Some(1), "{page}");
        // RUN without USE: hidden, so absent.
        w.access.set(key.compute_id, vec![Privilege::Run]);
        let (status, _, _) = w.read(&format!("{}/etl/decisions", w.base())).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        Ok(())
    }

    #[tokio::test]
    async fn the_housekeeping_runs_a_step_for_every_auto_compute_and_counts_it() -> TestResult {
        let w = World::new().await?;
        let key = auto_compute(&w, "etl", 'f').await?;
        // A fixed compute beside it is not listed.
        w.compute("other", "shared", 'g').await?;
        for h in ["08", "09", "10"] {
            let from = format!("2026-12-10T{h}:00:00Z");
            let to = format!("2026-12-10T{h}:30:00Z");
            interval(&w, &key, &from, Some(&to), "person").await?;
        }
        let metrics = Arc::new(Metrics::new());
        let work = krishiv_platform_computes::auto_loop::auto_work(
            &w.db.store,
            IdleRange::up_to(86_400)?,
            S,
            Some(Arc::clone(&metrics)),
        );
        let names: Vec<&str> = work.iter().map(|p| p.name()).collect();
        assert_eq!(names, ["computes.auto", "computes.auto_decisions"]);
        assert_eq!(work[0].period(), SignedDuration::from_secs(60));
        assert!(format!("{:?}", steps(&w, 600)?).contains("AutoSteps"));
        let mut tx = w.db.store.cross_organization().await?;
        work[0].run(&mut tx, at("2026-12-10T11:00:00Z")?).await?;
        tx.commit().await?;
        assert_eq!(
            stored(&w, &key).await?.0,
            serde_json::json!({ "idle_timeout": 450 })
        );
        let text = metrics.render();
        assert!(
            text.contains("krishiv_platform_auto_decisions_total{knob=\"idle_timeout\",reason=\"idle_unused\"} 1"),
            "{text}"
        );
        Ok(())
    }

    /// Three stops, each a person's start of a new member at `HH:00` ended by an idle stop at `HH:30`.
    async fn stops_at(w: &World, key: &ComputeKey, hours: &[&str]) -> TestResult {
        for h in hours {
            let from = format!("2026-12-10T{h}:00:00Z");
            let to = format!("2026-12-10T{h}:30:00Z");
            interval(w, key, &from, Some(&to), "person").await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_return_at_the_ceiling_gives_way_to_the_unused_stops_after_it() -> TestResult {
        let w = World::new().await?;
        let key = auto_compute(&w, "etl", 'h').await?;
        // A stop at 08:30 that someone came back after at 08:31; then three stops no one came back after.
        interval(
            &w,
            &key,
            "2026-12-10T08:00:00Z",
            Some("2026-12-10T08:30:00Z"),
            "person",
        )
        .await?;
        interval(
            &w,
            &key,
            "2026-12-10T08:31:00Z",
            Some("2026-12-10T09:00:00Z"),
            "person",
        )
        .await?;
        stops_at(&w, &key, &["10", "11"]).await?;
        // The return asks for 900 s, but the ceiling is the compute's own 600 s: it gives way to the unused stops.
        let d = steps(&w, 86_400)?
            .step(&key, at("2026-12-10T12:00:00Z")?)
            .await?
            .ok_or("a decision")?;
        assert_eq!((d.from, d.to, d.reason), (600, 450, Reason::Unused));
        let (_, _, page) = w.read(&format!("{}/etl/decisions", w.base())).await?;
        let signals = &page["items"][0]["signals"];
        assert_eq!(
            (&signals["stops_returned"], &signals["stops_unused"]),
            (&serde_json::json!(1), &serde_json::json!(3)),
            "{page}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_return_never_lowers_a_persons_timeout_above_a_lowered_install_maximum() -> TestResult
    {
        let w = World::new().await?;
        let key = auto_compute(&w, "etl", 'i').await?;
        interval(
            &w,
            &key,
            "2026-12-10T08:00:00Z",
            Some("2026-12-10T08:30:00Z"),
            "person",
        )
        .await?;
        interval(&w, &key, "2026-12-10T08:31:00Z", None, "person").await?;
        // The compute's own 600 s, the install's maximum lowered to 300 s, no value of Auto's: nothing.
        assert_eq!(
            steps(&w, 300)?
                .step(&key, at("2026-12-10T09:00:00Z")?)
                .await?,
            None
        );
        assert_eq!(stored(&w, &key).await?.0, serde_json::json!({}));
        Ok(())
    }

    #[tokio::test]
    async fn a_repair_stops_at_the_minimum_and_is_not_written_twice() -> TestResult {
        let w = World::new().await?;
        let key = auto_compute(&w, "etl", 'j').await?;
        w.exec(
            "UPDATE computes SET auto_bounds = '{\"idle_timeout_min_s\": 400}', \
                    auto_values = '{\"idle_timeout\": 500}' \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            key.compute_id,
        )
        .await?;
        // The install's maximum lowered to 300 s, under the compute's minimum of 400 s: Auto's 500 s goes down to
        // the minimum, which is what the reads put in effect.
        let d = steps(&w, 300)?
            .step(&key, at("2026-12-10T09:00:00Z")?)
            .await?
            .ok_or("a repair")?;
        assert_eq!((d.from, d.to, d.reason), (500, 400, Reason::InstallMax));
        let (status, _, c) = w.read(&format!("{}/etl", w.base())).await?;
        assert_eq!(status, StatusCode::OK, "{c}");
        assert_eq!(c["effective"]["idle_timeout"], 400, "{c}");
        assert_eq!(
            steps(&w, 300)?
                .step(&key, at("2026-12-10T09:01:00Z")?)
                .await?,
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn the_loop_works_in_batches_and_a_locked_compute_fails_alone() -> TestResult {
        use krishiv_platform_computes::auto_loop::BATCH;
        use krishiv_platform_store::queue::housekeeping::Step;

        let w = World::new().await?;
        let mut keys = Vec::new();
        for (n, label) in ('k'..='z').take(usize::try_from(BATCH)? + 1).enumerate() {
            keys.push(auto_compute(&w, &format!("c{n}"), label).await?);
        }
        let metrics = Arc::new(Metrics::new());
        let loop_ = AutoSteps::new(
            w.db.store.clone(),
            IdleRange::up_to(86_400)?,
            S,
            Some(Arc::clone(&metrics)),
        );
        let now = at("2026-12-10T11:00:00Z")?;
        let mut tx = w.db.store.cross_organization().await?;
        assert_eq!(loop_.run(&mut tx, now).await?, Step::More);
        assert_eq!(loop_.run(&mut tx, now).await?, Step::Done);
        // A pass starts again from the first compute.
        assert_eq!(loop_.run(&mut tx, now).await?, Step::More);
        tx.rollback().await?;

        // One compute's claim row held by another transaction: its step fails after the lock timeout, counted, and
        // the next compute's step still runs.
        let (held, other) = (keys[0], keys[1]);
        stops_at(&w, &other, &["08", "09", "10"]).await?;
        let mut holder = w.db.store.workspace(w.org, w.ws).await?;
        sqlx::query("SELECT 1 FROM compute_claims WHERE compute_id = $1 FOR UPDATE")
            .bind(held.compute_id)
            .execute(&mut *holder)
            .await?;
        let fresh = AutoSteps::new(
            w.db.store.clone(),
            IdleRange::up_to(86_400)?,
            S,
            Some(Arc::clone(&metrics)),
        );
        let mut tx = w.db.store.cross_organization().await?;
        while fresh.run(&mut tx, now).await? == Step::More {}
        tx.rollback().await?;
        holder.rollback().await?;
        assert_eq!(
            stored(&w, &other).await?.0,
            serde_json::json!({ "idle_timeout": 450 })
        );
        let text = metrics.render();
        // Both of the held compute's steps wait on its claim row: the idle one and, its members taking the group
        // document, the concurrency one.
        assert!(
            text.contains("krishiv_platform_auto_step_errors_total 2"),
            "{text}"
        );
        Ok(())
    }

    /// RT2-a2: a member of `key`'s compute in `state`, and its id.
    async fn member(w: &World, key: &ComputeKey, state: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut admin = w.db.connect_admin().await?;
        sqlx::query(
            "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, accepts_new) \
             VALUES ($1, $2, $3, $4, 'small', $5, 'start', true)",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(id)
        .bind(key.compute_id)
        .bind(state)
        .execute(&mut admin)
        .await?;
        Ok(id)
    }

    /// A `query_live` row of `member`: running since `started` seconds before `now` (queued when `None`), submitted
    /// `submitted` seconds before it.
    async fn live(
        w: &World,
        key: &ComputeKey,
        member: Uuid,
        query: &str,
        now: Timestamp,
        submitted: i64,
        started: Option<i64>,
    ) -> TestResult {
        let ago = |s: i64| (now - SignedDuration::from_secs(s)).to_string();
        let mut admin = w.db.connect_admin().await?;
        sqlx::query(
            "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, \
             submitted_at, started_at, seq) VALUES ($1, $2, $3, 's', $4, $5, $6, $7::timestamptz, $8::timestamptz, 1)",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(key.compute_id.to_string())
        .bind(query)
        .bind(member.to_string())
        .bind(if started.is_some() { "running" } else { "queued" })
        .bind(ago(submitted))
        .bind(started.map(ago))
        .execute(&mut admin)
        .await?;
        Ok(())
    }

    /// Four 20-minute queries fill four slots and two wait behind them.
    async fn full_with_a_queue(
        w: &World,
        key: &ComputeKey,
        member: Uuid,
        now: Timestamp,
    ) -> TestResult {
        for n in 0..4 {
            live(w, key, member, &format!("r{n}"), now, 1200, Some(1200)).await?;
        }
        live(w, key, member, "q0", now, 400, None).await?;
        live(w, key, member, "q1", now, 30, None).await
    }

    async fn concurrency_of(w: &World) -> Result<Value, Box<dyn Error>> {
        let (status, _, c) = w.read(&format!("{}/etl", w.base())).await?;
        assert_eq!(status, StatusCode::OK, "{c}");
        Ok(c["effective"]["concurrency"].clone())
    }

    #[tokio::test]
    async fn concurrency_does_not_move_while_its_limit_is_pending() -> TestResult {
        use krishiv_platform_computes::auto_loop::{ConcurrencyStep, Hold};

        let w = World::new().await?;
        let key = auto_compute(&w, "etl", 'h').await?;
        // A Kubernetes compute's members do not take the group document yet (KB1-h).
        w.exec(
            "UPDATE computes SET backend = 'kubernetes' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            key.compute_id,
        )
        .await?;
        let now = Timestamp::now();
        let m = member(&w, &key, "running").await?;
        full_with_a_queue(&w, &key, m, now).await?;
        let mut windows = HashMap::new();
        assert_eq!(
            steps(&w, 86_400)?
                .concurrency_step(&key, now, &mut windows)
                .await?,
            ConcurrencyStep::Held(Hold::Pending)
        );
        assert!(windows.is_empty(), "no signal is read while pending");
        // The housekeeping counts the hold.
        let metrics = Arc::new(Metrics::new());
        let loop_ = AutoSteps::new(
            w.db.store.clone(),
            IdleRange::up_to(86_400)?,
            S,
            Some(Arc::clone(&metrics)),
        );
        let mut tx = w.db.store.cross_organization().await?;
        loop_.run(&mut tx, now).await?;
        tx.rollback().await?;
        let text = metrics.render();
        assert!(
            text.contains("krishiv_platform_auto_held_total{reason=\"pending\"} 1"),
            "{text}"
        );
        assert_eq!(concurrency_of(&w).await?, 4);
        Ok(())
    }

    #[tokio::test]
    async fn long_queries_that_fill_every_slot_raise_concurrency_once_in_force() -> TestResult {
        use krishiv_platform_computes::auto_loop::ConcurrencyStep;

        let w = World::new().await?;
        let key = auto_compute(&w, "etl", 'i').await?;
        let now = Timestamp::now();
        let m = member(&w, &key, "running").await?;
        // A dead member's two open rows count for nothing: alone they give no decision.
        let dead = member(&w, &key, "stopped").await?;
        live(&w, &key, dead, "d0", now, 600, Some(600)).await?;
        live(&w, &key, dead, "d1", now, 600, None).await?;
        let loop_ = steps(&w, 86_400)?;
        assert_eq!(
            loop_
                .concurrency_step(&key, now, &mut HashMap::new())
                .await?,
            ConcurrencyStep::Nothing
        );
        full_with_a_queue(&w, &key, m, now).await?;
        let step = loop_
            .concurrency_step(&key, now, &mut HashMap::new())
            .await?;
        let ConcurrencyStep::Changed(d) = step else {
            return Err(format!("{step:?}").into());
        };
        assert_eq!((d.from, d.to, d.reason), (4, 6, Reason::QueueWait));
        assert_eq!(concurrency_of(&w).await?, 6);
        let (_, _, page) = w.read(&format!("{}/etl/decisions", w.base())).await?;
        let item = &page["items"][0];
        assert_eq!(
            (&item["knob"], &item["reason"]),
            (&"concurrency".into(), &"queue_wait".into()),
            "{page}"
        );
        assert_eq!(item["signals"]["queries"], 6, "{page}");
        // The 15 minutes hold a second change.
        assert_eq!(
            loop_
                .concurrency_step(
                    &key,
                    now + SignedDuration::from_mins(1),
                    &mut HashMap::new()
                )
                .await?,
            ConcurrencyStep::Nothing
        );
        // A pinned `concurrency`, or a compute with no limit, never moves.
        for change in [
            "UPDATE computes SET pinned = '{concurrency}' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            "UPDATE computes SET pinned = '{}', limits = '{}', auto_values = '{}' \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        ] {
            w.exec(change, key.compute_id).await?;
            let later = now + SignedDuration::from_mins(20);
            assert_eq!(
                loop_
                    .concurrency_step(&key, later, &mut HashMap::new())
                    .await?,
                ConcurrencyStep::Nothing,
                "{change}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_change_of_the_limits_starts_the_concurrency_evidence_again() -> TestResult {
        use krishiv_platform_computes::auto_loop::ConcurrencyStep;

        let w = World::new().await?;
        krishiv_platform_store::records::partitions::ensure(&w.db.store).await?;
        let key = auto_compute(&w, "etl", 'k').await?;
        let now = Timestamp::now();
        let m = member(&w, &key, "running").await?;
        full_with_a_queue(&w, &key, m, now).await?;
        // A running row whose query ended 10 minutes ago lingers: it counts for nothing (review of #161, P3 3).
        live(&w, &key, m, "gone", now, 1200, Some(1200)).await?;
        let mut admin = w.db.connect_admin().await?;
        sqlx::query(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
             state, started_at, queued_ns, wall_ns, seq, ended_by) \
             VALUES ($1, $2, $3, 's', 'gone', $4::timestamptz, $5, 'finished', $4::timestamptz - interval '5 seconds', \
             0, 5000000000, 1, 'engine')",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(key.compute_id.to_string())
        .bind((now - SignedDuration::from_mins(10)).to_string())
        .bind(m.to_string())
        .execute(&mut admin)
        .await?;
        // A person's change of another limit starts the evidence again: the window is not yet wholly after it.
        let uri = format!("{}/etl", w.base());
        let change = serde_json::json!({ "limits": { "max_queued": 10 } });
        let (status, _, c) = w.json("PATCH", &uri, &change, None).await?;
        assert_eq!(status, StatusCode::OK, "{c}");
        let (_, _, since) = stored(&w, &key).await?;
        assert!(!since.starts_with("2026-12-10"), "{since}");
        let loop_ = steps(&w, 86_400)?;
        assert_eq!(
            loop_
                .concurrency_step(&key, now, &mut HashMap::new())
                .await?,
            ConcurrencyStep::Nothing
        );
        // Five minutes after the change, the same signals raise it; the lingering row is not among the queries.
        w.exec(
            "UPDATE computes SET auto_since = now() - interval '6 minutes' \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            key.compute_id,
        )
        .await?;
        let step = loop_
            .concurrency_step(&key, now, &mut HashMap::new())
            .await?;
        let ConcurrencyStep::Changed(d) = step else {
            return Err(format!("{step:?}").into());
        };
        assert_eq!((d.from, d.to), (4, 6));
        let (_, _, page) = w.read(&format!("{}/etl/decisions", w.base())).await?;
        assert_eq!(page["items"][0]["signals"]["queries"], 6, "{page}");
        Ok(())
    }

    #[tokio::test]
    async fn the_housekeeping_raises_concurrency_once_in_force() -> TestResult {
        let w = World::new().await?;
        let key = auto_compute(&w, "etl", 'l').await?;
        let now = Timestamp::now();
        let m = member(&w, &key, "running").await?;
        full_with_a_queue(&w, &key, m, now).await?;
        let metrics = Arc::new(Metrics::new());
        let loop_ = AutoSteps::new(
            w.db.store.clone(),
            IdleRange::up_to(86_400)?,
            S,
            Some(Arc::clone(&metrics)),
        );
        let mut tx = w.db.store.cross_organization().await?;
        loop_.run(&mut tx, now).await?;
        tx.rollback().await?;
        assert_eq!(concurrency_of(&w).await?, 6);
        let text = metrics.render();
        assert!(
            text.contains(
                "krishiv_platform_auto_decisions_total{knob=\"concurrency\",reason=\"queue_wait\"} 1"
            ),
            "{text}"
        );
        assert!(!text.contains("reason=\"pending\""), "{text}");
        Ok(())
    }

    #[tokio::test]
    async fn out_of_memory_aborts_in_two_slices_lower_concurrency() -> TestResult {
        use krishiv_platform_computes::auto_loop::{ConcurrencyStep, Hold};

        let w = World::new().await?;
        krishiv_platform_store::records::partitions::ensure(&w.db.store).await?;
        let key = auto_compute(&w, "etl", 'j').await?;
        let now = Timestamp::now();
        let m = member(&w, &key, "running").await?;
        let mut admin = w.db.connect_admin().await?;
        // Five ended queries, one a minute; the first and the fourth aborted out of memory, without usage columns.
        for n in 0..5_i64 {
            let ended = (now - SignedDuration::from_secs(30 + 60 * n)).to_string();
            let oom = n == 0 || n == 3;
            sqlx::query(
                "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
                 member_id, state, error_class, started_at, queued_ns, wall_ns, seq, ended_by) \
                 VALUES ($1, $2, $3, 's', $4, $5::timestamptz, $6, $7, $8, \
                 CASE WHEN $9 THEN NULL ELSE $5::timestamptz - interval '5 seconds' END, \
                 CASE WHEN $9 THEN NULL ELSE 0 END, CASE WHEN $9 THEN NULL ELSE 5000000000 END, $10, 'engine')",
            )
            .bind(w.org)
            .bind(w.ws)
            .bind(key.compute_id.to_string())
            .bind(format!("e{n}"))
            .bind(&ended)
            .bind(m.to_string())
            .bind(if oom { "failed" } else { "finished" })
            .bind(oom.then_some("KRISHIV_QUERY_ABORTED_OUT_OF_MEMORY"))
            .bind(oom)
            .bind(n + 1)
            .execute(&mut admin)
            .await?;
        }
        let loop_ = steps(&w, 86_400)?;
        let step = loop_
            .concurrency_step(&key, now, &mut HashMap::new())
            .await?;
        let ConcurrencyStep::Changed(d) = step else {
            return Err(format!("{step:?}").into());
        };
        assert_eq!((d.from, d.to, d.reason), (4, 3, Reason::Oom));
        let (_, _, page) = w.read(&format!("{}/etl/decisions", w.base())).await?;
        assert_eq!(page["items"][0]["signals"]["oom_aborts"], 2, "{page}");
        // A full compute with a queue beside one abort: the raise is held, not written.
        sqlx::query("DELETE FROM query_history WHERE query_id = 'e3'")
            .execute(&mut admin)
            .await?;
        sqlx::query("DELETE FROM compute_auto_decisions")
            .execute(&mut admin)
            .await?;
        full_with_a_queue(&w, &key, m, now).await?;
        assert_eq!(
            loop_
                .concurrency_step(&key, now, &mut HashMap::new())
                .await?,
            ConcurrencyStep::Held(Hold::Oom)
        );
        Ok(())
    }
}

/// What the routes that ask a member's engine answer.
mod engine_views {
    use super::*;

    const ENDPOINTS: &str = r#"{"spark_connect": "db.example:15002"}"#;

    fn session(id: &str, principal: Uuid, opened_at: i64, running: i64) -> proto::AdminSession {
        let at = |seconds| Some(proto::Timestamp { seconds, nanos: 0 });
        proto::AdminSession {
            session_id: id.to_owned(),
            principal: principal.to_string(),
            transport: "connect".to_owned(),
            state: "open".to_owned(),
            created: at(opened_at),
            last_active: at(opened_at + 60),
            queries_running: running,
            ..Default::default()
        }
    }

    fn ids<'a>(body: &'a Value, field: &str) -> Vec<&'a str> {
        body["items"]
            .as_array()
            .map(|items| items.iter().filter_map(|i| i[field].as_str()).collect())
            .unwrap_or_default()
    }

    /// A running compute `etl` and the fake engine of its member.
    async fn running(w: &World) -> Result<(Uuid, fake::Fake), Box<dyn Error>> {
        let id = w.compute("etl", "shared", 'e').await?;
        w.running_member(id, ENDPOINTS).await?;
        Ok((id, w.engine.serve().await?))
    }

    #[tokio::test]
    async fn every_view_refuses_in_the_same_order() -> TestResult {
        let w = World::new().await?;
        let id = w.compute("etl", "shared", 'e').await?;
        for view in ["queries", "sessions", "workload"] {
            let uri = format!("{}/etl/{view}", w.base());
            let refused = async |status: StatusCode, of: &str| -> TestResult {
                let (got, headers, body) = w.read(&uri).await?;
                assert_eq!((got, class(&body)), (status, of), "{view}: {body}");
                assert_eq!(headers[header::CACHE_CONTROL], "no-store", "{view}");
                Ok(())
            };
            refused(StatusCode::CONFLICT, "KRISHIV_COMPUTE_NOT_RUNNING").await?;
            w.exec(
                "UPDATE computes SET backend = 'registered', url = 'sc://spark.example:15002/;use_ssl=true' \
                 WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
                id,
            )
            .await?;
            refused(StatusCode::NOT_FOUND, "KRISHIV_COMPUTE_VIEW_UNAVAILABLE").await?;
            // Without `USE` it is a compute that is not there, whatever its engine.
            w.access.set(id, vec![Privilege::Run]);
            let (status, _, body) = w.read(&uri).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{view}: {body}");
            assert_ne!(class(&body), "KRISHIV_COMPUTE_VIEW_UNAVAILABLE", "{view}");
            assert_eq!(w.get(&uri, None, None).await?.0, StatusCode::UNAUTHORIZED);
            w.access
                .set(id, vec![Privilege::Manage, Privilege::Run, Privilege::Use]);
            w.exec(
                "UPDATE computes SET backend = 'local', url = NULL \
                 WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
                id,
            )
            .await?;
        }

        w.running_member(id, ENDPOINTS).await?;
        for view in ["queries", "sessions", "workload"] {
            // The member runs and nothing answers for it.
            let (status, _, body) = w.read(&format!("{}/etl/{view}", w.base())).await?;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{view}: {body}");
        }
        w.exec(
            "UPDATE compute_members SET engine_version = '0.2.1' \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
            id,
        )
        .await?;
        for view in ["queries", "sessions", "workload"] {
            let (status, _, body) = w.read(&format!("{}/etl/{view}", w.base())).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{view}: {body}");
            assert_eq!(class(&body), "KRISHIV_COMPUTE_VIEW_UNAVAILABLE", "{view}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn the_sessions_are_the_callers_own_without_manage_and_page_by_age() -> TestResult {
        let w = World::new().await?;
        let (id, fake) = running(&w).await?;
        let mut engines_own = session("engine", AGENT, 1, 0);
        "krishiv-platform".clone_into(&mut engines_own.principal);
        let mut closed = session("closed", w.principal, 2, 0);
        "closed".clone_into(&mut closed.state);
        fake.lock().admin_sessions = vec![
            session("third", w.principal, 1_766_000_300, 0),
            engines_own,
            closed,
            session("first", w.principal, 1_766_000_100, 1),
            session("second", AGENT, 1_766_000_200, 0),
        ];
        let uri = format!("{}/etl/sessions", w.base());
        let (status, headers, body) = w.read(&uri).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(ids(&body, "id"), ["first", "second", "third"], "{body}");
        assert_eq!(
            body["items"][0],
            json!({
                "id": "first",
                "principal": {"kind": "person", "id": PersonId::from_uuid(w.principal).to_string(),
                              "name": "Asha", "agent": false},
                "client": "pyspark",
                "opened_at": "2025-12-17T19:35:00Z",
                "running": true,
                "closable": true,
            })
        );
        assert_eq!(body["items"][1]["principal"]["agent"], true, "{body}");
        assert_eq!(body["items"][1]["idle_since"], "2025-12-17T19:37:40Z");

        let (_, _, page) = w.read(&format!("{uri}?page_size=2")).await?;
        assert_eq!(ids(&page, "id"), ["first", "second"]);
        let token = page["next_page_token"].as_str().ok_or("a next page")?;
        let (_, _, last) = w
            .read(&format!("{uri}?page_size=2&page_token={token}"))
            .await?;
        assert_eq!(ids(&last, "id"), ["third"], "{last}");
        assert_eq!(last["next_page_token"], Value::Null);

        w.access.set(id, vec![Privilege::Run, Privilege::Use]);
        let (_, _, own) = w.read(&uri).await?;
        assert_eq!(ids(&own, "id"), ["first", "third"], "{own}");
        w.access.set(id, vec![Privilege::Use]);
        assert_eq!(w.read(&uri).await?.0, StatusCode::FORBIDDEN);
        Ok(())
    }

    #[tokio::test]
    async fn a_close_ends_the_session_and_answers_its_operation() -> TestResult {
        let w = World::new().await?;
        let (id, fake) = running(&w).await?;
        fake.lock().admin_sessions = vec![
            session("mine", w.principal, 1_766_000_100, 0),
            session("theirs", AGENT, 1_766_000_200, 0),
        ];
        let state = |of: &str| {
            fake.lock()
                .admin_sessions
                .iter()
                .find(|s| s.session_id == of)
                .map(|s| s.state.clone())
        };
        let close = |of: &str| format!("{}/etl/sessions/{of}:close", w.base());

        // With `RUN` alone another's session is one that is not there, and stays open.
        w.access.set(id, vec![Privilege::Run, Privilege::Use]);
        assert_eq!(w.post(&close("none")).await?.0, StatusCode::NOT_FOUND);
        assert_eq!(audit(&w).await?.0, [] as [Value; 0]);
        assert_eq!(w.post(&close("theirs")).await?.0, StatusCode::NOT_FOUND);
        assert_eq!(state("theirs").as_deref(), Some("open"));
        assert_eq!(lacked(&w).await?, [compute_manage(id)]);
        assert_eq!(
            audit(&w).await?.0,
            [json!(["compute.session_close", "denied", "hidden_object"])]
        );
        let (status, _, body) = w.post(&close("mine")).await?;
        assert!(status.is_success(), "{status}: {body}");
        assert_eq!(w.operation_state(&op_id(&body)?).await?, "succeeded");
        assert_eq!(state("mine").as_deref(), Some("killed"));
        // Closed, it is not listed, so a second close finds none.
        assert_eq!(w.post(&close("mine")).await?.0, StatusCode::NOT_FOUND);

        w.access
            .set(id, vec![Privilege::Manage, Privilege::Run, Privilege::Use]);
        let (status, _, body) = w.post(&close("theirs")).await?;
        assert!(status.is_success(), "{status}: {body}");
        assert_eq!(state("theirs").as_deref(), Some("killed"));
        Ok(())
    }

    /// The compute and the privilege of each refusal's record.
    async fn lacked(w: &World) -> Result<Vec<(String, String)>, Box<dyn Error>> {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let rows = sqlx::query_as(
            "SELECT object_id, privilege FROM audit_records \
             WHERE org_id = $1 AND workspace_id = $2 AND outcome = 'denied' ORDER BY at",
        )
        .bind(w.org)
        .bind(w.ws)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }

    fn compute_manage(id: Uuid) -> (String, String) {
        (ComputeId::from_uuid(id).to_string(), "MANAGE".to_owned())
    }

    /// A query of `session`, running, as the fake engine lists it.
    fn query(state: &mut fake::State, id: &str, session: &str, by: Uuid) {
        // As a statement leaves it: the principal and its groups.
        state
            .owners
            .insert(session.to_owned(), format!("{by}|analysts,ops"));
        state.ops.insert(
            id.to_owned(),
            fake::Op {
                text: "select 1".to_owned(),
                responses: Vec::new(),
                state: proto::OPERATION_STATE_RUNNING,
                released: false,
                error: None,
                session: session.to_owned(),
                detached: std::time::Instant::now(),
                retry_buffer: None,
                first: 0,
                open: true,
            },
        );
    }

    #[tokio::test]
    async fn a_cancel_stops_the_query_and_answers_its_operation() -> TestResult {
        let w = World::new().await?;
        let (id, fake) = running(&w).await?;
        query(&mut fake.lock(), "mine", "s1", w.principal);
        query(&mut fake.lock(), "theirs", "s2", AGENT);
        let state = |of: &str| fake.lock().ops.get(of).map(|o| o.state);
        let cancel = |session: &str, of: &str| {
            format!("{}/etl/sessions/{session}/queries/{of}:cancel", w.base())
        };
        let running = Some(proto::OPERATION_STATE_RUNNING);
        let cancelled = Some(proto::OPERATION_STATE_CANCELLED);

        // With `RUN` alone another's query is one that is not there, and runs on.
        w.access.set(id, vec![Privilege::Run, Privilege::Use]);
        let (status, ..) = w.post(&cancel("s2", "theirs")).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(state("theirs"), running);
        // The refusal is recorded, on the compute.
        let (short, records) = audit(&w).await?;
        assert_eq!(
            short,
            [json!(["compute.query_cancel", "denied", "hidden_object"])]
        );
        assert_eq!(records.len(), 1, "{records:?}");
        assert_eq!(lacked(&w).await?, [compute_manage(id)]);
        // Nor is a query of another session than the one named; one that is not there leaves no record.
        let (status, ..) = w.post(&cancel("s2", "mine")).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(audit(&w).await?.0.len(), 1);
        let (status, _, body) = w.post(&cancel("s1", "mine")).await?;
        assert!(status.is_success(), "{status}: {body}");
        assert_eq!(w.operation_state(&op_id(&body)?).await?, "succeeded");
        assert_eq!(state("mine"), cancelled);
        // The accept and the end, each with its record.
        assert_eq!(
            audit(&w).await?.0[1..],
            [
                json!(["compute.query_cancel", "allowed", null]),
                json!(["compute.query_cancel", "allowed", null]),
            ]
        );

        w.access
            .set(id, vec![Privilege::Manage, Privilege::Run, Privilege::Use]);
        let (status, _, body) = w.post(&cancel("s2", "theirs")).await?;
        assert!(status.is_success(), "{status}: {body}");
        assert_eq!(state("theirs"), cancelled);
        Ok(())
    }

    #[tokio::test]
    async fn the_queries_are_the_callers_own_without_manage_and_page_by_age() -> TestResult {
        let w = World::new().await?;
        let (id, fake) = running(&w).await?;
        let at = |seconds| Some(proto::Timestamp { seconds, nanos: 0 });
        let of = |id: &str, session: &str, principal: Uuid, submitted: i64| proto::AdminQuery {
            query_id: id.to_owned(),
            session_id: session.to_owned(),
            principal: principal.to_string(),
            state: "queued".to_owned(),
            submitted: at(submitted),
            ..Default::default()
        };
        let mut first = of("q1", "s1", w.principal, 1_766_000_100);
        "running".clone_into(&mut first.state);
        "READ".clone_into(&mut first.statement_class);
        "SELECT * FROM t WHERE k = 'Ann' AND v > 10 -- Ann".clone_into(&mut first.text);
        first.started = at(1_766_000_160);
        let mut engines_own = of("q0", "s0", AGENT, 1);
        "krishiv-platform".clone_into(&mut engines_own.principal);
        fake.lock().admin_queries = vec![
            of("q3", "s1", w.principal, 1_766_000_300),
            engines_own,
            first,
            of("q2", "s2", AGENT, 1_766_000_200),
        ];
        let uri = format!("{}/etl/queries", w.base());
        let (status, headers, body) = w.read(&uri).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(ids(&body, "id"), ["q1", "q2", "q3"], "{body}");
        assert_eq!(
            body["items"][0],
            json!({
                "id": "q1",
                "session_id": "s1",
                "principal": {"kind": "person", "id": PersonId::from_uuid(w.principal).to_string(),
                              "name": "Asha", "agent": false},
                "state": "running",
                "statement_class": "READ",
                "text": "SELECT * FROM t WHERE k = ? AND v > ?  ",
                "submitted_at": "2025-12-17T19:35:00Z",
                "started_at": "2025-12-17T19:36:00Z",
            })
        );
        // One that waits has no start, and what the engine does not say is absent.
        assert_eq!(body["items"][1]["principal"]["agent"], true, "{body}");
        for absent in ["started_at", "statement_class", "text"] {
            assert_eq!(body["items"][1].get(absent), None, "{absent}: {body}");
        }

        let (_, _, page) = w.read(&format!("{uri}?page_size=2")).await?;
        assert_eq!(ids(&page, "id"), ["q1", "q2"]);
        let token = page["next_page_token"].as_str().ok_or("a next page")?;
        let (_, _, last) = w
            .read(&format!("{uri}?page_size=2&page_token={token}"))
            .await?;
        assert_eq!(ids(&last, "id"), ["q3"], "{last}");
        assert_eq!(last["next_page_token"], Value::Null);

        w.access.set(id, vec![Privilege::Run, Privilege::Use]);
        let (_, _, own) = w.read(&uri).await?;
        assert_eq!(ids(&own, "id"), ["q1", "q3"], "{own}");
        w.access.set(id, vec![Privilege::Use]);
        assert_eq!(w.read(&uri).await?.0, StatusCode::FORBIDDEN);
        Ok(())
    }

    /// An id is unique only within its session: the cancel stops the query of the session it names, and no other.
    #[tokio::test]
    async fn a_cancel_stops_the_query_of_the_session_it_names_alone() -> TestResult {
        let w = World::new().await?;
        let (_, fake) = running(&w).await?;
        {
            let mut state = fake.lock();
            query(&mut state, "q", "s1", w.principal);
            state.admin_queries = vec![listed("s2")];
        }
        let cancel =
            |session: &str| format!("{}/etl/sessions/{session}/queries/q:cancel", w.base());
        let state = || fake.lock().ops.get("q").map(|o| o.state);
        let (_, _, body) = w.read(&format!("{}/etl/queries", w.base())).await?;
        assert_eq!(ids(&body, "session_id"), ["s1", "s2"], "{body}");

        // The engine has no such query in `s2`, and the one of `s1` runs on.
        let (status, _, body) = w.post(&cancel("s2")).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(w.operation_state(&op_id(&body)?).await?, "failed");
        assert_eq!(state(), Some(proto::OPERATION_STATE_RUNNING));

        let (status, _, body) = w.post(&cancel("s1")).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(w.operation_state(&op_id(&body)?).await?, "succeeded");
        assert_eq!(state(), Some(proto::OPERATION_STATE_CANCELLED));
        Ok(())
    }

    /// The query ended after it was listed, and another session has its id: that session's query runs on.
    #[tokio::test]
    async fn a_query_that_ended_before_its_cancel_is_one_that_no_longer_runs() -> TestResult {
        let w = World::new().await?;
        let (_, fake) = running(&w).await?;
        let cancel = format!("{}/etl/sessions/s1/queries/q:cancel", w.base());
        {
            let mut state = fake.lock();
            state.admin_queries = vec![listed("s1")];
            query(&mut state, "q", "s2", AGENT);
            state.before_queries = Some(|state, answered| {
                if answered == 1 {
                    state.admin_queries.clear();
                }
            });
        }
        let (status, _, body) = w.post(&cancel).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(w.operation_state(&op_id(&body)?).await?, "succeeded");
        assert_eq!(fake.lock().queries_answered, 2);
        assert_eq!(
            fake.lock().ops.get("q").map(|o| o.state),
            Some(proto::OPERATION_STATE_RUNNING)
        );
        Ok(())
    }

    /// The query `q` of `session`, which the engine lists and does not find to cancel.
    fn listed(session: &str) -> proto::AdminQuery {
        proto::AdminQuery {
            query_id: "q".to_owned(),
            session_id: session.to_owned(),
            principal: AGENT.to_string(),
            state: "running".to_owned(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_query_the_engine_did_not_cancel_is_not_said_to_be() -> TestResult {
        let w = World::new().await?;
        let (_, fake) = running(&w).await?;
        let cancel = format!("{}/etl/sessions/s1/queries/q:cancel", w.base());
        fake.lock().admin_queries = vec![listed("s1")];
        let (status, _, body) = w.post(&cancel).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(w.operation_state(&op_id(&body)?).await?, "failed");
        assert_eq!(
            audit(&w).await?.0,
            [
                json!(["compute.query_cancel", "allowed", null]),
                json!(["compute.query_cancel", "failed", "conflict"]),
            ]
        );
        Ok(())
    }

    /// The engine's answer to the cancel is lost.
    #[tokio::test]
    async fn a_cancel_without_an_answer_is_looked_up_and_its_record_names_the_query() -> TestResult
    {
        let w = World::new().await?;
        let (_, fake) = running(&w).await?;
        let cancel = format!("{}/etl/sessions/s1/queries/q:cancel", w.base());
        {
            let mut state = fake.lock();
            state.cancel_unanswered = true;
            query(&mut state, "q", "s1", w.principal);
        }
        // The query is gone, so the engine did it.
        let (status, _, body) = w.post(&cancel).await?;
        assert!(status.is_success(), "{status}: {body}");
        assert_eq!(w.operation_state(&op_id(&body)?).await?, "succeeded");

        // It is still listed: nobody can say.
        {
            let mut state = fake.lock();
            query(&mut state, "q", "s1", w.principal);
            state.admin_queries = vec![listed("s1")];
        }
        let (status, _, body) = w.post(&cancel).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let operation = op_id(&body)?;
        assert_eq!(w.operation_state(&operation).await?, "failed");
        let (short, records) = audit(&w).await?;
        assert_eq!(
            short,
            [
                json!(["compute.query_cancel", "allowed", null]),
                json!(["compute.query_cancel", "allowed", null]),
                json!(["compute.query_cancel", "allowed", null]),
                json!(["compute.query_cancel", "failed", "unavailable"]),
            ]
        );
        assert_eq!(
            records[2]["details"],
            json!({ "operation": operation, "session": "s1", "query": "q" })
        );
        Ok(())
    }

    /// The answer is the operation as it was accepted, and a repeat of the request is that answer again.
    #[tokio::test]
    async fn a_repeated_cancel_answers_the_first_one() -> TestResult {
        let w = World::new().await?;
        let (_, fake) = running(&w).await?;
        query(&mut fake.lock(), "q", "s1", w.principal);
        let uri = format!("{}/etl/sessions/s1/queries/q:cancel", w.base());
        let again = Some(("idempotency-key", "k1"));
        let (status, _, first) = w.call("POST", &uri, Some(w.principal), again).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{first}");
        assert_eq!(first["state"], "running", "{first}");
        let (records, _) = audit(&w).await?;
        // A second query with this id: the repeat does not reach it.
        query(&mut fake.lock(), "q", "s1", w.principal);
        let (status, _, second) = w.call("POST", &uri, Some(w.principal), again).await?;
        assert_eq!((status, &second), (StatusCode::ACCEPTED, &first));
        assert_eq!(
            fake.lock().ops.get("q").map(|o| o.state),
            Some(proto::OPERATION_STATE_RUNNING)
        );
        assert_eq!(audit(&w).await?.0, records);
        Ok(())
    }

    /// The accept is committed before the engine is asked, so the end that a stopped process did not write is
    /// written later, once and with its record; a cancel under way is left alone.
    #[tokio::test]
    async fn a_cancel_left_without_its_end_is_ended() -> TestResult {
        let w = World::new().await?;
        let id = w.compute("etl", "shared", 'e').await?;
        let left = async |minutes: i64| -> Result<Uuid, Box<dyn Error>> {
            let operation = Uuid::new_v4();
            let mut tx = w.db.store.workspace(w.org, w.ws).await?;
            sqlx::query(
                "INSERT INTO operations (org_id, workspace_id, id, kind, state, target_type, target_id, created_by, \
                 created_at) VALUES ($1, $2, $3, 'compute.query_cancel', 'running', 'compute', $4, $5, \
                 now() - $6 * interval '1 minute')",
            )
            .bind(w.org)
            .bind(w.ws)
            .bind(operation)
            .bind(id)
            .bind(w.principal)
            .bind(minutes)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(operation)
        };
        let old = OperationId::from_uuid(left(6).await?).to_string();
        let fresh = OperationId::from_uuid(left(4).await?).to_string();
        let work = compute_api::query_cancels_work(&w.db.store);
        for _ in 0..2 {
            let mut tx = w.db.store.cross_organization().await?;
            let step = work.run(&mut tx, jiff::Timestamp::now()).await?;
            tx.commit().await?;
            assert_eq!(step, Step::Done);
            assert_eq!(w.operation_state(&old).await?, "failed");
            assert_eq!(w.operation_state(&fresh).await?, "running");
            assert_eq!(
                audit(&w).await?.0,
                [json!(["compute.query_cancel", "failed", "unavailable"])]
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn another_lists_page_token_is_refused() -> TestResult {
        let w = World::new().await?;
        let (_id, _fake) = running(&w).await?;
        let filters = page::filters_of(None);
        let session = vec![json!(1), json!("s1")];
        let query = vec![json!(1), json!("s1"), json!("q1")];
        for (list, key) in [
            ("queries", vec![json!("a name")]),
            ("queries", session),
            ("sessions", vec![json!("a name")]),
            ("sessions", query),
        ] {
            let token = page::encode(key, &filters, jiff::Timestamp::now());
            let uri = format!("{}/etl/{list}?page_token={}", w.base(), token.as_str());
            let (status, _, body) = w.read(&uri).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{list}: {body}");
            assert!(body.to_string().contains("page_token"), "{list}: {body}");
        }
        Ok(())
    }

    /// The reason and the actor of each session's end that was said.
    async fn closes(w: &World) -> Result<Vec<(String, Value)>, Box<dyn Error>> {
        let mut admin = w.db.connect_admin().await?;
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT data->>'reason', actor::text FROM outbox WHERE workspace_id = $1 \
             AND type = 'session.changed' AND data->>'state' = 'closed' ORDER BY id",
        )
        .bind(w.ws)
        .fetch_all(&mut admin)
        .await?;
        rows.into_iter()
            .map(|(reason, actor)| Ok((reason, serde_json::from_str(&actor)?)))
            .collect()
    }

    /// `session.changed` says `closed_by` in the transaction of a close that succeeds, and nothing when it fails.
    #[tokio::test]
    async fn a_close_says_who_closed_the_session() -> TestResult {
        const SESSION: &str = "a-session-with-a-grant-1";
        let w = World::new().await?;
        let id = w.compute("etl", "shared", 'e').await?;
        w.running_member(id, ENDPOINTS).await?;
        w.exec(
            "INSERT INTO session_grants (org_id, workspace_id, member_id, session_id, id_sha256, principal_id) \
             SELECT org_id, workspace_id, id, 'a-session-with-a-grant-1', decode(repeat('00', 32), 'hex'), \
             gen_random_uuid() FROM compute_members WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
            id,
        )
        .await?;
        let uri = format!("{}/etl/sessions/{SESSION}:close", w.base());
        // Nothing answers for the member yet.
        let (status, _, body) = w.post(&uri).await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(closes(&w).await?, []);

        let fake = w.engine.serve().await?;
        fake.lock().admin_sessions = vec![session(SESSION, AGENT, 1_766_000_100, 0)];
        let (status, _, body) = w.post(&uri).await?;
        assert!(status.is_success(), "{status}: {body}");
        let by = json!({ "principal_id": w.principal.to_string() });
        assert_eq!(closes(&w).await?, [("closed_by".to_owned(), by)]);
        Ok(())
    }

    #[tokio::test]
    async fn a_close_that_fails_leaves_its_record() -> TestResult {
        let w = World::new().await?;
        let id = w.compute("etl", "shared", 'e').await?;
        let uri = format!("{}/etl/sessions/any:close", w.base());
        let (status, _, body) = w.post(&uri).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        // The member runs and nothing answers for it.
        w.running_member(id, ENDPOINTS).await?;
        let (status, _, body) = w.post(&uri).await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(
            audit(&w).await?.0,
            [
                serde_json::json!([
                    "compute.session_close",
                    "failed",
                    "KRISHIV_COMPUTE_NOT_RUNNING"
                ]),
                serde_json::json!(["compute.session_close", "failed", "unavailable"]),
            ]
        );
        // Without the right to close, the one record is the access check's.
        w.access.set(id, vec![Privilege::Use]);
        assert_eq!(w.post(&uri).await?.0, StatusCode::FORBIDDEN);
        assert_eq!(
            audit(&w).await?.0[2..],
            [serde_json::json!([
                "compute.session_close",
                "denied",
                "permission_denied"
            ])]
        );
        Ok(())
    }

    #[tokio::test]
    async fn the_workload_shows_its_counters_with_manage_and_pages_by_the_engines_token()
    -> TestResult {
        let w = World::new().await?;
        let (id, fake) = running(&w).await?;
        fake.lock().resource_groups = ["root", "root.a", "root.b"]
            .map(|group| proto::ResourceGroup {
                group_id: group.to_owned(),
                running: Some(0),
                ..Default::default()
            })
            .into();
        let uri = format!("{}/etl/workload", w.base());
        let (status, headers, first) = w.read(&uri).await?;
        assert_eq!(status, StatusCode::OK, "{first}");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(ids(&first, "group_id"), ["root", "root.a"]);
        assert_eq!(first["items"][0]["running"], 0, "{first}");
        let token = first["next_page_token"].as_str().ok_or("a next page")?;
        let next = format!("{uri}?page_token={token}");
        let (_, _, last) = w.read(&next).await?;
        assert_eq!(ids(&last, "group_id"), ["root.b"], "{last}");
        assert_eq!(last["next_page_token"], Value::Null);

        // The counters are for `MANAGE`; the groups' settings for `USE`.
        w.access.set(id, vec![Privilege::Use]);
        let (_, _, settings) = w.read(&uri).await?;
        assert_eq!(ids(&settings, "group_id"), ["root", "root.a"]);
        assert_eq!(settings["items"][0]["running"], Value::Null, "{settings}");

        // A token the engine no longer knows, and one of a member that is gone, are the caller's to drop.
        fake.lock().resource_groups.clear();
        assert_eq!(w.read(&next).await?.0, StatusCode::BAD_REQUEST);
        w.exec(
            "UPDATE compute_members SET id = gen_random_uuid() \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
            id,
        )
        .await?;
        assert_eq!(w.read(&next).await?.0, StatusCode::BAD_REQUEST);
        Ok(())
    }

    #[tokio::test]
    async fn the_trust_roots_are_one_pem_answer() -> TestResult {
        let w = World::new().await?;
        let uri = format!("/api/v1/w/{}/trust-roots.pem", WorkspaceId::from_uuid(w.ws));
        assert_eq!(w.read(&uri).await?.0, StatusCode::SERVICE_UNAVAILABLE);
        w.engine.serve().await?;
        let (status, headers, _) = w.read(&uri).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "application/x-pem-file");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(w.get(&uri, None, None).await?.0, StatusCode::UNAUTHORIZED);
        Ok(())
    }
}

#[tokio::test]
async fn a_policy_refuses_a_create_past_it_and_the_compliance_list_names_what_breaks_one()
-> TestResult {
    let w = World::new().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) VALUES ($1, $2, 'person', 'Asha', 'asha', 'asha@example.com', 'asha@example.com')",
    )
    .bind(w.org)
    .bind(w.principal)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_policies (org_id, workspace_id, id, subject_id, subject_kind, sizes_allowed, max_computes) \
         VALUES ($1, $2, gen_random_uuid(), $3, 'person', ARRAY['XS'], 1)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.principal)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    // A size the policy does not list is refused, naming the field and the class; nothing is written.
    let (status, _, refused) = w
        .json(
            "POST",
            &w.base(),
            &serde_json::json!({ "name": "big", "size": "S" }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(class(&refused), "KRISHIV_COMPUTE_POLICY_VIOLATION");
    // One that it lists is made; a second is past `max_computes`.
    let (status, _, made) = w
        .json(
            "POST",
            &w.base(),
            &serde_json::json!({ "name": "one", "size": "XS" }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let (status, _, second) = w
        .json(
            "POST",
            &w.base(),
            &serde_json::json!({ "name": "two", "size": "XS" }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{second}");
    assert_eq!(class(&second), "KRISHIV_COMPUTE_POLICY_VIOLATION");

    // Nobody breaks the policy yet; a policy made stricter afterwards leaves the compute running but listed.
    let uri = format!(
        "/api/v1/w/{}/compute-policies/compliance",
        WorkspaceId::from_uuid(w.ws)
    );
    let (status, _, none) = w.read(&uri).await?;
    assert_eq!(status, StatusCode::OK, "{none}");
    assert_eq!(none["items"], serde_json::json!([]));
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE compute_policies SET sizes_allowed = ARRAY['S'] WHERE workspace_id = $1")
        .bind(w.ws)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, _, listed) = w.read(&uri).await?;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["items"][0]["name"], "one");
    // Ids in the answer are the public forms, so a client can open the compute and name its owner.
    assert_eq!(listed["items"][0]["compute_id"], made["id"]);
    assert_eq!(
        listed["items"][0]["owner_principal"],
        serde_json::json!({
            "kind": "person",
            "id": PersonId::from_uuid(w.principal).to_string(),
            "name": "Asha",
        })
    );
    assert_eq!(
        listed["items"][0]["violations"],
        serde_json::json!(["size"])
    );
    Ok(())
}

/// A person with one policy of `max_computes` and `sizes_allowed`, for the tests below.
async fn a_person_under_a_policy(w: &World, max: i32) -> Result<(), Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) VALUES ($1, $2, 'person', 'Asha', 'asha', 'asha@example.com', 'asha@example.com')",
    )
    .bind(w.org)
    .bind(w.principal)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_policies (org_id, workspace_id, id, subject_id, subject_kind, max_computes) \
         VALUES ($1, $2, gen_random_uuid(), $3, 'person', $4)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.principal)
    .bind(max)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn two_creates_at_once_past_max_computes_make_exactly_one() -> TestResult {
    let w = World::new().await?;
    a_person_under_a_policy(&w, 1).await?;
    let body = |name: &str| serde_json::json!({ "name": name, "size": "XS" });
    let (a, b) = (body("one"), body("two"));
    let base = w.base();
    let (first, second) = tokio::join!(
        w.json("POST", &base, &a, None),
        w.json("POST", &base, &b, None)
    );
    let mut statuses = [first?.0, second?.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::CONFLICT]);
    Ok(())
}

#[tokio::test]
async fn a_policy_is_checked_on_create_and_a_null_patch_removes_a_restriction() -> TestResult {
    let w = World::new().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) VALUES ($1, $2, 'person', 'Asha', 'asha', 'asha@example.com', 'asha@example.com')",
    )
    .bind(w.org)
    .bind(w.principal)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let uri = format!(
        "/api/v1/w/{}/compute-policies",
        WorkspaceId::from_uuid(w.ws)
    );
    let who = PersonId::from_uuid(w.principal).to_string();
    let refused = [
        (
            "sizes_allowed",
            serde_json::json!({ "sizes_allowed": ["nope"] }),
        ),
        ("sizes_allowed", serde_json::json!({ "sizes_allowed": [] })),
        ("max_size", serde_json::json!({ "max_size": "nope" })),
        (
            "profiles_allowed",
            serde_json::json!({ "profiles_allowed": ["nope"] }),
        ),
        (
            "profiles_allowed",
            serde_json::json!({ "profiles_allowed": [] }),
        ),
        ("idle_min", serde_json::json!({ "idle_min": 0 })),
        (
            "idle_max",
            serde_json::json!({ "idle_min": 600, "idle_max": 60 }),
        ),
    ];
    for (field, mut body) in refused {
        body["subject"] = serde_json::json!(who);
        let (status, _, answer) = w.json("POST", &uri, &body, None).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {answer}");
        assert!(answer.to_string().contains(field), "{field}: {answer}");
    }
    // A subject that is not in the organization.
    let stranger = PersonId::from_uuid(Uuid::new_v4()).to_string();
    let (status, _, answer) = w
        .json(
            "POST",
            &uri,
            &serde_json::json!({ "subject": stranger }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");

    // A made policy; a merge patch of `null` removes the restriction it names.
    let (status, headers, made) = w
        .json(
            "POST",
            &uri,
            &serde_json::json!({ "subject": who, "sizes_allowed": ["XS"], "max_computes": 3 }),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let one = format!("{uri}/{}", made["id"].as_str().ok_or("id")?);
    let tag = headers[header::ETAG].to_str()?.to_owned();
    let (status, _, patched) = w
        .json(
            "PATCH",
            &one,
            &serde_json::json!({ "sizes_allowed": null }),
            Some(("if-match", &tag)),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["sizes_allowed"], Value::Null);
    assert_eq!(patched["max_computes"], 3);
    Ok(())
}

#[tokio::test]
async fn a_job_compute_is_made_once_per_run_and_removed() -> TestResult {
    let w = World::new().await?;
    let api = ComputeApi::new(w.db.store.clone(), w.access.clone(), rules()?);
    let run_id = Uuid::now_v7();
    let size = rules()?
        .sizes
        .all()
        .first()
        .map(|s| s.name.clone())
        .ok_or("no size")?;
    let asked = NewJobCompute {
        org_id: w.org,
        workspace_id: w.ws,
        run_id,
        run_as: w.principal,
        size: &size,
        outside: Outside {
            plan: false,
            spending_cap: false,
            quota: false,
            org_certificate_issued: true,
            in_operations_workspace: false,
        },
    };
    // Two at once, as two copies of the scheduler ask.
    let (made, again) = tokio::join!(api.make_job_compute(&asked), api.make_job_compute(&asked));
    let made = started(made)?;
    assert_eq!(made, started(again)?, "one compute per run");

    let held = api.job_computes().await.map_err(|e| format!("{e:?}"))?;
    assert_eq!(
        held.iter()
            .map(|c| (c.run_id, c.key.compute_id))
            .collect::<Vec<_>>(),
        vec![(run_id, made)]
    );
    let uri = format!("{}/job-{}", w.base(), run_id.simple());
    let (status, _, body) = w.read(&uri).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["kind"], &body["state"], &body["profile"]),
        (&json!("job"), &json!("starting"), &json!("batch")),
        "{body}"
    );

    for _ in 0..2 {
        api.remove_job_compute(w.org, w.ws, run_id)
            .await
            .map_err(|e| format!("{e:?}"))?;
    }
    assert!(
        api.job_computes()
            .await
            .map_err(|e| format!("{e:?}"))?
            .is_empty()
    );
    let (status, _, _) = w.read(&uri).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A repaired run gets a new compute.
    let next = started(api.make_job_compute(&asked).await)?;
    assert_ne!(next, made);

    // A run repaired under another run-as identity does not take over the first one's compute.
    let other = NewJobCompute {
        run_as: Uuid::now_v7(),
        outside: asked.outside,
        ..asked
    };
    let theirs = started(api.make_job_compute(&other).await)?;
    assert_ne!(theirs, next);
    let held = api.job_computes().await.map_err(|e| format!("{e:?}"))?;
    assert_eq!(
        held.iter().map(|c| c.key.compute_id).collect::<Vec<_>>(),
        vec![theirs]
    );
    let gone = api
        .start_made_job_compute(w.org, w.ws, run_id, asked.run_as, &asked.outside)
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert!(gone.is_none());
    assert!(
        api.job_computes()
            .await
            .map_err(|e| format!("{e:?}"))?
            .is_empty()
    );
    Ok(())
}

fn started(answer: Result<Started, ApiError>) -> Result<Uuid, Box<dyn Error>> {
    answer
        .map_err(|e| format!("{e:?}"))?
        .map_err(|why| format!("refused: {why:?}").into())
}

/// A run of `w` that needs a compute of the smallest size.
fn job<'a>(w: &World, size: &'a str) -> NewJobCompute<'a> {
    NewJobCompute {
        org_id: w.org,
        workspace_id: w.ws,
        run_id: Uuid::now_v7(),
        run_as: w.principal,
        size,
        outside: Outside {
            plan: false,
            spending_cap: false,
            quota: false,
            org_certificate_issued: true,
            in_operations_workspace: false,
        },
    }
}

/// A run-as identity that may run nothing: no open of the test below comes as far as asking.
struct NoRun;

impl StatementAccess for NoRun {
    fn name_key(&self, name: &str) -> String {
        name.to_lowercase()
    }

    fn run<'a>(
        &'a self,
        _caller: &'a Caller,
        _recorder: &'a Recorder,
        _workspace_id: Uuid,
        _compute_id: Uuid,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>> {
        Box::pin(async { Ok(RunDecision::Hidden) })
    }

    fn run_again<'a>(
        &'a self,
        _owner: &'a krishiv_platform_computes::statements::Owner,
        _compute_id: Uuid,
        _record: RefusalRecord,
    ) -> BoxFuture<'a, Result<RunDecision, ApiError>> {
        Box::pin(async { Ok(RunDecision::Hidden) })
    }

    fn still_rests<'a>(
        &'a self,
        _owner: &'a krishiv_platform_computes::statements::Owner,
        _compute_id: Uuid,
        _rests: &'a RestsOn,
        _record: RefusalRecord,
    ) -> BoxFuture<'a, Result<Option<RefusedAgain>, ApiError>> {
        Box::pin(async { Ok(None) })
    }

    fn record_refusal<'a>(
        &'a self,
        _owner: &'a krishiv_platform_computes::statements::Owner,
        _compute_id: Uuid,
        _reason: &'static str,
        _chain: Option<&'a Value>,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async { Ok(()) })
    }

    fn record_hidden<'a>(
        &'a self,
        _caller: &'a Caller,
        _recorder: &'a Recorder,
        _workspace_id: Uuid,
        _compute_id: Uuid,
    ) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async { Ok(()) })
    }

    fn outside(&self, _org_id: Uuid) -> BoxFuture<'_, Result<Outside, ApiError>> {
        Box::pin(async {
            Ok(Outside {
                plan: false,
                spending_cap: false,
                quota: false,
                org_certificate_issued: true,
                in_operations_workspace: false,
            })
        })
    }
}

/// The task of a run opens its session as soon as the compute is made: its start has no slot yet, and the open waits.
#[tokio::test]
async fn a_task_session_waits_for_the_queued_start_of_its_job_compute() -> TestResult {
    let w = World::new().await?;
    let api = ComputeApi::new(w.db.store.clone(), w.access.clone(), rules()?);
    let asked = job(&w, "XS");
    let id = started(api.make_job_compute(&asked).await)?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let desired: String = sqlx::query_scalar("SELECT desired_state FROM computes WHERE id = $1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(desired, "stopped", "no slot yet");
    let sessions = ConnectSessions::new(
        w.db.store.clone(),
        ConnectEngine::plain(KEEP_EVERY),
        Arc::new(NoRun),
    );
    let session = TaskSession {
        org_id: w.org,
        workspace_id: w.ws,
        compute_id: id,
        session_id: Uuid::now_v7(),
        engine: None,
        run_as: w.principal,
        tags: std::collections::BTreeMap::new(),
    };
    assert_eq!(sessions.open(&session).await, OpenAnswer::NoAnswer);
    api.remove_job_compute(w.org, w.ws, asked.run_id)
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert_eq!(sessions.open(&session).await, OpenAnswer::Gone);
    Ok(())
}

#[tokio::test]
async fn a_job_compute_does_not_count_toward_max_computes() -> TestResult {
    let w = World::new().await?;
    a_person_under_a_policy(&w, 1).await?;
    let api = ComputeApi::new(w.db.store.clone(), w.access.clone(), rules()?);
    started(api.make_job_compute(&job(&w, "XS")).await)?;
    let body = serde_json::json!({ "name": "one", "size": "XS" });
    let (status, _, made) = w.json("POST", &w.base(), &body, None).await?;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    Ok(())
}

#[tokio::test]
async fn a_job_compute_is_held_to_the_size_of_the_run_as_policy_and_nothing_else() -> TestResult {
    let w = World::new().await?;
    a_person_under_a_policy(&w, 1).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    // `sql` only and XS only: a job compute is `batch`, so the profile does not hold it.
    sqlx::query(
        "UPDATE compute_policies SET sizes_allowed = ARRAY['XS'], profiles_allowed = ARRAY['sql'] \
         WHERE workspace_id = $1",
    )
    .bind(w.ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let api = ComputeApi::new(w.db.store.clone(), w.access.clone(), rules()?);
    assert_eq!(
        api.make_job_compute(&job(&w, "S"))
            .await
            .map_err(|e| format!("{e:?}"))?,
        Err(JobRefused::Policy)
    );
    assert!(
        api.job_computes()
            .await
            .map_err(|e| format!("{e:?}"))?
            .is_empty(),
        "a refused size leaves no compute"
    );
    let asked = job(&w, "XS");
    let id = started(api.make_job_compute(&asked).await)?;

    // A stricter policy afterwards does not take the compute already made from its run.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE compute_policies SET sizes_allowed = ARRAY['S'] WHERE workspace_id = $1")
        .bind(w.ws)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(started(api.make_job_compute(&asked).await)?, id);
    Ok(())
}

#[tokio::test]
async fn a_job_compute_the_gate_refuses_is_an_answer_not_a_failure() -> TestResult {
    let w = World::new().await?;
    let api = ComputeApi::new(w.db.store.clone(), w.access.clone(), rules()?);
    let mut asked = job(&w, "XS");
    asked.outside.quota = true;
    let refusal = JobRefused::Gate(GateRefusal::Stopped(StartRefusal::Quota));
    assert_eq!(
        api.make_job_compute(&asked)
            .await
            .map_err(|e| format!("{e:?}"))?,
        Err(refusal)
    );
    assert!(
        api.job_computes()
            .await
            .map_err(|e| format!("{e:?}"))?
            .is_empty(),
        "a refused start leaves no compute"
    );

    // One a person stopped is not handed to the run again.
    asked.outside.quota = false;
    let id = started(api.make_job_compute(&asked).await)?;
    let key = ComputeKey {
        org_id: w.org,
        workspace_id: w.ws,
        compute_id: id,
    };
    ask_stop(&w.db.store, &key, &asked.outside).await?;
    assert_eq!(
        api.make_job_compute(&asked)
            .await
            .map_err(|e| format!("{e:?}"))?,
        Err(JobRefused::Gate(GateRefusal::Stopped(
            StartRefusal::StoppedByUser
        )))
    );
    Ok(())
}

#[tokio::test]
async fn a_workspace_holds_at_most_500_job_computes() -> TestResult {
    let w = World::new().await?;
    let api = ComputeApi::new(w.db.store.clone(), w.access.clone(), rules()?);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, idle_timeout, owner_principal, created_by, job_run_id) \
         SELECT $1, $2, gen_random_uuid(), 'job-' || n, 'job-' || n, translate(lpad(n::text, 26, '0'), '0123456789', 'abcdefghij'), 'job', 'XS', 'batch', \
         'local', '4.1', 60, $3, $3, gen_random_uuid() FROM generate_series(1, $4) n",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(w.principal)
    .bind(MOST_JOB_COMPUTES)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(
        api.make_job_compute(&job(&w, "XS"))
            .await
            .map_err(|e| format!("{e:?}"))?,
        Err(JobRefused::Limit)
    );
    // A size the policy refuses is said as that, not as the limit: it does not pass by waiting.
    a_person_under_a_policy(&w, 1).await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE compute_policies SET sizes_allowed = ARRAY['XS'] WHERE workspace_id = $1")
        .bind(w.ws)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(
        api.make_job_compute(&job(&w, "S"))
            .await
            .map_err(|e| format!("{e:?}"))?,
        Err(JobRefused::Policy)
    );
    Ok(())
}

#[tokio::test]
async fn a_compute_of_kind_job_a_person_made_is_left_alone() -> TestResult {
    let w = World::new().await?;
    let api = ComputeApi::new(w.db.store.clone(), w.access.clone(), rules()?);
    w.compute("mine", "job", 'm').await?;
    assert!(
        api.job_computes()
            .await
            .map_err(|e| format!("{e:?}"))?
            .is_empty()
    );
    assert!(
        api.named_compute(w.org, w.ws, "mine")
            .await
            .map_err(|e| format!("{e:?}"))?
            .is_none(),
        "no job names a job compute"
    );
    Ok(())
}

/// `name` as a registered compute.
async fn registered(w: &World, name: &str, label: char) -> Result<Uuid, Box<dyn Error>> {
    let id = w.compute(name, "shared", label).await?;
    w.exec(
        "UPDATE computes SET backend = 'registered', url = 'sc://spark.example:15002/;use_ssl=true' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        id,
    )
    .await?;
    Ok(id)
}

#[tokio::test]
async fn report_tokens_are_made_listed_and_revoked() -> TestResult {
    let w = World::new().await?;
    let id = registered(&w, "ext", 'x').await?;
    let tokens = format!("{}/ext/report-tokens", w.base());
    let none = serde_json::json!({});

    let (status, _, made) = w.json("POST", &tokens, &none, None).await?;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let secret = made["secret"].as_str().ok_or("the token's text")?;
    assert!(secret.starts_with("krpt_"), "{secret}");
    let (_, _, second) = w.json("POST", &tokens, &none, None).await?;

    w.exec(
        "INSERT INTO compute_report_state (org_id, workspace_id, compute_id, day, rows_today, not_taken, \
         hour_started_at, last_report_at) \
         VALUES ($1, $2, $3, (now() AT TIME ZONE 'UTC')::date, 7, 2, now(), '2026-12-24T10:00:00Z')",
        id,
    )
    .await?;
    w.exec(
        "INSERT INTO compute_report_positions (org_id, workspace_id, compute_id, ring, segment, byte_offset, gaps, \
         lost_bytes) VALUES ($1, $2, $3, 'r1', 0, 9, 1, 30), ($1, $2, $3, 'r2', 0, 9, 2, 12)",
        id,
    )
    .await?;
    let (status, _, listed) = w.read(&tokens).await?;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(
        listed["items"],
        serde_json::json!([second["token"], made["token"]]),
        "the newest first"
    );
    assert!(!listed.to_string().contains("krpt_"), "{listed}");
    let reports = &listed["reports"];
    assert_eq!(
        (&reports["taken_today"], &reports["not_taken_today"]),
        (&serde_json::json!(7), &serde_json::json!(2))
    );
    assert_eq!(
        (&reports["gaps"], &reports["lost_bytes"]),
        (&serde_json::json!(3), &serde_json::json!(42))
    );
    let path = reports["path"].as_str().ok_or("the address")?;
    assert!(path.ends_with("/events:report"), "{path}");

    // Yesterday's counts are not today's.
    w.exec(
        "UPDATE compute_report_state SET day = day - 1 \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        id,
    )
    .await?;
    let (_, _, listed) = w.read(&tokens).await?;
    assert_eq!(listed["reports"]["taken_today"], 0);
    assert_eq!(listed["reports"]["not_taken_today"], 0);

    let first = made["token"]["id"].as_str().ok_or("the token's id")?;
    let (status, _, body) = w
        .call(
            "DELETE",
            &format!("{tokens}/{first}"),
            Some(w.principal),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (_, _, listed) = w.read(&tokens).await?;
    assert_eq!(listed["items"], serde_json::json!([second["token"]]));

    let (short, all) = audit(&w).await?;
    assert_eq!(
        short.iter().map(|r| &r[0]).collect::<Vec<_>>(),
        [
            "compute.report_token_create",
            "compute.report_token_create",
            "compute.report_token_revoke"
        ]
    );
    assert!(
        !serde_json::to_string(&all)?.contains(secret),
        "no record has the text"
    );
    Ok(())
}

#[tokio::test]
async fn a_live_report_token_is_listed_before_any_number_of_newer_expired_ones() -> TestResult {
    let w = World::new().await?;
    let id = registered(&w, "ext", 'x').await?;
    let live = Uuid::from_u128(1);
    // 0 is the live token, the oldest; 1..=100 are newer, a full list of them, and expired.
    w.exec(
        "INSERT INTO compute_report_tokens (org_id, workspace_id, compute_id, id, token_hash, created_by, created_at, \
         expires_at) \
         SELECT $1, $2, $3, lpad(to_hex(i + 1), 32, '0')::uuid, sha256(convert_to(i::text, 'UTF8')), $3, \
                now() - interval '2 days' + i * interval '1 second', \
                CASE WHEN i > 0 THEN now() - interval '1 hour' END \
         FROM generate_series(0, 100) AS i",
        id,
    )
    .await?;
    let (status, _, listed) = w.read(&format!("{}/ext/report-tokens", w.base())).await?;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let items = listed["items"].as_array().ok_or("the items")?;
    assert_eq!(items.len(), 100);
    assert_eq!(items[0]["id"], ReportTokenId::from_uuid(live).to_string());
    Ok(())
}

#[tokio::test]
async fn report_tokens_are_for_a_manager_of_a_registered_compute() -> TestResult {
    let w = World::new().await?;
    let id = registered(&w, "ext", 'x').await?;
    w.compute("etl", "shared", 'e').await?;
    let tokens = format!("{}/ext/report-tokens", w.base());
    let none = serde_json::json!({});

    let managed = format!("{}/etl/report-tokens", w.base());
    let (status, _, body) = w.json("POST", &managed, &none, None).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // Three may be live at once.
    let mut last = String::new();
    for _ in 0..3 {
        let (status, _, body) = w.json("POST", &tokens, &none, None).await?;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        last = body["token"]["id"].as_str().ok_or("an id")?.to_owned();
    }
    let (status, _, body) = w.json("POST", &tokens, &none, None).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let past = serde_json::json!({"expires_at": "2020-01-01T00:00:00Z"});
    let (status, _, body) = w.json("POST", &tokens, &past, None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    w.access.set(id, vec![Privilege::Run, Privilege::Use]);
    for (method, uri) in [
        ("GET", tokens.clone()),
        ("POST", tokens.clone()),
        ("DELETE", format!("{tokens}/{last}")),
    ] {
        let body = (method == "POST").then_some(&none);
        let (status, _, body) = w.send(method, &uri, Some(w.principal), None, body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method}: {body}");
    }
    Ok(())
}
