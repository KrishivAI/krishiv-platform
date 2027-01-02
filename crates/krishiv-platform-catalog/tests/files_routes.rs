// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The files API's routes on a real Postgres.

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::FromRequestParts as _;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_catalog::volumes::FilePath;
use krishiv_platform_catalog::volumes::api::{DeleteAnswer, FileList, FileVersionList, ROUTES};
use krishiv_platform_catalog::volumes::files;
use krishiv_platform_catalog::volumes::handles::{self, Committed, Cut, MAX_LIFETIME, Staged};
use krishiv_platform_catalog::volumes::route::{Files, entries, mount_files};
use krishiv_platform_ext::storage::sigv4::HttpRequest;
use krishiv_platform_ext::storage::{
    HttpResponse, S3Store, S3Transport, StaticBackend, StorageBackend, VendedKey,
};
use krishiv_platform_types::{
    ApiError, ErrorCode, FileId, PersonId, PlatformId, PrincipalKind, VolumeId, WorkspaceId,
};
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

#[expect(
    dead_code,
    reason = "these tests take nothing out of the store (`Folder::remove`)"
)]
mod common;
#[path = "common/holds.rs"]
mod holds;
mod records;

use common::{Folder, TestResult, Vol, volume};
use records::{count, records};

/// Allows one verb on the one volume it names, as the platform's check would from a grant.
struct Grants(&'static str, String);

impl AccessCheck for Grants {
    fn check<'a>(
        &'a self,
        _: &'a Caller,
        verb: &'static str,
        kind: &'static str,
        _: &'static RouteEntry,
        params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async move {
            let named = params.iter().any(|(n, v)| n == "vol" && *v == self.1);
            if (verb, kind) == (self.0, "volume") && named {
                Ok(())
            } else {
                Err(ApiError::new(ErrorCode::PermissionDenied, "No."))
            }
        })
    }
}

fn app(v: &Vol, readable: &str) -> Result<Router, Box<dyn Error>> {
    granted(v, "read", readable)
}

fn granted(v: &Vol, verb: &'static str, volume: &str) -> Result<Router, Box<dyn Error>> {
    let router = router(v, verb, volume)?;
    mounted(router, v, Folder::new().backend.clone())
}

fn router(v: &Vol, verb: &'static str, volume: &str) -> Result<ApiRouter<()>, Box<dyn Error>> {
    let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
    Ok(ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Grants(verb, volume.to_owned())))
        .authenticate(Extension(Caller {
            org_id: v.org,
            principal_id: v.person,
        })))
}

fn mounted<B: StorageBackend + 'static>(
    router: ApiRouter<()>,
    v: &Vol,
    backend: B,
) -> Result<Router, Box<dyn Error>> {
    let files = Files::new(
        v.db.store.clone(),
        Arc::new(backend),
        Arc::new(holds::HoldsAll),
    );
    Ok(mount_files(router, &files)?.finish((), FrameConfig::default())?)
}

/// An S3 store nothing answers at: a read URL is signed without a request.
struct Unreachable;

impl S3Transport for Unreachable {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, std::io::Error> {
        Err(std::io::ErrorKind::NotConnected.into())
    }
}

/// [`app`] on a store that gives URLs.
fn app_with_urls(v: &Vol) -> Result<Router, Box<dyn Error>> {
    mounted(
        router(v, "read", &vol_id(v))?,
        v,
        StaticBackend::new(s3_store()?),
    )
}

fn s3_store() -> Result<S3Store<Unreachable>, Box<dyn Error>> {
    let key = VendedKey {
        access_key_id: "AKID".to_owned(),
        secret_access_key: "secret".to_owned(),
        session_token: None,
        expires_at: None,
    };
    let at = "http://files.example.com";
    Ok(S3Store::new(Unreachable, at, "us-east-1", "lake", "", key)?)
}

async fn get(
    app: &Router,
    ws: Uuid,
    vol: &str,
    query: &str,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    call(app, "GET", ws, vol, query).await
}

async fn call(
    app: &Router,
    method: &str,
    ws: Uuid,
    vol: &str,
    query: &str,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let uri = format!(
        "/api/v1/w/{}/volumes/{vol}/files{query}",
        WorkspaceId::from_uuid(ws)
    );
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())?,
        )
        .await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

