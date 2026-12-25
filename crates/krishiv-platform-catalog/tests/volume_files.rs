// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Listing, finding and deleting a volume's files on a real Postgres.

use std::error::Error;

use krishiv_platform_catalog::volumes::FilePath;
use krishiv_platform_catalog::volumes::files::{self, Deleted, Level, Page};
use krishiv_platform_catalog::volumes::handles::{
    self, Committed, Cut, HandleError, MAX_LIFETIME, Staged,
};
use uuid::Uuid;

#[expect(dead_code, reason = "these tests need no object store (`Folder`)")]
mod common;

use common::{TestResult, Vol, volume};

impl Vol {
    /// One committed write of `path`.
    async fn write(
        &self,
        path: &str,
        if_version: Option<Uuid>,
    ) -> Result<Committed, Box<dyn Error>> {
        let path = FilePath::new(path)?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let cut = Cut {
            volume_id: self.volume,
            path: &path,
            principal_id: self.person,
            if_version,
            replace_head: false,
            lifetime: MAX_LIFETIME,
        };
        let handle = handles::cut(&mut tx, &cut).await?;
        let staged = Staged {
            etag: "e1",
            size: 3,
            checksum: Some("sha"),
        };
        let done = handles::commit(&mut tx, handle.file_id, handle.id, &staged).await?;
        tx.commit().await?;
        Ok(done)
    }

    async fn list(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: u16,
    ) -> Result<Page, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(files::list(&mut tx, self.volume, prefix, after, limit).await?)
    }

    async fn level(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: u16,
    ) -> Result<Level, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(files::level(&mut tx, self.volume, prefix, after, limit).await?)
    }

    async fn delete(&self, path: &str, if_version: Uuid) -> Result<Deleted, Box<dyn Error>> {
        let path = FilePath::new(path)?;
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let done = files::delete(&mut tx, self.volume, &path, if_version, self.person).await?;
        tx.commit().await?;
        Ok(done)
    }

    async fn exec(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The delete's version state and the file's `delete_done`.
    async fn step(&self, file: Uuid) -> Result<(String, bool), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_as(
            "SELECT n.state, f.delete_done FROM file_versions n \
             JOIN volume_files f ON f.id = n.file_id WHERE n.file_id = $1 AND n.kind = 'delete'",
        )
        .bind(file)
        .fetch_one(&mut *tx)
        .await?)
    }
}

fn paths(page: &Page) -> Vec<&str> {
    page.files.iter().map(|f| f.path.as_str()).collect()
}

fn refused(result: Result<Deleted, Box<dyn Error>>) -> Option<HandleError> {
    result
        .err()
        .and_then(|e| e.downcast::<HandleError>().ok())
        .map(|e| *e)
}

#[tokio::test]
async fn files_page_in_the_byte_order_of_their_paths() -> TestResult {
    let v = volume().await?;
    for path in ["raw/b", "raw/B", "raw/a_1", "raw/a%", "rawer", "é"] {
        v.write(path, None).await?;
    }
    // Cut but never committed: no head, so not listed.
    let waiting = FilePath::new("raw/waiting")?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let cut = Cut {
        volume_id: v.volume,
        path: &waiting,
        principal_id: v.person,
        if_version: None,
        replace_head: false,
        lifetime: MAX_LIFETIME,
    };
    handles::cut(&mut tx, &cut).await?;
    assert_eq!(files::find(&mut tx, v.volume, &waiting).await?, None);
    tx.commit().await?;

    let all = v.list("", None, 100).await?;
    assert_eq!(
        paths(&all),
        ["raw/B", "raw/a%", "raw/a_1", "raw/b", "rawer", "é"]
    );
    assert!(!all.more);
    let first = v.list("raw/", None, 2).await?;
    assert_eq!(paths(&first), ["raw/B", "raw/a%"]);
    assert!(first.more);
    let rest = v.list("raw/", Some("raw/a%"), 2).await?;
    assert_eq!(paths(&rest), ["raw/a_1", "raw/b"]);
    assert!(!rest.more, "a full last page has no next");
    // A prefix is text, not a pattern.
    assert_eq!(paths(&v.list("raw/a%", None, 9).await?), ["raw/a%"]);
    assert_eq!(paths(&v.list("raw/a_", None, 9).await?), ["raw/a_1"]);
    Ok(())
}

