// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The file copy worker on a real Postgres, on a folder store and on MinIO (a missing MinIO fails the
//! `minio_` tests, never skips them).

use std::error::Error;

use krishiv_platform_catalog::volumes::FilePath;
use krishiv_platform_catalog::volumes::commit_read;
use krishiv_platform_catalog::volumes::copy_mark::{COPY_MARK, CopyKeys, MarkedVersion};
use krishiv_platform_catalog::volumes::copy_worker::{CopyError, Step, copy_next};
use krishiv_platform_catalog::volumes::files;
use krishiv_platform_catalog::volumes::handles::{self, Cut, Handle, MAX_LIFETIME};
use krishiv_platform_catalog::volumes::versions;
use krishiv_platform_ext::storage::checksum::base64;
use krishiv_platform_ext::storage::sigv4::Method;
use krishiv_platform_ext::storage::{
    Copied, CopyRequest, KeyGrant, KeyMode, KeyRequest, ObjectEntry, ObjectStat, PartSpec, PartUrl,
    Prefix, StaticBackend, StorageBackend, StorageError, StoredPart, UploadedPart,
};
use krishiv_platform_ext_tests::http::TcpTransport;
use krishiv_platform_ext_tests::minio::{Minio, ROOT};
use krishiv_platform_types::{FileId, PlatformId, VolumeId};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

mod common;

use common::{Folder, TestResult, Vol, volume};

const PATH: &str = "a/b.csv";
const PATH_KEY: &str = "w/v/1/a/b.csv";

fn keys() -> Result<CopyKeys, Box<dyn Error>> {
    Ok(CopyKeys::new(b"region-copy-key".to_vec(), None)?)
}

/// A store the tests write to from outside the platform, and its backend.
trait Lake {
    type Backend: StorageBackend;
    fn backend(&self) -> &Self::Backend;
    /// Writes `bytes` at `key` with a SHA-256 checksum, as an upload does (and `meta`, `x-amz-meta-*`).
    async fn put(&self, key: &str, bytes: &[u8], meta: &[(&str, &str)]) -> TestResult;
    async fn remove(&self, key: &str) -> TestResult;
    async fn bytes(&self, key: &str) -> Result<Option<Vec<u8>>, Box<dyn Error>> {
        Ok(
            match self.backend().read(&Prefix::key(key)?, 1 << 20).await {
                Ok(b) => Some(b),
                Err(krishiv_platform_ext::storage::StorageError::NotFound { .. }) => None,
                Err(e) => return Err(e.into()),
            },
        )
    }
}

impl Lake for Folder {
    type Backend = krishiv_platform_ext::storage::folder::FolderBackend;
    fn backend(&self) -> &Self::Backend {
        &self.backend
    }
    async fn put(&self, key: &str, bytes: &[u8], _meta: &[(&str, &str)]) -> TestResult {
        Folder::put(self, key, bytes)
    }
    async fn remove(&self, key: &str) -> TestResult {
        Folder::remove(self, key)
    }
}

/// An ext-tests error as this file's.
fn ext(e: krishiv_platform_ext_tests::Error) -> Box<dyn Error> {
    e
}

struct S3 {
    minio: Minio,
    backend: StaticBackend<TcpTransport>,
}

impl S3 {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let minio = Minio::new().await.map_err(ext)?;
        let backend = minio.static_backend().map_err(ext)?;
        Ok(Self { minio, backend })
    }
}

impl Lake for S3 {
    type Backend = StaticBackend<TcpTransport>;
    fn backend(&self) -> &Self::Backend {
        &self.backend
    }
    async fn put(&self, key: &str, bytes: &[u8], meta: &[(&str, &str)]) -> TestResult {
        let sum = base64(&Sha256::digest(bytes));
        let mut headers = vec![("x-amz-checksum-sha256".to_owned(), sum)];
        headers.extend(
            meta.iter()
                .map(|(k, v)| (format!("x-amz-meta-{k}"), (*v).to_owned())),
        );
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let r = self
            .minio
            .send(
                self.minio.root_key(),
                Method::Put,
                &format!("{ROOT}{key}"),
                bytes.to_vec(),
                &[],
                &headers,
            )
            .await
            .map_err(ext)?;
        if r.status == 200 {
            Ok(())
        } else {
            Err(format!("put {key}: HTTP {}", r.status).into())
        }
    }
    async fn remove(&self, key: &str) -> TestResult {
        self.minio
            .delete(self.minio.root_key(), key)
            .await
            .map_err(ext)?;
        Ok(())
    }
}

impl Vol {
    /// A save of `bytes` at [`PATH`]: a handle cut on the file's current token, its upload, its commit.
    async fn save<L: Lake>(
        &self,
        lake: &L,
        bytes: &[u8],
        replace_head: bool,
    ) -> Result<Handle, Box<dyn Error>> {
        let path = FilePath::new(PATH)?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let token: Option<Uuid> = sqlx::query_scalar(
            "SELECT version_token FROM volume_files WHERE path = $1 AND deleted_at IS NULL",
        )
        .bind(PATH)
        .fetch_optional(&mut *tx)
        .await?;
        let h = handles::cut(
            &mut tx,
            &Cut {
                volume_id: self.volume,
                path: &path,
                principal_id: self.person,
                if_version: token,
                replace_head,
                lifetime: MAX_LIFETIME,
            },
        )
        .await?;
        tx.commit().await?;
        lake.put(&h.staging_key, bytes, &[]).await?;
        commit_read::commit(
            &self.db.store,
            self.org,
            self.ws,
            lake.backend(),
            h.file_id,
            h.id,
        )
        .await?;
        Ok(h)
    }

