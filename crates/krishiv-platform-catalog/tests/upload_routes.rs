// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The upload routes on a real Postgres with a folder store, and on MinIO for what needs part
//! URLs (a missing MinIO fails the `minio_` tests, never skips them).

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use jiff::Timestamp;
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_catalog::volumes::api::{FileEntry, FileRead, UploadAnswer, UploadState};
use krishiv_platform_catalog::volumes::route::{Files, entries, mount_files};
use krishiv_platform_ext::storage::sigv4::HttpRequest;
use krishiv_platform_ext::storage::{
    HttpResponse, PartUrl, S3Store, S3Transport, StaticBackend, StorageBackend, VendedKey, checksum,
};
use krishiv_platform_ext_tests::http::{get_from, put_to};
use krishiv_platform_ext_tests::minio::Minio;
use krishiv_platform_testkit::ManualClock;
use krishiv_platform_types::{
    ApiError, ErrorCode, FileWriteHandleId, PlatformId, VolumeId, WorkspaceId,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

#[expect(
    dead_code,
    reason = "these tests put nothing in the store (`Folder::put`)"
)]
mod common;
#[path = "common/holds.rs"]
mod holds;
mod records;

use common::{Folder, TestResult, Vol, volume};
use records::{count, records};

/// Allows `read` and `write` on a volume and nothing else.
struct Writes;

impl AccessCheck for Writes {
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

/// A volume at a real layout, the only place a staging key is one, and its person's `principals` row.
async fn setup() -> Result<Vol, Box<dyn Error>> {
    let v = volume().await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    sqlx::query("UPDATE volumes SET location = $1 WHERE object_id = $2")
        .bind(format!("o/{}/w/{}/v/{}/", v.org, v.ws, v.volume))
        .bind(v.volume)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    principal(&v, v.person, "person", "ana").await?;
    Ok(v)
}

async fn principal(v: &Vol, id: Uuid, kind: &str, name: &str) -> TestResult {
    let mut tx = v.db.store.organization(v.org).await?;
    let email = (kind == "person").then(|| format!("{name}@example.com"));
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, $3, $4, $4, $5, $5)",
    )
    .bind(v.org)
    .bind(id)
    .bind(kind)
    .bind(name)
    .bind(email)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

fn app<B: StorageBackend + 'static>(
    v: &Vol,
    who: Uuid,
    backend: &Arc<B>,
) -> Result<Router, Box<dyn Error>> {
    app_holding(v, who, backend, Arc::new(holds::HoldsAll))
}

fn app_holding<B: StorageBackend + 'static>(
    v: &Vol,
    who: Uuid,
    backend: &Arc<B>,
    holds: Arc<dyn HoldsCheck>,
) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Writes))
        .idempotency(Idempotency::new(v.db.store.clone(), clock))
        .authenticate(Extension(Caller {
            org_id: v.org,
            principal_id: who,
        }));
    let files = Files::new(v.db.store.clone(), Arc::clone(backend), holds);
    Ok(mount_files(router, &files)?.finish((), FrameConfig::default())?)
}

/// `write` and `read` under `in/`, `read` alone under `seen/`: a folder grantee's rights.
struct Folders;

impl HoldsCheck for Folders {
    fn holds<'a>(
        &'a self,
        _: &'a Caller,
        verb: &'static str,
        _: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async move {
            Ok(params.iter().any(|(name, path)| {
                name == "path"
                    && (path.starts_with("in/") || (verb == "read" && path.starts_with("seen/")))
            }))
        })
    }
}

struct Got {
    status: StatusCode,
    replayed: bool,
    body: Value,
}

async fn post(
    app: &Router,
    v: &Vol,
    verb: &str,
    key: &str,
    body: &Value,
) -> Result<Got, Box<dyn Error>> {
    post_to(app, v, v.volume, verb, key, body).await
}

async fn post_to(
    app: &Router,
    v: &Vol,
    volume: Uuid,
    verb: &str,
    key: &str,
    body: &Value,
) -> Result<Got, Box<dyn Error>> {
    let uri = format!(
        "/api/v1/w/{}/volumes/{}/files:{verb}",
        WorkspaceId::from_uuid(v.ws),
        VolumeId::from_uuid(volume)
    );
    let request = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .header("idempotency-key", key)
        .body(Body::from(body.to_string()))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let replayed = response.headers().contains_key("idempotency-replayed");
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok(Got {
        status,
        replayed,
        body,
    })
}

