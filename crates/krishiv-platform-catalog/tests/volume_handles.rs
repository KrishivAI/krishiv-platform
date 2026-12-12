// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Write handles on a real Postgres; the commit's store reads on a folder store.

use std::error::Error;
use std::time::Duration;

use krishiv_platform_catalog::volumes::FilePath;
use krishiv_platform_catalog::volumes::handles::{
    self, Committed, Cut, Handle, HandleError, MAX_LIFETIME, Staged,
};
use sqlx::Row;
use uuid::Uuid;

mod common;

use common::{TestResult, Vol, volume};

const BYTES: Staged<'static> = Staged {
    etag: "e1",
    size: 3,
    checksum: Some("sha"),
};

impl Vol {
    async fn cut_as(
        &self,
        person: Uuid,
        path: &str,
        if_version: Option<Uuid>,
        replace_head: bool,
        lifetime: Duration,
    ) -> Result<Handle, HandleError> {
        let path = FilePath::new(path).map_err(|_| HandleError::Absent)?;
        let mut tx = self
            .db
            .store
            .workspace(self.org, self.ws)
            .await
            .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
        let handle = handles::cut(
            &mut tx,
            &Cut {
                volume_id: self.volume,
                path: &path,
                principal_id: person,
                if_version,
                replace_head,
                lifetime,
            },
        )
        .await?;
        tx.commit()
            .await
            .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
        Ok(handle)
    }

    async fn cut(&self, path: &str, if_version: Option<Uuid>) -> Result<Handle, HandleError> {
        self.cut_as(self.person, path, if_version, false, MAX_LIFETIME)
            .await
    }

    async fn commit_with(
        &self,
        handle: &Handle,
        staged: &Staged<'_>,
    ) -> Result<Committed, HandleError> {
        let mut tx = self
            .db
            .store
            .workspace(self.org, self.ws)
            .await
            .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
        let done = handles::commit(&mut tx, handle.file_id, handle.id, staged).await?;
        tx.commit()
            .await
            .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
        Ok(done)
    }

    async fn commit(&self, handle: &Handle) -> Result<Committed, HandleError> {
        self.commit_with(handle, &BYTES).await
    }

    async fn void(&self, handle: &Handle) -> Result<bool, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let won = handles::void(&mut tx, handle.id).await?;
        tx.commit().await?;
        Ok(won)
    }

    async fn run(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The file's head: key, version number.
    async fn head(&self, file: Uuid) -> Result<(Option<String>, i64), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(
            sqlx::query_as("SELECT head_object, version_seq FROM volume_files WHERE id = $1")
                .bind(file)
                .fetch_one(&mut *tx)
                .await?,
        )
    }

    /// The `kept` of each version, in order.
    async fn kept(&self, file: Uuid) -> Result<Vec<bool>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_scalar(
            "SELECT kept FROM file_versions WHERE file_id = $1 ORDER BY version_seq",
        )
        .bind(file)
        .fetch_all(&mut *tx)
        .await?)
    }
}

#[tokio::test]
async fn a_first_write_and_the_next_make_two_versions() -> TestResult {
    let v = volume().await?;
    let h = v.cut("a/b.csv", None).await?;
    assert_eq!(h.staging_key, format!("w/v/1/.staging/{}", h.id));
    assert_eq!(
        v.head(h.file_id).await?,
        (None, 0),
        "no head before the commit"
    );
    let one = v.commit(&h).await?;
    assert_eq!(one.version_seq, 1);
    assert_eq!(v.head(h.file_id).await?, (Some(h.staging_key.clone()), 1));
    let h2 = v.cut("a/b.csv", Some(one.version_token)).await?;
    assert_eq!(h2.file_id, h.file_id, "the file id is kept");
    let two = v.commit(&h2).await?;
    assert_ne!(two.version_token, one.version_token);
    assert_eq!(v.kept(h.file_id).await?, [true, true]);
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let row = sqlx::query(
        "SELECT state, store_key, checksum, handle_id, created_by FROM file_versions \
         WHERE file_id = $1 AND version_seq = 2",
    )
    .bind(h.file_id)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(row.try_get::<&str, _>("state")?, "pending");
    assert_eq!(row.try_get::<&str, _>("store_key")?, "w/v/1/a/b.csv");
    assert_eq!(row.try_get::<&str, _>("checksum")?, "sha");
    assert_eq!(row.try_get::<Uuid, _>("handle_id")?, h2.id);
    assert_eq!(row.try_get::<Uuid, _>("created_by")?, v.person);
    Ok(())
}

