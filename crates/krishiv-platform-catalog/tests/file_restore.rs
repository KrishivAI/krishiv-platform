// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A file's restore and undelete on a real Postgres and a folder store: the library's calls,
//! then the route.

use std::error::Error;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_catalog::volumes::FilePath;
use krishiv_platform_catalog::volumes::api::FileEntry;
use krishiv_platform_catalog::volumes::commit_read::{self, CommitError};
use krishiv_platform_catalog::volumes::copy_mark::CopyKeys;
use krishiv_platform_catalog::volumes::copy_worker::{Step, copy_next};
use krishiv_platform_catalog::volumes::files::{self, Deleted, File};
use krishiv_platform_catalog::volumes::handles::{self, Cut, HandleError, MAX_LIFETIME};
use krishiv_platform_catalog::volumes::restore::{Restore, RestoreError, restore_open};
use krishiv_platform_catalog::volumes::route::{Files, entries, mount_files};
use krishiv_platform_catalog::volumes::versions::{self, VersionName};
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext::storage::{
    Copied, CopyRequest, KeyGrant, KeyMode, KeyRequest, ObjectEntry, ObjectStat, PartSpec, PartUrl,
    Prefix, StorageBackend, StorageError, StoredPart, UploadedPart,
};
use krishiv_platform_testkit::ManualClock;
use krishiv_platform_types::{ApiError, ErrorCode, FileId, PlatformId, VolumeId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

mod common;
#[path = "common/holds.rs"]
mod holds;
mod loads;
mod records;

use common::{Folder, TestResult, Vol, volume};
use records::{count, records};

const PATH_KEY: &str = "w/v/1/a";

impl Vol {
    /// A committed write of `bytes` to `a`, over the file there when there is one.
    async fn save(&self, f: &Folder, bytes: &[u8]) -> Result<File, Box<dyn Error>> {
        let path = FilePath::new("a")?;
        let over = self.live().await?.map(|file| file.version_token);
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let cut = Cut {
            volume_id: self.volume,
            path: &path,
            principal_id: self.person,
            if_version: over,
            replace_head: false,
            lifetime: MAX_LIFETIME,
        };
        let h = handles::cut(&mut tx, &cut).await?;
        tx.commit().await?;
        f.put(&h.staging_key, bytes)?;
        commit_read::commit(
            &self.db.store,
            self.org,
            self.ws,
            &f.backend,
            h.file_id,
            h.id,
        )
        .await?;
        Ok(self.live().await?.ok_or("no file")?)
    }

    async fn live(&self) -> Result<Option<File>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(files::find(&mut tx, self.volume, &FilePath::new("a")?).await?)
    }

    async fn delete(&self) -> Result<Deleted, Box<dyn Error>> {
        let token = self.live().await?.ok_or("no file")?.version_token;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let path = FilePath::new("a")?;
        let done = files::delete(&mut tx, self.volume, &path, token, self.person).await?;
        tx.commit().await?;
        Ok(done)
    }

    /// Runs the copy worker until the file has nothing left to copy.
    async fn drain(&self, f: &Folder, file: Uuid) -> TestResult {
        let keys = CopyKeys::new(b"region-copy-key".to_vec(), None)?;
        for _ in 0..10 {
            let step =
                copy_next(&self.db.store, self.org, self.ws, &f.backend, &keys, file).await?;
            if step == Step::Idle {
                return Ok(());
            }
        }
        Err("the worker does not end".into())
    }

    async fn restore<B: StorageBackend>(
        &self,
        backend: &B,
        version: &str,
        if_version: Uuid,
        file_id: Option<Uuid>,
    ) -> Result<File, RestoreError> {
        let path = FilePath::new("a").map_err(|_| RestoreError::Busy)?;
        let version = VersionName::parse(version).ok_or(RestoreError::Busy)?;
        let restore = Restore {
            volume_id: self.volume,
            path: &path,
            file_id,
            version: &version,
            if_version,
            principal_id: self.person,
        };
        let (mut tx, id) =
            restore_open(&self.db.store, self.org, self.ws, backend, &restore).await?;
        let file = files::find(&mut tx, self.volume, &path)
            .await?
            .ok_or(HandleError::Absent)?;
        assert_eq!(file.file_id, id);
        tx.commit().await?;
        Ok(file)
    }

    async fn run(&self, sql: &'static str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        assert!(
            sqlx::query(sql).execute(&mut *tx).await?.rows_affected() > 0,
            "{sql}"
        );
        tx.commit().await?;
        Ok(())
    }

    async fn count(&self, sql: &'static str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_scalar(sql).fetch_one(&mut *tx).await?)
    }

    async fn names(&self, file: Uuid) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let found = versions::list(&mut tx, file, None, 100).await?;
        Ok(found.versions.into_iter().map(|v| v.name).collect())
    }
}

