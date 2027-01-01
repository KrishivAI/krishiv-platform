// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sample install (AO1-5) against Postgres: catalog `samples`, schema `tpch`, eight tables each with one
//! snapshot over the copied files, through the commit path's steps 1 to 8; the route `samples:install` (an
//! operation, its run, one copy, a retry after a failure) and the removal of only what an install made.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::{IDEMPOTENCY_KEY, IDEMPOTENCY_REPLAYED, Idempotency};
use krishiv_platform_api::operation::{self, ResourceRef, Scope};
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, RouteEntry, RouteTable};

use krishiv_platform_api::Caller;
use krishiv_platform_catalog::iceberg::commit::admission::AdmissionFlags;
use krishiv_platform_catalog::iceberg::commit::check::{Files, ReadError, ReadFuture};
use krishiv_platform_catalog::iceberg::commit::hooks::{TableFacts, Writer};
use krishiv_platform_catalog::iceberg::commit::route::{
    CommitFacts, Commits, TableFiles, WriteError, WriteFuture,
};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::error::IcebergError;
use krishiv_platform_catalog::iceberg::gate::{
    Gate, Object, PolicedFuture, Verb, View, ViewFuture,
};
use krishiv_platform_catalog::iceberg::routes::IcebergState;
use krishiv_platform_catalog::iceberg::store;
use krishiv_platform_catalog::iceberg::store::TableRow;
use krishiv_platform_catalog::samples::install::{BundleFile, CopyFuture, SampleData, install};
use krishiv_platform_catalog::samples::record::{
    self, CATALOG_TAKEN_CLASS, FAILED_CLASS, NAME_TAKEN_CLASS,
};
use krishiv_platform_catalog::samples::remove::{Removed, remove};
use krishiv_platform_catalog::samples::route::{Samples, entries, mount_samples};
use krishiv_platform_catalog::samples::sweep::sweep;
use krishiv_platform_catalog::samples::tpch;
use krishiv_platform_store::TenantTx;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{PlatformId, WorkspaceId};
use serde_json::{Value, json};
use sqlx::PgConnection;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;
type Stored = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;

/// Sees and may everything.
#[derive(Debug, Clone, Copy)]
struct Open;

impl View for Open {
    fn sees(&self, _: Object<'_>) -> bool {
        true
    }
    fn may(&self, _: Verb, _: Object<'_>) -> bool {
        true
    }
    fn permission_version(&self) -> i64 {
        1
    }
}

impl Gate for Open {
    fn view<'a>(&'a self, _: &'a Caller, _: Uuid) -> ViewFuture<'a> {
        Box::pin(async move { Ok(Some(Box::new(Open) as Box<dyn View>)) })
    }

    fn policed<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Caller,
        _: Uuid,
        _: Object<'a>,
    ) -> PolicedFuture<'a> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn protected<'a>(&'a self, _: &'a mut TenantTx, _: Uuid, _: Object<'a>) -> PolicedFuture<'a> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// Files by address; the bundle's files are `rows` bytes long.
#[derive(Debug, Clone, Default)]
struct Memory {
    files: Stored,
    /// The table whose bundle is empty.
    missing: Option<&'static str>,
    /// The table whose bundle has two files, the second of which fails to copy.
    broken_copy: Option<&'static str>,
    /// Every manifest write fails.
    broken_manifest: bool,
}

impl Recheck for Memory {
    fn flags<'a>(&'a self, _: &'a mut PgConnection, _: &'a [Uuid]) -> TxFuture<'a, AdmissionFlags> {
        Box::pin(async move { Ok(AdmissionFlags::default()) })
    }
    fn tracking_lease<'a>(&'a self, _: &'a mut PgConnection, _: i64) -> TxFuture<'a, bool> {
        Box::pin(async move { Ok(true) })
    }
}

impl Files for Memory {
    fn read<'a>(&'a self, path: &'a str, _: u64) -> ReadFuture<'a> {
        Box::pin(async move {
            let files = self
                .files
                .lock()
                .map_err(|e| ReadError::Store(e.to_string()))?;
            files.get(path).cloned().ok_or(ReadError::Missing)
        })
    }
}

