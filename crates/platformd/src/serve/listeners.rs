// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The checks of a listener's address: loopback or not, and the refusal of plain HTTP on any other address.

use std::net::{IpAddr, SocketAddr};

use super::{
    CONTAINER_PUBLISHED_ON_LOOPBACK, LISTEN_MAPPED_ADDRESS, PUBLIC_BIND_NEEDS_TLS, ServeError, log,
};

/// Whether [`CONTAINER_PUBLISHED_ON_LOOPBACK`] is on: `1`; unset or empty is off.
///
/// # Errors
/// [`ServeError::Config`] naming the variable for any other value.
pub(super) fn published_on_loopback(
    var: impl Fn(&str) -> Option<String>,
) -> Result<bool, ServeError> {
    match var(CONTAINER_PUBLISHED_ON_LOOPBACK).as_deref() {
        None | Some("") => Ok(false),
        Some("1") => Ok(true),
        Some(other) => Err(ServeError::Config(format!(
            "{CONTAINER_PUBLISHED_ON_LOOPBACK}: `{other}` is not `1` (unset it to turn it off)"
        ))),
    }
}

/// Whether `addr` is a loopback address (`127.0.0.0/8`, `::1`).
///
/// # Errors
/// [`ServeError::Config`] with [`LISTEN_MAPPED_ADDRESS`] naming `name` for an IPv4-mapped IPv6 address, loopback
/// or not.
pub fn listen_loopback(name: &str, addr: SocketAddr) -> Result<bool, ServeError> {
    match addr.ip() {
        IpAddr::V6(ip) if ip.to_ipv4_mapped().is_some() => Err(ServeError::Config(format!(
            "{LISTEN_MAPPED_ADDRESS}: {name}: `{addr}` is an IPv4-mapped address; give the IPv4 address itself"
        ))),
        ip => Ok(ip.is_loopback()),
    }
}

/// Refuses a plain-HTTP listener's address (public, ops) that is not loopback: `serve` has no TLS certificate
/// and key, and a session cookie, a token or a password must never cross a network in clear text. A wildcard
/// address is refused too: it listens on every interface. With `published_on_loopback`
/// ([`CONTAINER_PUBLISHED_ON_LOOPBACK`]) a non-loopback address is taken, and a warning naming the variable is
/// logged.
///
/// # Errors
/// [`ServeError::Config`] naming `name`: [`PUBLIC_BIND_NEEDS_TLS`] for a non-loopback address,
/// [`LISTEN_MAPPED_ADDRESS`] for an IPv4-mapped one.
pub fn check_plain_listener(
    name: &str,
    addr: SocketAddr,
    published_on_loopback: bool,
) -> Result<SocketAddr, ServeError> {
    if listen_loopback(name, addr)? {
        return Ok(addr);
    }
    if published_on_loopback {
        log(
            "listen_not_loopback",
            &format!(
                "{name} binds `{addr}` because {CONTAINER_PUBLISHED_ON_LOOPBACK} is set: only the compose form, \
                 whose container port is published on the host's loopback, may set it"
            ),
        );
        return Ok(addr);
    }
    Err(ServeError::Config(format!(
        "{PUBLIC_BIND_NEEDS_TLS}: {name}: `{addr}` is not a loopback address (127.0.0.0/8, ::1), and this listener \
         speaks plain HTTP: no TLS certificate and key are configured"
    )))
}
