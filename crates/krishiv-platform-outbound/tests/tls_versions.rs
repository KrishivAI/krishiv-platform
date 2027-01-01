// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The TLS versions of the outbound client: 1.3 only, and 1.2 as well in the configuration for the listed endpoints.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{fs, io};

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

/// The product sources that may accept TLS 1.2, relative to `crates/`: the definitions and one file for each kind of
/// endpoint in the list on `tls_config_with_tls12`.
const TLS12_SOURCES: [&str; 6] = [
    "krishiv-dataplane/src/external/iceberg.rs",
    "krishiv-platform-identity/src/exchange_keys.rs",
    "krishiv-platform-identity/src/oidc_client.rs",
    "krishiv-platform-mail/src/send.rs",
    "krishiv-platform-outbound/src/client.rs",
    "platformd/src/s3_transport.rs",
];

/// Adds every `.rs` file under `dir` to `out`.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            rust_files(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// A new caller of the TLS 1.2 configuration fails here until it is added to [`TLS12_SOURCES`] and to the list on
/// `tls_config_with_tls12`; a listed file that stopped using it fails too.
#[test]
fn only_the_listed_sources_accept_tls_1_2() -> TestResult {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("the crate has no parent folder")?;
    let mut files = Vec::new();
    for entry in fs::read_dir(crates)? {
        let src = entry?.path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files)?;
        }
    }
    let mut found = Vec::new();
    for file in files {
        let uses = fs::read_to_string(&file)?
            .lines()
            .any(|l| !l.trim_start().starts_with("//") && l.contains("with_tls12"));
        if uses {
            let name = file.strip_prefix(crates)?.to_string_lossy();
            found.push(name.replace('\\', "/"));
        }
    }
    found.sort();
    assert_eq!(found, TLS12_SOURCES);
    Ok(())
}
