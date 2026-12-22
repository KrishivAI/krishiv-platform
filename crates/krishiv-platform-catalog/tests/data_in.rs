// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The "Data in" journey: upload a file to a volume, create a table from it, register an
//! external Postgres and query it in place, define a metric view. One test per step. The volume steps run
//! through the mounted routes and the background passes of `serve`, as a client and the server would, on a folder
//! store that also hands out part URLs ([`Handing`]); MinIO's side of an upload is in `upload_routes.rs`. A step whose
//! part is not built is ignored, and fails with what is missing when it is run.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_catalog::volumes::api::{
    DeleteAnswer, FileEntry, FileList, FileVersionList, MoveAnswer, UploadAnswer, UploadPartUrl,
};
use krishiv_platform_catalog::volumes::copy_loop::CopyLoop;
use krishiv_platform_catalog::volumes::copy_mark::CopyKeys;
use krishiv_platform_catalog::volumes::route::{Files, entries, mount_files};
use krishiv_platform_catalog::volumes::staging_sweep::StagingSweep;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext::storage::{
    Copied, CopyRequest, KeyGrant, KeyMode, KeyRequest, ObjectEntry, ObjectStat, PartSpec, PartUrl,
    Prefix, StorageBackend, StorageError, StoredPart, UploadedPart, checksum,
};
use krishiv_platform_store::clock::SystemClock;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, VolumeId, WorkspaceId};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::task::JoinSet;
use tower::ServiceExt;
use uuid::Uuid;

#[expect(
    dead_code,
    reason = "the journey puts bytes in the store by its part URLs only (`Folder::put`, `Folder::remove`)"
)]
mod common;
#[path = "common/holds.rs"]
mod holds;

use common::{Folder, TestResult, Vol, volume};

fn not_built(what: &str) -> TestResult {
    Err(format!("T5 not built yet: {what}").into())
}

/// What a part URL stands for.
#[derive(Clone)]
struct Slot {
    request: KeyRequest,
    key: Prefix,
    upload_id: String,
    part: PartSpec,
}

/// A folder store that hands out part URLs, which a bare folder cannot, and takes a part by its URL alone.
struct Handing {
    folder: FolderBackend,
    slots: Mutex<BTreeMap<String, Slot>>,
}

impl Handing {
    /// The client's `PUT` of a part; its `ETag`. Like a store, it refuses bytes the URL was not signed for.
    async fn put(&self, to: &UploadPartUrl, body: &[u8]) -> Result<String, Box<dyn Error>> {
        let slot = {
            let slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            slots.get(&to.url).cloned().ok_or("no such URL")?
        };
        let Slot {
            request,
            key,
            upload_id,
            part,
        } = slot;
        if (part.size, part.checksum_sha256)
            != (u64::try_from(body.len())?, checksum::full_sha256(body))
        {
            return Err("the URL was signed for other bytes".into());
        }
        let stored = self
            .folder
            .put_part(&request, &key, &upload_id, part.number, body.to_vec())
            .await?;
        Ok(stored.etag)
    }
}

impl StorageBackend for Handing {
    fn key_mode(&self) -> KeyMode {
        self.folder.key_mode()
    }
    async fn cut_key(&self, request: &KeyRequest) -> Result<KeyGrant, StorageError> {
        self.folder.cut_key(request).await
    }
    async fn list(&self, prefix: &Prefix) -> Result<Vec<ObjectEntry>, StorageError> {
        self.folder.list(prefix).await
    }
    async fn read(&self, key: &Prefix, max: u64) -> Result<Vec<u8>, StorageError> {
        self.folder.read(key, max).await
    }
    async fn stat(&self, key: &Prefix) -> Result<Option<ObjectStat>, StorageError> {
        self.folder.stat(key).await
    }
    async fn sha256(&self, key: &Prefix, max: u64) -> Result<[u8; 32], StorageError> {
        self.folder.sha256(key, max).await
    }

