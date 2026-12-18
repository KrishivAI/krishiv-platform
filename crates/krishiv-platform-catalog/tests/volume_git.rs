// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The writes of a Git working copy on a real Postgres and a folder store: a tie holds only while its operation
//! lives.

use std::collections::HashSet;
use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use krishiv_platform_api::git::{
    CopyFolder, GitFiles, GitFilesError, GitFuture, GitOperations, HeldVersion, Tenant, TieKind,
    TiedCut, TiedDelete, TiedHandle,
};
use krishiv_platform_catalog::volumes::git::CatalogGitFiles;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_store::TenantTx;
use uuid::Uuid;

mod common;

use common::{Folder, TestResult, Vol, volume};

/// The Git module: the operations that live.
#[derive(Default)]
struct Ops(Mutex<HashSet<Uuid>>);

impl Ops {
    fn start(&self) -> Uuid {
        let id = Uuid::new_v4();
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id);
        id
    }

    fn lose(&self, id: Uuid) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
    }
}

impl GitOperations for Ops {
    fn operation_live<'a>(&'a self, _: &'a mut TenantTx, id: Uuid) -> GitFuture<'a, bool> {
        let live = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&id);
        Box::pin(async move { Ok(live) })
    }

    fn copy_folder<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: Uuid,
        _: &'a str,
    ) -> GitFuture<'a, Option<CopyFolder>> {
        Box::pin(async { Ok(None) })
    }

    fn copy_folder_moved<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: Uuid,
        _: &'a str,
    ) -> GitFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn has_copy_under<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: Uuid,
        _: &'a str,
    ) -> GitFuture<'a, bool> {
        Box::pin(async { Ok(false) })
    }

    fn held_versions<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: Uuid,
    ) -> GitFuture<'a, Vec<HeldVersion>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct Fixture {
    v: Vol,
    folder: Folder,
    ops: Ops,
    files: CatalogGitFiles<FolderBackend>,
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let v = volume().await?;
    let folder = Folder::new();
    let backend = Arc::new(folder.backend.clone());
    let files = CatalogGitFiles::new(v.db.store.clone(), backend);
    Ok(Fixture {
        v,
        folder,
        ops: Ops::default(),
        files,
    })
}

impl Fixture {
    async fn tx(&self) -> Result<TenantTx, Box<dyn Error>> {
        Ok(self.v.db.store.workspace(self.v.org, self.v.ws).await?)
    }

    fn tenant(&self) -> Tenant {
        Tenant {
            org_id: self.v.org,
            workspace_id: self.v.ws,
        }
    }

    async fn cut(
        &self,
        operation_id: Uuid,
        path: &str,
        if_version: Option<Uuid>,
    ) -> Result<TiedHandle, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let cut = TiedCut {
            operation_id,
            volume_id: self.v.volume,
            path,
            principal_id: self.v.person,
            if_version,
            lifetime: Duration::from_mins(1),
        };
        let handle = self.files.tied_cut(&mut tx, &self.ops, &cut).await?;
        tx.commit().await?;
        Ok(handle)
    }

    /// Fills the staging key and commits.
    async fn commit(&self, file: Uuid, handle: &TiedHandle) -> Result<(Uuid, i64), Box<dyn Error>> {
        self.folder.put(&handle.staging_key, b"abc")?;
        let done = self
            .files
            .commit_tied(self.tenant(), &self.ops, file, handle.handle_id)
            .await?;
        Ok((done.version_token, done.version_seq))
    }

    async fn file_of(&self, handle: &TiedHandle) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        Ok(
            sqlx::query_scalar("SELECT file_id FROM file_write_handles WHERE id = $1")
                .bind(handle.handle_id)
                .fetch_one(&mut *tx)
                .await?,
        )
    }
}

fn refusal<T>(result: Result<T, Box<dyn Error>>) -> &'static str {
    result
        .err()
        .and_then(|e| e.downcast::<GitFilesError>().ok())
        .and_then(|e| e.class())
        .unwrap_or("no class")
}

