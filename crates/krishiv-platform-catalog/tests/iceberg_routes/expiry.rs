// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The snapshot expiry: what its commit leaves, what makes it wait, and the same rules for a caller's commit.

use krishiv_platform_catalog::maintenance::expiry::SnapshotExpiry;
use krishiv_platform_catalog::maintenance::planner::maintenance_work;

use super::*;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const OTHER: &str = "s3://b/other.json";

/// The runs of the workspace: `(state, result, error_class)`.
type Run = (String, Option<Value>, Option<String>);

impl Table {
    /// Gives the metadata stored at `place` snapshots 1 to 4 in one line, 40, 30, 20 and 1 days old, with these
    /// summaries' keys, and `main` on the last.
    fn aged(&self, place: &str, keys: [&str; 4], tag: Option<i64>) -> TestResult {
        let now = Timestamp::now().as_millisecond();
        let mut files = self.memory.files.lock().map_err(|e| e.to_string())?;
        let file = files.get(&self.base).ok_or("no base")?;
        let mut metadata: Value = serde_json::from_slice(file)?;
        let mut snapshots = Vec::new();
        let mut log = Vec::new();
        for ((id, days), key) in (1_i64..).zip([40, 30, 20, 1]).zip(keys) {
            let at = now - days * DAY_MS;
            snapshots.push(json!({
                "snapshot-id": id, "parent-snapshot-id": (id > 1).then_some(id - 1), "sequence-number": id,
                "timestamp-ms": at, "schema-id": 0,
                "manifest-list": format!("{}/metadata/l{id}.avro", self.location),
                "summary": {"operation": "append", "krishiv.idempotency-key": key}}));
            log.push(json!({"snapshot-id": id, "timestamp-ms": at}));
        }
        metadata["snapshots"] = json!(snapshots);
        metadata["snapshot-log"] = json!(log);
        metadata["last-sequence-number"] = json!(4);
        metadata["current-snapshot-id"] = json!(4);
        metadata["refs"] = json!({"main": {"snapshot-id": 4, "type": "branch"}});
        if let Some(id) = tag {
            metadata["refs"]["v1"] = json!({"snapshot-id": id, "type": "tag"});
        }
        files.insert(place.to_owned(), serde_json::to_vec(&metadata)?);
        Ok(())
    }

    /// Queues a run that is due.
    async fn queue(&self) -> TestResult {
        self.exec(
            "INSERT INTO maintenance_runs (org_id, workspace_id, id, table_id, kind, not_before) \
             SELECT org_id, workspace_id, gen_random_uuid(), object_id, 'expiry', now() FROM tables",
        )
        .await
    }

    async fn expire(&self) -> Result<usize, Box<dyn Error>> {
        self.clean(&SnapshotExpiry::new(self.work_state())).await
    }

    async fn runs(&self) -> Result<Vec<Run>, Box<dyn Error>> {
        let mut tx = self.w.db.store.workspace(self.w.org, self.w.ws).await?;
        Ok(sqlx::query_as(
            "SELECT state, result, error_class FROM maintenance_runs ORDER BY created_at",
        )
        .fetch_all(&mut *tx)
        .await?)
    }

    async fn kept(&self) -> Result<Vec<i64>, Box<dyn Error>> {
        let stored = self.stored().await?;
        let list = stored["snapshots"].as_array().ok_or("no snapshots")?;
        Ok(list
            .iter()
            .filter_map(|s| s["snapshot-id"].as_i64())
            .collect())
    }

    /// The one run ended `skipped`, to look again or not, and nothing was committed.
    async fn waited(&self, look_again: bool) -> TestResult {
        let runs = self.runs().await?;
        let [(state, Some(result), None)] = runs.as_slice() else {
            return Err(format!("{runs:?}").into());
        };
        assert_eq!(state, "skipped", "{result}");
        assert_eq!(result["look_again"], json!(look_again), "{result}");
        self.unchanged(&[]).await
    }
}

const PLAIN: [&str; 4] = ["a", "b", "c", "d"];

