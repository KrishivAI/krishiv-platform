// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The retry delay for posts to records ingest while `platformd` is away: 1 s, doubling to 60 s, back to 1 s
//! after a post is accepted. It holds no clock; the run loop sleeps the delay it returns.

use std::time::Duration;

/// The first delay after a failed post.
pub const FIRST_DELAY: Duration = Duration::from_secs(1);

/// The longest delay.
pub const MAX_DELAY: Duration = Duration::from_secs(60);

/// The delay before the next try.
#[derive(Debug, Clone, Default)]
pub struct Backoff {
    failures: u32,
}

impl Backoff {
    /// A failed post: the delay before the next try.
    pub fn failed(&mut self) -> Duration {
        let delay = FIRST_DELAY
            .checked_mul(1u32 << self.failures.min(6))
            .map_or(MAX_DELAY, |d| d.min(MAX_DELAY));
        self.failures = self.failures.saturating_add(1);
        delay
    }

    /// An accepted post: the next failure starts again at [`FIRST_DELAY`].
    pub fn succeeded(&mut self) {
        self.failures = 0;
    }
}
