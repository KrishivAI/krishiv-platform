// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The address rule of TA1.20: which addresses a request to an address taken from data may reach.
//!
//! **Only globally routable unicast addresses, after unmapping**, said so that no list of private ranges is needed:
//! an IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) is judged as its IPv4 address, and an IPv6 address passes only in
//! `2000::/3` outside the ranges that embed an IPv4 address or are not routed (6to4, NAT64, Teredo and the other
//! IETF protocol assignments, documentation). An IPv4 address passes only outside `0.0.0.0/8`, the private ranges,
//! `100.64.0.0/10`, loopback, link-local (the cloud's metadata address), the IETF and documentation ranges,
//! benchmarking, multicast and `240.0.0.0/4`.
//!
//! **A host the admin named** ([`Egress::allow_private_hosts`], the open edition's case of an identity provider on a
//! company network) may also reach a private address (`10/8`, `172.16/12`, `192.168/16`, `100.64/10`, `fc00::/7`),
//! never loopback, link-local, unspecified or multicast. **The cell's own ranges** ([`Egress::cell_ranges`]) are
//! refused for every host, named or not.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

/// What an address is, as far as the rule cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Globally routable unicast: any host may reach it.
    Global,
    /// A private range (RFC 1918, shared address space, unique-local IPv6): only a named host reaches it.
    Private,
    /// Never reached: loopback, link-local, unspecified, multicast, documentation, reserved.
    Never,
}

/// The class of `addr`, after unmapping an IPv4-mapped IPv6 address.
#[must_use]
pub fn classify(addr: IpAddr) -> Class {
    match addr {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => classify_v4(v4),
            None => classify_v6(v6),
        },
    }
}

fn classify_v4(addr: Ipv4Addr) -> Class {
    let [a, b, c, _] = addr.octets();
    let private = a == 10
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 168)
        || (a == 100 && (64..128).contains(&b));
    if private {
        return Class::Private;
    }
    let never = a == 0
        || a == 127
        || (a == 169 && b == 254)
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224;
    if never { Class::Never } else { Class::Global }
}

fn classify_v6(addr: Ipv6Addr) -> Class {
    let s = addr.segments();
    if (s[0] & 0xfe00) == 0xfc00 {
        return Class::Private;
    }
    // Global unicast is 2000::/3; everything else (::, ::1, ::a.b.c.d, 64:ff9b::/96, fe80::/10, ff00::/8, ...)
    // is outside it.
    if (s[0] & 0xe000) != 0x2000 {
        return Class::Never;
    }
    let never = s[0] == 0x2002 // 6to4 embeds an IPv4 address
        || (s[0] == 0x2001 && s[1] < 0x0200) // 2001::/23, IETF protocol assignments (Teredo 2001::/32 among them)
        || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        || s[0] == 0x3fff; // documentation is 3fff::/20; the rest of 3fff::/16 is unassigned
    if never { Class::Never } else { Class::Global }
}

/// A range in CIDR notation (`10.20.0.0/16`, `fd00:1::/32`), for the cell's own ranges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    network: IpAddr,
    prefix: u8,
}

/// The range of one address; an IPv4-mapped one is the IPv4 address it maps.
impl From<IpAddr> for Cidr {
    fn from(address: IpAddr) -> Self {
        let network = address.to_canonical();
        Self {
            network,
            prefix: if network.is_ipv4() { 32 } else { 128 },
        }
    }
}

/// Why a CIDR text is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a CIDR range: {0:?}")]
pub struct CidrError(String);

impl FromStr for Cidr {
    type Err = CidrError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let bad = || CidrError(text.to_owned());
        let (addr, prefix) = text.split_once('/').ok_or_else(bad)?;
        let network: IpAddr = addr.parse().map_err(|_| bad())?;
        let prefix: u8 = prefix.parse().map_err(|_| bad())?;
        let max = if network.is_ipv4() { 32 } else { 128 };
        if prefix > max {
            return Err(bad());
        }
        // An IPv4-mapped range (`::ffff:10.0.0.0/104`) is the IPv4 range it maps, as `contains` unmaps addresses.
        if let IpAddr::V6(v6) = network
            && let Some(v4) = v6.to_ipv4_mapped()
        {
            let prefix = prefix.checked_sub(96).ok_or_else(bad)?;
            return Ok(Self {
                network: IpAddr::V4(v4),
                prefix,
            });
        }
        Ok(Self { network, prefix })
    }
}

impl Cidr {
    /// The one address of the range; `None` for a range of more.
    #[must_use]
    pub const fn address(&self) -> Option<IpAddr> {
        match (self.network, self.prefix) {
            (IpAddr::V4(_), 32) | (IpAddr::V6(_), 128) => Some(self.network),
            _ => None,
        }
    }

    /// Whether `addr` is in the range; an IPv4-mapped IPv6 address is judged as its IPv4 address.
    #[must_use]
    pub fn contains(&self, addr: IpAddr) -> bool {
        let addr = match addr {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(addr, IpAddr::V4),
            IpAddr::V4(_) => addr,
        };
        match (self.network, addr) {
            (IpAddr::V4(net), IpAddr::V4(a)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                u32::from(net) & mask == u32::from(a) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(a)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                u128::from(net) & mask == u128::from(a) & mask
            }
            _ => false,
        }
    }
}

