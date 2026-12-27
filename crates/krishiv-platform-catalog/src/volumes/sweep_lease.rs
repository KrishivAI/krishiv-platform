// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The queue lease under the volumes' sweeps ([`super::upload_sweep`], [`super::staging_sweep`]): one worker of the
//! install runs a sweep at a time, once a period.
//!
//! A sweep calls the store of objects, which no transaction may hold open, so the lease is not the housekeeping
//! loop's (a fenced transaction): it is renewed in short transactions of its own, once a third of it has passed, while
//! the sweep's work runs.

use std::sync::Arc;
use std::time::Duration;

use jiff::SignedDuration;
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::queue::{self, Claim, Fenced};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use tokio::time::{Interval, MissedTickBehavior};
use uuid::Uuid;

/// A sweep's row in `queue_tasks`, and this worker's way to claim it.
pub(super) struct SweepLease {
    store: Store,
    clock: Arc<dyn Clock>,
    task: &'static str,
    period: SignedDuration,
    pub(super) holder: Uuid,
    pub(super) lease: SignedDuration,
}

/// A lease that is held for one pass.
pub(super) struct Held<'a> {
    of: &'a SweepLease,
    claim: Claim,
    renew: Interval,
}

impl SweepLease {
    /// The lease of `task`, due once a `period`; `holder` names this worker.
    pub(super) fn new(
        store: Store,
        clock: Arc<dyn Clock>,
        task: &'static str,
        period: SignedDuration,
        holder: Uuid,
        lease: SignedDuration,
    ) -> Self {
        Self {
            store,
            clock,
            task,
            period,
            holder,
            lease,
        }
    }

    /// Makes the queue row if it is missing.
    pub(super) async fn register(&self) -> Result<(), StoreError> {
        let mut tx = self.store.cross_organization().await?;
        queue::register(&mut tx, self.task, self.period, self.clock.now()).await?;
        tx.commit().await
    }

    /// Claims the row when a pass is due, with its transaction, in which the sweep lists its work and which
    /// [`Self::held`] commits; `None` when nothing is due, another worker has the lease, or the install is held after a
    /// restore: a file no row names may belong to what was written after the backup.
    pub(super) async fn claim(&self) -> Result<Option<(CrossOrgTx, Claim)>, StoreError> {
        let mut tx = self.store.cross_organization().await?;
        if krishiv_platform_store::restore::held(&mut tx).await? {
            return Ok(None);
        }
        let names = [self.task.to_owned()];
        let now = self.clock.now();
        let claim = queue::claim(&mut tx, &names, self.holder, now, self.lease).await?;
        Ok(claim.map(|claim| (tx, claim)))
    }

    /// Commits the claim: the lease is held from here.
    pub(super) async fn held(&self, tx: CrossOrgTx, claim: Claim) -> Result<Held<'_>, StoreError> {
        tx.commit().await?;
        let third = self.lease.unsigned_abs() / 3;
        let mut renew = tokio::time::interval(third.max(Duration::from_millis(1)));
        renew.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Ok(Held {
            of: self,
            claim,
            renew,
        })
    }
}

impl Held<'_> {
    /// Runs `work` and renews the lease meanwhile; `None` when another worker took it, `work` then being dropped.
    pub(super) async fn during<T>(
        &mut self,
        work: impl Future<Output = T>,
    ) -> Result<Option<T>, StoreError> {
        let lost = async {
            loop {
                self.renew.tick().await;
                let mut tx = self.of.store.cross_organization().await?;
                let now = self.of.clock.now();
                let held = queue::fence(&mut tx, &self.claim, now, self.of.lease).await?;
                tx.commit().await?;
                if held != Fenced::Held {
                    return Ok::<_, StoreError>(());
                }
            }
        };
        // Both are polled: a renewal that waits (for a connection, or for a lock the work holds) does not stop the work.
        tokio::select! {
            done = work => Ok(Some(done)),
            lost = lost => lost.map(|()| None),
        }
    }

    /// Ends the pass: the next one is due a period later. `false` when another worker has the lease.
    pub(super) async fn finish(self) -> Result<bool, StoreError> {
        let mut tx = self.of.store.cross_organization().await?;
        let held = queue::finish(&mut tx, &self.claim, self.of.clock.now()).await?;
        tx.commit().await?;
        Ok(held)
    }
}
