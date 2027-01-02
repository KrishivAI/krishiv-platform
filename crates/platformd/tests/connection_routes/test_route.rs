// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST .../connections/{con}:test` and the routes from which the data plane takes the test: who may begin one, how
//! many, that one instance has it and gets the password once, how each one ends, and that the password is written
//! nowhere.

use std::collections::HashMap;
use std::fmt::{Debug, Write as _};
use std::sync::{Mutex, PoisonError};

use super::foreign::catalog_id;
use super::*;
use axum::http::StatusCode;
use jiff::Timestamp;
use krishiv_platform_api::internal::{InternalAuth, InternalCaller, Program, ProgramCaller};
use krishiv_platform_catalog::connections::external::{
    self, ConnectionSecrets, External, ValueFuture,
};
use krishiv_platform_catalog::connections::tasks::TaskExpiry;
use krishiv_platform_secrets::file_root::create_root_key_file;
use krishiv_platform_secrets::{Binding, SecretId, SecretValue, insert_secret, rotate_secret};
use krishiv_platform_store::queue::housekeeping::Work;
use krishiv_platform_store::roles::Role;
use krishiv_platform_store::{Store, StoreConfig};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::{ApiError, OperationId};
use platformd::connection_secrets::RootConnectionSecrets;
use platformd::root_key::{RootKeyFiles, RootKeys};
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

#[path = "test_route/listing.rs"]
mod listing;
#[path = "rotate_route.rs"]
mod rotate_route;

#[path = "test_route/reads.rs"]
mod reads;

/// The password. No other secret of these tests has these letters.
const MARK: &str = "hunter2-do-not-print";

/// The instance that takes the tasks, and another one.
const ONE: &str = "one";
const TWO: &str = "two";

/// What an answer said beside its body.
struct Told {
    answer: Answer,
    retry_after: Option<String>,
    location: Option<String>,
}

