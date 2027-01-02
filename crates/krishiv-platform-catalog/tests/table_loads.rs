// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /table-loads` on a real Postgres, with an engine that does what each test tells it.

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{
    ApiRouter, Caller, CapScope, FrameConfig, HttpError, Listener, RouteEntry, RouteTable, TokenCap,
};
use krishiv_platform_catalog::iceberg::address::Prefix;
use krishiv_platform_catalog::iceberg::commit::admission::AdmissionFlags;
use krishiv_platform_catalog::iceberg::commit::check::{Files, ReadError, ReadFuture};
use krishiv_platform_catalog::iceberg::commit::hooks::{TableFacts, Writer};
use krishiv_platform_catalog::iceberg::commit::route::{
    CommitFacts, Commits, TableFiles, WriteError, WriteFuture,
};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::gate::{
    Gate, Kind, Object, PolicedFuture, Verb, View, ViewFuture,
};
use krishiv_platform_catalog::iceberg::routes::{IcebergState, router as iceberg};
use krishiv_platform_catalog::iceberg::store::TableRow;
use krishiv_platform_catalog::table_loads::route::{TableLoads, entries, mount_table_loads};
use krishiv_platform_catalog::table_loads::runner::{
    Answer, EngineEnd, EngineLoad, EngineStep, LoadRunner, LoadSeat, SourceFiles,
};
use krishiv_platform_catalog::volumes::load_copy::{LoadAt, LoadCopyError, LoadSource};
use krishiv_platform_ext::storage::StorageError;
use krishiv_platform_store::clock::SystemClock;
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId as _, VolumeId, WorkspaceId};
use serde_json::{Value, json};
use sqlx::PgConnection;
use tower::ServiceExt;
use uuid::Uuid;

#[expect(dead_code, reason = "shared with the volume tests")]
mod common;

use common::{TestResult, Vol, volume};

/// The policies on every table, which a test may set once its table is there.
type Policies = Arc<Mutex<Vec<Uuid>>>;

/// Sees everything and holds the verbs, under the policies.
#[derive(Debug, Clone)]
struct Holds(Vec<Verb>, Policies);

impl View for Holds {
    fn sees(&self, _: Object<'_>) -> bool {
        true
    }

    fn may(&self, verb: Verb, _: Object<'_>) -> bool {
        self.0.contains(&verb)
    }

    fn permission_version(&self) -> i64 {
        0
    }
}

impl Gate for Holds {
    fn view<'a>(&'a self, _: &'a Caller, _: Uuid) -> ViewFuture<'a> {
        let view = Box::new(self.clone()) as Box<dyn View>;
        Box::pin(async move { Ok(Some(view)) })
    }

    fn policed<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Caller,
        _: Uuid,
        _: Object<'a>,
    ) -> PolicedFuture<'a> {
        let policies = self.1.lock().map(|held| held.clone()).unwrap_or_default();
        Box::pin(async move { Ok(policies) })
    }

    fn protected<'a>(&'a self, _: &'a mut TenantTx, _: Uuid, _: Object<'a>) -> PolicedFuture<'a> {
        let policies = self.1.lock().map(|held| held.clone()).unwrap_or_default();
        Box::pin(async move { Ok(policies) })
    }
}

fn all_verbs() -> Vec<Verb> {
    vec![
        Verb::Use,
        Verb::Read,
        Verb::Write,
        Verb::Create(Kind::Table),
    ]
}

/// The metadata files, in memory.
#[derive(Debug, Clone, Default)]
struct Memory(Arc<Mutex<BTreeMap<String, Vec<u8>>>>);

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
            let files = self.0.lock().map_err(|e| ReadError::Store(e.to_string()))?;
            files.get(path).cloned().ok_or(ReadError::Missing)
        })
    }
}

impl TableFiles for Memory {
    fn put_new<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> WriteFuture<'a> {
        Box::pin(async move {
            let mut files = self
                .0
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

/// The volume's access check: reads are allowed or not.
struct Reads(bool);

impl AccessCheck for Reads {
    fn check<'a>(
        &'a self,
        _: &'a Caller,
        verb: &'static str,
        kind: &'static str,
        _: &'static RouteEntry,
        _: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        let yes = kind == "workspace" || (self.0 && (verb, kind) == ("read", "volume"));
        Box::pin(async move {
            if yes {
                Ok(())
            } else {
                Err(ApiError::permission_denied(
                    "No READ VOLUME.",
                    json!(["volume"]),
                ))
            }
        })
    }
}

/// What the engine commits to the table before it ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Writes {
    Nothing,
    /// A snapshot with the load's key.
    Load,
    /// Somebody else's snapshot.
    Other,
    /// Nothing: the workspace is deleted first, and the commit is refused.
    Refused,
    /// Nothing: somebody renames the table first.
    Renamed,
}

/// How the engine ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ends {
    Succeeded,
    NotRun,
    /// The right went while the load waited.
    Refused,
    Failed,
    /// Whether it runs no more.
    Unknown(bool),
    Never,
    /// As `Never`, but the engine was not asked yet.
    Waits,
    Panics,
}

