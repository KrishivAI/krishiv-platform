// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Which versions of a file have bytes, and a path's deleted files, on a real Postgres.

use std::error::Error;

use krishiv_platform_catalog::volumes::FilePath;
use krishiv_platform_catalog::volumes::api::VersionKind;
use krishiv_platform_catalog::volumes::commit_read::{self, PathFind};
use krishiv_platform_catalog::volumes::files::{self, Deleted};
use krishiv_platform_catalog::volumes::handles::{self, Committed, Cut, MAX_LIFETIME, Staged};
use krishiv_platform_catalog::volumes::versions::{
    self, DeletedPage, MAX_VERSIONS_OF_DELETED, Versions,
};
use krishiv_platform_ext::storage::ObjectStat;
use uuid::Uuid;

#[expect(dead_code, reason = "these tests need no object store (`Folder`)")]
mod common;

use common::{TestResult, Vol, volume};

impl Vol {
    /// A committed write of `size` bytes to `a`, over the version `over`.
    async fn save(&self, over: Option<Uuid>, size: i64) -> Result<Committed, Box<dyn Error>> {
        let path = FilePath::new("a")?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let cut = Cut {
            volume_id: self.volume,
            path: &path,
            principal_id: self.person,
            if_version: over,
            replace_head: false,
            lifetime: MAX_LIFETIME,
        };
        let handle = handles::cut(&mut tx, &cut).await?;
        let staged = Staged {
            etag: "e1",
            size,
            checksum: Some("sha"),
        };
        let done = handles::commit(&mut tx, handle.file_id, handle.id, &staged).await?;
        tx.commit().await?;
        Ok(done)
    }

    async fn delete(&self, token: Uuid) -> Result<Deleted, Box<dyn Error>> {
        let path = FilePath::new("a")?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let done = files::delete(&mut tx, self.volume, &path, token, self.person).await?;
        tx.commit().await?;
        Ok(done)
    }

    /// `set` on the version `seq` of `file`.
    async fn mark(&self, file: Uuid, seq: i64, set: &'static str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let done = sqlx::query(set)
            .bind(file)
            .bind(seq)
            .execute(&mut *tx)
            .await?;
        assert_eq!(done.rows_affected(), 1, "{set}");
        tx.commit().await?;
        Ok(())
    }

    async fn versions(
        &self,
        file: Uuid,
        after: Option<Uuid>,
        limit: u16,
    ) -> Result<Versions, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(versions::list(&mut tx, file, after, limit).await?)
    }

    async fn names(&self, file: Uuid) -> Result<Vec<String>, Box<dyn Error>> {
        Ok(names(&self.versions(file, None, 100).await?))
    }

    async fn deleted(
        &self,
        after: Option<(jiff::Timestamp, Uuid)>,
        limit: u16,
    ) -> Result<DeletedPage, Box<dyn Error>> {
        let path = FilePath::new("a")?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(versions::deleted_at(&mut tx, self.volume, &path, after, limit).await?)
    }
}

fn names(found: &Versions) -> Vec<String> {
    found.versions.iter().map(|v| v.name.clone()).collect()
}

const COPIED: &str = "UPDATE file_versions SET state = 'copied', copied_etag = 'e' || $2, store_version_id = 'v' || $2 \
                      WHERE file_id = $1 AND version_seq = $2";
const COPIED_WITHOUT_ID: &str = "UPDATE file_versions SET state = 'copied', copied_etag = 'e' || $2 \
                                 WHERE file_id = $1 AND version_seq = $2";
/// The file row as the copy worker leaves it: the head is the object at the path.
const HEAD_AT_PATH: &str = "UPDATE volume_files f SET head_object = n.store_key, copied_etag = n.copied_etag \
                            FROM file_versions n \
                            WHERE f.id = $1 AND n.file_id = f.id AND n.version_seq = $2";