    /// Deletes the file at [`PATH`] with its current token.
    async fn delete(&self) -> TestResult {
        let path = FilePath::new(PATH)?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let file = files::find(&mut tx, self.volume, &path)
            .await?
            .ok_or("no file")?;
        files::delete(&mut tx, self.volume, &path, file.version_token, self.person).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The file's `delete_done`.
    async fn delete_done(&self, file: Uuid) -> Result<bool, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(
            sqlx::query_scalar("SELECT delete_done FROM volume_files WHERE id = $1")
                .bind(file)
                .fetch_one(&mut *tx)
                .await?,
        )
    }

    async fn step<L: Lake>(&self, lake: &L, file: Uuid) -> Result<Step, CopyError> {
        let keys = keys().map_err(|e| CopyError::Unsupported {
            kind: e.to_string(),
        })?;
        copy_next(
            &self.db.store,
            self.org,
            self.ws,
            lake.backend(),
            &keys,
            file,
        )
        .await
    }

    /// The file's `head_object`, `copied_etag`, `version_seq` and whether it is deleted.
    async fn file(
        &self,
        file: Uuid,
    ) -> Result<(Option<String>, Option<String>, i64, bool), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_as(
            "SELECT head_object, copied_etag, version_seq, deleted_at IS NOT NULL FROM volume_files WHERE id = $1",
        )
        .bind(file)
        .fetch_one(&mut *tx)
        .await?)
    }

    /// Each version's `kind`, `state` and `versions_key`, in order.
    async fn versions(
        &self,
        file: Uuid,
    ) -> Result<Vec<(String, String, Option<String>)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_as(
            "SELECT kind, state, versions_key FROM file_versions WHERE file_id = $1 ORDER BY version_seq",
        )
        .bind(file)
        .fetch_all(&mut *tx)
        .await?)
    }

    /// The `file.written` events of `file`, oldest first: `version_seq` and path.
    async fn written(&self, file: Uuid) -> Result<Vec<(i64, String)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_as(
            "SELECT (data->>'version_seq')::bigint, data->>'path' FROM outbox \
             WHERE type = 'file.written' AND subject_id = $1 ORDER BY insert_order",
        )
        .bind(file)
        .fetch_all(&mut *tx)
        .await?)
    }

    async fn staged_etag(&self, h: &Handle) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(
            sqlx::query_scalar("SELECT staged_etag FROM file_write_handles WHERE id = $1")
                .bind(h.id)
                .fetch_one(&mut *tx)
                .await?,
        )
    }
}

fn written(seq: i64, path: &str) -> (i64, String) {
    (seq, path.to_owned())
}

fn row(kind: &str, state: &str, versions_key: Option<&str>) -> (String, String, Option<String>) {
    (
        kind.to_owned(),
        state.to_owned(),
        versions_key.map(str::to_owned),
    )
}

/// A first save and the next, each copied in order, the staging objects deleted; the record of the first
/// leaves the head on the second's staging key (a later version is already the head).
async fn two_saves_in_order<L: Lake>(v: &Vol, lake: &L) -> TestResult {
    let one = v.save(lake, b"one", false).await?;
    let two = v.save(lake, b"two", false).await?;
    let file = one.file_id;
    assert_eq!(
        v.step(lake, file).await?,
        Step::Copied {
            seq: 1,
            own_copy: false
        }
    );
    let (head, etag, seq, _) = v.file(file).await?;
    assert_eq!((head.as_deref(), seq), (Some(two.staging_key.as_str()), 2));
    let at_path = lake
        .backend()
        .stat(&Prefix::key(PATH_KEY)?)
        .await?
        .ok_or("no copy")?;
    assert_eq!(etag.as_deref(), Some(at_path.etag.as_str()));
    assert_eq!(lake.bytes(&one.staging_key).await?, None, "staging deleted");
    assert_eq!(
        v.step(lake, file).await?,
        Step::Copied {
            seq: 2,
            own_copy: false
        }
    );
    assert_eq!(lake.bytes(PATH_KEY).await?.as_deref(), Some(&b"two"[..]));
    assert_eq!(v.file(file).await?.0.as_deref(), Some(PATH_KEY));
    assert_eq!(lake.bytes(&two.staging_key).await?, None);
    assert_eq!(
        v.versions(file).await?,
        vec![row("save", "copied", None), row("save", "copied", None)]
    );
    assert_eq!(v.step(lake, file).await?, Step::Idle);
    Ok(())
}

#[tokio::test]
async fn two_saves_are_copied_in_order_on_a_folder() -> TestResult {
    two_saves_in_order(&volume().await?, &Folder::new()).await
}

#[tokio::test]
async fn minio_two_saves_are_copied_in_order() -> TestResult {
    two_saves_in_order(&volume().await?, &S3::new().await?).await
}

#[tokio::test]
async fn a_replaced_version_is_skipped() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.save(&f, b"draft", true).await?;
    let two = v.save(&f, b"draft 2", true).await?;
    assert_eq!(v.step(&f, one.file_id).await?, Step::Skipped(1));
    assert_eq!(f.bytes(&one.staging_key).await?, None);
    assert_eq!(f.bytes(PATH_KEY).await?, None, "nothing copied");
    assert_eq!(
        v.step(&f, one.file_id).await?,
        Step::Copied {
            seq: 2,
            own_copy: false
        }
    );
    assert_eq!(f.bytes(PATH_KEY).await?.as_deref(), Some(&b"draft 2"[..]));
    assert_eq!(f.bytes(&two.staging_key).await?, None);
    assert_eq!(
        v.versions(one.file_id).await?[0],
        row("save", "skipped", None)
    );
    assert_eq!(v.written(one.file_id).await?, [written(2, PATH)]);
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let (workspace, actor, data): (Uuid, serde_json::Value, serde_json::Value) =
        sqlx::query_as("SELECT workspace_id, actor, data FROM outbox WHERE type = 'file.written'")
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(workspace, v.ws);
    assert_eq!(
        actor,
        serde_json::json!({ "principal_id": v.person.to_string() })
    );
    assert_eq!(
        data,
        serde_json::json!({
            "volume_id": VolumeId::from_uuid(v.volume).to_string(),
            "file_id": FileId::from_uuid(one.file_id).to_string(),
            "path": PATH,
            "version_seq": 2,
        })
    );
    Ok(())
}

