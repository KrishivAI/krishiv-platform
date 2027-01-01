// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Iceberg REST routes on a real Postgres: the config answer, namespaces and tables through the router, with
//! a fixed gate standing in for the decision function.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use axum::{Extension, Router};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::{Caller, CallerClient, CallerToken, CapScope, TokenCap};
use krishiv_platform_catalog::branches::bases::BranchBases;
use krishiv_platform_catalog::branches::cleanup::BranchCleanup;
use krishiv_platform_catalog::branches::ref_name as branch_ref;
use krishiv_platform_catalog::branches::store as branch_store;
use krishiv_platform_catalog::branches::strays::{Finding, Found, StrayRefs};
use krishiv_platform_catalog::iceberg::address::Prefix;
use krishiv_platform_catalog::iceberg::cap::{CalledFor, OpenWork};
use krishiv_platform_catalog::iceberg::commit::admission::{AdmissionFlags, FreezeReason};
use krishiv_platform_catalog::iceberg::commit::check::{Files, ReadError, ReadFuture};
use krishiv_platform_catalog::iceberg::commit::hooks::{QuotaRoom, TableFacts, Writer};
use krishiv_platform_catalog::iceberg::commit::route::{
    CommitFacts, CommitLimits, Commits, TableFiles, WriteError, WriteFuture,
};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::gate::{
    Children, Gate, Kind, Object, PolicedFuture, Verb, View, ViewFuture,
};
use krishiv_platform_catalog::iceberg::keys::TableKeys;
use krishiv_platform_catalog::iceberg::routes::{IcebergState, Notice, router};
use krishiv_platform_catalog::iceberg::store::{LIST_ROUND, LIST_ROUNDS, TableRow};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{
    BranchId, ComputeId, JobId, PlatformId as _, RunId, StatementId, TagPolicyId, TokenId,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use tower::ServiceExt;
use uuid::Uuid;

#[path = "iceberg_routes/branch_warehouse.rs"]
mod branch_warehouse;
#[path = "iceberg_routes/hidden_refusals.rs"]
mod hidden_refusals;
#[path = "iceberg_routes/keys.rs"]
mod keys;
#[path = "iceberg_routes/transaction.rs"]
mod transaction;
#[path = "iceberg_routes/views.rs"]
mod views;

type TestResult = Result<(), Box<dyn Error>>;

/// A gate over fixed rules: the workspace is seen or not; an object whose name is in `hidden` is not seen (nor
/// anything under it); `verbs` are held on every seen object.
#[derive(Debug, Clone, Default)]
struct Fixed {
    no_workspace: bool,
    hidden: BTreeSet<String>,
    verbs: Vec<Verb>,
    permission_version: i64,
    /// What a list reads; every row without it.
    children: Option<Children>,
    /// The policies on every table.
    policed: Vec<Uuid>,
}

impl View for Fixed {
    fn children(&self, _parent: Object<'_>) -> Children {
        self.children.clone().unwrap_or(Children::All)
    }

    fn sees(&self, object: Object<'_>) -> bool {
        let names = match object {
            Object::Catalog(c) => vec![&c.name],
            Object::Schema { catalog, schema } => vec![&catalog.name, &schema.name],
            Object::Table {
                catalog,
                schema,
                table,
            } => vec![&catalog.name, &schema.name, &table.name],
            Object::View {
                catalog,
                schema,
                view,
            } => vec![&catalog.name, &schema.name, &view.name],
            Object::MetricView {
                catalog, schema, ..
            } => vec![&catalog.name, &schema.name],
        };
        names.iter().all(|n| !self.hidden.contains(n.as_str()))
    }

    fn may(&self, verb: Verb, object: Object<'_>) -> bool {
        self.sees(object) && self.verbs.contains(&verb)
    }

    fn permission_version(&self) -> i64 {
        self.permission_version
    }
}

impl Gate for Fixed {
    fn view<'a>(&'a self, _caller: &'a Caller, _workspace_id: Uuid) -> ViewFuture<'a> {
        let view = (!self.no_workspace).then(|| Box::new(self.clone()) as Box<dyn View>);
        Box::pin(async move { Ok(view) })
    }

    fn policed<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Caller,
        _: Uuid,
        _: Object<'a>,
    ) -> PolicedFuture<'a> {
        let ids = self.policed.clone();
        Box::pin(async move { Ok(ids) })
    }

    fn protected<'a>(&'a self, _: &'a mut TenantTx, _: Uuid, _: Object<'a>) -> PolicedFuture<'a> {
        let ids = self.policed.clone();
        Box::pin(async move { Ok(ids) })
    }
}

/// The other modules' side of a commit, in memory: files by address, and what the store answers when it fails.
#[derive(Debug, Clone, Default)]
struct Memory {
    flags: AdmissionFlags,
    facts: TableFacts,
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    read_error: Option<ReadError>,
    write_error: Option<WriteError>,
    /// Only a write under this address fails with `write_error`; every write without it.
    fails_under: Option<String>,
    /// A write under this address never ends.
    stalls_under: Option<String>,
    /// The metadata pointer another commit sets while step 6a writes.
    race: Option<(krishiv_platform_store::Store, Uuid, Uuid)>,
    /// Step 6a says it began, then waits until it is let go.
    hold: Option<Arc<(AtomicBool, AtomicBool)>>,
    /// Frozen personal schemas: `schema_frozen` when a commit's schemas hold one.
    frozen: BTreeSet<Uuid>,
    /// Every read waits for ever.
    stall_reads: bool,
    /// Step 7's recheck fails with a store error once step 6a wrote a file.
    swap_fails: bool,
    /// The revoked token: `token_revoked` when the request was sent with it.
    revoked: Option<CallerToken>,
    /// The token the route handed to `recheck`.
    token: Option<CallerToken>,
    /// The storage keys of tables; `None` for an install that gives none.
    keys: Option<Arc<keys::FakeKeys>>,
}

impl Recheck for Memory {
    fn flags<'a>(
        &'a self,
        _: &'a mut PgConnection,
        schemas: &'a [Uuid],
    ) -> TxFuture<'a, AdmissionFlags> {
        Box::pin(async move {
            let written = self.files.lock().map_or(true, |files| !files.is_empty());
            if self.swap_fails && written {
                return Err(sqlx::Error::Protocol("the connection was lost".to_owned()));
            }
            let mut flags = self.flags;
            flags.schema_frozen |= schemas.iter().any(|s| self.frozen.contains(s));
            flags.token_revoked |= self.token.is_some() && self.token == self.revoked;
            Ok(flags)
        })
    }

    fn tracking_lease<'a>(&'a self, _: &'a mut PgConnection, _: i64) -> TxFuture<'a, bool> {
        Box::pin(async move { Ok(true) })
    }
}

impl Files for Memory {
    fn read<'a>(&'a self, path: &'a str, max: u64) -> ReadFuture<'a> {
        Box::pin(async move {
            if let Some(error) = &self.read_error {
                return Err(error.clone());
            }
            if self.stall_reads {
                std::future::pending::<()>().await;
            }
            let files = self
                .files
                .lock()
                .map_err(|e| ReadError::Store(e.to_string()))?;
            let file = files.get(path).cloned().ok_or(ReadError::Missing)?;
            if u64::try_from(file.len()).is_ok_and(|len| len <= max) {
                Ok(file)
            } else {
                Err(ReadError::TooLarge)
            }
        })
    }
}

impl TableFiles for Memory {
    fn put_new<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> WriteFuture<'a> {
        Box::pin(async move {
            if self
                .stalls_under
                .as_ref()
                .is_some_and(|under| path.starts_with(under.as_str()))
            {
                std::future::pending::<()>().await;
            }
            // Held first, then the error: a write that is pending for a while and then fails.
            if let Some(hold) = &self.hold {
                hold.0.store(true, Ordering::SeqCst);
                while !hold.1.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            if let Some(error) = &self.write_error
                && self
                    .fails_under
                    .as_ref()
                    .is_none_or(|under| path.starts_with(under.as_str()))
            {
                return Err(error.clone());
            }
            if let Some((store, org, ws)) = &self.race {
                let failed = |e: String| WriteError::NotWritten(e);
                let mut tx = store
                    .workspace(*org, *ws)
                    .await
                    .map_err(|e| failed(e.to_string()))?;
                sqlx::query("UPDATE tables SET metadata_location = 's3://b/other.json'")
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| failed(e.to_string()))?;
                tx.commit().await.map_err(|e| failed(e.to_string()))?;
            }
            let mut files = self
                .files
                .lock()
                .map_err(|e| WriteError::NotWritten(e.to_string()))?;
            files.insert(path.to_owned(), bytes);
            Ok(())
        })
    }
}

impl Commits for Memory {
    fn recheck(&self, _: Uuid, by: &Committer) -> Arc<dyn Recheck> {
        let token = match *by {
            Committer::Caller { token, .. } => token,
            Committer::Work(_) => None,
        };
        Arc::new(Self {
            token,
            ..self.clone()
        })
    }

    fn facts<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Committer,
        _: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts> {
        Box::pin(async move {
            Ok(CommitFacts {
                facts: self.facts.clone(),
                writer: Writer::Client,
            })
        })
    }

    fn files(&self, _: Uuid, _: &Committer, _: &TableRow) -> Arc<dyn TableFiles> {
        Arc::new(self.clone())
    }

    fn managed_root(&self, _: Uuid, _: Uuid) -> String {
        "s3://root/".to_owned()
    }

    fn keys(&self) -> Option<&dyn TableKeys> {
        self.keys.as_deref().map(|k| k as &dyn TableKeys)
    }
}

fn all_verbs() -> Vec<Verb> {
    vec![
        Verb::Use,
        Verb::Read,
        Verb::Write,
        Verb::Manage,
        Verb::Create(Kind::Schema),
        Verb::Create(Kind::Table),
        Verb::Create(Kind::View),
    ]
}

/// An organization with workspace `Acme` (catalogs `Acme`, `users`, `system`) and the caller who owns them.
struct Ws {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    caller: Caller,
    catalog: Uuid,
}

impl Ws {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, ws, owner) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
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
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
             VALUES ($1, $2, 'Acme', 'acme', $3, 'local', 'active')",
        )
        .bind(org)
        .bind(ws)
        .bind(ws.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = db.store.workspace(org, ws).await?;
        let mut catalog = Uuid::nil();
        for (name, kind, role) in [
            ("Acme", "managed", "workspace"),
            ("users", "managed", "users"),
            ("system", "system", "system"),
        ] {
            let id: Uuid = sqlx::query_scalar(
                "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, \
                 created_by) VALUES ($1, $2, gen_random_uuid(), $3, lower($3), $4, $5, $6, $6) RETURNING id",
            )
            .bind(org)
            .bind(ws)
            .bind(name)
            .bind(kind)
            .bind(role)
            .bind(owner)
            .fetch_one(&mut *tx)
            .await?;
            if role == "workspace" {
                catalog = id;
            }
        }
        tx.commit().await?;
        Ok(Self {
            db,
            org,
            ws,
            caller: Caller {
                org_id: org,
                principal_id: owner,
            },
            catalog,
        })
    }

    fn prefix(&self) -> String {
        Prefix {
            workspace_id: self.ws,
            catalog_id: self.catalog,
            branch_id: None,
        }
        .encode()
    }

    fn state(&self, gate: Fixed) -> IcebergState {
        IcebergState::new(
            self.db.store.clone(),
            Arc::new(gate),
            Arc::new(Memory::default()),
        )
    }

    /// The router with the caller signed in.
    fn app(&self, gate: Fixed) -> Router {
        router(self.state(gate)).layer(Extension(self.caller))
    }

    /// A table row in a namespace (the routes create none in this part; the storage backend's create does).
    /// The tables `h00000` to `h<count - 1>` in a namespace, in one transaction of two set-based inserts (one per
    /// table took over a minute on a loaded runner).
    async fn tables(&self, schema: &str, count: i64) -> Result<(), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "WITH made AS (INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, \
             name_key, owner_id, created_by, state) SELECT $1, $2, gen_random_uuid(), s.id, 'table', 'relation', \
             n, n, $4, $4, 'live' FROM schemas s, (SELECT 'h' || lpad(i::text, 5, '0') AS n \
             FROM generate_series(0, $6 - 1) AS i) AS names WHERE s.catalog_id = $3 AND s.name_key = lower($5) \
             AND s.deleted_at IS NULL RETURNING id) \
             INSERT INTO tables (org_id, workspace_id, object_id, format, location, metadata_location, managed, \
             created_by) SELECT $1, $2, id, 'iceberg', 's3://b/' || id::text, 's3://b/' || id::text || '/m.json', \
             true, $4 FROM made",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(self.catalog)
        .bind(self.caller.principal_id)
        .bind(schema)
        .bind(count)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn table(&self, schema: &str, name: &str) -> Result<(), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
             created_by, state) SELECT $1, $2, gen_random_uuid(), s.id, 'table', 'relation', $4, lower($4), \
             $5, $5, 'live' FROM schemas s WHERE s.catalog_id = $3 AND s.name_key = lower($6) \
             AND s.deleted_at IS NULL RETURNING id",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(self.catalog)
        .bind(name)
        .bind(self.caller.principal_id)
        .bind(schema)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, metadata_location, managed, \
             created_by) VALUES ($1, $2, $3, 'iceberg', 's3://b/' || $3::text, \
             's3://b/' || $3::text || '/m.json', true, $4)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(self.caller.principal_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

impl Ws {
    /// The audit records, oldest first, as `action outcome kind name [privilege]` with their details, and the events
    /// as `type seq data`.
    async fn traces(&self) -> Result<(Vec<String>, Vec<(String, i64, Value)>), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let records = sqlx::query_scalar(
            "SELECT concat_ws(' ', action, outcome, object_kind, object_name, privilege, \
                    nullif(details::text, '{}')) FROM audit_records ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        let events: Vec<(String, i64, String)> =
            sqlx::query_as("SELECT type, seq, data::text FROM outbox ORDER BY insert_order")
                .fetch_all(&mut *tx)
                .await?;
        tx.rollback().await?;
        let events = events
            .into_iter()
            .map(|(kind, seq, data)| Ok((kind, seq, serde_json::from_str(&data)?)))
            .collect::<Result<_, serde_json::Error>>()?;
        Ok((records, events))
    }
}

/// The router with a bearer token's cap beside the caller, as the authentication layer inserts it for a token.
fn capped(app: Router, cap: Option<TokenCap>) -> Router {
    match cap {
        Some(cap) => app.layer(Extension(cap)),
        None => app,
    }
}

fn token(scope: CapScope, workspaces: &[Uuid]) -> Option<TokenCap> {
    Some(TokenCap {
        scope,
        workspaces: Arc::from(workspaces),
    })
}

/// A request body that never yields a frame: a client still uploading.
struct Endless;

impl axum::body::HttpBody for Endless {
    type Data = axum::body::Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        std::task::Poll::Pending
    }
}

/// Sends one request; answers the status and the JSON body (`Null` when empty).
async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let mut request = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(value) => {
            request = request.header("content-type", "application/json");
            Body::from(serde_json::to_vec(&value)?)
        }
        None => Body::empty(),
    };
    let response = app.clone().oneshot(request.body(body)?).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok((status, value))
}

fn kind(body: &Value) -> &str {
    body["error"]["type"].as_str().unwrap_or("")
}

#[tokio::test]
async fn the_config_answers_the_prefix_by_warehouse_and_alias() -> TestResult {
    let w = Ws::new().await?;
    let app = w.app(Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    });
    for warehouse in ["Acme/Acme", "acme/ACME", "Acme/workspace"] {
        let (status, body) = call(
            &app,
            Method::GET,
            &format!(
                "/iceberg/v1/config?warehouse={}",
                warehouse.replace('/', "%2F")
            ),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{warehouse}: {body}");
        assert_eq!(
            body["overrides"]["prefix"],
            json!(w.prefix()),
            "{warehouse}"
        );
        assert!(body["endpoints"].as_array().is_some_and(|e| !e.is_empty()));
    }
    let (status, body) = call(
        &app,
        Method::GET,
        "/iceberg/v1/config?warehouse=Acme/me",
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(body["overrides"]["prefix"], json!(w.prefix()));
    for warehouse in ["Acme/nope", "Other/Acme", "share:x", "Acme"] {
        let (status, body) = call(
            &app,
            Method::GET,
            &format!("/iceberg/v1/config?warehouse={warehouse}"),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{warehouse}");
        assert_eq!(kind(&body), "NoSuchWarehouseException");
        assert!(
            body["error"]["support_id"]
                .as_str()
                .is_some_and(|s| s.len() == 32)
        );
    }
    let (status, body) = call(&app, Method::GET, "/iceberg/v1/config", None).await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::BAD_REQUEST, "BadRequestException")
    );
    Ok(())
}

