// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd serve` against a real database: the start order refuses a wrong role or a schema this release may
//! not run on before any bind; a good configuration serves `/livez`, `/readyz`, the public frame, sign-in (a
//! setup link's session, the console-only origin rule) and fail-closed tenancy, statement and Iceberg routes
//! without a credential (and Iceberg's admin-only gate with one); `/readyz` follows the compatibility row, its read bounded on the
//! server; shutdown stops the public accept at once (even while a housekeeping pass is blocked) and keeps
//! `/readyz` at `503` while the public listener drains; the outbox relay it runs gives a new event its position, and
//! housekeeping then removes the event once it is old.

use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::Credential;
use krishiv_platform_api::console::{MISSING_PAGE, is_reserved};
use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_api::operation::{self, ResourceRef, Scope};
use krishiv_platform_catalog::iceberg::ENDPOINTS as ICEBERG_ENDPOINTS;
use krishiv_platform_catalog::iceberg::routes::ROOT as ICEBERG_ROOT;
use krishiv_platform_catalog::iceberg::store::{Writer, create_managed_catalog};
use krishiv_platform_catalog::samples::{record, tpch};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_identity::setup::{DEFAULT_WORKSPACE, SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::migrate::Release;
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object as AuditObject, Outcome as RecordOutcome, RecordTable,
};
use krishiv_platform_store::roles::Role;
use krishiv_platform_store::{CrossOrgTx, StoreError};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ComputeId, PersonId, PlatformId as _, TeamId, WorkspaceId};
use platformd::init::{self, parse_args};
use platformd::managed::StorageRoot;
use platformd::object_store::{ObjectStoreConfig, StoreKeys};
use platformd::serve::{
    CONSOLE_FILES, RELEASE, RouterSettings, ServeConfig, ServeError, Started, XORG_CONNECTIONS,
    public_entries, start,
};
use platformd::settings_file::{JobSettings, MailSettings};
use sqlx::{Connection as _, Executor as _, PgConnection};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinHandle;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The test roles' password (the testkit's): no `Debug` output may carry it.
const PASSWORD: &str = "krishiv-platform-test";
const CONSOLE_URL: &str = "https://console.krishiv.test";

fn config(db: &TestDb) -> Result<ServeConfig, Box<dyn Error>> {
    let any: SocketAddr = "127.0.0.1:0".parse()?;
    Ok(ServeConfig {
        app: db.options(Role::App),
        cross_org: db.options(Role::CrossOrg),
        position: db.options(Role::Position),
        housekeeping: db.options(Role::Housekeeping),
        public: any,
        ops: any,
        object_store: None,
        console_dir: None,
        forwarded: None,
        console_url: CONSOLE_URL.to_owned(),
        programs_socket: None,
        compute_internal: None,
        programs_tls: None,
        router: None,
        sandboxes: None,
        authority_dir: None,
        root_key: None,
        computes: None,
        storage_root: None,
        samples_dir: None,
        mcp_spool_dir: None,
        admission: Admission::default(),
        backup: platformd::backup::targets::BackupSettings::default(),
        limits: RequestLimits::default(),
        jobs: JobSettings::default(),
        mail: MailSettings::default(),
        compute: Default::default(),
        egress: Egress::default(),
        oidc_secrets: EnvOrFile::env_only(),
    })
}

/// The status line's code and the body of one request over a fresh connection.
async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
) -> Result<(u16, String), Box<dyn Error>> {
    let mut stream = TcpStream::connect(addr).await?;
    stream
        .write_all(
            format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await?;
    read_answer(stream).await
}

/// [`request`] with extra header lines (each ending `\r\n`).
async fn request_with(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
) -> Result<(u16, String), Box<dyn Error>> {
    let mut stream = TcpStream::connect(addr).await?;
    stream
        .write_all(
            format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{headers}Content-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await?;
    read_answer(stream).await
}

async fn read_answer(mut stream: TcpStream) -> Result<(u16, String), Box<dyn Error>> {
    let mut answer = String::new();
    tokio::time::timeout(Duration::from_secs(30), stream.read_to_string(&mut answer)).await??;
    let status = answer.split(' ').nth(1).ok_or("no status line")?.parse()?;
    let body = answer
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_owned())
        .unwrap_or_default();
    Ok((status, body))
}

/// The whole answer to a `GET`, the status line and headers included.
async fn get_whole(addr: SocketAddr, path: &str) -> Result<String, Box<dyn Error>> {
    answer(addr, "GET", path).await
}

/// The whole answer to one request, lower-cased, the status line and headers included.
async fn answer(addr: SocketAddr, method: &str, path: &str) -> Result<String, Box<dyn Error>> {
    let mut stream = TcpStream::connect(addr).await?;
    stream
        .write_all(
            format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
    let mut answer = String::new();
    tokio::time::timeout(Duration::from_secs(30), stream.read_to_string(&mut answer)).await??;
    Ok(answer.to_ascii_lowercase())
}

/// The body bytes of a `GET` that must answer `200` (binary files included).
async fn get_body_bytes(addr: SocketAddr, path: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut stream = TcpStream::connect(addr).await?;
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
    let mut answer = Vec::new();
    tokio::time::timeout(Duration::from_secs(30), stream.read_to_end(&mut answer)).await??;
    let split = answer
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("no end of headers")?;
    if !answer.starts_with(b"HTTP/1.1 200") {
        return Err(format!("{path}: {}", String::from_utf8_lossy(&answer[..split])).into());
    }
    Ok(answer.split_off(split + 4))
}

async fn get(addr: SocketAddr, path: &str) -> Result<(u16, String), Box<dyn Error>> {
    request(addr, "GET", path).await
}

/// `/readyz`'s code, or `None` when the ops port refuses the connection.
async fn readyz(ops: SocketAddr) -> Option<u16> {
    get(ops, "/readyz").await.ok().map(|(status, _)| status)
}

/// Polls until `done` holds of `/readyz`'s answer, for up to 10 s; the last answer.
async fn readyz_until(ops: SocketAddr, done: impl Fn(Option<u16>) -> bool) -> Option<u16> {
    let mut last = None;
    for _ in 0..200 {
        last = readyz(ops).await;
        if done(last) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    last
}

/// Polls until a connect to `addr` is refused, for up to 10 s.
async fn refuses(addr: SocketAddr) -> bool {
    for _ in 0..200 {
        if TcpStream::connect(addr).await.is_err() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// A running process and the sender that stops it.
struct Running {
    ops: SocketAddr,
    public: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), ServeError>>,
}

fn run(started: Started) -> Result<Running, Box<dyn Error>> {
    let (ops, public) = (started.ops_addr()?, started.public_addr()?);
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(started.run(async move {
        let _ = stopped.await;
    }));
    Ok(Running {
        ops,
        public,
        stop,
        task,
    })
}

impl Running {
    async fn stop(self) -> TestResult {
        let _ = self.stop.send(());
        tokio::time::timeout(Duration::from_secs(30), self.task).await???;
        assert!(refuses(self.ops).await, "ops still listening");
        assert!(refuses(self.public).await, "public still listening");
        Ok(())
    }
}

async fn set_compat(db: &TestDb, schema: Release, oldest: Release) -> TestResult {
    let mut admin = db.connect_admin().await?;
    sqlx::query("UPDATE public.schema_compat SET schema_release = $1, oldest_release = $2")
        .bind(schema.to_string())
        .bind(oldest.to_string())
        .execute(&mut admin)
        .await?;
    Ok(())
}

fn minor_after(release: Release, by: u32) -> Release {
    Release::new(release.major, release.minor + by)
}

#[tokio::test]
async fn a_wrong_role_stops_the_start_before_any_bind() -> TestResult {
    let db = TestDb::new().await?;
    // The ops address is held by this test for the whole run: a bind by `start` would fail with
    // `ServeError::Bind`, so a `ServeError::Store` answer shows the start stopped before it.
    let held = std::net::TcpListener::bind("127.0.0.1:0")?;
    // Each pool and the housekeeping connection in turn given another role's URL.
    for (slot, expected) in [
        (0, Role::App),
        (1, Role::CrossOrg),
        (2, Role::Position),
        (3, Role::Housekeeping),
    ] {
        let given = if expected == Role::App {
            Role::CrossOrg
        } else {
            Role::App
        };
        let mut config = config(&db)?;
        let other = db.options(given);
        match slot {
            0 => config.app = other,
            1 => config.cross_org = other,
            2 => config.position = other,
            _ => config.housekeeping = other,
        }
        config.ops = held.local_addr()?;
        match start(&config).await {
            Err(ServeError::Store(e)) => {
                let text = e.to_string();
                assert!(
                    text.contains(&format!("connected as {}", given.name()))
                        && text.contains(&format!("not as {}", expected.name())),
                    "{slot}: {text}"
                );
            }
            Err(other) => return Err(format!("{slot}: not a role refusal: {other}").into()),
            Ok(_) => return Err(format!("{slot}: started with a wrong role").into()),
        }
    }
    Ok(())
}

#[tokio::test]
async fn serves_ready_then_shuts_down() -> TestResult {
    let db = TestDb::new().await?;
    // With a storage root, so every entry is mounted (the volumes' files need a store).
    let base = std::env::temp_dir().join(format!("krishiv-ready-{}", Uuid::new_v4()));
    let mut with_root = config(&db)?;
    with_root.storage_root = Some(StorageRoot::parse(&format!(
        "file://{}",
        base.join("lake").display()
    ))?);
    let running = run(start(&with_root).await?)?;
    let (ops, public) = (running.ops, running.public);

    assert_eq!(get(ops, "/livez").await?.0, 200);
    assert_eq!(readyz_until(ops, |s| s == Some(200)).await, Some(200));
    let (status, body) = get(public, "/api/v1/version").await?;
    assert_eq!(status, 200, "{body}");
    // No credential: every route that needs one refuses (fail closed) and never answers its data.
    let mut needs = 0;
    for entry in public_entries() {
        if !matches!(entry.credential, Credential::Needs { .. }) {
            continue;
        }
        needs += 1;
        let path = fill(entry.path);
        let (status, body) = request(public, &entry.method.to_string(), &path).await?;
        assert_eq!(status, 401, "{} {path}: {body}", entry.method);
    }
    assert!(needs >= 15, "only {needs} entries need a credential");
    // The ops routes are not on the public listener, and the reverse.
    assert_eq!(get(public, "/livez").await?.0, 404);
    assert_eq!(get(ops, "/api/v1/version").await?.0, 404);
    // The console has every other path (W3): this test binary has no compiled-in build unless the `console`
    // feature found one, and then the page is the build's.
    let (status, body) = get(public, "/w/default/queries").await?;
    assert_eq!(status, 200, "{body}");
    if CONSOLE_FILES.is_empty() {
        assert!(body.ends_with(MISSING_PAGE), "{body}");
    } else {
        assert!(
            body.to_ascii_lowercase().starts_with("<!doctype html>"),
            "{body}"
        );
        let start = CONSOLE_FILES
            .iter()
            .find(|(path, _)| path.starts_with("_app/immutable/entry/start."))
            .map(|(path, _)| *path)
            .ok_or("the compiled-in build has no start chunk")?;
        let whole = get_whole(public, &format!("/{start}")).await?;
        assert!(whole.starts_with("http/1.1 200"), "{whole}");
        assert!(whole.contains("max-age=31536000, immutable"), "{whole}");
        // Every compiled-in file is reachable at its own address with its own bytes.
        for (path, bytes) in CONSOLE_FILES {
            let body = get_body_bytes(public, &format!("/{path}")).await?;
            assert!(
                body == *bytes,
                "/{path}: {} bytes, {} expected",
                body.len(),
                bytes.len()
            );
        }
    }
    // An unknown API path keeps the JSON error, never a page.
    let (status, body) = get(public, "/api/v1/no-such-route").await?;
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("\"support_id\""), "{body}");
    // Every served path answers a method no route has (`TRACE`) with `405`, never `404` (the release's API scan
    // checks this on every path of `openapi.json`, which names exactly these).
    for entry in public_entries() {
        let path = fill(entry.path);
        let (status, body) = request(public, "TRACE", &path).await?;
        assert_eq!(status, 405, "TRACE {path}: {body}");
    }

    running.stop().await?;
    {
        let base = base.clone();
        tokio::task::spawn_blocking(move || std::fs::remove_dir_all(base)).await??;
    }
    Ok(())
}

/// The compute-internal listener (J6-E4): bound when its address is set, its Iceberg root closed (`401`
/// `NotAuthorizedException`) while no `platform` key is published (before `init`; the verifier's key set is empty),
/// not on the public listener, and stopped with the process.
#[tokio::test]
async fn serves_the_compute_internal_listener_closed_until_a_key_is_published() -> TestResult {
    let db = TestDb::new().await?;
    let mut with = config(&db)?;
    with.compute_internal = Some("127.0.0.1:0".parse()?);
    let started = start(&with).await?;
    let internal = started
        .compute_internal_addr()?
        .ok_or("the compute-internal listener is bound")?;
    let running = run(started)?;
    assert_eq!(
        readyz_until(running.ops, |s| s == Some(200)).await,
        Some(200)
    );
    let config_path = "/internal/compute/v1/iceberg/v1/config?warehouse=w/main";
    let (status, body) = request_with(
        internal,
        "GET",
        config_path,
        "Authorization: Bearer some-token\r\n",
    )
    .await?;
    assert_eq!(status, 401, "{body}");
    assert!(body.contains("NotAuthorizedException"), "{body}");
    let (status, body) = get(internal, config_path).await?;
    assert_eq!(status, 401, "{body}");
    // Not the public listener's, and the public catalog is not this listener's.
    assert_eq!(get(running.public, config_path).await?.0, 404);
    assert_eq!(get(internal, "/iceberg/v1/config").await?.0, 404);
    assert_eq!(get(internal, "/api/v1/version").await?.0, 404);
    running.stop().await?;
    assert!(refuses(internal).await, "compute-internal still listening");
    Ok(())
}

/// A compute-internal address off loopback stops the start before anything is bound (the listener is plain
/// HTTP), whether the config came from the variables or was built by hand.
#[tokio::test]
async fn a_compute_internal_address_off_loopback_stops_the_start() -> TestResult {
    let db = TestDb::new().await?;
    for addr in ["0.0.0.0:0", "[::]:0", "192.0.2.1:0"] {
        let mut with = config(&db)?;
        with.compute_internal = Some(addr.parse()?);
        match start(&with).await {
            Err(ServeError::Config(why)) => {
                assert!(why.contains("KRISHIV_LISTEN_COMPUTE_INTERNAL"), "{why}");
            }
            other => return Err(format!("{addr}: {other:?}").into()),
        }
    }
    Ok(())
}

/// Without the address there is no compute-internal listener.
#[tokio::test]
async fn no_compute_internal_listener_without_its_address() -> TestResult {
    let db = TestDb::new().await?;
    let started = start(&config(&db)?).await?;
    assert_eq!(started.compute_internal_addr()?, None);
    run(started)?.stop().await
}

/// Every `GET` of the public table is the router's, never the console's fallback page: a module that mounts a
/// new root outside `/api/` adds it to the console's reserved roots or fails here.
#[test]
fn every_public_get_is_reserved_from_the_console() {
    let gets: Vec<&str> = public_entries()
        .into_iter()
        .chain(platformd::entries())
        .filter(|e| e.method.to_string() == "GET")
        .map(|e| e.path)
        .collect();
    assert!(!gets.is_empty());
    for path in gets {
        assert!(
            is_reserved(&fill(path)),
            "GET {path} would get the console's page"
        );
    }
}

#[tokio::test]
async fn serves_a_console_directory_and_refuses_a_broken_one() -> TestResult {
    let db = TestDb::new().await?;
    let base = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("platformd-console-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(base.join("_app/immutable"))?;
    std::fs::write(base.join("fallback.html"), "<!doctype html><p>dir console")?;
    std::fs::write(
        base.join("csp-script-hashes.json"),
        r#"{"script-src": ["'sha256-AAAA'"]}"#,
    )?;
    std::fs::write(base.join("_app/immutable/a.js"), "export {}")?;

    let mut with_dir = config(&db)?;
    with_dir.console_dir = Some(base.clone());
    with_dir.object_store = Some(ObjectStoreConfig {
        endpoint: "http://minio:9000".to_owned(),
        public_endpoint: Some("https://files.krishiv.test".to_owned()),
        bucket: "krishiv".to_owned(),
        make_bucket: false,
        region: "us-east-1".to_owned(),
        keys: StoreKeys::Static,
        access_key_id: "id".to_owned(),
        secret_access_key: "secret".to_owned(),
    });
    let running = run(start(&with_dir).await?)?;
    let public = running.public;
    let (status, body) = get(public, "/w/default/queries").await?;
    assert_eq!(status, 200, "{body}");
    assert!(body.ends_with("<!doctype html><p>dir console"), "{body}");
    let whole = get_whole(public, "/w/default/queries").await?;
    assert!(whole.contains("script-src 'self' 'sha256-aaaa'"), "{whole}");
    // The page sends a file's parts to the store's public address.
    assert!(
        whole.contains("; connect-src 'self' https://files.krishiv.test; "),
        "{whole}"
    );
    assert!(whole.contains("cache-control: no-cache"), "{whole}");
    let whole = get_whole(public, "/_app/immutable/a.js").await?;
    assert!(whole.starts_with("http/1.1 200"), "{whole}");
    assert!(whole.contains("max-age=31536000, immutable"), "{whole}");
    // A `HEAD` through hyper: the `GET`'s length, no body bytes.
    let head = answer(public, "HEAD", "/_app/immutable/a.js").await?;
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("content-length: 9\r\n"), "{head}");
    assert!(head.ends_with("\r\n\r\n"), "{head}");
    let (status, body) = get(public, "/_app/immutable/gone.js").await?;
    assert_eq!(status, 404, "{body}");
    assert!(!body.contains("dir console"), "{body}");
    running.stop().await?;

    // A directory without its fallback page stops the start before any bind.
    std::fs::remove_file(base.join("fallback.html"))?;
    let refused = start(&with_dir).await;
    assert!(
        matches!(refused, Err(ServeError::Console(_))),
        "{refused:?}"
    );
    std::fs::remove_dir_all(&base)?;
    Ok(())
}

/// One request with extra header lines (`Name: value\r\n` each) and a JSON body: the status, the `Set-Cookie`
/// lines and the body.
async fn call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> Result<(u16, Vec<String>, String), Box<dyn Error>> {
    let mut stream = TcpStream::connect(addr).await?;
    stream
        .write_all(
            format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await?;
    let mut answer = String::new();
    tokio::time::timeout(Duration::from_secs(30), stream.read_to_string(&mut answer)).await??;
    let (head, body) = answer.split_once("\r\n\r\n").ok_or("no head")?;
    let status = head.split(' ').nth(1).ok_or("no status line")?.parse()?;
    let cookies = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
        .map(|(_, value)| value.trim().to_owned())
        .collect();
    Ok((status, cookies, body.to_owned()))
}

/// A `default` compute as setup made it: id, desired state, owner's email, claim cause, the workspace's MCP compute.
type SetupDefault = (
    uuid::Uuid,
    String,
    String,
    Option<String>,
    Option<uuid::Uuid>,
);

#[tokio::test]
async fn signs_in_with_the_setup_link_and_admits_changes_from_the_console_only() -> TestResult {
    let db = TestDb::new().await?;
    let running = run(start(&config(&db)?).await?)?;
    let public = running.public;
    // The console's sign-in page reads the methods first.
    let (status, body) = get(public, "/api/v1/auth/methods").await?;
    assert_eq!(status, 200, "{body}");

    let args = parse_args(["--print-link".to_owned()])?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    init::run(&db.store, &args, CONSOLE_URL, &mut stdout, &mut stderr).await?;
    let link = String::from_utf8(stdout)?;
    let code = link
        .trim_end()
        .strip_prefix(&format!("{CONSOLE_URL}/setup/"))
        .ok_or(link.clone())?;
    let (status, _, body) =
        call(public, "GET", &format!("/api/v1/auth/setup/{code}"), "", "").await?;
    assert_eq!(status, 200, "{body}");
    let setup = format!(
        r#"{{"code":"{code}","organization":"Acme","name":"Asha","email":"asha@example.com","password":"a long enough passphrase 1"}}"#
    );
    let (status, cookies, body) = call(public, "POST", "/api/v1/auth/setup", "", &setup).await?;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("enrol"), "{body}");
    // Setup made `default` through serve's hook (Fable 3def2ab39, finding 1): one live compute in the workspace
    // `default`, owned by the person setup made, started as a `:start`, and the workspace's MCP compute.
    let mut admin = db.connect_admin().await?;
    let made: Vec<SetupDefault> = sqlx::query_as(
        "SELECT c.id, c.desired_state, p.email, k.start_cause, s.default_mcp_compute_id \
         FROM computes c \
         JOIN workspaces w ON w.org_id = c.org_id AND w.id = c.workspace_id \
         JOIN principals p ON p.id = c.owner_principal \
         LEFT JOIN compute_claims k ON k.org_id = c.org_id AND k.workspace_id = c.workspace_id AND k.compute_id = c.id \
         LEFT JOIN workspace_agent_settings s ON s.org_id = c.org_id AND s.workspace_id = c.workspace_id \
         WHERE c.name = 'default' AND w.name = 'default' AND c.deleted_at IS NULL",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(made.len(), 1, "{made:?}");
    let (id, desired, email, cause, mcp) = &made[0];
    assert_eq!(
        (
            // `stopped` until a pass gets its start slot.
            ["running", "stopped"].contains(&desired.as_str()),
            email.as_str(),
            cause.as_deref(),
            mcp.as_ref()
        ),
        (true, "asha@example.com", Some("start"), Some(id))
    );
    let session = cookies
        .iter()
        .find_map(|c| {
            c.split(';')
                .next()
                .filter(|kv| kv.starts_with("krishiv_session="))
        })
        .ok_or(format!("no session cookie: {cookies:?}"))?;
    let cookie = format!("Cookie: {session}\r\n");

    // Signed in (the authenticator gave a caller): the enrol session is past `401` and stopped at the second
    // factor on a full-stage route.
    let (status, _, body) = call(public, "GET", "/api/v1/org/workspaces", &cookie, "").await?;
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("KRISHIV_SECOND_FACTOR_REQUIRED"), "{body}");

    // The caller is served to the enrol session too, and to nobody without one.
    let (status, _, body) = call(public, "GET", "/api/v1/me", &cookie, "").await?;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("asha@example.com"), "{body}");
    for method in ["GET", "PATCH"] {
        let (status, _, body) =
            call(public, method, "/api/v1/me", "", r#"{"theme":"dark"}"#).await?;
        assert_eq!(status, 401, "{method}: {body}");
    }

    // A cookie session's change is admitted only from the console's origin, with the CSRF header.
    let elsewhere = format!("{cookie}Origin: https://elsewhere.test\r\nX-Krishiv-Csrf: 1\r\n");
    let (status, _, body) = call(public, "POST", "/api/v1/auth/sign-out", &elsewhere, "").await?;
    assert_eq!(status, 403, "{body}");
    let console = format!("{cookie}Origin: {CONSOLE_URL}\r\nX-Krishiv-Csrf: 1\r\n");
    let (status, _, body) = call(public, "POST", "/api/v1/auth/sign-out", &console, "").await?;
    assert!((200..300).contains(&status), "{status}: {body}");
    // Signed out: the cookie no longer opens anything.
    let (status, _, body) = call(public, "GET", "/api/v1/org/workspaces", &cookie, "").await?;
    assert_eq!(status, 401, "{body}");
    running.stop().await
}

/// The access module's routes are served: without a credential each answers `401`, where a path nobody mounted
/// answers `404`.
#[tokio::test]
async fn serves_the_grant_and_role_routes() -> TestResult {
    let db = TestDb::new().await?;
    let running = run(start(&config(&db)?).await?)?;
    let public = running.public;
    let ws = "/api/v1/w/00000000-0000-4000-8000-000000000001";
    let principal = "00000000-0000-4000-8000-000000000002";
    let routes = [
        ("GET", format!("{ws}/grants?object=workspace/x")),
        ("POST", format!("{ws}/grants")),
        ("DELETE", format!("{ws}/grants")),
        ("POST", format!("{ws}/access:explain")),
        ("GET", format!("{ws}/shared?direction=with_me")),
        ("GET", format!("{ws}/role-bindings")),
        ("PUT", format!("{ws}/role-bindings/{principal}")),
        ("GET", "/api/v1/org/role-bindings".to_owned()),
        ("PUT", format!("/api/v1/org/role-bindings/{principal}")),
        ("GET", "/api/v1/org/grants".to_owned()),
        ("POST", "/api/v1/org/grants".to_owned()),
        ("DELETE", "/api/v1/org/grants".to_owned()),
    ];
    for (method, path) in &routes {
        let (status, _, body) = call(public, method, path, "", "{}").await?;
        assert_eq!(status, 401, "{method} {path}: {body}");
    }
    let (status, _, body) = call(public, "GET", &format!("{ws}/no-such-route"), "", "").await?;
    assert_eq!(status, 404, "{body}");
    running.stop().await
}

/// An organization after setup: its id, the setup admin and the default workspace, with two active people who are
/// members of no workspace (Ravi; Meera, in the team `analysts`).
struct Acme {
    org: Uuid,
    admin: Uuid,
    ws: WorkspaceId,
    ravi: Uuid,
    meera: Uuid,
    analysts: Uuid,
}

async fn acme(db: &TestDb) -> Result<Acme, Box<dyn Error>> {
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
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
    let (org, admin) = (made.org_id, made.principal_id);
    let ws = made
        .workspace_id
        .ok_or("setup makes the default workspace")?;
    made.tx.commit().await?;
    let (ravi, meera, analysts) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) VALUES \
         ($1, $2, 'person', 'Ravi', 'ravi', 'ravi@example.com', 'ravi@example.com', 'active'), \
         ($1, $3, 'person', 'Meera', 'meera', 'meera@example.com', 'meera@example.com', 'active'), \
         ($1, $4, 'team', 'analysts', 'analysts', NULL, NULL, 'active')",
    )
    .bind(org)
    .bind(ravi)
    .bind(meera)
    .bind(analysts)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)")
        .bind(org)
        .bind(analysts)
        .bind(meera)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Acme {
        org,
        admin,
        ws: WorkspaceId::from_uuid(ws),
        ravi,
        meera,
        analysts,
    })
}

