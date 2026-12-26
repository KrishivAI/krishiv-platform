// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A personal schema's limit on its volumes' files on a real Postgres and a folder store.

use std::error::Error;

use jiff::Timestamp;
use krishiv_platform_catalog::quota::OverQuota;
use krishiv_platform_catalog::trash::OPEN_EDITION_PERIOD;
use krishiv_platform_catalog::volumes::FilePath;
use krishiv_platform_catalog::volumes::commit_read::{CommitError, Target};
use krishiv_platform_catalog::volumes::files;
use krishiv_platform_catalog::volumes::handles::{
    self, Committed, Cut, Handle, HandleError, MAX_LIFETIME, Staged,
};
use krishiv_platform_catalog::volumes::uploads::{
    self, Asker, Plan, Start, Started, UploadError, Uploader,
};
use krishiv_platform_catalog::{Trash, TrashError};
use krishiv_platform_ext::storage::{PartSpec, Prefix, StorageBackend as _, checksum};
use krishiv_platform_store::settings::{DEFAULT_PERSONAL_QUOTA_BYTES, personal_quota};
use uuid::Uuid;

#[expect(
    dead_code,
    reason = "these tests put nothing at a path (`Folder::put`)"
)]
mod common;

use common::{Folder, TestResult, Vol, volume};

const ASKED: &str = "sup_test";

/// The volume of [`volume`] in a personal schema, at a real layout, with `limit` as the workspace's setting.
async fn personal(limit: Option<&str>) -> Result<Vol, Box<dyn Error>> {
    let v = volume().await?;
    let mut tx = v.db.store.organization(v.org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'ana', 'ana', 'ana@example.com', 'ana@example.com')",
    )
    .bind(v.org)
    .bind(v.person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    sqlx::query("UPDATE schemas SET personal_of = $1")
        .bind(v.person)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE volumes SET location = $1 WHERE object_id = $2")
        .bind(format!("o/{}/w/{}/v/{}/", v.org, v.ws, v.volume))
        .bind(v.volume)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if let Some(limit) = limit {
        v.limit(limit).await?;
    }
    Ok(v)
}

impl Vol {
    async fn limit(&self, value: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO workspace_settings (org_id, workspace_id, key, value) \
             VALUES ($1, $2, 'schema.personal_quota_bytes', $3) \
             ON CONFLICT (org_id, workspace_id, key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(value)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn cut(
        &self,
        path: &str,
        if_version: Option<Uuid>,
        replace_head: bool,
    ) -> Result<Handle, Box<dyn Error>> {
        let path = FilePath::new(path)?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let cut = Cut {
            volume_id: self.volume,
            path: &path,
            principal_id: self.person,
            if_version,
            replace_head,
            lifetime: MAX_LIFETIME,
        };
        let handle = handles::cut(&mut tx, &cut).await?;
        tx.commit().await?;
        Ok(handle)
    }

    async fn commit(&self, handle: &Handle, size: i64) -> Result<Committed, HandleError> {
        let sql = |_| HandleError::Store(sqlx::Error::PoolClosed);
        let mut tx = self
            .db
            .store
            .workspace(self.org, self.ws)
            .await
            .map_err(sql)?;
        let staged = Staged {
            etag: "e",
            size,
            checksum: Some("sha"),
        };
        let done = handles::commit(&mut tx, handle.file_id, handle.id, &staged).await?;
        tx.commit().await.map_err(sql)?;
        Ok(done)
    }

    /// The schema's total, then each delta as `source bytes` in order.
    async fn bytes(&self) -> Result<(i64, Vec<String>), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let total = sqlx::query_scalar("SELECT schema_bytes FROM schemas")
            .fetch_one(&mut *tx)
            .await?;
        let deltas = sqlx::query_scalar(
            "SELECT source || ' ' || bytes FROM schema_byte_deltas ORDER BY at, bytes",
        )
        .fetch_all(&mut *tx)
        .await?;
        Ok((total, deltas))
    }

    fn asker(&self) -> Asker<'static> {
        Asker {
            principal_id: self.person,
            principal_kind: Uploader::Person,
            support_id: ASKED,
        }
    }

    async fn upload(
        &self,
        folder: &Folder,
        path: &str,
        body: &[u8],
    ) -> Result<Started, UploadError> {
        let size = body.len() as u64;
        let part = PartSpec {
            number: 1,
            size,
            checksum_sha256: checksum::full_sha256(body),
        };
        let plan = Plan::new(size, vec![part])?;
        let path = FilePath::new(path).map_err(|_| HandleError::Absent)?;
        let start = Start {
            volume_id: self.volume,
            path: &path,
            if_version: None,
            replace_head: false,
            plan: &plan,
        };
        uploads::start(
            &self.db.store,
            self.org,
            self.ws,
            &folder.backend,
            &start,
            &self.asker(),
        )
        .await
    }

