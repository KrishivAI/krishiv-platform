// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J15 Data in: a person brings data in by volume, upload and an external Postgres that is registered and browsed (not queried in 0.2). Checkpoint: Sat 01-23.

use axum::http::{Method, StatusCode};
use krishiv_platform_catalog::volumes::api::{FileRead, UploadAnswer};
use krishiv_platform_ext::storage::{PartUrl, checksum};
use krishiv_platform_ext_tests::http::{get_from, put_to};
use krishiv_platform_ext_tests::minio::{ENDPOINT_VAR, Minio, REGION};
use platformd::object_store::{ObjectStoreConfig, StoreKeys};
use serde_json::json;

use super::common::{Install, Step, pending};

#[test]
#[ignore = "DI-1"]
fn s01_a_resumable_upload_survives_a_cut() -> Step {
    pending(
        "DI-1",
        "a volume is created and an upload of a large file resumes after an interruption",
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "DI-1: reading by a statement needs the engine; upload, list and read run"]
async fn s02_the_file_is_readable() -> Step {
    let minio = Minio::new().await.map_err(|e| e.to_string())?;
    let install = Install::start_with(Some(ObjectStoreConfig {
        endpoint: std::env::var(ENDPOINT_VAR)?,
        public_endpoint: None,
        bucket: minio.bucket().to_owned(),
        make_bucket: false,
        region: REGION.to_owned(),
        keys: StoreKeys::Static,
        access_key_id: minio.root_key().access_key_id.clone(),
        secret_access_key: minio.root_key().secret_access_key.clone(),
    }))
    .await?;
    let files = install.volume().await?;
    let bytes = b"id,name\n1,a\n";
    let upload = json!({"path": "raw/a.csv", "size": bytes.len(),
        "parts": [{"number": 1, "size": bytes.len(), "sha256": checksum::full_sha256(bytes)}]});
    let answer: UploadAnswer = serde_json::from_value(
        install
            .admin(Method::POST, &format!("{files}:upload"), Some(&upload))
            .await?
            .expect(StatusCode::CREATED)?,
    )?;
    let part = answer.parts.first().ok_or("one part")?;
    let url = PartUrl {
        url: part.url.clone(),
        headers: part.headers.clone(),
    };
    let (status, etag) = put_to(&url, bytes).await.map_err(|e| e.to_string())?;
    assert_eq!(status, 200);
    let complete = json!({"handle": answer.handle,
        "parts": [{"number": 1, "etag": etag.ok_or("no ETag")?}]});
    install
        .admin(Method::POST, &format!("{files}:complete"), Some(&complete))
        .await?
        .expect(StatusCode::OK)?;
    let list = install
        .admin(Method::GET, &files, None)
        .await?
        .expect(StatusCode::OK)?;
    assert!(list.to_string().contains("raw/a.csv"), "{list}");
    let read: FileRead = serde_json::from_value(
        install
            .admin(Method::GET, &format!("{files}/raw%2Fa.csv"), None)
            .await?
            .expect(StatusCode::OK)?,
    )?;
    let got = get_from(&read.url).await.map_err(|e| e.to_string())?;
    assert_eq!((got.status, got.body.as_slice()), (200, &bytes[..]));
    install.stop().await
}

#[test]
#[ignore = "CR-1"]
fn s03_the_secret_is_never_returned() -> Step {
    pending(
        "CR-1",
        "a Postgres password is stored in the secrets store and never returned by the API",
    )
}

#[test]
#[ignore = "DI-2"]
fn s04_a_postgres_is_registered() -> Step {
    pending(
        "DI-2",
        "an external Postgres is registered as a foreign catalog",
    )
}

#[test]
#[ignore = "DI-2"]
fn s05_browsing_lists_the_tables() -> Step {
    pending("DI-2", "browsing lists its schemas, tables and columns")
}

#[test]
#[ignore = "DI-2"]
fn s06_statistics_show_row_counts() -> Step {
    pending(
        "DI-2",
        "statistics show the row counts the Postgres reports",
    )
}

#[test]
#[ignore = "DI-2"]
fn s07_describe_shows_the_columns() -> Step {
    pending(
        "DI-2",
        "DESCRIBE of a foreign table shows its columns and types",
    )
}

#[test]
#[ignore = "DI-2"]
fn s08_a_query_is_refused_clearly() -> Step {
    pending(
        "DI-2",
        "a query against a foreign table is refused with the documented not-yet-supported error",
    )
}

#[test]
#[ignore = "DI-2"]
fn s09_a_metric_view_is_created_and_read() -> Step {
    pending("DI-2", "a metric view is created and read")
}

#[test]
#[ignore = "PG-1"]
fn s10_the_pages_show_all_three() -> Step {
    pending(
        "PG-1",
        "the catalog pages show the volume, the foreign catalog and the metric view",
    )
}
