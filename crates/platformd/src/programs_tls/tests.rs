// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The listener's settings, limits, handshakes and certificate changes, over real sockets.

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;

use axum::routing::get;
use krishiv_platform_identity::authority::PROGRAM_LIFE;
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use super::*;
use crate::serve::LISTEN_MAPPED_ADDRESS;

/// One setting: name and value.
type Var<'a> = (&'a str, &'a str);

type Res = Result<(), Box<dyn std::error::Error>>;

const INSTALL: &str = "6f1c2a8e-4b4d-4c55-9a3e-2f43d8d1c001";
const NAME: &str = "platformd-programs";

fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    move |name| map.get(name).cloned()
}

fn refusal(result: Result<Option<ProgramsTlsConfig>, ServeError>) -> String {
    match result {
        Err(ServeError::Config(text)) => text,
        other => format!("not a config refusal: {other:?}"),
    }
}

const PUBLIC: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080);

#[test]
fn unset_or_empty_is_no_listener() -> Res {
    assert_eq!(ProgramsTlsConfig::from_vars(vars(&[]), &[], true)?, None);
    let empty = vars(&[(LISTEN_PROGRAMS_TLS, "")]);
    assert_eq!(ProgramsTlsConfig::from_vars(empty, &[], true)?, None);
    Ok(())
}

#[test]
fn a_wildcard_address_with_names_is_taken() -> Res {
    let config = ProgramsTlsConfig::from_vars(
        vars(&[
            (LISTEN_PROGRAMS_TLS, "0.0.0.0:8443"),
            (
                LISTEN_PROGRAMS_TLS_NAMES,
                "platformd-programs.krishiv.svc,platformd-programs",
            ),
        ]),
        &[("KRISHIV_LISTEN_PUBLIC", PUBLIC)],
        true,
    )?
    .ok_or("no config")?;
    assert_eq!(config.addr, "0.0.0.0:8443".parse()?);
    assert_eq!(
        config.names.names(),
        ["platformd-programs.krishiv.svc", "platformd-programs"]
    );
    Ok(())
}

