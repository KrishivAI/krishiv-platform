// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A file's and a folder's move inside a volume on a real Postgres and a folder store: the
//! library's call, the copy worker's `rename` step, then the route.

use std::error::Error;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, Caller, FrameConfig, Listener, RouteEntry, RouteTable};
use krishiv_platform_catalog::volumes::FilePath;
use krishiv_platform_catalog::volumes::api::MoveAnswer;
use krishiv_platform_catalog::volumes::commit_read::{self, CommitError};
use krishiv_platform_catalog::volumes::copy_mark::CopyKeys;
use krishiv_platform_catalog::volumes::copy_worker::{Step, copy_next};
use krishiv_platform_catalog::volumes::files::{self, File};
use krishiv_platform_catalog::volumes::handles::{self, Cut, Handle, HandleError, MAX_LIFETIME};
use krishiv_platform_catalog::volumes::moves::{Move, MoveError, Moved, Moving, move_open};
use krishiv_platform_catalog::volumes::route::{Files, entries, mount_files};
use krishiv_platform_catalog::volumes::versions::{self, Lookup, VersionName};
use krishiv_platform_testkit::ManualClock;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, VolumeId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

mod common;
#[path = "common/holds.rs"]
mod holds;
mod records;

use common::{Folder, TestResult, Vol, volume};
use records::{count, records};

impl Vol {
    /// A write handle for `path`, over the file there when there is one, with `bytes` staged.
    async fn begin(&self, f: &Folder, path: &str, bytes: &[u8]) -> Result<Handle, Box<dyn Error>> {
        let over = self.live(path).await?.map(|file| file.version_token);
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let cut = Cut {
            volume_id: self.volume,
            path: &FilePath::new(path)?,
            principal_id: self.person,
            if_version: over,
            replace_head: false,
            lifetime: MAX_LIFETIME,
        };
        let h = handles::cut(&mut tx, &cut).await?;
        tx.commit().await?;
        f.put(&h.staging_key, bytes)?;
        Ok(h)
    }

    async fn commit(&self, f: &Folder, h: &Handle) -> Result<(), CommitError> {
        let (store, b) = (&self.db.store, &f.backend);
        commit_read::commit(store, self.org, self.ws, b, h.file_id, h.id).await?;
        Ok(())
    }

    /// A committed write that the worker has not copied.
    async fn save(&self, f: &Folder, path: &str, bytes: &[u8]) -> Result<File, Box<dyn Error>> {
        let h = self.begin(f, path, bytes).await?;
        self.commit(f, &h).await?;
        Ok(self.live(path).await?.ok_or("no file")?)
    }

    /// A committed write at its path.
    async fn settled(&self, f: &Folder, path: &str, bytes: &[u8]) -> Result<File, Box<dyn Error>> {
        let file = self.save(f, path, bytes).await?;
        self.drain(f, file.file_id).await?;
        Ok(self.live(path).await?.ok_or("no file")?)
    }

