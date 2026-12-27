// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The version trim: once a day it removes, from every versioned volume, the
//! versions past the volume's retention, and then the deleted files that have no version left.
//!
//! - A version in `.versions/` is removed when it is not among the file's newest `versions_keep`, by recorded time,
//!   or was replaced more than `versions_keep_days` ago: when the next version of the file was recorded, pending or not.
//!   A rename or move replaces nothing. A version with no such row after it counts from its own record.
//! - A live file's head is never removed. A deleted file's head stays 30 days from the delete.
//! - The object goes first, then the row, so a pass that stops between them is done again by the next. A row whose
//!   version the bucket may still list is not removed here: it gives up its `.versions/` key and stays decided, so
//!   the keeper does not take the listed version for an outside write. The keeper removes it once it is unlisted.
//!
//! - The Git module's held versions are skipped, and a deleted file with one is kept. A process with no
//!   Git module passes none; [`VersionTrim::with_git`] gives the loop one.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::git::{GitFilesError, GitOperations};
use krishiv_platform_ext::storage::{Prefix, StorageBackend};
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::{Store, StoreError};
use uuid::Uuid;

use super::sweep_lease::SweepLease;
use super::versions::{head, held};

/// The loop's row in `queue_tasks`.
pub const TASK: &str = "catalog.version_trim";

/// How long after a finished pass the next one is due.
pub const PERIOD: SignedDuration = SignedDuration::from_hours(24);

/// The versions of the volume `$1` to remove at the time `$2`: id, `.versions/` key, whether the bucket gave the
/// version an id, and the file and number a held version is named by.
const REMOVABLE: &str = concat!(
    "SELECT r.id, r.versions_key, r.store_version_id IS NOT NULL, r.file_id, r.version_seq \
     FROM (SELECT n.id, n.file_id, n.version_seq, n.versions_key, n.store_version_id, n.state, n.created_at, f.deleted_at, \
                  coalesce(min(n.created_at) FILTER (WHERE n.kind <> 'rename') \
                               OVER (PARTITION BY n.file_id ORDER BY n.created_at, n.id \
                                     ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING), \
                           n.created_at) AS replaced_at, \
                  v.versions_keep, v.versions_keep_days, \
                  coalesce(",
    held!(),
    ", false) AS held, ",
    head!(),
    " AS head, \
                  row_number() OVER (PARTITION BY n.file_id, coalesce(",
    held!(),
    ", false) ORDER BY n.created_at DESC, n.id DESC) AS rank \
           FROM file_versions n \
           JOIN volume_files f ON (f.org_id, f.workspace_id, f.id) = (n.org_id, n.workspace_id, n.file_id) \
           JOIN volumes v ON (v.org_id, v.workspace_id, v.object_id) = (f.org_id, f.workspace_id, f.volume_id) \
           WHERE f.volume_id = $1) r \
     WHERE r.versions_key IS NOT NULL AND r.state <> 'pending' \
       AND ((r.held AND r.rank > r.versions_keep) \
            OR r.replaced_at <= $2::timestamptz - make_interval(hours => 24 * r.versions_keep_days)) \
       AND NOT (r.head AND (r.deleted_at IS NULL OR r.deleted_at > $2::timestamptz - interval '720 hours')) \
       AND NOT EXISTS (SELECT 1 FROM volume_files g WHERE g.head_object = r.versions_key) \
     ORDER BY r.id"
);

/// The deleted files of the volume `$1` that nothing needs at the time `$2`, but for those in `$3`, which have a held
/// version. Their ended handles go with them.
const REMOVE_FILES: &str = "DELETE FROM volume_files f \
     WHERE f.volume_id = $1 AND f.delete_done AND f.deleted_at <= $2::timestamptz - interval '720 hours' \
       AND f.id <> ALL($3) \
       AND NOT EXISTS (SELECT 1 FROM file_versions n \
                       WHERE (n.org_id, n.workspace_id, n.file_id) = (f.org_id, f.workspace_id, f.id) \
                         AND (n.state = 'pending' OR n.versions_key IS NOT NULL \
                              OR n.store_version_id IS NOT NULL)) \
       AND NOT EXISTS (SELECT 1 FROM file_write_handles h \
                       WHERE (h.org_id, h.workspace_id, h.file_id) = (f.org_id, f.workspace_id, f.id) \
                         AND h.state = 'open')";