/// A 404's body with the support id dropped and the text the client asked for replaced, so two refusals of
/// different names compare equal when nothing else tells them apart.
fn shape(body: &Value, asked: &str) -> Value {
    let mut body = body.clone();
    if let Some(error) = body.get_mut("error").and_then(Value::as_object_mut) {
        error.remove("support_id");
        if let Some(message) = error.get("message").and_then(Value::as_str) {
            let message = message.replace(asked, "<asked>");
            error.insert("message".into(), Value::String(message));
        }
    }
    body
}

#[tokio::test]
async fn hidden_means_absent_and_no_caller_is_401() -> TestResult {
    let w = Ws::new().await?;
    // No signed-in caller: 401, before the path is read.
    let bare = router(w.state(Fixed::default()));
    let uri = format!("/iceberg/v1/{}/namespaces", w.prefix());
    let (status, body) = call(&bare, Method::GET, &uri, None).await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::UNAUTHORIZED, "NotAuthorizedException")
    );
    let (status, _) = call(&bare, Method::GET, "/iceberg/v1/x/namespaces/a%1Fb", None).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // A method no route of a routed path takes: the caller check (a route layer, so it wraps the method
    // fallback too) answers before the 405.
    let (status, _) = call(&bare, Method::PUT, &uri, None).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // Before the body is read: an anonymous upload whose body never ends is answered at once, and the header and
    // the body name the call's one support id.
    let endless = Request::builder()
        .method(Method::POST)
        .uri(&uri)
        .header("content-type", "application/json")
        .body(Body::new(Endless))?;
    let answer =
        tokio::time::timeout(Duration::from_secs(5), bare.clone().oneshot(endless)).await??;
    assert_eq!(answer.status(), StatusCode::UNAUTHORIZED);
    let header = answer
        .headers()
        .get("x-request-id")
        .ok_or("no X-Request-Id")?
        .to_str()?
        .to_owned();
    let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20).await?;
    let body: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(body["error"]["support_id"], json!(header), "{body}");

    // The reference: a catalog id that does not exist, asked by a caller who sees everything.
    let open = w.app(Fixed::default());
    let absent = format!("{}.{}", w.ws, Uuid::new_v4());
    let (status, body) = call(
        &open,
        Method::GET,
        &format!("/iceberg/v1/{absent}/namespaces"),
        None,
    )
    .await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::NOT_FOUND, "NoSuchWarehouseException")
    );
    let reference = shape(&body, &absent);
    // Prefixes of another form.
    for prefix in [
        w.catalog.to_string(),
        format!("{}.{}", w.ws.simple(), w.catalog.simple()),
    ] {
        let (status, body) = call(
            &open,
            Method::GET,
            &format!("/iceberg/v1/{prefix}/namespaces"),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{prefix}");
        assert_eq!(shape(&body, &prefix), reference, "{prefix}");
    }
    // The real prefix, seen by callers who must not see it.
    let stranger = router(w.state(Fixed::default())).layer(Extension(Caller {
        org_id: Uuid::new_v4(),
        principal_id: Uuid::new_v4(),
    }));
    let hidden = [
        w.app(Fixed {
            no_workspace: true,
            ..Fixed::default()
        }),
        w.app(Fixed {
            hidden: BTreeSet::from(["Acme".to_owned()]),
            ..Fixed::default()
        }),
        stranger,
    ];
    for (i, app) in hidden.iter().enumerate() {
        let (status, body) = call(app, Method::GET, &uri, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "case {i}");
        assert_eq!(shape(&body, &w.prefix()), reference, "case {i}");
    }

    // getConfig: an absent name, an absent workspace, a hidden workspace and a hidden catalog are one answer.
    let config = |warehouse: &str| {
        format!(
            "/iceberg/v1/config?warehouse={}",
            warehouse.replace('/', "%2F")
        )
    };
    let (status, body) = call(&open, Method::GET, &config("Acme/nope"), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let reference = shape(&body, "Acme/nope");
    let (_, body) = call(&open, Method::GET, &config("Other/Acme"), None).await?;
    assert_eq!(shape(&body, "Other/Acme"), reference);
    for (i, app) in hidden.iter().take(2).enumerate() {
        let (status, body) = call(app, Method::GET, &config("Acme/Acme"), None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "case {i}");
        assert_eq!(shape(&body, "Acme/Acme"), reference, "case {i}");
    }
    Ok(())
}

#[tokio::test]
async fn a_deleted_workspace_takes_no_call_by_its_prefix() -> TestResult {
    let w = Ws::new().await?;
    let app = w.app(Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    });
    let base = format!("/iceberg/v1/{}/namespaces", w.prefix());
    let (status, _) = call(&app, Method::POST, &base, Some(json!({"namespace": ["a"]}))).await?;
    assert_eq!(status, StatusCode::OK);
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE workspaces SET deleted_at = now() WHERE id = $1")
        .bind(w.ws)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    // The gate still answers a view (its grants stay until the purge); the routes refuse anyway.
    for (method, uri, body) in [
        (
            Method::POST,
            base.clone(),
            Some(json!({"namespace": ["b"]})),
        ),
        (Method::GET, base.clone(), None),
        (Method::DELETE, format!("{base}/a"), None),
    ] {
        let (status, answer) = call(&app, method.clone(), &uri, body).await?;
        assert_eq!(
            (status, kind(&answer)),
            (StatusCode::NOT_FOUND, "NoSuchWarehouseException"),
            "{method} {uri}"
        );
    }
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let schemas: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM schemas WHERE deleted_at IS NULL AND name_key IN ('a', 'b')",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(
        schemas, 1,
        "the namespace `b` was not made and `a` was not dropped"
    );
    Ok(())
}

