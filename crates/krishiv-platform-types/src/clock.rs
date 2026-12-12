// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The clock of decisions: whether a token has expired, whether a run is due, whether a lease is past. Every such
//! time comes from one [`Clock`], so a test can move it (`krishiv-platform-testkit`'s `ManualClock`). The stamp of
//! a row is not this clock's: it is the database's transaction time (`now()`), so the rows of one transaction
//! agree. A client's clock is never believed.

use std::fmt::Debug;

use jiff::Timestamp;

/// A source of the current time for decisions.
pub trait Clock: Debug + Send + Sync {
    /// The current time.
    fn now(&self) -> Timestamp;
}

/// The system's clock: the one every program uses outside tests.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}