#[tokio::test]
async fn an_outside_write_is_adopted_and_the_version_goes_to_versions() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.save(&f, b"one", false).await?;
    let file = one.file_id;
    v.step(&f, file).await?;
    v.save(&f, b"two", false).await?;
    f.put(PATH_KEY, b"engine")?;
    assert_eq!(
        v.step(&f, file).await?,
        Step::Adopted {
            seq: 2,
            delete: false
        }
    );
    let kept = format!("w/v/1/.versions/{file}/s2");
    assert_eq!(f.bytes(&kept).await?.as_deref(), Some(&b"two"[..]));
    assert_eq!(
        f.bytes(PATH_KEY).await?.as_deref(),
        Some(&b"engine"[..]),
        "the path is not touched"
    );
    let engine = f
        .backend
        .stat(&Prefix::key(PATH_KEY)?)
        .await?
        .ok_or("gone")?;
    let (head, etag, seq, deleted) = v.file(file).await?;
    assert_eq!(
        (head.as_deref(), etag, seq, deleted),
        (Some(PATH_KEY), Some(engine.etag), 3, false)
    );
    assert_eq!(
        v.versions(file).await?,
        vec![
            row("save", "copied", None),
            row("save", "in_versions", Some(&kept)),
            row("outside", "copied", None),
        ]
    );
    assert_eq!(v.step(&f, file).await?, Step::Idle);
    assert_eq!(v.written(file).await?, [written(1, PATH), written(3, PATH)]);
    Ok(())
}

/// An outside delete of the path: the file is deleted with it, the version kept in `.versions/`.
async fn outside_delete<L: Lake>(v: &Vol, f: &L) -> TestResult {
    let one = v.save(f, b"one", false).await?;
    let file = one.file_id;
    v.step(f, file).await?;
    let two = v.save(f, b"two", false).await?;
    f.remove(PATH_KEY).await?;
    assert_eq!(
        v.step(f, file).await?,
        Step::Adopted {
            seq: 2,
            delete: true
        }
    );
    assert_eq!(f.bytes(PATH_KEY).await?, None);
    assert_eq!(f.bytes(&two.staging_key).await?, None);
    let (_, etag, seq, deleted) = v.file(file).await?;
    assert_eq!((etag, seq, deleted), (None, 3, true));
    assert_eq!(
        v.written(file).await?,
        [written(1, PATH)],
        "none for a delete"
    );
    let kinds: Vec<_> = v
        .versions(file)
        .await?
        .into_iter()
        .map(|r| (r.0, r.1))
        .collect();
    assert_eq!(
        kinds,
        [
            ("save", "copied"),
            ("save", "in_versions"),
            ("delete", "copied")
        ]
        .map(|(k, s)| (k.to_owned(), s.to_owned()))
    );
    Ok(())
}

#[tokio::test]
async fn an_outside_delete_is_adopted_on_a_folder() -> TestResult {
    outside_delete(&volume().await?, &Folder::new()).await
}

#[tokio::test]
async fn minio_an_outside_delete_is_adopted() -> TestResult {
    outside_delete(&volume().await?, &S3::new().await?).await
}

/// Behind a later save the head stays that save's; only the outside `ETag` is taken, so the later save's copy
/// goes over the engine's bytes.
#[tokio::test]
async fn behind_a_later_save_only_the_etag_is_adopted() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.save(&f, b"one", false).await?;
    let file = one.file_id;
    v.step(&f, file).await?;
    v.save(&f, b"two", false).await?;
    let three = v.save(&f, b"three", false).await?;
    f.put(PATH_KEY, b"engine")?;
    assert_eq!(
        v.step(&f, file).await?,
        Step::Adopted {
            seq: 2,
            delete: false
        }
    );
    assert_eq!(
        v.written(file).await?,
        [written(1, PATH)],
        "the later save announces the path"
    );
    let engine = f
        .backend
        .stat(&Prefix::key(PATH_KEY)?)
        .await?
        .ok_or("gone")?;
    let (head, etag, seq, _) = v.file(file).await?;
    assert_eq!(
        (head, etag, seq),
        (Some(three.staging_key.clone()), Some(engine.etag), 3)
    );
    assert_eq!(
        v.step(&f, file).await?,
        Step::Copied {
            seq: 3,
            own_copy: false
        }
    );
    assert_eq!(f.bytes(PATH_KEY).await?.as_deref(), Some(&b"three"[..]));
    assert_eq!(
        v.versions(file).await?.len(),
        3,
        "no outside row behind a later save"
    );
    Ok(())
}

/// A folder keeps no marks, so a copy that landed with its answer lost is taken for an outside write: its bytes
/// are adopted and the version kept in `.versions/` (nothing is lost).
#[tokio::test]
async fn on_a_folder_a_lost_answer_is_its_own_copy() -> TestResult {
    // The folder store keeps no mark, but its ETag is the content's SHA-256: the staging object's ETag and size
    // at the path are this version's bytes.
    let (v, f) = (volume().await?, Folder::new());
    let one = v.save(&f, b"one", false).await?;
    f.put(PATH_KEY, b"one")?;
    assert_eq!(
        v.step(&f, one.file_id).await?,
        Step::Copied {
            seq: 1,
            own_copy: true
        }
    );
    let (head, _, seq, _) = v.file(one.file_id).await?;
    assert_eq!((head.as_deref(), seq), (Some(PATH_KEY), 1));
    assert_eq!(
        v.versions(one.file_id).await?,
        vec![row("save", "copied", None)]
    );
    assert_eq!(f.bytes(&one.staging_key).await?, None);
    Ok(())
}