#[tokio::test]
async fn old_snapshots_go_in_one_commit_of_the_platform_and_no_file_does() -> TestResult {
    let t = Table::new().await?;
    t.aged(&t.base, PLAIN, None)?;
    t.memory
        .files
        .lock()
        .map_err(|e| e.to_string())?
        .insert(format!("{}/metadata/l1.avro", t.location), vec![1]);
    t.queue().await?;
    let work = SnapshotExpiry::new(t.work_state());
    assert_eq!(work.name(), "catalog.snapshot_expiry");
    assert_eq!(work.period(), SignedDuration::from_mins(1));
    assert_eq!(t.expire().await?, 1);

    // The default of 7 days: 4 is younger, and 3 was current when the period began.
    assert_eq!(t.kept().await?, [3, 4]);
    let stored = t.stored().await?;
    assert_eq!(stored["current-snapshot-id"], json!(4));
    assert_eq!(stored["x-kept"], json!(true));
    let runs = t.runs().await?;
    assert_eq!(
        runs,
        [(
            "succeeded".to_owned(),
            Some(json!({"removed": 2, "kept": 2, "look_again": false})),
            None
        )]
    );
    let files = t.memory.files.lock().map_err(|e| e.to_string())?.clone();
    assert!(files.contains_key(&t.base));
    assert!(files.contains_key(&format!("{}/metadata/l1.avro", t.location)));
    let mut tx = t.w.db.store.workspace(t.w.org, t.w.ws).await?;
    let log: Vec<(Option<Uuid>, Option<String>)> =
        sqlx::query_as("SELECT committed_by, committed_by_work FROM commit_log")
            .fetch_all(&mut *tx)
            .await?;
    assert_eq!(log, [(None, Some("catalog.snapshot_expiry".to_owned()))]);
    tx.rollback().await?;

    // A run whose `platformd` stopped after its commit is taken up again, and finds nothing to do.
    t.exec(
        "UPDATE maintenance_runs SET state = 'running', finished_at = NULL, result = NULL, \
             claim_id = gen_random_uuid(), lease_until = now() - interval '1 second'",
    )
    .await?;
    assert_eq!(t.expire().await?, 1);
    assert_eq!(t.runs().await?[0].0, "running");
    for work in maintenance_work(&t.w.db.store) {
        t.clean(work.as_ref()).await?;
    }
    assert_eq!(t.expire().await?, 1);
    let runs = t.runs().await?;
    assert_eq!(runs[0].0, "skipped", "{runs:?}");
    assert_eq!(t.rows().await?.2, 1);
    Ok(())
}

#[tokio::test]
async fn a_commit_that_comes_first_makes_a_new_plan() -> TestResult {
    let mut t = Table::new().await?;
    t.aged(&t.base, PLAIN, None)?;
    // While the run writes its file, a tag on snapshot 1 is committed.
    t.aged(OTHER, PLAIN, Some(1))?;
    t.memory.race = Some((t.w.db.store.clone(), t.w.org, t.w.ws));
    t.queue().await?;
    assert_eq!(t.expire().await?, 1);
    assert_eq!(t.kept().await?, [1, 3, 4]);
    let stored = t.stored().await?;
    assert_eq!(stored["refs"]["v1"]["snapshot-id"], json!(1));
    let runs = t.runs().await?;
    assert_eq!(runs[0].0, "succeeded", "{runs:?}");
    Ok(())
}