    async fn read_range(
        &self,
        key: &Prefix,
        etag: &str,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, StorageError> {
        self.folder.read_range(key, etag, offset, len).await
    }
    fn etag_is_content_sha256(&self) -> bool {
        self.folder.etag_is_content_sha256()
    }
    async fn put_new(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        body: Vec<u8>,
    ) -> Result<(), StorageError> {
        self.folder.put_new(request, key, body).await
    }
    async fn delete(&self, key: &Prefix) -> Result<(), StorageError> {
        self.folder.delete(key).await
    }
    async fn copy_with(&self, request: &CopyRequest) -> Result<Copied, StorageError> {
        self.folder.copy_with(request).await
    }
    async fn start_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
    ) -> Result<String, StorageError> {
        self.folder.start_upload(request, key).await
    }
    async fn part_url(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        part: &PartSpec,
        _expires_secs: u32,
    ) -> Result<PartUrl, StorageError> {
        let url = format!("https://store.test/{upload_id}/{}", part.number);
        let slot = Slot {
            request: request.clone(),
            key: key.clone(),
            upload_id: upload_id.to_owned(),
            part: part.clone(),
        };
        self.slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(url.clone(), slot);
        Ok(PartUrl {
            url,
            headers: Vec::new(),
        })
    }
    async fn put_part(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        part: u16,
        body: Vec<u8>,
    ) -> Result<UploadedPart, StorageError> {
        self.folder
            .put_part(request, key, upload_id, part, body)
            .await
    }
    async fn list_parts(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<Vec<StoredPart>, StorageError> {
        self.folder.list_parts(request, key, upload_id).await
    }
    async fn complete_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        parts: &[UploadedPart],
    ) -> Result<(), StorageError> {
        self.folder
            .complete_upload(request, key, upload_id, parts)
            .await
    }
    async fn abort_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<(), StorageError> {
        self.folder.abort_upload(request, key, upload_id).await
    }
}

/// Allows `read` and `write` on a volume and nothing else.
struct Member;

impl AccessCheck for Member {
    fn check<'a>(
        &'a self,
        _: &'a Caller,
        verb: &'static str,
        kind: &'static str,
        _: &'static RouteEntry,
        _: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async move {
            if matches!(verb, "read" | "write") && kind == "volume" {
                Ok(())
            } else {
                Err(ApiError::new(ErrorCode::PermissionDenied, "No."))
            }
        })
    }
}

/// A member with a volume, the platform's routes over it and its store.
struct Journey {
    v: Vol,
    /// The volume's folder under the store's root.
    location: String,
    disk: Folder,
    store: Arc<Handing>,
    app: Router,
}

