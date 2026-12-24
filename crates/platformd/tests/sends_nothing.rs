// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `docs/privacy.md` on a running program: `platformd serve` with its default configuration and no optional part
//! connects to its database and to nothing else, from its start through the setup of the first admin. `strace`
//! records every address the program hands to the kernel, so a name lookup, a connection that a dependency opens
//! and one that fails are seen too. `cargo xtask outbound-calls` holds the source side.
//!
//! A feature that connects somewhere adds its setting and its row to the page; it is off here, so this test stays
//! as it is.
#![cfg(target_os = "linux")]

use std::error::Error;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use platformd::init::{self, parse_args};
use platformd::serve::{APP_URL_FILE, HOUSEKEEPING_URL_FILE, POSITION_URL_FILE, XORG_URL_FILE};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};

type TestResult = Result<(), Box<dyn Error>>;

/// The password the testkit gives every role (test clusters only).
const TEST_PASSWORD: &str = "krishiv-platform-test";
const CONSOLE_URL: &str = "http://localhost:8470";
/// How long the program is watched after the setup: its background loops have run by then.
const WATCHED: Duration = Duration::from_secs(20);

/// The internet addresses that the calls in an `strace` record go to, each as `address port`.
///
/// Calls that only tell the program an address (its own, or a client's) do not count.
fn destinations(record: &str) -> Vec<String> {
    let mut found: Vec<String> = record
        .lines()
        .filter_map(|line| {
            // `123 connect(9, {sa_family=AF_INET, sin_port=htons(5432), sin_addr=inet_addr("127.0.0.1")}, 16) = 0`,
            // or `123 <... accept4 resumed>{sa_family=...` for a call that another thread interrupted.
            let call = line
                .split_once(' ')?
                .1
                .trim_start()
                .trim_start_matches("<... ");
            let name = call.split(['(', ' ']).next()?;
            let incoming = ["accept", "bind", "getsockname", "getpeername", "recv"];
            if incoming.iter().any(|n| name.starts_with(n)) || !call.contains("sa_family=AF_INET") {
                return None;
            }
            let port = call.split_once("_port=htons(")?.1.split(')').next()?;
            let address = ["inet_addr(\"", "inet_pton(AF_INET6, \""]
                .iter()
                .find_map(|start| call.split_once(start))?
                .1
                .split('"')
                .next()?;
            Some(format!("{address} {port}"))
        })
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

#[test]
fn the_record_is_read_for_where_calls_go() {
    let record = r#"10 bind(9, {sa_family=AF_INET, sin_port=htons(8470), sin_addr=inet_addr("127.0.0.1")}, 16) = 0
10 connect(9, {sa_family=AF_INET, sin_port=htons(5432), sin_addr=inet_addr("127.0.0.1")}, 16) = -1 EINPROGRESS (x)
11 connect(9, {sa_family=AF_UNIX, sun_path="/run/x"}, 16) = 0
11 connect(9, {sa_family=AF_INET6, sin6_port=htons(443), sin6_flowinfo=htonl(0), inet_pton(AF_INET6, "2001:db8::1", &sin6_addr), sin6_scope_id=0}, 28 <unfinished ...>
12 sendto(9, "x", 1, 0, {sa_family=AF_INET, sin_port=htons(53), sin_addr=inet_addr("192.0.2.1")}, 16) = 1
12 sendto(9, "x", 1, MSG_NOSIGNAL, NULL, 0) = 1
12 <... accept4 resumed>{sa_family=AF_INET, sin_port=htons(40000), sin_addr=inet_addr("127.0.0.1")}, [128 => 16], 0) = 9
"#;
    assert_eq!(
        destinations(record),
        ["127.0.0.1 5432", "192.0.2.1 53", "2001:db8::1 443"]
    );
}

/// One request; the status and the body.
async fn call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: &str,
) -> Result<(u16, String), Box<dyn Error>> {
    let mut stream = TcpStream::connect(addr).await?;
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(format!("{head}{body}").as_bytes()).await?;
    let mut answer = String::new();
    tokio::time::timeout(Duration::from_secs(30), stream.read_to_string(&mut answer)).await??;
    let (head, body) = answer.split_once("\r\n\r\n").ok_or("no head")?;
    let status = head.split(' ').nth(1).ok_or("no status line")?.parse()?;
    Ok((status, body.to_owned()))
}

/// `strace` with the program it started. Dropped before the program ended, it kills both: the end of `strace`
/// alone leaves the program running.
struct Traced(Child);

impl Traced {
    /// The file that names the program's process; none once `strace` ended.
    fn children(&self) -> Option<String> {
        let strace = self.0.id()?;
        Some(format!("/proc/{strace}/task/{strace}/children"))
    }

