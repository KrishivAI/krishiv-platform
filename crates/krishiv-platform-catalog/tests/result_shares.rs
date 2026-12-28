// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Shared results on a real Postgres and a folder store: creating one, its copy in the background, what ends it
//! while it is copied, and the sweep that closes rows and removes folders.

use std::error::Error;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{
    ApiRouter, Caller, FrameConfig, HttpError, Listener, RouteEntry, RouteTable,
};
use krishiv_platform_catalog::result_shares::files::{BackendFiles, ShareFiles, ShareFolder};
use krishiv_platform_catalog::result_shares::route::{entries, mount_result_shares};
use krishiv_platform_catalog::result_shares::source::{ShareSource, Sharer, SourcePage};
use krishiv_platform_catalog::result_shares::{COPIES, COPY_LIMIT, MAX_BYTES, ResultShares};
use krishiv_platform_catalog::table_loads::runner::Answer;
use krishiv_platform_catalog::volumes::share_sweep::{COPY_KEPT, ENDED_KEPT, PERIOD, ShareSweep};
use krishiv_platform_ext::storage::StorageError;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_store::result_shares::{EndReason, end_left, end_live, hold_workspace};
use krishiv_platform_testkit::ManualClock;
use krishiv_platform_types::clock::Clock as _;
use krishiv_platform_types::{
    ApiError, ErrorCode, PersonId, PlatformId, ResultShareId, StatementId, WorkspaceId,
};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tower::ServiceExt;
use uuid::Uuid;

#[expect(
    dead_code,
    reason = "these tests read the folder themselves (`Folder::put`, `Folder::remove`)"
)]
mod common;
mod records;

use common::{Folder, TestResult, Vol, volume};
use records::{count, records};

/// Allows everything: who may call the routes is the access crate's test.
struct Anyone;

impl AccessCheck for Anyone {
    fn check<'a>(
        &'a self,
        _: &'a Caller,
        _: &'static str,
        _: &'static str,
        _: &'static RouteEntry,
        _: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// A statement's result. Its last page waits for a permit of `gate`.
struct Pages {
    pages: Vec<(u64, usize, bool)>,
    gate: Semaphore,
    asked: AtomicUsize,
    /// Who the pages were asked for.
    askers: Mutex<Vec<Uuid>>,
    refuse: Option<ApiError>,
}

impl Pages {
    fn of(pages: &[(u64, usize, bool)]) -> Self {
        Self {
            pages: pages.to_vec(),
            gate: Semaphore::new(Semaphore::MAX_PERMITS),
            asked: AtomicUsize::new(0),
            askers: Mutex::default(),
            refuse: None,
        }
    }

    /// Two small pages, the second held until [`Pages::go`].
    fn held() -> Self {
        Self {
            gate: Semaphore::new(0),
            ..Self::of(&[(2, 10, false), (1, 10, false)])
        }
    }

    fn go(&self) {
        self.gate.add_permits(100);
    }

    /// Waits until the copy has asked for `pages` pages.
    async fn asked(&self, pages: usize) {
        while self.asked.load(Ordering::SeqCst) < pages {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// The folder's files, where each read has its bytes and then waits for a permit of `gate`.
struct SlowReads {
    files: BackendFiles<FolderBackend>,
    read: AtomicUsize,
    gate: Semaphore,
}

impl ShareFiles for SlowReads {
    fn write<'a>(
        &'a self,
        folder: &'a ShareFolder,
        page: u32,
        body: Vec<u8>,
    ) -> Answer<'a, Result<(), StorageError>> {
        self.files.write(folder, page, body)
    }

    fn read<'a>(
        &'a self,
        folder: &'a ShareFolder,
        page: u32,
    ) -> Answer<'a, Result<Vec<u8>, StorageError>> {
        Box::pin(async move {
            let stored = self.files.read(folder, page).await;
            self.read.fetch_add(1, Ordering::SeqCst);
            if let Ok(permit) = self.gate.acquire().await {
                permit.forget();
            }
            stored
        })
    }
}

impl ShareSource for Pages {
    fn ran_at(&self, _: Sharer, _: Uuid) -> Answer<'_, Result<Option<Timestamp>, HttpError>> {
        Box::pin(async move {
            match &self.refuse {
                Some(e) => Err(HttpError(e.clone())),
                None => Ok(Some(Timestamp::now())),
            }
        })
    }

    fn page(
        &self,
        sharer: Sharer,
        _: Uuid,
        token: Option<String>,
    ) -> Answer<'_, Result<SourcePage, HttpError>> {
        Box::pin(async move {
            let askers = self.askers.lock();
            askers
                .unwrap_or_else(PoisonError::into_inner)
                .push(sharer.principal);
            self.asked.fetch_add(1, Ordering::SeqCst);
            let at: usize = token.map_or(0, |t| t.parse().unwrap_or(usize::MAX));
            let last = at + 1 == self.pages.len();
            if last && let Ok(permit) = self.gate.acquire().await {
                drop(permit);
            }
            let Some(&(rows, bytes, oversized)) = self.pages.get(at) else {
                return Err(HttpError(ApiError::new(ErrorCode::NotFound, "No page.")));
            };
            Ok(SourcePage {
                body: page_of(at, bytes),
                columns: json!([{"name": "a", "type": "INT", "nullable": true}]),
                rows,
                next: (!last).then(|| (at + 1).to_string()),
                oversized,
            })
        })
    }
}

/// A workspace whose system catalog has its hidden schema, a sharer and one more member.
struct Shares {
    v: Vol,
    reader: Uuid,
    folder: Folder,
    clock: Arc<ManualClock>,
}

struct Got {
    status: StatusCode,
    location: Option<String>,
    replayed: bool,
    body: Value,
}

/// One share's row, as the tests compare it.
#[derive(Debug, sqlx::FromRow)]
struct Row {
    state: String,
    end_reason: Option<String>,
    pages: Option<i32>,
    row_count: Option<i64>,
    bytes: Option<i64>,
}

impl Row {
    fn end(&self) -> (&str, Option<&str>) {
        (&self.state, self.end_reason.as_deref())
    }
}

