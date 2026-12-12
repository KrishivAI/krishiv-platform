// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The public listener's forwarded-address rule: which address a request comes from when the listener sits
//! behind reverse proxies.
//!
//! [`crate::serve::serve_tcp`] gives each request its TCP peer as `ConnectInfo<SocketAddr>`, which the sign-in
//! records (`client_ip`) and the per-peer sign-in limit read. Behind a proxy that peer is the proxy, so every
//! caller would share one address and one limit. **Off by default:** without a rule the peer is the address and
//! any forwarded header is ignored (a caller can write one itself).
//!
//! With a rule ([`Forwarded`]: a header and the count `n` of trusted proxies in front of the listener), each
//! trusted proxy appends the address it received from to the header, so the last `n - 1` entries are the inner
//! proxies' and the entry `n` from the end is the address the outermost trusted proxy saw: the caller's. Entries
//! further left were written by the caller or by proxies not trusted, and are never read. A request whose header
//! has fewer than `n` entries did not pass through every trusted proxy (or the count is wrong); it is refused with
//! `400 invalid_request`, as is an entry that is not an address, rather than counted under the proxy's address.
//! The header is the comma-separated address list of `X-Forwarded-For` (several header lines are one list, in
//! order); an entry may carry a port (`203.0.113.7:4711`, `[2001:db8::1]:4711`), which is dropped. An IPv4-mapped
//! IPv6 entry (`::ffff:203.0.113.7`) is read as its IPv4 address, so one caller has one key.
//!
//! **The TCP peer must be a trusted proxy.** The rule also names the networks the proxies connect from
//! ([`ProxyNetwork`], at least one): a request whose TCP peer is in none of them did not come through a trusted
//! proxy (a caller that reaches the listener directly could write the `n` entries itself and choose its own
//! address, its per-peer sign-in limit and the `client_ip` of its records), and is refused with `400
//! invalid_request` before the header is read. So is a request without a `ConnectInfo<SocketAddr>` peer (a router
//! not served by [`crate::serve::serve_tcp`]). The check covers the innermost proxy only, the one the listener
//! sees; the `n - 1` inner entries are trusted on its word, so each inner proxy must accept connections only
//! from the proxy in front of it.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroUsize;
use std::str::FromStr;

use axum::Router;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use krishiv_platform_types::{ApiError, ErrorCode};

use crate::respond::{ErrorLog, HttpError, finish, new_support_id};

/// The forwarded-address rule of a listener behind `trusted` reverse proxies (see the module documentation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forwarded {
    header: HeaderName,
    trusted: NonZeroUsize,
    networks: Vec<ProxyNetwork>,
}

/// A network trusted proxies connect from: an address and a prefix length (`10.0.0.0/8`, `2001:db8::/32`; a bare
/// address is the one address). An IPv4-mapped IPv6 peer is matched as its IPv4 address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProxyNetwork {
    addr: IpAddr,
    prefix: u8,
}

impl ProxyNetwork {
    /// Whether `ip` is in this network.
    #[must_use]
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip.to_canonical()) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                mask32(self.prefix) & u32::from(ip) == u32::from(net)
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                mask128(self.prefix) & u128::from(ip) == u128::from(net)
            }
            _ => false,
        }
    }
}

fn mask32(prefix: u8) -> u32 {
    u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0)
}

fn mask128(prefix: u8) -> u128 {
    u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0)
}

impl fmt::Display for ProxyNetwork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

/// Why a text is not a [`ProxyNetwork`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidNetwork(String);

impl FromStr for ProxyNetwork {
    type Err = InvalidNetwork;

