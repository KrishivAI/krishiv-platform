// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The router's bookkeeping for waking a stopped compute (router.md section 5): guard 2's wake counts in
//! memory ([`WakeGuard`]) and the caps on held connections ([`Holds`]).
//!
//! Guard 2 (section 5.3): at most [`WAKES_PER_SOURCE`] wakes per source address per compute in
//! [`SOURCE_WINDOW`], and [`WAKES_PER_COMPUTE`] per compute in [`COMPUTE_WINDOW`] from all sources. These counts
//! are per router copy; the manager checks them again over all copies. A refused wake closes the connection.
//!
//! Hold caps (section 5.2): [`HOLDS_PER_NAME`] held connections per name, [`HOLDS_PER_SOURCE`] per source
//! address, [`HOLDS_PER_COPY`] per router copy; past a cap the connection closes at once. A [`Hold`] gives its
//! place back when dropped, so a held connection that ends for any reason frees it.
//!
//! A source is an IPv4 address or an IPv6 `/64` ([`network`]), in both.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use crate::source::network;

/// Wakes per source address per compute in [`SOURCE_WINDOW`].
pub const WAKES_PER_SOURCE: usize = 3;
/// The window of [`WAKES_PER_SOURCE`].
pub const SOURCE_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Wakes per compute from all sources in [`COMPUTE_WINDOW`].
pub const WAKES_PER_COMPUTE: usize = 20;
/// The window of [`WAKES_PER_COMPUTE`].
pub const COMPUTE_WINDOW: Duration = Duration::from_secs(60 * 60);
/// The least time between two scans of [`WakeGuard::prune`].
pub const PRUNE_EVERY: Duration = Duration::from_secs(60);

/// Held connections per name.
pub const HOLDS_PER_NAME: usize = 64;
/// Held connections per source address.
pub const HOLDS_PER_SOURCE: usize = 16;
/// Held connections per router copy.
pub const HOLDS_PER_COPY: usize = 10_000;

/// Why guard 2 refused a wake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeRefusal {
    /// This source woke this compute [`WAKES_PER_SOURCE`] times in [`SOURCE_WINDOW`].
    PerSource,
    /// This compute was woken [`WAKES_PER_COMPUTE`] times in [`COMPUTE_WINDOW`].
    PerCompute,
}

impl WakeRefusal {
    /// The outcome label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::PerSource => "wake_limit_source",
            Self::PerCompute => "wake_limit_compute",
        }
    }
}

/// Times of past wakes, oldest first, after dropping those older than `window`.
fn recent(times: &mut VecDeque<Instant>, now: Instant, window: Duration) -> usize {
    while times
        .front()
        .is_some_and(|&t| now.saturating_duration_since(t) >= window)
    {
        times.pop_front();
    }
    times.len()
}

/// Guard 2's counts for one router copy, keyed by the compute (section 5.3: its two names share them).
#[derive(Debug, Default)]
pub struct WakeGuard {
    per_source: HashMap<(String, IpAddr), VecDeque<Instant>>,
    per_compute: HashMap<String, VecDeque<Instant>>,
    /// The last [`WakeGuard::prune`] that ran.
    pruned: Option<Instant>,
}

impl WakeGuard {
    /// An empty guard.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Counts a wake of `compute_id` from `source` at `now`, or refuses it; a refused wake is not counted.
    ///
    /// # Errors
    /// One of the two limits is reached.
    pub fn admit(
        &mut self,
        compute_id: &str,
        source: IpAddr,
        now: Instant,
    ) -> Result<(), WakeRefusal> {
        let key = (compute_id.to_owned(), network(source));
        let source_times = self.per_source.entry(key).or_default();
        if recent(source_times, now, SOURCE_WINDOW) >= WAKES_PER_SOURCE {
            return Err(WakeRefusal::PerSource);
        }
        let compute_times = self.per_compute.entry(compute_id.to_owned()).or_default();
        if recent(compute_times, now, COMPUTE_WINDOW) >= WAKES_PER_COMPUTE {
            return Err(WakeRefusal::PerCompute);
        }
        compute_times.push_back(now);
        source_times.push_back(now);
        Ok(())
    }