/// A token limited to other workspaces gets the workspace as absent, by its prefix and by its warehouse name,
/// whatever its holder's grants there; one limited to it (or to none) gets it as its holder does.
#[tokio::test]
async fn a_workspace_limited_token_sees_only_its_workspaces() -> TestResult {
    let w = Ws::new().await?;
    let gate = || Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    };
    let namespaces = format!("/iceberg/v1/{}/namespaces", w.prefix());
    let config = "/iceberg/v1/config?warehouse=Acme%2FAcme";
    let elsewhere = capped(w.app(gate()), token(CapScope::Write, &[Uuid::new_v4()]));
    for (method, uri, body) in [
        (Method::GET, config.to_owned(), None),
        (Method::GET, namespaces.clone(), None),
        (
            Method::POST,
            namespaces.clone(),
            Some(json!({"namespace": ["a"]})),
        ),
    ] {
        let (status, answer) = call(&elsewhere, method.clone(), &uri, body).await?;
        assert_eq!(
            (status, kind(&answer)),
            (StatusCode::NOT_FOUND, "NoSuchWarehouseException"),
            "{method} {uri}"
        );
    }
    // A renamed warehouse's new name is told only to a caller who sees the workspace.
    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE workspaces SET name = 'Renamed', name_key = 'renamed' WHERE id = $1")
        .bind(w.ws)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspace_old_names (org_id, renamed_workspace_id, name_key, until) \
         VALUES ($1, $2, 'acme', now() + interval '1 day')",
    )
    .bind(w.org)
    .bind(w.ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (status, answer) = call(&elsewhere, Method::GET, config, None).await?;
    assert_eq!(
        (status, kind(&answer)),
        (StatusCode::NOT_FOUND, "NoSuchWarehouseException"),
        "{answer}"
    );
    assert!(!answer.to_string().contains("Renamed"), "{answer}");
    let renamed = "/iceberg/v1/config?warehouse=Renamed%2FAcme";
    let (status, answer) = call(&elsewhere, Method::GET, renamed, None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    for cap in [token(CapScope::Write, &[w.ws]), token(CapScope::Write, &[])] {
        let app = capped(w.app(gate()), cap);
        let (status, answer) = call(&app, Method::GET, &namespaces, None).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let (status, answer) = call(&app, Method::GET, renamed, None).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let (_, answer) = call(&app, Method::GET, config, None).await?;
        assert!(answer.to_string().contains("Renamed"), "{answer}");
    }
    Ok(())
}

/// A `read` or `run` token holds `USE` and `READ` only: a namespace create is refused with `403` though its holder
/// may, and nothing is made; a `write` token makes it.
#[tokio::test]
async fn a_read_token_creates_no_namespace() -> TestResult {
    let w = Ws::new().await?;
    let gate = || Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    };
    let namespaces = format!("/iceberg/v1/{}/namespaces", w.prefix());
    for scope in [CapScope::Read, CapScope::Run] {
        let app = capped(w.app(gate()), token(scope, &[w.ws]));
        let (status, answer) = call(&app, Method::GET, &namespaces, None).await?;
        assert_eq!(status, StatusCode::OK, "{scope:?} {answer}");
        let (status, answer) = call(
            &app,
            Method::POST,
            &namespaces,
            Some(json!({"namespace": ["a"]})),
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{scope:?} {answer}");
        let message = answer["error"]["message"].as_str().unwrap_or("");
        assert!(message.contains("token's scope"), "{message}");
    }
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let made: i64 = sqlx::query_scalar("SELECT count(*) FROM schemas WHERE name_key = 'a'")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(made, 0);
    let app = capped(w.app(gate()), token(CapScope::Write, &[w.ws]));
    let (status, answer) = call(
        &app,
        Method::POST,
        &namespaces,
        Some(json!({"namespace": ["a"]})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    Ok(())
}

/// Every verb but `missing`.
fn all_but(missing: Verb) -> Vec<Verb> {
    all_verbs().into_iter().filter(|v| *v != missing).collect()
}

#[tokio::test]
async fn each_write_needs_its_verb() -> TestResult {
    let w = Ws::new().await?;
    let owner = w.app(Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    });
    let base = format!("/iceberg/v1/{}/namespaces", w.prefix());
    for ns in ["a", "b"] {
        call(
            &owner,
            Method::POST,
            &base,
            Some(json!({"namespace": [ns]})),
        )
        .await?;
    }
    w.table("a", "t").await?;
    let rename = json!({"source": {"namespace": ["a"], "name": "t"},
                        "destination": {"namespace": ["b"], "name": "t"}});
    let rename_uri = format!("/iceberg/v1/{}/tables/rename", w.prefix());
    // Each write, refused to a caller who holds every verb but the one it needs.
    let refused = [
        (
            Verb::Create(Kind::Schema),
            Method::POST,
            base.clone(),
            Some(json!({"namespace": ["c"]})),
        ),
        (Verb::Manage, Method::DELETE, format!("{base}/b"), None),
        (
            Verb::Manage,
            Method::POST,
            format!("{base}/a/properties"),
            Some(json!({"updates": {"k": "v"}})),
        ),
        (
            Verb::Manage,
            Method::DELETE,
            format!("{base}/a/tables/t"),
            None,
        ),
        (
            Verb::Manage,
            Method::POST,
            rename_uri.clone(),
            Some(rename.clone()),
        ),
        (
            Verb::Create(Kind::Table),
            Method::POST,
            rename_uri.clone(),
            Some(rename.clone()),
        ),
    ];
    for (missing, method, uri, body) in refused {
        let app = w.app(Fixed {
            verbs: all_but(missing),
            ..Fixed::default()
        });
        let (status, answer) = call(&app, method.clone(), &uri, body).await?;
        assert_eq!(
            (status, kind(&answer)),
            (StatusCode::FORBIDDEN, "ForbiddenException"),
            "{method} {uri} without {missing:?}"
        );
    }
    // Nothing changed.
    let (_, body) = call(&owner, Method::GET, &base, None).await?;
    assert_eq!(body["namespaces"], json!([["a"], ["b"]]));
    let (_, body) = call(&owner, Method::GET, &format!("{base}/a"), None).await?;
    assert!(body["properties"].get("k").is_none());
    let (status, _) = call(&owner, Method::HEAD, &format!("{base}/a/tables/t"), None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // The system catalog takes no write even with every verb.
    let (_, config) = call(
        &owner,
        Method::GET,
        "/iceberg/v1/config?warehouse=Acme%2Fsystem",
        None,
    )
    .await?;
    let prefix = config["overrides"]["prefix"].as_str().ok_or("no prefix")?;
    let (status, body) = call(
        &owner,
        Method::POST,
        &format!("/iceberg/v1/{prefix}/namespaces"),
        Some(json!({"namespace": ["x"]})),
    )
    .await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::FORBIDDEN, "ForbiddenException")
    );
    Ok(())
}

/// Journey J17 step 5: each write of a namespace or a table leaves one record and one event, a
/// refused one a record only, and one that fails nothing.
#[tokio::test]
async fn each_write_is_audited_and_evented_and_a_refusal_is_audited() -> TestResult {
    let w = Ws::new().await?;
    let owner = w.app(Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    });
    let base = format!("/iceberg/v1/{}/namespaces", w.prefix());
    let rename_uri = format!("/iceberg/v1/{}/tables/rename", w.prefix());
    for ns in ["a", "b c"] {
        let body = json!({"namespace": [ns], "properties": {"secret-key": "secret-value"}});
        call(&owner, Method::POST, &base, Some(body)).await?;
    }
    w.table("a", "t").await?;
    w.table("a", "ext").await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "UPDATE tables SET managed = false FROM objects o WHERE o.id = object_id AND o.name = 'ext'",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    // Refused, each without the verb it needs; and one that fails after the check (the namespace is not empty).
    let manage = w.app(Fixed {
        verbs: all_but(Verb::Manage),
        ..Fixed::default()
    });
    let create = w.app(Fixed {
        verbs: all_but(Verb::Create(Kind::Table)),
        ..Fixed::default()
    });
    let no_schema = w.app(Fixed {
        verbs: all_but(Verb::Create(Kind::Schema)),
        ..Fixed::default()
    });
    let rename = json!({"source": {"namespace": ["a"], "name": "t"},
                        "destination": {"namespace": ["b c"], "name": "T 2"}});
    let table_uri = format!("{base}/a/tables/t");
    for (app, method, uri, body) in [
        (&manage, Method::DELETE, &table_uri, None),
        (&manage, Method::DELETE, &format!("{base}/a"), None),
        (&create, Method::POST, &rename_uri, Some(rename.clone())),
        (&manage, Method::POST, &rename_uri, Some(rename.clone())),
        (
            &manage,
            Method::POST,
            &format!("{base}/a/properties"),
            Some(json!({"updates": {"k": "v"}})),
        ),
        (
            &no_schema,
            Method::POST,
            &base,
            Some(json!({"namespace": ["c"]})),
        ),
    ] {
        let (status, _) = call(app, method, uri, body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
    }
    let (status, _) = call(&owner, Method::DELETE, &format!("{base}/a"), None).await?;
    assert_eq!(status, StatusCode::CONFLICT);

    for (method, uri, body) in [
        (
            Method::POST,
            format!("{base}/a/properties"),
            Some(json!({"updates": {"k": "v"}, "removals": ["secret-key", "none"]})),
        ),
        (Method::POST, rename_uri, Some(rename)),
        (Method::DELETE, format!("{base}/b%20c/tables/T%202"), None),
        (Method::DELETE, format!("{base}/a/tables/ext"), None),
        (Method::DELETE, format!("{base}/a"), None),
    ] {
        let (status, body) = call(&owner, method, &uri, body).await?;
        assert!(status.is_success(), "{uri}: {status} {body}");
    }

    let (records, events) = w.traces().await?;
    assert_eq!(
        records,
        [
            "schema.create allowed schema Acme.a",
            "schema.create allowed schema Acme.`b c`",
            "object.drop denied table Acme.a.t MANAGE",
            "schema.drop denied schema Acme.a MANAGE",
            "object.rename denied schema Acme.`b c` CREATE TABLE",
            "object.rename denied table Acme.a.t MANAGE",
            "schema.update denied schema Acme.a MANAGE",
            "schema.create denied catalog Acme CREATE SCHEMA",
            r#"schema.update allowed schema Acme.a {"properties_set": "1", "properties_removed": "1"}"#,
            r#"object.rename allowed table Acme.a.t {"new_name": "Acme.`b c`.`T 2`"}"#,
            r#"object.drop allowed table Acme.`b c`.`T 2` {"in_trash": "true"}"#,
            r#"object.drop allowed table Acme.a.ext {"in_trash": "false"}"#,
            r#"schema.drop allowed schema Acme.a {"in_trash": "true"}"#,
        ]
    );
    let short: Vec<String> = events
        .iter()
        .map(|(kind, seq, data)| format!("{kind} {seq} {}", data["full_name"]))
        .collect();
    assert_eq!(
        short,
        [
            r#"schema.created 1 "Acme.a""#,
            r#"schema.created 1 "Acme.`b c`""#,
            r#"object.altered 2 "Acme.a""#,
            r#"object.renamed 2 "Acme.a.t""#,
            r#"object.dropped 3 "Acme.`b c`.`T 2`""#,
            r#"object.dropped 2 "Acme.a.ext""#,
            r#"object.dropped 3 "Acme.a""#,
        ]
    );
    let dropped = events.last().map(|(_, _, data)| data);
    assert_eq!(
        dropped.map(|d| (&d["kind"], &d["in_trash"])),
        Some((&json!("schema"), &json!(true)))
    );
    // Neither a property's key nor its value is in any of them.
    assert!(!format!("{records:?}{events:?}").contains("secret"));
    Ok(())
}

/// Equal refusals of one minute leave ten records, each with the token whose scope
/// refused it: the holder may drop the namespace.
#[tokio::test]
async fn refusals_by_a_tokens_scope_name_the_token_and_are_capped() -> TestResult {
    let w = Ws::new().await?;
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let mut state = w.state(Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    });
    state.clock = clock.clone();
    let id = TokenId::from_uuid(Uuid::new_v4());
    let with = |scope| {
        capped(
            router(state.clone())
                .layer(Extension(w.caller))
                .layer(Extension(CallerToken(id))),
            token(scope, &[]),
        )
    };
    let base = format!("/iceberg/v1/{}/namespaces", w.prefix());
    let (status, _) = call(
        &with(CapScope::Write),
        Method::POST,
        &base,
        Some(json!({"namespace": ["a"]})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let read = with(CapScope::Read);
    for _ in 0..11 {
        let (status, _) = call(&read, Method::DELETE, &format!("{base}/a"), None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    // All of them, and those with the token.
    let rows = async || -> Result<(i64, i64), Box<dyn Error>> {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let found = sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE token_id = $1) FROM audit_records \
             WHERE action = 'schema.drop' AND outcome = 'denied'",
        )
        .bind(id.to_string())
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(found)
    };
    assert_eq!(rows().await?, (10, 10));
    // The next minute counts anew.
    clock.advance(SignedDuration::from_mins(1));
    call(&read, Method::DELETE, &format!("{base}/a"), None).await?;
    assert_eq!(rows().await?, (11, 11));
    let made: Option<String> = {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        sqlx::query_scalar("SELECT token_id FROM audit_records WHERE action = 'schema.create'")
            .fetch_one(&mut *tx)
            .await?
    };
    assert_eq!(made, Some(id.to_string()));
    Ok(())
}

/// A write's record and a refusal's name the client, the address and the user agent of the call, as the API's records
/// do.
#[tokio::test]
async fn records_name_the_client_address_and_user_agent_of_the_call() -> TestResult {
    let w = Ws::new().await?;
    let state = w.state(Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    });
    let with = |scope| {
        capped(
            router(state.clone())
                .layer(Extension(w.caller))
                .layer(Extension(CallerClient::Cli))
                .layer(Extension(ConnectInfo(SocketAddr::from((
                    [10, 1, 2, 3],
                    4000,
                ))))),
            token(scope, &[]),
        )
    };
    let base = format!("/iceberg/v1/{}/namespaces", w.prefix());
    let send = async |app: Router, method: Method, uri: &str, body: Body| {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .header("user-agent", "krishiv-cli/0.2")
            .body(body)?;
        Ok::<_, Box<dyn Error>>(app.oneshot(request).await?.status())
    };
    let made = Body::from(serde_json::to_vec(&json!({"namespace": ["a"]}))?);
    assert_eq!(
        send(with(CapScope::Write), Method::POST, &base, made).await?,
        StatusCode::OK
    );
    let refused = send(
        with(CapScope::Read),
        Method::DELETE,
        &format!("{base}/a"),
        Body::empty(),
    )
    .await?;
    assert_eq!(refused, StatusCode::FORBIDDEN);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    type Row = (String, Option<String>, Option<String>, Option<String>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT action || ' ' || outcome, client, host(client_ip), user_agent FROM audit_records ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let sent = |what: &str| {
        (
            what.to_owned(),
            Some("cli".to_owned()),
            Some("10.1.2.3".to_owned()),
            Some("krishiv-cli/0.2".to_owned()),
        )
    };
    assert_eq!(
        rows,
        [sent("schema.create allowed"), sent("schema.drop denied")]
    );
    Ok(())
}

#[tokio::test]
async fn a_namespace_lives_through_the_routes() -> TestResult {
    let w = Ws::new().await?;
    let app = w.app(Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    });
    let base = format!("/iceberg/v1/{}/namespaces", w.prefix());
    let (status, body) = call(
        &app,
        Method::POST,
        &base,
        Some(json!({"namespace": ["Sales"], "properties": {"owner": "a", "comment": "c"}})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["namespace"], json!(["Sales"]));
    assert_eq!(body["properties"]["comment"], json!("c"));
    let (status, body) = call(
        &app,
        Method::POST,
        &base,
        Some(json!({"namespace": ["sales"]})),
    )
    .await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::CONFLICT, "AlreadyExistsException")
    );
    let (status, body) = call(
        &app,
        Method::POST,
        &base,
        Some(json!({"namespace": ["a", "b"]})),
    )
    .await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::BAD_REQUEST, "BadRequestException")
    );
    let (status, body) = call(&app, Method::POST, &base, Some(json!({"nope": 1}))).await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::BAD_REQUEST, "BadRequestException")
    );

    let (status, body) = call(&app, Method::GET, &format!("{base}/SALES"), None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["properties"]["owner"], json!("a"));
    let (status, body) = call(&app, Method::HEAD, &format!("{base}/sales"), None).await?;
    assert_eq!((status, body), (StatusCode::NO_CONTENT, Value::Null));
    let (status, _) = call(&app, Method::HEAD, &format!("{base}/nope"), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // A nested namespace cannot be made (above), so none exists: every request that names one says so.
    for (method, path) in [
        (Method::GET, "sales%1Fb"),
        (Method::DELETE, "sales%1Fb"),
        (Method::GET, "sales%1Fb/tables"),
        (Method::POST, "sales%1Fb/properties"),
    ] {
        let sent = (method == Method::POST).then(|| json!({"updates": {"x": "1"}}));
        let (status, body) = call(&app, method.clone(), &format!("{base}/{path}"), sent).await?;
        assert_eq!(
            (status, kind(&body)),
            (StatusCode::NOT_FOUND, "NoSuchNamespaceException"),
            "{method} {path}"
        );
    }
    let (status, _) = call(&app, Method::HEAD, &format!("{base}/sales%1Fb"), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = call(&app, Method::GET, &format!("{base}?parent=sales%1Fb"), None).await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::NOT_FOUND, "NoSuchNamespaceException")
    );

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{base}/sales/properties"),
        Some(json!({"updates": {"x": "1"}, "removals": ["owner", "missing"]})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["updated"], json!(["x"]));
    assert_eq!(body["removed"], json!(["owner"]));
    assert_eq!(body["missing"], json!(["missing"]));
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{base}/sales/properties"),
        Some(json!({"updates": {"x": "2"}, "removals": ["x"]})),
    )
    .await?;
    assert_eq!(
        (status, kind(&body)),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "UnprocessableEntityException"
        )
    );

    let (status, body) = call(&app, Method::GET, &base, None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["namespaces"], json!([["Sales"]]));
    let (status, body) = call(&app, Method::GET, &format!("{base}?parent=sales"), None).await?;
    assert_eq!((status, &body["namespaces"]), (StatusCode::OK, &json!([])));
    let (status, _) = call(&app, Method::GET, &format!("{base}?parent=nope"), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    w.table("sales", "orders").await?;
    let (status, body) = call(&app, Method::DELETE, &format!("{base}/sales"), None).await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::CONFLICT, "NamespaceNotEmptyException")
    );
    let (status, _) = call(
        &app,
        Method::DELETE,
        &format!("{base}/sales/tables/orders"),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(&app, Method::DELETE, &format!("{base}/sales"), None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(&app, Method::GET, &format!("{base}/sales"), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

/// `catalog.md` section 3.3: the `409` of a taken name, or of a schema that is not empty, goes only to a caller with
/// the right to create or drop there. One without it gets the `403` a free name gets, word for word.
#[tokio::test]
async fn a_taken_name_is_told_only_to_a_caller_with_the_right() -> TestResult {
    let w = Ws::new().await?;
    let app = w.app(Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    });
    let base = format!("/iceberg/v1/{}/namespaces", w.prefix());
    for ns in ["taken", "other"] {
        call(&app, Method::POST, &base, Some(json!({"namespace": [ns]}))).await?;
    }
    w.table("taken", "orders").await?;
    w.table("other", "mine").await?;
    let rename = format!("/iceberg/v1/{}/tables/rename", w.prefix());
    let named = |name: &str| {
        [
            (base.clone(), json!({"namespace": [name]})),
            (
                format!("{base}/taken/tables"),
                json!({"name": name, "schema": {"type": "struct", "schema-id": 0, "fields": []}}),
            ),
            (
                rename.clone(),
                json!({"source": {"namespace": ["other"], "name": "mine"},
                       "destination": {"namespace": ["taken"], "name": name}}),
            ),
        ]
    };
    for verbs in [vec![], vec![Verb::Manage]] {
        let without = w.app(Fixed {
            verbs,
            ..Fixed::default()
        });
        for taken in ["taken", "orders"] {
            for ((uri, used), (_, free)) in named(taken).into_iter().zip(named("free")) {
                let (status, used) = call(&without, Method::POST, &uri, Some(used)).await?;
                assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {used}");
                let (_, free) = call(&without, Method::POST, &uri, Some(free)).await?;
                assert_eq!(shape(&used, taken), shape(&free, "free"), "{uri}");
            }
        }
    }
    let without = w.app(Fixed::default());
    let (status, body) = call(&without, Method::DELETE, &format!("{base}/taken"), None).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    Ok(())
}

/// Spark asks for the metadata table `a.t1.snapshots` as the table `snapshots` of the namespace `a.t1` first, and
/// reads the table `a.t1` only after an absence. The answer is the same for a table that is there, hidden or absent.
#[tokio::test]
async fn a_table_under_a_nested_namespace_is_absent() -> TestResult {
    let w = Ws::new().await?;
    let app = w.app(Fixed {
        verbs: all_verbs(),
        hidden: BTreeSet::from(["secret".to_owned()]),
        ..Fixed::default()
    });
    let base = format!("/iceberg/v1/{}/namespaces", w.prefix());
    call(&app, Method::POST, &base, Some(json!({"namespace": ["a"]}))).await?;
    for t in ["t1", "secret"] {
        w.table("a", t).await?;
    }
    for table in ["t1", "secret", "nope"] {
        let path = format!("{base}/a%1F{table}/tables/snapshots");
        for method in [Method::GET, Method::DELETE] {
            let (status, body) = call(&app, method.clone(), &path, None).await?;
            assert_eq!(
                (status, kind(&body)),
                (StatusCode::NOT_FOUND, "NoSuchTableException"),
                "{method} {table}"
            );
            let said = body["error"]["message"].as_str().ok_or("no message")?;
            assert!(said.contains(&format!("a.{table}.snapshots")), "{said}");
        }
        let (status, _) = call(&app, Method::HEAD, &path, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{table}");
    }
    // So it is for a commit to it and for a rename of it.
    let commit = json!({"requirements": [], "updates": []});
    let rename = json!({"source": {"namespace": ["a", "t1"], "name": "snapshots"},
        "destination": {"namespace": ["a"], "name": "t2"}});
    for (path, sent) in [
        (format!("{base}/a%1Ft1/tables/snapshots"), commit),
        (format!("/iceberg/v1/{}/tables/rename", w.prefix()), rename),
    ] {
        let (status, body) = call(&app, Method::POST, &path, Some(sent)).await?;
        assert_eq!(
            (status, kind(&body)),
            (StatusCode::NOT_FOUND, "NoSuchTableException"),
            "{path}"
        );
    }
    // A table to rename into one is a bad request, as a table to make there and the namespace are.
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/iceberg/v1/{}/tables/rename", w.prefix()),
        Some(json!({"source": {"namespace": ["a"], "name": "t1"},
            "destination": {"namespace": ["a", "t1"], "name": "t2"}})),
    )
    .await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::BAD_REQUEST, "BadRequestException")
    );
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("{base}/a%1Ft1/tables"),
        Some(new_table("snapshots")),
    )
    .await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::BAD_REQUEST, "BadRequestException")
    );
    Ok(())
}

#[tokio::test]
async fn tables_list_rename_and_hide() -> TestResult {
    let w = Ws::new().await?;
    let app = w.app(Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    });
    let base = format!("/iceberg/v1/{}/namespaces", w.prefix());
    for ns in ["a", "b"] {
        call(&app, Method::POST, &base, Some(json!({"namespace": [ns]}))).await?;
    }
    for t in ["t1", "t2", "t3", "secret"] {
        w.table("a", t).await?;
    }
    let hiding = w.app(Fixed {
        verbs: all_verbs(),
        hidden: BTreeSet::from(["secret".to_owned()]),
        ..Fixed::default()
    });
    let (status, body) = call(
        &hiding,
        Method::GET,
        &format!("{base}/a/tables?pageSize=2"),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["identifiers"],
        json!([{"namespace": ["a"], "name": "t1"}, {"namespace": ["a"], "name": "t2"}])
    );
    let token = body["next-page-token"]
        .as_str()
        .ok_or("no token")?
        .to_owned();
    let (_, body) = call(
        &hiding,
        Method::GET,
        &format!("{base}/a/tables?pageSize=2&pageToken={token}"),
        None,
    )
    .await?;
    assert_eq!(
        body["identifiers"],
        json!([{"namespace": ["a"], "name": "t3"}])
    );
    assert!(body.get("next-page-token").is_none());
    // A token of another list is refused; a bad page size too.
    let (status, _) = call(
        &hiding,
        Method::GET,
        &format!("{base}/b/tables?pageToken={token}"),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &hiding,
        Method::GET,
        &format!("{base}/a/tables?pageSize=x"),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for method in [Method::HEAD, Method::DELETE] {
        let (status, body) =
            call(&hiding, method, &format!("{base}/a/tables/secret"), None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.is_null() || kind(&body) == "NoSuchTableException");
    }

    let rename = format!("/iceberg/v1/{}/tables/rename", w.prefix());
    let (status, body) = call(
        &app,
        Method::POST,
        &rename,
        Some(json!({"source": {"namespace": ["a"], "name": "t1"},
                    "destination": {"namespace": ["b"], "name": "moved"}})),
    )
    .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, _) = call(&app, Method::HEAD, &format!("{base}/b/tables/moved"), None).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(&app, Method::HEAD, &format!("{base}/a/tables/t1"), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = call(
        &app,
        Method::POST,
        &rename,
        Some(json!({"source": {"namespace": ["a"], "name": "t2"},
                    "destination": {"namespace": ["a"], "name": "T3"}})),
    )
    .await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::CONFLICT, "AlreadyExistsException")
    );
    let (status, body) = call(
        &app,
        Method::POST,
        &rename,
        Some(json!({"source": {"namespace": ["a"], "name": "t2"},
                    "destination": {"namespace": ["nope"], "name": "t2"}})),
    )
    .await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::NOT_FOUND, "NoSuchNamespaceException")
    );
    // A hidden target namespace is absent too.
    let target_hidden = w.app(Fixed {
        verbs: all_verbs(),
        hidden: BTreeSet::from(["b".to_owned()]),
        ..Fixed::default()
    });
    let (status, _) = call(
        &target_hidden,
        Method::POST,
        &rename,
        Some(json!({"source": {"namespace": ["a"], "name": "t2"},
                    "destination": {"namespace": ["b"], "name": "t2"}})),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn a_list_with_nothing_visible_in_its_rounds_is_counted() -> TestResult {
    let w = Ws::new().await?;
    let owner = w.app(Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    });
    let base = format!("/iceberg/v1/{}/namespaces", w.prefix());
    call(
        &owner,
        Method::POST,
        &base,
        Some(json!({"namespace": ["a"]})),
    )
    .await?;
    let rows = LIST_ROUND * i64::try_from(LIST_ROUNDS)? + 1;
    w.tables("a", rows).await?;
    let hidden: BTreeSet<String> = (0..rows).map(|i| format!("h{i:05}")).collect();
    let mut state = w.state(Fixed {
        verbs: all_verbs(),
        hidden,
        ..Fixed::default()
    });
    let counter = Arc::clone(&state.truncated_lists);
    let notices = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&notices);
    state.notices = Arc::new(move |notice: &Notice| {
        if let Ok(mut lines) = sink.lock() {
            lines.push(notice.clone());
        }
    });
    let app = router(state).layer(Extension(w.caller));
    let (status, body) = call(&app, Method::GET, &format!("{base}/a/tables"), None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["identifiers"], json!([]));
    assert!(body.get("next-page-token").is_none());
    assert_eq!(counter.load(Ordering::Relaxed), 1);
    let lines = notices.lock().map_err(|_| "poisoned")?.clone();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].event, "iceberg.list_truncated");
    assert!(
        lines[0].cause.as_str().starts_with("tables in "),
        "{lines:?}"
    );
    assert!(lines[0].trace_id.is_some(), "{lines:?}");
    Ok(())
}