/// Proves one fixed program caller.
#[derive(Debug)]
struct AsProgram(Program, &'static str);

impl InternalAuth for AsProgram {
    fn caller(&self, _request: &axum::extract::Request) -> Result<InternalCaller, ApiError> {
        Ok(InternalCaller::Program(ProgramCaller {
            program: self.0,
            role: self.1.to_owned(),
            install_id: Uuid::nil(),
        }))
    }
}

/// A [`World`] whose secret `main.sales.live` holds [`MARK`], with the connection `path` of `maker` over it.
struct Bench {
    w: World,
    keys: Arc<RootKeys>,
    external: External,
    path: String,
    secret: Uuid,
    /// The receipt of each task whose password was given out.
    receipts: Mutex<HashMap<Uuid, Value>>,
    _root: tempfile::TempDir,
}

async fn bench() -> Result<Bench, Box<dyn Error>> {
    let mut w = world().await?;
    let root = tempfile::tempdir()?;
    let current = root.path().join("root");
    create_root_key_file(&current)?;
    let files = RootKeyFiles {
        current,
        old: Vec::new(),
    };
    let keys = Arc::new(RootKeys::new(
        w.db.store.clone(),
        files,
        Arc::new(Metrics::new()),
    ));
    w.rotated = Some(Arc::new(RootConnectionSecrets::new(Some(Arc::clone(
        &keys,
    )))));
    let secrets = RootConnectionSecrets::new(Some(Arc::clone(&keys)));
    let external = External::new(w.db.store.clone(), Arc::new(secrets))
        .with_wait(Duration::ZERO)
        .with_listings(w.listings.clone());
    let mut bench = Bench {
        w,
        keys,
        external,
        path: String::new(),
        secret: Uuid::nil(),
        receipts: Mutex::default(),
        _root: root,
    };
    bench.secret = bench.live_secret("live", MARK).await?;
    bench.w.let_create().await?;
    bench.w.let_read(bench.w.maker, bench.secret).await?;
    bench.path = bench.connection("shop").await?;
    Ok(bench)
}

impl Bench {
    /// The routes over a database whose defaults are the strictest for the role that holds a hand-over's lock: a
    /// transaction reads what was committed at its start, and a session that is idle in one for a second is ended. From
    /// Postgres 17 on, so is one whose transaction takes two.
    async fn under_strict_defaults(&mut self) -> TestResult {
        let mut admin = self.w.db.connect_admin().await?;
        let version: i32 = sqlx::query_scalar("SELECT current_setting('server_version_num')::int")
            .fetch_one(&mut admin)
            .await?;
        let whole = (version >= 170_000).then_some(("transaction_timeout", "2s"));
        let store = Store::connect_lazy(&StoreConfig {
            app: self.w.db.options(Role::App),
            cross_org: self.w.db.options(Role::CrossOrg).options(
                [
                    ("default_transaction_isolation", "repeatable read"),
                    ("idle_in_transaction_session_timeout", "1s"),
                ]
                .into_iter()
                .chain(whole),
            ),
            position: self.w.db.options(Role::Position),
            housekeeping: self.w.db.options(Role::Housekeeping),
            app_max_connections: 4,
            cross_org_max_connections: 4,
            acquire_timeout: Duration::from_secs(30),
        });
        let secrets = RootConnectionSecrets::new(Some(Arc::clone(&self.keys)));
        self.external = External::new(store, Arc::new(secrets)).with_wait(Duration::ZERO);
        Ok(())
    }

    /// A secret of the schema with a value.
    async fn live_secret(&self, name: &str, text: &str) -> Result<Uuid, Box<dyn Error>> {
        let w = &self.w;
        let secrets = self.keys.secrets().await?.ok_or("no root key")?;
        let active = secrets.ensure_active(w.org).await?;
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let secret: Uuid = sqlx::query_scalar(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, 'secret', 'secret', $4, $4, $5, $5) RETURNING id",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(w.schema)
        .bind(name)
        .bind(w.boss)
        .fetch_one(&mut *tx)
        .await?;
        let id = SecretId {
            workspace: w.ws,
            secret,
            by: w.boss,
        };
        let value = SecretValue::from_zeroizing(text.as_bytes().to_vec().into());
        assert!(insert_secret(&mut tx, &active, id, &Binding::Generic, &value).await?);
        tx.commit().await?;
        Ok(secret)
    }

    /// Gives the connection's secret another value.
    async fn rotate(&self, text: &str) -> TestResult {
        let w = &self.w;
        let secrets = self.keys.secrets().await?.ok_or("no root key")?;
        let active = secrets.ensure_active(w.org).await?;
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let id = SecretId {
            workspace: w.ws,
            secret: self.secret,
            by: w.boss,
        };
        let value = SecretValue::from_zeroizing(text.as_bytes().to_vec().into());
        rotate_secret(&mut tx, &active, id, &Binding::Generic, &value)
            .await?
            .ok_or("the key was replaced")?;
        tx.commit().await?;
        Ok(())
    }

    async fn connection(&self, name: &str) -> Result<String, Box<dyn Error>> {
        let made = self.w.create(self.w.maker, name, "main.sales.live").await?;
        assert_eq!(made.status, 201, "{}", made.body);
        path_of(&made.body)
    }

    /// `POST :test` of the connection at `path`.
    async fn test_of(
        &self,
        who: Uuid,
        path: &str,
        body: Option<Value>,
    ) -> Result<Told, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.w.ws);
        let request = Request::post(format!("/api/v1/w/{ws}/{path}:test"))
            .header("content-type", "application/json")
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))?;
        let response = self.w.app(who)?.oneshot(request).await?;
        let status = response.status().as_u16();
        let header = |name: &str| {
            let value = response.headers().get(name)?;
            value.to_str().ok().map(str::to_owned)
        };
        let (retry_after, location) = (header("retry-after"), header("location"));
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        let answer = Answer {
            status,
            tag: None,
            body: serde_json::from_slice(&bytes)?,
        };
        Ok(Told {
            answer,
            retry_after,
            location,
        })
    }

    async fn test(&self, who: Uuid, body: Option<Value>) -> Result<Told, Box<dyn Error>> {
        self.test_of(who, &self.path, body).await
    }

    /// Begins a test of `maker` and returns its operation.
    async fn begun(&self) -> Result<Uuid, Box<dyn Error>> {
        self.begun_with(None).await
    }

    async fn begun_with(&self, body: Option<Value>) -> Result<Uuid, Box<dyn Error>> {
        let told = self.test(self.w.maker, body).await?;
        assert_eq!(told.answer.status, 202, "{}", told.answer.body);
        operation_of(&told.answer.body["id"])
    }

    /// Calls a route of the data plane as `program` with `role`.
    async fn call_as(
        &self,
        (program, role): (Program, &'static str),
        path: &str,
        body: &Value,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let table = RouteTable::new(external::entries()).map_err(|p| format!("{p:?}"))?;
        let auth = Arc::new(AsProgram(program, role));
        let router = ApiRouter::internal(table, Listener::ProgramInternal, auth)?;
        let app = external::mount(router, &self.external)?.finish((), FrameConfig::default())?;
        let request = Request::post(format!("/internal/v1/external/{path}"))
            .header("content-type", "application/json")
            .header("user-agent", "krishiv-dataplane/test")
            .body(Body::from(body.to_string()))?;
        let response = app.oneshot(request).await?;
        let status = response.status();
        if path.ends_with(":resolve") && status == StatusCode::OK {
            assert_eq!(response.headers()["cache-control"], "no-store");
        }
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, body))
    }

    async fn call(&self, path: &str, body: &Value) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.call_as((Program::Dataplane, "external"), path, body)
            .await
    }

    /// The task that `instance` gets, or `None` when none waits.
    async fn claim(&self, instance: &str) -> Result<Option<Uuid>, Box<dyn Error>> {
        let (status, body) = self
            .call("tasks:claim", &json!({"instance": instance}))
            .await?;
        if status == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["kind"], "test");
        // Whole seconds, without the time that the claim itself took.
        let left = body["expires_in_seconds"].as_u64().unwrap_or_default();
        assert!((1..30).contains(&left), "{body}");
        operation_of(&body["task"]).map(Some)
    }

    async fn resolve(
        &self,
        task: Uuid,
        instance: &str,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let path = format!("tasks/{}:resolve", OperationId::from_uuid(task));
        let (status, body) = self.call(&path, &json!({"instance": instance})).await?;
        if status == StatusCode::OK {
            let receipt = body["receipt"].clone();
            assert!(receipt.is_string(), "no receipt");
            let mut receipts = self.receipts.lock().map_err(|e| e.to_string())?;
            receipts.insert(task, receipt);
        }
        Ok((status, body))
    }

    /// Reports `checks` with the receipt of the task, if its password was given out by now.
    async fn finish(
        &self,
        task: Uuid,
        instance: &str,
        checks: Value,
    ) -> Result<StatusCode, Box<dyn Error>> {
        let receipt = {
            let receipts = self.receipts.lock().map_err(|e| e.to_string())?;
            receipts.get(&task).cloned()
        };
        self.finish_with(task, instance, checks, receipt).await
    }

    async fn finish_with(
        &self,
        task: Uuid,
        instance: &str,
        checks: Value,
        receipt: Option<Value>,
    ) -> Result<StatusCode, Box<dyn Error>> {
        let path = format!("tasks/{}:finish", OperationId::from_uuid(task));
        let mut body = json!({"instance": instance, "checks": checks});
        if let Some(receipt) = receipt {
            body["receipt"] = receipt;
        }
        Ok(self.call(&path, &body).await?.0)
    }

    /// An operation's state, its progress and the class of its failure.
    async fn operation(&self, id: Uuid) -> Result<(String, Value, String), Box<dyn Error>> {
        let mut tx = self.w.db.store.workspace(self.w.org, self.w.ws).await?;
        let (state, progress, class): (String, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT state, progress::text, error ->> 'class' FROM operations WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        let progress = progress.map_or(Ok(Value::Null), |p| serde_json::from_str(&p))?;
        Ok((state, progress, class.unwrap_or_default()))
    }

    async fn assert_failed(&self, id: Uuid, class: &str) -> TestResult {
        let (state, _, told) = self.operation(id).await?;
        assert_eq!((state.as_str(), told.as_str()), ("failed", class));
        Ok(())
    }

    /// Runs `sql` with `$1` = `id`, past the row security.
    async fn edit(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut admin = self.w.db.connect_admin().await?;
        sqlx::query(sql).bind(id).execute(&mut admin).await?;
        Ok(())
    }

    /// One pass of the housekeeping.
    async fn keep_house(&self) -> TestResult {
        let store = &self.w.db.store;
        let mut tx = store.cross_organization().await?;
        TaskExpiry::new(store.clone())
            .run(&mut tx, Timestamp::now())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The records of passwords given out.
    async fn releases(&self) -> Result<usize, Box<dyn Error>> {
        Ok(self.w.outcomes("connection.secret_released").await?.len())
    }
}

fn operation_of(id: &Value) -> Result<Uuid, Box<dyn Error>> {
    Ok(id
        .as_str()
        .ok_or("no id")?
        .parse::<OperationId>()?
        .as_uuid())
}

/// The report of a test that found nothing wrong.
fn all_passed() -> Value {
    let names = [
        "reach",
        "tls",
        "login",
        "database",
        "read_tables",
        "cdc_setup",
    ];
    names
        .iter()
        .map(|name| json!({"name": name, "result": "passed"}))
        .collect()
}

const END_DEADLINE: &str =
    "UPDATE connection_tasks SET deadline = now() - interval '1 second' WHERE id = $1";

/// Ends the wait of a task made after another one was claimed.
const END_NOW: &str = "UPDATE connection_tasks SET deadline = clock_timestamp() WHERE id = $1";

/// Secrets that take four seconds to open.
struct Slow(RootConnectionSecrets);

impl ConnectionSecrets for Slow {
    fn open(&self, org: Uuid, ws: Uuid, secret: Uuid, version: i64) -> ValueFuture<'_> {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_secs(4)).await;
            self.0.open(org, ws, secret, version).await
        })
    }
}

#[tokio::test]
async fn the_time_that_opening_takes_is_not_given_again() -> TestResult {
    let mut b = bench().await?;
    let slow = Slow(RootConnectionSecrets::new(Some(Arc::clone(&b.keys))));
    b.external = External::new(b.w.db.store.clone(), Arc::new(slow)).with_wait(Duration::ZERO);
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let (status, target) = b.resolve(id, ONE).await?;
    assert_eq!(status, StatusCode::OK);
    let left = target["expires_in_seconds"].as_f64().unwrap_or_default();
    assert!(left > 0.0 && left <= 26.0, "{left}");
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );

    // A password that is open only after the deadline goes nowhere.
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    b.edit(
        "UPDATE connection_tasks SET deadline = clock_timestamp() + interval '3 seconds' WHERE id = $1",
        id,
    )
    .await?;
    let (status, body) = b.resolve(id, ONE).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.to_string().contains(MARK));
    assert_eq!(b.releases().await?, 2, "it was opened");
    b.keep_house().await?;
    b.assert_failed(id, "KRISHIV_CONNECTION_TEST_LOST").await
}

