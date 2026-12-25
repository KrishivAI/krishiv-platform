// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The router's side of `platformd`'s program-internal TLS listener: the URL it is reached at, the check of its
//! server certificate, and a [`Connector`] that opens TLS connections to it.
//!
//! **Server check**: the chain must lead to the install root (the only anchor) and the leaf must carry the URL's
//! DNS name, then the leaf's URI names must be exactly `spiffe://<install>/platformd/program-internal`. The
//! install is read from the root's subject `O=`, so the router's config names no install. A member's server leaf
//! has the right root, and may even have the right DNS name, but never a URI name, so it is refused.
//!
//! **Client certificate**: [`Connector::connect`] presents the leaf set last with [`Connector::set_leaf`] (none
//! before the first); [`Connector::connect_bare`], for the call that issues the router its certificate, never
//! presents one. Both use TLS 1.3 with ALPN `http/1.1` and no session resumption: the listener offers none.
//! The key lives in this process's memory only.

use std::fmt;
use std::io;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{ResolvesClientCert, Resumption, WebPkiServerVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use x509_cert::Certificate;
use x509_cert::der::Decode as _;
use x509_cert::der::oid::AssociatedOid as _;
use x509_cert::ext::pkix::SubjectAltName;
use x509_cert::ext::pkix::name::GeneralName;

/// Longest a TCP connect and TLS handshake may take together.
const CONNECT: Duration = Duration::from_secs(5);

/// The role in the listener certificate's URI name: `spiffe://<install>/platformd/program-internal`.
pub const LISTENER_ROLE: &str = "program-internal";

/// Why the TLS client could not be set up, or a leaf not taken.
#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    /// `krishiv.router.platformd_url` is not `https://<dns name>:<port>`.
    #[error("krishiv.router.platformd_url: {0}")]
    Url(String),
    /// The install root file holds no usable root.
    #[error("the install root: {0}")]
    Root(String),
    /// The leaf or its key given to [`Connector::set_leaf`] cannot be used.
    #[error("the client certificate: {0}")]
    Leaf(String),
}

/// Where `platformd`'s program-internal listener is: `https://<name>:<port>`, the name one of the listener's
/// DNS names (`KRISHIV_LISTEN_PROGRAMS_TLS_NAMES`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformdUrl {
    host: String,
    port: u16,
}

impl PlatformdUrl {
    /// Reads `https://<name>:<port>`, a trailing `/` allowed; no path, query, user or IP address.
    ///
    /// # Errors
    /// [`TlsError::Url`] naming what is wrong.
    pub fn parse(text: &str) -> Result<Self, TlsError> {
        // The value is never repeated: a refused one may carry a password.
        let bad = |why: &str| Err(TlsError::Url(format!("the value {why}")));
        let Some(rest) = text.strip_prefix("https://") else {
            return bad("does not start with https://");
        };
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        if rest.contains(['/', '?', '#', '@']) {
            return bad("has more than a name and a port");
        }
        let Some((host, port)) = rest.rsplit_once(':') else {
            return bad("has no port");
        };
        let Some(port) = port.parse::<u16>().ok().filter(|p| *p != 0) else {
            return bad("has no port from 1 to 65535");
        };
        match ServerName::try_from(host) {
            Ok(ServerName::DnsName(_)) => Ok(Self {
                host: host.to_owned(),
                port,
            }),
            _ => bad("does not name a DNS name"),
        }
    }

    /// The DNS name.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl fmt::Display for PlatformdUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "https://{}:{}", self.host, self.port)
    }
}

/// The install a root certificate was made for: its subject's one `O=` value.
///
/// # Errors
/// [`TlsError::Root`] when the certificate does not parse or its subject has no single `O=`.
pub fn install_of_root(root: &[u8]) -> Result<String, TlsError> {
    let cert = Certificate::from_der(root)
        .map_err(|_| TlsError::Root("the certificate does not parse".into()))?;
    // The subject's RFC 4514 form; `Authority::create` writes only plain names into it.
    let subject = cert.tbs_certificate().subject().to_string();
    let found: Vec<&str> = subject
        .split(',')
        .filter_map(|part| part.strip_prefix("O="))
        .collect();
    match found.as_slice() {
        [install] if !install.is_empty() => Ok((*install).to_owned()),
        _ => Err(TlsError::Root("its subject has no single O= name".into())),
    }
}

/// The URI names of a certificate's subject alternative names, in order; `None` when it does not parse.
fn uri_names(der: &[u8]) -> Option<Vec<String>> {
    let cert = Certificate::from_der(der).ok()?;
    let mut uris = Vec::new();
    for extension in cert.tbs_certificate().extensions().into_iter().flatten() {
        if extension.extn_id != SubjectAltName::OID {
            continue;
        }
        let names = SubjectAltName::from_der(extension.extn_value.as_bytes()).ok()?;
        for name in names.0 {
            if let GeneralName::UniformResourceIdentifier(uri) = name {
                uris.push(uri.as_str().to_owned());
            }
        }
    }
    Some(uris)
}

/// The web PKI check against the install root, then the listener's URI name.
#[derive(Debug)]
struct ListenerCheck {
    webpki: Arc<WebPkiServerVerifier>,
    uri: String,
}

impl ServerCertVerifier for ListenerCheck {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let verified = self.webpki.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        match uri_names(end_entity) {
            Some(uris) if uris == [self.uri.as_str()] => Ok(verified),
            _ => Err(rustls::Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            )),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.webpki.supported_verify_schemes()
    }
}

