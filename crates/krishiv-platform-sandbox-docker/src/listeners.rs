// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The TCP ports on which this machine listens for others, out of the kernel's own tables.

use std::collections::BTreeSet;

/// The tables of IPv4 and IPv6.
const TABLES: [&str; 2] = ["/proc/net/tcp", "/proc/net/tcp6"];

/// What Docker puts into every container.
const IN_CONTAINER: &str = "/.dockerenv";

/// The state of a socket that listens.
const LISTEN: &str = "0A";

/// `::1` as the table writes it.
const LOOPBACK_6: &str = "00000000000000000000000001000000";

/// How the table begins an IPv4 address in IPv6 form.
const MAPPED: &str = "0000000000000000FFFF0000";

/// The ports on which this machine listens on more than its loopback addresses.
///
/// # Errors
/// Why they are not known.
pub(crate) async fn open() -> Result<BTreeSet<u16>, &'static str> {
    if tokio::fs::try_exists(IN_CONTAINER).await.unwrap_or(true) {
        return Err("this program runs in a container, which does not see the machine's listeners");
    }
    let mut found = BTreeSet::new();
    for (at, table) in TABLES.into_iter().enumerate() {
        match tokio::fs::read_to_string(table).await {
            Ok(text) => {
                found.extend(read(&text).ok_or("the kernel's list of listeners is not readable")?);
            }
            // A kernel without IPv6 has no second table.
            Err(e) if at > 0 && e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("the kernel's list of listeners is not readable"),
        }
    }
    Ok(found)
}

/// The open ports in one table; `None` when a line is not understood, so that none is passed over.
fn read(table: &str) -> Option<BTreeSet<u16>> {
    let mut found = BTreeSet::new();
    for line in table.lines().skip(1).filter(|line| !line.trim().is_empty()) {
        let mut words = line.split_ascii_whitespace().skip(1);
        let (address, port) = words.next()?.split_once(':')?;
        let state = words.nth(1)?;
        let port = u16::from_str_radix(port, 16).ok()?;
        if state == LISTEN && !loopback(address) {
            found.insert(port);
        }
    }
    Some(found)
}

/// Whether the address, as the table writes it, is one of the machine's loopback addresses. The four bytes of an IPv4
/// address are in reverse order, so its first one is at the end.
fn loopback(address: &str) -> bool {
    let four = address.strip_prefix(MAPPED).unwrap_or(address);
    address == LOOPBACK_6 || (four.len() == 8 && four.ends_with("7F"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str =
        "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt\n";

    fn ports(lines: &[&str]) -> Option<Vec<u16>> {
        read(&format!("{HEAD}{}\n", lines.join("\n"))).map(|found| found.into_iter().collect())
    }

    #[test]
    fn only_listeners_that_others_can_reach_are_named() {
        let four = [
            "   0: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000 0 0 1",
            "   1: 0100007F:1538 00000000:0000 0A 00000000:00000000 00:00000000 00000000 0 0 2",
            "   2: 3500007F:0035 00000000:0000 0A 00000000:00000000 00:00000000 00000000 0 0 3",
            "   3: 010011AC:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000 0 0 4",
            "   4: 0500A8C0:D431 08080808:01BB 01 00000000:00000000 00:00000000 00000000 0 0 5",
        ];
        assert_eq!(ports(&four), Some(vec![22, 8080]));
        let six = [
            "   0: 00000000000000000000000000000000:0050 00000000000000000000000000000000:0000 0A 0 0",
            "   1: 00000000000000000000000001000000:1538 00000000000000000000000000000000:0000 0A 0 0",
            "   2: 0000000000000000FFFF00000100007F:1539 00000000000000000000000000000000:0000 0A 0 0",
            "   3: 0000000000000000FFFF0000010011AC:153A 00000000000000000000000000000000:0000 0A 0 0",
            // An address that only ends like a loopback one.
            "   4: 000080FE00000000000000000000007F:153B 00000000000000000000000000000000:0000 0A 0 0",
        ];
        assert_eq!(ports(&six), Some(vec![80, 5434, 5435]));
    }

    #[test]
    fn a_line_that_is_not_understood_is_not_passed_over() {
        assert_eq!(ports(&[]), Some(Vec::new()));
        for line in [
            "   0: 00000000 00000000:0000 0A",
            "   0: 00000000:zz 00000000:0000 0A",
            "   0: 00000000:0016 00000000:0000",
        ] {
            assert_eq!(ports(&[line]), None, "{line}");
        }
    }
}
