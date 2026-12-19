// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Dashboards and alerts against a real `krishiv server`: a dashboard's run, an alert's evaluation on request and the
//! housekeeping loop's own, over the routes, the statements module and the program certificate that `platformd` wires.
//! Only the access checks of the routes are stand-ins. Ignored by default (CI has no engine binary); run it with
//! `KRISHIV_PLATFORM_TEST_ENGINE=<krishiv binary> cargo nextest run -p platformd --run-ignored only -E 'binary(real_engine_alerts)'`.

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::http::uri::PathAndQuery;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use jiff::Timestamp;
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_computes::backend::MemberId;
use krishiv_platform_computes::local::server_name;
use krishiv_platform_computes::start::Outside;
use krishiv_platform_computes::statement_api::{
    self, ConnectEngine, RunDecision, StatementAccess, StatementApi,
};
use krishiv_platform_dashboards::alert_routes::mount_alerts;
use krishiv_platform_dashboards::evaluator::AlertEvaluator;
use krishiv_platform_dashboards::routes::{self, Dashboards};
use krishiv_platform_dashboards::{alert_api, alert_store};
use krishiv_platform_engine_client::CLIENT_TYPE;
use krishiv_platform_engine_client::client::{ACT_AS_GROUPS, ACT_AS_USER};
use krishiv_platform_engine_client::codec::ProstCodec;
use krishiv_platform_engine_client::proto::{
    ExecutePlanRequest, ExecutePlanResponse, Plan, Relation, Sql, UserContext,
};
use krishiv_platform_identity::authority::{
    Authority, ProgramCertificate, ROLE_STATEMENTS, WRITES_GROUP,
};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work as _};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{ApiError, PlatformId, WorkspaceId};
use platformd::program_engine::tls_source;
use serde_json::{Value, json};
use tonic::client::Grpc;
use tonic::transport::{Certificate, ClientTlsConfig, Endpoint, Identity};
use tower::ServiceExt as _;
use uuid::Uuid;

#[path = "real_engine/mod.rs"]
mod real_engine;
use real_engine::{Server, start};

type TestResult = Result<(), Box<dyn Error>>;

/// Two rows whose `n` adds up to 7.
const SEVEN: &str = "SELECT * FROM VALUES (3), (4) AS t(n)";
/// The looks at a statement or an evaluation before a test gives up, and the time between two.
const LOOKS: usize = 300;
const BETWEEN: Duration = Duration::from_millis(100);

/// Allows every request of the one caller; what a caller may see has its own tests.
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

impl HoldsCheck for Allow {
    fn holds<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async { Ok(true) })
    }
}

impl StatementAccess for Allow {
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
        Box::pin(async { Ok(RunDecision::Allowed) })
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

/// A workspace whose `default` compute has one running member, the real server; the routes; the alerts' loop.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    app: Router,
    evaluator: AlertEvaluator,
    authority: Arc<Authority>,
    member: Uuid,
    principal: Uuid,
    server: Server,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let now = SystemTime::now();
        let authority = Arc::new(Authority::create("install-test", now)?);
        let member = Uuid::new_v4();
        let server = start(&authority, &server_name(MemberId(member)), now).await?;
        let certificate = Arc::new(ProgramCertificate::new(
            Arc::clone(&authority),
            ROLE_STATEMENTS,
            now,
        )?);
        let engine = ConnectEngine::new(tls_source(certificate), Duration::from_secs(1));

        let db = TestDb::new().await?;
        let caller = Caller {
            org_id: Uuid::new_v4(),
            principal_id: Uuid::new_v4(),
        };
        let (org, ws, principal) = (caller.org_id, Uuid::new_v4(), caller.principal_id);
        workspace(&db, &caller, ws).await?;
        compute(&db, &caller, ws, member, &server.address.to_string()).await?;