impl TableFiles for Memory {
    fn put_new<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> WriteFuture<'a> {
        Box::pin(async move {
            if self.broken_manifest && path.ends_with("-m0.avro") {
                return Err(WriteError::NotWritten("the store refused".to_owned()));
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
    fn recheck(&self, _: Uuid, _: &Committer) -> Arc<dyn Recheck> {
        Arc::new(self.clone())
    }
    fn facts<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Committer,
        _: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts> {
        Box::pin(async move {
            Ok(CommitFacts {
                facts: TableFacts::default(),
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
}

impl SampleData for Memory {
    fn files(&self, table: &str) -> Vec<BundleFile> {
        if self.missing == Some(table) {
            return Vec::new();
        }
        let mut files = vec![BundleFile {
            name: format!("{table}.parquet"),
            size: 3,
            rows: 3,
        }];
        if self.broken_copy == Some(table) {
            files.push(BundleFile {
                name: format!("{table}-1.parquet"),
                size: 3,
                rows: 3,
            });
        }
        files
    }
    fn copy<'a>(&'a self, table: &'a str, name: &'a str, to: &'a str) -> CopyFuture<'a> {
        Box::pin(async move {
            if self.broken_copy == Some(table) && name.ends_with("-1.parquet") {
                return Err("the copy failed".to_owned());
            }
            let mut files = self.files.lock().map_err(|e| e.to_string())?;
            files.insert(to.to_owned(), format!("{table}/{name}").into_bytes());
            Ok(())
        })
    }
}

struct Ws {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    caller: Caller,
}

impl Ws {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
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
        Ok(Self {
            db,
            org,
            ws,
            caller: Caller {
                org_id: org,
                principal_id: Uuid::new_v4(),
            },
        })
    }

    fn state(&self, memory: &Memory) -> IcebergState {
        IcebergState::new(
            self.db.store.clone(),
            Arc::new(Open),
            Arc::new(memory.clone()),
        )
    }

    /// `(name, state, metadata_location)` of every table row, by name.
    async fn tables(&self) -> Result<Vec<(String, String, Option<String>)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as(
            "SELECT o.name, o.state, t.metadata_location FROM objects o LEFT JOIN tables t ON t.object_id = o.id \
             ORDER BY o.name_key",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(rows)
    }
}

fn json(files: &Stored, path: &str) -> Result<Value, Box<dyn Error>> {
    let files = files.lock().map_err(|e| e.to_string())?;
    let bytes = files.get(path).ok_or_else(|| format!("no file {path}"))?;
    Ok(serde_json::from_slice(bytes)?)
}

/// `(operation, added records, total records, data files, delete files, inconsistent)`.
type StatsRow = (
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    bool,
);

#[tokio::test]
async fn an_install_makes_the_catalog_the_schema_and_eight_tables_with_their_data() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    let made = install(
        &w.state(&memory),
        &w.caller,
        w.ws,
        Uuid::nil(),
        &memory,
        "s1",
        None,
    )
    .await
    .map_err(|f| format!("{:?}", f.error))?;
    assert_eq!(made.table_ids.len(), tpch::TABLES.len());

    let tables = w.tables().await?;
    let mut names: Vec<&str> = tpch::TABLES.iter().map(|t| t.name).collect();
    names.sort_unstable();
    assert_eq!(
        tables.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(),
        names
    );
    for (name, state, location) in &tables {
        assert_eq!(state, "live", "{name}");
        let location = location.as_deref().ok_or("no metadata pointer")?;
        let metadata = json(&memory.files, location)?;
        let current = &metadata["current-snapshot-id"];
        let snapshot = metadata["snapshots"]
            .as_array()
            .and_then(|s| s.first())
            .ok_or("no snapshot")?;
        assert_eq!(&snapshot["snapshot-id"], current, "{name}");
        assert_eq!(snapshot["summary"]["added-records"], "3", "{name}");
        let list = snapshot["manifest-list"]
            .as_str()
            .ok_or("no manifest list")?;
        let base = metadata["location"].as_str().ok_or("no location")?;
        let files = memory.files.lock().map_err(|e| e.to_string())?;
        assert!(
            files.contains_key(list),
            "{name}: the manifest list was written"
        );
        assert_eq!(
            files.get(&format!("{base}/data/{name}.parquet")),
            Some(&format!("{name}/{name}.parquet").into_bytes()),
            "{name}: the data file was copied under the table"
        );
        assert_eq!(metadata["properties"]["comment"], tpch::LABEL);
    }

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    // Each table's one append left its numbers.
    let stats: Vec<StatsRow> = sqlx::query_as(
        "SELECT operation, added_records, total_records, total_data_files, total_delete_files, inconsistent \
         FROM table_commit_stats",
    )
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(
        stats,
        vec![
            (
                Some("append".to_owned()),
                Some(3),
                Some(3),
                Some(1),
                Some(0),
                false
            );
            tpch::TABLES.len()
        ]
    );
    let (catalog, schema): (String, String) = sqlx::query_as(
        "SELECT c.name, s.name FROM schemas s JOIN catalogs c ON c.id = s.catalog_id WHERE s.id = $1 \
         AND c.id = $2",
    )
    .bind(made.schema_id)
    .bind(made.catalog_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(
        (catalog.as_str(), schema.as_str()),
        (tpch::CATALOG, tpch::SCHEMA)
    );
    Ok(())
}

#[tokio::test]
async fn a_second_install_is_refused_before_it_makes_anything() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    let state = w.state(&memory);
    install(&state, &w.caller, w.ws, Uuid::nil(), &memory, "s1", None)
        .await
        .map_err(|f| format!("{:?}", f.error))?;
    let Err(failed) = install(&state, &w.caller, w.ws, Uuid::nil(), &memory, "s2", None).await
    else {
        return Err("a second install went through".into());
    };
    assert!(
        matches!(failed.error, IcebergError::CatalogExists(_)),
        "{:?}",
        failed.error
    );
    assert_eq!(failed.made, None);
    assert_eq!(w.tables().await?.len(), tpch::TABLES.len());
    Ok(())
}

#[tokio::test]
async fn a_table_without_files_stops_the_install_and_leaves_no_stage() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory {
        missing: Some("orders"),
        ..Memory::default()
    };
    let Err(failed) = install(
        &w.state(&memory),
        &w.caller,
        w.ws,
        Uuid::nil(),
        &memory,
        "s1",
        None,
    )
    .await
    else {
        return Err("an install with a missing bundle went through".into());
    };
    assert!(
        matches!(failed.error, IcebergError::ObjectStore(_)),
        "{:?}",
        failed.error
    );
    let made = failed.made.ok_or("the catalog was made")?;
    let before = tpch::TABLES
        .iter()
        .position(|t| t.name == "orders")
        .ok_or("orders")?;
    assert_eq!(made.table_ids.len(), before);
    let tables = w.tables().await?;
    assert_eq!(tables.len(), before, "the failed table's stage was dropped");
    assert!(tables.iter().all(|t| t.1 == "live"));
    Ok(())
}

// The route, `POST /api/v1/w/{ws}/samples:install`.

/// Allows every call.
struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _: &'a Caller,
        _: &'static str,
        _: &'static str,
        _: &'static RouteEntry,
        _: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async move { Ok(()) })
    }
}

fn app(w: &Ws, samples: &Samples) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Allow))
        .authenticate(Extension(w.caller))
        .idempotency(Idempotency::new(w.db.store.clone(), Arc::new(SystemClock)));
    Ok(mount_samples(router, samples)?.finish((), FrameConfig::default())?)
}

