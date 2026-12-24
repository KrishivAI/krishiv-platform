// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Whether a sandbox may reach a destination.

use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};

use krishiv_platform_outbound::{Cidr, CidrError, Egress};

use crate::wanted::{Host, Policy};

/// How a sandbox asks for a destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// A plain HTTP request.
    Http,
    /// A tunnel, which carries TLS only.
    Connect,
}

/// Why a destination is not reached. The text is the sandbox's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// The request names no destination the proxy understands.
    #[error("the request needs a host name, and a port for CONNECT")]
    Target,
    /// An address in place of a name.
    #[error("an IP address is not a destination here; use the host's name")]
    Literal,
    /// The host is not on the sandbox's list.
    #[error("this host is not on the sandbox's list of allowed hosts")]
    Host,
    /// The host is, but not on this port or not this way.
    #[error("this port of the host, or plain HTTP on it, is not allowed")]
    Port,
    /// One of the name's addresses is private, the cell's own or in a closed range.
    #[error("the host's name leads to an address that is not allowed")]
    Address,
    /// The name gave no address.
    #[error("the host's name was not found")]
    Unresolved,
    /// No address took the connection.
    #[error("the host did not take the connection")]
    Connect,
    /// The host broke off before it answered.
    #[error("the host gave no HTTP answer")]
    Answer,
    /// What came through a tunnel is not TLS.
    #[error("a CONNECT tunnel carries TLS only")]
    NotTls,
}

impl Refusal {
    /// The word the log has for it.
    pub(crate) const fn word(self) -> &'static str {
        match self {
            Self::Target => "target",
            Self::Literal => "literal",
            Self::Host => "host",
            Self::Port => "port",
            Self::Address => "address",
            Self::Unresolved => "unresolved",
            Self::Connect => "connect",
            Self::Answer => "answer",
            Self::NotTls => "not_tls",
        }
    }
}

/// The rules of one sandbox.
#[derive(Debug, Clone)]
pub struct Rules {
    /// The listed hosts; `None` is every host.
    hosts: Option<BTreeSet<Host>>,
    addresses: Egress,
}

impl Rules {
    /// The rules of `policy`, with the ranges no sandbox reaches.
    ///
    /// # Errors
    /// [`CidrError`] for a range that is none.
    pub fn new(policy: &Policy, closed: &[String]) -> Result<Self, CidrError> {
        let (hosts, minus) = match policy {
            Policy::Hosts(hosts) => (Some(hosts.clone()), [].as_slice()),
            Policy::OpenMinus(ranges) => (None, ranges.as_slice()),
        };
        Ok(Self {
            hosts,
            addresses: Egress {
                cell_ranges: closed
                    .iter()
                    .chain(minus)
                    .map(|range| range.parse())
                    .collect::<Result<Vec<Cidr>, _>>()?,
                // No host of a sandbox's list may lead to a private address.
                allow_private_hosts: Vec::new(),
            },
        })
    }

    /// The name to resolve for `host`, when the sandbox may ask for it on `port` this `way`.
    ///
    /// # Errors
    /// The [`Refusal`].
    pub fn host(&self, host: &str, port: u16, way: Way) -> Result<String, Refusal> {
        let name = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
        if is_address(&name) {
            return Err(Refusal::Literal);
        }
        if !is_name(&name) {
            return Err(Refusal::Target);
        }
        let web = match way {
            Way::Http => 80,
            Way::Connect => 443,
        };
        let Some(hosts) = &self.hosts else {
            return if port == web {
                Ok(name)
            } else {
                Err(Refusal::Port)
            };
        };
        let mut listed = hosts.iter().filter(|host| host.name == name).peekable();
        if listed.peek().is_none() {
            return Err(Refusal::Host);
        }
        let open = listed.any(|host| match host.port {
            Some(only) => way == Way::Connect && port == only,
            None => port == web,
        });
        if open { Ok(name) } else { Err(Refusal::Port) }
    }

    /// Judges what the name gave. One address that is not allowed refuses the name: a name that answers with both is
    /// an attempt to get past the check.
    ///
    /// # Errors
    /// The [`Refusal`].
    pub fn addresses(&self, host: &str, found: &[SocketAddr]) -> Result<(), Refusal> {
        if found.is_empty() {
            return Err(Refusal::Unresolved);
        }
        if found.iter().all(|a| self.addresses.admits(host, a.ip())) {
            Ok(())
        } else {
            Err(Refusal::Address)
        }
    }
}

/// Whether the system could read `name` as an address. Besides the usual forms these are the old ones of IPv4
/// (`2130706433`, `0x7f.1`): a last label that starts with a digit and is a number.
fn is_address(name: &str) -> bool {
    let bare = name.trim_start_matches('[').trim_end_matches(']');
    if bare.parse::<IpAddr>().is_ok() || name.starts_with('[') {
        return true;
    }
    let last = name.rsplit('.').next().unwrap_or(name);
    let hex = last.strip_prefix("0x");
    match hex {
        Some(digits) => digits.bytes().all(|b| b.is_ascii_hexdigit()),
        None => !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()),
    }
}

