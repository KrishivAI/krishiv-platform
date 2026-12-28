// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One whole object on the `static` and `sts` backends against a scripted transport: the requests built and how
//! the answers are read (the MinIO runs are in `krishiv-platform-ext-tests`).
#![expect(
    clippy::unwrap_used,
    reason = "a test fixture that does not parse fails the test at once"
)]

use std::collections::VecDeque;
use std::sync::Mutex;

use krishiv_platform_ext::storage::sigv4::{HttpRequest, Method};
use krishiv_platform_ext::storage::{
    AccessMode, Caller, HASH_RANGE, HttpResponse, KeyCut, KeyRecorder, KeyRequest, ObjectStat,
    ObjectVersion, Prefix, RecordError, S3Store, S3Transport, StaticBackend, StorageBackend,
    StorageError, StoredPart, StsBackend, VendedKey, WRITE_TIMEOUT,
};

/// Answers in order and records every request; with no answer left it never answers.
#[derive(Debug, Default)]
struct Script {
    answers: Mutex<VecDeque<HttpResponse>>,
    sent: Mutex<Vec<HttpRequest>>,
}

impl S3Transport for &Script {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, std::io::Error> {
        self.sent.lock().unwrap().push(request);
        let next = self.answers.lock().unwrap().pop_front();
        match next {
            Some(answer) => Ok(answer),
            None => std::future::pending().await,
        }
    }
}

impl Script {
    fn sent(&self) -> Vec<HttpRequest> {
        self.sent.lock().unwrap().clone()
    }
}

fn script(answers: Vec<HttpResponse>) -> Script {
    Script {
        answers: Mutex::new(answers.into()),
        sent: Mutex::default(),
    }
}

fn answer(status: u16, headers: &[(&str, &str)], body: &str) -> HttpResponse {
    HttpResponse {
        status,
        headers: headers
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        body: body.as_bytes().to_vec(),
    }
}

fn store(script: &Script) -> S3Store<&Script> {
    S3Store::new(
        script,
        "http://minio:9000",
        "us-east-1",
        "lake",
        "root",
        key(),
    )
    .unwrap()
    .with_clock(t0)
}