/// The engine: does `act` for every load and keeps what it was asked.
#[derive(Clone)]
struct Engine {
    at: Catalog,
    act: (Writes, Ends),
    may_write: bool,
    asked: Arc<Mutex<Vec<EngineLoad>>>,
}

impl LoadRunner for Engine {
    fn admit<'a>(
        &'a self,
        _: &'a Caller,
        _: &'a Recorder,
        _: Uuid,
        compute: &'a str,
    ) -> Answer<'a, Result<Box<dyn LoadSeat>, HttpError>> {
        Box::pin(async move {
            match compute {
                "main" => Ok(Box::new(self.clone()) as Box<dyn LoadSeat>),
                "denied" => Err(HttpError(ApiError::permission_denied("No RUN.", json!([])))),
                _ => Err(HttpError(ApiError::new(
                    ErrorCode::NotFound,
                    "No such compute.",
                ))),
            }
        })
    }

    fn was_submitted(
        &self,
        _: Uuid,
        _: Uuid,
        operation_id: Uuid,
    ) -> Answer<'_, Result<bool, ApiError>> {
        Box::pin(async move {
            let asked = self
                .asked
                .lock()
                .map_err(|_| ApiError::new(ErrorCode::Internal, "poisoned"))?;
            Ok(asked.iter().any(|load| load.operation_id == operation_id))
        })
    }
}

impl LoadSeat for Engine {
    fn may_write(&self) -> bool {
        self.may_write
    }

    fn run(self: Box<Self>, load: EngineLoad) -> Answer<'static, EngineEnd> {
        Box::pin(async move {
            let (writes, ends) = self.act;
            if !matches!(ends, Ends::NotRun | Ends::Waits)
                && let Ok(mut asked) = self.asked.lock()
            {
                asked.push(load.clone());
            }
            if let (EngineStep::Append { table, .. }, true) =
                (&load.step, writes != Writes::Nothing)
            {
                let key = (writes == Writes::Load).then_some(load.operation_id);
                let committed = if writes == Writes::Refused {
                    let (org, ws) = (self.at.caller.org_id, self.at.ws);
                    match delete_workspace(&self.at.store, org, ws).await {
                        Ok(()) => match self.at.commit(&table[2], key).await {
                            Ok(()) => Err("a deleted workspace took a commit".into()),
                            Err(_) => Ok(()),
                        },
                        Err(e) => Err(e),
                    }
                } else if writes == Writes::Renamed {
                    rename_table(
                        &self.at.store,
                        (self.at.caller.org_id, self.at.ws),
                        &table[2],
                    )
                    .await
                } else {
                    self.at.commit(&table[2], key).await
                };
                if let Err(e) = committed {
                    return EngineEnd::NotRun(ApiError::new(
                        ErrorCode::Internal,
                        format!("the test's commit: {e}"),
                    ));
                }
            }
            match ends {
                Ends::Succeeded => EngineEnd::Succeeded { rows: Some(3) },
                Ends::NotRun => {
                    EngineEnd::NotRun(ApiError::new(ErrorCode::Unavailable, "No room to start."))
                }
                Ends::Refused => {
                    EngineEnd::NotRun(ApiError::permission_denied("Not any more.", json!([])))
                }
                Ends::Failed => EngineEnd::Failed {
                    class: Some("CAST_INVALID_INPUT".to_owned()),
                    message: "A bad value.".to_owned(),
                },
                Ends::Unknown(over) => EngineEnd::Unknown {
                    over,
                    cause: Cause::new("the engine went away"),
                },
                Ends::Never | Ends::Waits => std::future::pending().await,
                #[expect(clippy::panic, reason = "the test checks a load whose engine panics")]
                Ends::Panics => panic!("the test's engine panics"),
            }
        })
    }
}

/// What the workspace's delete route writes.
async fn delete_workspace(
    store: &Store,
    org: Uuid,
    ws: Uuid,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let mut tx = store.organization(org).await?;
    let done = sqlx::query(
        "UPDATE workspaces SET state = 'deleting', deleted_at = now(), \
         purge_after = now() + interval '7 days', version = version + 1 WHERE id = $1",
    )
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() != 1 {
        return Err("no workspace to delete".into());
    }
    tx.commit().await?;
    Ok(())
}

/// What the table's rename writes.
async fn rename_table(
    store: &Store,
    (org, ws): (Uuid, Uuid),
    name: &str,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let mut tx = store.workspace(org, ws).await?;
    let done = sqlx::query(
        "UPDATE objects SET name = 'kept', name_key = 'kept', version = version + 1 \
         WHERE kind = 'table' AND name = $1",
    )
    .bind(name)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() != 1 {
        return Err("no table to rename".into());
    }
    tx.commit().await?;
    Ok(())
}