impl Shares {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let v = volume().await?;
        let mut tx = v.db.store.workspace(v.org, v.ws).await?;
        sqlx::query(
            "WITH c AS (INSERT INTO catalogs \
                          (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
                        VALUES ($1, $2, gen_random_uuid(), 'system', 'system', 'system', 'system', $3, $3) \
                        RETURNING id) \
             INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             SELECT $1, $2, gen_random_uuid(), id, '__workspace', '__workspace', $3, $3 FROM c",
        )
        .bind(v.org)
        .bind(v.ws)
        .bind(v.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let shares = Self {
            reader: Uuid::new_v4(),
            folder: Folder::new(),
            clock: Arc::new(ManualClock::at(Timestamp::now())),
            v,
        };
        shares.person(shares.v.person, "ana", true).await?;
        shares.person(shares.reader, "ben", true).await?;
        Ok(shares)
    }

    async fn person(&self, id: Uuid, name: &str, member: bool) -> TestResult {
        let v = &self.v;
        let mut tx = v.db.store.organization(v.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $3, $3, $4, $4)",
        )
        .bind(v.org)
        .bind(id)
        .bind(name)
        .bind(format!("{name}@example.com"))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if member {
            let mut tx = v.db.store.workspace(v.org, v.ws).await?;
            sqlx::query(
                "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
                 VALUES ($1, $2, $3, $3)",
            )
            .bind(v.org)
            .bind(v.ws)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        Ok(())
    }

    /// Runs one statement of the test's own in the workspace.
    async fn run(&self, statement: &'static str) -> TestResult {
        let mut tx = self.v.db.store.workspace(self.v.org, self.v.ws).await?;
        sqlx::query(statement).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn setting(&self, key: &str, value: &str) -> TestResult {
        let mut tx = self.v.db.store.workspace(self.v.org, self.v.ws).await?;
        sqlx::query(
            "INSERT INTO workspace_settings (org_id, workspace_id, key, value, version) \
             VALUES ($1, $2, $3, $4, 1)",
        )
        .bind(self.v.org)
        .bind(self.v.ws)
        .bind(key)
        .bind(value)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    fn backend(&self) -> Arc<FolderBackend> {
        Arc::new(FolderBackend::new(&self.folder.root))
    }

    fn app(&self, source: &Arc<Pages>) -> Result<Router, Box<dyn Error>> {
        self.app_as(source, self.v.person)
    }

    /// The routes as `principal_id` calls them.
    fn app_as(&self, source: &Arc<Pages>, principal_id: Uuid) -> Result<Router, Box<dyn Error>> {
        let files = Arc::new(BackendFiles::new(self.backend()));
        self.app_over(source, principal_id, files)
    }

    fn app_over(
        &self,
        source: &Arc<Pages>,
        principal_id: Uuid,
        files: Arc<dyn ShareFiles>,
    ) -> Result<Router, Box<dyn Error>> {
        let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
        let store = &self.v.db.store;
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Anyone))
            .idempotency(Idempotency::new(store.clone(), self.clock.clone()))
            .authenticate(Extension(Caller {
                org_id: self.v.org,
                principal_id,
            }));
        let shares = ResultShares::new(
            store.clone(),
            self.clock.clone(),
            Arc::clone(source) as Arc<dyn ShareSource>,
            files,
        );
        Ok(mount_result_shares(router, &shares)?.finish((), FrameConfig::default())?)
    }

    fn body(&self) -> Value {
        json!({
            "statement_id": StatementId::from_uuid(Uuid::from_u128(7)).to_string(),
            "title": "Orders by day",
            "people": [PersonId::from_uuid(self.reader).to_string()],
        })
    }

    async fn post(&self, app: &Router, key: &str, body: &Value) -> Result<Got, Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(self.v.ws);
        let request = Request::builder()
            .method("POST")
            .uri(format!("/api/v1/w/{ws}/result-shares"))
            .header("content-type", "application/json")
            .header("idempotency-key", key)
            .body(Body::from(body.to_string()))?;
        let response = app.clone().oneshot(request).await?;
        let header = |name: &str| {
            let value = response.headers().get(name)?;
            Some(value.to_str().ok()?.to_owned())
        };
        let (location, replayed) = (header("location"), header("idempotency-replayed").is_some());
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        Ok(Got {
            status,
            location,
            replayed,
            body: serde_json::from_slice(&bytes)?,
        })
    }

    /// Asks for `path` below the workspace's shares: its status, its `cache-control` and its body.
    async fn ask(
        &self,
        app: &Router,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<(u16, Option<String>, Value), Box<dyn Error>> {
        self.ask_in(self.v.ws, app, method, path, body).await
    }

    /// [`Shares::ask`] in the workspace `ws`.
    async fn ask_in(
        &self,
        ws: Uuid,
        app: &Router,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<(u16, Option<String>, Value), Box<dyn Error>> {
        let ws = WorkspaceId::from_uuid(ws);
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v1/w/{ws}/result-shares{path}"))
            .header("content-type", "application/json")
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))?;
        let response = app.clone().oneshot(request).await?;
        let status = response.status().as_u16();
        let cache = response.headers().get("cache-control");
        let cache = cache.and_then(|v| Some(v.to_str().ok()?.to_owned()));
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, cache, body))
    }

    /// The status of a request, for the refusals.
    async fn status(
        &self,
        app: &Router,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<u16, Box<dyn Error>> {
        Ok(self.ask(app, method, path, body).await?.0)
    }

    /// Creates a share, waits until it is ready and answers its path.
    async fn ready(&self, app: &Router, key: &str) -> Result<(Uuid, String), Box<dyn Error>> {
        let id = self.create(app, key).await?;
        assert_eq!(self.settled(id).await?.state, "ready");
        Ok((id, format!("/{}", ResultShareId::from_uuid(id))))
    }

    /// One more person: a member, and an admin of the workspace if `admin`.
    async fn another(&self, name: &str, admin: bool) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        self.person(id, name, true).await?;
        if admin {
            let mut tx = self.v.db.store.workspace(self.v.org, self.v.ws).await?;
            sqlx::query(
                "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
                 VALUES ($1, $2, $3, 'admin', $3)",
            )
            .bind(self.v.org)
            .bind(self.v.ws)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        Ok(id)
    }

    /// Creates a share and answers its id.
    async fn create(&self, app: &Router, key: &str) -> Result<Uuid, Box<dyn Error>> {
        let got = self.post(app, key, &self.body()).await?;
        assert_eq!(got.status, StatusCode::ACCEPTED, "{}", got.body);
        id_of(&got.body)
    }

    async fn row(&self, id: Uuid) -> Result<Row, Box<dyn Error>> {
        let mut tx = self.v.db.store.workspace(self.v.org, self.v.ws).await?;
        let row = sqlx::query_as(
            "SELECT state, end_reason, pages::int4 AS pages, row_count::int8 AS row_count, bytes::int8 AS bytes \
             FROM result_shares WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(row)
    }

    /// The share's row once its copy is over.
    async fn settled(&self, id: Uuid) -> Result<Row, Box<dyn Error>> {
        for _ in 0..500 {
            let row = self.row(id).await?;
            if row.state != "copying" {
                return Ok(row);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err("the copy did not end".into())
    }

    async fn count(&self, statement: &'static str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.v.db.store.workspace(self.v.org, self.v.ws).await?;
        let n = sqlx::query_scalar(statement).fetch_one(&mut *tx).await?;
        tx.rollback().await?;
        Ok(n)
    }

    /// The folder of a share in the store.
    async fn place(&self, id: Uuid) -> Result<PathBuf, Box<dyn Error>> {
        let mut tx = self.v.db.store.workspace(self.v.org, self.v.ws).await?;
        let location: String = sqlx::query_scalar(
            "SELECT v.location FROM volumes v JOIN objects o ON o.id = v.object_id \
             WHERE o.name = '__shared_results'",
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        let id = ResultShareId::from_uuid(id);
        Ok(self.folder.root.join(format!("{location}shares/{id}")))
    }

    async fn end(&self, sharer: Option<Uuid>, reason: EndReason) -> Result<u64, Box<dyn Error>> {
        let (org, ws) = (self.v.org, self.v.ws);
        let mut tx = self.v.db.store.workspace(org, ws).await?;
        hold_workspace(&mut tx, org, ws).await?;
        let ended = end_live(&mut tx, (org, ws), sharer, reason).await?;
        tx.commit().await?;
        Ok(ended)
    }
}

/// A page as a JSON object of `bytes` bytes that tells which page it is; one too small for that is no JSON.
fn page_of(at: usize, bytes: usize) -> Vec<u8> {
    let Some(filler) = bytes.checked_sub(8) else {
        return vec![b'x'; bytes];
    };
    let filler = (at + 1).to_string().repeat(filler);
    format!("{{\"p\":\"{filler}\"}}").into_bytes()
}

fn id_of(body: &Value) -> Result<Uuid, Box<dyn Error>> {
    let id = body["id"].as_str().ok_or("the share has no id")?;
    Ok(id.parse::<ResultShareId>()?.as_uuid())
}

fn files(place: &PathBuf) -> usize {
    std::fs::read_dir(place).map_or(0, |entries| entries.flatten().count())
}

#[tokio::test]
async fn a_share_is_copied_in_the_background_and_a_repeated_request_copies_once() -> TestResult {
    let s = Shares::new().await?;
    let source = Arc::new(Pages::of(&[(2, 10, false), (1, 7, false)]));
    let app = s.app(&source)?;
    let first = s.post(&app, "one", &s.body()).await?;
    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.body);
    assert_eq!(first.body["state"], "copying");
    assert_eq!(first.body["title"], "Orders by day");
    let id = id_of(&first.body)?;
    let location = first.location.ok_or("no location")?;
    assert!(
        location.ends_with(&ResultShareId::from_uuid(id).to_string()),
        "{location}"
    );

    let row = s.settled(id).await?;
    assert_eq!(row.end(), ("ready", None));
    assert_eq!(
        (row.pages, row.row_count, row.bytes),
        (Some(2), Some(3), Some(17))
    );
    let place = s.place(id).await?;
    assert_eq!(std::fs::read(place.join("page-1.json"))?, page_of(0, 10));
    assert_eq!(std::fs::read(place.join("page-2.json"))?, page_of(1, 7));
    assert_eq!(files(&place), 2);

    // The stored answer again: no second row, no second copy.
    let asked = source.asked.load(Ordering::SeqCst);
    let again = s.post(&app, "one", &s.body()).await?;
    assert!(again.replayed);
    assert_eq!(
        (again.status, id_of(&again.body)?),
        (StatusCode::ACCEPTED, id)
    );
    assert_eq!(source.asked.load(Ordering::SeqCst), asked);
    assert_eq!(s.count("SELECT count(*) FROM result_shares").await?, 1);
    let kept = records(&s.v).await?;
    assert_eq!(
        count(&kept, "result_share.create", "allowed"),
        1,
        "{kept:?}"
    );

    // The record holds ids and counts: not the title, not a column's name.
    let leaks = s
        .count("SELECT count(*) FROM audit_records a WHERE a::text LIKE '%Orders by day%'")
        .await?;
    assert_eq!(leaks, 0);
    Ok(())
}

#[tokio::test]
async fn what_may_not_be_shared_is_refused_before_a_row_is_written() -> TestResult {
    let s = Shares::new().await?;
    let app = s.app(&Arc::new(Pages::of(&[(1, 1, false)])))?;
    let outsider = Uuid::new_v4();
    s.person(outsider, "eve", false).await?;
    let mut body = s.body();
    for who in [outsider, Uuid::new_v4(), s.v.person] {
        body["people"] = json!([PersonId::from_uuid(who).to_string()]);
        let got = s.post(&app, &who.to_string(), &body).await?;
        assert_eq!(got.status, StatusCode::BAD_REQUEST, "{}", got.body);
        assert!(got.body.to_string().contains("people"), "{}", got.body);
    }

    // Another person's statement: the source says 404 and so does the route.
    let foreign = Pages {
        refuse: Some(ApiError::new(ErrorCode::NotFound, "No such statement.")),
        ..Pages::of(&[])
    };
    let got = s
        .post(&s.app(&Arc::new(foreign))?, "foreign", &s.body())
        .await?;
    assert_eq!(got.status, StatusCode::NOT_FOUND, "{}", got.body);

    s.setting("results.sharing_enabled", "false").await?;
    let got = s.post(&app, "off", &s.body()).await?;
    assert_eq!(got.status, StatusCode::CONFLICT, "{}", got.body);
    assert_eq!(s.count("SELECT count(*) FROM result_shares").await?, 0);
    let kept = records(&s.v).await?;
    assert_eq!(
        count(&kept, "result_share.create", "allowed"),
        0,
        "{kept:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_sharer_who_is_no_member_shares_nothing() -> TestResult {
    let s = Shares::new().await?;
    let app = s.app(&Arc::new(Pages::of(&[(1, 1, false)])))?;
    let mut tx = s.v.db.store.workspace(s.v.org, s.v.ws).await?;
    sqlx::query("DELETE FROM workspace_members WHERE principal_id = $1")
        .bind(s.v.person)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let got = s.post(&app, "left", &s.body()).await?;
    assert_eq!(got.status, StatusCode::FORBIDDEN, "{}", got.body);
    assert_eq!(s.count("SELECT count(*) FROM result_shares").await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_result_over_a_limit_is_never_cut_short() -> TestResult {
    let s = Shares::new().await?;
    s.setting("results.download_max_rows", "5").await?;
    let over = usize::try_from(MAX_BYTES)? / 2 + 1;
    for (key, pages) in [
        ("rows", vec![(3, 1, false), (3, 1, false)]),
        ("one-row", vec![(1, 1, true)]),
        ("bytes", vec![(1, over, false), (1, over, false)]),
    ] {
        let app = s.app(&Arc::new(Pages::of(&pages)))?;
        let id = s.create(&app, key).await?;
        let row = s.settled(id).await?;
        assert_eq!(row.end(), ("failed", Some("too_large")), "{key}");
    }
    let app = s.app(&Arc::new(Pages::of(&[(3, 1, false), (2, 1, false)])))?;
    let id = s.create(&app, "at-the-limit").await?;
    assert_eq!(s.settled(id).await?.end(), ("ready", None));
    Ok(())
}

#[tokio::test]
async fn what_ends_during_the_copy_never_becomes_ready() -> TestResult {
    // Ended by the switch or the deactivation itself, while the copy still runs.
    for reason in [EndReason::SwitchedOff, EndReason::SharerGone] {
        let s = Shares::new().await?;
        let source = Arc::new(Pages::held());
        let id = s.create(&s.app(&source)?, "k").await?;
        let sharer = matches!(reason, EndReason::SharerGone).then_some(s.v.person);
        assert_eq!(s.end(sharer, reason).await?, 1);
        source.go();
        // The copy finishes after the row has ended and leaves it as it is.
        source.asked(2).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(s.row(id).await?.end(), ("ended", Some(reason.word())));
    }

    // Not ended by anyone: opening it checks everything again.
    for (change, reason) in [
        (
            "INSERT INTO workspace_settings (org_id, workspace_id, key, value, version) \
             SELECT org_id, id, 'results.sharing_enabled', 'false', 1 FROM workspaces",
            "switched_off",
        ),
        (
            "DELETE FROM workspace_members WHERE principal_id IN (SELECT id FROM principals WHERE name = 'ana')",
            "sharer_gone",
        ),
        (
            "DELETE FROM workspace_members WHERE principal_id IN (SELECT id FROM principals WHERE name = 'ben')",
            "nobody_left",
        ),
    ] {
        let s = Shares::new().await?;
        let source = Arc::new(Pages::held());
        let id = s.create(&s.app(&source)?, "k").await?;
        s.run(change).await?;
        source.go();
        assert_eq!(s.settled(id).await?.end(), ("ended", Some(reason)));
    }
    Ok(())
}

#[tokio::test]
async fn a_copy_too_many_is_refused_before_its_row() -> TestResult {
    let s = Shares::new().await?;
    let source = Arc::new(Pages::held());
    let app = s.app(&source)?;
    let mut ids = Vec::new();
    for n in 0..COPIES {
        ids.push(s.create(&app, &n.to_string()).await?);
    }
    let got = s.post(&app, "more", &s.body()).await?;
    assert_eq!(got.status, StatusCode::SERVICE_UNAVAILABLE, "{}", got.body);
    let rows = s.count("SELECT count(*) FROM result_shares").await?;
    assert_eq!(usize::try_from(rows)?, ids.len());
    source.go();
    for id in ids {
        assert_eq!(s.settled(id).await?.end(), ("ready", None));
    }
    Ok(())
}

#[tokio::test]
async fn the_sweep_closes_rows_and_removes_the_folders_of_ended_shares() -> TestResult {
    let s = Shares::new().await?;
    let app = s.app(&Arc::new(Pages::of(&[(1, 4, false)])))?;
    let (kept, ended) = (
        s.create(&app, "kept").await?,
        s.create(&app, "ended").await?,
    );
    assert_eq!(s.settled(kept).await?.end(), ("ready", None));
    assert_eq!(s.settled(ended).await?.end(), ("ready", None));
    let held = Arc::new(Pages::held());
    let stuck = s.create(&s.app(&held)?, "stuck").await?;
    let mut tx = s.v.db.store.workspace(s.v.org, s.v.ws).await?;
    sqlx::query(
        "UPDATE result_shares SET state = 'ended', end_reason = 'ended', ended_at = now() WHERE id = $1",
    )
    .bind(ended)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    // A folder without a row, as an insert that was rolled back would leave it.
    let orphan = s.place(Uuid::new_v4()).await?;
    std::fs::create_dir_all(&orphan)?;
    std::fs::write(orphan.join("page-1.json"), b"x")?;

    let store = s.v.db.store.clone();
    let sweep = ShareSweep::new(store, s.clock.clone(), s.backend(), Uuid::new_v4());
    sweep.start().await?;
    let pass = sweep.pass().await?;
    assert!(
        !pass.standby && !pass.lost && pass.unswept.is_empty(),
        "{pass:?}"
    );
    assert_eq!((pass.interrupted, pass.expired, pass.removed), (0, 0, 2));
    assert_eq!(files(&s.place(kept).await?), 1);
    assert_eq!(files(&s.place(ended).await?), 0);
    assert_eq!(files(&orphan), 0);
    assert!(sweep.pass().await?.standby);

    // The copy that never finished is closed, and stays closed when it goes on.
    s.clock.advance(COPY_KEPT + PERIOD);
    assert_eq!(sweep.pass().await?.interrupted, 1);
    held.go();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.row(stuck).await?.end(), ("failed", Some("interrupted")));

    // Its time is over: the row ends, its folder goes; much later the rows go too.
    s.clock.advance(SignedDuration::from_hours(8 * 24));
    let pass = sweep.pass().await?;
    assert_eq!(pass.expired, 1, "{pass:?}");
    assert_eq!(s.row(kept).await?.end(), ("ended", Some("expired")));
    assert_eq!(files(&s.place(kept).await?), 0);
    s.clock.advance(ENDED_KEPT + PERIOD);
    let pass = sweep.pass().await?;
    assert_eq!(pass.deleted, 3, "{pass:?}");
    assert_eq!(s.count("SELECT count(*) FROM result_shares").await?, 0);
    assert_eq!(
        s.count("SELECT count(*) FROM result_share_people").await?,
        0
    );
    Ok(())
}

/// The paths of a list's shares, in its order.
fn listed(body: &Value) -> Vec<String> {
    let items = body["items"].as_array().cloned().unwrap_or_default();
    items
        .iter()
        .filter_map(|item| Some(format!("/{}", item["id"].as_str()?)))
        .collect()
}

#[tokio::test]
async fn each_list_shows_only_its_own_shares() -> TestResult {
    let s = Shares::new().await?;
    let source = Arc::new(Pages::of(&[(1, 10, false)]));
    let (ana, ben) = (s.app(&source)?, s.app_as(&source, s.reader)?);
    let admin = s.app_as(&source, s.another("cem", true).await?)?;
    let (_, first) = s.ready(&ana, "1").await?;
    s.clock.advance(SignedDuration::from_secs(1));
    let (_, second) = s.ready(&ana, "2").await?;
    s.clock.advance(SignedDuration::from_secs(1));
    let (_, third) = s.ready(&ana, "3").await?;
    assert_eq!(s.status(&ana, "DELETE", &second, None).await?, 204);

    // The reader sees what can be read now, the sharer also what has ended.
    let (status, _, body) = s.ask(&ben, "GET", "?direction=with_me", None).await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(listed(&body), [third.clone(), first.clone()]);
    assert_eq!(body["sharing_enabled"], true);
    let (_, _, body) = s.ask(&ana, "GET", "?direction=by_me", None).await?;
    assert_eq!(
        listed(&body),
        [third.clone(), second.clone(), first.clone()]
    );
    assert_eq!(body["items"][1]["state"], "ended");
    for (app, direction) in [(&ana, "with_me"), (&ben, "by_me"), (&admin, "with_me")] {
        let path = format!("?direction={direction}");
        let (_, _, body) = s.ask(app, "GET", &path, None).await?;
        assert!(listed(&body).is_empty(), "{direction}: {body}");
    }

    // Only an admin sees them all, page by page.
    assert_eq!(s.status(&ana, "GET", "?direction=all", None).await?, 403);
    let (_, _, page) = s
        .ask(&admin, "GET", "?direction=all&page_size=2", None)
        .await?;
    assert_eq!(listed(&page), [third, second]);
    let token = page["next_page_token"].as_str().ok_or("no next page")?;
    let path = format!("?direction=all&page_size=2&page_token={token}");
    let (_, _, page) = s.ask(&admin, "GET", &path, None).await?;
    assert_eq!(listed(&page), [first]);
    assert_eq!(page["next_page_token"], Value::Null);

    // Past its end a share is no longer one the reader can open.
    s.clock.advance(SignedDuration::from_hours(24 * 8));
    let (_, _, body) = s.ask(&ben, "GET", "?direction=with_me", None).await?;
    assert!(listed(&body).is_empty(), "{body}");
    Ok(())
}

#[tokio::test]
async fn an_admin_sees_a_share_but_not_its_columns_or_rows() -> TestResult {
    let s = Shares::new().await?;
    let source = Arc::new(Pages::of(&[(1, 10, false)]));
    let ana = s.app(&source)?;
    let ben = s.app_as(&source, s.reader)?;
    let admin = s.app_as(&source, s.another("cem", true).await?)?;
    let stranger = s.app_as(&source, s.another("dee", false).await?)?;
    let (_, share) = s.ready(&ana, "k").await?;

    for app in [&ana, &ben] {
        let (status, _, body) = s.ask(app, "GET", &share, None).await?;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["columns"][0]["name"], "a");
    }
    let (status, _, body) = s.ask(&admin, "GET", &share, None).await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["columns"], Value::Null);
    assert_eq!(s.status(&stranger, "GET", &share, None).await?, 404);

    // The rows are for the people of the share. Everyone else gets what an unknown share gets, and is recorded.
    let rows = format!("{share}/rows?page=1");
    let unknown = format!("/{}/rows?page=1", ResultShareId::from_uuid(Uuid::new_v4()));
    for (app, path) in [(&admin, &rows), (&stranger, &rows), (&ben, &unknown)] {
        assert_eq!(s.status(app, "GET", path, None).await?, 404);
    }
    let kept = records(&s.v).await?;
    assert_eq!(count(&kept, "result_share.read", "denied"), 3);
    assert_eq!(count(&kept, "result_share.read", "allowed"), 0);
    Ok(())
}

#[tokio::test]
async fn each_page_of_rows_is_sent_as_stored_and_recorded() -> TestResult {
    let s = Shares::new().await?;
    let source = Arc::new(Pages::of(&[(2, 10, false), (1, 10, false)]));
    let ana = s.app(&source)?;
    let ben = s.app_as(&source, s.reader)?;
    let (_, share) = s.ready(&ana, "k").await?;

    let (status, cache, body) = s.ask(&ben, "GET", &format!("{share}/rows"), None).await?;
    assert_eq!(
        (status, cache.as_deref()),
        (200, Some("no-store")),
        "{body}"
    );
    assert_eq!(body, json!({"p": "11", "next_page_token": "2"}));
    let (status, _, body) = s
        .ask(&ana, "GET", &format!("{share}/rows?page=2"), None)
        .await?;
    assert_eq!((status, body), (200, json!({"p": "22"})));
    for page in ["0", "3", "x"] {
        let path = format!("{share}/rows?page={page}");
        assert_eq!(s.status(&ben, "GET", &path, None).await?, 400, "{page}");
    }
    let kept = records(&s.v).await?;
    assert_eq!(count(&kept, "result_share.read", "allowed"), 2);
    Ok(())
}

#[tokio::test]
async fn an_ended_share_answers_gone_whatever_ended_it() -> TestResult {
    for (change, why) in [
        (
            "UPDATE result_shares SET state = 'ended', end_reason = 'ended', ended_at = now()",
            "ended",
        ),
        (
            "UPDATE result_shares SET created_at = now() - interval '2 hours', ends_at = now() - interval '1 hour'",
            "past its end",
        ),
        (
            "INSERT INTO workspace_settings (org_id, workspace_id, key, value, version) \
             SELECT org_id, id, 'results.sharing_enabled', 'false', 1 FROM workspaces",
            "switched off",
        ),
        (
            "DELETE FROM workspace_members WHERE principal_id IN (SELECT id FROM principals WHERE name = 'ana')",
            "the sharer left",
        ),
    ] {
        let s = Shares::new().await?;
        let source = Arc::new(Pages::of(&[(1, 10, false)]));
        let ana = s.app(&source)?;
        let ben = s.app_as(&source, s.reader)?;
        let (_, share) = s.ready(&ana, "k").await?;
        let rows = format!("{share}/rows");
        assert_eq!(s.status(&ben, "GET", &rows, None).await?, 200, "{why}");
        s.run(change).await?;
        let (status, _, body) = s.ask(&ben, "GET", &rows, None).await?;
        assert_eq!(status, 410, "{why}: {body}");
        assert!(
            body.to_string().contains("KRISHIV_RESULT_SHARE_ENDED"),
            "{why}: {body}"
        );
        let kept = records(&s.v).await?;
        assert_eq!(count(&kept, "result_share.read", "allowed"), 1, "{why}");
    }

    // A reader who left the workspace is a stranger.
    let s = Shares::new().await?;
    let source = Arc::new(Pages::of(&[(1, 10, false)]));
    let (_, share) = s.ready(&s.app(&source)?, "k").await?;
    s.run("DELETE FROM workspace_members WHERE principal_id IN (SELECT id FROM principals WHERE name = 'ben')")
        .await?;
    let ben = s.app_as(&source, s.reader)?;
    assert_eq!(
        s.status(&ben, "GET", &format!("{share}/rows"), None)
            .await?,
        404
    );
    Ok(())
}

/// The rows stay refused when the person who left is a member again: 410 to who still is on the share, 404 to a
/// reader who was taken off it. The removals themselves are the identity crate's route tests.
#[tokio::test]
async fn coming_back_to_the_workspace_opens_no_share_of_before() -> TestResult {
    for (leaves, reason, sharer_gets, reader_gets) in [
        ("ana", EndReason::SharerGone, 410, 410),
        ("ben", EndReason::NobodyLeft, 410, 404),
    ] {
        let s = Shares::new().await?;
        let source = Arc::new(Pages::of(&[(1, 10, false)]));
        let ana = s.app(&source)?;
        let ben = s.app_as(&source, s.reader)?;
        let (id, share) = s.ready(&ana, "k").await?;
        let rows = format!("{share}/rows");
        assert_eq!(s.status(&ben, "GET", &rows, None).await?, 200, "{leaves}");

        let (org, ws) = (s.v.org, s.v.ws);
        let who = if leaves == "ana" {
            s.v.person
        } else {
            s.reader
        };
        let mut tx = s.v.db.store.workspace(org, ws).await?;
        hold_workspace(&mut tx, org, ws).await?;
        sqlx::query("DELETE FROM workspace_members WHERE principal_id = $1")
            .bind(who)
            .execute(&mut *tx)
            .await?;
        end_left(&mut tx, (org, ws), None).await?;
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
             VALUES ($1, $2, $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(who)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        assert_eq!(s.row(id).await?.end(), ("ended", Some(reason.word())));
        assert_eq!(s.status(&ana, "GET", &rows, None).await?, sharer_gets);
        assert_eq!(s.status(&ben, "GET", &rows, None).await?, reader_gets);
    }
    Ok(())
}

#[tokio::test]
async fn the_sharer_changes_who_reads_and_when_it_ends() -> TestResult {
    let s = Shares::new().await?;
    let source = Arc::new(Pages::of(&[(1, 10, false)]));
    let cem = s.another("cem", true).await?;
    let ana = s.app(&source)?;
    let (ben, admin) = (s.app_as(&source, s.reader)?, s.app_as(&source, cem)?);
    let (id, share) = s.ready(&ana, "k").await?;
    let rows = format!("{share}/rows");
    let people = |ids: &[Uuid]| {
        let ids: Vec<String> = ids
            .iter()
            .map(|id| PersonId::from_uuid(*id).to_string())
            .collect();
        Some(json!({ "people": ids }))
    };

    // Being an admin is not enough to read or to change.
    assert_eq!(s.status(&admin, "GET", &rows, None).await?, 404);
    for app in [&ben, &admin] {
        assert_eq!(s.status(app, "PATCH", &share, people(&[cem])).await?, 403);
    }
    assert_eq!(s.status(&ana, "PATCH", &share, Some(json!({}))).await?, 200);
    assert_eq!(s.status(&ana, "PATCH", &share, people(&[cem])).await?, 200);
    assert_eq!(s.status(&admin, "GET", &rows, None).await?, 200);
    assert_eq!(s.status(&ben, "GET", &rows, None).await?, 404);

    // What is refused changes nothing.
    let now = s.clock.now();
    for ends_at in [now, now + SignedDuration::from_hours(24 * 31)] {
        let body = json!({"ends_at": ends_at.to_string(), "people": [PersonId::from_uuid(s.reader).to_string()]});
        assert_eq!(
            s.status(&ana, "PATCH", &share, Some(body)).await?,
            400,
            "{ends_at}"
        );
    }
    for unknown in [Uuid::new_v4(), s.v.person] {
        assert_eq!(
            s.status(&ana, "PATCH", &share, people(&[unknown])).await?,
            400
        );
    }
    assert_eq!(s.status(&ben, "GET", &rows, None).await?, 404);
    let later = now + SignedDuration::from_hours(24 * 20);
    let body = json!({"ends_at": later.to_string()});
    let (status, _, body) = s.ask(&ana, "PATCH", &share, Some(body)).await?;
    assert_eq!(status, 200, "{body}");
    let ends_at: Timestamp = body["ends_at"].as_str().ok_or("no end")?.parse()?;
    assert_eq!(ends_at.as_second(), later.as_second());

    // Without its last person the share ends.
    let (status, _, body) = s.ask(&ana, "PATCH", &share, people(&[])).await?;
    assert_eq!((status, &body["state"]), (200, &json!("ended")), "{body}");
    assert_eq!(s.row(id).await?.end(), ("ended", Some("nobody_left")));
    assert_eq!(s.status(&ana, "PATCH", &share, people(&[cem])).await?, 410);
    assert_eq!(s.status(&admin, "GET", &rows, None).await?, 404);
    let kept = records(&s.v).await?;
    assert_eq!(count(&kept, "result_share.update", "allowed"), 4);
    Ok(())
}

#[tokio::test]
async fn a_share_is_absent_from_another_workspace() -> TestResult {
    let s = Shares::new().await?;
    let ana = s.app(&Arc::new(Pages::of(&[(1, 10, false)])))?;
    let (_, share) = s.ready(&ana, "k").await?;
    let other = Uuid::new_v4();
    let mut tx = s.v.db.store.organization(s.v.org).await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(other.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, 'Other', 'other', $3, 'local', 'active')",
    )
    .bind(s.v.org)
    .bind(other)
    .bind(other.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let rows = format!("{share}/rows");
    for (method, path) in [
        ("GET", &share),
        ("GET", &rows),
        ("PATCH", &share),
        ("DELETE", &share),
    ] {
        let body = (method == "PATCH").then(|| json!({"people": []}));
        let (status, _, body) = s.ask_in(other, &ana, method, path, body).await?;
        assert_eq!(status, 404, "{method} {path}: {body}");
    }
    for direction in ["by_me", "with_me"] {
        let path = format!("?direction={direction}");
        let (status, _, body) = s.ask_in(other, &ana, "GET", &path, None).await?;
        assert_eq!(status, 200, "{direction}: {body}");
        assert!(listed(&body).is_empty(), "{direction}: {body}");
    }
    assert_eq!(s.status(&ana, "GET", &rows, None).await?, 200);
    Ok(())
}

#[tokio::test]
async fn the_sharer_or_an_admin_ends_a_share_once() -> TestResult {
    let s = Shares::new().await?;
    let source = Arc::new(Pages::of(&[(1, 10, false)]));
    let ana = s.app(&source)?;
    let ben = s.app_as(&source, s.reader)?;
    let admin = s.app_as(&source, s.another("cem", true).await?)?;
    let stranger = s.app_as(&source, s.another("dee", false).await?)?;
    for (app, key) in [(&ana, "1"), (&admin, "2")] {
        let (id, share) = s.ready(&ana, key).await?;
        assert_eq!(s.status(&stranger, "DELETE", &share, None).await?, 404);
        assert_eq!(s.status(&ben, "DELETE", &share, None).await?, 403);
        assert_eq!(
            s.status(&ben, "GET", &format!("{share}/rows"), None)
                .await?,
            200
        );
        assert_eq!(s.status(app, "DELETE", &share, None).await?, 204);
        assert_eq!(s.row(id).await?.end(), ("ended", Some("ended")));
        assert_eq!(s.status(app, "DELETE", &share, None).await?, 410);
        assert_eq!(
            s.status(&ben, "GET", &format!("{share}/rows"), None)
                .await?,
            410
        );
    }
    let kept = records(&s.v).await?;
    assert_eq!(count(&kept, "result_share.end", "allowed"), 2);
    Ok(())
}

/// Waits until a session of the database waits for a lock.
async fn someone_waits(s: &Shares) -> TestResult {
    for _ in 0..500 {
        let waiting = "SELECT count(*) FROM pg_locks l JOIN pg_database d ON d.datname = current_database() \
                       WHERE NOT l.granted AND (l.database IS NULL OR l.database = d.oid)";
        if s.count(waiting).await? > 0 {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err("nothing waited for a lock".into())
}

#[tokio::test]
async fn a_switch_off_and_an_opening_at_once_leave_the_share_ended_in_either_order() -> TestResult {
    let (s, source) = (Shares::new().await?, Arc::new(Pages::held()));
    let (org, ws) = (s.v.org, s.v.ws);
    let app = s.app(&source)?;

    // The switch-off is first: the opening waits for it and finds the share ended.
    let id = s.create(&app, "first").await?;
    source.asked(2).await;
    let mut off = s.v.db.store.workspace(org, ws).await?;
    hold_workspace(&mut off, org, ws).await?;
    source.gate.add_permits(1);
    someone_waits(&s).await?;
    assert_eq!(
        end_live(&mut off, (org, ws), None, EndReason::SwitchedOff).await?,
        1
    );
    off.commit().await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.row(id).await?.end(), ("ended", Some("switched_off")));

    // The opening is first: the switch-off waits for it and ends what it opened.
    let (s, source) = (Shares::new().await?, Arc::new(Pages::held()));
    let (org, ws) = (s.v.org, s.v.ws);
    let id = s.create(&s.app(&source)?, "second").await?;
    source.asked(2).await;
    let mut row = s.v.db.store.workspace(org, ws).await?;
    sqlx::query("SELECT 1 FROM result_shares WHERE id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *row)
        .await?;
    source.go();
    // It holds the workspace now and waits for the row.
    someone_waits(&s).await?;
    let (ended, freed) = tokio::join!(s.end(None, EndReason::SwitchedOff), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        row.commit().await
    });
    freed?;
    assert_eq!(ended?, 1);
    assert_eq!(s.row(id).await?.end(), ("ended", Some("switched_off")));
    // It was opened before it ended.
    assert_eq!(s.row(id).await?.pages, Some(2));
    Ok(())
}

#[tokio::test]
async fn a_share_that_ends_while_its_page_is_read_sends_nothing() -> TestResult {
    let s = Shares::new().await?;
    let source = Arc::new(Pages::of(&[(1, 10, false)]));
    let (_, share) = s.ready(&s.app(&source)?, "k").await?;
    let slow = Arc::new(SlowReads {
        files: BackendFiles::new(s.backend()),
        read: AtomicUsize::new(0),
        gate: Semaphore::new(0),
    });
    let files = Arc::clone(&slow) as Arc<dyn ShareFiles>;
    let ben = s.app_over(&source, s.reader, files)?;
    let path = format!("{share}/rows");
    let (got, ended) = tokio::join!(s.ask(&ben, "GET", &path, None), async {
        while slow.read.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let ended = s.end(None, EndReason::SwitchedOff).await;
        slow.gate.add_permits(1);
        ended
    });
    assert_eq!(ended?, 1);
    let (status, _, body) = got?;
    assert_eq!(status, 410, "{body}");
    assert!(body.get("p").is_none(), "{body}");
    let kept = records(&s.v).await?;
    assert_eq!(count(&kept, "result_share.read", "allowed"), 0);
    Ok(())
}

#[tokio::test]
async fn a_copy_past_its_time_writes_nothing_more() -> TestResult {
    let s = Shares::new().await?;
    let source = Arc::new(Pages::held());
    let id = s.create(&s.app(&source)?, "k").await?;
    source.asked(2).await;
    tokio::time::pause();
    tokio::time::advance(COPY_LIMIT + Duration::from_secs(1)).await;
    tokio::time::resume();
    assert_eq!(s.settled(id).await?.end(), ("failed", Some("timed_out")));
    source.go();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let place = s.place(id).await?;
    assert_eq!(files(&place), 1);

    let store = s.v.db.store.clone();
    let sweep = ShareSweep::new(store, s.clock.clone(), s.backend(), Uuid::new_v4());
    sweep.start().await?;
    assert_eq!(sweep.pass().await?.removed, 1);
    assert_eq!(files(&place), 0);
    Ok(())
}

#[tokio::test]
async fn the_people_read_the_rows_the_sharer_saw() -> TestResult {
    // The admin could see more of the table than the sharer: they get the stored pages, and nothing runs as them.
    let s = Shares::new().await?;
    let source = Arc::new(Pages::of(&[(1, 10, false)]));
    let admin = s.another("cy", true).await?;
    let mut body = s.body();
    body["people"] = json!([PersonId::from_uuid(admin).to_string()]);
    let got = s.post(&s.app(&source)?, "k", &body).await?;
    let id = id_of(&got.body)?;
    assert_eq!(s.settled(id).await?.end(), ("ready", None));
    let path = format!("/{}/rows", ResultShareId::from_uuid(id));
    let (status, _, page) = s
        .ask(&s.app_as(&source, admin)?, "GET", &path, None)
        .await?;
    assert_eq!((status, page), (200, json!({"p": "11"})));
    let askers = source.askers.lock().map_err(|e| e.to_string())?.clone();
    assert_eq!(askers, [s.v.person]);
    Ok(())
}

#[tokio::test]
async fn openings_deactivations_and_grants_at_once_do_not_block_each_other() -> TestResult {
    const NEXT_VERSION: &str = "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) \
         SELECT org_id, id, 1 FROM workspaces \
         ON CONFLICT (org_id, workspace_id) \
         DO UPDATE SET version = workspace_permission_versions.version + 1";
    let s = Shares::new().await?;
    let (org, ws) = (s.v.org, s.v.ws);
    for round in 0..10 {
        let source = Arc::new(Pages::held());
        let id = s.create(&s.app(&source)?, &round.to_string()).await?;
        source.asked(2).await;
        // The workspace, then the version, then the shares: the order of a deactivation.
        let deactivation = async {
            let mut tx = s.v.db.store.workspace(org, ws).await?;
            hold_workspace(&mut tx, org, ws).await?;
            sqlx::query(NEXT_VERSION).execute(&mut *tx).await?;
            end_live(&mut tx, (org, ws), Some(s.v.person), EndReason::SharerGone).await?;
            tx.commit().await?;
            TestResult::Ok(())
        };
        // The version, then a row that refers to the workspace: a change of the catalog.
        let change = async {
            let mut tx = s.v.db.store.workspace(org, ws).await?;
            sqlx::query(NEXT_VERSION).execute(&mut *tx).await?;
            sqlx::query(
                "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
                 SELECT org_id, workspace_id, gen_random_uuid(), id, $1, $1, owner_id, owner_id \
                 FROM catalogs WHERE kind = 'system'",
            )
            .bind(format!("s{round}"))
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            TestResult::Ok(())
        };
        source.go();
        let (deactivated, changed) = tokio::join!(deactivation, change);
        deactivated?;
        changed?;
        assert_eq!(s.settled(id).await?.end(), ("ended", Some("sharer_gone")));
    }
    Ok(())
}