fn key() -> VendedKey {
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

/// Takes every record and keeps none (the records are `s3_backends.rs`'s).
#[derive(Debug)]
struct Unkept;

impl KeyRecorder for Unkept {
    async fn record(&self, _: KeyCut) -> Result<(), RecordError> {
        Ok(())
    }
}

fn sts(script: &Script) -> StsBackend<&Script, Unkept> {
    StsBackend::with_recorder(
        store(script),
        "http://sts:1",
        None,
        jiff::SignedDuration::from_secs(900),
        Unkept,
    )
    .unwrap()
}

fn commit() -> KeyRequest {
    KeyRequest {
        org_id: "o1".to_owned(),
        workspace_id: "w1".to_owned(),
        principal_id: "usr_0123456789abcdefghijklmnop".to_owned(),
        object_id: "tbl_abcdefghijklmnopqrstuvwxyz".to_owned(),
        prefix: Prefix::folder("t/t1").unwrap(),
        mode: AccessMode::Commit,
        caller: Caller::CommitPath,
        member_id: None,
        support_id: "s1".to_owned(),
    }
}

fn file() -> Prefix {
    Prefix::key("t/t1/metadata/1.metadata.json").unwrap()
}

fn vended() -> HttpResponse {
    answer(
        200,
        &[],
        "<Credentials><AccessKeyId>ASIATEMP</AccessKeyId><SecretAccessKey>s</SecretAccessKey>\
         <SessionToken>tok</SessionToken><Expiration>2026-12-01T10:15:00Z</Expiration></Credentials>",
    )
}

async fn read(answers: Vec<HttpResponse>, max: u64) -> (Result<Vec<u8>, StorageError>, Script) {
    let script = script(answers);
    let got = StaticBackend::new(store(&script)).read(&file(), max).await;
    (got, script)
}

#[tokio::test]
async fn a_read_asks_for_one_byte_past_its_bound() {
    let whole = answer(206, &[("Content-Range", "bytes 0-2/3")], "abc");
    let (got, script) = read(vec![whole], 3).await;
    assert_eq!(got.unwrap(), b"abc");
    let sent = script.sent();
    assert_eq!(sent[0].method, Method::Get);
    assert_eq!(sent[0].path, "/lake/root/t/t1/metadata/1.metadata.json");
    assert_eq!(sent[0].header("range"), Some("bytes=0-3"));
    let auth = sent[0].header("authorization").unwrap();
    assert!(auth.contains("Credential=AKIDPLATFORM/") && auth.contains("range"));

    let (_, script) = read(vec![answer(500, &[], "")], u64::MAX).await;
    let sent = script.sent();
    assert_eq!(sent[0].header("range"), Some("bytes=0-9223372036854775807"));
}

#[tokio::test]
async fn a_read_tells_missing_too_large_and_a_store_failure_apart() {
    let missing = "<Error><Code>NoSuchKey</Code></Error>";
    let (got, _) = read(vec![answer(404, &[], missing)], 3).await;
    assert!(matches!(got, Err(StorageError::NotFound { .. })), "{got:?}");

    // Past the bound: by the size a partial answer names, and by the bytes of one that ignored the range.
    for over in [
        answer(206, &[("Content-Range", "bytes 0-3/9")], "abcd"),
        answer(200, &[("Content-Length", "9")], "abcd"),
        answer(200, &[], "abcd"),
    ] {
        let (got, _) = read(vec![over], 3).await;
        assert!(
            matches!(got, Err(StorageError::TooLargeToRead { max: 3, .. })),
            "{got:?}"
        );
    }

    for (status, body, code) in [
        (
            404,
            "<Error><Code>NoSuchBucket</Code></Error>",
            "NoSuchBucket",
        ),
        (
            403,
            "<Error><Code>AccessDenied</Code></Error>",
            "AccessDenied",
        ),
        (503, "", ""),
    ] {
        let (got, _) = read(vec![answer(status, &[], body)], 3).await;
        assert!(
            matches!(&got, Err(StorageError::Refused { status: s, code: c, .. }) if *s == status && c == code),
            "{got:?}"
        );
    }
}

#[tokio::test]
async fn a_read_never_answers_part_of_an_object() {
    for part in [
        answer(206, &[("Content-Range", "bytes 0-2/3")], "ab"),
        answer(206, &[("Content-Range", "bytes 1-2/3")], "bc"),
        // The range must be the body: `0-1` with three bytes, or a last byte past the size.
        answer(206, &[("Content-Range", "bytes 0-1/3")], "abc"),
        answer(206, &[("Content-Range", "bytes 0-2/2")], "abc"),
        answer(206, &[("Content-Range", "bytes 0-x/3")], "abc"),
        answer(206, &[], "abc"),
        answer(200, &[("Content-Length", "3")], "ab"),
        answer(200, &[("Content-Length", "x")], "ab"),
    ] {
        let (got, _) = read(vec![part], 3).await;
        assert!(
            matches!(got, Err(StorageError::BadResponse { .. })),
            "{got:?}"
        );
    }
}

#[tokio::test]
async fn an_unsatisfied_range_is_an_empty_object_only_when_its_head_says_so() {
    let refused = || answer(416, &[], "<Error><Code>InvalidRange</Code></Error>");
    let (got, script) = read(
        vec![refused(), answer(200, &[("Content-Length", "0")], "")],
        3,
    )
    .await;
    assert_eq!(got.unwrap(), b"");
    assert_eq!(script.sent()[1].method, Method::Head);

    let (got, _) = read(
        vec![refused(), answer(200, &[("Content-Length", "7")], "")],
        3,
    )
    .await;
    assert!(
        matches!(got, Err(StorageError::BadResponse { .. })),
        "{got:?}"
    );
    let (got, _) = read(vec![refused(), answer(404, &[], "")], 3).await;
    assert!(matches!(got, Err(StorageError::NotFound { .. })), "{got:?}");
    let (got, _) = read(vec![refused(), answer(500, &[], "")], 3).await;
    assert!(
        matches!(got, Err(StorageError::Refused { status: 500, .. })),
        "{got:?}"
    );
}

#[tokio::test]
async fn a_write_is_create_only_and_signed_with_the_commit_key() {
    let script = script(vec![vended(), answer(200, &[], "")]);
    sts(&script)
        .put_new(&commit(), &file(), b"{}".to_vec())
        .await
        .unwrap();
    let sent = script.sent();
    assert_eq!(sent.len(), 2);
    let policy = String::from_utf8(sent[0].body.clone()).unwrap();
    assert!(policy.contains("metadata"), "{policy}");
    assert_eq!(sent[1].method, Method::Put);
    assert_eq!(sent[1].path, "/lake/root/t/t1/metadata/1.metadata.json");
    assert_eq!(sent[1].header("if-none-match"), Some("*"));
    assert_eq!(sent[1].header("x-amz-security-token"), Some("tok"));
    let auth = sent[1].header("authorization").unwrap();
    assert!(auth.contains("Credential=ASIATEMP/") && auth.contains("if-none-match"));
    assert_eq!(sent[1].body, b"{}");
}

#[tokio::test]
async fn a_write_that_does_not_land_is_an_error() {
    let put = |answers| async {
        let script = script(answers);
        StaticBackend::new(store(&script))
            .put_new(&commit(), &file(), vec![1])
            .await
    };
    let got = put(vec![answer(412, &[], "")]).await;
    assert!(
        matches!(got, Err(StorageError::AlreadyExists { .. })),
        "{got:?}"
    );
    let error = "<Error><Code>InternalError</Code></Error>";
    for status in [400, 403, 404, 409] {
        let got = put(vec![answer(status, &[], error)]).await;
        assert!(
            matches!(&got, Err(e @ StorageError::Refused { status: s, .. }) if *s == status && !e.write_is_unknown()),
            "{got:?}"
        );
    }
    // The store may have kept the object: an error after its 200, a server error, a 408, a redirect.
    for status in [200, 307, 408, 500, 503] {
        let got = put(vec![answer(status, &[], error)]).await;
        assert!(
            matches!(&got, Err(e @ StorageError::WriteUnknown { .. }) if e.write_is_unknown()),
            "{got:?}"
        );
    }
    // A 200 whose body is not the empty success: unknown, not written. White space alone is the success.
    let got = put(vec![answer(200, &[], "<html>proxy</html>")]).await;
    assert!(
        matches!(&got, Err(e @ StorageError::WriteUnknown { .. }) if e.write_is_unknown()),
        "{got:?}"
    );
    put(vec![answer(200, &[], "\r\n")]).await.unwrap();
}

/// A connection lost under the put leaves it unknown; one lost under the cut wrote nothing.
#[tokio::test]
async fn a_lost_connection_is_unknown_only_under_the_put() {
    struct Lost(Mutex<VecDeque<HttpResponse>>);
    impl S3Transport for &Lost {
        async fn send(&self, _: HttpRequest) -> Result<HttpResponse, std::io::Error> {
            let next = self.0.lock().unwrap().pop_front();
            next.ok_or_else(|| std::io::ErrorKind::ConnectionReset.into())
        }
    }
    for (answers, unknown) in [(vec![vended()], true), (vec![], false)] {
        let lost = Lost(Mutex::new(answers.into()));
        let backend = StsBackend::with_recorder(
            S3Store::new(&lost, "http://s3:1", "r", "lake", "", key())
                .unwrap()
                .with_clock(t0),
            "http://sts:1",
            None,
            jiff::SignedDuration::from_secs(900),
            Unkept,
        )
        .unwrap();
        let got = backend.put_new(&commit(), &file(), vec![1]).await;
        assert!(
            matches!(&got, Err(e) if e.write_is_unknown() == unknown),
            "{got:?}"
        );
    }
}

/// A task log's chunk is create-only, signed with the store's own key, and refused at any other place.
#[tokio::test]
async fn a_log_chunk_is_create_only_and_stays_in_its_volume() {
    let chunk = Prefix::key("o/a/w/b/v/v1/jobs/r1/load/0-1/0000000000000000").unwrap();
    let script = script(vec![answer(200, &[], ""), answer(412, &[], "")]);
    let logs = store(&script);
    logs.put_log_chunk(&chunk, b"{}".to_vec()).await.unwrap();
    let again = logs.put_log_chunk(&chunk, b"{}".to_vec()).await;
    assert!(
        matches!(again, Err(StorageError::AlreadyExists { .. })),
        "{again:?}"
    );
    let elsewhere = logs.put_log_chunk(&file(), b"{}".to_vec()).await;
    assert!(
        matches!(elsewhere, Err(StorageError::WrongShape { .. })),
        "{elsewhere:?}"
    );
    let sent = script.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].method, Method::Put);
    assert!(sent[0].path.ends_with(chunk.as_str()), "{}", sent[0].path);
    assert_eq!(sent[0].header("if-none-match"), Some("*"));
    assert_eq!(sent[0].header("x-amz-security-token"), None);
}

