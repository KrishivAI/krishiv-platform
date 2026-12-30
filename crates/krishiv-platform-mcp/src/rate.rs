// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! How many tool calls a principal has made in a workspace in the last minute, on this replica.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The time a call counts against the limit.
const WINDOW: Duration = Duration::from_secs(60);

/// Who the calls of one window are counted for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Caller {
    pub(crate) org_id: String,
    pub(crate) workspace_id: String,
    pub(crate) principal_id: String,
}

/// The times of each caller's calls that still count, oldest first.
#[derive(Debug, Default)]
pub(crate) struct CallRate {
    calls: Mutex<HashMap<Caller, VecDeque<Instant>>>,
}

impl CallRate {
    /// Counts a call at `now`, unless `limit` calls already count.
    ///
    /// # Errors
    /// How long until the next call is counted. The refused call is not counted.
    pub(crate) fn take(&self, caller: Caller, limit: u64, now: Instant) -> Result<(), Duration> {
        let counts = |at: &Instant| now.saturating_duration_since(*at) < WINDOW;
        let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        if !calls.contains_key(&caller) {
            // A new caller is when the ones that have gone quiet are forgotten.
            calls.retain(|_, times| times.back().is_some_and(counts));
        }
        let times = calls.entry(caller).or_default();
        while times.front().is_some_and(|at| !counts(at)) {
            times.pop_front();
        }
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        // With a limit just lowered, more than one call has to age out before the next is counted.
        let oldest_in_the_way = times.len().checked_sub(limit).map(|i| times.get(i));
        match oldest_in_the_way {
            None => {
                times.push_back(now);
                Ok(())
            }
            Some(at) => Err(at.map_or(WINDOW, |at| {
                WINDOW.saturating_sub(now.saturating_duration_since(*at))
            })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caller(principal_id: &str) -> Caller {
        Caller {
            org_id: "o".into(),
            workspace_id: "w".into(),
            principal_id: principal_id.into(),
        }
    }

    #[test]
    fn no_more_than_the_limit_count_in_any_minute() {
        let rate = CallRate::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        assert_eq!(rate.take(caller("a"), 2, at(0)), Ok(()));
        assert_eq!(rate.take(caller("a"), 2, at(10)), Ok(()));
        assert_eq!(
            rate.take(caller("a"), 2, at(20)),
            Err(Duration::from_secs(40))
        );
        // Another principal has a window of its own.
        assert_eq!(rate.take(caller("b"), 2, at(20)), Ok(()));
        // The refused call was not counted: the first one leaving frees one place.
        assert_eq!(rate.take(caller("a"), 2, at(60)), Ok(()));
        assert_eq!(
            rate.take(caller("a"), 2, at(60)),
            Err(Duration::from_secs(10))
        );
        // Lowered to 1, both counted calls have to leave.
        assert_eq!(
            rate.take(caller("a"), 1, at(60)),
            Err(Duration::from_secs(60))
        );
        assert_eq!(rate.take(caller("a"), 1, at(120)), Ok(()));
    }

    #[test]
    fn a_caller_gone_quiet_is_forgotten() {
        let rate = CallRate::default();
        let start = Instant::now();
        assert_eq!(rate.take(caller("a"), 1, start), Ok(()));
        assert_eq!(rate.take(caller("b"), 1, start + WINDOW), Ok(()));
        let calls = rate.calls.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(calls.keys().collect::<Vec<_>>(), [&caller("b")]);
    }
}
