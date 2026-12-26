// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Limits per client source: what counts as one source ([`network`]) and the cap on connections that have not sent
//! their hello yet ([`Hellos`]).
//!
//! A connection costs a task and a descriptor from its accept, and a stranger may open any number and send nothing
//! for the whole hello timeout. [`HELLOS_PER_COPY`] bounds them for the router and [`HELLOS_PER_SOURCE`] for one
//! source, so one source cannot take every place. Past a cap the connection closes at once with nothing read (the
//! client may see a reset, since its hello is left in the socket). A
//! connection gives its place back with its hello, so the caps say nothing about passed connections.
//!
//! A trusted balancer's peer address is not the client's, so its connections count for the router only, until its
//! PROXY header names the client: from then they also count against that source ([`Hellos::admit_named`]).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex, PoisonError};

/// Connections without a complete hello, per router copy.
pub const HELLOS_PER_COPY: usize = 4_096;
/// Connections without a complete hello, per source.
pub const HELLOS_PER_SOURCE: usize = 128;

/// The source an address counts as: an IPv4 address itself (also when mapped into IPv6), an IPv6 address its `/64`,
/// since one host is commonly given a whole `/64` to choose from.
#[must_use]
pub fn network(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        v4 @ IpAddr::V4(_) => v4,
        IpAddr::V6(v6) => {
            let [a, b, c, d, ..] = v6.segments();
            IpAddr::V6(Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0))
        }
    }
}

/// Which cap was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelloRefusal {
    /// [`HELLOS_PER_SOURCE`].
    PerSource,
    /// [`HELLOS_PER_COPY`].
    PerCopy,
}

impl HelloRefusal {
    /// The outcome label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::PerSource => "hello_cap_source",
            Self::PerCopy => "hello_cap_copy",
        }
    }
}

#[derive(Debug, Default)]
struct Counts {
    per_source: HashMap<IpAddr, usize>,
    total: usize,
}

/// The connections of one router copy that have not sent their hello yet.
#[derive(Debug, Clone)]
pub struct Hellos {
    counts: Arc<Mutex<Counts>>,
    per_copy: usize,
    per_source: usize,
}

impl Default for Hellos {
    fn default() -> Self {
        Self::with(HELLOS_PER_COPY, HELLOS_PER_SOURCE)
    }
}

impl Hellos {
    /// With caps of its own (the tests'; a router uses the default).
    #[must_use]
    pub fn with(per_copy: usize, per_source: usize) -> Self {
        Self {
            counts: Arc::default(),
            per_copy,
            per_source,
        }
    }

    /// Takes a place for a connection from `source`; `None` (a trusted balancer) counts for the copy only.
    ///
    /// # Errors
    /// One of the two caps is reached.
    pub fn admit(&self, source: Option<IpAddr>) -> Result<Waiting, HelloRefusal> {
        let source = source.map(network);
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if counts.total >= self.per_copy {
            return Err(HelloRefusal::PerCopy);
        }
        if let Some(source) = source {
            let held = counts.per_source.entry(source).or_default();
            if *held >= self.per_source {
                return Err(HelloRefusal::PerSource);
            }
            *held += 1;
        }
        counts.total += 1;
        Ok(Waiting {
            counts: Arc::clone(&self.counts),
            source,
            in_total: true,
        })
    }

    /// Takes `source`'s place for a connection that already has the copy's: a balancer's, once its PROXY header
    /// named the client.
    ///
    /// # Errors
    /// [`HelloRefusal::PerSource`].
    pub fn admit_named(&self, source: IpAddr) -> Result<Waiting, HelloRefusal> {
        let source = network(source);
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        let held = counts.per_source.entry(source).or_default();
        if *held >= self.per_source {
            return Err(HelloRefusal::PerSource);
        }
        *held += 1;
        Ok(Waiting {
            counts: Arc::clone(&self.counts),
            source: Some(source),
            in_total: false,
        })
    }

    /// Connections without a hello now.
    #[must_use]
    pub fn total(&self) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .total
    }
}

/// One connection's place; dropping it gives the place back.
#[derive(Debug)]
pub struct Waiting {
    counts: Arc<Mutex<Counts>>,
    source: Option<IpAddr>,
    in_total: bool,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if self.in_total {
            counts.total = counts.total.saturating_sub(1);
        }
        if let Some(source) = &self.source
            && let Some(held) = counts.per_source.get_mut(source)
        {
            *held = held.saturating_sub(1);
            if *held == 0 {
                counts.per_source.remove(source);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Hellos {
        /// The places `source` holds now.
        pub(crate) fn held(&self, source: IpAddr) -> usize {
            let counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
            counts
                .per_source
                .get(&network(source))
                .copied()
                .unwrap_or(0)
        }
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap_or(IpAddr::from([0, 0, 0, 0]))
    }

    #[test]
    fn an_ipv6_source_is_its_slash_64_and_an_ipv4_one_itself() {
        assert_eq!(
            network(ip("2001:db8:1:2:ffff::9")),
            network(ip("2001:db8:1:2::1"))
        );
        assert_ne!(
            network(ip("2001:db8:1:2::1")),
            network(ip("2001:db8:1:3::1"))
        );
        assert_ne!(network(ip("192.0.2.1")), network(ip("192.0.2.2")));
        assert_eq!(network(ip("::ffff:192.0.2.1")), ip("192.0.2.1"));
    }

    #[test]
    fn the_caps_hold_and_a_dropped_place_is_free_again() {
        let hellos = Hellos::with(3, 2);
        let first = hellos.admit(Some(ip("2001:db8::1")));
        let second = hellos.admit(Some(ip("2001:db8::2")));
        assert!(first.is_ok() && second.is_ok());
        assert_eq!(
            hellos.admit(Some(ip("2001:db8::3"))).err(),
            Some(HelloRefusal::PerSource)
        );
        let balancer = hellos.admit(None);
        assert!(balancer.is_ok());
        assert_eq!(
            hellos.admit(Some(ip("192.0.2.1"))).err(),
            Some(HelloRefusal::PerCopy)
        );
        assert_eq!(hellos.admit(None).err(), Some(HelloRefusal::PerCopy));
        // A balancer's connection, its client named: the source's cap, and no second place of the copy.
        assert_eq!(
            hellos.admit_named(ip("2001:db8::4")).err(),
            Some(HelloRefusal::PerSource)
        );
        let named = hellos.admit_named(ip("192.0.2.9"));
        assert!(named.is_ok());
        assert_eq!(hellos.total(), 3);
        drop(named);
        drop(first);
        assert_eq!(hellos.total(), 2);
        let again = hellos.admit(Some(ip("2001:db8::3")));
        assert!(again.is_ok());
        drop((second, balancer, again));
        assert_eq!(hellos.total(), 0);
        let counts = hellos.counts.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(
            counts.per_source.is_empty(),
            "no key is kept for a source gone"
        );
    }
}