async fn write(v: &Vol, path: &str) -> Result<Committed, Box<dyn Error>> {
    let path = FilePath::new(path)?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let cut = Cut {
        volume_id: v.volume,
        path: &path,
        principal_id: v.person,
        if_version: None,
        replace_head: false,
        lifetime: MAX_LIFETIME,
    };
    let handle = handles::cut(&mut tx, &cut).await?;
    let staged = Staged {
        etag: "e1",
        size: 3,
        checksum: Some("sha"),
    };
    let done = handles::commit(&mut tx, handle.file_id, handle.id, &staged).await?;
    tx.commit().await?;
    Ok(done)
}

/// The caller's `principals` row.
async fn person(v: &Vol) -> TestResult {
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
    Ok(())
}

fn vol_id(v: &Vol) -> String {
    VolumeId::from_uuid(v.volume).to_string()
}

fn paths(list: &FileList) -> Vec<&str> {
    list.files.iter().map(|f| f.path.as_str()).collect()
}

#[test]
fn each_entry_is_a_row_of_the_route_table() {
    for e in entries() {
        let path = e.path.strip_prefix("/api/v1/w/{ws}").unwrap_or_default();
        let id = e.doc.map(|d| d.operation_id);
        assert!(
            ROUTES
                .iter()
                .any(|r| r.path == path && Some(r.operation_id) == id),
            "{}",
            e.path
        );
    }
}

#[tokio::test]
async fn a_list_names_each_file_with_its_ids_and_writer() -> TestResult {
    let v = volume().await?;
    person(&v).await?;
    let done = write(&v, "raw/a.csv").await?;
    let vol = vol_id(&v);
    let app = app(&v, &vol)?;

    let (status, body) = get(&app, v.ws, &vol, "").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.get("folders").is_none() && body.get("next_page_token").is_none());
    let list: FileList = serde_json::from_value(body)?;
    let file = list.files.first().ok_or("no file")?;
    assert_eq!(paths(&list), ["raw/a.csv"]);
    assert_eq!(file.file_id, FileId::from_uuid(done.file_id));
    assert_eq!((file.size, file.version), (3, done.version_token));
    let by = file.modified_by.as_ref().ok_or("no writer")?;
    assert_eq!(by.kind, PrincipalKind::Person);
    assert_eq!(by.id, PersonId::from_uuid(v.person).to_string());
    assert_eq!(by.name.as_deref(), Some("Ana"));
    Ok(())
}

#[tokio::test]
async fn pages_follow_their_tokens_flat_and_by_level() -> TestResult {
    let v = volume().await?;
    for path in ["raw/a", "raw/b/1", "raw/b/2", "raw/c", "top"] {
        write(&v, path).await?;
    }
    let vol = vol_id(&v);
    let app = app(&v, &vol)?;

    // Flat and by level under `raw/`, two entries a page.
    let cases = [
        ("", vec!["raw/a", "raw/b/1", "raw/b/2", "raw/c"]),
        ("&delimiter=/", vec!["raw/a", "raw/b/", "raw/c"]),
    ];
    for (filter, want) in cases {
        let mut seen: Vec<String> = Vec::new();
        let mut token = String::new();
        loop {
            let query = format!("?prefix=raw/&page_size=2{filter}{token}");
            let (status, body) = get(&app, v.ws, &vol, &query).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
            let list: FileList = serde_json::from_value(body)?;
            assert!(list.files.len() + list.folders.len() <= 2);
            let mut page: Vec<String> = paths(&list).into_iter().map(str::to_owned).collect();
            page.extend(list.folders);
            page.sort();
            seen.extend(page);
            match list.next_page_token {
                Some(next) => token = format!("&page_token={}", next.as_str()),
                None => break,
            }
        }
        assert_eq!(seen, want, "{filter}");
    }

    // A flat list's token does not resume a list by level.
    let (_, body) = get(&app, v.ws, &vol, "?page_size=1").await?;
    let token = body["next_page_token"].as_str().ok_or("no token")?;
    let query = format!("?page_size=1&delimiter=/&page_token={token}");
    let (status, body) = get(&app, v.ws, &vol, &query).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    Ok(())
}

#[tokio::test]
async fn a_bad_query_is_refused() -> TestResult {
    let v = volume().await?;
    let vol = vol_id(&v);
    let app = app(&v, &vol)?;
    for query in [
        "?delimiter=-",
        "?delimiter=",
        "?prefix=a%00b",
        "?page_size=0",
        "?page_size=1001",
        "?page_token=zz",
        "?other=1",
    ] {
        let (status, body) = get(&app, v.ws, &vol, query).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
        assert_eq!(body["error"]["code"], "invalid_request", "{query}");
    }
    Ok(())
}

