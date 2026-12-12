// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The file copy worker: after a commit, each committed version's staging object goes to its row's
//! `store_key`, one version per [`copy_next`] call, in `version_seq` order.
//!
//! 1. **Skip** a version a later `replace_head` replaced (`kept = false`).
//! 2. **Copy** the staging object conditional on its `staged_etag` and on the target being the file's
//!    `copied_etag` (absent when that is null), with the [`COPY_MARK`]. When the target condition fails the
//!    target is read: its own copy (a lost answer) is recorded, an outside write or delete is **adopted** after
//!    this version is copied to `.versions/<file id>/s<version_seq>`.
//! 3. **Record** the copy on the version's row and the file's.
//! 4. **Delete** the staging object.
//!
//! Serial per file is the caller's (the outbox). No store call runs inside a transaction, and every write is
//! guarded by the version's row still being `pending`, so a second run at the same time does no harm. Where
//! the own-copy rule must hash bytes, the store hashes them in bounded ranges ([`StorageBackend::sha256`]); no
//! object is held in memory.

use krishiv_platform_ext::storage::checksum::full_sha256_digest;
use krishiv_platform_ext::storage::{
    CopyRequest, ObjectStat, Prefix, StorageBackend, StorageError, TargetCondition,
};
use krishiv_platform_store::{Store, StoreError};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::volumes::commit_read::{PathFind, adopt_as_head};
use crate::volumes::copy_mark::{
    COPY_MARK, CopyKeys, MarkedVersion, OwnCopyTest, marked_and_sized, own_copy_test,
    staged_digest_matches,
};

/// The largest staging object (D9): the most the own-copy test reads of one object.
pub const MAX_STAGED: u64 = 5 * 1024 * 1024 * 1024;

/// How many times a copy is repeated when its `If-None-Match: *` failed on an object that is gone by the read.
pub const ABSENT_RACES: usize = 3;

/// What one [`copy_next`] call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The file has no `pending` version.
    Idle,
    /// Version `.0` was replaced by a later `replace_head`: not copied.
    Skipped(i64),
    /// Version `seq` is at its `store_key`; `own_copy` when an earlier copy had landed and its answer was lost.
    Copied {
        /// The version.
        seq: i64,
        /// Found by the own-copy rule, not copied by this call.
        own_copy: bool,
    },
    /// An outside write (or, `delete`, an outside delete) at the target was adopted; version `seq` went to
    /// `.versions/`.
    Adopted {
        /// The version.
        seq: i64,
        /// The outside change was a delete.
        delete: bool,
    },
    /// Version `.0` moved while this call worked (the adoption's recheck failed, or another run recorded it):
    /// call again.
    Moved(i64),
}

/// What the own-copy rule found at the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Own {
    /// This version's copy, whose answer was lost.
    Yes,
    /// Another writer's object.
    No,
    /// The staging object is gone because another run finished the version.
    Moved,
}

impl From<bool> for Own {
    fn from(own: bool) -> Self {
        if own { Self::Yes } else { Self::No }
    }
}

/// Why a [`copy_next`] call stopped. The version's row stays `pending`; a later call starts it again.
#[derive(Debug, thiserror::Error)]
pub enum CopyError {
    /// The store of objects failed (a [`StorageError::SourceChanged`] included: the staging object is not the
    /// committed one).
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// The database could not be opened.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    /// A version this worker does not move yet (`rename`, `delete`).
    #[error("a {kind} version is not copied by this worker")]
    Unsupported {
        /// The row's kind.
        kind: String,
    },
    /// A `pending` version whose staging object is gone (cannot happen: step 4 follows the row's write).
    #[error("the staging object {key:?} of a pending version is gone")]
    StagingGone {
        /// The staging key.
        key: String,
    },
    /// The target was taken and then gone [`ABSENT_RACES`] times running.
    #[error("the copy to {key:?} raced an outside writer {ABSENT_RACES} times")]
    Raced {
        /// The target key.
        key: String,
    },
}

/// The lowest `pending` version of a file, with what its copy needs; read in one transaction.
#[derive(Debug, Clone)]
struct Pending {
    id: Uuid,
    seq: i64,
    kind: String,
    kept: bool,
    store_key: String,
    checksum: Option<String>,
    staging_key: Option<String>,
    staged_etag: Option<String>,
    staged_size: Option<i64>,
    copied_etag: Option<String>,
    location: String,
}

