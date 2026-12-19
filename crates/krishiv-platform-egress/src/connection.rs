// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One connection of a sandbox: HTTP requests and `CONNECT`, or a forward to an endpoint of the cell.
//!
//! Everything a connection starts ends with it: nothing here is spawned outside a set the connection's task owns, so
//! dropping that task closes both sides. The exception is the lookup of a name, which holds nothing but its place among
//! the sandbox's [`LOOKUPS`].

use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, Request, Response, StatusCode, Uri, Version};
use http_body_util::{Either, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::{TokioIo, TokioTimer};
use krishiv_platform_outbound::{Dial, Resolve};
use krishiv_platform_types::log::Cause;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, copy_bidirectional};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::rules::{Refusal, Rules, Way};
use crate::wanted::Forward;

/// How long a caller may take for a request's head, and between requests.
const HEAD: Duration = Duration::from_secs(30);
/// How long a name may take to resolve, and one address to take a connection.
const REACH: Duration = Duration::from_secs(10);
/// The most lookups that run at once for one sandbox. The system's resolver takes a thread for each, out of
/// those that all sandboxes share ([`crate::runtime()`]), and keeps it until the name servers answered or were given up.
pub(crate) const LOOKUPS: usize = 8;
/// The most addresses of a name that are tried.
const ADDRESSES: usize = 4;
/// The most bytes of a request's head.
const HEAD_BYTES: usize = 64 * 1024;

/// Headers of one hop, which a proxy does not pass on.
const HOP: [HeaderName; 7] = [
    header::CONNECTION,
    HeaderName::from_static("keep-alive"),
    HeaderName::from_static("proxy-connection"),
    header::PROXY_AUTHORIZATION,
    header::TE,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
];

type Body = Either<Incoming, Full<Bytes>>;

/// The sandbox a listener belongs to.
#[derive(Debug)]
pub(crate) struct Caller {
    pub(crate) sandbox: String,
    pub(crate) rules: Rules,
    pub(crate) resolver: Arc<dyn Resolve>,
    /// [`LOOKUPS`] places.
    pub(crate) lookups: Arc<Semaphore>,
    pub(crate) dial: Arc<dyn Dial>,
}

/// A destination as a request names it.
struct Target {
    host: String,
    port: u16,
    way: Way,
}

impl Target {
    fn of(method: &Method, uri: &Uri) -> Option<Self> {
        let authority = uri.authority()?;
        if authority.as_str().contains('@') {
            return None;
        }
        let (port, way) = if method == Method::CONNECT {
            (authority.port_u16()?, Way::Connect)
        } else if uri.scheme_str() == Some("http") {
            let port = match authority.port() {
                Some(port) => port.as_u16(),
                None => 80,
            };
            (port, Way::Http)
        } else {
            return None;
        };
        Some(Self {
            host: authority.host().to_owned(),
            port,
            way,
        })
    }
}

/// A tunnel that was granted: it starts once the answer is sent.
struct Tunnel {
    caller_side: OnUpgrade,
    host_side: TcpStream,
}

/// What one connection holds besides its requests.
#[derive(Default)]
struct Held {
    tunnel: Option<Tunnel>,
    /// The connection to the host of the request being answered.
    upstream: JoinSet<()>,
}

impl Caller {
    /// Serves one connection on the proxy's port.
    pub(crate) async fn serve(&self, stream: TcpStream) {
        let held = Mutex::new(Held::default());
        let served = hyper::server::conn::http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(HEAD)
            .max_buf_size(HEAD_BYTES)
            .serve_connection(
                TokioIo::new(stream),
                service_fn(|request| async {
                    Ok::<_, Infallible>(self.answer(request, &held).await)
                }),
            )
            .with_upgrades()
            .await;
        let tunnel = held
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .tunnel;
        if let (Ok(()), Some(tunnel)) = (served, tunnel) {
            self.carry(tunnel).await;
        }
    }

    /// Carries one connection to an endpoint of the cell.
    pub(crate) async fn forward(&self, forward: &Forward, mut stream: TcpStream) {
        let reached = async {
            let found = self.look_up(&forward.host, forward.port).await?;
            self.connect(&found).await
        };
        match reached.await {
            Ok(mut endpoint) => {
                tracing::info!(sandbox_id = %self.sandbox, endpoint = %forward.name, "forward opened");
                // Either side may break off: that is how a connection ends.
                let _ = copy_bidirectional(&mut stream, &mut endpoint).await;
            }
            Err(error) => {
                let cause = Cause::default().io_kind(error.kind());
                tracing::warn!(sandbox_id = %self.sandbox, endpoint = %forward.name, %cause, "forward failed");
            }
        }
    }

    async fn answer(&self, mut request: Request<Incoming>, held: &Mutex<Held>) -> Response<Body> {
        let Some(target) = Target::of(request.method(), request.uri()) else {
            self.log_refusal(0, Refusal::Target);
            return refused(Refusal::Target);
        };
        let host_side = match self.reach(&target).await {
            Ok(stream) => stream,
            Err(refusal) => {
                self.log_refusal(target.port, refusal);
                return refused(refusal);
            }
        };
        if target.way == Way::Connect {
            let caller_side = hyper::upgrade::on(&mut request);
            lock(held).tunnel = Some(Tunnel {
                caller_side,
                host_side,
            });
            return Response::new(Either::Right(Full::default()));
        }
        match pass(request, host_side, held).await {
            Ok(response) => response.map(Either::Left),
            Err(_) => {
                tracing::debug!(sandbox_id = %self.sandbox, "no answer from the host");
                refused(Refusal::Answer)
            }
        }
    }

