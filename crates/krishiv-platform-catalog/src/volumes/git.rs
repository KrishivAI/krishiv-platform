// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The writes and reads of a Git working copy (catalog.md section 5.4.5, CT-T15g): the catalog's side of
//! [`krishiv_platform_api::git`].
//!
//! Every call that writes under an operation's tie asks [`GitOperations::operation_live`] **first**, in the same
//! transaction, so the Git module's lock row is taken before any handle or file row.

use std::sync::Arc;

use krishiv_platform_api::git::{
    Before, CommittedFile, FileTies, GitFiles, GitFilesError, GitFuture, GitOperations, RowAt,
    Tenant, TieKind, TiedCut, TiedDelete, TiedHandle, TiedVersion,
};
use krishiv_platform_ext::storage::StorageBackend;
use krishiv_platform_store::{Store, TenantTx};
use sqlx::Row;
use uuid::Uuid;

use crate::volumes::FilePath;
use crate::volumes::commit_read::{self, CommitError, Target};
use crate::volumes::files;
use crate::volumes::handles::{self, Cut, HandleError};
use crate::volumes::versions::{self, Lookup, VersionName};

pub(super) fn store_failed(e: impl std::error::Error + Send + Sync + 'static) -> GitFilesError {
    GitFilesError::Store(Box::new(e))
}

pub(super) fn refused(e: HandleError) -> GitFilesError {
    match e {
        HandleError::Absent => GitFilesError::Absent,
        HandleError::PathReserved => GitFilesError::Path,
        HandleError::Changed => GitFilesError::Changed,
        HandleError::Ended => GitFilesError::Ended,
        HandleError::OverQuota(_) => GitFilesError::OverQuota,
        e @ (HandleError::ChecksumMissing | HandleError::Store(_)) => store_failed(e),
    }
}

pub(super) fn commit_refused(e: CommitError) -> GitFilesError {
    match e {
        CommitError::Handle(e) => refused(e),
        CommitError::Git(e) => e,
        e => store_failed(e),
    }
}

async fn require_live(
    tx: &mut TenantTx,
    git: &dyn GitOperations,
    operation_id: Uuid,
) -> Result<(), GitFilesError> {
    if git.operation_live(tx, operation_id).await? {
        Ok(())
    } else {
        Err(GitFilesError::OperationLost)
    }
}

/// The catalog's [`GitFiles`].
#[derive(Debug, Clone)]
pub struct CatalogGitFiles<B> {
    pub(super) store: Store,
    pub(super) backend: Arc<B>,
}

impl<B: StorageBackend> CatalogGitFiles<B> {
    /// Over the platform's store and the object store of the volumes.
    #[must_use]
    pub const fn new(store: Store, backend: Arc<B>) -> Self {
        Self { store, backend }
    }
}