/// `files:upload`'s body for `bodies` as the parts 1..n.
fn plan(path: &str, bodies: &[&[u8]]) -> Value {
    let size: usize = bodies.iter().map(|b| b.len()).sum();
    let parts: Vec<Value> = (1..)
        .zip(bodies)
        .map(|(n, b)| json!({"number": n, "size": b.len(), "sha256": checksum::full_sha256(b)}))
        .collect();
    json!({"path": path, "size": size, "parts": parts})
}

fn assert_refused(got: &Got, status: StatusCode, class: Option<&str>) {
    assert_eq!(got.status, status, "{}", got.body);
    assert_eq!(got.body["error"]["class"].as_str(), class, "{}", got.body);
}

async fn handles(v: &Vol) -> Result<Vec<String>, Box<dyn Error>> {
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let states = sqlx::query_scalar("SELECT state FROM file_write_handles ORDER BY created_at")
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(states)
}

async fn started(
    app: &Router,
    v: &Vol,
    key: &str,
    body: &Value,
) -> Result<UploadAnswer, Box<dyn Error>> {
    let got = post(app, v, "upload", key, body).await?;
    assert_eq!(got.status, StatusCode::CREATED, "{}", got.body);
    Ok(serde_json::from_value(got.body)?)
}

/// Sends each part to its URL; `:complete`'s body.
async fn send(answer: &UploadAnswer, bodies: &[&[u8]]) -> Result<Value, Box<dyn Error>> {
    assert_eq!(answer.parts.len(), bodies.len());
    let mut parts = Vec::new();
    for (part, body) in answer.parts.iter().zip(bodies) {
        let url = PartUrl {
            url: part.url.clone(),
            headers: part.headers.clone(),
        };
        let (status, etag) = put_to(&url, body)
            .await
            .map_err(|e| -> Box<dyn Error> { e })?;
        assert_eq!(status, 200);
        parts.push(json!({"number": part.number, "etag": etag.ok_or("no ETag")?}));
    }
    Ok(json!({"handle": answer.handle, "parts": parts}))
}

#[tokio::test]
async fn minio_an_upload_completes_once_and_its_key_replays_the_file() -> TestResult {
    let v = setup().await?;
    let minio = Minio::new().await.map_err(|e| -> Box<dyn Error> { e })?;
    let s3 = Arc::new(minio.sts_backend().map_err(|e| -> Box<dyn Error> { e })?);
    let app = app(&v, v.person, &s3)?;
    let first = vec![b'a'; 5 << 20];
    let bodies: [&[u8]; 2] = [&first, b"tail"];
    let answer = started(&app, &v, "k1", &plan("raw/big.csv", &bodies)).await?;
    let complete = send(&answer, &bodies).await?;

    let done = post(&app, &v, "complete", "k2", &complete).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    let file: FileEntry = serde_json::from_value(done.body.clone())?;
    assert_eq!(
        (file.path.as_str(), file.size),
        ("raw/big.csv", (5 << 20) + 4)
    );
    assert_eq!(file.file_id, answer.file_id);
    assert_eq!(
        file.modified_by.and_then(|p| p.name).as_deref(),
        Some("ana")
    );

    // The same key answers the same file; another finds the upload ended.
    let again = post(&app, &v, "complete", "k2", &complete).await?;
    assert!(again.replayed);
    assert_eq!((again.status, again.body), (StatusCode::OK, done.body));
    let other = post(&app, &v, "complete", "k3", &complete).await?;
    assert_refused(
        &other,
        StatusCode::CONFLICT,
        Some("KRISHIV_FILE_HANDLE_ENDED"),
    );
    let abort = json!({"handle": answer.handle});
    let late = post(&app, &v, "abort", "k4", &abort).await?;
    assert_refused(
        &late,
        StatusCode::CONFLICT,
        Some("KRISHIV_FILE_HANDLE_ENDED"),
    );

    // A new upload of the path must name the version it replaces.
    let stale = post(&app, &v, "upload", "k5", &plan("raw/big.csv", &[b"x"])).await?;
    assert_refused(&stale, StatusCode::CONFLICT, Some("KRISHIV_FILE_CHANGED"));
    let mut next = plan("raw/big.csv", &[b"x"]);
    next["if_version"] = json!(file.version);
    started(&app, &v, "k6", &next).await?;
    // A replay leaves no record.
    let records = records(&v).await?;
    assert_eq!(count(&records, "file.upload", "allowed"), 2, "{records:?}");
    assert_eq!(count(&records, "file.commit", "allowed"), 1, "{records:?}");
    assert_eq!(count(&records, "file.commit", "failed"), 1, "{records:?}");
    assert_eq!(
        count(&records, "file.upload_abort", "failed"),
        1,
        "{records:?}"
    );
    Ok(())
}