/// The source files: every copy is there at once, never comes, or was replaced.
#[derive(Debug, Clone, Default)]
struct Sources {
    stalls: bool,
    changed: bool,
    /// The workspace is deleted while the file is copied.
    deletes: bool,
    removed: Arc<Mutex<Vec<Uuid>>>,
}

impl SourceFiles for Sources {
    fn bring<'a>(
        &'a self,
        store: &'a Store,
        at: LoadAt,
        _: LoadSource<'a>,
    ) -> Answer<'a, Result<String, LoadCopyError>> {
        Box::pin(async move {
            if self.stalls {
                std::future::pending::<()>().await;
            }
            if self.changed {
                return Err(LoadCopyError::Changed);
            }
            if self.deletes
                && delete_workspace(store, at.org_id, at.workspace_id)
                    .await
                    .is_err()
            {
                return Err(LoadCopyError::Changed);
            }
            Ok("/scratch/file.csv".to_owned())
        })
    }

    fn remove(&self, at: LoadAt) -> Answer<'_, Result<(), StorageError>> {
        Box::pin(async move {
            if let Ok(mut removed) = self.removed.lock() {
                removed.push(at.operation_id);
            }
            Ok(())
        })
    }
}

/// The workspace's Iceberg catalog, as a person who may do everything.
#[derive(Clone)]
struct Catalog {
    store: Store,
    memory: Memory,
    caller: Caller,
    ws: Uuid,
    catalog: Uuid,
    policies: Policies,
}

impl Catalog {
    fn state(&self, verbs: Vec<Verb>) -> IcebergState {
        IcebergState::new(
            self.store.clone(),
            Arc::new(Holds(verbs, self.policies.clone())),
            Arc::new(self.memory.clone()),
        )
    }

    /// Where the metadata of the live table `name` is.
    async fn pointer(&self, name: &str) -> Result<Option<String>, Box<dyn Error + Send + Sync>> {
        let mut tx = self.store.workspace(self.caller.org_id, self.ws).await?;
        let at: Option<Option<String>> = sqlx::query_scalar(
            "SELECT t.metadata_location FROM objects o JOIN tables t ON t.object_id = o.id \
             WHERE o.name = $1 AND o.state = 'live' AND o.deleted_at IS NULL",
        )
        .bind(name)
        .fetch_optional(&mut *tx)
        .await?;
        Ok(at.flatten())
    }

    /// Puts a snapshot in the table's metadata, with the load's key or without, and commits.
    async fn commit(
        &self,
        table: &str,
        key: Option<Uuid>,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        let at = self.pointer(table).await?.ok_or("no table")?;
        {
            let mut files = self.memory.0.lock().map_err(|e| e.to_string())?;
            let file = files.get_mut(&at).ok_or("no metadata")?;
            let mut metadata: Value = serde_json::from_slice(file)?;
            let id = metadata["last-sequence-number"].as_i64().unwrap_or(0) + 1;
            let mut summary = json!({"operation": "append"});
            if let Some(key) = key {
                summary["krishiv.idempotency-key"] = json!(key.to_string());
            }
            let snapshot = json!({"snapshot-id": id, "sequence-number": id, "timestamp-ms": 1000 + id,
                "schema-id": 0, "summary": summary,
                "manifest-list": format!("{}/metadata/l{id}.avro", metadata["location"].as_str().unwrap_or_default())});
            let mut all = metadata["snapshots"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            all.push(snapshot);
            metadata["snapshots"] = json!(all);
            metadata["last-sequence-number"] = json!(id);
            metadata["current-snapshot-id"] = json!(id);
            metadata["refs"] = json!({"main": {"snapshot-id": id, "type": "branch"}});
            *file = serde_json::to_vec(&metadata)?;
        }
        let prefix = Prefix {
            workspace_id: self.ws,
            catalog_id: self.catalog,
            branch_id: None,
        }
        .encode();
        let body = json!({"requirements": [], "updates": [{"action": "set-properties", "updates": {"k": "v"}}]});
        let request = Request::post(format!("/iceberg/v1/{prefix}/namespaces/s/tables/{table}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))?;
        let app: Router = iceberg(self.state(all_verbs())).layer(Extension(self.caller));
        let answer = app.oneshot(request).await?;
        let status = answer.status();
        let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20).await?;
        if status == StatusCode::OK {
            Ok(())
        } else {
            Err(format!("{status}: {}", String::from_utf8_lossy(&bytes)).into())
        }
    }
}

/// What differs between the tests.
struct Setup {
    act: (Writes, Ends),
    verbs: Vec<Verb>,
    reads: bool,
    may_write: bool,
    cap: Option<TokenCap>,
    files: Sources,
}

impl Setup {
    fn of(writes: Writes, ends: Ends) -> Self {
        Self {
            act: (writes, ends),
            verbs: all_verbs(),
            reads: true,
            may_write: true,
            cap: None,
            files: Sources::default(),
        }
    }
}

struct Bench {
    v: Vol,
    at: Catalog,
    engine: Engine,
    files: Sources,
    loads: TableLoads,
    app: Router,
}

impl Bench {
    async fn new(setup: Setup) -> Result<Self, Box<dyn Error>> {
        let v = volume().await?;
        let mut tx = v.db.store.organization(v.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'Ana', 'ana', 'ana@example.com', 'ana@example.com')",
        )
        .bind(v.org)
        .bind(v.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = v.db.store.workspace(v.org, v.ws).await?;
        let catalog = sqlx::query_scalar("SELECT id FROM catalogs WHERE name = 'c'")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        let caller = Caller {
            org_id: v.org,
            principal_id: v.person,
        };
        let at = Catalog {
            store: v.db.store.clone(),
            memory: Memory::default(),
            caller,
            ws: v.ws,
            catalog,
            policies: Policies::default(),
        };
        let engine = Engine {
            at: at.clone(),
            act: setup.act,
            may_write: setup.may_write,
            asked: Arc::default(),
        };
        let loads = TableLoads::new(
            at.state(setup.verbs),
            Arc::new(setup.files.clone()),
            Arc::new(engine.clone()),
            Arc::new(Reads(setup.reads)),
        );
        let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
        let mut router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Reads(setup.reads)))
            .denials(Denials::new(at.store.clone(), Arc::new(SystemClock)))
            .idempotency(Idempotency::new(at.store.clone(), Arc::new(SystemClock)));
        router = match setup.cap {
            Some(cap) => router.authenticate(tower::layer::util::Stack::new(
                Extension(cap),
                Extension(caller),
            )),
            None => router.authenticate(Extension(caller)),
        };
        let app = mount_table_loads(router, &loads)?.finish((), FrameConfig::default())?;
        Ok(Self {
            v,
            at,
            engine,
            files: setup.files,
            loads,
            app,
        })
    }

