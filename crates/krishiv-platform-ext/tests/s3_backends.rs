// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `static` and `sts` backends against a scripted transport: the requests they build and how they read the
//! answers (the MinIO runs are in `krishiv-platform-ext-tests`).
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a test fixture that does not parse, or an answer of the wrong shape, fails the test at once"
)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use krishiv_platform_ext::storage::sigv4::{HttpRequest, Method};
use krishiv_platform_ext::storage::{
    AccessMode, Caller, Copied, CopyChecksum, CopyGuard, CopyRequest, HttpResponse, KeyCut,
    KeyGrant, KeyMode, KeyRecorder, KeyRequest, PartSpec, Prefix, RecordError, S3Store,
    S3Transport, StaticBackend, StorageBackend, StorageError, StsBackend, TargetCondition,
    VendedKey,
};

/// Keeps each record; after [`Kept::refuse`] it fails instead.
#[derive(Debug, Default)]
struct Kept {
    cuts: Mutex<Vec<KeyCut>>,
    refuses: AtomicBool,
}

impl Kept {
    fn refuse(&self, refuses: bool) {
        self.refuses.store(refuses, Ordering::Relaxed);
    }

    fn cuts(&self) -> Vec<KeyCut> {
        self.cuts.lock().unwrap().clone()
    }
}

impl KeyRecorder for Kept {
    async fn record(&self, cut: KeyCut) -> Result<(), RecordError> {
        if self.refuses.load(Ordering::Relaxed) {
            return Err("no database".into());
        }
        self.cuts.lock().unwrap().push(cut);
        Ok(())
    }
}

/// Answers with the scripted responses in order and records every request.
#[derive(Debug, Default)]
struct Script {
    answers: Mutex<VecDeque<Result<HttpResponse, std::io::Error>>>,
    sent: Mutex<Vec<HttpRequest>>,
}

impl Script {
    fn new(answers: Vec<(u16, &str)>) -> Self {
        Self {
            answers: Mutex::new(
                answers
                    .into_iter()
                    .map(|(status, body)| {
                        Ok(HttpResponse {
                            status,
                            headers: Vec::new(),
                            body: body.as_bytes().to_vec(),
                        })
                    })
                    .collect(),
            ),
            sent: Mutex::default(),
        }
    }

    fn from(answers: Vec<HttpResponse>) -> Self {
        Self {
            answers: Mutex::new(answers.into_iter().map(Ok).collect()),
            sent: Mutex::default(),
        }
    }

    fn sent(&self) -> Vec<HttpRequest> {
        self.sent.lock().unwrap().clone()
    }
}

impl S3Transport for &Script {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, std::io::Error> {
        self.sent.lock().unwrap().push(request);
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(std::io::Error::other("no scripted answer")))
    }
}

fn platform_key() -> VendedKey {
    VendedKey {
        access_key_id: "AKIDPLATFORM".to_owned(),
        secret_access_key: "platform-secret".to_owned(),
        session_token: None,
        expires_at: None,
    }
}

fn t0() -> jiff::Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

fn t11() -> jiff::Timestamp {
    "2026-12-01T10:11:00Z".parse().unwrap()
}

fn store(script: &Script) -> S3Store<&Script> {
    S3Store::new(
        script,
        "http://minio:9000",
        "us-east-1",
        "lake",
        "root",
        platform_key(),
    )
    .unwrap()
    .with_clock(t0)
}

/// The two writes only `platformd` itself makes: one key of the right shape, create-only, under the store's root and
/// signed with the store's own key; any other key is refused before a request.
#[tokio::test]
async fn the_platforms_own_writes_are_create_only_and_of_one_shape() {
    let script = Script::new(vec![(200, ""), (412, ""), (200, ""), (412, "")]);
    let store = store(&script);
    let data = Prefix::key("o/a/w/b/c/c1/t/t1/data/part-0.parquet").unwrap();
    let staged = Prefix::key("system/product_events/_staging/1.ndjson").unwrap();
    store.put_new_data(&data, b"PAR1".to_vec()).await.unwrap();
    assert!(matches!(
        store.put_new_data(&data, b"x".to_vec()).await,
        Err(StorageError::AlreadyExists { .. })
    ));
    store
        .put_staged_events(&staged, b"{}\n".to_vec())
        .await
        .unwrap();
    assert!(matches!(
        store.put_staged_events(&staged, b"x".to_vec()).await,
        Err(StorageError::AlreadyExists { .. })
    ));
    for (put, key) in script.sent().iter().zip([&data, &data, &staged, &staged]) {
        assert_eq!(put.url(), format!("http://minio:9000/lake/root/{key}"));
        assert_eq!(put.header("if-none-match"), Some("*"));
        assert!(
            put.header("authorization")
                .unwrap()
                .contains("AKIDPLATFORM")
        );
        assert_eq!(put.header("x-amz-security-token"), None);
    }
    for refused in [
        "o/a/w/b/c/c1/t/t1/metadata/v1.json",
        "o/a/w/b/c/c1/t/t1/data/x/y.parquet",
        "o/a/w/b/c/c1/t/t1/data/.tmp",
        "o/a/w/b/v/v1/.staging/h",
        "system/product_events/_staging/x/1.ndjson",
        "system/product_events/_staging/.tmp",
        "system/product_events/1.ndjson",
    ] {
        let key = Prefix::key(refused).unwrap();
        assert!(
            matches!(
                store.put_new_data(&key, Vec::new()).await,
                Err(StorageError::WrongShape { .. })
            ) && matches!(
                store.put_staged_events(&key, Vec::new()).await,
                Err(StorageError::WrongShape { .. })
            ),
            "{refused}"
        );
    }
    assert_eq!(script.sent().len(), 4);
}

#[tokio::test]
async fn a_bucket_is_made_once_and_never_taken_from_someone_else() {
    let owned = "<Error><Code>BucketAlreadyOwnedByYou</Code></Error>";
    let taken = "<Error><Code>BucketAlreadyExists</Code></Error>";
    let script = Script::new(vec![(200, ""), (409, owned), (409, taken)]);
    let backend = StaticBackend::new(store(&script));
    assert!(backend.make_bucket().await.unwrap());
    assert!(!backend.make_bucket().await.unwrap());
    let refused = backend.make_bucket().await;
    assert!(
        matches!(
            &refused,
            Err(StorageError::Refused { operation: "CreateBucket", key, status: 409, code })
                if key == "lake" && code == "BucketAlreadyExists"
        ),
        "{refused:?}"
    );
    for request in script.sent() {
        assert_eq!(
            (request.method, request.path.as_str()),
            (Method::Put, "/lake")
        );
        assert!(request.query.is_empty() && request.body.is_empty());
    }

    // A region other than S3's first is named in the body.
    let script = Script::new(vec![(200, "")]);
    let there = S3Store::new(
        &script,
        "http://minio:9000",
        "eu-west-1",
        "lake",
        "",
        platform_key(),
    )
    .unwrap();
    assert!(there.make_bucket().await.unwrap());
    let body = String::from_utf8(script.sent()[0].body.clone()).unwrap();
    assert!(
        body.contains("<LocationConstraint>eu-west-1</LocationConstraint>"),
        "{body}"
    );
}

const PRINCIPAL: &str = "usr_0123456789abcdefghijklmnop";
const OBJECT: &str = "tbl_abcdefghijklmnopqrstuvwxyz";

fn request(mode: AccessMode, caller: Caller) -> KeyRequest {
    KeyRequest {
        org_id: "o1".to_owned(),
        workspace_id: "w1".to_owned(),
        principal_id: PRINCIPAL.to_owned(),
        object_id: OBJECT.to_owned(),
        prefix: Prefix::folder("o/o1/w/w1/t/t1").unwrap(),
        mode,
        caller,
        member_id: Some("m1".to_owned()),
        support_id: "s1".to_owned(),
    }
}

fn query(request: &HttpRequest, name: &str) -> Option<String> {
    request
        .query
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.clone())
}

const PAGE_1: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Name>lake</Name><KeyCount>3</KeyCount>
<IsTruncated>true</IsTruncated><NextContinuationToken>tok&amp;1</NextContinuationToken>
<Contents><Key>root/t/b%2Bc+d</Key><Size>7</Size></Contents>
<Contents><Key>root/t/dir/</Key><Size>0</Size></Contents>
<Contents><Key>root/t/a</Key><Size>3</Size></Contents></ListBucketResult>"#;

const PAGE_2: &str = r#"<ListBucketResult><IsTruncated>false</IsTruncated>
<Contents><Key>root/t/z</Key><Size>1</Size></Contents></ListBucketResult>"#;

#[tokio::test]
async fn static_lists_every_page_under_the_root() {
    let script = Script::new(vec![(200, PAGE_1), (200, PAGE_2)]);
    let backend = StaticBackend::new(store(&script));
    let listed = backend.list(&Prefix::folder("t").unwrap()).await.unwrap();
    let keys: Vec<_> = listed.iter().map(|e| (e.key.as_str(), e.size)).collect();
    assert_eq!(keys, vec![("t/a", 3), ("t/b+c d", 7), ("t/z", 1)]);

    let sent = script.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].method, Method::Get);
    assert_eq!(sent[0].path, "/lake");
    assert_eq!(query(&sent[0], "prefix").as_deref(), Some("root/t/"));
    assert_eq!(query(&sent[0], "encoding-type").as_deref(), Some("url"));
    assert_eq!(query(&sent[0], "continuation-token"), None);
    assert_eq!(
        query(&sent[1], "continuation-token").as_deref(),
        Some("tok&1")
    );
    let auth = sent[0].header("authorization").unwrap();
    assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIDPLATFORM/20261201/us-east-1/s3/"));
    assert!(sent[0].header("x-amz-content-sha256").is_some());
}

/// A page may hold folder markers only, which are not objects: it does not end the listing.
#[tokio::test]
async fn static_lists_some_objects_and_stops() {
    const MARKERS: &str = r"<ListBucketResult><IsTruncated>true</IsTruncated>
<NextContinuationToken>tok0</NextContinuationToken>
<Contents><Key>root/t/</Key><Size>0</Size></Contents></ListBucketResult>";
    let folder = Prefix::folder("t").unwrap();
    let script = Script::new(vec![(200, MARKERS), (200, PAGE_1), (200, PAGE_2)]);
    let backend = StaticBackend::new(store(&script));
    let listed = backend.list_some(&folder, 2).await.unwrap();
    let keys: Vec<_> = listed.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(keys, vec!["t/a", "t/b+c d"]);
    let sent = script.sent();
    assert_eq!(sent.len(), 2);
    for request in &sent {
        assert_eq!(query(request, "max-keys").as_deref(), Some("2"));
    }

    let script = Script::new(vec![(200, PAGE_1), (200, PAGE_2)]);
    let backend = StaticBackend::new(store(&script));
    assert_eq!(backend.list_some(&folder, 5000).await.unwrap().len(), 3);
    assert_eq!(
        query(&script.sent()[0], "max-keys").as_deref(),
        Some("1000")
    );
}

#[tokio::test]
async fn an_exact_key_lists_only_itself() {
    let body = r#"<ListBucketResult><IsTruncated>false</IsTruncated>
<Contents><Key>root/t/a</Key><Size>3</Size></Contents>
<Contents><Key>root/t/ab</Key><Size>4</Size></Contents></ListBucketResult>"#;
    let script = Script::new(vec![(200, body)]);
    let backend = StaticBackend::new(store(&script));
    let listed = backend.list(&Prefix::key("t/a").unwrap()).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].key, "t/a");
}

