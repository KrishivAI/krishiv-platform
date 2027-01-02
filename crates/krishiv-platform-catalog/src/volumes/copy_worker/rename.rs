// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The store step of a `rename` version (a platform rename or move): the file's object goes from
//! `source_key` to `store_key`, in two steps, each recorded.
//!
//! 1. **Copy** the object the file row names (its `copied_etag`, and its version id where the store has them) to the
//!    new key, which must be empty, and **record** it: the file's `copied_etag` and `head_object`, and the moved
//!    object's `ETag` as the version's `source_etag`. The version stays `pending`.
//! 2. **Delete** the object at the old key while it is still that one, then the version is done.
//!
//! The version is `pending` until the old key is clear, so a file that takes the old path waits for it
//! ([`Step::Blocked`]), and a worker killed between the steps leaves nothing at the old path for good.
//!
//! **An object at the new key** (an engine wrote there) is never replaced: the file's bytes go to `.versions/`, and that
//! object is adopted as an outside write on the file. **At the old key**, on a store that keeps no versions, an
//! outside write since the last copy is moved in the file's object's place and adopted, an outside delete is adopted.

use super::{
    ABSENT_RACES, COPY_MARK, CopyError, CopyRequest, MAX_STAGED, MarkedVersion, ObjectStat,
    OwnCopyTest, PathFind, Pending, Prefix, Step, StorageBackend, StorageError, TargetCondition,
    Uuid, Worker, full_sha256_digest, marked_and_sized, own_copy_test, set_state,
    staged_digest_matches,
};

/// The object a rename moves.
struct Moving {
    etag: String,
    version_id: Option<String>,
    /// Written by an engine since the last copy: not the file's recorded object.
    outside: bool,
}

/// Where a rename keeps the bytes it could not move.
struct Kept {
    key: String,
    /// The version whose bytes they are; `None` when no row names them.
    owner: Option<Uuid>,
}

