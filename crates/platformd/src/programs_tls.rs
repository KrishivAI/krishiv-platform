// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The program-internal TLS listener ([`crate::serve::LISTEN_PROGRAMS_TLS`]): the program socket's router over
//! TCP, each caller proven by its client certificate ([`CertPrograms`](krishiv_platform_api::internal::CertPrograms)) instead of its socket peer.
//!
//! **TLS:** 1.3 only, ALPN `http/1.1`, the aws-lc-rs provider. The client certificate is optional at the TLS layer
//! (a connection without one reaches only the public version route and the routes that admit a bootstrap caller;
//! every other route answers `401`) and, when given, must chain to the **program issuing certificate**, not to the root, so a member's
//! server leaf is refused. No session resumption: no session storage and no TLS 1.3 tickets, so every connection
//! makes a full handshake and the verifier sees its certificate's validity.
//!
//! **The server certificate** is issued in memory by this process ([`Authority::issue_programs_server`]) for the
//! names of [`crate::serve::LISTEN_PROGRAMS_TLS_NAMES`], and issued again when less than [`RENEW_LEFT`] is left or
//! when the install authority's issuing certificates were renewed (the chain changes). Before `init` there is no
//! authority: the listener binds, every handshake fails, and the first handshake after `init` asks for the
//! certificate, which is then issued without a restart. The client verifier is rebuilt when the program issuing
//! certificate changes; when its **key** changes (a new authority), every open connection is closed, since a
//! rebuilt verifier only governs new handshakes. Each process learns of a new key on its own: one that did not
//! install it sees it at its next ten-minute tick, so its connections close up to ten minutes later.
//!
//! **Limits**, counted in this order on accept: at most [`PER_PEER`] unproven connections per peer address, then
//! [`UNPROVEN`] unproven connections, then [`TOTAL`] connections; over one the connection is closed and counted in
//! `krishiv_platform_programs_tls_refused_total`. A connection is unproven from accept until a client certificate
//! is verified. The handshake has [`HANDSHAKE`]; a connection without a certificate is closed after its first
//! answer and at the latest [`UNPROVEN_LIFE`] after the handshake; one with a certificate closes after [`IDLE`]
//! without a request and, whatever it is doing, when its certificate ends (checked against the wall clock).

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::extract::ConnectInfo;
use http::Request;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use krishiv_platform_api::internal::PeerLeaf;
use krishiv_platform_identity::authority::{
    Authority, Issued, ListenerNames, certificate_not_after,
};
use krishiv_platform_telemetry::metrics::Metrics;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{
    ClientHello, NoServerSessionStorage, ResolvesServerCert, WebPkiClientVerifier,
};
use rustls::sign::CertifiedKey;
use rustls::{RootCertStore, ServerConfig};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt as _;

use crate::install_authority::InstallAuthority;
use crate::serve::{
    AUTHORITY_DIR, INSTALL_ROOT_FILE, LISTEN_NOT_IP, LISTEN_PROGRAMS_TLS,
    LISTEN_PROGRAMS_TLS_NAMES, ServeError, listen_loopback, log,
};

/// The reason word for a listen address equal to another listener's, or a wildcard on the same port as one.
pub const LISTEN_ADDRESS_TAKEN: &str = "listen_address_taken";

/// Where the listener binds and the names its server certificate carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramsTlsConfig {
    /// The address ([`LISTEN_PROGRAMS_TLS`]).
    pub addr: SocketAddr,
    /// The server certificate's names ([`LISTEN_PROGRAMS_TLS_NAMES`]).
    pub names: ListenerNames,
    /// Where the install root's PEM is written for the router ([`INSTALL_ROOT_FILE`]); `None`: nowhere.
    pub root_file: Option<PathBuf>,
}