/// A folder store on which something happens just before a copy. Into `.versions/`: the file's `copied_etag` moves, as
/// a later record would, so the adoption's recheck fails with the version still `pending`. To [`NEW_KEY`]: another
/// worker does the whole rename but its last write, so the old key is clear and the row still `pending`.
struct Racing<'a> {
    folder: Folder,
    vol: &'a Vol,
    file: Uuid,
    /// The other worker's delete of the old key is not done yet.
    back: bool,
    /// Copies to the path and removals are refused and change nothing.
    refuses: bool,
}

impl StorageBackend for Racing<'_> {
    fn key_mode(&self) -> KeyMode {
        self.folder.backend.key_mode()
    }
    async fn cut_key(&self, request: &KeyRequest) -> Result<KeyGrant, StorageError> {
        self.folder.backend.cut_key(request).await
    }
    async fn list(&self, prefix: &Prefix) -> Result<Vec<ObjectEntry>, StorageError> {
        self.folder.backend.list(prefix).await
    }
    async fn read(&self, key: &Prefix, max: u64) -> Result<Vec<u8>, StorageError> {
        self.folder.backend.read(key, max).await
    }
    async fn stat(&self, key: &Prefix) -> Result<Option<ObjectStat>, StorageError> {
        self.folder.backend.stat(key).await
    }
    async fn sha256(&self, key: &Prefix, max: u64) -> Result<[u8; 32], StorageError> {
        self.folder.backend.sha256(key, max).await
    }

    async fn read_range(
        &self,
        key: &Prefix,
        etag: &str,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, StorageError> {
        self.folder.backend.read_range(key, etag, offset, len).await
    }
    async fn put_new(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        body: Vec<u8>,
    ) -> Result<(), StorageError> {
        self.folder.backend.put_new(request, key, body).await
    }
    async fn delete(&self, key: &Prefix) -> Result<(), StorageError> {
        self.folder.backend.delete(key).await
    }
    async fn delete_match(&self, key: &Prefix, etag: &str) -> Result<bool, StorageError> {
        if self.refuses {
            return Ok(false);
        }
        self.folder.backend.delete_match(key, etag).await
    }
    async fn copy_with(&self, request: &CopyRequest) -> Result<Copied, StorageError> {
        if self.refuses && request.target.as_str() == PATH_KEY {
            return Err(StorageError::TargetChanged {
                key: PATH_KEY.to_owned(),
            });
        }
        if request.target.as_str().contains("/.versions/") {
            let moved = async {
                let mut tx = self
                    .vol
                    .db
                    .store
                    .workspace(self.vol.org, self.vol.ws)
                    .await?;
                sqlx::query("UPDATE volume_files SET copied_etag = '\"raced\"' WHERE id = $1")
                    .bind(self.file)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                Ok::<_, Box<dyn Error>>(())
            };
            moved.await.map_err(|e| StorageError::Io {
                key: e.to_string(),
                source: std::io::Error::other("the race's update failed"),
            })?;
        }
        if request.target.as_str() == NEW_KEY {
            let other = async {
                self.vol.step(&self.folder, self.file).await?;
                let mut tx = self
                    .vol
                    .db
                    .store
                    .workspace(self.vol.org, self.vol.ws)
                    .await?;
                sqlx::query("UPDATE file_versions SET state = 'pending' WHERE kind = 'rename'")
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                if self.back {
                    self.folder.put(PATH_KEY, b"one")?;
                }
                Ok::<_, Box<dyn Error>>(())
            };
            other.await.map_err(|e| StorageError::Io {
                key: e.to_string(),
                source: std::io::Error::other("the other worker failed"),
            })?;
        }
        self.folder.backend.copy_with(request).await
    }
    async fn start_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
    ) -> Result<String, StorageError> {
        self.folder.backend.start_upload(request, key).await
    }
    async fn part_url(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        part: &PartSpec,
        expires_secs: u32,
    ) -> Result<PartUrl, StorageError> {
        self.folder
            .backend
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
        self.folder
            .backend
            .put_part(request, key, upload_id, part, body)
            .await
    }
    async fn list_parts(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<Vec<StoredPart>, StorageError> {
        self.folder
            .backend
            .list_parts(request, key, upload_id)
            .await
    }
    async fn complete_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        parts: &[UploadedPart],
    ) -> Result<(), StorageError> {
        self.folder
            .backend
            .complete_upload(request, key, upload_id, parts)
            .await
    }
    async fn abort_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<(), StorageError> {
        self.folder
            .backend
            .abort_upload(request, key, upload_id)
            .await
    }
    fn etag_is_content_sha256(&self) -> bool {
        self.folder.backend.etag_is_content_sha256()
    }
}

impl Lake for Racing<'_> {
    type Backend = Self;
    fn backend(&self) -> &Self {
        self
    }
    async fn put(&self, key: &str, bytes: &[u8], _meta: &[(&str, &str)]) -> TestResult {
        self.folder.put(key, bytes)
    }
    async fn remove(&self, key: &str) -> TestResult {
        self.folder.remove(key)
    }
}