#[test]
fn bad_settings_are_refused_by_name() {
    let names = (LISTEN_PROGRAMS_TLS_NAMES, NAME);
    let others = [("KRISHIV_LISTEN_PUBLIC", PUBLIC)];
    let cases: [(&[Var<'_>], bool, &str); 7] = [
        (
            &[(LISTEN_PROGRAMS_TLS, "localhost:8443"), names],
            true,
            LISTEN_NOT_IP,
        ),
        (
            &[(LISTEN_PROGRAMS_TLS, "[::ffff:127.0.0.1]:8443"), names],
            true,
            LISTEN_MAPPED_ADDRESS,
        ),
        (
            &[(LISTEN_PROGRAMS_TLS, "127.0.0.1:8080"), names],
            true,
            LISTEN_ADDRESS_TAKEN,
        ),
        (
            &[(LISTEN_PROGRAMS_TLS, "0.0.0.0:8080"), names],
            true,
            LISTEN_ADDRESS_TAKEN,
        ),
        (
            &[(LISTEN_PROGRAMS_TLS, "0.0.0.0:8443"), names],
            false,
            AUTHORITY_DIR,
        ),
        (
            &[(LISTEN_PROGRAMS_TLS, "0.0.0.0:8443")],
            true,
            "programs_tls_names_invalid",
        ),
        (
            &[
                (LISTEN_PROGRAMS_TLS, "0.0.0.0:8443"),
                (LISTEN_PROGRAMS_TLS_NAMES, "Not A Name"),
            ],
            true,
            "programs_tls_names_invalid",
        ),
    ];
    for (pairs, has_authority, word) in cases {
        let text = refusal(ProgramsTlsConfig::from_vars(
            vars(pairs),
            &others,
            has_authority,
        ));
        assert!(text.contains(word), "{pairs:?}: {text}");
    }
}

#[test]
fn the_root_file_is_an_absolute_path_beside_the_listener() -> Res {
    let listener = [
        (LISTEN_PROGRAMS_TLS, "0.0.0.0:8443"),
        (LISTEN_PROGRAMS_TLS_NAMES, NAME),
    ];
    let config = ProgramsTlsConfig::from_vars(vars(&listener), &[], true)?.ok_or("no config")?;
    assert_eq!(config.root_file, None);
    let with = |path: &'static str| {
        let mut pairs = listener.to_vec();
        pairs.push((INSTALL_ROOT_FILE, path));
        vars(&pairs)
    };
    let config = ProgramsTlsConfig::from_vars(with("/run/krishiv/root.pem"), &[], true)?
        .ok_or("no config")?;
    assert_eq!(
        config.root_file.as_deref(),
        Some(Path::new("/run/krishiv/root.pem"))
    );
    let text = refusal(ProgramsTlsConfig::from_vars(with("root.pem"), &[], true));
    assert!(text.contains("not an absolute path"), "{text}");
    let alone = vars(&[(INSTALL_ROOT_FILE, "/run/krishiv/root.pem")]);
    let text = refusal(ProgramsTlsConfig::from_vars(alone, &[], true));
    assert!(text.contains(LISTEN_PROGRAMS_TLS), "{text}");
    Ok(())
}

#[test]
fn collisions_are_one_port_and_one_address_or_a_wildcard() -> Res {
    let at = |text: &str| text.parse::<SocketAddr>();
    assert!(collides(at("127.0.0.1:1")?, at("127.0.0.1:1")?));
    assert!(collides(at("0.0.0.0:1")?, at("127.0.0.1:1")?));
    assert!(collides(at("127.0.0.1:1")?, at("[::]:1")?));
    assert!(!collides(at("127.0.0.1:1")?, at("127.0.0.1:2")?));
    assert!(!collides(at("127.0.0.1:1")?, at("10.0.0.1:1")?));
    Ok(())
}

#[test]
fn limits_count_per_peer_then_unproven_then_total() {
    let caps = Arc::new(Caps::default());
    let one = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    let mut held: Vec<Place> = (0..PER_PEER).filter_map(|_| caps.admit(one).ok()).collect();
    assert_eq!(held.len(), PER_PEER);
    assert_eq!(caps.admit(one).err(), Some("peer_cap"));
    // A proven connection gives its unproven place, and its peer's count, back.
    if let Some(place) = held.first_mut() {
        place.unproven = None;
    }
    assert!(caps.admit(one).is_ok_and(|place| place.unproven.is_some()));

    let caps = Arc::new(Caps::default());
    let mut held = Vec::new();
    for n in 0..UNPROVEN {
        let peer = IpAddr::V6(Ipv6Addr::new(
            0xfd00,
            0,
            0,
            0,
            0,
            0,
            0,
            u16::try_from(n).unwrap_or(0),
        ));
        held.extend(caps.admit(peer).ok());
    }
    assert_eq!(held.len(), UNPROVEN);
    assert_eq!(caps.admit(one).err(), Some("unproven_cap"));
    for place in &mut held {
        place.unproven = None;
    }
    assert!(caps.peers.lock().is_ok_and(|peers| peers.is_empty()));
    // Proven connections fill the total.
    while held.len() < TOTAL {
        let Ok(mut place) = caps.admit(one) else {
            break;
        };
        place.unproven = None;
        held.push(place);
    }
    assert_eq!(held.len(), TOTAL);
    assert_eq!(caps.admit(one).err(), Some("cap"));
}

/// A listener serving `/` (whether the request carried a client leaf) with `authority`'s certificates installed.
struct Served {
    addr: SocketAddr,
    tls: Arc<ProgramsTls>,
    installed: Installed,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<io::Result<()>>,
}

async fn served(authority: Option<&Authority>) -> Result<Served, Box<dyn std::error::Error>> {
    let tls = ProgramsTls::new(ListenerNames::parse(NAME)?);
    let mut installed = Installed::default();
    if let Some(authority) = authority {
        tls.install(&mut installed, authority, 0, SystemTime::now())?;
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    let router = Router::new().route(
        "/",
        get(|leaf: Option<axum::Extension<PeerLeaf>>| async move {
            if leaf.is_some() { "leaf" } else { "none" }
        }),
    );
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let (stopping, stop) = watch::channel(false);
    let shutdown = async move {
        let _ = stop_rx.await;
        stopping.send_replace(true);
    };
    let task = tokio::spawn({
        let tls = Arc::clone(&tls);
        async move {
            let metrics = Metrics::new();
            tls.accept(listener, router, &metrics, stop, shutdown).await
        }
    });
    Ok(Served {
        addr,
        tls,
        installed,
        stop: Some(stop_tx),
        task,
    })
}

impl Served {
    async fn stop(mut self) -> Res {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        timeout(Duration::from_secs(15), self.task).await???;
        Ok(())
    }
}

/// A TLS 1.3 client trusting `authority`'s root, presenting `client` when given.
fn client_config(authority: &Authority, client: Option<&Issued>) -> io::Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(authority.root_pem().as_bytes()) {
        roots
            .add(cert.map_err(io::Error::other)?)
            .map_err(io::Error::other)?;
    }
    let builder = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(io::Error::other)?
        .with_root_certificates(roots);
    let mut config = match client {
        Some(issued) => {
            let chain = CertificateDer::pem_slice_iter(issued.chain_pem.as_bytes())
                .collect::<Result<Vec<_>, _>>()
                .map_err(io::Error::other)?;
            let key = PrivateKeyDer::from_pem_slice(issued.key_pem.as_bytes())
                .map_err(io::Error::other)?;
            builder
                .with_client_auth_cert(chain, key)
                .map_err(io::Error::other)?
        }
        None => builder.with_no_client_auth(),
    };
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

async fn dial(addr: SocketAddr, config: Arc<ClientConfig>) -> io::Result<TlsStream<TcpStream>> {
    let stream = TcpStream::connect(addr).await?;
    let name = ServerName::try_from(NAME).map_err(io::Error::other)?;
    TlsConnector::from(config).connect(name, stream).await
}

async fn connect(
    addr: SocketAddr,
    authority: &Authority,
    client: Option<&Issued>,
) -> io::Result<TlsStream<TcpStream>> {
    dial(addr, client_config(authority, client)?).await
}

/// The first answer's body on a connection presenting `client`; `None` when the listener refuses it.
async fn outcome(addr: SocketAddr, authority: &Authority, client: &Issued) -> Option<String> {
    // TLS 1.3: the client learns of the refusal at its first read.
    let mut stream = connect(addr, authority, Some(client)).await.ok()?;
    get_root(&mut stream)
        .await
        .ok()
        .filter(|body| !body.is_empty())
}

/// The server's leaf on `stream`.
fn server_leaf(stream: &TlsStream<TcpStream>) -> Option<CertificateDer<'static>> {
    stream.get_ref().1.peer_certificates()?.first().cloned()
}

/// One `GET /` on `stream`; the answer's body, read up to the end of the answer.
async fn get_root(stream: &mut TlsStream<TcpStream>) -> io::Result<String> {
    stream
        .write_all(b"GET / HTTP/1.1\r\nhost: platformd-programs\r\n\r\n")
        .await?;
    let mut answer = Vec::new();
    let mut buf = [0_u8; 1024];
    loop {
        let n = timeout(Duration::from_secs(5), stream.read(&mut buf))
            .await
            .map_err(io::Error::other)??;
        if n == 0 {
            break;
        }
        answer.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&answer);
        if text.ends_with("leaf") || text.ends_with("none") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&answer).into_owned();
    Ok(text
        .rsplit("\r\n\r\n")
        .next()
        .unwrap_or_default()
        .to_owned())
}

