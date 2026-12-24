// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The workspace's network allowlist (`router.md` §6.1): its entries' form, the stored list, and the write that
//! puts it into every router row of the workspace in the same transaction (§4.2).
//!
//! **Lock order.** The writer of one compute's rows ([`crate::router_table::publish`]) holds the workspace's
//! allowlist lock shared from its read of the list to its commit; [`lock`] takes it exclusive. So that writer never
//! stores a list older than the one just saved, and a save finds every row of the workspace still. It is an advisory
//! lock because a workspace has no list row before its first save. Both take it before the version counter's row.

use std::fmt;
use std::net::IpAddr;

use krishiv_platform_store::StoreError;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::ParseError;
use crate::claims::ComputeKey;
use crate::router_table;

/// The most entries a workspace's list has (`router.md` §6.1, a starting value).
pub const MAX_ENTRIES: usize = 200;

/// What the workspace asks of a public connection (`router.md` §6.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    /// No wall.
    #[default]
    Off,
    /// Only the listed addresses.
    Allowlist,
    /// Only the private link.
    PrivateLinkOnly,
}

impl Mode {
    /// The stored and wire word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Allowlist => "allowlist",
            Self::PrivateLinkOnly => "private_link_only",
        }
    }
}

impl std::str::FromStr for Mode {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, ParseError> {
        [Self::Off, Self::Allowlist, Self::PrivateLinkOnly]
            .into_iter()
            .find(|m| m.as_str() == s)
            .ok_or_else(|| ParseError::new("allowlist mode", s))
    }
}

/// An IPv4 or IPv6 network in its one form: no bits right of the prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Network {
    address: IpAddr,
    prefix: u8,
}

/// Why a text is not an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkError {
    /// Neither an address nor `address/prefix`.
    Malformed,
    /// Bits are set right of the prefix; the network it lies in.
    HostBits(Network),
    /// An IPv4 address written as IPv6 (`::ffff:a.b.c.d`): the router compares it as IPv4, so it would match nothing.
    MappedV4,
}

impl fmt::Display for NetworkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => {
                f.write_str("write an address, or a network as `203.0.113.0/24` or `2001:db8::/32`")
            }
            Self::HostBits(network) => {
                write!(
                    f,
                    "the address has bits after the prefix; the network is `{network}`"
                )
            }
            Self::MappedV4 => f.write_str("write an IPv4 address in its IPv4 form"),
        }
    }
}

impl std::error::Error for NetworkError {}

impl Network {
    /// Reads `address/prefix`, or a bare address (that one host). The prefix is plain digits with no leading zero,
    /// as the router reads it.
    ///
    /// # Errors
    /// [`NetworkError`].
    pub fn parse(text: &str) -> Result<Self, NetworkError> {
        let (address, prefix) = match text.split_once('/') {
            Some((address, prefix)) => (address, Some(prefix)),
            None => (text, None),
        };
        let address: IpAddr = address.parse().map_err(|_| NetworkError::Malformed)?;
        if matches!(address, IpAddr::V6(a) if a.to_ipv4_mapped().is_some()) {
            return Err(NetworkError::MappedV4);
        }
        let longest = if address.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            None => longest,
            Some(p) => p
                .parse::<u8>()
                .ok()
                .filter(|n| *n <= longest && n.to_string() == p)
                .ok_or(NetworkError::Malformed)?,
        };
        let network = Self {
            address: masked(address, prefix),
            prefix,
        };
        if network.address == address {
            Ok(network)
        } else {
            Err(NetworkError::HostBits(network))
        }
    }

    /// The prefix length.
    #[must_use]
    pub const fn prefix(&self) -> u8 {
        self.prefix
    }

    /// Whether `address` is in the network; an IPv4-mapped IPv6 address is taken as IPv4, as the router takes it.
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
            let mask = u32::MAX.checked_shl(32 - prefix.min(32)).unwrap_or(0);
            IpAddr::V4((u32::from(a) & mask).into())
        }
        IpAddr::V6(a) => {
            let mask = u128::MAX.checked_shl(128 - prefix.min(128)).unwrap_or(0);
            IpAddr::V6((u128::from(a) & mask).into())
        }
    }
}