impl Journey {
    async fn begin() -> Result<Self, Box<dyn Error>> {
        let (v, disk) = (volume().await?, Folder::new());
        // A staging key is one only at a real layout.
        let location = format!("o/{}/w/{}/v/{}/", v.org, v.ws, v.volume);
        let mut tx = v.db.store.workspace(v.org, v.ws).await?;
        sqlx::query("UPDATE volumes SET location = $1 WHERE object_id = $2")
            .bind(&location)
            .bind(v.volume)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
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
        let store = Arc::new(Handing {
            folder: disk.backend.clone(),
            slots: Mutex::default(),
        });
        let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Member))
            .idempotency(Idempotency::new(v.db.store.clone(), Arc::new(SystemClock)))
            .authenticate(Extension(Caller {
                org_id: v.org,
                principal_id: v.person,
            }));
        let files = Files::new(
            v.db.store.clone(),
            Arc::clone(&store),
            Arc::new(holds::HoldsAll),
        );
        let app = mount_files(router, &files)?.finish((), FrameConfig::default())?;
        Ok(Self {
            v,
            location,
            disk,
            store,
            app,
        })
    }

    fn client(&self) -> Client {
        Client {
            app: self.app.clone(),
            store: Arc::clone(&self.store),
            volume: format!(
                "/api/v1/w/{}/volumes/{}",
                WorkspaceId::from_uuid(self.v.ws),
                VolumeId::from_uuid(self.v.volume)
            ),
        }
    }

    /// One pass of `serve`'s copy worker, then one of its staging sweep.
    async fn housekeeping(&self) -> TestResult {
        let (db, clock) = (&self.v.db.store, Arc::new(SystemClock));
        let keys = Arc::new(CopyKeys::new(b"region-copy-key".to_vec(), None)?);
        let holder = Uuid::new_v4();
        let mut copies = CopyLoop::new(
            db.clone(),
            clock.clone(),
            Arc::clone(&self.store),
            keys,
            holder,
        );
        copies.start().await?;
        let pass = copies.pass().await?;
        if pass.standby || pass.lost || pass.more || !pass.failed.is_empty() {
            return Err(format!("{pass:?}").into());
        }
        let sweep = StagingSweep::new(db.clone(), clock, Arc::clone(&self.store), holder);
        sweep.start().await?;
        let pass = sweep.pass().await?;
        if pass.lost || !pass.unswept.is_empty() {
            return Err(format!("{pass:?}").into());
        }
        Ok(())
    }

    /// Every file the store holds for the volume, its staging and versions folders too: path and bytes.
    fn held(&self) -> Result<BTreeMap<String, Vec<u8>>, Box<dyn Error>> {
        fn walk(at: &Path, root: &Path, into: &mut BTreeMap<String, Vec<u8>>) -> TestResult {
            for entry in std::fs::read_dir(at)? {
                let path = entry?.path();
                if path.is_dir() {
                    walk(&path, root, into)?;
                } else {
                    let name = path.strip_prefix(root)?.to_str().ok_or("not UTF-8")?;
                    into.insert(name.to_owned(), std::fs::read(&path)?);
                }
            }
            Ok(())
        }
        let root = self.disk.root.join(&self.location);
        let mut held = BTreeMap::new();
        walk(&root, &root, &mut held)?;
        Ok(held)
    }
}

/// What a console, CLI or SDK has: the API, and the store by the URLs it is given.
#[derive(Clone)]
struct Client {
    app: Router,
    store: Arc<Handing>,
    volume: String,
}

impl Client {
    async fn call(
        &self,
        method: &str,
        path: &str,
        key: &str,
        body: Option<&Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let request = Request::builder()
            .method(method)
            .uri(format!("{}/{path}", self.volume))
            .header("content-type", "application/json")
            .header("idempotency-key", key)
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, body))
    }

    /// A call that must succeed; its answer.
    async fn ok<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        key: &str,
        body: Option<&Value>,
    ) -> Result<T, Box<dyn Error>> {
        let (status, body) = self.call(method, path, key, body).await?;
        if !status.is_success() {
            return Err(format!("{method} {path}: {status} {body}").into());
        }
        Ok(serde_json::from_value(body)?)
    }

    /// Starts the upload of a new file with the parts `bodies`.
    async fn start(&self, path: &str, bodies: &[&[u8]]) -> Result<UploadAnswer, Box<dyn Error>> {
        let parts: Vec<Value> = (1..)
            .zip(bodies)
            .map(|(n, b)| json!({"number": n, "size": b.len(), "sha256": checksum::full_sha256(b)}))
            .collect();
        let size: usize = bodies.iter().map(|b| b.len()).sum();
        let plan = json!({"path": path, "size": size, "parts": parts});
        let key = format!("start:{path}");
        self.ok("POST", "files:upload", &key, Some(&plan)).await
    }

    /// Sends every part to its URL; the body of `:complete`.
    async fn send(&self, upload: &UploadAnswer, bodies: &[&[u8]]) -> Result<Value, Box<dyn Error>> {
        assert_eq!(upload.parts.len(), bodies.len());
        let mut parts = Vec::new();
        for (to, body) in upload.parts.iter().zip(bodies) {
            let etag = self.store.put(to, body).await?;
            parts.push(json!({"number": to.number, "etag": etag}));
        }
        Ok(json!({"handle": upload.handle, "parts": parts}))
    }

    /// A whole upload of a new file.
    async fn upload(&self, path: &str, bodies: &[&[u8]]) -> Result<FileEntry, Box<dyn Error>> {
        let upload = self.start(path, bodies).await?;
        let done = self.send(&upload, bodies).await?;
        let key = format!("complete:{path}");
        self.ok("POST", "files:complete", &key, Some(&done)).await
    }

    async fn files(&self) -> Result<Vec<FileEntry>, Box<dyn Error>> {
        let (mut files, mut query) = (Vec::new(), "files?page_size=40".to_owned());
        loop {
            let page: FileList = self.ok("GET", &query, "", None).await?;
            files.extend(page.files);
            let Some(token) = page.next_page_token else {
                return Ok(files);
            };
            query = format!("files?page_size=40&page_token={}", token.as_str());
        }
    }
}