/// Whether the server closed `stream` within a few seconds.
async fn closed(stream: &mut TlsStream<TcpStream>) -> bool {
    closed_within(stream, Duration::from_secs(5)).await
}

async fn closed_within(stream: &mut TlsStream<TcpStream>, wait: Duration) -> bool {
    let mut buf = [0_u8; 64];
    matches!(
        timeout(wait, stream.read(&mut buf)).await,
        Ok(Ok(0) | Err(_))
    )
}

#[tokio::test]
async fn without_a_client_certificate_one_answer_then_the_connection_closes() -> Res {
    let authority = Authority::create(INSTALL, SystemTime::now())?;
    let served = served(Some(&authority)).await?;
    let mut stream = connect(served.addr, &authority, None).await?;
    assert_eq!(get_root(&mut stream).await?, "none");
    assert!(closed(&mut stream).await);
    served.stop().await
}

#[tokio::test]
async fn a_program_leaf_reaches_the_router_and_keeps_its_connection() -> Res {
    let authority = Authority::create(INSTALL, SystemTime::now())?;
    let served = served(Some(&authority)).await?;
    let program = authority.issue_program("platform-mcp", SystemTime::now())?;
    let mut stream = connect(served.addr, &authority, Some(&program)).await?;
    assert_eq!(get_root(&mut stream).await?, "leaf");
    assert_eq!(get_root(&mut stream).await?, "leaf");
    served.stop().await
}

