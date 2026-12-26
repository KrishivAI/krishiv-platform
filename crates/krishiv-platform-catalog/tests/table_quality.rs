// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The freshness and volume rules of tables on a real Postgres: commits go in through `quality::apply`, the pass looks
//! at a fixed time, and the events are read back.

use std::error::Error;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_catalog::iceberg::commit::stats::{CommitStats, Moved};
use krishiv_platform_catalog::quality::{self, Key, QualityPass};
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_testkit::TestDb;
use serde_json::{Value, json};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// A workspace with one table that has a commit every hour.
struct Bed {
    db: TestDb,
    key: Key,
    pass: QualityPass,
}

/// Hour `h` and minute `m` of the test's time.
fn at(h: i64, m: i64) -> Timestamp {
    Timestamp::UNIX_EPOCH + SignedDuration::from_hours(490_000 + h) + SignedDuration::from_mins(m)
}

/// A commit that leaves `total` rows and added `added`.
fn stats(operation: &str, total: i64, added: i64) -> CommitStats {
    CommitStats {
        snapshot_id: 1,
        moved: None,
        format_version: 3,
        operation: Some(operation.to_owned()),
        total_records: Some(total),
        added_records: Some(added),
        deleted_records: None,
        total_position_deletes: Some(0),
        total_equality_deletes: Some(0),
        total_bytes: None,
        total_data_files: None,
        total_delete_files: None,
        inconsistent: false,
    }
}

impl Bed {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, workspace, table) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(workspace.to_string())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
             VALUES ($1, $2, 'Acme', 'acme', $3, 'local', 'active')",
        )
        .bind(org)
        .bind(workspace)
        .bind(workspace.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = db.store.workspace(org, workspace).await?;
        sqlx::query(
            "WITH c AS (INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
                        VALUES ($1, $2, gen_random_uuid(), 'c', 'c', 'managed', $3, $3) RETURNING id), \
                  s AS (INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
                        SELECT $1, $2, gen_random_uuid(), id, 's', 's', $3, $3 FROM c RETURNING id) \
             INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             SELECT $1, $2, $3, id, 'table', 'relation', 't', 't', $3, $3 FROM s",
        )
        .bind(org)
        .bind(workspace)
        .bind(table)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let pass = QualityPass::new(db.store.clone());
        let key = Key {
            org,
            workspace,
            table,
        };
        Ok(Self { db, key, pass })
    }

    async fn commit(&self, stats: &CommitStats, at: Timestamp) -> TestResult {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org, self.key.workspace)
            .await?;
        quality::apply(&mut tx, self.key, stats, Some(at)).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Six loads at the hours 0 to 5, 100 rows each.
    async fn six_loads(&self) -> TestResult {
        for h in 0..6 {
            self.commit(&stats("append", 100 * (h + 1), 100), at(h, 0))
                .await?;
        }
        Ok(())
    }

    /// The pass as the job runner drives it.
    async fn pass(&self, now: Timestamp) -> TestResult {
        self.pass.begin();
        loop {
            let mut tx = self.db.store.cross_organization().await?;
            let step = self.pass.run(&mut tx, now).await?;
            tx.commit().await?;
            if step == Step::Done {
                return Ok(());
            }
        }
    }

    /// A statement on the table, as the app role: `$1` organization, `$2` workspace, `$3` table.
    async fn run(&self, sql: &'static str) -> TestResult {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org, self.key.workspace)
            .await?;
        sqlx::query(sql)
            .bind(self.key.org)
            .bind(self.key.workspace)
            .bind(self.key.table)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The events, oldest first: kind, is open, figures.
    async fn events(&self) -> Result<Vec<(String, bool, Value)>, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org, self.key.workspace)
            .await?;
        let rows = sqlx::query_as(
            "SELECT kind, resolved_at IS NULL, figures FROM alert_events WHERE rule_id = $1 ORDER BY id",
        )
        .bind(self.key.table.to_string())
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// Kind and is open.
    async fn kinds(&self) -> Result<Vec<(String, bool)>, Box<dyn Error>> {
        let events = self.events().await?;
        Ok(events
            .into_iter()
            .map(|(kind, open, _)| (kind, open))
            .collect())
    }

    /// The rows of the table in `table_quality_state` with a time to look at, all of its state rows, its loads.
    async fn left(&self) -> Result<(i64, i64, i64), Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org, self.key.workspace)
            .await?;
        let left = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE late_after_at IS NOT NULL OR load_closes_at IS NOT NULL), count(*), \
                    (SELECT count(*) FROM table_loads WHERE table_id = $1) \
             FROM table_quality_state WHERE table_id = $1",
        )
        .bind(self.key.table)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(left)
    }
}

fn event(kind: &str, open: bool) -> (String, bool) {
    (kind.to_owned(), open)
}