/// The removal of a run's logs lists that run's folder and deletes what is in it; any other place sends nothing.
#[tokio::test]
async fn a_runs_logs_are_removed_and_nothing_beside_them() {
    let chunk = "root/o/a/w/b/v/v1/jobs/r1/load/0-1/0000000000000000";
    let script = script(vec![listed(chunk), answer(204, &[], "")]);
    let logs = store(&script);
    for refused in [
        Prefix::folder("o/a/w/b/v/v1/jobs/").unwrap(),
        Prefix::folder("o/a/w/b/v/v1/files/r1/").unwrap(),
        Prefix::folder("o/a/w/b/v/v1/jobs/r1/load/").unwrap(),
        Prefix::key("o/a/w/b/v/v1/jobs/r1").unwrap(),
        file(),
    ] {
        let got = logs.remove_run_logs(&refused).await;
        assert!(
            matches!(got, Err(StorageError::WrongShape { .. })),
            "{refused}: {got:?}"
        );
    }
    assert!(script.sent().is_empty());
    logs.remove_run_logs(&Prefix::folder("o/a/w/b/v/v1/jobs/r1/").unwrap())
        .await
        .unwrap();
    let sent = script.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].method, Method::Get);
    assert_eq!(sent[1].method, Method::Delete);
    assert!(sent[1].path.ends_with(chunk), "{}", sent[1].path);
}

/// The transport is told the bound, and its cut-off is the object's size, not a store failure.
#[tokio::test]
async fn a_read_limits_the_answer_the_transport_takes_in() {
    struct Capped(Mutex<Vec<Option<u64>>>);
    impl S3Transport for &Capped {
        async fn send(&self, request: HttpRequest) -> Result<HttpResponse, std::io::Error> {
            self.0.lock().unwrap().push(request.max_response_body);
            Err(std::io::ErrorKind::FileTooLarge.into())
        }
    }
    let capped = Capped(Mutex::default());
    let store = S3Store::new(&capped, "http://s3:1", "r", "lake", "", key()).unwrap();
    for max in [3, 1 << 20, u64::MAX] {
        let got = store.read(&file(), max).await;
        assert!(
            matches!(got, Err(StorageError::TooLargeToRead { max: m, .. }) if m == max),
            "{got:?}"
        );
    }
    // Never under the room an error document needs.
    assert_eq!(
        *capped.0.lock().unwrap(),
        [Some(64 << 10), Some((1 << 20) + 1), Some(u64::MAX)]
    );
}

/// A refused cut writes nothing with the backend's own key.
#[tokio::test]
async fn a_refused_commit_key_writes_nothing() {
    let script = script(vec![answer(403, &[], "")]);
    let got = sts(&script).put_new(&commit(), &file(), vec![1]).await;
    assert!(
        matches!(
            got,
            Err(StorageError::Refused {
                operation: "AssumeRole",
                ..
            })
        ),
        "{got:?}"
    );
    assert_eq!(script.sent().len(), 1);
}

