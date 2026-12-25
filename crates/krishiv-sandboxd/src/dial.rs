// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! `krishiv-sandboxd dial <address> <port>…`: which TCP ports of an address a sandbox's network reaches. A launcher runs
//! it in a container of its own, to learn whether the machine's firewall keeps sandboxes away from the machine itself,
//! or lets them reach the ports that they need. In place of the address there can be a name of `/etc/hosts`, which is
//! how a sandbox knows the machine; no resolver is asked.
//!
//! It prints one line with a `port=word` for each port, in the order asked. The word is `connected`, `refused`,
//! `timeout`, `unreachable` or `error`; what that means is the launcher's to decide. Nothing is sent over a connection.

use std::ffi::OsString;
use std::io::{ErrorKind, Write as _};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use tokio::net::TcpStream;

use crate::{NOT_RUN, note, usage};

/// How long one connection may take. A firewall that drops says nothing, so this is the normal end.
const LIMIT: Duration = Duration::from_secs(2);

const HOSTS: &str = "/etc/hosts";

pub(crate) fn run(args: impl Iterator<Item = OsString>) -> u8 {
    let Some((to, ports)) = read(args) else {
        return usage();
    };
    let address = match to.parse() {
        Ok(address) => address,
        Err(_) => match std::fs::read_to_string(HOSTS) {
            Ok(hosts) => match address_of(&to, &hosts) {
                Some(address) => address,
                None => {
                    note(format_args!("{HOSTS} has no address for {to:?}"));
                    return NOT_RUN;
                }
            },
            Err(e) => {
                note(format_args!("{HOSTS} cannot be read: {e}"));
                return NOT_RUN;
            }
        },
    };
    let done = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .and_then(|runtime| {
            let words = runtime.block_on(dial_all(address, ports));
            writeln!(std::io::stdout(), "{}", words.join(" "))
        });
    match done {
        Ok(()) => 0,
        Err(e) => {
            note(format_args!("the ports cannot be dialled: {e}"));
            NOT_RUN
        }
    }
}

/// The address or name, and at least one port; `None` when anything else is there.
fn read(mut args: impl Iterator<Item = OsString>) -> Option<(String, Vec<u16>)> {
    let to = args.next()?.into_string().ok()?;
    let ports = args
        .map(|port| port.to_str()?.parse().ok())
        .collect::<Option<Vec<u16>>>()?;
    (!to.is_empty() && !ports.is_empty()).then_some((to, ports))
}

/// The first address that the text of a hosts file gives a name.
fn address_of(name: &str, hosts: &str) -> Option<IpAddr> {
    hosts.lines().find_map(|line| {
        let mut words = line.split('#').next()?.split_whitespace();
        let address = words.next()?.parse().ok()?;
        words.any(|word| word == name).then_some(address)
    })
}

/// Dials all ports at once, so that many closed ones take no longer than one.
async fn dial_all(address: IpAddr, ports: Vec<u16>) -> Vec<String> {
    let dials: Vec<_> = ports
        .into_iter()
        .map(|port| (port, tokio::spawn(dial(SocketAddr::new(address, port)))))
        .collect();
    let mut words = Vec::with_capacity(dials.len());
    for (port, dial) in dials {
        let word = dial.await.unwrap_or("error");
        words.push(format!("{port}={word}"));
    }
    words
}

async fn dial(to: SocketAddr) -> &'static str {
    match tokio::time::timeout(LIMIT, TcpStream::connect(to)).await {
        Ok(Ok(_)) => "connected",
        Ok(Err(e)) => word(e.kind()),
        Err(_) => "timeout",
    }
}

fn word(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::ConnectionRefused => "refused",
        ErrorKind::TimedOut => "timeout",
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable => "unreachable",
        _ => "error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Option<(String, Vec<u16>)> {
        read(words.iter().map(OsString::from))
    }

    #[test]
    fn an_address_and_ports_are_read_and_nothing_else() {
        for to in ["10.0.0.1", "krishiv-host"] {
            assert_eq!(
                args(&[to, "80", "5432"]),
                Some((to.to_owned(), vec![80, 5432]))
            );
        }
        for wrong in [
            &[][..],
            &["10.0.0.1"],
            &["", "80"],
            &["10.0.0.1", "80", "x"],
            &["10.0.0.1", "65536"],
        ] {
            assert!(args(wrong).is_none(), "{wrong:?}");
        }
    }

    #[test]
    fn a_name_is_looked_up_in_the_hosts_file_only() {
        let hosts = "127.0.0.1\tlocalhost\n# 10.0.0.9 probe\nnot-an-address probe\n\n\
                     172.17.0.1\tother probe # the machine\n172.17.0.2 probe\n";
        assert_eq!(address_of("probe", hosts), Some([172, 17, 0, 1].into()));
        assert_eq!(address_of("prob", hosts), None);
        assert_eq!(address_of("machine", hosts), None);
        assert_eq!(address_of("172.17.0.1", hosts), None);
    }

    #[test]
    fn only_a_named_silence_counts_as_one() {
        assert_eq!(word(ErrorKind::HostUnreachable), "unreachable");
        assert_eq!(word(ErrorKind::NetworkUnreachable), "unreachable");
        assert_eq!(word(ErrorKind::TimedOut), "timeout");
        assert_eq!(word(ErrorKind::PermissionDenied), "error");
        assert_eq!(word(ErrorKind::ConnectionReset), "error");
    }
}
