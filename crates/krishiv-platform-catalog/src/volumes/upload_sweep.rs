// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The loop that aborts uploads nobody completed: every [`PERIOD`] it runs [`abort_stale`] in
//! each workspace that has an upload open past its handle's 24 hours, so the store drops the parts.
//!
//! **Not a piece of the store's housekeeping loop**: that one runs a piece inside a fenced transaction, and an abort
//! is a store call, which no transaction may hold open. Like the copy loop ([`super::copy_loop`]) it holds the queue's
//! lease on [`TASK`], renewed in short transactions, so one worker of the install runs it at a time. A worker that lost
//! its lease stops; an abort made twice is harmless, as the handle ends once.
//!
//! An upload whose abort fails keeps its open handle and is tried again in the next pass. A pass takes the oldest
//! [`BATCH`] of a workspace.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::SignedDuration;
use krishiv_platform_ext::storage::StorageBackend;
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::{Store, StoreError};
use uuid::Uuid;

use super::sweep_lease::SweepLease;
use super::uploads::{Swept, UploadError, abort_stale};

/// The loop's row in `queue_tasks`.
pub const TASK: &str = "catalog.upload_sweep";

/// How long after a finished pass the next one is due.
pub const PERIOD: SignedDuration = SignedDuration::from_mins(10);

/// The most uploads of one workspace a pass aborts.
pub const BATCH: i64 = 1_000;

/// The support id of the key cuts this loop asks for: no request stands behind them.
const SUPPORT_ID: &str = "upload-sweep";

/// A workspace whose uploads were not all aborted; the next pass tries them again.
#[derive(Debug)]
pub struct Unswept {
    /// Its organization.
    pub org_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// How many aborts the store refused; 0 when `error` stopped the workspace's sweep.
    pub failed: u64,
    /// What stopped the workspace's sweep.
    pub error: Option<UploadError>,
}

/// What one pass did.
#[derive(Debug, Default)]
pub struct SweepPass {
    /// Nothing was due, or another worker holds the lease: nothing was run.
    pub standby: bool,
    /// The lease went to another worker during the pass, which stopped there.
    pub lost: bool,
    /// Uploads aborted.
    pub aborted: u64,
    /// The workspaces with uploads left.
    pub unswept: Vec<Unswept>,
}

/// The upload sweep of one process.
pub struct UploadSweep<B> {
    store: Store,
    backend: Arc<B>,
    lease: SweepLease,
    tick: Duration,
}

impl<B> fmt::Debug for UploadSweep<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UploadSweep")
            .field("holder", &self.lease.holder)
            .field("lease", &self.lease.lease)
            .field("tick", &self.tick)
            .finish_non_exhaustive()
    }
}

impl<B: StorageBackend> UploadSweep<B> {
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

    /// Sets the lease and the tick (tests shorten them). The lease is renewed once a third of it has passed.
    #[must_use]
    pub const fn with_timing(mut self, lease: SignedDuration, tick: Duration) -> Self {
        self.lease.lease = lease;
        self.tick = tick;
        self
    }

    /// Makes the loop's queue row if it is missing. Call it once, before the first pass.
    ///
    /// # Errors
    /// The database.
    pub async fn start(&self) -> Result<(), StoreError> {
        self.lease.register().await
    }

    /// When a pass is due, sweeps every workspace that has a stale upload, one after the other.
    ///
    /// # Errors
    /// The database; a workspace's failure is in the pass instead.
    pub async fn pass(&self) -> Result<SweepPass, StoreError> {
        let mut pass = SweepPass::default();
        let Some((mut tx, claim)) = self.lease.claim().await? else {
            pass.standby = true;
            return Ok(pass);
        };
        let workspaces: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT DISTINCT org_id, workspace_id FROM file_write_handles \
             WHERE state = 'open' AND upload_id IS NOT NULL AND expires_at < clock_timestamp() \
             ORDER BY org_id, workspace_id",
        )
        .fetch_all(&mut *tx)
        .await?;
        let mut held = self.lease.held(tx, claim).await?;
        for (org_id, workspace_id) in workspaces {
            let sweep = abort_stale(
                &self.store,
                org_id,
                workspace_id,
                self.backend.as_ref(),
                SUPPORT_ID,
                BATCH,
            );
            let Some(swept) = held.during(sweep).await? else {
                pass.lost = true;
                return Ok(pass);
            };
            let (Swept { aborted, failed }, error) = match swept {
                Ok(swept) => (swept, None),
                Err(e) => (Swept::default(), Some(e)),
            };
            pass.aborted += aborted;
            if failed > 0 || error.is_some() {
                pass.unswept.push(Unswept {
                    org_id,
                    workspace_id,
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
        F: FnMut(Result<SweepPass, StoreError>),
    {
        loop {
            on_pass(self.pass().await);
            tokio::time::sleep(self.tick).await;
        }
    }
}