        let store = db.store.clone();
        let mut statements = StatementApi::new(
            store.clone(),
            Arc::new(Allow),
            Arc::new(engine),
            Arc::new(SystemClock),
        );
        statements.start_poll = Duration::from_millis(20);
        statements.row_poll = Duration::from_millis(20);
        let table = RouteTable::new(
            routes::entries()
                .into_iter()
                .chain(alert_api::entries())
                .chain(statement_api::entries())
                .collect(),
        )
        .map_err(|p| format!("{p:?}"))?;
        let router = ApiRouter::<StatementApi>::new(table, Listener::Public)
            .access(Arc::new(Allow))
            .authenticate(Extension(caller))
            .idempotency(Idempotency::new(store.clone(), Arc::new(SystemClock)));
        let api = Dashboards::new(store.clone(), Arc::new(Allow), Arc::new(statements.clone()));
        let router = mount_alerts(
            routes::mount(router, &api)?,
            &api,
            Arc::new(statements.clone()),
        )?;
        let evaluator = AlertEvaluator::new(
            store,
            platformd::run_as::run_as(),
            Arc::new(statements.clone()),
            Arc::new(Metrics::new()),
        );
        Ok(Self {
            db,
            org,
            ws,
            app: statement_api::mount(router)?.finish(statements, FrameConfig::default())?,
            evaluator,
            authority,
            member,
            principal,
            server,
        })
    }

    fn path(&self, rest: &str) -> String {
        format!("/api/v1/w/{}/{rest}", WorkspaceId::from_uuid(self.ws))
    }

    /// The answer's body; another status than `expected` fails the test.
    async fn send(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
        expected: StatusCode,
    ) -> Result<Value, Box<dyn Error>> {
        let request = Request::builder().method(method).uri(uri);
        let request = match body {
            Some(b) => request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&b)?))?,
            None => request.body(Body::empty())?,
        };
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 22).await?;
        if status != expected {
            let text = String::from_utf8_lossy(&bytes);
            return Err(format!("{method} {uri}: {status} {text}").into());
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Creates an object and gives its path.
    async fn make(&self, collection: &str, body: Value) -> Result<String, Box<dyn Error>> {
        let uri = self.path(collection);
        let made = self
            .send("POST", &uri, Some(body), StatusCode::CREATED)
            .await?;
        let id = made["id"].as_str().ok_or("an object without an id")?;
        Ok(format!("{uri}/{id}"))
    }

    async fn query(&self, name: &str, sql: &str, parameters: Value) -> TestResult {
        let document = json!({"version": 1, "title": name, "sql": sql, "parameters": parameters});
        self.make("saved-queries", json!({"name": name, "document": document}))
            .await?;
        Ok(())
    }

    /// An alert on the saved query of the same name: the sum of `n` is over 5. Its path.
    async fn alert(&self, name: &str) -> Result<String, Box<dyn Error>> {
        let document = json!({
            "version": 1, "title": name, "saved_query": name, "every_minutes": 60,
            "condition": {
                "type": "threshold", "column": "n", "reduce": "sum", "operator": "gt", "threshold": 5
            }
        });
        let body = json!({"name": name, "document": document, "saved_query_version": 1});
        self.make("alerts", body).await
    }

    /// The statement once it has ended.
    async fn ended(&self, statement: &str) -> Result<Value, Box<dyn Error>> {
        let uri = self.path(&format!("statements/{statement}"));
        for _ in 0..LOOKS {
            let body = self.send("GET", &uri, None, StatusCode::OK).await?;
            if !matches!(body["state"].as_str(), Some("pending" | "running")) {
                return Ok(body);
            }
            tokio::time::sleep(BETWEEN).await;
        }
        Err(format!("{statement} did not end").into())
    }

    /// Makes every alert due now.
    async fn due(&self) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query("UPDATE alert_states SET next_due_at = now() - interval '1 second'")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Runs `text` on the engine as the caller in a session that may write; the statement routes' sessions only read.
    async fn write(&self, text: &str) -> TestResult {
        let program = self
            .authority
            .issue_program(ROLE_STATEMENTS, SystemTime::now())?;
        let channel = Endpoint::from_shared(format!("https://{}", self.server.address))?
            .tls_config(
                ClientTlsConfig::new()
                    .ca_certificate(Certificate::from_pem(self.authority.root_pem()))
                    .identity(Identity::from_pem(&program.chain_pem, &*program.key_pem))
                    .domain_name(server_name(MemberId(self.member))),
            )?
            .connect()
            .await?;
        let mut grpc = Grpc::new(channel);
        grpc.ready().await?;
        let mut request = tonic::Request::new(ExecutePlanRequest {
            session_id: Uuid::new_v4().to_string(),
            user_context: Some(UserContext {
                user_id: self.principal.to_string(),
                user_name: String::new(),
            }),
            plan: Some(Plan {
                root: Some(Relation {
                    sql: Some(Sql {
                        query: text.to_owned(),
                        named_arguments: Vec::new(),
                        pos_arguments: Vec::new(),
                    }),
                    catalog: None,
                }),
            }),
            client_type: Some(CLIENT_TYPE.to_owned()),
            request_options: Vec::new(),
            operation_id: Some(Uuid::new_v4().to_string()),
        });
        let metadata = request.metadata_mut();
        metadata.insert(ACT_AS_USER, self.principal.to_string().parse()?);
        metadata.insert(ACT_AS_GROUPS, WRITES_GROUP.parse()?);
        let mut answers = grpc
            .server_streaming(
                request,
                PathAndQuery::from_static("/spark.connect.SparkConnectService/ExecutePlan"),
                ProstCodec::<ExecutePlanRequest, ExecutePlanResponse>::default(),
            )
            .await?
            .into_inner();
        while answers.message().await?.is_some() {}
        Ok(())
    }

    /// Passes of the housekeeping loop until the alert has one evaluation.
    async fn evaluated(&self, alert: Uuid) -> Result<alert_store::EvaluationRow, Box<dyn Error>> {
        self.evaluated_times(alert, 1).await
    }

    /// Passes of the housekeeping loop until the alert has `times` evaluations; the newest.
    async fn evaluated_times(
        &self,
        alert: Uuid,
        times: usize,
    ) -> Result<alert_store::EvaluationRow, Box<dyn Error>> {
        for _ in 0..LOOKS {
            let mut tx = self.db.store.cross_organization().await?;
            let step = self.evaluator.run(&mut tx, Timestamp::now()).await?;
            assert_eq!(step, Step::Done);
            tx.commit().await?;
            let mut tx = self.db.store.workspace(self.org, self.ws).await?;
            let at = (self.org, self.ws);
            let mut kept = alert_store::evaluations(&mut tx, at, alert, None, 10).await?;
            tx.rollback().await?;
            assert!(kept.len() <= times, "one due time, one evaluation");
            if kept.len() == times {
                return Ok(kept.swap_remove(0));
            }
            tokio::time::sleep(BETWEEN).await;
        }
        Err(format!("{alert} was not evaluated {times} times").into())
    }

    async fn id_of(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let id = sqlx::query_scalar("SELECT id FROM alerts WHERE name = $1")
            .bind(name)
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        Ok(id)
    }
}