/// The 10 seconds hold for a put that gets no answer, and for a cut that gets none: only the put may have written.
#[tokio::test(start_paused = true)]
async fn a_write_without_an_answer_stops_after_ten_seconds() {
    for (answers, unknown) in [(vec![vended()], true), (vec![], false)] {
        let script = script(answers);
        let start = tokio::time::Instant::now();
        let got = sts(&script).put_new(&commit(), &file(), vec![1]).await;
        assert!(
            matches!(
                (&got, unknown),
                (Err(StorageError::WriteTimeout { .. }), true)
                    | (Err(StorageError::KeyTimeout { .. }), false)
            ),
            "{got:?}"
        );
        assert_eq!(got.unwrap_err().write_is_unknown(), unknown);
        assert_eq!(start.elapsed(), WRITE_TIMEOUT);
    }
}

#[tokio::test]
async fn a_commit_key_on_one_exact_key_writes_nothing() {
    let script = script(vec![]);
    let mut request = commit();
    request.prefix = Prefix::key("t/t1").unwrap();
    let got = StaticBackend::new(store(&script))
        .put_new(&request, &file(), vec![1])
        .await;
    assert!(
        matches!(got, Err(StorageError::WrongShape { .. })),
        "{got:?}"
    );
    assert!(script.sent().is_empty());
}

const SHARE: &str = "o/o1/w/w1/v/vol/shares/s1";

fn share(mode: AccessMode) -> KeyRequest {
    KeyRequest {
        prefix: Prefix::folder(SHARE).unwrap(),
        mode,
        caller: Caller::ResultShare,
        ..commit()
    }
}

fn page(name: &str) -> Prefix {
    Prefix::key(&format!("{SHARE}/{name}")).unwrap()
}

/// A page of a result share is written create-only and read, each with a key cut for that one share's folder.
#[tokio::test]
async fn a_share_page_is_written_and_read_with_the_shares_key() {
    let script = script(vec![
        vended(),
        answer(200, &[], ""),
        vended(),
        answer(200, &[], "[1]"),
    ]);
    let backend = sts(&script);
    let key = page("page-0.json");
    backend
        .put_new(&share(AccessMode::ShareWrite), &key, b"[1]".to_vec())
        .await
        .unwrap();
    let got = backend
        .read_share(&share(AccessMode::ShareRead), &key, 3)
        .await
        .unwrap();
    assert_eq!(got, b"[1]");
    let sent = script.sent();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[1].method, Method::Put);
    assert_eq!(sent[1].header("if-none-match"), Some("*"));
    assert_eq!(sent[3].method, Method::Get);
    for (cut, used) in [(0, 1), (2, 3)] {
        let policy = String::from_utf8(sent[cut].body.clone()).unwrap();
        assert!(policy.contains("shares"), "{policy}");
        assert_eq!(sent[used].header("x-amz-security-token"), Some("tok"));
    }
}

/// Another share's page, another name, another mode, a wider folder and a client's request ask nothing of the store.
#[tokio::test]
async fn a_share_key_reaches_no_other_object() {
    let script = script(vec![]);
    let backend = sts(&script);
    let other = Prefix::key("o/o1/w/w1/v/vol/shares/s2/page-0.json").unwrap();
    let keys = [
        other,
        page("page-.json"),
        page("page-x.json"),
        page("x.json"),
        page("deeper/page-0.json"),
    ];
    for key in &keys {
        let (writes, reads) = (share(AccessMode::ShareWrite), share(AccessMode::ShareRead));
        let write = backend.put_new(&writes, key, vec![1]).await.unwrap_err();
        let read = backend.read_share(&reads, key, 9).await.unwrap_err();
        for got in [write, read] {
            assert!(
                matches!(
                    got,
                    StorageError::OutsideKey { .. } | StorageError::WrongShape { .. }
                ),
                "{key}: {got:?}"
            );
        }
    }
    let key = page("page-0.json");
    let mut wide = share(AccessMode::ShareRead);
    wide.prefix = Prefix::folder("o/o1/w/w1/v/vol/shares").unwrap();
    let got = backend.read_share(&wide, &key, 9).await;
    assert!(
        matches!(got, Err(StorageError::WrongShape { .. })),
        "{got:?}"
    );
    let mut client = share(AccessMode::ShareRead);
    client.caller = Caller::Client;
    let mut client_write = share(AccessMode::ShareWrite);
    client_write.caller = Caller::Client;
    let refused = [
        backend
            .put_new(&share(AccessMode::ShareRead), &key, vec![1])
            .await,
        backend.put_new(&client_write, &key, vec![1]).await,
        backend
            .read_share(&share(AccessMode::ShareWrite), &key, 9)
            .await
            .map(drop),
        backend.read_share(&client, &key, 9).await.map(drop),
    ];
    for got in refused {
        assert!(
            matches!(got, Err(StorageError::ModeRefused { .. })),
            "{got:?}"
        );
    }
    assert!(script.sent().is_empty());
}

async fn stat(answers: Vec<HttpResponse>) -> (Result<Option<ObjectStat>, StorageError>, Script) {
    let script = script(answers);
    let got = sts(&script).stat(&file()).await;
    (got, script)
}

fn listed(key: &str) -> HttpResponse {
    answer(
        200,
        &[],
        &format!(
            "<ListBucketResult><Contents><Key>{key}</Key><Size>3</Size></Contents></ListBucketResult>"
        ),
    )
}

const FULL: &str = "root/t/t1/metadata/1.metadata.json";

