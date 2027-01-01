// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The addresses of the machine (or the container) this process runs on, as Linux lists them under `/proc/net`: those
//! of its interfaces, and the gateways of its routes. In a container the gateway is the host.
//!
//! They are read at each call, for an address can come while the process runs. A list that cannot be read or
//! understood is an error and never an empty list: the caller refuses addresses with it.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::address::Cidr;

/// The largest table that is read. A machine with a full routing table has more, and is no place for this.
const MAX_TABLE: u64 = 8 * 1024 * 1024;

/// The addresses of this machine's own interfaces, its loopback ranges among them.
///
/// # Errors
/// The kernel's table cannot be read, or not understood.
pub fn interfaces() -> io::Result<Vec<Cidr>> {
    let mut own = local_v4(&table("/proc/net/fib_trie")?)?;
    // Absent where IPv6 is off.
    if let Some(text) = optional("/proc/net/if_inet6")? {
        own.extend(local_v6(&text)?);
    }
    Ok(own)
}

/// The gateways of this machine's routes.
///
/// # Errors
/// As [`interfaces`].
pub fn gateways() -> io::Result<Vec<Cidr>> {
    let mut gateways = gateways_v4(&table("/proc/net/route")?)?;
    if let Some(text) = optional("/proc/net/ipv6_route")? {
        gateways.extend(gateways_v6(&text)?);
    }
    Ok(gateways)
}

