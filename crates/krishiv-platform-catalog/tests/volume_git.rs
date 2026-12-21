// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The writes of a Git working copy on a real Postgres and a folder store: a tie holds only while its operation
//! lives.

use std::collections::HashSet;
use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use krishiv_platform_api::git::{
    CopyFolder, GitFiles, GitFilesError, GitFuture, GitOperations, GitPutBack, HeldVersion,
    PutBack, Source, Take, Tenant, TieKind, TiedCut, TiedDelete, TiedHandle,
};
use krishiv_platform_catalog::volumes::git::CatalogGitFiles;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_store::TenantTx;
use uuid::Uuid;

#[expect(
    dead_code,
    reason = "the async tests write through `FolderAsync`, not `put` and `remove`"
)]
mod common;

/// Where the fixture's hidden volume of Git repositories keeps its files.
const SIDES: &str = "w/git/1/";

use common::{Folder, TestResult, Vol, volume};

/// The folder's writes on the blocking pool, for async tests.
trait FolderAsync {
    /// `put` on the blocking pool.
    fn put_async(&self, key: &str, bytes: &[u8]) -> impl Future<Output = TestResult>;
    /// `remove` on the blocking pool.
    fn remove_async(&self, key: &str) -> impl Future<Output = TestResult>;
}

impl FolderAsync for Folder {
    async fn put_async(&self, key: &str, bytes: &[u8]) -> TestResult {
        let (root, key, bytes) = (self.root.clone(), key.to_owned(), bytes.to_vec());
        tokio::task::spawn_blocking(move || {
            let file = root.join(key);
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(file, bytes)
        })
        .await??;
        Ok(())
    }

