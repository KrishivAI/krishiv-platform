// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The version keeper: it walks the object versions of every versioned volume and copies each
//! noncurrent version that is history to `.versions/`, so it outlives the bucket's noncurrent-version rule.
//!
//! - A platform version that was kept goes to `.versions/<file id>/s<version_seq>`; a head a `replace_head`
//!   replaced is left to the bucket's rule.
//! - A version with no row is an outside write: it goes to `.versions/<file id>/x<store version id>` with a row of
//!   its own, on the path's live file or, when there is none, on one `keeper_made` file that is not live.
//! - A version that is still its file's content (the old key a rename left) is left undecided.
//! - A row whose version an earlier walk showed and a whole later walk does not is removed, unless its bytes are
//!   in `.versions/`.
//!
//! Every decision is written on the row (`keeper_decided_at`), so a version is decided once. A folder store keeps no
//! versions, so its volumes are passed over.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::SignedDuration;
use krishiv_platform_ext::storage::{
    CopyRequest, ObjectVersion, Prefix, StorageBackend, StorageError,
};
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use sqlx::Row;
use uuid::Uuid;

use super::path::FilePath;
use super::sweep_lease::SweepLease;

/// The loop's row in `queue_tasks`.
pub const TASK: &str = "catalog.version_keeper";

/// How long after a finished pass the next one is due.
pub const PERIOD: SignedDuration = SignedDuration::from_hours(24);

/// Why a volume's walk stopped.
#[derive(Debug, thiserror::Error)]
pub enum KeeperError {
    /// The store of objects failed to list the versions.
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// The database could not be opened.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// What one walk of a volume did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Kept {
    /// Platform versions copied to `.versions/`.
    pub copied: u64,
    /// Outside writes copied to `.versions/` with a new row.
    pub outside: u64,
    /// Rows removed: their version is gone from the store.
    pub removed: u64,
    /// Versions whose copy the store refused; the next walk tries them again.
    pub failed: u64,
}

/// The time an outside write's row is given: `below` microseconds before `time`.
#[derive(Default)]
struct Place {
    /// The key the place is for.
    key: String,
    /// The time of the key's nearest newer outside row, or of the walk when there is none.
    time: String,
    /// The outside writes listed since, those whose copy was refused too.
    below: i64,
}

/// One volume of one workspace, walked once.
struct Walk<'a, B> {
    store: &'a Store,
    backend: &'a B,
    org_id: Uuid,
    workspace_id: Uuid,
    volume_id: Uuid,
    /// The volume's folder, ending in `/`.
    location: String,
    /// When the walk started, by the database's clock.
    snapshot: String,
    /// Where the next outside write goes in its key's order.
    place: Place,
    /// The rows whose version the walk listed.
    seen: Vec<Uuid>,
    kept: Kept,
}