const BYTES: &str = "SELECT schema_bytes FROM schemas";
const OPEN: &str = "SELECT count(*) FROM file_write_handles WHERE state = 'open'";

fn read(f: &Folder, key: &str) -> std::io::Result<Option<Vec<u8>>> {
    match std::fs::read(f.root.join(key)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The objects under `.staging/`.
fn staged(f: &Folder) -> std::io::Result<usize> {
    match std::fs::read_dir(f.root.join("w/v/1/.staging")) {
        Ok(dir) => Ok(dir.count()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    }
}

fn class(refused: Result<File, RestoreError>) -> Option<&'static str> {
    refused.err().and_then(|e| e.class())
}

fn absent(refused: &Result<File, RestoreError>) -> bool {
    matches!(
        refused,
        Err(RestoreError::Commit(CommitError::Handle(
            HandleError::Absent
        )))
    )
}

#[tokio::test]
async fn a_restore_writes_an_earlier_version_as_a_new_one() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    v.save(&f, b"one").await?;
    let two = v.save(&f, b"second").await?;

    let back = v.restore(&f.backend, "s1", two.version_token, None).await?;
    assert_eq!((back.file_id, back.size), (two.file_id, 3));
    assert_ne!(back.version_token, two.version_token);
    assert_eq!(back.modified_by, Some(v.person));
    assert_eq!(read(&f, &back.head_object)?.as_deref(), Some(&b"one"[..]));
    assert_eq!(v.names(back.file_id).await?, ["s3", "s2", "s1"]);
    assert_eq!(v.count(BYTES).await?, 3 + 6 + 3);

    v.drain(&f, back.file_id).await?;
    assert_eq!(read(&f, PATH_KEY)?.as_deref(), Some(&b"one"[..]));
    assert_eq!((staged(&f)?, v.count(OPEN).await?), (0, 0));
    Ok(())
}

#[tokio::test]
async fn a_restore_of_the_head_changes_nothing() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    v.save(&f, b"one").await?;
    let two = v.save(&f, b"two").await?;
    assert_eq!(
        v.restore(&f.backend, "s2", two.version_token, None).await?,
        two
    );
    assert_eq!(v.names(two.file_id).await?, ["s2", "s1"]);
    assert_eq!(v.count(OPEN).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_stale_token_comes_first_and_a_version_without_bytes_is_gone() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.save(&f, b"one").await?;
    let two = v.save(&f, b"two").await?;
    let b = &f.backend;
    for version in ["s1", "s2", "s9"] {
        assert_eq!(
            class(v.restore(b, version, one.version_token, None).await),
            Some("KRISHIV_FILE_CHANGED"),
            "{version}"
        );
    }
    for version in ["s9", "xnone"] {
        assert!(
            absent(&v.restore(b, version, two.version_token, None).await),
            "{version}"
        );
    }
    // The folder keeps one object at the path: the second copy replaced the first version's bytes.
    v.drain(&f, two.file_id).await?;
    assert_eq!(
        class(v.restore(b, "s1", two.version_token, None).await),
        Some("KRISHIV_FILE_VERSION_GONE")
    );
    // Housekeeping removed the row.
    v.run("DELETE FROM file_versions WHERE version_seq = 1")
        .await?;
    assert_eq!(
        class(v.restore(b, "s1", two.version_token, None).await),
        Some("KRISHIV_FILE_VERSION_GONE")
    );
    let now = v.live().await?.map(|file| file.version_token);
    assert_eq!(now, Some(two.version_token));
    Ok(())
}

#[tokio::test]
async fn a_version_is_copied_from_where_its_row_says() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    v.save(&f, b"one").await?;
    let two = v.save(&f, b"two").await?;
    v.drain(&f, two.file_id).await?;
    // A kept copy under `.versions/`, and an outside write only the store's history had.
    f.put("w/v/1/.versions/x/s1", b"kept")?;
    v.run("UPDATE file_versions SET versions_key = 'w/v/1/.versions/x/s1' WHERE version_seq = 1")
        .await?;
    let back = v.restore(&f.backend, "s1", two.version_token, None).await?;
    assert_eq!(read(&f, &back.head_object)?.as_deref(), Some(&b"kept"[..]));

    f.put("w/v/1/.versions/x/o", b"outside")?;
    v.run(
        "INSERT INTO file_versions (org_id, workspace_id, id, file_id, kind, kept, state, store_key, \
                                    store_version_id, versions_key) \
         SELECT org_id, workspace_id, gen_random_uuid(), id, 'outside', true, 'copied', 'w/v/1/a', 'v7', \
                'w/v/1/.versions/x/o' FROM volume_files",
    )
    .await?;
    let back = v
        .restore(&f.backend, "xv7", back.version_token, None)
        .await?;
    assert_eq!(
        read(&f, &back.head_object)?.as_deref(),
        Some(&b"outside"[..])
    );

    // A version the store holds by its own id is asked for by it: a folder has none, so it refuses.
    v.run("UPDATE file_versions SET versions_key = NULL, store_version_id = 'v1' WHERE version_seq = 1")
        .await?;
    let refused = v.restore(&f.backend, "s1", back.version_token, None).await;
    assert!(
        matches!(
            refused,
            Err(RestoreError::Commit(CommitError::Storage(
                StorageError::Unsupported { .. }
            )))
        ),
        "{refused:?}"
    );
    Ok(())
}