/// An upload in two parts by its URLs, then `:complete`: the file lists with its size and a
/// version token, a replay of `:complete` with the same `Idempotency-Key` answers the same body, and the copy worker
/// leaves the bytes at the file's path and nowhere else.
#[tokio::test]
async fn j15_upload_a_file_to_a_volume() -> TestResult {
    let j = Journey::begin().await?;
    let c = j.client();
    let first = vec![b'a'; 5 << 20];
    let bodies: [&[u8]; 2] = [&first, b"tail"];
    let upload = c.start("raw/orders.csv", &bodies).await?;
    let done = c.send(&upload, &bodies).await?;
    assert_eq!(c.files().await?, [], "nothing is visible before :complete");

    let file: FileEntry = c.ok("POST", "files:complete", "done", Some(&done)).await?;
    assert_eq!(
        (file.path.as_str(), file.size),
        ("raw/orders.csv", (5 << 20) + 4)
    );
    assert_eq!(file.file_id, upload.file_id);
    let again: FileEntry = c.ok("POST", "files:complete", "done", Some(&done)).await?;
    assert_eq!(again, file);
    assert_eq!(c.files().await?, std::slice::from_ref(&file));

    j.housekeeping().await?;
    assert_eq!(
        c.files().await?,
        [file],
        "the copy changes nothing a caller sees"
    );
    let whole = BTreeMap::from([("raw/orders.csv".to_owned(), bodies.concat())]);
    assert!(j.held()? == whole, "other files, or other bytes, are held");
    Ok(())
}

/// The console's form: 100 files at once, each its own upload. One is aborted after its
/// bytes were sent: it never lists, and nothing of it is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn j15_a_hundred_uploads_and_an_abort() -> TestResult {
    const ABORTED: usize = 42;
    let j = Journey::begin().await?;
    let mut uploads = JoinSet::new();
    for n in 0..100_usize {
        let c = j.client();
        uploads.spawn(async move {
            let (path, body) = (format!("in/{n:03}.csv"), format!("id\n{n}\n"));
            let bodies: [&[u8]; 1] = [body.as_bytes()];
            let ended: Result<(), Box<dyn Error>> = async {
                if n == ABORTED {
                    let upload = c.start(&path, &bodies).await?;
                    c.send(&upload, &bodies).await?;
                    let handle = json!({"handle": upload.handle});
                    c.ok::<()>("POST", "files:abort", "abort", Some(&handle))
                        .await
                } else {
                    c.upload(&path, &bodies).await.map(drop)
                }
            }
            .await;
            ended.map_err(|e| format!("{path}: {e}"))
        });
    }
    while let Some(ended) = uploads.join_next().await {
        ended??;
    }
    let want: BTreeMap<String, Vec<u8>> = (0..100)
        .filter(|n| *n != ABORTED)
        .map(|n| (format!("in/{n:03}.csv"), format!("id\n{n}\n").into_bytes()))
        .collect();
    let listed = j.client().files().await?;
    assert_eq!(
        listed.iter().map(|f| &f.path).collect::<Vec<_>>(),
        want.keys().collect::<Vec<_>>()
    );
    let ids: BTreeSet<String> = listed.iter().map(|f| f.file_id.to_string()).collect();
    assert_eq!(ids.len(), 99, "each file has its own id");

    j.housekeeping().await?;
    assert_eq!(j.held()?, want);
    Ok(())
}

/// J15 step 2 (DI-1 week 1, with T13's page): `CREATE TABLE ... AS SELECT * FROM read_files('/Volumes/...')` on a
/// compute reads the uploaded file; the catalog sees an ordinary create and commit.
#[test]
#[ignore = "T5 DI-1: needs a compute (real engine) and the files routes"]
fn j15_create_a_table_from_the_uploaded_file() -> TestResult {
    not_built("read of /Volumes paths on a compute")
}

