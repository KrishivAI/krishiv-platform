// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sidecar's poster against a local TLS listener, with the outbound client's test certificate for `idp.test`:
//! the path, the token of the moment and the body arrive, the status decides whether the batch is kept, only the
//! given CA is trusted and only `https` is requested. The test dial reaches the local server (loopback itself is
//! refused by the address rule).

use std::error::Error;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use krishiv_platform_collector::post::{HttpPost, INGEST_PATH};
use krishiv_platform_collector::reader::Position;
use krishiv_platform_collector::run::{IngestBatch, Post as _, PostError};
use krishiv_platform_collector::sidecar::{self, Settings, SidecarError};
use krishiv_platform_outbound::client::DialFuture;
use krishiv_platform_outbound::{Dial, Resolve, ResolveFuture};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;
use tokio_rustls::TlsAcceptor;

type TestResult = Result<(), Box<dyn Error>>;

const CA: &[u8] = include_bytes!("../../krishiv-platform-outbound/tests/data/ca.der");
const CERT: &[u8] = include_bytes!("../../krishiv-platform-outbound/tests/data/server.der");
const KEY: &[u8] = include_bytes!("../../krishiv-platform-outbound/tests/data/server.key.der");

/// The listener's name resolves to a cluster address, as a service's name does.
#[derive(Debug)]
struct Cluster;

impl Resolve for Cluster {
    fn resolve<'a>(&'a self, _host: &'a str, port: u16) -> ResolveFuture<'a> {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 96, 0, 7)), port);
        Box::pin(async move { Ok::<_, io::Error>(vec![addr]) })
    }
}

#[derive(Debug)]
struct ToLocal(SocketAddr);

impl Dial for ToLocal {
    fn dial(&self, _addr: SocketAddr) -> DialFuture<'_> {
        Box::pin(TcpStream::connect(self.0))
    }
}

