// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `krishiv-router` against `platformd serve` on the program-internal socket: the router loads its address table
//! from the stream and the wake and refusals routes admit it, and only as the user id `serve` was told is the router's.

use std::error::Error;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use krishiv_router::config::RouterConfig;
use krishiv_router::server::Router;
use platformd::serve::{RouterSettings, ServeConfig, start};
use platformd::settings_file::{JobSettings, MailSettings};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpStream, UnixStream};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// `serve` with every port free, its program routes on `socket` and the router's user id there `router_uid`.
fn config(db: &TestDb, socket: &Path, router_uid: u32) -> Result<ServeConfig, Box<dyn Error>> {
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
        console_url: "https://console.krishiv.test".to_owned(),
        programs_socket: Some(socket.to_owned()),
        compute_internal: None,
        programs_tls: None,
        router: Some(RouterSettings {
            domain: "krishiv.test".to_owned(),
            socket_uid: Some(router_uid),
        }),
        mcp_spool_dir: None,
        authority_dir: None,
        computes: None,
        root_key: None,
        sandboxes: None,
        storage_root: None,
        samples_dir: None,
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

/// The whole answer to `GET path`.
async fn get(addr: SocketAddr, path: &str) -> Result<String, Box<dyn Error>> {
    let mut stream = TcpStream::connect(addr).await?;
    let request = format!("GET {path} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut answer = String::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_string(&mut answer)).await??;
    Ok(answer)
}

/// The status `platformd` answers this process's user on its socket with. Reads the status line only: an admitted
/// stream stays open.
async fn socket_status(
    socket: &Path,
    method: &str,
    path: &str,
    body: &str,
) -> Result<u16, Box<dyn Error>> {
    let mut stream = UnixStream::connect(socket).await?;
    let request = format!(
        "{method} {path} HTTP/1.1\r\nhost: localhost\r\ncontent-type: application/json\r\n\
         content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await?;
    let mut answer = [0_u8; 12];
    tokio::time::timeout(Duration::from_secs(10), stream.read_exact(&mut answer)).await??;
    Ok(std::str::from_utf8(&answer)?
        .split(' ')
        .nth(1)
        .ok_or("no status line")?
        .parse()?)
}

/// The router's `/readyz` status.
async fn readyz(addr: SocketAddr) -> Result<u16, Box<dyn Error>> {
    let answer = get(addr, "/readyz").await?;
    Ok(answer.split(' ').nth(1).ok_or("no status line")?.parse()?)
}

/// A directory the socket may be bound in: no access for others.
fn socket_dir() -> Result<PathBuf, Box<dyn Error>> {
    let dir = std::env::temp_dir().join(format!("krishiv-router-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

/// Starts `serve` and a router that follows it. Returns whether the router got a table within `wait`, and the
/// statuses of the table, wake and refusals routes.
async fn router_gets_a_table(
    router_uid: u32,
    wait: Duration,
) -> Result<(bool, u16, u16, u16), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let dir = socket_dir()?;
    let socket = dir.join("programs.sock");
    let started = start(&config(&db, &socket, router_uid)?).await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serve = tokio::spawn(started.run(async move {
        let _ = stopped.await;
    }));

    let router = Router::bind(&RouterConfig::parse(&format!(
        "[router]\nlisten = [\"127.0.0.1:0\"]\nhealth_listen = \"127.0.0.1:0\"\n\
         platformd_socket = \"{}\"\nsnapshot_file = \"{}\"\n",
        socket.display(),
        dir.join("table.json").display(),
    ))?)
    .await?;
    let health = router.health_addr()?;
    let router = tokio::spawn(router.run());

    let deadline = tokio::time::Instant::now() + wait;
    let mut ready = readyz(health).await? == 200;
    while !ready && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        ready = readyz(health).await? == 200;
    }

    // What each route answers this process's user: admitted as the router, or refused by the caller check.
    let table = socket_status(&socket, "GET", "/internal/v1/router-table", "").await?;
    let path = format!("/internal/v1/computes/{}:wake", Uuid::new_v4());
    // A compute that does not exist.
    let wake = r#"{"name":"c1.default.acme.krishiv.test","source_addr":"127.0.0.1","router_id":"router-1"}"#;
    let woken = socket_status(&socket, "POST", &path, wake).await?;
    // A workspace that does not exist: its record is left out and the message is taken.
    let report = format!(
        r#"{{"router_id":"router-1","incarnation":1,"singles":[{{"workspace_id":"{}","source_addr":"192.0.2.1","name":"c1.default.acme.krishiv.test","reason":"not_listed","at_ms":1}}],"counts":[]}}"#,
        Uuid::new_v4()
    );
    let reported = socket_status(&socket, "POST", "/internal/v1/router-refusals", &report).await?;

    // The stream is still open: the stop ends it and does not wait for the router.
    let _ = stop.send(());
    tokio::time::timeout(Duration::from_secs(30), serve).await???;
    router.abort();
    std::fs::remove_dir_all(&dir)?;
    Ok((ready, table, woken, reported))
}

#[tokio::test]
async fn the_router_follows_platformd_over_the_socket() -> TestResult {
    let own = rustix::process::geteuid().as_raw();
    let got = router_gets_a_table(own, Duration::from_secs(30)).await?;
    assert_eq!(got, (true, 200, 404, 200));
    Ok(())
}

#[tokio::test]
async fn another_user_id_is_not_the_router() -> TestResult {
    let other = rustix::process::geteuid().as_raw().wrapping_add(1);
    // This process is then `platformd`'s own user: a program the socket knows, but not the router, so every route
    // forbids it.
    let got = router_gets_a_table(other, Duration::from_secs(2)).await?;
    assert_eq!(got, (false, 403, 403, 403));
    Ok(())
}
