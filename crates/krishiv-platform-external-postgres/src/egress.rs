// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Which addresses a customer's database may be at, and the only way a socket is opened to one. Private ranges are
//! where such a database is, so they are allowed; this machine, link-local, multicast and the cloud metadata
//! addresses never are, and the deployment adds its own ranges, its internal addresses among them.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use krishiv_platform_outbound::Cidr;
use tokio::net::{TcpStream, lookup_host};

use crate::reason::Reason;

/// What this deployment refuses on top of the fixed list.
#[derive(Clone, Debug, Default)]
pub struct Egress {
    /// `krishiv.platform.connections.egress_deny`, with the platform store's and platformd's own addresses.
    pub deny: Vec<Cidr>,
    /// Only under `krishiv dev`: the database may be on this machine.
    pub allow_loopback: bool,
}

/// The IPv4 address an IPv6 one carries, when it is mapped (`::ffff:0:0/96`), compatible (`::/96`) or NAT64
/// (`64:ff9b::/96`). `::` and `::1` carry none.
fn carried(address: Ipv6Addr) -> Option<Ipv4Addr> {
    if address.is_unspecified() || address.is_loopback() {
        return None;
    }
    let [a, b, c, d, e, f, g, h] = address.segments();
    let carries = matches!(
        [a, b, c, d, e, f],
        [0, 0, 0, 0, 0, 0 | 0xffff] | [0x64, 0xff9b, 0, 0, 0, 0]
    );
    let ([g0, g1], [h0, h1]) = (g.to_be_bytes(), h.to_be_bytes());
    carries.then(|| Ipv4Addr::new(g0, g1, h0, h1))
}

impl Egress {
    /// Whether a connection to `address` may be made.
    #[must_use]
    pub fn allowed(&self, address: IpAddr) -> bool {
        let judged = match address {
            IpAddr::V6(v6) => carried(v6).map_or(address, IpAddr::V4),
            IpAddr::V4(_) => address,
        };
        if self
            .deny
            .iter()
            .any(|range| range.contains(address) || range.contains(judged))
        {
            return false;
        }
        if judged.is_loopback() {
            return self.allow_loopback;
        }
        if judged.is_unspecified() || judged.is_multicast() {
            return false;
        }
        match judged {
            IpAddr::V4(v4) => {
                v4.octets()[0] != 0
                    && !v4.is_link_local()
                    // Metadata: Alibaba's and Azure's. The others are link-local.
                    && v4 != Ipv4Addr::new(100, 100, 100, 200)
                    && v4 != Ipv4Addr::new(168, 63, 129, 16)
            }
            IpAddr::V6(v6) => {
                !v6.is_unicast_link_local()
                    // AWS metadata.
                    && v6 != Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)
                    // NAT64 with a prefix of the network's own: where the IPv4 address sits is not known.
                    && v6.segments()[..3] != [0x64, 0xff9b, 1]
            }
        }
    }

    /// A socket to the first of `addresses` that answers, each tried for `limit`. One refused address among them
    /// refuses them all, and then nothing is connected to.
    ///
    /// # Errors
    /// [`Reason::DnsFailed`] for no address, [`Reason::EgressRefused`], [`Reason::TcpRefused`] or
    /// [`Reason::TcpTimeout`].
    pub async fn open(
        &self,
        addresses: &[SocketAddr],
        limit: Duration,
    ) -> Result<TcpStream, Reason> {
        if !addresses.iter().all(|a| self.allowed(a.ip())) {
            return Err(Reason::EgressRefused);
        }
        let mut last = Reason::DnsFailed;
        for &address in addresses {
            last = match tokio::time::timeout(limit, TcpStream::connect(address)).await {
                Ok(Ok(socket)) => return Ok(socket),
                Ok(Err(e)) if e.kind() != io::ErrorKind::TimedOut => Reason::TcpRefused,
                _ => Reason::TcpTimeout,
            };
        }
        Err(last)
    }

    /// Resolves `host` once and [`Self::open`]s what it resolved to, so no second lookup can change the address.
    /// The caller keeps `host` for the certificate check.
    ///
    /// # Errors
    /// [`Reason::DnsFailed`], or those of [`Self::open`].
    pub async fn reach(&self, host: &str, port: u16, limit: Duration) -> Result<TcpStream, Reason> {
        let addresses: Vec<SocketAddr> = tokio::time::timeout(limit, lookup_host((host, port)))
            .await
            .map_err(|_| Reason::DnsFailed)?
            .map_err(|_| Reason::DnsFailed)?
            .collect();
        self.open(&addresses, limit).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(egress: &Egress, text: &str) -> bool {
        text.parse().is_ok_and(|address| egress.allowed(address))
    }

    #[test]
    fn a_refused_address_is_refused_in_every_form() {
        let egress = Egress::default();
        for address in [
            "127.0.0.1",
            "127.255.0.1",
            "0.0.0.0",
            "0.1.2.3",
            "169.254.169.254",
            "224.0.0.1",
            "100.100.100.200",
            "168.63.129.16",
            "::",
            "::1",
            "fe80::1",
            "ff02::1",
            "fd00:ec2::254",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::127.0.0.1",
            "::169.254.169.254",
            "64:ff9b::7f00:1",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b:1::808:808",
            "64:ff9b:1:ffff:ffff:ffff:a00:1",
        ] {
            assert!(!allowed(&egress, address), "{address}");
        }
    }

    #[test]
    fn private_and_public_addresses_are_allowed() {
        let egress = Egress::default();
        for address in [
            "10.0.0.1",
            "172.16.5.4",
            "192.168.1.1",
            "100.64.0.1",
            "8.8.8.8",
            "fd12:3456::1",
            "2606:4700::1111",
            "64:ff9b::808:808",
        ] {
            assert!(allowed(&egress, address), "{address}");
        }
    }

    #[test]
    fn dev_allows_this_machine_and_the_deployment_adds_ranges()
    -> Result<(), Box<dyn std::error::Error>> {
        let egress = Egress {
            deny: vec!["10.1.0.0/16".parse()?],
            allow_loopback: true,
        };
        for address in ["127.0.0.1", "::1", "::ffff:127.0.0.1", "10.2.0.1"] {
            assert!(allowed(&egress, address), "{address}");
        }
        for address in [
            "10.1.2.3",
            "::ffff:10.1.2.3",
            "64:ff9b::a01:203",
            "169.254.0.1",
        ] {
            assert!(!allowed(&egress, address), "{address}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn one_refused_address_means_no_connection() -> Result<(), Box<dyn std::error::Error>> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let egress = Egress {
            deny: vec!["10.0.0.0/8".parse()?],
            allow_loopback: true,
        };
        let addresses = [listener.local_addr()?, "10.0.0.1:5432".parse()?];
        let refused = egress.open(&addresses, Duration::from_secs(5)).await.err();
        assert_eq!(refused, Some(Reason::EgressRefused));
        let nothing = listener.accept().err().map(|e| e.kind());
        assert_eq!(nothing, Some(io::ErrorKind::WouldBlock));
        Ok(())
    }
}