/// The adoption's recheck fails and the version stays `pending`: its staging object is kept for the next run.
#[tokio::test]
async fn a_failed_adoption_recheck_keeps_the_staging_object() -> TestResult {
    let v = volume().await?;
    let mut lake = Racing {
        folder: Folder::new(),
        vol: &v,
        file: Uuid::nil(),
        back: false,
        refuses: false,
    };
    let one = v.save(&lake, b"one", false).await?;
    lake.file = one.file_id;
    lake.put(PATH_KEY, b"engine", &[]).await?;
    assert_eq!(v.step(&lake, one.file_id).await?, Step::Moved(1));
    assert_eq!(v.versions(one.file_id).await?[0].1, "pending");
    assert_eq!(
        lake.bytes(&one.staging_key).await?.as_deref(),
        Some(&b"one"[..])
    );
    Ok(())
}

/// A store that refuses to write over or remove the file's own unchanged object: nothing is adopted and nothing
/// is recorded, and a later call does the step.
#[tokio::test]
async fn a_refusal_over_an_unchanged_object_is_tried_again() -> TestResult {
    let v = volume().await?;
    let mut lake = Racing {
        folder: Folder::new(),
        vol: &v,
        file: Uuid::nil(),
        back: false,
        refuses: false,
    };
    // `lake.file` stays nil, so the wrapper's other race changes no row.
    let file = v.save(&lake, b"one", false).await?.file_id;
    v.step(&lake, file).await?;

    v.save(&lake, b"two", false).await?;
    lake.refuses = true;
    let r = v.step(&lake, file).await;
    assert!(matches!(r, Err(CopyError::Refused { .. })), "{r:?}");
    assert_eq!(v.versions(file).await?[1].1, "pending");
    lake.refuses = false;
    assert_eq!(
        v.step(&lake, file).await?,
        Step::Copied {
            seq: 2,
            own_copy: false
        }
    );
    assert_eq!(lake.bytes(PATH_KEY).await?.as_deref(), Some(&b"two"[..]));

    v.delete().await?;
    lake.refuses = true;
    let r = v.step(&lake, file).await;
    assert!(matches!(r, Err(CopyError::Refused { .. })), "{r:?}");
    assert!(!v.delete_done(file).await?);
    lake.refuses = false;
    assert_eq!(
        v.step(&lake, file).await?,
        Step::Deleted {
            seq: 3,
            removed: true
        }
    );
    assert_eq!(lake.bytes(PATH_KEY).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_pending_version_without_its_staging_object_is_an_error() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.save(&f, b"one", false).await?;
    f.remove(&one.staging_key)?;
    let r = v.step(&f, one.file_id).await;
    assert!(matches!(r, Err(CopyError::StagingGone { .. })), "{r:?}");
    assert_eq!(v.versions(one.file_id).await?[0].1, "pending");
    Ok(())
}

const NEW_KEY: &str = "w/v/1/new";

/// The rows a move to [`NEW_KEY`] writes, for a file with one copied version.
async fn rename_to_new(v: &Vol, file: Uuid) -> TestResult {
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    sqlx::query(
        "INSERT INTO file_versions \
             (org_id, workspace_id, id, file_id, version_seq, kind, kept, state, store_key, source_key) \
         SELECT org_id, workspace_id, gen_random_uuid(), id, version_seq + 1, 'rename', false, 'pending', $3, $2 \
         FROM volume_files WHERE id = $1",
    )
    .bind(file)
    .bind(PATH_KEY)
    .bind(NEW_KEY)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE volume_files SET path = 'new', version_seq = version_seq + 1 WHERE id = $1",
    )
    .bind(file)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// A second run of a rename that another run has copied and recorded changes nothing: what is missing at the old key is
/// the move's own delete, and what is at the new key its own copy.
#[tokio::test]
async fn a_rename_recorded_by_another_run_is_left_to_it() -> TestResult {
    for back in [false, true] {
        let v = volume().await?;
        let mut lake = Racing {
            folder: Folder::new(),
            vol: &v,
            file: Uuid::nil(),
            back,
            refuses: false,
        };
        let file = v.save(&lake, b"one", false).await?.file_id;
        v.step(&lake, file).await?;
        rename_to_new(&v, file).await?;
        lake.file = file;
        assert_eq!(v.step(&lake, file).await?, Step::Moved(2), "{back}");
        let (head, _, seq, deleted) = v.file(file).await?;
        assert_eq!(
            (head.as_deref(), seq, deleted),
            (Some(NEW_KEY), 2, false),
            "{back}"
        );
        let rows = v.versions(file).await?;
        assert_eq!(rows[1..], [row("rename", "pending", None)], "{back}");
        // The next run ends the rename.
        let renamed = Step::Renamed {
            seq: 2,
            own_copy: true,
        };
        assert_eq!(v.step(&lake, file).await?, renamed, "{back}");
        assert_eq!(v.step(&lake, file).await?, Step::Idle, "{back}");
        assert_eq!(
            v.written(file).await?,
            [written(1, PATH), written(2, "new")],
            "{back}"
        );
        assert_eq!(lake.bytes(PATH_KEY).await?, None, "{back}");
        assert_eq!(lake.bytes(NEW_KEY).await?.as_deref(), Some(&b"one"[..]));
    }
    Ok(())
}

/// The engine's object at a move's new key is adopted: one event, for the adopted row at the new path.
#[tokio::test]
async fn an_outside_write_at_a_new_key_is_announced_once() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let file = v.save(&f, b"one", false).await?.file_id;
    v.step(&f, file).await?;
    rename_to_new(&v, file).await?;
    f.put(NEW_KEY, b"engine")?;
    assert_eq!(
        v.step(&f, file).await?,
        Step::Adopted {
            seq: 2,
            delete: false
        }
    );
    assert_eq!(
        v.written(file).await?,
        [written(1, PATH), written(3, "new")]
    );
    Ok(())
}

