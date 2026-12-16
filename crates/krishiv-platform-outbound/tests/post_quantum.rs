// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The outbound client's TLS configuration negotiates the hybrid post-quantum key exchange (X25519MLKEM768) with a
//! server that offers it, so a handshake today is not readable by a later quantum computer (ops queue ci/deps-pqc).

use std::error::Error;
use std::sync::Arc;

use krishiv_platform_outbound::client::tls_config;
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};

type TestResult = Result<(), Box<dyn Error>>;

const CA: &[u8] = include_bytes!("data/ca.der");
const CERT: &[u8] = include_bytes!("data/server.der");
const KEY: &[u8] = include_bytes!("data/server.key.der");

#[tokio::test]
async fn the_client_negotiates_x25519_mlkem768() -> TestResult {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(CERT.to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(KEY.to_vec())),
        )?;
    let acceptor = TlsAcceptor::from(Arc::new(server));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let served = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await?;
        let mut tls = acceptor.accept(tcp).await?;
        let group = tls
            .get_ref()
            .1
            .negotiated_key_exchange_group()
            .map(|g| format!("{:?}", g.name()));
        tls.write_all(b"x").await?;
        tls.shutdown().await?;
        Ok::<_, std::io::Error>(group)
    });

    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(CA.to_vec()))?;
    let connector = TlsConnector::from(Arc::new(tls_config(roots)?));
    let tcp = TcpStream::connect(addr).await?;
    let mut tls = connector
        .connect(ServerName::try_from("idp.test")?, tcp)
        .await?;
    let mut byte = [0u8; 1];
    tls.read_exact(&mut byte).await?;

    let client_group = tls
        .get_ref()
        .1
        .negotiated_key_exchange_group()
        .map(|g| format!("{:?}", g.name()));
    assert_eq!(client_group.as_deref(), Some("X25519MLKEM768"));
    assert_eq!(served.await??.as_deref(), Some("X25519MLKEM768"));
    Ok(())
}
