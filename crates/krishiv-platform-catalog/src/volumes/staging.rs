// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Housekeeping's removal of staging objects (step 4's backstop): [`sweep`] lists a volume's `.staging/` folder
//! and deletes the objects no handle can still need, [`STAGING_KEPT`] after the handle ended:
//!
//! - a handle that ended `void`, counted from the later of its end and its expiry (a key cut before the void may
//!   write until the handle's expiry);
//! - a handle that never committed: open past its expiry (a commit after it is refused), unless it holds an
//!   upload id, whose upload [`abort_stale`](super::uploads::abort_stale) aborts and voids first;
//! - a committed handle whose version's row is out of `pending` (copied, skipped or in `.versions/`) and whose
//!   staging key is no file row's `head_object`: a copy worker killed between the row's write and step 4;
//! - a key under `.staging/` naming a handle with no row, by the committed rule asked of the id and the key: no
//!   `pending` version names the id and the key is no file row's `head_object`. A handle row is written before its
//!   key is given out, but it goes 7 days after the handle ended while its version may stay `pending` (a copy that
//!   keeps failing) and its key the file's head, so the missing row alone says nothing. A row removed by its file
//!   row's cascade passes both (its versions and file row went with it).
//!
//! The folder store keeps an upload's parts in `.staging/.uploads/<handle>/<upload>/` (S3's parts are no
//! objects); they go with their handle's object by the same rule, which also removes the folder of an upload left
//! by a crash between the store's start and the record of its id on the handle (the handle expires open, with no
//! upload id). The emptied folders stay: the folder store deletes files only.
//!
//! The decision is the database's (`clock_timestamp()`), never the store's clock. A key under `.staging/` that
//! names no handle (no UUID in the lower-case hyphenated form handles are written in) is left and counted.
//!
//! Each committed or row-less candidate asks two indexes: `file_versions_pending_handle_idx` and
//! `volume_files_head_object_idx`. [`super::staging_sweep`] calls this for every volume. The deletes use the
//! backend's own key; the spec's `maintain` key on `.staging/` alone waits for the key cut of housekeeping (ST-T15g),
//! as the copy worker's step 4 does.

use std::collections::BTreeMap;
use std::time::Duration;

use krishiv_platform_ext::storage::{Prefix, StorageBackend, StorageError};
use krishiv_platform_store::{Store, StoreError};
use uuid::Uuid;

/// How long after its handle ended a staging object stays.
pub const STAGING_KEPT: Duration = Duration::from_hours(24);

/// The folder of the folder store's uploads in parts, under `.staging/`.
const UPLOADS: &str = ".uploads/";

/// Which of the handles `$1` (their staging keys `$3`, `$2` seconds kept) have no more use for their objects. The
/// keys come as values: a key put together in the query (`||`) would keep the row-level policies from using
/// `volume_files_head_object_idx`.
#[doc(hidden)]
pub const REMOVABLE: &str = "SELECT k.id FROM unnest($1::uuid[], $3::text[]) AS k(id, key) \
     LEFT JOIN file_write_handles h ON h.id = k.id \
     WHERE (h.id IS NULL \
         AND NOT EXISTS (SELECT 1 FROM file_versions v WHERE v.handle_id = k.id AND v.state = 'pending') \
         AND NOT EXISTS (SELECT 1 FROM volume_files f WHERE f.head_object = k.key)) \
        OR ( \
         CASE h.state WHEN 'open' THEN h.expires_at \
                      WHEN 'void' THEN greatest(h.ended_at, h.expires_at) \
                      ELSE h.ended_at END < clock_timestamp() - $2 * interval '1 second' \
         AND NOT (h.state = 'open' AND h.upload_id IS NOT NULL) \
         AND (h.state <> 'committed' OR ( \
             NOT EXISTS (SELECT 1 FROM file_versions v WHERE v.handle_id = h.id AND v.state = 'pending') \
             AND NOT EXISTS (SELECT 1 FROM volume_files f WHERE f.head_object = h.staging_key)))) \
     ORDER BY k.id";

/// Why a sweep stopped.
#[derive(Debug, thiserror::Error)]
pub enum StagingError {
    /// The store of objects failed to list the folder, or the volume's location names no folder.
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// The database could not be opened.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// What one sweep did, in objects (a folder store's upload part is one).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StagingSwept {
    /// Objects deleted.
    pub removed: u64,
    /// Objects whose handle may still need them, or beyond the call's limit.
    pub kept: u64,
    /// Objects whose delete failed: left for the next sweep. A key already gone (the copy worker's step 4 got there
    /// first) is no failure: the backend's delete of a missing key succeeds, and it counts as removed.
    pub failed: u64,
    /// Keys under `.staging/` that name no handle: left alone.
    pub foreign: u64,
}