/// An outside write adopted at the old path while a rename waits gets a later number than the rename, so only the
/// rename announces, at the path the object ends up at: the events' `seq` never falls.
#[tokio::test]
async fn an_outside_write_before_a_waiting_rename_keeps_the_events_in_order() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let file = v.save(&f, b"one", false).await?.file_id;
    v.step(&f, file).await?;
    v.save(&f, b"two", false).await?;
    rename_to_new(&v, file).await?;
    f.put(PATH_KEY, b"engine")?;
    assert_eq!(
        v.step(&f, file).await?,
        Step::Adopted {
            seq: 2,
            delete: false
        }
    );
    assert_eq!(
        v.step(&f, file).await?,
        Step::Renamed {
            seq: 3,
            own_copy: false
        }
    );
    assert_eq!(f.bytes(NEW_KEY).await?.as_deref(), Some(&b"engine"[..]));
    assert_eq!(
        v.written(file).await?,
        [written(1, PATH), written(3, "new")]
    );
    Ok(())
}

/// A rename moves the object to its new key and clears the old one; a repeat after a lost answer, with the copy at the
/// new key and the object still at the old one, finds its own copy.
async fn a_rename_moves_the_object<L: Lake>(v: &Vol, lake: &L, lost: bool) -> TestResult {
    let file = v.save(lake, b"one", false).await?.file_id;
    v.step(lake, file).await?;
    rename_to_new(v, file).await?;
    if lost {
        let etag = v.file(file).await?.1.ok_or("never copied")?;
        let mark = keys()?.mark(&MarkedVersion {
            file_id: file,
            version_seq: 2,
            staged_etag: &etag,
        });
        let mut request = CopyRequest::new(Prefix::key(PATH_KEY)?, Prefix::key(NEW_KEY)?);
        request.metadata = vec![(COPY_MARK.to_owned(), mark)];
        lake.backend().copy_with(&request).await?;
    }
    let own_copy = lost;
    assert_eq!(
        v.step(lake, file).await?,
        Step::Renamed { seq: 2, own_copy }
    );
    assert_eq!(v.step(lake, file).await?, Step::Idle);
    assert_eq!(lake.bytes(PATH_KEY).await?, None);
    assert_eq!(lake.bytes(NEW_KEY).await?.as_deref(), Some(&b"one"[..]));
    assert_eq!(v.file(file).await?.0.as_deref(), Some(NEW_KEY));
    assert_eq!(v.versions(file).await?[1], row("rename", "copied", None));
    Ok(())
}

#[tokio::test]
async fn a_rename_moves_the_object_on_a_folder() -> TestResult {
    a_rename_moves_the_object(&volume().await?, &Folder::new(), false).await?;
    a_rename_moves_the_object(&volume().await?, &Folder::new(), true).await
}

#[tokio::test]
async fn minio_a_rename_moves_the_object() -> TestResult {
    a_rename_moves_the_object(&volume().await?, &S3::new().await?, false).await?;
    a_rename_moves_the_object(&volume().await?, &S3::new().await?, true).await
}

/// A file deleted before its first copy: the copy lands first, then the path is cleared. The store keeps no
/// versions, so the bytes are in `.versions/`, named on the save's row for an undelete.
async fn a_delete_clears_the_path<L: Lake>(v: &Vol, lake: &L) -> TestResult {
    let file = v.save(lake, b"one", false).await?.file_id;
    v.delete().await?;
    assert_eq!(
        v.step(lake, file).await?,
        Step::Copied {
            seq: 1,
            own_copy: false
        }
    );
    assert!(!v.delete_done(file).await?);
    assert_eq!(
        v.step(lake, file).await?,
        Step::Deleted {
            seq: 2,
            removed: true
        }
    );
    assert_eq!(lake.bytes(PATH_KEY).await?, None);
    let kept = format!("w/v/1/.versions/{file}/s1");
    assert_eq!(lake.bytes(&kept).await?.as_deref(), Some(&b"one"[..]));
    assert_eq!(
        v.versions(file).await?,
        vec![
            row("save", "copied", Some(&kept)),
            row("delete", "copied", None)
        ]
    );
    assert!(v.delete_done(file).await?);
    let (_, etag, seq, deleted) = v.file(file).await?;
    assert_eq!((etag, seq, deleted), (None, 2, true));
    assert_eq!(v.step(lake, file).await?, Step::Idle);
    Ok(())
}

#[tokio::test]
async fn a_delete_clears_the_path_on_a_folder() -> TestResult {
    a_delete_clears_the_path(&volume().await?, &Folder::new()).await
}

#[tokio::test]
async fn minio_a_delete_clears_the_path() -> TestResult {
    a_delete_clears_the_path(&volume().await?, &S3::new().await?).await
}

/// A volume without versions has no restore and no undelete: its bytes go with the path, and no version is listed.
#[tokio::test]
async fn a_delete_on_a_volume_without_versions_keeps_no_bytes() -> TestResult {
    let v = volume().await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    sqlx::query("UPDATE volumes SET versions = false WHERE object_id = $1")
        .bind(v.volume)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let f = Folder::new();
    let file = v.save(&f, b"one", false).await?.file_id;
    v.delete().await?;
    v.step(&f, file).await?;
    assert_eq!(
        v.step(&f, file).await?,
        Step::Deleted {
            seq: 2,
            removed: true
        }
    );
    assert_eq!(f.bytes(PATH_KEY).await?, None);
    let kept = format!("w/v/1/.versions/{file}/s1");
    assert_eq!(f.bytes(&kept).await?, None);
    assert_eq!(
        v.versions(file).await?,
        vec![row("save", "copied", None), row("delete", "copied", None)]
    );
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let path = FilePath::new(PATH)?;
    let page = versions::deleted_at(&mut tx, v.volume, &path, None, 9).await?;
    let [gone] = page.files.as_slice() else {
        return Err(format!("{page:?}").into());
    };
    assert_eq!(gone.file_id, file);
    assert!(gone.versions.versions.is_empty(), "{gone:?}");
    Ok(())
}