    async fn live(&self, path: &str) -> Result<Option<File>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(files::find(&mut tx, self.volume, &FilePath::new(path)?).await?)
    }

    async fn step(&self, f: &Folder, file: Uuid) -> Result<Step, Box<dyn Error>> {
        let keys = CopyKeys::new(b"region-copy-key".to_vec(), None)?;
        Ok(copy_next(&self.db.store, self.org, self.ws, &f.backend, &keys, file).await?)
    }

    /// Runs the copy worker until the file has nothing left; its steps.
    async fn drain(&self, f: &Folder, file: Uuid) -> Result<Vec<Step>, Box<dyn Error>> {
        let mut steps = Vec::new();
        while steps.len() < 10 {
            match self.step(f, file).await? {
                Step::Idle => return Ok(steps),
                step => steps.push(step),
            }
        }
        Err(format!("the worker does not end: {steps:?}").into())
    }

    /// Moves what the two texts name: folders when they end in `/`.
    async fn go(
        &self,
        f: &Folder,
        from: &str,
        to: &str,
        token: Option<Uuid>,
    ) -> Result<Moved, MoveError> {
        let what = match (from.strip_suffix('/'), to.strip_suffix('/')) {
            (Some(from), Some(to)) => Moving::Folder {
                from: FilePath::new(from)?,
                to: FilePath::new(to)?,
            },
            _ => Moving::File {
                from: FilePath::new(from)?,
                to: FilePath::new(to)?,
                if_version: token.unwrap_or_default(),
            },
        };
        let change = Move {
            volume_id: self.volume,
            what,
            principal_id: self.person,
        };
        let backend = Arc::new(f.backend.clone());
        let (tx, moved) = move_open(&self.db.store, self.org, self.ws, &backend, &change).await?;
        tx.commit().await?;
        Ok(moved)
    }

    /// Each version's `kind`, `state` and `versions_key`, in order.
    async fn rows(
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

    async fn find(&self, file: Uuid, version: &str) -> Result<Lookup, Box<dyn Error>> {
        let name = VersionName::parse(version).ok_or("not a version")?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(versions::find(&mut tx, file, &name).await?)
    }

    async fn delete(&self, path: &str) -> TestResult {
        let token = self.live(path).await?.ok_or("no file")?.version_token;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        files::delete(
            &mut tx,
            self.volume,
            &FilePath::new(path)?,
            token,
            self.person,
        )
        .await?;
        tx.commit().await?;
        Ok(())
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
}

/// The object's text, or `None` only when no object is there; any other failure fails the test.
fn read(f: &Folder, path: &str) -> Option<String> {
    let bytes = match std::fs::read(f.root.join("w/v/1").join(path)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            let failed = Err::<(), _>(&e);
            assert!(failed.is_ok(), "{path}: {e}");
            return None;
        }
    };
    let text = String::from_utf8(bytes);
    assert!(text.is_ok(), "{path}: not UTF-8");
    text.ok()
}

fn put(f: &Folder, path: &str, bytes: &str) -> TestResult {
    f.put(&format!("w/v/1/{path}"), bytes.as_bytes())
}

fn row(kind: &str, state: &str, key: Option<String>) -> (String, String, Option<String>) {
    (kind.to_owned(), state.to_owned(), key)
}

fn renamed(seq: i64, own_copy: bool) -> Step {
    Step::Renamed { seq, own_copy }
}

fn class(refused: Result<Moved, MoveError>) -> Option<&'static str> {
    refused.err().and_then(|e| e.class())
}

const CHANGED: Option<&str> = Some("KRISHIV_FILE_CHANGED");

#[tokio::test]
async fn a_moved_file_keeps_its_id_token_and_bytes() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.settled(&f, "a", b"one").await?;
    let moved = v.go(&f, "a", "b/c", Some(one.version_token)).await?;
    assert_eq!((moved.files, moved.file_id), (1, Some(one.file_id)));

    assert!(v.live("a").await?.is_none());
    let at = v.live("b/c").await?.ok_or("not moved")?;
    assert_eq!(
        (at.file_id, at.version_token),
        (one.file_id, one.version_token)
    );
    // Reads serve the bytes where they are until the worker has moved them.
    assert_eq!(at.head_object, "w/v/1/a");
    assert_eq!(v.drain(&f, one.file_id).await?, [renamed(2, false)]);
    let at = v.live("b/c").await?.ok_or("not moved")?;
    assert_eq!(at.head_object, "w/v/1/b/c");
    assert_eq!(
        (read(&f, "a"), read(&f, "b/c").as_deref()),
        (None, Some("one"))
    );
    assert_eq!(
        v.rows(one.file_id).await?,
        [row("save", "copied", None), row("rename", "copied", None)]
    );
    // The history has one version, and it is still the head.
    assert!(matches!(
        v.find(one.file_id, "s1").await?,
        Lookup::Held { head: true, .. }
    ));
    assert_eq!(v.find(one.file_id, "s2").await?, Lookup::Gone);

    let two = v.settled(&f, "b/c", b"two").await?;
    assert_eq!(
        (two.file_id, read(&f, "b/c").as_deref()),
        (one.file_id, Some("two"))
    );
    Ok(())
}