#[tokio::test]
async fn a_test_that_waited_behind_another_says_so_after_that_one_ended() -> TestResult {
    let b = bench().await?;
    let first = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(first));
    let behind = b.begun().await?;
    b.edit(END_NOW, behind).await?;
    assert_eq!(b.resolve(first, ONE).await?.0, StatusCode::OK);
    assert_eq!(
        b.finish(first, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );
    b.keep_house().await?;
    b.assert_failed(behind, "KRISHIV_CONNECTION_BUSY").await?;

    // One that was asked for after that waited behind none.
    let alone = b.begun().await?;
    b.edit(END_NOW, alone).await?;
    b.keep_house().await?;
    b.assert_failed(alone, "KRISHIV_CONNECTION_NO_WORKER").await
}

#[tokio::test]
async fn a_pass_needs_the_receipt_that_came_with_the_password() -> TestResult {
    let b = bench().await?;
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    assert_eq!(b.resolve(id, ONE).await?.0, StatusCode::OK);
    for receipt in [
        None,
        Some(Value::Null),
        Some(json!("")),
        Some(json!(Uuid::nil().to_string())),
    ] {
        assert_eq!(
            b.finish_with(id, ONE, all_passed(), receipt).await?,
            StatusCode::CONFLICT
        );
    }
    assert_eq!(b.operation(id).await?.0, "running");
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );
    assert_eq!(b.operation(id).await?.0, "succeeded");
    // A failure needs none.
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    assert_eq!(b.resolve(id, ONE).await?.0, StatusCode::OK);
    let failed = json!([{"name": "reach", "result": "failed", "reason": "tcp_timeout"}]);
    assert_eq!(
        b.finish_with(id, ONE, failed, None).await?,
        StatusCode::NO_CONTENT
    );
    assert_eq!(b.operation(id).await?.0, "failed");
    Ok(())
}

#[tokio::test]
async fn a_report_that_cannot_be_is_refused() -> TestResult {
    let b = bench().await?;
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let path = format!("tasks/{}:finish", OperationId::from_uuid(id));
    for body in [
        json!({"instance": ONE, "checks": [], MARK: 1}),
        json!({"instance": ONE, "checks": [{"name": "reach", "result": MARK}]}),
    ] {
        let (status, told) = b.call(&path, &body).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{told}");
        assert!(!told.to_string().contains(MARK), "{told}");
    }
    // An array is no object, though its items would fit the fields in their order.
    let resolve = format!("tasks/{}:resolve", OperationId::from_uuid(id));
    for (path, body) in [
        ("tasks:claim", json!([ONE])),
        (resolve.as_str(), json!([ONE])),
        (path.as_str(), json!([ONE, []])),
        (
            path.as_str(),
            json!({"instance": ONE, "checks": [["reach", "passed"]]}),
        ),
    ] {
        let (status, told) = b.call(path, &body).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path} {body}: {told}");
    }
    assert_eq!(b.releases().await?, 0);
    // It cannot have signed in without the password.
    assert_eq!(b.finish(id, ONE, all_passed()).await?, StatusCode::CONFLICT);
    assert_eq!(b.operation(id).await?.0, "running");
    Ok(())
}

#[tokio::test]
async fn an_edit_of_the_connection_leaves_a_test_as_it_was_asked() -> TestResult {
    let b = bench().await?;
    let id = b.begun().await?;
    let edit = json!({"options": {"host": "db2.example.com"}});
    assert_eq!(b.w.patch(b.w.maker, &b.path, edit).await?.status, 200);
    assert_eq!(b.claim(ONE).await?, Some(id));
    let (status, target) = b.resolve(id, ONE).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(target["host"], "db.example.com");
    Ok(())
}

#[tokio::test]
async fn a_repeated_request_begins_one_test() -> TestResult {
    let b = bench().await?;
    let ws = WorkspaceId::from_uuid(b.w.ws);
    let mut made = Vec::new();
    for _ in 0..2 {
        // Without a body and its type, as a client may send it.
        let request = Request::post(format!("/api/v1/w/{ws}/{}:test", b.path))
            .header("idempotency-key", "again")
            .body(Body::empty())?;
        let response = b.w.app(b.w.maker)?.oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await?)?;
        made.push(operation_of(&body["id"])?);
    }
    assert_eq!(made[0], made[1]);
    let all = "SELECT count(*) FROM connection_tasks WHERE kind = $1";
    assert_eq!(b.w.count(all, "test").await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_test_runs_from_the_request_to_its_checks() -> TestResult {
    let b = bench().await?;
    let told = b.test(b.w.maker, None).await?;
    assert_eq!(told.answer.status, 202, "{}", told.answer.body);
    let made = &told.answer.body;
    assert_eq!(made["kind"], "connection.test");
    let ws = WorkspaceId::from_uuid(b.w.ws);
    let shown = made["id"].as_str().ok_or("no id")?;
    assert_eq!(
        told.location,
        Some(format!("/api/v1/w/{ws}/operations/{shown}"))
    );
    let id = operation_of(&made["id"])?;
    assert_eq!(b.operation(id).await?.0, "pending");

    assert_eq!(b.claim(ONE).await?, Some(id));
    assert_eq!(b.operation(id).await?.0, "running");
    let (status, target) = b.resolve(id, ONE).await?;
    assert_eq!(status, StatusCode::OK);
    let left = target["expires_in_seconds"].as_f64().unwrap_or_default();
    assert!(left > 0.0 && left <= 30.0, "{left}");
    for (name, value) in [
        ("host", json!("db.example.com")),
        ("port", json!(5432)),
        ("database", json!("shop")),
        ("user", json!("reader")),
        ("password", json!(MARK)),
        ("tls", json!("verify-full")),
        ("statement_timeout_seconds", json!(300)),
    ] {
        assert_eq!(target[name], value, "{name}");
    }
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );
    let (state, progress, _) = b.operation(id).await?;
    assert_eq!(state, "succeeded");
    assert_eq!(progress["checked_from"], "dataplane");
    assert_eq!(progress["checks"].as_array().map(Vec::len), Some(6));
    // Its beginning and its end.
    assert_eq!(
        b.w.outcomes("connection.test").await?,
        ["allowed", "allowed"]
    );

    // One that found something wrong fails with what to do about it.
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let checks = json!([
        {"name": "reach", "result": "passed"},
        {"name": "tls", "result": "passed"},
        {"name": "login", "result": "failed", "reason": "auth_failed", "sqlstate": "28P01"},
    ]);
    assert_eq!(b.finish(id, ONE, checks).await?, StatusCode::NO_CONTENT);
    b.assert_failed(id, "KRISHIV_CONNECTION_TEST_FAILED")
        .await?;
    assert_eq!(
        b.operation(id).await?.1["checks"][2]["reason"],
        "auth_failed"
    );
    Ok(())
}

