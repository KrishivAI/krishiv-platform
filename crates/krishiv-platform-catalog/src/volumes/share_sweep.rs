// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The loop behind shared results ([`crate::result_shares`]): every [`PERIOD`], under a queue lease on [`TASK`] (like
//! [`super::staging_sweep`]), it closes what no request will close any more and removes the files of what is closed.
//!
//! First the rows, in the claim's transaction: a copy older than [`COPY_KEPT`] has failed (its process is gone, or it
//! would have written its own end), a share past its end has ended, and a row goes [`ENDED_KEPT`] after its end once
//! its files are gone. Then the files, volume by volume: the folders under `shares/` are listed **before** the rows
//! are read, and a share's row is always committed before its first file, so a folder without a row belongs to no
//! share (a restore took the row back). Such a folder goes, and so does one whose share is over, also when it was
//! removed before: a copy that was cut off may have had one last write in flight.
//!
//! A read never waits for this loop: it checks the share's end itself.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_ext::storage::{Prefix, StorageBackend, StorageError};
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::result_shares::EndReason;
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use krishiv_platform_types::{PlatformId, ResultShareId};
use uuid::Uuid;

use super::hidden::WORKSPACE_SCHEMA;
use super::sweep_lease::SweepLease;
use crate::result_shares::create::VOLUME;

/// The loop's row in `queue_tasks`.
pub const TASK: &str = "catalog.share_sweep";

/// How long after a finished pass the next one is due.
pub const PERIOD: SignedDuration = SignedDuration::from_mins(5);

/// How old a share may be and still be copying. Twice [`crate::result_shares::COPY_LIMIT`], so a copy that still runs
/// writes its own end first.
pub const COPY_KEPT: SignedDuration = SignedDuration::from_mins(10);

/// How long the row of a share that is over stays, for the sharer's list and the audit log's ids.
pub const ENDED_KEPT: SignedDuration = SignedDuration::from_hours(90 * 24);

/// The most rows of each kind a pass closes or deletes; the rest wait for the next pass.
pub const BATCH: i64 = 1_000;

/// The `end_reason` of a copy this loop gave up on.
const INTERRUPTED: &str = "interrupted";

/// Why a volume's shares were not swept.
#[derive(Debug, thiserror::Error)]
pub enum ShareSweepError {
    /// The database.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The storage.
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl From<sqlx::Error> for ShareSweepError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(error.into())
    }
}

/// A volume with folders left that should have gone; the next pass tries it again.
#[derive(Debug)]
pub struct UnsweptShares {
    /// Its organization.
    pub org_id: Uuid,
    /// Its workspace.
    pub workspace_id: Uuid,
    /// The volume.
    pub volume_id: Uuid,
    /// How many folders were not removed; 0 when `error` stopped the volume's sweep.
    pub failed: u64,
    /// What stopped the volume's sweep, or the first folder's error.
    pub error: Option<ShareSweepError>,
}

/// What one pass did.
#[derive(Debug, Default)]
pub struct SharePass {
    /// Nothing was due, or another worker holds the lease: nothing was run.
    pub standby: bool,
    /// The lease went to another worker during the pass, which stopped there.
    pub lost: bool,
    /// Copies that failed because they ran too long.
    pub interrupted: u64,
    /// Shares that ended because their time was over.
    pub expired: u64,
    /// Rows deleted.
    pub deleted: u64,
    /// Folders removed.
    pub removed: u64,
    /// The volumes with folders left that should have gone.
    pub unswept: Vec<UnsweptShares>,
}

/// The sweep of one process.
pub struct ShareSweep<B> {
    store: Store,
    clock: Arc<dyn Clock>,
    backend: Arc<B>,
    lease: SweepLease,
    tick: Duration,
}

impl<B> fmt::Debug for ShareSweep<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShareSweep")
            .field("holder", &self.lease.holder)
            .field("lease", &self.lease.lease)
            .field("tick", &self.tick)
            .finish_non_exhaustive()
    }
}

impl<B: StorageBackend> ShareSweep<B> {
    /// The default lease.
    pub const LEASE: SignedDuration = SignedDuration::from_secs(30);
    /// The default tick: how often the loop asks whether a pass is due.
    pub const TICK: Duration = Duration::from_mins(1);