#[tokio::test]
async fn an_outside_write_at_the_path_refuses_the_restore_and_is_adopted() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    v.save(&f, b"one").await?;
    let two = v.save(&f, b"two").await?;
    v.drain(&f, two.file_id).await?;
    f.put("w/v/1/.versions/x/s1", b"one")?;
    v.run("UPDATE file_versions SET versions_key = 'w/v/1/.versions/x/s1' WHERE version_seq = 1")
        .await?;
    f.put(PATH_KEY, b"engine")?;
    assert_eq!(
        class(v.restore(&f.backend, "s1", two.version_token, None).await),
        Some("KRISHIV_FILE_CHANGED")
    );
    let now = v.live().await?.ok_or("no file")?;
    assert_eq!((now.size, now.modified_by), (6, None));
    // Its handle is ended and its copy removed.
    assert_eq!((staged(&f)?, v.count(OPEN).await?), (0, 0));
    Ok(())
}

#[tokio::test]
async fn an_undelete_brings_the_same_file_back() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.save(&f, b"one").await?;
    v.drain(&f, one.file_id).await?;
    let gone = v.delete().await?;
    let undelete = |token| v.restore(&f.backend, "s1", token, Some(gone.file_id));
    assert_eq!(
        class(undelete(gone.version_token).await),
        Some("KRISHIV_FILE_BUSY"),
        "the delete's store step"
    );
    v.drain(&f, gone.file_id).await?;
    assert_eq!(read(&f, PATH_KEY)?, None);
    assert_eq!(v.count(BYTES).await?, 0);

    assert_eq!(
        class(undelete(one.version_token).await),
        Some("KRISHIV_FILE_CHANGED")
    );
    let back = undelete(gone.version_token).await?;
    assert_eq!(back.file_id, one.file_id);
    assert!(back.version_token != gone.version_token && back.version_token != one.version_token);
    assert_eq!(v.count(BYTES).await?, 3);
    assert_eq!(v.names(back.file_id).await?, ["s3", "s1"]);
    v.drain(&f, back.file_id).await?;
    assert_eq!(read(&f, PATH_KEY)?.as_deref(), Some(&b"one"[..]));
    assert_eq!((staged(&f)?, v.count(OPEN).await?), (0, 0));

    let again = v
        .restore(&f.backend, "s1", back.version_token, Some(back.file_id))
        .await;
    assert_eq!(class(again), Some("KRISHIV_FILE_NOT_DELETED"));
    // It deletes and comes back once more.
    let gone = v.delete().await?;
    v.drain(&f, gone.file_id).await?;
    let back = v
        .restore(&f.backend, "s3", gone.version_token, Some(gone.file_id))
        .await?;
    assert_eq!(read(&f, &back.head_object)?.as_deref(), Some(&b"one"[..]));
    Ok(())
}