/// The worker was killed after the store's delete, or an engine deleted the object: nothing is left to remove.
#[tokio::test]
async fn a_delete_of_an_object_already_gone_is_done() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let file = v.save(&f, b"one", false).await?.file_id;
    v.step(&f, file).await?;
    v.delete().await?;
    f.remove(PATH_KEY)?;
    assert_eq!(
        v.step(&f, file).await?,
        Step::Deleted {
            seq: 2,
            removed: false
        }
    );
    assert!(v.delete_done(file).await?);
    assert_eq!(v.file(file).await?.1, None);
    Ok(())
}

/// An engine wrote the path after the delete: not this file's object, so it stays.
#[tokio::test]
async fn a_delete_leaves_an_object_written_since() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let file = v.save(&f, b"one", false).await?.file_id;
    v.step(&f, file).await?;
    v.delete().await?;
    f.put(PATH_KEY, b"engine")?;
    assert_eq!(
        v.step(&f, file).await?,
        Step::Deleted {
            seq: 2,
            removed: false
        }
    );
    assert_eq!(f.bytes(PATH_KEY).await?.as_deref(), Some(&b"engine"[..]));
    assert_eq!(v.file(file).await?.1, None);
    Ok(())
}

/// The object adopted behind the delete (nobody saw it) is left, and the row names it for an undelete.
#[tokio::test]
async fn a_delete_leaves_the_object_adopted_behind_it() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let file = v.save(&f, b"one", false).await?.file_id;
    f.put(PATH_KEY, b"engine")?;
    v.delete().await?;
    assert_eq!(
        v.step(&f, file).await?,
        Step::Adopted {
            seq: 1,
            delete: false
        }
    );
    assert_eq!(
        v.step(&f, file).await?,
        Step::Deleted {
            seq: 2,
            removed: false
        }
    );
    assert_eq!(f.bytes(PATH_KEY).await?.as_deref(), Some(&b"engine"[..]));
    let engine = f
        .backend
        .stat(&Prefix::key(PATH_KEY)?)
        .await?
        .ok_or("gone")?;
    assert_eq!(v.file(file).await?.1, Some(engine.etag));
    assert!(v.delete_done(file).await?);
    Ok(())
}

/// A later pending save went over the adopted object, so the delete removes that save's copy.
#[tokio::test]
async fn a_delete_removes_the_copy_that_replaced_an_adopted_object() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let file = v.save(&f, b"one", false).await?.file_id;
    v.save(&f, b"two", false).await?;
    f.put(PATH_KEY, b"engine")?;
    v.delete().await?;
    assert!(matches!(
        v.step(&f, file).await?,
        Step::Adopted { seq: 1, .. }
    ));
    assert!(matches!(
        v.step(&f, file).await?,
        Step::Copied { seq: 2, .. }
    ));
    assert_eq!(
        v.step(&f, file).await?,
        Step::Deleted {
            seq: 3,
            removed: true
        }
    );
    assert_eq!(f.bytes(PATH_KEY).await?, None);
    let kept = format!("w/v/1/.versions/{file}/s2");
    assert_eq!(f.bytes(&kept).await?.as_deref(), Some(&b"two"[..]));
    Ok(())
}

/// A new file at a deleted file's path waits for the delete: copied before it, the old bytes would be taken for an
/// outside write and become the new file's head.
#[tokio::test]
async fn a_new_file_waits_for_the_delete_at_its_path() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let old = v.save(&f, b"old", false).await?.file_id;
    v.step(&f, old).await?;
    v.delete().await?;
    let new = v.save(&f, b"new", false).await?.file_id;
    assert_ne!(old, new);
    v.delete().await?;
    assert_eq!(v.step(&f, new).await?, Step::Blocked { seq: 1, by: old });
    assert_eq!(f.bytes(PATH_KEY).await?.as_deref(), Some(&b"old"[..]));
    // The old file's delete is older than the new one's, so it does not wait in turn.
    assert!(matches!(
        v.step(&f, old).await?,
        Step::Deleted { removed: true, .. }
    ));
    assert!(matches!(
        v.step(&f, new).await?,
        Step::Copied { seq: 1, .. }
    ));
    assert_eq!(f.bytes(PATH_KEY).await?.as_deref(), Some(&b"new"[..]));
    Ok(())
}

/// The copy landed and its answer was lost: the target carries this version's mark, its size and its bytes, so
/// it is recorded as copied, not adopted.
#[tokio::test]
async fn minio_a_lost_answer_is_its_own_copy() -> TestResult {
    let (v, s3) = (volume().await?, S3::new().await?);
    let one = v.save(&s3, b"one", false).await?;
    let staged_etag = v.staged_etag(&one).await?;
    let mark = keys()?.mark(&MarkedVersion {
        file_id: one.file_id,
        version_seq: 1,
        staged_etag: &staged_etag,
    });
    let mut lost = CopyRequest::new(Prefix::key(&one.staging_key)?, Prefix::key(PATH_KEY)?);
    lost.metadata = vec![(COPY_MARK.to_owned(), mark)];
    let landed = s3.backend.copy_with(&lost).await?;
    assert_eq!(
        v.step(&s3, one.file_id).await?,
        Step::Copied {
            seq: 1,
            own_copy: true
        }
    );
    let (head, etag, _, _) = v.file(one.file_id).await?;
    assert_eq!((head.as_deref(), etag), (Some(PATH_KEY), landed.etag));
    assert_eq!(s3.bytes(&one.staging_key).await?, None);
    Ok(())
}