impl<B: StorageBackend> Worker<'_, B> {
    pub(super) async fn rename(
        &self,
        version: &Pending,
        source_key: &Prefix,
    ) -> Result<Step, CopyError> {
        if let Some(etag) = version.source_etag.as_deref() {
            let step = Step::Renamed {
                seq: version.seq,
                own_copy: true,
            };
            return self.clear_source(version, source_key, etag, step).await;
        }
        let Some(etag) = version.copied_etag.clone() else {
            // Nothing of the file was ever at the old key, or an outside delete took it.
            return self.skip(version).await;
        };
        let target = Prefix::key(&version.store_key)?;
        let mut moving = Moving {
            etag,
            version_id: version.copied_version_id.clone(),
            outside: false,
        };
        for _ in 0..ABSENT_RACES {
            let mark = MarkedVersion {
                file_id: self.file_id,
                version_seq: version.seq,
                staged_etag: &moving.etag,
            };
            let request = CopyRequest {
                source: source_key.clone(),
                source_version: moving.version_id.clone(),
                source_etag: Some(moving.etag.clone()),
                target: target.clone(),
                target_condition: TargetCondition::Absent,
                metadata: vec![(COPY_MARK.to_owned(), self.keys.mark(&mark))],
                deadline: self.deadline.cloned(),
            };
            let copied = match self.backend.copy_with(&request).await {
                Ok(copied) => Some(copied),
                Err(StorageError::AlreadyExists { .. } | StorageError::TargetChanged { .. }) => {
                    None
                }
                Err(StorageError::SourceGone { .. } | StorageError::SourceChanged { .. }) => {
                    if !self.copy_is_due(version.id).await? {
                        return Ok(Step::Moved(version.seq));
                    }
                    let Some(found) = self.backend.stat(source_key).await? else {
                        return self.adopt_source_delete(version).await;
                    };
                    moving = Moving {
                        outside: moving.outside || found.etag != moving.etag,
                        etag: found.etag,
                        version_id: found.version_id,
                    };
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            if let (Some(copied), false) = (&copied, moving.outside) {
                let etag = copied
                    .etag
                    .as_deref()
                    .ok_or_else(|| StorageError::BadResponse {
                        operation: "copy",
                        key: version.store_key.clone(),
                        reason: "the copy answered no ETag",
                    })?;
                let at = (etag, copied.version_id.as_deref());
                return self.moved(version, source_key, &moving, at, false).await;
            }
            let Some(found) = self.backend.stat(&target).await? else {
                // The object that took the new key, or the copy just made, has gone since: copy again.
                continue;
            };
            let own = self.own_move(source_key, &target, &mark, &found).await?;
            if own && !moving.outside {
                let at = (found.etag.as_str(), found.version_id.as_deref());
                return self.moved(version, source_key, &moving, at, true).await;
            }
            if !self.copy_is_due(version.id).await? {
                // Another run's copy, which cannot be told apart once the old key is clear.
                return Ok(Step::Moved(version.seq));
            }
            let kept = if own {
                // The engine's object is moved; the file's own bytes went when it was written.
                None
            } else {
                match self.keep_moving(version, source_key, &moving).await? {
                    Some(kept) => Some(kept),
                    None => continue,
                }
            };
            return self
                .adopt_target(version, source_key, &moving, found, kept)
                .await;
        }
        Err(CopyError::Raced {
            key: version.store_key.clone(),
        })
    }

    /// Whether step 1 is still to do: no other run has recorded its copy. The row alone being `pending` does not say
    /// so, because it stays that until the old key is clear.
    async fn copy_is_due(&self, id: Uuid) -> Result<bool, CopyError> {
        let mut tx = self.store.workspace(self.org_id, self.workspace_id).await?;
        let due: Option<bool> = sqlx::query_scalar(
            "SELECT state = 'pending' AND source_etag IS NULL FROM file_versions WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(due == Some(true))
    }

    /// Whether `found`, at the new key, is this rename's copy whose answer was lost: the mark names this version and
    /// the object at the old key, and the bytes are that object's. An object that has left the old key, or changed
    /// there, proves nothing, and `found` is then taken for another writer's: the same bytes, adopted.
    async fn own_move(
        &self,
        source_key: &Prefix,
        target: &Prefix,
        mark: &MarkedVersion<'_>,
        found: &ObjectStat,
    ) -> Result<bool, CopyError> {
        let source = match self.backend.stat(source_key).await? {
            Some(source) if source.etag == mark.staged_etag => source,
            _ => return Ok(false),
        };
        if self.backend.etag_is_content_sha256() {
            return Ok(found.etag == source.etag && found.size == source.size);
        }
        if !marked_and_sized(self.keys, mark, found, source.size) {
            return Ok(false);
        }
        let (from, to) = (
            source.checksum_sha256.as_deref(),
            found.checksum_sha256.as_deref(),
        );
        match own_copy_test(source.size, from, to) {
            OwnCopyTest::TargetChecksum(want) => Ok(to == Some(want.as_str())),
            // Two copies in one part have the same composite.
            OwnCopyTest::StagingDigest if from == to => Ok(true),
            OwnCopyTest::StagingDigest => {
                let digest = match from.and_then(full_sha256_digest) {
                    Some(digest) => Some(digest),
                    None => self.hash(source_key).await?,
                };
                Ok(digest.is_some_and(|d| to.is_some_and(|sum| staged_digest_matches(&d, sum))))
            }
            OwnCopyTest::HashBoth => {
                let source = self.hash(source_key).await?;
                Ok(source.is_some() && source == self.hash(target).await?)
            }
        }
    }

    /// The SHA-256 of an object's bytes; `None` when it has gone.
    async fn hash(&self, key: &Prefix) -> Result<Option<[u8; 32]>, CopyError> {
        match self.backend.sha256(key, MAX_STAGED).await {
            Ok(digest) => Ok(Some(digest)),
            Err(StorageError::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Step 1's record: the file's object is the copy at the new key.
    async fn moved(
        &self,
        version: &Pending,
        source_key: &Prefix,
        moving: &Moving,
        (etag, version_id): (&str, Option<&str>),
        own_copy: bool,
    ) -> Result<Step, CopyError> {
        let mut tx = self.store.workspace(self.org_id, self.workspace_id).await?;
        // Only an older version's copy or an adoption writes `copied_etag`, and this is the file's oldest version.
        let file = sqlx::query(
            "UPDATE volume_files SET copied_etag = $2, copied_version_id = $3, \
                    head_object = CASE WHEN head_object = $4 THEN $5 ELSE head_object END, \
                    updated_at = clock_timestamp(), version = version + 1 \
             WHERE id = $1 AND copied_etag IS NOT DISTINCT FROM $6",
        )
        .bind(self.file_id)
        .bind(etag)
        .bind(version_id)
        .bind(source_key.as_str())
        .bind(&version.store_key)
        .bind(version.copied_etag.as_deref())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let row = sqlx::query(
            "UPDATE file_versions SET source_etag = $2, copied_etag = $3, store_version_id = $4, \
                    updated_at = clock_timestamp(), version = version + 1 \
             WHERE id = $1 AND state = 'pending' AND source_etag IS NULL",
        )
        .bind(version.id)
        .bind(&moving.etag)
        .bind(etag)
        .bind(version_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if file == 0 || row == 0 {
            return Ok(Step::Moved(version.seq));
        }
        // A store that keeps no versions holds the bytes once: they left the old key with the object.
        sqlx::query(
            "UPDATE file_versions SET store_key = $3, copied_etag = $4, updated_at = clock_timestamp(), \
                    version = version + 1 \
             WHERE file_id = $1 AND version_seq < $2 AND kind IN ('save', 'outside') AND state = 'copied' \
               AND store_version_id IS NULL AND versions_key IS NULL AND (store_key, copied_etag) = ($5, $6)",
        )
        .bind(self.file_id)
        .bind(version.seq)
        .bind(&version.store_key)
        .bind(etag)
        .bind(source_key.as_str())
        .bind(&moving.etag)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let step = Step::Renamed {
            seq: version.seq,
            own_copy,
        };
        self.clear_source(version, source_key, &moving.etag, step)
            .await
    }

    /// Keeps the bytes at the old key in `.versions/<file id>/`, under the name the version keeper would give them;
    /// `None` when the object there changed meanwhile.
    async fn keep_moving(
        &self,
        version: &Pending,
        source_key: &Prefix,
        moving: &Moving,
    ) -> Result<Option<Kept>, CopyError> {
        let mut tx = self.store.workspace(self.org_id, self.workspace_id).await?;
        // The latest save or outside write brought the bytes, unless its own went to `.versions/` already.
        let latest: Option<(Uuid, i64, bool)> = sqlx::query_as(
            "SELECT id, version_seq, state = 'copied' AND versions_key IS NULL FROM file_versions \
             WHERE file_id = $1 AND version_seq < $2 AND kind IN ('save', 'outside') \
             ORDER BY version_seq DESC LIMIT 1",
        )
        .bind(self.file_id)
        .bind(version.seq)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let kept = match (latest, &moving.version_id) {
            (Some((id, seq, true)), _) if !moving.outside => Kept {
                key: self.versions_key(version, seq),
                owner: Some(id),
            },
            (_, Some(store_version)) => Kept {
                key: format!(
                    "{}/.versions/{}/x{store_version}",
                    version.location.trim_end_matches('/'),
                    self.file_id,
                ),
                owner: None,
            },
            _ => Kept {
                key: self.versions_key(version, version.seq),
                owner: None,
            },
        };
        let mut request = CopyRequest::new(source_key.clone(), Prefix::key(&kept.key)?);
        request.source_version.clone_from(&moving.version_id);
        request.source_etag = Some(moving.etag.clone());
        request.deadline = self.deadline.cloned();
        match self.backend.copy_with(&request).await {
            Ok(_) | Err(StorageError::AlreadyExists { .. }) => Ok(Some(kept)),
            Err(StorageError::SourceGone { .. } | StorageError::SourceChanged { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Adopts the object at the new key as an outside write on the file, with the version's record, then clears the
    /// old key.
    async fn adopt_target(
        &self,
        version: &Pending,
        source_key: &Prefix,
        moving: &Moving,
        found: ObjectStat,
        kept: Option<Kept>,
    ) -> Result<Step, CopyError> {
        let mut tx = self.store.workspace(self.org_id, self.workspace_id).await?;
        if !self
            .adopt_in(&mut tx, version, &PathFind::OutsideWrite(found))
            .await?
        {
            return Ok(Step::Moved(version.seq));
        }
        let versions_key = kept.as_ref().map(|k| k.key.as_str());
        sqlx::query(
            "UPDATE file_versions SET source_etag = $2, versions_key = $3, updated_at = clock_timestamp(), \
                    version = version + 1 WHERE id = $1",
        )
        .bind(version.id)
        .bind(&moving.etag)
        .bind(versions_key)
        .execute(&mut *tx)
        .await?;
        if let Some(owner) = kept.as_ref().and_then(|k| k.owner) {
            sqlx::query(
                "UPDATE file_versions SET versions_key = $2, updated_at = clock_timestamp(), version = version + 1 \
                 WHERE id = $1",
            )
            .bind(owner)
            .bind(versions_key)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        let step = Step::Adopted {
            seq: version.seq,
            delete: false,
        };
        self.clear_source(version, source_key, &moving.etag, step)
            .await
    }

    /// Adopts an engine's delete of the object at the old key: there is nothing to move.
    async fn adopt_source_delete(&self, version: &Pending) -> Result<Step, CopyError> {
        let mut tx = self.store.workspace(self.org_id, self.workspace_id).await?;
        if !self
            .adopt_in(&mut tx, version, &PathFind::OutsideDelete)
            .await?
        {
            return Ok(Step::Moved(version.seq));
        }
        // The adoption has skipped it already when no later save or delete stands behind.
        set_state(&mut tx, version.id, "skipped", None).await?;
        tx.commit().await?;
        Ok(Step::Adopted {
            seq: version.seq,
            delete: true,
        })
    }

    /// Step 2: the old key is cleared of the object that was moved (one written there since is left: the path is no
    /// longer this file's), then the version is done.
    async fn clear_source(
        &self,
        version: &Pending,
        source_key: &Prefix,
        etag: &str,
        step: Step,
    ) -> Result<Step, CopyError> {
        let there = self.backend.stat(source_key).await?;
        if there.is_some_and(|found| found.etag == etag) {
            self.backend
                .delete_match_by(source_key, etag, self.deadline)
                .await?;
        }
        let mut tx = self.store.workspace(self.org_id, self.workspace_id).await?;
        // Its bytes went to `.versions/` when the new key was another writer's.
        let done = sqlx::query(
            "UPDATE file_versions SET state = CASE WHEN versions_key IS NULL THEN 'copied' ELSE 'in_versions' END, \
                    updated_at = clock_timestamp(), version = version + 1 \
             WHERE id = $1 AND state = 'pending'",
        )
        .bind(version.id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if done == 1 {
            self.announce(&mut tx, version.seq).await?;
        }
        tx.commit().await?;
        Ok(if done == 1 {
            step
        } else {
            Step::Moved(version.seq)
        })
    }
}