#[tokio::test]
async fn a_freeze_and_the_settings_hold_the_expiry() -> TestResult {
    let mut t = Table::new().await?;
    t.aged(&t.base, PLAIN, None)?;
    t.memory.flags.workspace_frozen = Some(FreezeReason::Offboarding);
    t.queue().await?;
    t.expire().await?;
    t.waited(true).await?;

    t.memory.flags.workspace_frozen = None;
    t.exec("DELETE FROM maintenance_runs").await?;
    t.exec(
        "INSERT INTO maintenance_policies (org_id, workspace_id, id, expiry_enabled, expiry_keep_days) \
         SELECT org_id, workspace_id, gen_random_uuid(), false, 35 FROM tables",
    )
    .await?;
    t.queue().await?;
    t.expire().await?;
    t.waited(false).await?;

    // The table's own word wins over its workspace's, and the days it does not name are the workspace's.
    t.exec(
        "INSERT INTO maintenance_policies (org_id, workspace_id, id, object_id, object_kind, expiry_enabled) \
         SELECT org_id, workspace_id, gen_random_uuid(), object_id, 'table', true FROM tables",
    )
    .await?;
    t.queue().await?;
    t.expire().await?;
    // 1 was current 35 days ago, so nothing goes yet.
    t.unchanged(&[]).await?;
    t.exec("UPDATE maintenance_policies SET expiry_keep_days = 25 WHERE object_id IS NULL")
        .await?;
    t.queue().await?;
    t.expire().await?;
    assert_eq!(t.kept().await?, [2, 3, 4]);
    Ok(())
}

#[tokio::test]
async fn a_dry_run_says_what_would_go_and_a_dropped_tables_run_waits() -> TestResult {
    let t = Table::new().await?;
    t.aged(&t.base, PLAIN, None)?;
    t.queue().await?;
    t.exec("UPDATE maintenance_runs SET dry_run = true").await?;
    t.exec("UPDATE objects SET deleted_at = now(), purge_after = now() + interval '1 day'")
        .await?;
    t.expire().await?;
    assert_eq!(t.runs().await?[0].0, "queued");
    t.exec("UPDATE objects SET deleted_at = NULL, purge_after = NULL")
        .await?;
    t.expire().await?;
    let runs = t.runs().await?;
    assert_eq!(runs[0].0, "succeeded", "{runs:?}");
    assert_eq!(runs[0].1.as_ref().ok_or("a result")?["removed"], json!(2));
    t.unchanged(&[]).await
}