/// One entry of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The network let in.
    pub network: Network,
    /// The admin's note on it; may be empty.
    pub label: String,
}

/// The workspace's list as stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Allowlist {
    /// Its id; `None` before the first save.
    pub id: Option<Uuid>,
    /// Its version; 0 before the first save.
    pub version: i64,
    /// The mode.
    pub mode: Mode,
    /// The entries, by network.
    pub entries: Vec<Entry>,
}

impl Allowlist {
    /// What a router row carries (`router.md` RO14): `{id, version, mode, cidrs}`, null before the first save.
    pub(crate) fn router_ref(&self) -> Value {
        match self.id {
            None => Value::Null,
            Some(id) => json!({
                "id": id.to_string(),
                "version": self.version,
                "mode": self.mode.as_str(),
                "cidrs": self.entries.iter().map(|e| e.network.to_string()).collect::<Vec<_>>(),
            }),
        }
    }
}

const LOCK: &str = "network_allowlist:";

/// Takes the workspace's allowlist lock for a write, until the transaction ends. [`read`] after it, in a statement
/// of its own, sees the last saved list; check the caller's version against that.
///
/// # Errors
/// The database.
pub async fn lock(
    tx: &mut PgConnection,
    org_id: Uuid,
    workspace_id: Uuid,
) -> Result<(), StoreError> {
    sqlx::query!(
        "SELECT pg_advisory_xact_lock(hashtextextended($1 || $2::text || ':' || $3::text, 0)) AS locked",
        LOCK,
        org_id.to_string(),
        workspace_id.to_string(),
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// The other side of [`lock`], for the writer of one compute's rows: many at once, none while a save holds it.
pub(crate) async fn lock_shared(tx: &mut PgConnection, k: &ComputeKey) -> Result<(), StoreError> {
    sqlx::query!(
        "SELECT pg_advisory_xact_lock_shared(hashtextextended($1 || $2::text || ':' || $3::text, 0)) AS locked",
        LOCK,
        k.org_id.to_string(),
        k.workspace_id.to_string(),
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// The workspace's list; the default (no id, version 0, mode `off`) before its first save.
///
/// # Errors
/// A stored word that does not parse, or the database.
pub async fn read(
    tx: &mut PgConnection,
    org_id: Uuid,
    workspace_id: Uuid,
) -> Result<Allowlist, StoreError> {
    // One statement, so a read without the lock never pairs one save's mode with another's entries.
    let rows = sqlx::query!(
        "SELECT a.id, a.version, a.mode, e.cidr::text AS \"cidr?\", e.label AS \"label?\" \
         FROM network_allowlists a LEFT JOIN network_allowlist_entries e \
             ON e.org_id = a.org_id AND e.workspace_id = a.workspace_id AND e.allowlist_id = a.id \
         WHERE a.org_id = $1 AND a.workspace_id = $2 ORDER BY e.cidr",
        org_id,
        workspace_id,
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut list = Allowlist::default();
    for r in rows {
        list.id = Some(r.id);
        list.version = r.version;
        list.mode = r
            .mode
            .parse()
            .map_err(|e: ParseError| StoreError::Refused(format!("allowlist: {e}")))?;
        if let (Some(cidr), Some(label)) = (r.cidr, r.label) {
            list.entries.push(Entry {
                network: Network::parse(&cidr)
                    .map_err(|e| StoreError::Refused(format!("allowlist entry: {e}")))?,
                label,
            });
        }
    }
    Ok(list)
}

/// Replaces the workspace's list, held under [`lock`], with `mode` and `entries` (each network once, at most
/// [`MAX_ENTRIES`]: the caller checked), and rewrites the workspace's router rows with it. An entry that stays keeps
/// who added it and when. Returns the stored list.
///
/// # Errors
/// The database.
pub async fn replace(
    tx: &mut PgConnection,
    org_id: Uuid,
    workspace_id: Uuid,
    mode: Mode,
    entries: &[Entry],
    by: Uuid,
) -> Result<Allowlist, StoreError> {
    let id = sqlx::query_scalar!(
        "INSERT INTO network_allowlists (org_id, workspace_id, id, version, mode, updated_by) \
         VALUES ($1, $2, $3, 1, $4, $5) \
         ON CONFLICT (org_id, workspace_id) DO UPDATE SET version = network_allowlists.version + 1, \
             mode = excluded.mode, updated_by = excluded.updated_by, updated_at = now() \
         RETURNING id",
        org_id,
        workspace_id,
        Uuid::new_v4(),
        mode.as_str(),
        by,
    )
    .fetch_one(&mut *tx)
    .await?;
    let networks: Vec<String> = entries.iter().map(|e| e.network.to_string()).collect();
    let labels: Vec<String> = entries.iter().map(|e| e.label.clone()).collect();
    sqlx::query!(
        "DELETE FROM network_allowlist_entries \
         WHERE org_id = $1 AND workspace_id = $2 AND allowlist_id = $3 AND cidr <> ALL ($4::text[]::cidr[])",
        org_id,
        workspace_id,
        id,
        &networks,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "INSERT INTO network_allowlist_entries (org_id, workspace_id, allowlist_id, cidr, label, created_by) \
         SELECT $1, $2, $3, n::cidr, l, $6 FROM unnest($4::text[], $5::text[]) AS given (n, l) \
         ON CONFLICT (org_id, workspace_id, allowlist_id, cidr) DO UPDATE SET label = excluded.label",
        org_id,
        workspace_id,
        id,
        &networks,
        &labels,
        by,
    )
    .execute(&mut *tx)
    .await?;
    let stored = read(&mut *tx, org_id, workspace_id).await?;
    router_table::put_allowlist(&mut *tx, org_id, workspace_id, &stored).await?;
    Ok(stored)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_is_a_network_in_its_one_form() {
        for (text, stored) in [
            ("203.0.113.7", "203.0.113.7/32"),
            ("10.0.0.0/8", "10.0.0.0/8"),
            ("0.0.0.0/0", "0.0.0.0/0"),
            ("::/0", "::/0"),
            ("2001:DB8:0::/32", "2001:db8::/32"),
            ("::1", "::1/128"),
        ] {
            assert_eq!(
                Network::parse(text).map(|n| n.to_string()),
                Ok(stored.to_owned()),
                "{text}"
            );
        }
        for bad in [
            "",
            "example.com",
            "10.0.0.0/",
            "10.0.0.0/33",
            "10.0.0.0/08",
            "10.0.0.0/+8",
            "10.0.0/8",
            "::/129",
            " 10.0.0.1",
            "10.0.0.0/8/8",
            "fe80::1%eth0",
        ] {
            assert_eq!(Network::parse(bad), Err(NetworkError::Malformed), "{bad}");
        }
    }

    #[test]
    fn a_host_address_with_a_short_prefix_names_its_network() {
        assert_eq!(
            Network::parse("10.1.2.3/8").map_err(|e| e.to_string()),
            Err("the address has bits after the prefix; the network is `10.0.0.0/8`".to_owned())
        );
        assert_eq!(
            Network::parse("::ffff:10.0.0.1"),
            Err(NetworkError::MappedV4)
        );
    }

    #[test]
    fn a_network_contains_its_addresses_only() -> Result<(), Box<dyn std::error::Error>> {
        let v4 = Network::parse("10.0.0.0/8")?;
        assert!(v4.contains("10.255.0.1".parse()?));
        assert!(v4.contains("::ffff:10.0.0.1".parse()?));
        assert!(!v4.contains("11.0.0.1".parse()?));
        assert!(!v4.contains("::1".parse()?));
        let v6 = Network::parse("2001:db8::/32")?;
        assert!(v6.contains("2001:db8:ffff::1".parse()?));
        assert!(!v6.contains("2001:db9::1".parse()?));
        assert!(Network::parse("0.0.0.0/0")?.contains("203.0.113.1".parse()?));
        Ok(())
    }
}
