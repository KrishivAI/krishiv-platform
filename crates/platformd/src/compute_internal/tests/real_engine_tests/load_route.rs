// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! WR1-e: `POST /table-loads` on a real engine: the route's create and append, through the statement path's engine
//! client and session, to rows in a table of ours.

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_catalog::table_loads::route::{TableLoads, entries, mount_table_loads};
use krishiv_platform_catalog::table_loads::runner::{Answer, SourceFiles};
use krishiv_platform_catalog::volumes::load_copy::{LoadAt, LoadCopyError, LoadSource};
use krishiv_platform_computes::statement_api::{ConnectEngine, StatementApi};
use krishiv_platform_engine_client::TlsMaterial;
use krishiv_platform_ext::storage::StorageError;
use krishiv_platform_identity::authority::ROLE_STATEMENTS;
use krishiv_platform_store::Store;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{PlatformId as _, VolumeId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

use super::writes::succeeds;
use super::{Lab, MEMBER, TestResult};
use crate::managed::{ManagedCommits, StorageRoot};
use crate::mounts::iceberg_state;
use crate::statement_access::DecisionStatements;
use crate::table_loads::StatementLoads;

/// Writes the same file for every load, where the volume store's copy would lie.
#[derive(Debug)]
pub(super) struct OneFile(pub(super) PathBuf, pub(super) &'static str);

impl SourceFiles for OneFile {
    fn bring<'a>(
        &'a self,
        _store: &'a Store,
        at: LoadAt,
        _source: LoadSource<'a>,
    ) -> Answer<'a, Result<String, LoadCopyError>> {
        Box::pin(async move {
            let file = at.file().map_err(LoadCopyError::Storage)?;
            let path = self.0.join(file.as_str());
            let dir = path.parent().unwrap_or(&self.0);
            tokio::fs::create_dir_all(dir)
                .await
                .map_err(|_| LoadCopyError::NoSpace)?;
            tokio::fs::write(&path, self.1)
                .await
                .map_err(|_| LoadCopyError::NoSpace)?;
            Ok(path.display().to_string())
        })
    }

    fn remove(&self, _at: LoadAt) -> Answer<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

/// Lets every caller read the volume: the volume's own grants are the catalog crate's tests.
#[derive(Debug)]
struct Open;

impl AccessCheck for Open {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// The compute's member as the compute loop records it once its engine answers.
pub(super) async fn member_runs(lab: &Lab) -> TestResult {
    let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
    // As a started compute: wanted running, and claimed by the loop.
    sqlx::query("UPDATE computes SET desired_state = 'running' WHERE name_key = 'c1'")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id) \
         SELECT $1, $2, id FROM computes WHERE name_key = 'c1'",
    )
    .bind(lab.org)
    .bind(lab.ws)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, accepts_new, \
                                      address) \
         SELECT $1, $2, $3, id, 'small', 'running', 'start', true, $4 FROM computes WHERE name_key = 'c1'",
    )
    .bind(lab.org)
    .bind(lab.ws)
    .bind(lab.member)
    .bind(lab.server.address.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The statements of the lab's engine.
pub(super) fn statements(lab: &Lab) -> Result<StatementApi, Box<dyn Error>> {
    let store = lab.db.store.clone();
    let clock = Arc::new(SystemClock);
    let program = lab
        .authority
        .issue_program(ROLE_STATEMENTS, SystemTime::now())?;
    let tls = TlsMaterial {
        ca_pem: lab.authority.root_pem().to_owned(),
        cert_pem: program.chain_pem.clone(),
        key_pem: program.key_pem.clone(),
        domain: MEMBER.to_owned(),
    };
    let engine = ConnectEngine::new(Arc::new(move |_| Ok(tls.clone())), Duration::from_secs(1));
    let access = DecisionStatements::new(store.clone(), clock.clone());
    Ok(StatementApi::new(
        store,
        Arc::new(access),
        Arc::new(engine),
        clock,
    ))
}

/// The route over the lab's catalog, folder and engine, as asha.
fn route(lab: &Lab, text: &'static str) -> Result<(Router, TableLoads), Box<dyn Error>> {
    let store = lab.db.store.clone();
    let clock = Arc::new(SystemClock);
    let api = statements(lab)?;
    let root = StorageRoot::parse(&format!("file://{}", lab.lake.display()))?;
    let loads = TableLoads::new(
        iceberg_state(store.clone(), Arc::new(ManagedCommits::in_folder(&root)?)),
        Arc::new(OneFile(lab.lake.clone(), text)),
        Arc::new(StatementLoads::new(api, store.clone())),
        Arc::new(Open),
    );
    let caller = Caller {
        org_id: lab.org,
        principal_id: lab.asha,
    };
    let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Open))
        .idempotency(Idempotency::new(store, clock))
        .authenticate(Extension(caller));
    let app = mount_table_loads(router, &loads)?.finish((), FrameConfig::default())?;
    Ok((app, loads))
}

