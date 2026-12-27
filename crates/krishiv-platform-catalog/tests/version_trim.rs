// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The version trim on a real Postgres and a folder store: what a volume's retention keeps and removes.

use jiff::Timestamp;
use krishiv_platform_api::git::{CopyFolder, GitFuture, GitOperations, HeldVersion};
use krishiv_platform_catalog::volumes::version_trim::{self, Trimmed};
use krishiv_platform_store::TenantTx;
use uuid::Uuid;

#[expect(dead_code, reason = "the trim uses only part of the shared helpers")]
mod common;

use common::{Folder, TestResult, Vol, volume};

/// The `.versions/` key of the version `seq` of `file`.
fn key(file: Uuid, seq: i64) -> String {
    format!("w/v/1/.versions/{file}/s{seq}")
}

/// A Git module that holds these versions.
struct Holding(Vec<HeldVersion>);

impl GitOperations for Holding {
    fn operation_live<'a>(&'a self, _: &'a mut TenantTx, _: Uuid) -> GitFuture<'a, bool> {
        Box::pin(async { Ok(false) })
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
        Box::pin(async { Ok(self.0.clone()) })
    }
}

impl Vol {
    /// A live file whose head is the version `head`, or a file deleted `deleted` days ago.
    async fn file(
        &self,
        path: &str,
        head: i64,
        deleted: Option<i32>,
    ) -> Result<Uuid, Box<dyn std::error::Error>> {
        let id = Uuid::new_v4();
        let object = (deleted.is_none()).then(|| format!("w/v/1/{path}"));
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token, version_seq, \
                                       head_object, size, deleted_at, delete_done, created_by) \
             VALUES ($1, $2, $3, $4, $5, gen_random_uuid(), $6, $7, CASE WHEN $7::text IS NULL THEN NULL ELSE 1 END, \
                     now() - make_interval(days => $8), $8::int IS NOT NULL, $9)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(self.volume)
        .bind(path)
        .bind(head)
        .bind(object)
        .bind(deleted)
        .bind(self.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// The version `seq` of `file`, recorded `days` ago, with its object in `.versions/`.
    async fn version(
        &self,
        folder: &Folder,
        file: Uuid,
        seq: i64,
        days: i32,
        listed: Option<&str>,
    ) -> TestResult {
        folder.put(&key(file, seq), b"x")?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO file_versions (org_id, workspace_id, id, file_id, version_seq, kind, kept, state, \
                                        store_key, versions_key, store_version_id, created_at) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, 'outside', true, 'in_versions', 'w/v/1/k', $5, $6, \
                     now() - make_interval(days => $7))",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(file)
        .bind(seq)
        .bind(key(file, seq))
        .bind(listed)
        .bind(days)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A row of `file` recorded `days` ago with no object in `.versions/`: a rename, or a save still pending.
    async fn row(&self, file: Uuid, seq: i64, kind: &str, state: &str, days: i32) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO file_versions (org_id, workspace_id, id, file_id, version_seq, kind, kept, state, \
                                        store_key, source_key, created_at) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, $5 <> 'rename', $6, 'w/v/1/k', \
                     CASE WHEN $5 = 'rename' THEN 'w/v/1/j' END, now() - make_interval(days => $7))",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(file)
        .bind(seq)
        .bind(kind)
        .bind(state)
        .bind(days)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The version numbers of `file` that still have their `.versions/` key.
    async fn held(&self, file: Uuid) -> Result<Vec<i64>, Box<dyn std::error::Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let held = sqlx::query_scalar(
            "SELECT version_seq FROM file_versions WHERE file_id = $1 AND versions_key IS NOT NULL ORDER BY 1",
        )
        .bind(file)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(held)
    }

    /// Sets the volume's retention.
    async fn keep(&self, versions: i32, days: i32) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "UPDATE volumes SET versions_keep = $1, versions_keep_days = $2 WHERE object_id = $3",
        )
        .bind(versions)
        .bind(days)
        .bind(self.volume)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn trim(&self, folder: &Folder) -> Result<Trimmed, Box<dyn std::error::Error>> {
        self.trim_with(folder, None).await
    }

    async fn trim_with(
        &self,
        folder: &Folder,
        git: Option<&dyn GitOperations>,
    ) -> Result<Trimmed, Box<dyn std::error::Error>> {
        let now = Timestamp::now();
        Ok(version_trim::trim(
            &self.db.store,
            self.org,
            self.ws,
            self.volume,
            &folder.backend,
            git,
            now,
        )
        .await?)
    }
}