#[tokio::test]
async fn a_save_begun_before_the_move_commits_to_the_new_path() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    // The first save is not copied yet when the file moves.
    let one = v.save(&f, "a", b"one").await?;
    let h = v.begin(&f, "a", b"two").await?;
    v.go(&f, "a", "b", Some(one.version_token)).await?;
    v.commit(&f, &h).await?;
    let steps = v.drain(&f, one.file_id).await?;
    assert_eq!(steps.get(1), Some(&renamed(2, false)), "{steps:?}");
    assert_eq!(steps.len(), 3);
    assert_eq!(
        (read(&f, "a"), read(&f, "b").as_deref()),
        (None, Some("two"))
    );
    assert_eq!(v.live("b").await?.ok_or("no file")?.head_object, "w/v/1/b");
    Ok(())
}

#[tokio::test]
async fn a_file_goes_there_and_back_and_a_deleted_one_stays_restorable() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.settled(&f, "a", b"one").await?;
    v.go(&f, "a", "b", Some(one.version_token)).await?;
    v.go(&f, "b", "a", Some(one.version_token)).await?;
    assert_eq!(
        v.drain(&f, one.file_id).await?,
        [renamed(2, false), renamed(3, false)]
    );
    assert_eq!(
        (read(&f, "a").as_deref(), read(&f, "b")),
        (Some("one"), None)
    );

    v.go(&f, "a", "c", Some(one.version_token)).await?;
    v.delete("c").await?;
    v.drain(&f, one.file_id).await?;
    assert_eq!((read(&f, "a"), read(&f, "c")), (None, None));
    let Lookup::Held { source, .. } = v.find(one.file_id, "s1").await? else {
        return Err("the bytes are gone".into());
    };
    assert_eq!(std::fs::read(f.root.join(&source.key))?, b"one");
    Ok(())
}

#[tokio::test]
async fn a_refused_move_changes_nothing() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let a = v.settled(&f, "a", b"one").await?;
    v.settled(&f, "d/b", b"two").await?;
    let token = Some(a.version_token);
    assert_eq!(class(v.go(&f, "a", "c", None).await), CHANGED);
    let taken = v.go(&f, "a", "d/b", token).await;
    assert!(
        matches!(&taken, Err(MoveError::Taken(p)) if p == "d/b"),
        "{taken:?}"
    );
    for (from, to) in [("no", "c"), (".staging/x", "c"), ("no/", "c/")] {
        let r = v.go(&f, from, to, token).await;
        let absent = matches!(
            r,
            Err(MoveError::Commit(CommitError::Handle(HandleError::Absent)))
        );
        assert!(absent, "{from}");
    }
    assert_eq!(
        class(v.go(&f, "a", ".versions/x", token).await),
        Some("KRISHIV_NAME_RESERVED")
    );
    for to in ["d/", "d/e/"] {
        assert!(
            matches!(v.go(&f, "d/", to, None).await, Err(MoveError::IntoItself)),
            "{to}"
        );
    }
    // To its own path.
    let same = v.go(&f, "a", "a", token).await?;
    assert_eq!((same.files, same.file_id), (0, Some(a.file_id)));
    assert_eq!(v.rows(a.file_id).await?.len(), 1);

    v.run("UPDATE volume_files SET size = 5368709121 WHERE path = 'a'")
        .await?;
    assert_eq!(
        class(v.go(&f, "a", "c", token).await),
        Some("KRISHIV_FILE_TOO_LARGE_TO_MOVE")
    );
    Ok(())
}