#[tokio::test]
async fn a_test_needs_use_and_changes_need_manage() -> TestResult {
    let b = bench().await?;
    let (w, other) = (&b.w, b.w.other);
    let id = uuid_of(&b.path)?;
    let host = || Some(json!({"options": {"host": "db2.example.com"}}));
    let user = || Some(json!({"options": {"user": "writer"}}));
    let status = async |body: Option<Value>| -> Result<(u16, String), Box<dyn Error>> {
        let told = b.test(other, body).await?;
        let (status, code) = code(&told.answer);
        Ok((status, code.to_owned()))
    };

    // Nothing tells one who may not see the connection that it is there.
    let absent = format!("connections/{}", ConnectionId::from_uuid(Uuid::new_v4()));
    let hidden = b.test(other, None).await?.answer;
    let none = b.test_of(other, &absent, None).await?.answer;
    assert_eq!(code(&hidden), (404, "not_found"));
    assert_eq!(code(&none), (404, "not_found"));
    assert_eq!(
        hidden.body["error"]["message"],
        none.body["error"]["message"]
    );

    w.grant(other, "USE", "", "connection", id).await?;
    assert_eq!(status(None).await?.0, 202);
    assert_eq!(status(host()).await?, (403, "permission_denied".into()));
    let secret = Some(json!({"secret_refs": {"password": "main.sales.live"}}));
    assert_eq!(status(secret).await?, (403, "permission_denied".into()));

    // Who manages it changes what it reads; the secret goes to another place only with READ on it.
    w.grant(other, "MANAGE", "", "connection", id).await?;
    w.see_schema(other).await?;
    let named = Some(json!({"secret_refs": {"password": "main.sales.live"}}));
    let (refused, _) = status(named).await?;
    assert!((400..404).contains(&refused), "{refused}: no READ on it");
    assert_eq!(status(host()).await?, (403, "permission_denied".into()));
    w.let_read(other, b.secret).await?;
    assert_eq!(status(host()).await?.0, 202);
    assert_eq!(
        b.w.count(
            "SELECT count(*) FROM connection_tasks WHERE options ->> 'host' = $1",
            "db2.example.com"
        )
        .await?,
        1
    );
    let told = b.w.get(w.maker, &b.path).await?;
    assert_eq!(told.body["options"]["host"], "db.example.com", "not saved");

    // A third waits for the two.
    let third = b.test(other, user()).await?;
    assert_eq!(code(&third.answer).0, 429, "{}", third.answer.body);
    Ok(())
}