    async fn remove_async(&self, key: &str) -> TestResult {
        let file = self.root.join(key);
        tokio::task::spawn_blocking(move || std::fs::remove_file(file)).await??;
        Ok(())
    }
}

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
        self.folder.put_async(&handle.staging_key, b"abc").await?;
        let done = self
            .files
            .commit_tied(self.tenant(), &self.ops, file, handle.handle_id)
            .await?;
        Ok((done.version_token, done.version_seq))
    }

    /// Both steps of a put-back write, committed.
    async fn put_back(&self, write: &PutBack<'_>) -> Result<(), Box<dyn Error>> {
        let prepared = self
            .files
            .prepare_put_back(self.tenant(), self.v.volume, self.v.person, write)
            .await?;
        let mut tx = self.tx().await?;
        self.files.commit_prepared(&mut tx, prepared).await?;
        tx.commit().await?;
        Ok(())
    }

    /// A `take`, prepared and committed as the Git module does.
    async fn take(&self, take: &Take<'_>) -> Result<(), Box<dyn Error>> {
        let prepared = self.files.prepare_take(self.tenant(), take).await?;
        let mut tx = self.tx().await?;
        self.files.commit_prepared(&mut tx, prepared).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Makes the workspace's hidden volume of Git repositories, its files at `SIDES`.
    async fn git_repositories(&self) -> TestResult {
        let mut tx = self.tx().await?;
        let object = Uuid::new_v4();
        sqlx::query(
            "WITH s AS (INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
                    SELECT $1, $2, gen_random_uuid(), catalog_id, '__workspace', '__workspace', $3, $3 \
                    FROM schemas LIMIT 1 RETURNING id) \
             INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by) \
             SELECT $1, $2, $4, id, 'volume', 'volume', '__git_repositories', '__git_repositories', $3, $3 FROM s",
        )
        .bind(self.v.org)
        .bind(self.v.ws)
        .bind(self.v.person)
        .bind(object)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
             VALUES ($1, $2, $3, 'managed', $4, false, $5)",
        )
        .bind(self.v.org)
        .bind(self.v.ws)
        .bind(object)
        .bind(SIDES)
        .bind(self.v.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Makes the work tree's schema the person's own, with a quota of `limit` bytes.
    async fn personal(&self, limit: &str) -> TestResult {
        let mut tx = self.v.db.store.organization(self.v.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'ana', 'ana', 'ana@example.com', 'ana@example.com')",
        )
        .bind(self.v.org)
        .bind(self.v.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = self.tx().await?;
        sqlx::query("UPDATE schemas SET personal_of = $1 WHERE name = 's'")
            .bind(self.v.person)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspace_settings (org_id, workspace_id, key, value) \
             VALUES ($1, $2, 'schema.personal_quota_bytes', $3)",
        )
        .bind(self.v.org)
        .bind(self.v.ws)
        .bind(limit)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The operation id of the file's newest version.
    async fn last_operation(&self, file: Uuid) -> Result<Option<Uuid>, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        Ok(sqlx::query_scalar(
            "SELECT git_operation_id FROM file_versions WHERE file_id = $1 \
             ORDER BY version_seq DESC NULLS LAST LIMIT 1",
        )
        .bind(file)
        .fetch_one(&mut *tx)
        .await?)
    }

    /// The live file at `path`: its id, version number, size and whether its last version was put back.
    async fn at(&self, path: &str) -> Result<Option<(Uuid, i64, i64, bool)>, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        Ok(sqlx::query_as(
            "SELECT f.id, f.version_seq, v.size, h.put_back FROM volume_files f \
             JOIN file_versions v ON (v.file_id, v.version_seq) = (f.id, f.version_seq) \
             JOIN file_write_handles h ON h.id = v.handle_id \
             WHERE f.volume_id = $1 AND f.path = $2 AND f.deleted_at IS NULL AND f.version_seq > 0",
        )
        .bind(self.v.volume)
        .bind(path)
        .fetch_optional(&mut *tx)
        .await?)
    }

    /// The file's token and version number.
    async fn head(&self, file: Uuid) -> Result<(Uuid, i64), Box<dyn Error>> {
        let mut tx = self.tx().await?;
        Ok(
            sqlx::query_as("SELECT version_token, version_seq FROM volume_files WHERE id = $1")
                .bind(file)
                .fetch_one(&mut *tx)
                .await?,
        )
    }

    /// A file of `op` at `path` with two versions: its id and its token.
    async fn written_twice(&self, op: Uuid, path: &str) -> Result<(Uuid, Uuid), Box<dyn Error>> {
        let first = self.cut(op, path, None).await?;
        let file = self.file_of(&first).await?;
        let (token, _) = self.commit(file, &first).await?;
        let second = self.cut(op, path, Some(token)).await?;
        let (token, seq) = self.commit(file, &second).await?;
        assert_eq!(seq, 2);
        Ok((file, token))
    }

    /// A file of `op` at `path`, deleted under its tie, the delete's store step done: its id.
    async fn deleted(&self, op: Uuid, path: &str) -> Result<Uuid, Box<dyn Error>> {
        let written = self.cut(op, path, None).await?;
        let file = self.file_of(&written).await?;
        let (token, _) = self.commit(file, &written).await?;
        let mut tx = self.tx().await?;
        let delete = TiedDelete {
            operation_id: op,
            volume_id: self.v.volume,
            path,
            if_version: token,
            principal_id: self.v.person,
        };
        self.files.tied_delete(&mut tx, &self.ops, &delete).await?;
        tx.commit().await?;
        Ok(file)
    }

    /// The copy worker's store step of a delete, by hand.
    async fn delete_done(&self, file: Uuid) -> Result<(), Box<dyn Error>> {
        let mut tx = self.tx().await?;
        sqlx::query("UPDATE volume_files SET delete_done = true WHERE id = $1")
            .bind(file)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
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
    f.folder.put_async("w/v/1/a.txt", b"abc").await?;
    let mut tx = f.tx().await?;
    sqlx::query(
        "UPDATE volume_files SET head_object = 'w/v/1/a.txt', copied_etag = 'e' WHERE id = $1",
    )
    .bind(file)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let next = f.cut(op, "a.txt", Some(token)).await?;
    f.folder.remove_async("w/v/1/a.txt").await?;
    assert_eq!(refusal(f.commit(file, &next).await), "KRISHIV_FILE_CHANGED");
    Ok(())
}