/// The `Authorization` line of a new personal `write` token of `person`.
async fn bearer(db: &TestDb, org: Uuid, person: Uuid) -> Result<String, Box<dyn Error>> {
    let mut tx = db.store.organization(org).await?;
    let created = token::create(
        &mut tx,
        org,
        &NewRow {
            kind: TokenKind::Personal,
            principal_id: person,
            name: "cli",
            scope: TokenScope::Write,
            expiry: Expiry::Longest,
            workspaces: &[],
        },
    )
    .await?
    .map_err(|r| format!("the token is made: {r:?}"))?;
    tx.commit().await?;
    Ok(format!(
        "Authorization: Bearer {}\r\n",
        created.text.expose()
    ))
}

/// Behind serve's own gate (`RoleCheck`, then each handler's decision): the setup admin reads the role bindings and
/// grants `USE` on the workspace. A compute is shared by its id: the grant adds its right for a member whose roles do
/// not give it, and goes with the compute; one on a compute that does not exist is `404`.
#[tokio::test]
async fn the_setup_admin_grants_on_the_workspace_through_serve() -> TestResult {
    let db = TestDb::new().await?;
    let acme = acme(&db).await?;
    let auth = bearer(&db, acme.org, acme.admin).await?;
    let running = run(start(&config(&db)?).await?)?;
    let public = running.public;
    let ws = acme.ws;
    let bindings = format!("/api/v1/w/{ws}/role-bindings");
    let (status, _, body) = call(public, "GET", &bindings, &auth, "").await?;
    assert_eq!(status, 200, "{body}");
    let grants = format!("/api/v1/w/{ws}/grants");
    let grantee = PersonId::from_uuid(acme.ravi);
    let grant = format!(r#"{{"object":"workspace/{ws}","grantee":"{grantee}","verbs":["USE"]}}"#);
    let (status, _, body) = call(public, "POST", &grants, &auth, &grant).await?;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(&grantee.to_string()), "{body}");
    let compute = ComputeId::from_uuid(Uuid::now_v7());
    let on_compute =
        format!(r#"{{"object":"compute/{compute}","grantee":"{grantee}","verbs":["RUN"]}}"#);
    let (status, _, body) = call(public, "POST", &grants, &auth, &on_compute).await?;
    assert_eq!(status, 404, "{body}");

    let computes = format!("/api/v1/w/{ws}/computes");
    let create = format!("{auth}Idempotency-Key: create-bi\r\n");
    let new = r#"{"name":"bi","size":"XS"}"#;
    let (status, _, body) = call(public, "POST", &computes, &create, new).await?;
    assert_eq!(status, 201, "{body}");
    let made: serde_json::Value = serde_json::from_str(&body)?;
    let compute = made["id"].as_str().ok_or("a compute's id")?.to_owned();
    let bi = format!("{computes}/bi");
    let ravi = bearer(&db, acme.org, acme.ravi).await?;
    // Outside the workspace the compute is absent to Ravi; a member with no role may use it.
    let (status, _, body) = call(public, "GET", &bi, &ravi, "").await?;
    assert_eq!(status, 404, "{body}");
    let mut tx = db.store.workspace(acme.org, acme.ws.as_uuid()).await?;
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
    )
    .bind(acme.org)
    .bind(acme.ws.as_uuid())
    .bind(acme.ravi)
    .bind(acme.admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    // Ravi's rights on the compute, read alone and in the list: the two must agree.
    let rights = async || -> Result<serde_json::Value, Box<dyn Error>> {
        let (status, _, body) = call(public, "GET", &bi, &ravi, "").await?;
        assert_eq!(status, 200, "{body}");
        let one: serde_json::Value = serde_json::from_str(&body)?;
        let (status, _, body) = call(public, "GET", &computes, &ravi, "").await?;
        assert_eq!(status, 200, "{body}");
        let page: serde_json::Value = serde_json::from_str(&body)?;
        assert_eq!(page["items"][0]["privileges"], one["privileges"], "{body}");
        Ok(one["privileges"].clone())
    };
    assert_eq!(rights().await?, serde_json::json!(["USE"]));
    let on_compute =
        format!(r#"{{"object":"compute/{compute}","grantee":"{grantee}","verbs":["RUN"]}}"#);
    let (status, _, body) = call(public, "POST", &grants, &auth, &on_compute).await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(rights().await?, serde_json::json!(["USE", "RUN"]));
    let of_compute = format!("{grants}?object=compute/{compute}");
    let (status, _, body) = call(public, "GET", &of_compute, &auth, "").await?;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(&grantee.to_string()), "{body}");
    // `RUN` is not the right to share it further.
    let (status, _, body) = call(public, "POST", &grants, &ravi, &on_compute).await?;
    assert_eq!(status, 403, "{body}");

    let (status, _, body) = call(public, "DELETE", &bi, &auth, "").await?;
    assert_eq!(status, 204, "{body}");
    let (status, _, body) = call(public, "GET", &of_compute, &auth, "").await?;
    assert_eq!(status, 404, "{body}");
    let id: ComputeId = compute.parse()?;
    let mut tx = db.store.workspace(acme.org, ws.as_uuid()).await?;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM grants WHERE object_id = $1")
        .bind(id.as_uuid().to_string())
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(left, 0, "a deleted compute keeps no grant");
    running.stop().await
}

/// `[limits]` of the settings file reaches the routes that serve mounts: a principal's call after their burst answers
/// `429`, another principal is still served, and `GET /limits` tells what is left without costing a point.
#[tokio::test]
async fn request_limits_hold_through_serve() -> TestResult {
    let db = TestDb::new().await?;
    let acme = acme(&db).await?;
    let admin = bearer(&db, acme.org, acme.admin).await?;
    let ravi = bearer(&db, acme.org, acme.ravi).await?;
    let mut config = config(&db)?;
    config.limits = RequestLimits {
        enabled: true,
        principal_per_minute: 1,
        principal_burst: 5,
        ..RequestLimits::default()
    };
    let running = run(start(&config).await?)?;
    let public = running.public;
    let bindings = format!("/api/v1/w/{}/role-bindings", acme.ws);
    for _ in 0..5 {
        let (status, _, body) = call(public, "GET", &bindings, &admin, "").await?;
        assert_eq!(status, 200, "{body}");
    }
    let (status, _, body) = call(public, "GET", &bindings, &admin, "").await?;
    assert_eq!(status, 429, "{body}");
    assert!(body.contains("rate_principal"), "{body}");
    for who in [&ravi, &admin] {
        let (status, _, body) = call(public, "GET", "/api/v1/limits", who, "").await?;
        assert_eq!(status, 200, "{body}");
        let body: serde_json::Value = serde_json::from_str(&body)?;
        assert_eq!(body["enabled"], true, "{body}");
        let left = if who == &admin { 0 } else { 5 };
        assert_eq!(body["principal"]["remaining"], left, "{body}");
    }
    running.stop().await
}

/// Over serve, the capabilities report says who may create dashboards, alerts, budgets and catalogs: the admin may, an
/// operator may but for alerts and budgets, and a member without a role may not, so the console offers each button only
/// to a caller whose request would pass.
#[tokio::test]
async fn the_report_says_who_may_create_dashboards_alerts_and_catalogs_through_serve() -> TestResult
{
    let db = TestDb::new().await?;
    let acme = acme(&db).await?;
    let admin = bearer(&db, acme.org, acme.admin).await?;
    let member = bearer(&db, acme.org, acme.ravi).await?;
    let mut tx = db.store.workspace(acme.org, acme.ws.as_uuid()).await?;
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
    )
    .bind(acme.org)
    .bind(acme.ws.as_uuid())
    .bind(acme.ravi)
    .bind(acme.admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let running = run(start(&config(&db)?).await?)?;
    let path = format!("/api/v1/w/{}/me/capabilities", acme.ws);
    for (auth, held) in [
        (&admin, serde_json::json!(["CREATE"])),
        (&member, serde_json::json!([])),
    ] {
        let (status, _, body) = call(running.public, "GET", &path, auth, "").await?;
        assert_eq!(status, 200, "{body}");
        let report: serde_json::Value = serde_json::from_str(&body)?;
        for kind in [
            "dashboard",
            "saved_query",
            "branch",
            "alert",
            "budget",
            "catalog",
        ] {
            assert_eq!(report["verbs"][kind], held, "{kind}: {body}");
        }
    }
    let mut tx = db.store.workspace(acme.org, acme.ws.as_uuid()).await?;
    sqlx::query(
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         VALUES ($1, $2, $3, 'operator', $4)",
    )
    .bind(acme.org)
    .bind(acme.ws.as_uuid())
    .bind(acme.ravi)
    .bind(acme.admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (status, _, body) = call(running.public, "GET", &path, &member, "").await?;
    assert_eq!(status, 200, "{body}");
    let report: serde_json::Value = serde_json::from_str(&body)?;
    for (kind, held) in [
        ("compute", true),
        ("dashboard", true),
        ("saved_query", true),
        ("branch", true),
        ("catalog", true),
        ("alert", false),
        ("budget", false),
    ] {
        let want = if held {
            serde_json::json!(["CREATE"])
        } else {
            serde_json::json!([])
        };
        assert_eq!(report["verbs"][kind], want, "{kind}: {body}");
    }
    running.stop().await
}

/// Over serve, the pages of the workspace's Admin area open to its admin and stay closed to a member, whom the server
/// also refuses the routes behind the ones that are admin-only. Approvals is no part of it: a member who manages an
/// object answers its requests there.
#[tokio::test]
async fn the_admin_area_opens_to_the_admins_of_the_workspace_through_serve() -> TestResult {
    const PAGES: [&str; 4] = ["access", "audit", "usage", "settings"];
    let db = TestDb::new().await?;
    let acme = acme(&db).await?;
    let admin = bearer(&db, acme.org, acme.admin).await?;
    let member = bearer(&db, acme.org, acme.ravi).await?;
    let mut tx = db.store.workspace(acme.org, acme.ws.as_uuid()).await?;
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
    )
    .bind(acme.org)
    .bind(acme.ws.as_uuid())
    .bind(acme.ravi)
    .bind(acme.admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let running = run(start(&config(&db)?).await?)?;
    let ws = format!("/api/v1/w/{}", acme.ws);
    for (auth, admitted) in [(&admin, true), (&member, false)] {
        let path = format!("{ws}/me/capabilities");
        let (status, _, body) = call(running.public, "GET", &path, auth, "").await?;
        assert_eq!(status, 200, "{body}");
        let report: serde_json::Value = serde_json::from_str(&body)?;
        let open = |page: &str| {
            report["pages"]
                .as_array()
                .is_some_and(|pages| pages.iter().any(|p| p == page))
        };
        for page in PAGES {
            assert_eq!(open(page), admitted, "{page}: {body}");
            let closed = serde_json::json!({ "page": page, "reason": "role" });
            assert_eq!(
                report["closed"]
                    .as_array()
                    .is_some_and(|pages| pages.contains(&closed)),
                !admitted,
                "{page}: {body}"
            );
        }
        assert!(open("approvals"), "{body}");
        let (status, _, body) = call(
            running.public,
            "GET",
            &format!("{ws}/role-bindings"),
            auth,
            "",
        )
        .await?;
        assert_eq!(status, if admitted { 200 } else { 403 }, "{body}");
    }
    let (status, _, body) = call(
        running.public,
        "PUT",
        &format!("{ws}/settings/timezone"),
        &member,
        r#"{"value":"UTC"}"#,
    )
    .await?;
    assert_eq!(status, 403, "{body}");
    running.stop().await
}

/// Over serve, grants and tags take a table: a member without a role reads the table while it carries a tag they hold
/// `READ` on, `access:explain` names that tag, and the table is absent for them again once the tag is off.
#[tokio::test]
async fn a_tag_on_a_table_opens_it_through_serve() -> TestResult {
    let db = TestDb::new().await?;
    let acme = acme(&db).await?;
    let admin = bearer(&db, acme.org, acme.admin).await?;
    let own = bearer(&db, acme.org, acme.ravi).await?;
    let [catalog, schema, table] = std::array::from_fn(|_| Uuid::now_v7());
    let mut tx = db.store.workspace(acme.org, acme.ws.as_uuid()).await?;
    for (sql, ids) in [
        (
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $4, $3)",
            vec![acme.ravi],
        ),
        (
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ($1, $2, $4, 'main', 'main', 'managed', $3, $3)",
            vec![catalog],
        ),
        (
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $4, $5, 'sales', 'sales', $3, $3)",
            vec![schema, catalog],
        ),
        (
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, $4, $5, 'table', 'relation', 'orders', 'orders', $3, $3)",
            vec![table, schema],
        ),
        (
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
             VALUES ($1, $2, $4, 'iceberg', 's3://b/orders', true, $3)",
            vec![table],
        ),
    ] {
        let mut query = sqlx::query(sql)
            .bind(acme.org)
            .bind(acme.ws.as_uuid())
            .bind(acme.admin);
        for id in ids {
            query = query.bind(id);
        }
        query.execute(&mut *tx).await?;
    }
    tx.commit().await?;
    let running = run(start(&config(&db)?).await?)?;
    let public = running.public;
    let base = format!("/api/v1/w/{}", acme.ws);
    let ravi = PersonId::from_uuid(acme.ravi);

    let tags = format!("{base}/tags");
    let (status, _, body) = call(public, "POST", &tags, &admin, r#"{"key":"pii"}"#).await?;
    assert_eq!(status, 201, "{body}");
    let made: serde_json::Value = serde_json::from_str(&body)?;
    let tag = made["id"].as_str().ok_or("a tag without an id")?.to_owned();
    let grants = format!("{base}/grants");
    // The tag gives nothing above the table: `USE` on the catalog, which flows to the schema, is its own grant.
    for (object, verb) in [
        (format!("tag/{tag}"), "READ"),
        (format!("catalog/{catalog}"), "USE"),
    ] {
        let grant = format!(r#"{{"object":"{object}","grantee":"{ravi}","verbs":["{verb}"]}}"#);
        let (status, _, body) = call(public, "POST", &grants, &admin, &grant).await?;
        assert_eq!(status, 200, "{object}: {body}");
    }

    let object = format!("{base}/objects/{table}");
    let on = format!("{base}/objects/table/{table}/tags/{tag}");
    let explain = format!("{base}/access:explain");
    let ask = format!(r#"{{"principal":"{ravi}","verb":"READ","object":"table/{table}"}}"#);
    for (step, method, answer, seen) in [
        ("before the tag", None, 0, false),
        ("with the tag", Some("PUT"), 200, true),
        ("after the tag", Some("DELETE"), 204, false),
    ] {
        if let Some(method) = method {
            let sent = if method == "PUT" { "{}" } else { "" };
            let (status, _, body) = call(public, method, &on, &admin, sent).await?;
            assert_eq!(status, answer, "{step}: {body}");
        }
        let (status, _, body) = call(public, "POST", &explain, &admin, &ask).await?;
        assert_eq!(status, 200, "{step}: {body}");
        let said: serde_json::Value = serde_json::from_str(&body)?;
        assert_eq!(said["allowed"], seen, "{step}: {body}");
        assert_eq!(body.contains(&tag), seen, "{step}: {body}");
        let (status, _, body) = call(public, "GET", &object, &own, "").await?;
        assert_eq!(status, if seen { 200 } else { 404 }, "{step}: {body}");
    }
    running.stop().await
}

/// J-ADMIN steps 1 and 4: behind serve's own gate the setup admin reads the Overview with this server's version and
/// its health; a person who is no administrator is refused, as on the organization's other pages.
#[tokio::test]
async fn the_overview_answers_an_administrator_and_refuses_a_person() -> TestResult {
    let db = TestDb::new().await?;
    let acme = acme(&db).await?;
    let admin = bearer(&db, acme.org, acme.admin).await?;
    let ravi = bearer(&db, acme.org, acme.ravi).await?;
    let running = run(start(&config(&db)?).await?)?;
    let path = "/api/v1/org/overview";
    let (status, _, body) = call(running.public, "GET", path, &admin, "").await?;
    assert_eq!(status, 200, "{body}");
    let answer: serde_json::Value = serde_json::from_str(&body)?;
    assert_eq!(answer["organization"]["name"], "Acme");
    assert_eq!(answer["organization"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(answer["people"]["active"], 3);
    assert_eq!(answer["people"]["teams"], 1);
    assert_eq!(answer["workspaces"]["total"], 1);
    assert_eq!(answer["administrators"]["total"], 1);
    assert!(answer["system"]["state"].is_string(), "{body}");
    let (status, _, body) = call(running.public, "GET", path, &ravi, "").await?;
    assert_eq!(status, 403, "{body}");
    running.stop().await
}

/// **Today's gap, pinned so that closing it has to change this test:** serve's gate reads memberships and the roles
/// bound to the caller or its teams, the routes write and explain by the full decision. So `USE` granted to a person
/// who is no member is stored and `access:explain` says it holds, and the person still gets `404` on the workspace,
/// while a role bound to a team opens it for the team's members; `MANAGE` on the workspace given
/// by a grant is refused `403` the same way. When serve decides with the full decision, these refusals become
/// `200` and `204`.
///
/// The grants of a named object are past that gap: serve asks the full decision for `USE` on the workspace there and
/// the route decides `MANAGE` on the object itself, so who holds `MANAGE` by a grant shares, and who does not is
/// refused by the route.
#[tokio::test]
async fn a_teams_role_opens_serves_gate_and_a_grant_on_the_workspace_does_not_yet() -> TestResult {
    let db = TestDb::new().await?;
    let acme = acme(&db).await?;
    let admin = bearer(&db, acme.org, acme.admin).await?;
    let running = run(start(&config(&db)?).await?)?;
    let public = running.public;
    let ws = acme.ws;

    let team = TeamId::from_uuid(acme.analysts);
    let binding = format!("/api/v1/w/{ws}/role-bindings/{team}");
    let roles = r#"{"roles":["viewer"]}"#;
    let (status, _, body) = call(public, "PUT", &binding, &admin, roles).await?;
    assert_eq!(status, 200, "{body}");
    let ravi = PersonId::from_uuid(acme.ravi);
    let grants = format!("/api/v1/w/{ws}/grants");
    let grant = format!(r#"{{"object":"workspace/{ws}","grantee":"{ravi}","verbs":["USE"]}}"#);
    let (status, _, body) = call(public, "POST", &grants, &admin, &grant).await?;
    assert_eq!(status, 200, "{body}");

    for (who, person, gate) in [
        ("by the team", acme.meera, 200),
        ("by the grant", acme.ravi, 404),
    ] {
        let id = PersonId::from_uuid(person);
        let ask = format!(r#"{{"principal":"{id}","verb":"USE","object":"workspace/{ws}"}}"#);
        let explain = format!("/api/v1/w/{ws}/access:explain");
        let (status, _, body) = call(public, "POST", &explain, &admin, &ask).await?;
        assert_eq!(status, 200, "{who}: {body}");
        let answer: serde_json::Value = serde_json::from_str(&body)?;
        assert_eq!(answer["allowed"], true, "{who}: {body}");

        let own = bearer(&db, acme.org, person).await?;
        let shared = format!("/api/v1/w/{ws}/shared?direction=with_me");
        let (status, _, body) = call(public, "GET", &shared, &own, "").await?;
        assert_eq!(status, gate, "{who}: {body}");
        let one = format!("/api/v1/org/workspaces/{ws}");
        let (status, _, body) = call(public, "GET", &one, &own, "").await?;
        assert_eq!(status, gate, "{who}: {body}");
    }

    // `MANAGE` on the workspace given by a grant: its holder, a member without a role, may not use it here.
    let mut tx = db.store.workspace(acme.org, ws.as_uuid()).await?;
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
    )
    .bind(acme.org)
    .bind(ws.as_uuid())
    .bind(acme.ravi)
    .bind(acme.admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let manage = format!(r#"{{"object":"workspace/{ws}","grantee":"{ravi}","verbs":["MANAGE"]}}"#);
    let (status, _, body) = call(public, "POST", &grants, &admin, &manage).await?;
    assert_eq!(status, 200, "{body}");
    let ask = format!(r#"{{"principal":"{ravi}","verb":"MANAGE","object":"workspace/{ws}"}}"#);
    let explain = format!("/api/v1/w/{ws}/access:explain");
    let (status, _, body) = call(public, "POST", &explain, &admin, &ask).await?;
    assert_eq!(status, 200, "{body}");
    let answer: serde_json::Value = serde_json::from_str(&body)?;
    assert_eq!(answer["allowed"], true, "{body}");
    let own = bearer(&db, acme.org, acme.ravi).await?;
    let bindings = format!("/api/v1/w/{ws}/role-bindings");
    let (status, _, body) = call(public, "GET", &bindings, &own, "").await?;
    assert_eq!(status, 403, "{body}");
    // By the team's role she uses the workspace and does not manage it: the route refuses her.
    let meera = bearer(&db, acme.org, acme.meera).await?;
    for (method, who, expected) in [
        ("POST", &meera, 403),
        ("DELETE", &meera, 403),
        ("POST", &own, 200),
        ("DELETE", &own, 204),
    ] {
        let (status, _, body) = call(public, method, &grants, who, &grant).await?;
        assert_eq!(status, expected, "{method}: {body}");
    }
    running.stop().await
}

#[tokio::test]
async fn the_iceberg_catalog_is_in_the_frame_and_refuses_without_a_bearer() -> TestResult {
    let db = TestDb::new().await?;
    let running = run(start(&config(&db)?).await?)?;
    let public = running.public;
    // Each operation the catalog serves, and its config: mounted (not the frame's 404), refused before any read
    // with the protocol's error body (not the frame's shape), since no authenticator puts a caller in.
    let endpoints = ICEBERG_ENDPOINTS.iter().copied().chain(["GET /v1/config"]);
    for endpoint in endpoints {
        let (method, path) = endpoint
            .split_once(' ')
            .ok_or("an endpoint without a method")?;
        let path = format!("{ICEBERG_ROOT}{}", fill(path));
        let (status, body) = request(public, method, &path).await?;
        assert_eq!(status, 401, "{endpoint}: {body}");
        if method != "HEAD" {
            let answer: serde_json::Value = serde_json::from_str(&body)?;
            assert_eq!(answer["error"]["code"], 401, "{endpoint}: {body}");
            assert_eq!(
                answer["error"]["type"], "NotAuthorizedException",
                "{endpoint}: {body}"
            );
        }
    }
    // Inside the frame: the request id names the body's support id, and every answer is `no-store`.
    let whole = answer(public, "GET", &format!("{ICEBERG_ROOT}/v1/config")).await?;
    let (head, body) = whole.split_once("\r\n\r\n").ok_or("no end of headers")?;
    let body: serde_json::Value = serde_json::from_str(body)?;
    let support_id = body["error"]["support_id"]
        .as_str()
        .ok_or("no support id")?;
    assert!(
        head.contains(&format!("\r\nx-request-id: {support_id}\r\n")),
        "{head}"
    );
    assert!(head.contains("\r\ncache-control: no-store\r\n"), "{head}");
    // A path under the root that no route takes: the frame's `404`, in the specification's body.
    let (status, body) = get(public, &format!("{ICEBERG_ROOT}/v9/nothing")).await?;
    assert_eq!(status, 404, "{body}");
    let unrouted: serde_json::Value = serde_json::from_str(&body)?;
    assert_eq!(unrouted["error"]["type"], "NotFoundException", "{body}");
    // Bearer only: a cross-site `POST` with a session cookie is not the API's origin refusal (`403` envelope) but
    // a request without a credential (`401`, the specification's body).
    let (status, body) = request_with(
        public,
        "POST",
        &format!("{ICEBERG_ROOT}/v1/00000000-0000-4000-8000-000000000001/namespaces"),
        "Cookie: krishiv_session=s\r\nOrigin: https://elsewhere.test\r\n",
    )
    .await?;
    assert_eq!(status, 401, "{body}");
    let cookie: serde_json::Value = serde_json::from_str(&body)?;
    assert_eq!(cookie["error"]["type"], "NotAuthorizedException", "{body}");
    running.stop().await
}

/// The Iceberg gate over grants (`grant_gate::GrantGate`) for the setup person, the `default` workspace's admin:
/// it sees its catalog; the same person's token limited to another workspace sees no warehouse there; a read-scope
/// token is refused a namespace create (the routes' own cap); and once the admin role is revoked (the membership
/// kept) it still sees the catalog it made, since its owner holds `MANAGE` on it (rule 4), and not a catalog of the
/// workspace someone else owns: the organization admin role it holds gives no data right here.
#[tokio::test]
async fn the_iceberg_gate_shows_the_admin_its_workspace_and_the_owner_its_catalog() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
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
    let default_ws = made
        .workspace_id
        .ok_or("setup makes the default workspace")?;
    made.tx.commit().await?;

    // The default workspace's catalog, and a second workspace of the organization.
    let mut tx = db.store.workspace(org, default_ws).await?;
    let writer = Writer {
        org_id: org,
        workspace_id: default_ws,
        principal: person,
    };
    let catalog = create_managed_catalog(&mut tx, writer, "main").await?;
    tx.commit().await?;
    // A second catalog, `theirs`, owned by a service principal.
    let owner = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, 'service', 'svc', 'svc')",
    )
    .bind(org)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, default_ws).await?;
    let theirs = Writer {
        org_id: org,
        workspace_id: default_ws,
        principal: owner,
    };
    create_managed_catalog(&mut tx, theirs, "theirs").await?;
    tx.commit().await?;
    let other_ws = Uuid::new_v4();
    let label = format!("l{}", other_ws.simple());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('eu-1', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'other', 'other', $3, 'eu-1')",
    )
    .bind(org)
    .bind(other_ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    let mut bearer = Vec::new();
    for (name, scope, workspaces) in [
        ("write", TokenScope::Write, Vec::new()),
        ("read", TokenScope::Read, Vec::new()),
        ("other", TokenScope::Write, vec![other_ws]),
    ] {
        let created = token::create(
            &mut tx,
            org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: person,
                name,
                scope,
                expiry: Expiry::Longest,
                workspaces: &workspaces,
            },
        )
        .await?
        .map_err(|r| format!("the token {name} is made: {r:?}"))?;
        bearer.push(format!(
            "Authorization: Bearer {}\r\n",
            created.text.expose()
        ));
    }
    tx.commit().await?;
    let [write, read, other] = bearer.as_slice() else {
        return Err("three tokens".into());
    };

    let running = run(start(&config(&db)?).await?)?;
    let public = running.public;
    let config_path = format!("{ICEBERG_ROOT}/v1/config?warehouse={DEFAULT_WORKSPACE}/main");
    let absent = |status: u16, body: &str, what: &str| -> TestResult {
        assert_eq!(status, 404, "{what}: {body}");
        let answer: serde_json::Value = serde_json::from_str(body)?;
        assert_eq!(
            answer["error"]["type"], "NoSuchWarehouseException",
            "{what}: {body}"
        );
        Ok(())
    };

    let (status, body) = request_with(public, "GET", &config_path, write).await?;
    assert_eq!(status, 200, "{body}");
    let answer: serde_json::Value = serde_json::from_str(&body)?;
    let prefix = format!("{default_ws}.{}", catalog.id);
    assert_eq!(answer["overrides"]["prefix"], prefix.as_str(), "{body}");
    let (status, body) = request_with(
        public,
        "GET",
        &format!("{ICEBERG_ROOT}/v1/config?warehouse=nowhere/main"),
        write,
    )
    .await?;
    absent(status, &body, "a workspace that does not exist")?;
    let (status, body) = request_with(public, "GET", &config_path, other).await?;
    absent(status, &body, "a token limited to another workspace")?;

    let namespaces = format!("{ICEBERG_ROOT}/v1/{prefix}/namespaces");
    let create = r#"{"namespace":["sales"]}"#;
    let (status, _, body) = call(public, "POST", &namespaces, read, create).await?;
    assert_eq!(status, 403, "a read-scope token creates nothing: {body}");
    let (status, _, body) = call(public, "GET", &namespaces, read, "").await?;
    assert_eq!(status, 200, "a read-scope token lists: {body}");
    let listed: serde_json::Value = serde_json::from_str(&body)?;
    assert_eq!(
        listed["namespaces"],
        serde_json::json!([]),
        "the refused create left no namespace: {body}"
    );

    // The admin role revoked, the membership kept: a plain member holds no data verb without grants.
    let mut tx = db.store.workspace(org, default_ws).await?;
    sqlx::query("DELETE FROM role_bindings WHERE workspace_id = $1 AND principal_id = $2")
        .bind(default_ws)
        .bind(person)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, body) = request_with(public, "GET", &config_path, write).await?;
    assert_eq!(status, 200, "the catalog's owner, no longer admin: {body}");
    // The control: a catalog of the same workspace that someone else owns is absent to the same caller (the
    // organization admin role it still holds gives no data right on this surface).
    let (status, body) = request_with(
        public,
        "GET",
        &format!("{ICEBERG_ROOT}/v1/config?warehouse={DEFAULT_WORKSPACE}/theirs"),
        write,
    )
    .await?;
    absent(status, &body, "a catalog the caller does not own")?;
    running.stop().await
}

/// The Iceberg gate over grants (J6-E3): a plain member of the workspace with no grant sees no catalog (an absent
/// warehouse); with `USE` on the catalog and the schema and `READ` on one table it sees that table only, in a list
/// and by name, and may create no namespace (`403`: the catalog is visible, the verb not held); a revoked `READ`
/// hides the table on the next request; the workspace's admin sees every table; the organization admin, not a
/// member, sees no catalog and drops nothing.
#[tokio::test]
async fn the_iceberg_gate_shows_a_member_what_its_grants_give() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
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
    let (org, admin) = (made.org_id, made.principal_id);
    let ws = made
        .workspace_id
        .ok_or("setup makes the default workspace")?;
    made.tx.commit().await?;

    // A catalog with schema `sales` and its tables `orders` and `secret`, made by the admin; a plain member `ben`.
    let mut tx = db.store.workspace(org, ws).await?;
    let writer = Writer {
        org_id: org,
        workspace_id: ws,
        principal: admin,
    };
    let catalog = create_managed_catalog(&mut tx, writer, "main").await?;
    let schema: Uuid = sqlx::query_scalar(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, 'sales', 'sales', $4, $4) RETURNING id",
    )
    .bind(org)
    .bind(ws)
    .bind(catalog.id)
    .bind(admin)
    .fetch_one(&mut *tx)
    .await?;
    let mut tables = Vec::new();
    for name in ["orders", "secret"] {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
             created_by, state) VALUES ($1, $2, gen_random_uuid(), $3, 'table', 'relation', $4, $4, $5, $5, 'live') \
             RETURNING id",
        )
        .bind(org)
        .bind(ws)
        .bind(schema)
        .bind(name)
        .bind(admin)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, metadata_location, managed, \
             created_by) VALUES ($1, $2, $3, 'iceberg', 's3://b/' || $3::text, 's3://b/' || $3::text || '/m.json', \
             true, $4)",
        )
        .bind(org)
        .bind(ws)
        .bind(id)
        .bind(admin)
        .execute(&mut *tx)
        .await?;
        tables.push(id);
    }
    tx.commit().await?;
    let (ben, olga) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) VALUES \
         ($1, $2, 'person', 'Ben', 'ben', 'ben@example.com', 'ben@example.com'), \
         ($1, $3, 'person', 'Olga', 'olga', 'olga@example.com', 'olga@example.com')",
    )
    .bind(org)
    .bind(ben)
    .bind(olga)
    .execute(&mut *tx)
    .await?;
    // Olga holds the organization admin role and is not a member of the workspace.
    sqlx::query(
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $3)",
    )
    .bind(org)
    .bind(olga)
    .bind(admin)
    .execute(&mut *tx)
    .await?;
    let mut bearer = Vec::new();
    for principal_id in [admin, ben, olga] {
        let created = token::create(
            &mut tx,
            org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id,
                name: "iceberg",
                scope: TokenScope::Write,
                expiry: Expiry::Longest,
                workspaces: &[],
            },
        )
        .await?
        .map_err(|r| format!("the token is made: {r:?}"))?;
        bearer.push(format!(
            "Authorization: Bearer {}\r\n",
            created.text.expose()
        ));
    }
    tx.commit().await?;
    let [as_admin, as_ben, as_olga] = bearer.as_slice() else {
        return Err("three tokens".into());
    };
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(ben)
    .bind(admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let running = run(start(&config(&db)?).await?)?;
    let public = running.public;
    let config_path = format!("{ICEBERG_ROOT}/v1/config?warehouse={DEFAULT_WORKSPACE}/main");
    let prefix = format!("{ws}.{}", catalog.id);
    let sales = format!("{ICEBERG_ROOT}/v1/{prefix}/namespaces/sales/tables");
    let exists = |name: &str| format!("{sales}/{name}");

    let (status, body) = request_with(public, "GET", &config_path, as_ben).await?;
    assert_eq!(
        status, 404,
        "a member with no grant sees no catalog: {body}"
    );
    // The organization admin, not a member: no data right, so an absent warehouse, and a drop of a table it
    // names by id answers 404 and drops nothing.
    let (status, body) = request_with(public, "GET", &config_path, as_olga).await?;
    assert_eq!(
        status, 404,
        "the organization admin sees no catalog: {body}"
    );
    let (status, _, body) = call(public, "DELETE", &exists("orders"), as_olga, "").await?;
    assert_eq!(status, 404, "the organization admin drops nothing: {body}");
    let (status, _, body) = call(public, "HEAD", &exists("orders"), as_admin, "").await?;
    assert_eq!(status, 204, "the table is still there: {body}");

    let mut granted = Vec::new();
    let mut tx = db.store.workspace(org, ws).await?;
    for (object_type, object_id, verb) in [
        ("catalog", catalog.id, "USE"),
        ("schema", schema, "USE"),
        ("table", tables[0], "READ"),
    ] {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, \
             granted_by) VALUES ($1, $2, gen_random_uuid(), $3, $4::text, $5, '', $6, $7) RETURNING id",
        )
        .bind(org)
        .bind(ws)
        .bind(object_type)
        .bind(object_id)
        .bind(verb)
        .bind(ben)
        .bind(admin)
        .fetch_one(&mut *tx)
        .await?;
        granted.push(id);
    }
    tx.commit().await?;

    let (status, body) = request_with(public, "GET", &config_path, as_ben).await?;
    assert_eq!(status, 200, "USE on the catalog shows it: {body}");
    let (status, _, body) = call(public, "GET", &sales, as_ben, "").await?;
    assert_eq!(status, 200, "{body}");
    let listed: serde_json::Value = serde_json::from_str(&body)?;
    assert_eq!(
        listed["identifiers"],
        serde_json::json!([{"namespace": ["sales"], "name": "orders"}]),
        "only the table READ was granted on: {body}"
    );
    let (status, _, body) = call(public, "HEAD", &exists("orders"), as_ben, "").await?;
    assert_eq!(status, 204, "{body}");
    let (status, _, body) = call(public, "HEAD", &exists("secret"), as_ben, "").await?;
    assert_eq!(status, 404, "a table with no grant is absent: {body}");
    let namespaces = format!("{ICEBERG_ROOT}/v1/{prefix}/namespaces");
    let (status, _, body) = call(
        public,
        "POST",
        &namespaces,
        as_ben,
        r#"{"namespace":["mine"]}"#,
    )
    .await?;
    assert_eq!(status, 403, "no CREATE SCHEMA on a visible catalog: {body}");
    let (status, _, body) = call(public, "HEAD", &exists("secret"), as_admin, "").await?;
    assert_eq!(status, 204, "the admin sees every table: {body}");

    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query("DELETE FROM grants WHERE id = $1")
        .bind(granted[2])
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, _, body) = call(public, "HEAD", &exists("orders"), as_ben, "").await?;
    assert_eq!(status, 404, "a revoked READ hides the table: {body}");
    running.stop().await
}