#[tokio::test]
async fn a_list_reads_only_what_the_view_says_it_may_hold() -> TestResult {
    let w = Ws::new().await?;
    let owner = w.app(Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    });
    let base = format!("/iceberg/v1/{}/namespaces", w.prefix());
    call(
        &owner,
        Method::POST,
        &base,
        Some(json!({"namespace": ["a"]})),
    )
    .await?;
    let rows = LIST_ROUND * i64::try_from(LIST_ROUNDS)? + 1;
    w.tables("a", rows).await?;
    // Only the last name is visible, behind the rows one request may read.
    let last = format!("h{:05}", rows - 1);
    let hidden: BTreeSet<String> = (0..rows - 1).map(|i| format!("h{i:05}")).collect();
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM objects WHERE name = $1")
        .bind(&last)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    let only = |ids| {
        Some(Children::Only {
            ids,
            owner: Some(Uuid::new_v4()),
        })
    };
    for (children, listed, counted) in [
        (None, json!([]), 1),
        (
            only(vec![id]),
            json!([{"namespace": ["a"], "name": last}]),
            0,
        ),
        (Some(Children::None), json!([]), 0),
    ] {
        let state = w.state(Fixed {
            verbs: all_verbs(),
            hidden: hidden.clone(),
            children: children.clone(),
            ..Fixed::default()
        });
        let counter = Arc::clone(&state.truncated_lists);
        let app = router(state).layer(Extension(w.caller));
        let (status, body) = call(&app, Method::GET, &format!("{base}/a/tables"), None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["identifiers"], listed, "{children:?}");
        assert!(body.get("next-page-token").is_none());
        assert_eq!(counter.load(Ordering::Relaxed), counted, "{children:?}");
    }
    // The namespaces' list asks the same.
    let app = w.app(Fixed {
        verbs: all_verbs(),
        children: Some(Children::None),
        ..Fixed::default()
    });
    let (status, body) = call(&app, Method::GET, &base, None).await?;
    assert_eq!((status, &body["namespaces"]), (StatusCode::OK, &json!([])));
    Ok(())
}

#[tokio::test]
async fn the_config_lists_only_mounted_operations() -> TestResult {
    let w = Ws::new().await?;
    let app = w.app(Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    });
    // `n`, `t` and `v` exist, so no mounted operation answers an empty `404` (the router's answer to an unmounted one).
    call(
        &app,
        Method::POST,
        &format!("/iceberg/v1/{}/namespaces", w.prefix()),
        Some(json!({"namespace": ["n"]})),
    )
    .await?;
    w.table("n", "t").await?;
    let views = format!("/iceberg/v1/{}/namespaces/n/views", w.prefix());
    let (status, body) = call(&app, Method::POST, &views, Some(views::new_view("v"))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, config) = call(
        &app,
        Method::GET,
        "/iceberg/v1/config?warehouse=Acme%2FAcme",
        None,
    )
    .await?;
    let endpoints: Vec<String> = serde_json::from_value(config["endpoints"].clone())?;
    let mut by_path: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for endpoint in &endpoints {
        let (method, path) = endpoint.split_once(' ').ok_or("no method")?;
        by_path
            .entry(path.to_owned())
            .or_default()
            .push(method.to_owned());
    }
    let prefix = w.prefix();
    for (path, methods) in by_path {
        let uri = format!(
            "/iceberg{}",
            path.replace("{prefix}", &prefix)
                .replace("{namespace}", "n")
                .replace("{table}", "t")
                .replace("{view}", "v")
        );
        for method in methods {
            let method = Method::from_bytes(method.as_bytes())?;
            let (status, body) = call(&app, method.clone(), &uri, None).await?;
            assert_ne!(status, StatusCode::METHOD_NOT_ALLOWED, "{method} {uri}");
            assert!(
                status != StatusCode::NOT_FOUND || !body.is_null(),
                "{method} {uri} is not mounted"
            );
        }
    }
    Ok(())
}

/// A workspace with the table `n.t`, its stored metadata in memory.
struct Table {
    w: Ws,
    memory: Memory,
    limits: CommitLimits,
    base: String,
    location: String,
    /// The bearer token's cap the requests carry; `None` for a caller with its holder's grants.
    cap: Option<TokenCap>,
    /// The bearer token the requests are sent with; `None` for a session.
    token: Option<CallerToken>,
}

/// `(seq, snapshot, moved, operation, total records, data files, delete files)`.
type StatsRow = (
    i64,
    i64,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

impl Table {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let w = Ws::new().await?;
        let app = w.app(Fixed {
            verbs: all_verbs(),
            ..Fixed::default()
        });
        let uri = format!("/iceberg/v1/{}/namespaces", w.prefix());
        call(&app, Method::POST, &uri, Some(json!({"namespace": ["n"]}))).await?;
        w.table("n", "t").await?;
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let (location, base): (String, String) =
            sqlx::query_as("SELECT location, metadata_location FROM tables")
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        let memory = Memory::default();
        let metadata = json!({
            "format-version": 2, "table-uuid": "9c12d441-03fe-4693-9a96-a0705ddf69c1", "location": location,
            "last-sequence-number": 0, "last-updated-ms": 1000, "last-column-id": 1, "current-schema-id": 0,
            "schemas": [{"type": "struct", "schema-id": 0, "fields": [
                {"id": 1, "name": "a", "required": false, "type": "long"}]}],
            "default-spec-id": 0, "partition-specs": [{"spec-id": 0, "fields": []}], "last-partition-id": 999,
            "default-sort-order-id": 0, "sort-orders": [{"order-id": 0, "fields": []}], "properties": {},
            "x-kept": true
        });
        memory
            .files
            .lock()
            .map_err(|e| e.to_string())?
            .insert(base.clone(), serde_json::to_vec(&metadata)?);
        Ok(Self {
            w,
            memory,
            limits: CommitLimits::default(),
            base,
            location,
            cap: None,
            token: None,
        })
    }

    /// Commits `body` through the router; answers it with the causes logged.
    async fn commit(
        &self,
        gate: Fixed,
        body: Value,
    ) -> Result<(StatusCode, Value, Vec<String>), Box<dyn Error>> {
        let logged = Arc::new(Mutex::new(Vec::new()));
        let sink = logged.clone();
        let mut state = self.w.state(gate);
        state.commits = Arc::new(self.memory.clone());
        state.commit_limits = self.limits.clone();
        state.failures = Arc::new(move |line| {
            if let Ok(mut l) = sink.lock() {
                l.push(format!("{} {}", line.code, line.cause.as_str()));
            }
        });
        let mut app = capped(
            router(state).layer(Extension(self.w.caller)),
            self.cap.clone(),
        );
        if let Some(token) = self.token {
            app = app.layer(Extension(token));
        }
        let uri = format!("/iceberg/v1/{}/namespaces/n/tables/t", self.w.prefix());
        let (status, answer) = call(&app, Method::POST, &uri, Some(body)).await?;
        let lines = logged.lock().map_err(|e| e.to_string())?.clone();
        Ok((status, answer, lines))
    }

    /// A commit with every verb that sets a property.
    async fn set(&self) -> Result<(StatusCode, Value, Vec<String>), Box<dyn Error>> {
        let gate = Fixed {
            verbs: all_verbs(),
            ..Fixed::default()
        };
        self.commit(gate, set_property()).await
    }

    /// The table's pointer, the reasons in `refused_commits`, and the number of `commit_log` rows.
    async fn rows(&self) -> Result<(String, Vec<String>, i64), Box<dyn Error>> {
        let mut tx = self.w.db.store.workspace(self.w.org, self.w.ws).await?;
        let pointer = sqlx::query_scalar("SELECT metadata_location FROM tables")
            .fetch_one(&mut *tx)
            .await?;
        let refused = sqlx::query_scalar("SELECT reason FROM refused_commits")
            .fetch_all(&mut *tx)
            .await?;
        let commits = sqlx::query_scalar("SELECT count(*) FROM commit_log")
            .fetch_one(&mut *tx)
            .await?;
        Ok((pointer, refused, commits))
    }

    /// Each `table_commit_stats` row, oldest first.
    async fn stats(&self) -> Result<Vec<StatsRow>, Box<dyn Error>> {
        let mut tx = self.w.db.store.workspace(self.w.org, self.w.ws).await?;
        Ok(sqlx::query_as(
            "SELECT seq, snapshot_id, moved, operation, total_records, total_data_files, total_delete_files \
             FROM table_commit_stats ORDER BY seq",
        )
        .fetch_all(&mut *tx)
        .await?)
    }

    /// Nothing of a refused commit is left, short of `refused` rows.
    async fn unchanged(&self, refused: &[&str]) -> TestResult {
        let (pointer, rows, commits) = self.rows().await?;
        assert_eq!(pointer, self.base);
        assert_eq!(rows, refused);
        assert_eq!(commits, 0);
        Ok(())
    }

    fn written(&self) -> Result<usize, Box<dyn Error>> {
        Ok(self.memory.files.lock().map_err(|e| e.to_string())?.len() - 1)
    }
}

impl Table {
    /// Loads `n.t` through the router (`query` after `?`, `If-None-Match` when given); answers the status, the
    /// `ETag` and the JSON body (`Null` when empty).
    async fn load(
        &self,
        gate: Fixed,
        query: &str,
        if_none_match: Option<&str>,
    ) -> Result<(StatusCode, Option<String>, Value), Box<dyn Error>> {
        let mut state = self.w.state(gate);
        state.commits = Arc::new(self.memory.clone());
        let app = capped(
            router(state).layer(Extension(self.w.caller)),
            self.cap.clone(),
        );
        let uri = format!(
            "/iceberg/v1/{}/namespaces/n/tables/t{query}",
            self.w.prefix()
        );
        let mut request = Request::builder().method(Method::GET).uri(uri);
        if let Some(tag) = if_none_match {
            request = request.header("if-none-match", tag);
        }
        let response = app.oneshot(request.body(Body::empty())?).await?;
        let status = response.status();
        let etag = response
            .headers()
            .get("etag")
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()?;
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, etag, body))
    }
}

fn readers(permission_version: i64) -> Fixed {
    Fixed {
        verbs: vec![Verb::Use, Verb::Read],
        permission_version,
        ..Fixed::default()
    }
}

/// A scan's report with values that no refusal may repeat.
fn scan_report(files: i64) -> Value {
    json!({
        "report-type": "scan-report", "table-name": "acme.n.t", "snapshot-id": 5, "schema-id": 0,
        "filter": {"type": "eq", "term": "a", "value": "secret77"},
        "projected-field-ids": [1], "projected-field-names": ["a"],
        "metadata": {"engine-name": "spark"},
        "metrics": {
            "total-planning-duration": {"count": 1, "time-unit": "nanoseconds", "total-duration": 1500},
            "result-data-files": {"unit": "count", "value": files},
            "result-delete-files": {"unit": "count", "value": 2},
            "total-file-size-in-bytes": {"unit": "bytes", "value": 4096},
            "skipped-data-files": {"unit": "count", "value": 7}
        }
    })
}

/// The one `table_scan_stats` row's numbers, or none.
async fn scan_stats(w: &Ws) -> Result<Option<(i64, i64, i64, i64, i64, i64)>, Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    Ok(sqlx::query_as(
        "SELECT scans, result_data_files, result_delete_files, total_file_bytes, skipped_data_files, planning_ns \
         FROM table_scan_stats",
    )
    .fetch_optional(&mut *tx)
    .await?)
}

#[tokio::test]
async fn scan_reports_add_up_for_the_day() -> TestResult {
    let t = Table::new().await?;
    let mut state = t.w.state(readers(0));
    // Noon, so the two reports are of one day.
    state.clock = Arc::new(ManualClock::at("2026-12-24T12:00:00Z".parse()?));
    let app = router(state).layer(Extension(t.w.caller));
    let uri = format!("/iceberg/v1/{}/namespaces/n/tables/t/metrics", t.w.prefix());
    for files in [3, 4] {
        let (status, body) = call(&app, Method::POST, &uri, Some(scan_report(files))).await?;
        assert_eq!((status, body), (StatusCode::NO_CONTENT, Value::Null));
    }
    assert_eq!(scan_stats(&t.w).await?, Some((2, 7, 4, 8192, 14, 3000)));

    // A sum stops at the largest number.
    let (status, body) = call(&app, Method::POST, &uri, Some(scan_report(i64::MAX))).await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(
        scan_stats(&t.w).await?,
        Some((3, i64::MAX, 6, 12288, 21, 4500))
    );

    // Neither is stored.
    for other in [
        json!({"report-type": "commit-report", "metrics": {"attempts": {"unit": "count", "value": 1}}}),
        json!({"report-type": "a-later-report"}),
    ] {
        let (status, body) = call(&app, Method::POST, &uri, Some(other)).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }
    assert_eq!(scan_stats(&t.w).await?.map(|row| row.0), Some(3));
    Ok(())
}