/// Walks the versions of one volume. A volume that is gone, keeps no versions or is on a store with none does nothing.
///
/// # Errors
/// [`KeeperError`]: the listing or the database. No row is removed then.
pub async fn keep<B: StorageBackend>(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    volume_id: Uuid,
    backend: &B,
) -> Result<Kept, KeeperError> {
    let mut tx = store.workspace(org_id, workspace_id).await?;
    let volume: Option<(String, String)> = sqlx::query_as(
        "SELECT v.location, clock_timestamp()::text FROM volumes v JOIN objects o \
         ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
         WHERE v.object_id = $1 AND v.versions AND v.kind <> 'external' AND o.deleted_at IS NULL",
    )
    .bind(volume_id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    let Some((location, snapshot)) = volume else {
        return Ok(Kept::default());
    };
    let prefix = Prefix::folder(&location)?;
    let mut walk = Walk {
        store,
        backend,
        org_id,
        workspace_id,
        volume_id,
        location,
        snapshot,
        place: Place::default(),
        seen: Vec::new(),
        kept: Kept::default(),
    };
    let mut after = None;
    loop {
        let page = match backend.list_versions(&prefix, after.as_ref()).await {
            Err(StorageError::Unsupported { .. }) => return Ok(walk.kept),
            page => page?,
        };
        for version in &page.versions {
            walk.decide(version).await?;
        }
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    walk.remove_gone().await?;
    Ok(walk.kept)
}

impl<B: StorageBackend> Walk<'_, B> {
    async fn tx(&self) -> Result<TenantTx, StoreError> {
        self.store.workspace(self.org_id, self.workspace_id).await
    }

    async fn decide(&mut self, version: &ObjectVersion) -> Result<(), KeeperError> {
        let Some(path) = version.key.strip_prefix(&self.location) else {
            return Ok(());
        };
        // `.staging/`, `.versions/` and keys no file path names are not files.
        let Ok(path) = FilePath::new(path) else {
            return Ok(());
        };
        if !path.visible() {
            return Ok(());
        }
        let mut tx = self.tx().await?;
        let row = sqlx::query(
            "SELECT fv.id, fv.file_id, fv.version_seq, fv.kind = 'outside' AS outside, fv.created_at::text AS made, \
                    fv.kept AND fv.versions_key IS NULL AS history, \
                    fv.keeper_decided_at IS NOT NULL AS decided, \
                    f.deleted_at IS NULL \
                    AND EXISTS (SELECT FROM file_versions r \
                                WHERE r.file_id = fv.file_id AND r.kind = 'rename' \
                                  AND r.source_key = fv.store_key AND r.version_seq > fv.version_seq) \
                    AND NOT EXISTS (SELECT FROM file_versions l \
                                    WHERE l.file_id = fv.file_id AND l.kind <> 'rename' \
                                      AND l.version_seq > fv.version_seq) AS held \
             FROM file_versions fv \
             JOIN volume_files f ON (f.org_id, f.workspace_id, f.id) = (fv.org_id, fv.workspace_id, fv.file_id) \
             WHERE f.volume_id = $1 AND fv.store_key = $2 AND fv.store_version_id = $3",
        )
        .bind(self.volume_id)
        .bind(&version.key)
        .bind(&version.version_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.commit().await?;
            if version.latest {
                return Ok(());
            }
            return self.outside(&path, version).await;
        };
        let id: Uuid = row.try_get("id")?;
        self.seen.push(id);
        if row.try_get("outside")? {
            self.place = Place {
                key: version.key.clone(),
                time: row.try_get("made")?,
                below: 0,
            };
        }
        sqlx::query(
            "UPDATE file_versions SET keeper_seen_at = $2::timestamptz, updated_at = clock_timestamp(), \
                    version = version + 1 \
             WHERE id = $1 AND keeper_seen_at IS NULL",
        )
        .bind(id)
        .bind(&self.snapshot)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if version.latest || row.try_get("decided")? || row.try_get("held")? {
            return Ok(());
        }
        let seq: Option<i64> = row.try_get("version_seq")?;
        let versions_key = match seq {
            Some(seq) if row.try_get("history")? => {
                let file_id: Uuid = row.try_get("file_id")?;
                let key = format!("{}.versions/{file_id}/s{seq}", self.location);
                if !self.copy(version, &key).await {
                    return Ok(());
                }
                self.kept.copied += 1;
                Some(key)
            }
            _ => None,
        };
        let mut tx = self.tx().await?;
        sqlx::query(
            "UPDATE file_versions SET keeper_decided_at = clock_timestamp(), \
                    versions_key = COALESCE(versions_key, $2), updated_at = clock_timestamp(), \
                    version = version + 1 \
             WHERE id = $1 AND keeper_decided_at IS NULL",
        )
        .bind(id)
        .bind(versions_key)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Copies one listed version to `target`; an `AlreadyExists` is an earlier walk's copy. `false`: not there now.
    async fn copy(&mut self, version: &ObjectVersion, target: &str) -> bool {
        let done = async {
            let mut request = CopyRequest::new(Prefix::key(&version.key)?, Prefix::key(target)?);
            request.source_version = Some(version.version_id.clone());
            self.backend.copy_with(&request).await
        }
        .await;
        match done {
            Ok(_) | Err(StorageError::AlreadyExists { .. }) => true,
            // Removed by the bucket's rule since the listing.
            Err(StorageError::SourceGone { .. }) => false,
            Err(_) => {
                self.kept.failed += 1;
                false
            }
        }
    }

    /// Keeps a version no row names: an outside write.
    async fn outside(
        &mut self,
        path: &FilePath,
        version: &ObjectVersion,
    ) -> Result<(), KeeperError> {
        // The store lists a key's versions newest first: each row is made a microsecond before the one listed
        // before it, so that the trim removes the oldest. A refused copy keeps its place for a later walk.
        if self.place.key != version.key {
            self.place = Place {
                key: version.key.clone(),
                time: self.snapshot.clone(),
                below: 0,
            };
        }
        self.place.below += 1;
        let file_id = self.file_of(path).await?;
        let key = format!(
            "{}.versions/{file_id}/x{}",
            self.location, version.version_id
        );
        if !self.copy(version, &key).await {
            return Ok(());
        }
        let mut tx = self.tx().await?;
        let added = sqlx::query(
            "INSERT INTO file_versions (org_id, workspace_id, id, file_id, kind, kept, state, store_key, \
                                        store_version_id, versions_key, keeper_seen_at, keeper_decided_at, \
                                        created_at) \
             SELECT org_id, workspace_id, $2, id, 'outside', true, 'in_versions', $3, $4, $5, $6::timestamptz, \
                    clock_timestamp(), $7::timestamptz - $8 * interval '1 microsecond' \
             FROM volume_files WHERE id = $1 ON CONFLICT DO NOTHING",
        )
        .bind(file_id)
        .bind(Uuid::now_v7())
        .bind(&version.key)
        .bind(&version.version_id)
        .bind(&key)
        .bind(&self.snapshot)
        .bind(&self.place.time)
        .bind(self.place.below)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        self.kept.outside += added;
        Ok(())
    }

    /// The path's live file, else its newest `keeper_made` one, else a new `keeper_made` one that is not live.
    async fn file_of(&self, path: &FilePath) -> Result<Uuid, KeeperError> {
        let mut tx = self.tx().await?;
        let found: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM volume_files \
             WHERE volume_id = $1 AND path = $2 AND (deleted_at IS NULL OR keeper_made) \
             ORDER BY deleted_at IS NULL DESC, created_at DESC, id DESC LIMIT 1",
        )
        .bind(self.volume_id)
        .bind(path.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        let id = match found {
            Some(id) => id,
            None => {
                sqlx::query_scalar(
                    "INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token, \
                                               deleted_at, delete_done, keeper_made) \
                     SELECT org_id, workspace_id, $2, object_id, $3, $4, $5::timestamptz, true, true \
                     FROM volumes WHERE object_id = $1 RETURNING id",
                )
                .bind(self.volume_id)
                .bind(Uuid::now_v7())
                .bind(path.as_str())
                .bind(Uuid::new_v4())
                .bind(&self.snapshot)
                .fetch_one(&mut *tx)
                .await?
            }
        };
        tx.commit().await?;
        Ok(id)
    }

    /// After a whole walk: removes the rows an earlier one showed and this one did not.
    async fn remove_gone(&mut self) -> Result<(), KeeperError> {
        let mut tx = self.tx().await?;
        self.kept.removed = sqlx::query(
            "DELETE FROM file_versions fv USING volume_files f \
             WHERE (f.org_id, f.workspace_id, f.id) = (fv.org_id, fv.workspace_id, fv.file_id) \
               AND f.volume_id = $1 AND fv.versions_key IS NULL AND fv.store_version_id IS NOT NULL \
               AND fv.keeper_seen_at < $2::timestamptz AND NOT fv.id = ANY($3)",
        )
        .bind(self.volume_id)
        .bind(&self.snapshot)
        .bind(&self.seen)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(())
    }
}

/// A volume whose walk did not finish, or had copies refused; the next pass tries it again.
#[derive(Debug)]
pub struct UnkeptVolume {
    /// Its organization.
    pub org_id: Uuid,
    /// Its workspace.
    pub workspace_id: Uuid,
    /// The volume.
    pub volume_id: Uuid,
    /// How many copies the store refused; 0 when `error` stopped the volume's walk.
    pub failed: u64,
    /// What stopped the volume's walk.
    pub error: Option<KeeperError>,
}

/// What one pass did.
#[derive(Debug, Default)]
pub struct KeeperPass {
    /// Nothing was due, or another worker holds the lease: nothing was run.
    pub standby: bool,
    /// The lease went to another worker during the pass, which stopped there.
    pub lost: bool,
    /// The totals over the volumes.
    pub kept: Kept,
    /// The volumes to try again.
    pub unkept: Vec<UnkeptVolume>,
}

/// The version keeper of one process.
pub struct VersionKeeper<B> {
    store: Store,
    backend: Arc<B>,
    lease: SweepLease,
    tick: Duration,
}

impl<B> fmt::Debug for VersionKeeper<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VersionKeeper")
            .field("holder", &self.lease.holder)
            .field("lease", &self.lease.lease)
            .field("tick", &self.tick)
            .finish_non_exhaustive()
    }
}

