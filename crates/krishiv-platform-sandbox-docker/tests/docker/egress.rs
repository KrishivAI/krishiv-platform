// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The way out of a sandbox through the egress proxy. An engine has one proxy, whichever install made it, so one test
//! holds every case, and it fails on an engine whose proxy another install made.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use krishiv_platform_sandbox_backend::{
    AllowedHost, Egress, InCellEndpoint, SandboxBackend as _, SandboxSpec, label,
};
use krishiv_platform_sandbox_conformance::{self as suite, Harness as _};
use krishiv_platform_sandbox_docker::client::BollardEngine;
use krishiv_platform_sandbox_docker::engine::Engine as _;
use krishiv_platform_sandbox_docker::{DockerSandboxes, EgressProxy, PinnedImage};
use krishiv_platform_types::PlatformId as _;
use krishiv_sandbox_protocol::End;
use tokio::process::Command;

use crate::{Docker, PATIENCE, Result, ended, run, socket};

/// The port of the endpoint.
const PORT: u16 = 7001;

/// The network of the proxy and of the containers it forwards to.
const ROLES: &str = "krishiv-roles";

/// An endpoint, as a container beside the proxy: a machine's firewall may drop what its containers send to the machine
/// itself. It keeps what a caller sends and answers with the word in a file.
const ENDPOINT: &str = r#"
import pathlib, socketserver
class Answer(socketserver.BaseRequestHandler):
    def handle(self):
        got = self.request.recv(16)
        with open("/tmp/got", "ab") as f: f.write(got)
        word = pathlib.Path("/tmp/word")
        self.request.sendall(word.read_bytes() if word.exists() else b"hello")
socketserver.ThreadingTCPServer(("0.0.0.0", 7001), Answer).serve_forever()
"#;

/// Ends with the number of the first case that is not as it has to be. It then uses its endpoint until the endpoint
/// says `again`, which it does once the proxy is another container.
const SCRIPT: &str = r#"
import os, socket, sys, time
PORT = 7001

def endpoint(word):
    with socket.create_connection(("connect", PORT), 5) as s:
        s.sendall(word)
        return s.recv(16)

def wait_for(answer):
    until = time.monotonic() + 60
    while time.monotonic() < until:
        try:
            if endpoint(b"asked ") == answer: return True
        except OSError:
            pass
        time.sleep(0.2)
    return False

def status(target):
    with socket.create_connection(("krishiv-proxy", 3128), 5) as s:
        s.sendall(f"CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n".encode())
        return s.recv(4096).split(b" ")[1]

def reached(call):
    try:
        call()
        return True
    except OSError:
        return False

if not wait_for(b"hello"): sys.exit(11)
if status("unlisted.example:443") != b"403": sys.exit(12)
if status("1.1.1.1:443") != b"403": sys.exit(13)
if status(f"listed.example:{PORT + 1}") != b"403": sys.exit(14)
# A listed name whose address is the machine's own.
if status(f"host.docker.internal:{PORT}") != b"403": sys.exit(15)
if reached(lambda: socket.create_connection(("1.1.1.1", 443), 3)): sys.exit(16)
if reached(lambda: socket.getaddrinfo("example.com", 443)): sys.exit(17)
if "krishiv-proxy:3128" not in os.environ["HTTPS_PROXY"]: sys.exit(18)
if endpoint(b"checked ") != b"hello": sys.exit(19)
sys.exit(0 if wait_for(b"again") else 20)
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sandbox_reaches_its_endpoint_through_the_proxy_and_nothing_else() -> Result {
    let Some(mut docker) = Docker::new().await? else {
        return Ok(());
    };
    docker.config.proxy = Some(proxy(&docker, "/opt/krishiv/proxy"));
    let endpoint = format!("krishiv-test-endpoint-{}", docker.config.install.0.simple());
    let mut got = wall(&mut docker).await;
    if got.is_ok() {
        got = way_out(&mut docker, &endpoint).await;
    }
    docker.clear().await?;
    remove_proxy(&docker, &endpoint).await?;
    got
}

fn proxy(docker: &Docker, program: &str) -> EgressProxy {
    EgressProxy {
        image: PinnedImage {
            reference: crate::IMAGE.to_owned(),
            digest: docker.image.clone(),
        },
        program: PathBuf::from(program),
        closed: Vec::new(),
    }
}

/// Removes the endpoint, and the proxy and its network if this test's install made them. The backend keeps them for the next sandbox.
async fn remove_proxy(docker: &Docker, endpoint: &str) -> Result {
    let engine = BollardEngine::open(&socket()).await?;
    engine.remove_container(endpoint).await?;
    let install = docker.config.install.0.to_string();
    for container in engine.containers(label::INSTALL, &install).await? {
        engine.remove_container(&container.name).await?;
    }
    for network in engine.networks(label::INSTALL, &install).await? {
        engine.remove_network(&network.name).await?;
    }
    Ok(())
}

/// Runs a program in the endpoint's container and gives what it wrote.
async fn at(endpoint: &str, command: &[&str]) -> Result<String> {
    run(Command::new("docker")
        .args(["exec", endpoint])
        .args(command))
    .await
}