    /// A sweep over `backend`; `holder` names this worker in the lease (a fresh id per process run).
    #[must_use]
    pub fn new(store: Store, clock: Arc<dyn Clock>, backend: Arc<B>, holder: Uuid) -> Self {
        let lease = SweepLease::new(
            store.clone(),
            Arc::clone(&clock),
            TASK,
            PERIOD,
            holder,
            Self::LEASE,
        );
        Self {
            store,
            clock,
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

    /// When a pass is due, closes the rows and then removes the files of every workspace's shares.
    ///
    /// # Errors
    /// The database; a volume's failure is in the pass instead.
    pub async fn pass(&self) -> Result<SharePass, StoreError> {
        let mut pass = SharePass::default();
        let Some((mut tx, claim)) = self.lease.claim().await? else {
            pass.standby = true;
            return Ok(pass);
        };
        close_rows(&mut tx, self.clock.now(), &mut pass).await?;
        let volumes: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "SELECT v.org_id, v.workspace_id, v.object_id FROM volumes v JOIN objects o \
             ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
             WHERE o.name = $1 AND v.kind <> 'external' AND o.deleted_at IS NULL \
             ORDER BY v.org_id, v.workspace_id, v.object_id",
        )
        .bind(VOLUME)
        .fetch_all(&mut *tx)
        .await?;
        let mut held = self.lease.held(tx, claim).await?;
        for (org_id, workspace_id, volume_id) in volumes {
            let sweep = self.remove_files(org_id, workspace_id, volume_id);
            let Some(swept) = held.during(sweep).await? else {
                pass.lost = true;
                return Ok(pass);
            };
            let (removed, failed, error) = swept.unwrap_or_else(|e| (0, 0, Some(e)));
            pass.removed += removed;
            if failed > 0 || error.is_some() {
                pass.unswept.push(UnsweptShares {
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
        F: FnMut(Result<SharePass, StoreError>),
    {
        loop {
            on_pass(self.pass().await);
            tokio::time::sleep(self.tick).await;
        }
    }

    /// Removes the folders of one volume that belong to no live share, if it is the workspace's share volume; how
    /// many went, how many did not, and the first error of those.
    async fn remove_files(
        &self,
        org_id: Uuid,
        workspace_id: Uuid,
        volume_id: Uuid,
    ) -> Result<(u64, u64, Option<ShareSweepError>), ShareSweepError> {
        let mut tx = self.store.workspace(org_id, workspace_id).await?;
        let location: Option<String> = sqlx::query_scalar(
            "SELECT v.location FROM volumes v \
             JOIN objects o ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
             JOIN schemas s ON (s.org_id, s.workspace_id, s.id) = (o.org_id, o.workspace_id, o.schema_id) \
             JOIN catalogs c ON (c.org_id, c.workspace_id, c.id) = (s.org_id, s.workspace_id, s.catalog_id) \
             WHERE v.object_id = $1 AND o.name = $2 AND o.deleted_at IS NULL AND s.name = $3 AND c.kind = 'system'",
        )
        .bind(volume_id)
        .bind(VOLUME)
        .bind(WORKSPACE_SCHEMA)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some(location) = location.filter(|l| !l.trim_end_matches('/').is_empty()) else {
            return Ok((0, 0, None));
        };
        let folder = format!("{}/shares/", location.trim_end_matches('/'));
        let folders: BTreeSet<Uuid> = self
            .backend
            .list(&Prefix::folder(&folder)?)
            .await?
            .iter()
            .filter_map(|entry| share_of(entry.key.strip_prefix(&folder)?))
            .collect();

        let mut tx = self.store.workspace(org_id, workspace_id).await?;
        let rows: Vec<(Uuid, bool, bool)> = sqlx::query_as(
            "SELECT id, ended_at IS NOT NULL, files_removed_at IS NOT NULL FROM result_shares \
             WHERE id = ANY($1) OR (ended_at IS NOT NULL AND files_removed_at IS NULL)",
        )
        .bind(folders.iter().copied().collect::<Vec<_>>())
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;

        let live: BTreeSet<Uuid> = rows.iter().filter(|r| !r.1).map(|r| r.0).collect();
        let (mut removed, mut failed, mut error) = (0, 0, None);
        let mut left = BTreeSet::new();
        for share in folders.difference(&live) {
            let gone =
                match Prefix::folder(&format!("{folder}{}/", ResultShareId::from_uuid(*share))) {
                    Ok(prefix) => self.backend.remove_share(&prefix).await,
                    Err(e) => Err(e),
                };
            match gone {
                Ok(()) => removed += 1,
                Err(e) => {
                    failed += 1;
                    left.insert(*share);
                    error.get_or_insert(ShareSweepError::Storage(e));
                }
            }
        }
        let marked: Vec<Uuid> = rows
            .iter()
            .filter(|(id, over, marked)| *over && !*marked && !left.contains(id))
            .map(|r| r.0)
            .collect();
        if !marked.is_empty() {
            let mut tx = self.store.workspace(org_id, workspace_id).await?;
            sqlx::query(
                "UPDATE result_shares SET files_removed_at = to_timestamp($2::bigint / 1000000.0) \
                 WHERE id = ANY($1) AND ended_at IS NOT NULL AND files_removed_at IS NULL",
            )
            .bind(&marked)
            .bind(self.clock.now().as_microsecond())
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        Ok((removed, failed, error))
    }
}

/// The share whose folder an object is in, from its path under `shares/`; `None` for anything else, which is left.
fn share_of(path: &str) -> Option<Uuid> {
    let (share, _) = path.split_once('/')?;
    share.parse::<ResultShareId>().ok().map(|id| id.as_uuid())
}

/// Closes and deletes the rows that are due, workspace by workspace.
async fn close_rows(
    tx: &mut CrossOrgTx,
    now: Timestamp,
    pass: &mut SharePass,
) -> Result<(), StoreError> {
    const HOLD: &str = "SELECT set_config('krishiv.org_id', $1, true), \
         set_config('krishiv.workspace_id', $2, true)";
    // `SKIP LOCKED`: a request that ends the same shares holds their rows in its own order. What it holds is over
    // when it commits, so nothing is lost by passing over it.
    const CLOSE: &str = "UPDATE result_shares SET state = $3, end_reason = $4, \
         ended_at = to_timestamp($5::bigint / 1000000.0) WHERE org_id = $1 AND workspace_id = $2 AND id IN ( \
           SELECT id FROM result_shares WHERE org_id = $1 AND workspace_id = $2 AND CASE $3 \
             WHEN 'failed' THEN state = 'copying' AND created_at < to_timestamp($6::bigint / 1000000.0) \
             ELSE state = 'ready' AND ends_at <= to_timestamp($6::bigint / 1000000.0) END \
           ORDER BY id LIMIT $7 FOR UPDATE SKIP LOCKED)";
    const DELETE: &str = "DELETE FROM result_shares WHERE org_id = $1 AND workspace_id = $2 AND id IN ( \
           SELECT id FROM result_shares WHERE org_id = $1 AND workspace_id = $2 \
             AND ended_at < to_timestamp($3::bigint / 1000000.0) AND files_removed_at IS NOT NULL \
           ORDER BY id LIMIT $4 FOR UPDATE SKIP LOCKED)";
    let micros = now.as_microsecond();
    let before = |kept: SignedDuration| micros.saturating_sub(kept.as_secs() * 1_000_000);
    let (copying, ended) = (before(COPY_KEPT), before(ENDED_KEPT));
    let workspaces: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT org_id, workspace_id FROM result_shares WHERE \
           (state = 'copying' AND created_at < to_timestamp($1::bigint / 1000000.0)) \
           OR (state = 'ready' AND ends_at <= to_timestamp($2::bigint / 1000000.0)) \
           OR (ended_at < to_timestamp($3::bigint / 1000000.0) AND files_removed_at IS NOT NULL) \
         ORDER BY org_id, workspace_id",
    )
    .bind(copying)
    .bind(micros)
    .bind(ended)
    .fetch_all(&mut **tx)
    .await?;
    for (org, workspace) in workspaces {
        sqlx::query(HOLD)
            .bind(org.to_string())
            .bind(workspace.to_string())
            .execute(&mut **tx)
            .await?;
        for (state, reason, due, count) in [
            ("failed", INTERRUPTED, copying, &mut pass.interrupted),
            (
                "ended",
                EndReason::Expired.word(),
                micros,
                &mut pass.expired,
            ),
        ] {
            *count += sqlx::query(CLOSE)
                .bind(org)
                .bind(workspace)
                .bind(state)
                .bind(reason)
                .bind(micros)
                .bind(due)
                .bind(BATCH)
                .execute(&mut **tx)
                .await?
                .rows_affected();
        }
        pass.deleted += sqlx::query(DELETE)
            .bind(org)
            .bind(workspace)
            .bind(ended)
            .bind(BATCH)
            .execute(&mut **tx)
            .await?
            .rows_affected();
    }
    sqlx::query(HOLD)
        .bind("")
        .bind("")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_shares_folder_names_a_share() {
        let id = Uuid::now_v7();
        let share = ResultShareId::from_uuid(id);
        assert_eq!(share_of(&format!("{share}/page-1.json")), Some(id));
        for other in [
            format!("{share}"),
            "notes/page-1.json".to_owned(),
            String::new(),
        ] {
            assert_eq!(share_of(&other), None, "{other}");
        }
    }
}
