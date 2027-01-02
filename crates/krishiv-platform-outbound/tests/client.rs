// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The outbound client against a local server: the connection goes to the checked address and nowhere for a
//! refused one, TLS verifies the certificate and the name, a `3xx` is an answer unless the caller follows, each
//! hop is checked again, and the deadline and body limit hold. The test resolver names public addresses and the
//! test dial reaches the local server instead (loopback itself is refused by the rule).

use std::collections::HashMap;
use std::error::Error;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::header::{AUTHORIZATION, COOKIE, PROXY_AUTHORIZATION};
use http::{HeaderMap, HeaderValue, StatusCode};
use krishiv_platform_outbound::client::{self, DialFuture, tls_config, webpki_roots};
use krishiv_platform_outbound::{
    Client, Dial, Egress, Http, Limits, OutboundError, Request, Resolve, ResolveFuture, Rules,
};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

type TestResult = Result<(), Box<dyn Error>>;

const CA: &[u8] = include_bytes!("data/ca.der");
const CERT: &[u8] = include_bytes!("data/server.der");
const KEY: &[u8] = include_bytes!("data/server.key.der");

/// A public address the test names resolve to.
const PUBLIC: &str = "93.184.216.34";

#[derive(Debug)]
struct Names(HashMap<&'static str, IpAddr>);

impl Resolve for Names {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a> {
        let answer = self.0.get(host).map(|ip| vec![SocketAddr::new(*ip, port)]);
        Box::pin(async move { answer.ok_or_else(|| io::Error::other("unknown name")) })
    }
}

/// Reaches the local server whatever the checked address; records the addresses it was given.
#[derive(Debug)]
struct ToLocal {
    server: SocketAddr,
    dialed: Mutex<Vec<SocketAddr>>,
}

impl Dial for ToLocal {
    fn dial(&self, addr: SocketAddr) -> DialFuture<'_> {
        if let Ok(mut dialed) = self.dialed.lock() {
            dialed.push(addr);
        }
        Box::pin(TcpStream::connect(self.server))
    }
}

/// A local server: answers each request by its path from `routes`; `/hang` never answers. Keeps each request head.
struct Server {
    addr: SocketAddr,
    heads: Arc<Mutex<Vec<String>>>,
}

impl Server {
    async fn start(tls: bool, routes: Vec<(&'static str, String)>) -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let heads = Arc::new(Mutex::new(Vec::new()));
        let acceptor = if tls {
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let config = rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()?
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from(CERT.to_vec())],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(KEY.to_vec())),
                )?;
            Some(TlsAcceptor::from(Arc::new(config)))
        } else {
            None
        };
        let routes: Arc<HashMap<&'static str, String>> = Arc::new(routes.into_iter().collect());
        let kept = heads.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let (routes, kept, acceptor) = (routes.clone(), kept.clone(), acceptor.clone());
                tokio::spawn(async move {
                    match acceptor {
                        Some(acceptor) => {
                            if let Ok(tls) = acceptor.accept(tcp).await {
                                serve(tls, &routes, &kept).await;
                            }
                        }
                        None => serve(tcp, &routes, &kept).await,
                    }
                });
            }
        });
        Ok(Self { addr, heads })
    }

    fn heads(&self) -> Vec<String> {
        self.heads.lock().map(|h| h.clone()).unwrap_or_default()
    }
}

async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    routes: &HashMap<&'static str, String>,
    kept: &Mutex<Vec<String>>,
) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte).await {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let path = head
        .split(' ')
        .nth(1)
        .and_then(|target| target.split('?').next())
        .unwrap_or_default()
        .to_owned();
    if let Ok(mut kept) = kept.lock() {
        kept.push(head);
    }
    if path == "/hang" {
        tokio::time::sleep(Duration::from_secs(60)).await;
        return;
    }
    let answer = routes
        .get(path.as_str())
        .cloned()
        .unwrap_or_else(|| ok("not found").replace("200 OK", "404 Not Found"));
    let _ = stream.write_all(answer.as_bytes()).await;
    let _ = stream.shutdown().await;
}