    async fn complete(
        &self,
        folder: &Folder,
        started: &Started,
        body: &[u8],
    ) -> Result<Committed, UploadError> {
        let at = Target {
            org_id: self.org,
            workspace_id: self.ws,
            file_id: started.handle.file_id,
            handle_id: started.handle.id,
        };
        let (store, asker) = (&self.db.store, self.asker());
        let part = uploads::put_part(store, &folder.backend, &at, &asker, 1, body.to_vec()).await?;
        uploads::complete(store, &folder.backend, &at, &asker, &[part]).await
    }
}

const fn over(limit: i64, room: i64, adding: i64) -> OverQuota {
    OverQuota {
        limit,
        room,
        adding,
    }
}

#[tokio::test]
async fn a_save_adds_its_bytes_a_delete_takes_them_off_and_the_limit_holds() -> TestResult {
    let v = personal(Some("10")).await?;
    let a = v.commit(&v.cut("a", None, false).await?, 6).await?;
    // Over the limit: nothing changes and the handle stays open.
    let b = v.cut("b", None, false).await?;
    let refused = v.commit(&b, 5).await;
    assert!(
        matches!(&refused, Err(HandleError::OverQuota(e)) if *e == over(10, 4, 5)),
        "{refused:?}"
    );
    assert_eq!(v.bytes().await?, (6, vec!["upload 6".to_owned()]));
    // Exactly the room left fits; a kept version's bytes stay when the file is written again.
    v.commit(&b, 4).await?;
    let again = v.cut("a", Some(a.version_token), false).await?;
    assert!(matches!(
        v.commit(&again, 1).await,
        Err(HandleError::OverQuota(e)) if e == over(10, 0, 1)
    ));
    // An empty file adds nothing.
    v.commit(&v.cut("empty", None, false).await?, 0).await?;

    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    files::delete(
        &mut tx,
        v.volume,
        &FilePath::new("a")?,
        a.version_token,
        v.person,
    )
    .await?;
    tx.commit().await?;
    assert_eq!(
        v.bytes().await?,
        (
            4,
            ["upload 6", "upload 4", "delete -6"]
                .map(str::to_owned)
                .to_vec()
        )
    );
    v.commit(&v.cut("c", None, false).await?, 6).await?;
    Ok(())
}

#[tokio::test]
async fn a_head_replaced_without_being_kept_counts_once() -> TestResult {
    let v = personal(Some("10")).await?;
    let first = v.commit(&v.cut("n", None, true).await?, 8).await?;
    let next = v.cut("n", Some(first.version_token), true).await?;
    let second = v.commit(&next, 9).await?;
    assert_eq!(v.bytes().await?.0, 9);
    // Smaller than what it replaces: accepted over the limit too.
    v.limit("3").await?;
    let next = v.cut("n", Some(second.version_token), true).await?;
    v.commit(&next, 7).await?;
    assert_eq!(v.bytes().await?.0, 7);
    Ok(())
}

#[tokio::test]
async fn the_limit_is_the_workspaces_setting_and_a_personal_schemas_only() -> TestResult {
    let v = personal(None).await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    assert_eq!(
        personal_quota(&mut tx).await?,
        Some(DEFAULT_PERSONAL_QUOTA_BYTES)
    );
    tx.commit().await?;
    let h = v.cut("a", None, false).await?;
    let refused = v.commit(&h, DEFAULT_PERSONAL_QUOTA_BYTES + 1).await;
    assert!(
        matches!(refused, Err(HandleError::OverQuota(_))),
        "{refused:?}"
    );
    v.limit("null").await?;
    v.commit(&h, DEFAULT_PERSONAL_QUOTA_BYTES + 1).await?;

    let shared = volume().await?;
    shared.limit("1").await?;
    shared
        .commit(&shared.cut("a", None, false).await?, 5)
        .await?;
    assert_eq!(shared.bytes().await?.0, 5);
    Ok(())
}