#[tokio::test]
async fn a_test_that_cannot_run_is_refused() -> TestResult {
    let b = bench().await?;
    let maker = b.w.maker;
    for body in [
        json!({"options": {"password": MARK}}),
        json!({"password": MARK}),
        json!({"secret_refs": {"password": MARK}}),
        json!({"secret_refs": MARK}),
        json!({"options": {"port": 0}}),
        json!([]),
        json!([{}, {}]),
        json!({"options": []}),
    ] {
        let told = b.test(maker, Some(body.clone())).await?.answer;
        assert_eq!(told.status, 400, "{body}: {}", told.body);
        assert!(!told.body.to_string().contains(MARK), "{}", told.body);
    }

    let kafka = json!({
        "name": "events", "kind": "kafka",
        "options": {"bootstrap_servers": "k.example.com:9093", "user": "u"},
        "secret_refs": {"password": "main.sales.live"},
    });
    let made =
        b.w.send(maker, "POST", "connections", None, Some(kafka))
            .await?;
    assert_eq!(made.status, 201, "{}", made.body);
    let told = b.test_of(maker, &path_of(&made.body)?, None).await?.answer;
    assert_eq!(code(&told), (400, "invalid_request"));

    // One whose secret was never given.
    let bare = b.connection("bare").await?;
    b.edit(
        "UPDATE connections SET secret_refs = '{}' WHERE id = $1",
        uuid_of(&bare)?,
    )
    .await?;
    let told = b.test_of(maker, &bare, None).await?.answer;
    assert_eq!(code(&told), (409, "conflict"));

    // The secret of the first connection goes.
    let mut admin = b.w.db.connect_admin().await?;
    sqlx::query("DELETE FROM objects WHERE id = $1")
        .bind(b.secret)
        .execute(&mut admin)
        .await?;
    let gone = b.test(maker, None).await?.answer;
    assert_eq!(gone.status, 409, "{}", gone.body);
    assert_eq!(
        b.w.count(
            "SELECT count(*) FROM connection_tasks WHERE kind = $1",
            "test"
        )
        .await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn a_connection_and_a_workspace_have_so_many_tests() -> TestResult {
    let b = bench().await?;
    let maker = b.w.maker;
    let first = b.begun().await?;
    b.begun().await?;
    let third = b.test(maker, None).await?;
    assert_eq!(code(&third.answer), (429, "rate_limited"));
    let wait: u64 = third.retry_after.ok_or("no Retry-After")?.parse()?;
    assert!((1..=10).contains(&wait), "{wait}");

    // A claimed one waits no more.
    assert_eq!(b.claim(ONE).await?, Some(first));
    b.begun().await?;
    // Ten in a minute, over all connections.
    for name in ["a", "b", "c"] {
        let path = b.connection(name).await?;
        for _ in 0..2 {
            assert_eq!(b.test_of(maker, &path, None).await?.answer.status, 202);
        }
    }
    let path = b.connection("d").await?;
    assert_eq!(b.test_of(maker, &path, None).await?.answer.status, 202);
    let eleventh = b.test_of(maker, &path, None).await?;
    assert_eq!(code(&eleventh.answer), (429, "rate_limited"));
    let wait: u64 = eleventh.retry_after.ok_or("no Retry-After")?.parse()?;
    assert!((1..=60).contains(&wait), "{wait}");
    let all = "SELECT count(*) FROM connection_tasks WHERE kind = $1";
    assert_eq!(b.w.count(all, "test").await?, 10);

    // The oldest leaves the minute.
    b.edit(
        "UPDATE connection_tasks SET created_at = created_at - interval '1 minute' WHERE id = $1",
        first,
    )
    .await?;
    assert_eq!(b.test_of(maker, &path, None).await?.answer.status, 202);
    Ok(())
}

#[tokio::test]
async fn only_the_external_role_takes_tasks() -> TestResult {
    let b = bench().await?;
    let id = b.begun().await?;
    let task = OperationId::from_uuid(id);
    let calls = [
        ("tasks:claim".to_owned(), json!({"instance": ONE})),
        (format!("tasks/{task}:resolve"), json!({"instance": ONE})),
        (
            format!("tasks/{task}:finish"),
            json!({"instance": ONE, "checks": all_passed()}),
        ),
    ];
    let others = [
        (Program::Dataplane, "default"),
        (Program::Dataplane, "files"),
        (Program::Dataplane, "relay"),
        (Program::Dataplane, "platform-mcp"),
        (Program::Platformd, "platform-mcp"),
        (Program::Platformd, "statements"),
        (Program::Platformd, "external"),
        (Program::Router, "default"),
        (Program::Router, "external"),
    ];
    // Before the task is claimed, and while an instance has it.
    for claimed in [false, true] {
        if claimed {
            assert_eq!(b.claim(ONE).await?, Some(id));
        }
        for caller in others {
            for (path, body) in &calls {
                let (status, body) = b.call_as(caller, path, body).await?;
                assert_eq!(status, StatusCode::FORBIDDEN, "{caller:?} {path}: {body}");
            }
        }
    }
    assert_eq!(b.releases().await?, 0);
    assert_eq!(b.operation(id).await?.0, "running");
    assert_eq!(b.resolve(id, ONE).await?.0, StatusCode::OK);
    // The record says which process got the password.
    let mut tx = b.w.db.store.workspace(b.w.org, b.w.ws).await?;
    let to: Option<String> = sqlx::query_scalar(
        "SELECT details ->> 'instance' FROM audit_records WHERE action = 'connection.secret_released'",
    )
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(to.as_deref(), Some(ONE));
    Ok(())
}

#[tokio::test]
async fn one_instance_has_a_task_and_a_connection_has_one_at_a_time() -> TestResult {
    let b = bench().await?;
    let first = b.begun().await?;
    let second = b.begun().await?;
    let names: Vec<String> = (0..8).map(|n| format!("i{n}")).collect();
    let claims = std::pin::pin!(async {
        let [a, b1, c, d, e, f, g, h] = std::array::from_fn(|n| b.claim(names[n].as_str()));
        tokio::join!(a, b1, c, d, e, f, g, h)
    });
    let (a, b1, c, d, e, f, g, h) = claims.await;
    let mut had = Vec::new();
    for (name, got) in names.iter().zip([a, b1, c, d, e, f, g, h]) {
        if let Some(id) = got? {
            had.push((name.as_str(), id));
        }
    }
    assert_eq!(had.len(), 1, "{had:?}");
    let (holder, id) = had[0];
    assert_eq!(id, first, "the oldest goes first");

    // The other waits for its end, and another connection's does not.
    assert_eq!(b.claim(ONE).await?, None);
    let elsewhere = b.connection("till").await?;
    let told = b.test_of(b.w.maker, &elsewhere, None).await?.answer;
    let third = operation_of(&told.body["id"])?;
    assert_eq!(b.claim(ONE).await?, Some(third));
    assert_eq!(b.resolve(first, holder).await?.0, StatusCode::OK);
    assert_eq!(
        b.finish(first, holder, all_passed()).await?,
        StatusCode::NO_CONTENT
    );
    assert_eq!(b.claim(TWO).await?, Some(second));
    Ok(())
}

#[tokio::test]
async fn a_password_is_given_once_to_the_instance_that_has_the_task() -> TestResult {
    let b = bench().await?;
    let id = b.begun().await?;
    let not_found = StatusCode::NOT_FOUND;
    assert_eq!(b.resolve(id, ONE).await?.0, not_found, "not claimed");
    assert_eq!(b.claim(ONE).await?, Some(id));
    assert_eq!(b.resolve(id, TWO).await?.0, not_found);
    assert_eq!(b.finish(id, TWO, all_passed()).await?, not_found);
    assert_eq!(b.resolve(Uuid::new_v4(), ONE).await?.0, not_found);
    assert_eq!(b.releases().await?, 0);

    // Of two at once, one has it.
    let (left, right) = tokio::join!(b.resolve(id, ONE), b.resolve(id, ONE));
    let mut both = [left?.0, right?.0];
    both.sort();
    assert_eq!(both, [StatusCode::OK, not_found]);
    assert_eq!(b.resolve(id, ONE).await?.0, not_found);
    assert_eq!(b.releases().await?, 1);
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );
    assert_eq!(b.finish(id, ONE, all_passed()).await?, not_found);

    // Neither late nor after its end.
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    b.edit(END_DEADLINE, id).await?;
    assert_eq!(b.resolve(id, ONE).await?.0, not_found);
    assert_eq!(b.finish(id, ONE, all_passed()).await?, not_found);
    b.keep_house().await?;
    assert_eq!(b.resolve(id, ONE).await?.0, not_found);
    assert_eq!(b.releases().await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_secret_of_another_use_is_never_given_out() -> TestResult {
    let b = bench().await?;
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    b.edit(
        "UPDATE connection_tasks SET slot = 'replication_password' WHERE id = $1",
        id,
    )
    .await?;
    let (status, body) = b.resolve(id, ONE).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!body.to_string().contains(MARK));
    assert_eq!(b.releases().await?, 0);
    assert_eq!(b.w.outcomes("connection.release_refused").await?.len(), 1);
    b.assert_failed(id, "KRISHIV_CONNECTION_SECRET_UNAVAILABLE")
        .await
}

#[tokio::test]
async fn an_install_with_two_organizations_gives_no_task() -> TestResult {
    let b = bench().await?;
    b.begun().await?;
    let second = Uuid::new_v4();
    b.edit(
        "INSERT INTO organizations (id, name, name_key) VALUES ($1, 'p', 'p')",
        second,
    )
    .await?;
    let ask = json!({"instance": ONE});
    let (status, body) = b.call("tasks:claim", &ask).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(b.releases().await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_second_organization_stops_a_password_whose_task_is_claimed() -> TestResult {
    let b = bench().await?;
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    b.edit(
        "INSERT INTO organizations (id, name, name_key) VALUES ($1, 'p', 'p')",
        Uuid::new_v4(),
    )
    .await?;
    let (status, body) = b.resolve(id, ONE).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(!body.to_string().contains(MARK));
    assert_eq!(b.releases().await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_deleted_workspace_or_organization_gives_no_task_and_no_password() -> TestResult {
    for (gone, back) in [
        (
            "UPDATE workspaces SET deleted_at = now(), state = 'deleting' WHERE id = $1",
            "UPDATE workspaces SET deleted_at = NULL, state = 'active' WHERE id = $1",
        ),
        (
            "UPDATE organizations SET deleted_at = now(), state = 'deleting' WHERE id = $1",
            "UPDATE organizations SET deleted_at = NULL, state = 'active' WHERE id = $1",
        ),
    ] {
        let b = bench().await?;
        let of = if gone.contains("workspaces") {
            b.w.ws
        } else {
            b.w.org
        };
        let id = b.begun().await?;
        b.edit(gone, of).await?;
        assert_eq!(b.claim(ONE).await?, None, "{gone}");
        assert_eq!(b.operation(id).await?.0, "pending");

        b.edit(back, of).await?;
        assert_eq!(b.claim(ONE).await?, Some(id));
        b.edit(gone, of).await?;
        let (status, body) = b.resolve(id, ONE).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(!body.to_string().contains(MARK));
        assert_eq!(b.releases().await?, 0, "{gone}");
        b.assert_failed(id, "KRISHIV_CONNECTION_CHANGED").await?;
    }
    Ok(())
}

/// Waits until the task's password is being opened.
async fn until_released(b: &Bench, id: Uuid) -> TestResult {
    let released =
        "SELECT count(*) FROM connection_tasks WHERE id = $1::uuid AND released_at IS NOT NULL";
    for _ in 0..1_000 {
        if b.w.count(released, &id.to_string()).await? == 1 {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err("the password was not asked for".into())
}

#[tokio::test]
async fn what_happens_while_the_password_opens_decides_who_gets_it() -> TestResult {
    let mut b = bench().await?;
    let slow = Slow(RootConnectionSecrets::new(Some(Arc::clone(&b.keys))));
    b.external = External::new(b.w.db.store.clone(), Arc::new(slow)).with_wait(Duration::ZERO);

    // It is not open yet, so nobody signed in with it.
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let early = async {
        until_released(&b, id).await?;
        b.finish(id, ONE, all_passed()).await
    };
    let (told, early) = tokio::join!(b.resolve(id, ONE), early);
    assert_eq!(early?, StatusCode::CONFLICT);
    assert_eq!(told?.0, StatusCode::OK);
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );

    // The instance gave the test up.
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let end = async {
        until_released(&b, id).await?;
        let checks = json!([{"name": "reach", "result": "failed", "reason": "tcp_timeout"}]);
        b.finish(id, ONE, checks).await
    };
    let (told, end) = tokio::join!(b.resolve(id, ONE), end);
    assert_eq!(end?, StatusCode::NO_CONTENT);
    let (status, body) = told?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.to_string().contains(MARK));
    b.assert_failed(id, "KRISHIV_CONNECTION_TEST_FAILED")
        .await?;

    // The connection went.
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let delete = async {
        until_released(&b, id).await?;
        b.w.delete(b.w.maker, &b.path).await
    };
    let (told, deleted) = tokio::join!(b.resolve(id, ONE), delete);
    assert_eq!(deleted?.status, 204);
    let (status, body) = told?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.to_string().contains(MARK));
    b.assert_failed(id, "KRISHIV_CONNECTION_CHANGED").await?;

    Ok(())
}

#[tokio::test]
async fn an_organization_that_comes_while_the_password_opens_keeps_it_back() -> TestResult {
    let mut b = bench().await?;
    let slow = Slow(RootConnectionSecrets::new(Some(Arc::clone(&b.keys))));
    b.external = External::new(b.w.db.store.clone(), Arc::new(slow)).with_wait(Duration::ZERO);
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let come = async {
        until_released(&b, id).await?;
        b.edit(
            "INSERT INTO organizations (id, name, name_key) VALUES ($1, 'p', 'p')",
            Uuid::new_v4(),
        )
        .await
    };
    let (told, come) = tokio::join!(b.resolve(id, ONE), come);
    come?;
    let (status, body) = told?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(!body.to_string().contains(MARK));
    // Nobody has the password, so no test passes with it.
    assert_eq!(b.finish(id, ONE, all_passed()).await?, StatusCode::CONFLICT);
    Ok(())
}

#[tokio::test]
async fn an_organization_that_commits_while_the_answer_waits_for_it_keeps_the_password_back()
-> TestResult {
    let mut b = bench().await?;
    b.under_strict_defaults().await?;
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    // Not committed yet, so the resolve begins with one organization and then waits for this one.
    let mut coming = b.w.db.connect_admin().await?;
    sqlx::query("BEGIN").execute(&mut coming).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'p', 'p')")
        .bind(Uuid::new_v4())
        .execute(&mut coming)
        .await?;
    let come = async {
        b.w.until_one_waits().await?;
        sqlx::query("COMMIT").execute(&mut coming).await?;
        TestResult::Ok(())
    };
    let (told, come) = tokio::join!(b.resolve(id, ONE), come);
    come?;
    let (status, body) = told?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(!body.to_string().contains(MARK));
    assert_eq!(b.finish(id, ONE, all_passed()).await?, StatusCode::CONFLICT);
    Ok(())
}

#[tokio::test]
async fn no_change_crosses_a_password_that_is_handed_out() -> TestResult {
    const COME: &str = "INSERT INTO organizations (id, name, name_key) VALUES ($1, 'p', 'p')";
    let mut b = bench().await?;
    let slow = Slow(RootConnectionSecrets::new(Some(Arc::clone(&b.keys))));
    b.external = External::new(b.w.db.store.clone(), Arc::new(slow)).with_wait(Duration::ZERO);

    // While the password is being handed out, no organization comes: not made, and not back from its deletion. And
    // the connection, its workspace and its organization stay.
    let gone = Uuid::new_v4();
    b.edit(COME, gone).await?;
    b.edit(
        "UPDATE organizations SET deleted_at = now() WHERE id = $1",
        gone,
    )
    .await?;
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let mut row = b.w.db.connect_admin().await?;
    let mut late = b.w.db.connect_admin().await?;
    sqlx::query("SET lock_timeout = '200ms'")
        .execute(&mut late)
        .await?;
    let come = async {
        until_released(&b, id).await?;
        sqlx::query("BEGIN").execute(&mut row).await?;
        sqlx::query("SELECT 1 FROM connection_tasks WHERE id = $1 FOR UPDATE")
            .bind(id)
            .execute(&mut row)
            .await?;
        b.w.until_one_waits().await?;
        let mut refused = Vec::new();
        for (sql, org) in [
            (COME, Uuid::new_v4()),
            (
                "UPDATE organizations SET deleted_at = NULL WHERE id = $1",
                gone,
            ),
            (
                "DELETE FROM connections WHERE id = (SELECT connection_id FROM connection_tasks WHERE id = $1)",
                id,
            ),
            (
                "UPDATE workspaces SET state = 'deleting' WHERE id = $1",
                b.w.ws,
            ),
            (
                "UPDATE organizations SET deleted_at = now() WHERE id = $1",
                b.w.org,
            ),
        ] {
            let tried = sqlx::query(sql).bind(org).execute(&mut late).await;
            let code = tried
                .err()
                .and_then(|e| Some(e.as_database_error()?.code()?.into_owned()));
            refused.push(code);
        }
        sqlx::query("COMMIT").execute(&mut row).await?;
        Ok::<_, Box<dyn Error>>(refused)
    };
    let (told, refused) = tokio::join!(b.resolve(id, ONE), come);
    // `lock_not_available`: each waited for the hand-over.
    let waited = Some("55P03".to_owned());
    assert_eq!(refused?, vec![waited; 5]);
    assert_eq!(told?.0, StatusCode::OK);
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );

    // One that is coming is waited for, and then the password stays.
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    sqlx::query("BEGIN").execute(&mut row).await?;
    sqlx::query(COME)
        .bind(Uuid::new_v4())
        .execute(&mut row)
        .await?;
    let come = async {
        b.w.until_one_waits().await?;
        sqlx::query("COMMIT").execute(&mut row).await?;
        TestResult::Ok(())
    };
    let (told, come) = tokio::join!(b.resolve(id, ONE), come);
    come?;
    let (status, body) = told?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(!body.to_string().contains(MARK));
    Ok(())
}

#[tokio::test]
async fn a_password_whose_commit_outlasts_the_task_goes_nowhere() -> TestResult {
    let b = bench().await?;
    let mut admin = b.w.db.connect_admin().await?;
    // The commit that marks the value as open takes until the deadline is over.
    sqlx::raw_sql(
        "CREATE FUNCTION slow_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             PERFORM pg_sleep(extract(epoch FROM NEW.deadline - clock_timestamp()) + 0.2); RETURN NULL; END $$; \
         CREATE CONSTRAINT TRIGGER slow_commit AFTER UPDATE ON connection_tasks DEFERRABLE INITIALLY DEFERRED \
             FOR EACH ROW WHEN (OLD.opened_at IS NULL AND NEW.opened_at IS NOT NULL) EXECUTE FUNCTION slow_commit()",
    )
    .execute(&mut admin)
    .await?;
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    b.edit(
        "UPDATE connection_tasks SET deadline = clock_timestamp() + interval '5 seconds' WHERE id = $1",
        id,
    )
    .await?;
    let (status, body) = b.resolve(id, ONE).await?;
    let opened =
        "SELECT count(*) FROM connection_tasks WHERE id = $1::uuid AND opened_at IS NOT NULL";
    assert_eq!(b.w.count(opened, &id.to_string()).await?, 1);
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.to_string().contains(MARK));
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NOT_FOUND
    );
    b.keep_house().await?;
    b.assert_failed(id, "KRISHIV_CONNECTION_TEST_LOST").await
}

#[tokio::test]
async fn a_report_waits_until_it_is_certain_who_has_the_password() -> TestResult {
    let mut b = bench().await?;
    b.under_strict_defaults().await?;
    let mut admin = b.w.db.connect_admin().await?;
    // The mark takes three seconds before the database reads its clock, so this process counts three seconds less than
    // the database. Its commit ends between the two: the time is up here, and not there.
    sqlx::raw_sql(
        "CREATE FUNCTION slow_mark() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             PERFORM pg_sleep(3); RETURN NEW; END $$; \
         CREATE TRIGGER slow_mark BEFORE UPDATE ON connection_tasks \
             FOR EACH ROW WHEN (OLD.opened_at IS NULL AND NEW.opened_at IS NOT NULL) EXECUTE FUNCTION slow_mark(); \
         CREATE FUNCTION slow_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             PERFORM pg_sleep(extract(epoch FROM NEW.deadline - clock_timestamp()) - 2); RETURN NULL; END $$; \
         CREATE CONSTRAINT TRIGGER slow_commit AFTER UPDATE ON connection_tasks DEFERRABLE INITIALLY DEFERRED \
             FOR EACH ROW WHEN (OLD.opened_at IS NULL AND NEW.opened_at IS NOT NULL) EXECUTE FUNCTION slow_commit()",
    )
    .execute(&mut admin)
    .await?;
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    b.edit(
        "UPDATE connection_tasks SET deadline = clock_timestamp() + interval '10 seconds' WHERE id = $1",
        id,
    )
    .await?;
    let report = async {
        until_released(&b, id).await?;
        tokio::time::sleep(Duration::from_secs(1)).await;
        b.finish(id, ONE, all_passed()).await
    };
    let (told, reported) = tokio::join!(b.resolve(id, ONE), report);
    let (status, body) = told?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.to_string().contains(MARK));
    assert_eq!(reported?, StatusCode::NOT_FOUND);
    b.assert_failed(id, "KRISHIV_CONNECTION_TEST_LOST").await
}