#[tokio::test]
async fn only_a_visible_volume_the_caller_may_read_lists() -> TestResult {
    let v = volume().await?;
    let vol = vol_id(&v);

    // No grant on the volume.
    let other = VolumeId::from_uuid(Uuid::new_v4()).to_string();
    let (status, _) = get(&app(&v, &other)?, v.ws, &vol, "").await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A volume that is not there, and one in the trash, though the check lets both pass.
    let (status, _) = get(&app(&v, &other)?, v.ws, &other, "").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    sqlx::query("UPDATE objects SET deleted_at = now(), purge_after = now() WHERE id = $1")
        .bind(v.volume)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, _) = get(&app(&v, &vol)?, v.ws, &vol, "").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn a_read_finds_one_live_file_and_a_folder_store_gives_no_url() -> TestResult {
    let v = volume().await?;
    write(&v, "raw/a b:1.csv").await?;
    let vol = vol_id(&v);
    let app = app(&v, &vol)?;
    let file = "/raw%2Fa%20b%3A1.csv";

    // No `principals` row for the caller: no key is asked for.
    let (status, _) = get(&app, v.ws, &vol, file).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    person(&v).await?;
    let (status, body) = get(&app, v.ws, &vol, file).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["class"], "KRISHIV_FILE_URL_UNAVAILABLE");

    // Another path, a hidden folder, and the path as more than one segment.
    for path in ["/raw%2Fa", "/.staging%2Fx", "/raw/a"] {
        let (status, body) = get(&app, v.ws, &vol, path).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
    }
    for (path, class) in [
        ("/raw%2F..%2Fa", "KRISHIV_NAME_RESERVED"),
        ("/raw%2F%2Fa", "KRISHIV_FILE_PATH_INVALID"),
        ("/a%00", "KRISHIV_FILE_PATH_INVALID"),
    ] {
        let (status, body) = get(&app, v.ws, &vol, path).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        assert_eq!(body["error"]["class"], class, "{path}");
    }

    // Another volume, with and without a grant on it.
    let other = VolumeId::from_uuid(Uuid::new_v4()).to_string();
    let (status, _) = get(&app, v.ws, &other, file).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = get(&self::app(&v, &other)?, v.ws, &other, file).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