/// `(status, replayed, Location, body)` of a `POST` to the route.
async fn post(
    app: &Router,
    ws: Uuid,
    key: Option<&str>,
    body: &str,
) -> Result<(StatusCode, bool, Option<String>, Value), Box<dyn Error>> {
    let uri = format!("/api/v1/w/{}/samples:install", WorkspaceId::from_uuid(ws));
    let mut request = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(k) = key {
        request = request.header(IDEMPOTENCY_KEY, k);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_owned()))?)
        .await?;
    let status = response.status();
    let replayed = response.headers().get(IDEMPOTENCY_REPLAYED).is_some();
    let location = response
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok((status, replayed, location, value))
}

/// Waits until `n` background runs have ended.
async fn runs(samples: &Samples, n: u64) -> TestResult {
    let mut finished = samples.finished();
    tokio::time::timeout(Duration::from_secs(60), finished.wait_for(|d| *d >= n)).await??;
    Ok(())
}

/// `(state, error_class, table count)` of the workspace's row, and its operation's state.
async fn row(w: &Ws) -> Result<(String, Option<String>, usize, String), Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let (state, class, tables, op): (String, Option<String>, Vec<Uuid>, String) = sqlx::query_as(
        "SELECT s.state, s.error_class, s.table_ids, o.state FROM sample_installs s \
         JOIN operations o ON o.id = s.operation_id",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok((state, class, tables.len(), op))
}

/// How many `onboarding.changed` events of the caller the outbox holds.
async fn setup_events(w: &Ws) -> Result<i64, Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let events = sqlx::query_scalar(
        "SELECT count(*) FROM outbox WHERE type = 'onboarding.changed' AND subject_id = $1",
    )
    .bind(w.caller.principal_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(events)
}

#[tokio::test]
async fn the_route_answers_an_operation_installs_and_then_refuses_a_second_copy() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    let samples = Samples::new(w.state(&memory), Arc::new(memory.clone()));
    let app = app(&w, &samples)?;

    let (status, replayed, location, op) = post(&app, w.ws, Some("k1"), "").await?;
    assert_eq!((status, replayed), (StatusCode::ACCEPTED, false));
    assert_eq!(op["kind"], "sample.install");
    let id = op["id"].as_str().ok_or("no operation id")?;
    assert_eq!(
        location,
        Some(format!(
            "/api/v1/w/{}/operations/{id}",
            WorkspaceId::from_uuid(w.ws)
        ))
    );
    runs(&samples, 1).await?;
    assert_eq!(
        row(&w).await?,
        (
            "installed".to_owned(),
            None,
            tpch::TABLES.len(),
            "succeeded".to_owned()
        )
    );
    assert_eq!(w.tables().await?.len(), tpch::TABLES.len());
    assert_eq!(
        setup_events(&w).await?,
        1,
        "the install turned a setup step"
    );

    // The same key replays the first answer; a new click on an installed sample is `409`.
    let (status, replayed, _, again) = post(&app, w.ws, Some("k1"), "").await?;
    assert_eq!(
        (status, replayed, &again["id"]),
        (StatusCode::ACCEPTED, true, &op["id"])
    );
    let (status, _, _, refused) = post(&app, w.ws, None, "{}").await?;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "conflict");
    assert_eq!(w.tables().await?.len(), tpch::TABLES.len(), "one copy");
    Ok(())
}

