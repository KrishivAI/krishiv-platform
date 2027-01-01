// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd serve` with the volumes' files, over a real Postgres: on the install's object store a file is
//! uploaded, moved to its path, listed, read and deleted (a missing MinIO fails the `minio_` test, never skips it);
//! on a folder an upload is refused with its class; with no store the routes are absent.

use std::collections::BTreeSet;
use std::error::Error;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, Uri, header};
use hyper_util::rt::TokioIo;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_catalog::iceberg::store::{Writer, create_managed_catalog};
use krishiv_platform_catalog::volumes::api::{
    FileEntry, FileList, FileRead, UploadAnswer, UploadState,
};
use krishiv_platform_catalog::volumes::copy_loop;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_ext::storage::policy::PolicyDialect;
use krishiv_platform_ext::storage::sigv4::Method as StoreMethod;
use krishiv_platform_ext::storage::{PartUrl, checksum};
use krishiv_platform_ext_tests::http::{get_from, put_to};
use krishiv_platform_ext_tests::minio::{ENDPOINT_VAR, Minio, REGION};
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::queue::{self, Claim};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId as _, VolumeId, WorkspaceId};
use platformd::managed::StorageRoot;
use platformd::object_store::{ObjectStoreConfig, StoreKeys, StsSettings};
use platformd::serve::{ServeConfig, ServeError, start};
use platformd::settings_file::{JobSettings, MailSettings};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

#[path = "volume_files/keys.rs"]
mod keys;

type TestResult = Result<(), Box<dyn Error>>;

/// An install whose admin owns a volume and has a token.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    volume: Uuid,
    token: String,
}

/// A running `serve`.
struct Running {
    public: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), ServeError>>,
}

impl Running {
    async fn stop(self) -> TestResult {
        let _ = self.stop.send(());
        tokio::time::timeout(Duration::from_secs(30), self.task).await???;
        Ok(())
    }
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), None, None).await?;
    let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
    tx.commit().await?;
    let made = redeem(
        &db.store,
        &SetupRequest {
            code: &link.secret,
            organization: Some("Acme"),
            name: "Asha Rao",
            email: "asha@example.com",
            password: "a long enough password",
        },
    )
    .await?;
    let (org, person) = (made.org_id, made.principal_id);
    let ws = made.workspace_id.ok_or("setup makes a workspace")?;
    made.tx.commit().await?;

    let mut tx = db.store.workspace(org, ws).await?;
    let writer = Writer {
        org_id: org,
        workspace_id: ws,
        principal: person,
    };
    let catalog = create_managed_catalog(&mut tx, writer, "main").await?;
    let (schema, volume) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, $3, $4, 's', 's', $5, $5)",
    )
    .bind(org)
    .bind(ws)
    .bind(schema)
    .bind(catalog.id)
    .bind(person)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, $3, $4, 'volume', 'volume', 'v', 'v', $5, $5)",
    )
    .bind(org)
    .bind(ws)
    .bind(volume)
    .bind(schema)
    .bind(person)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
         VALUES ($1, $2, $3, 'managed', $4, true, $5)",
    )
    .bind(org)
    .bind(ws)
    .bind(volume)
    .bind(format!("o/{org}/w/{ws}/v/{volume}/"))
    .bind(person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let mut tx = db.store.organization(org).await?;
    let created = token::create(
        &mut tx,
        org,
        &NewRow {
            kind: TokenKind::Personal,
            principal_id: person,
            name: "files",
            scope: TokenScope::Write,
            expiry: Expiry::Longest,
            workspaces: &[],
        },
    )
    .await?
    .map_err(|r| format!("the token is made: {r:?}"))?;
    tx.commit().await?;
    Ok(World {
        db,
        org,
        ws,
        volume,
        token: created.text.expose().to_owned(),
    })
}