impl ProgramsTlsConfig {
    /// Reads [`LISTEN_PROGRAMS_TLS`], [`LISTEN_PROGRAMS_TLS_NAMES`] and [`INSTALL_ROOT_FILE`] through `var`; unset
    /// or empty address: no listener. Any address is taken, wildcard included (the listener is TLS only), but an IPv4-mapped one and one
    /// that collides with a listener of `others` (`(variable, address)`).
    ///
    /// # Errors
    /// [`ServeError::Config`]: [`LISTEN_NOT_IP`], [`crate::serve::LISTEN_MAPPED_ADDRESS`],
    /// [`LISTEN_ADDRESS_TAKEN`], the names' code, [`AUTHORITY_DIR`] unset (`has_authority` false): the
    /// certificates come from the install authority, or a root file that is not an absolute path or is set without
    /// the listener.
    pub fn from_vars(
        var: impl Fn(&str) -> Option<String>,
        others: &[(&str, SocketAddr)],
        has_authority: bool,
    ) -> Result<Option<Self>, ServeError> {
        let root_file = var(INSTALL_ROOT_FILE).filter(|text| !text.is_empty());
        let Some(text) = var(LISTEN_PROGRAMS_TLS).filter(|text| !text.is_empty()) else {
            return match root_file {
                None => Ok(None),
                Some(_) => Err(ServeError::Config(format!(
                    "{INSTALL_ROOT_FILE} is set but {LISTEN_PROGRAMS_TLS} is not: the root is for the router's \
                     connections to that listener"
                ))),
            };
        };
        let addr: SocketAddr = text.parse().map_err(|e| {
            ServeError::Config(format!(
                "{LISTEN_NOT_IP}: {LISTEN_PROGRAMS_TLS}: `{text}` is not an IP address and port: {e}"
            ))
        })?;
        listen_loopback(LISTEN_PROGRAMS_TLS, addr)?;
        if let Some((name, other)) = others.iter().find(|(_, other)| collides(addr, *other)) {
            return Err(ServeError::Config(format!(
                "{LISTEN_ADDRESS_TAKEN}: {LISTEN_PROGRAMS_TLS}: `{addr}` collides with {name} `{other}`"
            )));
        }
        if !has_authority {
            return Err(ServeError::Config(format!(
                "{LISTEN_PROGRAMS_TLS} is set but {AUTHORITY_DIR} is not: its certificates come from the install \
                 authority"
            )));
        }
        let names = ListenerNames::parse(&var(LISTEN_PROGRAMS_TLS_NAMES).unwrap_or_default())
            .map_err(|e| ServeError::Config(format!("{LISTEN_PROGRAMS_TLS_NAMES}: {e}")))?;
        let root_file = root_file.map(PathBuf::from);
        if let Some(path) = root_file.as_ref().filter(|path| !path.is_absolute()) {
            return Err(ServeError::Config(format!(
                "{INSTALL_ROOT_FILE}: `{}` is not an absolute path",
                path.display()
            )));
        }
        Ok(Some(Self {
            addr,
            names,
            root_file,
        }))
    }
}

/// Whether `a` and `b` cannot both be bound: one port, and the same address or a wildcard on either side.
fn collides(a: SocketAddr, b: SocketAddr) -> bool {
    a.port() == b.port() && (a.ip() == b.ip() || a.ip().is_unspecified() || b.ip().is_unspecified())
}

/// Connections open at once.
pub const TOTAL: usize = 256;
/// Connections open at once without a verified client certificate.
pub const UNPROVEN: usize = 16;
/// Unproven connections open at once from one peer address.
pub const PER_PEER: usize = 4;
/// The TLS handshake's bound.
pub const HANDSHAKE: Duration = Duration::from_secs(5);
/// How long a connection without a client certificate stays open after its handshake.
pub const UNPROVEN_LIFE: Duration = Duration::from_secs(5);
/// A connection with a client certificate and no request for this long is closed.
pub const IDLE: Duration = Duration::from_secs(60);
/// The longest wait between two looks at the wall clock against a certificate's end.
const CLOCK_CHECK: Duration = Duration::from_secs(30);
/// The server certificate is issued again with less than this left.
pub const RENEW_LEFT: Duration = Duration::from_secs(12 * 3600);
/// The certificate check's tick.
const TICK: Duration = Duration::from_secs(600);
/// The pause after a handshake found no certificate before the next try.
const RETRY: Duration = Duration::from_secs(5);
/// The bytes a connection buffers, and with that the longest request head.
const BUFFER: usize = 64 * 1024;
/// The pause after an accept that failed, for want of descriptors for instance.
const ACCEPT_PAUSE: Duration = Duration::from_secs(1);
/// What is still open this long after the stop is closed.
const DRAIN: Duration = Duration::from_secs(10);

/// The listener's TLS state: the acceptor (none before the authority is read), the server certificate and the
/// count of program issuing keys installed.
pub struct ProgramsTls {
    names: ListenerNames,
    acceptor: RwLock<Option<TlsAcceptor>>,
    cert: Arc<ServerCert>,
    /// Bumped when a new program issuing key is installed: every open connection closes.
    new_keys: watch::Sender<u64>,
}

impl fmt::Debug for ProgramsTls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProgramsTls")
            .field("names", &self.names)
            .field("has_certificate", &self.cert.current().is_some())
            .finish_non_exhaustive()
    }
}