/// An organization with the caller, who may use its one workspace.
async fn workspace(db: &TestDb, caller: &Caller, ws: Uuid) -> TestResult {
    let label = format!("w{}", ws.simple());
    let mut tx = db.store.organization(caller.org_id).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(caller.org_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, 'w', 'w', $3, 'local', 'active')",
    )
    .bind(caller.org_id)
    .bind(ws)
    .bind(&label)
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
    tx.commit().await?;
    let mut tx = db.store.workspace(caller.org_id, ws).await?;
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
    )
    .bind(caller.org_id)
    .bind(ws)
    .bind(caller.principal_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         VALUES ($1, $2, gen_random_uuid(), 'workspace', $2::text, 'USE', '', $3, $3)",
    )
    .bind(caller.org_id)
    .bind(ws)
    .bind(caller.principal_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The compute a query that names none runs on, the caller's own, with `member` running at `address`.
async fn compute(
    db: &TestDb,
    caller: &Caller,
    ws: Uuid,
    member: Uuid,
    address: &str,
) -> TestResult {
    let id = Uuid::new_v4();
    let mut tx = db.store.workspace(caller.org_id, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, 'default', 'default', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', \
         '4.1', $4, $4)",
    )
    .bind(caller.org_id)
    .bind(ws)
    .bind(id)
    .bind(caller.principal_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3)",
    )
    .bind(caller.org_id)
    .bind(ws)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE computes SET desired_state = 'running' WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, accepts_new, \
                                      address) \
         VALUES ($1, $2, $3, $4, 'small', 'running', 'start', true, $5)",
    )
    .bind(caller.org_id)
    .bind(ws)
    .bind(member)
    .bind(id)
    .bind(address)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_dashboards_run_gives_each_panel_its_rows() -> TestResult {
    let w = World::new().await?;
    let typed = json!([
        {"name": "region", "type": "string"}, {"name": "least", "type": "long", "default": "3"}
    ]);
    w.query("typed", "SELECT :region AS r, :least + 1 AS n", typed)
        .await?;
    let panel = |id: &str, x: u32, source: Value| {
        json!({
            "id": id, "title": id, "grid": {"x": x, "y": 0, "w": 1, "h": 1}, "source": source,
            "viz": {"type": "table"}
        })
    };
    let document = json!({
        "version": 1, "title": "Run",
        "variables": [
            {"name": "region", "label": "Region", "kind": {"type": "list", "values": ["eu", "us"]}}
        ],
        "panels": [
            panel("saved", 0, json!({"type": "saved_query", "name": "typed"})),
            panel("own", 1, json!({"type": "sql", "sql": SEVEN})),
            panel("fails", 2, json!({"type": "sql", "sql": "SELECT 1/0 AS n"})),
        ]
    });
    let board = w
        .make("dashboards", json!({"name": "run", "document": document}))
        .await?;
    let body = json!({"variables": {"region": "us"}});
    let run = w
        .send("POST", &format!("{board}:run"), Some(body), StatusCode::OK)
        .await?;
    let expected = [
        ("saved", Some(json!([["us", "4"]]))),
        ("own", Some(json!([[3], [4]]))),
        ("fails", None),
    ];
    let panels = run["panels"].as_array().ok_or("no panels")?;
    assert_eq!(panels.len(), expected.len(), "{run}");
    for (panel, (id, rows)) in panels.iter().zip(expected) {
        assert_eq!(panel["panel"], id, "{run}");
        let statement = panel["statement_id"].as_str().ok_or("not started")?;
        let ended = w.ended(statement).await?;
        let Some(rows) = rows else {
            assert_eq!(ended["state"], "failed", "{id}: {ended}");
            assert!(ended.to_string().contains("DIVIDE_BY_ZERO"), "{ended}");
            continue;
        };
        assert_eq!(ended["state"], "succeeded", "{id}: {ended}");
        let uri = w.path(&format!("statements/{statement}/result"));
        let result = w.send("GET", &uri, None, StatusCode::OK).await?;
        assert_eq!(result["rows"], rows, "{id}: {result}");
    }
    Ok(())
}