/// Why a volume's trim stopped.
#[derive(Debug, thiserror::Error)]
pub enum TrimError {
    /// The database could not be opened.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    /// The Git module could not say which versions it holds.
    #[error(transparent)]
    Git(#[from] GitFilesError),
}

/// What one trim of a volume did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Trimmed {
    /// Versions removed from `.versions/`.
    pub versions: u64,
    /// Deleted files removed with their last version.
    pub files: u64,
    /// Versions whose object the store would not delete; the next pass tries them again.
    pub failed: u64,
}

/// Trims one volume at the time `now`. A volume that is gone, keeps no versions or is external does nothing.
///
/// # Errors
/// [`TrimError`]: the database.
pub async fn trim<B: StorageBackend>(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    volume_id: Uuid,
    backend: &B,
    git: Option<&dyn GitOperations>,
    now: Timestamp,
) -> Result<Trimmed, TrimError> {
    let now = now.to_string();
    let mut trimmed = Trimmed::default();
    let mut tx = store.workspace(org_id, workspace_id).await?;
    let live: Option<Uuid> = sqlx::query_scalar(
        "SELECT v.object_id FROM volumes v JOIN objects o \
         ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
         WHERE v.object_id = $1 AND v.versions AND v.kind <> 'external' AND o.deleted_at IS NULL",
    )
    .bind(volume_id)
    .fetch_optional(&mut *tx)
    .await?;
    if live.is_none() {
        tx.commit().await?;
        return Ok(trimmed);
    }
    let kept = match git {
        Some(git) => git.held_versions(&mut tx, volume_id).await?,
        None => Vec::new(),
    };
    let kept_files: Vec<Uuid> = kept.iter().map(|version| version.file_id).collect();
    let removable: Vec<(Uuid, String, bool, Uuid, Option<i64>)> = sqlx::query_as(REMOVABLE)
        .bind(volume_id)
        .bind(&now)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    for (id, key, listed, file_id, version_seq) in removable {
        if kept
            .iter()
            .any(|held| held.file_id == file_id && Some(held.version_seq) == version_seq)
        {
            continue;
        }
        let deleted = async { backend.delete(&Prefix::key(&key)?).await }.await;
        if deleted.is_err() {
            trimmed.failed += 1;
            continue;
        }
        let statement = if listed {
            "UPDATE file_versions SET versions_key = NULL, \
                    keeper_decided_at = COALESCE(keeper_decided_at, clock_timestamp()), \
                    keeper_seen_at = COALESCE(keeper_seen_at, clock_timestamp()), \
                    updated_at = clock_timestamp(), version = version + 1 \
             WHERE id = $1 AND versions_key = $2"
        } else {
            "DELETE FROM file_versions WHERE id = $1 AND versions_key = $2"
        };
        let mut tx = store.workspace(org_id, workspace_id).await?;
        trimmed.versions += sqlx::query(statement)
            .bind(id)
            .bind(&key)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
    }
    let mut tx = store.workspace(org_id, workspace_id).await?;
    trimmed.files = sqlx::query(REMOVE_FILES)
        .bind(volume_id)
        .bind(&now)
        .bind(&kept_files)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    tx.commit().await?;
    Ok(trimmed)
}

/// A volume whose trim did not finish, or had deletes refused; the next pass tries it again.
#[derive(Debug)]
pub struct UntrimmedVolume {
    /// Its organization.
    pub org_id: Uuid,
    /// Its workspace.
    pub workspace_id: Uuid,
    /// The volume.
    pub volume_id: Uuid,
    /// How many deletes the store refused; 0 when `error` stopped the volume's trim.
    pub failed: u64,
    /// What stopped the volume's trim.
    pub error: Option<TrimError>,
}

