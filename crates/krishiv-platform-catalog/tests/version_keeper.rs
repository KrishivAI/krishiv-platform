// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The version keeper on a real Postgres and a store whose version listing the test scripts: which noncurrent
//! versions it copies to `.versions/`, how it keeps an outside write, which rows it removes, and the loop.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use jiff::Timestamp;
use krishiv_platform_catalog::volumes::keeper::{self, Kept, PERIOD, VersionKeeper};
use krishiv_platform_catalog::volumes::version_trim;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext::storage::{
    Copied, CopyRequest, KeyGrant, KeyMode, KeyRequest, ObjectEntry, ObjectStat, ObjectVersion,
    PartSpec, PartUrl, Prefix, StorageBackend, StorageError, StoredPart, UploadedPart,
    VersionCursor, VersionPage,
};
use krishiv_platform_testkit::ManualClock;
use uuid::Uuid;

#[expect(dead_code, reason = "the keeper reads no object's bytes")]
mod common;

use common::{Folder, TestResult, Vol, volume};

/// One copy the keeper asked for: source key, source version, target key.
type Asked = (String, Option<String>, String);

#[derive(Default)]
struct Script {
    versions: Vec<ObjectVersion>,
    broken: bool,
    refuse: BTreeSet<String>,
    copies: Vec<Asked>,
}

/// A folder store with a version listing of the test's own.
struct Versioned {
    folder: Folder,
    script: Mutex<Script>,
}

impl Versioned {
    fn new() -> Self {
        Self {
            folder: Folder::new(),
            script: Mutex::default(),
        }
    }

    fn script(&self) -> std::sync::MutexGuard<'_, Script> {
        self.script.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn list_as(&self, versions: &[(&str, &str, bool)]) {
        self.script().versions = versions
            .iter()
            .map(|(path, version_id, latest)| ObjectVersion {
                key: format!("w/v/1/{path}"),
                version_id: (*version_id).to_owned(),
                size: 1,
                latest: *latest,
            })
            .collect();
    }

    /// The copies asked for so far, forgotten on return.
    fn copies(&self) -> Vec<Asked> {
        std::mem::take(&mut self.script().copies)
    }

    fn inner(&self) -> &FolderBackend {
        &self.folder.backend
    }
}

impl StorageBackend for Versioned {
    async fn list_versions(
        &self,
        prefix: &Prefix,
        _: Option<&VersionCursor>,
    ) -> Result<VersionPage, StorageError> {
        let script = self.script();
        if script.broken {
            return Err(StorageError::WriteTimeout {
                key: prefix.to_string(),
            });
        }
        Ok(VersionPage {
            versions: script.versions.clone(),
            next: None,
        })
    }
    async fn copy_with(&self, request: &CopyRequest) -> Result<Copied, StorageError> {
        let mut script = self.script();
        let version = request.source_version.clone().unwrap_or_default();
        if script.refuse.contains(&version) {
            return Err(StorageError::WriteTimeout {
                key: request.target.to_string(),
            });
        }
        script.copies.push((
            request.source.to_string(),
            request.source_version.clone(),
            request.target.to_string(),
        ));
        Ok(Copied {
            etag: None,
            version_id: None,
        })
    }
    fn key_mode(&self) -> KeyMode {
        self.inner().key_mode()
    }
    async fn cut_key(&self, request: &KeyRequest) -> Result<KeyGrant, StorageError> {
        self.inner().cut_key(request).await
    }
    async fn list(&self, prefix: &Prefix) -> Result<Vec<ObjectEntry>, StorageError> {
        self.inner().list(prefix).await
    }
    async fn read(&self, key: &Prefix, max: u64) -> Result<Vec<u8>, StorageError> {
        self.inner().read(key, max).await
    }
    async fn read_range(
        &self,
        key: &Prefix,
        etag: &str,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, StorageError> {
        self.inner().read_range(key, etag, offset, len).await
    }
    async fn stat(&self, key: &Prefix) -> Result<Option<ObjectStat>, StorageError> {
        self.inner().stat(key).await
    }
    async fn sha256(&self, key: &Prefix, max: u64) -> Result<[u8; 32], StorageError> {
        self.inner().sha256(key, max).await
    }
    async fn put_new(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        body: Vec<u8>,
    ) -> Result<(), StorageError> {
        self.inner().put_new(request, key, body).await
    }
    async fn delete(&self, key: &Prefix) -> Result<(), StorageError> {
        self.inner().delete(key).await
    }
    async fn start_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
    ) -> Result<String, StorageError> {
        self.inner().start_upload(request, key).await
    }
    async fn part_url(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        part: &PartSpec,
        expires_secs: u32,
    ) -> Result<PartUrl, StorageError> {
        self.inner()
            .part_url(request, key, upload_id, part, expires_secs)
            .await
    }
    async fn put_part(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        part: u16,
        body: Vec<u8>,
    ) -> Result<UploadedPart, StorageError> {
        self.inner()
            .put_part(request, key, upload_id, part, body)
            .await
    }
    async fn list_parts(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<Vec<StoredPart>, StorageError> {
        self.inner().list_parts(request, key, upload_id).await
    }
    async fn complete_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        parts: &[UploadedPart],
    ) -> Result<(), StorageError> {
        self.inner()
            .complete_upload(request, key, upload_id, parts)
            .await
    }
    async fn abort_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<(), StorageError> {
        self.inner().abort_upload(request, key, upload_id).await
    }
}