fn is_name(name: &str) -> bool {
    name.len() <= 253
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    type Outcome = Result<(), Box<dyn std::error::Error>>;

    fn listed() -> Result<Rules, CidrError> {
        let host = |name: &str, port| Host {
            name: name.to_owned(),
            port,
        };
        let hosts = [host("pypi.org", None), host("git.example.com", Some(8443))];
        Rules::new(&Policy::Hosts(hosts.into()), &["203.0.113.0/24".to_owned()])
    }

    fn found(addresses: &[&str]) -> Result<Vec<SocketAddr>, std::net::AddrParseError> {
        addresses
            .iter()
            .map(|a| Ok(SocketAddr::new(a.parse()?, 443)))
            .collect()
    }

    #[test]
    fn a_listed_host_is_reached_on_its_ports_only() -> Outcome {
        let rules = listed()?;
        let ask = |host, port, way| rules.host(host, port, way);
        assert_eq!(ask("pypi.org", 443, Way::Connect), Ok("pypi.org".into()));
        assert_eq!(ask("PyPI.org.", 80, Way::Http), Ok("pypi.org".into()));
        assert_eq!(ask("pypi.org", 80, Way::Connect), Err(Refusal::Port));
        assert_eq!(ask("pypi.org", 443, Way::Http), Err(Refusal::Port));
        assert_eq!(ask("pypi.org", 5432, Way::Connect), Err(Refusal::Port));
        assert!(ask("git.example.com", 8443, Way::Connect).is_ok());
        assert_eq!(ask("git.example.com", 8443, Way::Http), Err(Refusal::Port));
        assert_eq!(
            ask("git.example.com", 443, Way::Connect),
            Err(Refusal::Port)
        );
        for other in ["example.com", "evil-pypi.org", "a.pypi.org", "org"] {
            assert_eq!(ask(other, 443, Way::Connect), Err(Refusal::Host), "{other}");
        }
        Ok(())
    }

    #[test]
    fn an_address_is_no_destination_in_any_of_its_forms() -> Outcome {
        let open = Rules::new(&Policy::OpenMinus(Vec::new()), &[])?;
        for rules in [listed()?, open] {
            for literal in [
                "1.1.1.1",
                "1.1.1.1.",
                "[2606:4700::1111]",
                "[::1]",
                "2130706433",
                "0x7f.1",
                "0x7f000001",
                "127.0.0.0x1",
                "127.1",
                "0177.0.0.1",
            ] {
                let got = rules.host(literal, 443, Way::Connect);
                assert_eq!(got, Err(Refusal::Literal), "{literal}");
            }
            for bad in ["", ".", "a..b", "a b", "a/b", "ä.org"] {
                assert_eq!(
                    rules.host(bad, 443, Way::Connect),
                    Err(Refusal::Target),
                    "{bad}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn an_open_policy_takes_every_name_on_the_ports_of_the_web() -> Outcome {
        let rules = Rules::new(&Policy::OpenMinus(vec!["198.35.26.0/24".to_owned()]), &[])?;
        assert!(rules.host("any.example.net", 443, Way::Connect).is_ok());
        assert!(rules.host("any.example.net", 80, Way::Http).is_ok());
        assert_eq!(
            rules.host("any.example.net", 22, Way::Connect),
            Err(Refusal::Port)
        );
        assert_eq!(
            rules.addresses("x.org", &found(&["198.35.26.96"])?),
            Err(Refusal::Address)
        );
        assert_eq!(rules.addresses("x.org", &found(&["1.1.1.1"])?), Ok(()));
        Ok(())
    }

    #[test]
    fn one_address_that_is_not_public_refuses_the_name() -> Outcome {
        let rules = listed()?;
        assert_eq!(
            rules.addresses("pypi.org", &found(&["151.101.0.223"])?),
            Ok(())
        );
        assert_eq!(rules.addresses("pypi.org", &[]), Err(Refusal::Unresolved));
        for inside in [
            "127.0.0.1",
            "10.0.0.5",
            "172.18.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "203.0.113.9",
            "::1",
            "fd00::1",
            "::ffff:10.0.0.5",
        ] {
            let both = found(&["151.101.0.223", inside])?;
            assert_eq!(
                rules.addresses("pypi.org", &both),
                Err(Refusal::Address),
                "{inside}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_range_that_is_none_is_an_error() {
        assert!(Rules::new(&Policy::OpenMinus(vec!["10.0.0.0".into()]), &["x".into()]).is_err());
    }
}
