// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The loop that clears the volumes' `.staging/` folders: every [`PERIOD`] it
//! runs [`staging::sweep`] on each live volume of the install's own storage, one after the other, under a queue lease
//! on [`TASK`] (like [`super::upload_sweep`]).
//!
//! It asks every volume, not only those with handles: a handle's row goes 7 days after its end, so a volume with
//! objects left may have none. That is one listing a volume a pass, hence the long period; an object stays a day after
//! its handle ended anyway. An external volume is left out: its location is not in this store.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::SignedDuration;
use krishiv_platform_ext::storage::StorageBackend;
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::{Store, StoreError};
use uuid::Uuid;

use super::staging::{self, StagingError, StagingSwept};
use super::sweep_lease::SweepLease;

/// The loop's row in `queue_tasks`.
pub const TASK: &str = "catalog.staging_sweep";

/// How long after a finished pass the next one is due.
pub const PERIOD: SignedDuration = SignedDuration::from_hours(6);

/// The most objects of one volume a pass deletes; the rest wait for the next pass.
pub const BATCH: u64 = 1_000;

/// A volume whose staging folder was not cleared; the next pass tries it again.
#[derive(Debug)]
pub struct UnsweptVolume {
    /// Its organization.
    pub org_id: Uuid,
    /// Its workspace.
    pub workspace_id: Uuid,
    /// The volume.
    pub volume_id: Uuid,
    /// How many deletes the store refused; 0 when `error` stopped the volume's sweep.
    pub failed: u64,
    /// What stopped the volume's sweep.
    pub error: Option<StagingError>,
}

/// What one pass did.
#[derive(Debug, Default)]
pub struct StagingPass {
    /// Nothing was due, or another worker holds the lease: nothing was run.
    pub standby: bool,
    /// The lease went to another worker during the pass, which stopped there.
    pub lost: bool,
    /// Objects deleted.
    pub removed: u64,
    /// The volumes with objects left that should have gone.
    pub unswept: Vec<UnsweptVolume>,
}

/// The staging sweep of one process.
pub struct StagingSweep<B> {
    store: Store,
    backend: Arc<B>,
    lease: SweepLease,
    tick: Duration,
}

impl<B> fmt::Debug for StagingSweep<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StagingSweep")
            .field("holder", &self.lease.holder)
            .field("lease", &self.lease.lease)
            .field("tick", &self.tick)
            .finish_non_exhaustive()
    }
}

impl<B: StorageBackend> StagingSweep<B> {
    /// The default lease.
    pub const LEASE: SignedDuration = SignedDuration::from_secs(30);
    /// The default tick: how often the loop asks whether a pass is due.
    pub const TICK: Duration = Duration::from_mins(1);

    /// A sweep over `backend`; `holder` names this worker in the lease (a fresh id per process run).
    #[must_use]
    pub fn new(store: Store, clock: Arc<dyn Clock>, backend: Arc<B>, holder: Uuid) -> Self {
        let lease = SweepLease::new(store.clone(), clock, TASK, PERIOD, holder, Self::LEASE);
        Self {
            store,
            backend,
            lease,
            tick: Self::TICK,
        }
    }

    /// Makes the loop's queue row if it is missing. Call it once, before the first pass.
    ///
    /// # Errors
    /// The database.
    pub async fn start(&self) -> Result<(), StoreError> {
        self.lease.register().await
    }

    /// When a pass is due, sweeps the staging folder of every live volume, one after the other.
    ///
    /// # Errors
    /// The database; a volume's failure is in the pass instead.
    pub async fn pass(&self) -> Result<StagingPass, StoreError> {
        let mut pass = StagingPass::default();
        let Some((mut tx, claim)) = self.lease.claim().await? else {
            pass.standby = true;
            return Ok(pass);
        };
        let volumes: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "SELECT v.org_id, v.workspace_id, v.object_id FROM volumes v JOIN objects o \
             ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
             WHERE v.kind <> 'external' AND o.deleted_at IS NULL \
             ORDER BY v.org_id, v.workspace_id, v.object_id",
        )
        .fetch_all(&mut *tx)
        .await?;
        let mut held = self.lease.held(tx, claim).await?;
        for (org_id, workspace_id, volume_id) in volumes {
            let backend = self.backend.as_ref();
            let sweep =
                staging::sweep(&self.store, org_id, workspace_id, volume_id, backend, BATCH);
            let Some(swept) = held.during(sweep).await? else {
                pass.lost = true;
                return Ok(pass);
            };
            let (
                StagingSwept {
                    removed, failed, ..
                },
                error,
            ) = match swept {
                Ok(swept) => (swept, None),
                Err(e) => (StagingSwept::default(), Some(e)),
            };
            pass.removed += removed;
            if failed > 0 || error.is_some() {
                pass.unswept.push(UnsweptVolume {
                    org_id,
                    workspace_id,
                    volume_id,
                    failed,
                    error,
                });
            }
        }
        pass.lost = !held.finish().await?;
        Ok(pass)
    }

    /// Runs passes until it is dropped: one at once, then one each tick that finds a pass due. Dropped during a pass it
    /// stops where it is; the lease lapses and the next pass goes on. `on_pass` sees every pass or its error (the
    /// caller logs).
    pub async fn run<F>(&self, mut on_pass: F)
    where
        F: FnMut(Result<StagingPass, StoreError>),
    {
        loop {
            on_pass(self.pass().await);
            tokio::time::sleep(self.tick).await;
        }
    }
}
