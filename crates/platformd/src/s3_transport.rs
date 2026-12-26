// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The HTTP client of the install's object store: [`StoreTransport`], the [`S3Transport`] under the storage backend.
//!
//! **Only the address the operator set.** The store's endpoint comes from the install's configuration
//! ([`crate::object_store`]), never from a request or a stored row, and is often on loopback or a private network.
//! So this is not the client for an address taken from data (`krishiv-platform-outbound`, whose rule refuses
//! loopback for every host); it shares that crate's TLS set-up only. A `3xx` is an answer: no redirect is followed.
//!
//! **What was signed is what is sent**: the encoded path and query and the `host` header as the signature covers
//! them, with nothing parsed again (a URL parser would fold `..` in a key, or drop a port it finds redundant).
//!
//! **Once.** A request is never sent again here: the first one may have succeeded with its answer lost.
//!
//! **Bounded.** [`CONNECT`] to connect, TLS included, and [`EXCHANGE`] for the whole request. The answer's body is read up to the
//! request's own limit, and a longer one is [`io::ErrorKind::FileTooLarge`]; no other failure has that kind.
//! Each request has its own connection, which ends with it.

use std::fmt;
use std::io;
use std::time::Duration;

use bytes::Bytes;
use http::header::{CONNECTION, CONTENT_LENGTH, HOST};
use http::uri::Authority;
use http::{HeaderName, HeaderValue};
use http_body_util::{BodyExt as _, Full, LengthLimitError, Limited};
use hyper_util::rt::TokioIo;
use krishiv_platform_ext::storage::sigv4::HttpRequest;
use krishiv_platform_ext::storage::{HttpResponse, S3Transport};
use krishiv_platform_outbound::OutboundError;
use krishiv_platform_outbound::client::{Stream, tls_config_with_tls12, webpki_roots};
use rustls::RootCertStore;
use rustls::pki_types::ServerName;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

/// The time a connection may take, its TLS handshake included.
pub const CONNECT: Duration = Duration::from_secs(10);

/// The time one request may take. A store copies a part of up to 5 GiB before it answers, so this is minutes: it
/// ends a request whose store went silent, and a caller with a nearer deadline sets its own.
pub const EXCHANGE: Duration = Duration::from_mins(10);

/// Sends each request once, on a connection of its own (see the module documentation).
#[derive(Clone)]
pub struct StoreTransport {
    tls: TlsConnector,
    connect: Duration,
    exchange: Duration,
}

impl fmt::Debug for StoreTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreTransport")
            .field("connect", &self.connect)
            .field("exchange", &self.exchange)
            .finish_non_exhaustive()
    }
}

impl StoreTransport {
    /// A transport that trusts the public certificate roots for an `https` store. It also accepts TLS 1.2,
    /// since a customer's store may have nothing newer.
    ///
    /// # Errors
    /// As [`tls_config_with_tls12`].
    pub fn new() -> Result<Self, OutboundError> {
        Self::trusting(webpki_roots())
    }

    fn trusting(roots: RootCertStore) -> Result<Self, OutboundError> {
        let tls = tls_config_with_tls12(roots)?;
        Ok(Self {
            tls: TlsConnector::from(std::sync::Arc::new(tls)),
            connect: CONNECT,
            exchange: EXCHANGE,
        })
    }

    /// Sets the two limits (tests shorten them).
    #[must_use]
    pub const fn with_limits(mut self, connect: Duration, exchange: Duration) -> Self {
        self.connect = connect;
        self.exchange = exchange;
        self
    }

    /// A connection to `host` (`name[:port]`), over TLS for `https`.
    async fn open(&self, scheme: &str, host: &str) -> io::Result<Box<dyn Stream>> {
        let default_port = match scheme {
            "https" => 443,
            "http" => 80,
            _ => return Err(invalid("the store's address is neither http nor https")),
        };
        let authority: Authority = host.parse().map_err(invalid)?;
        // An IPv6 address is in brackets in a URL and without them to the resolver and to TLS.
        let name = authority
            .host()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let port = authority.port_u16().unwrap_or(default_port);
        let tcp = TcpStream::connect((name.as_str(), port)).await?;
        tcp.set_nodelay(true)?;
        if scheme == "https" {
            self.secure(name, tcp).await
        } else {
            Ok(Box::new(tcp))
        }
    }

    /// TLS over `tcp` to the server `name`.
    async fn secure(&self, name: String, tcp: TcpStream) -> io::Result<Box<dyn Stream>> {
        let name = ServerName::try_from(name).map_err(invalid)?;
        Ok(Box::new(self.tls.connect(name, tcp).await?))
    }