#[tokio::test]
async fn a_claim_that_waits_for_a_lock_has_its_whole_time() -> TestResult {
    let b = bench().await?;
    let mut held = b.w.db.connect_admin().await?;
    for lock in [
        "SELECT 1 FROM connections WHERE id = (SELECT connection_id FROM connection_tasks WHERE id = $1) FOR UPDATE",
        "SELECT 1 FROM connection_tasks WHERE id = $1 FOR UPDATE",
    ] {
        let id = b.begun().await?;
        sqlx::query("BEGIN").execute(&mut held).await?;
        sqlx::query(lock).bind(id).execute(&mut held).await?;
        let hold = async {
            b.w.until_one_waits().await?;
            tokio::time::sleep(Duration::from_secs(4)).await;
            sqlx::query("COMMIT").execute(&mut held).await?;
            TestResult::Ok(())
        };
        let body = json!({"instance": ONE});
        let (told, hold) = tokio::join!(b.call("tasks:claim", &body), hold);
        hold?;
        let (status, task) = told?;
        assert_eq!(status, StatusCode::OK, "{task}");
        let left = task["expires_in_seconds"].as_u64().unwrap_or_default();
        assert!((27..30).contains(&left), "{task}");
        // Ends it, so the connection is free for the next one.
        assert_eq!(b.resolve(id, ONE).await?.0, StatusCode::OK);
        assert_eq!(
            b.finish(id, ONE, all_passed()).await?,
            StatusCode::NO_CONTENT
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_wait_for_the_tasks_row_is_not_taken_off_twice() -> TestResult {
    let mut b = bench().await?;
    let slow = Slow(RootConnectionSecrets::new(Some(Arc::clone(&b.keys))));
    b.external = External::new(b.w.db.store.clone(), Arc::new(slow)).with_wait(Duration::ZERO);
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let mut held = b.w.db.connect_admin().await?;
    let hold = async {
        until_released(&b, id).await?;
        sqlx::query("BEGIN").execute(&mut held).await?;
        sqlx::query("SELECT 1 FROM connection_tasks WHERE id = $1 FOR UPDATE")
            .bind(id)
            .execute(&mut held)
            .await?;
        b.w.until_one_waits().await?;
        tokio::time::sleep(Duration::from_secs(4)).await;
        sqlx::query("COMMIT").execute(&mut held).await?;
        TestResult::Ok(())
    };
    let (told, hold) = tokio::join!(b.resolve(id, ONE), hold);
    hold?;
    let (status, target) = told?;
    assert_eq!(status, StatusCode::OK);
    let told = target["expires_in_seconds"].as_f64().unwrap_or_default();
    // Asked later than the answer was made, so never more than was left then.
    let left: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM deadline - clock_timestamp())::float8 FROM connection_tasks WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut held)
    .await?;
    assert!(told <= 22.0 && told > left - 2.0, "{told} of {left}");
    Ok(())
}

#[tokio::test]
async fn a_claim_that_comes_second_leaves_the_first_ones_task() -> TestResult {
    let b = bench().await?;
    let id = b.begun().await?;
    let connection = uuid_of(&b.path)?;
    let mut first = b.w.db.connect_admin().await?;
    sqlx::query("BEGIN").execute(&mut first).await?;
    sqlx::query("SELECT 1 FROM connections WHERE id = $1 FOR UPDATE")
        .bind(connection)
        .execute(&mut first)
        .await?;
    let other = async {
        b.w.until_one_waits().await?;
        for (sql, id) in [
            (
                "UPDATE connection_tasks SET state = 'claimed', claimed_by = 'two', claimed_at = clock_timestamp(), \
                 deadline = clock_timestamp() + interval '30 seconds' WHERE id = $1",
                id,
            ),
            ("DELETE FROM connections WHERE id = $1", connection),
        ] {
            sqlx::query(sql).bind(id).execute(&mut first).await?;
        }
        sqlx::query("COMMIT").execute(&mut first).await?;
        TestResult::Ok(())
    };
    let (claimed, other) = tokio::join!(b.claim(ONE), other);
    other?;
    assert_eq!(claimed?, None);
    let held = "SELECT count(*) FROM connection_tasks WHERE state = 'claimed' AND claimed_by = $1";
    assert_eq!(b.w.count(held, TWO).await?, 1);
    Ok(())
}

#[tokio::test]
async fn the_wait_for_a_lock_takes_nothing_from_a_tests_time() -> TestResult {
    let b = bench().await?;
    let mut held = b.w.db.connect_admin().await?;
    sqlx::query("BEGIN").execute(&mut held).await?;
    sqlx::query("SELECT 1 FROM connections WHERE id = $1 FOR UPDATE")
        .bind(uuid_of(&b.path)?)
        .execute(&mut held)
        .await?;
    let hold = async {
        b.w.until_one_waits().await?;
        tokio::time::sleep(Duration::from_secs(2)).await;
        sqlx::query("COMMIT").execute(&mut held).await?;
        TestResult::Ok(())
    };
    let (begun, hold) = tokio::join!(b.begun(), hold);
    hold?;
    let id = begun?;
    // The operation has the time at which the transaction began, before the wait.
    let whole = "SELECT count(*) FROM connection_tasks t JOIN operations o ON o.id = t.id \
                 WHERE t.id = $1::uuid AND t.deadline - o.created_at >= interval '11.9 seconds' \
                 AND t.created_at - o.created_at >= interval '1.9 seconds'";
    assert_eq!(b.w.count(whole, &id.to_string()).await?, 1);
    Ok(())
}

#[tokio::test]
async fn an_organization_admin_tests_only_from_inside_the_workspace() -> TestResult {
    let b = bench().await?;
    let admin = b.w.other;
    b.edit(
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) \
         SELECT org_id, id, 'org_admin', id FROM principals WHERE id = $1",
        admin,
    )
    .await?;
    b.edit(
        "DELETE FROM workspace_members WHERE principal_id = $1",
        admin,
    )
    .await?;
    assert_eq!(b.w.get(admin, &b.path).await?.status, 200);
    let told = b.test(admin, None).await?.answer;
    assert_eq!(code(&told), (403, "permission_denied"), "{}", told.body);
    let all = "SELECT count(*) FROM connection_tasks WHERE kind = $1";
    assert_eq!(b.w.count(all, "test").await?, 0);

    // A grant on the workspace does not let them read its operations either.
    b.w.grant(admin, "USE", "", "workspace", b.w.ws).await?;
    let told = b.test(admin, None).await?.answer;
    assert_eq!(code(&told), (403, "permission_denied"), "{}", told.body);
    assert_eq!(b.w.count(all, "test").await?, 0);

    b.edit(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
         SELECT p.org_id, w.id, p.id, p.id FROM principals p JOIN workspaces w ON w.org_id = p.org_id WHERE p.id = $1",
        admin,
    )
    .await?;
    assert_eq!(b.test(admin, None).await?.answer.status, 202);
    Ok(())
}