#[tokio::test]
async fn a_stat_lists_the_exact_key_then_heads_it_with_its_checksum() {
    let head = answer(
        200,
        &[
            ("ETag", "\"abc\""),
            ("Content-Length", "3"),
            (
                "x-amz-checksum-sha256",
                "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=",
            ),
            ("x-amz-version-id", "v1"),
            ("X-Amz-Meta-Krishiv-Copy", "c2lnbmVk"),
            ("x-amz-meta-a", "first"),
            ("x-amz-meta-", "nameless"),
            ("x-amz-server-side-encryption", "AES256"),
        ],
        "",
    );
    let (got, script) = stat(vec![listed(FULL), head]).await;
    assert_eq!(
        got.unwrap(),
        Some(ObjectStat {
            etag: "\"abc\"".to_owned(),
            size: 3,
            checksum_sha256: Some("ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=".to_owned()),
            version_id: Some("v1".to_owned()),
            metadata: vec![
                ("a".to_owned(), "first".to_owned()),
                ("krishiv-copy".to_owned(), "c2lnbmVk".to_owned()),
            ],
        })
    );
    let sent = script.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].method, Method::Get);
    assert_eq!(sent[0].path, "/lake");
    for (k, v) in [
        ("list-type", "2"),
        ("prefix", FULL),
        ("max-keys", "1"),
        ("encoding-type", "url"),
    ] {
        assert!(
            sent[0].query.contains(&(k.to_owned(), v.to_owned())),
            "{:?}",
            sent[0].query
        );
    }
    assert_eq!(sent[1].method, Method::Head);
    assert_eq!(sent[1].path, format!("/lake/{FULL}"));
    assert_eq!(sent[1].header("x-amz-checksum-mode"), Some("ENABLED"));
    assert!(
        sent[1]
            .header("authorization")
            .unwrap()
            .contains("Credential=AKIDPLATFORM/")
    );
}

#[tokio::test]
async fn a_stat_is_none_unless_the_exact_key_is_listed_and_still_there() {
    // Nothing listed, a sibling listed first, a deeper key listed first: no `HEAD` is sent.
    for list in [
        answer(200, &[], "<ListBucketResult></ListBucketResult>"),
        listed(&format!("{FULL}.bak")),
        listed(&format!("{FULL}/x")),
    ] {
        let (got, script) = stat(vec![list]).await;
        assert_eq!(got.unwrap(), None);
        assert_eq!(script.sent().len(), 1);
    }
    // Deleted between the list and the `HEAD`.
    let (got, _) = stat(vec![listed(FULL), answer(404, &[], "")]).await;
    assert_eq!(got.unwrap(), None);
    // A URL-encoded key is decoded before it is compared.
    let encoded = listed("root/t/t1/metadata/1%2Emetadata.json");
    let head = answer(
        200,
        &[
            ("ETag", "\"e\""),
            ("Content-Length", "0"),
            ("x-amz-checksum-sha256", ""),
        ],
        "",
    );
    let (got, _) = stat(vec![encoded, head]).await;
    let got = got.unwrap().unwrap();
    assert_eq!(
        (got.size, got.checksum_sha256, got.version_id),
        (0, None, None)
    );
}

#[tokio::test]
async fn a_stat_refuses_what_it_cannot_read() {
    let refused = answer(403, &[], "<Error><Code>AccessDenied</Code></Error>");
    let (got, _) = stat(vec![refused]).await;
    assert!(
        matches!(&got, Err(StorageError::Refused { operation: "ListObjectsV2", status: 403, code, .. }) if code == "AccessDenied"),
        "{got:?}"
    );
    let (got, _) = stat(vec![listed(FULL), answer(403, &[], "")]).await;
    assert!(
        matches!(
            got,
            Err(StorageError::Refused {
                operation: "HeadObject",
                status: 403,
                ..
            })
        ),
        "{got:?}"
    );
    for (list, why) in [
        (
            HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: vec![0xff],
            },
            "not UTF-8",
        ),
        (
            answer(
                200,
                &[],
                "<ListBucketResult><Contents><Size>1</Size></Contents></ListBucketResult>",
            ),
            "an entry has no key",
        ),
        (listed("root/%ZZ"), "a key is not URL-encoded UTF-8"),
    ] {
        let (got, _) = stat(vec![list]).await;
        assert!(
            matches!(&got, Err(StorageError::BadResponse { reason, .. }) if *reason == why),
            "{got:?}"
        );
    }
    for head in [
        answer(200, &[("Content-Length", "3")], ""),
        answer(200, &[("ETag", "\"e\"")], ""),
    ] {
        let (got, _) = stat(vec![listed(FULL), head]).await;
        assert!(
            matches!(
                got,
                Err(StorageError::BadResponse {
                    operation: "HeadObject",
                    ..
                })
            ),
            "{got:?}"
        );
    }
    let script = script(vec![]);
    let got = sts(&script).stat(&Prefix::folder("t/t1").unwrap()).await;
    assert!(
        matches!(got, Err(StorageError::WrongShape { .. })),
        "{got:?}"
    );
    assert!(script.sent().is_empty());
}

/// Serves one object's bytes by the `range` asked for, records the largest body it handed over and the
/// `if-match` of every request; `change_after` requests in, a conditional request is answered `412`.
struct Ranged {
    object: Vec<u8>,
    largest: Mutex<usize>,
    if_match: Mutex<Vec<Option<String>>>,
    change_after: usize,
}

