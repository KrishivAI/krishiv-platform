// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! PROXY protocol version 2 (router.md section 2, steps 1 and 5, RN1): read from a trusted load balancer in
//! front of the router, written to a target marked `proxy_protocol` before the buffered hello.
//!
//! The header is the 12-byte signature, a version/command byte (`0x20` LOCAL, `0x21` PROXY), a family/protocol
//! byte, a 16-bit length, then the addresses and TLVs. The reader takes the client's address from a PROXY
//! command over TCP (IPv4 or IPv6) and ignores the TLVs; a PROXY command of any other family is refused (the
//! balancer could not describe the client, and its own address must never stand in for one). Only a LOCAL
//! command (the balancer's own health check) gives no address, and the peer's own is used. It reads
//! untrusted bytes, so every length is checked and it never panics (fuzzed in the tests). The writer always
//! sends a PROXY command over TCP with the client's address, the router's local address and one TLV of the
//! custom range, [`TLV_PATH`].

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// The signature that starts every version 2 header.
pub const SIGNATURE: [u8; 12] = [
    0x0D, 0x0A, 0x0D, 0x0A, 0x00, 0x0D, 0x0A, 0x51, 0x55, 0x49, 0x54, 0x0A,
];

/// The longest header read: the fixed 16 bytes and 520 of addresses and TLVs (HAProxy's 536-byte bound).
pub const MAX_HEADER: usize = 536;

/// The TLV type of the path (`public` or `private_link`), the first of the custom range `0xE0`..=`0xEF`.
/// *The number is mine: RN1 says "a TLV of the custom range" without one; the engine reads the same.*
pub const TLV_PATH: u8 = 0xE0;

const FIXED: usize = 16;
const CMD_LOCAL: u8 = 0x20;
const CMD_PROXY: u8 = 0x21;
const TCP4: u8 = 0x11;
const TCP6: u8 = 0x21;

/// How the client reached the router (section 2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    /// Over the internet.
    Public,
    /// Over a private link (section 6.3, Ultra).
    PrivateLink,
}

impl Path {
    /// The wire and label form.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::PrivateLink => "private_link",
        }
    }
}

/// What the bytes read so far say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Header {
    /// Not complete yet: read more (up to [`MAX_HEADER`]).
    Incomplete,
    /// A complete header of `len` bytes; the client's address if it names one.
    Done {
        /// The header's length: the hello starts after it.
        len: usize,
        /// The client's address (a PROXY command over TCP), or `None` for LOCAL.
        source: Option<SocketAddr>,
    },
    /// Not a header: close.
    Refused(ProxyRefusal),
}

/// Why a header is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProxyRefusal {
    /// The bytes do not start with the signature (a trusted balancer always sends one).
    Missing,
    /// The version or command byte is not `0x20` or `0x21`.
    BadVersion,
    /// The length is past [`MAX_HEADER`], or the addresses do not fit it.
    BadLength,
    /// A PROXY command whose family is not TCP over IPv4 or IPv6.
    BadFamily,
}

impl ProxyRefusal {
    /// The counter's label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Missing => "proxy_missing",
            Self::BadVersion => "proxy_bad_version",
            Self::BadLength => "proxy_bad_length",
            Self::BadFamily => "proxy_bad_family",
        }
    }
}

fn port(bytes: &[u8]) -> u16 {
    match bytes {
        [a, b, ..] => u16::from_be_bytes([*a, *b]),
        _ => 0,
    }
}

/// Reads a version 2 header from the start of `buf`.
#[must_use]
pub fn read(buf: &[u8]) -> Header {
    let have = buf.len().min(SIGNATURE.len());
    if buf[..have] != SIGNATURE[..have] {
        return Header::Refused(ProxyRefusal::Missing);
    }
    if buf.len() < FIXED {
        return Header::Incomplete;
    }
    let (ver_cmd, family) = (buf[12], buf[13]);
    if ver_cmd != CMD_LOCAL && ver_cmd != CMD_PROXY {
        return Header::Refused(ProxyRefusal::BadVersion);
    }
    let body_len = usize::from(u16::from_be_bytes([buf[14], buf[15]]));
    let len = FIXED + body_len;
    if len > MAX_HEADER {
        return Header::Refused(ProxyRefusal::BadLength);
    }
    let Some(body) = buf.get(FIXED..len) else {
        return Header::Incomplete;
    };
    if ver_cmd == CMD_LOCAL {
        return Header::Done { len, source: None };
    }
    let source = match family {
        TCP4 => {
            let Some(a) = body.get(..12) else {
                return Header::Refused(ProxyRefusal::BadLength);
            };
            let ip = Ipv4Addr::new(a[0], a[1], a[2], a[3]);
            Some(SocketAddr::new(IpAddr::V4(ip), port(&a[8..])))
        }
        TCP6 => {
            let Some(a) = body.get(..36) else {
                return Header::Refused(ProxyRefusal::BadLength);
            };
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&a[..16]);
            Some(SocketAddr::new(
                IpAddr::V6(Ipv6Addr::from(octets)),
                port(&a[32..]),
            ))
        }
        _ => return Header::Refused(ProxyRefusal::BadFamily),
    };
    Header::Done { len, source }
}