    fn body(&self, mode: &str, table: &str) -> Value {
        let mut body = json!({
            "compute": "main",
            "source": {"volume": VolumeId::from_uuid(self.v.volume).to_string(), "path": "in/file.csv",
                       "version": "s1"},
            "format": {"type": "csv"},
            "mode": mode,
        });
        if mode != "preview" {
            body["target"] = json!({"catalog": "c", "schema": "s", "table": table});
            body["columns"] =
                json!([{"name": "id", "type": "bigint"}, {"name": "who", "type": "string"}]);
        }
        body
    }

    async fn send(
        &self,
        body: &Value,
        key: Option<&str>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.v.ws);
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/v1/w/{ws}/table-loads"))
            .header("content-type", "application/json");
        if let Some(key) = key {
            request = request.header("idempotency-key", key);
        }
        let request = request.body(Body::from(body.to_string()))?;
        let answer = self.app.clone().oneshot(request).await?;
        let status = answer.status();
        let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20).await?;
        Ok((status, serde_json::from_slice(&bytes).unwrap_or_default()))
    }

    /// Sends a load, which is accepted, and waits for its end.
    async fn load(&self, mode: &str, table: &str) -> Result<Ended, Box<dyn Error>> {
        let mut finished = self.loads.finished();
        finished.mark_unchanged();
        let key = Uuid::new_v4().to_string();
        let (status, body) = self.send(&self.body(mode, table), Some(&key)).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        tokio::time::timeout(Duration::from_secs(60), finished.changed()).await??;
        self.last().await
    }

    /// The newest operation.
    async fn last(&self) -> Result<Ended, Box<dyn Error>> {
        let mut tx = self.v.db.store.workspace(self.v.org, self.v.ws).await?;
        let (id, state, error, progress, result): (
            Uuid,
            String,
            Option<Value>,
            Option<Value>,
            Option<Uuid>,
        ) = sqlx::query_as(
            "SELECT id, state, error, progress, result_id FROM operations ORDER BY created_at DESC LIMIT 1",
        )
        .fetch_one(&mut *tx)
        .await?;
        Ok(Ended {
            id,
            state,
            class: error
                .as_ref()
                .and_then(|e| e["class"].as_str())
                .map(str::to_owned),
            message: error
                .as_ref()
                .and_then(|e| e["message"].as_str())
                .unwrap_or_default()
                .to_owned(),
            progress: progress.unwrap_or_default(),
            result,
        })
    }

    async fn count(&self, what: &str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.v.db.store.workspace(self.v.org, self.v.ws).await?;
        Ok(
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {what}")))
                .fetch_one(&mut *tx)
                .await?,
        )
    }

    /// The outcomes in the audit log of `table.load`, in order.
    async fn audited(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.v.db.store.workspace(self.v.org, self.v.ws).await?;
        Ok(sqlx::query_scalar(
            "SELECT outcome FROM audit_records WHERE action = 'table.load' ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?)
    }

    /// Waits until the open load has come as far as `step`, and to the engine when `sent`.
    async fn reaches(&self, step: &str, sent: bool) -> TestResult {
        for _ in 0..600 {
            let at = self.last().await?.progress["step"] == step;
            let asked = self.engine.asked.lock().map_err(|e| e.to_string())?.len();
            if at && (!sent || asked > 0) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err(format!("the load never came to {step}").into())
    }

    /// Accepts a load and leaves it where it hangs; answers what the next start makes of it.
    async fn stopped(&self, mode: &str, step: &str, sent: bool) -> Result<Ended, Box<dyn Error>> {
        let (status, body) = self.send(&self.body(mode, "t"), Some("stopped")).await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        self.reaches(step, sent).await?;
        assert_eq!(self.loads.recover().await?, 1);
        assert_eq!(self.loads.recover().await?, 0, "it ends once");
        self.last().await
    }
}

/// An operation as its row says.
#[derive(Debug)]
struct Ended {
    id: Uuid,
    state: String,
    class: Option<String>,
    message: String,
    progress: Value,
    result: Option<Uuid>,
}

impl Ended {
    fn is(&self, state: &str, class: Option<&str>) {
        assert_eq!(
            (self.state.as_str(), self.class.as_deref()),
            (state, class),
            "{self:?}"
        );
    }
}

const UNKNOWN: Option<&str> = Some("KRISHIV_LOAD_OUTCOME_UNKNOWN");
const STOPPED: Option<&str> = Some("KRISHIV_LOAD_INTERRUPTED");
const CAST: Option<&str> = Some("CAST_INVALID_INPUT");

/// A bench whose table `t` is there and holds one snapshot, and whose engine then does `act`.
async fn with_table(setup: Setup) -> Result<Bench, Box<dyn Error>> {
    let act = setup.act;
    let mut bench = Bench::new(Setup {
        act: (Writes::Load, Ends::Succeeded),
        files: Sources::default(),
        ..setup
    })
    .await?;
    bench.load("create", "t").await?.is("succeeded", None);
    let engine = Engine {
        act,
        asked: Arc::default(),
        ..bench.engine.clone()
    };
    bench.loads = TableLoads::new(
        bench.at.state(all_verbs()),
        Arc::new(setup.files.clone()),
        Arc::new(engine.clone()),
        Arc::new(Reads(true)),
    );
    let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Reads(true)))
        .denials(Denials::new(bench.at.store.clone(), Arc::new(SystemClock)))
        .idempotency(Idempotency::new(
            bench.at.store.clone(),
            Arc::new(SystemClock),
        ))
        .authenticate(Extension(bench.at.caller));
    bench.app = mount_table_loads(router, &bench.loads)?.finish((), FrameConfig::default())?;
    bench.engine = engine;
    bench.files = setup.files;
    Ok(bench)
}