/// What one pass did.
#[derive(Debug, Default)]
pub struct TrimPass {
    /// Nothing was due, or another worker holds the lease: nothing was run.
    pub standby: bool,
    /// The lease went to another worker during the pass, which stopped there.
    pub lost: bool,
    /// The totals over the volumes.
    pub trimmed: Trimmed,
    /// The volumes to try again.
    pub untrimmed: Vec<UntrimmedVolume>,
}

/// The version trim of one process.
pub struct VersionTrim<B> {
    store: Store,
    clock: Arc<dyn Clock>,
    backend: Arc<B>,
    git: Option<Arc<dyn GitOperations>>,
    lease: SweepLease,
    tick: Duration,
}

impl<B> fmt::Debug for VersionTrim<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VersionTrim")
            .field("holder", &self.lease.holder)
            .field("lease", &self.lease.lease)
            .field("tick", &self.tick)
            .finish_non_exhaustive()
    }
}

impl<B: StorageBackend> VersionTrim<B> {
    /// The default lease.
    pub const LEASE: SignedDuration = SignedDuration::from_secs(30);
    /// The default tick: how often the loop asks whether a pass is due.
    pub const TICK: Duration = Duration::from_mins(1);

    /// A trim over `backend`; `holder` names this worker in the lease (a fresh id per process run).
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
            git: None,
            lease,
            tick: Self::TICK,
        }
    }

    /// Skips the versions `git` holds.
    #[must_use]
    pub fn with_git(mut self, git: Arc<dyn GitOperations>) -> Self {
        self.git = Some(git);
        self
    }

    /// Makes the loop's queue row if it is missing. Call it once, before the first pass.
    ///
    /// # Errors
    /// The database.
    pub async fn start(&self) -> Result<(), StoreError> {
        self.lease.register().await
    }

    /// When a pass is due, trims every live versioned volume, one after the other.
    ///
    /// # Errors
    /// The database; a volume's failure is in the pass instead.
    pub async fn pass(&self) -> Result<TrimPass, StoreError> {
        let mut pass = TrimPass::default();
        let Some((mut tx, claim)) = self.lease.claim().await? else {
            pass.standby = true;
            return Ok(pass);
        };
        let volumes: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "SELECT v.org_id, v.workspace_id, v.object_id FROM volumes v JOIN objects o \
             ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
             WHERE v.versions AND v.kind <> 'external' AND o.deleted_at IS NULL \
             ORDER BY v.org_id, v.workspace_id, v.object_id",
        )
        .fetch_all(&mut *tx)
        .await?;
        let mut held = self.lease.held(tx, claim).await?;
        for (org_id, workspace_id, volume_id) in volumes {
            let backend = self.backend.as_ref();
            let git = self.git.as_deref();
            let now = self.clock.now();
            let one = trim(
                &self.store,
                org_id,
                workspace_id,
                volume_id,
                backend,
                git,
                now,
            );
            let Some(done) = held.during(one).await? else {
                pass.lost = true;
                return Ok(pass);
            };
            let (trimmed, error) = match done {
                Ok(trimmed) => (trimmed, None),
                Err(e) => (Trimmed::default(), Some(e)),
            };
            pass.trimmed.versions += trimmed.versions;
            pass.trimmed.files += trimmed.files;
            pass.trimmed.failed += trimmed.failed;
            if trimmed.failed > 0 || error.is_some() {
                pass.untrimmed.push(UntrimmedVolume {
                    org_id,
                    workspace_id,
                    volume_id,
                    failed: trimmed.failed,
                    error,
                });
            }
        }
        pass.lost = !held.finish().await?;
        Ok(pass)
    }

    /// Runs passes until it is dropped, like [`super::staging_sweep::StagingSweep::run`].
    pub async fn run<F>(&self, mut on_pass: F)
    where
        F: FnMut(Result<TrimPass, StoreError>),
    {
        loop {
            on_pass(self.pass().await);
            tokio::time::sleep(self.tick).await;
        }
    }
}
