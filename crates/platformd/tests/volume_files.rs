// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd serve` with the volumes' files, over a real Postgres: on the install's object store a file is
//! uploaded, moved to its path, listed, read and deleted (a missing MinIO fails the `minio_` test, never skips it);
//! on a folder an upload is refused with its class; with no store the routes are absent.

use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, Uri, header};
use hyper_util::rt::TokioIo;
use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_catalog::iceberg::store::{Writer, create_managed_catalog};
use krishiv_platform_catalog::volumes::api::{FileEntry, FileList, FileRead, UploadAnswer};
use krishiv_platform_computes::admission::Admission;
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
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PlatformId as _, VolumeId, WorkspaceId};
use platformd::managed::StorageRoot;
use platformd::object_store::ObjectStoreConfig;
use platformd::serve::{ServeConfig, ServeError, start};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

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
            compute_internal: None,
            authority_dir: None,
            computes: None,
            storage_root: None,
            samples_dir: None,
            egress: Egress::default(),
            oidc_secrets: EnvOrFile::env_only(),
            admission: Admission::default(),
            limits: RequestLimits::default(),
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
        let uri = format!(
            "/api/v1/w/{}/volumes/{}/files{rest}",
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
    let started = start(config).await?;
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

/// The test's MinIO as the install's object store, with a bucket that is the administrator's.
fn store_at(minio: &Minio, endpoint: String, bucket: String) -> ObjectStoreConfig {
    ObjectStoreConfig {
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
#[tokio::test]
async fn minio_serve_makes_the_bucket_only_where_it_is_told_to() -> TestResult {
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
    let (status, body) = w
        .call(&running, Method::POST, ":upload", Some(&upload))
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    running.stop().await?;
    relay.abort();
    Ok(())
}

#[tokio::test]
async fn minio_a_file_goes_through_serve_and_the_object_store() -> TestResult {
    let w = world().await?;
    let minio = Minio::new().await.map_err(|e| e.to_string())?;
    let endpoint = std::env::var(ENDPOINT_VAR)?;
    let mut config = w.config()?;
    // The test's MinIO is on loopback, which serves a console opened on this machine only.
    config.console_url = "http://localhost:8470".to_owned();
    config.object_store = Some(store_at(&minio, endpoint, minio.bucket().to_owned()));
    let running = run(&config).await?;

    let bytes = b"id,name\n1,a\n";
    let (status, body) = w
        .call(
            &running,
            Method::POST,
            ":upload",
            Some(&upload_of("raw/a.csv", bytes)),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let answer: UploadAnswer = serde_json::from_value(body)?;
    let part = answer.parts.first().ok_or("one part")?;
    let url = PartUrl {
        url: part.url.clone(),
        headers: part.headers.clone(),
    };
    let (status, etag) = put_to(&url, bytes).await.map_err(|e| e.to_string())?;
    assert_eq!(status, 200);
    let complete = json!({"handle": answer.handle,
        "parts": [{"number": 1, "etag": etag.ok_or("no ETag")?}]});
    let (status, body) = w
        .call(&running, Method::POST, ":complete", Some(&complete))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let file: FileEntry = serde_json::from_value(body)?;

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
    running.stop().await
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
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "UPDATE file_write_handles SET expires_at = clock_timestamp() - interval '1 second'",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = w.db.store.cross_organization().await?;
    sqlx::query(
        "UPDATE queue_tasks SET due_at = now(), lease_expires_at = NULL, holder = NULL \
         WHERE name IN ('catalog.upload_sweep', 'catalog.staging_sweep', 'catalog.load_sweep')",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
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