#[tokio::test]
async fn a_leaf_of_another_issuer_fails_the_handshake() -> Res {
    let authority = Authority::create(INSTALL, SystemTime::now())?;
    let other = Authority::create(INSTALL, SystemTime::now())?;
    let served = served(Some(&authority)).await?;
    let foreign = other.issue_program("platform-mcp", SystemTime::now())?;
    assert_eq!(outcome(served.addr, &authority, &foreign).await, None);
    served.stop().await
}

#[tokio::test]
async fn before_the_authority_is_read_handshakes_fail_and_ask_for_it() -> Res {
    let authority = Authority::create(INSTALL, SystemTime::now())?;
    let served = served(None).await?;
    let tls = Arc::clone(&served.tls);
    let asked = tls.cert.missing.notified();
    tokio::pin!(asked);
    asked.as_mut().enable();
    assert!(connect(served.addr, &authority, None).await.is_err());
    timeout(Duration::from_secs(5), asked).await?;
    served.stop().await
}

#[tokio::test]
async fn a_new_program_issuing_key_closes_open_connections() -> Res {
    let authority = Authority::create(INSTALL, SystemTime::now())?;
    let mut served = served(Some(&authority)).await?;
    let program = authority.issue_program("platform-mcp", SystemTime::now())?;
    let mut stream = connect(served.addr, &authority, Some(&program)).await?;
    assert_eq!(get_root(&mut stream).await?, "leaf");
    let next = Authority::create(INSTALL, SystemTime::now())?;
    let tls = Arc::clone(&served.tls);
    tls.install(&mut served.installed, &next, 0, SystemTime::now())?;
    assert!(closed(&mut stream).await);
    // New handshakes take the new authority's leaves and its server certificate.
    let program = next.issue_program("platform-mcp", SystemTime::now())?;
    let mut stream = connect(served.addr, &next, Some(&program)).await?;
    assert_eq!(get_root(&mut stream).await?, "leaf");
    served.stop().await
}

#[test]
fn the_server_certificate_is_issued_again_when_due_or_after_a_renewal() -> Res {
    let now = SystemTime::now();
    let authority = Authority::create(INSTALL, now)?;
    let tls = ProgramsTls::new(ListenerNames::parse(NAME)?);
    let mut installed = Installed::default();
    tls.install(&mut installed, &authority, 0, now)?;
    let first = tls.cert.current().ok_or("no certificate")?;
    tls.install(&mut installed, &authority, 0, now)?;
    assert!(Arc::ptr_eq(&first, &tls.cert.current().ok_or("none")?));
    tls.install(&mut installed, &authority, 1, now)?;
    let second = tls.cert.current().ok_or("none")?;
    assert!(!Arc::ptr_eq(&first, &second));
    let end = installed.not_after.ok_or("no end")?;
    let late = end - RENEW_LEFT + Duration::from_secs(1);
    tls.install(&mut installed, &authority, 1, late)?;
    assert!(!Arc::ptr_eq(&second, &tls.cert.current().ok_or("none")?));
    Ok(())
}