#[tokio::test]
async fn a_click_while_installing_answers_the_running_operation() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    let samples = Samples::new(w.state(&memory), Arc::new(memory.clone()));
    let app = app(&w, &samples)?;
    // A row left `installing` by a click whose run has not ended.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let running = operation::create(
        &mut tx,
        w.org,
        Scope::Workspace(w.ws),
        "sample.install",
        ResourceRef::of(WorkspaceId::from_uuid(w.ws)),
        w.caller.principal_id,
    )
    .await?;
    record::claim(
        &mut tx,
        w.org,
        w.ws,
        running.id.as_uuid(),
        w.caller.principal_id,
    )
    .await?;
    tx.commit().await?;

    let (status, _, location, op) = post(&app, w.ws, None, "").await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(op["id"], running.id.to_string());
    assert!(location.is_some_and(|l| l.ends_with(&running.id.to_string())));
    assert!(w.tables().await?.is_empty(), "no second install started");
    Ok(())
}

#[tokio::test]
async fn a_failed_install_is_recorded_and_a_retry_removes_what_it_made_first() -> TestResult {
    let w = Ws::new().await?;
    let broken = Memory {
        missing: Some("orders"),
        ..Memory::default()
    };
    let samples = Samples::new(w.state(&broken), Arc::new(broken.clone()));
    let (status, ..) = post(&app(&w, &samples)?, w.ws, None, "").await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    runs(&samples, 1).await?;
    let (state, class, made, op) = row(&w).await?;
    assert_eq!(
        (state.as_str(), class.as_deref(), op.as_str()),
        ("failed", Some(FAILED_CLASS), "failed")
    );
    assert!(made > 0, "the tables before orders are named");
    assert_eq!(setup_events(&w).await?, 0, "a failed install turns no step");

    // A retry with the whole bundle: the failed one's catalog goes to the trash, a new one is made.
    let memory = Memory::default();
    let samples = Samples::new(w.state(&memory), Arc::new(memory.clone()));
    let (status, ..) = post(&app(&w, &samples)?, w.ws, None, "").await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    runs(&samples, 1).await?;
    assert_eq!(
        row(&w).await?,
        (
            "installed".to_owned(),
            None,
            tpch::TABLES.len(),
            "succeeded".to_owned()
        )
    );
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let (live, dropped): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE deleted_at IS NULL), count(*) FILTER (WHERE deleted_at IS NOT NULL) \
         FROM catalogs WHERE name = 'samples'",
    )
    .fetch_one(&mut *tx)
    .await?;
    let (live_tables, dropped_tables): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE deleted_at IS NULL), count(*) FILTER (WHERE deleted_at IS NOT NULL) \
         FROM objects",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!((live, dropped), (1, 1));
    assert_eq!(
        (live_tables, dropped_tables),
        (tpch::TABLES.len() as i64, made as i64),
        "the failed install's tables are in the trash"
    );
    Ok(())
}

#[tokio::test]
async fn removal_keeps_a_table_a_person_added_and_so_the_schema_and_catalog() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    let made = install(
        &w.state(&memory),
        &w.caller,
        w.ws,
        Uuid::nil(),
        &memory,
        "s1",
        None,
    )
    .await
    .map_err(|f| format!("{:?}", f.error))?;
    // A person's own table: the sample's ids without the first table stand for "everything but theirs".
    let mut partial = made.clone();
    let kept = partial.table_ids.remove(0);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let removed = remove(&mut tx, &partial, w.caller.principal_id, 1).await?;
    tx.commit().await?;
    assert_eq!(
        removed,
        Removed {
            tables: (tpch::TABLES.len() - 1) as u64,
            schema: false,
            catalog: false
        }
    );
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let live: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM objects WHERE deleted_at IS NULL")
        .fetch_all(&mut *tx)
        .await?;
    tx.rollback().await?;
    assert_eq!(live, vec![kept]);

    // Its own table dropped too, the whole of what it made goes.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let removed = remove(&mut tx, &made, w.caller.principal_id, 1).await?;
    tx.commit().await?;
    assert_eq!(
        removed,
        Removed {
            tables: 1,
            schema: true,
            catalog: true
        }
    );
    Ok(())
}

#[tokio::test]
async fn a_body_with_fields_is_refused_before_anything_is_made() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    let samples = Samples::new(w.state(&memory), Arc::new(memory.clone()));
    let (status, _, _, body) = post(&app(&w, &samples)?, w.ws, None, r#"{"scale": 1}"#).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM sample_installs")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    assert_eq!(rows, 0);
    Ok(())
}

// A `platformd` stopped during an install, and the sweep at start.

/// A row `installing` under a new running operation, as a click leaves it before its run.
async fn claimed(w: &Ws) -> Result<Uuid, Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let made = operation::create(
        &mut tx,
        w.org,
        Scope::Workspace(w.ws),
        "sample.install",
        ResourceRef::of(WorkspaceId::from_uuid(w.ws)),
        w.caller.principal_id,
    )
    .await?;
    operation::start(&mut tx, Scope::Workspace(w.ws), made.id).await?;
    record::claim(
        &mut tx,
        w.org,
        w.ws,
        made.id.as_uuid(),
        w.caller.principal_id,
    )
    .await?;
    tx.commit().await?;
    Ok(made.id.as_uuid())
}