#[tokio::test]
async fn an_undelete_gives_way_to_what_is_at_the_path() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.save(&f, b"one").await?;
    v.drain(&f, one.file_id).await?;
    let gone = v.delete().await?;
    v.drain(&f, gone.file_id).await?;
    let undelete = || v.restore(&f.backend, "s1", gone.version_token, Some(gone.file_id));

    // An engine's object.
    f.put(PATH_KEY, b"engine")?;
    assert_eq!(class(undelete().await), Some("KRISHIV_FILE_CHANGED"));
    assert_eq!(read(&f, PATH_KEY)?.as_deref(), Some(&b"engine"[..]));
    assert_eq!((staged(&f)?, v.count(OPEN).await?), (0, 0));
    f.remove(PATH_KEY)?;

    // A new file, then its delete that waits for the store.
    let new = v.save(&f, b"new").await?;
    assert_eq!(class(undelete().await), Some("KRISHIV_FILE_CHANGED"));
    v.drain(&f, new.file_id).await?;
    let second = v.delete().await?;
    assert_eq!(class(undelete().await), Some("KRISHIV_FILE_BUSY"));
    v.drain(&f, second.file_id).await?;
    assert_eq!(undelete().await?.file_id, one.file_id);
    Ok(())
}

/// A file that held the path and moved away: until the worker has moved its object, the path is not free.
#[tokio::test]
async fn an_undelete_waits_for_a_file_that_moved_away() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    v.save(&f, b"one").await?;
    let gone = v.delete().await?;
    v.drain(&f, gone.file_id).await?;
    v.run(
        "INSERT INTO file_versions (org_id, workspace_id, id, file_id, version_seq, kind, kept, state, store_key, \
                                    source_key) \
         SELECT org_id, workspace_id, gen_random_uuid(), id, 99, 'rename', false, 'pending', 'w/v/1/b', 'w/v/1/a' \
         FROM volume_files",
    )
    .await?;
    let undo = v
        .restore(&f.backend, "s1", gone.version_token, Some(gone.file_id))
        .await;
    assert_eq!(class(undo), Some("KRISHIV_FILE_BUSY"));
    v.run("DELETE FROM file_versions WHERE kind = 'rename'")
        .await?;
    v.restore(&f.backend, "s1", gone.version_token, Some(gone.file_id))
        .await?;
    Ok(())
}

#[tokio::test]
async fn an_undelete_replaces_only_the_object_adopted_behind_the_delete() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.save(&f, b"one").await?;
    // The engine writes before the save's copy lands, and the file is deleted: the worker adopts the engine's object.
    f.put(PATH_KEY, b"engine")?;
    let gone = v.delete().await?;
    v.drain(&f, gone.file_id).await?;
    assert_eq!(read(&f, PATH_KEY)?.as_deref(), Some(&b"engine"[..]));
    let back = v
        .restore(&f.backend, "s1", gone.version_token, Some(gone.file_id))
        .await?;
    assert_eq!(back.file_id, one.file_id);
    v.drain(&f, back.file_id).await?;
    assert_eq!(read(&f, PATH_KEY)?.as_deref(), Some(&b"one"[..]));
    Ok(())
}

#[tokio::test]
async fn an_upload_begun_at_the_path_gives_way_to_an_undelete() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.save(&f, b"one").await?;
    v.drain(&f, one.file_id).await?;
    let gone = v.delete().await?;
    v.drain(&f, gone.file_id).await?;

    let path = FilePath::new("a")?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let cut = Cut {
        volume_id: v.volume,
        path: &path,
        principal_id: v.person,
        if_version: None,
        replace_head: false,
        lifetime: MAX_LIFETIME,
    };
    let begun = handles::cut(&mut tx, &cut).await?;
    tx.commit().await?;
    let back = v
        .restore(&f.backend, "s1", gone.version_token, Some(gone.file_id))
        .await?;
    assert_eq!(v.live().await?, Some(back));

    f.put(&begun.staging_key, b"late")?;
    let late = commit_read::commit(
        &v.db.store,
        v.org,
        v.ws,
        &f.backend,
        begun.file_id,
        begun.id,
    )
    .await;
    assert!(
        matches!(late, Err(CommitError::Handle(HandleError::Absent))),
        "{late:?}"
    );
    // The row that never had a file is no deleted file.
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let deleted = versions::deleted_at(&mut tx, v.volume, &path, None, 10).await?;
    assert!(deleted.files.is_empty(), "{deleted:?}");
    Ok(())
}

