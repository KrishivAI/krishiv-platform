// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! TLS 1.3 with a certificate on both sides. The caller's must come from the platform's own authority, and the one URI
//! name in it says which channels the caller may use.

use std::sync::Arc;

use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{NoServerSessionStorage, WebPkiClientVerifier};
use rustls::{RootCertStore, ServerConfig};
use tokio::net::TcpStream;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::listen::Access;

pub(crate) struct Tls {
    acceptor: TlsAcceptor,
    /// The URI name that opens the control channel.
    control: String,
    /// The URI name that opens the data channel.
    data: Option<String>,
}

impl Tls {
    /// The error says which part is wrong and never holds the key.
    pub(crate) fn new(
        certificate: &str,
        key: &str,
        client_ca: &str,
        control: String,
        data: Option<String>,
    ) -> Result<Self, String> {
        let chain = certificates(certificate).ok_or("the agent's certificate cannot be read")?;
        let key = PrivateKeyDer::from_pem_slice(key.as_bytes())
            .map_err(|_| "the agent's key cannot be read")?;
        let mut roots = RootCertStore::empty();
        for root in certificates(client_ca).ok_or("the callers' authority cannot be read")? {
            roots
                .add(root)
                .map_err(|e| format!("the callers' authority: {e}"))?;
        }
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
                .build()
                .map_err(|e| format!("the callers' authority: {e}"))?;
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|e| format!("TLS: {e}"))?
            .with_client_cert_verifier(verifier)
            .with_single_cert(chain, key)
            .map_err(|e| format!("the agent's certificate: {e}"))?;
        // Nothing is resumed: every connection shows its certificate again, so an expired one ends there.
        config.session_storage = Arc::new(NoServerSessionStorage {});
        config.send_tls13_tickets = 0;
        config.max_tls13_tickets = 0;
        Ok(Self {
            acceptor: TlsAcceptor::from(Arc::new(config)),
            control,
            data,
        })
    }

    /// Shakes hands; `None` when that fails or when the caller may use no channel.
    pub(crate) async fn accept(&self, stream: TcpStream) -> Option<(TlsStream<TcpStream>, Access)> {
        let stream = self.acceptor.accept(stream).await.ok()?;
        let (_, connection) = stream.get_ref();
        let access = self.access(connection.peer_certificates()?.first()?)?;
        Some((stream, access))
    }

    fn access(&self, certificate: &CertificateDer<'_>) -> Option<Access> {
        let certificate = webpki::EndEntityCert::try_from(certificate).ok()?;
        let mut names = certificate.valid_uri_names();
        let name = names.next()?;
        // Two names would leave open which of them counts.
        if names.next().is_some() {
            return None;
        }
        let access = Access {
            control: name == self.control,
            data: self.data.as_deref() == Some(name),
            proves: name == self.control,
        };
        (access.control || access.data).then_some(access)
    }
}

/// At least one certificate, or nothing.
fn certificates(pem: &str) -> Option<Vec<CertificateDer<'static>>> {
    let all: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(pem.as_bytes()).collect();
    all.ok().filter(|all| !all.is_empty())
}
