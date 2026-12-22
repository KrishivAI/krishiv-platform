// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The writes that put a lost Git operation's files back, and a `take`: the catalog's [`GitPutBack`].
//!
//! Each runs in **two steps**. The first, outside any transaction of the Git module's, cuts the handle, makes the
//! copy inside the store and reads the path; an outside write or delete it finds is adopted and makes the write a
//! loser ([`GitFilesError::Changed`]). The second commits in the transaction the Git module passes, which holds the
//! path's record row: the handle row, the live file row at the path, then the deleted row an undelete brings back.
//! A loser changes nothing; its staging object is the ordinary abandoned-handle cleanup.
//!
//! The four put-back writes go through a handle with the copy owner's principal, no Git operation (it is lost) and
//! the `put_back` flag, so the schema's quota does not refuse them; their bytes still count. A `take` is the person's
//! write and is checked against the quota like any other.

use krishiv_platform_api::git::{
    GitFilesError, GitFuture, GitPutBack, Prepared, PutBack, Source, Take, Tenant,
};
use krishiv_platform_ext::storage::{CopyRequest, Prefix, StorageBackend, StorageError};
use krishiv_platform_store::{Store, TenantTx};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::quota;
use crate::volumes::FilePath;
use crate::volumes::commit_read::{self, StagedObject, Target};
use crate::volumes::files;
use crate::volumes::git::{CatalogGitFiles, commit_refused, refused, store_failed};
use crate::volumes::handles::{self, Handle, HandleError, key_at};
use crate::volumes::hidden::WORKSPACE_SCHEMA;
use crate::volumes::restore::{self, RestoreError};
use crate::volumes::versions::{self, Lookup, VersionName};

/// The hidden volume that holds a merging copy's conflict sides.
const GIT_REPOSITORIES: &str = "__git_repositories";

/// What the first step leaves for the second; only this module reads it out of [`Prepared`].
#[derive(Debug)]
enum Step {
    /// The recorded version is the file's head already: the second step only checks that the token still is.
    Head { file_id: Uuid, token: Uuid },
    /// A `take` of an absent side at a path with no file: nothing to write.
    Nothing,
    /// A delete conditional on the judged token.
    Delete {
        volume_id: Uuid,
        path: FilePath,
        if_version: Uuid,
        principal_id: Uuid,
    },
    /// A staged copy to commit, onto the live file or, with `undelete`, onto the deleted one.
    Commit {
        file_id: Uuid,
        handle_id: Uuid,
        staged: StagedObject,
        undelete: Option<Undelete>,
    },
}

/// The second step of an undelete.
#[derive(Debug)]
struct Undelete {
    volume_id: Uuid,
    /// The object at the path is the one adopted behind the delete, which the copy worker replaces.
    replaces: bool,
    /// The operation's own live file at the path, deleted first: its path, its judged token and who deletes.
    first: Option<(FilePath, Uuid, Uuid)>,
}

/// A `Prepared` that no step of this module made.
#[derive(Debug, thiserror::Error)]
#[error("the prepared write was not made by this catalog")]
struct Foreign;

/// The refusal of the put-back's protocol for a refusal of a restore.
fn lost(e: RestoreError) -> GitFilesError {
    match e {
        // The held version's bytes are kept for the put-back, so this is no state the Git module judged.
        RestoreError::NotVersioned | RestoreError::VersionGone => GitFilesError::Absent,
        RestoreError::NotDeleted => GitFilesError::Changed,
        RestoreError::Busy => GitFilesError::Busy,
        RestoreError::Commit(e) => commit_refused(e),
        e @ RestoreError::TooLarge => store_failed(e),
    }
}