#[tokio::test]
async fn a_create_makes_the_table_and_names_it() -> TestResult {
    let b = Bench::new(Setup::of(Writes::Load, Ends::Succeeded)).await?;
    let ended = b.load("create", "t").await?;
    ended.is("succeeded", None);
    assert_eq!(ended.progress["rows"], 3);
    assert!(ended.result.is_some());
    assert!(
        b.at.pointer("t")
            .await
            .map_err(|e| e.to_string())?
            .is_some()
    );
    // The accept, then the end.
    assert_eq!(b.audited().await?, ["allowed", "allowed"]);
    let asked = b.engine.asked.lock().map_err(|e| e.to_string())?.clone();
    let [load] = asked.as_slice() else {
        return Err("one load".into());
    };
    let EngineStep::Append { table, columns } = &load.step else {
        return Err("not an append".into());
    };
    assert_eq!(table, &["c", "s", "t"]);
    assert_eq!(columns.len(), 2);
    assert_eq!(load.operation_id, ended.id);
    assert_eq!(
        *b.files.removed.lock().map_err(|e| e.to_string())?,
        [ended.id],
        "the copy is removed"
    );
    Ok(())
}

/// A create that wrote nothing leaves no table once the engine can write no more.
#[tokio::test]
async fn a_create_that_wrote_nothing_leaves_no_table() -> TestResult {
    for (ends, class) in [
        (Ends::Failed, CAST),
        (Ends::NotRun, None),
        (Ends::Unknown(true), Some("KRISHIV_LOAD_FAILED")),
    ] {
        let b = Bench::new(Setup::of(Writes::Nothing, ends)).await?;
        b.load("create", "t").await?.is("failed", class);
        assert_eq!(b.count("tables").await?, 0, "{ends:?}");
        assert_eq!(b.count("objects WHERE kind = 'table'").await?, 0);
    }
    Ok(())
}

