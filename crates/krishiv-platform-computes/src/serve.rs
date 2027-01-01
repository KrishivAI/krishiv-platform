// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The reconcile loop's driver: passes until no compute is due, then a wait for the next `LISTEN` notification on
//! [`CHANNEL`] or the policy's timer ([`Policy::timer`](crate::reconcile::Policy::timer), [`TIMER`] by default),
//! whichever comes first. The timer is the guarantee: a notification is only a hint, sent when the start path or
//! an API change commits, and a cut listener is opened again by its task while the timer goes on.
//!
//! One wait is shorter: a pass that moved a member's start on says when to look again, and the loop wakes then, so a
//! stopped compute's start does not take a timer round for each of its steps. Two loops over one store each keep
//! only the times of their own passes; the claims decide who runs one.
//!
//! A pass is never cancelled: shutdown is looked at between passes and during the wait, so a pass that has begun
//! finishes its writes (or loses its claim) before the loop returns.

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_store::StoreError;
use krishiv_platform_store::listen::Wakes;

use crate::backend::ComputeBackend;
use crate::claims::{CHANNEL, ComputeKey, TIMER};
use crate::pass::{Executor, Outcome, Specs};

/// When the computes whose start this loop moved on are to be looked at again.
#[derive(Default)]
struct Starts(HashMap<ComputeKey, Timestamp>);

impl Starts {
    /// Takes the end of a pass that began at `began`.
    fn passed(
        &mut self,
        began: Timestamp,
        pass: &Result<(Outcome, Option<Timestamp>), StoreError>,
    ) {
        match pass {
            Ok((Outcome::Done(key), Some(at))) => {
                self.0.insert(*key, *at);
            }
            Ok((Outcome::Done(key) | Outcome::Lost(key) | Outcome::Gone(key), _)) => {
                self.0.remove(key);
            }
            // One that was due and was not claimed is another loop's now.
            Ok((Outcome::Idle, _)) => self.0.retain(|_, at| *at > began),
            // The timer is the backoff from a database that fails.
            Err(_) => self.0.clear(),
        }
    }

    /// How long the loop waits at `now`: `timer`, or less when a start is to be looked at before.
    fn wait(&self, now: Timestamp, timer: Duration) -> Duration {
        self.0.values().min().map_or(timer, |at| {
            Duration::try_from(at.duration_since(now)).map_or(Duration::ZERO, |d| d.min(timer))
        })
    }
}

impl<B, S, C> Executor<'_, B, S, C>
where
    B: ComputeBackend,
    S: Specs,
    C: Fn() -> Timestamp + Send + Sync,
{
    /// Runs the loop until `shutdown` resolves: passes until one finds no compute due ([`Outcome::Idle`]) or
    /// fails, then waits for a wake-up on [`CHANNEL`] or the policy's timer
    /// ([`Policy::timer`](crate::reconcile::Policy::timer)), or less while a start is on its way; notifications that
    /// arrive during the passes are folded into one wake-up. `on_pass` sees every pass's outcome or error (the caller logs); after
    /// an error the loop waits as after `Idle`, on purpose, even when other computes are due: the wait is the
    /// backoff from a database that fails (one failed pass per wake), and the failed pass's claim lapses after
    /// its lease. Shutdown also ends the opening of the listener, which waits for a connection.
    pub async fn serve<F>(&self, shutdown: impl Future<Output = ()>, mut on_pass: F)
    where
        F: FnMut(&Result<Outcome, StoreError>),
    {
        tokio::pin!(shutdown);
        // Opening the listener waits for a connection (up to the pool's acquire timeout): shutdown ends it too.
        // The listener's reconnect retry stays on `TIMER`: it is not the loop's wait (`Policy::timer`).
        let wakes = tokio::select! {
            () = &mut shutdown => return,
            w = Wakes::start(self.store, CHANNEL, TIMER.unsigned_abs()) => w,
        };
        let mut starts = Starts::default();
        loop {
            loop {
                let began = (self.clock)();
                let pass = self.run_timed().await;
                starts.passed(began, &pass);
                let r = pass.map(|(outcome, _)| outcome);
                on_pass(&r);
                if !matches!(
                    r,
                    Ok(Outcome::Done(_) | Outcome::Lost(_) | Outcome::Gone(_))
                ) {
                    break;
                }
                tokio::select! {
                    biased;
                    () = &mut shutdown => return,
                    () = std::future::ready(()) => {}
                }
            }
            tokio::select! {
                () = &mut shutdown => return,
                () = tokio::time::sleep(starts.wait((self.clock)(), self.policy.timer.unsigned_abs())) => {}
                () = wakes.notified() => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    const TIMER: Duration = Duration::from_secs(10);

    fn at(ms: i64) -> Timestamp {
        Timestamp::from_millisecond(ms).unwrap_or_default()
    }

    fn key(n: u128) -> ComputeKey {
        ComputeKey {
            org_id: Uuid::from_u128(1),
            workspace_id: Uuid::from_u128(2),
            compute_id: Uuid::from_u128(n),
        }
    }

    #[test]
    fn the_wait_is_the_nearest_start_or_the_timer() {
        let mut s = Starts::default();
        assert_eq!(s.wait(at(0), TIMER), TIMER);
        s.passed(at(0), &Ok((Outcome::Done(key(1)), Some(at(700)))));
        s.passed(at(0), &Ok((Outcome::Done(key(2)), Some(at(300)))));
        assert_eq!(s.wait(at(0), TIMER), Duration::from_millis(300));
        assert_eq!(s.wait(at(400), TIMER), Duration::ZERO, "past due");
        // The nearer start is over: the other one is next, then the timer.
        s.passed(at(400), &Ok((Outcome::Done(key(2)), None)));
        assert_eq!(s.wait(at(400), TIMER), Duration::from_millis(300));
        s.passed(at(700), &Ok((Outcome::Lost(key(1)), None)));
        assert_eq!(s.wait(at(700), TIMER), TIMER);
        s.passed(at(0), &Ok((Outcome::Done(key(1)), Some(at(60_000)))));
        assert_eq!(s.wait(at(0), TIMER), TIMER, "never longer than the timer");
    }

    #[test]
    fn a_due_start_nobody_gives_us_and_a_failed_pass_wait_for_the_timer() {
        let mut s = Starts::default();
        s.passed(at(0), &Ok((Outcome::Done(key(1)), Some(at(100)))));
        s.passed(at(50), &Ok((Outcome::Idle, None)));
        assert_eq!(
            s.wait(at(50), TIMER),
            Duration::from_millis(50),
            "not due yet"
        );
        s.passed(at(100), &Ok((Outcome::Idle, None)));
        assert_eq!(s.wait(at(100), TIMER), TIMER, "another loop holds it");
        s.passed(at(0), &Ok((Outcome::Done(key(1)), Some(at(100)))));
        s.passed(at(100), &Err(StoreError::Refused("down".into())));
        assert_eq!(s.wait(at(100), TIMER), TIMER, "the backoff");
    }
}