/// A platform version of a file: its sequence, kind, whether it is kept, its store key and version, and for a
/// rename the key it moved from.
struct Seed {
    seq: i64,
    kind: &'static str,
    kept: bool,
    path: &'static str,
    version: Option<&'static str>,
    from: Option<&'static str>,
}

fn saved(seq: i64, path: &'static str, version: &'static str) -> Seed {
    Seed {
        seq,
        kind: "save",
        kept: true,
        path,
        version: Some(version),
        from: None,
    }
}

impl Vol {
    async fn file(&self, path: &str) -> Result<Uuid, Box<dyn std::error::Error>> {
        let id = Uuid::now_v7();
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token, created_by) \
             VALUES ($1, $2, $3, $4, $5, gen_random_uuid(), $6)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(self.volume)
        .bind(path)
        .bind(self.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn version_of(&self, file: Uuid, seed: Seed) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO file_versions (org_id, workspace_id, id, file_id, version_seq, kind, handle_id, kept, \
                                        state, store_key, source_key, store_version_id) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, CASE WHEN $5 = 'save' THEN gen_random_uuid() END, \
                     $6, 'copied', $7, $8, $9)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(file)
        .bind(seed.seq)
        .bind(seed.kind)
        .bind(seed.kept)
        .bind(format!("w/v/1/{}", seed.path))
        .bind(seed.from.map(|from| format!("w/v/1/{from}")))
        .bind(seed.version)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Each row of the volume's files as `path seq kind versions-key decided seen`, the file id in the key as `F`.
    async fn rows(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let rows = sqlx::query_scalar(
            "SELECT format('%s %s %s %s %s %s', f.path, coalesce(v.version_seq::text, '-'), v.kind, \
                           coalesce(replace(v.versions_key, f.id::text, 'F'), '-'), \
                           v.keeper_decided_at IS NOT NULL, v.keeper_seen_at IS NOT NULL) \
             FROM file_versions v JOIN volume_files f ON f.id = v.file_id \
             WHERE f.volume_id = $1 ORDER BY f.path, v.version_seq, v.store_version_id",
        )
        .bind(self.volume)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// Each file of the volume as `path live keeper-made`.
    async fn files(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let files = sqlx::query_scalar(
            "SELECT format('%s %s %s', path, deleted_at IS NULL, keeper_made) FROM volume_files \
             WHERE volume_id = $1 ORDER BY path, created_at",
        )
        .bind(self.volume)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(files)
    }

    /// The store versions the volume still holds a copy of, in the order the trim ranks them.
    async fn newest_first(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let versions = sqlx::query_scalar(
            "SELECT v.store_version_id FROM file_versions v JOIN volume_files f ON f.id = v.file_id \
             WHERE f.volume_id = $1 AND v.versions_key IS NOT NULL ORDER BY v.created_at DESC, v.id DESC",
        )
        .bind(self.volume)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(versions)
    }

    async fn keep(&self, backend: &Versioned) -> Result<Kept, keeper::KeeperError> {
        keeper::keep(&self.db.store, self.org, self.ws, self.volume, backend).await
    }
}

#[tokio::test]
async fn a_kept_version_is_copied_once_it_is_noncurrent_and_a_replaced_head_is_left() -> TestResult
{
    let (vol, store) = (volume().await?, Versioned::new());
    let file = vol.file("a.txt").await?;
    vol.version_of(file, saved(1, "a.txt", "v1")).await?;
    vol.version_of(
        file,
        Seed {
            kept: false,
            ..saved(2, "a.txt", "v2")
        },
    )
    .await?;
    vol.version_of(file, saved(3, "a.txt", "v3")).await?;
    store.list_as(&[
        ("a.txt", "v3", true),
        ("a.txt", "v2", false),
        ("a.txt", "v1", false),
    ]);

    let kept = vol.keep(&store).await?;
    assert_eq!(
        kept,
        Kept {
            copied: 1,
            ..Kept::default()
        }
    );
    assert_eq!(
        store.copies(),
        vec![(
            "w/v/1/a.txt".to_owned(),
            Some("v1".to_owned()),
            format!("w/v/1/.versions/{file}/s1"),
        )]
    );
    assert_eq!(
        vol.rows().await?,
        [
            "a.txt 1 save w/v/1/.versions/F/s1 t t",
            "a.txt 2 save - t t",
            "a.txt 3 save - f t",
        ]
    );
    // Decided once.
    assert_eq!(vol.keep(&store).await?, Kept::default());
    assert_eq!(store.copies(), []);
    Ok(())
}

#[tokio::test]
async fn the_old_key_a_rename_left_is_still_the_files_content_until_a_later_save() -> TestResult {
    let (vol, store) = (volume().await?, Versioned::new());
    let file = vol.file("b.txt").await?;
    vol.version_of(file, saved(1, "a.txt", "v1")).await?;
    vol.version_of(
        file,
        Seed {
            seq: 2,
            kind: "rename",
            kept: false,
            path: "b.txt",
            version: Some("r1"),
            from: Some("a.txt"),
        },
    )
    .await?;
    // The delete marker over the old key leaves its version noncurrent.
    store.list_as(&[("a.txt", "v1", false), ("b.txt", "r1", true)]);
    assert_eq!(vol.keep(&store).await?, Kept::default());
    assert_eq!(store.copies(), []);
    assert_eq!(
        vol.rows().await?,
        ["b.txt 1 save - f t", "b.txt 2 rename - f t"]
    );

    vol.version_of(file, saved(3, "b.txt", "v3")).await?;
    store.list_as(&[
        ("a.txt", "v1", false),
        ("b.txt", "v3", true),
        ("b.txt", "r1", false),
    ]);
    assert_eq!(vol.keep(&store).await?.copied, 1);
    assert_eq!(
        vol.rows().await?,
        [
            "b.txt 1 save w/v/1/.versions/F/s1 t t",
            "b.txt 2 rename - t t",
            "b.txt 3 save - f t",
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_version_with_no_row_is_an_outside_write_on_the_paths_file_or_on_one_of_its_own()
-> TestResult {
    let (vol, store) = (volume().await?, Versioned::new());
    let file = vol.file("a.txt").await?;
    store.list_as(&[
        // A write in flight may have no row yet, so the current object is never one.
        ("a.txt", "w2", true),
        ("a.txt", "w1", false),
        ("gone.txt", "g2", false),
        ("gone.txt", "g1", false),
        (".staging/x", "s1", false),
        (".versions/y/s1", "s2", false),
    ]);

    let kept = vol.keep(&store).await?;
    assert_eq!(
        kept,
        Kept {
            outside: 3,
            ..Kept::default()
        }
    );
    assert_eq!(
        store.copies().first(),
        Some(&(
            "w/v/1/a.txt".to_owned(),
            Some("w1".to_owned()),
            format!("w/v/1/.versions/{file}/xw1"),
        ))
    );
    assert_eq!(
        vol.rows().await?,
        [
            "a.txt - outside w/v/1/.versions/F/xw1 t t",
            "gone.txt - outside w/v/1/.versions/F/xg1 t t",
            "gone.txt - outside w/v/1/.versions/F/xg2 t t",
        ]
    );
    assert_eq!(vol.files().await?, ["a.txt t f", "gone.txt f t"]);
    // The same listing again adds nothing.
    assert_eq!(vol.keep(&store).await?, Kept::default());
    Ok(())
}

#[tokio::test]
async fn a_row_goes_only_after_a_whole_later_walk_no_longer_lists_its_version() -> TestResult {
    let (vol, store) = (volume().await?, Versioned::new());
    let file = vol.file("a.txt").await?;
    let head = Seed {
        kept: false,
        ..saved(1, "a.txt", "v1")
    };
    vol.version_of(file, head).await?;
    vol.version_of(file, saved(2, "a.txt", "v2")).await?;
    // Never listed: the keeper has nothing to say about it.
    vol.version_of(file, saved(3, "a.txt", "v3")).await?;
    store.list_as(&[("a.txt", "v2", false), ("a.txt", "v1", false)]);
    assert_eq!(vol.keep(&store).await?.copied, 1);

    store.list_as(&[]);
    store.script().broken = true;
    assert!(vol.keep(&store).await.is_err());
    assert_eq!(vol.rows().await?.len(), 3);

    store.script().broken = false;
    let kept = vol.keep(&store).await?;
    assert_eq!(kept.removed, 1);
    assert_eq!(
        vol.rows().await?,
        [
            "a.txt 2 save w/v/1/.versions/F/s2 t t",
            "a.txt 3 save - f f"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_refused_copy_is_tried_again_and_a_folder_store_has_no_versions() -> TestResult {
    let (vol, store) = (volume().await?, Versioned::new());
    let file = vol.file("a.txt").await?;
    vol.version_of(file, saved(1, "a.txt", "v1")).await?;
    store.list_as(&[("a.txt", "v1", false)]);
    store.script().refuse.insert("v1".to_owned());
    assert_eq!(vol.keep(&store).await?.failed, 1);
    assert_eq!(vol.rows().await?, ["a.txt 1 save - f t"]);

    let folder = keeper::keep(&vol.db.store, vol.org, vol.ws, vol.volume, store.inner()).await?;
    assert_eq!(folder, Kept::default());

    store.script().refuse.clear();
    assert_eq!(vol.keep(&store).await?.copied, 1);
    Ok(())
}

#[tokio::test]
async fn a_refused_outside_write_keeps_its_place_and_the_trim_removes_the_oldest() -> TestResult {
    let (vol, store) = (volume().await?, Versioned::new());
    vol.file("a.txt").await?;
    store.list_as(&[
        ("a.txt", "w5", true),
        ("a.txt", "w4", false),
        ("a.txt", "w3", false),
        ("a.txt", "w2", false),
        ("a.txt", "w1", false),
    ]);
    // One refused between two kept ones, and the oldest; the oldest is copied a walk before the other.
    for (refuse, outside) in [(vec!["w3", "w1"], 2), (vec!["w3"], 1), (vec![], 1)] {
        store.script().refuse = refuse.iter().map(ToString::to_string).collect();
        let kept = vol.keep(&store).await?;
        assert_eq!((kept.outside, kept.failed), (outside, refuse.len() as u64));
    }
    assert_eq!(vol.newest_first().await?, ["w4", "w3", "w2", "w1"]);

    let mut tx = vol.db.store.workspace(vol.org, vol.ws).await?;
    sqlx::query("UPDATE volumes SET versions_keep = 3 WHERE object_id = $1")
        .bind(vol.volume)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let trimmed = version_trim::trim(
        &vol.db.store,
        vol.org,
        vol.ws,
        vol.volume,
        store.inner(),
        None,
        Timestamp::now(),
    )
    .await?;
    assert_eq!(trimmed.versions, 1);
    assert_eq!(vol.newest_first().await?, ["w4", "w3", "w2"]);
    Ok(())
}

#[tokio::test]
async fn the_loop_walks_once_a_period_and_reports_a_volume_it_cannot_list() -> TestResult {
    let (vol, store) = (volume().await?, Arc::new(Versioned::new()));
    let file = vol.file("a.txt").await?;
    vol.version_of(file, saved(1, "a.txt", "v1")).await?;
    store.list_as(&[("a.txt", "v1", false)]);
    store.script().broken = true;
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let keeper = VersionKeeper::new(
        vol.db.store.clone(),
        clock.clone(),
        store.clone(),
        Uuid::new_v4(),
    );
    keeper.start().await?;

    let pass = keeper.pass().await?;
    assert!(!pass.standby && !pass.lost);
    assert_eq!(
        pass.unkept
            .iter()
            .map(|v| (v.volume_id, v.failed, v.error.is_some()))
            .collect::<Vec<_>>(),
        [(vol.volume, 0, true)]
    );
    store.script().broken = false;
    assert!(keeper.pass().await?.standby);
    clock.advance(PERIOD);
    let pass = keeper.pass().await?;
    assert_eq!(pass.kept.copied, 1);
    assert!(pass.unkept.is_empty());
    Ok(())
}
