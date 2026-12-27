// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The checks of the listeners' settings: which addresses a plain-HTTP listener may bind, the public listener's
//! forwarded-address rule, and the object store's address in the console's policy header.

use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroUsize;

use axum::http::HeaderName;
use krishiv_platform_api::console::Console;
use krishiv_platform_api::forwarded::{Forwarded, ProxyNetwork};

use super::{
    CONTAINER_PUBLISHED_ON_LOOPBACK, LISTEN_MAPPED_ADDRESS, PUBLIC_BIND_NEEDS_TLS,
    PUBLIC_FORWARDED_HEADER, PUBLIC_TRUSTED_NETWORKS, PUBLIC_TRUSTED_PROXIES, ServeError, log,
};

/// The public listener's forwarded-address rule from [`PUBLIC_TRUSTED_PROXIES`], [`PUBLIC_FORWARDED_HEADER`] and
/// [`PUBLIC_TRUSTED_NETWORKS`].
pub(super) fn forwarded(
    var: &impl Fn(&str) -> Option<String>,
) -> Result<Option<Forwarded>, ServeError> {
    let trusted = match var(PUBLIC_TRUSTED_PROXIES) {
        None => 0,
        Some(text) => text.trim().parse::<usize>().map_err(|e| {
            ServeError::Config(format!(
                "{PUBLIC_TRUSTED_PROXIES}: `{text}` is not a count of proxies: {e}"
            ))
        })?,
    };
    let header = var(PUBLIC_FORWARDED_HEADER);
    let networks = var(PUBLIC_TRUSTED_NETWORKS);
    let Some(trusted) = NonZeroUsize::new(trusted) else {
        // A header or networks without proxies would be ignored: say so rather than serve the proxy's address for
        // every caller.
        return match (header, networks) {
            (Some(_), _) => Err(ServeError::Config(format!(
                "{PUBLIC_FORWARDED_HEADER} is set but {PUBLIC_TRUSTED_PROXIES} is not above 0"
            ))),
            (None, Some(_)) => Err(ServeError::Config(format!(
                "{PUBLIC_TRUSTED_NETWORKS} is set but {PUBLIC_TRUSTED_PROXIES} is not above 0"
            ))),
            (None, None) => Ok(None),
        };
    };
    let networks = networks
        .as_deref()
        .unwrap_or("")
        .split(',')
        .filter(|n| !n.trim().is_empty())
        .map(|n| {
            n.parse::<ProxyNetwork>()
                .map_err(|e| ServeError::Config(format!("{PUBLIC_TRUSTED_NETWORKS}: {e}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if networks.is_empty() {
        // Without them every request would be refused, or (the old rule) a direct caller chooses its address.
        return Err(ServeError::Config(format!(
            "{PUBLIC_TRUSTED_PROXIES} is above 0 but {PUBLIC_TRUSTED_NETWORKS} names no network"
        )));
    }
    let text = header.unwrap_or_else(|| Forwarded::DEFAULT_HEADER.to_owned());
    let name = HeaderName::try_from(text.trim().to_ascii_lowercase()).map_err(|e| {
        ServeError::Config(format!(
            "{PUBLIC_FORWARDED_HEADER}: `{text}` is not a header name: {e}"
        ))
    })?;
    Ok(Some(Forwarded::new(name, trusted, networks)))
}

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

/// The object store's address for the console's `connect-src`, or `None` with a log line when the policy header cannot
/// name its host: the store works for the server, so `serve` starts, and only uploads from the browser do not.
pub(super) fn browser_origin(endpoint: &str) -> Option<&str> {
    let known = Console::can_connect_to(endpoint);
    if !known {
        log(
            "console",
            &format!(
                "{}: the browser cannot upload to `{endpoint}`: the policy header cannot name it",
                crate::object_store::URL
            ),
        );
    }
    known.then_some(endpoint)
}