/// Runs `sql` on the volume's file at `raw/a.csv`, a moment after a read has seen its copy pending.
async fn soon(v: &Vol, sql: &'static str) -> TestResult {
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let done = sqlx::query(sql).bind(v.volume).execute(&mut *tx).await?;
    assert_eq!(done.rows_affected(), 1);
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_read_right_after_a_commit_names_the_copied_object() -> TestResult {
    const COPIED: &str = "UPDATE volume_files SET head_object = 'w/v/1/' || path, copied_etag = 'e1' \
         WHERE volume_id = $1 AND path = 'raw/a.csv'";
    let v = volume().await?;
    person(&v).await?;
    write(&v, "raw/a.csv").await?;
    let (app, vol) = (app_with_urls(&v)?, vol_id(&v));
    let (answer, copied) = tokio::join!(get(&app, v.ws, &vol, "/raw%2Fa.csv"), soon(&v, COPIED));
    copied?;
    let (status, body) = answer?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let url = body["url"].as_str().unwrap_or_default();
    let at_path = "http://files.example.com/lake/w/v/1/raw/a.csv?";
    assert!(url.starts_with(at_path), "{url}");
    Ok(())
}

#[tokio::test]
async fn another_modules_read_gets_the_recorded_etag_and_a_look_gets_the_writer() -> TestResult {
    const COPIED: &str = "UPDATE volume_files SET head_object = 'w/v/1/' || path, copied_etag = '\"e1\"' \
         WHERE volume_id = $1 AND path = 'raw/a.csv'";
    let v = volume().await?;
    person(&v).await?;
    write(&v, "raw/a.csv").await?;
    soon(&v, COPIED).await?;
    let files = Files::new(
        v.db.store.clone(),
        Arc::new(StaticBackend::new(s3_store()?)),
        Arc::new(holds::HoldsAll),
    );
    let caller = Caller {
        org_id: v.org,
        principal_id: v.person,
    };

    // A look signs nothing and records nothing, and still says who wrote the version.
    let file = files.current(caller, v.ws, v.volume, "raw/a.csv").await?;
    assert_eq!(
        file.modified_by.and_then(|who| who.name).as_deref(),
        Some("Ana")
    );
    assert!(records(&v).await?.is_empty());

    let (mut parts, ()) = Request::builder().extension(caller).body(())?.into_parts();
    let recorder = Recorder::from_request_parts(&mut parts, &()).await?;
    // Another file has the path than the one asked for: nothing is recorded.
    let other = Some(uuid::Uuid::from_u128(1));
    let refused = files
        .download(caller, v.ws, v.volume, "raw/a.csv", 60, other, &recorder)
        .await;
    assert!(refused.is_err());
    assert!(records(&v).await?.is_empty());
    let (_, etag) = files
        .download(caller, v.ws, v.volume, "raw/a.csv", 60, None, &recorder)
        .await?;
    assert_eq!(etag.as_deref(), Some("\"e1\""));
    Ok(())
}

#[tokio::test]
async fn a_read_of_a_staged_object_gets_that_objects_etag() -> TestResult {
    // The path still holds an older object, with an `ETag` of its own.
    const OLDER: &str = "UPDATE volume_files SET copied_etag = 'e0' \
         WHERE volume_id = $1 AND path = 'raw/a.csv'";
    let v = volume().await?;
    person(&v).await?;
    write(&v, "raw/a.csv").await?;
    soon(&v, OLDER).await?;
    let files = Files::new(
        v.db.store.clone(),
        Arc::new(StaticBackend::new(s3_store()?)),
        Arc::new(holds::HoldsAll),
    );
    let caller = Caller {
        org_id: v.org,
        principal_id: v.person,
    };
    let (mut parts, ()) = Request::builder().extension(caller).body(())?.into_parts();
    let recorder = Recorder::from_request_parts(&mut parts, &()).await?;
    let (read, etag) = files
        .download(caller, v.ws, v.volume, "raw/a.csv", 60, None, &recorder)
        .await?;
    assert!(read.url.contains("/.staging/"), "{}", read.url);
    assert_eq!(etag.as_deref(), Some("e1"));

    // The handle goes while its copy is still to be made: the older object's `ETag` does not stand in.
    soon(&v, "DELETE FROM file_write_handles WHERE file_id IN (SELECT id FROM volume_files WHERE volume_id = $1)")
        .await?;
    let refused = files
        .download(caller, v.ws, v.volume, "raw/a.csv", 60, None, &recorder)
        .await;
    assert!(refused.is_err(), "a staged object with no ETag was read");
    Ok(())
}

#[tokio::test]
async fn a_read_waits_two_seconds_for_a_copy_then_names_the_staged_object() -> TestResult {
    let v = volume().await?;
    person(&v).await?;
    write(&v, "raw/a.csv").await?;
    let app = app_with_urls(&v)?;
    let started = Instant::now();
    let (status, body) = get(&app, v.ws, &vol_id(&v), "/raw%2Fa.csv").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(started.elapsed() >= Duration::from_secs(2));
    let url = body["url"].as_str().unwrap_or_default();
    let staged = "http://files.example.com/lake/w/v/1/.staging/";
    assert!(url.starts_with(staged), "{url}");
    Ok(())
}

#[tokio::test]
async fn a_store_that_gives_no_url_refuses_a_read_before_the_wait_for_a_copy() -> TestResult {
    let v = volume().await?;
    person(&v).await?;
    write(&v, "raw/a.csv").await?;
    let vol = vol_id(&v);
    let no_address = StaticBackend::new(s3_store()?.without_public_endpoint());
    let no_address = mounted(router(&v, "read", &vol)?, &v, no_address)?;
    for (store, app) in [("folder", app(&v, &vol)?), ("no address", no_address)] {
        let started = Instant::now();
        let (status, body) = get(&app, v.ws, &vol, "/raw%2Fa.csv").await?;
        let took = started.elapsed();
        assert_eq!(status, StatusCode::CONFLICT, "{store}: {body}");
        assert_eq!(
            body["error"]["class"], "KRISHIV_FILE_URL_UNAVAILABLE",
            "{store}"
        );
        // The waits alone take 2 s.
        assert!(took < Duration::from_secs(2), "{store}: {took:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_file_deleted_while_a_read_waits_is_not_found() -> TestResult {
    const DELETED: &str = "UPDATE volume_files SET deleted_at = clock_timestamp() \
         WHERE volume_id = $1 AND path = 'raw/a.csv'";
    let v = volume().await?;
    person(&v).await?;
    write(&v, "raw/a.csv").await?;
    let (app, vol) = (app_with_urls(&v)?, vol_id(&v));
    let (answer, deleted) = tokio::join!(get(&app, v.ws, &vol, "/raw%2Fa.csv"), soon(&v, DELETED));
    deleted?;
    assert_eq!(answer?.0, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn the_content_is_read_from_a_store_without_urls_and_leaves_a_record() -> TestResult {
    let v = volume().await?;
    person(&v).await?;
    write(&v, "raw/a.csv").await?;
    let folder = Folder::new();
    let files = Files::new(
        v.db.store.clone(),
        Arc::new(folder.backend.clone()),
        Arc::new(holds::HoldsAll),
    );
    let caller = Caller {
        org_id: v.org,
        principal_id: v.person,
    };
    let recorder = Recorder::default();
    let read = async |path: &str, max: u64| {
        files
            .content(caller, v.ws, v.volume, path, max, &recorder)
            .await
            .map_err(|e| e.code())
    };
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let staged: String =
        sqlx::query_scalar("SELECT head_object FROM volume_files WHERE volume_id = $1")
            .bind(v.volume)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    folder.put(&staged, b"a,b")?;

    // The staged object is read as it is, without the wait for its copy.
    assert_eq!(read("raw/a.csv", 3).await, Ok(b"a,b".to_vec()));
    assert_eq!(read("raw/a.csv", 2).await, Err(ErrorCode::InvalidRequest));
    assert_eq!(read("raw/b.csv", 3).await, Err(ErrorCode::NotFound));
    assert_eq!(read("raw/../a", 3).await, Err(ErrorCode::InvalidRequest));
    assert_eq!(count(&records(&v).await?, "file.download", "allowed"), 1);
    Ok(())
}

#[tokio::test]
async fn the_content_of_a_file_whose_copy_ends_meanwhile_is_read_at_its_path() -> TestResult {
    const COPIED: &str = "UPDATE volume_files SET head_object = 'w/v/1/' || path, copied_etag = 'e1' \
         WHERE volume_id = $1 AND path = 'raw/a.csv'";
    let v = volume().await?;
    person(&v).await?;
    write(&v, "raw/a.csv").await?;
    // The staged object is gone already, as after the copy worker's delete.
    let folder = Folder::new();
    folder.put("w/v/1/raw/a.csv", b"a,b")?;
    let files = Files::new(
        v.db.store.clone(),
        Arc::new(folder.backend.clone()),
        Arc::new(holds::HoldsAll),
    );
    let caller = Caller {
        org_id: v.org,
        principal_id: v.person,
    };
    let recorder = Recorder::default();
    let (bytes, copied) = tokio::join!(
        files.content(caller, v.ws, v.volume, "raw/a.csv", 3, &recorder),
        soon(&v, COPIED)
    );
    copied?;
    assert_eq!(bytes?, b"a,b");
    Ok(())
}

#[tokio::test]
async fn a_delete_takes_the_version_the_caller_read_and_frees_the_path() -> TestResult {
    let v = volume().await?;
    person(&v).await?;
    let first = write(&v, "raw/a.csv").await?;
    let vol = vol_id(&v);
    let app = granted(&v, "write", &vol)?;
    let delete = async |path: &str, version: &str| {
        call(
            &app,
            "DELETE",
            v.ws,
            &vol,
            &format!("/{path}?if_version={version}"),
        )
        .await
    };
    let token = first.version_token.to_string();

    let (status, body) = delete("raw%2Fa.csv", &Uuid::new_v4().to_string()).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["class"], "KRISHIV_FILE_CHANGED");
    for bad in ["", "?if_version=x", "?if_version=&x=1"] {
        let (status, body) =
            call(&app, "DELETE", v.ws, &vol, &format!("/raw%2Fa.csv{bad}")).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    assert_eq!(
        delete("raw%2Fb.csv", &token).await?.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        delete(".staging%2Fx", &token).await?.0,
        StatusCode::NOT_FOUND
    );
    let (status, body) = delete("raw%2F..%2Fa.csv", &token).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["class"], "KRISHIV_NAME_RESERVED");

    let (status, body) = delete("raw%2Fa.csv", &token).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let gone: DeleteAnswer = serde_json::from_value(body)?;
    assert_eq!(gone.file_id, FileId::from_uuid(first.file_id));
    assert_ne!(gone.version, first.version_token);
    // The copy loop has the delete to run.
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let waiting: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM file_versions WHERE kind = 'delete' AND state = 'pending'",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(waiting, 1);

    // A repeat deletes nothing: no file is there, then another one is.
    assert_eq!(
        delete("raw%2Fa.csv", &token).await?.0,
        StatusCode::NOT_FOUND
    );
    let second = write(&v, "raw/a.csv").await?;
    assert_ne!(second.file_id, first.file_id);
    assert_eq!(delete("raw%2Fa.csv", &token).await?.0, StatusCode::CONFLICT);
    // One record of the delete that happened; each that found nothing or a change since left a failed one.
    let records = records(&v).await?;
    assert_eq!(count(&records, "file.delete", "allowed"), 1, "{records:?}");
    assert!(count(&records, "file.delete", "failed") >= 2, "{records:?}");
    Ok(())
}

#[tokio::test]
async fn a_delete_needs_write_on_a_visible_volume() -> TestResult {
    let v = volume().await?;
    person(&v).await?;
    let first = write(&v, "a").await?;
    let at = format!("/a?if_version={}", first.version_token);
    let vol = vol_id(&v);
    let (status, _) = call(&app(&v, &vol)?, "DELETE", v.ws, &vol, &at).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let other = VolumeId::from_uuid(Uuid::new_v4()).to_string();
    let (status, _) = call(&granted(&v, "write", &other)?, "DELETE", v.ws, &other, &at).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn an_agent_deletes_nothing() -> TestResult {
    let v = volume().await?;
    let first = write(&v, "a").await?;
    let at = format!("/a?if_version={}", first.version_token);
    let vol = vol_id(&v);
    let app = granted(&v, "write", &vol)?;
    // Not a principal at all, then an agent.
    for _ in 0..2 {
        let (status, body) = call(&app, "DELETE", v.ws, &vol, &at).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let mut tx = v.db.store.organization(v.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'agent', 'bot', 'bot') \
             ON CONFLICT DO NOTHING",
        )
        .bind(v.org)
        .bind(v.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let path = FilePath::new("a")?;
    assert!(files::find(&mut tx, v.volume, &path).await?.is_some());
    Ok(())
}

#[tokio::test]
async fn a_file_s_versions_and_the_files_deleted_at_its_path() -> TestResult {
    let v = volume().await?;
    person(&v).await?;
    let first = write(&v, "raw/a.csv").await?;
    let vol = vol_id(&v);
    let reads = app(&v, &vol)?;
    let at = "/raw%2Fa.csv/versions";

    let (status, body) = get(&reads, v.ws, &vol, at).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.get("deleted"), None);
    let live: FileVersionList = serde_json::from_value(body)?;
    let [only] = live.versions.as_slice() else {
        return Err(format!("{live:?}").into());
    };
    assert_eq!((only.version.as_str(), only.size), ("s1", Some(3)));
    assert!(only.current);
    let writer = only.written_by.as_ref().ok_or("no writer")?;
    assert_eq!(writer.id, PersonId::from_uuid(v.person).to_string());
    assert_eq!(live.next_page_token, None);

    let deletes = granted(&v, "write", &vol)?;
    let delete = async |token: Uuid| {
        let query = format!("/raw%2Fa.csv?if_version={token}");
        call(&deletes, "DELETE", v.ws, &vol, &query).await
    };
    assert_eq!(delete(first.version_token).await?.0, StatusCode::OK);
    assert_eq!(get(&reads, v.ws, &vol, at).await?.0, StatusCode::NOT_FOUND);
    let second = write(&v, "raw/a.csv").await?;
    let (status, body) = delete(second.version_token).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let gone: DeleteAnswer = serde_json::from_value(body)?;

    // One a page: the newest delete, with what an undelete names, then the one before.
    let page = format!("{at}?deleted=true&page_size=1");
    let (status, body) = get(&reads, v.ws, &vol, &page).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let newest: FileVersionList = serde_json::from_value(body)?;
    assert!(newest.versions.is_empty());
    let [file] = newest.deleted.as_slice() else {
        return Err(format!("{newest:?}").into());
    };
    assert_eq!((file.file_id, file.version), (gone.file_id, gone.version));
    assert_eq!((file.versions.len(), file.more_versions), (1, false));
    assert!(file.versions.iter().all(|n| !n.current));
    let token = newest.next_page_token.ok_or("no token")?;
    let token = token.as_str();
    let (_, body) = get(&reads, v.ws, &vol, &format!("{page}&page_token={token}")).await?;
    let older: FileVersionList = serde_json::from_value(body)?;
    let ids: Vec<_> = older.deleted.iter().map(|f| f.file_id).collect();
    assert_eq!(ids, [FileId::from_uuid(first.file_id)]);
    assert_eq!(older.next_page_token, None);

    // The token is this path's and this list's.
    for other in [
        format!("/b/versions?deleted=true&page_token={token}"),
        format!("{at}?page_token={token}"),
        format!("{at}?deleted=maybe"),
        "/raw%2F%2Fa/versions".to_owned(),
    ] {
        let (status, body) = get(&reads, v.ws, &vol, &other).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{other}: {body}");
    }
    Ok(())
}

#[tokio::test]
async fn the_versions_page_and_need_read_on_a_visible_file() -> TestResult {
    let v = volume().await?;
    let first = write(&v, "a").await?;
    // A second version.
    let path = FilePath::new("a")?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let cut = Cut {
        volume_id: v.volume,
        path: &path,
        principal_id: v.person,
        if_version: Some(first.version_token),
        replace_head: false,
        lifetime: MAX_LIFETIME,
    };
    let handle = handles::cut(&mut tx, &cut).await?;
    let staged = Staged {
        etag: "e2",
        size: 4,
        checksum: Some("sha2"),
    };
    handles::commit(&mut tx, handle.file_id, handle.id, &staged).await?;
    tx.commit().await?;

    let vol = vol_id(&v);
    let reads = app(&v, &vol)?;
    let (_, body) = get(&reads, v.ws, &vol, "/a/versions?page_size=1").await?;
    let page: FileVersionList = serde_json::from_value(body)?;
    let token = page.next_page_token.ok_or("no token")?;
    let next = format!("/a/versions?page_size=1&page_token={}", token.as_str());
    let (_, body) = get(&reads, v.ws, &vol, &next).await?;
    let rest: FileVersionList = serde_json::from_value(body)?;
    let names: Vec<_> = page
        .versions
        .iter()
        .chain(&rest.versions)
        .map(|n| (n.version.as_str(), n.size, n.current))
        .collect();
    assert_eq!(names, [("s2", Some(4), true), ("s1", Some(3), false)]);
    assert_eq!(rest.next_page_token, None);

    for hidden in [
        "/.versions%2Fa/versions",
        "/.staging%2Fa/versions?deleted=true",
    ] {
        let (status, _) = get(&reads, v.ws, &vol, hidden).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{hidden}");
    }
    let (status, _) = get(&granted(&v, "write", &vol)?, v.ws, &vol, "/a/versions").await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let other = VolumeId::from_uuid(Uuid::new_v4()).to_string();
    let (status, _) = get(&app(&v, &other)?, v.ws, &other, "/a/versions").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

/// Holds `read` on the folders under one prefix alone.
struct UnderFolder(&'static str);

impl HoldsCheck for UnderFolder {
    fn holds<'a>(
        &'a self,
        _: &'a Caller,
        verb: &'static str,
        kind: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async move {
            let inside = params
                .iter()
                .any(|(n, v)| n == "path" && v.starts_with(self.0));
            Ok((verb, kind) == ("read", "volume") && inside)
        })
    }
}

#[tokio::test]
async fn a_list_answers_only_a_prefix_the_caller_holds() -> TestResult {
    let v = volume().await?;
    write(&v, "in/x.csv").await?;
    write(&v, "out/y.csv").await?;
    let vol = vol_id(&v);
    let files = Files::new(
        v.db.store.clone(),
        Arc::new(Folder::new().backend.clone()),
        Arc::new(UnderFolder("in/")),
    );
    let app = mount_files(router(&v, "read", &vol)?, &files)?.finish((), FrameConfig::default())?;
    let (status, _) = get(&app, v.ws, &vol, "?prefix=in/").await?;
    assert_eq!(status, StatusCode::OK);
    for query in ["", "?prefix=out/", "?prefix=in", "?delimiter=/"] {
        let (status, _) = get(&app, v.ws, &vol, query).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{query}");
    }
    Ok(())
}

/// Holds every prefix under one of these folders.
struct UnderAny(&'static [&'static str]);

impl HoldsCheck for UnderAny {
    fn holds<'a>(
        &'a self,
        _: &'a Caller,
        _: &'static str,
        _: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async move {
            Ok(params
                .iter()
                .any(|(n, v)| n == "path" && self.0.iter().any(|f| v.starts_with(f))))
        })
    }
}

/// A `read` grant row to the caller on the folder `prefix`.
async fn folder_grant(v: &Vol, prefix: &str) -> TestResult {
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    sqlx::query(
        "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
         VALUES ($1, $2, gen_random_uuid(), 'volume_path', $3, 'READ', '', $4, $4)",
    )
    .bind(v.org)
    .bind(v.ws)
    .bind(format!("{}/{prefix}", v.volume))
    .bind(v.person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Every page of `query`, one entry each: the file paths and the folders, as they came.
async fn walk(app: &Router, v: &Vol, query: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let mut seen = Vec::new();
    let mut token = String::new();
    for _ in 0..20 {
        let uri = format!("{query}{token}");
        let (status, body) = get(app, v.ws, &vol_id(v), &uri).await?;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        let next = body["next_page_token"].as_str().map(str::to_owned);
        let list: FileList = serde_json::from_value(body)?;
        assert!(list.files.len() + list.folders.len() <= 1, "{uri}");
        seen.extend(list.files.into_iter().map(|f| f.path));
        seen.extend(list.folders);
        match next {
            Some(next) => token = format!("&page_token={next}"),
            None => return Ok(seen),
        }
    }
    Err("the list does not end".into())
}

#[tokio::test]
async fn a_list_above_the_granted_folders_shows_them_alone() -> TestResult {
    let v = volume().await?;
    for path in [
        "a.csv",
        "in/x.csv",
        "in/sub/y.csv",
        "mid/z.csv",
        "out/deep/q.csv",
        "out/no.csv",
        "zz.csv",
    ] {
        write(&v, path).await?;
    }
    person(&v).await?;
    // One nested in another, one with no file, one two levels down.
    for folder in ["in/", "in/sub/", "empty/", "out/deep/"] {
        folder_grant(&v, folder).await?;
    }
    let files = Files::new(
        v.db.store.clone(),
        Arc::new(Folder::new().backend.clone()),
        Arc::new(UnderAny(&["in/", "empty/", "out/deep/"])),
    );
    let app = mount_files(router(&v, "read", &vol_id(&v))?, &files)?
        .finish((), FrameConfig::default())?;
    let all = ["in/sub/y.csv", "in/x.csv", "out/deep/q.csv"];
    assert_eq!(walk(&app, &v, "?page_size=1").await?, all);
    assert_eq!(walk(&app, &v, "?page_size=1&prefix=i").await?, all[..2]);
    assert_eq!(walk(&app, &v, "?page_size=1&prefix=out/").await?, all[2..]);
    assert_eq!(
        walk(&app, &v, "?page_size=1&delimiter=/").await?,
        ["in/", "out/"]
    );
    assert_eq!(
        walk(&app, &v, "?page_size=1&delimiter=/&prefix=out/").await?,
        ["out/deep/"]
    );
    for query in ["?prefix=mid/", "?prefix=a", "?delimiter=/&prefix=z"] {
        let (status, _) = get(&app, v.ws, &vol_id(&v), query).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{query}");
    }
    Ok(())
}

/// Answers as the platform's check does, on a connection of the store's pool.
struct FromThePool(krishiv_platform_store::Store, Uuid, Uuid);

impl HoldsCheck for FromThePool {
    fn holds<'a>(
        &'a self,
        _: &'a Caller,
        _: &'static str,
        _: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async move {
            let tx = self.0.workspace(self.1, self.2).await;
            let tx = tx.map_err(|_| ApiError::new(ErrorCode::Internal, "No connection."))?;
            drop(tx);
            Ok(params.iter().any(|(n, v)| n == "path" && v == "in/"))
        })
    }
}

/// More listings at once than the pool has connections: none holds one while it asks for another.
#[tokio::test]
async fn listings_of_granted_folders_do_not_stall_the_pool() -> TestResult {
    let v = volume().await?;
    write(&v, "in/x.csv").await?;
    person(&v).await?;
    folder_grant(&v, "in/").await?;
    let files = Files::new(
        v.db.store.clone(),
        Arc::new(Folder::new().backend.clone()),
        Arc::new(FromThePool(v.db.store.clone(), v.org, v.ws)),
    );
    let app = mount_files(router(&v, "read", &vol_id(&v))?, &files)?
        .finish((), FrameConfig::default())?;
    let vol = vol_id(&v);
    let one = || get(&app, v.ws, &vol, "");
    let answers = tokio::join!(one(), one(), one(), one(), one(), one(), one(), one());
    for answer in <[_; 8]>::from(answers) {
        let (status, body) = answer?;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    Ok(())
}