#[tokio::test]
async fn list_refusals_and_bad_pages_are_errors() {
    let cases = [
        (403, "<Error><Code>AccessDenied</Code></Error>"),
        (
            200,
            "<ListBucketResult><IsTruncated>true</IsTruncated></ListBucketResult>",
        ),
        (
            200,
            "<ListBucketResult><Contents><Size>1</Size></Contents></ListBucketResult>",
        ),
        (
            200,
            "<ListBucketResult><Contents><Key>root/x</Key></Contents></ListBucketResult>",
        ),
        (
            200,
            "<ListBucketResult><Contents><Key>other/x</Key><Size>1</Size></Contents></ListBucketResult>",
        ),
        (
            200,
            "<ListBucketResult><Contents><Key>root/%ZZ</Key><Size>1</Size></Contents></ListBucketResult>",
        ),
    ];
    for (status, body) in cases {
        let script = Script::new(vec![(status, body)]);
        let backend = StaticBackend::new(store(&script));
        let err = backend
            .list(&Prefix::folder("x").unwrap())
            .await
            .unwrap_err();
        match (status, err) {
            (403, StorageError::Refused { code, status, .. }) => {
                assert_eq!((code.as_str(), status), ("AccessDenied", 403));
            }
            (200, StorageError::BadResponse { operation, .. }) => {
                assert_eq!(operation, "ListObjectsV2");
            }
            (_, other) => panic!("unexpected {other:?}"),
        }
    }
    let script = Script::new(vec![(200, "<ListBucketResult>")]);
    let backend = StaticBackend::new(store(&script));
    script.answers.lock().unwrap().clear();
    assert!(matches!(
        backend.list(&Prefix::folder("x").unwrap()).await,
        Err(StorageError::Io { .. })
    ));
    let script = Script::new(vec![]);
    script.answers.lock().unwrap().push_back(Ok(HttpResponse {
        status: 200,
        headers: Vec::new(),
        body: vec![0xff],
    }));
    let backend = StaticBackend::new(store(&script));
    assert!(matches!(
        backend.list(&Prefix::folder("x").unwrap()).await,
        Err(StorageError::BadResponse { .. })
    ));
}

#[tokio::test]
async fn delete_takes_a_missing_key_as_done() {
    let script = Script::new(vec![
        (204, ""),
        (404, ""),
        (403, "<Error><Code>AccessDenied</Code></Error>"),
    ]);
    let backend = StaticBackend::new(store(&script));
    let key = Prefix::key("t/a b").unwrap();
    backend.delete(&key).await.unwrap();
    backend.delete(&key).await.unwrap();
    assert!(matches!(
        backend.delete(&key).await,
        Err(StorageError::Refused { status: 403, .. })
    ));
    assert!(matches!(
        backend.delete(&Prefix::folder("t").unwrap()).await,
        Err(StorageError::WrongShape { .. })
    ));
    let sent = script.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0].method, Method::Delete);
    assert_eq!(sent[0].url(), "http://minio:9000/lake/root/t/a%20b");
}

#[tokio::test]
async fn delete_match_names_the_object_and_tells_whether_it_was_there() {
    let script = Script::new(vec![
        (204, ""),
        (412, "<Error><Code>PreconditionFailed</Code></Error>"),
        (404, "<Error><Code>NoSuchKey</Code></Error>"),
        (
            409,
            "<Error><Code>ConditionalRequestConflict</Code></Error>",
        ),
    ]);
    let backend = StaticBackend::new(store(&script));
    let key = Prefix::key("t/a").unwrap();
    assert!(backend.delete_match(&key, "\"e\"").await.unwrap());
    assert!(!backend.delete_match(&key, "\"e\"").await.unwrap());
    assert!(!backend.delete_match(&key, "\"e\"").await.unwrap());
    assert!(matches!(
        backend.delete_match(&key, "\"e\"").await,
        Err(StorageError::Refused { status: 409, .. })
    ));
    let sent = script.sent();
    assert_eq!(sent[0].method, Method::Delete);
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("if-match") && v == "\"e\"")
    );
}

fn answer(status: u16, body: &str) -> HttpResponse {
    HttpResponse {
        status,
        headers: Vec::new(),
        body: body.as_bytes().to_vec(),
    }
}

/// A `HeadObject` answer for a 3-byte source with a type and one metadata value.
fn head(etag: &str, size: u64) -> HttpResponse {
    HttpResponse {
        status: 200,
        headers: vec![
            ("ETag".to_owned(), etag.to_owned()),
            ("Content-Length".to_owned(), size.to_string()),
            ("Content-Type".to_owned(), "text/plain".to_owned()),
            ("X-Amz-Meta-Krishiv-Copy".to_owned(), "h1".to_owned()),
            ("x-amz-checksum-sha256".to_owned(), "c2hh".to_owned()),
            ("x-amz-request-id".to_owned(), "r".to_owned()),
        ],
        body: Vec::new(),
    }
}

const EMPTY: &str = "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>";
const CREATED: &str =
    "<InitiateMultipartUploadResult><UploadId>up&amp;1</UploadId></InitiateMultipartUploadResult>";
const PART: &str = "<CopyPartResult><ETag>&quot;p1&quot;</ETag><ChecksumSHA256>c2hh</ChecksumSHA256></CopyPartResult>";
const DONE: &str =
    "<CompleteMultipartUploadResult><ETag>&quot;e-1&quot;</ETag></CompleteMultipartUploadResult>";

#[tokio::test]
async fn copy_is_one_part_multipart_upload_completed_create_only() {
    let script = Script::from(vec![
        head("\"s1\"", 3),
        answer(200, EMPTY),
        answer(200, CREATED),
        answer(200, PART),
        answer(200, DONE),
    ]);
    let backend = StaticBackend::new(
        store(&script)
            .with_copy_guard(CopyGuard::List)
            .with_copy_checksum(CopyChecksum::Sha256),
    );
    let (from, to) = (Prefix::key("t/a b").unwrap(), Prefix::key("t/c").unwrap());
    let request = CopyRequest {
        metadata: vec![("krishiv-copy".to_owned(), "h2".to_owned())],
        ..CopyRequest::new(from, to)
    };
    let copied = backend.copy_with(&request).await.unwrap();
    assert_eq!(
        copied,
        Copied {
            etag: Some("\"e-1\"".to_owned()),
            version_id: None
        }
    );
    let sent = script.sent();
    let methods: Vec<_> = sent.iter().map(|r| r.method).collect();
    use Method::{Get, Head, Post, Put};
    assert_eq!(methods, vec![Head, Get, Post, Put, Post]);
    assert_eq!(sent[0].path, "/lake/root/t/a b");
    assert_eq!(sent[0].header("x-amz-checksum-mode"), Some("ENABLED"));
    assert_eq!(sent[0].header("if-match"), None);
    assert_eq!(query(&sent[1], "prefix").as_deref(), Some("root/t/c"));
    // Finding 6: one entry answers whether the exact key is there.
    assert_eq!(query(&sent[1], "max-keys").as_deref(), Some("1"));
    // CreateMultipartUpload: the source's type, the request's metadata (never the source's `h1`, finding 3),
    // SHA-256 checksums, no condition.
    assert_eq!(sent[2].path, "/lake/root/t/c");
    assert_eq!(sent[2].url(), "http://minio:9000/lake/root/t/c?uploads=");
    assert_eq!(sent[2].header("content-type"), Some("text/plain"));
    assert_eq!(sent[2].header("x-amz-meta-krishiv-copy"), Some("h2"));
    assert_eq!(sent[2].header("x-amz-request-id"), None);
    assert_eq!(sent[2].header("x-amz-checksum-algorithm"), Some("SHA256"));
    assert_eq!(sent[2].header("if-none-match"), None);
    // UploadPartCopy: part 1 of the upload, conditioned on the source's ETag.
    assert_eq!(query(&sent[3], "partNumber").as_deref(), Some("1"));
    assert_eq!(query(&sent[3], "uploadId").as_deref(), Some("up&1"));
    assert_eq!(
        sent[3].header("x-amz-copy-source"),
        Some("/lake/root/t/a%20b")
    );
    assert_eq!(sent[3].header("x-amz-copy-source-if-match"), Some("\"s1\""));
    assert_eq!(sent[3].header("if-none-match"), None);
    // CompleteMultipartUpload: create-only, naming the part's ETag and checksum.
    assert_eq!(query(&sent[4], "uploadId").as_deref(), Some("up&1"));
    assert_eq!(sent[4].header("if-none-match"), Some("*"));
    assert_eq!(
        String::from_utf8(sent[4].body.clone()).unwrap(),
        "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>&quot;p1&quot;</ETag><ChecksumSHA256>c2hh</ChecksumSHA256></Part></CompleteMultipartUpload>"
    );
}

#[tokio::test]
async fn copy_never_replaces_a_target_and_aborts_what_it_started() {
    const THERE: &str = "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>root/t/c</Key><Size>1</Size></Contents></ListBucketResult>";
    let ok_abort = || answer(204, "");
    let script = Script::from(vec![
        // The listing finds the target: no upload is started.
        head("e", 3),
        answer(200, THERE),
        // A target written between the listing and the completion: the condition refuses it; the upload is
        // aborted.
        head("e", 3),
        answer(200, EMPTY),
        answer(200, CREATED),
        answer(200, PART),
        answer(412, "<Error><Code>PreconditionFailed</Code></Error>"),
        ok_abort(),
        // The source changed after its HEAD.
        head("e", 3),
        answer(200, EMPTY),
        answer(200, CREATED),
        answer(412, "<Error><Code>PreconditionFailed</Code></Error>"),
        ok_abort(),
        // A completion that fails after its 200; the abort fails too, and the copy's own error is the answer.
        head("e", 3),
        answer(200, EMPTY),
        answer(200, CREATED),
        answer(200, PART),
        answer(200, "<Error><Code>InternalError</Code></Error>"),
        answer(500, ""),
    ]);
    let backend = StaticBackend::new(store(&script).with_copy_guard(CopyGuard::List));
    let (from, to) = (Prefix::key("t/a").unwrap(), Prefix::key("t/c").unwrap());
    for _ in 0..2 {
        assert!(matches!(
            backend.copy(&from, &to).await,
            Err(StorageError::AlreadyExists { key }) if key == "t/c"
        ));
    }
    assert!(matches!(
        backend.copy(&from, &to).await,
        Err(StorageError::SourceChanged { key }) if key == "t/a"
    ));
    assert!(matches!(
        backend.copy(&from, &to).await,
        Err(StorageError::Refused { operation: "CompleteMultipartUpload", code, .. }) if code == "InternalError"
    ));
    let sent = script.sent();
    let methods: Vec<_> = sent.iter().map(|r| r.method).collect();
    use Method::{Delete, Get, Head, Post, Put};
    assert_eq!(
        methods,
        vec![
            Head, Get, //
            Head, Get, Post, Put, Post, Delete, //
            Head, Get, Post, Put, Delete, //
            Head, Get, Post, Put, Post, Delete,
        ]
    );
    assert_eq!(sent[7].path, "/lake/root/t/c");
    assert_eq!(query(&sent[7], "uploadId").as_deref(), Some("up&1"));
    assert!(script.answers.lock().unwrap().is_empty());
}