#[tokio::test]
async fn a_report_needs_what_a_load_needs_before_it_is_read() -> TestResult {
    let t = Table::new().await?;
    let uri = format!("/iceberg/v1/{}/namespaces/n/tables/t/metrics", t.w.prefix());
    let hidden = Fixed {
        hidden: BTreeSet::from(["t".to_owned()]),
        ..readers(0)
    };
    let seen_only = Fixed {
        verbs: vec![Verb::Use],
        ..Fixed::default()
    };
    // The body is refused in itself, so an answer about it would show that the right was not decided first.
    for (gate, expected) in [
        (hidden, StatusCode::NOT_FOUND),
        (seen_only, StatusCode::FORBIDDEN),
        (readers(0), StatusCode::BAD_REQUEST),
    ] {
        let mut bad = scan_report(1);
        bad["metrics"]["result-data-files"]["value"] = json!(-77);
        let (status, body) = call(&t.w.app(gate), Method::POST, &uri, Some(bad)).await?;
        assert_eq!(status, expected, "{body}");
        assert!(
            !body["error"]["message"].to_string().contains("77"),
            "{body}"
        );
    }
    let app = t.w.app(readers(0));
    let missing = uri.replace("/t/metrics", "/none/metrics");
    let (status, body) = call(&app, Method::POST, &missing, Some(scan_report(1))).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let mut long = scan_report(1);
    long["filter"] = json!("x".repeat(1024 * 1024));
    let (status, body) = call(&app, Method::POST, &uri, Some(long)).await?;
    assert!(status.is_client_error(), "{status} {body}");
    assert_eq!(scan_stats(&t.w).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_report_that_waits_on_another_is_dropped() -> TestResult {
    let t = Table::new().await?;
    let app = t.w.app(readers(0));
    let uri = format!("/iceberg/v1/{}/namespaces/n/tables/t/metrics", t.w.prefix());
    let (status, body) = call(&app, Method::POST, &uri, Some(scan_report(1))).await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let mut held = t.w.db.store.workspace(t.w.org, t.w.ws).await?;
    sqlx::query("LOCK TABLE table_scan_stats IN SHARE MODE")
        .execute(&mut *held)
        .await?;
    let (status, body) = call(&app, Method::POST, &uri, Some(scan_report(1))).await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    drop(held);
    assert_eq!(scan_stats(&t.w).await?.map(|row| row.0), Some(1));
    Ok(())
}

#[tokio::test]
async fn a_load_answers_the_stored_metadata_and_a_304_while_nothing_changed() -> TestResult {
    let t = Table::new().await?;
    let (status, etag, body) = t.load(readers(1), "", None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["metadata-location"], json!(t.base));
    assert_eq!(body["metadata"]["x-kept"], json!(true));
    assert_eq!(body["config"], json!({}));
    let etag = etag.ok_or("no ETag")?;

    let (status, again, body) = t.load(readers(1), "", Some(&etag)).await?;
    assert_eq!((status, body), (StatusCode::NOT_MODIFIED, Value::Null));
    assert_eq!(again.as_deref(), Some(etag.as_str()));
    let weak = format!("\"other\", W/{etag}");
    assert_eq!(
        t.load(readers(1), "", Some(&weak)).await?.0,
        StatusCode::NOT_MODIFIED
    );

    // A grant change ends the 304.
    let (status, other, _) = t.load(readers(2), "", Some(&etag)).await?;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(other.as_deref(), Some(etag.as_str()));

    // So does a commit.
    let (status, body, _) = t.set().await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, after, loaded) = t.load(readers(1), "", Some(&etag)).await?;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(after.as_deref(), Some(etag.as_str()));
    assert_eq!(loaded["metadata-location"], body["metadata-location"]);
    assert_eq!(loaded["metadata"], body["metadata"]);
    Ok(())
}

#[tokio::test]
async fn a_load_needs_read_and_a_known_snapshots_mode() -> TestResult {
    let t = Table::new().await?;
    let gate = Fixed {
        verbs: vec![Verb::Use, Verb::Write],
        ..Fixed::default()
    };
    let (status, _, body) = t.load(gate, "", None).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let hidden = Fixed {
        hidden: BTreeSet::from(["t".to_owned()]),
        ..readers(0)
    };
    let (status, _, body) = t.load(hidden, "", None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(kind(&body), "NoSuchTableException");
    let (status, _, body) = t.load(readers(0), "?snapshots=some", None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _, body) = t.load(readers(0), "?snapshots=refs", None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

/// A policy of a tag on the table or its columns needs an engine that applies it, so the metadata, which names the
/// files, is refused: to a load, also one that holds the current `ETag`, and to a commit, which answers it.
#[tokio::test]
async fn a_table_with_a_policy_gives_no_metadata_to_a_load_or_a_commit() -> TestResult {
    let t = Table::new().await?;
    let (status, etag, body) = t.load(readers(1), "", None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let etag = etag.ok_or("no ETag")?;
    let (before, _) = t.w.traces().await?;
    let policy = Uuid::new_v4();
    let policed = |gate: Fixed| Fixed {
        policed: vec![policy],
        ..gate
    };
    for held in [None, Some(etag.as_str())] {
        let (status, _, body) = t.load(policed(readers(1)), "", held).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{held:?}: {body}");
        assert_eq!(kind(&body), "ForbiddenException");
        assert!(body.get("metadata").is_none(), "{body}");
    }
    let writer = Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    };
    let (status, body, _) = t.commit(policed(writer), set_property()).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(kind(&body), "ForbiddenException");
    t.unchanged(&[]).await?;
    let (records, _) = t.w.traces().await?;
    let named = format!("{{\"policies\": \"{}\"}}", TagPolicyId::from_uuid(policy));
    for (action, verb) in [("table.read", "READ"), ("table.commit", "WRITE")] {
        let start = format!("{action} denied table ");
        let end = format!(" {verb} {named}");
        assert!(
            records
                .iter()
                .skip(before.len())
                .any(|r| r.starts_with(&start) && r.ends_with(&end)),
            "{action}: {records:?}"
        );
    }
    Ok(())
}

fn set_property() -> Value {
    json!({"requirements": [{"type": "assert-table-uuid", "uuid": "9c12d441-03fe-4693-9a96-a0705ddf69c1"}],
           "updates": [{"action": "set-properties", "updates": {"k": "v"}}]})
}

#[tokio::test]
async fn a_commit_writes_its_metadata_and_swaps_the_pointer() -> TestResult {
    let t = Table::new().await?;
    let (status, body, _) = t.set().await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let file = body["metadata-location"].as_str().ok_or("no location")?;
    let name = file
        .strip_prefix(&format!("{}/metadata/", t.location))
        .ok_or("not under metadata/")?;
    assert!(name.starts_with("00000000000000000001-"), "{name}");
    assert!(name.ends_with(".metadata.json"), "{name}");
    let bytes = t
        .memory
        .files
        .lock()
        .map_err(|e| e.to_string())?
        .get(file)
        .cloned();
    let bytes = bytes.ok_or("not written")?;
    assert_eq!(serde_json::from_slice::<Value>(&bytes)?, body["metadata"]);
    assert_eq!(body["metadata"]["properties"], json!({"k": "v"}));
    assert_eq!(body["metadata"]["x-kept"], json!(true));
    assert_eq!(
        body["metadata"]["metadata-log"],
        json!([{"metadata-file": t.base, "timestamp-ms": 1000}])
    );
    let (pointer, refused, commits) = t.rows().await?;
    assert_eq!((pointer.as_str(), commits), (file, 1));
    assert!(refused.is_empty());
    let mut tx = t.w.db.store.workspace(t.w.org, t.w.ws).await?;
    let added: i64 = sqlx::query_scalar("SELECT schema_bytes::bigint FROM schemas")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(added, i64::try_from(bytes.len())?);
    drop(tx);

    // The next commit builds on it.
    let (status, body, _) = t.set().await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let next = body["metadata-location"].as_str().ok_or("no location")?;
    assert!(next.contains("/00000000000000000002-"), "{next}");
    assert_eq!(
        body["metadata"]["metadata-log"].as_array().map(Vec::len),
        Some(2)
    );
    Ok(())
}

/// A row of statistics is written when the head of `main` moves, and for no other commit.
#[tokio::test]
async fn a_move_of_main_writes_the_numbers_of_the_new_head() -> TestResult {
    let t = Table::new().await?;
    let snapshot = |id: i64, parent: Option<i64>, total: &str| {
        json!({"snapshot-id": id, "parent-snapshot-id": parent, "sequence-number": id, "timestamp-ms": 1000,
               "manifest-list": format!("{}/metadata/snap-{id}.avro", t.location), "schema-id": 0,
               "summary": {"operation": "append", "added-records": "1", "total-records": total,
                           "total-data-files": format!("{total}0"), "total-delete-files": format!("{total}00")}})
    };
    {
        let mut files = t.memory.files.lock().map_err(|e| e.to_string())?;
        let stored = files.get_mut(&t.base).ok_or("no base")?;
        let mut metadata: Value = serde_json::from_slice(stored)?;
        metadata["last-sequence-number"] = json!(2);
        metadata["snapshots"] = json!([snapshot(1, None, "1"), snapshot(2, Some(1), "2")]);
        metadata["current-snapshot-id"] = json!(2);
        metadata["refs"] = json!({"main": {"snapshot-id": 2, "type": "branch"}});
        *stored = serde_json::to_vec(&metadata)?;
    }
    let point = |name: &str, id: i64| {
        json!({"requirements": [], "updates": [{"action": "set-snapshot-ref", "ref-name": name, "type": "branch",
                                                "snapshot-id": id}]})
    };
    for body in [
        set_property(),
        point("side", 1),
        point("main", 1),
        point("main", 2),
    ] {
        let gate = Fixed {
            verbs: all_verbs(),
            ..Fixed::default()
        };
        let (status, answer, _) = t.commit(gate, body).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let row = |seq, id, moved: &str, total| {
        (
            seq,
            id,
            Some(moved.to_owned()),
            Some("append".to_owned()),
            Some(total),
            Some(total * 10),
            Some(total * 100),
        )
    };
    assert_eq!(
        t.stats().await?,
        [row(3, 1, "rollback", 1), row(4, 2, "forward", 2)]
    );
    Ok(())
}

/// A `read` or `run` token's commit is refused with `403` before anything is read or written, though its holder
/// may write; it still loads the table. A `write` token commits.
#[tokio::test]
async fn a_read_token_is_refused_on_a_commit() -> TestResult {
    let mut t = Table::new().await?;
    let all = || Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    };
    for scope in [CapScope::Read, CapScope::Run] {
        t.cap = token(scope, &[t.w.ws]);
        let (status, body, _) = t.commit(all(), set_property()).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{scope:?} {body}");
        assert_eq!(t.written()?, 0);
        t.unchanged(&[]).await?;
        let (status, _, body) = t.load(all(), "", None).await?;
        assert_eq!(status, StatusCode::OK, "{scope:?} {body}");
    }
    t.cap = token(CapScope::Write, &[t.w.ws]);
    let (status, body, _) = t.commit(all(), set_property()).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

#[tokio::test]
async fn a_commit_without_updates_answers_the_table_as_it_is() -> TestResult {
    let t = Table::new().await?;
    let gate = Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    };
    let body =
        json!({"identifier": {"namespace": ["n"], "name": "t"}, "requirements": [], "updates": []});
    let (status, body, _) = t.commit(gate, body).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["metadata-location"], json!(t.base));
    assert_eq!(t.written()?, 0);
    t.unchanged(&[]).await
}

#[tokio::test]
async fn a_commit_is_refused_before_anything_is_written() -> TestResult {
    let mut t = Table::new().await?;
    let all = || Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    };
    // The caller's access.
    let reader = Fixed {
        verbs: vec![Verb::Use, Verb::Read],
        ..Fixed::default()
    };
    let (status, _, _) = t.commit(reader, set_property()).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let blind = Fixed {
        hidden: BTreeSet::from(["t".to_owned()]),
        ..all()
    };
    let (status, body, _) = t.commit(blind, set_property()).await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::NOT_FOUND, "NoSuchTableException")
    );
    // The body: another table, an unknown update, a path property outside the table.
    for (patch, want) in [
        (
            json!({"identifier": {"namespace": ["n"], "name": "u"}}),
            "BadRequestException",
        ),
        (
            json!({"updates": [{"action": "no-such-action"}]}),
            "BadRequestException",
        ),
        (
            json!({"updates": [{"action": "set-properties", "updates": {"write.data.path": "s3://b/x"}}]}),
            "BadRequestException",
        ),
    ] {
        let mut body = set_property();
        for (k, v) in patch.as_object().ok_or("an object")? {
            body[k] = v.clone();
        }
        let (status, answer, _) = t.commit(all(), body).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{patch}: {answer}");
        assert_eq!(kind(&answer), want, "{patch}: {answer}");
    }
    // Step 3.
    let stale = json!({"requirements": [{"type": "assert-current-schema-id", "current-schema-id": 9}],
                       "updates": [{"action": "set-properties", "updates": {"k": "v"}}]});
    let (status, body, _) = t.commit(all(), stale).await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::CONFLICT, "CommitFailedException")
    );
    // Step 2.
    t.memory.flags.caller_suspended = true;
    let (status, body, _) = t.set().await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body["error"]["krishiv_error_class"],
        json!("KRISHIV_PRINCIPAL_SUSPENDED")
    );
    t.memory.flags = AdmissionFlags::default();
    // Step 6: the metadata file's own bytes count against the quota.
    t.memory.facts.quotas = vec![QuotaRoom {
        scope: "schema",
        used: 0,
        limit: 1,
    }];
    let (status, _, _) = t.set().await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(t.written()?, 0);
    t.unchanged(&[]).await
}

#[tokio::test]
async fn a_reconciling_table_is_refused_at_step_2() -> TestResult {
    let t = Table::new().await?;
    let mut tx = t.w.db.store.workspace(t.w.org, t.w.ws).await?;
    sqlx::query("UPDATE tables SET reconciling = true")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, body, _) = t.set().await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body["error"]["krishiv_error_class"],
        json!("KRISHIV_TABLE_RECONCILING")
    );
    t.unchanged(&[]).await
}

#[tokio::test]
async fn the_systems_catalog_takes_no_commit() -> TestResult {
    let mut t = Table::new().await?;
    let mut tx = t.w.db.store.workspace(t.w.org, t.w.ws).await?;
    let system: Uuid = sqlx::query_scalar("SELECT id FROM catalogs WHERE kind = 'system'")
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("UPDATE schemas SET catalog_id = $1")
        .bind(system)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    t.w.catalog = system;
    let (status, body, _) = t.set().await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    t.unchanged(&[]).await
}

#[tokio::test]
async fn a_store_that_fails_is_a_conflict_and_its_cause_is_logged() -> TestResult {
    let mut t = Table::new().await?;
    t.memory.read_error = Some(ReadError::Store("read: no route".to_owned()));
    let (status, body, lines) = t.set().await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::CONFLICT, "CommitFailedException")
    );
    assert!(!body.to_string().contains("no route"), "{body}");
    // The object store's own text can name a key: the log keeps its length only.
    assert_eq!(
        lines,
        ["CommitFailedException CommitFailedException: object store: <text, 14 bytes>"],
    );
    t.unchanged(&[]).await?;
    // A message with an id's form (a key) is not written whole either.
    t.memory.read_error = Some(ReadError::Store("payroll.parquet".to_owned()));
    let (_, _, lines) = t.set().await?;
    assert_eq!(
        lines,
        ["CommitFailedException CommitFailedException: object store: <text, 15 bytes>"],
    );
    t.unchanged(&[]).await?;

    // A file that is not there is a defect of ours.
    t.memory.read_error = Some(ReadError::Missing);
    let (status, _, lines) = t.set().await?;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        lines,
        ["ServiceFailureException ServiceFailureException: database: a value did not decode"],
    );
    t.memory.read_error = None;

    // Nothing written: no record. Maybe written: a record.
    t.memory.write_error = Some(WriteError::NotWritten("put: refused".to_owned()));
    let (status, _, lines) = t.set().await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        lines
            .iter()
            .any(|l| l.ends_with("object store: <text, 12 bytes>")),
        "{lines:?}"
    );
    t.unchanged(&[]).await?;
    t.memory.write_error = Some(WriteError::MayExist("put: lost".to_owned()));
    let (status, _, _) = t.set().await?;
    assert_eq!(status, StatusCode::CONFLICT);
    t.unchanged(&["CommitFailedException"]).await
}

#[tokio::test]
async fn a_commit_that_loses_the_race_is_recorded() -> TestResult {
    let mut t = Table::new().await?;
    t.memory.race = Some((t.w.db.store.clone(), t.w.org, t.w.ws));
    let (status, body, _) = t.set().await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::CONFLICT, "CommitFailedException")
    );
    let (pointer, refused, commits) = t.rows().await?;
    assert_eq!(pointer, "s3://b/other.json");
    assert_eq!(refused, ["CommitFailedException"]);
    assert_eq!(commits, 0);
    assert_eq!(t.written()?, 1);
    // A commit that did not happen says nothing: its record went with its transaction.
    let (records, events) = t.w.traces().await?;
    assert!(
        records.iter().all(|r| r.starts_with("schema.create ")) && events.len() == 1,
        "{records:?} {events:?}"
    );
    Ok(())
}