/// The server certificate the handshakes present; none asks the certificate check to try now.
#[derive(Debug, Default)]
struct ServerCert {
    current: RwLock<Option<Arc<CertifiedKey>>>,
    missing: Notify,
}

impl ServerCert {
    fn current(&self) -> Option<Arc<CertifiedKey>> {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set(&self, key: Arc<CertifiedKey>) {
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = Some(key);
    }
}

impl ResolvesServerCert for ServerCert {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let current = self.current();
        if current.is_none() {
            self.missing.notify_one();
        }
        current
    }
}

/// What the certificate check last installed.
#[derive(Default)]
struct Installed {
    /// The program issuing certificate the client verifier is anchored at.
    program_ca: Option<String>,
    /// Its key's SHA-256.
    program_key: Option<String>,
    /// The server certificate's end.
    not_after: Option<SystemTime>,
    /// The renewal count the server certificate was issued after.
    renewals: Option<u64>,
    /// The last failure logged, so each is logged once per change.
    failure: Option<String>,
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

impl ProgramsTls {
    /// The DNS names its server certificate carries.
    pub(crate) fn names(&self) -> &ListenerNames {
        &self.names
    }

    /// A listener state for `names`, with no certificate yet.
    #[must_use]
    pub fn new(names: ListenerNames) -> Arc<Self> {
        Arc::new(Self {
            names,
            acceptor: RwLock::new(None),
            cert: Arc::new(ServerCert::default()),
            new_keys: watch::Sender::new(0),
        })
    }

    fn acceptor(&self) -> Option<TlsAcceptor> {
        self.acceptor
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The server config whose client verifier is anchored at `program_ca_pem`, with this listener's resolver.
    fn config(&self, program_ca_pem: &str) -> Result<ServerConfig, String> {
        let provider = provider();
        let mut roots = RootCertStore::empty();
        for cert in CertificateDer::pem_slice_iter(program_ca_pem.as_bytes()) {
            let cert = cert.map_err(|e| format!("the program issuing certificate: {e}"))?;
            roots
                .add(cert)
                .map_err(|e| format!("the program issuing certificate: {e}"))?;
        }
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
                .allow_unauthenticated()
                .build()
                .map_err(|e| format!("the client verifier: {e}"))?;
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|e| format!("the TLS versions: {e}"))?
            .with_client_cert_verifier(verifier)
            .with_cert_resolver(Arc::clone(&self.cert) as Arc<dyn ResolvesServerCert>);
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        config.session_storage = Arc::new(NoServerSessionStorage {});
        config.send_tls13_tickets = 0;
        Ok(config)
    }

    /// Brings the listener in line with `authority`: the client verifier at its program issuing certificate (every
    /// open connection closed on a new key) and a server certificate with more than [`RENEW_LEFT`] left, issued
    /// after the `renewals`-th renewal.
    ///
    /// # Errors
    /// A message naming the step that failed; what was installed before stays.
    fn install(
        &self,
        installed: &mut Installed,
        authority: &Authority,
        renewals: u64,
        now: SystemTime,
    ) -> Result<(), String> {
        let program_ca = authority.program_ca_pem();
        if installed.program_ca.as_deref() != Some(program_ca) {
            let key = authority
                .program_key_sha256()
                .map_err(|e| format!("the program issuing key: {e}"))?;
            let config = self.config(program_ca)?;
            *self
                .acceptor
                .write()
                .unwrap_or_else(PoisonError::into_inner) =
                Some(TlsAcceptor::from(Arc::new(config)));
            if installed
                .program_key
                .as_ref()
                .is_some_and(|old| *old != key)
            {
                log(
                    "programs_tls",
                    "new program issuing key: open connections closed",
                );
                self.new_keys.send_modify(|n| *n = n.wrapping_add(1));
            }
            installed.program_ca = Some(program_ca.to_owned());
            installed.program_key = Some(key);
            // A new issuer signs a new server certificate too.
            installed.not_after = None;
        }
        let due = installed.renewals != Some(renewals)
            || installed
                .not_after
                .is_none_or(|end| end.duration_since(now).unwrap_or_default() < RENEW_LEFT);
        if due {
            let issued = authority
                .issue_programs_server(&self.names, now)
                .map_err(|e| format!("the server certificate: {e}"))?;
            self.cert.set(Arc::new(certified(&issued)?));
            installed.not_after = Some(issued.not_after);
            installed.renewals = Some(renewals);
            log("programs_tls", "server certificate issued");
        }
        Ok(())
    }