/// Asks for the load of the file into `lab.n.<table>` and waits for its end: the operation's state, progress and
/// error.
async fn load(
    lab: &Lab,
    (app, loads): &(Router, TableLoads),
    mode: &str,
    table: &str,
) -> Result<(Uuid, String, Value, Value), Box<dyn Error>> {
    let mut finished = loads.finished();
    finished.mark_unchanged();
    let body = json!({
        "compute": "C1",
        "source": {"volume": VolumeId::from_uuid(Uuid::new_v4()).to_string(), "path": "a.csv", "version": "s1"},
        "format": {"type": "csv"},
        "mode": mode,
        "target": {"catalog": "lab", "schema": "n", "table": table},
        "columns": [{"name": "a", "type": "bigint"}, {"name": "b", "type": "string"}],
    });
    let ws = WorkspaceId::from_uuid(lab.ws);
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/v1/w/{ws}/table-loads"))
        .header("content-type", "application/json")
        .header("idempotency-key", Uuid::new_v4().to_string())
        .body(Body::from(body.to_string()))?;
    let answer = app.clone().oneshot(request).await?;
    let status = answer.status();
    let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20).await?;
    let said = String::from_utf8_lossy(&bytes);
    assert_eq!(status, StatusCode::ACCEPTED, "{said}");
    tokio::time::timeout(Duration::from_secs(120), finished.changed()).await??;
    let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
    let (id, state, progress, error): (Uuid, String, Option<Value>, Option<Value>) =
        sqlx::query_as(
            "SELECT id, state, progress, error FROM operations WHERE kind = 'table.load' \
             ORDER BY created_at DESC, id DESC LIMIT 1",
        )
        .fetch_one(&mut *tx)
        .await?;
    Ok((
        id,
        state,
        progress.unwrap_or_default(),
        error.unwrap_or_default(),
    ))
}

/// How many snapshots of `lab.n.made` carry `key`.
async fn commits_under(lab: &Lab, key: Uuid) -> Result<usize, Box<dyn Error>> {
    let text = lab
        .ask(Method::GET, "/namespaces/n/tables/made", String::new())
        .await?;
    let table: Value = serde_json::from_str(&text)?;
    let snapshots = table["metadata"]["snapshots"].as_array();
    Ok(snapshots.map_or(0, |all| {
        all.iter()
            .filter(|s| s["summary"]["krishiv.idempotency-key"] == key.to_string())
            .count()
    }))
}

#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn the_route_creates_a_table_from_a_file_and_appends_to_it() -> TestResult {
    let lab = Lab::new(&["lab"], false).await?;
    lab.post("/namespaces", &json!({"namespace": ["n"]}))
        .await?;
    member_runs(&lab).await?;

    // `extra` is a column the load does not list: it is left out, and `b` is still found by its name.
    let good = route(&lab, "a,extra,b\n1,left,x\n2,out,y\n")?;
    for (mode, rows) in [("create", 2), ("append", 4)] {
        let (id, state, progress, error) = load(&lab, &good, mode, "made").await?;
        assert_eq!(state, "succeeded", "{mode}: {error}\n{}", lab.log());
        assert_eq!(progress["step"], "done", "{progress}");
        assert_eq!(commits_under(&lab, id).await?, 1, "{mode}");
        let text =
            format!("SELECT assert_true(count(*) = {rows} AND min(b) = 'x') FROM lab.n.made");
        succeeds(&lab, lab.asha, &text).await?;
    }
    let made = lab
        .ask(Method::GET, "/namespaces/n/tables/made", String::new())
        .await?;
    assert!(!made.contains("\"extra\""), "{made}");

    // A value that is no bigint fails the load with nothing written: the new table goes, the old one stays as it was.
    let bad = route(&lab, "a,b\n3,z\nno,z\n")?;
    let (_, state, _, error) = load(&lab, &bad, "create", "never").await?;
    assert_eq!(state, "failed", "{error}");
    let gone = lab
        .ask(Method::GET, "/namespaces/n/tables/never", String::new())
        .await
        .err()
        .ok_or("the table made for the load is still there")?
        .to_string();
    assert!(gone.contains(": 404 "), "{gone}");
    let (_, state, _, error) = load(&lab, &good, "create", "never").await?;
    assert_eq!(state, "succeeded", "its name is free again: {error}");
    let (id, state, _, error) = load(&lab, &bad, "append", "made").await?;
    assert_eq!(state, "failed", "{error}");
    assert_eq!(commits_under(&lab, id).await?, 0);
    let text = "SELECT assert_true(count(*) = 4) FROM lab.n.made";
    succeeds(&lab, lab.asha, text).await
}
