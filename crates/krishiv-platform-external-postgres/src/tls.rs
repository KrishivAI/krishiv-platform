// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! TLS to a customer's Postgres: rustls over aws-lc-rs, a checked certificate always, and the certificate's hash for
//! SCRAM's channel binding (`tls-server-end-point`, RFC 5929).

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use aws_lc_rs::digest;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{WebPkiServerVerifier, verify_server_cert_signed_by_trust_anchor};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::tls::{ChannelBinding, TlsConnect, TlsStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream as RustlsStream;
use x509_cert::Certificate;
use x509_cert::der::Decode as _;

use crate::error::ConnectError;
use crate::guard::Guard;

/// The authorities a server's certificate may come from.
#[derive(Clone, Copy, Debug)]
pub enum Roots<'a> {
    /// The public web's, compiled in.
    Public,
    /// The connection's own, as PEM; the public ones are then not trusted.
    Pem(&'a [u8]),
}

impl Roots<'_> {
    /// The authorities themselves, for a TLS client other than this crate's.
    ///
    /// # Errors
    /// [`ConnectError::Settings`] when the PEM text holds no certificate or a broken one.
    pub fn trusted(self) -> Result<RootCertStore, ConnectError> {
        const BROKEN: ConnectError =
            ConnectError::Settings("the certificate authority is not valid PEM");
        let mut trusted = RootCertStore::empty();
        match self {
            Roots::Public => trusted.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
            Roots::Pem(pem) => {
                for certificate in CertificateDer::pem_slice_iter(pem) {
                    trusted
                        .add(certificate.map_err(|_| BROKEN)?)
                        .map_err(|_| BROKEN)?;
                }
                if trusted.is_empty() {
                    return Err(BROKEN);
                }
            }
        }
        Ok(trusted)
    }
}

/// How much of the certificate is checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verify {
    /// The authority and the host name (`verify-full`).
    Full,
    /// The authority only (`verify-ca`). Needs [`Roots::Pem`]: anybody can have a certificate from a public one.
    Authority,
}

/// The TLS settings of one connection: what is trusted, and the host name it is for.
#[derive(Clone, Debug)]
pub struct ServerTls {
    config: Arc<ClientConfig>,
    name: ServerName<'static>,
}

impl ServerTls {
    /// Settings for `host`, the name or address the connection was registered with.
    ///
    /// # Errors
    /// [`ConnectError::Settings`] when `host` is no host name, the PEM text holds no certificate or a broken one, or
    /// [`Verify::Authority`] is asked for with [`Roots::Public`].
    pub fn new(host: &str, roots: Roots<'_>, verify: Verify) -> Result<Self, ConnectError> {
        let name = ServerName::try_from(host.to_owned())
            .map_err(|_| ConnectError::Settings("the host is not a valid name for TLS"))?;
        if matches!(roots, Roots::Public) && verify == Verify::Authority {
            return Err(ConnectError::Settings(
                "verify-ca needs the connection's own certificate authority",
            ));
        }
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let trusted = Arc::new(roots.trusted()?);
        let webpki = WebPkiServerVerifier::builder_with_provider(trusted.clone(), provider.clone())
            .build()
            .map_err(|_| ConnectError::Tls)?;
        let verifier: Arc<dyn ServerCertVerifier> = match verify {
            Verify::Full => webpki,
            Verify::Authority => Arc::new(AuthorityOnly {
                webpki,
                trusted,
                provider: provider.clone(),
            }),
        };
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| ConnectError::Tls)?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        Ok(Self {
            config: Arc::new(config),
            name,
        })
    }
}

/// `verify-ca`: the chain, the dates and the handshake's signature as rustls checks them, and not the name.
#[derive(Debug)]
struct AuthorityOnly {
    webpki: Arc<WebPkiServerVerifier>,
    trusted: Arc<RootCertStore>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for AuthorityOnly {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        verify_server_cert_signed_by_trust_anchor(
            &ParsedCertificate::try_from(end_entity)?,
            &self.trusted,
            intermediates,
            now,
            self.provider.signature_verification_algorithms.all,
        )?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki
            .verify_tls12_signature(message, certificate, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki
            .verify_tls13_signature(message, certificate, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.webpki.supported_verify_schemes()
    }
}

/// Does the handshake when the server has agreed to TLS, and puts the guard inside it.
#[derive(Debug)]
pub(crate) struct Connector {
    pub(crate) tls: ServerTls,
    pub(crate) max_message: usize,
}

impl<S> TlsConnect<S> for Connector
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = GuardedTls<S>;
    type Error = ConnectError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Stream, ConnectError>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        Box::pin(async move {
            let stream = TlsConnector::from(self.tls.config)
                .connect(self.tls.name, stream)
                .await
                .map_err(|e| handshake_error(&e))?;
            Ok(GuardedTls(Guard::new(stream, self.max_message)))
        })
    }
}