    /// Keeps the certificates current until `stop` is true: at each [`TICK`], after each issuing-certificate
    /// renewal, and [`RETRY`] after a handshake found no certificate.
    async fn keep(&self, authority: &InstallAuthority, mut stop: watch::Receiver<bool>) {
        let mut renewed = authority.renewals();
        let mut installed = Installed::default();
        loop {
            let renewals = *renewed.borrow_and_update();
            let outcome = match authority.certificates().await {
                Ok(Some(certificates)) => self.install(
                    &mut installed,
                    &certificates.statements.authority(),
                    renewals,
                    SystemTime::now(),
                ),
                // Before `init`: no certificate, every handshake fails.
                Ok(None) => Ok(()),
                Err(e) => Err(e.to_string()),
            };
            match outcome {
                Ok(()) => installed.failure = None,
                Err(e) if installed.failure.as_ref() != Some(&e) => {
                    log("programs_tls_failed", &e);
                    installed.failure = Some(e);
                }
                Err(_) => {}
            }
            let retry = tokio::select! {
                _ = stop.wait_for(|stop| *stop) => return,
                () = sleep(TICK) => false,
                Ok(()) = renewed.changed() => false,
                () = self.cert.missing.notified() => true,
            };
            if retry {
                tokio::select! {
                    _ = stop.wait_for(|stop| *stop) => return,
                    () = sleep(RETRY) => {}
                }
            }
        }
    }

    /// Serves `router` on `listener` with the certificates `authority` gives until `shutdown` completes, then lets
    /// the open requests finish for up to ten seconds and closes what is left.
    ///
    /// # Errors
    /// None yet: an accept that fails is retried after a pause. The result keeps the listeners one shape.
    pub async fn serve<F>(
        self: Arc<Self>,
        listener: TcpListener,
        router: Router,
        authority: Arc<InstallAuthority>,
        metrics: Arc<Metrics>,
        shutdown: F,
    ) -> io::Result<()>
    where
        F: Future<Output = ()> + Send,
    {
        let (stopping, stop) = watch::channel(false);
        let keep = {
            let this = Arc::clone(&self);
            let stop = stop.clone();
            tokio::spawn(async move { this.keep(&authority, stop).await })
        };
        let stopped = async move {
            shutdown.await;
            stopping.send_replace(true);
        };
        let served = self.accept(listener, router, &metrics, stop, stopped).await;
        if let Err(e) = keep.await {
            log("programs_tls_failed", &e.to_string());
        }
        served
    }

    /// The accept loop: connections on `listener` until `shutdown` completes (it sets `stop`), then the drain.
    async fn accept<F>(
        self: Arc<Self>,
        listener: TcpListener,
        router: Router,
        metrics: &Metrics,
        stop: watch::Receiver<bool>,
        shutdown: F,
    ) -> io::Result<()>
    where
        F: Future<Output = ()> + Send,
    {
        let caps = Arc::new(Caps::default());
        let mut open = JoinSet::new();
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, peer)) => match caps.admit(peer.ip()) {
                        Ok(place) => {
                            open.spawn(connection(
                                Arc::clone(&self),
                                stream,
                                peer,
                                place,
                                router.clone(),
                                stop.clone(),
                            ));
                        }
                        Err(reason) => metrics.programs_tls_refused(reason),
                    },
                    Err(e) => {
                        log("programs_tls_accept_failed", &e.to_string());
                        sleep(ACCEPT_PAUSE).await;
                    }
                },
                Some(_) = open.join_next() => {}
            }
        }
        drop(listener);
        let all = async { while open.join_next().await.is_some() {} };
        if timeout(DRAIN, all).await.is_err() {
            log(
                "programs_tls_stopped",
                &format!("closed {} connections still running", open.len()),
            );
        }
        open.shutdown().await;
        Ok(())
    }
}

/// The chain and key of `issued` as rustls serves them.
fn certified(issued: &Issued) -> Result<CertifiedKey, String> {
    let chain = CertificateDer::pem_slice_iter(issued.chain_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("the server chain: {e}"))?;
    let key = PrivateKeyDer::from_pem_slice(issued.key_pem.as_bytes())
        .map_err(|e| format!("the server key: {e}"))?;
    let key = provider()
        .key_provider
        .load_private_key(key)
        .map_err(|e| format!("the server key: {e}"))?;
    Ok(CertifiedKey::new(chain, key))
}