impl S3Transport for &Ranged {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, std::io::Error> {
        let mut seen = self.if_match.lock().unwrap();
        seen.push(request.header("if-match").map(str::to_owned));
        if seen.len() > self.change_after && request.header("if-match").is_some() {
            return Ok(answer(412, &[], ""));
        }
        let range = request
            .header("range")
            .unwrap()
            .strip_prefix("bytes=")
            .unwrap();
        let (first, last) = range.split_once('-').unwrap();
        let first: usize = first.parse().unwrap();
        let last = last.parse::<usize>().unwrap().min(self.object.len() - 1);
        let body = self.object[first..=last].to_vec();
        let mut largest = self.largest.lock().unwrap();
        *largest = (*largest).max(body.len());
        let content_range = format!("bytes {first}-{last}/{}", self.object.len());
        Ok(HttpResponse {
            status: 206,
            headers: vec![
                ("Content-Range".to_owned(), content_range),
                ("ETag".to_owned(), "\"v1\"".to_owned()),
            ],
            body,
        })
    }
}

fn ranged(len: usize, change_after: usize) -> Ranged {
    Ranged {
        object: (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect(),
        largest: Mutex::new(0),
        if_match: Mutex::default(),
        change_after,
    }
}

fn ranged_store(transport: &Ranged) -> StaticBackend<&Ranged> {
    let store = S3Store::new(
        transport,
        "http://minio:9000",
        "us-east-1",
        "lake",
        "root",
        key(),
    )
    .unwrap()
    .with_clock(t0);
    StaticBackend::new(store)
}

#[tokio::test]
async fn a_hash_reads_the_object_in_bounded_ranges() {
    use sha2::{Digest as _, Sha256};
    let range = usize::try_from(HASH_RANGE).unwrap();
    let transport = ranged(2 * range + 5, usize::MAX);
    let got = ranged_store(&transport)
        .sha256(&file(), u64::MAX)
        .await
        .unwrap();
    assert_eq!(got, <[u8; 32]>::from(Sha256::digest(&transport.object)));
    assert_eq!(*transport.largest.lock().unwrap(), range);
    // Three ranges; every one after the first holds the first's ETag.
    let if_match = transport.if_match.lock().unwrap().clone();
    assert_eq!(
        if_match,
        [None, Some("\"v1\"".to_owned()), Some("\"v1\"".to_owned())]
    );
}

#[tokio::test]
async fn a_hash_refuses_an_object_too_large_or_changed() {
    let range = usize::try_from(HASH_RANGE).unwrap();
    let transport = ranged(range + 1, usize::MAX);
    let got = ranged_store(&transport).sha256(&file(), HASH_RANGE).await;
    assert!(
        matches!(got, Err(StorageError::TooLargeToRead { .. })),
        "{got:?}"
    );

    let transport = ranged(range + 1, 1);
    let got = ranged_store(&transport).sha256(&file(), u64::MAX).await;
    assert!(
        matches!(got, Err(StorageError::BadResponse { reason, .. }) if reason.contains("changed")),
        "{got:?}"
    );

    let (got, _) = {
        let script = script(vec![answer(
            404,
            &[],
            "<Error><Code>NoSuchKey</Code></Error>",
        )]);
        let got = StaticBackend::new(store(&script)).sha256(&file(), 9).await;
        (got, script)
    };
    assert!(matches!(got, Err(StorageError::NotFound { .. })), "{got:?}");

    // An empty object: no range to satisfy, the head says size 0.
    let script = script(vec![
        answer(416, &[], ""),
        answer(200, &[("Content-Length", "0")], ""),
    ]);
    let got = StaticBackend::new(store(&script)).sha256(&file(), 9).await;
    assert_eq!(
        got.unwrap(),
        <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest([]))
    );
}

/// Review 9e13ddb49 nits a and b: a first range of several with no `ETag` is refused (the later ranges could carry
/// no condition), and a later range the store cannot satisfy (`416`: the object shrank) is a change.
#[tokio::test]
async fn a_hash_refuses_a_first_range_with_no_etag_and_a_later_416() {
    let range = usize::try_from(HASH_RANGE).unwrap();
    let body = "a".repeat(range);
    let content_range = format!("bytes 0-{}/{}", range - 1, range + 1);
    let first = script(vec![answer(
        206,
        &[("Content-Range", &content_range)],
        &body,
    )]);
    let got = StaticBackend::new(store(&first))
        .sha256(&file(), u64::MAX)
        .await;
    assert!(
        matches!(&got, Err(StorageError::BadResponse { reason, .. }) if reason.contains("no ETag")),
        "{got:?}"
    );

    let later = script(vec![
        answer(
            206,
            &[("Content-Range", &content_range), ("ETag", "\"v1\"")],
            &body,
        ),
        answer(416, &[], "<Error><Code>InvalidRange</Code></Error>"),
    ]);
    let got = StaticBackend::new(store(&later))
        .sha256(&file(), u64::MAX)
        .await;
    assert!(
        matches!(&got, Err(StorageError::BadResponse { reason, .. }) if reason.contains("changed")),
        "{got:?}"
    );
}