#[tokio::test]
async fn a_member_server_leaf_is_refused_as_a_client_certificate() -> Res {
    let authority = Authority::create(INSTALL, SystemTime::now())?;
    let served = served(Some(&authority)).await?;
    let member =
        authority.issue_member_server("m-1", &ListenerNames::parse(NAME)?, SystemTime::now())?;
    assert_eq!(outcome(served.addr, &authority, &member).await, None);
    served.stop().await
}

#[tokio::test]
async fn an_expired_program_leaf_is_refused() -> Res {
    let past = SystemTime::now() - 3 * PROGRAM_LIFE;
    let authority = Authority::create(INSTALL, past)?;
    let served = served(Some(&authority)).await?;
    let issued = SystemTime::now() - PROGRAM_LIFE - Duration::from_secs(600);
    let expired = authority.issue_program("platform-mcp", issued)?;
    assert_eq!(outcome(served.addr, &authority, &expired).await, None);
    served.stop().await
}

#[tokio::test]
async fn a_connection_closes_when_its_client_leaf_ends() -> Res {
    let past = SystemTime::now() - 3 * PROGRAM_LIFE;
    let authority = Authority::create(INSTALL, past)?;
    let served = served(Some(&authority)).await?;
    // Certificate times are whole seconds: the leaf has between nine and ten seconds left, which the handshake and the
    // first answer must fit into on a loaded machine.
    let issued = SystemTime::now() - PROGRAM_LIFE + Duration::from_secs(10);
    let program = authority.issue_program("platform-mcp", issued)?;
    let mut stream = connect(served.addr, &authority, Some(&program)).await?;
    assert_eq!(get_root(&mut stream).await?, "leaf");
    assert!(closed_within(&mut stream, Duration::from_secs(20)).await);
    served.stop().await
}

#[tokio::test]
async fn a_second_connection_does_not_resume_the_first_session() -> Res {
    let authority = Authority::create(INSTALL, SystemTime::now())?;
    let served = served(Some(&authority)).await?;
    let program = authority.issue_program("platform-mcp", SystemTime::now())?;
    let config = client_config(&authority, Some(&program))?;
    // One client configuration, so a ticket the first connection was given would be offered again.
    for _ in 0..2 {
        let mut stream = dial(served.addr, Arc::clone(&config)).await?;
        assert_eq!(get_root(&mut stream).await?, "leaf");
        assert_eq!(
            stream.get_ref().1.handshake_kind(),
            Some(rustls::HandshakeKind::Full)
        );
    }
    served.stop().await
}

#[tokio::test]
async fn connections_still_in_their_handshake_count_against_the_peer() -> Res {
    let authority = Authority::create(INSTALL, SystemTime::now())?;
    let served = served(Some(&authority)).await?;
    let mut silent = Vec::new();
    for _ in 0..PER_PEER {
        silent.push(TcpStream::connect(served.addr).await?);
    }
    let program = authority.issue_program("platform-mcp", SystemTime::now())?;
    assert_eq!(outcome(served.addr, &authority, &program).await, None);
    drop(silent);
    served.stop().await
}

#[tokio::test]
async fn a_new_server_certificate_leaves_open_connections_in_place() -> Res {
    let authority = Authority::create(INSTALL, SystemTime::now())?;
    // Two processes over one authority, both past the age at which the certificate is issued again.
    let mut both = [
        served(Some(&authority)).await?,
        served(Some(&authority)).await?,
    ];
    let program = authority.issue_program("platform-mcp", SystemTime::now())?;
    for served in &mut both {
        let mut open = connect(served.addr, &authority, Some(&program)).await?;
        assert_eq!(get_root(&mut open).await?, "leaf");
        // The age is set on what is held, not by moving the clock: a certificate issued at a later time is not
        // valid yet for the client that connects next.
        let now = SystemTime::now();
        served.installed.not_after = Some(now + RENEW_LEFT - Duration::from_secs(1));
        let tls = Arc::clone(&served.tls);
        tls.install(&mut served.installed, &authority, 0, now)?;
        assert_eq!(get_root(&mut open).await?, "leaf");
        let new = connect(served.addr, &authority, Some(&program)).await?;
        assert_ne!(server_leaf(&open), server_leaf(&new));
    }
    for served in both {
        served.stop().await?;
    }
    Ok(())
}