/// The listener's places: the total, the unproven ones and the unproven ones per peer address.
struct Caps {
    total: Arc<Semaphore>,
    unproven: Arc<Semaphore>,
    peers: Mutex<HashMap<IpAddr, usize>>,
}

impl Default for Caps {
    fn default() -> Self {
        Self {
            total: Arc::new(Semaphore::new(TOTAL)),
            unproven: Arc::new(Semaphore::new(UNPROVEN)),
            peers: Mutex::new(HashMap::new()),
        }
    }
}

/// A connection's place: the total's for its life, the unproven ones' until a certificate is verified.
struct Place {
    _total: OwnedSemaphorePermit,
    unproven: Option<Unproven>,
}

/// An unproven connection's place; its drop frees the peer's count.
struct Unproven {
    caps: Arc<Caps>,
    peer: IpAddr,
    _permit: OwnedSemaphorePermit,
}

impl Drop for Unproven {
    fn drop(&mut self) {
        let mut peers = self
            .caps
            .peers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = peers.get_mut(&self.peer) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                peers.remove(&self.peer);
            }
        }
    }
}

impl Caps {
    /// A place for a connection from `peer`, else the refusal's reason word.
    fn admit(self: &Arc<Self>, peer: IpAddr) -> Result<Place, &'static str> {
        let mut peers = self.peers.lock().unwrap_or_else(PoisonError::into_inner);
        let count = peers.get(&peer).copied().unwrap_or(0);
        if count >= PER_PEER {
            return Err("peer_cap");
        }
        let unproven = Arc::clone(&self.unproven)
            .try_acquire_owned()
            .map_err(|_| "unproven_cap")?;
        let total = Arc::clone(&self.total)
            .try_acquire_owned()
            .map_err(|_| "cap")?;
        peers.insert(peer, count + 1);
        drop(peers);
        Ok(Place {
            _total: total,
            unproven: Some(Unproven {
                caps: Arc::clone(self),
                peer,
                _permit: unproven,
            }),
        })
    }
}

/// One connection: the handshake, then HTTP/1.1 until it ends, its time is up, a new issuing key is installed or
/// (gracefully) the listener stops.
async fn connection(
    tls: Arc<ProgramsTls>,
    stream: TcpStream,
    peer: SocketAddr,
    mut place: Place,
    router: Router,
    mut stop: watch::Receiver<bool>,
) {
    // Subscribed before the acceptor is read: a new issuing key installed between the two still ends this connection.
    let mut new_keys = tls.new_keys.subscribe();
    let Some(acceptor) = tls.acceptor() else {
        // Before the authority is read: no handshake can succeed; ask for the certificate.
        tls.cert.missing.notify_one();
        return;
    };
    let Ok(Ok(stream)) = timeout(HANDSHAKE, acceptor.accept(stream)).await else {
        return;
    };
    let leaf = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(<[_]>::first)
        .map(|cert| PeerLeaf(Arc::from(cert.as_ref())));
    let proven = leaf.is_some();
    let ends = match &leaf {
        // The verifier accepted the leaf, so it parses; one that does not ends now.
        Some(leaf) => certificate_not_after(&leaf.0).unwrap_or(SystemTime::UNIX_EPOCH),
        None => SystemTime::now() + UNPROVEN_LIFE,
    };
    if proven {
        place.unproven = None;
    }
    let service = router.map_request(move |mut request: Request<Incoming>| {
        request.extensions_mut().insert(ConnectInfo(peer));
        if let Some(leaf) = &leaf {
            request.extensions_mut().insert(leaf.clone());
        }
        request
    });
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(if proven { IDLE } else { UNPROVEN_LIFE })
        .max_buf_size(BUFFER)
        // Without a certificate: one answer, then the connection closes.
        .keep_alive(proven);
    let connection =
        builder.serve_connection(TokioIo::new(stream), TowerToHyperService::new(service));
    tokio::pin!(connection);
    let mut stopping = false;
    loop {
        let left = ends.duration_since(SystemTime::now()).unwrap_or_default();
        if left.is_zero() {
            return;
        }
        tokio::select! {
            _ = connection.as_mut() => return,
            // The wall clock is read again at least every `CLOCK_CHECK`: a monotonic sleep alone stands still while
            // the machine is suspended and does not follow a change of the clock.
            () = sleep(left.min(CLOCK_CHECK)) => {}
            Ok(()) = new_keys.changed() => return,
            _ = stop.wait_for(|stop| *stop), if !stopping => {
                stopping = true;
                connection.as_mut().graceful_shutdown();
            }
        }
    }
}

#[cfg(test)]
mod tests;