/// The record of a compute's write names the compute, and the statement or the job's run that made it.
#[tokio::test]
async fn a_computes_commit_names_the_work_it_was_made_for() -> TestResult {
    let c = Creates::new().await?;
    let (status, body) = c.send(Method::POST, "", Some(new_table("t"))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = Uuid::from_u128;
    let (compute, statement) = (ComputeId::from_uuid(id(1)), StatementId::from_uuid(id(2)));
    let (job, run) = (JobId::from_uuid(id(3)), RunId::from_uuid(id(4)));
    let uri = format!("/iceberg/v1/{}/namespaces/n/tables/t", c.w.prefix());
    let set = json!({"requirements": [],
        "updates": [{"action": "set-properties", "updates": {"a": "b"}}]});
    for work in [
        Some(OpenWork::Statement(statement)),
        Some(OpenWork::Run { job, run }),
        None,
    ] {
        let gate = Fixed {
            verbs: all_verbs(),
            ..Fixed::default()
        };
        let app = c.app(gate, &c.memory).layer(Extension(CalledFor {
            compute: Some(compute),
            work,
        }));
        let (status, body) = call(&app, Method::POST, &uri, Some(set.clone())).await?;
        assert_eq!(status, StatusCode::OK, "{work:?}: {body}");
    }
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    let records: Vec<String> = sqlx::query_scalar(
        "SELECT concat_ws(' ', coalesce(compute_id, '-'), coalesce(query_id, '-'), \
                coalesce(details->>'job_id', '-'), coalesce(details->>'run_id', '-')) \
         FROM audit_records WHERE action = 'table.commit' ORDER BY at, id",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(
        records,
        [
            format!("{compute} {statement} - -"),
            format!("{compute} - {job} {run}"),
            format!("{compute} - - -"),
        ]
    );
    Ok(())
}

/// The table writes' records and events: one record a write, `object.create` for the commit that
/// makes a table live, and `object.created` beside `table.committed` there.
#[tokio::test]
async fn a_tables_create_and_commit_are_audited_and_evented() -> TestResult {
    let c = Creates::new().await?;
    let (status, body) = c.send(Method::POST, "", Some(new_table("T 1"))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let set = json!({"requirements": [],
        "updates": [{"action": "set-properties", "updates": {"secret-key": "secret-value"}}]});
    let (status, body) = c.send(Method::POST, "/T%201", Some(set.clone())).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    // No update is no write.
    let none = json!({"requirements": [], "updates": []});
    let (status, body) = c.send(Method::POST, "/T%201", Some(none)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (records, events) = c.w.traces().await?;
    assert_eq!(
        records,
        [
            "schema.create allowed schema Acme.n",
            r#"object.create allowed table Acme.n.`T 1` {"metadata_version": "1"}"#,
            r#"table.commit allowed table Acme.n.`T 1` {"metadata_version": "2"}"#,
        ]
    );
    let kinds: Vec<(&str, i64)> = events
        .iter()
        .map(|(k, seq, _)| (k.as_str(), *seq))
        .collect();
    assert_eq!(
        kinds,
        [
            ("schema.created", 1),
            ("table.committed", 1),
            ("object.created", 2),
            ("table.committed", 2)
        ]
    );
    let made = events.get(2).map(|(_, _, data)| data).ok_or("no event")?;
    assert_eq!(
        (&made["kind"], &made["full_name"], &made["metadata_version"]),
        (&json!("table"), &json!("Acme.n.`T 1`"), &json!(1))
    );
    assert!(!format!("{records:?}{events:?}").contains("secret"));

    // A stage is no table yet: it is recorded when its first commit makes it live, not before.
    let mut asked = new_table("s");
    asked["stage-create"] = json!(true);
    let (status, staged) = c.send(Method::POST, "", Some(asked)).await?;
    assert_eq!(status, StatusCode::OK, "{staged}");
    assert_eq!(c.w.traces().await?.0.len(), 3);
    let meta = &staged["metadata"];
    let first = json!({"requirements": [{"type": "assert-create"}], "updates": [
        {"action": "assign-uuid", "uuid": meta["table-uuid"]},
        {"action": "add-schema", "schema": meta["schemas"][0], "last-column-id": 2},
        {"action": "set-current-schema", "schema-id": -1},
        {"action": "add-spec", "spec": meta["partition-specs"][0]},
        {"action": "set-default-spec", "spec-id": -1},
        {"action": "add-sort-order", "sort-order": meta["sort-orders"][0]},
        {"action": "set-default-sort-order", "sort-order-id": -1},
        {"action": "set-location", "location": meta["location"]}]});
    let (status, body) = c.send(Method::POST, "/s", Some(first)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (records, events) = c.w.traces().await?;
    assert_eq!(
        records.last().map(String::as_str),
        Some(r#"object.create allowed table Acme.n.s {"metadata_version": "1"}"#)
    );
    assert_eq!(
        events.last().map(|(k, _, _)| k.as_str()),
        Some("object.created")
    );
    Ok(())
}

/// Each refusal of the access checker leaves a `denied` record of what was asked and the right it needs, and no event.
#[tokio::test]
async fn a_refused_create_register_commit_and_load_is_audited() -> TestResult {
    let c = Creates::new().await?;
    let (status, body) = c.send(Method::POST, "", Some(new_table("t"))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut asked = new_table("s");
    asked["stage-create"] = json!(true);
    let (status, body) = c.send(Method::POST, "", Some(asked)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (before, events) = c.w.traces().await?;

    let only_use = || Fixed {
        verbs: vec![Verb::Use],
        ..Fixed::default()
    };
    let base = format!("/iceberg/v1/{}/namespaces/n", c.w.prefix());
    let register =
        json!({"name": "r", "metadata-location": "s3://root/r/metadata/v1.metadata.json"});
    for (method, tail, body) in [
        (Method::POST, "/tables", Some(new_table("u"))),
        (Method::POST, "/register", Some(register)),
        (Method::POST, "/tables/t", Some(set_property())),
        (Method::POST, "/tables/s", Some(set_property())),
        (Method::GET, "/tables/t", None),
    ] {
        let app = c.app(only_use(), &c.memory);
        let (status, answer) = call(&app, method, &format!("{base}{tail}"), body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{tail}: {answer}");
    }
    let (records, after) = c.w.traces().await?;
    assert_eq!(
        records.get(before.len()..).unwrap_or_default(),
        [
            "object.create denied schema Acme.n CREATE TABLE",
            "object.register denied schema Acme.n CREATE TABLE",
            "table.commit denied table Acme.n.t WRITE",
            // The stage's first commit: the same refusal as the create's, counted within the minute and recorded again.
            "object.create denied schema Acme.n CREATE TABLE",
            "table.read denied table Acme.n.t READ",
        ]
    );
    assert_eq!(after.len(), events.len());
    Ok(())
}

#[tokio::test]
async fn a_client_that_hangs_up_does_not_stop_the_commit() -> TestResult {
    let mut t = Table::new().await?;
    let hold = Arc::new((AtomicBool::new(false), AtomicBool::new(false)));
    t.memory.hold = Some(hold.clone());
    let began = async {
        while !hold.0.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    // Dropping the call's future is what the server does when the connection closes.
    tokio::select! {
        answer = t.set() => return Err(format!("answered: {answer:?}").into()),
        () = began => {}
    }
    hold.1.store(true, Ordering::SeqCst);
    for _ in 0..500 {
        if t.rows().await?.2 == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (pointer, refused, commits) = t.rows().await?;
    assert_ne!(pointer, t.base);
    assert!(refused.is_empty());
    assert_eq!(commits, 1);
    Ok(())
}

/// A workspace with the namespace `n`, for creates; the files in memory.
struct Creates {
    w: Ws,
    memory: Memory,
}

impl Creates {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let w = Ws::new().await?;
        let app = w.app(Fixed {
            verbs: all_verbs(),
            ..Fixed::default()
        });
        let uri = format!("/iceberg/v1/{}/namespaces", w.prefix());
        call(&app, Method::POST, &uri, Some(json!({"namespace": ["n"]}))).await?;
        Ok(Self {
            w,
            memory: Memory::default(),
        })
    }

    fn app(&self, gate: Fixed, memory: &Memory) -> Router {
        let mut state = self.w.state(gate);
        state.commits = Arc::new(memory.clone());
        router(state).layer(Extension(self.w.caller))
    }

    /// Sends `method` to `tail` under the namespace `n` with every verb.
    async fn send(
        &self,
        method: Method,
        tail: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let gate = Fixed {
            verbs: all_verbs(),
            ..Fixed::default()
        };
        let uri = format!("/iceberg/v1/{}/namespaces/n/tables{tail}", self.w.prefix());
        call(&self.app(gate, &self.memory), method, &uri, body).await
    }

    /// The `objects` rows of the workspace's tables: name and state.
    async fn objects(&self) -> Result<Vec<(String, String)>, Box<dyn Error>> {
        let mut tx = self.w.db.store.workspace(self.w.org, self.w.ws).await?;
        let rows =
            sqlx::query_as("SELECT name, state FROM objects WHERE kind = 'table' ORDER BY name")
                .fetch_all(&mut *tx)
                .await?;
        Ok(rows)
    }

    /// The folder a table of the namespace `n` gets.
    fn folder(&self, id: &str) -> String {
        format!(
            "s3://root/o/{}/w/{}/c/{}/t/{id}",
            self.w.org, self.w.ws, self.w.catalog
        )
    }
}

fn new_table(name: &str) -> Value {
    json!({"name": name, "schema": {"type": "struct", "schema-id": 7, "fields": [
        {"id": 5, "name": "a", "required": false, "type": "long"},
        {"id": 9, "name": "b", "required": false, "type": "string"}]},
        "partition-spec": {"spec-id": 3, "fields": [{"source-id": 9, "field-id": 1500, "name": "b", "transform": "identity"}]},
        "properties": {"k": "v"}})
}

#[tokio::test]
async fn a_create_makes_the_table_with_fresh_ids_in_its_folder() -> TestResult {
    let c = Creates::new().await?;
    let (status, body) = c.send(Method::POST, "", Some(new_table("t"))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let meta = &body["metadata"];
    let location = meta["location"].as_str().ok_or("no location")?;
    let id = location.rsplit('/').next().ok_or("no id")?;
    assert_eq!(location, c.folder(id));
    let file = body["metadata-location"].as_str().ok_or("no file")?;
    assert!(
        file.starts_with(&format!("{location}/metadata/00000000000000000001-")),
        "{file}"
    );
    assert_eq!(meta["format-version"], json!(2));
    assert_eq!(meta["schemas"][0]["fields"][0]["id"], json!(1));
    assert_eq!(meta["schemas"][0]["fields"][1]["id"], json!(2));
    assert_eq!(
        meta["partition-specs"][0]["fields"][0]["source-id"],
        json!(2)
    );
    assert_eq!(
        meta["partition-specs"][0]["fields"][0]["field-id"],
        json!(1000)
    );
    assert_eq!(
        meta["properties"],
        json!({"k": "v", "write.parquet.compression-codec": "zstd"})
    );
    assert_eq!(meta["current-snapshot-id"], json!(-1));
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    let (pointer, uuid): (String, Uuid) =
        sqlx::query_as("SELECT metadata_location, table_uuid FROM tables")
            .fetch_one(&mut *tx)
            .await?;
    drop(tx);
    assert_eq!(pointer, file);
    assert_eq!(meta["table-uuid"], json!(uuid.to_string()));
    assert_eq!(c.objects().await?, [("t".to_owned(), "live".to_owned())]);

    // It loads, and its name is taken.
    let (status, loaded) = c.send(Method::GET, "/t", None).await?;
    assert_eq!(status, StatusCode::OK, "{loaded}");
    assert_eq!(&loaded["metadata"], meta);
    let (status, body) = c.send(Method::POST, "", Some(new_table("T"))).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(kind(&body), "AlreadyExistsException");
    Ok(())
}

#[tokio::test]
async fn a_staged_create_goes_live_with_its_first_commit() -> TestResult {
    let c = Creates::new().await?;
    let mut asked = new_table("s");
    asked["stage-create"] = json!(true);
    let (status, staged) = c.send(Method::POST, "", Some(asked)).await?;
    assert_eq!(status, StatusCode::OK, "{staged}");
    assert!(staged.get("metadata-location").is_none(), "{staged}");
    assert_eq!(c.objects().await?, [("s".to_owned(), "staged".to_owned())]);
    assert_eq!(c.memory.files.lock().map_err(|e| e.to_string())?.len(), 0);
    // A stage is no table yet: not loaded, not listed.
    assert_eq!(
        c.send(Method::GET, "/s", None).await?.0,
        StatusCode::NOT_FOUND
    );
    let (_, list) = c.send(Method::GET, "", None).await?;
    assert_eq!(list["identifiers"], json!([]));

    // The client's first commit, as Iceberg's `CreateTableTransaction` sends it.
    let meta = &staged["metadata"];
    let commit = json!({"requirements": [{"type": "assert-create"}], "updates": [
        {"action": "assign-uuid", "uuid": meta["table-uuid"]},
        {"action": "upgrade-format-version", "format-version": 2},
        {"action": "add-schema", "schema": meta["schemas"][0], "last-column-id": 2},
        {"action": "set-current-schema", "schema-id": -1},
        {"action": "add-spec", "spec": meta["partition-specs"][0]},
        {"action": "set-default-spec", "spec-id": -1},
        {"action": "add-sort-order", "sort-order": meta["sort-orders"][0]},
        {"action": "set-default-sort-order", "sort-order-id": -1},
        {"action": "set-location", "location": meta["location"]},
        {"action": "set-properties", "updates": {"k": "v"}}]});
    let (status, body) = c.send(Method::POST, "/s", Some(commit.clone())).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    // A first commit with no snapshot says nothing of data.
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM table_commit_stats")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(rows, 0);
    drop(tx);
    let file = body["metadata-location"].as_str().ok_or("no file")?;
    assert!(file.contains("/metadata/00000000000000000001-"), "{file}");
    assert_eq!(body["metadata"]["schemas"], meta["schemas"]);
    assert_eq!(body["metadata"]["table-uuid"], meta["table-uuid"]);
    assert_eq!(c.objects().await?, [("s".to_owned(), "live".to_owned())]);
    assert_eq!(c.send(Method::GET, "/s", None).await?.0, StatusCode::OK);

    // Committed once: `assert-create` now fails.
    let (status, body) = c.send(Method::POST, "/s", Some(commit)).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(kind(&body), "CommitFailedException");
    Ok(())
}

#[tokio::test]
async fn a_stage_create_in_a_frozen_schema_is_refused_at_step_2() -> TestResult {
    let mut c = Creates::new().await?;
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    let schema: Uuid = sqlx::query_scalar("SELECT id FROM schemas WHERE name_key = 'n'")
        .fetch_one(&mut *tx)
        .await?;
    drop(tx);
    c.memory.frozen.insert(schema);
    let mut asked = new_table("s");
    asked["stage-create"] = json!(true);
    let (status, body) = c.send(Method::POST, "", Some(asked)).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(
        body["error"]["krishiv_error_class"],
        json!("KRISHIV_SCHEMA_FROZEN")
    );
    assert!(c.objects().await?.is_empty(), "nothing staged");
    Ok(())
}

#[tokio::test]
async fn a_create_needs_its_verb_and_the_managed_folder() -> TestResult {
    let c = Creates::new().await?;
    let gate = Fixed {
        verbs: all_but(Verb::Create(Kind::Table)),
        ..Fixed::default()
    };
    let uri = format!("/iceberg/v1/{}/namespaces/n/tables", c.w.prefix());
    let (status, body) = call(
        &c.app(gate, &c.memory),
        Method::POST,
        &uri,
        Some(new_table("t")),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let mut elsewhere = new_table("t");
    elsewhere["location"] = json!("s3://root/elsewhere");
    let (status, body) = c.send(Method::POST, "", Some(elsewhere)).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["krishiv_error_class"],
        json!("KRISHIV_MANAGED_LOCATION_NOT_ALLOWED")
    );
    let mut bad = new_table("t");
    bad["partition-spec"]["fields"][0]["source-id"] = json!(77);
    let (status, body) = c.send(Method::POST, "", Some(bad)).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(c.objects().await?.is_empty());
    Ok(())
}

/// Moves `c.w.catalog`'s schemas into the `system` catalog, which then is `c.w.catalog`.
async fn into_system(c: &mut Creates) -> TestResult {
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    let system: Uuid = sqlx::query_scalar("SELECT id FROM catalogs WHERE kind = 'system'")
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("UPDATE schemas SET catalog_id = $1 WHERE catalog_id = $2")
        .bind(system)
        .bind(c.w.catalog)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    c.w.catalog = system;
    Ok(())
}

#[tokio::test]
async fn a_create_in_the_system_catalog_is_forbidden() -> TestResult {
    let mut c = Creates::new().await?;
    into_system(&mut c).await?;
    let (status, body) = c.send(Method::POST, "", Some(new_table("t"))).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(kind(&body), "ForbiddenException");
    let mut asked = new_table("s");
    asked["stage-create"] = json!(true);
    let (status, body) = c.send(Method::POST, "", Some(asked)).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(c.objects().await?.is_empty());
    Ok(())
}

/// A foreign catalog's schemas and tables are its database's: a write through Iceberg makes none, with every verb.
#[tokio::test]
async fn a_create_in_a_foreign_catalog_is_forbidden() -> TestResult {
    let mut c = Creates::new().await?;
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    let foreign: Uuid = sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, connection_id, owner_id, created_by, \
         options) SELECT org_id, workspace_id, gen_random_uuid(), 'crm', 'crm', 'foreign', gen_random_uuid(), \
         owner_id, owner_id, '{\"database\": \"db\"}' FROM catalogs WHERE id = $1 RETURNING id",
    )
    .bind(c.w.catalog)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    c.w.catalog = foreign;
    let app = c.w.app(Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    });
    let base = format!("/iceberg/v1/{}/namespaces", c.w.prefix());
    let asked = Some(json!({"namespace": ["x"]}));
    let (status, body) = call(&app, Method::POST, &base, asked).await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::FORBIDDEN, "ForbiddenException"),
        "{body}"
    );
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    let made: i64 = sqlx::query_scalar("SELECT count(*) FROM schemas WHERE catalog_id = $1")
        .bind(foreign)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(made, 0);
    Ok(())
}

/// Moves `c.w.catalog`'s schemas into a new external catalog, which then is `c.w.catalog`.
async fn into_external(c: &mut Creates) -> TestResult {
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    let external: Uuid = sqlx::query_scalar(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, location_id, owner_id, created_by) \
         SELECT org_id, workspace_id, gen_random_uuid(), 'ext', 'ext', 'external', gen_random_uuid(), owner_id, \
         owner_id FROM catalogs WHERE id = $1 RETURNING id",
    )
    .bind(c.w.catalog)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("UPDATE schemas SET catalog_id = $1 WHERE catalog_id = $2")
        .bind(external)
        .bind(c.w.catalog)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    c.w.catalog = external;
    Ok(())
}

#[tokio::test]
async fn a_create_in_an_external_catalog_is_not_offered_yet() -> TestResult {
    let mut c = Creates::new().await?;
    into_external(&mut c).await?;
    let (status, body) = c.send(Method::POST, "", Some(new_table("t"))).await?;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
    assert_eq!(
        body["error"]["type"],
        json!("UnsupportedOperationException")
    );
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    let staged: i64 = sqlx::query_scalar("SELECT count(*) FROM tables")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(staged, 0, "nothing staged");
    assert!(c.objects().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_register_is_refused_in_a_managed_catalog_and_not_offered_elsewhere() -> TestResult {
    let mut c = Creates::new().await?;
    let register =
        json!({"name": "t", "metadata-location": "s3://root/t/metadata/v1.metadata.json"});
    let post = |c: &Creates, gate: Fixed| {
        let uri = format!("/iceberg/v1/{}/namespaces/n/register", c.w.prefix());
        let app = c.app(gate, &c.memory);
        let body = register.clone();
        async move { call(&app, Method::POST, &uri, Some(body)).await }
    };
    let every = || Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    };
    let without = Fixed {
        verbs: all_but(Verb::Create(Kind::Table)),
        ..Fixed::default()
    };
    let (status, body) = post(&c, without).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // A missing namespace is 404 before any verb, name or kind check (hidden means absent).
    let (status, body) = call(
        &c.app(every(), &c.memory),
        Method::POST,
        &format!("/iceberg/v1/{}/namespaces/missing/register", c.w.prefix()),
        Some(register.clone()),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(kind(&body), "NoSuchNamespaceException");
    // A reserved name is refused by the one create check, before the catalog's kind.
    let (status, body) = call(
        &c.app(every(), &c.memory),
        Method::POST,
        &format!("/iceberg/v1/{}/namespaces/n/register", c.w.prefix()),
        Some(json!({"name": "__t", "metadata-location": "s3://root/t/metadata/v1.metadata.json"})),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["krishiv_error_class"],
        json!("KRISHIV_NAME_RESERVED")
    );
    let (status, body) = post(&c, every()).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["krishiv_error_class"],
        json!("KRISHIV_REGISTER_NOT_ALLOWED")
    );
    let (status, body) = call(
        &c.app(every(), &c.memory),
        Method::POST,
        &format!("/iceberg/v1/{}/namespaces/n/register", c.w.prefix()),
        Some(json!({"name": "t"})),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // An external catalog: the checked register is not here yet.
    into_external(&mut c).await?;
    let (status, body) = post(&c, every()).await?;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
    assert_eq!(
        body["error"]["type"],
        json!("UnsupportedOperationException")
    );

    // The system catalog takes no write.
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    let system: Uuid = sqlx::query_scalar("SELECT id FROM catalogs WHERE kind = 'system'")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    c.w.catalog = system;
    let (status, body) = post(&c, every()).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(c.objects().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_create_whose_first_commit_fails_frees_its_name() -> TestResult {
    let c = Creates::new().await?;
    let failing = Memory {
        write_error: Some(WriteError::NotWritten("refused".to_owned())),
        ..c.memory.clone()
    };
    let gate = Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    };
    let uri = format!("/iceberg/v1/{}/namespaces/n/tables", c.w.prefix());
    let (status, body) = call(
        &c.app(gate, &failing),
        Method::POST,
        &uri,
        Some(new_table("t")),
    )
    .await?;
    assert!(
        status.is_server_error() || status == StatusCode::CONFLICT,
        "{status} {body}"
    );
    assert!(c.objects().await?.is_empty());
    let (status, body) = c.send(Method::POST, "", Some(new_table("t"))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

/// Fable review 899c230dc, finding 1: a client that goes away while the first commit's write is pending does not
/// stop the create, so the write's `NotWritten` still removes the stage and the name is free again.
#[tokio::test]
async fn a_create_whose_request_is_dropped_before_its_write_fails_frees_its_name() -> TestResult {
    let c = Creates::new().await?;
    let hold = Arc::new((AtomicBool::new(false), AtomicBool::new(false)));
    let failing = Memory {
        write_error: Some(WriteError::NotWritten("refused".to_owned())),
        hold: Some(hold.clone()),
        ..c.memory.clone()
    };
    let gate = Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    };
    let app = c.app(gate, &failing);
    let uri = format!("/iceberg/v1/{}/namespaces/n/tables", c.w.prefix());
    let request = tokio::spawn(async move {
        call(&app, Method::POST, &uri, Some(new_table("t")))
            .await
            .map_err(|e| e.to_string())
    });
    while !hold.0.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The client goes away with the write pending, then the write fails.
    request.abort();
    assert!(request.await.is_err_and(|e| e.is_cancelled()));
    hold.1.store(true, Ordering::SeqCst);
    // The create's own task removes the stage; no wall-clock bound, the test harness's timeout is the guard.
    while !c.objects().await?.is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (status, body) = c.send(Method::POST, "", Some(new_table("t"))).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    Ok(())
}

#[tokio::test]
async fn a_create_whose_swap_fails_after_the_write_keeps_its_stage() -> TestResult {
    let c = Creates::new().await?;
    let failing = Memory {
        swap_fails: true,
        ..c.memory.clone()
    };
    let gate = Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    };
    let uri = format!("/iceberg/v1/{}/namespaces/n/tables", c.w.prefix());
    let (status, body) = call(
        &c.app(gate, &failing),
        Method::POST,
        &uri,
        Some(new_table("t")),
    )
    .await?;
    assert!(status.is_server_error(), "{status} {body}");
    // The file is there and no `refused_commits` row names it: the stage stays for housekeeping to find.
    assert_eq!(failing.files.lock().map_err(|e| e.to_string())?.len(), 1);
    assert_eq!(
        c.objects().await?,
        vec![("t".to_owned(), "staged".to_owned())]
    );
    let mut tx = c.w.db.store.workspace(c.w.org, c.w.ws).await?;
    let refused: i64 = sqlx::query_scalar("SELECT count(*) FROM refused_commits")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(refused, 0);
    Ok(())
}

#[tokio::test]
async fn a_frozen_schema_of_the_table_is_refused_at_step_2() -> TestResult {
    let mut t = Table::new().await?;
    t.memory.frozen.insert(Uuid::new_v4());
    let (status, body, _) = t.set().await?;
    assert_eq!(status, StatusCode::OK, "another schema is frozen: {body}");
    let mut tx = t.w.db.store.workspace(t.w.org, t.w.ws).await?;
    let schema: Uuid = sqlx::query_scalar("SELECT id FROM schemas WHERE name_key = 'n'")
        .fetch_one(&mut *tx)
        .await?;
    let pointer: String = sqlx::query_scalar("SELECT metadata_location FROM tables")
        .fetch_one(&mut *tx)
        .await?;
    drop(tx);
    t.memory.frozen.insert(schema);
    let (status, body, _) = t.set().await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(
        body["error"]["krishiv_error_class"],
        json!("KRISHIV_SCHEMA_FROZEN")
    );
    assert_eq!(t.rows().await?.0, pointer);
    Ok(())
}

#[tokio::test]
async fn a_commit_sent_with_a_revoked_token_is_refused() -> TestResult {
    let mut t = Table::new().await?;
    let token = CallerToken(TokenId::from_uuid(Uuid::new_v4()));
    t.memory.revoked = Some(token);
    let (status, body, _) = t.set().await?;
    assert_eq!(status, StatusCode::OK, "a session has no token: {body}");
    let pointer = t.rows().await?.0;
    let live = CallerToken(TokenId::from_uuid(Uuid::new_v4()));
    t.token = Some(live);
    let (status, body, _) = t.set().await?;
    assert_eq!(status, StatusCode::OK, "another, live token: {body}");
    assert_ne!(t.rows().await?.0, pointer);
    let pointer = t.rows().await?.0;
    t.token = Some(token);
    let (status, body, _) = t.set().await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(
        body["error"]["krishiv_error_class"],
        json!("KRISHIV_TOKEN_REVOKED")
    );
    assert_eq!(t.rows().await?.0, pointer);
    let mut tx = t.w.db.store.workspace(t.w.org, t.w.ws).await?;
    let named: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT token_id FROM audit_records WHERE action = 'table.commit' ORDER BY at, id",
    )
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(named, [None, Some(live.0.to_string())]);
    Ok(())
}

#[tokio::test]
async fn a_commit_whose_manifests_are_above_the_read_bound_is_refused() -> TestResult {
    let mut t = Table::new().await?;
    let list = format!("{}/metadata/snap-1.avro", t.location);
    t.memory
        .files
        .lock()
        .map_err(|e| e.to_string())?
        .insert(list.clone(), b"list".to_vec());
    let now = i64::try_from(std::time::UNIX_EPOCH.elapsed()?.as_millis())?;
    let body = json!({"requirements": [], "updates": [{"action": "add-snapshot", "snapshot": {
        "snapshot-id": 1, "sequence-number": 1, "timestamp-ms": now, "manifest-list": list,
        "schema-id": 0, "summary": {"operation": "append"}}}]});
    let message = async |t: &Table| -> Result<String, Box<dyn Error>> {
        let gate = Fixed {
            verbs: all_verbs(),
            ..Fixed::default()
        };
        let (status, body, _) = t.commit(gate, body.clone()).await?;
        assert_eq!(
            (status, kind(&body)),
            (StatusCode::BAD_REQUEST, "BadRequestException"),
            "{body}"
        );
        Ok(body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned())
    };
    // The four bytes fit: the list is read, and is no Avro file.
    t.limits.max_read = 4;
    let read = message(&t).await?;
    assert!(!read.contains("in total"), "{read}");
    t.limits.max_read = 3;
    let refused = message(&t).await?;
    assert!(refused.contains("over 3 bytes in total"), "{refused}");
    t.unchanged(&[]).await
}

#[tokio::test]
async fn a_metadata_file_above_the_bound_is_refused_before_it_is_written() -> TestResult {
    let mut t = Table::new().await?;
    t.limits.max_metadata = 64;
    let (status, body, _) = t.set().await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::BAD_REQUEST, "BadRequestException"),
        "{body}"
    );
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("expire snapshots"), "{message}");
    assert_eq!(t.written()?, 0);
    t.unchanged(&[]).await
}

#[tokio::test]
async fn a_write_that_outlasts_its_bound_is_recorded() -> TestResult {
    let mut t = Table::new().await?;
    t.limits.write_within = Duration::from_millis(50);
    // Never let go: the write runs past its bound.
    t.memory.hold = Some(Arc::new((AtomicBool::new(false), AtomicBool::new(false))));
    let (status, body, _) = t.set().await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["error"]["krishiv_error_class"],
        json!("KRISHIV_COMMIT_DEADLINE")
    );
    t.unchanged(&["KRISHIV_COMMIT_DEADLINE"]).await
}

#[tokio::test]
async fn reads_that_outlast_their_bound_leave_nothing() -> TestResult {
    let mut t = Table::new().await?;
    t.limits.check_within = Duration::from_millis(50);
    t.memory.stall_reads = true;
    let (status, body, _) = t.set().await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::CONFLICT, "CommitFailedException"),
        "{body}"
    );
    assert_eq!(t.written()?, 0);
    t.unchanged(&[]).await?;

    // A commit waiting for a turn counts the wait against the same bound.
    t.memory.stall_reads = false;
    t.limits.checks = Arc::new(tokio::sync::Semaphore::new(0));
    let (status, _, _) = t.set().await?;
    assert_eq!(status, StatusCode::CONFLICT);
    t.unchanged(&[]).await
}

impl Table {
    /// Gives the stored metadata snapshot 1, the head of `branch`'s ref, and snapshot 2, `main`'s.
    fn written_branch(&self, branch: Uuid) -> TestResult {
        let mut files = self.memory.files.lock().map_err(|e| e.to_string())?;
        let file = files.get_mut(&self.base).ok_or("no base")?;
        let mut metadata: Value = serde_json::from_slice(file)?;
        let snapshot = |id: i64| {
            json!({"snapshot-id": id, "sequence-number": id, "timestamp-ms": 1000 + id, "schema-id": 0,
                   "manifest-list": format!("{}/metadata/l{id}.avro", self.location),
                   "summary": {"operation": "append"}})
        };
        metadata["snapshots"] = json!([snapshot(1), snapshot(2)]);
        metadata["last-sequence-number"] = json!(2);
        metadata["current-snapshot-id"] = json!(2);
        metadata["refs"] = json!({
            "main": {"snapshot-id": 2, "type": "branch"},
            branch_ref(branch): {"snapshot-id": 1, "type": "branch"},
        });
        *file = serde_json::to_vec(&metadata)?;
        Ok(())
    }

    /// A `discarding` (or live) workspace branch that holds every table, with an open operation of its discard.
    async fn branch(&self, name: &str, live: bool) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.w.db.store.workspace(self.w.org, self.w.ws).await?;
        sqlx::query(
            "INSERT INTO branches (org_id, workspace_id, id, name, name_key, scope, created_by, expires_at, state, \
             discarded_at) VALUES ($1, $2, $3, $4, $4, 'workspace', $5, now() + interval '1 day', \
             CASE WHEN $6 THEN 'live' ELSE 'discarding' END, CASE WHEN NOT $6 THEN now() END)",
        )
        .bind(self.w.org)
        .bind(self.w.ws)
        .bind(id)
        .bind(name)
        .bind(self.w.caller.principal_id)
        .bind(live)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO branch_tables (org_id, workspace_id, branch_id, table_id, base_metadata_location) \
             SELECT org_id, workspace_id, $1, object_id, metadata_location FROM tables",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if !live {
            sqlx::query(
                "INSERT INTO operations (org_id, workspace_id, id, kind, target_type, target_id, created_by) \
                 VALUES ($1, $2, gen_random_uuid(), 'branch.discard', 'branch', $3, $4)",
            )
            .bind(self.w.org)
            .bind(self.w.ws)
            .bind(id)
            .bind(self.w.caller.principal_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(id)
    }

    /// The state of the platform's work, on this table's files.
    fn work_state(&self) -> IcebergState {
        let mut state = self.w.state(Fixed::default());
        state.commits = Arc::new(self.memory.clone());
        state
    }

    fn cleanup(&self) -> BranchCleanup {
        BranchCleanup::new(self.work_state())
    }

    /// Runs the housekeeping until it is done; how many steps it took.
    async fn clean(&self, cleanup: &dyn Work) -> Result<usize, Box<dyn Error>> {
        for steps in 1..=10 {
            let mut tx = self.w.db.store.cross_organization().await?;
            let step = cleanup.run(&mut tx, Timestamp::now()).await?;
            tx.commit().await?;
            if step == Step::Done {
                return Ok(steps);
            }
        }
        Err("the housekeeping does not end".into())
    }

    /// `(branches, branch_tables)` rows, and each discard's operation as `state progress`.
    async fn branches(&self) -> Result<(i64, i64, Vec<String>), Box<dyn Error>> {
        let mut tx = self.w.db.store.workspace(self.w.org, self.w.ws).await?;
        let (branches, tables) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM branches), (SELECT count(*) FROM branch_tables)",
        )
        .fetch_one(&mut *tx)
        .await?;
        let operations = sqlx::query_scalar(
            "SELECT state || coalesce(' ' || (progress->>'tables_in_trash'), '') FROM operations ORDER BY id",
        )
        .fetch_all(&mut *tx)
        .await?;
        Ok((branches, tables, operations))
    }

    async fn exec(&self, sql: &'static str) -> TestResult {
        let mut tx = self.w.db.store.workspace(self.w.org, self.w.ws).await?;
        sqlx::query(sql).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The metadata the table points at.
    async fn stored(&self) -> Result<Value, Box<dyn Error>> {
        let (pointer, ..) = self.rows().await?;
        let files = self.memory.files.lock().map_err(|e| e.to_string())?;
        Ok(serde_json::from_slice(
            files.get(&pointer).ok_or("no file")?,
        )?)
    }

    /// A caller's commit that removes snapshot 1, the discarded branch's head.
    async fn expire_head(&self) -> Result<(StatusCode, Value, Vec<String>), Box<dyn Error>> {
        let gate = Fixed {
            verbs: all_verbs(),
            ..Fixed::default()
        };
        let body = json!({"requirements": [],
                          "updates": [{"action": "remove-snapshots", "snapshot-ids": [1]}]});
        self.commit(gate, body).await
    }
}