    /// `address/prefix` or a bare address. Refuses set bits past the prefix (`10.0.0.1/8`): a typo that would
    /// otherwise trust a different network than the one written. A bare IPv4-mapped address is its IPv4 address;
    /// a mapped address with a prefix is refused (write the IPv4 network).
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim();
        let invalid = |why: &str| InvalidNetwork(format!("`{text}` {why}"));
        let (addr, prefix) = match text.split_once('/') {
            Some((addr, prefix)) => {
                // `u8::from_str` takes a sign (`+8`) and leading zeros (`08`): a prefix length is digits, no
                // leading zero, so one network has one spelling.
                let leading_zero = prefix.len() > 1 && prefix.starts_with('0');
                if prefix.is_empty() || leading_zero || !prefix.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(invalid("has a prefix length that is not a number"));
                }
                (
                    addr,
                    Some(
                        prefix
                            .parse::<u8>()
                            .map_err(|_| invalid("has a prefix length that is not a number"))?,
                    ),
                )
            }
            None => (text, None),
        };
        let written = addr
            .parse::<IpAddr>()
            .map_err(|_| invalid("is not an address or a network"))?;
        let addr = written.to_canonical();
        // An IPv4-mapped address is the IPv4 address, but its prefix would be counted in IPv6 bits in one
        // spelling and IPv4 bits in the other: a mapped network is written in its IPv4 form.
        if prefix.is_some() && addr != written {
            return Err(invalid(
                "is an IPv4-mapped network: write it as an IPv4 network",
            ));
        }
        let bits = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(bits);
        if prefix > bits {
            return Err(invalid("has a prefix length past the address's bits"));
        }
        let fits = match addr {
            IpAddr::V4(ip) => mask32(prefix) & u32::from(ip) == u32::from(ip),
            IpAddr::V6(ip) => mask128(prefix) & u128::from(ip) == u128::from(ip),
        };
        if !fits {
            return Err(invalid("has address bits set past its prefix length"));
        }
        Ok(Self { addr, prefix })
    }
}

impl Forwarded {
    /// The default header, `x-forwarded-for`.
    pub const DEFAULT_HEADER: &'static str = "x-forwarded-for";

    /// The rule for `trusted` proxies that each append to `header`, the innermost connecting from one of
    /// `networks` (none: every request is refused).
    #[must_use]
    pub const fn new(
        header: HeaderName,
        trusted: NonZeroUsize,
        networks: Vec<ProxyNetwork>,
    ) -> Self {
        Self {
            header,
            trusted,
            networks,
        }
    }

    /// The header the proxies append to.
    #[must_use]
    pub const fn header(&self) -> &HeaderName {
        &self.header
    }

    /// The number of trusted proxies.
    #[must_use]
    pub const fn trusted(&self) -> NonZeroUsize {
        self.trusted
    }

    /// The networks the innermost trusted proxy connects from.
    #[must_use]
    pub fn networks(&self) -> &[ProxyNetwork] {
        &self.networks
    }

    /// The caller's address of a request from TCP `peer` with `headers`: the entry [`Forwarded::trusted`] from the
    /// end of the header's list (an IPv4-mapped address as its IPv4 address).
    ///
    /// # Errors
    /// `invalid_request` when `peer` is in none of [`Forwarded::networks`], or the list has fewer entries, an
    /// empty entry, or that entry is not an address.
    pub fn client(&self, peer: IpAddr, headers: &HeaderMap) -> Result<IpAddr, ApiError> {
        if !self.networks.iter().any(|n| n.contains(peer)) {
            return Err(not_through_a_proxy());
        }
        let mut entries = Vec::new();
        for value in headers.get_all(&self.header) {
            let text = value.to_str().map_err(|_| refused("is not text"))?;
            for entry in text.split(',') {
                let entry = entry.trim();
                if entry.is_empty() {
                    return Err(refused("has an empty entry"));
                }
                entries.push(entry);
            }
        }
        let at = entries
            .len()
            .checked_sub(self.trusted.get())
            .ok_or_else(|| {
                refused("has fewer entries than the trusted proxies in front of this listener")
            })?;
        let entry = entries[at];
        entry
            .parse::<IpAddr>()
            .or_else(|_| entry.parse::<SocketAddr>().map(|a| a.ip()))
            .map(|ip| ip.to_canonical())
            .map_err(|_| refused("names something that is not an address"))
    }

