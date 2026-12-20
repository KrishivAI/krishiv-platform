// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! `krishiv-sandboxd dial <address> <port>…`: which TCP ports of an address a sandbox's network reaches. A launcher runs
//! it in a container of its own, to learn whether the machine's firewall keeps sandboxes away from the machine itself.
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

pub(crate) fn run(args: impl Iterator<Item = OsString>) -> u8 {
    let Some((address, ports)) = read(args) else {
        return usage();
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

/// The address and at least one port; `None` when anything else is there.
fn read(mut args: impl Iterator<Item = OsString>) -> Option<(IpAddr, Vec<u16>)> {
    let address = args.next()?.to_str()?.parse().ok()?;
    let ports = args
        .map(|port| port.to_str()?.parse().ok())
        .collect::<Option<Vec<u16>>>()?;
    (!ports.is_empty()).then_some((address, ports))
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

    fn args(words: &[&str]) -> Option<(IpAddr, Vec<u16>)> {
        read(words.iter().map(OsString::from))
    }

    #[test]
    fn an_address_and_ports_are_read_and_nothing_else() {
        let (address, ports) =
            args(&["10.0.0.1", "80", "5432"]).unwrap_or_else(|| ([0; 4].into(), vec![]));
        assert_eq!((address, ports), ([10, 0, 0, 1].into(), vec![80, 5432]));
        for wrong in [
            &[][..],
            &["10.0.0.1"],
            &["host", "80"],
            &["10.0.0.1", "80", "x"],
            &["10.0.0.1", "65536"],
        ] {
            assert!(args(wrong).is_none(), "{wrong:?}");
        }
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