#[tokio::test]
async fn minio_an_upload_key_stores_no_url_and_starts_again() -> TestResult {
    let v = setup().await?;
    let minio = Minio::new().await.map_err(|e| -> Box<dyn Error> { e })?;
    let s3 = Arc::new(minio.sts_backend().map_err(|e| -> Box<dyn Error> { e })?);
    let app = app(&v, v.person, &s3)?;
    let body = plan("a.txt", &[b"abc"]);
    let one = started(&app, &v, "k", &body).await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM idempotency_keys")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(kept, 0);
    let two = started(&app, &v, "k", &body).await?;
    assert_ne!(one.handle, two.handle);

    // An abort ends its upload, replays, and leaves the other.
    let abort = json!({"handle": one.handle});
    let ended = post(&app, &v, "abort", "x", &abort).await?;
    assert_eq!(
        (ended.status, ended.body),
        (StatusCode::NO_CONTENT, Value::Null)
    );
    let again = post(&app, &v, "abort", "x", &abort).await?;
    assert!(again.replayed && again.status == StatusCode::NO_CONTENT);
    assert_eq!(handles(&v).await?, ["void", "open"]);
    let records = records(&v).await?;
    assert_eq!(
        count(&records, "file.upload_abort", "allowed"),
        1,
        "{records:?}"
    );
    Ok(())
}

#[tokio::test]
async fn minio_a_completion_names_every_part_as_the_store_holds_it() -> TestResult {
    let v = setup().await?;
    let minio = Minio::new().await.map_err(|e| -> Box<dyn Error> { e })?;
    let s3 = Arc::new(minio.sts_backend().map_err(|e| -> Box<dyn Error> { e })?);
    let owner = app(&v, v.person, &s3)?;
    let answer = started(&owner, &v, "k", &plan("a.txt", &[b"abc"])).await?;
    let complete = send(&answer, &[b"abc"]).await?;
    let wrong = "\"00000000000000000000000000000000\"";
    for (i, parts) in [
        json!([]),
        json!([{"number": 2, "etag": "e"}]),
        json!([{"number": 1, "etag": "e"}, {"number": 1, "etag": "e"}]),
        json!([{"number": 1, "etag": wrong}]),
    ]
    .iter()
    .enumerate()
    {
        let body = json!({"handle": answer.handle, "parts": parts});
        let got = post(&owner, &v, "complete", &format!("b{i}"), &body).await?;
        assert_refused(
            &got,
            StatusCode::BAD_REQUEST,
            Some("KRISHIV_UPLOAD_PLAN_INVALID"),
        );
    }
    // Another principal, another volume and a handle that is not there all find nothing.
    let robot = Uuid::new_v4();
    principal(&v, robot, "service", "robot").await?;
    let theirs = post(&app(&v, robot, &s3)?, &v, "complete", "c", &complete).await?;
    assert_refused(&theirs, StatusCode::NOT_FOUND, None);
    let gone = json!({"handle": FileWriteHandleId::from_uuid(Uuid::new_v4())});
    let gone = post(&owner, &v, "abort", "d", &gone).await?;
    assert_refused(&gone, StatusCode::NOT_FOUND, None);
    let elsewhere = post_to(&owner, &v, Uuid::new_v4(), "complete", "e", &complete).await?;
    assert_refused(&elsewhere, StatusCode::NOT_FOUND, None);

    // None of them ended the upload.
    let done = post(&owner, &v, "complete", "f", &complete).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    Ok(())
}

