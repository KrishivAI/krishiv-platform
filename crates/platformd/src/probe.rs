// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `platformd probe --ready`: the compose healthcheck (`deploy/compose/compose.yml`, AO1-1). One `GET /readyz` on
//! the ops listener that [`LISTEN_OPS`] names, the address `serve` binds; ready only on a `200` answer. No HTTP
//! client crate: the request is one line of HTTP/1.1 and only the status line of the answer is read.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

use crate::serve::{LISTEN_NOT_IP, LISTEN_OPS};

/// How long the probe waits for the whole answer (connect, request, status line).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The most of the answer the probe reads looking for the end of the status line.
const STATUS_LINE_MAX: usize = 1024;

/// Why the probe could not tell whether `platformd` is ready.
#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    /// [`LISTEN_OPS`] is missing or not an address.
    #[error("{0}")]
    Config(String),
    /// Connecting, writing or reading failed.
    #[error("{addr}: {source}")]
    Io {
        /// The ops address probed.
        addr: SocketAddr,
        /// The failure.
        source: io::Error,
    },
    /// No whole status line within [`PROBE_TIMEOUT`].
    #[error("{0}: no answer within {secs} s", secs = PROBE_TIMEOUT.as_secs())]
    Timeout(SocketAddr),
    /// The answer does not start with an HTTP status line.
    #[error("{0}: the answer is not HTTP")]
    NotHttp(SocketAddr),
}

/// The ops address to probe, from [`LISTEN_OPS`]. An unspecified address (`0.0.0.0`, `::`), which `serve` binds
/// on every interface, is probed on the loopback of its family.
///
/// # Errors
/// [`ProbeError::Config`] naming the variable when it is missing or not an address.
pub fn ops_addr(var: impl Fn(&str) -> Option<String>) -> Result<SocketAddr, ProbeError> {
    let text =
        var(LISTEN_OPS).ok_or_else(|| ProbeError::Config(format!("{LISTEN_OPS} is not set")))?;
    let mut addr: SocketAddr = text.parse().map_err(|e| {
        ProbeError::Config(format!(
            "{LISTEN_NOT_IP}: {LISTEN_OPS}: `{text}` is not an IP address and port: {e}"
        ))
    })?;
    if addr.ip().is_unspecified() {
        addr.set_ip(match addr.ip() {
            IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
        });
    }
    Ok(addr)
}

/// Whether the ops listener at `addr` answers `GET /readyz` with `200` within `timeout`. Any other status (the
/// listener answers `503` while not ready) is `false`.
///
/// # Errors
/// [`ProbeError`] when nothing at `addr` answers, the answer is late or it is not HTTP.
pub async fn ready(addr: SocketAddr, timeout: Duration) -> Result<bool, ProbeError> {
    let status = tokio::time::timeout(timeout, readyz_status(addr))
        .await
        .map_err(|_| ProbeError::Timeout(addr))??;
    Ok(status == 200)
}

/// The status code of `GET /readyz` at `addr`.
async fn readyz_status(addr: SocketAddr) -> Result<u16, ProbeError> {
    let io = |source| ProbeError::Io { addr, source };
    let mut stream = TcpStream::connect(addr).await.map_err(io)?;
    let request = format!("GET /readyz HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.map_err(io)?;
    let mut answer = Vec::with_capacity(128);
    let mut chunk = [0_u8; 256];
    while !answer.windows(2).any(|w| w == b"\r\n") {
        if answer.len() >= STATUS_LINE_MAX {
            return Err(ProbeError::NotHttp(addr));
        }
        let n = stream.read(&mut chunk).await.map_err(io)?;
        if n == 0 {
            return Err(ProbeError::NotHttp(addr));
        }
        answer.extend_from_slice(&chunk[..n]);
    }
    status_code(&answer).ok_or(ProbeError::NotHttp(addr))
}

/// The code of an HTTP/1.x status line (`HTTP/1.1 200 OK`).
fn status_code(answer: &[u8]) -> Option<u16> {
    let line = answer.split(|b| *b == b'\r').next()?;
    let line = std::str::from_utf8(line).ok()?;
    let mut parts = line.split(' ');
    let version = parts.next()?;
    if !version.starts_with("HTTP/1.") {
        return None;
    }
    let code = parts.next()?;
    if code.len() != 3 {
        return None;
    }
    code.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::{ops_addr, status_code};
    use crate::serve::{LISTEN_NOT_IP, LISTEN_OPS};

    #[test]
    fn the_ops_address_probes_loopback_for_a_wildcard_and_refuses_a_host_name() {
        let addr = |text: &str| {
            let text = text.to_owned();
            ops_addr(move |name| (name == LISTEN_OPS).then(|| text.clone()))
                .map(|a| a.to_string())
                .map_err(|e| e.to_string())
        };
        assert_eq!(addr("0.0.0.0:8471"), Ok("127.0.0.1:8471".to_owned()));
        assert_eq!(addr("[::]:8471"), Ok("[::1]:8471".to_owned()));
        assert!(
            addr("localhost:8471")
                .is_err_and(|m| m.starts_with(&format!("{LISTEN_NOT_IP}: {LISTEN_OPS}:")))
        );
    }

    #[test]
    fn a_status_line_gives_its_code() {
        assert_eq!(status_code(b"HTTP/1.1 200 OK\r\n"), Some(200));
        assert_eq!(
            status_code(b"HTTP/1.0 503 Service Unavailable\r\n"),
            Some(503)
        );
        assert_eq!(status_code(b"HTTP/2 200\r\n"), None);
        assert_eq!(status_code(b"HTTP/1.1 2000 OK\r\n"), None);
        assert_eq!(status_code(b"HTTP/1.1 abc OK\r\n"), None);
        assert_eq!(status_code(b"SSH-2.0-OpenSSH\r\n"), None);
        assert_eq!(status_code(b"HTTP/1.1\r\n"), None);
        assert_eq!(status_code(b"\xff\xfe\r\n"), None);
    }
}