/// The location of a volume that is not dropped, locked as a cut locks it: a drop waits, or makes this find nothing.
async fn live_volume(
    conn: &mut PgConnection,
    volume_id: Uuid,
) -> Result<(String, bool), RestoreError> {
    let row = sqlx::query(
        "SELECT v.location, v.versions FROM volumes v JOIN objects o \
         ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
         WHERE v.object_id = $1 AND o.deleted_at IS NULL FOR SHARE OF o",
    )
    .bind(volume_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(HandleError::Absent)?;
    Ok((row.try_get("location")?, row.try_get("versions")?))
}

/// [`live_volume`] of a volume that keeps versions: only those have earlier bytes to copy.
async fn versioned_volume(
    conn: &mut PgConnection,
    volume_id: Uuid,
) -> Result<String, RestoreError> {
    match live_volume(conn, volume_id).await? {
        (location, true) => Ok(location),
        (_, false) => Err(RestoreError::NotVersioned),
    }
}

/// The bytes of `version` of `file_id`.
async fn held(
    conn: &mut PgConnection,
    file_id: Uuid,
    version: &VersionName,
) -> Result<(versions::Source, bool), RestoreError> {
    match versions::find(conn, file_id, version).await? {
        Lookup::Never => Err(HandleError::Absent.into()),
        Lookup::Gone => Err(RestoreError::VersionGone),
        Lookup::Held { source, head } => Ok((source, head)),
    }
}

/// The copy of `version` into the handle's staging key, then read (i), and read (ii) where the file is live. On a
/// refusal the handle is ended.
async fn fill<B: StorageBackend>(
    store: &Store,
    backend: &B,
    at: &Target,
    version: &VersionName,
    handle: &Handle,
    source: &versions::Source,
    live: bool,
) -> Result<StagedObject, RestoreError> {
    let done: Result<StagedObject, RestoreError> = async {
        restore::copy(store, backend, at, version, &handle.staging_key, source).await?;
        Ok(if live {
            commit_read::reads(store, backend, at, None).await?
        } else {
            commit_read::read_staged(backend, &handle.staging_key).await?
        })
    }
    .await;
    if done.is_err() {
        restore::abandon(store, backend, at, &handle.staging_key).await;
    }
    done
}

const fn target(tenant: Tenant, handle: &Handle) -> Target {
    Target {
        org_id: tenant.org_id,
        workspace_id: tenant.workspace_id,
        file_id: handle.file_id,
        handle_id: handle.id,
    }
}

/// The restore: the live file gets the recorded version's content again.
async fn prepare_restore<B: StorageBackend>(
    files: &CatalogGitFiles<B>,
    tenant: Tenant,
    volume_id: Uuid,
    principal_id: Uuid,
    from: Source,
    if_version: Uuid,
) -> Result<Step, RestoreError> {
    let mut tx = files
        .store
        .workspace(tenant.org_id, tenant.workspace_id)
        .await?;
    let location = versioned_volume(&mut tx, volume_id).await?;
    let token: Uuid = sqlx::query_scalar(
        "SELECT version_token FROM volume_files \
         WHERE id = $1 AND volume_id = $2 AND deleted_at IS NULL AND head_object IS NOT NULL FOR SHARE",
    )
    .bind(from.file_id)
    .bind(volume_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(HandleError::Absent)?;
    if token != if_version {
        return Err(HandleError::Changed.into());
    }
    let version = VersionName::Seq(from.version_seq);
    let (source, head) = held(&mut tx, from.file_id, &version).await?;
    if head {
        let row = sqlx::query(
            "SELECT path, head_object, copied_etag, version_seq FROM volume_files WHERE id = $1",
        )
        .bind(from.file_id)
        .fetch_one(&mut *tx)
        .await?;
        let path: String = row.try_get("path")?;
        let at = commit_read::HeadRow {
            staging_key: String::new(),
            path_key: format!("{}/{path}", location.trim_end_matches('/')),
            head_object: row.try_get("head_object")?,
            copied_etag: row.try_get("copied_etag")?,
            version_seq: row.try_get("version_seq")?,
        };
        tx.commit().await?;
        // Read (ii) of the path, as every commit does: the token alone does not see a write outside the platform.
        let find = commit_read::read_path(&*files.backend, &at).await?;
        if find != commit_read::PathFind::Unchanged {
            let mut tx = files
                .store
                .workspace(tenant.org_id, tenant.workspace_id)
                .await?;
            let adopted = commit_read::adopt(&mut tx, from.file_id, &at, &find).await?;
            tx.commit().await?;
            if adopted {
                return Err(HandleError::Changed.into());
            }
        }
        return Ok(Step::Head {
            file_id: from.file_id,
            token,
        });
    }
    let handle = handles::cut_copy(
        &mut tx,
        from.file_id,
        principal_id,
        if_version,
        &location,
        &source.key,
        true,
    )
    .await?;
    tx.commit().await?;
    let at = target(tenant, &handle);
    let staged = fill(
        &files.store,
        &*files.backend,
        &at,
        &version,
        &handle,
        &source,
        true,
    )
    .await?;
    Ok(Step::Commit {
        file_id: at.file_id,
        handle_id: at.handle_id,
        staged,
        undelete: None,
    })
}

/// The undelete: the deleted file comes back with its newest version that has bytes, on the judged token of the
/// path's live file, which is the operation's own and is deleted first, or on the path having none.
async fn prepare_undelete<B: StorageBackend>(
    files: &CatalogGitFiles<B>,
    tenant: Tenant,
    volume_id: Uuid,
    principal_id: Uuid,
    file_id: Uuid,
    if_version: Option<Uuid>,
    replaces: Option<Uuid>,
) -> Result<Step, RestoreError> {
    let mut tx = files
        .store
        .workspace(tenant.org_id, tenant.workspace_id)
        .await?;
    let location = versioned_volume(&mut tx, volume_id).await?;
    let row = sqlx::query(
        "SELECT path, version_token, copied_etag, deleted_at IS NOT NULL AS deleted, delete_done FROM volume_files \
         WHERE id = $1 AND volume_id = $2 AND head_object IS NOT NULL FOR SHARE",
    )
    .bind(file_id)
    .bind(volume_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(HandleError::Absent)?;
    if !row.try_get::<bool, _>("deleted")? {
        return Err(RestoreError::NotDeleted);
    }
    if !row.try_get::<bool, _>("delete_done")? {
        return Err(RestoreError::Busy);
    }
    let path =
        FilePath::new(&row.try_get::<String, _>("path")?).map_err(|_| HandleError::Absent)?;
    let path_key = key_at(&location, &path);
    // Read without a lock: the commit judges it again, the live row first; a lock here, after the deleted row's,
    // would take the two in the opposite order.
    let live: Option<(Uuid, Uuid, Option<String>)> = sqlx::query_as(
        "SELECT id, version_token, copied_etag FROM volume_files \
         WHERE volume_id = $1 AND path = $2 AND deleted_at IS NULL AND version_seq > 0",
    )
    .bind(volume_id)
    .bind(path.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    let (first, live_etag) = match (live, if_version, replaces) {
        (None, None, None) => (None, None),
        (Some((id, token, etag)), Some(judged), Some(own)) if id == own && token == judged => {
            (Some((path.clone(), judged, principal_id)), etag)
        }
        _ => return Err(HandleError::Changed.into()),
    };
    // Another file deleted at the path or moved away from it whose object is still there: the store step is due.
    let waiting: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM volume_files WHERE volume_id = $1 AND path = $2 AND id <> $3 \
                                                    AND deleted_at IS NOT NULL AND NOT delete_done) \
             OR EXISTS (SELECT 1 FROM file_versions WHERE state = 'pending' AND kind = 'rename' \
                                                    AND source_key = $4)",
    )
    .bind(volume_id)
    .bind(path.as_str())
    .bind(file_id)
    .bind(&path_key)
    .fetch_one(&mut *tx)
    .await?;
    if waiting {
        return Err(RestoreError::Busy);
    }
    let seqs: Vec<i64> = sqlx::query_scalar(
        "SELECT version_seq FROM file_versions \
         WHERE file_id = $1 AND kind IN ('save', 'outside') AND version_seq IS NOT NULL \
         ORDER BY version_seq DESC",
    )
    .bind(file_id)
    .fetch_all(&mut *tx)
    .await?;
    let mut found = None;
    for seq in seqs {
        let version = VersionName::Seq(seq);
        if let Lookup::Held { source, .. } = versions::find(&mut tx, file_id, &version).await? {
            found = Some((version, source));
            break;
        }
    }
    let (version, source) = found.ok_or(RestoreError::VersionGone)?;
    let deleted_token: Uuid = row.try_get("version_token")?;
    let left: Option<String> = row.try_get("copied_etag")?;
    let handle = handles::cut_copy(
        &mut tx,
        file_id,
        principal_id,
        deleted_token,
        &location,
        &source.key,
        true,
    )
    .await?;
    tx.commit().await?;
    let at = target(tenant, &handle);
    let staged = fill(
        &files.store,
        &*files.backend,
        &at,
        &version,
        &handle,
        &source,
        false,
    )
    .await?;
    // The path as it is now: empty, the object of the live file deleted first, or the one adopted behind the delete.
    let stat = files.backend.stat(&Prefix::key(&path_key)?).await;
    let replaces = match stat {
        Ok(None) => Ok(false),
        Ok(Some(object))
            if first.is_some() && live_etag.as_deref() == Some(object.etag.as_str()) =>
        {
            Ok(false)
        }
        Ok(Some(object)) if first.is_none() && left.as_deref() == Some(object.etag.as_str()) => {
            Ok(true)
        }
        Ok(Some(_)) => Err(RestoreError::from(HandleError::Changed)),
        Err(e) => Err(e.into()),
    };
    let replaces = match replaces {
        Ok(replaces) => replaces,
        Err(e) => {
            restore::abandon(&files.store, &*files.backend, &at, &handle.staging_key).await;
            return Err(e);
        }
    };
    Ok(Step::Commit {
        file_id,
        handle_id: handle.id,
        staged,
        undelete: Some(Undelete {
            volume_id,
            replaces,
            first,
        }),
    })
}

/// The recovery create: a new file at a free path whose first version is a version of a deleted file of the volume.
async fn prepare_create<B: StorageBackend>(
    files: &CatalogGitFiles<B>,
    tenant: Tenant,
    volume_id: Uuid,
    principal_id: Uuid,
    path: &str,
    from: Source,
) -> Result<Step, GitFilesError> {
    let path = FilePath::new(path).map_err(|_| GitFilesError::Path)?;
    if !path.visible() {
        return Err(GitFilesError::Path);
    }
    let prepared: Result<Step, RestoreError> = async {
        let mut tx = files.store.workspace(tenant.org_id, tenant.workspace_id).await?;
        let location = versioned_volume(&mut tx, volume_id).await?;
        let deleted: bool = sqlx::query_scalar(
            "SELECT deleted_at IS NOT NULL FROM volume_files WHERE id = $1 AND volume_id = $2 FOR SHARE",
        )
        .bind(from.file_id)
        .bind(volume_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(HandleError::Absent)?;
        if !deleted {
            return Err(RestoreError::NotDeleted);
        }
        let version = VersionName::Seq(from.version_seq);
        let (source, _) = held(&mut tx, from.file_id, &version).await?;
        let handle = handles::cut_new_copy(
            &mut tx,
            volume_id,
            &path,
            principal_id,
            &location,
            &source.key,
            true,
        )
        .await?;
        tx.commit().await?;
        // The copy is judged by the deleted file's version row; the commit is the new file's.
        let from_at = Target {
            file_id: from.file_id,
            ..target(tenant, &handle)
        };
        let at = target(tenant, &handle);
        let copied =
            restore::copy(&files.store, &*files.backend, &from_at, &version, &handle.staging_key, &source)
                .await;
        let staged = match copied {
            Ok(()) => commit_read::reads(&files.store, &*files.backend, &at, None)
                .await
                .map_err(RestoreError::from),
            Err(e) => Err(e),
        };
        match staged {
            Ok(staged) => Ok(Step::Commit {
                file_id: at.file_id,
                handle_id: at.handle_id,
                staged,
                undelete: None,
            }),
            Err(e) => {
                restore::abandon(&files.store, &*files.backend, &at, &handle.staging_key).await;
                Err(e)
            }
        }
    }
    .await;
    prepared.map_err(lost)
}

/// A `take`: the side object becomes the work-tree path's new version (a new file when the path has none); no side
/// deletes the path. A named side that is not in the store is refused: a lost upload must not read as a delete.
async fn prepare_take<B: StorageBackend>(
    files: &CatalogGitFiles<B>,
    tenant: Tenant,
    take: &Take<'_>,
) -> Result<Step, GitFilesError> {
    let path = FilePath::new(take.path).map_err(|_| GitFilesError::Path)?;
    let side = take
        .side_key
        .map(|key| FilePath::new(key).map_err(|_| GitFilesError::Path))
        .transpose()?;
    if !path.visible() {
        return Err(GitFilesError::Path);
    }
    let prepared: Result<Step, RestoreError> = async {
        let Some(side) = side else {
            return Ok(match take.if_version {
                Some(if_version) => Step::Delete {
                    volume_id: take.volume_id,
                    path: path.clone(),
                    if_version,
                    principal_id: take.principal_id,
                },
                None => Step::Nothing,
            });
        };
        let mut tx = files.store.workspace(tenant.org_id, tenant.workspace_id).await?;
        let sides: String = sqlx::query_scalar(
            "SELECT v.location FROM volumes v \
             JOIN objects o ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
             JOIN schemas s ON (s.org_id, s.workspace_id, s.id) = (o.org_id, o.workspace_id, o.schema_id) \
             WHERE o.name = $1 AND s.name = $2 AND o.deleted_at IS NULL",
        )
        .bind(GIT_REPOSITORIES)
        .bind(WORKSPACE_SCHEMA)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(HandleError::Absent)?;
        tx.commit().await?;
        let side_key = key_at(&sides, &side);
        let object = files
            .backend
            .stat(&Prefix::key(&side_key)?)
            .await?
            .ok_or(HandleError::Absent)?;
        let mut tx = files.store.workspace(tenant.org_id, tenant.workspace_id).await?;
        let (location, _) = live_volume(&mut tx, take.volume_id).await?;
        let handle = match take.if_version {
            Some(if_version) => {
                let file_id: Uuid = sqlx::query_scalar(
                    "SELECT id FROM volume_files \
                     WHERE volume_id = $1 AND path = $2 AND deleted_at IS NULL AND version_token = $3 \
                       AND version_seq > 0 FOR SHARE",
                )
                .bind(take.volume_id)
                .bind(path.as_str())
                .bind(if_version)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(HandleError::Changed)?;
                handles::cut_copy(
                    &mut tx,
                    file_id,
                    take.principal_id,
                    if_version,
                    &location,
                    &side_key,
                    false,
                )
                .await?
            }
            None => {
                handles::cut_new_copy(
                    &mut tx,
                    take.volume_id,
                    &path,
                    take.principal_id,
                    &location,
                    &side_key,
                    false,
                )
                .await?
            }
        };
        tx.commit().await?;
        let at = target(tenant, &handle);
        let staged: Result<StagedObject, RestoreError> = async {
            let mut request = CopyRequest::new(Prefix::key(&side_key)?, Prefix::key(&handle.staging_key)?);
            request.source_etag = Some(object.etag.clone());
            match files.backend.copy_with(&request).await {
                // Only this call writes the key, so an object there is its copy; the commit's read decides.
                Ok(_) | Err(StorageError::AlreadyExists { .. }) => {}
                Err(e) if e.write_is_unknown() => {}
                Err(StorageError::TooLargeToCopy { .. }) => return Err(RestoreError::TooLarge),
                Err(e) => return Err(e.into()),
            }
            Ok(commit_read::reads(&files.store, &*files.backend, &at, None).await?)
        }
        .await;
        match staged {
            Ok(staged) => Ok(Step::Commit {
                file_id: at.file_id,
                handle_id: at.handle_id,
                staged,
                undelete: None,
            }),
            Err(e) => {
                restore::abandon(&files.store, &*files.backend, &at, &handle.staging_key).await;
                Err(e)
            }
        }
    }
    .await;
    prepared.map_err(lost)
}

/// The second step, in the Git module's transaction.
async fn commit_step(tx: &mut TenantTx, step: Step) -> Result<(), GitFilesError> {
    match step {
        Step::Nothing => Ok(()),
        Step::Head { file_id, token } => {
            let now: Option<Uuid> = sqlx::query_scalar(
                "SELECT version_token FROM volume_files WHERE id = $1 AND deleted_at IS NULL FOR SHARE",
            )
            .bind(file_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(store_failed)?;
            if now == Some(token) {
                Ok(())
            } else {
                Err(GitFilesError::Changed)
            }
        }
        Step::Delete {
            volume_id,
            path,
            if_version,
            principal_id,
        } => files::delete(tx, volume_id, &path, if_version, principal_id)
            .await
            .map(|_| ())
            .map_err(refused),
        Step::Commit {
            file_id,
            handle_id,
            staged,
            undelete: None,
        } => handles::commit(tx, file_id, handle_id, &staged.as_staged())
            .await
            .map(|_| ())
            .map_err(refused),
        Step::Commit {
            file_id,
            handle_id,
            staged,
            undelete: Some(undelete),
        } => {
            if let Some((path, if_version, principal_id)) = &undelete.first {
                // Every file transaction takes the schema's row first, and the put-back the handle before the live
                // file: the commit below takes both again.
                quota::lock_of(tx, undelete.volume_id)
                    .await
                    .map_err(store_failed)?
                    .ok_or(GitFilesError::Absent)?;
                sqlx::query("SELECT 1 FROM file_write_handles WHERE id = $1 FOR UPDATE")
                    .bind(handle_id)
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(store_failed)?
                    .ok_or(GitFilesError::Ended)?;
                files::delete(tx, undelete.volume_id, path, *if_version, *principal_id)
                    .await
                    .map_err(refused)?;
            }
            handles::commit_undelete(
                tx,
                file_id,
                handle_id,
                &staged.as_staged(),
                undelete.replaces,
            )
            .await
            .map(|_| ())
            .map_err(refused)
        }
    }
}

fn prepared(step: Step) -> Prepared {
    Prepared(Box::new(step))
}

impl<B: StorageBackend + 'static> GitPutBack for CatalogGitFiles<B> {
    fn prepare_put_back<'a>(
        &'a self,
        tenant: Tenant,
        volume_id: Uuid,
        principal_id: Uuid,
        write: &'a PutBack<'a>,
    ) -> GitFuture<'a, Prepared> {
        Box::pin(async move {
            let step = match *write {
                PutBack::Restore { from, if_version } => {
                    prepare_restore(self, tenant, volume_id, principal_id, from, if_version)
                        .await
                        .map_err(lost)?
                }
                PutBack::Delete { path, if_version } => Step::Delete {
                    volume_id,
                    path: FilePath::new(path).map_err(|_| GitFilesError::Path)?,
                    if_version,
                    principal_id,
                },
                PutBack::Undelete {
                    file_id,
                    if_version,
                    replaces,
                } => prepare_undelete(
                    self,
                    tenant,
                    volume_id,
                    principal_id,
                    file_id,
                    if_version,
                    replaces,
                )
                .await
                .map_err(lost)?,
                PutBack::Create { path, from } => {
                    prepare_create(self, tenant, volume_id, principal_id, path, from).await?
                }
            };
            Ok(prepared(step))
        })
    }

    fn prepare_take<'a>(&'a self, tenant: Tenant, take: &'a Take<'a>) -> GitFuture<'a, Prepared> {
        Box::pin(async move { Ok(prepared(prepare_take(self, tenant, take).await?)) })
    }

    fn commit_prepared<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        prepared: Prepared,
    ) -> GitFuture<'a, ()> {
        Box::pin(async move {
            let step = prepared
                .0
                .downcast::<Step>()
                .map_err(|_| store_failed(Foreign))?;
            commit_step(tx, *step).await
        })
    }
}