/// The engine may still write to the table by its name, so the name is not freed for another table.
#[tokio::test]
async fn a_create_the_engine_may_still_run_keeps_its_table() -> TestResult {
    for ends in [Ends::Unknown(false), Ends::Panics] {
        let b = Bench::new(Setup::of(Writes::Nothing, ends)).await?;
        b.load("create", "t").await?.is("failed", UNKNOWN);
        assert_eq!(b.count("tables").await?, 1, "{ends:?}");
    }
    Ok(())
}

/// Somebody renamed the new table before the load failed: it is theirs now.
#[tokio::test]
async fn a_create_that_failed_keeps_a_table_others_renamed() -> TestResult {
    let b = Bench::new(Setup::of(Writes::Renamed, Ends::Failed)).await?;
    b.load("create", "t").await?.is("failed", CAST);
    assert_eq!(b.count("objects WHERE name = 'kept'").await?, 1);
    Ok(())
}

/// Somebody committed to the new table before the load failed: their rows stay.
#[tokio::test]
async fn a_create_that_failed_keeps_a_table_others_wrote_to() -> TestResult {
    let b = Bench::new(Setup::of(Writes::Other, Ends::Failed)).await?;
    let ended = b.load("create", "t").await?;
    ended.is("failed", CAST);
    assert!(
        ended.message.starts_with("The table was created"),
        "{ended:?}"
    );
    assert_eq!(b.count("tables").await?, 1);
    Ok(())
}

/// The engine's last word was lost, but the table's history has the load's key.
#[tokio::test]
async fn a_lost_answer_is_settled_by_the_tables_history() -> TestResult {
    for ends in [
        Ends::Unknown(false),
        Ends::Unknown(true),
        Ends::Failed,
        Ends::Panics,
    ] {
        let b = Bench::new(Setup::of(Writes::Load, ends)).await?;
        b.load("create", "t").await?.is("succeeded", None);
        let b = with_table(Setup::of(Writes::Load, ends)).await?;
        b.load("append", "t").await?.is("succeeded", None);
    }
    Ok(())
}

#[tokio::test]
async fn an_append_without_its_key_is_failed_or_unknown() -> TestResult {
    for (writes, ends, class) in [
        (Writes::Nothing, Ends::Unknown(false), UNKNOWN),
        (Writes::Other, Ends::Unknown(false), UNKNOWN),
        (
            Writes::Nothing,
            Ends::Unknown(true),
            Some("KRISHIV_LOAD_FAILED"),
        ),
        (Writes::Other, Ends::Failed, CAST),
        (Writes::Nothing, Ends::NotRun, None),
        (Writes::Nothing, Ends::Panics, UNKNOWN),
    ] {
        let b = with_table(Setup::of(writes, ends)).await?;
        b.load("append", "t").await?.is("failed", class);
        assert_eq!(b.count("tables").await?, 1, "an append never drops");
    }
    Ok(())
}

