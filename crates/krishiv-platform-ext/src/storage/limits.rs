// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! How often key mode `sts` asks its STS for a key: per principal, per organization and for the whole process.
//! Every key that is not in the cache counts, those the backend cuts to sign its own URLs included; a cached one does not.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// `burst` cuts at once, then one more each `every`.
#[derive(Debug, Clone, Copy)]
struct Rate {
    every: Duration,
    burst: u32,
}

/// 600 a minute; the burst lets a folder of a hundred files be uploaded at once.
const PER_PRINCIPAL: Rate = Rate {
    every: Duration::from_millis(100),
    burst: 120,
};

/// Twenty a second.
const PER_ORG: Rate = Rate {
    every: Duration::from_millis(50),
    burst: 240,
};

/// Fifty a second.
const PER_REPLICA: Rate = Rate {
    every: Duration::from_millis(20),
    burst: 300,
};

/// A table drops the entries that are full again once it holds this many, then at twice what was left.
const SWEEP_AT: usize = 1_024;

impl Rate {
    /// How long until one more cut fits, for a key whose whole burst is back at `full_at`.
    fn wait(self, full_at: Option<Instant>, now: Instant) -> Duration {
        let missing = full_at.map_or(Duration::ZERO, |at| at.saturating_duration_since(now));
        // With one more cut the burst may be missing at most `burst` cuts.
        (missing + self.every).saturating_sub(self.every * self.burst)
    }

    fn take(self, full_at: Option<Instant>, now: Instant) -> Instant {
        full_at.map_or(now, |at| at.max(now)) + self.every
    }
}

/// One limit's keys, each with the time at which its whole burst is back. A key that is not here has all of it.
#[derive(Debug)]
struct Table<K> {
    rate: Rate,
    full_at: HashMap<K, Instant>,
    sweep_at: usize,
}

impl<K: Eq + Hash> Table<K> {
    fn new(rate: Rate) -> Self {
        Self {
            rate,
            full_at: HashMap::new(),
            sweep_at: SWEEP_AT,
        }
    }

    fn take(&mut self, key: K, now: Instant) {
        if self.full_at.len() >= self.sweep_at {
            self.full_at.retain(|_, at| *at > now);
            self.sweep_at = SWEEP_AT.max(self.full_at.len() * 2);
        }
        let full_at = self.rate.take(self.full_at.get(&key).copied(), now);
        self.full_at.insert(key, full_at);
    }
}

#[derive(Debug)]
struct Tables {
    principals: Table<String>,
    orgs: Table<String>,
    replica: Option<Instant>,
}

/// The three limits of one backend.
#[derive(Debug)]
pub(super) struct CutLimits(Mutex<Tables>);

impl CutLimits {
    pub(super) fn new() -> Self {
        Self(Mutex::new(Tables {
            principals: Table::new(PER_PRINCIPAL),
            orgs: Table::new(PER_ORG),
            replica: None,
        }))
    }

    /// Counts one cut for `principal` in `org`, or answers how long to wait. A refused cut counts for nobody, so a
    /// principal at its limit takes nothing from the others of its organization.
    pub(super) fn take(&self, principal: &str, org: &str, now: Instant) -> Result<(), Duration> {
        let mut tables = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Tables {
            principals,
            orgs,
            replica,
        } = &mut *tables;
        let wait = principals
            .rate
            .wait(principals.full_at.get(principal).copied(), now)
            .max(orgs.rate.wait(orgs.full_at.get(org).copied(), now))
            .max(PER_REPLICA.wait(*replica, now));
        if !wait.is_zero() {
            return Err(wait);
        }
        principals.take(principal.to_owned(), now);
        orgs.take(org.to_owned(), now);
        *replica = Some(PER_REPLICA.take(*replica, now));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn taken(limits: &CutLimits, principal: &str, org: &str, now: Instant, tries: u32) -> usize {
        (0..tries)
            .filter(|_| limits.take(principal, org, now).is_ok())
            .count()
    }

    #[test]
    fn a_principal_at_its_limit_takes_nothing_from_the_others() {
        let limits = CutLimits::new();
        let now = Instant::now();
        assert_eq!(taken(&limits, "a", "o", now, 1_000), 120);
        assert_eq!(
            limits.take("a", "o", now),
            Err(Duration::from_millis(100)),
            "the wait"
        );
        // 120 of the organization's 240 are left, all of them for the second one.
        assert_eq!(taken(&limits, "b", "o", now, 1_000), 120);
        // Now the organization is at its limit, for a third one too; the replica has 60 left for another.
        assert_eq!(limits.take("c", "o", now), Err(Duration::from_millis(50)));
        assert_eq!(taken(&limits, "d", "p", now, 1_000), 60);
        assert_eq!(limits.take("e", "q", now), Err(Duration::from_millis(20)));
    }

    #[test]
    fn cuts_come_back_at_the_rate_and_never_past_the_burst() {
        let limits = CutLimits::new();
        let start = Instant::now();
        assert_eq!(taken(&limits, "a", "o", start, 1_000), 120);
        let wait = Duration::from_millis(100);
        assert!(limits.take("a", "o", start + wait / 2).is_err());
        assert_eq!(taken(&limits, "a", "o", start + wait, 10), 1);
        let second = start + wait + Duration::from_secs(1);
        assert_eq!(taken(&limits, "a", "o", second, 100), 10);
        let hour = start + Duration::from_secs(3_600);
        assert_eq!(taken(&limits, "a", "o", hour, 1_000), 120);
    }

    #[test]
    fn a_table_keeps_only_the_keys_that_are_still_counted() {
        let limits = CutLimits::new();
        let start = Instant::now();
        for n in 0..5_000_u32 {
            // Each one is full again after 100 ms; a second apart, all the earlier ones are.
            let now = start + Duration::from_secs(u64::from(n));
            assert!(limits.take(&format!("p{n}"), &format!("o{n}"), now).is_ok());
        }
        let tables = limits.0.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(tables.principals.full_at.len() <= SWEEP_AT);
        assert!(tables.orgs.full_at.len() <= SWEEP_AT);
    }
}