#[tokio::test]
async fn a_tied_write_and_delete_are_read_back_with_their_tie() -> TestResult {
    let f = fixture().await?;
    let op = f.ops.start();
    let first = f.cut(op, "git/repo/a.txt", None).await?;
    assert_eq!(first.before, None, "a new file");
    let file = f.file_of(&first).await?;
    let (token, seq) = f.commit(file, &first).await?;
    assert_eq!(seq, 1);

    let mut tx = f.tx().await?;
    let ties = f.files.file_ties(&mut tx, file, op).await?;
    assert_eq!(ties.version_token, token);
    let [version] = &ties.versions[..] else {
        return Err("one version".into());
    };
    assert_eq!(
        (version.version_seq, version.kind, version.tied),
        (Some(1), TieKind::Save, true)
    );
    assert!(
        version.object.is_some(),
        "a pending version's bytes are held"
    );
    let other = f.files.file_ties(&mut tx, file, Uuid::new_v4()).await?;
    assert!(!other.versions[0].tied, "not another operation's");

    let delete = TiedDelete {
        operation_id: op,
        volume_id: f.v.volume,
        path: "git/repo/a.txt",
        if_version: token,
        principal_id: f.v.person,
    };
    let before = f.files.tied_delete(&mut tx, &f.ops, &delete).await?;
    assert_eq!((before.file_id, before.version_seq), (file, 1));
    let ties = f.files.file_ties(&mut tx, file, op).await?;
    assert_eq!(ties.deleted_by_operation, Some(op));
    assert!(ties.deleted_at.is_some());
    let rows = f
        .files
        .rows_at(&mut tx, f.v.volume, "git/repo/a.txt")
        .await?;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].deleted);
    Ok(())
}

#[tokio::test]
async fn a_lost_operation_cuts_deletes_and_commits_nothing() -> TestResult {
    let f = fixture().await?;
    let op = f.ops.start();
    let written = f.cut(op, "git/repo/a.txt", None).await?;
    let file = f.file_of(&written).await?;
    let (token, _) = f.commit(file, &written).await?;
    let open = f.cut(op, "git/repo/a.txt", Some(token)).await?;
    assert_eq!(open.before.map(|b| b.version_seq), Some(1));
    f.ops.lose(op);

    assert_eq!(
        refusal(f.commit(file, &open).await),
        "KRISHIV_FILE_HANDLE_ENDED"
    );
    assert_eq!(
        refusal(f.cut(op, "git/repo/b.txt", None).await),
        "KRISHIV_GIT_OPERATION_LOST"
    );
    let mut tx = f.tx().await?;
    let delete = TiedDelete {
        operation_id: op,
        volume_id: f.v.volume,
        path: "git/repo/a.txt",
        if_version: token,
        principal_id: f.v.person,
    };
    assert!(matches!(
        f.files.tied_delete(&mut tx, &f.ops, &delete).await,
        Err(GitFilesError::OperationLost)
    ));
    assert!(
        f.files
            .rows_at(&mut tx, f.v.volume, "git/repo/b.txt")
            .await?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn voiding_an_operation_ends_its_open_handles_only() -> TestResult {
    let f = fixture().await?;
    let (op, other) = (f.ops.start(), f.ops.start());
    let a = f.cut(op, "git/repo/a.txt", None).await?;
    let b = f.cut(other, "git/repo/b.txt", None).await?;
    let (file_a, file_b) = (f.file_of(&a).await?, f.file_of(&b).await?);
    let mut tx = f.tx().await?;
    assert_eq!(f.files.void_operation(&mut tx, op).await?, 1);
    tx.commit().await?;
    assert_eq!(
        refusal(f.commit(file_a, &a).await),
        "KRISHIV_FILE_HANDLE_ENDED"
    );
    assert_eq!(f.commit(file_b, &b).await?.1, 1);
    Ok(())
}

#[tokio::test]
async fn an_outside_delete_refuses_a_tied_commit() -> TestResult {
    let f = fixture().await?;
    let op = f.ops.start();
    let written = f.cut(op, "a.txt", None).await?;
    let file = f.file_of(&written).await?;
    let (token, _) = f.commit(file, &written).await?;
    // The copy worker's step, by hand: the head is the path's object.
    f.folder.put("w/v/1/a.txt", b"abc")?;
    let mut tx = f.tx().await?;
    sqlx::query(
        "UPDATE volume_files SET head_object = 'w/v/1/a.txt', copied_etag = 'e' WHERE id = $1",
    )
    .bind(file)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let next = f.cut(op, "a.txt", Some(token)).await?;
    f.folder.remove("w/v/1/a.txt")?;
    assert_eq!(refusal(f.commit(file, &next).await), "KRISHIV_FILE_CHANGED");
    Ok(())
}