#[tokio::test]
async fn the_token_decides_between_two_writes() -> TestResult {
    let v = volume().await?;
    // Two first writes share the headless row; the second commit finds the token moved.
    let (a, b) = (v.cut("f", None).await?, v.cut("f", None).await?);
    assert_eq!(a.file_id, b.file_id);
    let done = v.commit(&a).await?;
    assert!(matches!(v.commit(&b).await, Err(HandleError::Changed)));
    assert_eq!(v.head(a.file_id).await?.0, Some(a.staging_key));
    // The refused commit was rolled back: the handle is still open.
    assert!(v.void(&b).await?);
    // A cut names the current token, and a first write finds the file.
    assert!(matches!(v.cut("f", None).await, Err(HandleError::Changed)));
    let stale = Some(Uuid::new_v4());
    assert!(matches!(v.cut("f", stale).await, Err(HandleError::Changed)));
    assert!(matches!(v.cut("g", stale).await, Err(HandleError::Absent)));
    // A headless row is no file to a caller that names a version.
    v.cut("g", None).await?;
    assert!(matches!(v.cut("g", stale).await, Err(HandleError::Absent)));
    assert_eq!(done.version_seq, 1);
    Ok(())
}

#[tokio::test]
async fn an_ended_or_expired_handle_does_not_commit() -> TestResult {
    let v = volume().await?;
    let late = v.cut_as(v.person, "f", None, false, Duration::ZERO).await?;
    assert!(matches!(v.commit(&late).await, Err(HandleError::Ended)));
    assert_eq!(v.head(late.file_id).await?, (None, 0));
    let h = v.cut("f", None).await?;
    v.commit(&h).await?;
    assert!(
        matches!(v.commit(&h).await, Err(HandleError::Ended)),
        "once"
    );
    assert!(!v.void(&h).await?, "a committed handle cannot be ended");
    // A lifetime over the limit is cut to it.
    let h = v
        .cut_as(v.person, "g", None, false, Duration::from_hours(1))
        .await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let secs: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM expires_at - clock_timestamp())::float8 FROM file_write_handles WHERE id = $1",
    )
    .bind(h.id)
    .fetch_one(&mut *tx)
    .await?;
    assert!(secs <= 300.0 && secs > 200.0, "{secs}");
    Ok(())
}