async fn next_pending(
    conn: &mut PgConnection,
    file_id: Uuid,
) -> Result<Option<Pending>, sqlx::Error> {
    let Some(row) = sqlx::query(
        "SELECT fv.id, fv.version_seq, fv.kind, fv.kept, fv.store_key, fv.checksum, \
                h.staging_key, h.staged_etag, h.size, f.copied_etag, v.location \
         FROM file_versions fv \
         JOIN volume_files f ON (f.org_id, f.workspace_id, f.id) = (fv.org_id, fv.workspace_id, fv.file_id) \
         JOIN volumes v ON (v.org_id, v.workspace_id, v.object_id) = (f.org_id, f.workspace_id, f.volume_id) \
         LEFT JOIN file_write_handles h \
                ON (h.org_id, h.workspace_id, h.id) = (fv.org_id, fv.workspace_id, fv.handle_id) \
         WHERE fv.file_id = $1 AND fv.state = 'pending' \
         ORDER BY fv.version_seq LIMIT 1",
    )
    .bind(file_id)
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(None);
    };
    Ok(Some(Pending {
        id: row.try_get("id")?,
        seq: row.try_get("version_seq")?,
        kind: row.try_get("kind")?,
        kept: row.try_get("kept")?,
        store_key: row.try_get("store_key")?,
        checksum: row.try_get("checksum")?,
        staging_key: row.try_get("staging_key")?,
        staged_etag: row.try_get("staged_etag")?,
        staged_size: row.try_get("size")?,
        copied_etag: row.try_get("copied_etag")?,
        location: row.try_get("location")?,
    }))
}

/// A `save` version's staging object, as its commit recorded it.
struct Staging<'a> {
    key: Prefix,
    etag: &'a str,
    size: u64,
}

/// The worker's context for one file.
struct Worker<'a, B> {
    store: &'a Store,
    org_id: Uuid,
    workspace_id: Uuid,
    backend: &'a B,
    keys: &'a CopyKeys,
    file_id: Uuid,
}

/// Moves the lowest `pending` version of `file_id` one step through (skip, or copy and record, or adopt) and
/// deletes its staging object.
///
/// # Errors
/// [`CopyError::Unsupported`] for a `rename` or `delete` version; [`CopyError::StagingGone`];
/// [`CopyError::Raced`]; the store of objects or the database failed. The row stays `pending` on every error.
pub async fn copy_next<B: StorageBackend>(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    backend: &B,
    keys: &CopyKeys,
    file_id: Uuid,
) -> Result<Step, CopyError> {
    let worker = Worker {
        store,
        org_id,
        workspace_id,
        backend,
        keys,
        file_id,
    };
    let mut tx = store.workspace(org_id, workspace_id).await?;
    let pending = next_pending(&mut tx, file_id).await?;
    tx.commit().await?;
    let Some(version) = pending else {
        return Ok(Step::Idle);
    };
    let (Some(staging_key), Some(etag), Some(size), "save") = (
        version.staging_key.as_deref(),
        version.staged_etag.as_deref(),
        version.staged_size,
        version.kind.as_str(),
    ) else {
        return Err(CopyError::Unsupported {
            kind: version.kind.clone(),
        });
    };
    let staging = Staging {
        key: Prefix::key(staging_key)?,
        etag,
        // `size >= 0` is a column check.
        size: u64::try_from(size).unwrap_or(0),
    };
    let step = if version.kept {
        worker.copy(&version, &staging).await?
    } else {
        worker.skip(&version).await?
    };
    // Step 4 only once the version is out of `pending`: a `Moved` from a failed adoption recheck leaves the row
    // `pending`, and its next run copies from the staging object again.
    let finished = match step {
        Step::Moved(_) => !worker.is_pending(version.id).await?,
        _ => true,
    };
    if finished {
        backend.delete(&staging.key).await?;
    }
    Ok(step)
}