#[tokio::test]
async fn copy_refusals_before_any_upload() {
    let script = Script::from(vec![
        answer(404, ""),
        head("e", 5 * 1024 * 1024 * 1024 + 1),
        // No ETag; no length.
        HttpResponse {
            status: 200,
            headers: vec![("content-length".to_owned(), "1".to_owned())],
            body: Vec::new(),
        },
        HttpResponse {
            status: 200,
            headers: vec![("etag".to_owned(), "e".to_owned())],
            body: Vec::new(),
        },
        // The upload's start is refused, or names no upload.
        head("e", 1),
        answer(200, EMPTY),
        answer(403, "<Error><Code>AccessDenied</Code></Error>"),
        head("e", 1),
        answer(200, EMPTY),
        answer(200, "<InitiateMultipartUploadResult/>"),
        // A part copy that names no ETag is aborted.
        head("e", 1),
        answer(200, EMPTY),
        answer(200, CREATED),
        answer(200, "<CopyPartResult/>"),
        answer(204, ""),
        head("e", 1),
        answer(200, EMPTY),
        answer(200, CREATED),
        answer(403, "<Error><Code>AccessDenied</Code></Error>"),
        answer(204, ""),
    ]);
    let backend = StaticBackend::new(store(&script).with_copy_guard(CopyGuard::List));
    let (from, to) = (Prefix::key("t/a").unwrap(), Prefix::key("t/c").unwrap());
    // Finding 5: a missing source is its own answer.
    let r = backend.copy(&from, &to).await;
    assert!(
        matches!(&r, Err(StorageError::SourceGone { key }) if key == "t/a"),
        "{r:?}"
    );
    let r = backend.copy(&from, &to).await;
    assert!(
        matches!(r, Err(StorageError::TooLargeToCopy { size, max, .. }) if size > max),
        "{r:?}"
    );
    for reason in ["no ETag", "no Content-Length"] {
        let r = backend.copy(&from, &to).await;
        assert!(
            matches!(r, Err(StorageError::BadResponse { operation: "HeadObject", reason: got, .. }) if got == reason),
            "{r:?}"
        );
    }
    let r = backend.copy(&from, &to).await;
    assert!(
        matches!(
            r,
            Err(StorageError::Refused {
                operation: "CreateMultipartUpload",
                status: 403,
                ..
            })
        ),
        "{r:?}"
    );
    let r = backend.copy(&from, &to).await;
    assert!(
        matches!(
            r,
            Err(StorageError::BadResponse {
                operation: "CreateMultipartUpload",
                ..
            })
        ),
        "{r:?}"
    );
    let r = backend.copy(&from, &to).await;
    assert!(
        matches!(
            r,
            Err(StorageError::BadResponse {
                operation: "UploadPartCopy",
                ..
            })
        ),
        "{r:?}"
    );
    let r = backend.copy(&from, &to).await;
    assert!(
        matches!(
            r,
            Err(StorageError::Refused {
                operation: "UploadPartCopy",
                status: 403,
                ..
            })
        ),
        "{r:?}"
    );
    assert!(matches!(
        backend.copy(&Prefix::folder("t").unwrap(), &to).await,
        Err(StorageError::WrongShape { .. })
    ));
    assert!(script.answers.lock().unwrap().is_empty());
}

#[tokio::test]
async fn copy_on_a_store_that_keeps_the_condition_skips_the_listing() {
    let mut plain = head("e", 1);
    plain.headers.retain(|(k, _)| k != "x-amz-checksum-sha256");
    let script = Script::from(vec![
        plain,
        answer(200, CREATED),
        answer(200, "<CopyPartResult><ETag>p</ETag></CopyPartResult>"),
        answer(200, DONE),
    ]);
    // Finding 6: the default trusts the store's condition.
    assert_eq!(CopyGuard::default(), CopyGuard::Store);
    let backend = StaticBackend::new(store(&script));
    backend
        .copy(&Prefix::key("t/a").unwrap(), &Prefix::key("t/c").unwrap())
        .await
        .unwrap();
    let sent = script.sent();
    let methods: Vec<_> = sent.iter().map(|r| r.method).collect();
    assert_eq!(
        methods,
        vec![Method::Head, Method::Post, Method::Put, Method::Post]
    );
    // A source with no SHA-256 checksum: the upload asks for none, and the part is completed without one.
    assert_eq!(sent[1].header("x-amz-checksum-algorithm"), None);
    assert_eq!(
        String::from_utf8(sent[3].body.clone()).unwrap(),
        "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>p</ETag></Part></CompleteMultipartUpload>"
    );
}

#[tokio::test]
async fn static_hands_every_caller_the_one_key_after_the_caller_check() {
    let script = Script::new(vec![]);
    let backend = StaticBackend::new(store(&script));
    assert_eq!(backend.key_mode(), KeyMode::Static);
    let grant = backend
        .cut_key(&request(AccessMode::Read, Caller::Client))
        .await
        .unwrap();
    assert_eq!(grant, KeyGrant::Key(platform_key()));
    assert!(matches!(
        backend
            .cut_key(&request(AccessMode::Commit, Caller::Client))
            .await,
        Err(StorageError::ModeRefused { .. })
    ));
    assert!(script.sent().is_empty());
}

#[test]
fn store_configuration_is_checked() {
    let script = Script::new(vec![]);
    let bad = [
        ("minio:9000", "us-east-1", "lake", ""),
        ("ftp://minio", "us-east-1", "lake", ""),
        ("http://minio/path", "us-east-1", "lake", ""),
        ("http://", "us-east-1", "lake", ""),
        ("http://minio", "us-east-1", "Lake", ""),
        ("http://minio", "us-east-1", "la", ""),
        ("http://minio", "", "lake", ""),
    ];
    for (endpoint, region, bucket, root) in bad {
        assert!(
            matches!(
                S3Store::new(&script, endpoint, region, bucket, root, platform_key()),
                Err(StorageError::Config { .. })
            ),
            "{endpoint} {region} {bucket}"
        );
    }
    assert!(matches!(
        S3Store::new(&script, "http://minio", "r", "lake", "../x", platform_key()),
        Err(StorageError::InvalidPrefix { .. })
    ));
    let top = S3Store::new(
        &script,
        "https://s3.example/",
        "r",
        "lake",
        "",
        platform_key(),
    )
    .unwrap();
    let p = Prefix::key("a/b").unwrap();
    assert_eq!(top.in_bucket(&p).unwrap(), p);
    assert_eq!(top.bucket(), "lake");
    assert_eq!(top.region(), "r");
}

fn sts_answer(expiration: &str) -> String {
    format!(
        r#"<AssumeRoleResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><AssumeRoleResult>
<Credentials><AccessKeyId>ASIATEMP</AccessKeyId><SecretAccessKey>s&amp;cret</SecretAccessKey>
<SessionToken>tok</SessionToken><Expiration>{expiration}</Expiration></Credentials>
</AssumeRoleResult></AssumeRoleResponse>"#
    )
}

fn form(request: &HttpRequest) -> Vec<(String, String)> {
    std::str::from_utf8(&request.body)
        .unwrap()
        .split('&')
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap();
            (k.to_owned(), percent_decode(v))
        })
        .collect()
}