/// A level as its files' paths, its folders and the next page's start.
fn shown(level: &Level) -> (Vec<&str>, Vec<&str>, Option<&str>) {
    (
        level.files.iter().map(|f| f.path.as_str()).collect(),
        level.folders.iter().map(String::as_str).collect(),
        level.next.as_deref(),
    )
}

#[tokio::test]
async fn a_level_shows_each_folder_once_among_its_files() -> TestResult {
    let v = volume().await?;
    for path in [
        "a",
        "a.csv",
        "a/1",
        "a/2",
        "a/b/3",
        "a0",
        "é/x",
        "z",
        "a/b/4",
        "only-deleted/f",
    ] {
        v.write(path, None).await?;
    }
    let gone = v.list("only-deleted/", None, 1).await?.files[0].version_token;
    v.delete("only-deleted/f", gone).await?;

    // Byte order: a, a.csv, a/, a0, z, é/. `a` (a file), `a/` (a folder) and `a0` (the path that sorts right after
    // the folder) are three entries.
    let all = v.level("", None, 100).await?;
    assert_eq!(
        shown(&all),
        (vec!["a", "a.csv", "a0", "z"], vec!["a/", "é/"], None)
    );
    assert_eq!(all.files[0].size, 3);
    let below = v.level("a/", None, 100).await?;
    assert_eq!(shown(&below), (vec!["a/1", "a/2"], vec!["a/b/"], None));
    // A prefix need not end at a `/`.
    let partial = v.level("a", None, 100).await?;
    assert_eq!(
        shown(&partial),
        (vec!["a", "a.csv", "a0"], vec!["a/"], None)
    );
    assert_eq!(
        shown(&v.level("no/", None, 9).await?),
        (vec![], vec![], None)
    );

    // Every page size walks the same entries, none twice, and a full last page has no next.
    for limit in 1..=6 {
        let (mut files, mut folders, mut after) = (Vec::new(), Vec::new(), None::<String>);
        for _ in 0..6_u16.div_ceil(limit) {
            let page = v.level("", after.as_deref(), limit).await?;
            assert!(page.files.len() + page.folders.len() <= usize::from(limit));
            files.extend(page.files);
            folders.extend(page.folders);
            after = page.next;
        }
        assert_eq!(after, None, "limit {limit}");
        assert_eq!(files, all.files, "limit {limit}");
        assert_eq!(folders, all.folders, "limit {limit}");
    }
    // A start before the prefix is the prefix.
    assert_eq!(v.level("a/", Some("a"), 100).await?, below);
    Ok(())
}

