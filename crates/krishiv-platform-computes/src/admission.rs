// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `[admission]` of `platformd.toml`: how many starts wait in the queue ([`crate::start_queue`]) and for how long.
//! Read at start, held in memory. The slots themselves are the install's one admission row, not a setting yet.

use jiff::SignedDuration;
use serde::Deserialize;

use crate::start_queue::Bounds;

/// The longest the router holds a wake's client.
const WAKE_HOLD: SignedDuration = SignedDuration::from_secs(100);
/// How long a wake waits for a slot: the router's hold, less 30 s for the start itself.
const WAKE_QUEUE_WAIT: SignedDuration = SignedDuration::from_secs(70);
/// The longest `queue_max_wait_s` and `queue_park_s`: an hour.
const LONGEST_SECONDS: u32 = 3_600;

/// The settings; a key that is not set has its default. A key it does not know is refused, so a misspelt bound is never
/// silently the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Admission {
    /// Waiting and parked starts in the install.
    pub queue_max: u32,
    /// The same for one organization; not set: no bound of its own (an open install has one organization, whose bound
    /// would keep the install's from being reached).
    pub queue_max_per_org: Option<u32>,
    /// The same for one workspace.
    pub queue_max_per_workspace: u32,
    /// How long a `:start` and a scheduled start wait for a slot, in seconds. A wake's wait follows from the router's
    /// hold and a statement's from its resubmit window.
    pub queue_max_wait_s: u32,
    /// How long a wake's entry keeps its place for the client's retry after the router's hold has ended, in seconds.
    pub queue_park_s: u32,
}

impl Default for Admission {
    fn default() -> Self {
        Self {
            queue_max: 256,
            queue_max_per_org: None,
            queue_max_per_workspace: 32,
            queue_max_wait_s: 300,
            queue_park_s: 60,
        }
    }
}

/// A value out of its range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{key} is {value}; it must be from {min} to {max}")]
pub struct OutOfRange {
    /// The key.
    pub key: &'static str,
    /// Its value.
    pub value: u32,
    /// The smallest.
    pub min: u32,
    /// The largest.
    pub max: u32,
}

impl Admission {
    /// Checks every value's range.
    ///
    /// # Errors
    /// [`OutOfRange`], the first one.
    pub fn check(&self) -> Result<(), OutOfRange> {
        // The database counts in `integer`.
        let most = i32::MAX.unsigned_abs();
        for (key, value, min, max) in [
            ("queue_max", self.queue_max, 1, most),
            (
                "queue_max_per_org",
                self.queue_max_per_org.unwrap_or(most),
                1,
                most,
            ),
            (
                "queue_max_per_workspace",
                self.queue_max_per_workspace,
                1,
                most,
            ),
            (
                "queue_max_wait_s",
                self.queue_max_wait_s,
                1,
                LONGEST_SECONDS,
            ),
            ("queue_park_s", self.queue_park_s, 0, LONGEST_SECONDS),
        ] {
            if !(min..=max).contains(&value) {
                return Err(OutOfRange {
                    key,
                    value,
                    min,
                    max,
                });
            }
        }
        Ok(())
    }

    /// The queue's bounds.
    #[must_use]
    pub fn bounds(&self) -> Bounds {
        let count = |n| i32::try_from(n).unwrap_or(i32::MAX);
        Bounds {
            install: count(self.queue_max),
            organization: self.queue_max_per_org.map(count),
            workspace: count(self.queue_max_per_workspace),
        }
    }

    /// How long a `:start` and a scheduled start wait for a slot.
    #[must_use]
    pub fn queue_wait(&self) -> SignedDuration {
        SignedDuration::from_secs(i64::from(self.queue_max_wait_s))
    }

    /// How long a wake waits for one.
    #[must_use]
    pub const fn wake_wait(&self) -> SignedDuration {
        WAKE_QUEUE_WAIT
    }

    /// How long after a wake its entry keeps its place.
    #[must_use]
    pub fn wake_park(&self) -> SignedDuration {
        WAKE_HOLD.saturating_add(SignedDuration::from_secs(i64::from(self.queue_park_s)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn the_defaults_are_the_notes() -> TestResult {
        let none: Admission = toml::from_str("")?;
        assert_eq!(none, Admission::default());
        none.check()?;
        assert_eq!(
            none.bounds(),
            Bounds {
                install: 256,
                organization: None,
                workspace: 32
            }
        );
        assert_eq!(none.queue_wait(), SignedDuration::from_mins(5));
        assert_eq!(none.wake_wait(), SignedDuration::from_secs(70));
        assert_eq!(none.wake_park(), SignedDuration::from_secs(160));
        Ok(())
    }

    #[test]
    fn a_set_key_leaves_the_others_at_their_defaults() -> TestResult {
        let set: Admission =
            toml::from_str("queue_max_per_org = 128\nqueue_max_wait_s = 20\nqueue_park_s = 0")?;
        set.check()?;
        assert_eq!(set.bounds().organization, Some(128));
        assert_eq!(set.bounds().install, 256);
        assert_eq!(set.queue_wait(), SignedDuration::from_secs(20));
        assert_eq!(set.wake_park(), WAKE_HOLD);
        assert!(toml::from_str::<Admission>("queue_maximum = 3").is_err());
        Ok(())
    }

    #[test]
    fn a_value_out_of_range_is_refused_by_name() -> TestResult {
        for (text, key) in [
            ("queue_max = 0", "queue_max"),
            ("queue_max = 2147483648", "queue_max"),
            ("queue_max_per_org = 0", "queue_max_per_org"),
            ("queue_max_per_workspace = 0", "queue_max_per_workspace"),
            ("queue_max_wait_s = 0", "queue_max_wait_s"),
            ("queue_max_wait_s = 3601", "queue_max_wait_s"),
            ("queue_park_s = 3601", "queue_park_s"),
        ] {
            let refused = toml::from_str::<Admission>(text)?.check();
            assert_eq!(refused.err().map(|e| e.key), Some(key), "{text}");
        }
        Ok(())
    }
}