/// `(catalog_id, schema_id, table_ids)` the workspace's row names.
async fn named(w: &Ws) -> Result<(Option<Uuid>, Option<Uuid>, Vec<Uuid>), Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let named = sqlx::query_as("SELECT catalog_id, schema_id, table_ids FROM sample_installs")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    Ok(named)
}

#[tokio::test]
async fn an_install_names_each_object_on_its_row_as_it_makes_it() -> TestResult {
    let w = Ws::new().await?;
    let op = claimed(&w).await?;
    let broken = Memory {
        missing: Some("orders"),
        ..Memory::default()
    };
    // The run stops at orders and nothing ends the row: what a stopped `platformd` leaves.
    let Err(failed) = install(&w.state(&broken), &w.caller, w.ws, op, &broken, "s1", None).await
    else {
        return Err("an install with a missing bundle went through".into());
    };
    let made = failed.made.ok_or("the catalog was made")?;
    let (catalog, schema, tables) = named(&w).await?;
    assert_eq!(
        (catalog, schema),
        (Some(made.catalog_id), Some(made.schema_id))
    );
    // The live tables; orders was refused before its stage (its bundle has no files).
    assert_eq!(tables, made.table_ids);
    assert_eq!(row(&w).await?.0, "installing", "nothing ended the row");

    // Another operation's install names nothing on this row.
    let memory = Memory::default();
    let other = Ws::new().await?;
    install(
        &other.state(&memory),
        &other.caller,
        other.ws,
        op,
        &memory,
        "s2",
        None,
    )
    .await
    .map_err(|f| format!("{:?}", f.error))?;
    assert_eq!(named(&w).await?.2, tables);
    Ok(())
}

#[tokio::test]
async fn the_sweep_ends_a_stopped_install_and_a_click_then_reinstalls_cleanly() -> TestResult {
    let w = Ws::new().await?;
    let op = claimed(&w).await?;
    let broken = Memory {
        missing: Some("orders"),
        ..Memory::default()
    };
    let Err(failed) = install(&w.state(&broken), &w.caller, w.ws, op, &broken, "s1", None).await
    else {
        return Err("an install with a missing bundle went through".into());
    };
    let left = failed.made.ok_or("the catalog was made")?.table_ids.len();

    // An idle time longer than the row's age leaves it alone.
    let swept = sweep(&w.db.store, 3_600_000_000).await?;
    assert!(!swept.installs.contains(&(w.ws, op)));
    assert_eq!(row(&w).await?.0, "installing");

    let swept = sweep(&w.db.store, 0).await?;
    assert!(swept.installs.contains(&(w.ws, op)), "{swept:?}");
    let (state, class, _, op_state) = row(&w).await?;
    assert_eq!(
        (state.as_str(), class.as_deref(), op_state.as_str()),
        ("failed", Some(FAILED_CLASS), "failed")
    );
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let error: Value = sqlx::query_scalar("SELECT error FROM operations WHERE id = $1")
        .bind(op)
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    assert_eq!(error["class"], FAILED_CLASS);
    assert!(error["support_id"].is_string());
    // A second sweep finds nothing of this workspace.
    assert!(!sweep(&w.db.store, 0).await?.installs.contains(&(w.ws, op)));

    // The next click removes what the stopped run made and installs one copy.
    let memory = Memory::default();
    let samples = Samples::new(w.state(&memory), Arc::new(memory.clone()));
    let (status, ..) = post(&app(&w, &samples)?, w.ws, None, "").await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    runs(&samples, 1).await?;
    assert_eq!(
        row(&w).await?,
        (
            "installed".to_owned(),
            None,
            tpch::TABLES.len(),
            "succeeded".to_owned()
        )
    );
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let (live, dropped): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE deleted_at IS NULL), count(*) FILTER (WHERE deleted_at IS NOT NULL) \
         FROM objects",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!((live, dropped), (tpch::TABLES.len() as i64, left as i64));
    Ok(())
}

#[tokio::test]
async fn the_sweep_leaves_an_installed_sample_and_a_row_a_new_click_took() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    let samples = Samples::new(w.state(&memory), Arc::new(memory.clone()));
    let (status, ..) = post(&app(&w, &samples)?, w.ws, None, "").await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    runs(&samples, 1).await?;
    assert!(
        sweep(&w.db.store, 0)
            .await?
            .installs
            .iter()
            .all(|(ws, _)| *ws != w.ws)
    );
    assert_eq!(row(&w).await?.0, "installed");
    Ok(())
}

// Review fixes (Fable, 6d50143): kept stages, a taken name, the removal's locks, a dropped request, an
// installed sample whose tables were dropped.