#[tokio::test]
async fn a_found_file_carries_its_token_and_writer() -> TestResult {
    let v = volume().await?;
    let one = v.write("a.csv", None).await?;
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    let file = files::find(&mut tx, v.volume, &FilePath::new("a.csv")?)
        .await?
        .ok_or("no file")?;
    assert_eq!(
        (
            file.file_id,
            file.version_token,
            file.size,
            file.modified_by
        ),
        (one.file_id, one.version_token, 3, Some(v.person))
    );
    let hidden = FilePath::new(".staging/x")?;
    assert_eq!(files::find(&mut tx, v.volume, &hidden).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_delete_needs_the_current_token_and_frees_the_path() -> TestResult {
    let v = volume().await?;
    let one = v.write("a.csv", None).await?;
    let two = v.write("a.csv", Some(one.version_token)).await?;
    assert!(matches!(
        refused(v.delete("a.csv", one.version_token).await),
        Some(HandleError::Changed)
    ));
    assert_eq!(paths(&v.list("", None, 9).await?), ["a.csv"], "kept");
    let gone = v.delete("a.csv", two.version_token).await?;
    assert_eq!((gone.file_id, gone.version_seq), (one.file_id, 3));
    assert_ne!(gone.version_token, two.version_token);
    assert!(v.list("", None, 9).await?.files.is_empty());
    assert!(matches!(
        refused(v.delete("a.csv", gone.version_token).await),
        Some(HandleError::Absent)
    ));
    // The path is free: the next write is another file.
    assert_ne!(v.write("a.csv", None).await?.file_id, one.file_id);
    Ok(())
}

#[tokio::test]
async fn a_delete_waits_for_the_worker_unless_nothing_reached_the_path() -> TestResult {
    let v = volume().await?;
    // The save's copy is on its way.
    let a = v.write("a", None).await?;
    v.delete("a", a.version_token).await?;
    assert_eq!(v.step(a.file_id).await?, ("pending".to_owned(), false));
    // The copy landed: the object at the path is the worker's to delete.
    let b = v.write("b", None).await?;
    v.exec(
        "UPDATE file_versions SET state = 'copied' WHERE file_id = $1",
        b.file_id,
    )
    .await?;
    v.exec(
        "UPDATE volume_files SET copied_etag = 'e' WHERE id = $1",
        b.file_id,
    )
    .await?;
    v.delete("b", b.version_token).await?;
    assert_eq!(v.step(b.file_id).await?, ("pending".to_owned(), false));
    // Nothing at the path and nothing pending.
    let c = v.write("c", None).await?;
    v.exec(
        "UPDATE file_versions SET state = 'in_versions' WHERE file_id = $1",
        c.file_id,
    )
    .await?;
    v.delete("c", c.version_token).await?;
    assert_eq!(v.step(c.file_id).await?, ("copied".to_owned(), true));
    Ok(())
}

#[tokio::test]
async fn a_hidden_or_dropped_volume_is_absent() -> TestResult {
    let v = volume().await?;
    let find = async || -> Result<bool, Box<dyn Error>> {
        let mut tx = v.db.store.workspace(v.org, v.ws).await?;
        Ok(files::volume_at(&mut tx, v.volume).await?.is_some())
    };
    assert!(find().await?);
    v.exec(
        "UPDATE objects SET name_key = '__system_logs' WHERE id = $1",
        v.volume,
    )
    .await?;
    assert!(!find().await?, "hidden");
    v.exec(
        "UPDATE objects SET name_key = 'raw' WHERE id = $1",
        v.volume,
    )
    .await?;
    assert!(find().await?);
    v.exec(
        "UPDATE schemas SET deleted_at = now(), purge_after = now() \
         WHERE id = (SELECT schema_id FROM objects WHERE id = $1)",
        v.volume,
    )
    .await?;
    assert!(!find().await?, "its schema is in the trash");
    Ok(())
}

#[tokio::test]
async fn a_list_under_a_prefix_reads_no_path_outside_it() -> TestResult {
    let v = volume().await?;
    let mut admin = v.db.connect_admin().await?;
    // Two files under the prefix and many after it.
    sqlx::query(
        "INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token, version_seq, \
                                   head_object, size) \
         SELECT $1, $2, gen_random_uuid(), $3, CASE WHEN n < 3 THEN 'a/' ELSE 'b/' END || n, \
                gen_random_uuid(), 1, 'k' || n, 1 \
         FROM generate_series(1, 3000) n",
    )
    .bind(v.org)
    .bind(v.ws)
    .bind(v.volume)
    .execute(&mut admin)
    .await?;
    sqlx::query("ANALYZE volume_files")
        .execute(&mut admin)
        .await?;
    assert_eq!(paths(&v.list("a/", None, 9).await?), ["a/1", "a/2"]);
    assert_eq!(paths(&v.list("a/", Some("a/1"), 9).await?), ["a/2"]);
    assert!(v.list("a/", Some("a/2"), 9).await?.files.is_empty());

    // The row-level policies stay in the plan: a bound the planner may not give the index under them shows here.
    let mut tx = v.db.store.workspace(v.org, v.ws).await?;
    // And in the plan for any values, which Postgres may keep for a statement that a connection runs often.
    sqlx::query("SET LOCAL plan_cache_mode = force_generic_plan")
        .execute(&mut *tx)
        .await?;
    let prepare = format!(
        "PREPARE page (uuid, text, bigint, text) AS {}",
        files::LIST_BELOW
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(prepare))
        .execute(&mut *tx)
        .await?;
    let explain = format!(
        "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF) EXECUTE page ('{}', 'a/', 10, 'a0')",
        v.volume
    );
    let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(explain))
        .fetch_all(&mut *tx)
        .await?;
    // A rollback keeps it, and the connection goes back to the pool.
    sqlx::raw_sql("DEALLOCATE page").execute(&mut *tx).await?;
    let plan = plan.join("\n");
    assert!(plan.contains("volume_files_list_idx"), "{plan}");
    assert!(plan.contains("$4"), "not the plan for any values: {plan}");
    assert!(!plan.contains("Rows Removed by Filter"), "{plan}");
    Ok(())
}
