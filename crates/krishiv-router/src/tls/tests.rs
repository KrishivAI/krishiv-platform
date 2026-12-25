// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The connector against a TLS server holding leaves of a real install authority.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use krishiv_platform_identity::authority::{Authority, Issued, ListenerNames};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;

use super::{Connector, PlatformdUrl, TlsError, install_of_root, provider};

type Res = Result<(), Box<dyn std::error::Error>>;

const INSTALL: &str = "0b5c3f0e-7d1a-4c55-9a43-2f0d6c1e9b11";
const HOST: &str = "localhost";

/// A TLS 1.3 server presenting `server` that asks for (and does not need) a leaf of `authority`'s program issuing
/// certificate, and writes `L` to a client that gave one, `N` to one that did not. Its port.
async fn server(authority: &Authority, server: &Issued) -> Result<u16, Box<dyn std::error::Error>> {
    let chain = CertificateDer::pem_slice_iter(server.chain_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_slice(server.key_pem.as_bytes())?;
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(authority.program_ca_pem().as_bytes()) {
        roots.add(cert?)?;
    }
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider())
        .allow_unauthenticated()
        .build()?;
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(mut tls) = acceptor.accept(tcp).await {
                    let leaf = tls.get_ref().1.peer_certificates().is_some();
                    let _ = tls.write_all(if leaf { b"L" } else { b"N" }).await;
                    let _ = tls.shutdown().await;
                }
            });
        }
    });
    Ok(port)
}

fn connector(authority: &Authority, port: u16) -> Result<Connector, TlsError> {
    Connector::new(
        PlatformdUrl::parse(&format!("https://{HOST}:{port}"))?,
        authority.root_pem(),
    )
}

/// The byte the server wrote: whether the connection presented a leaf.
async fn presented(
    stream: std::io::Result<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let mut stream = stream?;
    let mut byte = [0_u8; 1];
    timeout(Duration::from_secs(5), stream.read_exact(&mut byte)).await??;
    Ok(&byte == b"L")
}

fn listener_names() -> Result<ListenerNames, Box<dyn std::error::Error>> {
    Ok(ListenerNames::parse(HOST)?)
}

#[test]
fn the_url_is_https_a_dns_name_and_a_port() -> Res {
    let url = PlatformdUrl::parse("https://platformd-programs.krishiv:8443/")?;
    assert_eq!(
        (url.host(), url.port()),
        ("platformd-programs.krishiv", 8443)
    );
    assert_eq!(url.to_string(), "https://platformd-programs.krishiv:8443");
    for bad in [
        "http://platformd:8443",
        "https://platformd",
        "https://platformd:0",
        "https://platformd:70000",
        "https://platformd:8443/internal",
        "https://user@platformd:8443",
        "https://127.0.0.1:8443",
        "https://:8443",
    ] {
        assert!(
            matches!(PlatformdUrl::parse(bad), Err(TlsError::Url(_))),
            "{bad}"
        );
    }
    // A refused value is not repeated in the error: it may carry a password.
    let refused = PlatformdUrl::parse("https://u:hunter2@platformd:8443").err();
    assert!(refused.is_some_and(|e| !e.to_string().contains("hunter2")));
    Ok(())
}

#[test]
fn the_install_is_read_from_the_root() -> Res {
    let authority = Authority::create(INSTALL, SystemTime::now())?;
    let root = CertificateDer::from_pem_slice(authority.root_pem().as_bytes())?;
    assert_eq!(install_of_root(&root)?, INSTALL);
    let leaf = authority.issue_program("platform-mcp", SystemTime::now())?;
    let leaf = CertificateDer::from_pem_slice(leaf.chain_pem.as_bytes())?;
    // A program leaf's subject has an O= too, but a root file with two certificates is refused.
    assert!(install_of_root(&leaf).is_ok());
    let two = format!("{}{}", authority.root_pem(), authority.program_ca_pem());
    let url = PlatformdUrl::parse("https://localhost:1")?;
    assert!(matches!(
        Connector::new(url.clone(), &two),
        Err(TlsError::Root(_))
    ));
    assert!(matches!(Connector::new(url, ""), Err(TlsError::Root(_))));
    Ok(())
}

#[tokio::test]
async fn the_listener_leaf_is_taken_and_the_bare_call_presents_no_leaf() -> Res {
    let now = SystemTime::now();
    let authority = Authority::create(INSTALL, now)?;
    let listener = authority.issue_programs_server(&listener_names()?, now)?;
    let port = server(&authority, &listener).await?;
    let connector = connector(&authority, port)?;
    assert!(!connector.has_leaf());
    // No leaf yet: the handshake succeeds without one.
    assert!(!presented(connector.connect().await).await?);
    let leaf = authority.issue_program("router", now)?;
    connector.set_leaf(&leaf.chain_pem, &leaf.key_pem)?;
    assert!(connector.has_leaf());
    assert!(presented(connector.connect().await).await?);
    assert!(!presented(connector.connect_bare().await).await?);
    assert!(matches!(
        connector.set_leaf("", &leaf.key_pem),
        Err(TlsError::Leaf(_))
    ));
    assert!(connector.has_leaf());
    Ok(())
}

#[tokio::test]
async fn a_member_leaf_with_the_right_root_and_name_is_refused() -> Res {
    let now = SystemTime::now();
    let authority = Authority::create(INSTALL, now)?;
    // A member named like the listener: the authority refuses this when told the listener's names, so this
    // member is issued under another names setting, as a misconfigured install could.
    let member = authority.issue_member_server(HOST, &ListenerNames::parse("elsewhere")?, now)?;
    let port = server(&authority, &member).await?;
    let connector = connector(&authority, port)?;
    let refused = connector
        .connect_bare()
        .await
        .err()
        .ok_or("handshake taken")?;
    assert_eq!(refused.kind(), std::io::ErrorKind::InvalidData, "{refused}");
    Ok(())
}

#[tokio::test]
async fn a_listener_leaf_of_another_install_is_refused() -> Res {
    let now = SystemTime::now();
    let ours = Authority::create(INSTALL, now)?;
    let theirs = Authority::create("6f1e2d3c-4b5a-4968-8776-a5b4c3d2e1f0", now)?;
    let listener = theirs.issue_programs_server(&listener_names()?, now)?;
    let port = server(&theirs, &listener).await?;
    let connector = connector(&ours, port)?;
    assert!(connector.connect_bare().await.is_err());
    Ok(())
}

#[tokio::test]
async fn a_listener_leaf_for_another_name_is_refused() -> Res {
    let now = SystemTime::now();
    let authority = Authority::create(INSTALL, now)?;
    let listener =
        authority.issue_programs_server(&ListenerNames::parse("platformd-programs")?, now)?;
    let port = server(&authority, &listener).await?;
    let connector = connector(&authority, port)?;
    assert!(connector.connect_bare().await.is_err());
    Ok(())
}