/// Stages a person's table `name` in the sample's schema of catalog `catalog_id`, in a transaction left open.
async fn person_stages(w: &Ws, catalog_id: Uuid, name: &str) -> Result<TenantTx, Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let catalog = store::catalog_by_id(&mut tx, catalog_id)
        .await?
        .ok_or("the sample's catalog")?;
    let schema = store::find_schema(&mut tx, catalog_id, tpch::SCHEMA)
        .await?
        .ok_or("the sample's schema")?;
    let writer = store::Writer {
        org_id: w.org,
        workspace_id: w.ws,
        principal: Uuid::new_v4(),
    };
    store::stage_table(&mut tx, writer, &catalog, &schema, name, "s3://root/", None).await?;
    Ok(tx)
}

/// The live `(id, state)` of the objects named `name`.
async fn objects_named(w: &Ws, name: &str) -> Result<Vec<(Uuid, String, bool)>, Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let rows = sqlx::query_as(
        "SELECT id, state, deleted_at IS NULL FROM objects WHERE name = $1 ORDER BY created_at",
    )
    .bind(name)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(rows)
}

#[tokio::test]
async fn a_table_whose_copy_fails_after_a_file_keeps_its_stage_for_the_retry_to_trash() -> TestResult
{
    let w = Ws::new().await?;
    let op = claimed(&w).await?;
    let broken = Memory {
        broken_copy: Some("orders"),
        ..Memory::default()
    };
    let Err(failed) = install(&w.state(&broken), &w.caller, w.ws, op, &broken, "s1", None).await
    else {
        return Err("an install whose copy fails went through".into());
    };
    let made = failed.made.ok_or("the catalog was made")?;
    let orders = objects_named(&w, "orders").await?;
    assert_eq!(orders.len(), 1);
    let (stage, state, live) = orders[0].clone();
    assert_eq!(
        (state.as_str(), live),
        ("staged", true),
        "the stage is kept"
    );
    assert_eq!(
        named(&w).await?.2.last(),
        Some(&stage),
        "and named on the row"
    );
    let copied = broken
        .files
        .lock()
        .map_err(|e| e.to_string())?
        .keys()
        .any(|k| k.contains(&stage.to_string()) && k.ends_with("/data/orders.parquet"));
    assert!(copied, "its first file was copied under its folder");
    assert!(!made.table_ids.contains(&stage));
    Ok(())
}

#[tokio::test]
async fn a_failed_manifest_write_keeps_the_stage_and_a_retry_trashes_it() -> TestResult {
    let w = Ws::new().await?;
    let broken = Memory {
        broken_manifest: true,
        ..Memory::default()
    };
    let samples = Samples::new(w.state(&broken), Arc::new(broken.clone()));
    let (status, ..) = post(&app(&w, &samples)?, w.ws, None, "").await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    runs(&samples, 1).await?;
    assert_eq!(row(&w).await?.0, "failed");
    let first = tpch::TABLES[0].name;
    let before = objects_named(&w, first).await?;
    assert_eq!(before.len(), 1);
    assert_eq!((before[0].1.as_str(), before[0].2), ("staged", true));

    let memory = Memory::default();
    let samples = Samples::new(w.state(&memory), Arc::new(memory.clone()));
    let (status, ..) = post(&app(&w, &samples)?, w.ws, None, "").await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    runs(&samples, 1).await?;
    assert_eq!(row(&w).await?.0, "installed");
    let after = objects_named(&w, first).await?;
    assert_eq!(after.len(), 2);
    assert_eq!(
        after[0],
        (before[0].0, "staged".to_owned(), false),
        "the old stage is in the trash"
    );
    assert_eq!((after[1].1.as_str(), after[1].2), ("live", true));
    Ok(())
}

#[tokio::test]
async fn a_person_s_own_catalog_named_samples_is_refused_at_the_click() -> TestResult {
    let w = Ws::new().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let writer = store::Writer {
        org_id: w.org,
        workspace_id: w.ws,
        principal: w.caller.principal_id,
    };
    store::create_managed_catalog(&mut tx, writer, tpch::CATALOG).await?;
    tx.commit().await?;
    let memory = Memory::default();
    let samples = Samples::new(w.state(&memory), Arc::new(memory.clone()));
    let (status, _, _, body) = post(&app(&w, &samples)?, w.ws, None, "").await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["class"], CATALOG_TAKEN_CLASS, "{body}");
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let (rows, operations): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM sample_installs), (SELECT count(*) FROM operations)",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!((rows, operations), (0, 0), "nothing was made");
    Ok(())
}

#[tokio::test]
async fn a_retry_installs_into_the_schema_a_person_s_table_kept() -> TestResult {
    let w = Ws::new().await?;
    let broken = Memory {
        missing: Some("orders"),
        ..Memory::default()
    };
    let samples = Samples::new(w.state(&broken), Arc::new(broken.clone()));
    post(&app(&w, &samples)?, w.ws, None, "").await?;
    runs(&samples, 1).await?;
    let (catalog, schema, _) = named(&w).await?;
    let catalog = catalog.ok_or("the catalog was named")?;
    person_stages(&w, catalog, "mine").await?.commit().await?;

    let memory = Memory::default();
    let samples = Samples::new(w.state(&memory), Arc::new(memory.clone()));
    let (status, _, _, body) = post(&app(&w, &samples)?, w.ws, None, "").await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    runs(&samples, 1).await?;
    assert_eq!(row(&w).await?.0, "installed");
    let (again, schema_again, tables) = named(&w).await?;
    assert_eq!(
        (again, schema_again),
        (Some(catalog), schema),
        "the kept ones were used"
    );
    assert_eq!(tables.len(), tpch::TABLES.len());
    let mine = objects_named(&w, "mine").await?;
    assert_eq!(mine.len(), 1);
    assert!(mine[0].2, "the person's table is untouched");
    Ok(())
}