    /// Checks the destination and connects to an address that was checked: the name is resolved once, so a name that
    /// changes its answer between the check and the connection gains nothing.
    async fn reach(&self, target: &Target) -> Result<TcpStream, Refusal> {
        let name = self.rules.host(&target.host, target.port, target.way)?;
        let found = self
            .look_up(&name, target.port)
            .await
            .map_err(|_| Refusal::Unresolved)?;
        self.rules.addresses(&name, &found)?;
        let stream = self.connect(&found).await.map_err(|_| Refusal::Connect)?;
        // Without the host: the log holds ids and fixed words, and below a wildcard the name is the sandbox's text.
        tracing::info!(sandbox_id = %self.sandbox, port = target.port, "egress opened");
        Ok(stream)
    }

    /// The addresses of `host`, within [`REACH`]. A lookup nobody waits for any more keeps its place until it ends: its
    /// thread is not free before that.
    async fn look_up(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        let lookup = async {
            let place = Arc::clone(&self.lookups)
                .acquire_owned()
                .await
                .map_err(io::Error::other)?;
            let (resolver, host) = (Arc::clone(&self.resolver), host.to_owned());
            let running = tokio::spawn(async move {
                let found = resolver.resolve(&host, port).await;
                drop(place);
                found
            });
            running.await.map_err(io::Error::other)?
        };
        timeout(REACH, lookup).await?
    }

    async fn connect(&self, found: &[SocketAddr]) -> io::Result<TcpStream> {
        let mut last = io::Error::from(io::ErrorKind::NotFound);
        for address in found.iter().take(ADDRESSES) {
            match timeout(REACH, self.dial.dial(*address)).await {
                Ok(Ok(stream)) => {
                    stream.set_nodelay(true)?;
                    return Ok(stream);
                }
                Ok(Err(error)) => last = error,
                Err(late) => last = late.into(),
            }
        }
        Err(last)
    }

    /// Carries a tunnel, once its first bytes are those of a TLS handshake.
    async fn carry(&self, tunnel: Tunnel) {
        let Ok(upgraded) = tunnel.caller_side.await else {
            return;
        };
        let mut caller_side = TokioIo::new(upgraded);
        let mut host_side = tunnel.host_side;
        let mut first = [0_u8; 3];
        // A caller that opens a tunnel and leaves it unused is let go.
        let Ok(Ok(_)) = timeout(HEAD, caller_side.read_exact(&mut first)).await else {
            return;
        };
        // A handshake record (22) of TLS, whose first version byte is always 3.
        if !matches!(first, [22, 3, _]) {
            self.log_refusal(0, Refusal::NotTls);
            return;
        }
        if host_side.write_all(&first).await.is_ok() {
            // Either side may break off: that is how a tunnel ends.
            let _ = copy_bidirectional(&mut caller_side, &mut host_side).await;
        }
    }

    /// The host it asked for is the sandbox's own text, so it is not in the log.
    fn log_refusal(&self, port: u16, refusal: Refusal) {
        let cause = Cause::new(refusal.word());
        tracing::warn!(sandbox_id = %self.sandbox, port, %cause, "egress refused");
    }
}

fn lock(held: &Mutex<Held>) -> std::sync::MutexGuard<'_, Held> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sends a plain request to its host and gives the answer back.
async fn pass(
    mut request: Request<Incoming>,
    host_side: TcpStream,
    held: &Mutex<Held>,
) -> Result<Response<Incoming>, Box<dyn std::error::Error + Send + Sync>> {
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(TokioIo::new(host_side)).await?;
    {
        let mut held = lock(held);
        // The request before this one is answered: its connection is not used again.
        held.upstream = JoinSet::new();
        held.upstream.spawn(async move {
            // Its failure is the request's, which reports it.
            let _ = connection.await;
        });
    }
    // The host is the one of the request's address, which was checked, whatever the `Host` header says.
    let authority = request
        .uri()
        .authority()
        .map_or("", http::uri::Authority::as_str);
    let host = HeaderValue::from_str(authority.strip_suffix(":80").unwrap_or(authority))?;
    let path = request
        .uri()
        .path_and_query()
        .map_or("/", http::uri::PathAndQuery::as_str)
        .parse()?;
    strip_hop(request.headers_mut());
    request.headers_mut().insert(header::HOST, host);
    *request.uri_mut() = path;
    *request.version_mut() = Version::HTTP_11;
    let mut response = sender.send_request(request).await?;
    strip_hop(response.headers_mut());
    Ok(response)
}

/// Removes the headers of one hop, those that `Connection` names included.
fn strip_hop(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| name.trim().parse().ok())
        // The length of a body is not the sender's to take away.
        .filter(|name| *name != header::CONTENT_LENGTH)
        .collect();
    for name in named.iter().chain(&HOP) {
        headers.remove(name);
    }
}

fn refused(refusal: Refusal) -> Response<Body> {
    let status = match refusal {
        Refusal::Target => StatusCode::BAD_REQUEST,
        Refusal::Literal | Refusal::Host | Refusal::Port | Refusal::Address | Refusal::NotTls => {
            StatusCode::FORBIDDEN
        }
        Refusal::Unresolved | Refusal::Connect | Refusal::Answer => StatusCode::BAD_GATEWAY,
    };
    let text = format!("krishiv-proxy: {refusal}\n");
    let mut response = Response::new(Either::Right(Full::from(text)));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}