#[tokio::test]
async fn an_outside_change_at_the_path_refuses_the_move_and_is_adopted() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let a = v.settled(&f, "a", b"one").await?;
    let b = v.settled(&f, "d/b", b"two").await?;
    put(&f, "a", "engine")?;
    assert_eq!(
        class(v.go(&f, "a", "c", Some(a.version_token)).await),
        CHANGED
    );
    let now = v.live("a").await?.ok_or("no file")?;
    assert_ne!(now.version_token, a.version_token);
    assert_eq!(now.size, 6);
    v.go(&f, "a", "c", Some(now.version_token)).await?;
    v.drain(&f, a.file_id).await?;
    assert_eq!(read(&f, "c").as_deref(), Some("engine"));

    f.remove("w/v/1/d/b")?;
    assert_eq!(class(v.go(&f, "d/", "e/", None).await), CHANGED);
    assert!(v.live("d/b").await?.is_none());
    assert_eq!(v.rows(b.file_id).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_new_file_waits_for_the_one_that_moved_away() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let old = v.settled(&f, "a", b"old").await?;
    let other = v.settled(&f, "x", b"other").await?;
    v.go(&f, "a", "b", Some(old.version_token)).await?;
    // One file moves into the freed path and on, then a new one is written there.
    v.go(&f, "x", "a", Some(other.version_token)).await?;
    v.go(&f, "a", "y", Some(other.version_token)).await?;
    let new = v.save(&f, "a", b"new").await?;
    let blocked = |seq, by| Step::Blocked { seq, by };
    assert!(
        [blocked(1, old.file_id), blocked(1, other.file_id)]
            .contains(&v.step(&f, new.file_id).await?)
    );
    assert_eq!(v.step(&f, other.file_id).await?, blocked(2, old.file_id));
    assert_eq!(v.drain(&f, old.file_id).await?, [renamed(2, false)]);
    assert_eq!(v.step(&f, new.file_id).await?, blocked(1, other.file_id));
    v.drain(&f, other.file_id).await?;
    v.drain(&f, new.file_id).await?;
    let at = |p| read(&f, p);
    assert_eq!(
        [at("a"), at("b"), at("y"), at("x")],
        [
            Some("new".into()),
            Some("old".into()),
            Some("other".into()),
            None
        ]
    );
    Ok(())
}

#[tokio::test]
async fn an_object_at_the_new_key_is_adopted_and_the_files_bytes_are_kept() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.settled(&f, "a", b"one").await?;
    put(&f, "b", "engine")?;
    v.go(&f, "a", "b", Some(one.version_token)).await?;
    assert_eq!(
        v.drain(&f, one.file_id).await?,
        [Step::Adopted {
            seq: 2,
            delete: false
        }]
    );
    let now = v.live("b").await?.ok_or("no file")?;
    assert_ne!(now.version_token, one.version_token);
    assert_eq!((now.size, now.head_object.as_str()), (6, "w/v/1/b"));
    assert_eq!(
        (read(&f, "a"), read(&f, "b").as_deref()),
        (None, Some("engine"))
    );
    let key = format!("w/v/1/.versions/{}/s1", one.file_id);
    assert_eq!(std::fs::read(f.root.join(&key))?, b"one");
    assert_eq!(
        v.rows(one.file_id).await?,
        [
            row("save", "copied", Some(key.clone())),
            row("rename", "in_versions", Some(key)),
            row("outside", "copied", None),
        ]
    );
    // The rename's row names the same bytes and is no version of the file.
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let listed = versions::list(&mut tx, one.file_id, None, 10).await?;
    let names: Vec<String> = listed.versions.iter().map(|n| n.name.clone()).collect();
    assert_eq!(names, ["s3", "s1"]);
    Ok(())
}