/// Fable review 899c230dc, finding 2 (a): after a failed install a person makes a table under one of the sample's
/// names in the kept schema; the retry fails at it as a `conflict` naming what to rename, not as `internal`.
#[tokio::test]
async fn a_person_s_table_under_a_sample_name_fails_the_retry_as_a_conflict() -> TestResult {
    let w = Ws::new().await?;
    let broken = Memory {
        missing: Some("orders"),
        ..Memory::default()
    };
    let samples = Samples::new(w.state(&broken), Arc::new(broken.clone()));
    post(&app(&w, &samples)?, w.ws, None, "").await?;
    runs(&samples, 1).await?;
    let (catalog, ..) = named(&w).await?;
    let catalog = catalog.ok_or("the catalog was named")?;
    person_stages(&w, catalog, "orders").await?.commit().await?;

    let memory = Memory::default();
    let samples = Samples::new(w.state(&memory), Arc::new(memory.clone()));
    let (status, _, _, body) = post(&app(&w, &samples)?, w.ws, None, "").await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    runs(&samples, 1).await?;
    let (state, class, ..) = row(&w).await?;
    assert_eq!(
        (state.as_str(), class.as_deref()),
        ("failed", Some(NAME_TAKEN_CLASS))
    );
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let error: Value = sqlx::query_scalar(
        "SELECT o.error FROM operations o JOIN sample_installs s ON o.id = s.operation_id",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(
        (&error["code"], &error["class"]),
        (&json!("conflict"), &json!(NAME_TAKEN_CLASS)),
        "{error}"
    );
    assert!(
        error["hint"]
            .as_str()
            .is_some_and(|h| h.contains("samples.tpch")),
        "{error}"
    );
    let mine = objects_named(&w, "orders").await?;
    assert!(mine.iter().any(|o| o.2), "the person's table is untouched");
    Ok(())
}

#[tokio::test]
async fn the_removal_waits_for_a_create_in_the_schema_and_then_keeps_it() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    let made = install(
        &w.state(&memory),
        &w.caller,
        w.ws,
        Uuid::nil(),
        &memory,
        "s1",
        None,
    )
    .await
    .map_err(|f| format!("{:?}", f.error))?;
    // A person's create holds the schema `FOR SHARE` with its insert not yet committed.
    let create = person_stages(&w, made.catalog_id, "mine").await?;
    let store = w.db.store.clone();
    let (org, ws, ids) = (w.org, w.ws, made.clone());
    let by = w.caller.principal_id;
    let removal = tokio::spawn(async move {
        let mut tx = store.workspace(org, ws).await?;
        let removed = remove(&mut tx, &ids, by, 1).await?;
        tx.commit().await?;
        Ok::<_, Box<dyn Error + Send + Sync>>(removed)
    });
    // The removal is waiting on the schema's row lock before the create commits.
    let mut admin = w.db.connect_admin().await?;
    let mut waited = false;
    for _ in 0..200 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' \
             AND query LIKE 'SELECT id FROM schemas WHERE id = $1 AND deleted_at IS NULL FOR UPDATE%'",
        )
        .fetch_one(&mut admin)
        .await?;
        if waiting > 0 {
            waited = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(waited, "the removal never waited on the schema");
    create.commit().await?;
    let removed = removal.await?.map_err(|e| e.to_string())?;
    assert_eq!(
        removed,
        Removed {
            tables: tpch::TABLES.len() as u64,
            schema: false,
            catalog: false
        }
    );
    assert!(objects_named(&w, "mine").await?[0].2);
    Ok(())
}

#[tokio::test]
async fn a_request_dropped_after_its_claim_still_runs_the_install() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    let samples = Samples::new(w.state(&memory), Arc::new(memory.clone()));
    let app = app(&w, &samples)?;
    // Poll the request until its claim is committed, then drop it (a client gone); a request that answers
    // first is an ordinary click.
    let mut request = Box::pin(post(&app, w.ws, None, ""));
    for _ in 0..400 {
        tokio::select! {
            _ = &mut request => break,
            () = tokio::time::sleep(Duration::from_millis(1)) => {}
        }
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM sample_installs")
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        if rows > 0 {
            break;
        }
    }
    drop(request);
    runs(&samples, 1).await?;
    let (state, _, tables, op) = row(&w).await?;
    assert_eq!(
        (state.as_str(), tables, op.as_str()),
        ("installed", tpch::TABLES.len(), "succeeded")
    );
    Ok(())
}