/// With a storage root, the Iceberg catalog creates and commits a table into the managed folder (J6-E1): the
/// metadata files are on disk under `<root>o/<org>/w/<ws>/c/<catalog>/t/<table>/metadata/`, the pointer moves, and
/// a root that is a symbolic link stops the start.
#[tokio::test]
async fn the_iceberg_catalog_commits_into_the_managed_folder() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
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
    let ws = made
        .workspace_id
        .ok_or("setup makes the default workspace")?;
    made.tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    let writer = Writer {
        org_id: org,
        workspace_id: ws,
        principal: person,
    };
    let catalog = create_managed_catalog(&mut tx, writer, "main").await?;
    tx.commit().await?;
    let mut tx = db.store.organization(org).await?;
    let created = token::create(
        &mut tx,
        org,
        &NewRow {
            kind: TokenKind::Personal,
            principal_id: person,
            name: "write",
            scope: TokenScope::Write,
            expiry: Expiry::Longest,
            workspaces: &[],
        },
    )
    .await?
    .map_err(|r| format!("the token is made: {r:?}"))?;
    tx.commit().await?;
    let bearer = format!("Authorization: Bearer {}\r\n", created.text.expose());

    // The root does not exist yet: the start makes it.
    let base = std::env::temp_dir().join(format!("krishiv-lake-{}", Uuid::new_v4()));
    let folder = base.join("lake");
    let root = StorageRoot::parse(&format!("file://{}", folder.display()))?;
    let mut with_root = config(&db)?;
    with_root.storage_root = Some(root.clone());
    let running = run(start(&with_root).await?)?;
    let public = running.public;
    let prefix = format!("{ws}.{}", catalog.id);
    let namespaces = format!("{ICEBERG_ROOT}/v1/{prefix}/namespaces");
    let (status, _, body) = call(
        public,
        "POST",
        &namespaces,
        &bearer,
        r#"{"namespace":["sales"]}"#,
    )
    .await?;
    assert_eq!(status, 200, "{body}");
    let tables = format!("{namespaces}/sales/tables");
    let new_table = serde_json::json!({"name": "t", "schema": {"type": "struct", "schema-id": 0, "fields": [
        {"id": 1, "name": "a", "required": false, "type": "long"}]}});
    let (status, _, body) = call(public, "POST", &tables, &bearer, &new_table.to_string()).await?;
    assert_eq!(status, 200, "{body}");
    let answer: serde_json::Value = serde_json::from_str(&body)?;
    let location = answer["metadata"]["location"]
        .as_str()
        .ok_or("no location")?
        .to_owned();
    let under = format!("{}o/{org}/w/{ws}/c/", root.url());
    assert!(location.starts_with(&under), "{location} under {under}");
    let first = answer["metadata-location"]
        .as_str()
        .ok_or("no metadata location")?
        .to_owned();
    let on_disk = |address: &str| -> Result<serde_json::Value, Box<dyn Error>> {
        let path = address.strip_prefix("file://").ok_or("a file address")?;
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    };
    assert_eq!(on_disk(&first)?, answer["metadata"]);

    let commit = serde_json::json!({"requirements": [],
        "updates": [{"action": "set-properties", "updates": {"k": "v"}}]});
    let (status, _, body) = call(
        public,
        "POST",
        &format!("{tables}/t"),
        &bearer,
        &commit.to_string(),
    )
    .await?;
    assert_eq!(status, 200, "{body}");
    let answer: serde_json::Value = serde_json::from_str(&body)?;
    let second = answer["metadata-location"].as_str().ok_or("no location")?;
    assert_ne!(second, first);
    assert!(
        second.starts_with(&format!("{location}/metadata/")),
        "{second}"
    );
    assert_eq!(on_disk(second)?, answer["metadata"]);
    assert_eq!(answer["metadata"]["properties"]["k"], "v");
    let (status, _, body) = call(public, "GET", &format!("{tables}/t"), &bearer, "").await?;
    assert_eq!(status, 200, "{body}");
    let loaded: serde_json::Value = serde_json::from_str(&body)?;
    assert_eq!(loaded["metadata-location"].as_str(), Some(second));
    running.stop().await?;

    // A root that is a symbolic link stops the start before any bind.
    let link = base.join("link");
    std::os::unix::fs::symlink(&folder, &link)?;
    let mut linked = config(&db)?;
    linked.storage_root = Some(StorageRoot::parse(&format!("file://{}", link.display()))?);
    let refused = start(&linked).await;
    assert!(
        matches!(&refused, Err(ServeError::Config(e)) if e.contains("symbolic link")),
        "{refused:?}"
    );
    std::fs::remove_dir_all(&base)?;
    Ok(())
}