#[tokio::test]
async fn an_engines_change_at_the_old_key_before_the_copy_is_followed() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let a = v.settled(&f, "a", b"one").await?;
    v.go(&f, "a", "b", Some(a.version_token)).await?;
    put(&f, "a", "engine")?;
    let adopted = |delete| Step::Adopted { seq: 2, delete };
    assert_eq!(v.drain(&f, a.file_id).await?, [adopted(false)]);
    assert_eq!(
        (read(&f, "a"), read(&f, "b").as_deref()),
        (None, Some("engine"))
    );
    let now = v.live("b").await?.ok_or("no file")?;
    assert_ne!(now.version_token, a.version_token);

    let c = v.settled(&f, "c", b"one").await?;
    v.go(&f, "c", "d", Some(c.version_token)).await?;
    f.remove("w/v/1/c")?;
    assert_eq!(v.drain(&f, c.file_id).await?, [adopted(true)]);
    assert!(v.live("d").await?.is_none());
    assert_eq!(
        v.rows(c.file_id).await?.get(1),
        Some(&row("rename", "skipped", None))
    );

    // With a save behind the move, the save's bytes are the file.
    let e = v.settled(&f, "e", b"one").await?;
    v.go(&f, "e", "g", Some(e.version_token)).await?;
    v.save(&f, "g", b"later").await?;
    f.remove("w/v/1/e")?;
    v.drain(&f, e.file_id).await?;
    assert_eq!(read(&f, "g").as_deref(), Some("later"));
    Ok(())
}

#[tokio::test]
async fn a_worker_killed_between_its_steps_finishes_the_move() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let a = v.settled(&f, "a", b"one").await?;
    v.go(&f, "a", "b", Some(a.version_token)).await?;
    // Killed after the copy, before its record: the object at the new key is its own.
    put(&f, "b", "one")?;
    assert_eq!(v.drain(&f, a.file_id).await?, [renamed(2, true)]);
    assert_eq!(
        (read(&f, "a"), read(&f, "b").as_deref()),
        (None, Some("one"))
    );

    // Killed after the record, before the delete: the old key is cleared, and a new file there waits for it.
    put(&f, "a", "one")?;
    v.run(
        "UPDATE file_versions SET state = 'pending' WHERE kind = 'rename' AND source_etag IS NOT NULL",
    )
    .await?;
    let new = v.save(&f, "a", b"new").await?;
    let by = a.file_id;
    assert_eq!(v.step(&f, new.file_id).await?, Step::Blocked { seq: 1, by });
    assert_eq!(v.drain(&f, a.file_id).await?, [renamed(2, true)]);
    assert_eq!(read(&f, "a"), None);

    // What an engine wrote at the old key since is not the file's to delete.
    v.run(
        "UPDATE file_versions SET state = 'pending' WHERE kind = 'rename' AND source_etag IS NOT NULL",
    )
    .await?;
    put(&f, "a", "engine")?;
    v.drain(&f, a.file_id).await?;
    assert_eq!(read(&f, "a").as_deref(), Some("engine"));
    Ok(())
}

#[tokio::test]
async fn a_folder_moves_whole_or_not_at_all() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let mut ids = Vec::new();
    for path in ["d/x", "d/y", "d/e/z", "da"] {
        ids.push(v.settled(&f, path, path.as_bytes()).await?.file_id);
    }
    v.settled(&f, "n/e/z", b"there").await?;
    let r = v.go(&f, "d/", "n/", None).await;
    assert!(
        matches!(&r, Err(MoveError::Taken(p)) if p == "n/e/z"),
        "{r:?}"
    );
    assert!(v.live("d/x").await?.is_some() && v.live("n/x").await?.is_none());

    let moved = v.go(&f, "d/", "m/k/", None).await?;
    assert_eq!((moved.files, moved.file_id), (3, None));
    for id in &ids {
        v.drain(&f, *id).await?;
    }
    for (from, to) in [("d/x", "m/k/x"), ("d/y", "m/k/y"), ("d/e/z", "m/k/e/z")] {
        assert_eq!(
            (read(&f, from), read(&f, to).as_deref()),
            (None, Some(from))
        );
    }
    assert_eq!(read(&f, "da").as_deref(), Some("da"));

    // A path too long for one file refuses all.
    let long = format!("{}/", "l".repeat(508));
    assert_eq!(
        class(v.go(&f, "m/", &long, None).await),
        Some("KRISHIV_FILE_PATH_INVALID")
    );
    assert!(v.live("m/k/x").await?.is_some());
    Ok(())
}