    /// Forgets counts that can no longer refuse anything, so the maps do not grow with every source ever seen.
    /// Runs at most once per [`PRUNE_EVERY`]: it scans every key.
    pub fn prune(&mut self, now: Instant) {
        if self
            .pruned
            .is_some_and(|t| now.saturating_duration_since(t) < PRUNE_EVERY)
        {
            return;
        }
        self.pruned = Some(now);
        self.per_source
            .retain(|_, times| recent(times, now, SOURCE_WINDOW) > 0);
        self.per_compute
            .retain(|_, times| recent(times, now, COMPUTE_WINDOW) > 0);
    }

    /// Keys held, for tests and the metrics: (per source, per compute).
    #[must_use]
    pub fn len(&self) -> (usize, usize) {
        (self.per_source.len(), self.per_compute.len())
    }
}

/// Which hold cap was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldRefusal {
    /// [`HOLDS_PER_NAME`].
    PerName,
    /// [`HOLDS_PER_SOURCE`].
    PerSource,
    /// [`HOLDS_PER_COPY`].
    PerCopy,
}

impl HoldRefusal {
    /// The outcome label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::PerName => "hold_cap_name",
            Self::PerSource => "hold_cap_source",
            Self::PerCopy => "hold_cap_copy",
        }
    }
}

#[derive(Debug, Default)]
struct Counts {
    per_name: HashMap<String, usize>,
    per_source: HashMap<IpAddr, usize>,
    total: usize,
}

/// The held connections of one router copy, counted against the caps.
#[derive(Debug, Clone, Default)]
pub struct Holds {
    counts: Arc<Mutex<Counts>>,
}

impl Holds {
    /// No connection held.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes a place for a connection to `name` from `source`, or refuses it.
    ///
    /// # Errors
    /// One of the three caps is reached.
    pub fn admit(&self, name: &str, source: IpAddr) -> Result<Hold, HoldRefusal> {
        let source = network(source);
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if counts.total >= HOLDS_PER_COPY {
            return Err(HoldRefusal::PerCopy);
        }
        if counts.per_name.get(name).copied().unwrap_or(0) >= HOLDS_PER_NAME {
            return Err(HoldRefusal::PerName);
        }
        if counts.per_source.get(&source).copied().unwrap_or(0) >= HOLDS_PER_SOURCE {
            return Err(HoldRefusal::PerSource);
        }
        *counts.per_name.entry(name.to_owned()).or_default() += 1;
        *counts.per_source.entry(source).or_default() += 1;
        counts.total += 1;
        Ok(Hold {
            counts: Arc::clone(&self.counts),
            name: name.to_owned(),
            source,
        })
    }

    /// Connections held now.
    #[must_use]
    pub fn total(&self) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .total
    }
}

/// One held connection's place; dropping it gives the place back.
#[derive(Debug)]
pub struct Hold {
    counts: Arc<Mutex<Counts>>,
    name: String,
    source: IpAddr,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        let counts = &mut *counts;
        release(&mut counts.per_name, &self.name);
        release(&mut counts.per_source, &self.source);
        counts.total = counts.total.saturating_sub(1);
    }
}