#[tokio::test]
async fn only_a_visible_file_of_a_volume_with_versions_is_restored() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let b = &f.backend;
    let nobody = Uuid::new_v4();
    assert!(absent(&v.restore(b, "s1", nobody, None).await), "no file");
    let one = v.save(&f, b"one").await?;
    assert!(
        absent(&v.restore(b, "s1", one.version_token, Some(nobody)).await),
        "no such file"
    );
    v.run("UPDATE volumes SET versions = false").await?;
    assert_eq!(
        class(v.restore(b, "s1", one.version_token, None).await),
        Some("KRISHIV_VOLUME_NOT_VERSIONED")
    );
    v.run("UPDATE objects SET deleted_at = now(), purge_after = now()")
        .await?;
    assert!(
        absent(&v.restore(b, "s1", one.version_token, None).await),
        "dropped"
    );
    Ok(())
}

#[tokio::test]
async fn a_restore_over_a_personal_schemas_limit_is_refused() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    v.save(&f, b"one").await?;
    let two = v.save(&f, b"two").await?;
    principal(&v).await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    sqlx::query("UPDATE schemas SET personal_of = $1")
        .bind(v.person)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspace_settings (org_id, workspace_id, key, value) \
         VALUES ($1, $2, 'schema.personal_quota_bytes', '8')",
    )
    .bind(v.org)
    .bind(v.ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let over = |r: Result<File, RestoreError>| {
        matches!(
            r,
            Err(RestoreError::Commit(CommitError::Handle(
                HandleError::OverQuota(_)
            )))
        )
    };
    assert!(over(
        v.restore(&f.backend, "s1", two.version_token, None).await
    ));
    assert_eq!(
        v.count("SELECT count(*) FROM file_write_handles").await?,
        2,
        "before a handle"
    );
    // A version whose size was not recorded is judged by its commit.
    v.run("UPDATE file_versions SET size = NULL WHERE version_seq = 1")
        .await?;
    assert!(over(
        v.restore(&f.backend, "s1", two.version_token, None).await
    ));
    assert_eq!((v.count(OPEN).await?, v.count(BYTES).await?), (0, 6));
    Ok(())
}

/// What happens between a restore's first transaction and its copy.
enum Meanwhile {
    /// The copy worker runs to its end.
    Worker(Uuid),
    /// A new file takes the path.
    Save,
    /// The store says the source is too large, or that its answer was lost.
    Fails(fn(String) -> StorageError),
}

struct Racing<'a> {
    folder: &'a Folder,
    vol: &'a Vol,
    meanwhile: Meanwhile,
}

impl Racing<'_> {
    fn inner(&self) -> &FolderBackend {
        &self.folder.backend
    }
}