async fn tied_cut(
    tx: &mut TenantTx,
    git: &dyn GitOperations,
    cut: &TiedCut<'_>,
) -> Result<TiedHandle, GitFilesError> {
    require_live(tx, git, cut.operation_id).await?;
    let path = FilePath::new(cut.path).map_err(|_| GitFilesError::Path)?;
    let handle = handles::cut(
        tx,
        &Cut {
            volume_id: cut.volume_id,
            path: &path,
            principal_id: cut.principal_id,
            if_version: cut.if_version,
            // A tied handle never replaces the head without keeping it.
            replace_head: false,
            lifetime: cut.lifetime,
        },
    )
    .await
    .map_err(refused)?;
    sqlx::query("UPDATE file_write_handles SET git_operation_id = $2 WHERE id = $1")
        .bind(handle.id)
        .bind(cut.operation_id)
        .execute(&mut **tx)
        .await
        .map_err(store_failed)?;
    let version_seq: i64 = sqlx::query_scalar("SELECT version_seq FROM volume_files WHERE id = $1")
        .bind(handle.file_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(store_failed)?;
    Ok(TiedHandle {
        handle_id: handle.id,
        file_id: handle.file_id,
        staging_key: handle.staging_key,
        expires_at: jiff::Timestamp::from_microsecond(handle.expires_at_micros)
            .map_err(store_failed)?,
        before: (version_seq > 0).then_some(Before {
            file_id: handle.file_id,
            version_seq,
        }),
    })
}

async fn tied_delete(
    tx: &mut TenantTx,
    git: &dyn GitOperations,
    delete: &TiedDelete<'_>,
) -> Result<Before, GitFilesError> {
    require_live(tx, git, delete.operation_id).await?;
    let path = FilePath::new(delete.path).map_err(|_| GitFilesError::Path)?;
    let done = files::delete(
        tx,
        delete.volume_id,
        &path,
        delete.if_version,
        delete.principal_id,
    )
    .await
    .map_err(refused)?;
    sqlx::query("UPDATE volume_files SET deleted_by_operation = $2 WHERE id = $1")
        .bind(done.file_id)
        .bind(delete.operation_id)
        .execute(&mut **tx)
        .await
        .map_err(store_failed)?;
    sqlx::query(
        "UPDATE file_versions SET git_operation_id = $3 WHERE file_id = $1 AND version_seq = $2",
    )
    .bind(done.file_id)
    .bind(done.version_seq)
    .bind(delete.operation_id)
    .execute(&mut **tx)
    .await
    .map_err(store_failed)?;
    Ok(Before {
        file_id: done.file_id,
        // The delete took the number after the head's.
        version_seq: done.version_seq - 1,
    })
}

async fn file_ties(
    tx: &mut TenantTx,
    file_id: Uuid,
    operation_id: Uuid,
) -> Result<FileTies, GitFilesError> {
    let file = sqlx::query(
        "SELECT version_token, (extract(epoch FROM deleted_at) * 1000000)::bigint AS deleted_us, \
                deleted_by_operation \
         FROM volume_files WHERE id = $1",
    )
    .bind(file_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(store_failed)?
    .ok_or(GitFilesError::Absent)?;
    let time = |micros: i64| jiff::Timestamp::from_microsecond(micros).map_err(store_failed);
    let rows = sqlx::query(
        "SELECT version_seq, store_version_id, kind, coalesce(git_operation_id = $2, false) AS tied, \
                (extract(epoch FROM created_at) * 1000000)::bigint AS committed_us \
         FROM file_versions WHERE file_id = $1 ORDER BY version_seq NULLS LAST, created_at, id",
    )
    .bind(file_id)
    .bind(operation_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(store_failed)?;
    let mut all = Vec::with_capacity(rows.len());
    for row in rows {
        let version_seq: Option<i64> = row.try_get("version_seq").map_err(store_failed)?;
        let kind = match row.try_get::<&str, _>("kind").map_err(store_failed)? {
            "save" => TieKind::Save,
            "outside" => TieKind::Outside,
            "rename" => TieKind::Rename,
            _ => TieKind::Delete,
        };
        let name = match version_seq {
            Some(seq) => Some(VersionName::Seq(seq)),
            None => row
                .try_get::<Option<String>, _>("store_version_id")
                .map_err(store_failed)?
                .map(VersionName::Outside),
        };
        let object = match name {
            Some(name) => match versions::find(tx, file_id, &name)
                .await
                .map_err(store_failed)?
            {
                Lookup::Held { source, .. } => Some((source.key, source.store_version)),
                Lookup::Never | Lookup::Gone => None,
            },
            None => None,
        };
        all.push(TiedVersion {
            version_seq,
            kind,
            tied: row.try_get("tied").map_err(store_failed)?,
            committed_at: time(row.try_get("committed_us").map_err(store_failed)?)?,
            object,
        });
    }
    Ok(FileTies {
        version_token: file.try_get("version_token").map_err(store_failed)?,
        deleted_at: file
            .try_get::<Option<i64>, _>("deleted_us")
            .map_err(store_failed)?
            .map(time)
            .transpose()?,
        deleted_by_operation: file.try_get("deleted_by_operation").map_err(store_failed)?,
        versions: all,
    })
}

async fn rows_at(
    tx: &mut TenantTx,
    volume_id: Uuid,
    path: &str,
) -> Result<Vec<RowAt>, GitFilesError> {
    // A row with no committed write is no file.
    let rows: Vec<(Uuid, Uuid, bool)> = sqlx::query_as(
        "SELECT id, version_token, deleted_at IS NOT NULL FROM volume_files \
         WHERE volume_id = $1 AND path = $2 AND version_seq > 0 \
         ORDER BY deleted_at DESC NULLS FIRST, id",
    )
    .bind(volume_id)
    .bind(path)
    .fetch_all(&mut **tx)
    .await
    .map_err(store_failed)?;
    Ok(rows
        .into_iter()
        .map(|(file_id, version_token, deleted)| RowAt {
            file_id,
            version_token,
            deleted,
        })
        .collect())
}

impl<B: StorageBackend + 'static> GitFiles for CatalogGitFiles<B> {
    fn tied_cut<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        git: &'a dyn GitOperations,
        cut: &'a TiedCut<'a>,
    ) -> GitFuture<'a, TiedHandle> {
        Box::pin(tied_cut(tx, git, cut))
    }

    fn tied_delete<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        git: &'a dyn GitOperations,
        delete: &'a TiedDelete<'a>,
    ) -> GitFuture<'a, Before> {
        Box::pin(tied_delete(tx, git, delete))
    }

    fn commit_tied<'a>(
        &'a self,
        tenant: Tenant,
        git: &'a dyn GitOperations,
        file_id: Uuid,
        handle_id: Uuid,
    ) -> GitFuture<'a, CommittedFile> {
        Box::pin(async move {
            let at = Target {
                org_id: tenant.org_id,
                workspace_id: tenant.workspace_id,
                file_id,
                handle_id,
            };
            let (tx, done) =
                commit_read::commit_with(&self.store, &*self.backend, &at, None, Some(git))
                    .await
                    .map_err(commit_refused)?;
            tx.commit().await.map_err(store_failed)?;
            Ok(CommittedFile {
                file_id: done.file_id,
                version_token: done.version_token,
                version_seq: done.version_seq,
            })
        })
    }

    fn void_operation<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        operation_id: Uuid,
    ) -> GitFuture<'a, u64> {
        Box::pin(async move {
            let done = sqlx::query(
                "UPDATE file_write_handles SET state = 'void', ended_at = clock_timestamp(), \
                        updated_at = clock_timestamp(), version = version + 1 \
                 WHERE git_operation_id = $1 AND state = 'open'",
            )
            .bind(operation_id)
            .execute(&mut **tx)
            .await
            .map_err(store_failed)?;
            Ok(done.rows_affected())
        })
    }

    fn file_ties<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        file_id: Uuid,
        operation_id: Uuid,
    ) -> GitFuture<'a, FileTies> {
        Box::pin(file_ties(tx, file_id, operation_id))
    }

    fn rows_at<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        volume_id: Uuid,
        path: &'a str,
    ) -> GitFuture<'a, Vec<RowAt>> {
        Box::pin(rows_at(tx, volume_id, path))
    }
}