/// A Parquet-shaped file: magic, `body`, a `FileMetaData` footer (version 1, `num_rows` `rows`), its length,
/// magic (the bundle reads only the footer's row count).
fn parquet(rows: u8, body: &[u8]) -> Vec<u8> {
    // field 1 i32 = 1; field 3 i64 = rows (zigzag, one byte below 64); stop.
    let footer = [0x15, 0x02, 0x26, rows << 1, 0x00];
    let mut out = b"PAR1".to_vec();
    out.extend_from_slice(body);
    out.extend_from_slice(&footer);
    out.extend_from_slice(&5_u32.to_le_bytes());
    out.extend_from_slice(b"PAR1");
    out
}

/// The sample bundle is mounted with the storage root (J6-E2): a click installs catalog `samples` from
/// `KRISHIV_SAMPLES_DIR`, `loadTable samples.tpch.nation` names a snapshot over the copied file, which is on disk
/// under the table's managed folder. A bundle without a root, or a broken bundle, stops the start.
#[tokio::test]
async fn the_samples_install_copies_the_bundle_into_the_managed_folder() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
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
    let ws = made
        .workspace_id
        .ok_or("setup makes the default workspace")?;
    made.tx.commit().await?;
    let mut tx = db.store.organization(org).await?;
    let created = token::create(
        &mut tx,
        org,
        &NewRow {
            kind: TokenKind::Personal,
            principal_id: person,
            name: "write",
            scope: TokenScope::Write,
            expiry: Expiry::Longest,
            workspaces: &[],
        },
    )
    .await?
    .map_err(|r| format!("the token is made: {r:?}"))?;
    tx.commit().await?;
    let bearer = format!("Authorization: Bearer {}\r\n", created.text.expose());

    // The bundle: one three-row file per table.
    let base = std::env::temp_dir().join(format!("krishiv-samples-{}", Uuid::new_v4()));
    let bundle = base.join("bundle");
    for table in tpch::TABLES {
        std::fs::create_dir_all(bundle.join(table.name))?;
        std::fs::write(
            bundle.join(table.name).join("part-0.parquet"),
            parquet(3, table.name.as_bytes()),
        )?;
    }
    let root = StorageRoot::parse(&format!("file://{}", base.join("lake").display()))?;
    let mut with_bundle = config(&db)?;
    with_bundle.storage_root = Some(root.clone());
    with_bundle.samples_dir = Some(bundle.clone());
    let running = run(start(&with_bundle).await?)?;
    let public = running.public;

    let install = format!("/api/v1/w/{}/samples:install", WorkspaceId::from_uuid(ws));
    let headers = format!("{bearer}Idempotency-Key: k1\r\n");
    let (status, _, body) = call(public, "POST", &install, &headers, "").await?;
    assert_eq!(status, 202, "{body}");
    let ended = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let mut tx = db.store.workspace(org, ws).await?;
            let row: (String, Option<String>, Option<Uuid>) = sqlx::query_as(
                "SELECT state, error_class, catalog_id FROM sample_installs WHERE workspace_id = $1",
            )
            .bind(ws)
            .fetch_one(&mut *tx)
            .await?;
            tx.rollback().await?;
            if row.0 != "installing" {
                return Ok::<_, Box<dyn Error>>(row);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await??;
    let (state, class, catalog) = ended;
    // What stopped a failed install is on its operation only.
    let mut tx = db.store.workspace(org, ws).await?;
    let cause: Vec<String> = sqlx::query_scalar(
        "SELECT error::text FROM operations \
             WHERE org_id = $1 AND workspace_id = $2 AND error IS NOT NULL",
    )
    .bind(org)
    .bind(ws)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(
        (state.as_str(), class),
        ("installed", None),
        "stopped by {cause:?}"
    );
    let catalog = catalog.ok_or("the row names its catalog")?;

    let nation = format!("{ICEBERG_ROOT}/v1/{ws}.{catalog}/namespaces/tpch/tables/nation");
    let (status, _, body) = call(public, "GET", &nation, &bearer, "").await?;
    assert_eq!(status, 200, "{body}");
    let loaded: serde_json::Value = serde_json::from_str(&body)?;
    let location = loaded["metadata"]["location"]
        .as_str()
        .ok_or("no location")?;
    let under = format!("{}o/{org}/w/{ws}/c/{catalog}/t/", root.url());
    assert!(location.starts_with(&under), "{location} under {under}");
    assert!(
        loaded["metadata"]["current-snapshot-id"].as_i64().is_some(),
        "{body}"
    );
    let copied = format!("{location}/data/part-0.parquet");
    let path = copied.strip_prefix("file://").ok_or("a file address")?;
    assert_eq!(std::fs::read(path)?, parquet(3, b"nation"));
    running.stop().await?;

    // A bundle needs managed storage, and a bundle missing a table stops the start.
    let mut no_root = config(&db)?;
    no_root.samples_dir = Some(bundle.clone());
    let refused = start(&no_root).await;
    assert!(
        matches!(&refused, Err(ServeError::Config(e)) if e.contains("KRISHIV_STORAGE_ROOT")),
        "{refused:?}"
    );
    std::fs::remove_dir_all(bundle.join("region"))?;
    let refused = start(&with_bundle).await;
    assert!(
        matches!(&refused, Err(ServeError::Config(e)) if e.contains("KRISHIV_SAMPLES_DIR")),
        "{refused:?}"
    );
    std::fs::remove_dir_all(&base)?;
    Ok(())
}