/// A file is deleted, brought back from what the deleted listing names, then moved. It is the same file
/// throughout, with the same bytes.
#[tokio::test]
async fn j15_delete_undelete_and_move_keep_the_file() -> TestResult {
    let j = Journey::begin().await?;
    let c = j.client();
    let file = c.upload("raw/orders.csv", &[b"id\n1\n"]).await?;
    j.housekeeping().await?;

    let at = "files/raw%2Forders.csv";
    let stale = format!("{at}?if_version={}", Uuid::new_v4());
    let (status, refused) = c.call("DELETE", &stale, "stale", None).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["class"], "KRISHIV_FILE_CHANGED");
    let gone = format!("{at}?if_version={}", file.version);
    let gone: DeleteAnswer = c.ok("DELETE", &gone, "delete", None).await?;
    assert_eq!(gone.file_id, file.file_id);
    assert_eq!(c.files().await?, []);
    j.housekeeping().await?;
    assert!(!j.held()?.contains_key("raw/orders.csv"));

    // The undelete takes all it needs from the listing.
    let versions = format!("{at}/versions?deleted=true");
    let versions: FileVersionList = c.ok("GET", &versions, "", None).await?;
    let [deleted] = versions.deleted.as_slice() else {
        return Err(format!("{versions:?}").into());
    };
    assert_eq!(
        (deleted.file_id, deleted.version),
        (gone.file_id, gone.version)
    );
    let newest = deleted.versions.first().ok_or("no version is held")?;
    let undo = json!({"version": newest.version, "if_version": deleted.version, "file_id": deleted.file_id});
    let restore = format!("{at}:restore");
    let back: FileEntry = c.ok("POST", &restore, "undelete", Some(&undo)).await?;
    assert_eq!(
        (back.file_id, back.path.as_str(), back.size),
        (file.file_id, "raw/orders.csv", 5)
    );
    j.housekeeping().await?;

    let to = json!({"to": "done/2026/orders.csv", "if_version": back.version});
    let moved: MoveAnswer = c
        .ok("POST", &format!("{at}:move"), "move", Some(&to))
        .await?;
    assert_eq!(moved.moved, 1);
    let moved = moved.file.ok_or("the moved file is not in the answer")?;
    assert_eq!(
        (moved.file_id, moved.version, moved.path.as_str()),
        (file.file_id, back.version, "done/2026/orders.csv")
    );
    j.housekeeping().await?;
    assert_eq!(c.files().await?, [moved]);
    let held = j.held()?;
    assert_eq!(
        held.get("done/2026/orders.csv").map(Vec::as_slice),
        Some(b"id\n1\n".as_slice())
    );
    assert!(!held.contains_key("raw/orders.csv"), "{:?}", held.keys());
    assert!(
        !held.keys().any(|k| k.starts_with(".staging/")),
        "{:?}",
        held.keys()
    );
    Ok(())
}

/// DI-1 week 1: a new workspace has `__notebook_outputs`, `__git_repositories` and `__system_logs` in
/// `system.__workspace`, none listed or grantable; the migration makes them for every existing workspace.
#[test]
#[ignore = "T5 DI-1: hidden volumes not made"]
fn every_workspace_has_its_three_hidden_volumes() -> TestResult {
    not_built("creation hook step and migration")
}

/// J15 step 3 (DI-2 C4): register an external Postgres connection (secret from T4's store), a foreign catalog over
/// it, and `SELECT` a table in place.
#[test]
#[ignore = "T5 DI-2: C4 not started"]
fn j15_register_an_external_postgres_and_query_in_place() -> TestResult {
    not_built("C4 connections, foreign catalog postgres")
}

/// J15 step 4 (DI-2 C5): define a metric view over the new table and query a measure by a dimension.
#[test]
#[ignore = "T5 DI-2: C5 not started"]
fn j15_define_and_query_a_metric_view() -> TestResult {
    not_built("C5 metric views")
}