#[tokio::test]
async fn a_put_back_restore_writes_the_recorded_version_as_the_person_untied() -> TestResult {
    let f = fixture().await?;
    let op = f.ops.start();
    let (file, token) = f.written_twice(op, "git/repo/a.txt").await?;
    f.ops.lose(op);
    let restore = PutBack::Restore {
        from: Source {
            file_id: file,
            version_seq: 1,
        },
        if_version: token,
    };
    // Rolled back, the commit changes nothing.
    let prepared = f
        .files
        .prepare_put_back(f.tenant(), f.v.volume, f.v.person, &restore)
        .await?;
    let mut tx = f.tx().await?;
    f.files.commit_prepared(&mut tx, prepared).await?;
    tx.rollback().await?;
    assert_eq!(f.head(file).await?, (token, 2));

    f.put_back(&restore).await?;
    let mut tx = f.tx().await?;
    let last: (i64, Option<Uuid>, bool, Uuid) = sqlx::query_as(
        "SELECT v.version_seq, v.git_operation_id, h.put_back, v.created_by FROM file_versions v \
         JOIN file_write_handles h ON h.id = v.handle_id WHERE v.file_id = $1 \
         ORDER BY v.version_seq DESC LIMIT 1",
    )
    .bind(file)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(last, (3, None, true, f.v.person));
    Ok(())
}

#[tokio::test]
async fn a_save_between_the_judgement_and_the_commit_makes_a_put_back_lose() -> TestResult {
    let f = fixture().await?;
    let op = f.ops.start();
    let (file, token) = f.written_twice(op, "git/repo/a.txt").await?;
    f.ops.lose(op);
    let restore = PutBack::Restore {
        from: Source {
            file_id: file,
            version_seq: 1,
        },
        if_version: token,
    };
    let prepared = f
        .files
        .prepare_put_back(f.tenant(), f.v.volume, f.v.person, &restore)
        .await?;
    let other = f.ops.start();
    let save = f.cut(other, "git/repo/a.txt", Some(token)).await?;
    let (saved, _) = f.commit(file, &save).await?;
    let mut tx = f.tx().await?;
    assert!(matches!(
        f.files.commit_prepared(&mut tx, prepared).await,
        Err(GitFilesError::Changed)
    ));
    drop(tx);
    assert_eq!(f.head(file).await?, (saved, 3));
    Ok(())
}

#[tokio::test]
async fn a_put_back_undelete_brings_the_file_back_once_its_delete_is_done() -> TestResult {
    let f = fixture().await?;
    let op = f.ops.start();
    let file = f.deleted(op, "git/repo/a.txt").await?;
    f.ops.lose(op);
    let undelete = PutBack::Undelete {
        file_id: file,
        if_version: None,
        replaces: None,
    };
    assert_eq!(refusal(f.put_back(&undelete).await), "KRISHIV_FILE_BUSY");
    f.delete_done(file).await?;
    f.put_back(&undelete).await?;
    let mut tx = f.tx().await?;
    let rows = f
        .files
        .rows_at(&mut tx, f.v.volume, "git/repo/a.txt")
        .await?;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].file_id, rows[0].deleted), (file, false));
    let ties = f.files.file_ties(&mut tx, file, op).await?;
    assert_eq!((ties.deleted_at, ties.deleted_by_operation), (None, None));
    Ok(())
}