fn v6(addr: SocketAddr) -> (Ipv6Addr, u16) {
    match addr.ip() {
        IpAddr::V4(ip) => (ip.to_ipv6_mapped(), addr.port()),
        IpAddr::V6(ip) => (ip, addr.port()),
    }
}

/// The header the router sends to a target: PROXY over TCP, `source` the client, `dest` the router's local
/// address, and the path TLV. Two IPv4 addresses go as TCP4; otherwise both as IPv6 (IPv4 mapped).
#[must_use]
pub fn encode(source: SocketAddr, dest: SocketAddr, path: Path) -> Vec<u8> {
    let label = path.label().as_bytes();
    let mut addrs = Vec::with_capacity(36);
    let family = match (source.ip(), dest.ip()) {
        (IpAddr::V4(s), IpAddr::V4(d)) => {
            addrs.extend_from_slice(&s.octets());
            addrs.extend_from_slice(&d.octets());
            addrs.extend_from_slice(&source.port().to_be_bytes());
            addrs.extend_from_slice(&dest.port().to_be_bytes());
            TCP4
        }
        _ => {
            let (s, sp) = v6(source);
            let (d, dp) = v6(dest);
            addrs.extend_from_slice(&s.octets());
            addrs.extend_from_slice(&d.octets());
            addrs.extend_from_slice(&sp.to_be_bytes());
            addrs.extend_from_slice(&dp.to_be_bytes());
            TCP6
        }
    };
    // The label is at most 12 bytes and the addresses 36: the lengths fit a u16.
    let tlv_len = u16::try_from(label.len()).unwrap_or(0);
    let body_len = u16::try_from(addrs.len() + 3 + label.len()).unwrap_or(0);
    let mut out = Vec::with_capacity(FIXED + usize::from(body_len));
    out.extend_from_slice(&SIGNATURE);
    out.push(CMD_PROXY);
    out.push(family);
    out.extend_from_slice(&body_len.to_be_bytes());
    out.extend_from_slice(&addrs);
    out.push(TLV_PATH);
    out.extend_from_slice(&tlv_len.to_be_bytes());
    out.extend_from_slice(label);
    out
}

#[cfg(test)]
mod tests {
    //! Tests of the PROXY v2 reader and writer: round trips, every prefix, LOCAL and other families, refusals, and
    //! a seeded fuzz loop.