/// An alert, its statement and what it comes to: its state, the number compared, the class.
type Case = (
    &'static str,
    &'static str,
    &'static str,
    Option<f64>,
    Option<&'static str>,
);

const ALERTS: [Case; 3] = [
    ("over", SEVEN, "triggered", Some(7.0), None),
    ("under", "SELECT 2 AS n", "ok", Some(2.0), None),
    (
        "fails",
        "SELECT 1/0 AS n",
        "error",
        None,
        Some("DIVIDE_BY_ZERO"),
    ),
];

#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn an_alert_is_evaluated_on_request() -> TestResult {
    let w = World::new().await?;
    for (name, sql, state, observed, class) in ALERTS {
        w.query(name, sql, json!([])).await?;
        let uri = format!("{}:evaluate", w.alert(name).await?);
        let now = w.send("POST", &uri, None, StatusCode::OK).await?;
        assert_eq!(now["state"], state, "{name}: {now}");
        assert_eq!(now["observed"], json!(observed), "{name}: {now}");
        assert_eq!(now["error_class"], json!(class), "{name}: {now}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn the_loop_evaluates_the_alerts_that_are_due() -> TestResult {
    let w = World::new().await?;
    for (name, sql, ..) in ALERTS {
        w.query(name, sql, json!([])).await?;
        w.alert(name).await?;
    }
    w.due().await?;
    for (name, _, state, observed, class) in ALERTS {
        let row = w.evaluated(w.id_of(name).await?).await?;
        assert_eq!(row.state, state, "{name}: {row:?}");
        assert_eq!(row.observed, observed, "{name}: {row:?}");
        assert_eq!(row.error_class.as_deref(), class, "{name}: {row:?}");
        assert!(row.statement_id.is_some(), "{name}: {row:?}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn an_alert_over_a_table_fires_ends_and_fires_again() -> TestResult {
    let w = World::new().await?;
    let folder = w.server.dir.join("lake/readings");
    w.write(&format!(
        "CREATE TABLE readings USING parquet LOCATION '{}' AS SELECT 7 AS n",
        folder.display()
    ))
    .await?;
    w.query("readings", "SELECT n FROM readings", json!([]))
        .await?;
    w.alert("readings").await?;
    let alert = w.id_of("readings").await?;
    let steps = [
        (None, "triggered", 7.0),
        (Some("INSERT OVERWRITE readings SELECT 1"), "ok", 1.0),
        (Some("INSERT INTO readings SELECT 8"), "triggered", 9.0),
    ];
    for (times, (change, state, observed)) in (1..).zip(steps) {
        if let Some(change) = change {
            w.write(change).await?;
        }
        w.due().await?;
        let row = w.evaluated_times(alert, times).await?;
        assert_eq!(row.state, state, "{times}: {row:?}");
        assert_eq!(row.observed, Some(observed), "{times}: {row:?}");
    }
    Ok(())
}
