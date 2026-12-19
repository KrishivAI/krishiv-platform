// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `serve` and the real `krishiv-router` over the program socket, against a migrated Postgres: the router loads the
//! address table from the stream, and a client that names a stopped compute makes it ask for the start. One test
//! user runs both, so the config maps this user to the router (`serve`'s variables refuse that).

#![expect(
    clippy::unwrap_used,
    reason = "tests: a failed unwrap is the test failing"
)]

use std::error::Error;
use std::net::SocketAddr;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::PathBuf;
use std::time::Duration;

use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::router_table;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use krishiv_router::config::RouterConfig;
use krishiv_router::server::Router;
use platformd::router_program::RouterProgram;
use platformd::serve::{ServeConfig, start};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const DOMAIN: &str = "krishiv.test";
const WORKSPACE_LABEL: &str = "wsrouter";
const COMPUTE_LABEL: &str = "abcdefghijklmnopqrstuvwxyz";

/// An organization, a workspace and one idle-stopped compute, published to the router table.
async fn stopped_compute(db: &TestDb) -> Result<ComputeKey, Box<dyn Error>> {
    let key = ComputeKey {
        org_id: Uuid::new_v4(),
        workspace_id: Uuid::new_v4(),
        compute_id: Uuid::new_v4(),
    };
    let mut tx = db.store.organization(key.org_id).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(key.org_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(WORKSPACE_LABEL)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(WORKSPACE_LABEL)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by, idle_timeout, desired_state, stop_reason) \
         VALUES ($1, $2, $3, 'etl', 'etl', $4, 'shared', 'small', 'sql', 'local', '4.1', $5, $5, 600, 'stopped', \
         'IdleStop')",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(key.compute_id)
    .bind(COMPUTE_LABEL)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3)",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(key.compute_id)
    .execute(&mut *tx)
    .await?;
    router_table::publish(&mut tx, &key).await?;
    tx.commit().await?;
    Ok(key)
}

/// A TLS ClientHello record that names `name` (RFC 8446 section 4.1.2, RFC 6066 section 3).
fn client_hello(name: &str) -> Vec<u8> {
    fn sized(bytes: &[u8]) -> Vec<u8> {
        let mut out = u16::try_from(bytes.len()).unwrap().to_be_bytes().to_vec();
        out.extend_from_slice(bytes);
        out
    }
    let mut entry = vec![0];
    entry.extend(sized(name.as_bytes()));
    let mut extension = vec![0, 0];
    extension.extend(sized(&sized(&entry)));
    let mut body = vec![3, 3];
    body.extend_from_slice(&[7; 32]);
    body.push(0);
    body.extend(sized(&[0x13, 0x01]));
    body.extend_from_slice(&[1, 0]);
    body.extend(sized(&extension));
    let mut handshake = vec![1, 0];
    handshake.extend(sized(&body));
    let mut record = vec![22, 3, 1];
    record.extend(sized(&handshake));
    record
}

/// The router's `/readyz` status line.
async fn readyz(health: SocketAddr) -> Result<String, Box<dyn Error>> {
    let mut stream = TcpStream::connect(health).await?;
    stream
        .write_all(b"GET /readyz HTTP/1.1\r\nhost: router\r\nconnection: close\r\n\r\n")
        .await?;
    let mut answer = String::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_string(&mut answer)).await??;
    Ok(answer.lines().next().unwrap_or_default().to_owned())
}

fn private_dir() -> Result<PathBuf, Box<dyn Error>> {
    // Short, for the socket's path; `mkdir` refuses one that exists, and its mode keeps others out.
    let dir = PathBuf::from(format!(
        "/tmp/pr-{}",
        &Uuid::new_v4().simple().to_string()[..12]
    ));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

#[tokio::test]
async fn the_router_follows_the_table_and_wakes_a_stopped_compute() -> TestResult {
    let db = TestDb::new().await?;
    let key = stopped_compute(&db).await?;
    let dir = private_dir()?;
    let socket = dir.join("programs.sock");
    let any: SocketAddr = "127.0.0.1:0".parse()?;
    let config = ServeConfig {
        app: db.options(Role::App),
        cross_org: db.options(Role::CrossOrg),
        position: db.options(Role::Position),
        housekeeping: db.options(Role::Housekeeping),
        public: any,
        ops: any,
        object_store: None,
        console_dir: None,
        console_url: "https://console.krishiv.test".to_owned(),
        forwarded: None,
        programs_socket: Some(socket.clone()),
        router: Some(RouterProgram {
            uid: rustix::process::geteuid().as_raw(),
            domain: DOMAIN.to_owned(),
        }),
        compute_internal: None,
        authority_dir: None,
        computes: None,
        storage_root: None,
        samples_dir: None,
        admission: Admission::default(),
        egress: Egress::default(),
        oidc_secrets: EnvOrFile::env_only(),
    };
    let started = start(&config).await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(started.run(async move {
        let _ = stopped.await;
    }));

    let router = Router::bind(&RouterConfig::parse(&format!(
        "[router]\nlisten = [\"127.0.0.1:0\"]\nhealth_listen = \"127.0.0.1:0\"\nrouter_id = \"router-a\"\n\
         platformd_socket = {socket:?}\nsnapshot_file = {:?}\n",
        dir.join("table.json"),
    ))?)
    .await?;
    let clients = router.local_addrs()?[0];
    let health = router.health_addr()?;
    let shared = router.shared();
    let routing = tokio::spawn(router.run());

    let name = format!("{COMPUTE_LABEL}.{WORKSPACE_LABEL}.local.{DOMAIN}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while shared.compute_id(&name).is_none() {
        assert!(tokio::time::Instant::now() < deadline, "no table row");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(readyz(health).await?, "HTTP/1.1 200 OK");

    let mut client = TcpStream::connect(clients).await?;
    client.write_all(&client_hello(&name)).await?;
    loop {
        let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
        // Started, or waiting in the queue of starts.
        let asked: bool = sqlx::query_scalar(
            "SELECT c.desired_state = 'running' OR k.start_turn IS NOT NULL \
             FROM computes c JOIN compute_claims k ON k.compute_id = c.id WHERE c.id = $1",
        )
        .bind(key.compute_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        if asked {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "no start asked");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The open table stream does not hold the shutdown.
    let _ = stop.send(());
    tokio::time::timeout(Duration::from_secs(20), serving).await???;
    routing.abort();
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
