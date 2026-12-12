// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! A clock a test sets and moves (PF0-8).

use std::sync::{Mutex, PoisonError};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::clock::Clock;

/// A [`Clock`] that stands still until the test moves it.
#[derive(Debug)]
pub struct ManualClock {
    now: Mutex<Timestamp>,
}

impl ManualClock {
    /// A clock that reads `start`.
    #[must_use]
    pub fn at(start: Timestamp) -> Self {
        Self {
            now: Mutex::new(start),
        }
    }

    /// Sets the time.
    pub fn set(&self, to: Timestamp) {
        *self.now.lock().unwrap_or_else(PoisonError::into_inner) = to;
    }

    /// Moves the time by `by` (negative moves it back), saturating at the ends of `Timestamp`'s range.
    pub fn advance(&self, by: SignedDuration) {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        *now = now.saturating_add(by).unwrap_or(*now);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Timestamp {
        *self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use jiff::{SignedDuration, Timestamp};
    use krishiv_platform_store::clock::Clock;

    use super::ManualClock;

    #[test]
    fn the_clock_stands_still_until_moved() {
        let start = Timestamp::UNIX_EPOCH;
        let clock = ManualClock::at(start);
        assert_eq!(clock.now(), start);
        clock.advance(SignedDuration::from_secs(90));
        assert_eq!(clock.now().as_second(), 90);
        clock.advance(SignedDuration::from_secs(-30));
        assert_eq!(clock.now().as_second(), 60);
        clock.set(Timestamp::MAX);
        clock.advance(SignedDuration::from_secs(1));
        assert_eq!(
            clock.now(),
            Timestamp::MAX,
            "saturates at the end of the range"
        );
    }
}