/// Answers every request with the status it is set to and keeps each request whole.
struct Listener {
    addr: SocketAddr,
    status: Arc<Mutex<u16>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Listener {
    async fn start() -> Result<Self, Box<dyn Error>> {
        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let addr = tcp.local_addr()?;
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(CERT.to_vec())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(KEY.to_vec())),
            )?;
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let status = Arc::new(Mutex::new(200));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (answer, kept) = (status.clone(), requests.clone());
        tokio::spawn(async move {
            while let Ok((stream, _)) = tcp.accept().await {
                let Ok(mut stream) = acceptor.accept(stream).await else {
                    continue;
                };
                let mut request = Vec::new();
                let mut chunk = [0u8; 4096];
                // The bodies here are a `final` batch without records: the request ends with its closing brace.
                while !request.ends_with(b"}") {
                    match stream.read(&mut chunk).await {
                        Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                        _ => break,
                    }
                }
                if let Ok(mut kept) = kept.lock() {
                    kept.push(String::from_utf8_lossy(&request).into_owned());
                }
                let status = answer.lock().map_or(500, |s| *s);
                let reply = format!(
                    "HTTP/1.1 {status} x\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                );
                let _ = stream.write_all(reply.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        Ok(Self {
            addr,
            status,
            requests,
        })
    }
}

fn empty_batch() -> IngestBatch {
    IngestBatch {
        records: Vec::new(),
        through: Position {
            generation: 1,
            line: 3,
        },
        final_batch: true,
        read_through: None,
        lost: None,
    }
}

fn test_roots() -> Result<RootCertStore, rustls::Error> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(CA.to_vec()))?;
    Ok(roots)
}

fn poster(
    runtime: &Runtime,
    roots: RootCertStore,
    listener: &Listener,
    token_file: std::path::PathBuf,
) -> Result<HttpPost, Box<dyn Error>> {
    Ok(HttpPost::with_parts(
        "https://idp.test/",
        roots,
        token_file,
        runtime.handle().clone(),
        Arc::new(Cluster),
        Arc::new(ToLocal(listener.addr)),
    )?)
}

#[test]
fn a_batch_carries_the_token_of_the_moment_and_the_status_decides() -> TestResult {
    let runtime = tokio::runtime::Runtime::new()?;
    let listener = runtime.block_on(Listener::start())?;
    let dir = tempfile::tempdir()?;
    let token = dir.path().join("token");
    let mut post = poster(&runtime, test_roots()?, &listener, token.clone())?;

    // No token yet: nothing is sent and the batch is kept.
    assert!(matches!(
        post.post(&empty_batch()),
        Err(PostError::Unavailable(_))
    ));

    std::fs::write(&token, "first\n")?;
    post.post(&empty_batch())?;
    assert_eq!(post.last_error(), None);

    std::fs::write(&token, "second\n")?;
    for (status, refused) in [
        (400, true),
        (403, true),
        (404, true),
        (401, false),
        (429, false),
        (503, false),
    ] {
        *listener.status.lock().map_err(|_| "lock")? = status;
        let result = post.post(&empty_batch());
        match result {
            Err(PostError::Refused(_)) => assert!(refused, "{status}"),
            Err(PostError::Unavailable(_)) => assert!(!refused, "{status}"),
            Ok(()) => return Err(format!("{status} was accepted").into()),
        }
        assert!(post.last_error().is_some());
    }

    let requests = listener.requests.lock().map_err(|_| "lock")?;
    let first = requests.first().ok_or("no request")?;
    assert!(first.starts_with(&format!("POST {INGEST_PATH} HTTP/1.1\r\n")));
    assert!(first.contains("authorization: Bearer first\r\n"));
    assert!(first.ends_with(&serde_json::to_string(&empty_batch())?));
    assert!(
        requests
            .last()
            .is_some_and(|r| r.contains("Bearer second\r\n"))
    );
    Ok(())
}

#[test]
fn a_listener_of_another_authority_is_not_posted_to() -> TestResult {
    let runtime = tokio::runtime::Runtime::new()?;
    let listener = runtime.block_on(Listener::start())?;
    let dir = tempfile::tempdir()?;
    let token = dir.path().join("token");
    std::fs::write(&token, "secret")?;
    let mut post = poster(&runtime, RootCertStore::empty(), &listener, token)?;

    let Err(PostError::Unavailable(said)) = post.post(&empty_batch()) else {
        return Err("the batch was not held back".into());
    };
    assert!(!said.contains("secret"));
    assert!(listener.requests.lock().map_err(|_| "lock")?.is_empty());
    Ok(())
}

#[test]
fn only_an_https_address_and_a_ca_file_with_a_certificate_are_taken() -> TestResult {
    let runtime = tokio::runtime::Runtime::new()?;
    let dir = tempfile::tempdir()?;
    let ca = dir.path().join("ca.pem");
    std::fs::write(&ca, "no certificate here")?;
    let token = dir.path().join("token");
    for base in ["https://idp.test", "http://idp.test"] {
        assert!(HttpPost::new(base, &ca, token.clone(), runtime.handle().clone()).is_err());
    }
    assert!(
        HttpPost::with_parts(
            "http://idp.test",
            test_roots()?,
            token,
            runtime.handle().clone(),
            Arc::new(Cluster),
            Arc::new(ToLocal(SocketAddr::from(([127, 0, 0, 1], 1)))),
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn the_settings_come_from_the_variables_and_name_the_missing_one() -> TestResult {
    let all = |name: &str| Some(format!("/x/{name}"));
    let settings = Settings::read(all)?;
    assert_eq!(
        settings.token_file,
        std::path::PathBuf::from(format!("/x/{}/token", sidecar::TOKEN_DIR))
    );
    let missing = Settings::read(|name| all(name).filter(|_| name != sidecar::EVENTS));
    assert!(matches!(missing, Err(SidecarError::Unset(sidecar::EVENTS))));
    Ok(())
}