impl<B: StorageBackend> VersionKeeper<B> {
    /// The default lease.
    pub const LEASE: SignedDuration = SignedDuration::from_secs(30);
    /// The default tick: how often the loop asks whether a pass is due.
    pub const TICK: Duration = Duration::from_mins(1);

    /// A keeper over `backend`; `holder` names this worker in the lease (a fresh id per process run).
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

    /// When a pass is due, walks every live versioned volume, one after the other.
    ///
    /// # Errors
    /// The database; a volume's failure is in the pass instead.
    pub async fn pass(&self) -> Result<KeeperPass, StoreError> {
        let mut pass = KeeperPass::default();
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
            let walk = keep(&self.store, org_id, workspace_id, volume_id, backend);
            let Some(walked) = held.during(walk).await? else {
                pass.lost = true;
                return Ok(pass);
            };
            let (kept, error) = match walked {
                Ok(kept) => (kept, None),
                Err(e) => (Kept::default(), Some(e)),
            };
            pass.kept.copied += kept.copied;
            pass.kept.outside += kept.outside;
            pass.kept.removed += kept.removed;
            pass.kept.failed += kept.failed;
            if kept.failed > 0 || error.is_some() {
                pass.unkept.push(UnkeptVolume {
                    org_id,
                    workspace_id,
                    volume_id,
                    failed: kept.failed,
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
        F: FnMut(Result<KeeperPass, StoreError>),
    {
        loop {
            on_pass(self.pass().await);
            tokio::time::sleep(self.tick).await;
        }
    }
}