#[tokio::test]
async fn a_recovery_create_makes_a_new_file_at_a_free_path_only() -> TestResult {
    let f = fixture().await?;
    let op = f.ops.start();
    let file = f.deleted(op, "git/repo/a.txt").await?;
    f.delete_done(file).await?;
    f.ops.lose(op);
    let create = PutBack::Create {
        path: "git/repo/a (recovered).txt",
        from: Source {
            file_id: file,
            version_seq: 1,
        },
    };
    f.put_back(&create).await?;
    let mut tx = f.tx().await?;
    let rows = f
        .files
        .rows_at(&mut tx, f.v.volume, "git/repo/a (recovered).txt")
        .await?;
    assert_eq!(rows.len(), 1);
    assert_ne!(rows[0].file_id, file, "a new file");
    assert_eq!(f.head(rows[0].file_id).await?.1, 1);
    drop(tx);
    assert_eq!(refusal(f.put_back(&create).await), "KRISHIV_FILE_CHANGED");
    Ok(())
}

#[tokio::test]
async fn a_put_back_delete_holds_to_the_judged_token() -> TestResult {
    let f = fixture().await?;
    let op = f.ops.start();
    let (file, token) = f.written_twice(op, "git/repo/a.txt").await?;
    f.ops.lose(op);
    let stale = PutBack::Delete {
        path: "git/repo/a.txt",
        if_version: Uuid::new_v4(),
    };
    assert_eq!(refusal(f.put_back(&stale).await), "KRISHIV_FILE_CHANGED");
    f.put_back(&PutBack::Delete {
        path: "git/repo/a.txt",
        if_version: token,
    })
    .await?;
    let mut tx = f.tx().await?;
    let ties = f.files.file_ties(&mut tx, file, op).await?;
    assert!(ties.deleted_at.is_some());
    assert_eq!(ties.deleted_by_operation, None, "the person's delete");
    Ok(())
}

#[tokio::test]
async fn a_take_writes_the_side_and_no_side_deletes_the_path() -> TestResult {
    let f = fixture().await?;
    f.git_repositories().await?;
    f.folder
        .put_async("w/git/1/r/sides/a.ours", b"ours")
        .await?;
    let take = |path, side_key: Option<&'static str>, if_version| Take {
        volume_id: f.v.volume,
        path,
        principal_id: f.v.person,
        side_key,
        if_version,
    };

    // A path with no file gets a new one, a write like any (not a put-back), tied to no operation.
    f.take(&take("git/repo/new.txt", Some("r/sides/a.ours"), None))
        .await?;
    let made = f.at("git/repo/new.txt").await?.ok_or("no file made")?;
    assert_eq!((made.1, made.2, made.3), (1, 4, false));
    assert_eq!(f.last_operation(made.0).await?, None);

    // A file at the path gets the side as its next version, held to the judged token.
    let op = f.ops.start();
    let (file, token) = f.written_twice(op, "git/repo/a.txt").await?;
    let stale = take(
        "git/repo/a.txt",
        Some("r/sides/a.ours"),
        Some(Uuid::new_v4()),
    );
    assert!(matches!(
        f.files.prepare_take(f.tenant(), &stale).await,
        Err(GitFilesError::Changed)
    ));
    assert_eq!(f.head(file).await?, (token, 2));
    // A named side that is not in the store is refused, never read as a delete.
    let lost = take("git/repo/a.txt", Some("r/sides/never"), Some(token));
    assert!(matches!(
        f.files.prepare_take(f.tenant(), &lost).await,
        Err(GitFilesError::Absent)
    ));
    assert_eq!(f.head(file).await?, (token, 2));
    f.take(&take("git/repo/a.txt", Some("r/sides/a.ours"), Some(token)))
        .await?;
    assert_eq!(f.at("git/repo/a.txt").await?, Some((file, 3, 4, false)));
    assert_eq!(f.last_operation(file).await?, None);

    // No side deletes the path at its token, and does nothing at a path with no file.
    let (now, _) = f.head(file).await?;
    f.take(&take("git/repo/a.txt", None, Some(now))).await?;
    assert_eq!(f.at("git/repo/a.txt").await?, None);
    f.take(&take("git/repo/none.txt", None, None)).await?;
    assert_eq!(f.at("git/repo/none.txt").await?, None);

    // A path a person cannot see is refused before anything is read.
    let hidden = take(".staging/x", Some("r/sides/a.ours"), None);
    assert!(matches!(
        f.files.prepare_take(f.tenant(), &hidden).await,
        Err(GitFilesError::Path)
    ));
    Ok(())
}

