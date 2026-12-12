// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The four listeners of `platformd`, each its own port: public (the four roots and the console),
//! program-internal (`/internal/v1/`; on one machine a Unix socket with file permissions), compute-internal
//! (`/internal/compute/v1/`) and ops (`/livez`, `/readyz`, `/metrics`, no credential, nothing else).
//!
//! Each listener's router is built from the one route table with only that listener's entries
//! ([`crate::ApiRouter`] refuses an entry of another listener), so no internal route can answer on the public
//! listener, and the ops listener serves its three routes alone. This module binds and serves them; `platformd`
//! chooses the addresses.
//!
//! **Not served here yet:** the compute-internal listener carries internal tokens from pods that run customer
//! code, so it is served only over the TLS server of TA4.20 (a server certificate under the install authority's
//! server-certificate key, identity spec section 3), which the client-certificate work builds; never over
//! [`serve_tcp`]'s plain TCP. The program-internal listener is the Unix socket here ([`serve_unix`]) and, on the
//! other forms of install, that same TLS server with client certificates.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use krishiv_platform_types::{ApiError, ErrorCode};
use tokio::net::{TcpListener, UnixListener};

use crate::internal::UnixPeer;
use crate::respond::{FrameConfig, HttpError};
use crate::route::{Audit, Credential, Listener, Method, RouteEntry, RouteTable};
use crate::router::{ApiRouter, MountError};

/// `GET /livez`: the process answers.
pub static LIVEZ: RouteEntry = RouteEntry::new(
    Method::Get,
    "/livez",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.on(Listener::Ops)
.cost(0, 0)
.phase(1);

/// `GET /readyz`: the process can serve (its store answers).
pub static READYZ: RouteEntry = RouteEntry::new(
    Method::Get,
    "/readyz",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.on(Listener::Ops)
.cost(0, 1)
.phase(1);

/// `GET /metrics`: the Prometheus text exposition.
pub static METRICS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/metrics",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.on(Listener::Ops)
.cost(0, 0)
.phase(1);

/// The ops listener's entries, which every platform table includes.
#[must_use]
pub fn ops_entries() -> Vec<&'static RouteEntry> {
    vec![&LIVEZ, &READYZ, &METRICS]
}

/// A future the ops probe returns.
pub type ProbeFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the ops listener asks the process.
pub trait OpsProbe: Send + Sync + 'static {
    /// Whether the process can serve: `/readyz` is `200` then, `503` otherwise.
    fn ready(&self) -> ProbeFuture<'_, bool>;

    /// The metrics in the Prometheus text format (the telemetry crate's registry, OB-T1).
    fn metrics(&self) -> ProbeFuture<'_, String>;
}

/// The ops listener's router: [`LIVEZ`], [`READYZ`] and [`METRICS`] of `table`, in the frame, answered by
/// `probe`.
///
/// # Errors
/// [`MountError`] when `table` lacks one of the three or has another ops entry.
pub fn ops_router(
    table: RouteTable,
    probe: Arc<dyn OpsProbe>,
    config: FrameConfig,
) -> Result<Router, MountError> {
    ApiRouter::new(table, Listener::Ops)
        .mount(&LIVEZ, || async { (StatusCode::OK, "ok\n") })?
        .mount(&READYZ, ready)?
        .mount(&METRICS, metrics)?
        .finish(probe, config)
}

async fn ready(State(probe): State<Arc<dyn OpsProbe>>) -> Response {
    if probe.ready().await {
        (StatusCode::OK, "ready\n").into_response()
    } else {
        // In the one error shape: the frame turns an error answer without it into `500 internal`.
        HttpError(
            ApiError::new(ErrorCode::Unavailable, "The process is not ready.")
                .with_hint("Retry later."),
        )
        .into_response()
    }
}

async fn metrics(State(probe): State<Arc<dyn OpsProbe>>) -> Response {
    let mut response = probe.metrics().await.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
    );
    response
}

/// Serves `router` on plain TCP until `shutdown` completes, then lets the open requests finish: for the ops
/// listener (inside the pod network) and the public listener behind its own TLS terminator. Never for an internal
/// listener (see the module documentation). Each request carries the connection's peer as
/// `ConnectInfo<SocketAddr>` (the sign-in records' address and the per-peer sign-in limit read it); behind
/// reverse proxies, [`crate::forwarded::Forwarded`] replaces it with the caller's.
///
/// # Errors
/// The listener's I/O error.
pub async fn serve_tcp<F>(listener: TcpListener, router: Router, shutdown: F) -> io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

/// Binds the program-internal Unix socket at `path` and sets its mode (as `0o660`: the programs' group may
/// connect, no one else). A stale socket file there (a previous run's, which nothing answers) is removed first;
/// a live one (a second `platformd` running) is `AddrInUse`, and any other file is left and the bind fails.
///
/// **The directory is the wall that closes the window between the bind and the mode change:** it must give
/// others no access at all (`AddrInUse` aside, `PermissionDenied` otherwise), so no user outside `platformd`'s
/// and the programs' group can reach the socket even while it has the process's default mode. The peer's user id
/// is checked on every request on top ([`crate::internal::PeerPrograms`]).
/// A shared volume (a Kubernetes `emptyDir` is `0777`) is not such a directory: `platformd` makes its own `0750`
/// directory inside it and binds there.
///
/// # Errors
/// The bind's or the mode change's I/O error; `PermissionDenied` for a directory that others may enter;
/// `AddrInUse` for a socket that answers; `AlreadyExists` for a file that is not a socket.
pub fn bind_unix(path: &Path, mode: u32) -> io::Result<UnixListener> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let dir_mode = std::fs::metadata(dir)?.permissions().mode();
    if dir_mode & 0o007 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} lets others in (mode {:o}): the socket's directory gives others no access",
                dir.display(),
                dir_mode & 0o777
            ),
        ));
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => {
            if std::os::unix::net::UnixStream::connect(path).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("{} is answered by a running process", path.display()),
                ));
            }
            // A concurrent unlink (another stale-socket sweep) may win the race; the path is free either way.
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists and is not a socket", path.display()),
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    Ok(listener)
}

/// Serves `router` on the program-internal Unix socket until `shutdown` completes. Each request carries the
/// connection's [`UnixPeer`] (as `ConnectInfo`), which [`crate::internal::PeerPrograms`] reads.
///
/// # Errors
/// The listener's I/O error.
pub async fn serve_unix<F>(listener: UnixListener, router: Router, shutdown: F) -> io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<UnixPeer>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}
