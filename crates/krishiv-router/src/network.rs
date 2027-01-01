// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The entries of a workspace's network allowlist as the router reads them (router.md section 6).
//!
//! `platformd` writes an entry as `address/prefix` with no bit set after the prefix. The router reads exactly that
//! form (and a bare address, one host) and is strict on purpose: an entry it cannot read lets nobody in, and the other
//! entries of the list still count. An IPv4 address that arrives as IPv6 (`::ffff:a.b.c.d`) is compared as IPv4; an
//! entry written that way is not readable.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// One network: an address with no bit set after the prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Network {
    address: IpAddr,
    prefix: u8,
}

impl Network {
    /// Reads `address/prefix`, or a bare address (that one host). `None` for anything else: no address, a prefix that
    /// is not plain digits or too long, a bit set after the prefix, or an IPv4 address in its IPv6 form.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (address, prefix) = match text.split_once('/') {
            Some((address, prefix)) => (address, Some(prefix)),
            None => (text, None),
        };
        let address: IpAddr = address.parse().ok()?;
        if address.to_canonical() != address {
            return None;
        }
        let longest = if address.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            None => longest,
            Some(p) => p
                .parse::<u8>()
                .ok()
                .filter(|n| *n <= longest && n.to_string() == p)?,
        };
        (masked(address, prefix) == address).then_some(Self { address, prefix })
    }

    /// Whether `address` is in the network.
    #[must_use]
    pub fn contains(&self, address: IpAddr) -> bool {
        let address = address.to_canonical();
        address.is_ipv4() == self.address.is_ipv4() && masked(address, self.prefix) == self.address
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.address, self.prefix)
    }
}

/// `address` with the bits after `prefix` cleared.
fn masked(address: IpAddr, prefix: u8) -> IpAddr {
    let prefix = u32::from(prefix);
    match address {
        IpAddr::V4(a) => {
            let mask = u32::MAX.checked_shl(32_u32.saturating_sub(prefix));
            IpAddr::V4(Ipv4Addr::from_bits(a.to_bits() & mask.unwrap_or(0)))
        }
        IpAddr::V6(a) => {
            let mask = u128::MAX.checked_shl(128_u32.saturating_sub(prefix));
            IpAddr::V6(Ipv6Addr::from_bits(a.to_bits() & mask.unwrap_or(0)))
        }
    }
}

/// The `cidrs` of a row's allowlist.
///
/// An entry this build cannot read is kept as it came, so the snapshot file still carries it for a build that can, and
/// matches nothing. The list never fails to read: one odd entry must not cost the router the whole table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cidrs {
    networks: Vec<Network>,
    unreadable: Vec<Value>,
}

impl Cidrs {
    /// Whether an entry holds `address`.
    #[must_use]
    pub fn contain(&self, address: IpAddr) -> bool {
        self.networks.iter().any(|n| n.contains(address))
    }

    /// How many entries this build cannot read.
    #[must_use]
    pub const fn unreadable(&self) -> usize {
        self.unreadable.len()
    }

    fn take(&mut self, entry: Value) {
        match entry.as_str().and_then(Network::parse) {
            Some(network) => self.networks.push(network),
            None => self.unreadable.push(entry),
        }
    }
}

impl<'a> FromIterator<&'a str> for Cidrs {
    fn from_iter<I: IntoIterator<Item = &'a str>>(entries: I) -> Self {
        let mut cidrs = Self::default();
        for entry in entries {
            cidrs.take(Value::from(entry));
        }
        cidrs
    }
}

impl Serialize for Cidrs {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(
            self.networks
                .iter()
                .map(|n| Value::from(n.to_string()))
                .chain(self.unreadable.iter().cloned()),
        )
    }
}

impl<'de> Deserialize<'de> for Cidrs {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut cidrs = Self::default();
        match Value::deserialize(deserializer)? {
            Value::Array(entries) => entries.into_iter().for_each(|e| cidrs.take(e)),
            // Not a list at all: one entry that matches nothing.
            other => cidrs.unreadable.push(other),
        }
        Ok(cidrs)
    }
}

#[cfg(test)]
mod tests {
    //! Tests of reading entries, matching addresses, and the list's wire form.

    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn an_entry_holds_its_own_addresses_only() {
        for (entry, inside, outside) in [
            (
                "203.0.113.0/24",
                &["203.0.113.0", "203.0.113.255", "::ffff:203.0.113.7"][..],
                &["203.0.112.255", "203.0.114.0", "::cb00:7107", "::"][..],
            ),
            (
                "203.0.113.7",
                &["203.0.113.7"],
                &["203.0.113.6", "203.0.113.8"],
            ),
            (
                "203.0.113.6/31",
                &["203.0.113.6", "203.0.113.7"],
                &["203.0.113.8"],
            ),
            (
                "0.0.0.0/0",
                &["0.0.0.0", "255.255.255.255"],
                &["::", "2001:db8::1"],
            ),
            (
                "2001:db8::/32",
                &["2001:db8::1", "2001:db8:ffff::"],
                &["2001:db9::", "203.0.113.7"],
            ),
            (
                "2001:db8::1",
                &["2001:db8::1"],
                &["2001:db8::2", "2001:db8::"],
            ),
            // Every IPv6 address, and no IPv4 one, in either form.
            (
                "::/0",
                &["::1", "2001:db8::1"],
                &["203.0.113.7", "::ffff:203.0.113.7"],
            ),
        ] {
            let network = Network::parse(entry).unwrap();
            for address in inside {
                assert!(network.contains(ip(address)), "{entry} {address}");
            }
            for address in outside {
                assert!(!network.contains(ip(address)), "{entry} {address}");
            }
        }
    }

    #[test]
    fn anything_else_is_not_an_entry() {
        for text in [
            "",
            "/",
            "office",
            "203.0.113.0/",
            "203.0.113.0/33",
            "203.0.113.0/024",
            "203.0.113.0/+24",
            "203.0.113.0/-1",
            "203.0.113.0/24/8",
            "203.0.113.1/24",
            " 203.0.113.0/24",
            "203.0.113/24",
            "2001:db8::/129",
            "2001:db8::1/32",
            "::ffff:203.0.113.0/120",
            "::ffff:203.0.113.7",
        ] {
            assert_eq!(Network::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn an_unreadable_entry_is_kept_and_matches_nothing() {
        let text =
            r#"["203.0.113.0/24",{"from":"203.0.114.1"},"198.51.100.1/24",7,"2001:db8::/32"]"#;
        let cidrs: Cidrs = serde_json::from_str(text).unwrap();
        assert!(cidrs.contain(ip("203.0.113.9")) && cidrs.contain(ip("2001:db8::9")));
        assert!(!cidrs.contain(ip("198.51.100.1")) && !cidrs.contain(ip("203.0.114.1")));
        assert_eq!(cidrs.unreadable(), 3);
        let again: Cidrs = serde_json::from_str(&serde_json::to_string(&cidrs).unwrap()).unwrap();
        assert_eq!(again, cidrs);
    }

    #[test]
    fn what_is_not_a_list_matches_nothing() {
        for text in ["null", "{}", r#""0.0.0.0/0""#, "[]"] {
            let cidrs: Cidrs = serde_json::from_str(text).unwrap();
            assert!(!cidrs.contain(ip("203.0.113.9")), "{text}");
        }
    }
}