#[tokio::test]
async fn a_late_table_gets_one_event_and_the_next_commit_ends_it() -> TestResult {
    let bed = Bed::new().await?;
    bed.six_loads().await?;
    bed.pass(at(7, 59)).await?;
    assert_eq!(bed.kinds().await?, []);
    bed.pass(at(8, 0)).await?;
    assert_eq!(bed.left().await?.0, 0, "a late table is looked at once");
    bed.pass(at(9, 0)).await?;
    let events = bed.events().await?;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!((events[0].0.as_str(), events[0].1), ("table_late", true));
    assert_eq!(
        events[0].2,
        json!({
            "last_commit_at": at(5, 0).to_string(),
            "median_interval_seconds": 3600,
            "late_after_seconds": 10_800,
        })
    );
    bed.commit(&stats("append", 700, 100), at(10, 0)).await?;
    assert_eq!(bed.kinds().await?, [event("table_late", false)]);
    Ok(())
}

#[tokio::test]
async fn a_weekly_load_is_late_after_three_weeks_and_not_before() -> TestResult {
    const WEEK: i64 = 7 * 24;
    let bed = Bed::new().await?;
    for w in 0..6 {
        bed.commit(&stats("append", 100 * (w + 1), 100), at(WEEK * w, 0))
            .await?;
    }
    // The last load is of week 5: the day after it, a missed week, and a minute short of day 21.
    for quiet in [
        at(WEEK * 5 + 24, 0),
        at(WEEK * 6 + 24, 0),
        at(WEEK * 8 - 1, 59),
    ] {
        bed.pass(quiet).await?;
        assert_eq!(bed.kinds().await?, [], "at {quiet}");
    }
    bed.pass(at(WEEK * 8, 0)).await?;
    assert_eq!(bed.kinds().await?, [event("table_late", true)]);
    Ok(())
}

#[tokio::test]
async fn no_rule_speaks_before_there_are_five_earlier_loads() -> TestResult {
    let bed = Bed::new().await?;
    for h in 0..5 {
        bed.commit(&stats("append", 100 * (h + 1), 100), at(h, 0))
            .await?;
    }
    assert_eq!(bed.left().await?, (0, 1, 5));
    bed.pass(at(100, 0)).await?;
    assert_eq!(bed.kinds().await?, []);
    Ok(())
}

#[tokio::test]
async fn commits_of_a_stream_are_one_load_and_silence_after_them_is_late() -> TestResult {
    let bed = Bed::new().await?;
    // Every minute for six hours: a load ends an hour after it began, and the last one is as full as the others.
    for m in 0..360 {
        bed.commit(&stats("append", m + 1, 1), at(0, m)).await?;
    }
    assert_eq!(bed.left().await?, (1, 1, 6));
    bed.pass(at(8, 58)).await?;
    assert_eq!(bed.kinds().await?, []);
    bed.pass(at(8, 59)).await?;
    assert_eq!(bed.kinds().await?, [event("table_late", true)]);
    Ok(())
}

#[tokio::test]
async fn a_volume_drop_is_judged_when_its_load_ends_and_a_full_one_ends_it() -> TestResult {
    let bed = Bed::new().await?;
    bed.six_loads().await?;
    // Emptied and filled with 1 %, in one load.
    bed.commit(&stats("delete", 0, 0), at(6, 0)).await?;
    bed.commit(&stats("append", 6, 6), at(6, 1)).await?;
    bed.pass(at(6, 30)).await?;
    assert_eq!(bed.kinds().await?, [], "the load has not ended");
    bed.pass(at(6, 31)).await?;
    let events = bed.events().await?;
    let drop = events
        .iter()
        .find(|e| e.0 == "table_volume_drop")
        .ok_or("no volume drop")?;
    assert!(drop.1);
    assert_eq!(
        drop.2,
        json!({ "operations": ["delete", "append"], "rows_before": 600, "rows_after": 6 })
    );
    bed.commit(&stats("overwrite", 600, 600), at(7, 0)).await?;
    bed.pass(at(7, 30)).await?;
    assert!(
        bed.kinds()
            .await?
            .contains(&event("table_volume_drop", false))
    );
    Ok(())
}

#[tokio::test]
async fn a_small_load_is_compared_with_the_loads_before_it() -> TestResult {
    let bed = Bed::new().await?;
    bed.six_loads().await?;
    bed.commit(&stats("append", 609, 9), at(6, 0)).await?;
    bed.pass(at(6, 30)).await?;
    let events = bed.events().await?;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].0, "table_small_load");
    assert_eq!(
        events[0].2,
        json!({ "appended_rows": 9, "median_appended_rows": 100 })
    );
    bed.commit(&stats("append", 709, 100), at(7, 0)).await?;
    bed.pass(at(7, 30)).await?;
    assert_eq!(bed.kinds().await?, [event("table_small_load", false)]);
    Ok(())
}

#[tokio::test]
async fn a_delete_a_compaction_and_a_rollback_are_quiet() -> TestResult {
    let bed = Bed::new().await?;
    bed.six_loads().await?;
    bed.commit(&stats("delete", 6, 0), at(6, 0)).await?;
    bed.commit(&stats("append", 106, 100), at(7, 0)).await?;
    bed.commit(&stats("replace", 106, 106), at(7, 10)).await?;
    let loads = bed.left().await?.2;
    let back = CommitStats {
        moved: Some(Moved::Rollback),
        ..stats("append", 600, 100)
    };
    bed.commit(&back, at(7, 20)).await?;
    assert_eq!(bed.left().await?.2, loads);
    // Less than half of the 600 that the rollback brought back.
    bed.commit(&stats("append", 700, 100), at(8, 0)).await?;
    bed.pass(at(8, 30)).await?;
    assert_eq!(bed.kinds().await?, []);
    Ok(())
}