impl World {
    fn config(&self) -> Result<ServeConfig, Box<dyn Error>> {
        let any: SocketAddr = "127.0.0.1:0".parse()?;
        Ok(ServeConfig {
            app: self.db.options(Role::App),
            cross_org: self.db.options(Role::CrossOrg),
            position: self.db.options(Role::Position),
            housekeeping: self.db.options(Role::Housekeeping),
            public: any,
            ops: any,
            object_store: None,
            console_dir: None,
            forwarded: None,
            console_url: "https://console.krishiv.test".to_owned(),
            programs_socket: None,
            programs_tls: None,
            router: None,
            external_uid: None,
            compute_internal: None,
            sandboxes: None,
            authority_dir: None,
            root_key: None,
            computes: None,
            storage_root: None,
            samples_dir: None,
            mcp_spool_dir: None,
            egress: Egress::default(),
            oidc_secrets: EnvOrFile::env_only(),
            admission: Admission::default(),
            backup: platformd::backup::targets::BackupSettings::default(),
            limits: RequestLimits::default(),
            jobs: JobSettings::default(),
            mail: MailSettings::default(),
            compute: Default::default(),
        })
    }

    /// One request under the volume's `files`, with the admin's token.
    async fn call(
        &self,
        running: &Running,
        method: Method,
        rest: &str,
        body: Option<&Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        self.call_volume(running, method, &format!("files{rest}"), body)
            .await
    }