impl StorageBackend for Racing<'_> {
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
    async fn stat(&self, key: &Prefix) -> Result<Option<ObjectStat>, StorageError> {
        self.inner().stat(key).await
    }
    async fn sha256(&self, key: &Prefix, max: u64) -> Result<[u8; 32], StorageError> {
        self.inner().sha256(key, max).await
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
    async fn copy_with(&self, request: &CopyRequest) -> Result<Copied, StorageError> {
        let done = match &self.meanwhile {
            Meanwhile::Worker(file) => self.vol.drain(self.folder, *file).await,
            Meanwhile::Save => self.vol.save(self.folder, b"new").await.map(|_| ()),
            Meanwhile::Fails(error) => return Err(error(request.target.to_string())),
        };
        done.map_err(|e| StorageError::Io {
            key: e.to_string(),
            source: std::io::Error::other("the other call failed"),
        })?;
        self.inner().copy_with(request).await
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
    fn etag_is_content_sha256(&self) -> bool {
        self.inner().etag_is_content_sha256()
    }
}

#[tokio::test]
async fn a_source_the_worker_moved_is_copied_from_its_new_place_or_is_gone() -> TestResult {
    // The engine's write sends version 1 to `.versions/` while the restore starts from its staging object.
    let (v, f) = (volume().await?, Folder::new());
    v.save(&f, b"one").await?;
    let two = v.save(&f, b"two").await?;
    f.put(PATH_KEY, b"engine")?;
    let racing = Racing {
        folder: &f,
        vol: &v,
        meanwhile: Meanwhile::Worker(two.file_id),
    };
    let back = v.restore(&racing, "s1", two.version_token, None).await?;
    assert_eq!(read(&f, &back.head_object)?.as_deref(), Some(&b"one"[..]));

    // With no engine, the folder loses version 1 under the second copy.
    let (v, f) = (volume().await?, Folder::new());
    v.save(&f, b"one").await?;
    let two = v.save(&f, b"two").await?;
    let racing = Racing {
        folder: &f,
        vol: &v,
        meanwhile: Meanwhile::Worker(two.file_id),
    };
    assert_eq!(
        class(v.restore(&racing, "s1", two.version_token, None).await),
        Some("KRISHIV_FILE_VERSION_GONE")
    );
    assert_eq!((staged(&f)?, v.count(OPEN).await?), (0, 0));
    Ok(())
}

#[tokio::test]
async fn a_file_made_while_an_undelete_copies_keeps_the_path() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.save(&f, b"one").await?;
    v.drain(&f, one.file_id).await?;
    let gone = v.delete().await?;
    v.drain(&f, gone.file_id).await?;
    let racing = Racing {
        folder: &f,
        vol: &v,
        meanwhile: Meanwhile::Save,
    };
    // The new file's copy has not run: the path is empty and the unique index decides.
    assert_eq!(
        class(
            v.restore(&racing, "s1", gone.version_token, Some(gone.file_id))
                .await
        ),
        Some("KRISHIV_FILE_CHANGED")
    );
    let live = v.live().await?.ok_or("no file")?;
    assert_ne!(live.file_id, gone.file_id);
    assert_eq!((v.count(OPEN).await?, v.count(BYTES).await?), (0, 3));
    Ok(())
}

#[tokio::test]
async fn a_copy_the_store_refuses_or_loses_restores_nothing() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    v.save(&f, b"one").await?;
    let two = v.save(&f, b"two").await?;
    let with = |error| Racing {
        folder: &f,
        vol: &v,
        meanwhile: Meanwhile::Fails(error),
    };
    let large = with(|key| StorageError::TooLargeToCopy {
        key,
        size: 6,
        max: 5,
    });
    assert_eq!(
        class(v.restore(&large, "s1", two.version_token, None).await),
        Some("KRISHIV_FILE_TOO_LARGE_TO_MOVE")
    );
    let lost = with(|key| StorageError::WriteTimeout { key });
    assert_eq!(
        class(v.restore(&lost, "s1", two.version_token, None).await),
        Some("KRISHIV_FILE_HANDLE_EMPTY")
    );
    assert_eq!((v.live().await?, v.count(OPEN).await?), (Some(two), 0));
    Ok(())
}

/// Allows one verb on volumes.
struct Only(&'static str);

impl AccessCheck for Only {
    fn check<'a>(
        &'a self,
        _: &'a Caller,
        verb: &'static str,
        kind: &'static str,
        _: &'static RouteEntry,
        _: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async move {
            if (verb, kind) == (self.0, "volume") {
                Ok(())
            } else {
                Err(ApiError::new(ErrorCode::PermissionDenied, "No."))
            }
        })
    }
}