fn percent_decode(s: &str) -> String {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

#[tokio::test]
async fn sts_assumes_the_role_with_lock_1_and_caches_the_key() {
    let answer = sts_answer("2026-12-01T10:15:00Z");
    let script = Script::new(vec![(200, answer.as_str()), (200, answer.as_str())]);
    let backend = StsBackend::with_recorder(
        store(&script),
        "http://minio:9000",
        Some("arn:aws:iam::1:role/data".to_owned()),
        jiff::SignedDuration::from_secs(60),
        Kept::default(),
    )
    .unwrap();
    assert_eq!(backend.key_mode(), KeyMode::Sts);
    let req = request(AccessMode::Read, Caller::Client);
    let KeyGrant::Key(key) = backend.cut_key(&req).await.unwrap() else {
        panic!("no key")
    };
    assert_eq!(key.access_key_id, "ASIATEMP");
    assert_eq!(key.secret_access_key, "s&cret");
    assert_eq!(key.session_token.as_deref(), Some("tok"));
    assert_eq!(
        key.expires_at,
        Some("2026-12-01T10:15:00Z".parse().unwrap())
    );

    // Same request: the cached key (15 minutes left), no second call.
    assert_eq!(
        backend.cut_key(&req).await.unwrap(),
        KeyGrant::Key(key.clone())
    );
    assert_eq!(script.sent().len(), 1);

    // Another mode is another key.
    backend
        .cut_key(&request(AccessMode::Write, Caller::Client))
        .await
        .unwrap();
    assert_eq!(script.sent().len(), 2);

    let sent = &script.sent()[0];
    assert_eq!(sent.method, Method::Post);
    assert_eq!(sent.url(), "http://minio:9000/");
    let auth = sent.header("authorization").unwrap();
    assert!(auth.contains("/us-east-1/sts/aws4_request"));
    assert!(sent.header("x-amz-content-sha256").is_none());
    let fields = form(sent);
    let get = |name: &str| {
        fields
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .unwrap()
    };
    assert_eq!(get("Action"), "AssumeRole");
    assert_eq!(get("Version"), "2011-06-15");
    assert_eq!(get("RoleArn"), "arn:aws:iam::1:role/data");
    assert_eq!(get("RoleSessionName"), format!("k-{PRINCIPAL}-{OBJECT}"));
    assert_eq!(get("DurationSeconds"), "900");
    let policy: serde_json::Value = serde_json::from_str(&get("Policy")).unwrap();
    let text = policy.to_string();
    assert!(
        text.contains("arn:aws:s3:::lake/root/o/o1/w/w1/t/t1/*"),
        "{text}"
    );
    let allows_put = policy["Statement"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["Effect"] == "Allow" && s["Action"].to_string().contains("s3:PutObject"));
    assert!(!allows_put, "{text}");
}

#[tokio::test]
async fn sts_cuts_a_new_key_when_five_minutes_or_less_remain() {
    let answer = sts_answer("2026-12-01T10:15:00Z");
    let script = Script::new(vec![(200, answer.as_str()), (200, answer.as_str())]);
    let store = S3Store::new(
        &script,
        "http://minio:9000",
        "us-east-1",
        "lake",
        "",
        platform_key(),
    )
    .unwrap();
    let early = StsBackend::with_recorder(
        store.with_clock(t0),
        "http://sts:1",
        None,
        jiff::SignedDuration::ZERO,
        Kept::default(),
    )
    .unwrap();
    let req = request(AccessMode::Read, Caller::Client);
    early.cut_key(&req).await.unwrap();
    early.cut_key(&req).await.unwrap();
    assert_eq!(script.sent().len(), 1);
    assert!(!form(&script.sent()[0]).iter().any(|(k, _)| k == "RoleArn"));

    let script = Script::new(vec![(200, answer.as_str()), (200, answer.as_str())]);
    let store = S3Store::new(
        &script,
        "http://minio:9000",
        "us-east-1",
        "lake",
        "",
        platform_key(),
    )
    .unwrap();
    let late = StsBackend::with_recorder(
        store.with_clock(t11),
        "http://sts:1",
        None,
        jiff::SignedDuration::ZERO,
        Kept::default(),
    )
    .unwrap();
    late.cut_key(&req).await.unwrap();
    late.cut_key(&req).await.unwrap();
    assert_eq!(script.sent().len(), 2);
}

#[tokio::test]
async fn sts_refusals_and_bad_answers_are_errors() {
    let req = request(AccessMode::Read, Caller::Client);
    for (status, body) in [
        (
            403,
            "<ErrorResponse><Error><Code>AccessDenied</Code></Error></ErrorResponse>",
        ),
        (200, "<AssumeRoleResponse></AssumeRoleResponse>"),
        (
            200,
            "<Credentials><AccessKeyId>a</AccessKeyId><Expiration>never</Expiration></Credentials>",
        ),
    ] {
        let script = Script::new(vec![(status, body)]);
        let backend = StsBackend::with_recorder(
            store(&script),
            "http://sts:1",
            None,
            jiff::SignedDuration::ZERO,
            Kept::default(),
        )
        .unwrap();
        let err = backend.cut_key(&req).await.unwrap_err();
        assert!(
            matches!(
                (status, &err),
                (
                    403,
                    StorageError::Refused {
                        operation: "AssumeRole",
                        ..
                    }
                ) | (
                    200,
                    StorageError::BadResponse {
                        operation: "AssumeRole",
                        ..
                    }
                )
            ),
            "{err:?}"
        );
    }
    let script = Script::new(vec![]);
    let backend = StsBackend::with_recorder(
        store(&script),
        "http://sts:1",
        None,
        jiff::SignedDuration::ZERO,
        Kept::default(),
    )
    .unwrap();
    assert!(matches!(
        backend.cut_key(&req).await,
        Err(StorageError::Io { .. })
    ));
    assert!(matches!(
        backend
            .cut_key(&request(AccessMode::Maintain, Caller::Client))
            .await,
        Err(StorageError::ModeRefused { .. })
    ));
    assert!(matches!(
        backend
            .cut_key(&request(AccessMode::Keeper, Caller::Housekeeping))
            .await,
        Err(StorageError::ModeNotAvailable { .. })
    ));
    assert!(matches!(
        StsBackend::with_recorder(
            store(&script),
            "sts",
            None,
            jiff::SignedDuration::ZERO,
            Kept::default()
        ),
        Err(StorageError::Config { .. })
    ));
}

#[tokio::test]
async fn sts_delegates_list_delete_and_copy_to_the_store() {
    let script = Script::new(vec![
        (
            200,
            "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>",
        ),
        (204, ""),
    ]);
    let backend = StsBackend::with_recorder(
        store(&script),
        "http://sts:1",
        None,
        jiff::SignedDuration::ZERO,
        Kept::default(),
    )
    .unwrap();
    assert!(
        backend
            .list(&Prefix::folder("t").unwrap())
            .await
            .unwrap()
            .is_empty()
    );
    let (a, b) = (Prefix::key("t/a").unwrap(), Prefix::key("t/b").unwrap());
    backend.delete(&a).await.unwrap();
    // The copy reaches the store: its HEAD is the next request (no answer scripted).
    assert!(matches!(
        backend.copy(&a, &b).await,
        Err(StorageError::Io { .. })
    ));
    let methods: Vec<_> = script.sent().iter().map(|r| r.method).collect();
    assert_eq!(methods, vec![Method::Get, Method::Delete, Method::Head]);
}

#[tokio::test]
async fn sts_on_minio_sends_no_create_only_condition() {
    use krishiv_platform_ext::storage::policy::PolicyDialect;
    let answer = sts_answer("2026-12-01T10:15:00Z");
    let script = Script::new(vec![(200, answer.as_str()), (200, answer.as_str())]);
    let aws = StsBackend::with_recorder(
        store(&script),
        "http://sts:1",
        None,
        KEY_TTL,
        Kept::default(),
    );
    let minio = StsBackend::with_recorder(
        store(&script),
        "http://sts:1",
        None,
        KEY_TTL,
        Kept::default(),
    )
    .unwrap()
    .with_dialect(PolicyDialect::Minio);
    let write = request(AccessMode::Write, Caller::Client);
    aws.unwrap().cut_key(&write).await.unwrap();
    minio.cut_key(&write).await.unwrap();
    let policies: Vec<String> = script
        .sent()
        .iter()
        .map(|r| {
            form(r)
                .into_iter()
                .find(|(k, _)| k == "Policy")
                .map(|(_, v)| v)
                .unwrap()
        })
        .collect();
    assert!(policies[0].contains("s3:if-none-match"));
    assert!(!policies[1].contains("s3:if-none-match"));
    assert!(policies[1].contains("s3:PutObject"));
}

#[tokio::test]
async fn sts_records_a_key_before_it_hands_it_out() {
    let answer = sts_answer("2026-12-01T10:15:00Z");
    let script = Script::new(vec![(200, answer.as_str()), (200, answer.as_str())]);
    let kept = Arc::new(Kept::default());
    let backend = StsBackend::with_recorder(
        store(&script),
        "http://sts:1",
        None,
        KEY_TTL,
        Arc::clone(&kept),
    )
    .unwrap();
    let mut req = request(AccessMode::Read, Caller::Client);
    backend.cut_key(&req).await.unwrap();
    let first = req.clone();
    req.support_id = "another".to_owned();
    backend.cut_key(&req).await.unwrap();

    let cuts = kept.cuts();
    let [cut, again] = cuts.as_slice() else {
        panic!("{cuts:?}")
    };
    assert_eq!(cut.request, first);
    assert_eq!(cut.at, t0());
    assert_eq!(cut.expires_at, "2026-12-01T10:15:00Z".parse().unwrap());
    assert_eq!(cut.handed_again_at, None);
    // The cached key's record is the same row, with the second request's support id.
    assert_eq!((again.key_id, again.at), (cut.key_id, cut.at));
    assert_eq!(again.handed_again_at, Some(t0()));
    assert_eq!(again.request, req);

    // Another key is another record, and no record says anything of a key but its id.
    backend
        .cut_key(&request(AccessMode::Write, Caller::Client))
        .await
        .unwrap();
    let cuts = kept.cuts();
    assert_ne!(cuts[2].key_id, cut.key_id);
    let text = format!("{cuts:?}");
    for part in ["ASIATEMP", "s&cret", "tok"] {
        assert!(!text.contains(part), "{text}");
    }
}

#[tokio::test]
async fn sts_hands_out_no_key_whose_record_fails() {
    let answer = sts_answer("2026-12-01T10:15:00Z");
    let script = Script::new(vec![(200, answer.as_str()), (200, answer.as_str())]);
    let kept = Arc::new(Kept::default());
    let backend = StsBackend::with_recorder(
        store(&script),
        "http://sts:1",
        None,
        KEY_TTL,
        Arc::clone(&kept),
    )
    .unwrap();
    let req = request(AccessMode::Read, Caller::Client);

    kept.refuse(true);
    let refused = backend.cut_key(&req).await.unwrap_err();
    assert!(
        matches!(&refused, StorageError::NotRecorded { prefix, .. } if *prefix == req.prefix.to_string()),
        "{refused:?}"
    );
    // The key was not kept either: the next request cuts another.
    kept.refuse(false);
    backend.cut_key(&req).await.unwrap();
    assert_eq!(script.sent().len(), 2);
    assert_eq!(kept.cuts().len(), 1);

    // Nor is a cached key handed out unrecorded; it stays in the cache for the next request.
    kept.refuse(true);
    assert!(matches!(
        backend.cut_key(&req).await,
        Err(StorageError::NotRecorded { .. })
    ));
    kept.refuse(false);
    backend.cut_key(&req).await.unwrap();
    assert_eq!(script.sent().len(), 2);
    assert_eq!(kept.cuts().len(), 2);
}

#[tokio::test]
async fn sts_records_the_keys_it_signs_urls_with_and_not_the_start_probes() {
    let answer = sts_answer("2026-12-01T10:15:00Z");
    let script = Script::new(vec![(200, answer.as_str()), (200, answer.as_str())]);
    let kept = Arc::new(Kept::default());
    let backend = StsBackend::with_recorder(
        store(&script),
        "http://sts:1",
        None,
        KEY_TTL,
        Arc::clone(&kept),
    )
    .unwrap();
    backend.probe().await.unwrap();
    assert!(kept.cuts().is_empty());

    let key = Prefix::key("o/o1/w/w1/v/v1/a.csv").unwrap();
    let mut req = request(AccessMode::Read, Caller::Client);
    req.prefix = key.clone();
    backend.read_url(&req, &key, "a.csv", 60).await.unwrap();
    assert_eq!(kept.cuts().len(), 1);
    kept.refuse(true);
    assert!(matches!(
        backend.read_url(&req, &key, "a.csv", 60).await,
        Err(StorageError::NotRecorded { .. })
    ));
}

const KEY_TTL: jiff::SignedDuration = jiff::SignedDuration::from_secs(900);

fn sts_backend(script: &Script) -> StsBackend<&Script, Kept> {
    StsBackend::with_recorder(
        store(script),
        "http://minio:9000",
        None,
        jiff::SignedDuration::ZERO,
        Kept::default(),
    )
    .unwrap()
}

#[tokio::test]
async fn sts_never_shares_a_key_across_principal_object_prefix_or_member() {
    let answer = sts_answer("2026-12-01T10:15:00Z");
    let script = Script::new(vec![(200, answer.as_str()); 5]);
    let backend = sts_backend(&script);
    let base = request(AccessMode::Read, Caller::Client);
    backend.cut_key(&base).await.unwrap();
    backend.cut_key(&base).await.unwrap();
    assert_eq!(script.sent().len(), 1);
    let others = [
        KeyRequest {
            principal_id: "usr_zzzzzzzzzzzzzzzzzzzzzzzzzz".to_owned(),
            ..base.clone()
        },
        KeyRequest {
            object_id: "tbl_zzzzzzzzzzzzzzzzzzzzzzzzzz".to_owned(),
            ..base.clone()
        },
        KeyRequest {
            prefix: Prefix::folder("o/o1/w/w1/t/t2").unwrap(),
            ..base.clone()
        },
        KeyRequest {
            member_id: Some("m2".to_owned()),
            ..base.clone()
        },
    ];
    for (i, other) in others.iter().enumerate() {
        backend.cut_key(other).await.unwrap();
        assert_eq!(
            script.sent().len(),
            i + 2,
            "{other:?} reused another request's key"
        );
    }
}

#[tokio::test]
async fn sts_refuses_ids_that_are_not_ids_before_any_call() {
    let script = Script::new(Vec::new());
    let backend = sts_backend(&script);
    for (principal, object) in [
        ("p/1 x", OBJECT),
        (PRINCIPAL, "t1"),
        ("USR_0123456789abcdefghijklmnop", OBJECT),
        (PRINCIPAL, "tbl-abcdefghijklmnopqrstuvwxyz"),
        ("usr_0123456789abcdefghijklmno", OBJECT),
    ] {
        let req = KeyRequest {
            principal_id: principal.to_owned(),
            object_id: object.to_owned(),
            ..request(AccessMode::Read, Caller::Client)
        };
        assert!(
            matches!(
                backend.cut_key(&req).await,
                Err(StorageError::InvalidId { .. })
            ),
            "{principal} {object}"
        );
    }
    assert!(script.sent().is_empty());
    assert!(krishiv_platform_ext::storage::sts::is_id(PRINCIPAL));
}

#[tokio::test]
async fn sts_names_a_policy_too_long_for_sts_before_the_call() {
    use krishiv_platform_ext::storage::policy::{PolicyDialect, session_policy_for};
    use krishiv_platform_ext::storage::sts::MAX_POLICY_CHARS;
    let policy_len = |mode: AccessMode, path: &str| {
        session_policy_for(
            "lake",
            "root/",
            mode,
            &Prefix::folder(path).unwrap(),
            PolicyDialect::Aws,
        )
        .unwrap()
        .to_string()
        .len()
    };
    for mode in [AccessMode::Read, AccessMode::WriteFiles] {
        // The longest volume folder whose policy (with the volume's denies) still fits, and one character more.
        let path = |n: usize| format!("o/o1/w/w1/v/{}", "a".repeat(n));
        let fits = (1..400)
            .take_while(|n| policy_len(mode, &path(*n)) <= MAX_POLICY_CHARS)
            .last()
            .unwrap();
        assert!(
            policy_len(mode, &path(fits + 1)) > MAX_POLICY_CHARS,
            "{mode:?}"
        );
        let answer = sts_answer("2026-12-01T10:15:00Z");
        let script = Script::new(vec![(200, answer.as_str())]);
        let backend = sts_backend(&script);
        let at = |n: usize| KeyRequest {
            prefix: Prefix::folder(&path(n)).unwrap(),
            ..request(mode, Caller::Client)
        };
        backend.cut_key(&at(fits)).await.unwrap();
        let over = backend.cut_key(&at(fits + 1)).await;
        assert!(
            matches!(over, Err(StorageError::PolicyTooLarge { len, max, .. }) if len > max && max == MAX_POLICY_CHARS),
            "{mode:?}: {over:?}"
        );
        assert_eq!(script.sent().len(), 1, "{mode:?}");
    }
}

#[test]
fn a_response_never_prints_its_body_or_secret_headers() {
    let r = HttpResponse {
        status: 200,
        headers: vec![("x-amz-security-token".to_owned(), "tok-secret".to_owned())],
        body: sts_answer("2026-12-01T10:15:00Z").into_bytes(),
    };
    let shown = format!("{r:?}");
    assert!(
        !shown.contains("s&amp;cret")
            && !shown.contains("tok-secret")
            && !shown.contains("SessionToken"),
        "{shown}"
    );
    assert!(shown.contains("body_len"), "{shown}");
}

#[tokio::test]
async fn sts_packed_policy_too_large_is_a_refusal_and_not_retried() {
    let script = Script::new(vec![(
        400,
        "<ErrorResponse><Error><Code>PackedPolicyTooLarge</Code></Error></ErrorResponse>",
    )]);
    let backend = sts_backend(&script);
    let r = backend
        .cut_key(&request(AccessMode::Read, Caller::Client))
        .await;
    assert!(
        matches!(r, Err(StorageError::PackedPolicyTooLarge { ref prefix }) if !prefix.is_empty()),
        "{r:?}"
    );
    assert_eq!(script.sent().len(), 1);
}

#[tokio::test]
async fn the_start_probe_cuts_a_create_only_write_key_and_names_what_to_set() {
    use krishiv_platform_ext::storage::policy::PolicyDialect;
    use krishiv_platform_ext::storage::sts::PROBE_PREFIX;
    let ok = sts_answer("2026-12-01T10:15:00Z");
    let minio_refusal = "<ErrorResponse><Error><Code>InvalidParameterValue</Code><Message>invalid condition key</Message></Error></ErrorResponse>";
    let script = Script::new(vec![
        (200, ok.as_str()),
        (400, minio_refusal),
        (
            403,
            "<ErrorResponse><Error><Code>AccessDenied</Code></Error></ErrorResponse>",
        ),
        (
            400,
            "<ErrorResponse><Error><Code>MalformedPolicyDocument</Code></Error></ErrorResponse>",
        ),
    ]);
    let backend = sts_backend(&script);
    backend.probe().await.unwrap();
    let sent = script.sent();
    let policy = form(&sent[0])
        .into_iter()
        .find(|(k, _)| k == "Policy")
        .unwrap()
        .1;
    assert!(policy.contains("s3:if-none-match"), "{policy}");
    assert!(
        policy.contains(&format!("root/{PROBE_PREFIX}/*")),
        "{policy}"
    );
    let hint_of = |r: Result<(), StorageError>| match r {
        Err(StorageError::StartProbe { hint, .. }) => hint,
        other => panic!("{other:?}"),
    };
    let e = backend.probe().await;
    assert!(
        e.as_ref()
            .unwrap_err()
            .to_string()
            .contains("InvalidParameterValue"),
        "{e:?}"
    );
    assert!(hint_of(e).contains("krishiv.platform.storage.sts.dialect = minio"));
    assert!(!hint_of(backend.probe().await).contains("dialect"));
    // AWS's own 400 is not taken for MinIO's.
    assert!(!hint_of(backend.probe().await).contains("dialect"));
    // No STS answers.
    assert!(hint_of(backend.probe().await).contains("krishiv.platform.storage.keyMode = static"));
    // The `minio` dialect probes its own templates and is never told to switch.
    let script = Script::new(vec![(400, minio_refusal)]);
    let minio = sts_backend(&script).with_dialect(PolicyDialect::Minio);
    assert!(!hint_of(minio.probe().await).contains("dialect"));
    let policy = form(&script.sent()[0])
        .into_iter()
        .find(|(k, _)| k == "Policy")
        .unwrap()
        .1;
    assert!(!policy.contains("s3:if-none-match"), "{policy}");
}

#[tokio::test]
async fn a_backend_that_waits_for_its_probe_cuts_nothing_before_it_passed() {
    let ok = sts_answer("2026-12-01T10:15:00Z");
    let script = Script::new(vec![(503, ""), (200, ok.as_str()), (200, ok.as_str())]);
    let backend = sts_backend(&script).after_probe();
    let req = request(AccessMode::Read, Caller::Client);
    let refused = backend.cut_key(&req).await;
    assert!(
        matches!(refused, Err(StorageError::NotProbed)),
        "{refused:?}"
    );
    assert!(script.sent().is_empty(), "STS was asked");
    assert!(backend.probe().await.is_err());
    assert!(!backend.cuts_keys());
    let refused = backend.cut_key(&req).await;
    assert!(
        matches!(refused, Err(StorageError::NotProbed)),
        "{refused:?}"
    );
    backend.probe().await.unwrap();
    assert!(backend.cuts_keys());
    backend.cut_key(&req).await.unwrap();
}

#[tokio::test]
async fn a_principal_past_its_new_keys_waits_while_its_cached_ones_and_others_go_on() {
    let ok = sts_answer("2026-12-01T10:15:00Z");
    let script = Script::new(vec![(200, ok.as_str()); 1_000]);
    let kept = Arc::new(Kept::default());
    let backend = StsBackend::with_recorder(
        store(&script),
        "http://sts:1",
        None,
        KEY_TTL,
        Arc::clone(&kept),
    )
    .unwrap();
    let nth = |n: usize| {
        let mut req = request(AccessMode::Read, Caller::Client);
        req.prefix = Prefix::folder(&format!("limits/{n}/")).unwrap();
        req
    };
    let mut cut = 0;
    let wait = loop {
        match backend.cut_key(&nth(cut)).await {
            Ok(_) => cut += 1,
            Err(StorageError::TooManyCuts { retry_after }) => break retry_after,
            other => panic!("{other:?}"),
        }
    };
    // The burst, and what came back while this ran.
    assert!(cut >= 120, "{cut}");
    assert!(!wait.is_zero() && wait <= std::time::Duration::from_millis(100));
    assert_eq!(script.sent().len(), cut, "STS was asked for a refused key");
    assert_eq!(kept.cuts().len(), cut);
    backend.cut_key(&nth(0)).await.unwrap();
    let mut other = nth(0);
    other.principal_id = "usr_zzzzzzzzzzzzzzzzzzzzzzzzzz".to_owned();
    backend.cut_key(&other).await.unwrap();
}

/// For each phase-1 mode on the `aws` dialect, the longest table or volume path with nothing to escape whose
/// policy text fits STS's 2,048 characters. It is an upper bound until an AWS run with the session tags confirms
/// STS's packed size (limit (ii)).
#[test]
fn the_longest_path_each_mode_fits_is_pinned() {
    use krishiv_platform_ext::storage::policy::{PolicyDialect, session_policy_for};
    use krishiv_platform_ext::storage::sts::MAX_POLICY_CHARS;
    let longest = |mode: AccessMode, kind: &str| {
        let path = |n: usize| format!("o/o1/w/w1/{kind}/{}", "a".repeat(n));
        let fits = |n: usize| {
            Prefix::folder(&path(n)).is_ok_and(|p| {
                // `commit` adds `metadata/`, so its folder can pass the prefix limit first.
                session_policy_for("krishiv-data-eu-west-1", "", mode, &p, PolicyDialect::Aws)
                    .is_ok_and(|policy| policy.to_string().len() <= MAX_POLICY_CHARS)
            })
        };
        let n = (1..=600).take_while(|n| fits(*n)).last().unwrap();
        path(n).len() + 1
    };
    let got: Vec<(AccessMode, &str, usize)> = [
        (AccessMode::Read, "v"),
        (AccessMode::Write, "t"),
        (AccessMode::WriteFiles, "v"),
        (AccessMode::DeleteFiles, "v"),
        (AccessMode::Maintain, "t"),
        (AccessMode::Commit, "t"),
    ]
    .into_iter()
    .map(|(mode, kind)| (mode, kind, longest(mode, kind)))
    .collect();
    // In bytes of the whole folder path, `/` included; 512 is's prefix limit (`commit` adds `metadata/`).
    assert_eq!(
        got,
        [
            (AccessMode::Read, "v", 244),
            (AccessMode::Write, "t", 361),
            (AccessMode::WriteFiles, "v", 234),
            (AccessMode::DeleteFiles, "v", 241),
            (AccessMode::Maintain, "t", 512),
            (AccessMode::Commit, "t", 503),
        ]
    );
}

/// Fable review 54b8263, finding 1: client keys stay out of the volumes' `.staging/` and `.versions/`. A folder
/// above volume roots is refused (no deny names every volume's two folders), so is anything inside them but an
/// exact key in `read` (either folder) or `write` (`.staging/` only); a volume root's own key is cut, with its
/// denies; internal callers are not refused by the layout. All three volume shapes.
#[tokio::test]
async fn client_keys_stay_out_of_volume_reserved_folders() {
    use krishiv_platform_ext::storage::check_caller;
    let at = |path: &str, mode: AccessMode, caller: Caller| KeyRequest {
        prefix: if path.ends_with('/') {
            Prefix::folder(path).unwrap()
        } else {
            Prefix::key(path).unwrap()
        },
        ..request(mode, caller)
    };
    let refused =
        |r: &KeyRequest| matches!(check_caller(r), Err(StorageError::ReservedPrefix { .. }));
    // three volume shapes.
    let roots = [
        "o/o1/w/w1/v/vol/",
        "o/o1/w/w1/c/cat/v/vol/",
        "o/o1/w/w1/users/p1/v/vol/",
    ];
    for mode in [
        AccessMode::Read,
        AccessMode::Write,
        AccessMode::WriteFiles,
        AccessMode::DeleteFiles,
    ] {
        for path in [
            "o/",
            "o/o1/",
            "o/o1/w/w1/",
            "o/o1/w/w1/v/",
            "o/o1/w/w1/c/",
            "o/o1/w/w1/c/cat/",
            "o/o1/w/w1/c/cat/v/",
            "o/o1/w/w1/users/",
            "o/o1/w/w1/users/p1/",
            "o/o1/w/w1/users/p1/v/",
        ] {
            assert!(refused(&at(path, mode, Caller::Client)), "{mode:?} {path}");
        }
        for root in roots {
            for inside in [".staging/", ".versions/f1/"] {
                let path = format!("{root}{inside}");
                assert!(refused(&at(&path, mode, Caller::Client)), "{mode:?} {path}");
            }
            for inside in [
                "",
                "data/",
                "data/v/2024/",
                "data/.staging/",
                "data/c/x/v/y/",
            ] {
                let path = format!("{root}{inside}");
                assert!(
                    check_caller(&at(&path, mode, Caller::Client)).is_ok(),
                    "{mode:?} {path}"
                );
            }
        }
        for table in ["o/o1/w/w1/c/cat/t/t1/", "o/o1/w/w1/users/p1/t/t1/"] {
            assert!(
                check_caller(&at(table, mode, Caller::Client)).is_ok(),
                "{mode:?} {table}"
            );
        }
    }
    // One exact key inside: `platformd`'s read passes in both folders, a handle's create-only write only in
    // `.staging/` (finding 2: `.versions/` is the copy worker's and the keeper's); the others are refused.
    for root in roots {
        let staging = format!("{root}.staging/h1");
        let version = format!("{root}.versions/f1/s2");
        for key in [&staging, &version] {
            assert!(
                check_caller(&at(key, AccessMode::Read, Caller::Client)).is_ok(),
                "{key}"
            );
            assert!(
                refused(&at(key, AccessMode::WriteFiles, Caller::Client)),
                "{key}"
            );
            assert!(
                refused(&at(key, AccessMode::DeleteFiles, Caller::Client)),
                "{key}"
            );
        }
        assert!(check_caller(&at(&staging, AccessMode::Write, Caller::Client)).is_ok());
        assert!(
            refused(&at(&version, AccessMode::Write, Caller::Client)),
            "{version}"
        );
    }
    // The installation's backups: no client key, not even a read of one file.
    for mode in [
        AccessMode::Read,
        AccessMode::Write,
        AccessMode::WriteFiles,
        AccessMode::DeleteFiles,
    ] {
        for path in [
            "_krishiv_backups/",
            "_krishiv_backups/i/b/",
            "_krishiv_backups/i/b/manifest.json",
        ] {
            assert!(refused(&at(path, mode, Caller::Client)), "{mode:?} {path}");
        }
    }
    // Housekeeping's `maintain` on the reserved folder passes the layout.
    assert!(
        check_caller(&at(
            "o/o1/w/w1/v/vol/.staging/",
            AccessMode::Maintain,
            Caller::Housekeeping
        ))
        .is_ok()
    );
    // The STS backend refuses before any call.
    let script = Script::new(vec![]);
    let backend = sts_backend(&script);
    let r = backend
        .cut_key(&at("o/o1/w/w1/", AccessMode::Read, Caller::Client))
        .await;
    assert!(
        matches!(r, Err(StorageError::ReservedPrefix { .. })),
        "{r:?}"
    );
    assert!(script.sent().is_empty());
}

/// An ingest key is for one load attempt's whole folder, in both of its modes; a client gets no key there.
#[test]
fn ingest_keys_are_for_one_load_attempt() {
    use krishiv_platform_ext::storage::check_caller;
    let at = |prefix: Prefix, mode: AccessMode, caller: Caller| KeyRequest {
        prefix,
        ..request(mode, caller)
    };
    let refused =
        |r: &KeyRequest| matches!(check_caller(r), Err(StorageError::ReservedPrefix { .. }));
    let attempt = "o/o1/w/w1/_staging/loads/op1/1";
    let own = Prefix::folder(attempt).unwrap();
    for mode in [AccessMode::Read, AccessMode::Stage] {
        assert!(check_caller(&at(own.clone(), mode, Caller::Ingest)).is_ok());
        for elsewhere in [
            Prefix::folder("o/o1/w/w1").unwrap(),
            Prefix::folder("o/o1/w/w1/_staging").unwrap(),
            Prefix::folder("o/o1/w/w1/_staging/loads").unwrap(),
            Prefix::folder("o/o1/w/w1/_staging/loads/op1").unwrap(),
            Prefix::folder(&format!("{attempt}/deeper")).unwrap(),
            Prefix::key(attempt).unwrap(),
            Prefix::key(&format!("{attempt}/part-0")).unwrap(),
            Prefix::folder("o/o1/w/w1/c/cat/t/t1").unwrap(),
            Prefix::folder("o/o1/w/w1/c/cat/v/vol").unwrap(),
            Prefix::folder("o/o1/w/w1/v/vol/.staging").unwrap(),
        ] {
            let r = at(elsewhere, mode, Caller::Ingest);
            assert!(refused(&r), "{mode:?} {}", r.prefix);
        }
    }
    for mode in [
        AccessMode::Read,
        AccessMode::Write,
        AccessMode::WriteFiles,
        AccessMode::DeleteFiles,
    ] {
        assert!(refused(&at(own.clone(), mode, Caller::Client)), "{mode:?}");
        assert!(
            refused(&at(
                Prefix::key(&format!("{attempt}/part-0")).unwrap(),
                mode,
                Caller::Client
            )),
            "{mode:?}"
        );
    }
    assert!(matches!(
        check_caller(&at(own, AccessMode::Stage, Caller::Client)),
        Err(StorageError::ModeRefused { .. })
    ));
}

/// A result share's key is for one share's whole folder, in both of its modes; no client gets either mode.
#[test]
fn share_keys_are_for_one_share() {
    use krishiv_platform_ext::storage::check_caller;
    let at = |prefix: Prefix, mode: AccessMode, caller: Caller| KeyRequest {
        prefix,
        ..request(mode, caller)
    };
    let volume = "o/o1/w/w1/v/vol";
    let own = Prefix::folder(&format!("{volume}/shares/s1")).unwrap();
    for mode in [AccessMode::ShareWrite, AccessMode::ShareRead] {
        assert!(check_caller(&at(own.clone(), mode, Caller::ResultShare)).is_ok());
        assert!(matches!(
            check_caller(&at(own.clone(), mode, Caller::Client)),
            Err(StorageError::ModeRefused { .. })
        ));
        for elsewhere in [
            Prefix::folder(volume).unwrap(),
            Prefix::folder(&format!("{volume}/shares")).unwrap(),
            Prefix::folder(&format!("{volume}/shares/s1/deeper")).unwrap(),
            Prefix::key(&format!("{volume}/shares/s1/page-0.json")).unwrap(),
            Prefix::folder("o/o1/w/w1/c/cat/v/vol/shares/s1").unwrap(),
            Prefix::folder("o/o1/w/w1/c/cat/t/t1").unwrap(),
        ] {
            let r = at(elsewhere, mode, Caller::ResultShare);
            assert!(
                matches!(check_caller(&r), Err(StorageError::ReservedPrefix { .. })),
                "{mode:?} {}",
                r.prefix
            );
        }
    }
    assert!(matches!(
        check_caller(&at(own, AccessMode::Read, Caller::ResultShare)),
        Err(StorageError::ModeRefused { .. })
    ));
}

/// Finding 2: an empty source is not copied; the target is a conditional `PutObject` of no bytes with the
/// source's type, the request's metadata and the SHA-256 of no bytes.
#[tokio::test]
async fn an_empty_source_is_a_put_of_no_bytes() {
    let mut done = answer(200, "");
    done.headers = vec![
        (
            "ETag".to_owned(),
            "\"d41d8cd98f00b204e9800998ecf8427e\"".to_owned(),
        ),
        ("x-amz-version-id".to_owned(), "v9".to_owned()),
    ];
    let script = Script::from(vec![
        head("e", 0),
        done,
        head("e", 0),
        answer(412, "<Error><Code>PreconditionFailed</Code></Error>"),
        head("e", 0),
        answer(412, "<Error><Code>PreconditionFailed</Code></Error>"),
    ]);
    // The default guard: the store keeps the condition (`List` is the next test).
    let backend = StaticBackend::new(store(&script));
    let (from, to) = (Prefix::key("t/a").unwrap(), Prefix::key("t/c").unwrap());
    let request = CopyRequest {
        metadata: vec![("krishiv-copy".to_owned(), "h2".to_owned())],
        ..CopyRequest::new(from.clone(), to.clone())
    };
    let copied = backend.copy_with(&request).await.unwrap();
    assert_eq!(copied.version_id.as_deref(), Some("v9"));
    assert_eq!(
        copied.etag.as_deref(),
        Some("\"d41d8cd98f00b204e9800998ecf8427e\"")
    );
    // The target is taken: the store's 412.
    assert!(matches!(
        backend.copy(&from, &to).await,
        Err(StorageError::AlreadyExists { key }) if key == "t/c"
    ));
    // Over an existing key, the condition names its ETag.
    let over = CopyRequest {
        target_condition: TargetCondition::Etag("\"old\"".to_owned()),
        ..CopyRequest::new(from, to)
    };
    assert!(matches!(
        backend.copy_with(&over).await,
        Err(StorageError::TargetChanged { key }) if key == "t/c"
    ));
    let sent = script.sent();
    let methods: Vec<_> = sent.iter().map(|r| r.method).collect();
    use Method::{Head, Put};
    // No listing, no upload: the PUT's own condition decides.
    assert_eq!(methods, vec![Head, Put, Head, Put, Head, Put]);
    let put = &sent[1];
    assert_eq!(put.url(), "http://minio:9000/lake/root/t/c");
    assert!(put.body.is_empty());
    assert_eq!(put.header("if-none-match"), Some("*"));
    assert_eq!(put.header("content-type"), Some("text/plain"));
    assert_eq!(put.header("x-amz-meta-krishiv-copy"), Some("h2"));
    assert_eq!(
        put.header("x-amz-checksum-sha256"),
        Some("47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=")
    );
    assert_eq!(sent[5].header("if-match"), Some("\"old\""));
    assert_eq!(sent[5].header("if-none-match"), None);
    assert!(script.answers.lock().unwrap().is_empty());
}

/// Finding 3: a copy of a named source version, judged by the caller's `ETag`, over an existing key; the
/// answer carries the target's `ETag` and version.
#[tokio::test]
async fn a_copy_names_the_source_version_and_the_target_etag() {
    let mut done = answer(200, DONE);
    done.headers = vec![("x-amz-version-id".to_owned(), "v2".to_owned())];
    let script = Script::from(vec![
        head("\"judged\"", 3),
        answer(200, CREATED),
        answer(200, PART),
        done,
    ]);
    let backend = StaticBackend::new(store(&script));
    let request = CopyRequest {
        source_version: Some("v 1".to_owned()),
        source_etag: Some("\"judged\"".to_owned()),
        target_condition: TargetCondition::Etag("\"copied\"".to_owned()),
        ..CopyRequest::new(Prefix::key("t/a").unwrap(), Prefix::key("t/c").unwrap())
    };
    let copied = backend.copy_with(&request).await.unwrap();
    assert_eq!(
        copied,
        Copied {
            etag: Some("\"e-1\"".to_owned()),
            version_id: Some("v2".to_owned()),
        }
    );
    let sent = script.sent();
    assert_eq!(query(&sent[0], "versionId").as_deref(), Some("v 1"));
    assert_eq!(sent[0].header("if-match"), Some("\"judged\""));
    assert_eq!(sent[1].header("x-amz-meta-krishiv-copy"), None);
    // The default asks for no checksum, though the source has one (MinIO refuses it, finding 4).
    assert_eq!(sent[1].header("x-amz-checksum-algorithm"), None);
    assert_eq!(
        sent[2].header("x-amz-copy-source"),
        Some("/lake/root/t/a?versionId=v%201")
    );
    assert_eq!(
        sent[2].header("x-amz-copy-source-if-match"),
        Some("\"judged\"")
    );
    assert_eq!(sent[3].header("if-match"), Some("\"copied\""));
    assert_eq!(sent[3].header("if-none-match"), None);
}

/// Finding 5 and the list guard over an existing key: a part copy's `404` names the source unless it names
/// the upload; a judged source that changed is `SourceChanged` at its `HEAD`; the guard `HEAD`s an existing
/// target and compares its `ETag`; bad metadata sends nothing.
#[tokio::test]
async fn copy_answers_name_the_source_or_the_target() {
    let script = Script::from(vec![
        head("e", 1),
        answer(200, CREATED),
        answer(404, "<Error><Code>NoSuchKey</Code></Error>"),
        answer(204, ""),
        head("e", 1),
        answer(200, CREATED),
        answer(404, "<Error><Code>NoSuchUpload</Code></Error>"),
        answer(204, ""),
        answer(412, ""),
        head("e", 1),
        head("\"other\"", 1),
        head("e", 1),
        answer(404, ""),
    ]);
    let (from, to) = (Prefix::key("t/a").unwrap(), Prefix::key("t/c").unwrap());
    let backend = StaticBackend::new(store(&script));
    let r = backend.copy(&from, &to).await;
    assert!(
        matches!(&r, Err(StorageError::SourceGone { key }) if key == "t/a"),
        "{r:?}"
    );
    let r = backend.copy(&from, &to).await;
    assert!(
        matches!(&r, Err(StorageError::Refused { operation: "UploadPartCopy", status: 404, code, .. }) if code == "NoSuchUpload"),
        "{r:?}"
    );
    let judged = CopyRequest {
        source_etag: Some("\"judged\"".to_owned()),
        ..CopyRequest::new(from.clone(), to.clone())
    };
    let r = backend.copy_with(&judged).await;
    assert!(
        matches!(&r, Err(StorageError::SourceChanged { key }) if key == "t/a"),
        "{r:?}"
    );
    let listed = StaticBackend::new(store(&script).with_copy_guard(CopyGuard::List));
    let over = CopyRequest {
        target_condition: TargetCondition::Etag("\"copied\"".to_owned()),
        ..CopyRequest::new(from.clone(), to.clone())
    };
    for _ in 0..2 {
        let r = listed.copy_with(&over).await;
        assert!(
            matches!(&r, Err(StorageError::TargetChanged { key }) if key == "t/c"),
            "{r:?}"
        );
    }
    for bad in [
        ("Krishiv", "v"),
        ("a b", "v"),
        ("", "v"),
        ("k", "line\nbreak"),
    ] {
        let request = CopyRequest {
            metadata: vec![(bad.0.to_owned(), bad.1.to_owned())],
            ..CopyRequest::new(from.clone(), to.clone())
        };
        let r = backend.copy_with(&request).await;
        assert!(
            matches!(r, Err(StorageError::Config { .. })),
            "{bad:?}: {r:?}"
        );
    }
    // A repeated name would become two headers that S3 joins (nit): refused, nothing sent.
    let repeated = CopyRequest {
        metadata: vec![
            ("k".to_owned(), "a".to_owned()),
            ("j".to_owned(), "b".to_owned()),
            ("k".to_owned(), "c".to_owned()),
        ],
        ..CopyRequest::new(from.clone(), to.clone())
    };
    let r = backend.copy_with(&repeated).await;
    assert!(matches!(r, Err(StorageError::Config { .. })), "{r:?}");
    let sent = script.sent();
    let methods: Vec<_> = sent.iter().map(|r| r.method).collect();
    use Method::{Delete, Head, Post, Put};
    assert_eq!(
        methods,
        vec![
            Head, Post, Put, Delete, //
            Head, Post, Put, Delete, //
            Head,   //
            Head, Head, //
            Head, Head,
        ]
    );
    assert_eq!(sent[10].path, "/lake/root/t/c");
    assert!(script.answers.lock().unwrap().is_empty());
}

/// Fable review 558e8ac, item 3: under [`CopyGuard::List`] an empty source's target is checked before the
/// `PutObject`, so a store whose condition is not trusted never decides alone: a taken new key and a changed
/// existing one send no `PUT`; a free key is listed, then put; an existing key whose `ETag` matches is put with
/// `If-Match` on it.
#[tokio::test]
async fn the_list_guard_checks_an_empty_source_target_before_the_put() {
    const THERE: &str = "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>root/t/c</Key><Size>0</Size></Contents></ListBucketResult>";
    let mut current = head("\"other\"", 0);
    current.headers.retain(|(k, _)| k == "ETag");
    let mut named = head("\"copied\"", 0);
    named.headers.retain(|(k, _)| k == "ETag");
    let script = Script::from(vec![
        head("e", 0),
        answer(200, THERE),
        head("e", 0),
        current,
        head("e", 0),
        answer(200, EMPTY),
        answer(200, ""),
        head("e", 0),
        named,
        answer(200, ""),
    ]);
    let backend = StaticBackend::new(store(&script).with_copy_guard(CopyGuard::List));
    let (from, to) = (Prefix::key("t/a").unwrap(), Prefix::key("t/c").unwrap());
    let r = backend.copy(&from, &to).await;
    assert!(
        matches!(&r, Err(StorageError::AlreadyExists { key }) if key == "t/c"),
        "{r:?}"
    );
    let over = CopyRequest {
        target_condition: TargetCondition::Etag("\"copied\"".to_owned()),
        ..CopyRequest::new(from.clone(), to.clone())
    };
    let r = backend.copy_with(&over).await;
    assert!(
        matches!(&r, Err(StorageError::TargetChanged { key }) if key == "t/c"),
        "{r:?}"
    );
    backend.copy(&from, &to).await.unwrap();
    backend.copy_with(&over).await.unwrap();
    let sent = script.sent();
    let methods: Vec<_> = sent.iter().map(|r| r.method).collect();
    use Method::{Get, Head, Put};
    assert_eq!(
        methods,
        vec![Head, Get, Head, Head, Head, Get, Put, Head, Head, Put]
    );
    assert_eq!(sent[3].path, "/lake/root/t/c");
    assert_eq!(sent[6].header("if-none-match"), Some("*"));
    assert_eq!(sent[8].path, "/lake/root/t/c");
    assert_eq!(sent[9].header("if-match"), Some("\"copied\""));
    assert_eq!(sent[9].header("if-none-match"), None);
    assert!(script.answers.lock().unwrap().is_empty());
}

/// Fable review 558e8ac, item 4: a store's `404 NoSuchKey` for `If-Match` on a key with no current object
/// (the named target is gone) is `TargetChanged`, on the completion and on an empty source's put; a
/// `NoSuchUpload` stays a refusal, and so does a `NoSuchKey` under `If-None-Match`.
#[tokio::test]
async fn a_gone_target_under_if_match_is_target_changed() {
    let gone = || answer(404, "<Error><Code>NoSuchKey</Code></Error>");
    let script = Script::from(vec![
        // Completion, If-Match, target gone.
        head("e", 3),
        answer(200, CREATED),
        answer(200, PART),
        gone(),
        answer(204, ""),
        // Empty source's put, If-Match, target gone.
        head("e", 0),
        gone(),
        // Completion, If-Match, the upload gone.
        head("e", 3),
        answer(200, CREATED),
        answer(200, PART),
        answer(404, "<Error><Code>NoSuchUpload</Code></Error>"),
        answer(204, ""),
        // Completion, If-None-Match: a NoSuchKey is not a condition answer there.
        head("e", 3),
        answer(200, CREATED),
        answer(200, PART),
        gone(),
        answer(204, ""),
    ]);
    let backend = StaticBackend::new(store(&script));
    let (from, to) = (Prefix::key("t/a").unwrap(), Prefix::key("t/c").unwrap());
    let over = CopyRequest {
        target_condition: TargetCondition::Etag("\"copied\"".to_owned()),
        ..CopyRequest::new(from.clone(), to.clone())
    };
    for _ in 0..2 {
        let r = backend.copy_with(&over).await;
        assert!(
            matches!(&r, Err(StorageError::TargetChanged { key }) if key == "t/c"),
            "{r:?}"
        );
    }
    let r = backend.copy_with(&over).await;
    assert!(
        matches!(&r, Err(StorageError::Refused { operation: "CompleteMultipartUpload", status: 404, code, .. }) if code == "NoSuchUpload"),
        "{r:?}"
    );
    let r = backend.copy(&from, &to).await;
    assert!(
        matches!(&r, Err(StorageError::Refused { operation: "CompleteMultipartUpload", status: 404, code, .. }) if code == "NoSuchKey"),
        "{r:?}"
    );
    let sent = script.sent();
    let methods: Vec<_> = sent.iter().map(|r| r.method).collect();
    use Method::{Delete, Head, Post, Put};
    assert_eq!(
        methods,
        vec![
            Head, Post, Put, Post, Delete, //
            Head, Put, //
            Head, Post, Put, Post, Delete, //
            Head, Post, Put, Post, Delete,
        ]
    );
    assert!(script.answers.lock().unwrap().is_empty());
}

#[test]
fn copy_checksum_reads_its_store_setting() {
    assert_eq!(CopyChecksum::KEY, "krishiv.platform.storage.copyChecksum");
    assert_eq!(CopyChecksum::parse("none").unwrap(), CopyChecksum::None);
    assert_eq!(CopyChecksum::parse("sha256").unwrap(), CopyChecksum::Sha256);
    for bad in ["", "SHA256", "crc32", "none "] {
        assert!(
            matches!(CopyChecksum::parse(bad), Err(StorageError::Config { reason }) if reason.contains("copyChecksum")),
            "{bad:?}"
        );
    }
}

fn probe_key(end: &str) -> String {
    format!(
        "/lake/root/.krishiv-probe/copy-{}-{end}",
        t0().as_nanosecond()
    )
}

/// The probe's requests after its put: the copy's `HEAD`, upload, part copy and completion, then the deletes.
fn probe_answers(part: HttpResponse, after_part: Vec<HttpResponse>) -> Vec<HttpResponse> {
    let mut answers = vec![
        answer(200, ""),
        head("\"s1\"", 18),
        answer(200, CREATED),
        part,
    ];
    answers.extend(after_part);
    answers
}

fn probe_store(script: &Script) -> S3Store<&Script> {
    store(script).with_copy_checksum(CopyChecksum::Sha256)
}

#[tokio::test]
async fn copy_probe_runs_only_on_a_sha256_store() {
    let script = Script::default();
    StaticBackend::new(store(&script))
        .probe_copy_checksum()
        .await
        .unwrap();
    sts_backend(&script).probe_copy_checksum().await.unwrap();
    assert!(script.sent().is_empty());
}

#[tokio::test]
async fn copy_probe_puts_a_checksummed_source_copies_it_and_deletes_both() {
    let script = Script::from(probe_answers(
        answer(200, PART),
        vec![answer(200, DONE), answer(204, ""), answer(204, "")],
    ));
    StaticBackend::new(probe_store(&script))
        .probe_copy_checksum()
        .await
        .unwrap();
    let sent = script.sent();
    let methods: Vec<_> = sent.iter().map(|r| r.method).collect();
    use Method::{Delete, Head, Post, Put};
    assert_eq!(methods, vec![Put, Head, Post, Put, Post, Delete, Delete]);
    assert_eq!(sent[0].path, probe_key("src"));
    assert_eq!(sent[0].body, b"krishiv copy probe");
    assert_eq!(
        sent[0].header("x-amz-checksum-sha256"),
        Some("FytlEPVBXiJqW2SWEUlQwUPg418SMvb2IvAjD2R90NY=")
    );
    assert_eq!(sent[2].path, probe_key("dst"));
    assert_eq!(sent[2].header("x-amz-checksum-algorithm"), Some("SHA256"));
    assert_eq!(sent[5].path, probe_key("dst"));
    assert_eq!(sent[6].path, probe_key("src"));
}

#[tokio::test]
async fn copy_probe_fails_on_a_store_that_keeps_no_sha256() {
    // The put is taken, but the source's `HEAD` has no SHA-256: the copy goes the plain way and passes,
    // so the setting would do nothing on this store.
    let mut plain = head("\"s1\"", 18);
    plain
        .headers
        .retain(|(k, _)| !k.eq_ignore_ascii_case("x-amz-checksum-sha256"));
    let script = Script::from(vec![
        answer(200, ""),
        plain,
        answer(200, CREATED),
        answer(200, PART),
        answer(200, DONE),
        answer(204, ""),
        answer(204, ""),
    ]);
    let (hint, text) = probe_hint(
        StaticBackend::new(probe_store(&script))
            .probe_copy_checksum()
            .await,
    );
    assert!(
        hint.contains("keeps no SHA-256") && hint.contains("copyChecksum = none"),
        "{hint}"
    );
    assert!(text.contains("copy probe"), "{text}");
    let sent = script.sent();
    assert_eq!(sent.len(), 7);
    assert_eq!(sent[2].header("x-amz-checksum-algorithm"), None);
    assert_eq!(sent[5].path, probe_key("dst"));
    assert_eq!(sent[6].path, probe_key("src"));
}

fn probe_hint(r: Result<(), StorageError>) -> (&'static str, String) {
    match r {
        Err(e @ StorageError::CopyProbe { hint, .. }) => (hint, e.to_string()),
        other => panic!("not a copy probe failure: {other:?}"),
    }
}

#[tokio::test]
async fn copy_probe_refused_part_copy_names_copy_checksum_none_and_cleans_up() {
    let script = Script::from(probe_answers(
        answer(400, "<Error><Code>InvalidArgument</Code></Error>"),
        vec![answer(204, ""), answer(204, ""), answer(204, "")],
    ));
    let (hint, text) = probe_hint(
        sts_backend_on(probe_store(&script))
            .probe_copy_checksum()
            .await,
    );
    assert!(hint.contains("krishiv.platform.storage.copyChecksum = none"));
    assert!(text.contains("copy probe") && text.contains("UploadPartCopy"));
    let sent = script.sent();
    use Method::Delete;
    // The abort of the refused upload, then the target and the source.
    assert_eq!(sent.len(), 7);
    assert_eq!(sent[4].method, Delete);
    assert_eq!(query(&sent[4], "uploadId").as_deref(), Some("up&1"));
    assert_eq!(sent[5].path, probe_key("dst"));
    assert_eq!(sent[6].path, probe_key("src"));
}

fn sts_backend_on(store: S3Store<&Script>) -> StsBackend<&Script, Kept> {
    StsBackend::with_recorder(
        store,
        "http://minio:9000",
        None,
        jiff::SignedDuration::ZERO,
        Kept::default(),
    )
    .unwrap()
}

#[tokio::test]
async fn copy_probe_refused_upload_names_copy_checksum_none() {
    let script = Script::from(vec![
        answer(200, ""),
        head("\"s1\"", 18),
        answer(400, "<Error><Code>InvalidRequest</Code></Error>"),
        answer(204, ""),
        answer(204, ""),
    ]);
    let (hint, _) = probe_hint(
        StaticBackend::new(probe_store(&script))
            .probe_copy_checksum()
            .await,
    );
    assert!(hint.contains("copyChecksum = none"));
}

#[tokio::test]
async fn copy_probe_other_failures_name_the_key_or_the_endpoint() {
    // A refused put: the backend's key, and both deletes still run.
    let script = Script::from(vec![
        answer(403, "<Error><Code>AccessDenied</Code></Error>"),
        answer(204, ""),
        answer(204, ""),
    ]);
    let (hint, _) = probe_hint(probe_store(&script).probe_copy_checksum().await);
    assert!(hint.contains("backend's key"), "{hint}");
    assert_eq!(script.sent().len(), 3);
    // A 400 or 501 of the put: a store that refuses its checksum header, so `copyChecksum`'s.
    for status in [400, 501] {
        let script = Script::from(vec![
            answer(status, "<Error><Code>NotImplemented</Code></Error>"),
            answer(204, ""),
            answer(204, ""),
        ]);
        let (hint, text) = probe_hint(probe_store(&script).probe_copy_checksum().await);
        assert!(
            hint.contains("copyChecksum = none") && text.contains("PutObject"),
            "{hint}"
        );
        assert_eq!(script.sent().len(), 3);
    }
    // No answer at all: the endpoint, and no deletes (each would wait out its own timeout).
    let script = Script::default();
    let (hint, _) = probe_hint(probe_store(&script).probe_copy_checksum().await);
    assert!(hint.contains("endpoint"), "{hint}");
    assert_eq!(script.sent().len(), 1);
    // A 403 of the part copy (the key may not read the source) is the key's, not `copyChecksum`'s.
    let script = Script::from(probe_answers(
        answer(403, "<Error><Code>AccessDenied</Code></Error>"),
        vec![answer(204, ""), answer(204, ""), answer(204, "")],
    ));
    let (hint, text) = probe_hint(probe_store(&script).probe_copy_checksum().await);
    assert!(
        hint.contains("backend's key") && text.contains("UploadPartCopy"),
        "{hint}"
    );
    // A 400 of the SHA256 upload's completion is `copyChecksum`'s.
    let script = Script::from(probe_answers(
        answer(200, PART),
        vec![
            answer(400, "<Error><Code>InvalidPart</Code></Error>"),
            answer(204, ""),
            answer(204, ""),
            answer(204, ""),
        ],
    ));
    let (hint, text) = probe_hint(probe_store(&script).probe_copy_checksum().await);
    assert!(
        hint.contains("copyChecksum = none") && text.contains("CompleteMultipartUpload"),
        "{hint}"
    );
    // An answer S3 does not give (an upload without `<UploadId>`): the endpoint, not a refusal.
    let script = Script::from(vec![
        answer(200, ""),
        head("\"s1\"", 18),
        answer(200, "<InitiateMultipartUploadResult/>"),
        answer(204, ""),
        answer(204, ""),
    ]);
    let (hint, _) = probe_hint(probe_store(&script).probe_copy_checksum().await);
    assert!(hint.contains("endpoint"), "{hint}");
    // A copy that passed but whose delete was refused still fails start.
    let script = Script::from(probe_answers(
        answer(200, PART),
        vec![
            answer(200, DONE),
            answer(403, "<Error><Code>AccessDenied</Code></Error>"),
            answer(204, ""),
        ],
    ));
    let (hint, text) = probe_hint(probe_store(&script).probe_copy_checksum().await);
    assert!(
        hint.contains("backend's key") && text.contains("DeleteObject"),
        "{text}"
    );
}

#[test]
fn a_public_address_is_signed_as_a_client_sends_it() {
    for (given, named) in [
        (
            "https://Files.Example.com:443/",
            "https://files.example.com",
        ),
        ("http://files.example.com:80", "http://files.example.com"),
        (
            "https://files.example.com:80",
            "https://files.example.com:80",
        ),
        ("https://files.example.com./", "https://files.example.com"),
        (
            "https://files.example.com.:9000",
            "https://files.example.com:9000",
        ),
        ("https://[::1]:443", "https://[::1]"),
        ("https://[::1]", "https://[::1]"),
    ] {
        let script = Script::new(vec![]);
        let backend = store(&script).with_public_endpoint(given).unwrap();
        assert_eq!(backend.public_address().as_deref(), Some(named));
    }
}

#[tokio::test]
async fn signed_urls_name_the_public_address_and_one_object() {
    let script = Script::new(vec![]);
    let public = store(&script)
        .with_public_endpoint("https://files.example.com:9443/")
        .unwrap();
    let backend = StaticBackend::new(public);
    let key = Prefix::key("o/o1/w/w1/v/v1/raw/a.csv").unwrap();
    let read = KeyRequest {
        prefix: key.clone(),
        ..request(AccessMode::Read, Caller::Client)
    };
    let name = "r\u{e9}sum\u{e9}\"; x=.csv";
    let made = backend.read_url(&read, &key, name, 900).await.unwrap();
    assert_eq!(format!("{made:?}"), "ReadUrl(<redacted>)");
    let url = made.into_string();
    assert!(
        url.starts_with("https://files.example.com:9443/lake/root/o/o1/w/w1/v/v1/raw/a.csv?"),
        "{url}"
    );
    for part in [
        // `attachment; filename*=UTF-8''<the name, every byte but the unreserved ones encoded>`, itself encoded.
        "response-content-disposition=attachment%3B%20filename%2A%3DUTF-8%27%27r%25C3%25A9sum%25C3%25A9%2522%253B%2520x%253D.csv&",
        "response-content-type=application%2Foctet-stream",
        "X-Amz-Expires=900",
        "X-Amz-SignedHeaders=host",
    ] {
        assert!(url.contains(part), "{part} in {url}");
    }

    // Only `read` on the one key the request is for, for at most 15 minutes.
    let write = KeyRequest {
        mode: AccessMode::Write,
        ..read.clone()
    };
    let other = Prefix::key("o/o1/w/w1/v/v1/raw/b.csv").unwrap();
    let folder = Prefix::folder("o/o1/w/w1/v/v1/raw").unwrap();
    let wide = KeyRequest {
        prefix: folder.clone(),
        ..read.clone()
    };
    assert!(matches!(
        backend.read_url(&write, &key, "a", 900).await,
        Err(StorageError::ModeRefused { .. })
    ));
    for (request, key) in [(&read, &other), (&wide, &key), (&wide, &folder)] {
        assert!(matches!(
            backend.read_url(request, key, "a", 900).await,
            Err(StorageError::WrongShape { .. })
        ));
    }
    assert!(matches!(
        backend.read_url(&read, &key, "a", 901).await,
        Err(StorageError::Signing { .. })
    ));

    // A part's URL names the same address.
    let staging = Prefix::key("o/o1/w/w1/v/v1/.staging/h1").unwrap();
    let upload = KeyRequest {
        prefix: staging.clone(),
        ..write
    };
    let spec = PartSpec {
        number: 1,
        size: 1,
        checksum_sha256: "x".to_owned(),
    };
    let part = backend
        .part_url(&upload, &staging, "id", &spec, 60)
        .await
        .unwrap();
    let put = backend
        .put_url(&upload, &staging, 3, "c2hh", 60)
        .await
        .unwrap();
    assert!(
        put.url
            .starts_with("https://files.example.com:9443/lake/root/o/o1/w/w1/v/v1/.staging/h1?"),
        "{}",
        put.url
    );
    assert!(
        put.url.contains(
            "X-Amz-SignedHeaders=content-length%3Bhost%3Bif-none-match%3Bx-amz-checksum-sha256"
        ),
        "{}",
        put.url
    );
    for (name, value) in [
        ("content-length", "3"),
        ("if-none-match", "*"),
        ("x-amz-checksum-sha256", "c2hh"),
    ] {
        assert!(
            put.headers.iter().any(|(n, v)| n == name && v == value),
            "{name}: {:?}",
            put.headers
        );
    }
    assert!(
        part.url
            .starts_with("https://files.example.com:9443/lake/root/o/o1/w/w1/v/v1/.staging/h1?"),
        "{}",
        part.url
    );
    assert!(script.sent().is_empty());
    assert!(
        store(&script)
            .with_public_endpoint("files.example.com")
            .is_err()
    );

    assert!(
        StaticBackend::new(store(&script))
            .gives_read_urls(&key)
            .is_ok()
    );
    assert!(sts_backend_on(store(&script)).gives_read_urls(&key).is_ok());
    assert!(script.sent().is_empty());

    // With no public address there is no URL at all, not one for the store's own address.
    let backend = StaticBackend::new(store(&script).without_public_endpoint());
    assert!(matches!(
        backend.gives_read_urls(&key),
        Err(StorageError::NoPublicAddress { .. })
    ));
    assert!(matches!(
        backend.read_url(&read, &key, "a", 900).await,
        Err(StorageError::NoPublicAddress { .. })
    ));
    assert!(matches!(
        backend.part_url(&upload, &staging, "id", &spec, 60).await,
        Err(StorageError::NoPublicAddress { .. })
    ));
    assert!(matches!(
        backend.put_url(&upload, &staging, 1, "x", 60).await,
        Err(StorageError::NoPublicAddress { .. })
    ));
    assert!(matches!(
        backend.start_upload(&upload, &staging).await,
        Err(StorageError::NoPublicAddress { .. })
    ));

    // And no key is cut for one.
    let backend = StsBackend::with_recorder(
        store(&script).without_public_endpoint(),
        "http://minio:9000",
        None,
        jiff::SignedDuration::from_secs(60),
        Kept::default(),
    )
    .unwrap();
    assert!(matches!(
        backend.gives_read_urls(&key),
        Err(StorageError::NoPublicAddress { .. })
    ));
    assert!(matches!(
        backend.read_url(&read, &key, "a", 900).await,
        Err(StorageError::NoPublicAddress { .. })
    ));
    assert!(matches!(
        backend.part_url(&upload, &staging, "id", &spec, 60).await,
        Err(StorageError::NoPublicAddress { .. })
    ));
    assert!(matches!(
        backend.put_url(&upload, &staging, 1, "x", 60).await,
        Err(StorageError::NoPublicAddress { .. })
    ));
    assert!(matches!(
        backend.start_upload(&upload, &staging).await,
        Err(StorageError::NoPublicAddress { .. })
    ));
    assert!(script.sent().is_empty());
}

#[tokio::test]
async fn a_gateway_timeout_of_a_write_leaves_it_unknown() {
    let refused = "<Error><Code>NotImplemented</Code></Error>";
    let script = Script::from(vec![
        head("e", 0),
        answer(504, ""),
        answer(408, ""),
        head("e", 0),
        answer(501, refused),
        answer(403, ""),
    ]);
    let backend = StaticBackend::new(store(&script));
    let request = CopyRequest::new(Prefix::key("t/a").unwrap(), Prefix::key("t/c").unwrap());
    let copied = backend.copy_by(&request, None).await;
    assert!(copied.unwrap_err().write_is_unknown());
    let deleted = backend
        .delete_match_by(&request.target, "\"e\"", None)
        .await;
    assert!(deleted.unwrap_err().write_is_unknown());
    // A store that says it does not do this, or refuses it, wrote nothing.
    let copied = backend.copy_by(&request, None).await;
    assert!(!copied.unwrap_err().write_is_unknown());
    let deleted = backend
        .delete_match_by(&request.target, "\"e\"", None)
        .await;
    assert!(!deleted.unwrap_err().write_is_unknown());
}