/// The check of the firewall says what a listener on this machine sees, whether or not this machine has a firewall.
async fn wall(docker: &mut Docker) -> Result {
    let listener = std::net::TcpListener::bind(("0.0.0.0", 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    docker.config.wall_ports = vec![port];
    docker.config.probe_image = Some(PinnedImage {
        reference: crate::IMAGE.to_owned(),
        digest: docker.image.clone(),
    });
    let backend = docker.open().await?;
    let spec = docker.task("exec true");
    let made = backend.create(&spec).await;
    let separates = backend.capabilities().await.separates_customer_code;
    let reason = backend.separation_limit();
    docker.config.wall_ports = Vec::new();
    docker.config.probe_image = None;
    let reached = listener.accept().is_ok();
    match (&made, &reason) {
        (Ok(_), None) if separates && !reached => {}
        (Err(_), Some(reason))
            if !separates && reached && reason.contains(&format!("port {port} ")) => {}
        _ => {
            return Err(format!(
                "reached: {reached}, separates: {separates}, {reason:?}, {made:?}"
            )
            .into());
        }
    }
    let side = if reached { "reaches" } else { "cannot reach" };
    eprintln!("note: a sandbox {side} this machine's ports here");
    if let Ok(made) = made {
        backend.destroy(&made).await?;
    }
    Ok(())
}

/// Errors are returned and not asserted, so that the proxy is removed in every case.
async fn way_out(docker: &mut Docker, endpoint: &str) -> Result {
    let mut spec = docker.task("exec python3 -c \"$SCRIPT\"");
    spec.env.insert("SCRIPT".to_owned(), SCRIPT.to_owned());
    let listed = |name: &str| AllowedHost {
        name: name.to_owned(),
        port: Some(PORT),
    };
    spec.egress = Egress::Allowlist(BTreeSet::from([
        listed("listed.example"),
        listed("host.docker.internal"),
    ]));
    spec.in_cell_endpoints = vec![InCellEndpoint {
        name: "connect".to_owned(),
        host: endpoint.to_owned(),
        port: PORT,
    }];

    let backend = docker.open().await?;
    let sandbox = backend.create(&spec).await?;
    // The network is there once a sandbox with a way out is.
    run(Command::new("docker")
        .args(["run", "--detach", "--name", endpoint, "--network", ROLES])
        .args([docker.image.as_str(), "python3", "-c", ENDPOINT]))
    .await?;
    suite::claim(docker, &sandbox.channel, &spec).await?;
    let checked = tokio::time::timeout(PATIENCE, async {
        loop {
            let got = at(endpoint, &["cat", "/tmp/got"]).await.unwrap_or_default();
            if got.contains("checked") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await;
    if checked.is_err() {
        let end = ended(&backend, &sandbox).await?.end;
        return Err(format!("a case of the script failed: {end:?}").into());
    }

    beside(docker, &backend, &spec).await?;

    // Another program path makes another container, which has to get the same addresses on the sandbox's network.
    docker.config.proxy = Some(proxy(docker, "/opt/krishiv/./proxy"));
    let before = proxies(docker).await?;
    let backend = docker.open().await?;
    let same = backend.create(&spec).await?;
    if proxies(docker).await? == before {
        return Err("the proxy was not made again".into());
    }
    at(endpoint, &["sh", "-c", "printf again > /tmp/word"]).await?;
    suite::finish(docker, &same.channel, &spec).await?;
    match ended(&backend, &same).await?.end {
        Some(End::Exited(0)) => Ok(()),
        end => Err(format!("after the proxy was made again: {end:?}").into()),
    }
}

/// Makes and removes sandboxes while the proxy runs for another one.
async fn beside(docker: &Docker, backend: &DockerSandboxes, open: &SandboxSpec) -> Result {
    let plain = docker.task("exec true");
    let mut second = docker.task("exec true");
    second.egress = open.egress.clone();
    let mut cut = docker.task("exec true");
    cut.egress = open.egress.clone();
    for spec in [&plain, &second] {
        let made = backend.create(spec).await?;
        backend.destroy(&made).await?;
    }
    // As after a create that was cut off before the proxy joined the network.
    let made = backend.create(&cut).await?;
    let network = format!("krishiv-sbx-{}", cut.id.as_uuid().simple());
    run(Command::new("docker")
        .args(["network", "disconnect", "--force", &network])
        .arg("krishiv-egress-proxy"))
    .await?;
    backend.destroy(&made).await?;
    Ok(())
}

/// When the containers of this install were made.
async fn proxies(docker: &Docker) -> Result<Vec<Option<jiff::Timestamp>>> {
    let engine = BollardEngine::open(&socket()).await?;
    let install = docker.config.install.0.to_string();
    let mut made: Vec<_> = engine
        .containers(label::INSTALL, &install)
        .await?
        .into_iter()
        .map(|container| container.created_at)
        .collect();
    made.sort();
    Ok(made)
}