    /// Asks the program to stop, and waits until `strace` has written the whole record and ended.
    async fn stop(&mut self) -> TestResult {
        let ended = "platformd ended while it was watched";
        let children = tokio::fs::read_to_string(self.children().ok_or(ended)?).await?;
        let program = children.split_whitespace().next().ok_or(ended)?;
        let stopped = Command::new("kill").arg(program).status().await?;
        assert!(stopped.success());
        tokio::time::timeout(Duration::from_secs(60), self.0.wait()).await??;
        Ok(())
    }
}

impl Drop for Traced {
    fn drop(&mut self) {
        // Nothing here waits: the kernel answers a read of `/proc` from memory, and `kill` is only started.
        let children = self
            .children()
            .and_then(|file| std::fs::read_to_string(file).ok())
            .unwrap_or_default();
        if let Some(program) = children.split_whitespace().next() {
            drop(
                std::process::Command::new("kill")
                    .args(["-KILL", program])
                    .spawn(),
            );
        }
    }
}

/// Waits until the program answers on its ops listener.
async fn ready(child: &mut Child, ops: SocketAddr) -> TestResult {
    for _ in 0..300 {
        if let Some(status) = child.try_wait()? {
            return Err(format!("platformd ended: {status}").into());
        }
        if call(ops, "GET", "/readyz", "")
            .await
            .is_ok_and(|(status, _)| status == 200)
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Err("platformd is not ready after a minute".into())
}

/// An address of this machine that nothing listens on now.
fn free() -> Result<SocketAddr, Box<dyn Error>> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?)
}

/// Sets up the first admin, as the setup page does.
async fn set_up(db: &TestDb, public: SocketAddr) -> TestResult {
    let args = parse_args(["--print-link".to_owned()])?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    init::run(&db.store, &args, CONSOLE_URL, &mut stdout, &mut stderr).await?;
    let link = String::from_utf8(stdout)?;
    let code = link
        .trim_end()
        .strip_prefix(&format!("{CONSOLE_URL}/setup/"))
        .ok_or("no setup link")?;
    let setup = format!(
        r#"{{"code":"{code}","organization":"Acme","name":"Asha","email":"asha@example.com","password":"a long enough passphrase 1"}}"#
    );
    let (status, body) = call(public, "POST", "/api/v1/auth/setup", &setup).await?;
    assert_eq!(status, 200, "{body}");
    Ok(())
}

#[tokio::test]
#[ignore = "needs strace; nightly runs it"]
async fn a_default_platformd_connects_to_its_database_only() -> TestResult {
    let db = TestDb::new().await?;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("sends-nothing-{}", db.name));
    tokio::fs::create_dir_all(&dir).await?;
    let admin = db.admin_options();
    let (public, ops) = (free()?, free()?);
    let record = dir.join("strace");
    let mut command = Command::new("strace");
    command
        .args([
            "-f",
            "-qq",
            "-e",
            "trace=%network",
            "-e",
            "signal=none",
            "-o",
        ])
        .arg(&record)
        .args([env!("CARGO_BIN_EXE_platformd"), "serve"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("KRISHIV_LISTEN_PUBLIC", public.to_string())
        .env("KRISHIV_LISTEN_OPS", ops.to_string())
        .env("KRISHIV_CONSOLE_URL", CONSOLE_URL)
        .current_dir(&dir)
        .kill_on_drop(true);
    for (var, role) in [
        (APP_URL_FILE, Role::App),
        (XORG_URL_FILE, Role::CrossOrg),
        (POSITION_URL_FILE, Role::Position),
        (HOUSEKEEPING_URL_FILE, Role::Housekeeping),
    ] {
        let file = dir.join(role.name());
        let (host, port) = (admin.get_host(), admin.get_port());
        let url = format!(
            "postgres://{}:{TEST_PASSWORD}@{host}:{port}/{}",
            role.name(),
            db.name
        );
        tokio::fs::write(&file, url).await?;
        command.env(var, file);
    }
    let mut traced = Traced(command.spawn()?);
    ready(&mut traced.0, ops).await?;
    set_up(&db, public).await?;
    tokio::time::sleep(WATCHED).await;
    // The signal goes to the program: strace blocks it while it writes a record to a file, and ends with the program,
    // so the shutdown is in the record too.
    traced.stop().await?;

    let database: Vec<String> = tokio::net::lookup_host((admin.get_host(), admin.get_port()))
        .await?
        .map(|a| format!("{} {}", a.ip(), a.port()))
        .collect();
    let seen = destinations(&tokio::fs::read_to_string(&record).await?);
    let (known, other): (Vec<_>, Vec<_>) = seen.into_iter().partition(|to| database.contains(to));
    assert!(
        !known.is_empty(),
        "the record has no connection to the database, so it proves nothing"
    );
    assert_eq!(
        other,
        Vec::<String>::new(),
        "platformd connects to an address that docs/privacy.md does not name (record: {})",
        record.display()
    );
    tokio::fs::remove_dir_all(&dir).await?;
    Ok(())
}
