// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The engine channel (tonic over rustls) negotiates the hybrid post-quantum key exchange (X25519MLKEM768) with a
//! member that offers it, and a classical group with one that does not. Tonic picks the rustls provider itself, so the outbound client's test does not cover it.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use krishiv_platform_engine_client::client::{EngineClient, Ids, TlsMaterial};
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

type TestResult = Result<(), Box<dyn Error>>;

const CA: &[u8] = include_bytes!("../../krishiv-platform-outbound/tests/data/ca.der");
const CERT: &[u8] = include_bytes!("../../krishiv-platform-outbound/tests/data/server.der");
const KEY: &[u8] = include_bytes!("../../krishiv-platform-outbound/tests/data/server.key.der");

fn pem(label: &str, der: &[u8]) -> String {
    let body = STANDARD.encode(der);
    let lines: Vec<&str> = body
        .as_bytes()
        .chunks(64)
        .map_while(|c| std::str::from_utf8(c).ok())
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}

/// Serves one TLS handshake with `provider`, calls it over the engine channel and returns the group negotiated.
async fn negotiated(provider: CryptoProvider) -> Result<Option<String>, Box<dyn Error>> {
    let mut server = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(CERT.to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(KEY.to_vec())),
        )?;
    server.alpn_protocols = vec![b"h2".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(server));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?.to_string();
    let served = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await?;
        let tls = acceptor.accept(tcp).await?;
        let group = tls
            .get_ref()
            .1
            .negotiated_key_exchange_group()
            .map(|g| format!("{:?}", g.name()));
        Ok::<_, std::io::Error>(group)
    });

    // The server asks for no client certificate; the channel only needs its identity to parse.
    let material = TlsMaterial {
        ca_pem: pem("CERTIFICATE", CA),
        cert_pem: pem("CERTIFICATE", CERT),
        key_pem: pem("PRIVATE KEY", KEY).into(),
        domain: "idp.test".to_owned(),
    };
    let client = EngineClient::connect_lazy(&address, Some(&material))?;
    let ids = Ids {
        session_id: "00000000-0000-0000-0000-000000000000",
        operation_id: "00000000-0000-0000-0000-000000000001",
        user_id: "u",
        groups: &[],
        rights_group: None,
        mode: krishiv_platform_engine_client::SessionMode::Read,
        assertion: None,
        observed: None,
        traceparent: None,
    };
    // The server closes after the handshake, so the call itself fails.
    let call = tokio::time::timeout(Duration::from_secs(10), client.status(ids));
    let (_, group) = tokio::join!(call, served);

    Ok(group??)
}

#[tokio::test]
async fn the_engine_channel_negotiates_x25519_mlkem768() -> TestResult {
    let group = negotiated(aws_lc_rs::default_provider()).await?;
    assert_eq!(group.as_deref(), Some("X25519MLKEM768"));
    Ok(())
}

/// Negative check: a server that offers no hybrid group still completes the handshake, on a classical one.
#[tokio::test]
async fn a_server_without_the_hybrid_group_gets_a_classical_one() -> TestResult {
    let mut provider = aws_lc_rs::default_provider();
    provider
        .kx_groups
        .retain(|g| format!("{:?}", g.name()) != "X25519MLKEM768");
    let group = negotiated(provider).await?;
    assert!(
        matches!(group.as_deref(), Some("X25519" | "secp256r1" | "secp384r1")),
        "{group:?}"
    );
    Ok(())
}
