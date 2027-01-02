// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The request of TA1.20: one HTTP/1.1 exchange with the address [`Rules::check`] judged, over TLS for `https`.
//!
//! **The connection goes to the checked address.** [`Client::send`] checks the URL (one resolution, every address
//! judged), then dials [`Checked::addr`] through [`Dial`]; nothing resolves the name again. The TLS server name is
//! the URL's host (an IP address host is verified as an IP address), the certificate is verified against the
//! webpki roots with aws-lc-rs (no ring), and no client certificate is sent.
//!
//! **No redirect is followed by [`Client::send`]**: a `3xx` is an answer. [`Client::get_following`] follows at most
//! [`MAX_REDIRECTS`] hops of a `GET`, each through [`Rules::check`] again, so a redirect cannot reach an address the
//! rule refuses. A hop never leaves `https`, and the caller's `Authorization`, `Cookie` and `Proxy-Authorization`
//! headers are dropped once a hop goes to another origin than the first.
//!
//! **Bounded.** The whole exchange (resolution, connection, TLS, request, the answer's body) has one deadline
//! ([`Limits::deadline`]); the body is read up to [`Limits::max_body`] bytes and a longer one is refused, not cut.
//! One request per connection (`Connection: close`); the connection's task ends with the exchange.

use std::fmt;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::{
    AUTHORIZATION, CONNECTION, CONTENT_LENGTH, COOKIE, HOST, LOCATION, PROXY_AUTHORIZATION,
    USER_AGENT,
};
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use rustls::version::{TLS12, TLS13};
use rustls::{ClientConfig, RootCertStore, SupportedProtocolVersion};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::resolve::{Checked, OutboundError, Resolve, Rules, SystemResolver};

/// The most redirects [`Client::get_following`] follows.
pub const MAX_REDIRECTS: usize = 3;

/// The `User-Agent` this client sends.
pub const AGENT: &str = "krishiv-platform";

/// A stream the exchange runs over: a TCP connection, or TLS over one.
pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Stream for T {}

/// What a dial answers.
pub type DialFuture<'a> = Pin<Box<dyn Future<Output = io::Result<TcpStream>> + Send + 'a>>;

/// Opens the TCP connection to a checked address. Tests give one that reaches their local server.
pub trait Dial: Send + Sync + fmt::Debug {
    /// A connection to `addr`, an address [`Rules::check`] admitted.
    fn dial(&self, addr: SocketAddr) -> DialFuture<'_>;
}

/// Connects to the address it is given.
#[derive(Debug, Clone, Copy, Default)]
pub struct TcpDial;

impl Dial for TcpDial {
    fn dial(&self, addr: SocketAddr) -> DialFuture<'_> {
        Box::pin(TcpStream::connect(addr))
    }
}

/// The bounds of one exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The time the whole exchange may take.
    pub deadline: Duration,
    /// The most bytes of the answer's body.
    pub max_body: usize,
}

impl Default for Limits {
    /// 10 seconds and 1 MiB: a discovery document or a key set is a few kilobytes.
    fn default() -> Self {
        Self {
            deadline: Duration::from_secs(10),
            max_body: 1 << 20,
        }
    }
}

/// A request: the method, the URL (checked when sent), headers besides those the client sets, and the body.
#[derive(Debug, Clone)]
pub struct Request {
    /// The method.
    pub method: Method,
    /// The URL, an address from data.
    pub url: String,
    /// Headers to send; `Host`, `Content-Length`, `Connection` and `User-Agent` are the client's.
    pub headers: HeaderMap,
    /// The body; empty for none.
    pub body: Bytes,
}

impl Request {
    /// A `GET` of `url` with no header.
    #[must_use]
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: Method::GET,
            url: url.into(),
            headers: HeaderMap::new(),
            body: Bytes::new(),
        }
    }
}

/// An answer: its status, headers and whole body.
#[derive(Debug, Clone)]
pub struct Response {
    /// The status.
    pub status: StatusCode,
    /// The headers.
    pub headers: HeaderMap,
    /// The body, at most [`Limits::max_body`] bytes.
    pub body: Bytes,
    /// The URL that answered (after the redirects [`Client::get_following`] followed).
    pub url: url::Url,
}

/// The one client for an address taken from data.
#[derive(Clone)]
pub struct Client {
    rules: Rules,
    limits: Limits,
    resolver: Arc<dyn Resolve>,
    dial: Arc<dyn Dial>,
    tls: TlsConnector,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("rules", &self.rules)
            .field("limits", &self.limits)
            .field("resolver", &self.resolver)
            .field("dial", &self.dial)
            .finish_non_exhaustive()
    }
}