#[tokio::test]
async fn a_take_is_held_to_the_quota_and_a_put_back_is_not() -> TestResult {
    let f = fixture().await?;
    f.git_repositories().await?;
    f.folder
        .put_async("w/git/1/r/sides/a.ours", b"ours")
        .await?;
    let op = f.ops.start();
    let (file, token) = f.written_twice(op, "git/repo/a.txt").await?;
    f.ops.lose(op);
    // The schema already holds more than its quota.
    f.personal("1").await?;
    let take = Take {
        volume_id: f.v.volume,
        path: "git/repo/b.txt",
        principal_id: f.v.person,
        side_key: Some("r/sides/a.ours"),
        if_version: None,
    };
    let prepared = f.files.prepare_take(f.tenant(), &take).await?;
    let mut tx = f.tx().await?;
    assert!(matches!(
        f.files.commit_prepared(&mut tx, prepared).await,
        Err(GitFilesError::OverQuota)
    ));
    drop(tx);
    assert_eq!(f.at("git/repo/b.txt").await?, None);
    // A put-back in the same schema passes.
    let restore = PutBack::Restore {
        from: Source {
            file_id: file,
            version_seq: 1,
        },
        if_version: token,
    };
    f.put_back(&restore).await?;
    assert_eq!(f.head(file).await?.1, 3);
    Ok(())
}

#[tokio::test]
async fn an_undelete_replaces_the_operations_own_file_at_the_path() -> TestResult {
    let f = fixture().await?;
    let op = f.ops.start();
    let gone = f.deleted(op, "git/repo/a.txt").await?;
    f.delete_done(gone).await?;
    let made = f.cut(op, "git/repo/a.txt", None).await?;
    let own = f.file_of(&made).await?;
    let (token, _) = f.commit(own, &made).await?;
    f.ops.lose(op);
    let undelete = PutBack::Undelete {
        file_id: gone,
        if_version: Some(token),
        replaces: Some(own),
    };
    f.put_back(&undelete).await?;
    let mut tx = f.tx().await?;
    let mut rows: Vec<(Uuid, bool)> = f
        .files
        .rows_at(&mut tx, f.v.volume, "git/repo/a.txt")
        .await?
        .into_iter()
        .map(|row| (row.file_id, row.deleted))
        .collect();
    rows.sort_by_key(|row| row.1);
    assert_eq!(rows, [(gone, false), (own, true)]);
    Ok(())
}

#[tokio::test]
async fn a_commit_and_the_voiding_of_its_operation_never_both_win() -> TestResult {
    let f = fixture().await?;
    for round in 0..10 {
        let op = f.ops.start();
        let path = format!("git/repo/{round}.txt");
        let cut = f.cut(op, &path, None).await?;
        let file = f.file_of(&cut).await?;
        let void = async {
            let mut tx = f.tx().await?;
            let ended = f.files.void_operation(&mut tx, op).await?;
            tx.commit().await?;
            Ok::<_, Box<dyn Error>>(ended)
        };
        let (committed, voided) = tokio::join!(f.commit(file, &cut), void);
        match (committed, voided?) {
            (Ok(_), 0) => {}
            (Err(e), 1) => assert_eq!(refusal(Err::<(), _>(e)), "KRISHIV_FILE_HANDLE_ENDED"),
            (committed, voided) => {
                return Err(format!("round {round}: {committed:?} and {voided} ended").into());
            }
        }
    }
    Ok(())
}