/// A path that fits, but whose object key (the volume's location in front) is over the limit, is refused before the move.
#[tokio::test]
async fn a_destination_whose_key_is_too_long_is_refused() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let a = v.settled(&f, "a", b"one").await?;
    let token = Some(a.version_token);
    let over = "k".repeat(507);
    assert_eq!(
        class(v.go(&f, "a", &over, token).await),
        Some("KRISHIV_FILE_PATH_INVALID")
    );
    assert!(v.live("a").await?.is_some());
    let fits = "k".repeat(506);
    assert_eq!(v.go(&f, "a", &fits, token).await?.files, 1);
    Ok(())
}

/// `a/b/` to `a/`: a file's new path is the one another file of the folder leaves in the same move.
#[tokio::test]
async fn a_folder_moves_up_over_its_own_files() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let mut ids = Vec::new();
    for path in ["a/b/b/b/x", "a/b/x", "a/b/b/x"] {
        ids.push(v.settled(&f, path, path.as_bytes()).await?.file_id);
    }
    assert_eq!(v.go(&f, "a/b/", "a/", None).await?.files, 3);
    assert!(matches!(
        v.step(&f, ids.first().copied().ok_or("no id")?).await?,
        Step::Blocked { .. }
    ));
    for id in [1, 2, 0].iter().filter_map(|i: &usize| ids.get(*i)) {
        v.drain(&f, *id).await?;
    }
    assert_eq!(read(&f, "a/x").as_deref(), Some("a/b/x"));
    assert_eq!(read(&f, "a/b/x").as_deref(), Some("a/b/b/x"));
    assert_eq!(read(&f, "a/b/b/x").as_deref(), Some("a/b/b/b/x"));
    assert_eq!(read(&f, "a/b/b/b/x"), None);
    Ok(())
}

#[tokio::test]
async fn a_folder_of_more_than_the_limit_is_refused() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    v.save(&f, "big/0", b"one").await?;
    v.run(
        "INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token, version_seq, \
                                   head_object, size) \
         SELECT org_id, workspace_id, gen_random_uuid(), volume_id, 'big/' || n, version_token, 1, \
                'w/v/1/.staging/' || n, 1 FROM volume_files, generate_series(1, 1000) AS n WHERE path = 'big/0'",
    )
    .await?;
    let class_of = class(v.go(&f, "big/", "c/", None).await);
    assert_eq!(class_of, Some("KRISHIV_FOLDER_TOO_LARGE_TO_MOVE"));
    v.run("DELETE FROM volume_files WHERE path = 'big/1000'")
        .await?;
    assert_eq!(v.go(&f, "big/", "c/", None).await?.files, 1000);
    Ok(())
}

#[tokio::test]
async fn an_upload_begun_at_the_new_path_gives_way() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let h = v.begin(&f, "b", b"late").await?;
    let a = v.settled(&f, "a", b"one").await?;
    v.go(&f, "a", "b", Some(a.version_token)).await?;
    assert!(matches!(
        v.commit(&f, &h).await,
        Err(CommitError::Handle(HandleError::Absent))
    ));
    assert_eq!(v.live("b").await?.map(|b| b.file_id), Some(a.file_id));
    Ok(())
}

/// Two moves into one path at the same time: one wins, the other is told.
#[tokio::test]
async fn of_two_moves_to_one_path_one_wins() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    for path in ["a/1", "a/2", "b/1", "b/2"] {
        v.settled(&f, path, path.as_bytes()).await?;
    }
    let (one, two) = tokio::join!(v.go(&f, "a/", "c/", None), v.go(&f, "b/", "c/", None));
    let (won, lost) = if one.is_ok() { (one, two) } else { (two, one) };
    assert_eq!(won?.files, 2);
    assert_eq!(class(lost), CHANGED);
    Ok(())
}

/// Grants one verb on every volume.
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