#[tokio::test]
async fn an_installed_sample_whose_tables_were_dropped_installs_again() -> TestResult {
    let w = Ws::new().await?;
    let memory = Memory::default();
    let samples = Samples::new(w.state(&memory), Arc::new(memory.clone()));
    let app = app(&w, &samples)?;
    post(&app, w.ws, None, "").await?;
    runs(&samples, 1).await?;
    let (status, ..) = post(&app, w.ws, None, "").await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let (catalog, _, tables) = named(&w).await?;
    // A person drops every table of the sample (the schema and the catalog stay).
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE objects SET deleted_at = now(), purge_after = now() WHERE id = ANY($1)")
        .bind(&tables)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, _, _, body) = post(&app, w.ws, None, "").await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    runs(&samples, 2).await?;
    assert_eq!(row(&w).await?.0, "installed");
    let (again, _, new_tables) = named(&w).await?;
    assert_ne!(
        again, catalog,
        "the empty old catalog went to the trash, a new one was made"
    );
    assert_eq!(new_tables.len(), tpch::TABLES.len());
    Ok(())
}

/// Every audit record of the workspace, oldest first: `[action, outcome, reason_class]` with its object's kind and id,
/// its details and its changes.
async fn audit(w: &Ws) -> Result<Vec<Value>, Box<dyn Error>> {
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT jsonb_build_object('record', jsonb_build_array(action, outcome, reason_class), \
                'principal', principal_id, 'object', jsonb_build_array(object_kind, object_id), \
                'compute', compute_id, 'changes', changes, 'details', details)::text \
         FROM audit_records ORDER BY at",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    rows.iter().map(|r| Ok(serde_json::from_str(r)?)).collect()
}

/// The records' action, outcome, reason and `details.state`, all of the operation `op`.
fn of_operation(all: &[Value], op: &str) -> Vec<Value> {
    all.iter()
        .filter(|r| r["details"]["operation"] == op)
        .map(|r| serde_json::json!([r["record"], r["details"]["state"]]))
        .collect()
}

#[tokio::test]
async fn an_install_leaves_a_record_at_its_accept_and_one_at_its_end() -> TestResult {
    let w = Ws::new().await?;
    let broken = Memory {
        missing: Some("orders"),
        ..Memory::default()
    };
    let samples = Samples::new(w.state(&broken), Arc::new(broken.clone()));
    let (_, _, _, failed) = post(&app(&w, &samples)?, w.ws, None, "").await?;
    runs(&samples, 1).await?;
    let memory = Memory::default();
    let samples = Samples::new(w.state(&memory), Arc::new(memory.clone()));
    let app = app(&w, &samples)?;
    // The second is a replay.
    let (_, _, _, done) = post(&app, w.ws, Some("k"), "").await?;
    runs(&samples, 1).await?;
    post(&app, w.ws, Some("k"), "").await?;
    // Refused: it is installed.
    let (status, ..) = post(&app, w.ws, None, "").await?;
    assert_eq!(status, StatusCode::CONFLICT);

    // Each table an install makes is an Iceberg write, recorded on its own: one `object.create` per table.
    let (all, tables): (Vec<Value>, Vec<Value>) = audit(&w)
        .await?
        .into_iter()
        .partition(|r| r["record"][0] == "sample.install");
    assert_eq!(all.len(), 5, "{all:#?}");
    let mut made = BTreeSet::new();
    for r in &tables {
        assert_eq!(
            r["record"],
            serde_json::json!(["object.create", "allowed", null]),
            "{r}"
        );
        assert_eq!(r["object"][0], "table", "{r}");
        assert!(
            made.insert(r["object"][1].to_string()),
            "a table recorded twice: {r}"
        );
    }
    assert!(made.len() >= tpch::TABLES.len(), "{tables:#?}");
    assert_eq!(
        all[4]["record"],
        serde_json::json!(["sample.install", "failed", "conflict"])
    );
    let accepted = serde_json::json!([["sample.install", "allowed", null], "accepted"]);
    assert_eq!(
        of_operation(&all, failed["id"].as_str().ok_or("an id")?),
        [
            accepted.clone(),
            serde_json::json!([["sample.install", "failed", FAILED_CLASS], "failed"])
        ]
    );
    assert_eq!(
        of_operation(&all, done["id"].as_str().ok_or("an id")?),
        [
            accepted,
            serde_json::json!([["sample.install", "allowed", null], "succeeded"])
        ]
    );
    for r in &all {
        let ws = WorkspaceId::from_uuid(w.ws).to_string();
        assert_eq!(r["object"], serde_json::json!(["workspace", ws]));
        assert!(r["principal"].is_string(), "{r}");
    }
    Ok(())
}

#[tokio::test]
async fn the_sweep_records_the_end_of_an_install_once() -> TestResult {
    let w = Ws::new().await?;
    let op = krishiv_platform_types::OperationId::from_uuid(claimed(&w).await?).to_string();
    for _ in 0..2 {
        sweep(&w.db.store, 0).await?;
    }
    assert_eq!(
        of_operation(&audit(&w).await?, &op),
        [serde_json::json!([
            ["sample.install", "failed", FAILED_CLASS],
            "failed"
        ])]
    );
    Ok(())
}