const DONE: &str = "succeeded";

#[tokio::test]
async fn the_housekeeping_removes_the_ref_of_a_branch_and_then_its_rows() -> TestResult {
    let mut t = Table::new().await?;
    t.memory.facts.quotas = vec![QuotaRoom {
        scope: "schema",
        used: 100,
        limit: 100,
    }];
    let branch = t.branch("dev", false).await?;
    t.written_branch(branch)?;
    let cleanup = t.cleanup();
    assert_eq!(cleanup.name(), "catalog.branch_cleanup");
    assert_eq!(cleanup.period(), SignedDuration::from_mins(1));
    assert_eq!(t.clean(&cleanup).await?, 1);

    let stored = t.stored().await?;
    assert_eq!(
        stored["refs"],
        json!({"main": {"snapshot-id": 2, "type": "branch"}})
    );
    assert_eq!(stored["current-snapshot-id"], json!(2));
    assert_eq!(stored["snapshots"].as_array().map(Vec::len), Some(2));
    assert_eq!(t.branches().await?, (0, 0, vec![DONE.to_owned()]));

    // Who committed: the work, never a principal; the branch in the log row, the record and the event; no byte counted.
    let id = BranchId::from_uuid(branch).to_string();
    let mut tx = t.w.db.store.workspace(t.w.org, t.w.ws).await?;
    let log: (Option<Uuid>, Option<String>, Option<Uuid>) =
        sqlx::query_as("SELECT committed_by, committed_by_work, branch_id FROM commit_log")
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(
        log,
        (
            None,
            Some("catalog.branch_cleanup".to_owned()),
            Some(branch)
        )
    );
    let (actor, data): (String, String) =
        sqlx::query_as("SELECT actor::text, data::text FROM outbox WHERE type = 'table.committed'")
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(
        serde_json::from_str::<Value>(&actor)?,
        json!({"system": "catalog.branch_cleanup"})
    );
    assert_eq!(
        serde_json::from_str::<Value>(&data)?["branch_id"],
        json!(id)
    );
    let record: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT principal_id, details->>'actor', details->>'branch_id' FROM audit_records \
         WHERE action = 'table.commit'",
    )
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(
        record,
        (None, Some("catalog.branch_cleanup".to_owned()), Some(id))
    );
    // Its file counts in the schema's total, with one delta row, though no quota had room for it.
    let (added, deltas): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT schema_bytes::bigint FROM schemas), \
                (SELECT count(*) FROM schema_byte_deltas WHERE source = 'commit')",
    )
    .fetch_one(&mut *tx)
    .await?;
    drop(tx);
    let (pointer, ..) = t.rows().await?;
    let size = t
        .memory
        .files
        .lock()
        .map_err(|e| e.to_string())?
        .get(&pointer)
        .map(Vec::len)
        .ok_or("no file")?;
    assert_eq!((added, deltas), (i64::try_from(size)?, 1));

    // Nothing is left to do, and the snapshot is free (for a caller, whom the quota holds again).
    t.memory.facts.quotas.clear();
    assert_eq!(t.clean(&cleanup).await?, 1);
    assert_eq!(t.rows().await?.2, 1);
    assert_eq!(t.expire_head().await?.0, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn a_branch_that_wrote_nothing_ends_without_a_commit_and_a_live_one_stays() -> TestResult {
    let t = Table::new().await?;
    t.branch("dev", false).await?;
    let live = t.branch("later", true).await?;
    t.written_branch(live)?;
    assert_eq!(t.clean(&t.cleanup()).await?, 1);
    assert_eq!(t.branches().await?, (1, 1, vec![DONE.to_owned()]));
    t.unchanged(&[]).await
}

#[tokio::test]
async fn a_table_in_the_trash_keeps_its_branch_until_it_is_back() -> TestResult {
    for (drop, undrop) in [
        (
            "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '1 day'",
            "UPDATE objects SET deleted_at = NULL, purge_after = NULL",
        ),
        (
            "UPDATE schemas SET deleted_at = now(), purge_after = now() + interval '1 day'",
            "UPDATE schemas SET deleted_at = NULL, purge_after = NULL",
        ),
    ] {
        let t = Table::new().await?;
        let branch = t.branch("dev", false).await?;
        t.written_branch(branch)?;
        t.exec(drop).await?;
        let cleanup = t.cleanup();
        assert_eq!(t.clean(&cleanup).await?, 1, "{drop}");
        // The operation does not wait for the trash; the rows do.
        assert_eq!(
            t.branches().await?,
            (1, 1, vec![format!("{DONE} 1")]),
            "{drop}"
        );
        assert_eq!(t.clean(&cleanup).await?, 1);
        t.unchanged(&[]).await?;

        // Back with its ref: until the housekeeping came, the ref still holds its snapshot.
        t.exec(undrop).await?;
        let (status, body, _) = t.expire_head().await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            body["error"]["krishiv_error_class"],
            json!("KRISHIV_SNAPSHOT_PINNED_BY_BRANCH"),
            "{body}"
        );
        assert_eq!(t.clean(&cleanup).await?, 1);
        assert_eq!(t.branches().await?, (0, 0, vec![format!("{DONE} 1")]));
        assert_eq!(t.expire_head().await?.0, StatusCode::OK);
    }
    Ok(())
}