#[tokio::test]
async fn a_branch_keeps_its_base_also_while_it_is_discarded() -> TestResult {
    for live in [true, false] {
        let t = Table::new().await?;
        t.aged(&t.base, PLAIN, None)?;
        t.branch("dev", live).await?;
        t.exec("UPDATE branch_tables SET base_resolved = true, base_snapshot_id = 1")
            .await?;
        t.queue().await?;
        t.expire().await?;
        assert_eq!(t.kept().await?, [1, 3, 4], "live: {live}");
        let runs = t.runs().await?;
        assert_eq!(
            runs[0].1,
            Some(json!({"removed": 1, "kept": 3, "look_again": true}))
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_view_in_the_workspace_holds_every_snapshot_for_every_writer() -> TestResult {
    let t = Table::new().await?;
    t.aged(&t.base, PLAIN, None)?;
    t.exec(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                              created_by) \
         SELECT org_id, workspace_id, gen_random_uuid(), schema_id, 'materialized_view', 'relation', 'mv', 'mv', \
                owner_id, created_by FROM objects",
    )
    .await?;
    t.queue().await?;
    t.expire().await?;
    t.waited(true).await?;
    let (status, body, _) = t.expire_head().await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["krishiv_error_class"],
        json!("KRISHIV_SNAPSHOT_PINNED_BY_VIEW")
    );
    Ok(())
}

#[tokio::test]
async fn a_paused_stream_keeps_its_place_from_a_caller_and_from_the_expiry() -> TestResult {
    let t = Table::new().await?;
    t.aged(&t.base, ["ingest/v1/s/1", "b", "c", "d"], None)?;
    t.queue().await?;
    t.expire().await?;
    t.waited(false).await?;
    let (status, body, _) = t.expire_head().await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["krishiv_error_class"],
        json!("KRISHIV_SNAPSHOT_PINNED_BY_STREAM")
    );
    // The key of one statement holds nothing.
    t.aged(&t.base, PLAIN, None)?;
    assert_eq!(t.expire_head().await?.0, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn a_table_that_fails_keeps_no_other_and_one_without_a_run_is_left_alone() -> TestResult {
    let t = Table::new().await?;
    t.aged(&t.base, PLAIN, None)?;
    t.w.table("n", "broken").await?;
    t.w.table("n", "idle").await?;
    // `broken` points at no file; only `idle` gets no run.
    t.exec(
        "UPDATE tables SET metadata_location = location || '/none.json' FROM objects o \
            WHERE o.id = tables.object_id AND o.name <> 't'",
    )
    .await?;
    t.exec(
        "INSERT INTO maintenance_runs (org_id, workspace_id, id, table_id, kind, not_before) \
         SELECT org_id, workspace_id, gen_random_uuid(), id, 'expiry', \
                now() - CASE name WHEN 'broken' THEN interval '1 hour' ELSE interval '0' END \
         FROM objects WHERE kind = 'table' AND name <> 'idle'",
    )
    .await?;
    // A budget of nothing: one run a step.
    let work = SnapshotExpiry::new(t.work_state()).with_budget(Duration::ZERO);
    assert_eq!(t.clean(&work).await?, 3);
    let mut tx = t.w.db.store.workspace(t.w.org, t.w.ws).await?;
    let runs: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT o.name, r.state, r.error_class FROM maintenance_runs r JOIN objects o ON o.id = r.table_id \
         ORDER BY o.name",
    )
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(runs.len(), 2);
    assert_eq!(
        (runs[0].0.as_str(), runs[0].1.as_str()),
        ("broken", "failed")
    );
    assert!(runs[0].2.is_some(), "{runs:?}");
    assert_eq!((runs[1].0.as_str(), runs[1].1.as_str()), ("t", "succeeded"));
    let commits: Vec<String> =
        sqlx::query_scalar("SELECT o.name FROM commit_log c JOIN objects o ON o.id = c.table_id")
            .fetch_all(&mut *tx)
            .await?;
    assert_eq!(commits, ["t"]);
    Ok(())
}

/// Another workspace's view holds nothing here, and its table stays as it is.
#[tokio::test]
async fn another_workspace_neither_holds_the_expiry_nor_is_touched_by_it() -> TestResult {
    let t = Table::new().await?;
    t.aged(&t.base, PLAIN, None)?;
    t.aged(OTHER, PLAIN, None)?;
    let other = Uuid::new_v4();
    let mut tx = t.w.db.store.organization(t.w.org).await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(other.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, 'Other', 'other', $3, 'local', 'active')",
    )
    .bind(t.w.org)
    .bind(other)
    .bind(other.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = t.w.db.store.workspace(t.w.org, other).await?;
    for (sql, id) in [
        (
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
             VALUES ($1, $2, $3, 'w', 'w', 'managed', 'workspace', $2, $2)",
            Uuid::new_v4(),
        ),
        (
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             SELECT $1, $2, $3, id, 's', 's', $2, $2 FROM catalogs",
            Uuid::new_v4(),
        ),
        (
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             SELECT $1, $2, $3, id, 'materialized_view', 'relation', 'mv', 'mv', $2, $2 FROM schemas",
            Uuid::new_v4(),
        ),
        (
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             SELECT $1, $2, $3, id, 'table', 'relation', 't', 't', $2, $2 FROM schemas",
            Uuid::new_v4(),
        ),
    ] {
        sqlx::query(sql)
            .bind(t.w.org)
            .bind(other)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "INSERT INTO tables (org_id, workspace_id, object_id, format, location, metadata_location, \
                             metadata_version, managed, created_by) \
         SELECT org_id, workspace_id, id, 'iceberg', 's3://b/t', $1, 1, true, owner_id \
         FROM objects WHERE kind = 'table'",
    )
    .bind(OTHER)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    t.queue().await?;
    assert_eq!(t.expire().await?, 1);
    assert_eq!(t.kept().await?, [3, 4]);
    let mut tx = t.w.db.store.workspace(t.w.org, other).await?;
    let after: (String, i64) =
        sqlx::query_as("SELECT metadata_location, (SELECT count(*) FROM commit_log) FROM tables")
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(after, (OTHER.to_owned(), 0));
    Ok(())
}