/// A path template with each `{parameter}` filled with a value.
fn fill(template: &str) -> String {
    let mut path = String::new();
    let mut rest = template;
    while let Some((before, after)) = rest.split_once('{') {
        path.push_str(before);
        rest = after.split_once('}').map_or("", |(_, tail)| tail);
        path.push_str("00000000-0000-4000-8000-000000000001");
    }
    path.push_str(rest);
    path
}

#[tokio::test]
async fn a_schema_this_release_may_not_run_on_stops_the_start() -> TestResult {
    let db = TestDb::new().await?;
    // TA6.9: release N serves on the schema of N+1.
    set_compat(&db, minor_after(RELEASE, 1), RELEASE).await?;
    let started = start(&config(&db)?).await?;
    drop(started);

    let held = std::net::TcpListener::bind("127.0.0.1:0")?;
    let mut config = config(&db)?;
    config.ops = held.local_addr()?;
    // Neither on the schema of N+2, nor on one whose oldest release is after N.
    for (schema, oldest) in [
        (minor_after(RELEASE, 2), RELEASE),
        (minor_after(RELEASE, 1), minor_after(RELEASE, 1)),
    ] {
        set_compat(&db, schema, oldest).await?;
        match start(&config).await {
            Err(e @ ServeError::Schema { .. }) => {
                let text = e.to_string();
                assert!(
                    text.contains(&RELEASE.to_string()) && text.contains(&schema.to_string()),
                    "{text}"
                );
            }
            Err(other) => {
                return Err(format!("{schema}/{oldest}: not a schema refusal: {other}").into());
            }
            Ok(_) => return Err(format!("{schema}/{oldest}: started").into()),
        }
    }
    Ok(())
}

/// Keys of names written under another fold cannot be compared with this release's: it does not start.
#[tokio::test]
async fn another_fold_version_stops_the_start() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    for change in [
        "UPDATE install_settings SET value = '999' WHERE key = 'catalog.fold_version'",
        "DELETE FROM install_settings WHERE key = 'catalog.fold_version'",
    ] {
        let done = sqlx::query(change).execute(&mut admin).await?;
        assert_eq!(done.rows_affected(), 1, "{change}");
        match start(&config(&db)?).await {
            Err(ServeError::Names(_)) => {}
            Err(other) => return Err(format!("{change}: not a fold refusal: {other}").into()),
            Ok(_) => return Err(format!("{change}: started").into()),
        }
    }
    Ok(())
}

#[tokio::test]
async fn readyz_follows_the_compatibility_row() -> TestResult {
    let db = TestDb::new().await?;
    let running = run(start(&config(&db)?).await?)?;
    let ops = running.ops;
    assert_eq!(readyz_until(ops, |s| s == Some(200)).await, Some(200));

    // A read that does not finish within the probe's limit: the row's table locked by another session.
    let mut locker = db.connect_admin().await?;
    let mut tx = locker.begin().await?;
    tx.execute("LOCK TABLE public.schema_compat IN ACCESS EXCLUSIVE MODE")
        .await?;
    assert_eq!(readyz(ops).await, Some(503));
    // The read is bounded on the server too (`lock_timeout` 1.5 s, serve's `PROBE_STATEMENT_TIMEOUT`): within
    // that limit of the probes' answers, none of their connections still waits on the lock, which is still held
    // (without it the pool would empty under a few probes). Not at the answer itself: under load a probe's
    // statement can start late enough that the client's 2 s limit answers first, while the server's 1.5 s still
    // runs.
    let probes: Vec<_> = (0..4).map(|_| tokio::spawn(readyz(ops))).collect();
    for probe in probes {
        assert_eq!(probe.await?, Some(503));
    }
    let answered = tokio::time::Instant::now();
    let mut watcher = db.connect_admin().await?;
    let waiting = loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND usename = $1 AND wait_event_type = 'Lock'",
        )
        .bind(Role::CrossOrg.name())
        .fetch_one(&mut watcher)
        .await?;
        // The server's limit and a margin for its cancel to show in `pg_stat_activity`.
        if waiting == 0 || answered.elapsed() > Duration::from_millis(2_500) {
            break waiting;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(waiting, 0, "probe connections still wait on the lock");
    tx.rollback().await?;
    assert_eq!(readyz_until(ops, |s| s == Some(200)).await, Some(200));

    // A read that fails: the row's table is not readable by the probe's role.
    let mut admin = db.connect_admin().await?;
    revoke_compat(&mut admin, true).await?;
    assert_eq!(readyz(ops).await, Some(503));
    revoke_compat(&mut admin, false).await?;
    assert_eq!(readyz_until(ops, |s| s == Some(200)).await, Some(200));

    // No row at all: a schema that says nothing of itself is not one to serve on.
    let (schema, oldest): (String, String) =
        sqlx::query_as("DELETE FROM public.schema_compat RETURNING schema_release, oldest_release")
            .fetch_one(&mut admin)
            .await?;
    assert_eq!(readyz(ops).await, Some(503));
    sqlx::query(
        "INSERT INTO public.schema_compat (schema_release, oldest_release) VALUES ($1, $2)",
    )
    .bind(schema)
    .bind(oldest)
    .execute(&mut admin)
    .await?;
    assert_eq!(readyz_until(ops, |s| s == Some(200)).await, Some(200));

    // A row that refuses this release (a newer release migrated the schema on).
    set_compat(&db, minor_after(RELEASE, 2), RELEASE).await?;
    assert_eq!(readyz(ops).await, Some(503));

    running.stop().await
}

async fn revoke_compat(admin: &mut PgConnection, revoke: bool) -> TestResult {
    // The probe reads on the cross-organization role.
    assert_eq!(Role::CrossOrg.name(), "krishiv_platform_xorg");
    let statement = if revoke {
        "REVOKE SELECT ON public.schema_compat FROM krishiv_platform_xorg"
    } else {
        "GRANT SELECT ON public.schema_compat TO krishiv_platform_xorg"
    };
    admin.execute(statement).await?;
    Ok(())
}

/// A piece of housekeeping work whose step says it began, then waits to be let go.
struct Blocking {
    began: mpsc::UnboundedSender<()>,
    release: Arc<Notify>,
}

impl Work for Blocking {
    fn name(&self) -> &'static str {
        "test.blocking"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn run<'a>(
        &'a self,
        _tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            let _ = self.began.send(());
            self.release.notified().await;
            Ok(Step::Done)
        })
    }
}

#[tokio::test]
async fn a_shutdown_during_a_blocked_pass_stops_the_accept_at_once() -> TestResult {
    let db = TestDb::new().await?;
    let (began, mut begun) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let started = start(&config(&db)?).await?.with_work(Arc::new(Blocking {
        began,
        release: Arc::clone(&release),
    }));
    let running = run(started)?;
    let (ops, public) = (running.ops, running.public);
    tokio::time::timeout(Duration::from_secs(60), begun.recv())
        .await?
        .ok_or("the blocking work never ran")?;
    assert_eq!(readyz_until(ops, |s| s == Some(200)).await, Some(200));

    let _ = running.stop.send(());
    // The pass is still blocked, yet the process is no longer ready and the public accept has stopped.
    assert_ne!(readyz_until(ops, |s| s != Some(200)).await, Some(200));
    assert!(refuses(public).await, "public still accepting");
    assert!(!running.task.is_finished(), "run ended before its pass");

    release.notify_one();
    tokio::time::timeout(Duration::from_secs(30), running.task).await???;
    assert!(refuses(ops).await, "ops still listening");
    Ok(())
}