async fn app(v: &Vol, f: &Folder, verb: &'static str) -> Result<Router, Box<dyn Error>> {
    let mut tx = v.db.store.organization(v.org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'Ana', 'ana', 'ana@example.com', 'ana@example.com') ON CONFLICT DO NOTHING",
    )
    .bind(v.org)
    .bind(v.person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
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
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let request = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/v1/w/{}/volumes/{}/files/{path}:move",
            WorkspaceId::from_uuid(v.ws),
            VolumeId::from_uuid(v.volume)
        ))
        .header("content-type", "application/json")
        .header("idempotency-key", key)
        .body(Body::from(body.to_string()))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

#[tokio::test]
async fn the_route_moves_once_and_replays_its_answer() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let a = v.settled(&f, "d/a", b"one").await?;
    let app = app(&v, &f, "write").await?;
    let body = json!({"to": "d/b", "if_version": a.version_token});
    let (status, first) = post(&app, &v, "d%2Fa", "k1", &body).await?;
    assert_eq!(status, StatusCode::OK, "{first}");
    let answer: MoveAnswer = serde_json::from_value(first.clone())?;
    let file = answer.file.ok_or("no file in the answer")?;
    assert_eq!((answer.moved, file.path.as_str()), (1, "d/b"));
    assert_eq!(file.version, a.version_token);
    assert_eq!(post(&app, &v, "d%2Fa", "k1", &body).await?, (status, first));
    assert_eq!(v.rows(a.file_id).await?.len(), 2);

    let (status, folder) = post(&app, &v, "d%2F", "k2", &json!({"to": "e/"})).await?;
    assert_eq!((status, folder), (StatusCode::OK, json!({"moved": 1})));
    assert!(v.live("e/b").await?.is_some());
    // The replay left none.
    let records = records(&v).await?;
    assert_eq!(count(&records, "file.move", "allowed"), 2, "{records:?}");
    assert_eq!(count(&records, "file.move", "failed"), 0, "{records:?}");
    Ok(())
}

#[tokio::test]
async fn a_bad_request_moves_nothing() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let a = v.settled(&f, "a", b"one").await?;
    let token = a.version_token;
    let body = json!({"to": "b", "if_version": token});
    let reader = app(&v, &f, "read").await?;
    assert_eq!(
        post(&reader, &v, "a", "k", &body).await?.0,
        StatusCode::FORBIDDEN
    );
    let app = app(&v, &f, "write").await?;
    let cases = [
        ("a", json!({"to": "b"}), None),
        ("a%2F", json!({"to": "b/", "if_version": token}), None),
        ("a%2F", json!({"to": "a/b/"}), None),
        (
            "a",
            json!({"to": "b/", "if_version": token}),
            Some("KRISHIV_FILE_PATH_INVALID"),
        ),
        (
            "a%2F",
            json!({"to": "b"}),
            Some("KRISHIV_FILE_PATH_INVALID"),
        ),
        (
            "a",
            json!({"to": "b//c", "if_version": token}),
            Some("KRISHIV_FILE_PATH_INVALID"),
        ),
        (
            "a",
            json!({"to": "../c", "if_version": token}),
            Some("KRISHIV_NAME_RESERVED"),
        ),
        (
            "a",
            json!({"to": ".staging/c", "if_version": token}),
            Some("KRISHIV_NAME_RESERVED"),
        ),
    ];
    for (path, body, class) in cases {
        let (status, answer) = post(&app, &v, path, "k", &body).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path} {body}: {answer}");
        assert_eq!(
            answer["error"]["class"].as_str(),
            class,
            "{path} {body}: {answer}"
        );
    }
    let (status, answer) =
        post(&app, &v, "a", "k", &json!({"to": "b", "if_version": v.ws})).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(answer["error"]["class"].as_str(), CHANGED, "{answer}");
    assert_eq!(v.rows(a.file_id).await?.len(), 1);
    let records = records(&v).await?;
    // A request the route refuses before the move leaves none; the move's own refusals (into itself, a reserved
    // name, a stale version) are allowed calls that failed.
    assert_eq!(count(&records, "file.move", "failed"), 3, "{records:?}");
    assert_eq!(records.len(), 3, "{records:?}");
    Ok(())
}