fn table(path: &str) -> io::Result<String> {
    use io::Read as _;
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(MAX_TABLE + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_TABLE {
        return Err(broken());
    }
    Ok(text)
}

fn optional(path: &str) -> io::Result<Option<String>> {
    match table(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn broken() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "a table of the kernel's network addresses has an unknown form",
    )
}

/// The ranges that `fib_trie` marks as this machine's: a line `|-- 10.0.0.5`, and below it `/32 host LOCAL`.
fn local_v4(text: &str) -> io::Result<Vec<Cidr>> {
    let mut own = Vec::new();
    let mut leaf: Option<Ipv4Addr> = None;
    for line in text.lines() {
        let line = line.trim_start();
        if let Some(address) = line.strip_prefix("|-- ") {
            leaf = Some(address.trim_end().parse().map_err(|_| broken())?);
        } else if let Some(rest) = line.strip_prefix('/')
            && rest.split_whitespace().any(|word| word == "LOCAL")
        {
            let address = leaf.ok_or_else(broken)?;
            let prefix = rest.split_whitespace().next().unwrap_or_default();
            own.push(
                format!("{address}/{prefix}")
                    .parse()
                    .map_err(|_| broken())?,
            );
        }
    }
    // Every network namespace has at least its loopback address once that is up; a table without any is not understood.
    if own.is_empty() {
        return Err(broken());
    }
    Ok(own)
}

/// The addresses in `if_inet6`: 32 hexadecimal digits at the start of each line.
fn local_v6(text: &str) -> io::Result<Vec<Cidr>> {
    text.lines()
        .map(|line| {
            let address = line.split_whitespace().next().ok_or_else(broken)?;
            Ok(Cidr::from(IpAddr::V6(v6(address)?)))
        })
        .collect()
}

/// The third column of `route`: the address as the machine holds it in memory, in hexadecimal.
fn gateways_v4(text: &str) -> io::Result<Vec<Cidr>> {
    let mut gateways = Vec::new();
    for line in text.lines().skip(1).filter(|l| !l.trim().is_empty()) {
        let gateway = line.split_whitespace().nth(2).ok_or_else(broken)?;
        let bits = u32::from_str_radix(gateway, 16).map_err(|_| broken())?;
        let address = Ipv4Addr::from(bits.to_ne_bytes());
        if !address.is_unspecified() {
            gateways.push(Cidr::from(IpAddr::V4(address)));
        }
    }
    Ok(gateways)
}

/// The fifth column of `ipv6_route`: 32 hexadecimal digits.
fn gateways_v6(text: &str) -> io::Result<Vec<Cidr>> {
    let mut gateways = Vec::new();
    for line in text.lines() {
        let address = v6(line.split_whitespace().nth(4).ok_or_else(broken)?)?;
        if !address.is_unspecified() {
            gateways.push(Cidr::from(IpAddr::V6(address)));
        }
    }
    Ok(gateways)
}

fn v6(digits: &str) -> io::Result<Ipv6Addr> {
    if digits.len() != 32 {
        return Err(broken());
    }
    u128::from_str_radix(digits, 16)
        .map(Ipv6Addr::from)
        .map_err(|_| broken())
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use super::*;

    const FIB: &str = "Main:
  +-- 0.0.0.0/0 3 0 5
     |-- 0.0.0.0
        /0 universe UNICAST
     +-- 172.18.0.0/16 2 0 2
        |-- 172.18.0.0
           /16 link UNICAST
Local:
  +-- 0.0.0.0/0 3 0 5
     +-- 127.0.0.0/8 2 0 2
        |-- 127.0.0.0
           /32 link BROADCAST
           /8 host LOCAL
        |-- 127.0.0.1
           /32 host LOCAL
     |-- 172.18.0.5
        /32 host LOCAL
     |-- 172.18.255.255
        /32 link BROADCAST
";

    fn has(ranges: &[Cidr], address: &str) -> bool {
        let address = address.parse().expect("an address");
        ranges.iter().any(|range| range.contains(address))
    }

    #[test]
    fn the_interfaces_are_the_local_entries_only() {
        let own = local_v4(FIB).expect("the table");
        for address in ["127.0.0.1", "127.9.9.9", "172.18.0.5", "::ffff:172.18.0.5"] {
            assert!(has(&own, address), "{address}");
        }
        for address in ["172.18.0.1", "172.18.0.6", "172.18.255.255", "8.8.8.8"] {
            assert!(!has(&own, address), "{address}");
        }
        let six = "00000000000000000000000000000001 01 80 10 80       lo\n\
                   fd000000000000000000000000000005 02 40 00 80     eth0\n";
        let own = local_v6(six).expect("the table");
        assert!(has(&own, "::1") && has(&own, "fd00::5") && !has(&own, "fd00::6"));
    }

    #[test]
    fn the_gateways_are_read_and_a_route_without_one_has_none() {
        let gateway = u32::from_ne_bytes([172, 18, 0, 1]);
        let four = format!(
            "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\n\
             eth0\t00000000\t{gateway:08X}\t0003\t0\t0\t0\t00000000\n\
             eth0\t000012AC\t00000000\t0001\t0\t0\t0\t0000FFFF\n"
        );
        let found = gateways_v4(&four).expect("the table");
        assert!(found.len() == 1 && has(&found, "172.18.0.1"));
        let zero = "0".repeat(32);
        let six = format!(
            "{zero} 00 {zero} 00 fe800000000000000000000000000001 00000400 00000001 00000000 00000003 eth0\n\
             {zero} 00 {zero} 00 {zero} ffffffff 00000001 00000000 00200200 lo\n"
        );
        let found = gateways_v6(&six).expect("the table");
        assert!(found.len() == 1 && has(&found, "fe80::1"));
    }

    #[test]
    fn a_table_that_is_not_understood_is_no_empty_list() {
        for text in ["", "Main:\n", "Local:\n  |-- host\n     /32 host LOCAL\n"] {
            assert!(local_v4(text).is_err(), "{text:?}");
        }
        assert!(local_v4("  /32 host LOCAL\n").is_err());
        assert!(local_v6("fd00::5 02 40 00 80 eth0\n").is_err());
        assert!(gateways_v4("head\neth0\t00000000\n").is_err());
        assert!(gateways_v4("head\neth0\t00000000\tgateway\n").is_err());
        assert!(gateways_v6("short line\n").is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn this_machine_has_addresses() {
        assert!(has(&interfaces().expect("interfaces"), "127.0.0.1"));
        gateways().expect("gateways");
    }
}