/// A piece of housekeeping work that panics.
struct Panicking;

impl Work for Panicking {
    fn name(&self) -> &'static str {
        "test.panicking"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    #[expect(clippy::panic, reason = "the panic is what the test is about")]
    fn run<'a>(
        &'a self,
        _tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async { panic!("the work panics") })
    }
}

/// A housekeeping loop that dies does not leave a process that serves without it: `run` closes both listeners
/// and returns the error, with nobody asking it to stop.
#[tokio::test]
async fn a_panic_of_a_housekeeping_work_ends_the_process_with_an_error() -> TestResult {
    let db = TestDb::new().await?;
    let started = start(&config(&db)?).await?.with_work(Arc::new(Panicking));
    let running = run(started)?;
    let ended = tokio::time::timeout(Duration::from_secs(60), running.task).await??;
    assert!(
        matches!(&ended, Err(ServeError::Serve(e)) if e.to_string().contains("panic")),
        "{ended:?}"
    );
    assert!(refuses(running.public).await, "public still listening");
    assert!(refuses(running.ops).await, "ops still listening");
    Ok(())
}

/// A scrape answers when the start queue cannot be read, without that queue's two metrics: a zero would read as
/// an empty queue.
#[tokio::test]
async fn metrics_leave_out_the_start_queue_they_cannot_read() -> TestResult {
    const QUEUE: [&str; 2] = [
        "\nkrishiv_platform_admission_start_slots ",
        "\nkrishiv_platform_admission_starts_queued ",
    ];
    // The scrape reads on the cross-organization role.
    assert_eq!(Role::CrossOrg.name(), "krishiv_platform_xorg");
    let db = TestDb::new().await?;
    let running = run(start(&config(&db)?).await?)?;
    let mut admin = db.connect_admin().await?;
    for (change, shown) in [
        (
            "REVOKE EXECUTE ON FUNCTION compute_start_counts(timestamptz) FROM krishiv_platform_xorg",
            false,
        ),
        (
            "GRANT EXECUTE ON FUNCTION compute_start_counts(timestamptz) TO krishiv_platform_xorg",
            true,
        ),
    ] {
        admin.execute(change).await?;
        let (status, body) = get(running.ops, "/metrics").await?;
        assert_eq!(status, 200, "{change}: {body}");
        for name in QUEUE {
            assert_eq!(body.contains(name), shown, "{change}: {name} in {body}");
        }
    }
    running.stop().await
}

/// An install a stopped process left `installing` has nobody to finish it: the next start fails it and its
/// operation, so the page offers a retry.
#[tokio::test]
async fn a_start_fails_the_sample_install_a_stopped_process_left() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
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
    let ws = made
        .workspace_id
        .ok_or("setup makes the default workspace")?;
    made.tx.commit().await?;

    let mut tx = db.store.workspace(org, ws).await?;
    let left = operation::create(
        &mut tx,
        org,
        Scope::Workspace(ws),
        "sample.install",
        ResourceRef::of(WorkspaceId::from_uuid(ws)),
        person,
    )
    .await?;
    operation::start(&mut tx, Scope::Workspace(ws), left.id).await?;
    record::claim(&mut tx, org, ws, left.id.as_uuid(), person).await?;
    tx.commit().await?;

    let running = run(start(&config(&db)?).await?)?;
    let mut tx = db.store.workspace(org, ws).await?;
    let ended: (String, Option<String>, String) = sqlx::query_as(
        "SELECT i.state, i.error_class, o.state FROM sample_installs i \
         JOIN operations o ON o.id = i.operation_id WHERE i.workspace_id = $1",
    )
    .bind(ws)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(
        ended,
        (
            "failed".to_owned(),
            Some(record::FAILED_CLASS.to_owned()),
            "failed".to_owned()
        )
    );
    running.stop().await
}

#[tokio::test]
async fn readyz_is_503_while_the_public_listener_drains() -> TestResult {
    let db = TestDb::new().await?;
    let running = run(start(&config(&db)?).await?)?;
    let (ops, public) = (running.ops, running.public);
    assert_eq!(readyz_until(ops, |s| s == Some(200)).await, Some(200));

    // The purge of the trash is one of the process's own works.
    let mut tx = db.store.cross_organization().await?;
    let purge: i64 =
        sqlx::query_scalar("SELECT count(*) FROM queue_tasks WHERE name = 'catalog.trash_purge'")
            .fetch_one(&mut *tx)
            .await?;
    tx.rollback().await?;
    assert_eq!(purge, 1);

    // A request half sent: its connection is open and has been read from when shutdown begins. At graceful
    // shutdown hyper closes a connection on which nothing was read yet (`Dispatcher::disable_keep_alive`,
    // `has_initial_read_write_state`) and drains one mid-request. axum spawns a connection's task at accept, in
    // the kernel's queue order, so on this test's current-thread runtime (`#[tokio::test]`'s default flavor; keep
    // it: on a multi-thread runtime the order is likely, not certain) the first connection's task is queued
    // before the second's and reads the half request, already in the socket, on its first poll, before the
    // second connection is answered. That answer is the proof, without a clock. (A request answered on the same
    // keep-alive connection would leave it idle, closed at shutdown.)
    let mut half = TcpStream::connect(public).await?;
    half.write_all(b"GET /api/v1/version HTTP/1.1\r\nHost: localhost\r\n")
        .await?;
    let (status, body) = get(public, "/api/v1/version").await?;
    assert_eq!(status, 200, "{body}");

    let _ = running.stop.send(());
    assert_eq!(readyz_until(ops, |s| s == Some(503)).await, Some(503));
    assert!(refuses(public).await, "public still accepting");
    assert_eq!(readyz(ops).await, Some(503), "ops stopped before the drain");

    half.write_all(b"Connection: close\r\n\r\n").await?;
    let (status, body) = read_answer(half).await?;
    assert_eq!(status, 200, "{body}");
    tokio::time::timeout(Duration::from_secs(30), running.task).await???;
    assert!(refuses(ops).await, "ops still listening");
    Ok(())
}

#[tokio::test]
async fn no_debug_output_carries_a_password() -> TestResult {
    let db = TestDb::new().await?;
    // The options themselves print it: the check below would see a leak.
    assert!(format!("{:?}", db.options(Role::Housekeeping)).contains(PASSWORD));
    let config = config(&db)?;
    assert!(!format!("{config:?}").contains(PASSWORD), "{config:?}");
    let started = start(&config).await?;
    let text = format!("{started:?}");
    assert!(!text.contains(PASSWORD), "{text}");
    assert!(text.contains("Started"), "{text}");
    Ok(())
}

/// The rows of `install_audit_records` naming the install authority: action, outcome, object id, fingerprint.
async fn authority_rows(
    db: &TestDb,
) -> Result<Vec<(String, String, Option<String>, Option<String>)>, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    Ok(sqlx::query_as(
        "SELECT action, outcome, object_id, details->>'root_sha256' FROM install_audit_records \
         WHERE object_kind = 'install_authority' ORDER BY at, id",
    )
    .fetch_all(&mut admin)
    .await?)
}

/// The fingerprint `install_settings` keeps for the install authority.
async fn kept_fingerprint(db: &TestDb) -> Result<Option<String>, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    Ok(sqlx::query_scalar(
        "SELECT value FROM install_settings WHERE key = 'install_authority.root_sha256'",
    )
    .fetch_optional(&mut admin)
    .await?)
}

fn authority_base() -> Result<std::path::PathBuf, std::io::Error> {
    let base = std::env::temp_dir().join(format!("platformd-authority-{}", Uuid::new_v4()));
    std::fs::create_dir(&base)?;
    Ok(base)
}

/// Every listener holds a connection of the cross-organization pool for the life of the process. A pool that they fill
/// leaves none for the loops' transactions, and no loop works again.
#[tokio::test]
async fn every_loop_on_leaves_free_connections_in_the_cross_organization_pool() -> TestResult {
    use krishiv_platform_computes::backend::EngineArtifact;
    use krishiv_platform_computes::local::LocalConfig;
    use platformd::compute_loop::{Computes, LocalComputes};
    use platformd::compute_specs::MemberEngine;

    /// The operations, the housekeeping, the relay, the computes, the copy worker, the router table, the webhook
    /// sender and the job scheduler's two.
    const LISTENERS: usize = 9;
    /// What stays for the loops' transactions.
    const FREE: usize = 8;

    let db = TestDb::new().await?;
    let base = authority_base()?;
    let volumes = base.join("volumes");
    // The storage root is refused when other users can reach it.
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&volumes)?;
    let mut config = config(&db)?;
    config.authority_dir = Some(base.join("authority"));
    config.storage_root = Some(StorageRoot::parse(&format!(
        "file://{}",
        volumes.display()
    ))?);
    config.router = Some(RouterSettings {
        domain: "krishiv.test".to_owned(),
        socket_uid: None,
    });
    // The webhook sender runs with a root key.
    let root_key = base.join("root.key");
    krishiv_platform_secrets::file_root::create_root_key_file(&root_key)?;
    config.root_key = Some(platformd::root_key::RootKeyFiles {
        current: root_key,
        old: Vec::new(),
    });
    // No compute exists, so the engine is never started.
    config.computes = Some(Computes::Local(LocalComputes {
        engine: MemberEngine {
            artifact: EngineArtifact::Binary("/bin/false".into()),
            version: "0.3.1".into(),
            member_id: false,
            catalogs: false,
            access_check: false,
            statements: false,
            pipelines: false,
            metric_views: false,
        },
        local: LocalConfig {
            root: base.join("computes"),
            ports: 21_420..=21_421,
            host: "127.0.0.1".parse()?,
            advertised_host: None,
            cgroup: None,
            local_users: None,
            log_writer: None,
        },
    }));
    let args = parse_args(["--print-link".to_owned()])?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    init::run(&db.store, &args, CONSOLE_URL, &mut stdout, &mut stderr).await?;
    let running = run(start(&config).await?)?;

    let mut admin = db.connect_admin().await?;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut settled = false;
    let listening = loop {
        // An idle connection shows its last statement, and a listener sends none after its `LISTEN`.
        let seen: Vec<String> = sqlx::query_scalar(
            "SELECT query FROM pg_stat_activity WHERE datname = current_database() AND query LIKE 'LISTEN %' \
             ORDER BY query",
        )
        .fetch_all(&mut admin)
        .await?;
        // Read once more after a second, for a listener that opens after the known ones.
        if seen.len() >= LISTENERS && settled {
            break seen;
        }
        settled = seen.len() >= LISTENERS;
        assert!(
            std::time::Instant::now() < deadline,
            "only these listen: {seen:?}"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    assert!(
        listening.len() + FREE <= usize::try_from(XORG_CONNECTIONS)?,
        "{} of {XORG_CONNECTIONS} connections are held for good: {listening:?}",
        listening.len()
    );
    running.stop().await?;
    std::fs::remove_dir_all(&base)?;
    Ok(())
}

#[tokio::test]
async fn a_serve_started_before_init_makes_the_authority_at_its_first_use_after() -> TestResult {
    let db = TestDb::new().await?;
    let base = authority_base()?;
    let dir = base.join("authority");
    let mut config = config(&db)?;
    config.authority_dir = Some(dir.clone());

    // Before `init` there is no install to name: no authority, no certificate, no record.
    let started = start(&config).await?;
    assert!(started.statements_certificate().await?.is_none());
    assert!(!dir.exists());
    assert!(authority_rows(&db).await?.is_empty());

    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    tx.commit().await?;

    // The same process, no restart: the first use after `init` makes it, with one record.
    let certificate = started
        .statements_certificate()
        .await?
        .ok_or("no program certificate after init")?;
    let issued = certificate.current(std::time::SystemTime::now())?;
    assert!(issued.chain_pem.contains("BEGIN CERTIFICATE"));
    let again = started.statements_certificate().await?.ok_or("kept")?;
    assert!(std::sync::Arc::ptr_eq(&certificate, &again));
    let fingerprint = certificate.authority().root_sha256()?;
    assert_eq!(
        authority_rows(&db).await?,
        vec![(
            "install_authority.create".to_owned(),
            "allowed".to_owned(),
            Some(identity.org_id.to_string()),
            Some(fingerprint),
        )]
    );
    drop(started);
    std::fs::remove_dir_all(&base)?;
    Ok(())
}

#[tokio::test]
async fn the_install_authority_is_recorded_once_and_never_made_twice() -> TestResult {
    use krishiv_platform_identity::authority::Authority;
    let db = TestDb::new().await?;
    let base = authority_base()?;
    let dir = base.join("authority");
    let mut config = config(&db)?;
    config.authority_dir = Some(dir.clone());
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    tx.commit().await?;
    let install = identity.org_id.to_string();

    // A start that made the file and lost its record write: the next start writes the record.
    let now = std::time::SystemTime::now();
    let (made, _) = Authority::load_or_create(&dir, &install, now)?;
    let started = start(&config).await?;
    let certificate = started.statements_certificate().await?.ok_or("none")?;
    assert_eq!(certificate.authority().root_pem(), made.root_pem());
    drop(started);
    let created = (
        "install_authority.create".to_owned(),
        "allowed".to_owned(),
        Some(install.clone()),
        Some(made.root_sha256()?),
    );
    assert_eq!(authority_rows(&db).await?, vec![created.clone()]);

    // The next start reads the same authority: no new file, no second record.
    let file = dir.join("keys.json");
    let kept = std::fs::read(&file)?;
    let started = start(&config).await?;
    assert!(started.statements_certificate().await?.is_some());
    drop(started);
    assert_eq!(std::fs::read(&file)?, kept);
    assert_eq!(authority_rows(&db).await?, vec![created.clone()]);

    // The file is gone (a new path, a volume not mounted): refused, and nothing is made.
    std::fs::remove_file(&file)?;
    let refused = start(&config).await;
    assert!(
        refused
            .as_ref()
            .err()
            .is_some_and(|e| e.to_string().starts_with("install_authority_missing")),
        "{refused:?}"
    );
    assert!(!file.exists());

    // Another authority in its place: refused.
    let other = base.join("other");
    let _ = Authority::load_or_create(&other, &install, now)?;
    std::fs::copy(other.join("keys.json"), &file)?;
    let refused = start(&config).await;
    assert!(
        matches!(refused, Err(ServeError::AuthorityMismatch { .. })),
        "{refused:?}"
    );
    assert!(
        refused
            .err()
            .is_some_and(|e| e.to_string().starts_with("install_authority_mismatch")),
    );

    // An authority that does not read stops the start; it is never replaced.
    std::fs::write(&file, b"not json")?;
    let refused = start(&config).await;
    assert!(
        refused
            .err()
            .is_some_and(|e| e.to_string().starts_with("install_authority_unreadable")),
    );
    assert_eq!(std::fs::read(&file)?, b"not json");
    assert_eq!(authority_rows(&db).await?, vec![created]);
    std::fs::remove_dir_all(&base)?;
    Ok(())
}

/// Issuing certificates signed while the clock was ahead are not valid yet: `serve` starts with them and signs them
/// again as it begins to serve, though the hourly work's row says the last run was just now.
#[tokio::test]
async fn serve_starts_with_issuers_that_are_not_valid_yet_and_renews_them() -> TestResult {
    use krishiv_platform_identity::authority::{Authority, ISSUER_LIFE, LOCK_WAIT};
    let db = TestDb::new().await?;
    let base = authority_base()?;
    let dir = base.join("authority");
    let mut config = config(&db)?;
    config.authority_dir = Some(dir.clone());
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    tx.commit().await?;
    let install = identity.org_id.to_string();
    // An authority made yesterday and recorded, then renewed by a clock a year ahead, which also set the work's next
    // hour.
    let now = std::time::SystemTime::now();
    let yesterday = now - std::time::Duration::from_secs(24 * 3600);
    let (made, _) = Authority::load_or_create(&dir, &install, yesterday)?;
    let root = made.root_sha256()?;
    drop(start(&config).await?);
    let (_early, did) = Authority::renew(&dir, &install, &root, now + ISSUER_LIFE, LOCK_WAIT)?;
    assert!(did.is_some());
    assert!(Authority::open(&dir, &install, now).is_err());
    let mut admin = db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO queue_tasks (name, period_us, due_at) \
         VALUES ('install_authority.renewal', 3600000000, now() + interval '1 year')",
    )
    .execute(&mut admin)
    .await?;

    let started = start(&config).await?;
    let renewed = async {
        for _ in 0..400 {
            if Authority::open(&dir, &install, std::time::SystemTime::now()).is_ok() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    };
    started.run(renewed).await?;
    let read = Authority::open(&dir, &install, std::time::SystemTime::now())?;
    assert!(read.is_renewed());
    assert_eq!(read.root_sha256()?, root);
    std::fs::remove_dir_all(&base)?;
    Ok(())
}

/// Two starts with different directories: the one that sets the fingerprint second (its insert waits on the
/// first's uncommitted row) rolls back its record and stops with `install_authority_mismatch`; the kept fingerprint
/// is the first's, and the file the second made stays where it was made.
#[tokio::test]
async fn a_start_that_loses_the_fingerprint_writes_nothing() -> TestResult {
    use krishiv_platform_identity::authority::Authority;
    let db = TestDb::new().await?;
    let base = authority_base()?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    tx.commit().await?;
    let install = identity.org_id.to_string();
    let (first, _) =
        Authority::load_or_create(&base.join("first"), &install, std::time::SystemTime::now())?;
    let first = first.root_sha256()?;

    // The first start's fingerprint, not committed yet: the second start reads none and makes its own file.
    let mut admin = db.connect_admin().await?;
    let mut held = admin.begin().await?;
    sqlx::query(
        "INSERT INTO install_settings (key, value, set_by) VALUES ('install_authority.root_sha256', $1, 'test')",
    )
    .bind(&first)
    .execute(&mut *held)
    .await?;
    let dir = base.join("second");
    let mut config = config(&db)?;
    config.authority_dir = Some(dir.clone());
    let mut watch = db.connect_admin().await?;
    let commit = async {
        // Commit only once the second start waits on the row.
        for _ in 0..600 {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                 AND wait_event_type = 'Lock' AND query LIKE '%install_authority_fingerprint_set%'",
            )
            .fetch_one(&mut watch)
            .await?;
            if waiting > 0 {
                return held.commit().await.map_err(Box::<dyn Error>::from);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err("the second start never waited on the fingerprint".into())
    };
    let (refused, committed) = tokio::join!(start(&config), commit);
    committed?;
    assert!(
        matches!(refused, Err(ServeError::AuthorityMismatch { .. })),
        "{refused:?}"
    );
    assert!(dir.join("keys.json").exists());
    assert_eq!(kept_fingerprint(&db).await?, Some(first));
    assert!(
        authority_rows(&db).await?.is_empty(),
        "the losing record is rolled back"
    );
    std::fs::remove_dir_all(&base)?;
    Ok(())
}

#[tokio::test]
async fn the_kept_fingerprint_outlives_the_audit_record() -> TestResult {
    use krishiv_platform_identity::authority::Authority;
    let db = TestDb::new().await?;
    let base = authority_base()?;
    let dir = base.join("authority");
    let mut config = config(&db)?;
    config.authority_dir = Some(dir.clone());
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    tx.commit().await?;
    let install = identity.org_id.to_string();

    let started = start(&config).await?;
    let certificate = started.statements_certificate().await?.ok_or("none")?;
    let fingerprint = certificate.authority().root_sha256()?;
    drop(started);
    assert_eq!(kept_fingerprint(&db).await?, Some(fingerprint.clone()));

    // Retention dropped the record, and the file is gone: still refused, nothing made, no record written.
    let mut admin = db.connect_admin().await?;
    sqlx::query("DELETE FROM install_audit_records WHERE object_kind = 'install_authority'")
        .execute(&mut admin)
        .await?;
    let file = dir.join("keys.json");
    std::fs::remove_file(&file)?;
    let refused = start(&config).await;
    assert!(
        refused
            .as_ref()
            .err()
            .is_some_and(|e| e.to_string().starts_with("install_authority_missing")),
        "{refused:?}"
    );
    assert!(!file.exists());
    assert!(authority_rows(&db).await?.is_empty());

    // Another authority in its place: refused, and the kept fingerprint is not changed.
    let other = base.join("other");
    let (_, _) = Authority::load_or_create(&other, &install, std::time::SystemTime::now())?;
    std::fs::copy(other.join("keys.json"), &file)?;
    let refused = start(&config).await;
    assert!(
        matches!(refused, Err(ServeError::AuthorityMismatch { .. })),
        "{refused:?}"
    );
    assert_eq!(kept_fingerprint(&db).await?, Some(fingerprint));

    // The application role cannot set it but through the function, which never changes it.
    let mut app = db.connect(Role::App).await?;
    let denied = sqlx::query(
        "UPDATE install_settings SET value = 'x' WHERE key = 'install_authority.root_sha256'",
    )
    .execute(&mut app)
    .await
    .err()
    .ok_or("the app role changed the fingerprint")?;
    assert_eq!(
        denied.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("42501")
    );
    let other_fp = "0".repeat(64);
    let kept: String = sqlx::query_scalar("SELECT install_authority_fingerprint_set($1)")
        .bind(&other_fp)
        .fetch_one(&mut app)
        .await?;
    assert_ne!(kept, other_fp);
    std::fs::remove_dir_all(&base)?;
    Ok(())
}

#[tokio::test]
async fn a_record_without_a_fingerprint_gets_one_at_the_next_start() -> TestResult {
    use krishiv_platform_identity::authority::Authority;
    let db = TestDb::new().await?;
    let base = authority_base()?;
    let dir = base.join("authority");
    let mut config = config(&db)?;
    config.authority_dir = Some(dir.clone());
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
    tx.commit().await?;
    let install = identity.org_id.to_string();
    let (made, _) = Authority::load_or_create(&dir, &install, std::time::SystemTime::now())?;

    // A record as an earlier build wrote it: no fingerprint, none kept.
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        "install_authority.create",
        RecordOutcome::Allowed,
    );
    record.object = Some(AuditObject {
        kind: "install_authority",
        id: Some(&install),
        name: None,
    });
    db.store.record_install_event(&record).await?;
    assert_eq!(kept_fingerprint(&db).await?, None);

    let started = start(&config).await?;
    assert!(started.statements_certificate().await?.is_some());
    drop(started);
    let fingerprint = made.root_sha256()?;
    assert_eq!(kept_fingerprint(&db).await?, Some(fingerprint.clone()));
    let rows = authority_rows(&db).await?;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1].3, Some(fingerprint));
    std::fs::remove_dir_all(&base)?;
    Ok(())
}