impl<B: StorageBackend> Worker<'_, B> {
    /// Step 1: the row goes to `skipped`.
    async fn skip(&self, version: &Pending) -> Result<Step, CopyError> {
        let mut tx = self.store.workspace(self.org_id, self.workspace_id).await?;
        let done = set_state(&mut tx, version.id, "skipped", None).await?;
        tx.commit().await?;
        Ok(if done {
            Step::Skipped(version.seq)
        } else {
            Step::Moved(version.seq)
        })
    }

    /// Step 2 and then 3, or the adoption.
    async fn copy(&self, version: &Pending, staging: &Staging<'_>) -> Result<Step, CopyError> {
        let mark = MarkedVersion {
            file_id: self.file_id,
            version_seq: version.seq,
            staged_etag: staging.etag,
        };
        let target = Prefix::key(&version.store_key)?;
        let request = CopyRequest {
            source: staging.key.clone(),
            source_version: None,
            source_etag: Some(staging.etag.to_owned()),
            target: target.clone(),
            target_condition: version
                .copied_etag
                .clone()
                .map_or(TargetCondition::Absent, TargetCondition::Etag),
            metadata: vec![(COPY_MARK.to_owned(), self.keys.mark(&mark))],
        };
        for _ in 0..ABSENT_RACES {
            match self.backend.copy_with(&request).await {
                Ok(copied) => {
                    let etag = copied.etag.ok_or_else(|| StorageError::BadResponse {
                        operation: "copy",
                        key: version.store_key.clone(),
                        reason: "the copy answered no ETag",
                    })?;
                    return self
                        .record(version, staging, &etag, copied.version_id.as_deref(), false)
                        .await;
                }
                Err(StorageError::SourceGone { .. }) => return self.source_gone(version).await,
                Err(StorageError::AlreadyExists { .. } | StorageError::TargetChanged { .. }) => {}
                Err(e) => return Err(e.into()),
            }
            match self.backend.stat(&target).await? {
                Some(found) => {
                    let own = match self.own_copy(version, staging, &mark, &found).await? {
                        Own::Moved => return Ok(Step::Moved(version.seq)),
                        own => own == Own::Yes,
                    };
                    if own {
                        return self
                            .record(
                                version,
                                staging,
                                &found.etag,
                                found.version_id.as_deref(),
                                true,
                            )
                            .await;
                    }
                    return self
                        .adopt(version, staging, PathFind::OutsideWrite(found))
                        .await;
                }
                None if version.copied_etag.is_some() => {
                    return self.adopt(version, staging, PathFind::OutsideDelete).await;
                }
                // The `If-None-Match: *` failed on an object that has gone since: copy again.
                None => {}
            }
        }
        Err(CopyError::Raced {
            key: version.store_key.clone(),
        })
    }

    /// The staging object is gone: another run finished the version (the row is out of `pending`), else an
    /// error.
    async fn source_gone(&self, version: &Pending) -> Result<Step, CopyError> {
        if self.is_pending(version.id).await? {
            return Err(CopyError::StagingGone {
                key: version.staging_key.clone().unwrap_or_default(),
            });
        }
        Ok(Step::Moved(version.seq))
    }

    /// Whether the version's row is still `pending`.
    async fn is_pending(&self, id: Uuid) -> Result<bool, CopyError> {
        let mut tx = self.store.workspace(self.org_id, self.workspace_id).await?;
        let state: Option<String> =
            sqlx::query_scalar("SELECT state FROM file_versions WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(state.as_deref() == Some("pending"))
    }

    /// The own-copy rule: the mark names this version, the size is the staging object's and the bytes match,
    /// per case ([`own_copy_test`]). A target gone while it is read is not this version's copy. On a store whose
    /// `ETag` is the content's SHA-256 (the folder store, which keeps no mark), the staging object's `ETag` and
    /// size at the target are this version's bytes. Bytes are hashed only where no checksum answers, and then by
    /// the store in bounded ranges.
    async fn own_copy(
        &self,
        version: &Pending,
        staging: &Staging<'_>,
        mark: &MarkedVersion<'_>,
        found: &ObjectStat,
    ) -> Result<Own, CopyError> {
        if self.backend.etag_is_content_sha256() {
            return Ok(Own::from(
                found.etag == staging.etag && found.size == staging.size,
            ));
        }
        if !marked_and_sized(self.keys, mark, found, staging.size) {
            return Ok(Own::No);
        }
        let target_checksum = found.checksum_sha256.as_deref();
        Ok(Own::from(
            match own_copy_test(staging.size, version.checksum.as_deref(), target_checksum) {
                OwnCopyTest::TargetChecksum(want) => target_checksum == Some(want.as_str()),
                OwnCopyTest::StagingDigest => {
                    // A full SHA-256 on the row names the digest; only a composite needs the bytes.
                    let known = version.checksum.as_deref().and_then(full_sha256_digest);
                    let digest = match known {
                        Some(digest) => digest,
                        None => match self.digest(version, &staging.key).await? {
                            Some(digest) => digest,
                            None => return Ok(Own::Moved),
                        },
                    };
                    target_checksum.is_some_and(|sum| staged_digest_matches(&digest, sum))
                }
                OwnCopyTest::HashBoth => {
                    let Some(staged) = self.digest(version, &staging.key).await? else {
                        return Ok(Own::Moved);
                    };
                    match self
                        .backend
                        .sha256(&Prefix::key(&version.store_key)?, MAX_STAGED)
                        .await
                    {
                        Ok(target) => target == staged,
                        Err(StorageError::NotFound { .. }) => false,
                        Err(e) => return Err(e.into()),
                    }
                }
            },
        ))
    }

    /// The SHA-256 of the staging object, which a `pending` version still has; `None` when it is gone because
    /// another run finished the version.
    async fn digest(&self, version: &Pending, key: &Prefix) -> Result<Option<[u8; 32]>, CopyError> {
        match self.backend.sha256(key, MAX_STAGED).await {
            Ok(digest) => Ok(Some(digest)),
            Err(StorageError::NotFound { .. }) => self.source_gone(version).await.map(|_| None),
            Err(e) => Err(e.into()),
        }
    }

    /// Step 3: the version's row is `copied`; the file's `copied_etag` names the copy, and `head_object` its key
    /// when this version is still the head (or only a rename stands behind it).
    async fn record(
        &self,
        version: &Pending,
        staging: &Staging<'_>,
        etag: &str,
        version_id: Option<&str>,
        own_copy: bool,
    ) -> Result<Step, CopyError> {
        let mut tx = self.store.workspace(self.org_id, self.workspace_id).await?;
        let done = sqlx::query(
            "UPDATE file_versions SET state = 'copied', copied_etag = $2, store_version_id = $3, \
                    updated_at = clock_timestamp(), version = version + 1 \
             WHERE id = $1 AND state = 'pending'",
        )
        .bind(version.id)
        .bind(etag)
        .bind(version_id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if !done {
            return Ok(Step::Moved(version.seq));
        }
        let head = sqlx::query(
            "UPDATE volume_files SET head_object = $2, copied_etag = $3, copied_version_id = $4, \
                    updated_at = clock_timestamp(), version = version + 1 \
             WHERE id = $1 AND version_seq = $5",
        )
        .bind(self.file_id)
        .bind(&version.store_key)
        .bind(etag)
        .bind(version_id)
        .bind(version.seq)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if head == 0 {
            sqlx::query(
                "UPDATE volume_files SET copied_etag = $3, copied_version_id = $4, \
                        head_object = CASE WHEN head_object = $5 THEN $2 ELSE head_object END, \
                        updated_at = clock_timestamp(), version = version + 1 \
                 WHERE id = $1",
            )
            .bind(self.file_id)
            .bind(&version.store_key)
            .bind(etag)
            .bind(version_id)
            .bind(staging.key.as_str())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(Step::Copied {
            seq: version.seq,
            own_copy,
        })
    }

    /// An outside write or delete at the target: this version goes to `.versions/<file id>/s<seq>` (a repeat's
    /// `AlreadyExists` is the same copy), then the outside change is adopted in one transaction that rechecks
    /// the file's `copied_etag` and the version still `pending`.
    async fn adopt(
        &self,
        version: &Pending,
        staging: &Staging<'_>,
        find: PathFind,
    ) -> Result<Step, CopyError> {
        let versions_key = format!(
            "{}/.versions/{}/s{}",
            version.location.trim_end_matches('/'),
            self.file_id,
            version.seq
        );
        let mut request = CopyRequest::new(staging.key.clone(), Prefix::key(&versions_key)?);
        request.source_etag = Some(staging.etag.to_owned());
        match self.backend.copy_with(&request).await {
            Ok(_) | Err(StorageError::AlreadyExists { .. }) => {}
            Err(StorageError::SourceGone { .. }) => return self.source_gone(version).await,
            Err(e) => return Err(e.into()),
        }
        let delete = find == PathFind::OutsideDelete;
        let mut tx = self.store.workspace(self.org_id, self.workspace_id).await?;
        if !self
            .adopt_in(&mut tx, version, &versions_key, &find)
            .await?
        {
            return Ok(Step::Moved(version.seq));
        }
        tx.commit().await?;
        Ok(Step::Adopted {
            seq: version.seq,
            delete,
        })
    }

    /// The adoption's transaction; `false` when its recheck failed (the caller rolls back).
    async fn adopt_in(
        &self,
        conn: &mut PgConnection,
        version: &Pending,
        versions_key: &str,
        find: &PathFind,
    ) -> Result<bool, CopyError> {
        let Some(file) = sqlx::query(
            "SELECT copied_etag, version_seq FROM volume_files WHERE id = $1 FOR UPDATE",
        )
        .bind(self.file_id)
        .fetch_optional(&mut *conn)
        .await?
        else {
            return Ok(false);
        };
        let state: Option<String> =
            sqlx::query_scalar("SELECT state FROM file_versions WHERE id = $1 FOR UPDATE")
                .bind(version.id)
                .fetch_optional(&mut *conn)
                .await?;
        if file.try_get::<Option<String>, _>("copied_etag")? != version.copied_etag
            || state.as_deref() != Some("pending")
        {
            return Ok(false);
        }
        // Renames behind this version bring no bytes; the latest save or delete decides.
        let later: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT id, kind FROM file_versions \
             WHERE file_id = $1 AND version_seq > $2 AND kind IN ('save', 'delete') \
             ORDER BY version_seq DESC LIMIT 1",
        )
        .bind(self.file_id)
        .bind(version.seq)
        .fetch_optional(&mut *conn)
        .await?;
        match later {
            None => {
                let next = file.try_get::<i64, _>("version_seq")? + 1;
                adopt_as_head(conn, self.file_id, next, &version.store_key, find).await?;
            }
            Some((later_id, later_kind)) => {
                let found = match find {
                    PathFind::OutsideWrite(found) => Some(found),
                    PathFind::OutsideDelete | PathFind::Unchanged => None,
                };
                sqlx::query(
                    "UPDATE volume_files SET copied_etag = $2, copied_version_id = $3, \
                            outside_write_at = clock_timestamp(), updated_at = clock_timestamp(), \
                            version = version + 1 \
                     WHERE id = $1",
                )
                .bind(self.file_id)
                .bind(found.map(|f| f.etag.as_str()))
                .bind(found.and_then(|f| f.version_id.as_deref()))
                .execute(&mut *conn)
                .await?;
                if let (Some(found), "delete") = (found, later_kind.as_str()) {
                    sqlx::query(
                        "UPDATE file_versions SET left_etag = $2, updated_at = clock_timestamp(), \
                                version = version + 1 WHERE id = $1",
                    )
                    .bind(later_id)
                    .bind(&found.etag)
                    .execute(&mut *conn)
                    .await?;
                }
            }
        }
        set_state(conn, version.id, "in_versions", Some(versions_key)).await?;
        Ok(true)
    }
}

/// Moves a `pending` version's row to `state` (with `versions_key` for `in_versions`): whether it was pending.
async fn set_state(
    conn: &mut PgConnection,
    version_id: Uuid,
    state: &str,
    versions_key: Option<&str>,
) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query(
        "UPDATE file_versions SET state = $2, versions_key = coalesce($3, versions_key), \
                updated_at = clock_timestamp(), version = version + 1 \
         WHERE id = $1 AND state = 'pending'",
    )
    .bind(version_id)
    .bind(state)
    .bind(versions_key)
    .execute(conn)
    .await?
    .rows_affected()
        == 1)
}