#[tokio::test]
async fn versions_page_newest_first_with_their_sizes_and_writers() -> TestResult {
    let v = volume().await?;
    let first = v.save(None, 3).await?;
    let second = v.save(Some(first.version_token), 5).await?;
    v.save(Some(second.version_token), 0).await?;

    let all = v.versions(first.file_id, None, 100).await?;
    assert_eq!(names(&all), ["s3", "s2", "s1"]);
    assert!(!all.more);
    let sizes: Vec<_> = all.versions.iter().map(|n| n.size).collect();
    assert_eq!(sizes, [Some(0), Some(5), Some(3)]);
    for n in &all.versions {
        assert_eq!((n.kind, n.written_by), (VersionKind::Save, Some(v.person)));
        assert_eq!(n.head, n.name == "s3");
    }

    let page = v.versions(first.file_id, None, 2).await?;
    assert_eq!(names(&page), ["s3", "s2"]);
    assert!(page.more);
    let after = page.versions.last().map(|n| n.id);
    let rest = v.versions(first.file_id, after, 2).await?;
    assert_eq!(names(&rest), ["s1"]);
    assert!(!rest.more);
    // Another file's are its own.
    assert!(v.names(Uuid::new_v4()).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn only_a_version_whose_bytes_are_held_is_listed() -> TestResult {
    let v = volume().await?;
    let first = v.save(None, 1).await?;
    let second = v.save(Some(first.version_token), 1).await?;
    v.save(Some(second.version_token), 1).await?;
    let file = first.file_id;

    for seq in 1..=3 {
        v.mark(file, seq, COPIED).await?;
    }
    assert_eq!(v.names(file).await?, ["s3", "s2", "s1"]);

    // The keeper left one and copied another; a third was replaced, or never reached the path.
    v.mark(
        file,
        1,
        "UPDATE file_versions SET keeper_decided_at = now() WHERE file_id = $1 AND version_seq = $2",
    )
    .await?;
    assert_eq!(v.names(file).await?, ["s3", "s2"]);
    v.mark(
        file,
        1,
        "UPDATE file_versions SET versions_key = '.versions/f/s1', state = 'in_versions' \
         WHERE file_id = $1 AND version_seq = $2",
    )
    .await?;
    assert_eq!(v.names(file).await?, ["s3", "s2", "s1"]);
    v.mark(
        file,
        2,
        "UPDATE file_versions SET kept = false WHERE file_id = $1 AND version_seq = $2",
    )
    .await?;
    v.mark(
        file,
        3,
        "UPDATE file_versions SET state = 'skipped' WHERE file_id = $1 AND version_seq = $2",
    )
    .await?;
    // The newest listed is not the head, whose bytes are gone.
    let left = v.versions(file, None, 100).await?;
    assert_eq!(names(&left), ["s1"]);
    assert!(left.versions.iter().all(|n| !n.head));
    Ok(())
}

#[tokio::test]
async fn a_store_without_versions_holds_the_copy_at_the_path_only() -> TestResult {
    let v = volume().await?;
    let first = v.save(None, 1).await?;
    let second = v.save(Some(first.version_token), 1).await?;
    let file = first.file_id;
    v.mark(file, 1, COPIED_WITHOUT_ID).await?;
    v.mark(file, 2, COPIED_WITHOUT_ID).await?;
    v.mark(file, 2, HEAD_AT_PATH).await?;
    assert_eq!(v.names(file).await?, ["s2"]);

    // Its delete takes the object away; the worker keeps the bytes aside first.
    v.delete(second.version_token).await?;
    v.mark(
        file,
        3,
        "UPDATE volume_files SET copied_etag = NULL, delete_done = true WHERE id = $1 AND version_seq = $2",
    )
    .await?;
    assert!(v.names(file).await?.is_empty());
    v.mark(
        file,
        2,
        "UPDATE file_versions SET versions_key = '.versions/f/s2' WHERE file_id = $1 AND version_seq = $2",
    )
    .await?;
    assert_eq!(v.names(file).await?, ["s2"]);
    Ok(())
}

#[tokio::test]
async fn an_outside_write_is_a_version_without_a_writer() -> TestResult {
    let v = volume().await?;
    let file = v.save(None, 1).await?.file_id;
    v.mark(file, 1, COPIED).await?;
    v.mark(file, 1, HEAD_AT_PATH).await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let handle: Uuid = sqlx::query_scalar("SELECT id FROM file_write_handles WHERE file_id = $1")
        .bind(file)
        .fetch_one(&mut *tx)
        .await?;
    let head = commit_read::head_row(&mut tx, file, handle)
        .await?
        .ok_or("no head")?;
    let found = PathFind::OutsideWrite(ObjectStat {
        etag: "outside".to_owned(),
        size: 9,
        version_id: Some("sv9".to_owned()),
        checksum_sha256: None,
        metadata: Vec::new(),
    });
    assert!(commit_read::adopt(&mut tx, file, &head, &found).await?);
    tx.commit().await?;

    let all = v.versions(file, None, 100).await?;
    assert_eq!(names(&all), ["s2", "s1"]);
    let newest = all.versions.first().ok_or("none")?;
    assert_eq!(
        (newest.kind, newest.size, newest.written_by),
        (VersionKind::Outside, Some(9), None)
    );
    let heads: Vec<_> = all.versions.iter().map(|n| n.head).collect();
    assert_eq!(heads, [true, false]);

    // One only the keeper found has no number.
    v.mark(
        file,
        2,
        "UPDATE file_versions SET version_seq = NULL WHERE file_id = $1 AND version_seq = $2",
    )
    .await?;
    assert_eq!(v.names(file).await?, ["xsv9", "s1"]);
    Ok(())
}

#[tokio::test]
async fn the_deleted_files_of_a_path_come_newest_delete_first() -> TestResult {
    let v = volume().await?;
    assert_eq!(v.deleted(None, 10).await?, DeletedPage::default());
    let mut gone = Vec::new();
    for _ in 0..3 {
        let saved = v.save(None, 2).await?;
        gone.push(v.delete(saved.version_token).await?);
    }
    v.save(None, 2).await?;

    let first = v.deleted(None, 2).await?;
    assert!(first.more);
    let last = first.files.last().ok_or("none")?;
    let rest = v.deleted(Some((last.deleted_at, last.file_id)), 2).await?;
    assert!(!rest.more);
    let found: Vec<_> = first
        .files
        .iter()
        .chain(&rest.files)
        .map(|f| (f.file_id, f.version_token))
        .collect();
    let expected: Vec<_> = gone
        .iter()
        .rev()
        .map(|d| (d.file_id, d.version_token))
        .collect();
    assert_eq!(found, expected);
    for f in first.files.iter().chain(&rest.files) {
        assert_eq!(names(&f.versions), ["s1"]);
        assert!(!f.versions.more);
    }
    Ok(())
}

#[tokio::test]
async fn a_deleted_file_names_its_newest_versions_and_says_there_are_more() -> TestResult {
    let v = volume().await?;
    let mut at = v.save(None, 1).await?;
    for _ in 0..MAX_VERSIONS_OF_DELETED {
        at = v.save(Some(at.version_token), 1).await?;
    }
    v.delete(at.version_token).await?;
    let page = v.deleted(None, 10).await?;
    let file = page.files.first().ok_or("none")?;
    assert!(file.versions.more);
    assert_eq!(
        file.versions.versions.len(),
        usize::from(MAX_VERSIONS_OF_DELETED)
    );
    assert_eq!(
        file.versions.versions.first().map(|n| n.name.as_str()),
        Some("s101")
    );
    Ok(())
}