/// The compute routes are mounted (CM-T11) over the role decision: the workspace admin creates a compute with the
/// install's rules and owns it; a member without a role sees another's compute with `USE` only, still holds all
/// three on its own, and a caller outside the workspace is refused by the route's gate.
#[tokio::test]
async fn the_compute_routes_decide_by_role_and_owner() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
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
    let ws = made
        .workspace_id
        .ok_or("setup makes the default workspace")?;
    made.tx.commit().await?;
    let mut tx = db.store.organization(org).await?;
    let created = token::create(
        &mut tx,
        org,
        &NewRow {
            kind: TokenKind::Personal,
            principal_id: person,
            name: "computes",
            scope: TokenScope::Write,
            expiry: Expiry::Longest,
            workspaces: &[],
        },
    )
    .await?
    .map_err(|r| format!("the token is made: {r:?}"))?;
    tx.commit().await?;
    let bearer = format!("Authorization: Bearer {}\r\n", created.text.expose());

    let running = run(start(&config(&db)?).await?)?;
    let public = running.public;
    let base = format!("/api/v1/w/{}/computes", WorkspaceId::from_uuid(ws));
    let rights = |body: &str| -> Result<serde_json::Value, Box<dyn Error>> {
        let answer: serde_json::Value = serde_json::from_str(body)?;
        Ok(answer["privileges"].clone())
    };
    // `GET {base}` decides each row through `RoleComputes::privileges_of` (Fable 503492069, finding 1): each item's
    // name and rights, in the list's order (by name).
    let listed = |body: &str| -> Result<Vec<(String, serde_json::Value)>, Box<dyn Error>> {
        let answer: serde_json::Value = serde_json::from_str(body)?;
        Ok(answer["items"]
            .as_array()
            .ok_or("items")?
            .iter()
            .map(|c| {
                (
                    c["name"].as_str().unwrap_or("").to_owned(),
                    c["privileges"].clone(),
                )
            })
            .collect())
    };
    let all = serde_json::json!(["USE", "RUN", "MANAGE"]);

    // The workspace admin creates two computes: written with the install's rules, owned by their creator.
    for name in ["etl", "bi"] {
        let (status, _, body) = call(
            public,
            "POST",
            &base,
            &format!("{bearer}Idempotency-Key: create-{name}\r\n"),
            &format!(r#"{{"name":"{name}","size":"XS"}}"#),
        )
        .await?;
        assert_eq!(status, 201, "{body}");
        let answer: serde_json::Value = serde_json::from_str(&body)?;
        assert_eq!(answer["backend"], "local", "{body}");
        assert_eq!(answer["spark_version"], "4.3", "{body}");
        assert_eq!(
            answer["privileges"],
            serde_json::json!(["USE", "RUN", "MANAGE"]),
            "{body}"
        );
    }
    let (status, body) = request_with(public, "GET", &format!("{base}/etl"), &bearer).await?;
    assert_eq!(status, 200, "{body}");
    let (status, body) = request_with(public, "GET", &base, &bearer).await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        listed(&body)?,
        [
            ("bi".to_owned(), all.clone()),
            ("etl".to_owned(), all.clone())
        ],
        "the admin lists both with every right: {body}"
    );

    // `bi` becomes another principal's; the admin role is revoked, the membership kept.
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query("UPDATE computes SET owner_principal = $1 WHERE name = 'bi'")
        .bind(Uuid::new_v4())
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM role_bindings WHERE workspace_id = $1 AND principal_id = $2")
        .bind(ws)
        .bind(person)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, body) = request_with(public, "GET", &format!("{base}/bi"), &bearer).await?;
    assert_eq!(status, 200, "a member sees another's compute: {body}");
    assert_eq!(rights(&body)?, serde_json::json!(["USE"]), "{body}");
    let (status, body) = request_with(public, "GET", &format!("{base}/etl"), &bearer).await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        rights(&body)?,
        serde_json::json!(["USE", "RUN", "MANAGE"]),
        "the owner keeps its own: {body}"
    );
    let (status, _, body) = call(
        public,
        "POST",
        &format!("{base}/bi:stop"),
        &format!("{bearer}Idempotency-Key: stop-bi\r\n"),
        "",
    )
    .await?;
    assert_eq!(status, 403, "a visible compute without MANAGE: {body}");
    let (status, body) = request_with(public, "GET", &base, &bearer).await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        listed(&body)?,
        [
            ("bi".to_owned(), serde_json::json!(["USE"])),
            ("etl".to_owned(), all.clone())
        ],
        "a member's list: the owned compute all three, the other's `USE`: {body}"
    );

    // Out of the workspace: the route's own gate (the workspace's `USE`, decided from the path before the handler)
    // refuses with `403`; a compute hidden inside the workspace is the handler's `404` (above).
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query("DELETE FROM workspace_members WHERE workspace_id = $1 AND principal_id = $2")
        .bind(ws)
        .bind(person)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, body) = request_with(public, "GET", &format!("{base}/etl"), &bearer).await?;
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("permission_denied"), "{body}");
    let (status, body) = request_with(public, "GET", &base, &bearer).await?;
    assert_eq!(status, 403, "the list too: {body}");
    running.stop().await
}

/// The `platform` issuer's rows: kid, public key, state, whether `retired_at` is set; oldest first.
async fn platform_keys(
    db: &TestDb,
) -> Result<Vec<(String, Vec<u8>, String, bool)>, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    Ok(sqlx::query_as(
        "SELECT kid, public_key, state, retired_at IS NOT NULL FROM signing_keys WHERE issuer = 'platform' \
         ORDER BY not_before, kid",
    )
    .fetch_all(&mut admin)
    .await?)
}