/// The engine names the table, so its success may be about another table of that name.
#[tokio::test]
async fn a_success_the_table_does_not_have_is_unknown() -> TestResult {
    let b = with_table(Setup::of(Writes::Nothing, Ends::Succeeded)).await?;
    b.load("append", "t").await?.is("failed", UNKNOWN);

    let b = Bench::new(Setup::of(Writes::Nothing, Ends::Succeeded)).await?;
    b.load("create", "t").await?.is("failed", UNKNOWN);
    assert_eq!(b.count("tables").await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_preview_reads_and_writes_no_table() -> TestResult {
    let b = Bench::new(Setup {
        may_write: false,
        ..Setup::of(Writes::Nothing, Ends::Succeeded)
    })
    .await?;
    let ended = b.load("preview", "").await?;
    ended.is("succeeded", None);
    assert_eq!(ended.result, None);
    assert_eq!(b.count("tables").await?, 0);
    let asked = b.engine.asked.lock().map_err(|e| e.to_string())?.clone();
    assert!(matches!(asked[0].step, EngineStep::Preview { rows: 1000 }));
    Ok(())
}

#[tokio::test]
async fn a_file_that_changed_fails_the_load_before_the_engine() -> TestResult {
    let b = Bench::new(Setup {
        files: Sources {
            changed: true,
            ..Sources::default()
        },
        ..Setup::of(Writes::Load, Ends::Succeeded)
    })
    .await?;
    let ended = b.load("create", "t").await?;
    assert_eq!(ended.state, "failed");
    assert!(b.engine.asked.lock().map_err(|e| e.to_string())?.is_empty());
    assert_eq!(b.count("tables").await?, 0);
    Ok(())
}

/// A workspace deleted during a load: the load ends as failed, adds no row and leaves neither a table it made nor
/// its copy of the file.
#[tokio::test]
async fn a_load_ends_when_its_workspace_is_deleted() -> TestResult {
    let copying = || Setup {
        files: Sources {
            deletes: true,
            ..Sources::default()
        },
        ..Setup::of(Writes::Load, Ends::Succeeded)
    };
    let b = Bench::new(copying()).await?;
    let ended = b.load("create", "t").await?;
    assert_eq!(ended.state, "failed", "{ended:?}");
    assert_ne!(
        ended.class.as_deref(),
        Some("KRISHIV_FILE_CHANGED"),
        "the delete failed: {ended:?}"
    );
    assert_eq!(b.count("tables").await?, 0);
    assert!(b.engine.asked.lock().map_err(|e| e.to_string())?.is_empty());

    for (ends, class) in [
        (Ends::Failed, CAST),
        (Ends::Unknown(true), Some("KRISHIV_LOAD_FAILED")),
    ] {
        let b = Bench::new(Setup::of(Writes::Refused, ends)).await?;
        let ended = b.load("create", "t").await?;
        ended.is("failed", class);
        assert_eq!(b.count("tables").await?, 0, "{ends:?}");
        assert_eq!(
            *b.files.removed.lock().map_err(|e| e.to_string())?,
            [ended.id]
        );

        let b = with_table(Setup::of(Writes::Refused, ends)).await?;
        b.load("append", "t").await?.is("failed", class);
        assert_eq!(b.count("tables").await?, 1);
    }
    Ok(())
}

#[tokio::test]
async fn the_same_key_loads_once() -> TestResult {
    let b = Bench::new(Setup::of(Writes::Load, Ends::Succeeded)).await?;
    let mut finished = b.loads.finished();
    let body = b.body("create", "t");
    let (first, one) = b.send(&body, Some("k")).await?;
    let (second, two) = b.send(&body, Some("k")).await?;
    assert_eq!(
        (first, second),
        (StatusCode::ACCEPTED, StatusCode::ACCEPTED)
    );
    assert_eq!(one["id"], two["id"]);
    tokio::time::timeout(Duration::from_secs(60), finished.changed()).await??;
    assert_eq!(b.count("operations").await?, 1);

    let (status, _) = b.send(&body, None).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no key");
    let (status, _) = b.send(&body, Some("another")).await?;
    assert_eq!(status, StatusCode::CONFLICT, "the table is there");
    assert_eq!(b.count("operations").await?, 1);
    Ok(())
}

/// Every refusal is recorded, and starts nothing.
#[tokio::test]
async fn a_caller_who_may_not_is_refused_and_recorded() -> TestResult {
    let set = || Setup::of(Writes::Load, Ends::Succeeded);
    let capped = |scope| {
        Some(TokenCap {
            scope,
            workspaces: Arc::from([]),
        })
    };
    for (what, mode, setup) in [
        (
            "no READ VOLUME",
            "preview",
            Setup {
                reads: false,
                ..set()
            },
        ),
        (
            "a read token",
            "preview",
            Setup {
                cap: capped(CapScope::Read),
                ..set()
            },
        ),
        (
            "a compute that only reads",
            "create",
            Setup {
                may_write: false,
                ..set()
            },
        ),
        (
            "no CREATE TABLE",
            "create",
            Setup {
                verbs: vec![Verb::Use, Verb::Read],
                ..set()
            },
        ),
    ] {
        let b = Bench::new(setup).await?;
        let (status, body) = b.send(&b.body(mode, "t"), Some("k")).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{what}: {body}");
        assert_eq!(b.count("operations").await?, 0, "{what}");
        assert_eq!(b.audited().await?, ["denied"], "{what}");
        assert!(b.engine.asked.lock().map_err(|e| e.to_string())?.is_empty());
    }
    Ok(())
}

/// A right that went after the accept ends the load, and the record of that end is a refusal, not a failure.
#[tokio::test]
async fn a_load_refused_after_its_accept_is_recorded_as_denied() -> TestResult {
    for (ends, outcome) in [(Ends::Refused, "denied"), (Ends::NotRun, "failed")] {
        for mode in ["create", "preview"] {
            let b = Bench::new(Setup::of(Writes::Nothing, ends)).await?;
            b.load(mode, "t").await?.is("failed", None);
            assert_eq!(b.audited().await?, ["allowed", outcome], "{ends:?} {mode}");
        }
    }
    Ok(())
}

/// The engine's commit would be refused where a policy shapes the caller's reads, so the load is refused before it.
#[tokio::test]
async fn an_append_to_a_table_with_a_policy_is_refused_before_the_engine() -> TestResult {
    let b = with_table(Setup::of(Writes::Load, Ends::Succeeded)).await?;
    let before = b.count("operations").await?;
    b.at.policies
        .lock()
        .map_err(|e| e.to_string())?
        .push(Uuid::new_v4());
    let (status, body) = b.send(&b.body("append", "t"), Some("k2")).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(b.count("operations").await?, before);
    assert_eq!(
        b.audited().await?.last().map(String::as_str),
        Some("denied")
    );
    assert!(b.engine.asked.lock().map_err(|e| e.to_string())?.is_empty());
    Ok(())
}

/// The compute's refusal is recorded by who decides it, and not a second time as the load's.
#[tokio::test]
async fn a_compute_that_refuses_is_not_recorded_twice() -> TestResult {
    let b = Bench::new(Setup::of(Writes::Load, Ends::Succeeded)).await?;
    let mut body = b.body("preview", "t");
    body["compute"] = json!("denied");
    let (status, answer) = b.send(&body, Some("k")).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(b.count("operations").await?, 0);
    assert!(b.audited().await?.is_empty());
    Ok(())
}

/// The path, the names and the ids are data: none of these reaches the engine.
#[tokio::test]
async fn a_field_that_could_be_read_as_more_than_a_name_is_refused() -> TestResult {
    let b = Bench::new(Setup::of(Writes::Load, Ends::Succeeded)).await?;
    for (field, value) in [
        ("/source/path", "../other/file.csv"),
        ("/source/path", "/etc/passwd"),
        ("/source/path", "a/../../b.csv"),
        ("/source/volume", "file:/etc"),
        ("/source/volume", "s3://bucket/x"),
        ("/source/version", "s1'; DROP TABLE t; --"),
        ("/format/separator", "\""),
        ("/format/separator", "\\"),
        ("/target/schema", ""),
        ("/columns/0/type", "struct<a: int>"),
        ("/columns/0/type", "bigint) USING csv --"),
        ("/columns/0/name", ""),
    ] {
        let mut body = b.body("create", "t");
        body["format"]["separator"] = json!(",");
        *body.pointer_mut(field).ok_or("no field")? = json!(value);
        let key = Uuid::new_v4().to_string();
        let (status, answer) = b.send(&body, Some(&key)).await?;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{field} = {value}: {answer}"
        );
    }
    assert_eq!(b.count("operations").await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_start_ends_what_a_stop_left_open() -> TestResult {
    let stalls = || Sources {
        stalls: true,
        ..Sources::default()
    };
    let set = |writes| Setup::of(writes, Ends::Never);

    let b = Bench::new(Setup {
        files: stalls(),
        ..set(Writes::Nothing)
    })
    .await?;
    b.stopped("create", "copy", false)
        .await?
        .is("failed", STOPPED);

    let b = Bench::new(set(Writes::Nothing)).await?;
    b.stopped("create", "create_table", true)
        .await?
        .is("failed", UNKNOWN);
    assert_eq!(b.count("tables").await?, 1, "the engine may write to it");

    let b = Bench::new(Setup::of(Writes::Nothing, Ends::Waits)).await?;
    b.stopped("create", "create_table", false)
        .await?
        .is("failed", STOPPED);
    assert_eq!(b.count("tables").await?, 0, "the empty table is gone");

    let b = Bench::new(Setup::of(Writes::Nothing, Ends::Waits)).await?;
    let (status, body) = b.send(&b.body("create", "t"), Some("renamed")).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    b.reaches("create_table", false).await?;
    rename_table(&b.at.store, (b.at.caller.org_id, b.at.ws), "t")
        .await
        .map_err(|e| e.to_string())?;
    assert_eq!(b.loads.recover().await?, 1);
    b.last().await?.is("failed", STOPPED);
    assert_eq!(b.count("tables").await?, 1, "a renamed table stays");

    let b = with_table(set(Writes::Nothing)).await?;
    b.stopped("append", "append", true)
        .await?
        .is("failed", UNKNOWN);
    assert_eq!(b.count("tables").await?, 1);
    Ok(())
}

/// The load's commit was in before the stop: the next start says it succeeded.
#[tokio::test]
async fn a_start_finds_a_load_that_was_done() -> TestResult {
    let b = with_table(Setup::of(Writes::Load, Ends::Never)).await?;
    let (status, _) = b.send(&b.body("append", "t"), Some("k")).await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = b.last().await?.id.to_string();
    let mut there = false;
    for _ in 0..600 {
        let at = b.at.pointer("t").await.map_err(|e| e.to_string())?;
        there = {
            let files = b.at.memory.0.lock().map_err(|e| e.to_string())?;
            at.and_then(|at| files.get(&at).cloned())
                .is_some_and(|f| String::from_utf8_lossy(&f).contains(&id))
                && !b.engine.asked.lock().map_err(|e| e.to_string())?.is_empty()
        };
        if there {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(there, "the commit never came");
    assert_eq!(b.loads.recover().await?, 1);
    b.last().await?.is("succeeded", None);
    Ok(())
}