/// The egress policy: the cell's own ranges and the hosts the admin named.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Egress {
    /// Ranges refused for every host: the cell's internal listeners, its pods and services.
    pub cell_ranges: Vec<Cidr>,
    /// Host names (lower case, compared exactly) that may also reach a private address.
    pub allow_private_hosts: Vec<String>,
}

/// The variable naming the cell's own ranges ([`Egress::cell_ranges`]): CIDR ranges separated by commas.
pub const EGRESS_CELL_RANGES: &str = "KRISHIV_EGRESS_CELL_RANGES";

/// The variable naming the hosts that may reach a private address ([`Egress::allow_private_hosts`]): host names
/// separated by commas. A name is letters, digits and `-` in dot-separated labels: a name with `_` (which some
/// internal DNS zones use) is refused, fail closed. An IPv4 address may be named (`10.1.2.3`, matching an
/// `https://10.1.2.3` issuer); an IPv6 literal cannot.
///
/// Naming a host lifts the address rule only. Its certificate must still chain to a public certificate authority
/// ([`crate::client::webpki_roots`]): a host whose certificate a company's own authority signed is refused.
pub const EGRESS_PRIVATE_HOSTS: &str = "KRISHIV_EGRESS_PRIVATE_HOSTS";

/// Why an egress variable is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EgressConfigError {
    /// An item of [`EGRESS_CELL_RANGES`] is not a CIDR range.
    #[error("{EGRESS_CELL_RANGES}: {0}")]
    Range(CidrError),
    /// An item of [`EGRESS_PRIVATE_HOSTS`] is not a host name.
    #[error("{EGRESS_PRIVATE_HOSTS}: not a host name: {0:?}")]
    Host(String),
}

/// The non-empty items of a comma-separated value, trimmed.
fn items(text: &str) -> impl Iterator<Item = &str> {
    text.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
}

/// A host name as [`Egress::allow_private_hosts`] keeps it (lower case), or `None` for a text that is not one: a
/// URL, a host with a port or a path, an empty label or one that starts or ends with `-`.
fn host_name(text: &str) -> Option<String> {
    let name = text.strip_suffix('.').unwrap_or(text);
    let labels_ok = name.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    });
    (labels_ok && name.len() <= 253).then(|| name.to_ascii_lowercase())
}