/// Waits up to 30 s (the loop polls every `WAIT_INSTALL`) for the `platform` rows to be `want` long with a
/// `current` row of `kid`.
async fn wait_published(
    db: &TestDb,
    kid: &dyn Fn() -> Option<String>,
    want: usize,
) -> Result<Vec<(String, Vec<u8>, String, bool)>, Box<dyn Error>> {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let rows = platform_keys(db).await?;
        if let Some(kid) = kid()
            && rows.len() == want
            && rows.iter().any(|r| r.0 == kid && r.2 == "current")
        {
            return Ok(rows);
        }
        if std::time::Instant::now() > deadline {
            return Err(format!("not published in 30 s: {rows:?}").into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The compute loop's start without an engine (`LocalBackend::new` does not open the binary): a `serve` with
/// `computes` set and started before `init` publishes the signer's key `current` after it; a second `serve` on the
/// same directory publishes the same key again and adds no row; a third, after the signer file was removed, makes
/// a new key and retires the old one (one `current` key of `platform`, the one this install signs with); each
/// stops at stage 1.
#[tokio::test]
async fn the_compute_loop_publishes_its_signer_after_init_once_and_retires_a_removed_one()
-> TestResult {
    use krishiv_platform_computes::backend::EngineArtifact;
    use krishiv_platform_computes::local::LocalConfig;
    use krishiv_platform_identity::signer::{SIGNER_FILE, Signer};
    use platformd::compute_loop::LocalComputes;
    use platformd::compute_specs::MemberEngine;

    let db = TestDb::new().await?;
    let base = authority_base()?;
    let dir = base.join("authority");
    let mut config = config(&db)?;
    config.authority_dir = Some(dir.clone());
    config.computes = Some(platformd::compute_loop::Computes::Local(LocalComputes {
        engine: MemberEngine {
            artifact: EngineArtifact::Binary(base.join("no-engine-here")),
            version: "0.3.1".into(),
            member_id: false,
            catalogs: false,
            access_check: false,
            statements: false,
            pipelines: false,
            metric_views: false,
        },
        local: LocalConfig {
            root: base.join("computes"),
            ports: 21_500..=21_503,
            host: "127.0.0.1".parse()?,
            advertised_host: Some("localhost".into()),
            cgroup: None,
            local_users: None,
            log_writer: None,
        },
    }));
    let signer_kid = || {
        Signer::load_or_create(&dir, std::time::SystemTime::now())
            .ok()
            .filter(|(_, made)| !made)
            .map(|(s, _)| s.kid().to_owned())
    };
    let read_kid = || dir.join(SIGNER_FILE).exists().then(signer_kid).flatten();

    let running = run(start(&config).await?)?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(platform_keys(&db).await?.is_empty(), "nothing before init");
    let args = parse_args(["--print-link".to_owned()])?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    init::run(&db.store, &args, CONSOLE_URL, &mut stdout, &mut stderr).await?;
    let rows = wait_published(&db, &read_kid, 1).await?;
    let first = read_kid().ok_or("no signer file")?;
    let (signer, _) = Signer::load_or_create(&dir, std::time::SystemTime::now())?;
    assert_eq!(
        rows,
        vec![(
            first.clone(),
            signer.public_key(),
            "current".to_owned(),
            false
        )]
    );
    running.stop().await?;
    let bounds = "SELECT slots, slots_min, slots_initial, slots_max FROM compute_admission";
    let mut admin = db.connect_admin().await?;
    let row: (i32, i32, i32, i32) = sqlx::query_as(bounds).fetch_one(&mut admin).await?;
    assert_eq!(row, (4, 1, 4, 32));

    // Again on the same directory: the same key, no new row; the settings file's other limits reach the install's row.
    config.admission.start_slots_initial = 2;
    config.admission.start_slots_max = 3;
    let running = run(start(&config).await?)?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(wait_published(&db, &read_kid, 1).await?, rows);
    running.stop().await?;
    let row: (i32, i32, i32, i32) = sqlx::query_as(bounds).fetch_one(&mut admin).await?;
    assert_eq!(row, (2, 1, 2, 3));

    // The signer file removed: a new key, and the old one retired, never `current` beside it.
    std::fs::remove_file(dir.join(SIGNER_FILE))?;
    let running = run(start(&config).await?)?;
    let rows = wait_published(&db, &read_kid, 2).await?;
    let second = read_kid().ok_or("no signer file")?;
    assert_ne!(second, first);
    let states: Vec<(&str, &str, bool)> = rows
        .iter()
        .map(|r| (r.0.as_str(), r.2.as_str(), r.3))
        .collect();
    assert!(
        states.contains(&(first.as_str(), "retired", true)),
        "{states:?}"
    );
    assert!(
        states.contains(&(second.as_str(), "current", false)),
        "{states:?}"
    );
    running.stop().await?;
    std::fs::remove_dir_all(&base)?;
    Ok(())
}

/// A member row as the real-engine test reads it: id, state, address, the compute's owner, state reason.
type MemberSeen = (Uuid, String, Option<String>, Uuid, Option<String>);

/// The members under a local compute root, which outlive `platformd` (the local backend's rule): ended here, and the
/// folder removed, also when the test fails.
struct LocalMembers(std::path::PathBuf);

impl Drop for LocalMembers {
    fn drop(&mut self) {
        for entry in std::fs::read_dir(self.0.join("computes"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let pid = std::fs::read(entry.path().join("state.json"))
                .ok()
                .and_then(|state| serde_json::from_slice::<serde_json::Value>(&state).ok())
                .and_then(|state| state.get("pid")?.as_i64());
            if let Some(pid) = pid.filter(|pid| *pid > 1) {
                let _ = std::process::Command::new("kill")
                    .arg(pid.to_string())
                    .status();
            }
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The whole J6-A2 path against a real `krishiv server`: `serve` with the `local` compute loop, setup makes
/// `default`, the loop starts its member with the install authority's trust, the probe sees it ready (below the
/// floor: the engine has no CM-E1 yet, so its verified name is its identity), and `platformd`'s program certificate
/// runs a statement on it as the owner; the engine's events then bring the statement's text, its literals masked,
/// into the query history, under the statement's session and owner. Ignored by default; nightly's `real-engine` job
/// runs it with the released engine. By hand, build one with `cargo build --release -p krishiv-cli --features server`
/// in krishiv-engine and run it with
/// `KRISHIV_PLATFORM_TEST_ENGINE=<krishiv binary> cargo nextest run -p platformd --run-ignored only -E
/// 'test(a_setup_default_compute_starts_a_real_member)'`.
#[tokio::test]
#[ignore = "needs a krishiv engine binary in KRISHIV_PLATFORM_TEST_ENGINE"]
async fn a_setup_default_compute_starts_a_real_member_that_runs_a_statement() -> TestResult {
    use krishiv_platform_computes::backend::EngineArtifact;
    use krishiv_platform_computes::backend::MemberId;
    use krishiv_platform_computes::local::LocalConfig;
    use krishiv_platform_computes::statement_api::STATEMENT_GROUPS;
    use krishiv_platform_engine_client::{EngineClient, Ids};
    use platformd::compute_loop::LocalComputes;
    use platformd::compute_specs::{MemberEngine, program_tls};

    let engine = std::env::var_os("KRISHIV_PLATFORM_TEST_ENGINE")
        .ok_or("KRISHIV_PLATFORM_TEST_ENGINE names no engine binary")?;
    let db = TestDb::new().await?;
    let base = authority_base()?;
    let _members = LocalMembers(base.clone());
    let mut config = config(&db)?;
    config.authority_dir = Some(base.join("authority"));
    config.computes = Some(platformd::compute_loop::Computes::Local(LocalComputes {
        engine: MemberEngine {
            artifact: EngineArtifact::Binary(engine.into()),
            version: "0.3.1".into(),
            member_id: false,
            catalogs: false,
            access_check: false,
            statements: false,
            pipelines: false,
            metric_views: false,
        },
        local: LocalConfig {
            root: base.join("computes"),
            ports: 21_400..=21_419,
            host: "127.0.0.1".parse()?,
            advertised_host: Some("localhost".into()),
            cgroup: None,
            local_users: None,
            log_writer: None,
        },
    }));
    let args = parse_args(["--print-link".to_owned()])?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    init::run(&db.store, &args, CONSOLE_URL, &mut stdout, &mut stderr).await?;
    let link = String::from_utf8(stdout)?;
    let code = link
        .trim_end()
        .strip_prefix(&format!("{CONSOLE_URL}/setup/"))
        .ok_or(link.clone())?
        .to_owned();
    let started = start(&config).await?;
    let certificate = started
        .statements_certificate()
        .await?
        .ok_or("no program certificate after init")?;
    let running = run(started)?;
    let setup = format!(
        r#"{{"code":"{code}","organization":"Acme","name":"Asha","email":"asha@example.com","password":"a long enough passphrase 1"}}"#
    );
    let (status, _, body) = call(running.public, "POST", "/api/v1/auth/setup", "", &setup).await?;
    assert_eq!(status, 200, "{body}");

    // The loop starts the member and the probe sees it ready.
    let mut admin = db.connect_admin().await?;
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    let (member, address, owner) = loop {
        let row: Option<MemberSeen> = sqlx::query_as(
            "SELECT m.id, m.state, m.address, c.owner_principal, m.state_reason FROM compute_members m \
             JOIN computes c ON c.org_id = m.org_id AND c.workspace_id = m.workspace_id AND c.id = m.compute_id \
             WHERE c.name = 'default' ORDER BY m.created_at DESC LIMIT 1",
        )
        .fetch_optional(&mut admin)
        .await?;
        match row {
            Some((id, state, Some(address), owner, _)) if state == "running" => {
                break (id, address, owner);
            }
            Some((_, ref state, _, _, _)) if state == "failed" => {
                let events: Vec<(String, String)> =
                    sqlx::query_as("SELECT reason, message FROM compute_events ORDER BY seq")
                        .fetch_all(&mut admin)
                        .await?;
                return Err(format!("the member failed: {row:?}; events {events:?}").into());
            }
            _ if std::time::Instant::now() > deadline => {
                return Err(format!("no running member in 120 s: {row:?}").into());
            }
            _ => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    };

    // `platformd`'s program certificate runs a statement as the owner, the member checked under its own name.
    let tls = program_tls(&certificate, MemberId(member))?;
    let client = EngineClient::connect_lazy(&address, Some(&tls))?;
    let (session, operation) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    let user = owner.to_string();
    // The row the console's submit writes: ingest finds the statement of the engine's events by it.
    sqlx::query(
        "INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, compute_id, session_id, \
         operation_id, idempotency_key, request_hash, state, created_at, expires_at) \
         SELECT m.org_id, m.workspace_id, $2::uuid, $3, 'console', m.compute_id, $4::uuid, $2::uuid, 'k', \
         decode(repeat('00', 32), 'hex'), 'pending', now(), now() + interval '1 hour' \
         FROM compute_members m WHERE m.id = $1",
    )
    .bind(member)
    .bind(&operation)
    .bind(owner)
    .bind(&session)
    .execute(&mut admin)
    .await?;
    let ids = Ids {
        session_id: &session,
        operation_id: &operation,
        user_id: &user,
        groups: STATEMENT_GROUPS,
        rights_group: None,
        mode: krishiv_platform_engine_client::SessionMode::Read,
        assertion: None,
        observed: None,
        traceparent: None,
    };
    let mut stream = client
        .execute_sql(ids, "SELECT 1, 'pm6-literal'", false)
        .await?;
    let mut responses = 0;
    while let Some(response) = stream.message().await? {
        responses += 1;
        let _ = response;
    }
    assert!(responses > 0, "SELECT 1 answered nothing");
    eprintln!("member {member} at {address} ran the statement ({responses} responses)");

    // The engine names its compute in every event; ingest takes them and the history has the masked text.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let (text, own_compute, principal) = loop {
        let row: Option<(Option<String>, bool, Option<String>)> = sqlx::query_as(
            "SELECT h.statement_text, h.compute_id::text = m.compute_id::text, h.principal_id FROM query_history h \
             JOIN compute_members m ON m.id = $2 WHERE h.session_id::text = $1",
        )
        .bind(&session)
        .bind(member)
        .fetch_optional(&mut admin)
        .await?;
        match row {
            Some((Some(text), own_compute, principal)) => break (text, own_compute, principal),
            _ if std::time::Instant::now() > deadline => {
                return Err(format!("no statement text in the history in 60 s: {row:?}").into());
            }
            _ => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    };
    eprintln!("the history has {text:?}");
    assert!(own_compute, "the row names another compute");
    assert_eq!(principal, Some(PersonId::from_uuid(owner).to_string()));
    assert!(text.starts_with("SELECT"), "{text}");
    assert!(!text.contains("pm6-literal"), "{text}");

    running.stop().await?;
    Ok(())
}

/// J6-D: `serve` mounts the query history. A caller sees their own queries; the workspace's `admin` role manages
/// every compute of the workspace, so an admin also sees everyone's; a member whose role is gone sees only theirs.
#[tokio::test]
async fn the_query_history_shows_an_admin_every_query_and_a_member_their_own() -> TestResult {
    let db = TestDb::new().await?;
    let mut tx = db.store.cross_organization().await?;
    let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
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
    let ws = made
        .workspace_id
        .ok_or("setup makes the default workspace")?;
    made.tx.commit().await?;
    let compute = Uuid::new_v4();
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(compute)
    .bind(person)
    .execute(&mut *tx)
    .await?;
    for (query, who) in [
        ("q_mine", PersonId::from_uuid(person).to_string()),
        ("q_theirs", PersonId::from_uuid(Uuid::new_v4()).to_string()),
    ] {
        sqlx::query(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
             state, principal_id, principal_kind, tags, ended_by) \
             VALUES ($1, $2, $3, 's1', $4, now(), 'm1', 'finished', $5, 'person', '{\"source\": \"sql_editor\"}', \
             'platform')",
        )
        .bind(org)
        .bind(ws)
        .bind(compute.to_string())
        .bind(query)
        .bind(who)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let mut tx = db.store.organization(org).await?;
    let created = token::create(
        &mut tx,
        org,
        &NewRow {
            kind: TokenKind::Personal,
            principal_id: person,
            name: "read",
            scope: TokenScope::Read,
            expiry: Expiry::Longest,
            workspaces: &[],
        },
    )
    .await?
    .map_err(|r| format!("the token is made: {r:?}"))?;
    tx.commit().await?;
    let bearer = format!("Authorization: Bearer {}\r\n", created.text.expose());

    let running = run(start(&config(&db)?).await?)?;
    let public = running.public;
    let path = format!("/api/v1/w/{}/queries", WorkspaceId::from_uuid(ws));
    let listed = |body: &str| -> Result<Vec<(String, String)>, Box<dyn Error>> {
        let page: serde_json::Value = serde_json::from_str(body)?;
        Ok(page["items"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|i| {
                (
                    i["query_id"].as_str().unwrap_or_default().to_owned(),
                    i["source"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect())
    };
    let (status, body) = get(public, &path).await?;
    assert_eq!(status, 401, "no credential: {body}");
    let (status, body) = request_with(public, "GET", &path, &bearer).await?;
    assert_eq!(status, 200, "{body}");
    let mut seen = listed(&body)?;
    seen.sort();
    assert_eq!(
        seen,
        [
            ("q_mine".to_owned(), "sql_editor".to_owned()),
            ("q_theirs".to_owned(), "sql_editor".to_owned())
        ],
        "the admin sees every query: {body}"
    );

    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query("DELETE FROM role_bindings WHERE workspace_id = $1 AND principal_id = $2")
        .bind(ws)
        .bind(person)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, body) = request_with(public, "GET", &path, &bearer).await?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        listed(&body)?,
        [("q_mine".to_owned(), "sql_editor".to_owned())],
        "a member sees their own only: {body}"
    );
    running.stop().await
}

/// Polls `sql` (one boolean, `$1` the event) as the superuser for up to 30 seconds.
async fn event_until(admin: &mut PgConnection, event: Uuid, sql: &'static str) -> TestResult {
    for _ in 0..300 {
        let done: bool = sqlx::query_scalar(sql)
            .bind(event)
            .fetch_one(&mut *admin)
            .await?;
        if done {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!("never true: {sql}").into())
}

/// `serve` runs the outbox relay: a committed event gets its position, which is what lets housekeeping remove it
/// once it is old. Without a relay the row would stay for ever.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_is_positioned_and_an_old_one_removed() -> TestResult {
    let db = TestDb::new().await?;
    let org = acme(&db).await?.org;
    let running = run(start(&config(&db)?).await?)?;

    let id = Uuid::now_v7();
    let mut tx = db.store.organization(org).await?;
    outbox::append(
        &mut tx,
        &NewEvent {
            id,
            kind: "run.finished".into(),
            workspace_id: None,
            subject_type: "run".into(),
            subject_id: Uuid::now_v7(),
            seq: 1,
            actor: r#"{"kind": "person"}"#.into(),
            data: r#"{"state": "succeeded"}"#.into(),
            schema: 1,
        },
    )
    .await?;
    tx.commit().await?;

    let mut admin = db.connect_admin().await?;
    event_until(
        &mut admin,
        id,
        "SELECT EXISTS (SELECT FROM outbox WHERE id = $1 AND position IS NOT NULL AND positioned_at IS NOT NULL)",
    )
    .await?;

    // Two hours pass for every event (housekeeping keeps one hour of them), and its work is due again.
    admin
        .execute(
            "UPDATE outbox SET created_at = created_at - interval '2 hours', \
                 positioned_at = positioned_at - interval '2 hours'",
        )
        .await?;
    let due = admin
        .execute(
            "UPDATE queue_tasks SET due_at = now() - interval '1 second' WHERE name = 'store.outbox_aged'",
        )
        .await?;
    assert_eq!(due.rows_affected(), 1, "serve registered the removal");
    event_until(
        &mut admin,
        id,
        "SELECT NOT EXISTS (SELECT FROM outbox WHERE id = $1)",
    )
    .await?;
    running.stop().await
}

/// Every file under `dir`, at any depth.
fn files_under(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

#[tokio::test]
async fn an_organization_with_analytics_on_has_its_events_staged_at_shutdown() -> TestResult {
    let db = TestDb::new().await?;
    let acme = acme(&db).await?;
    let auth = bearer(&db, acme.org, acme.admin).await?;
    let mut tx = db.store.organization(acme.org).await?;
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value) VALUES ($1, 'analytics.events', '\"on\"')",
    )
    .bind(acme.org)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let base = std::env::temp_dir().join(format!("krishiv-events-{}", Uuid::new_v4()));
    let mut with_root = config(&db)?;
    with_root.storage_root = Some(StorageRoot::parse(&format!(
        "file://{}",
        base.join("lake").display()
    ))?);
    let running = run(start(&with_root).await?)?;

    let batch = r#"{"events":[{"event":"console.page_view","route":"/w/{ws}/dashboards"}]}"#;
    let path = "/api/v1/me/product-events";
    let (status, _, body) = call(running.public, "POST", path, &auth, batch).await?;
    assert_eq!(status, 202, "{body}");
    running.stop().await?;

    let mut staged = String::new();
    for file in files_under(&base) {
        if file.extension().is_some_and(|e| e == "ndjson") {
            staged.push_str(&std::fs::read_to_string(file)?);
        }
    }
    assert!(staged.contains("console.page_view"), "{staged}");
    std::fs::remove_dir_all(&base)?;
    Ok(())
}