/// The person's `principals` row.
async fn principal(v: &Vol) -> TestResult {
    let mut tx = v.db.store.organization(v.org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'Ana', 'ana', 'ana@example.com', 'ana@example.com')",
    )
    .bind(v.org)
    .bind(v.person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

fn app(v: &Vol, f: &Folder, verb: &'static str) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(entries()).map_err(|p| format!("{p:?}"))?;
    let clock = Arc::new(ManualClock::at(jiff::Timestamp::now()));
    let router = ApiRouter::new(table, Listener::Public)
        .access(Arc::new(Only(verb)))
        .idempotency(Idempotency::new(v.db.store.clone(), clock))
        .authenticate(Extension(Caller {
            org_id: v.org,
            principal_id: v.person,
        }));
    let files = Files::new(
        v.db.store.clone(),
        Arc::new(f.backend.clone()),
        Arc::new(holds::HoldsAll),
    );
    Ok(mount_files(router, &files)?.finish((), FrameConfig::default())?)
}

async fn post(
    app: &Router,
    v: &Vol,
    path: &str,
    key: &str,
    body: &Value,
) -> Result<(StatusCode, bool, Value), Box<dyn Error>> {
    let request = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/w/{}/volumes/{}/files/{path}:restore",
            WorkspaceId::from_uuid(v.ws),
            VolumeId::from_uuid(v.volume)
        ))
        .header("content-type", "application/json")
        .header("idempotency-key", key)
        .body(Body::from(body.to_string()))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let replayed = response.headers().contains_key("idempotency-replayed");
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, replayed, serde_json::from_slice(&bytes)?))
}

#[tokio::test]
async fn the_route_restores_once_and_replays_its_answer() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    principal(&v).await?;
    v.save(&f, b"one").await?;
    let two = v.save(&f, b"second").await?;
    let app = app(&v, &f, "write")?;

    let body = json!({"version": "s1", "if_version": two.version_token});
    let (status, replayed, first) = post(&app, &v, "a", "k1", &body).await?;
    assert_eq!((status, replayed), (StatusCode::OK, false), "{first}");
    let file: FileEntry = serde_json::from_value(first.clone())?;
    assert_eq!((file.path.as_str(), file.size), ("a", 3));
    assert_eq!(file.file_id, FileId::from_uuid(two.file_id));
    assert_eq!(v.live().await?.map(|l| l.version_token), Some(file.version));
    let (status, replayed, again) = post(&app, &v, "a", "k1", &body).await?;
    assert_eq!((status, replayed, again), (StatusCode::OK, true, first));
    assert_eq!(v.names(two.file_id).await?, ["s3", "s2", "s1"]);

    let (status, _, stale) = post(&app, &v, "a", "k2", &body).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(stale["error"]["class"], "KRISHIV_FILE_CHANGED", "{stale}");

    v.drain(&f, two.file_id).await?;
    let gone = v.delete().await?;
    let undo = json!({"version": "s3", "if_version": gone.version_token,
                      "file_id": FileId::from_uuid(gone.file_id)});
    let (status, _, busy) = post(&app, &v, "a", "k3", &undo).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(busy["error"]["class"], "KRISHIV_FILE_BUSY", "{busy}");
    v.drain(&f, gone.file_id).await?;
    let (status, _, back) = post(&app, &v, "a", "k4", &undo).await?;
    assert_eq!(status, StatusCode::OK, "{back}");
    assert_eq!(back["file_id"], undo["file_id"]);
    // The replay left none.
    let records = records(&v).await?;
    assert_eq!(count(&records, "file.restore", "allowed"), 2, "{records:?}");
    assert_eq!(count(&records, "file.restore", "failed"), 2, "{records:?}");
    Ok(())
}

#[tokio::test]
async fn a_bad_restore_is_refused() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    principal(&v).await?;
    let one = v.save(&f, b"one").await?;
    let body = json!({"version": "s1", "if_version": one.version_token});
    let reader = app(&v, &f, "read")?;
    assert_eq!(
        post(&reader, &v, "a", "k1", &body).await?.0,
        StatusCode::FORBIDDEN
    );
    let app = app(&v, &f, "write")?;
    for (path, body) in [
        (
            "a",
            json!({"version": "1", "if_version": one.version_token}),
        ),
        ("a", json!({"version": "s1"})),
        (
            "a",
            json!({"version": "s1", "if_version": one.version_token, "to": "b"}),
        ),
        ("a%2F%2Fb", body.clone()),
    ] {
        let (status, _, answer) = post(&app, &v, path, "k2", &body).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path} {body}: {answer}");
    }
    for path in ["b", ".staging%2Fa"] {
        let (status, _, answer) = post(&app, &v, path, "k3", &body).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {answer}");
    }
    Ok(())
}