/// A mark copied onto other bytes of the same size is not proof: the bytes differ, so it is an outside write.
#[tokio::test]
async fn minio_a_replayed_mark_on_other_bytes_is_an_outside_write() -> TestResult {
    let (v, s3) = (volume().await?, S3::new().await?);
    let one = v.save(&s3, b"one", false).await?;
    let staged_etag = v.staged_etag(&one).await?;
    let mark = keys()?.mark(&MarkedVersion {
        file_id: one.file_id,
        version_seq: 1,
        staged_etag: &staged_etag,
    });
    s3.put(PATH_KEY, b"two", &[(COPY_MARK, &mark)]).await?;
    assert_eq!(
        v.step(&s3, one.file_id).await?,
        Step::Adopted {
            seq: 1,
            delete: false
        }
    );
    assert_eq!(s3.bytes(PATH_KEY).await?.as_deref(), Some(&b"two"[..]));
    let kept = format!("w/v/1/.versions/{}/s1", one.file_id);
    assert_eq!(s3.bytes(&kept).await?.as_deref(), Some(&b"one"[..]));
    Ok(())
}

/// MinIO whose `sha256` fails: a step that reads an object's bytes to hash them fails the test.
struct NoHash<'a> {
    s3: &'a S3,
}

impl StorageBackend for NoHash<'_> {
    fn key_mode(&self) -> KeyMode {
        self.s3.backend.key_mode()
    }
    async fn cut_key(&self, request: &KeyRequest) -> Result<KeyGrant, StorageError> {
        self.s3.backend.cut_key(request).await
    }
    async fn list(&self, prefix: &Prefix) -> Result<Vec<ObjectEntry>, StorageError> {
        self.s3.backend.list(prefix).await
    }
    async fn read(&self, key: &Prefix, max: u64) -> Result<Vec<u8>, StorageError> {
        self.s3.backend.read(key, max).await
    }
    async fn stat(&self, key: &Prefix) -> Result<Option<ObjectStat>, StorageError> {
        self.s3.backend.stat(key).await
    }
    async fn sha256(&self, key: &Prefix, _max: u64) -> Result<[u8; 32], StorageError> {
        Err(StorageError::Io {
            key: key.to_string(),
            source: std::io::Error::other("this test reads no object's bytes"),
        })
    }

    async fn read_range(
        &self,
        key: &Prefix,
        _etag: &str,
        _offset: u64,
        _len: u64,
    ) -> Result<Vec<u8>, StorageError> {
        Err(StorageError::Io {
            key: key.to_string(),
            source: std::io::Error::other("this test reads no object's bytes"),
        })
    }
    async fn put_new(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        body: Vec<u8>,
    ) -> Result<(), StorageError> {
        self.s3.backend.put_new(request, key, body).await
    }
    async fn delete(&self, key: &Prefix) -> Result<(), StorageError> {
        self.s3.backend.delete(key).await
    }
    async fn copy_with(&self, request: &CopyRequest) -> Result<Copied, StorageError> {
        self.s3.backend.copy_with(request).await
    }
    async fn start_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
    ) -> Result<String, StorageError> {
        self.s3.backend.start_upload(request, key).await
    }
    async fn part_url(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        part: &PartSpec,
        expires_secs: u32,
    ) -> Result<PartUrl, StorageError> {
        self.s3
            .backend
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
        self.s3
            .backend
            .put_part(request, key, upload_id, part, body)
            .await
    }
    async fn list_parts(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<Vec<StoredPart>, StorageError> {
        self.s3.backend.list_parts(request, key, upload_id).await
    }
    async fn complete_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
        parts: &[UploadedPart],
    ) -> Result<(), StorageError> {
        self.s3
            .backend
            .complete_upload(request, key, upload_id, parts)
            .await
    }
    async fn abort_upload(
        &self,
        request: &KeyRequest,
        key: &Prefix,
        upload_id: &str,
    ) -> Result<(), StorageError> {
        self.s3.backend.abort_upload(request, key, upload_id).await
    }
    fn etag_is_content_sha256(&self) -> bool {
        self.s3.backend.etag_is_content_sha256()
    }
}

impl Lake for NoHash<'_> {
    type Backend = Self;
    fn backend(&self) -> &Self {
        self
    }
    async fn put(&self, key: &str, bytes: &[u8], meta: &[(&str, &str)]) -> TestResult {
        self.s3.put(key, bytes, meta).await
    }
    async fn remove(&self, key: &str) -> TestResult {
        self.s3.remove(key).await
    }
}

/// Review 9e13ddb49 nit c: a lost answer whose target and version row both hold a full SHA-256 takes the
/// staging-digest test from the row, reading no bytes (the store's `sha256` fails here).
#[tokio::test]
async fn minio_a_lost_answer_with_a_full_checksum_on_the_row_reads_no_bytes() -> TestResult {
    let (v, s3) = (volume().await?, S3::new().await?);
    let one = v.save(&s3, b"one", false).await?;
    let staged_etag = v.staged_etag(&one).await?;
    let mark = keys()?.mark(&MarkedVersion {
        file_id: one.file_id,
        version_seq: 1,
        staged_etag: &staged_etag,
    });
    // MinIO's server-side copy keeps no checksum (so a real copy takes the hash-both case): the landed copy is put
    // here with the same bytes, a full SHA-256 and the version's mark.
    s3.put(PATH_KEY, b"one", &[(COPY_MARK, &mark)]).await?;
    let no_hash = NoHash { s3: &s3 };
    assert_eq!(
        v.step(&no_hash, one.file_id).await?,
        Step::Copied {
            seq: 1,
            own_copy: true
        }
    );
    Ok(())
}