#[tokio::test]
async fn a_task_whose_time_is_up_ends() -> TestResult {
    let b = bench().await?;
    // No instance came.
    let id = b.begun().await?;
    b.keep_house().await?;
    assert_eq!(b.operation(id).await?.0, "pending");
    b.edit(END_DEADLINE, id).await?;
    assert_eq!(b.claim(ONE).await?, None);
    b.keep_house().await?;
    b.assert_failed(id, "KRISHIV_CONNECTION_NO_WORKER").await?;

    // The instance was lost, and the other test waited for it in vain. Its place is kept while it may still have
    // its session.
    let lost = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(lost));
    let behind = b.begun().await?;
    b.edit(END_DEADLINE, lost).await?;
    b.edit(END_NOW, behind).await?;
    b.keep_house().await?;
    b.assert_failed(lost, "KRISHIV_CONNECTION_TEST_LOST")
        .await?;
    b.assert_failed(behind, "KRISHIV_CONNECTION_BUSY").await?;
    let next = b.begun().await?;
    assert_eq!(b.claim(TWO).await?, None);
    b.edit(
        "UPDATE connection_tasks SET deadline = now() - interval '11 seconds' WHERE id = $1",
        lost,
    )
    .await?;
    assert_eq!(b.claim(TWO).await?, Some(next));

    // The rows go when their operations do, but no open one.
    for id in [id, next] {
        b.edit(
            "UPDATE connection_tasks SET created_at = now() - interval '7 days 1 minute' WHERE id = $1",
            id,
        )
        .await?;
    }
    b.keep_house().await?;
    let left = "SELECT count(*) FROM connection_tasks WHERE id = $1::uuid";
    assert_eq!(b.w.count(left, &id.to_string()).await?, 0);
    for id in [lost, behind, next] {
        assert_eq!(b.w.count(left, &id.to_string()).await?, 1);
    }
    // Each ended once.
    b.keep_house().await?;
    let ends = b.w.outcomes("connection.test").await?;
    assert_eq!(
        ends.iter().filter(|o| *o == "failed").count(),
        3,
        "{ends:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_test_ends_when_its_connection_or_its_secret_is_not_the_same() -> TestResult {
    const CHANGED: &str = "KRISHIV_CONNECTION_CHANGED";
    let b = bench().await?;

    // Another value: the old one is not kept, and the new one is not given.
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    b.rotate("another-value").await?;
    let (status, body) = b.resolve(id, ONE).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    b.assert_failed(id, CHANGED).await?;

    // The connection goes while the task is claimed, and before.
    let claimed = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(claimed));
    let waiting = b.begun().await?;
    assert_eq!(b.w.delete(b.w.maker, &b.path).await?.status, 204);
    assert_eq!(b.resolve(claimed, ONE).await?.0, StatusCode::NOT_FOUND);
    b.assert_failed(claimed, CHANGED).await?;
    assert_eq!(b.claim(ONE).await?, None);
    b.assert_failed(waiting, CHANGED).await
}

