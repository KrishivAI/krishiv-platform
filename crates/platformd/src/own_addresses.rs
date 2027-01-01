// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The platform's own addresses ([`PlatformAddresses`]), which go with each test of a connection: those of its
//! database, of its object store and of the machine or container `platformd` runs in. The process that connects has
//! no setting of `platformd`'s and cannot know them.
//!
//! They are looked up at each call, for a container has another address after a restart. One that cannot be told is an
//! error: a list with a hole would let a test through to what it leaves out.

use std::collections::BTreeSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use krishiv_platform_catalog::connections::external::{AddressesFuture, PlatformAddresses};
use krishiv_platform_outbound::address::Cidr;
use krishiv_platform_outbound::own;
use krishiv_platform_types::log::Cause;

use crate::object_store::{StoreKeys, host};
use crate::serve::ServeConfig;

/// How long the names may take together. A task has thirty seconds from its claim to its end.
const LOOKUP: Duration = Duration::from_secs(5);

/// [`PlatformAddresses`] by the hosts that `platformd`'s settings name.
#[derive(Debug, Clone)]
pub struct OwnAddresses(BTreeSet<String>);

impl OwnAddresses {
    /// The addresses of what `config` names: the host of each database URL, and those of the object store and of its
    /// key service.
    #[must_use]
    pub fn new(config: &ServeConfig) -> Self {
        let databases = [
            &config.app,
            &config.cross_org,
            &config.position,
            &config.housekeeping,
        ];
        let databases = databases
            .into_iter()
            .filter(|options| options.get_socket().is_none())
            .map(|options| options.get_host().to_owned());
        let store = config.object_store.iter().flat_map(|store| {
            let keys = match &store.keys {
                StoreKeys::Static => None,
                StoreKeys::Sts(sts) => Some(host(&sts.endpoint).to_owned()),
            };
            [Some(host(&store.endpoint).to_owned()), keys]
        });
        Self::of_hosts(databases.chain(store.flatten()))
    }

    /// The addresses of `hosts`. A path is a Unix socket, to which no address leads.
    #[must_use]
    pub fn of_hosts(hosts: impl IntoIterator<Item = String>) -> Self {
        Self(
            hosts
                .into_iter()
                .filter(|host| !host.starts_with('/'))
                .collect(),
        )
    }

    async fn look_up(&self) -> Result<Vec<IpAddr>, Cause> {
        let unread = |e: io::Error| {
            Cause::new("platformd's own addresses cannot be read: ").io_kind(e.kind())
        };
        let mut all = single(&own::interfaces().map_err(unread)?)?;
        for host in &self.0 {
            // `[::1]` in a database URL. The name is not in the cause: a log line has no settings' values.
            let name = host.trim_start_matches('[').trim_end_matches(']');
            let found = tokio::net::lookup_host((name, 0)).await.map_err(|e| {
                Cause::new("the host of a database or of the object store was not found: ")
                    .io_kind(e.kind())
            })?;
            let before = all.len();
            all.extend(found.map(|address| address.ip().to_canonical()));
            if all.len() == before {
                return Err(Cause::new(
                    "the host of a database or of the object store has no address",
                ));
            }
        }
        all.sort_unstable();
        all.dedup();
        Ok(all)
    }
}

impl PlatformAddresses for OwnAddresses {
    fn now(&self) -> AddressesFuture<'_> {
        Box::pin(async move {
            tokio::time::timeout(LOOKUP, self.look_up())
                .await
                .map_err(|_| Cause::new("looking up the platform's own addresses took too long"))?
        })
    }
}

/// The addresses of the interfaces. Loopback is left out: no test ever goes there.
fn single(interfaces: &[Cidr]) -> Result<Vec<IpAddr>, Cause> {
    interfaces
        .iter()
        .filter(|range| !range.contains(IpAddr::V4(Ipv4Addr::LOCALHOST)))
        .map(|range| {
            range
                .address()
                .ok_or_else(|| Cause::new("an interface of platformd has a whole range"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use super::*;

    fn hosts(names: &[&str]) -> OwnAddresses {
        OwnAddresses::of_hosts(names.iter().map(|n| (*n).to_owned()))
    }

    #[tokio::test]
    async fn every_host_gives_its_addresses() {
        let all = hosts(&["192.0.2.7", "[2001:db8::7]", "192.0.2.7", "/run/postgresql"])
            .now()
            .await
            .expect("the addresses");
        for address in ["192.0.2.7", "2001:db8::7"] {
            let address: IpAddr = address.parse().expect("an address");
            assert_eq!(all.iter().filter(|a| **a == address).count(), 1, "{all:?}");
        }
    }

    #[tokio::test]
    async fn one_unknown_host_gives_no_list() {
        // `.invalid` never resolves (RFC 6761).
        let why = hosts(&["192.0.2.7", "store.invalid"]).now().await;
        let why = why.expect_err("no list").to_string();
        assert!(!why.contains("store.invalid"), "{why}");
    }

    #[test]
    fn an_interface_with_a_whole_range_gives_no_list() {
        let ranges = |texts: &[&str]| -> Vec<Cidr> {
            texts.iter().map(|t| t.parse().expect("a range")).collect()
        };
        let own = single(&ranges(&["127.0.0.0/8", "127.0.0.1/32", "10.1.2.3/32"]));
        // `127.0.0.1/32` holds loopback's address, and so does its range.
        assert_eq!(own, Ok(vec![IpAddr::from([10, 1, 2, 3])]));
        assert!(single(&ranges(&["10.1.0.0/16"])).is_err());
    }
}