#[tokio::test]
async fn a_bad_upload_is_refused_before_a_handle() -> TestResult {
    let v = setup().await?;
    let folder = Folder::new();
    let app = app(&v, v.person, &Arc::new(folder.backend.clone()))?;
    let mut big = plan("a", &[b"abc"]);
    big["size"] = json!(6_000_000_000_u64);
    let mut short = plan("a", &[b"abc"]);
    short["size"] = json!(4);
    let mut unknown = plan("a", &[b"abc"]);
    unknown["other"] = json!(1);
    let cases = [
        (plan("a/../b", &[b"abc"]), Some("KRISHIV_NAME_RESERVED")),
        (plan("a//b", &[b"abc"]), Some("KRISHIV_FILE_PATH_INVALID")),
        (plan(".staging/a", &[b"abc"]), Some("KRISHIV_NAME_RESERVED")),
        (
            plan("a", &[b"abc", b"d"]),
            Some("KRISHIV_UPLOAD_PLAN_INVALID"),
        ),
        (short, Some("KRISHIV_UPLOAD_PLAN_INVALID")),
        (big, Some("KRISHIV_FILE_TOO_LARGE")),
        (unknown, None),
    ];
    for (i, (body, class)) in cases.iter().enumerate() {
        let got = post(&app, &v, "upload", &format!("k{i}"), body).await?;
        assert_refused(&got, StatusCode::BAD_REQUEST, *class);
    }
    assert!(handles(&v).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_upload_over_a_personal_schemas_limit_says_the_numbers() -> TestResult {
    let v = setup().await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    sqlx::query("UPDATE schemas SET personal_of = $1")
        .bind(v.person)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspace_settings (org_id, workspace_id, key, value) \
         VALUES ($1, $2, 'schema.personal_quota_bytes', '2')",
    )
    .bind(v.org)
    .bind(v.ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let folder = Folder::new();
    let app = app(&v, v.person, &Arc::new(folder.backend.clone()))?;
    let got = post(&app, &v, "upload", "k", &plan("a", &[b"abc"])).await?;
    assert_refused(&got, StatusCode::FORBIDDEN, None);
    assert_eq!(got.body["error"]["code"], "quota_exceeded");
    assert_eq!(
        got.body["error"]["details"],
        json!({"quota": "schema", "limit": 2, "room": 2, "adding": 3})
    );
    assert!(handles(&v).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_folder_store_takes_no_upload_and_keeps_no_handle_open() -> TestResult {
    let v = setup().await?;
    let folder = Folder::new();
    let app = app(&v, v.person, &Arc::new(folder.backend.clone()))?;
    let got = post(&app, &v, "upload", "k", &plan("a", &[b"abc"])).await?;
    assert_refused(
        &got,
        StatusCode::CONFLICT,
        Some("KRISHIV_UPLOAD_UNAVAILABLE"),
    );
    assert_eq!(handles(&v).await?, ["void"]);
    // The handle was cut with its record, then the store refused the upload.
    let records = records(&v).await?;
    assert_eq!(count(&records, "file.upload", "allowed"), 1, "{records:?}");
    assert_eq!(count(&records, "file.upload", "failed"), 1, "{records:?}");
    Ok(())
}

/// A read that fails leaves no `file.download` record at all: the record is committed only when the URL goes out.
#[tokio::test]
async fn a_read_that_fails_leaves_no_download_record() -> TestResult {
    let v = setup().await?;
    let folder = Folder::new();
    let app = app(&v, v.person, &Arc::new(folder.backend.clone()))?;
    let uri = format!(
        "/api/v1/w/{}/volumes/{}/files/missing.txt",
        WorkspaceId::from_uuid(v.ws),
        VolumeId::from_uuid(v.volume)
    );
    let response = app
        .oneshot(Request::builder().uri(&uri).body(Body::empty())?)
        .await?;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let records = records(&v).await?;
    assert_eq!(
        count(&records, "file.download", "allowed"),
        0,
        "{records:?}"
    );
    assert_eq!(count(&records, "file.download", "failed"), 0, "{records:?}");
    Ok(())
}

#[tokio::test]
async fn an_agent_uploads_nothing() -> TestResult {
    let v = setup().await?;
    let folder = Folder::new();
    let agent = Uuid::new_v4();
    let app = app(&v, agent, &Arc::new(folder.backend.clone()))?;
    // Not a principal at all, then an agent.
    for key in ["k1", "k2"] {
        let got = post(&app, &v, "upload", key, &plan("a", &[b"abc"])).await?;
        assert_refused(&got, StatusCode::FORBIDDEN, None);
        if key == "k1" {
            principal(&v, agent, "agent", "bot").await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn minio_a_file_is_read_from_its_url_as_a_download() -> TestResult {
    let v = setup().await?;
    let minio = Minio::new().await.map_err(|e| -> Box<dyn Error> { e })?;
    let s3 = Arc::new(minio.sts_backend().map_err(|e| -> Box<dyn Error> { e })?);
    let owner = app(&v, v.person, &s3)?;
    let page = b"<script>1</script>";
    let answer = started(&owner, &v, "k1", &plan("raw/a b.html", &[page])).await?;
    let uri = format!(
        "/api/v1/w/{}/volumes/{}/files/raw%2Fa%20b.html",
        WorkspaceId::from_uuid(v.ws),
        VolumeId::from_uuid(v.volume)
    );
    let read = async |app: &Router| -> Result<(StatusCode, Value), Box<dyn Error>> {
        let request = Request::builder().uri(&uri).body(Body::empty())?;
        let response = app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    };
    // An upload that is not complete is not a file.
    assert_eq!(read(&owner).await?.0, StatusCode::NOT_FOUND);
    let complete = send(&answer, &[page]).await?;
    let done = post(&owner, &v, "complete", "k2", &complete).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);

    // The copy worker has not run: the head is the staged object. An agent reads too.
    let agent = Uuid::new_v4();
    principal(&v, agent, "agent", "bot").await?;
    for app in [&owner, &app(&v, agent, &s3)?] {
        let (status, body) = read(app).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let answer: FileRead = serde_json::from_value(body)?;
        assert_eq!(serde_json::to_value(&answer.file)?, done.body);
        let got = get_from(&answer.url)
            .await
            .map_err(|e| -> Box<dyn Error> { e })?;
        assert_eq!((got.status, got.body.as_slice()), (200, &page[..]));
        let header = |name: &str| {
            let found = got
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name));
            found.map(|(_, v)| v.as_str())
        };
        assert_eq!(
            header("content-disposition"),
            Some("attachment; filename*=UTF-8''a%20b.html")
        );
        assert_eq!(header("content-type"), Some("application/octet-stream"));

        // The URL is for that object alone.
        let other = answer.url.replacen(".staging/", ".staging/x", 1);
        assert_ne!(other, answer.url);
        let got = get_from(&other)
            .await
            .map_err(|e| -> Box<dyn Error> { e })?;
        assert_eq!(got.status, 403);
    }
    let records = records(&v).await?;
    assert_eq!(
        count(&records, "file.download", "allowed"),
        2,
        "the owner's read and the agent's: one record each: {records:?}"
    );
    Ok(())
}

/// An S3 store's answers, in order.
#[derive(Debug)]
struct Says(Mutex<VecDeque<(u16, String)>>);

impl S3Transport for Says {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, std::io::Error> {
        let next = self.0.lock().ok().and_then(|mut all| all.pop_front());
        let (status, body) = next.ok_or_else(|| std::io::Error::other("no answer left"))?;
        Ok(HttpResponse {
            status,
            headers: Vec::new(),
            body: body.into_bytes(),
        })
    }
}

async fn state_of(app: &Router, v: &Vol, handle: &str) -> Result<Got, Box<dyn Error>> {
    let uri = format!(
        "/api/v1/w/{}/volumes/{}/uploads/{handle}",
        WorkspaceId::from_uuid(v.ws),
        VolumeId::from_uuid(v.volume)
    );
    let request = Request::builder().uri(uri).body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok(Got {
        status,
        replayed: false,
        body: serde_json::from_slice(&bytes)?,
    })
}

#[tokio::test]
async fn an_open_upload_answers_its_stored_parts_and_urls_for_the_rest() -> TestResult {
    let v = setup().await?;
    let five = vec![b'a'; 5 << 20];
    let part = |number: u16, size: usize, sha: &str| {
        format!(
            "<Part><PartNumber>{number}</PartNumber><Size>{size}</Size><ETag>&quot;e{number}&quot;</ETag>\
             <ChecksumSHA256>{sha}</ChecksumSHA256></Part>"
        )
    };
    let sha = checksum::full_sha256(&five);
    // Part 1 is held as declared, part 2 with another size, part 3 with other bytes, part 4 not at all.
    let held = part(1, 5 << 20, &sha)
        + &part(2, 7, &sha)
        + &part(3, 5 << 20, &checksum::full_sha256(b"x"));
    let says = Says(Mutex::new(VecDeque::from([
        (200, "<R><UploadId>up1</UploadId></R>".to_owned()),
        (200, format!("<R>{held}</R>")),
        (404, "<Error><Code>NoSuchUpload</Code></Error>".to_owned()),
    ])));
    let key = VendedKey {
        access_key_id: "AKID".to_owned(),
        secret_access_key: "secret".to_owned(),
        session_token: None,
        expires_at: None,
    };
    let store = S3Store::new(
        says,
        "http://store.example:9000",
        "us-east-1",
        "lake",
        "",
        key,
    )?;
    let s3 = Arc::new(StaticBackend::new(store));
    let mine = app(&v, v.person, &s3)?;
    let body = plan("raw/big.csv", &[&five, &five, &five, b"tail"]);
    let answer = started(&mine, &v, "k1", &body).await?;
    let handle = answer.handle.to_string();

    // Another person who may write to the volume does not see the upload.
    let other = Uuid::new_v4();
    principal(&v, other, "person", "ben").await?;
    let got = state_of(&app(&v, other, &s3)?, &v, &handle).await?;
    assert_refused(&got, StatusCode::NOT_FOUND, None);
    let absent = FileWriteHandleId::from_uuid(Uuid::now_v7()).to_string();
    let got = state_of(&mine, &v, &absent).await?;
    assert_refused(&got, StatusCode::NOT_FOUND, None);
    let got = state_of(&mine, &v, "no-handle").await?;
    assert!(got.status.is_client_error(), "{}", got.body);

    let got = state_of(&mine, &v, &handle).await?;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    assert_eq!(got.body["parts"], body["parts"]);
    let state: UploadState = serde_json::from_value(got.body)?;
    assert_eq!(
        (state.handle, state.file_id),
        (answer.handle, answer.file_id)
    );
    assert_eq!(state.path, "raw/big.csv");
    assert_eq!(state.expires_at, answer.expires_at);
    assert_eq!(
        serde_json::to_value(&state.stored)?,
        json!([{"number": 1, "etag": "\"e1\""}])
    );
    let missing: Vec<u16> = state.missing.iter().map(|p| p.number).collect();
    assert_eq!(missing, [2, 3, 4]);
    for url in &state.missing {
        let named = format!("partNumber={}", url.number);
        assert!(
            url.url.contains(&named) && url.url.contains("uploadId=up1"),
            "{}",
            url.url
        );
    }

    // The store no longer knows the upload: nothing to go on with.
    let got = state_of(&mine, &v, &handle).await?;
    assert_refused(
        &got,
        StatusCode::CONFLICT,
        Some("KRISHIV_FILE_HANDLE_ENDED"),
    );
    Ok(())
}

#[tokio::test]
async fn minio_a_broken_upload_goes_on_from_its_stored_parts() -> TestResult {
    let v = setup().await?;
    let minio = Minio::new().await.map_err(|e| -> Box<dyn Error> { e })?;
    let s3 = Arc::new(minio.sts_backend().map_err(|e| -> Box<dyn Error> { e })?);
    let app = app(&v, v.person, &s3)?;
    let first = vec![b'a'; 5 << 20];
    let mut answer = started(&app, &v, "k1", &plan("raw/a.csv", &[&first, b"tail"])).await?;
    let handle = answer.handle.to_string();
    // Part 1 is sent, then the client forgets everything but the handle.
    answer.parts.truncate(1);
    send(&answer, &[&first]).await?;

    let got = state_of(&app, &v, &handle).await?;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    let mut state: UploadState = serde_json::from_value(got.body)?;
    assert_eq!((state.stored.len(), state.missing.len()), (1, 1));
    answer.parts = std::mem::take(&mut state.missing);
    let sent = send(&answer, &[b"tail"]).await?;
    let complete = json!({
        "handle": state.handle,
        "parts": [state.stored[0], sent["parts"][0]],
    });
    let done = post(&app, &v, "complete", "k2", &complete).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    assert_eq!(done.body["size"], json!((5 << 20) + 4));
    Ok(())
}

#[tokio::test]
async fn an_upload_is_started_only_under_a_folder_the_caller_writes() -> TestResult {
    let v = setup().await?;
    let folder = Folder::new();
    let backend = Arc::new(folder.backend.clone());
    let app = app_holding(&v, v.person, &backend, Arc::new(Folders))?;
    // A path the caller does not see is absent; one it only reads is refused.
    for (path, status) in [
        ("out/a", StatusCode::NOT_FOUND),
        ("in", StatusCode::NOT_FOUND),
        ("seen/a", StatusCode::FORBIDDEN),
    ] {
        let got = post(&app, &v, "upload", path, &plan(path, &[b"abc"])).await?;
        assert_eq!(got.status, status, "{path}: {}", got.body);
    }
    assert!(handles(&v).await?.is_empty());
    // Under its folder the upload reaches the store.
    let got = post(&app, &v, "upload", "k", &plan("in/a", &[b"abc"])).await?;
    assert_refused(
        &got,
        StatusCode::CONFLICT,
        Some("KRISHIV_UPLOAD_UNAVAILABLE"),
    );
    Ok(())
}

#[tokio::test]
async fn minio_an_upload_s_later_calls_need_its_path() -> TestResult {
    let v = setup().await?;
    let minio = Minio::new().await.map_err(|e| -> Box<dyn Error> { e })?;
    let s3 = Arc::new(minio.sts_backend().map_err(|e| -> Box<dyn Error> { e })?);
    let whole = app(&v, v.person, &s3)?;
    let folder = app_holding(&v, v.person, &s3, Arc::new(Folders))?;
    let bodies: [&[u8]; 1] = [b"abc"];
    let answer = started(&whole, &v, "k1", &plan("out/a", &bodies)).await?;
    let complete = send(&answer, &bodies).await?;
    let abort = json!({"handle": answer.handle});

    for (verb, key, body) in [("complete", "k2", &complete), ("abort", "k3", &abort)] {
        let got = post(&folder, &v, verb, key, body).await?;
        assert_eq!(got.status, StatusCode::NOT_FOUND, "{verb}: {}", got.body);
    }
    let state = format!(
        "/api/v1/w/{}/volumes/{}/uploads/{}",
        WorkspaceId::from_uuid(v.ws),
        VolumeId::from_uuid(v.volume),
        answer.handle
    );
    let response = folder
        .clone()
        .oneshot(Request::builder().uri(state).body(Body::empty())?)
        .await?;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    // The upload is as it was.
    let done = post(&whole, &v, "complete", "k4", &complete).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);

    // Under its own folder, an abort takes the new file's row away: a repeat with its key is answered as before,
    // another key finds the upload ended.
    let own = started(&folder, &v, "k5", &plan("in/new", &bodies)).await?;
    let abort = json!({"handle": own.handle});
    for replayed in [false, true] {
        let got = post(&folder, &v, "abort", "k6", &abort).await?;
        assert_eq!(got.status, StatusCode::NO_CONTENT, "{}", got.body);
        assert_eq!(got.replayed, replayed);
    }
    let other = post(&folder, &v, "abort", "k7", &abort).await?;
    assert_eq!(other.status, StatusCode::CONFLICT, "{}", other.body);
    assert!(!other.replayed);
    Ok(())
}