    async fn exchange(&self, request: HttpRequest) -> io::Result<HttpResponse> {
        let stream = within(self.connect, self.open(&request.scheme, &request.host)).await?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(io::Error::other)?;
        // Dropped with the exchange, finished or given up, which ends the connection.
        let mut driver = tokio::task::JoinSet::new();
        driver.spawn(connection);
        let max = request.max_response_body;
        let answer = sender
            .send_request(outgoing(request)?)
            .await
            .map_err(io::Error::other)?;
        let (parts, body) = answer.into_parts();
        let max = max.map_or(usize::MAX, |n| usize::try_from(n).unwrap_or(usize::MAX));
        let body = Limited::new(body, max).collect().await.map_err(|e| {
            if e.is::<LengthLimitError>() {
                io::ErrorKind::FileTooLarge.into()
            } else {
                io::Error::other(e)
            }
        })?;
        Ok(HttpResponse {
            status: parts.status.as_u16(),
            headers: parts
                .headers
                .iter()
                .map(|(name, value)| {
                    let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
                    (name.as_str().to_owned(), value)
                })
                .collect(),
            body: body.to_bytes().to_vec(),
        })
    }
}

impl S3Transport for StoreTransport {
    async fn send(&self, request: HttpRequest) -> io::Result<HttpResponse> {
        within(self.exchange, self.exchange(request)).await
    }
}

/// `work`, or [`io::ErrorKind::TimedOut`] once `limit` has passed.
async fn within<T>(limit: Duration, work: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    tokio::time::timeout(limit, work)
        .await
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

fn invalid(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, e)
}