/// A range asks once, with the caller's `ETag`, and takes only the exact bytes asked for.
#[tokio::test]
async fn a_range_read_is_exact_and_conditional() {
    let transport = ranged(10, usize::MAX);
    let got = ranged_store(&transport)
        .read_range(&file(), "\"v1\"", 3, 4)
        .await;
    assert_eq!(got.unwrap(), [3, 4, 5, 6]);
    assert_eq!(
        *transport.if_match.lock().unwrap(),
        [Some("\"v1\"".to_owned())]
    );

    let gone = "<Error><Code>NoSuchKey</Code></Error>";
    let denied = "<Error><Code>AccessDenied</Code></Error>";
    let whole = |body| answer(200, &[], body);
    let part = |range, body| answer(206, &[("Content-Range", range)], body);
    for (offset, reply, want) in [
        (0, whole("abcd"), "ok"),
        (0, whole("abcde"), "whole object"),
        (1, whole("abcd"), "whole object"),
        (1, answer(206, &[], "abcd"), "does not say its range"),
        (1, part("bytes 0-3/9", "abcd"), "not the range"),
        (1, part("bytes 1-3/4", "abc"), "not the range"),
        (1, part("bytes 1-4/9", "abc"), "not the range"),
        (1, part("bytes 1-4/4", "abcd"), "not the range"),
        (1, answer(412, &[], ""), "changed"),
        (1, answer(416, &[], ""), "changed"),
        (1, answer(404, &[], gone), "NotFound"),
        (1, answer(403, &[], denied), "AccessDenied"),
    ] {
        let script = script(vec![reply]);
        let got = StaticBackend::new(store(&script))
            .read_range(&file(), "\"v1\"", offset, 4)
            .await;
        let text = got.map_or_else(
            |e| format!("{e:?}"),
            |body| {
                assert_eq!(body, b"abcd");
                "ok".to_owned()
            },
        );
        assert!(text.contains(want), "{want}: {text}");
    }

    // Nothing asked for costs no request; a range past the largest object is refused before one.
    let script = script(vec![]);
    let backend = StaticBackend::new(store(&script));
    assert_eq!(backend.read_range(&file(), "e", 5, 0).await.unwrap(), b"");
    let past = backend.read_range(&file(), "e", u64::MAX, 2).await;
    assert!(
        matches!(past, Err(StorageError::BadResponse { .. })),
        "{past:?}"
    );
}

const PART_KEY: &str = "o/o1/w/w1/v/v1/.staging/h1";

fn part_of(number: &str, etag: &str) -> String {
    format!(
        "<Part><PartNumber>{number}</PartNumber><Size>5</Size><ETag>{etag}</ETag>\
         <ChecksumSHA256>c{number}</ChecksumSHA256></Part>"
    )
}

fn parts_page(more: bool, parts: &str) -> HttpResponse {
    let doc =
        format!("<ListPartsResult><IsTruncated>{more}</IsTruncated>{parts}</ListPartsResult>");
    answer(200, &[], &doc)
}

async fn parts_listed(script: &Script) -> Result<Vec<StoredPart>, StorageError> {
    let key = Prefix::key(PART_KEY).unwrap();
    let request = KeyRequest {
        prefix: key.clone(),
        mode: AccessMode::Write,
        caller: Caller::Client,
        ..commit()
    };
    StaticBackend::new(store(script))
        .list_parts(&request, &key, "up/1")
        .await
}

#[tokio::test]
async fn an_uploads_parts_are_listed_page_by_page() {
    let script = script(vec![
        parts_page(
            true,
            &(part_of("1", "&quot;a&quot;") + &part_of("3", "&#34;b&#34;")),
        ),
        parts_page(
            false,
            "<Part><PartNumber>4</PartNumber><Size>6</Size><ETag>\"c\"</ETag></Part>",
        ),
    ]);
    let part = |number, size, etag: &str, sha: Option<&str>| StoredPart {
        number,
        size,
        etag: etag.to_owned(),
        checksum_sha256: sha.map(str::to_owned),
    };
    assert_eq!(
        parts_listed(&script).await.unwrap(),
        [
            part(1, 5, "\"a\"", Some("c1")),
            part(3, 5, "\"b\"", Some("c3")),
            part(4, 6, "\"c\"", None),
        ]
    );
    let sent = script.sent();
    let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].query, [pair("uploadId", "up/1")]);
    assert_eq!(
        sent[1].query,
        [pair("uploadId", "up/1"), pair("part-number-marker", "3")]
    );
}

#[tokio::test]
async fn a_listing_of_parts_that_cannot_be_read_is_refused() {
    let first = part_of("1", "a");
    for pages in [
        // A store that ignores the marker answers the first page again.
        vec![parts_page(true, &first), parts_page(true, &first)],
        vec![parts_page(true, "")],
        vec![parts_page(false, &part_of("x", "a"))],
        vec![parts_page(false, &part_of("1", ""))],
        vec![parts_page(false, "<Part><PartNumber>1</PartNumber></Part>")],
    ] {
        let got = parts_listed(&script(pages)).await;
        assert!(
            matches!(got, Err(StorageError::BadResponse { .. })),
            "{got:?}"
        );
    }
    let gone = answer(404, &[], "<Error><Code>NoSuchUpload</Code></Error>");
    let got = parts_listed(&script(vec![gone])).await;
    assert!(
        matches!(&got, Err(StorageError::Refused { status: 404, code, .. }) if code == "NoSuchUpload"),
        "{got:?}"
    );
}

fn versions_page(more: Option<(&str, &str)>, entries: &str) -> HttpResponse {
    let tail = more.map_or_else(
        || "<IsTruncated>false</IsTruncated>".to_owned(),
        |(key, id)| {
            format!(
                "<IsTruncated>true</IsTruncated><NextKeyMarker>{key}</NextKeyMarker>\
                 <NextVersionIdMarker>{id}</NextVersionIdMarker>"
            )
        },
    );
    answer(
        200,
        &[],
        &format!("<ListVersionsResult>{entries}{tail}</ListVersionsResult>"),
    )
}