#[tokio::test]
async fn a_version_past_either_limit_goes_and_the_live_head_stays() -> TestResult {
    let vol = volume().await?;
    let folder = Folder::new();
    vol.keep(2, 10).await?;
    let many = vol.file("many", 3, None).await?;
    for (seq, days) in [(1, 3), (2, 2), (3, 1)] {
        vol.version(&folder, many, seq, days, None).await?;
    }
    let old = vol.file("old", 2, None).await?;
    vol.version(&folder, old, 1, 40, None).await?;
    vol.version(&folder, old, 2, 20, None).await?;

    assert_eq!(vol.trim(&folder).await?.versions, 2);
    assert_eq!(vol.held(many).await?, [2, 3]);
    assert_eq!(vol.held(old).await?, [2]);
    assert!(!folder.root.join(key(many, 1)).exists());
    assert!(folder.root.join(key(many, 2)).exists());
    Ok(())
}

#[tokio::test]
async fn a_version_ages_from_when_it_was_replaced() -> TestResult {
    let vol = volume().await?;
    let folder = Folder::new();
    vol.keep(30, 30).await?;
    let file = vol.file("f", 3, None).await?;
    for (seq, days) in [(1, 90), (2, 40), (3, 1)] {
        vol.version(&folder, file, seq, days, None).await?;
    }

    assert_eq!(vol.trim(&folder).await?.versions, 1);
    assert_eq!(vol.held(file).await?, [2, 3]);
    Ok(())
}

#[tokio::test]
async fn a_rename_does_not_replace_a_version() -> TestResult {
    let vol = volume().await?;
    let folder = Folder::new();
    vol.keep(30, 30).await?;
    let file = vol.file("f", 3, None).await?;
    vol.version(&folder, file, 1, 90, None).await?;
    vol.row(file, 2, "rename", "copied", 60).await?;
    vol.version(&folder, file, 3, 0, None).await?;

    assert_eq!(vol.trim(&folder).await?.versions, 0);
    assert_eq!(vol.held(file).await?, [1, 3]);
    Ok(())
}

#[tokio::test]
async fn a_pending_save_replaces_a_version_from_its_record() -> TestResult {
    let vol = volume().await?;
    let folder = Folder::new();
    vol.keep(30, 30).await?;
    let file = vol.file("f", 2, None).await?;
    vol.version(&folder, file, 1, 90, None).await?;
    vol.row(file, 2, "outside", "pending", 0).await?;

    assert_eq!(vol.trim(&folder).await?.versions, 0);
    assert_eq!(vol.held(file).await?, [1]);
    Ok(())
}

#[tokio::test]
async fn a_deleted_file_keeps_its_last_version_for_30_days() -> TestResult {
    let vol = volume().await?;
    let folder = Folder::new();
    vol.keep(30, 1).await?;
    let recent = vol.file("recent", 1, Some(29)).await?;
    vol.version(&folder, recent, 1, 29, None).await?;
    let gone = vol.file("gone", 1, Some(31)).await?;
    vol.version(&folder, gone, 1, 31, None).await?;

    let trimmed = vol.trim(&folder).await?;
    assert_eq!((trimmed.versions, trimmed.files), (1, 1));
    assert_eq!(vol.held(recent).await?, [1]);
    assert!(vol.held(gone).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_held_version_and_its_deleted_file_stay() -> TestResult {
    let vol = volume().await?;
    let folder = Folder::new();
    let gone = vol.file("gone", 2, Some(31)).await?;
    vol.version(&folder, gone, 1, 40, None).await?;
    vol.version(&folder, gone, 2, 31, None).await?;
    let git = Holding(vec![HeldVersion {
        file_id: gone,
        version_seq: 1,
    }]);

    let trimmed = vol.trim_with(&folder, Some(&git)).await?;
    assert_eq!((trimmed.versions, trimmed.files), (1, 0));
    assert_eq!(vol.held(gone).await?, [1]);
    Ok(())
}

#[tokio::test]
async fn a_version_the_bucket_lists_keeps_its_row() -> TestResult {
    let vol = volume().await?;
    let folder = Folder::new();
    vol.keep(1, 30).await?;
    let file = vol.file("f", 2, None).await?;
    vol.version(&folder, file, 1, 2, Some("v1")).await?;
    vol.version(&folder, file, 2, 1, None).await?;

    assert_eq!(vol.trim(&folder).await?.versions, 1);
    assert_eq!(vol.held(file).await?, [2]);
    let mut tx = vol.db.store.workspace(vol.org, vol.ws).await?;
    let decided: bool = sqlx::query_scalar(
        "SELECT keeper_decided_at IS NOT NULL FROM file_versions WHERE store_version_id = 'v1'",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    assert!(decided);
    Ok(())
}
