// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The TLS versions of the outbound client: 1.3 only, and 1.2 as well in the configuration for the listed endpoints.

use std::error::Error;
use std::io;
use std::sync::Arc;

use krishiv_platform_outbound::client::{tls_config, tls_config_with_tls12};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::version::{TLS12, TLS13};
use rustls::{
    AlertDescription, ClientConfig, ProtocolVersion, RootCertStore, SupportedProtocolVersion,
};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};

type TestResult = Result<(), Box<dyn Error>>;

const CA: &[u8] = include_bytes!("data/ca.der");
const CERT: &[u8] = include_bytes!("data/server.der");
const KEY: &[u8] = include_bytes!("data/server.key.der");

fn roots() -> Result<RootCertStore, Box<dyn Error>> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(CA.to_vec()))?;
    Ok(roots)
}

/// The version `client` agrees on with a server that offers `versions`; the inner error is the client's handshake.
async fn agreed(
    client: ClientConfig,
    versions: &[&'static SupportedProtocolVersion],
) -> Result<io::Result<Option<ProtocolVersion>>, Box<dyn Error>> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(CERT.to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(KEY.to_vec())),
        )?;
    let acceptor = TlsAcceptor::from(Arc::new(server));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await?;
        acceptor.accept(tcp).await.map(drop)
    });
    let tcp = TcpStream::connect(addr).await?;
    let name = ServerName::try_from("idp.test")?;
    let tls = TlsConnector::from(Arc::new(client))
        .connect(name, tcp)
        .await;
    Ok(tls.map(|tls| tls.get_ref().1.protocol_version()))
}

#[tokio::test]
async fn a_server_with_tls_1_2_only_is_refused() -> TestResult {
    let refused = agreed(tls_config(roots()?)?, &[&TLS12]).await?;
    let refused = refused.err().and_then(io::Error::into_inner);
    let refused = refused
        .ok_or("no TLS error")?
        .downcast::<rustls::Error>()
        .map_err(|other| other.to_string())?;
    assert_eq!(
        *refused,
        rustls::Error::AlertReceived(AlertDescription::ProtocolVersion)
    );
    let version = agreed(tls_config(roots()?)?, &[&TLS13, &TLS12]).await??;
    assert_eq!(version, Some(ProtocolVersion::TLSv1_3));
    Ok(())
}

#[tokio::test]
async fn a_listed_endpoint_may_have_tls_1_2_only() -> TestResult {
    let version = agreed(tls_config_with_tls12(roots()?)?, &[&TLS12]).await??;
    assert_eq!(version, Some(ProtocolVersion::TLSv1_2));
    let version = agreed(tls_config_with_tls12(roots()?)?, &[&TLS13, &TLS12]).await??;
    assert_eq!(version, Some(ProtocolVersion::TLSv1_3));
    Ok(())
}
