// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The reconcile loop's driver: passes until no compute is due, then a wait for the next `LISTEN` notification on
//! [`CHANNEL`] or the policy's timer ([`Policy::timer`](crate::reconcile::Policy::timer), [`TIMER`] by default),
//! whichever comes first. The timer is the guarantee: a notification is only a hint, sent when the start path or
//! an API change commits, and a cut listener is opened again by its task while the timer goes on.
//!
//! A pass is never cancelled: shutdown is looked at between passes and during the wait, so a pass that has begun
//! finishes its writes (or loses its claim) before the loop returns.

use std::future::Future;

use jiff::Timestamp;
use krishiv_platform_store::StoreError;
use krishiv_platform_store::listen::Wakes;

use crate::backend::ComputeBackend;
use crate::claims::{CHANNEL, TIMER};
use crate::pass::{Executor, Outcome, Specs};

impl<B, S, C> Executor<'_, B, S, C>
where
    B: ComputeBackend,
    S: Specs,
    C: Fn() -> Timestamp + Send + Sync,
{
    /// Runs the loop until `shutdown` resolves: passes until one finds no compute due ([`Outcome::Idle`]) or
    /// fails, then waits for a wake-up on [`CHANNEL`] or the policy's timer
    /// ([`Policy::timer`](crate::reconcile::Policy::timer)); notifications that arrive during the passes are folded
    /// into one wake-up. `on_pass` sees every pass's outcome or error (the caller logs); after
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
        loop {
            loop {
                let r = self.run().await;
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
                () = tokio::time::sleep(self.policy.timer.unsigned_abs()) => {}
                () = wakes.notified() => {}
            }
        }
    }
}