/// The leaf [`Connector::connect`] presents, replaced on renewal.
#[derive(Debug, Default)]
struct LeafSlot(RwLock<Option<Arc<CertifiedKey>>>);

impl LeafSlot {
    fn get(&self) -> Option<Arc<CertifiedKey>> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl ResolvesClientCert for LeafSlot {
    fn resolve(
        &self,
        _root_hint_subjects: &[&[u8]],
        _sigschemes: &[SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        self.get()
    }

    fn has_certs(&self) -> bool {
        self.get().is_some()
    }
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// Opens TLS connections to `platformd`'s program-internal listener.
pub struct Connector {
    url: PlatformdUrl,
    name: ServerName<'static>,
    leaf: Arc<LeafSlot>,
    with_leaf: TlsConnector,
    bare: TlsConnector,
}

impl fmt::Debug for Connector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connector")
            .field("url", &self.url)
            .field("has_leaf", &self.has_leaf())
            .finish_non_exhaustive()
    }
}

impl Connector {
    /// A connector to `url` that trusts the one certificate of `root_pem` (the install root file's content).
    ///
    /// # Errors
    /// [`TlsError::Root`] when the file holds not exactly one certificate, or one without an install name.
    pub fn new(url: PlatformdUrl, root_pem: &str) -> Result<Self, TlsError> {
        let roots = CertificateDer::pem_slice_iter(root_pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| TlsError::Root(e.to_string()))?;
        let [root] = roots.as_slice() else {
            return Err(TlsError::Root(format!(
                "{} certificates, not one",
                roots.len()
            )));
        };
        let install = install_of_root(root)?;
        let mut store = RootCertStore::empty();
        store
            .add(root.clone())
            .map_err(|e| TlsError::Root(e.to_string()))?;
        let webpki = WebPkiServerVerifier::builder_with_provider(Arc::new(store), provider())
            .build()
            .map_err(|e| TlsError::Root(e.to_string()))?;
        let check = Arc::new(ListenerCheck {
            webpki,
            uri: format!("spiffe://{install}/platformd/{LISTENER_ROLE}"),
        });
        let leaf = Arc::new(LeafSlot::default());
        let builder = || {
            ClientConfig::builder_with_provider(provider())
                .with_protocol_versions(&[&rustls::version::TLS13])
                .map(|b| {
                    b.dangerous()
                        .with_custom_certificate_verifier(check.clone())
                })
                .map_err(|e| TlsError::Root(e.to_string()))
        };
        let finish = |mut config: ClientConfig| {
            config.alpn_protocols = vec![b"http/1.1".to_vec()];
            config.resumption = Resumption::disabled();
            TlsConnector::from(Arc::new(config))
        };
        let with_leaf = finish(builder()?.with_client_cert_resolver(leaf.clone()));
        let bare = finish(builder()?.with_no_client_auth());
        let name = ServerName::try_from(url.host.clone())
            .map_err(|e| TlsError::Url(format!("`{}`: {e}", url.host)))?;
        Ok(Self {
            url,
            name,
            leaf,
            with_leaf,
            bare,
        })
    }

    /// Where it connects.
    #[must_use]
    pub fn url(&self) -> &PlatformdUrl {
        &self.url
    }

    /// Whether a leaf is set.
    #[must_use]
    pub fn has_leaf(&self) -> bool {
        self.leaf.has_certs()
    }

    /// Presents `chain_pem` (the leaf, then its issuer) with `key_pem` (PKCS#8) on every later
    /// [`Connector::connect`]; connections already open keep theirs.
    ///
    /// # Errors
    /// [`TlsError::Leaf`] when either does not parse or the key is not one this provider signs with; the leaf set
    /// before stays.
    pub fn set_leaf(&self, chain_pem: &str, key_pem: &str) -> Result<(), TlsError> {
        let chain = CertificateDer::pem_slice_iter(chain_pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| TlsError::Leaf(e.to_string()))?;
        if chain.is_empty() {
            return Err(TlsError::Leaf("no certificate".into()));
        }
        let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
            .map_err(|e| TlsError::Leaf(format!("the key: {e}")))?;
        let key = provider()
            .key_provider
            .load_private_key(key)
            .map_err(|e| TlsError::Leaf(format!("the key: {e}")))?;
        *self.leaf.0.write().unwrap_or_else(PoisonError::into_inner) =
            Some(Arc::new(CertifiedKey::new(chain, key)));
        Ok(())
    }

    /// A connection presenting the current leaf (the table stream, the wake call).
    ///
    /// # Errors
    /// The TCP connect's or the handshake's error; a refused server certificate is `InvalidData`.
    pub async fn connect(&self) -> io::Result<TlsStream<TcpStream>> {
        self.open(&self.with_leaf).await
    }

    /// A connection presenting no certificate, whatever leaf is set (the call that issues one).
    ///
    /// # Errors
    /// As [`Connector::connect`].
    pub async fn connect_bare(&self) -> io::Result<TlsStream<TcpStream>> {
        self.open(&self.bare).await
    }

    async fn open(&self, connector: &TlsConnector) -> io::Result<TlsStream<TcpStream>> {
        let open = async {
            let tcp = TcpStream::connect((self.url.host.as_str(), self.url.port)).await?;
            tcp.set_nodelay(true)?;
            connector.connect(self.name.clone(), tcp).await
        };
        timeout(CONNECT, open)
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
    }
}

#[cfg(test)]
mod tests;