fn version_of(key: &str, id: &str, latest: bool, size: u64) -> String {
    format!(
        "<Version><Key>{key}</Key><VersionId>{id}</VersionId><IsLatest>{latest}</IsLatest>\
         <Size>{size}</Size></Version>"
    )
}

#[tokio::test]
async fn versions_are_listed_page_by_page_without_delete_markers() {
    let marker = "<DeleteMarker><Key>root/v/a</Key><VersionId>d1</VersionId>\
                  <IsLatest>true</IsLatest></DeleteMarker>";
    let first = format!(
        "{marker}{}{}",
        version_of("root/v/a", "a1", false, 3),
        version_of("root/v/dir/", "f1", true, 0),
    );
    let script = script(vec![
        versions_page(Some(("root/v/a+b", "a1")), &first),
        versions_page(None, &version_of("root/v/a+b", "null", true, 7)),
    ]);
    let backend = StaticBackend::new(store(&script));
    let volume = Prefix::folder("v").unwrap();

    let page = backend.list_versions(&volume, None).await.unwrap();
    assert_eq!(
        page.versions,
        [ObjectVersion {
            key: "v/a".to_owned(),
            version_id: "a1".to_owned(),
            size: 3,
            latest: false,
        }]
    );
    let next = page.next.ok_or("a second page").unwrap();
    let page = backend.list_versions(&volume, Some(&next)).await.unwrap();
    assert_eq!(page.versions.len(), 1);
    assert_eq!(page.versions[0].key, "v/a b");
    assert!(page.versions[0].latest);
    assert!(page.next.is_none());

    let sent = script.sent();
    let has = |request: &HttpRequest, name: &str, value: &str| {
        request.query.iter().any(|(k, v)| k == name && v == value)
    };
    assert!(has(&sent[0], "versions", ""));
    assert!(has(&sent[0], "prefix", "root/v/"));
    assert!(has(&sent[0], "encoding-type", "url"));
    assert!(!sent[0].query.iter().any(|(k, _)| k == "key-marker"));
    assert!(has(&sent[1], "key-marker", "root/v/a b"));
    assert!(has(&sent[1], "version-id-marker", "a1"));
}

#[tokio::test]
async fn a_version_listing_refuses_what_it_cannot_read() {
    let volume = Prefix::folder("v").unwrap();
    for body in [
        "<Version><Key>root/v/a</Key><IsLatest>true</IsLatest><Size>1</Size></Version>",
        "<Version><Key>root/v/a</Key><VersionId>a</VersionId><Size>1</Size></Version>",
        "<Version><Key>elsewhere/a</Key><VersionId>a</VersionId><IsLatest>true</IsLatest>\
         <Size>1</Size></Version>",
    ]
    .map(|entries| versions_page(None, entries))
    .into_iter()
    .chain(
        [
            "<IsTruncated>true</IsTruncated>",
            "<IsTruncated>yes</IsTruncated>",
            "",
        ]
        .map(|tail| {
            answer(
                200,
                &[],
                &format!("<ListVersionsResult>{tail}</ListVersionsResult>"),
            )
        }),
    ) {
        let script = script(vec![body]);
        let backend = StaticBackend::new(store(&script));
        let refused = backend.list_versions(&volume, None).await.unwrap_err();
        assert!(
            matches!(refused, StorageError::BadResponse { .. }),
            "{refused}"
        );
    }
    let script = script(vec![answer(
        403,
        &[],
        "<Error><Code>AccessDenied</Code></Error>",
    )]);
    let backend = StaticBackend::new(store(&script));
    let refused = backend.list_versions(&volume, None).await.unwrap_err();
    assert!(matches!(refused, StorageError::Refused { status: 403, .. }));
}

/// The platform's own new file: one conditional `PutObject` with the store's key; a taken key, a refusal and a lost
/// answer are told apart, and a folder is refused before any call.
#[tokio::test]
async fn a_file_of_the_platforms_own_is_put_only_on_a_new_key() {
    let part = Prefix::key("_krishiv_backups/i/b/part-00001").unwrap();
    let s = script(vec![
        answer(200, &[("ETag", "\"e\"")], ""),
        answer(412, &[], ""),
        answer(403, &[], ""),
        answer(503, &[], ""),
    ]);
    let to = store(&s);
    to.put_if_absent(&part, b"part".to_vec()).await.unwrap();
    let taken = to.put_if_absent(&part, vec![1]).await;
    assert!(
        matches!(taken, Err(StorageError::AlreadyExists { .. })),
        "{taken:?}"
    );
    let refused = to.put_if_absent(&part, vec![1]).await;
    assert!(
        matches!(refused, Err(StorageError::Refused { status: 403, .. })),
        "{refused:?}"
    );
    let unknown = to.put_if_absent(&part, vec![1]).await;
    assert!(
        matches!(unknown, Err(StorageError::WriteUnknown { .. })),
        "{unknown:?}"
    );
    let folder = Prefix::folder("_krishiv_backups/i").unwrap();
    let shape = to.put_if_absent(&folder, vec![1]).await;
    assert!(
        matches!(shape, Err(StorageError::WrongShape { .. })),
        "{shape:?}"
    );
    let sent = s.sent();
    assert_eq!(sent.len(), 4);
    let put = sent.first().unwrap();
    assert_eq!(put.method, Method::Put);
    assert_eq!(put.body, b"part");
    assert!(
        put.headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("if-none-match") && v == "*"),
        "{:?}",
        put.headers
    );
}