/// The webpki roots.
#[must_use]
pub fn webpki_roots() -> RootCertStore {
    RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    }
}

/// A TLS 1.3 configuration over aws-lc-rs that trusts `roots` and sends no client certificate.
///
/// The hybrid post-quantum key exchange needs TLS 1.3. [`tls_config_with_tls12`] is for the endpoints that may have
/// nothing newer than TLS 1.2.
///
/// # Errors
/// [`OutboundError::Tls`] when the provider does not support the protocol version (it does).
pub fn tls_config(roots: RootCertStore) -> Result<ClientConfig, OutboundError> {
    config_of(roots, &[&TLS13])
}

/// As [`tls_config`], also accepting a server that speaks TLS 1.2 only. TLS 1.3 is still chosen with a server that
/// has it.
///
/// Only for endpoints a customer runs and may not be able to upgrade: OIDC identity providers (sign-in and token
/// exchange), S3-compatible object stores (the notebook relay reads them too) and mail servers. Add a new use to this
/// list.
///
/// # Errors
/// As [`tls_config`].
pub fn tls_config_with_tls12(roots: RootCertStore) -> Result<ClientConfig, OutboundError> {
    config_of(roots, &[&TLS13, &TLS12])
}

fn config_of(
    roots: RootCertStore,
    versions: &[&'static SupportedProtocolVersion],
) -> Result<ClientConfig, OutboundError> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    Ok(ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .map_err(|e| OutboundError::Tls(e.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

impl Client {
    /// A client with `rules` and `limits` over the system resolver, plain TCP and the webpki roots, TLS 1.3 only.
    ///
    /// # Errors
    /// As [`tls_config`].
    pub fn new(rules: Rules, limits: Limits) -> Result<Self, OutboundError> {
        Ok(Self::over_system(
            rules,
            limits,
            tls_config(webpki_roots())?,
        ))
    }

    /// As [`Client::new`], also accepting a server that speaks TLS 1.2 only: for the endpoints
    /// [`tls_config_with_tls12`] lists.
    ///
    /// # Errors
    /// As [`tls_config`].
    pub fn with_tls12(rules: Rules, limits: Limits) -> Result<Self, OutboundError> {
        let tls = tls_config_with_tls12(webpki_roots())?;
        Ok(Self::over_system(rules, limits, tls))
    }

    fn over_system(rules: Rules, limits: Limits, tls: ClientConfig) -> Self {
        Self::with_parts(
            rules,
            limits,
            Arc::new(SystemResolver),
            Arc::new(TcpDial),
            tls,
        )
    }

    /// A client from its parts (tests give a resolver, a dial and roots of their own).
    #[must_use]
    pub fn with_parts(
        rules: Rules,
        limits: Limits,
        resolver: Arc<dyn Resolve>,
        dial: Arc<dyn Dial>,
        tls: ClientConfig,
    ) -> Self {
        Self {
            rules,
            limits,
            resolver,
            dial,
            tls: TlsConnector::from(Arc::new(tls)),
        }
    }

    /// Sends `request` once; a `3xx` is answered as it is.
    ///
    /// # Errors
    /// The [`Rules::check`] refusals; [`OutboundError::Connect`], [`OutboundError::Tls`] or
    /// [`OutboundError::Http`] when the exchange fails; [`OutboundError::Deadline`] past [`Limits::deadline`];
    /// [`OutboundError::TooLarge`] for a body over [`Limits::max_body`].
    pub async fn send(&self, request: &Request) -> Result<Response, OutboundError> {
        tokio::time::timeout(self.limits.deadline, self.exchange(request))
            .await
            .map_err(|_| OutboundError::Deadline(self.limits.deadline))?
    }

    /// Sends `request` once and answers the status alone: the body is never read, so a receiver that answers a
    /// long page is not an error. For deliveries, where only the status counts.
    ///
    /// # Errors
    /// As [`Client::send`], without [`OutboundError::TooLarge`].
    pub async fn send_for_status(&self, request: &Request) -> Result<StatusCode, OutboundError> {
        tokio::time::timeout(self.limits.deadline, async {
            let (checked, stream) = self.open(request).await?;
            let (_driver, answer) = exchange_over(stream, &checked, request).await?;
            Ok(answer.status())
        })
        .await
        .map_err(|_| OutboundError::Deadline(self.limits.deadline))?
    }

    /// As [`Client::send_for_status`], but asks `go` once the connection is open (the address resolved, connected, TLS
    /// done), directly before the request is written; `None` when it says no: then nothing was sent. For a caller that
    /// may lose the right to send while the connection is made.
    ///
    /// # Errors
    /// As [`Client::send_for_status`]. `go` was not asked when the connection failed.
    pub async fn send_for_status_if(
        &self,
        request: &Request,
        go: impl FnOnce() -> bool + Send,
    ) -> Result<Option<StatusCode>, OutboundError> {
        tokio::time::timeout(self.limits.deadline, async {
            let (checked, stream) = self.open(request).await?;
            if !go() {
                return Ok(None);
            }
            let (_driver, answer) = exchange_over(stream, &checked, request).await?;
            Ok(Some(answer.status()))
        })
        .await
        .map_err(|_| OutboundError::Deadline(self.limits.deadline))?
    }

    /// `GET`s `url`, following at most [`MAX_REDIRECTS`] redirects, each checked as the first address; the
    /// deadline covers all of them.
    ///
    /// # Errors
    /// As [`Client::send`]; [`OutboundError::Http`] for a redirect with no usable `Location` or one past
    /// [`MAX_REDIRECTS`].
    pub async fn get_following(
        &self,
        url: &str,
        headers: &HeaderMap,
    ) -> Result<Response, OutboundError> {
        let follow = async {
            let mut request = Request {
                headers: headers.clone(),
                ..Request::get(url)
            };
            let mut first = None;
            for _ in 0..=MAX_REDIRECTS {
                let answer = self.exchange(&request).await?;
                let first = first.get_or_insert_with(|| answer.url.origin()).clone();
                if !answer.status.is_redirection() || answer.status == StatusCode::NOT_MODIFIED {
                    return Ok(answer);
                }
                let next = answer
                    .headers
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|location| answer.url.join(location).ok())
                    .ok_or_else(|| {
                        OutboundError::Http(format!("a {} with no usable Location", answer.status))
                    })?;
                if answer.url.scheme() == "https" && next.scheme() != "https" {
                    return Err(OutboundError::Http(
                        "a redirect from https to another scheme".to_owned(),
                    ));
                }
                // The caller's credentials go to the first origin only.
                if next.origin() != first {
                    for name in [AUTHORIZATION, COOKIE, PROXY_AUTHORIZATION] {
                        request.headers.remove(name);
                    }
                }
                request.url = next.into();
            }
            Err(OutboundError::Http(format!(
                "more than {MAX_REDIRECTS} redirects"
            )))
        };
        tokio::time::timeout(self.limits.deadline, follow)
            .await
            .map_err(|_| OutboundError::Deadline(self.limits.deadline))?
    }

    /// One exchange, unbounded in time (the callers bound it).
    async fn exchange(&self, request: &Request) -> Result<Response, OutboundError> {
        let (checked, stream) = self.open(request).await?;
        let (status, headers, body) = self.over(stream, &checked, request).await?;
        Ok(Response {
            status,
            headers,
            body,
            url: checked.url,
        })
    }

    /// The checked address and the connection to it.
    async fn open(&self, request: &Request) -> Result<(Checked, Box<dyn Stream>), OutboundError> {
        let checked = self
            .rules
            .check(&request.url, self.resolver.as_ref())
            .await?;
        let tcp = self
            .dial
            .dial(checked.addr)
            .await
            .map_err(|e| OutboundError::Connect(format!("{}: {e}", checked.addr)))?;
        let stream: Box<dyn Stream> = if checked.url.scheme() == "https" {
            let name = ServerName::try_from(checked.host.clone())
                .map_err(|e| OutboundError::Tls(format!("{}: {e}", checked.host)))?;
            Box::new(
                self.tls
                    .connect(name, tcp)
                    .await
                    .map_err(|e| OutboundError::Tls(format!("{}: {e}", checked.host)))?,
            )
        } else {
            Box::new(tcp)
        };
        Ok((checked, stream))
    }

    /// The HTTP/1.1 request and its answer over `stream`.
    async fn over(
        &self,
        stream: Box<dyn Stream>,
        checked: &Checked,
        request: &Request,
    ) -> Result<(StatusCode, HeaderMap, Bytes), OutboundError> {
        let (driver, answer) = exchange_over(stream, checked, request).await?;
        let (parts, body) = answer.into_parts();
        let too_large = OutboundError::TooLarge(self.limits.max_body);
        let declared = parts
            .headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let max = u64::try_from(self.limits.max_body).unwrap_or(u64::MAX);
        if declared.is_some_and(|n| n > max) {
            return Err(too_large);
        }
        let body = Limited::new(body, self.limits.max_body)
            .collect()
            .await
            .map_err(|e| {
                if e.is::<http_body_util::LengthLimitError>() {
                    too_large
                } else {
                    OutboundError::Http(e.to_string())
                }
            })?
            .to_bytes();
        drop(driver);
        Ok((parts.status, parts.headers, body))
    }
}

/// Sends the request over `stream` and waits for the answer's head. The connection's task ends when the returned
/// guard is dropped, so also when the exchange is abandoned at the deadline.
async fn exchange_over(
    stream: Box<dyn Stream>,
    checked: &Checked,
    request: &Request,
) -> Result<
    (
        Abort<Result<(), hyper::Error>>,
        http::Response<hyper::body::Incoming>,
    ),
    OutboundError,
> {
    let http = |e: hyper::Error| OutboundError::Http(e.to_string());
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(http)?;
    let driver = Abort(tokio::spawn(connection));
    let outgoing = build(checked, request)?;
    let answer = sender.send_request(outgoing).await.map_err(http)?;
    Ok((driver, answer))
}

/// The request as it goes out: origin-form target, the client's own headers.
fn build(
    checked: &Checked,
    request: &Request,
) -> Result<http::Request<Full<Bytes>>, OutboundError> {
    let url = &checked.url;
    let target = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    let host = match url.port() {
        Some(port) => format!("{}:{port}", host_text(checked)),
        None => host_text(checked),
    };
    let header = |text: &str| {
        HeaderValue::from_str(text).map_err(|e| OutboundError::BadUrl(format!("{text:?}: {e}")))
    };
    let mut outgoing = http::Request::builder()
        .method(request.method.clone())
        .uri(target)
        .body(Full::new(request.body.clone()))
        .map_err(|e| OutboundError::BadUrl(e.to_string()))?;
    let headers = outgoing.headers_mut();
    for (name, value) in &request.headers {
        if ![HOST, CONTENT_LENGTH, CONNECTION, USER_AGENT].contains(name) {
            headers.append(name.clone(), value.clone());
        }
    }
    headers.insert(HOST, header(&host)?);
    headers.insert(CONNECTION, HeaderValue::from_static("close"));
    headers.insert(USER_AGENT, HeaderValue::from_static(AGENT));
    if !request.body.is_empty() || request.method == Method::POST {
        headers.insert(CONTENT_LENGTH, HeaderValue::from(request.body.len()));
    }
    Ok(outgoing)
}

/// The host as `Host` names it: an IPv6 address in brackets.
fn host_text(checked: &Checked) -> String {
    match checked.url.host() {
        Some(url::Host::Ipv6(v6)) => format!("[{v6}]"),
        _ => checked.host.clone(),
    }
}

/// Aborts the connection's task when dropped.
struct Abort<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for Abort<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::io;
    use std::sync::Arc;

    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
    use rustls::version::TLS12;
    use rustls::{AlertDescription, ServerConfig};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    use super::{Client, Limits};
    use crate::address::Egress;
    use crate::resolve::{Http, Rules};

    const CERT: &[u8] = include_bytes!("../tests/data/server.der");
    const KEY: &[u8] = include_bytes!("../tests/data/server.key.der");

    fn rules() -> Rules {
        Rules {
            egress: Egress {
                cell_ranges: Vec::new(),
                allow_private_hosts: Vec::new(),
            },
            http: Http::Never,
        }
    }

    /// Why `tls` refuses a server that has TLS 1.2 only and a certificate of a CA outside the public roots.
    async fn refusal(tls: &TlsConnector) -> Result<rustls::Error, Box<dyn Error>> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let server = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS12])?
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
        let refused: io::Error = match tls.connect(ServerName::try_from("idp.test")?, tcp).await {
            Ok(_) => return Err("the connection was accepted".into()),
            Err(refused) => refused,
        };
        let refused = refused.into_inner().ok_or("an error without a cause")?;
        Ok(*refused
            .downcast::<rustls::Error>()
            .map_err(|other| other.to_string())?)
    }

    /// The certificate is looked at only after a version is agreed on, so the two errors tell the constructors apart.
    #[tokio::test]
    async fn only_the_client_for_the_listed_endpoints_agrees_on_tls_1_2()
    -> Result<(), Box<dyn Error>> {
        let refused = refusal(&Client::new(rules(), Limits::default())?.tls).await?;
        assert_eq!(
            refused,
            rustls::Error::AlertReceived(AlertDescription::ProtocolVersion)
        );
        let refused = refusal(&Client::with_tls12(rules(), Limits::default())?.tls).await?;
        assert!(
            matches!(refused, rustls::Error::InvalidCertificate(_)),
            "{refused:?}"
        );
        Ok(())
    }
}