fn ok(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn redirect(to: &str) -> String {
    format!(
        "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

struct Setup {
    client: Client,
    dial: Arc<ToLocal>,
}

fn setup(
    server: &Server,
    roots: RootCertStore,
    http: Http,
    limits: Limits,
) -> Result<Setup, Box<dyn Error>> {
    let public: IpAddr = PUBLIC.parse()?;
    let names = Names(HashMap::from([
        ("idp.test", public),
        ("other.test", public),
        ("inside.test", "10.1.2.3".parse()?),
    ]));
    let dial = Arc::new(ToLocal {
        server: server.addr,
        dialed: Mutex::new(Vec::new()),
    });
    let rules = Rules {
        egress: Egress::default(),
        http,
    };
    let client = Client::with_parts(
        rules,
        limits,
        Arc::new(names),
        dial.clone(),
        tls_config(roots)?,
    );
    Ok(Setup { client, dial })
}

fn test_roots() -> Result<RootCertStore, Box<dyn Error>> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(CA.to_vec()))?;
    Ok(roots)
}

fn dialed(setup: &Setup) -> Vec<SocketAddr> {
    setup
        .dial
        .dialed
        .lock()
        .map(|d| d.clone())
        .unwrap_or_default()
}

#[tokio::test]
async fn https_goes_to_the_checked_address_and_verifies_the_name() -> TestResult {
    let server = Server::start(
        true,
        vec![("/.well-known/openid-configuration", ok("{\"a\":1}"))],
    )
    .await?;
    let setup = setup(&server, test_roots()?, Http::Never, Limits::default())?;

    let answer = setup
        .client
        .send(&Request::get(
            "https://IDP.test/.well-known/openid-configuration?x=1",
        ))
        .await?;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(&answer.body[..], b"{\"a\":1}");
    assert_eq!(dialed(&setup), vec![format!("{PUBLIC}:443").parse()?]);
    let heads = server.heads();
    let head = heads.first().ok_or("one request")?.to_ascii_lowercase();
    assert!(
        head.starts_with("get /.well-known/openid-configuration?x=1 http/1.1\r\n"),
        "{head}"
    );
    assert!(head.contains("\r\nhost: idp.test\r\n"), "{head}");
    assert!(head.contains("\r\nconnection: close\r\n"), "{head}");
    assert!(
        head.contains(&format!("\r\nuser-agent: {}\r\n", client::AGENT)),
        "{head}"
    );
    Ok(())
}

#[tokio::test]
async fn an_untrusted_certificate_or_another_name_is_refused() -> TestResult {
    let server = Server::start(true, vec![("/", ok("x"))]).await?;

    let public_roots = setup(&server, webpki_roots(), Http::Never, Limits::default())?;
    let untrusted = public_roots
        .client
        .send(&Request::get("https://idp.test/"))
        .await;
    assert!(
        matches!(untrusted, Err(OutboundError::Tls(_))),
        "{untrusted:?}"
    );

    let ours = setup(&server, test_roots()?, Http::Never, Limits::default())?;
    let other = ours.client.send(&Request::get("https://other.test/")).await;
    assert!(matches!(other, Err(OutboundError::Tls(_))), "{other:?}");
    assert!(server.heads().is_empty(), "no request went out");
    Ok(())
}

#[tokio::test]
async fn a_refused_address_is_never_dialed() -> TestResult {
    let server = Server::start(false, vec![("/", ok("x"))]).await?;
    let setup = setup(&server, test_roots()?, Http::Always, Limits::default())?;
    for url in [
        "http://inside.test/",
        "http://127.0.0.1/",
        "http://[::1]/",
        "https://unknown.test/",
    ] {
        let refused = setup.client.send(&Request::get(url)).await;
        assert!(
            matches!(
                refused,
                Err(OutboundError::Refused { .. } | OutboundError::Unresolved { .. })
            ),
            "{url}: {refused:?}"
        );
    }
    let plain = setup.setup_without_http(&server)?;
    let http = plain.client.send(&Request::get("http://idp.test/")).await;
    assert!(matches!(http, Err(OutboundError::BadUrl(_))), "{http:?}");
    assert!(dialed(&setup).is_empty() && dialed(&plain).is_empty());
    Ok(())
}

impl Setup {
    fn setup_without_http(&self, server: &Server) -> Result<Setup, Box<dyn Error>> {
        setup(server, test_roots()?, Http::Never, Limits::default())
    }
}

#[tokio::test]
async fn a_redirect_is_an_answer_unless_followed_and_each_hop_is_checked() -> TestResult {
    let server = Server::start(
        false,
        vec![
            ("/a", redirect("/b")),
            ("/b", redirect("http://other.test/c")),
            ("/c", ok("end")),
            ("/inside", redirect("http://inside.test/c")),
            ("/loop", redirect("/loop")),
            (
                "/nowhere",
                "HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n".to_owned(),
            ),
        ],
    )
    .await?;
    let setup = setup(&server, test_roots()?, Http::Always, Limits::default())?;

    let once = setup
        .client
        .send(&Request::get("http://idp.test/a"))
        .await?;
    assert_eq!(once.status, StatusCode::FOUND);
    assert_eq!(server.heads().len(), 1);

    let followed = setup
        .client
        .get_following("http://idp.test/a", &HeaderMap::new())
        .await?;
    assert_eq!(followed.status, StatusCode::OK);
    assert_eq!(&followed.body[..], b"end");
    assert_eq!(followed.url.as_str(), "http://other.test/c");

    // The caller's credentials go to the first origin only; other headers follow every hop.
    let mut credentials = HeaderMap::new();
    credentials.insert(AUTHORIZATION, HeaderValue::from_static("Bearer t0ken"));
    credentials.insert(COOKIE, HeaderValue::from_static("c=1"));
    credentials.insert(PROXY_AUTHORIZATION, HeaderValue::from_static("Basic eA=="));
    credentials.insert("x-keep", HeaderValue::from_static("1"));
    let before = server.heads().len();
    setup
        .client
        .get_following("http://idp.test/a", &credentials)
        .await?;
    let hops: Vec<String> = server.heads()[before..]
        .iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    assert_eq!(hops.len(), 3);
    for (hop, same_origin) in hops.iter().zip([true, true, false]) {
        for name in [
            "authorization: bearer",
            "cookie: c=1",
            "proxy-authorization:",
        ] {
            assert_eq!(hop.contains(&format!("\r\n{name}")), same_origin, "{hop}");
        }
        assert!(hop.contains("\r\nx-keep: 1\r\n"), "{hop}");
    }

    let inside = setup
        .client
        .get_following("http://idp.test/inside", &HeaderMap::new())
        .await;
    assert!(
        matches!(inside, Err(OutboundError::Refused { .. })),
        "{inside:?}"
    );

    let before = server.heads().len();
    let looping = setup
        .client
        .get_following("http://idp.test/loop", &HeaderMap::new())
        .await;
    assert!(
        matches!(looping, Err(OutboundError::Http(_))),
        "{looping:?}"
    );
    assert_eq!(server.heads().len() - before, client::MAX_REDIRECTS + 1);

    let nowhere = setup
        .client
        .get_following("http://idp.test/nowhere", &HeaderMap::new())
        .await;
    assert!(
        matches!(nowhere, Err(OutboundError::Http(_))),
        "{nowhere:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_hop_never_leaves_https() -> TestResult {
    let server = Server::start(true, vec![("/down", redirect("http://idp.test/c"))]).await?;
    let setup = setup(&server, test_roots()?, Http::Always, Limits::default())?;
    let down = setup
        .client
        .get_following("https://idp.test/down", &HeaderMap::new())
        .await;
    assert!(matches!(down, Err(OutboundError::Http(_))), "{down:?}");
    assert_eq!(server.heads().len(), 1, "the http hop is never sent");
    Ok(())
}

/// Answers a public address the first time a name is asked and `127.0.0.1` every later time; counts the calls.
#[derive(Debug, Default)]
struct Rebinding(Mutex<HashMap<String, usize>>);

impl Resolve for Rebinding {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a> {
        let calls = self.0.lock().map_or(usize::MAX, |mut calls| {
            let n = calls.entry(host.to_owned()).or_default();
            *n += 1;
            *n
        });
        let ip: IpAddr = if calls == 1 {
            IpAddr::from([93, 184, 216, 34])
        } else {
            IpAddr::from([127, 0, 0, 1])
        };
        Box::pin(async move { Ok(vec![SocketAddr::new(ip, port)]) })
    }
}

#[tokio::test]
async fn a_name_that_changes_its_answer_is_resolved_once_per_exchange() -> TestResult {
    let server = Server::start(
        false,
        vec![("/x", redirect("http://other.test/c")), ("/c", ok("end"))],
    )
    .await?;
    for following in [false, true] {
        let resolver = Arc::new(Rebinding::default());
        let dial = Arc::new(ToLocal {
            server: server.addr,
            dialed: Mutex::new(Vec::new()),
        });
        let client = Client::with_parts(
            Rules {
                egress: Egress::default(),
                http: Http::Always,
            },
            Limits::default(),
            resolver.clone(),
            dial.clone(),
            tls_config(test_roots()?)?,
        );
        let answer = if following {
            client
                .get_following("http://idp.test/x", &HeaderMap::new())
                .await?
        } else {
            client.send(&Request::get("http://idp.test/x")).await?
        };
        let calls = resolver.0.lock().map(|c| c.clone()).unwrap_or_default();
        let dialed = dial.dialed.lock().map(|d| d.clone()).unwrap_or_default();
        let public: SocketAddr = format!("{PUBLIC}:80").parse()?;
        if following {
            assert_eq!(answer.status, StatusCode::OK);
            assert_eq!(
                calls,
                HashMap::from([("idp.test".to_owned(), 1), ("other.test".to_owned(), 1)])
            );
            assert_eq!(dialed, vec![public, public]);
        } else {
            assert_eq!(answer.status, StatusCode::FOUND);
            assert_eq!(calls, HashMap::from([("idp.test".to_owned(), 1)]));
            assert_eq!(dialed, vec![public]);
        }
    }
    Ok(())
}

#[tokio::test]
async fn the_body_limit_and_the_deadline_hold() -> TestResult {
    let chunked = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{0}\r\n{1}\r\n{0}\r\n{1}\r\n0\r\n\r\n",
        "8", "12345678"
    );
    let server = Server::start(
        false,
        vec![
            ("/declared", ok("0123456789abcdef")),
            ("/chunked", chunked),
            ("/small", ok("0123")),
        ],
    )
    .await?;
    let limits = Limits {
        deadline: Duration::from_millis(300),
        max_body: 10,
    };
    let setup = setup(&server, test_roots()?, Http::Always, limits)?;

    for path in ["/declared", "/chunked"] {
        let long = setup
            .client
            .send(&Request::get(format!("http://idp.test{path}")))
            .await;
        assert!(
            matches!(long, Err(OutboundError::TooLarge(10))),
            "{path}: {long:?}"
        );
    }
    let small = setup
        .client
        .send(&Request::get("http://idp.test/small"))
        .await?;
    assert_eq!(&small.body[..], b"0123");

    let started = std::time::Instant::now();
    let hung = setup
        .client
        .send(&Request::get("http://idp.test/hang"))
        .await;
    assert!(matches!(hung, Err(OutboundError::Deadline(_))), "{hung:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
    Ok(())
}