    #![expect(
        clippy::unwrap_used,
        clippy::cast_possible_truncation,
        reason = "tests: a failed unwrap is the test failing; the fuzz loop truncates on purpose"
    )]
    use super::*;

    fn addr(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn ipv4_round_trip_with_the_path() {
        let header = encode(
            addr("203.0.113.7:51000"),
            addr("10.0.0.2:443"),
            Path::Public,
        );
        assert_eq!(&header[..12], &SIGNATURE);
        assert_eq!(header[12], 0x21);
        assert_eq!(header[13], 0x11);
        // 12 bytes of addresses, then type, length 6, "public".
        assert_eq!(header.len(), 16 + 12 + 3 + 6);
        assert_eq!(&header[28..], b"\xE0\x00\x06public");
        let mut with_hello = header.clone();
        with_hello.extend_from_slice(b"\x16\x03\x01");
        assert_eq!(
            read(&with_hello),
            Header::Done {
                len: header.len(),
                source: Some(addr("203.0.113.7:51000"))
            }
        );
    }

    #[test]
    fn ipv6_and_mixed_families_go_as_ipv6() {
        let header = encode(
            addr("[2001:db8::1]:4000"),
            addr("10.0.0.2:443"),
            Path::PrivateLink,
        );
        assert_eq!(header[13], 0x21);
        assert_eq!(header.len(), 16 + 36 + 3 + 12);
        assert_eq!(
            &header[16 + 16..16 + 32],
            &Ipv4Addr::new(10, 0, 0, 2).to_ipv6_mapped().octets()
        );
        assert_eq!(
            read(&header),
            Header::Done {
                len: header.len(),
                source: Some(addr("[2001:db8::1]:4000"))
            }
        );
        let mapped = encode(
            addr("198.51.100.1:1"),
            addr("[2001:db8::2]:443"),
            Path::Public,
        );
        let Header::Done { source, .. } = read(&mapped) else {
            unreachable!()
        };
        assert_eq!(
            source,
            Some(SocketAddr::new(
                IpAddr::V6(Ipv4Addr::new(198, 51, 100, 1).to_ipv6_mapped()),
                1
            ))
        );
    }

    #[test]
    fn every_prefix_is_incomplete() {
        let header = encode(
            addr("203.0.113.7:51000"),
            addr("10.0.0.2:443"),
            Path::Public,
        );
        for n in 0..header.len() {
            assert_eq!(read(&header[..n]), Header::Incomplete, "prefix {n}");
        }
    }

    fn fixed(ver_cmd: u8, family: u8, body: &[u8]) -> Vec<u8> {
        let mut out = SIGNATURE.to_vec();
        out.push(ver_cmd);
        out.push(family);
        out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn only_local_names_no_address() {
        for family in [0x11, 0x00, 0x31] {
            let local = fixed(0x20, family, &[0; 12]);
            assert_eq!(
                read(&local),
                Header::Done {
                    len: 28,
                    source: None
                }
            );
        }
        for (family, len) in [(0x00, 0), (0x12, 12), (0x22, 36), (0x31, 216)] {
            assert_eq!(
                read(&fixed(0x21, family, &vec![0; len])),
                Header::Refused(ProxyRefusal::BadFamily),
                "family {family:#x}"
            );
        }
    }

    #[test]
    fn refusals() {
        assert_eq!(
            read(b"\x16\x03\x01"),
            Header::Refused(ProxyRefusal::Missing)
        );
        assert_eq!(read(b"PROXY TCP4 "), Header::Refused(ProxyRefusal::Missing));
        assert_eq!(
            read(&fixed(0x11, 0x11, &[0; 12])),
            Header::Refused(ProxyRefusal::BadVersion)
        );
        assert_eq!(
            read(&fixed(0x22, 0x11, &[0; 12])),
            Header::Refused(ProxyRefusal::BadVersion)
        );
        assert_eq!(
            read(&fixed(0x21, 0x11, &[0; 11])),
            Header::Refused(ProxyRefusal::BadLength)
        );
        assert_eq!(
            read(&fixed(0x21, 0x21, &[0; 35])),
            Header::Refused(ProxyRefusal::BadLength)
        );
        assert_eq!(
            read(&fixed(0x21, 0x11, &[0; MAX_HEADER - 15])),
            Header::Refused(ProxyRefusal::BadLength)
        );
        let mut labels: Vec<_> = [
            ProxyRefusal::Missing,
            ProxyRefusal::BadVersion,
            ProxyRefusal::BadLength,
            ProxyRefusal::BadFamily,
        ]
        .iter()
        .map(|r| r.label())
        .collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), 4);
    }

    #[test]
    fn fuzz_proxy() {
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let seeds = [
            encode(addr("203.0.113.7:1"), addr("10.0.0.2:443"), Path::Public),
            encode(
                addr("[2001:db8::1]:2"),
                addr("[::1]:443"),
                Path::PrivateLink,
            ),
        ];
        for round in 0..20_000 {
            let mut bytes = seeds[round % 2].clone();
            for _ in 0..(next() % 5) {
                if bytes.is_empty() {
                    break;
                }
                let at = (next() as usize) % bytes.len();
                match next() % 3 {
                    0 => bytes[at] = next() as u8,
                    1 => bytes.truncate(at),
                    _ => bytes.insert(at, next() as u8),
                }
            }
            if let Header::Done { len, .. } = read(&bytes) {
                assert!(len <= bytes.len() && len <= MAX_HEADER);
            }
        }
    }
}