    /// One request under the volume, with the admin's token.
    async fn call_volume(
        &self,
        running: &Running,
        method: Method,
        rest: &str,
        body: Option<&Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let uri = format!(
            "/api/v1/w/{}/volumes/{}/{rest}",
            WorkspaceId::from_uuid(self.ws),
            VolumeId::from_uuid(self.volume)
        );
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "localhost")
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(header::CONTENT_TYPE, "application/json")
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))?;
        let stream = TcpStream::connect(running.public).await?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        let connection = tokio::spawn(connection);
        let answer = sender.send_request(request).await?;
        let status = answer.status();
        let bytes = axum::body::to_bytes(Body::new(answer.into_body()), 1 << 20).await?;
        connection.abort();
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    /// The records of the keys cut for the workspace: object, prefix and mode.
    async fn vended(&self) -> Result<Vec<(String, String, String)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_as("SELECT object_id, prefix, mode FROM vended_keys ORDER BY at")
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// Every open upload is past its end, and the sweeps that clear up after one are due at the next start.
    async fn a_day_passes(&self) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "UPDATE file_write_handles SET expires_at = clock_timestamp() - interval '1 second' \
             WHERE state = 'open'",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = self.db.store.cross_organization().await?;
        sqlx::query(
            "UPDATE queue_tasks SET due_at = now(), lease_expires_at = NULL, holder = NULL \
             WHERE name IN ('catalog.upload_sweep', 'catalog.staging_sweep', 'catalog.load_sweep')",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Takes the copy worker's lease, so that no file leaves the staging folder until [`Self::release`].
    async fn hold_copies(&self) -> Result<Claim, Box<dyn Error>> {
        let names = [copy_loop::TASK.to_owned()];
        for _ in 0..300 {
            let mut tx = self.db.store.cross_organization().await?;
            let lease = SignedDuration::from_mins(5);
            let claim =
                queue::claim(&mut tx, &names, Uuid::new_v4(), Timestamp::now(), lease).await?;
            tx.commit().await?;
            if let Some(claim) = claim {
                return Ok(claim);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err("the copy worker kept its lease for 30 s".into())
    }

    /// Gives the lease back: the worker takes it on its next tick.
    async fn release(&self, claim: &Claim) -> TestResult {
        let mut tx = self.db.store.cross_organization().await?;
        let held = queue::finish(&mut tx, claim, Timestamp::now()).await?;
        tx.commit().await?;
        assert!(held, "the test lost the lease");
        Ok(())
    }

    /// Polls until no version of the volume's files is `pending`.
    async fn settled(&self) -> TestResult {
        for _ in 0..300 {
            let mut tx = self.db.store.workspace(self.org, self.ws).await?;
            let pending: i64 =
                sqlx::query_scalar("SELECT count(*) FROM file_versions WHERE state = 'pending'")
                    .fetch_one(&mut *tx)
                    .await?;
            tx.commit().await?;
            if pending == 0 {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err("a file version stayed pending for 30 s".into())
    }
}

async fn run(config: &ServeConfig) -> Result<Running, Box<dyn Error>> {
    // A task of its own: a debug build polls `start` in about 1 MiB of stack, which does not fit under a test's
    // frames on its 2 MiB thread.
    let config = config.clone();
    let started = tokio::spawn(async move { start(&config).await }).await??;
    let public = started.public_addr()?;
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(started.run(async move {
        let _ = stopped.await;
    }));
    Ok(Running { public, stop, task })
}

fn upload_of(path: &str, body: &[u8]) -> Value {
    json!({"path": path, "size": body.len(),
        "parts": [{"number": 1, "size": body.len(), "sha256": checksum::full_sha256(body)}]})
}

/// Key mode `sts` against the store's own STS, as `compose.yml` sets it for its MinIO.
fn minio_sts(endpoint: &str) -> StoreKeys {
    StoreKeys::Sts(StsSettings {
        endpoint: endpoint.to_owned(),
        role_arn: None,
        dialect: PolicyDialect::Minio,
    })
}

/// The test's MinIO as the install's object store, with a bucket that is the administrator's.
fn store_at(minio: &Minio, endpoint: String, bucket: String, sts: bool) -> ObjectStoreConfig {
    ObjectStoreConfig {
        keys: if sts {
            minio_sts(&endpoint)
        } else {
            StoreKeys::Static
        },
        endpoint,
        public_endpoint: None,
        bucket,
        make_bucket: false,
        region: REGION.to_owned(),
        access_key_id: minio.root_key().access_key_id.clone(),
        secret_access_key: minio.root_key().secret_access_key.clone(),
    }
}

/// The install's own store starts empty and later than `platformd`: the bucket is made once the store answers, the
/// next start finds it, and a bucket that is the administrator's is never made.
async fn the_bucket_is_made_only_where_serve_is_told_to(sts: bool) -> TestResult {
    let w = world().await?;
    let minio = Minio::new().await.map_err(|e| e.to_string())?;
    let upstream = std::env::var(ENDPOINT_VAR)?;
    let upstream = upstream
        .strip_prefix("http://")
        .ok_or("the endpoint is http://host:port")?
        .trim_end_matches('/')
        .to_owned();
    // The store's address: every connection ends at once until the store is `up`.
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let up = Arc::new(AtomicBool::new(false));
    let relay = tokio::spawn({
        let (up, upstream) = (Arc::clone(&up), upstream.clone());
        async move {
            while let Ok((mut from, _)) = listener.accept().await {
                if !up.load(Ordering::Relaxed) {
                    continue;
                }
                let upstream = upstream.clone();
                tokio::spawn(async move {
                    if let Ok(mut to) = TcpStream::connect(upstream).await {
                        let _ = tokio::io::copy_bidirectional(&mut from, &mut to).await;
                    }
                });
            }
        }
    });
    let mut config = w.config()?;
    config.console_url = "http://localhost:8470".to_owned();
    let mut own = store_at(
        &minio,
        format!("http://{address}"),
        format!("{}-own", minio.bucket()),
        sts,
    );
    let bytes = b"1";
    let upload = upload_of("a.csv", bytes);

    // The administrator's bucket is missing: the upload fails, and nothing makes the bucket.
    let mut theirs = own.clone();
    theirs.endpoint = format!("http://{upstream}");
    config.object_store = Some(theirs);
    let running = run(&config).await?;
    let (status, body) = w
        .call(&running, Method::POST, ":upload", Some(&upload))
        .await?;
    assert!(status.is_server_error(), "{status} {body}");
    running.stop().await?;

    own.make_bucket = true;
    config.object_store = Some(own);
    let running = run(&config).await?;
    let (status, body) = w
        .call(&running, Method::POST, ":upload", Some(&upload))
        .await?;
    assert!(
        status.is_server_error(),
        "the store is down: {status} {body}"
    );
    up.store(true, Ordering::Relaxed);
    let mut last = (StatusCode::OK, Value::Null);
    for _ in 0..200 {
        last = w
            .call(&running, Method::POST, ":upload", Some(&upload))
            .await?;
        if last.0 == StatusCode::CREATED {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(last.0, StatusCode::CREATED, "{}", last.1);
    running.stop().await?;

    // The bucket is there now: the next start takes it as it is.
    let running = run(&config).await?;
    let (status, body) = first_upload(&w, &running, &upload).await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    running.stop().await?;
    relay.abort();
    Ok(())
}

#[tokio::test]
async fn minio_serve_makes_the_bucket_only_where_it_is_told_to() -> TestResult {
    the_bucket_is_made_only_where_serve_is_told_to(false).await
}

#[tokio::test]
async fn minio_serve_with_sts_makes_the_bucket_only_where_it_is_told_to() -> TestResult {
    the_bucket_is_made_only_where_serve_is_told_to(true).await
}

/// The first upload of a `serve`: with STS it is refused until the start's probe of the keys has passed, which `run`
/// does not wait for. Only that answer is asked again.
async fn first_upload(
    w: &World,
    running: &Running,
    upload: &Value,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    for _ in 0..200 {
        let answer = w
            .call(running, Method::POST, ":upload", Some(upload))
            .await?;
        if !answer
            .1
            .to_string()
            .contains("KRISHIV_STORAGE_KEYS_NOT_READY")
        {
            return Ok(answer);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("the key probe did not pass".into())
}

/// Upload, complete, the worker's copy, list, download and delete through `serve`; gives the world it ran in.
async fn a_file_goes_through_serve_and_the_object_store(
    sts: bool,
) -> Result<World, Box<dyn Error>> {
    let w = world().await?;
    let minio = Minio::new().await.map_err(|e| e.to_string())?;
    let endpoint = std::env::var(ENDPOINT_VAR)?;
    let mut config = w.config()?;
    // The test's MinIO is on loopback, which serves a console opened on this machine only.
    config.console_url = "http://localhost:8470".to_owned();
    config.object_store = Some(store_at(&minio, endpoint, minio.bucket().to_owned(), sts));
    let running = run(&config).await?;

    let bytes = b"id,name\n1,a\n";
    let (status, body) = first_upload(&w, &running, &upload_of("raw/a.csv", bytes)).await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let answer: UploadAnswer = serde_json::from_value(body)?;
    let part = answer.parts.first().ok_or("one part")?;
    let url = PartUrl {
        url: part.url.clone(),
        headers: part.headers.clone(),
    };
    let (status, etag) = put_to(&url, bytes).await.map_err(|e| e.to_string())?;
    assert_eq!(status, 200);
    // A client that lost its state finds the part the store holds.
    let state = format!("uploads/{}", answer.handle);
    let (status, body) = w.call_volume(&running, Method::GET, &state, None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let resumed: UploadState = serde_json::from_value(body)?;
    assert_eq!((resumed.stored.len(), resumed.missing.len()), (1, 0));
    let held_copies = w.hold_copies().await?;
    let complete = json!({"handle": answer.handle,
        "parts": [{"number": 1, "etag": etag.ok_or("no ETag")?}]});
    let (status, body) = w
        .call(&running, Method::POST, ":complete", Some(&complete))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let file: FileEntry = serde_json::from_value(body)?;

    // Before the worker has moved it, its download is the staged object.
    let (status, body) = w.call(&running, Method::GET, "/raw%2Fa.csv", None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let read: FileRead = serde_json::from_value(body)?;
    assert!(read.url.contains("/.staging/"), "not the staged object");
    let got = get_from(&read.url).await.map_err(|e| e.to_string())?;
    assert_eq!((got.status, got.body.as_slice()), (200, &bytes[..]));
    w.release(&held_copies).await?;

    // The worker moves it to its path at the bucket's top, under the volume's folder.
    w.settled().await?;
    let key = format!("o/{}/w/{}/v/{}/raw/a.csv", w.org, w.ws, w.volume);
    let at_path = async || {
        minio
            .send(
                minio.root_key(),
                StoreMethod::Get,
                &key,
                Vec::new(),
                &[],
                &[],
            )
            .await
            .map_err(|e| e.to_string())
    };
    let held = at_path().await?;
    assert_eq!((held.status, held.body.as_slice()), (200, &bytes[..]));

    let (status, body) = w.call(&running, Method::GET, "", None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let list: FileList = serde_json::from_value(body)?;
    assert_eq!(list.files.len(), 1);
    assert_eq!(list.files[0].path, "raw/a.csv");
    let (status, body) = w.call(&running, Method::GET, "/raw%2Fa.csv", None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let read: FileRead = serde_json::from_value(body)?;
    let got = get_from(&read.url).await.map_err(|e| e.to_string())?;
    assert_eq!((got.status, got.body.as_slice()), (200, &bytes[..]));

    // The same install with its console opened from other machines: no URL names loopback, and both calls say so.
    config.console_url = "https://console.krishiv.test".to_owned();
    let away = run(&config).await?;
    let upload = upload_of("raw/b.csv", bytes);
    for (method, rest, body, class) in [
        (
            Method::POST,
            ":upload",
            Some(&upload),
            "KRISHIV_UPLOAD_UNAVAILABLE",
        ),
        (
            Method::GET,
            "/raw%2Fa.csv",
            None,
            "KRISHIV_FILE_URL_UNAVAILABLE",
        ),
    ] {
        let (status, body) = w.call(&away, method, rest, body).await?;
        let text = body.to_string();
        assert_eq!(status, StatusCode::CONFLICT, "{text}");
        assert!(
            text.contains(class)
                && text.contains("public address")
                && text.contains("KRISHIV_OBJECT_STORE_PUBLIC_URL")
                && !text.contains("http://"),
            "{text}"
        );
    }
    away.stop().await?;

    let delete = format!("/raw%2Fa.csv?if_version={}", file.version);
    let (status, body) = w.call(&running, Method::DELETE, &delete, None).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    w.settled().await?;
    assert_eq!(at_path().await?.status, 404, "the path is cleared");
    let (status, _) = w.call(&running, Method::GET, "/raw%2Fa.csv", None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // An upload left open: a day later the next start's sweep ends it in the store too.
    let (status, body) = w
        .call(
            &running,
            Method::POST,
            ":upload",
            Some(&upload_of("raw/left.csv", bytes)),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    running.stop().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let (staging, upload): (String, String) = sqlx::query_as(
        "SELECT h.staging_key, h.upload_id FROM file_write_handles h JOIN volume_files f ON f.id = h.file_id \
         WHERE f.path = 'raw/left.csv'",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let parts = async || {
        let id = [("uploadId", upload.as_str())];
        minio
            .send(
                minio.root_key(),
                StoreMethod::Get,
                &staging,
                Vec::new(),
                &id,
                &[],
            )
            .await
            .map(|a| a.status)
            .map_err(|e| e.to_string())
    };
    assert_eq!(parts().await?, 200);
    w.a_day_passes().await?;
    config.console_url = "http://localhost:8470".to_owned();
    let running = run(&config).await?;
    for _ in 0..300 {
        if parts().await? == 404 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(parts().await?, 404, "the sweep left the upload open");
    running.stop().await?;
    Ok(w)
}

#[tokio::test]
async fn minio_a_file_goes_through_serve_and_the_object_store() -> TestResult {
    let w = a_file_goes_through_serve_and_the_object_store(false).await?;
    assert_eq!(w.vended().await?, []);
    Ok(())
}

/// The same over keys MinIO's own STS cuts: each URL works, and each key has its record.
#[tokio::test]
async fn minio_with_sts_a_file_goes_through_serve_and_the_object_store() -> TestResult {
    let w = a_file_goes_through_serve_and_the_object_store(true).await?;
    let kept = w.vended().await?;
    let object = VolumeId::from_uuid(w.volume).to_string();
    assert!(kept.iter().all(|(o, _, _)| *o == object), "{kept:?}");
    let of = |part: &str, mode: &str| {
        kept.iter()
            .filter(|(_, p, m)| p.contains(part) && m == mode)
            .map(|(_, p, _)| p)
            .collect::<Vec<_>>()
    };
    // Each upload has a key of its own, and so has each object that was downloaded. The second server has no public
    // address: it refused an upload and a download before it cut a key for either.
    let uploads = of("/.staging/", "write");
    assert!(uploads.len() >= 2, "{kept:?}");
    assert_eq!(uploads.iter().collect::<BTreeSet<_>>().len(), 2, "{kept:?}");
    assert_eq!(of("/.staging/", "read").len(), 1, "{kept:?}");
    assert_eq!(of("/raw/a.csv", "read").len(), 1, "{kept:?}");
    Ok(())
}

/// An object store that starts every upload and counts the aborts and the listings of a staging folder it is asked for.
async fn upload_counter(
    aborts: Arc<AtomicUsize>,
    listings: Arc<AtomicUsize>,
) -> Result<String, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = axum::Router::new().fallback(move |method: Method, uri: Uri| {
        let (aborts, listings) = (Arc::clone(&aborts), Arc::clone(&listings));
        async move {
            if uri.query().is_some_and(|q| q.contains("list-type") && q.contains(".staging")) {
                listings.fetch_add(1, Ordering::Relaxed);
            }
            if method == Method::DELETE {
                aborts.fetch_add(1, Ordering::Relaxed);
                return (StatusCode::NO_CONTENT, String::new());
            }
            let started = "<InitiateMultipartUploadResult><UploadId>u-1</UploadId></InitiateMultipartUploadResult>";
            (StatusCode::OK, started.to_owned())
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(format!("http://{address}"))
}

#[tokio::test]
async fn serve_aborts_an_upload_left_open_for_a_day_and_looks_into_staging() -> TestResult {
    let w = world().await?;
    let aborts = Arc::new(AtomicUsize::new(0));
    let listings = Arc::new(AtomicUsize::new(0));
    let mut config = w.config()?;
    config.console_url = "http://localhost:8470".to_owned();
    config.object_store = Some(ObjectStoreConfig {
        endpoint: upload_counter(Arc::clone(&aborts), Arc::clone(&listings)).await?,
        public_endpoint: None,
        bucket: "files".to_owned(),
        make_bucket: false,
        region: REGION.to_owned(),
        keys: StoreKeys::Static,
        access_key_id: "key".to_owned(),
        secret_access_key: "a secret of the test".into(),
    });
    let running = run(&config).await?;
    let upload = upload_of("a.csv", b"1");
    let (status, body) = w
        .call(&running, Method::POST, ":upload", Some(&upload))
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    running.stop().await?;
    assert_eq!(aborts.load(Ordering::Relaxed), 0);

    // A day later, at the next start.
    w.a_day_passes().await?;
    let running = run(&config).await?;
    let mut state = String::new();
    for _ in 0..300 {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        state = sqlx::query_scalar("SELECT state FROM file_write_handles")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        if state != "open" && listings.load(Ordering::Relaxed) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    running.stop().await?;
    assert_eq!(
        (state.as_str(), aborts.load(Ordering::Relaxed)),
        ("void", 1)
    );
    assert!(
        listings.load(Ordering::Relaxed) > 0,
        "no staging folder was listed"
    );
    Ok(())
}

#[tokio::test]
async fn a_folder_install_lists_files_and_refuses_an_upload() -> TestResult {
    let w = world().await?;
    let base = std::env::temp_dir().join(format!("krishiv-volumes-{}", Uuid::new_v4()));
    let mut config = w.config()?;
    let folder = base.join("lake");
    config.storage_root = Some(StorageRoot::parse(&format!("file://{}", folder.display()))?);
    let running = run(&config).await?;
    let (status, body) = w.call(&running, Method::GET, "", None).await?;
    assert_eq!((status, &body["files"]), (StatusCode::OK, &json!([])));
    let upload = upload_of("a.csv", b"1");
    let (status, body) = w
        .call(&running, Method::POST, ":upload", Some(&upload))
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body.to_string().contains("KRISHIV_UPLOAD_UNAVAILABLE"),
        "{body}"
    );
    running.stop().await?;
    {
        let base = base.clone();
        tokio::task::spawn_blocking(move || std::fs::remove_dir_all(base)).await??;
    }
    Ok(())
}

#[tokio::test]
async fn an_install_with_no_store_has_no_files_routes() -> TestResult {
    let w = world().await?;
    let running = run(&w.config()?).await?;
    let (status, body) = w.call(&running, Method::GET, "", None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    running.stop().await
}

/// A store that starts every upload, and an STS at the same address that cuts a key (`cut-1`, `cut-2`, ...) for each
/// `AssumeRole` while `up`; the forms it is sent are kept.
async fn store_with_sts(
    up: Arc<AtomicBool>,
    asked: Arc<Mutex<Vec<String>>>,
) -> Result<String, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = axum::Router::new().fallback(move |uri: Uri, body: String| {
        let (up, asked) = (Arc::clone(&up), Arc::clone(&asked));
        async move {
            if !body.contains("Action=AssumeRole") {
                let started = "<InitiateMultipartUploadResult><UploadId>u-1</UploadId></InitiateMultipartUploadResult>";
                return (StatusCode::OK, started.to_owned());
            }
            if uri.path() != "/" || !up.load(Ordering::Relaxed) {
                return (StatusCode::FORBIDDEN, "<Code>AccessDenied</Code>".to_owned());
            }
            let mut asked = asked.lock().unwrap_or_else(PoisonError::into_inner);
            asked.push(body);
            let expires = jiff::Timestamp::now() + jiff::SignedDuration::from_mins(15);
            let key = format!(
                "<Credentials><AccessKeyId>cut-{}</AccessKeyId><SecretAccessKey>cut secret</SecretAccessKey>\
                 <SessionToken>cut-token</SessionToken><Expiration>{expires}</Expiration></Credentials>",
                asked.len()
            );
            (StatusCode::OK, key)
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(format!("http://{address}"))
}

#[tokio::test]
async fn with_sts_an_uploads_urls_are_signed_with_a_recorded_key_of_their_own() -> TestResult {
    let w = world().await?;
    let up = Arc::new(AtomicBool::new(false));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let endpoint = store_with_sts(Arc::clone(&up), Arc::clone(&asked)).await?;
    let mut config = w.config()?;
    config.console_url = "http://localhost:8470".to_owned();
    config.object_store = Some(ObjectStoreConfig {
        endpoint: endpoint.clone(),
        public_endpoint: None,
        bucket: "files".to_owned(),
        make_bucket: false,
        region: REGION.to_owned(),
        keys: StoreKeys::Sts(StsSettings {
            endpoint,
            role_arn: Some("arn:aws:iam::1:role/files".to_owned()),
            dialect: PolicyDialect::Minio,
        }),
        access_key_id: "install-key".to_owned(),
        secret_access_key: "a secret of the test".into(),
    });
    let running = run(&config).await?;
    let upload = upload_of("a.csv", b"1");

    // An STS that refuses gives no URL, least of all one signed with the install's own key.
    let (status, body) = w
        .call(&running, Method::POST, ":upload", Some(&upload))
        .await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let text = body.to_string();
    assert!(
        text.contains("KRISHIV_STORAGE_KEYS_NOT_READY") && !text.contains("install-key"),
        "{text}"
    );
    assert_eq!(w.vended().await?, []);

    // The probe is tried again and passes; its own key, `cut-1`, is used for nothing and has no record.
    up.store(true, Ordering::Relaxed);
    let mut last = (StatusCode::OK, Value::Null);
    for _ in 0..200 {
        last = w
            .call(&running, Method::POST, ":upload", Some(&upload))
            .await?;
        if last.0 == StatusCode::CREATED {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (status, body) = last;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let text = body.to_string();
    assert!(
        text.contains("cut-2") && text.contains("cut-token"),
        "{text}"
    );
    assert!(
        !text.contains("install-key") && !text.contains("cut secret"),
        "{text}"
    );
    running.stop().await?;

    // One key for the upload's one object, its record in the database.
    let forms = asked.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(forms.len(), 2);
    assert!(
        forms[1].contains("role%2Ffiles") && !forms[1].contains("if-none-match"),
        "the role and MinIO's dialect: {}",
        forms[1]
    );
    let kept = w.vended().await?;
    assert_eq!(kept.len(), 1, "{kept:?}");
    let (object, prefix, mode) = &kept[0];
    assert_eq!(object, &VolumeId::from_uuid(w.volume).to_string());
    assert!(prefix.contains("/.staging/"), "{prefix}");
    assert_eq!(mode, "write");
    Ok(())
}