/// Housekeeping: deletes up to `limit` objects of the volume's `.staging/` folder that no handle can still
/// need (the module's rules). A dropped volume, or one with no location, is not swept: its purge removes the
/// folder. A delete that fails is counted and left for the next sweep.
///
/// # Errors
/// The database failed, or the store could not list the folder.
pub async fn sweep<B: StorageBackend>(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    volume_id: Uuid,
    backend: &B,
    limit: u64,
) -> Result<StagingSwept, StagingError> {
    let mut tx = store.workspace(org_id, workspace_id).await?;
    let location: Option<String> = sqlx::query_scalar(
        "SELECT v.location FROM volumes v JOIN objects o \
         ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
         WHERE v.object_id = $1 AND o.deleted_at IS NULL",
    )
    .bind(volume_id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    let Some(location) = location.filter(|l| !l.trim_end_matches('/').is_empty()) else {
        return Ok(StagingSwept::default());
    };
    let folder = format!("{}/.staging/", location.trim_end_matches('/'));
    let listed = backend.list(&Prefix::folder(&folder)?).await?;
    let mut swept = StagingSwept::default();
    let mut by_handle: BTreeMap<Uuid, Vec<String>> = BTreeMap::new();
    for entry in listed {
        match entry.key.strip_prefix(&folder).and_then(handle_of) {
            Some(handle) => by_handle.entry(handle).or_default().push(entry.key),
            None => swept.foreign += 1,
        }
    }
    if by_handle.is_empty() {
        return Ok(swept);
    }
    let ids: Vec<Uuid> = by_handle.keys().copied().collect();
    let keys: Vec<String> = ids.iter().map(|id| format!("{folder}{id}")).collect();
    let kept_secs = i64::try_from(STAGING_KEPT.as_secs()).unwrap_or(i64::MAX);
    let mut tx = store.workspace(org_id, workspace_id).await?;
    let removable: Vec<Uuid> = sqlx::query_scalar(REMOVABLE)
        .bind(&ids)
        .bind(kept_secs)
        .bind(&keys)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    for handle in &removable {
        let Some(keys) = by_handle.remove(handle) else {
            continue;
        };
        for key in keys {
            if swept.removed + swept.failed >= limit {
                swept.kept += 1;
                continue;
            }
            let deleted = match Prefix::key(&key) {
                Ok(exact) => backend.delete(&exact).await.is_ok(),
                Err(_) => false,
            };
            if deleted {
                swept.removed += 1;
            } else {
                swept.failed += 1;
            }
        }
    }
    swept.kept += by_handle
        .values()
        .map(|keys| u64::try_from(keys.len()).unwrap_or(u64::MAX))
        .sum::<u64>();
    Ok(swept)
}

/// The handle a key under `.staging/` belongs to: `<handle>` (its object) or `.uploads/<handle>/…` (a folder
/// store's upload part); `None` for any other name.
fn handle_of(rest: &str) -> Option<Uuid> {
    let name = match rest.strip_prefix(UPLOADS) {
        Some(upload) => upload.split('/').next()?,
        None if rest.contains('/') => return None,
        None => rest,
    };
    let id = Uuid::try_parse(name).ok()?;
    // Handles write their keys in the lower-case hyphenated form only; any other spelling is no handle's object.
    (name == id.to_string()).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_names_its_handle_or_none() {
        let h = Uuid::now_v7();
        assert_eq!(handle_of(&h.to_string()), Some(h));
        assert_eq!(handle_of(&format!(".uploads/{h}/17-3/1")), Some(h));
        assert_eq!(handle_of("notes.txt"), None);
        assert_eq!(handle_of(&format!("{h}/x")), None);
        assert_eq!(handle_of(".uploads/"), None);
        assert_eq!(handle_of(".uploads/not-a-uuid/1/1"), None);
        let upper = h.to_string().to_uppercase();
        assert_eq!(handle_of(&upper), None);
        assert_eq!(handle_of(&h.simple().to_string()), None);
        assert_eq!(handle_of(&format!("{{{h}}}")), None);
        assert_eq!(handle_of(&format!(".uploads/{upper}/1/1")), None);
    }
}