#[tokio::test]
async fn the_trash_ends_a_tables_events_and_its_delete_takes_them() -> TestResult {
    let bed = Bed::new().await?;
    bed.six_loads().await?;
    bed.pass(at(8, 0)).await?;
    assert_eq!(bed.kinds().await?, [event("table_late", true)]);
    bed.commit(&stats("append", 700, 100), at(9, 0)).await?;
    bed.pass(at(20, 0)).await?;
    assert_eq!(
        bed.kinds().await?,
        [event("table_late", false), event("table_late", true)]
    );
    bed.commit(&stats("append", 800, 100), at(21, 0)).await?;
    assert_eq!(bed.left().await?.0, 1);
    bed.pass(at(40, 0)).await?;

    bed.run(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .await?;
    let kinds = bed.kinds().await?;
    assert!(
        kinds.len() == 3 && kinds.iter().all(|(_, open)| !open),
        "{kinds:?}"
    );
    assert_eq!(bed.left().await?.0, 0);

    bed.run("DELETE FROM objects WHERE org_id = $1 AND workspace_id = $2 AND id = $3")
        .await?;
    assert_eq!(bed.kinds().await?, []);
    assert_eq!(bed.left().await?, (0, 0, 0));
    Ok(())
}

#[tokio::test]
async fn a_closed_event_goes_after_thirty_days_and_an_open_one_stays() -> TestResult {
    let bed = Bed::new().await?;
    bed.six_loads().await?;
    bed.pass(at(8, 0)).await?;
    bed.commit(&stats("append", 700, 100), at(9, 0)).await?;
    bed.pass(at(20, 0)).await?;
    bed.pass(at(9 + 30 * 24 - 1, 0)).await?;
    assert_eq!(bed.kinds().await?.len(), 2);
    bed.pass(at(9 + 30 * 24 + 1, 0)).await?;
    assert_eq!(bed.kinds().await?, [event("table_late", true)]);
    Ok(())
}

#[tokio::test]
async fn the_pass_waits_for_a_commit_and_sees_what_it_did() -> TestResult {
    let bed = Bed::new().await?;
    bed.six_loads().await?;
    // The table is late at hour 8, and a commit of ten minutes before is not through yet.
    let mut tx = bed
        .db
        .store
        .workspace(bed.key.org, bed.key.workspace)
        .await?;
    quality::apply(
        &mut tx,
        bed.key,
        &stats("append", 700, 100),
        Some(at(7, 50)),
    )
    .await?;
    let pass = QualityPass::new(bed.db.store.clone());
    let key = bed.key;
    let look = tokio::spawn(async move { pass.look(key, at(8, 0)).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!look.is_finished(), "the pass did not wait for the commit");
    tx.commit().await?;
    look.await??;
    assert_eq!(bed.kinds().await?, []);
    assert_eq!(bed.left().await?, (1, 1, 7), "the commit's times stay");
    Ok(())
}

#[tokio::test]
async fn after_an_unmute_or_an_undrop_the_next_commit_starts_the_rules_again() -> TestResult {
    let bed = Bed::new().await?;
    bed.six_loads().await?;
    bed.run(
        "UPDATE table_quality_state SET muted_at = now(), late_after_at = NULL, load_closes_at = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND table_id = $3",
    )
    .await?;
    bed.commit(&stats("append", 700, 100), at(6, 0)).await?;
    assert_eq!(
        bed.left().await?,
        (0, 1, 7),
        "a muted table keeps its loads"
    );
    bed.run(
        "UPDATE table_quality_state SET muted_at = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND table_id = $3",
    )
    .await?;
    bed.pass(at(20, 0)).await?;
    assert_eq!(bed.kinds().await?, []);
    bed.commit(&stats("append", 800, 100), at(21, 0)).await?;
    assert_eq!(bed.left().await?.0, 1);

    bed.run(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .await?;
    bed.run(
        "UPDATE objects SET deleted_at = NULL, purge_after = NULL WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
    )
    .await?;
    bed.pass(at(40, 0)).await?;
    assert_eq!(bed.kinds().await?, []);
    bed.commit(&stats("append", 900, 100), at(41, 0)).await?;
    bed.pass(at(60, 0)).await?;
    assert_eq!(bed.kinds().await?, [event("table_late", true)]);
    Ok(())
}

#[tokio::test]
async fn a_commit_older_than_a_load_that_the_pass_closed_is_a_load_of_its_own() -> TestResult {
    let bed = Bed::new().await?;
    bed.six_loads().await?;
    bed.pass(at(5, 30)).await?;
    // It began before the last commit of that load, and is through only now.
    bed.commit(&stats("append", 700, 100), at(4, 59)).await?;
    assert_eq!(bed.left().await?, (1, 1, 7));
    Ok(())
}
