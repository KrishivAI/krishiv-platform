// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A real `krishiv server` for the tests that need one: the binary in `KRISHIV_PLATFORM_TEST_ENGINE`.

use std::error::Error;
use std::io::Write as _;
use std::net::{SocketAddr, TcpListener};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime};

use krishiv_platform_identity::authority::{
    Authority, CLIENT_CA_PATH, MemberTrust, ROLE_STATEMENTS,
};
use uuid::Uuid;

/// The server and its directory; both end with the test.
pub(crate) struct Server {
    /// Its process.
    pub child: Child,
    /// Its certificate, key and log, and `lake`: the one folder its sessions may read and write files in, as a
    /// member has its workspace's managed folder.
    pub dir: PathBuf,
    /// Where its statements port listens.
    pub address: SocketAddr,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A member engine given what the start path gives it: its server certificate, the member trust and its one folder.
pub(crate) async fn start(
    authority: &Authority,
    name: &str,
    now: SystemTime,
) -> Result<Server, Box<dyn Error>> {
    let binary = std::env::var("KRISHIV_PLATFORM_TEST_ENGINE")?;
    let dir = std::env::temp_dir().join(format!("krishiv-real-authority-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    std::fs::create_dir(dir.join("lake"))?;
    let server = authority.issue_member_server(name, now)?;
    let MemberTrust {
        program_ca_pem,
        settings,
    } = authority.member_trust(ROLE_STATEMENTS)?;
    std::fs::write(dir.join("member.pem"), &server.chain_pem)?;
    // The engine refuses a key file that group or others can read.
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join("member.key"))?
        .write_all(server.key_pem.as_bytes())?;
    std::fs::write(dir.join("client-ca.pem"), program_ca_pem)?;
    let client_ca = dir.join("client-ca.pem").display().to_string();
    // Both listeners are held until both ports are read, so the two ports differ; both close before the engine binds.
    let (connect, admin) = {
        let held = (
            TcpListener::bind("127.0.0.1:0")?,
            TcpListener::bind("127.0.0.1:0")?,
        );
        (held.0.local_addr()?, held.1.local_addr()?)
    };
    let log = std::fs::File::create(dir.join("log"))?;
    let mut command = Command::new(binary);
    command
        .arg("server")
        .args(["--host", "127.0.0.1"])
        .args(["--port", &admin.port().to_string()])
        .args(["--connect-port", &connect.port().to_string()]);
    let own = [
        (
            "krishiv.server.tls.certFile".to_owned(),
            dir.join("member.pem").display().to_string(),
        ),
        (
            "krishiv.server.tls.keyFile".to_owned(),
            dir.join("member.key").display().to_string(),
        ),
        (
            "krishiv.io.local.allowedRoots".to_owned(),
            dir.join("lake").display().to_string(),
        ),
    ];
    for (key, value) in own.into_iter().chain(settings) {
        let value = value.replace(CLIENT_CA_PATH, &client_ca);
        command.args(["--conf", &format!("{key}={value}")]);
    }
    let child = command
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    let mut server = Server {
        child,
        dir,
        address: connect,
    };
    for _ in 0..300 {
        if std::net::TcpStream::connect(connect).is_ok() {
            return Ok(server);
        }
        if server.child.try_wait()?.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let log = std::fs::read_to_string(server.dir.join("log"))?;
    Err(format!("the server did not listen: {log}").into())
}