/// The request as it goes out: the signed target and headers, and the headers of the connection.
fn outgoing(request: HttpRequest) -> io::Result<http::Request<Full<Bytes>>> {
    let query = request.encoded_query();
    let mut target = request.encoded_path();
    if !query.is_empty() {
        target.push('?');
        target.push_str(&query);
    }
    let mut out = http::Request::builder()
        .method(request.method.as_str())
        .uri(target)
        .body(Full::new(Bytes::from(request.body)))
        .map_err(invalid)?;
    let length = http_body::Body::size_hint(out.body()).lower();
    let headers = out.headers_mut();
    headers.insert(HOST, HeaderValue::from_str(&request.host).map_err(invalid)?);
    for (name, value) in request.headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(invalid)?;
        // `host` was signed as `request.host`; the two below are the connection's.
        if ![HOST, CONTENT_LENGTH, CONNECTION].contains(&name) {
            headers.append(name, HeaderValue::from_str(&value).map_err(invalid)?);
        }
    }
    headers.insert(CONTENT_LENGTH, HeaderValue::from(length));
    headers.insert(CONNECTION, HeaderValue::from_static("close"));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use krishiv_platform_ext::storage::sigv4::Method;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;
    use tokio_rustls::TlsAcceptor;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const CA: &[u8] = include_bytes!("../../krishiv-platform-outbound/tests/data/ca.der");
    const CERT: &[u8] = include_bytes!("../../krishiv-platform-outbound/tests/data/server.der");
    const KEY: &[u8] = include_bytes!("../../krishiv-platform-outbound/tests/data/server.key.der");

    /// A server that takes one request, answers `answer` and gives back what it read (the head and 3 body bytes).
    async fn one(
        answer: Vec<u8>,
    ) -> Result<(String, JoinHandle<io::Result<String>>), Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let host = listener.local_addr()?.to_string();
        let served = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await?;
            let mut read = Vec::new();
            let mut buf = [0; 4096];
            while !read.windows(4).any(|w| w == b"\r\n\r\n")
                || (read.starts_with(b"PUT") && !read.ends_with(b"abc"))
            {
                let n = sock.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                read.extend_from_slice(&buf[..n]);
            }
            // The client may be gone before the end.
            let _ = sock.write_all(&answer).await;
            let _ = sock.shutdown().await;
            Ok(String::from_utf8_lossy(&read).into_owned())
        });
        Ok((host, served))
    }

    #[tokio::test]
    async fn the_signed_target_and_host_go_out_as_they_are() -> TestResult {
        let (host, served) =
            one(b"HTTP/1.1 200 OK\r\nETag: \"e\"\r\nContent-Length: 2\r\n\r\nok".to_vec()).await?;
        let mut request = HttpRequest::new(Method::Put, "http", &host, "/lake/a/../b c//d");
        request
            .query
            .push(("uploadId".to_owned(), "x/y".to_owned()));
        request.headers = vec![
            ("Host".to_owned(), host.clone()),
            ("x-amz-date".to_owned(), "now".to_owned()),
            ("Content-Length".to_owned(), "99".to_owned()),
        ];
        request.body = b"abc".to_vec();
        let answer = StoreTransport::new()?.send(request).await?;
        assert_eq!((answer.status, answer.body.as_slice()), (200, &b"ok"[..]));
        assert!(
            answer
                .headers
                .contains(&("etag".to_owned(), "\"e\"".to_owned()))
        );
        let sent = served.await??;
        assert!(
            sent.starts_with("PUT /lake/a/../b%20c//d?uploadId=x%2Fy HTTP/1.1\r\n"),
            "{sent}"
        );
        let lower = sent.to_ascii_lowercase();
        assert_eq!(lower.matches("\r\nhost: ").count(), 1, "{sent}");
        assert!(lower.contains(&format!("\r\nhost: {host}\r\n")), "{sent}");
        assert!(lower.contains("\r\nx-amz-date: now\r\n"), "{sent}");
        assert!(lower.contains("\r\ncontent-length: 3\r\n"), "{sent}");
        assert_eq!(lower.matches("\r\ncontent-length: ").count(), 1, "{sent}");
        Ok(())
    }

    #[tokio::test]
    async fn a_body_past_the_limit_is_too_large_and_a_cut_one_is_not() -> TestResult {
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nabcd\r\n4\r\nefgh\r\n0\r\n\r\n";
        let cut = b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nabcd";
        let get = |host: &str, max| {
            let mut request = HttpRequest::new(Method::Get, "http", host, "/lake/a");
            request.max_response_body = max;
            request
        };
        let transport = StoreTransport::new()?;
        for (max, fits) in [(Some(8), true), (None, true), (Some(7), false)] {
            let (host, _served) = one(chunked.to_vec()).await?;
            match transport.send(get(&host, max)).await {
                Ok(answer) => assert!(fits && answer.body == b"abcdefgh", "{max:?}"),
                Err(e) => assert!(!fits && e.kind() == io::ErrorKind::FileTooLarge, "{e}"),
            }
        }
        let (host, _served) = one(cut.to_vec()).await?;
        let got = transport.send(get(&host, Some(8))).await;
        assert!(
            matches!(&got, Err(e) if e.kind() != io::ErrorKind::FileTooLarge),
            "{got:?}"
        );
        // A `HEAD` names the object's size and has no body, whatever the limit.
        let (host, _served) =
            one(b"HTTP/1.1 200 OK\r\nContent-Length: 5000\r\n\r\n".to_vec()).await?;
        let mut head = HttpRequest::new(Method::Head, "http", &host, "/lake/a");
        head.max_response_body = Some(8);
        let answer = transport.send(head).await?;
        assert_eq!((answer.status, answer.body.len()), (200, 0));
        Ok(())
    }

    #[tokio::test]
    async fn a_silent_store_an_absent_one_and_a_bad_address_fail() -> TestResult {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let host = listener.local_addr()?.to_string();
        let short = Duration::from_millis(200);
        let transport = StoreTransport::new()?.with_limits(CONNECT, short);
        let send = |scheme: &str, host: &str| {
            let request = HttpRequest::new(Method::Get, scheme, host, "/");
            let transport = transport.clone();
            async move { transport.send(request).await.map_err(|e| e.kind()) }
        };
        assert_eq!(send("http", &host).await, Err(io::ErrorKind::TimedOut));
        drop(listener);
        assert_eq!(
            send("http", &host).await,
            Err(io::ErrorKind::ConnectionRefused)
        );
        assert_eq!(send("ftp", &host).await, Err(io::ErrorKind::InvalidInput));
        assert_eq!(send("http", "a b").await, Err(io::ErrorKind::InvalidInput));
        // The handshake is inside the connection's limit.
        let silent = TcpListener::bind("127.0.0.1:0").await?;
        let host = silent.local_addr()?.to_string();
        let transport = StoreTransport::new()?.with_limits(short, EXCHANGE);
        let got = transport
            .send(HttpRequest::new(Method::Get, "https", &host, "/"))
            .await;
        assert!(
            matches!(&got, Err(e) if e.kind() == io::ErrorKind::TimedOut),
            "{got:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn tls_takes_a_trusted_certificate_of_the_stores_name_only() -> TestResult {
        for version in [&rustls::version::TLS13, &rustls::version::TLS12] {
            takes_a_trusted_certificate_only(version).await?;
        }
        Ok(())
    }

    async fn takes_a_trusted_certificate_only(
        version: &'static rustls::SupportedProtocolVersion,
    ) -> TestResult {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let server = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[version])?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(CERT.to_vec())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(KEY.to_vec())),
            )?;
        let acceptor = TlsAcceptor::from(Arc::new(server));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move { acceptor.accept(tcp).await.map(drop) });
            }
        });
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(CA.to_vec()))?;
        let public = StoreTransport::new()?;
        let trusting = StoreTransport::trusting(roots)?;
        for (transport, name, taken) in [
            (&trusting, "idp.test", true),
            (&trusting, "store.test", false),
            (&public, "idp.test", false),
        ] {
            let tcp = TcpStream::connect(addr).await?;
            let got = transport.secure(name.to_owned(), tcp).await;
            assert_eq!(got.is_ok(), taken, "{name} {version:?}");
        }
        Ok(())
    }
}