fn handshake_error(error: &io::Error) -> ConnectError {
    match error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
    {
        Some(rustls::Error::InvalidCertificate(
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
        )) => ConnectError::TlsName,
        _ => ConnectError::Tls,
    }
}

/// A guarded stream inside TLS, with the hash for channel binding.
#[derive(Debug)]
pub(crate) struct GuardedTls<S>(Guard<RustlsStream<S>>);

impl<S: AsyncRead + AsyncWrite + Unpin> TlsStream for GuardedTls<S> {
    fn channel_binding(&self) -> ChannelBinding {
        let (_, session) = self.0.get_ref().get_ref();
        session
            .peer_certificates()
            .and_then(<[_]>::first)
            .and_then(|certificate| end_point_hash(certificate))
            .map_or_else(ChannelBinding::none, ChannelBinding::tls_server_end_point)
    }
}

/// RFC 5929 section 4.1: the certificate under the hash of its own signature, or under SHA-256 where that is MD5 or
/// SHA-1. `None` where the signature names no such hash (Ed25519, RSA-PSS, whose hash is a parameter): the sign-in is
/// then SCRAM without channel binding.
fn end_point_hash(certificate: &[u8]) -> Option<Vec<u8>> {
    let parsed = Certificate::from_der(certificate).ok()?;
    let algorithm = match parsed.signature_algorithm().oid.to_string().as_str() {
        // RSA with MD5, SHA-1 and SHA-256, then ECDSA with SHA-1 and SHA-256.
        "1.2.840.113549.1.1.4"
        | "1.2.840.113549.1.1.5"
        | "1.2.840.113549.1.1.11"
        | "1.2.840.10045.4.1"
        | "1.2.840.10045.4.3.2" => &digest::SHA256,
        "1.2.840.113549.1.1.12" | "1.2.840.10045.4.3.3" => &digest::SHA384,
        "1.2.840.113549.1.1.13" | "1.2.840.10045.4.3.4" => &digest::SHA512,
        _ => return None,
    };
    Some(digest::digest(algorithm, certificate).as_ref().to_vec())
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for GuardedTls<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, out)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for GuardedTls<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_point_hash_is_the_signatures_or_sha_256() {
        let hash = |algorithm, certificate: &[u8]| {
            Some(digest::digest(algorithm, certificate).as_ref().to_vec())
        };
        let sha1 = include_bytes!("../tests/data/server-sha1.der");
        assert_eq!(end_point_hash(sha1), hash(&digest::SHA256, sha1));
        let sha256 = include_bytes!("../tests/data/server-sha256.der");
        assert_eq!(end_point_hash(sha256), hash(&digest::SHA256, sha256));
        let sha384 = include_bytes!("../tests/data/server-sha384.der");
        assert_eq!(end_point_hash(sha384), hash(&digest::SHA384, sha384));
        let sha512 = include_bytes!("../tests/data/server-sha512.der");
        assert_eq!(end_point_hash(sha512), hash(&digest::SHA512, sha512));
        let rsa = include_bytes!("../tests/data/rsa-sha256.der");
        assert_eq!(end_point_hash(rsa), hash(&digest::SHA256, rsa));
        let no_hash = include_bytes!("../tests/data/ed25519.der");
        assert_eq!(end_point_hash(no_hash), None);
        assert_eq!(end_point_hash(b"not a certificate"), None);
    }

    #[test]
    fn the_public_authorities_are_trusted_when_the_connection_has_none() {
        let trusted = Roots::Public.trusted().map(|roots| roots.len());
        assert_eq!(trusted.ok(), Some(webpki_roots::TLS_SERVER_ROOTS.len()));
    }

    #[test]
    fn text_without_a_whole_certificate_trusts_nobody() {
        let broken: [&[u8]; 3] = [
            b"",
            b"not a certificate",
            b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        ];
        for pem in broken {
            assert!(
                matches!(Roots::Pem(pem).trusted(), Err(ConnectError::Settings(_))),
                "{}",
                String::from_utf8_lossy(pem)
            );
        }
    }
}