#[tokio::test]
async fn a_void_and_a_commit_racing_have_one_winner() -> TestResult {
    let v = volume().await?;
    for i in 0..8 {
        let h = v.cut(&format!("f{i}"), None).await?;
        let (committed, voided) = tokio::join!(v.commit(&h), v.void(&h));
        let voided = voided?;
        match committed {
            Ok(_) => assert!(!voided),
            Err(HandleError::Ended) => {
                assert!(voided);
                assert_eq!(v.head(h.file_id).await?, (None, 0));
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_move_voids_the_older_generations_only() -> TestResult {
    let v = volume().await?;
    let mut all = Vec::new();
    for g in [Some(1_i64), Some(2), None, Some(3)] {
        let h = v.cut("nb", None).await?;
        let mut tx = v.db.store.workspace(v.org, v.ws).await?;
        sqlx::query("UPDATE file_write_handles SET presence_generation = $2 WHERE id = $1")
            .bind(h.id)
            .bind(g)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        all.push(h);
    }
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    assert_eq!(
        handles::void_older_generations(&mut tx, all[0].file_id, 3).await?,
        2
    );
    tx.commit().await?;
    assert!(matches!(v.commit(&all[0]).await, Err(HandleError::Ended)));
    assert!(matches!(v.commit(&all[1]).await, Err(HandleError::Ended)));
    assert!(v.void(&all[2]).await?);
    v.commit(&all[3]).await?;
    Ok(())
}

#[tokio::test]
async fn twelve_autosaves_keep_one_version() -> TestResult {
    let v = volume().await?;
    let mut token = v.commit(&v.cut("nb", None).await?).await?.version_token;
    let mut file = Uuid::nil();
    for _ in 0..12 {
        let h = v
            .cut_as(v.person, "nb", Some(token), true, MAX_LIFETIME)
            .await?;
        file = h.file_id;
        token = v.commit(&h).await?.version_token;
    }
    // The first save was a kept version, so the first autosave did not replace it; the other eleven did theirs.
    let kept = v.kept(file).await?;
    assert_eq!(kept.len(), 13);
    assert_eq!(kept.iter().filter(|k| **k).count(), 2);
    assert!(kept[0] && kept[12]);
    // Another person's autosave does not replace this person's head.
    let h = v
        .cut_as(Uuid::new_v4(), "nb", Some(token), true, MAX_LIFETIME)
        .await?;
    v.commit(&h).await?;
    assert!(v.kept(file).await?[12]);
    Ok(())
}

#[tokio::test]
async fn bytes_with_no_checksum_commit_only_from_a_copy() -> TestResult {
    let v = volume().await?;
    let bare = Staged {
        checksum: None,
        ..BYTES
    };
    let h = v.cut("f", None).await?;
    assert!(matches!(
        v.commit_with(&h, &bare).await,
        Err(HandleError::ChecksumMissing)
    ));
    v.run(
        "UPDATE file_write_handles SET source_object = 'x' WHERE id = $1",
        h.id,
    )
    .await?;
    v.commit_with(&h, &bare).await?;
    Ok(())
}

#[tokio::test]
async fn paths_and_dropped_volumes_are_refused() -> TestResult {
    let v = volume().await?;
    // The length is `FilePath`'s rule.
    assert!(FilePath::new(&"a".repeat(513)).is_err());
    assert!(matches!(
        v.cut(".staging/x", None).await,
        Err(HandleError::PathReserved)
    ));
    let h = v.cut("f", None).await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let wrong_file = handles::commit(&mut tx, Uuid::new_v4(), h.id, &BYTES).await;
    assert!(matches!(wrong_file, Err(HandleError::Absent)));
    drop(tx);
    // Deleted behind the handle: the commit finds no live file.
    let gone = v.cut("g", None).await?;
    v.run(
        "UPDATE volume_files SET deleted_at = now() WHERE id = $1",
        gone.file_id,
    )
    .await?;
    assert!(matches!(v.commit(&gone).await, Err(HandleError::Changed)));
    v.run(
        "UPDATE objects SET deleted_at = now(), purge_after = now() WHERE id = $1",
        v.volume,
    )
    .await?;
    assert!(matches!(v.commit(&h).await, Err(HandleError::Absent)));
    assert!(matches!(v.cut("f2", None).await, Err(HandleError::Absent)));
    Ok(())
}

#[test]
fn each_refusal_has_its_class() {
    for (error, class) in [
        (HandleError::Absent, None),
        (HandleError::PathReserved, Some("KRISHIV_NAME_RESERVED")),
        (HandleError::Changed, Some("KRISHIV_FILE_CHANGED")),
        (HandleError::Ended, Some("KRISHIV_FILE_HANDLE_ENDED")),
        (
            HandleError::ChecksumMissing,
            Some("KRISHIV_FILE_CHECKSUM_MISSING"),
        ),
    ] {
        assert_eq!(error.class(), class, "{error}");
    }
    for (path, class) in [
        ("a/../b", "KRISHIV_NAME_RESERVED"),
        ("a//b", "KRISHIV_FILE_PATH_INVALID"),
    ] {
        let refused = FilePath::new(path).err();
        assert_eq!(refused.and_then(|e| e.class()), Some(class), "{path}");
    }
}

// The commit with its two store reads (`commit_read`), on a folder store.

mod reads {
    use krishiv_platform_catalog::volumes::commit_read::{self, CommitError, PathFind};
    use krishiv_platform_ext::storage::{Prefix, StorageBackend};

    use super::common::Folder;
    use super::{Committed, Error, Handle, HandleError, Row, TestResult, Uuid, Vol, volume};

    impl Vol {
        async fn commit_read(&self, f: &Folder, h: &Handle) -> Result<Committed, CommitError> {
            commit_read::commit(
                &self.db.store,
                self.org,
                self.ws,
                &f.backend,
                h.file_id,
                h.id,
            )
            .await
        }

        /// The copy worker's step 2 and 3, by hand: the head's bytes at the path, recorded as copied.
        async fn copied(&self, f: &Folder, file: Uuid, path_key: &str) -> TestResult {
            let mut tx = self.db.store.workspace(self.org, self.ws).await?;
            let head: String =
                sqlx::query_scalar("SELECT head_object FROM volume_files WHERE id = $1")
                    .bind(file)
                    .fetch_one(&mut *tx)
                    .await?;
            f.put(path_key, &std::fs::read(f.root.join(&head))?)?;
            let stat = f
                .backend
                .stat(&Prefix::key(path_key)?)
                .await?
                .ok_or("no copy")?;
            sqlx::query("UPDATE volume_files SET head_object = $2, copied_etag = $3 WHERE id = $1")
                .bind(file)
                .bind(path_key)
                .bind(&stat.etag)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(())
        }

        /// The file's `deleted_at` is set, and the kinds of its versions in order.
        async fn kinds(&self, file: Uuid) -> Result<(bool, Vec<String>), Box<dyn Error>> {
            let mut tx = self.db.store.workspace(self.org, self.ws).await?;
            let deleted: bool =
                sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM volume_files WHERE id = $1")
                    .bind(file)
                    .fetch_one(&mut *tx)
                    .await?;
            let kinds = sqlx::query_scalar(
                "SELECT kind FROM file_versions WHERE file_id = $1 ORDER BY version_seq",
            )
            .bind(file)
            .fetch_all(&mut *tx)
            .await?;
            Ok((deleted, kinds))
        }

        async fn token(&self, file: Uuid) -> Result<Uuid, Box<dyn Error>> {
            let mut tx = self.db.store.workspace(self.org, self.ws).await?;
            Ok(
                sqlx::query_scalar("SELECT version_token FROM volume_files WHERE id = $1")
                    .bind(file)
                    .fetch_one(&mut *tx)
                    .await?,
            )
        }
    }

    const PATH_KEY: &str = "w/v/1/a/b.csv";

    /// A first save, committed through the reads and copied to the path.
    async fn saved(v: &Vol, f: &Folder) -> Result<Handle, Box<dyn Error>> {
        let h = v.cut("a/b.csv", None).await?;
        f.put(&h.staging_key, b"one")?;
        v.commit_read(f, &h).await?;
        v.copied(f, h.file_id, PATH_KEY).await?;
        Ok(h)
    }

    #[tokio::test]
    async fn the_commit_records_what_read_one_found() -> TestResult {
        let (v, f) = (volume().await?, Folder::new());
        let h = v.cut("a/b.csv", None).await?;
        let early = v.commit_read(&f, &h).await;
        assert!(matches!(early, Err(CommitError::HandleEmpty)), "{early:?}");
        assert_eq!(
            early.err().and_then(|e| e.class()),
            Some("KRISHIV_FILE_HANDLE_EMPTY")
        );
        assert_eq!(v.head(h.file_id).await?, (None, 0), "nothing changed");
        f.put(&h.staging_key, b"abc")?;
        let done = v.commit_read(&f, &h).await?;
        assert_eq!(done.version_seq, 1);
        let mut tx = v.db.store.workspace(v.org, v.ws).await?;
        let row = sqlx::query(
            "SELECT h.staged_etag, f.size, x.checksum FROM file_write_handles h \
             JOIN volume_files f ON f.id = h.file_id JOIN file_versions x ON x.handle_id = h.id WHERE h.id = $1",
        )
        .bind(h.id)
        .fetch_one(&mut *tx)
        .await?;
        let etag: String = row.try_get("staged_etag")?;
        assert_eq!(
            etag,
            "\"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\""
        );
        assert_eq!(row.try_get::<i64, _>("size")?, 3);
        assert_eq!(
            row.try_get::<Option<String>, _>("checksum")?.as_deref(),
            Some("ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=")
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_unchanged_path_and_a_pending_copy_commit() -> TestResult {
        let (v, f) = (volume().await?, Folder::new());
        let h = saved(&v, &f).await?;
        let two = v.cut("a/b.csv", Some(v.token(h.file_id).await?)).await?;
        f.put(&two.staging_key, b"two")?;
        assert_eq!(v.commit_read(&f, &two).await?.version_seq, 2);
        // A copy is pending now: other bytes at the path are not compared.
        f.put(PATH_KEY, b"engine")?;
        let three = v.cut("a/b.csv", Some(v.token(h.file_id).await?)).await?;
        f.put(&three.staging_key, b"three")?;
        assert_eq!(v.commit_read(&f, &three).await?.version_seq, 3);
        Ok(())
    }

    #[tokio::test]
    async fn an_outside_write_is_adopted_and_the_commit_refused() -> TestResult {
        let (v, f) = (volume().await?, Folder::new());
        let h = saved(&v, &f).await?;
        let two = v.cut("a/b.csv", Some(v.token(h.file_id).await?)).await?;
        f.put(&two.staging_key, b"two")?;
        f.put(PATH_KEY, b"engine")?;
        let refused = v.commit_read(&f, &two).await;
        assert!(
            matches!(refused, Err(CommitError::Handle(HandleError::Changed))),
            "{refused:?}"
        );
        assert_eq!(v.head(h.file_id).await?, (Some(PATH_KEY.to_owned()), 2));
        assert_eq!(
            v.kinds(h.file_id).await?,
            (false, vec!["save".into(), "outside".into()])
        );
        // The retry adopts nothing more and the token decides.
        let again = v.commit_read(&f, &two).await;
        assert!(
            matches!(again, Err(CommitError::Handle(HandleError::Changed))),
            "{again:?}"
        );
        assert_eq!(v.head(h.file_id).await?.1, 2);
        Ok(())
    }

    #[tokio::test]
    async fn an_outside_delete_is_adopted() -> TestResult {
        let (v, f) = (volume().await?, Folder::new());
        let h = saved(&v, &f).await?;
        let two = v.cut("a/b.csv", Some(v.token(h.file_id).await?)).await?;
        f.put(&two.staging_key, b"two")?;
        f.remove(PATH_KEY)?;
        let refused = v.commit_read(&f, &two).await;
        assert_eq!(
            refused.err().and_then(|e| e.class()),
            Some("KRISHIV_FILE_CHANGED")
        );
        assert_eq!(
            v.kinds(h.file_id).await?,
            (true, vec!["save".into(), "delete".into()])
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_adoption_after_the_row_moved_does_nothing() -> TestResult {
        let (v, f) = (volume().await?, Folder::new());
        let h = saved(&v, &f).await?;
        let mut tx = v.db.store.workspace(v.org, v.ws).await?;
        let head = commit_read::head_row(&mut tx, h.file_id, h.id)
            .await?
            .ok_or("no row")?;
        assert!(head.compares_path());
        sqlx::query("UPDATE volume_files SET copied_etag = 'moved' WHERE id = $1")
            .bind(h.file_id)
            .execute(&mut *tx)
            .await?;
        assert!(!commit_read::adopt(&mut tx, h.file_id, &head, &PathFind::OutsideDelete).await?);
        assert!(!commit_read::adopt(&mut tx, h.file_id, &head, &PathFind::Unchanged).await?);
        tx.commit().await?;
        assert_eq!(v.kinds(h.file_id).await?, (false, vec!["save".into()]));
        let unknown = v
            .commit_read(
                &f,
                &Handle {
                    id: Uuid::new_v4(),
                    ..h
                },
            )
            .await;
        assert!(
            matches!(unknown, Err(CommitError::Handle(HandleError::Absent))),
            "{unknown:?}"
        );
        Ok(())
    }
}