    /// Wraps `router` so each request's `ConnectInfo<SocketAddr>` is the caller's address under this rule (port
    /// `0`), or the request is refused (see the module documentation). Applied outside every router of the
    /// listener, so it covers the routes merged beside the frame too.
    pub fn apply(self, router: Router) -> Router {
        router.layer(axum::middleware::from_fn_with_state(self, rewrite))
    }
}

fn not_through_a_proxy() -> ApiError {
    ApiError::new(
        ErrorCode::InvalidRequest,
        "The request did not come from a trusted proxy of this listener.",
    )
    .with_hint("Send the request through the proxies this listener is configured for.")
}

fn refused(why: &str) -> ApiError {
    ApiError::new(
        ErrorCode::InvalidRequest,
        format!("The request's forwarded-address header {why}."),
    )
    .with_hint("Send the request through the proxies this listener is configured for.")
}

async fn rewrite(State(rule): State<Forwarded>, mut request: Request, next: Next) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(peer)| peer.ip());
    let client = peer.map_or_else(
        || Err(not_through_a_proxy()),
        |peer| rule.client(peer, request.headers()),
    );
    match client {
        Ok(ip) => {
            request
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::new(ip, 0)));
            next.run(request).await
        }
        // Outside the frame: the frame's own body and support id, written here.
        Err(error) => finish(
            HttpError(error).into_response(),
            new_support_id(),
            request.method(),
            &ErrorLog::default(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    /// The innermost proxy's address in the tests, inside [`proxies`].
    const PROXY: &str = "10.0.0.2";

    fn proxies() -> Vec<ProxyNetwork> {
        vec![net("10.0.0.0/8"), net("2001:db8:ff::/48")]
    }

    fn net(text: &str) -> ProxyNetwork {
        text.parse().unwrap_or(ProxyNetwork {
            addr: IpAddr::from([255, 255, 255, 255]),
            prefix: 32,
        })
    }

    fn rule(n: usize) -> Forwarded {
        Forwarded::new(
            HeaderName::from_static(Forwarded::DEFAULT_HEADER),
            NonZeroUsize::new(n).unwrap_or(NonZeroUsize::MIN),
            proxies(),
        )
    }

    fn headers(lines: &[&'static str]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for line in lines {
            map.append(
                HeaderName::from_static(Forwarded::DEFAULT_HEADER),
                HeaderValue::from_static(line),
            );
        }
        map
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap_or(IpAddr::from([0, 0, 0, 0]))
    }

    #[test]
    fn the_entry_n_from_the_end_is_the_caller() {
        // One proxy: it appended the caller; whatever the caller wrote before is ignored.
        let spoofed = headers(&["198.51.100.9, 203.0.113.7"]);
        assert_eq!(rule(1).client(ip(PROXY), &spoofed), Ok(ip("203.0.113.7")));
        // Two proxies: the inner one appended the outer one's address.
        assert_eq!(rule(2).client(ip(PROXY), &spoofed), Ok(ip("198.51.100.9")));
        // Several header lines are one list, in order.
        let lines = headers(&["198.51.100.9", "203.0.113.7, 10.0.0.2"]);
        assert_eq!(rule(2).client(ip(PROXY), &lines), Ok(ip("203.0.113.7")));
    }

    #[test]
    fn an_ipv4_mapped_entry_is_its_ipv4_address() {
        let rule = rule(1);
        for line in [
            "::ffff:203.0.113.7",
            "[::ffff:203.0.113.7]:4711",
            "203.0.113.7",
        ] {
            assert_eq!(
                rule.client(ip(PROXY), &headers(&[line])),
                Ok(ip("203.0.113.7")),
                "{line}"
            );
        }
        assert_eq!(
            rule.client(ip(PROXY), &headers(&["2001:db8::1"])),
            Ok(ip("2001:db8::1"))
        );
    }

    #[test]
    fn a_port_is_dropped() {
        assert_eq!(
            rule(1).client(ip(PROXY), &headers(&["203.0.113.7:4711"])),
            Ok(ip("203.0.113.7"))
        );
        assert_eq!(
            rule(1).client(ip(PROXY), &headers(&["[2001:db8::1]:4711"])),
            Ok(ip("2001:db8::1"))
        );
        assert_eq!(
            rule(1).client(ip(PROXY), &headers(&["2001:db8::1"])),
            Ok(ip("2001:db8::1"))
        );
    }

    #[test]
    fn too_few_entries_or_a_bad_entry_is_refused() {
        for lines in [
            &[][..],
            &["203.0.113.7"][..],
            &["unknown, 10.0.0.2"][..],
            &["203.0.113.7,, 10.0.0.2"][..],
        ] {
            let refused = rule(2).client(ip(PROXY), &headers(lines));
            assert_eq!(
                refused.map_err(|e| e.code()),
                Err(ErrorCode::InvalidRequest),
                "{lines:?}"
            );
        }
    }

    #[test]
    fn a_network_is_parsed_and_matched() {
        let ten = net("10.0.0.0/8");
        assert_eq!(ten.to_string(), "10.0.0.0/8");
        assert!(ten.contains(ip("10.255.0.1")));
        assert!(ten.contains(ip("::ffff:10.1.2.3")));
        assert!(!ten.contains(ip("11.0.0.1")));
        assert!(!ten.contains(ip("2001:db8::1")));
        let one = net(" 192.0.2.7 ");
        assert_eq!(one.to_string(), "192.0.2.7/32");
        assert!(one.contains(ip("192.0.2.7")));
        assert!(!one.contains(ip("192.0.2.8")));
        let v6 = net("2001:db8:ff::/48");
        assert!(v6.contains(ip("2001:db8:ff:1::9")));
        assert!(!v6.contains(ip("2001:db8:fe::9")));
        assert!(!v6.contains(ip("10.0.0.2")));
        // A mapped network is its IPv4 network; /0 is every address of its family.
        assert_eq!(net("::ffff:10.0.0.0").to_string(), "10.0.0.0/32");
        let all = net("0.0.0.0/0");
        assert!(all.contains(ip("203.0.113.7")));
        assert!(!all.contains(ip("2001:db8::1")));
        assert!(net("::/0").contains(ip("2001:db8::1")));
    }

    #[test]
    fn a_malformed_network_is_refused() {
        for text in [
            "",
            "10.0.0.0/",
            "10.0.0.0/33",
            "2001:db8::/129",
            "10.0.0.1/8",
            "2001:db8::1/32",
            "10.0.0.0/x",
            "example.com",
            "10.0.0.0/8/8",
            "10.0.0.0/+8",
            "10.0.0.0/08",
            "10.0.0.0/000",
            "10.0.0.0/ 8",
            "::ffff:10.0.0.0/8",
            "::ffff:10.0.0.0/104",
        ] {
            assert!(text.parse::<ProxyNetwork>().is_err(), "{text:?}");
        }
    }

    #[test]
    fn a_peer_outside_the_proxy_networks_is_refused() {
        let lines = headers(&["203.0.113.7"]);
        assert_eq!(
            rule(1).client(ip("2001:db8:ff::2"), &lines),
            Ok(ip("203.0.113.7"))
        );
        for peer in ["11.0.0.2", "203.0.113.7", "2001:db8::2"] {
            let refused = rule(1).client(ip(peer), &lines);
            assert_eq!(
                refused.map_err(|e| e.code()),
                Err(ErrorCode::InvalidRequest),
                "{peer}"
            );
        }
        let none = Forwarded::new(
            HeaderName::from_static(Forwarded::DEFAULT_HEADER),
            NonZeroUsize::MIN,
            Vec::new(),
        );
        assert!(none.client(ip(PROXY), &lines).is_err());
    }
}