#[tokio::test]
async fn a_waiting_claim_ends_with_the_server() -> TestResult {
    let mut b = bench().await?;
    b.external = b.external.clone().with_wait(Duration::from_secs(600));
    let external = b.external.clone();
    let stop = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        external.close();
    };
    let both = async { tokio::join!(b.claim(ONE), stop).0 };
    let got = tokio::time::timeout(Duration::from_secs(30), both).await?;
    assert_eq!(got?, None);
    // And no later one gets a task.
    b.begun().await?;
    assert_eq!(b.claim(ONE).await?, None);
    Ok(())
}

/// Every field of every event and span, as text.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<String>>);

impl Log {
    fn text(&self) -> String {
        let text = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        text.clone()
    }
}

impl Visit for Log {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let mut text = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let _written = writeln!(text, "{field}={value:?}");
    }
}

impl<S: tracing::Subscriber> Layer<S> for Log {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        event.record(&mut self.clone());
    }

    fn on_new_span(
        &self,
        attributes: &tracing::span::Attributes<'_>,
        _: &tracing::span::Id,
        _: Context<'_, S>,
    ) {
        attributes.record(&mut self.clone());
    }
}

#[tokio::test]
async fn the_password_is_written_nowhere() -> TestResult {
    let log = Log::default();
    let _on = tracing::subscriber::set_default(tracing_subscriber::registry().with(log.clone()));
    let b = bench().await?;
    // One that is read, one whose secret does not open, one whose report is refused.
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let (_, target) = b.resolve(id, ONE).await?;
    assert_eq!(target["password"], MARK);
    let words = json!([{"name": MARK, "result": "failed", "reason": MARK, "sqlstate": MARK}]);
    assert_eq!(b.finish(id, ONE, words).await?, StatusCode::BAD_REQUEST);
    assert_eq!(
        b.finish(id, ONE, all_passed()).await?,
        StatusCode::NO_CONTENT
    );
    b.edit(
        "UPDATE secret_versions SET ct = set_byte(ct, 0, get_byte(ct, 0) # 1) WHERE secret_id = $1",
        b.secret,
    )
    .await?;
    let id = b.begun().await?;
    assert_eq!(b.claim(ONE).await?, Some(id));
    let (status, problem) = b.resolve(id, ONE).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{problem}");
    assert!(!problem.to_string().contains(MARK), "{problem}");
    b.assert_failed(id, "KRISHIV_CONNECTION_SECRET_UNAVAILABLE")
        .await?;

    let logged = log.text();
    assert!(logged.contains("KRISHIV_SECRET_UNREADABLE"), "caught");
    assert_not_written(&b, &logged, MARK).await
}

/// `password` is in no log line and in no row of any table.
async fn assert_not_written(b: &Bench, logged: &str, password: &str) -> TestResult {
    let bytes = format!("{:?}", password.as_bytes());
    assert!(!logged.contains(password), "{logged}");
    assert!(!logged.contains(bytes.trim_matches(['[', ']'])), "{logged}");

    let mut admin = b.w.db.connect_admin().await?;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I', relname) FROM pg_class WHERE relnamespace = 'public'::regnamespace AND relkind = 'r'",
    )
    .fetch_all(&mut admin)
    .await?;
    assert!(tables.iter().any(|t| t == "connection_tasks"));
    let hex = password.bytes().fold(String::new(), |mut text, byte| {
        let _written = write!(text, "{byte:02x}");
        text
    });
    for table in tables {
        let sql = format!(
            "SELECT count(*) FROM {table} t WHERE strpos(t::text, $1) > 0 OR strpos(t::text, $2) > 0"
        );
        let found: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(password)
            .bind(&hex)
            .fetch_one(&mut admin)
            .await?;
        assert_eq!(found, 0, "{table}");
    }
    Ok(())
}