impl Egress {
    /// The policy from [`EGRESS_CELL_RANGES`] and [`EGRESS_PRIVATE_HOSTS`] as `var` reads them; an unset or empty
    /// variable is an empty list.
    ///
    /// # Errors
    /// [`EgressConfigError`] for the first item that is not a CIDR range or a host name.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, EgressConfigError> {
        let cell_ranges = var(EGRESS_CELL_RANGES)
            .as_deref()
            .map(|text| {
                items(text)
                    .map(str::parse)
                    .collect::<Result<Vec<Cidr>, _>>()
            })
            .transpose()
            .map_err(EgressConfigError::Range)?
            .unwrap_or_default();
        let allow_private_hosts = var(EGRESS_PRIVATE_HOSTS)
            .as_deref()
            .map(|text| {
                items(text)
                    .map(|item| {
                        host_name(item).ok_or_else(|| EgressConfigError::Host(item.to_owned()))
                    })
                    .collect::<Result<Vec<String>, _>>()
            })
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            cell_ranges,
            allow_private_hosts,
        })
    }

    /// Whether a request to `host` may reach `addr`.
    #[must_use]
    pub fn admits(&self, host: &str, addr: IpAddr) -> bool {
        if self.cell_ranges.iter().any(|range| range.contains(addr)) {
            return false;
        }
        match classify(addr) {
            Class::Global => true,
            Class::Private => self
                .allow_private_hosts
                .iter()
                .any(|named| named.eq_ignore_ascii_case(host)),
            Class::Never => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn class(text: &str) -> Result<Class, std::net::AddrParseError> {
        Ok(classify(text.parse()?))
    }

    #[test]
    fn global_unicast_passes() -> Result<(), Box<dyn std::error::Error>> {
        for text in [
            "8.8.8.8",
            "1.1.1.1",
            "93.184.216.34",
            "2606:4700::1111",
            "2a00:1450:4001::200e",
            "::ffff:8.8.8.8",
        ] {
            assert_eq!(class(text)?, Class::Global, "{text}");
        }
        Ok(())
    }

    #[test]
    fn private_ranges_need_a_named_host() -> Result<(), Box<dyn std::error::Error>> {
        for text in [
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "100.64.0.1",
            "100.127.255.255",
            "fd12::1",
            "fc00::1",
            "::ffff:10.1.2.3",
        ] {
            assert_eq!(class(text)?, Class::Private, "{text}");
        }
        for text in ["172.15.0.1", "172.32.0.1", "100.63.0.1", "100.128.0.1"] {
            assert_eq!(class(text)?, Class::Global, "{text}");
        }
        Ok(())
    }

    #[test]
    fn never_reached() -> Result<(), Box<dyn std::error::Error>> {
        for text in [
            "0.0.0.0",
            "0.1.2.3",
            "127.0.0.1",
            "127.255.0.1",
            "169.254.169.254",
            "192.0.0.8",
            "192.0.2.1",
            "192.88.99.1",
            "198.18.0.1",
            "198.19.255.1",
            "198.51.100.7",
            "203.0.113.9",
            "224.0.0.1",
            "239.1.1.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::127.0.0.1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::a9fe:a9fe",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "2002:7f00:1::",
            "2001::1",
            "2001:0:4136:e378::1",
            "2001:db8::1",
            "3fff::1",
            "100::1",
        ] {
            assert_eq!(class(text)?, Class::Never, "{text}");
        }
        Ok(())
    }

    #[test]
    fn a_named_host_reaches_private_but_never_loopback_or_the_cell()
    -> Result<(), Box<dyn std::error::Error>> {
        let egress = Egress {
            cell_ranges: vec!["10.96.0.0/12".parse()?, "fd00:cafe::/32".parse()?],
            allow_private_hosts: vec!["idp.corp.example".to_owned()],
        };
        assert!(egress.admits("IdP.corp.example", "10.1.2.3".parse()?));
        assert!(!egress.admits("other.example", "10.1.2.3".parse()?));
        assert!(!egress.admits("idp.corp.example", "127.0.0.1".parse()?));
        assert!(!egress.admits("idp.corp.example", "169.254.169.254".parse()?));
        assert!(
            !egress.admits("idp.corp.example", "10.100.0.1".parse()?),
            "the cell's range"
        );
        assert!(
            !egress.admits("idp.corp.example", "::ffff:10.100.0.1".parse()?),
            "mapped, the cell's range"
        );
        assert!(!egress.admits("idp.corp.example", "fd00:cafe::9".parse()?));
        assert!(egress.admits("idp.corp.example", "fd00:beef::9".parse()?));
        assert!(egress.admits("any.example", "8.8.8.8".parse()?));
        Ok(())
    }

    #[test]
    fn cidr_parse_and_edges() -> Result<(), Box<dyn std::error::Error>> {
        let all: Cidr = "0.0.0.0/0".parse()?;
        assert!(all.contains("8.8.8.8".parse()?));
        assert!(!all.contains("2606::1".parse()?));
        let one: Cidr = "8.8.8.8/32".parse()?;
        assert!(one.contains("8.8.8.8".parse()?) && !one.contains("8.8.8.9".parse()?));
        let mapped: Cidr = "::ffff:10.0.0.0/104".parse()?;
        assert_eq!(mapped, "10.0.0.0/8".parse()?);
        assert!(
            mapped.contains("10.9.8.7".parse()?) && mapped.contains("::ffff:10.9.8.7".parse()?)
        );
        assert!(!mapped.contains("11.0.0.1".parse()?));
        for bad in [
            "10.0.0.0",
            "10.0.0.0/33",
            "::/129",
            "x/8",
            "10.0.0.0/-1",
            "::ffff:10.0.0.0/95",
        ] {
            assert!(bad.parse::<Cidr>().is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn egress_reads_its_two_variables() -> Result<(), Box<dyn std::error::Error>> {
        let vars = |ranges: Option<&str>, hosts: Option<&str>| {
            let (ranges, hosts) = (ranges.map(str::to_owned), hosts.map(str::to_owned));
            move |name: &str| match name {
                EGRESS_CELL_RANGES => ranges.clone(),
                EGRESS_PRIVATE_HOSTS => hosts.clone(),
                _ => None,
            }
        };
        assert_eq!(Egress::from_vars(vars(None, None))?, Egress::default());
        assert_eq!(
            Egress::from_vars(vars(Some(" "), Some(",")))?,
            Egress::default()
        );
        let egress = Egress::from_vars(vars(
            Some("10.20.0.0/16, fd00:1::/32,"),
            Some("IdP.Corp.Example., login.internal"),
        ))?;
        assert_eq!(
            egress.cell_ranges,
            vec!["10.20.0.0/16".parse()?, "fd00:1::/32".parse()?]
        );
        assert_eq!(
            egress.allow_private_hosts,
            vec!["idp.corp.example".to_owned(), "login.internal".to_owned()]
        );
        // The named host reaches a private address; the cell's range is refused even for it.
        assert!(egress.admits("idp.corp.example", "10.1.2.3".parse()?));
        assert!(!egress.admits("idp.corp.example", "10.20.0.5".parse()?));
        assert!(!egress.admits("other.example", "10.1.2.3".parse()?));

        assert!(matches!(
            Egress::from_vars(vars(Some("10.0.0.0/8,10.0.0.0"), None)),
            Err(EgressConfigError::Range(_))
        ));
        for bad in [
            "https://idp.example",
            "idp.example:8443",
            "idp.example/x",
            "a..b",
            "-",
        ] {
            let error = Egress::from_vars(vars(None, Some(bad)));
            assert_eq!(error, Err(EgressConfigError::Host(bad.to_owned())), "{bad}");
        }
        Ok(())
    }
}