#[tokio::test]
async fn a_frozen_workspace_holds_the_housekeeping_as_it_holds_a_caller() -> TestResult {
    let mut t = Table::new().await?;
    let branch = t.branch("dev", false).await?;
    t.written_branch(branch)?;
    t.memory.flags.workspace_frozen = Some(FreezeReason::Offboarding);
    assert_eq!(t.clean(&t.cleanup()).await?, 1);
    assert_eq!(t.branches().await?, (1, 1, vec!["pending".to_owned()]));
    t.unchanged(&[]).await?;
    assert_eq!(t.written()?, 0);

    t.memory.flags.workspace_frozen = None;
    assert_eq!(t.clean(&t.cleanup()).await?, 1);
    assert_eq!(t.branches().await?, (0, 0, vec![DONE.to_owned()]));
    Ok(())
}

#[tokio::test]
async fn a_table_that_fails_keeps_none_of_the_others_and_a_short_step_goes_on_after_the_last()
-> TestResult {
    let t = Table::new().await?;
    // Two tables with no metadata file: their reads fail.
    t.w.table("n", "gone").await?;
    t.w.table("n", "lost").await?;
    t.branch("dev", false).await?;
    let cleanup = t.cleanup().with_bounds(Duration::ZERO, 1);
    let mut failures = 0;
    for _ in 0..4 {
        let mut tx = t.w.db.store.cross_organization().await?;
        failures += usize::from(cleanup.run(&mut tx, Timestamp::now()).await.is_err());
    }
    // One table a step: three steps reach all three tables, whatever their order; the fourth finds the end.
    assert_eq!(failures, 2);
    assert_eq!(t.branches().await?, (1, 2, vec!["pending".to_owned()]));

    // With the default bounds one run takes them all and tells the first failure.
    let mut tx = t.w.db.store.cross_organization().await?;
    let told = t.cleanup().run(&mut tx, Timestamp::now()).await;
    assert!(told.is_err(), "{told:?}");
    Ok(())
}

#[tokio::test]
async fn the_operation_of_a_branch_that_a_purge_took_ends() -> TestResult {
    let t = Table::new().await?;
    t.branch("dev", false).await?;
    t.exec("DELETE FROM branches").await?;
    assert_eq!(t.branches().await?, (0, 0, vec!["pending".to_owned()]));
    assert_eq!(t.clean(&t.cleanup()).await?, 1);
    assert_eq!(t.branches().await?, (0, 0, vec![DONE.to_owned()]));
    Ok(())
}

/// Each base as `branch name, resolved, snapshot`, by name.
async fn bases(t: &Table) -> Result<Vec<(String, bool, Option<i64>)>, Box<dyn Error>> {
    let mut tx = t.w.db.store.workspace(t.w.org, t.w.ws).await?;
    Ok(sqlx::query_as(
        "SELECT b.name, t.base_resolved, t.base_snapshot_id FROM branch_tables t \
         JOIN branches b ON b.id = t.branch_id ORDER BY b.name, t.base_resolved",
    )
    .fetch_all(&mut *tx)
    .await?)
}

#[tokio::test]
async fn the_housekeeping_reads_a_base_that_nobody_loads() -> TestResult {
    let t = Table::new().await?;
    let branch = t.branch("dev", true).await?;
    t.written_branch(branch)?;
    t.branch("gone", false).await?;
    let work = BranchBases::new(t.work_state());
    assert_eq!(work.name(), "catalog.branch_bases");
    assert_eq!(work.period(), SignedDuration::from_mins(1));

    // A table in the trash is left until it is back.
    t.exec("UPDATE objects SET deleted_at = now(), purge_after = now() + interval '1 day'")
        .await?;
    assert_eq!(t.clean(&work).await?, 1);
    let unread = |name: &str| (name.to_owned(), false, None);
    assert_eq!(bases(&t).await?, [unread("dev"), unread("gone")]);
    t.exec("UPDATE objects SET deleted_at = NULL, purge_after = NULL")
        .await?;

    // `main`'s snapshot in the base file; a discarded branch pins nothing, so its base is not read.
    assert_eq!(t.clean(&work).await?, 1);
    let read = [("dev".to_owned(), true, Some(2)), unread("gone")];
    assert_eq!(bases(&t).await?, read);
    t.unchanged(&[]).await?;

    // The first answer stays.
    t.memory.files.lock().map_err(|e| e.to_string())?.clear();
    assert_eq!(t.clean(&work).await?, 1);
    assert_eq!(bases(&t).await?, read);
    Ok(())
}

#[tokio::test]
async fn a_base_is_read_from_its_own_file_not_the_tables_current_one() -> TestResult {
    let t = Table::new().await?;
    let branch = t.branch("dev", true).await?;
    t.written_branch(branch)?;
    {
        let mut files = t.memory.files.lock().map_err(|e| e.to_string())?;
        let file = files.get(&t.base).ok_or("no base")?.clone();
        let mut now: Value = serde_json::from_slice(&file)?;
        now["current-snapshot-id"] = json!(1);
        files.insert(format!("{}.later", t.base), serde_json::to_vec(&now)?);
    }
    t.exec("UPDATE tables SET metadata_location = metadata_location || '.later'")
        .await?;
    assert_eq!(t.clean(&BranchBases::new(t.work_state())).await?, 1);
    assert_eq!(bases(&t).await?, [("dev".to_owned(), true, Some(2))]);
    Ok(())
}

#[tokio::test]
async fn a_base_that_cannot_be_read_keeps_none_of_the_others() -> TestResult {
    let t = Table::new().await?;
    t.w.table("n", "gone").await?;
    t.w.table("n", "lost").await?;
    t.branch("dev", true).await?;
    let work = BranchBases::new(t.work_state()).with_bounds(Duration::ZERO, 1);
    let mut failures = 0;
    for _ in 0..4 {
        let mut tx = t.w.db.store.cross_organization().await?;
        failures += usize::from(work.run(&mut tx, Timestamp::now()).await.is_err());
    }
    // One table a step, whatever the order: the two with no file fail, the third is read, the fourth step ends.
    assert_eq!(failures, 2);
    let read = bases(&t).await?.into_iter().filter(|b| b.1).count();
    assert_eq!(read, 1);

    // With the default bounds one run takes them all and tells the first failure.
    let mut tx = t.w.db.store.cross_organization().await?;
    let told = BranchBases::new(t.work_state())
        .run(&mut tx, Timestamp::now())
        .await;
    assert!(
        told.as_ref()
            .is_err_and(|e| e.to_string().contains("branch bases: branch")),
        "{told:?}"
    );
    Ok(())
}

/// The check of stray refs, and what it told.
fn stray_refs(t: &Table) -> (StrayRefs, Arc<Mutex<Vec<Finding>>>) {
    let told = Arc::new(Mutex::new(Vec::new()));
    let into = Arc::clone(&told);
    let work = StrayRefs::new(t.work_state(), move |found| {
        if let Ok(mut told) = into.lock() {
            told.push(found.clone());
        }
    });
    (work, told)
}

fn take(told: &Mutex<Vec<Finding>>) -> Result<Vec<Finding>, Box<dyn Error>> {
    Ok(std::mem::take(
        &mut *told.lock().map_err(|e| e.to_string())?,
    ))
}

#[tokio::test]
async fn a_ref_whose_branch_is_gone_is_told_every_day() -> TestResult {
    let t = Table::new().await?;
    let gone = t.branch("dev", false).await?;
    t.written_branch(gone)?;
    let (check, told) = stray_refs(&t);
    assert_eq!(check.name(), "catalog.branch_ref_check");
    assert_eq!(check.period(), SignedDuration::from_hours(24));
    assert!(format!("{check:?}").contains("StrayRefs"));

    // The ref of a branch that still waits for the housekeeping is none; after it there is no ref at all.
    assert_eq!(t.clean(&check).await?, 1);
    assert_eq!(t.clean(&t.cleanup()).await?, 1);
    assert_eq!(t.clean(&check).await?, 1);
    assert_eq!(take(&told)?, []);

    // Put back, as a defect would leave it, beside the ref of a live branch.
    let live = t.branch("later", true).await?;
    let (pointer, ..) = t.rows().await?;
    let edit = |refs: Value| -> TestResult {
        let mut files = t.memory.files.lock().map_err(|e| e.to_string())?;
        let file = files.get_mut(&pointer).ok_or("no file")?;
        let mut metadata: Value = serde_json::from_slice(file)?;
        metadata["refs"] = refs;
        *file = serde_json::to_vec(&metadata)?;
        Ok(())
    };
    let at = |id: i64| json!({"snapshot-id": id, "type": "branch"});
    edit(json!({"main": at(2), branch_ref(gone): at(1), branch_ref(live): at(1), "mine": at(1)}))?;
    for _ in 0..2 {
        assert_eq!(t.clean(&check).await?, 1);
        let found = take(&told)?;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].what, Found::Strays(vec![gone.to_string()]));
        assert_eq!((found[0].org_id, found[0].workspace_id), (t.w.org, t.w.ws));
        let line = found[0].to_string();
        assert!(line.contains(&found[0].table_id.to_string()), "{line}");
        assert!(line.contains(&format!("[\"{gone}\"]")), "{line}");
    }

    // A commit since the read: what was read proves nothing.
    let table = {
        let mut tx = t.w.db.store.workspace(t.w.org, t.w.ws).await?;
        let table: Uuid = sqlx::query_scalar("SELECT object_id FROM tables")
            .fetch_one(&mut *tx)
            .await?;
        let ids = [gone.to_string()];
        let now = branch_store::not_holding(&mut tx, table, &pointer, &ids).await?;
        assert_eq!(now, ids);
        let older = branch_store::not_holding(&mut tx, table, "older", &ids).await?;
        assert!(older.is_empty());
        table
    };

    // A file that cannot be read is told, and is no failure: the day's check does not start again.
    t.memory.files.lock().map_err(|e| e.to_string())?.clear();
    assert_eq!(t.clean(&check).await?, 1);
    let found = take(&told)?;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].table_id, table);
    assert!(matches!(found[0].what, Found::Unread(_)), "{found:?}");
    assert!(found[0].to_string().contains("could not be read"));

    // In the trash nothing is read.
    t.exec("UPDATE objects SET deleted_at = now(), purge_after = now() + interval '1 day'")
        .await?;
    assert_eq!(t.clean(&check).await?, 1);
    assert_eq!(take(&told)?, []);
    Ok(())
}

#[tokio::test]
async fn a_short_step_of_the_ref_check_goes_on_after_the_last_table() -> TestResult {
    let t = Table::new().await?;
    t.w.table("n", "second").await?;
    t.w.table("n", "third").await?;
    // As if a branch that is gone had written all three.
    t.exec(
        "INSERT INTO commit_log (org_id, workspace_id, table_id, seq, metadata_location, committed_by, branch_id) \
         SELECT org_id, workspace_id, object_id, 1000, 'x', gen_random_uuid(), gen_random_uuid() FROM tables",
    )
    .await?;
    let (check, told) = stray_refs(&t);
    let check = check.with_bounds(Duration::ZERO, 1);
    // One table a step, and a last step that finds the end.
    assert_eq!(t.clean(&check).await?, 4);
    // Only the first table has a file; it has no ref.
    let found = take(&told)?;
    assert_eq!(found.len(), 2);
    assert!(found[0].table_id < found[1].table_id);
    Ok(())
}

#[tokio::test]
async fn a_callers_commit_names_no_ref_of_a_branch() -> TestResult {
    let t = Table::new().await?;
    let branch = t.branch("dev", true).await?;
    t.written_branch(branch)?;
    let name = branch_ref(branch);
    for update in [
        json!({"action": "remove-snapshot-ref", "ref-name": name}),
        json!({"action": "set-snapshot-ref", "ref-name": name, "type": "branch", "snapshot-id": 2}),
    ] {
        let gate = Fixed {
            verbs: all_verbs(),
            ..Fixed::default()
        };
        let (status, body, _) = t
            .commit(gate, json!({"requirements": [], "updates": [update]}))
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            body["error"]["krishiv_error_class"],
            json!("KRISHIV_BRANCH_REF_RESERVED")
        );
        assert_eq!(body["error"]["details"]["ref"], json!(name));
    }
    t.unchanged(&[]).await
}

#[tokio::test]
async fn a_persons_own_schema_is_not_dropped() -> TestResult {
    let w = Ws::new().await?;
    let app = w.app(Fixed {
        verbs: all_verbs(),
        ..Fixed::default()
    });
    let base = format!("/iceberg/v1/{}/namespaces", w.prefix());
    let (status, body) = call(
        &app,
        Method::POST,
        &base,
        Some(json!({"namespace": ["mine"]})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE schemas SET personal_of = owner_id WHERE name_key = 'mine'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, body) = call(&app, Method::DELETE, &format!("{base}/mine"), None).await?;
    assert_eq!(
        (status, kind(&body)),
        (StatusCode::FORBIDDEN, "ForbiddenException")
    );
    Ok(())
}