#[tokio::test]
async fn an_undrop_that_would_pass_the_limit_is_refused() -> TestResult {
    let v = personal(Some("10")).await?;
    v.commit(&v.cut("a", None, false).await?, 6).await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let schema: Uuid = sqlx::query_scalar("SELECT id FROM schemas")
        .fetch_one(&mut *tx)
        .await?;
    let trash = Trash::default();
    let now = Timestamp::now();
    trash
        .drop_schema(&mut tx, schema, true, v.person, now, OPEN_EDITION_PERIOD)
        .await?;
    // What the holder wrote elsewhere while the schema was in the trash: in another catalog, as one holds a single
    // live personal schema of a person.
    sqlx::query(
        "WITH c AS (INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
                    VALUES ($1, $2, gen_random_uuid(), 'other', 'other', 'managed', $3, $3) RETURNING id) \
         INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by, personal_of, schema_bytes) \
         SELECT $1, $2, gen_random_uuid(), id, 'other', 'other', $3, $3, $3, 5 FROM c",
    )
    .bind(v.org)
    .bind(v.ws)
    .bind(v.person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let refused = trash.undrop_schema(&mut tx, schema, None, now).await;
    assert!(
        matches!(&refused, Err(TrashError::OverQuota(e)) if *e == over(10, 5, 6)),
        "{refused:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_quota_row_goes_before_the_setting_and_the_use_and_its_state_are_kept() -> TestResult {
    let v = personal(Some("1000")).await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    for (holder, limit) in [(None, 5_i64), (Some(v.person), 10)] {
        sqlx::query(
            "INSERT INTO quotas (org_id, workspace_id, id, quota, holder_kind, holder_id, limit_value, unit) \
             VALUES ($1, $2, gen_random_uuid(), 'personal_storage', \
                     CASE WHEN $3::uuid IS NULL THEN NULL ELSE 'person' END, $3, $4, 'bytes')",
        )
        .bind(v.org)
        .bind(v.ws)
        .bind(holder)
        .bind(limit)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let usage = "SELECT in_use || ' ' || state FROM quota_usage";
    for (path, size, after) in [
        ("a", 7, "7 ok"),
        ("b", 1, "8 warned"),
        ("c", 2, "10 exceeded"),
    ] {
        v.commit(&v.cut(path, None, false).await?, size).await?;
        let mut tx = v.db.store.workspace(v.org, v.ws).await?;
        let kept: String = sqlx::query_scalar(usage).fetch_one(&mut *tx).await?;
        assert_eq!(kept, after);
    }
    assert!(matches!(
        v.commit(&v.cut("d", None, false).await?, 1).await,
        Err(HandleError::OverQuota(e)) if e == over(10, 0, 1)
    ));
    Ok(())
}

#[tokio::test]
async fn two_commits_at_once_do_not_pass_the_limit_together() -> TestResult {
    let v = personal(Some("5")).await?;
    let (a, b) = (
        v.cut("a", None, false).await?,
        v.cut("b", None, false).await?,
    );
    let (a, b) = tokio::join!(v.commit(&a, 3), v.commit(&b, 3));
    // Either may win; the other is refused for the quota, not for a database error.
    let refused = match (&a, &b) {
        (Ok(_), Err(e)) | (Err(e), Ok(_)) => e,
        _ => return Err(format!("exactly one commit passes: {a:?} {b:?}").into()),
    };
    assert!(
        matches!(refused, HandleError::OverQuota(e) if *e == over(5, 2, 3)),
        "{refused:?}"
    );
    assert_eq!(v.bytes().await?.0, 3);
    Ok(())
}

#[tokio::test]
async fn an_upload_over_the_limit_is_refused_at_its_start_and_at_its_commit() -> TestResult {
    let v = personal(Some("5")).await?;
    let folder = Folder::new();
    let refused = v.upload(&folder, "big", b"abcdef").await;
    assert!(
        matches!(&refused, Err(UploadError::Handle(HandleError::OverQuota(e))) if *e == over(5, 5, 6)),
        "{refused:?}"
    );
    // Both fit when they start; the second does not when it completes, and parks nothing.
    let one = v.upload(&folder, "one", b"abc").await?;
    let two = v.upload(&folder, "two", b"abc").await?;
    v.complete(&folder, &one, b"abc").await?;
    let refused = v.complete(&folder, &two, b"abc").await;
    assert!(
        matches!(
            &refused,
            Err(UploadError::Commit(CommitError::Handle(HandleError::OverQuota(e)))) if *e == over(5, 2, 3)
        ),
        "{refused:?}"
    );
    let key = Prefix::key(&two.handle.staging_key)?;
    assert!(folder.backend.stat(&key).await?.is_none());
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let states: Vec<String> =
        sqlx::query_scalar("SELECT state FROM file_write_handles ORDER BY created_at")
            .fetch_all(&mut *tx)
            .await?;
    assert_eq!(states, ["committed", "void"]);
    Ok(())
}