/// Lowers one count, removing the key at zero so the map holds only what is held.
fn release<K, Q>(map: &mut HashMap<K, usize>, key: &Q)
where
    K: std::borrow::Borrow<Q> + Eq + std::hash::Hash,
    Q: Eq + std::hash::Hash + ?Sized,
{
    if let Some(n) = map.get_mut(key) {
        *n = n.saturating_sub(1);
        if *n == 0 {
            map.remove(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::Duration;

    use tokio::time::Instant;

    use super::*;

    const A: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
    const B: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 2));

    fn source(i: usize) -> IpAddr {
        let i = u32::try_from(i).unwrap_or(u32::MAX);
        IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + i))
    }

    #[test]
    fn a_source_wakes_a_compute_three_times_in_ten_minutes() {
        let mut guard = WakeGuard::new();
        let t0 = Instant::now();
        for i in 0..3 {
            assert_eq!(guard.admit("c1", A, t0 + Duration::from_secs(i)), Ok(()));
        }
        assert_eq!(
            guard.admit("c1", A, t0 + Duration::from_secs(5)),
            Err(WakeRefusal::PerSource)
        );
        // Another source and another compute are counted apart.
        assert_eq!(guard.admit("c1", B, t0 + Duration::from_secs(5)), Ok(()));
        assert_eq!(guard.admit("c2", A, t0 + Duration::from_secs(5)), Ok(()));
        // Ten minutes after the first wake, one place is free again, and only one.
        assert_eq!(guard.admit("c1", A, t0 + SOURCE_WINDOW), Ok(()));
        assert_eq!(
            guard.admit("c1", A, t0 + SOURCE_WINDOW),
            Err(WakeRefusal::PerSource)
        );
    }

    #[test]
    fn an_ipv6_slash_64_is_one_source_for_wakes_and_holds() {
        let host = |net: u16, n: u16| IpAddr::from([0x2001, 0xdb8, 0, net, 0, 0, 0, n]);
        let mut guard = WakeGuard::new();
        let now = Instant::now();
        for n in 0..3 {
            assert_eq!(guard.admit("c1", host(1, n), now), Ok(()));
        }
        assert_eq!(
            guard.admit("c1", host(1, 9), now),
            Err(WakeRefusal::PerSource)
        );
        assert_eq!(guard.admit("c1", host(2, 9), now), Ok(()));

        let holds = Holds::new();
        let held: Vec<_> = (0..16).map(|n| holds.admit("a.k", host(1, n))).collect();
        assert!(held.iter().all(Result::is_ok));
        assert_eq!(
            holds.admit("a.k", host(1, 99)).err(),
            Some(HoldRefusal::PerSource)
        );
        assert!(holds.admit("a.k", host(2, 99)).is_ok());
        // The place is given back under the key it was taken with.
        drop(held);
        assert_eq!(holds.total(), 0);
        assert!(holds.admit("a.k", host(1, 99)).is_ok());
    }

    #[test]
    fn a_compute_is_woken_twenty_times_an_hour_from_all_sources() {
        let mut guard = WakeGuard::new();
        let t0 = Instant::now();
        for i in 0..WAKES_PER_COMPUTE {
            assert_eq!(guard.admit("c1", source(i), t0), Ok(()));
        }
        assert_eq!(
            guard.admit("c1", source(99), t0),
            Err(WakeRefusal::PerCompute)
        );
        assert_eq!(guard.admit("c2", source(99), t0), Ok(()));
        assert_eq!(guard.admit("c1", source(99), t0 + COMPUTE_WINDOW), Ok(()));
    }

    #[test]
    fn a_refused_wake_is_not_counted() {
        let mut guard = WakeGuard::new();
        let t0 = Instant::now();
        for _ in 0..3 {
            assert_eq!(guard.admit("c1", A, t0), Ok(()));
        }
        for _ in 0..50 {
            assert_eq!(guard.admit("c1", A, t0), Err(WakeRefusal::PerSource));
        }
        // The 50 refusals did not use the compute's twenty: seventeen other sources still wake it.
        for i in 0..WAKES_PER_COMPUTE - 3 {
            assert_eq!(guard.admit("c1", source(i), t0), Ok(()));
        }
        assert_eq!(guard.admit("c1", B, t0), Err(WakeRefusal::PerCompute));
        // A per-compute refusal does not count against the source either.
        assert_eq!(guard.admit("c2", B, t0), Ok(()));
    }

    #[test]
    fn prune_forgets_only_counts_past_their_window() {
        let mut guard = WakeGuard::new();
        let t0 = Instant::now();
        assert_eq!(guard.admit("c1", A, t0), Ok(()));
        assert_eq!(guard.admit("c2", B, t0 + SOURCE_WINDOW), Ok(()));
        guard.prune(t0 + SOURCE_WINDOW);
        assert_eq!(guard.len(), (1, 2));
        guard.prune(t0 + COMPUTE_WINDOW + SOURCE_WINDOW);
        assert_eq!(guard.len(), (0, 0));
    }

    #[test]
    fn prune_scans_at_most_once_a_minute() {
        let mut guard = WakeGuard::new();
        let t0 = Instant::now();
        assert_eq!(guard.admit("c1", A, t0), Ok(()));
        let half = PRUNE_EVERY / 2;
        guard.prune(t0 + COMPUTE_WINDOW - half);
        assert_eq!(guard.len(), (0, 1));
        // The compute's count is past its window now, but the last scan was half a minute ago.
        guard.prune(t0 + COMPUTE_WINDOW);
        assert_eq!(guard.len(), (0, 1));
        guard.prune(t0 + COMPUTE_WINDOW + half);
        assert_eq!(guard.len(), (0, 0));
    }

    #[test]
    fn labels_name_the_limit() {
        assert_eq!(WakeRefusal::PerSource.label(), "wake_limit_source");
        assert_eq!(WakeRefusal::PerCompute.label(), "wake_limit_compute");
        assert_eq!(HoldRefusal::PerName.label(), "hold_cap_name");
        assert_eq!(HoldRefusal::PerSource.label(), "hold_cap_source");
        assert_eq!(HoldRefusal::PerCopy.label(), "hold_cap_copy");
    }

    #[test]
    fn sixteen_holds_per_source_and_a_dropped_hold_frees_its_place() {
        let holds = Holds::new();
        let mut held: Vec<Hold> = (0..HOLDS_PER_SOURCE)
            .map(|i| holds.admit(&format!("n{i}"), A))
            .collect::<Result<_, _>>()
            .unwrap_or_default();
        assert_eq!(held.len(), HOLDS_PER_SOURCE);
        assert_eq!(holds.admit("other", A).err(), Some(HoldRefusal::PerSource));
        assert!(holds.admit("other", B).is_ok());
        held.pop();
        assert!(holds.admit("other", A).is_ok());
        assert_eq!(holds.total(), HOLDS_PER_SOURCE - 1);
    }

    #[test]
    fn sixty_four_holds_per_name() {
        let holds = Holds::new();
        let held: Vec<Hold> = (0..HOLDS_PER_NAME)
            .map(|i| holds.admit("c1", source(i)))
            .collect::<Result<_, _>>()
            .unwrap_or_default();
        assert_eq!(held.len(), HOLDS_PER_NAME);
        assert_eq!(
            holds.admit("c1", source(999)).err(),
            Some(HoldRefusal::PerName)
        );
        assert!(holds.admit("c2", source(999)).is_ok());
        drop(held);
        assert_eq!(holds.total(), 0);
        assert!(holds.admit("c1", source(999)).is_ok());
    }

    #[test]
    fn ten_thousand_holds_per_copy() {
        let holds = Holds::new();
        let held: Vec<Hold> = (0..HOLDS_PER_COPY)
            .map(|i| holds.admit(&format!("n{}", i / HOLDS_PER_NAME), source(i)))
            .collect::<Result<_, _>>()
            .unwrap_or_default();
        assert_eq!(held.len(), HOLDS_PER_COPY);
        assert_eq!(holds.admit("fresh", A).err(), Some(HoldRefusal::PerCopy));
        // Clones share the counts: a place freed through one is free through the other.
        let other = holds.clone();
        drop(held);
        assert!(other.admit("fresh", A).is_ok());
    }
}
