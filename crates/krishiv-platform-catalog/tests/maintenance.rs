// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Table maintenance runs on a real Postgres: which tables the planner queues, and a run's life.

use std::error::Error;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_catalog::maintenance::expiry::LOOK_AGAIN;
use krishiv_platform_catalog::maintenance::planner::maintenance_work;
use krishiv_platform_catalog::maintenance::runs::{self, Kind, Outcome};
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const LEASE: SignedDuration = SignedDuration::from_mins(5);

struct World {
    db: Arc<TestDb>,
    org: Uuid,
    ws: Uuid,
    person: Uuid,
}

/// An organization with one workspace, one catalog `c` and one schema `s`.
async fn world() -> Result<World, Box<dyn Error>> {
    world_in(Arc::new(TestDb::new().await?)).await
}

/// The same in a database that may hold others.
async fn world_in(db: Arc<TestDb>) -> Result<World, Box<dyn Error>> {
    let (org, ws, person) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
        .bind(org)
        .bind(org.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(ws.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, 'Acme', 'acme', $3, 'local', 'active')",
    )
    .bind(org)
    .bind(ws)
    .bind(ws.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "WITH c AS (INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
                    VALUES ($1, $2, gen_random_uuid(), 'c', 'c', 'managed', $3, $3) RETURNING id) \
         INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         SELECT $1, $2, gen_random_uuid(), id, 's', 's', $3, $3 FROM c",
    )
    .bind(org)
    .bind(ws)
    .bind(person)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(World {
        db,
        org,
        ws,
        person,
    })
}

impl World {
    /// A managed Iceberg table with one commit, `days` old.
    async fn table(&self, name: &str, days: i32) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             SELECT $1, $2, $3, id, 'table', 'relation', $4, $4, $5, $5 FROM schemas",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(name)
        .bind(self.person)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
             VALUES ($1, $2, $3, 'iceberg', 's3://b/t', true, $4)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(self.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.commit(id, 1, days).await?;
        Ok(id)
    }

    async fn commit(&self, table: Uuid, seq: i64, days: i32) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO commit_log (org_id, workspace_id, table_id, seq, metadata_location, committed_by, at) \
             VALUES ($1, $2, $3, $4, 'm', $5, now() - make_interval(days => $6))",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(table)
        .bind(seq)
        .bind(self.person)
        .bind(days)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn plan(&self) -> TestResult {
        let work = maintenance_work(&self.db.store);
        self.step(work.first().ok_or("the work")?.as_ref()).await?;
        Ok(())
    }

    async fn step(&self, work: &dyn Work) -> Result<Step, Box<dyn Error>> {
        let mut tx = self.db.store.cross_organization().await?;
        let step = work.run(&mut tx, Timestamp::now()).await?;
        tx.commit().await?;
        Ok(step)
    }

    /// Runs `sql` with the table as `$1`.
    async fn exec(&self, sql: &'static str, table: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(sql).bind(table).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Makes every queued run due now.
    async fn due(&self) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query("UPDATE maintenance_runs SET not_before = now() WHERE state = 'queued'")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn runs(&self) -> Result<Vec<(Uuid, String, String)>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_as(
            "SELECT table_id, kind, state FROM maintenance_runs ORDER BY created_at, not_before",
        )
        .fetch_all(&mut *tx)
        .await?)
    }

    async fn claim(&self) -> Result<Option<runs::Claimed>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let claimed = runs::claim(&mut tx, Kind::Expiry, LEASE).await?;
        tx.commit().await?;
        Ok(claimed)
    }
}

fn row(table: Uuid, state: &str) -> (Uuid, String, String) {
    (table, "expiry".to_owned(), state.to_owned())
}

#[tokio::test]
async fn a_table_has_one_waiting_run_in_its_weekly_slot() -> TestResult {
    let w = world().await?;
    let table = w.table("t", 0).await?;
    w.plan().await?;
    w.plan().await?;
    assert_eq!(w.runs().await?, [row(table, "queued")]);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let in_the_week: bool = sqlx::query_scalar(
        "SELECT not_before >= created_at AND not_before <= created_at + interval '7 days 1 minute' FROM maintenance_runs",
    )
    .fetch_one(&mut *tx)
    .await?;
    assert!(in_the_week);
    Ok(())
}

#[tokio::test]
async fn a_table_is_queued_until_a_run_covers_its_newest_commit() -> TestResult {
    let w = world().await?;
    let table = w.table("t", 0).await?;
    let old = w.table("old", 30).await?;
    w.plan().await?;
    w.due().await?;
    while let Some(run) = w.claim().await? {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        assert!(runs::finish(&mut tx, &run, &Outcome::Succeeded(serde_json::Map::new())).await?);
        tx.commit().await?;
    }
    w.plan().await?;
    // The month-old commit is covered; today's is not yet older than the days a snapshot is kept.
    let queued: Vec<Uuid> = w
        .runs()
        .await?
        .into_iter()
        .filter(|r| r.2 == "queued")
        .map(|r| r.0)
        .collect();
    assert_eq!(queued, [table], "not {old}");
    Ok(())
}

#[tokio::test]
async fn a_run_that_asks_to_look_again_covers_nothing() -> TestResult {
    let w = world().await?;
    let table = w.table("old", 30).await?;
    for (look_again, state) in [(true, "queued"), (false, "skipped")] {
        w.plan().await?;
        w.due().await?;
        let run = w.claim().await?.ok_or("a run")?;
        let result = serde_json::json!({ LOOK_AGAIN: look_again });
        let outcome = Outcome::Skipped(result.as_object().cloned().unwrap_or_default());
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        assert!(runs::finish(&mut tx, &run, &outcome).await?);
        tx.commit().await?;
        w.plan().await?;
        assert_eq!(w.runs().await?.last(), Some(&row(table, state)));
    }
    Ok(())
}

#[tokio::test]
async fn the_planner_goes_by_the_settings_of_the_table_then_of_the_workspace() -> TestResult {
    let w = world().await?;
    let [kept, off, on] = [
        w.table("kept", 30).await?,
        w.table("off", 30).await?,
        w.table("on", 30).await?,
    ];
    let other = world_in(Arc::clone(&w.db)).await?;
    let theirs = other.table("theirs", 30).await?;
    let set = async |table: Option<Uuid>, enabled: Option<bool>, days: Option<i32>| -> TestResult {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        sqlx::query(
            "INSERT INTO maintenance_policies (org_id, workspace_id, id, object_id, object_kind, expiry_enabled, \
                                               expiry_keep_days, updated_at) \
             VALUES ($1, $2, gen_random_uuid(), $3, CASE WHEN $3 IS NOT NULL THEN 'table' END, $4, $5, \
                     now() - interval '1 day') \
             ON CONFLICT (org_id, workspace_id, object_id) DO UPDATE SET expiry_enabled = excluded.expiry_enabled, \
                 expiry_keep_days = excluded.expiry_keep_days, updated_at = now()",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(table)
        .bind(enabled)
        .bind(days)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    };
    let queued = async || -> Result<Vec<Uuid>, Box<dyn Error>> {
        w.plan().await?;
        let mut queued: Vec<Uuid> = (w.runs().await?.into_iter())
            .filter(|r| r.2 == "queued")
            .map(|r| r.0)
            .collect();
        queued.sort_unstable();
        Ok(queued)
    };
    let sorted = |mut ids: Vec<Uuid>| {
        ids.sort_unstable();
        ids
    };

    // The workspace turns expiry off; one table turns it on again, another keeps its snapshots for longer.
    set(None, Some(false), None).await?;
    set(Some(on), Some(true), None).await?;
    set(Some(kept), Some(true), Some(90)).await?;
    assert_eq!(queued().await?, sorted(vec![kept, on]), "not {off}");
    assert_eq!(
        other.runs().await?,
        [row(theirs, "queued")],
        "one workspace's settings are not another's"
    );

    w.due().await?;
    while let Some(run) = w.claim().await? {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        assert!(runs::finish(&mut tx, &run, &Outcome::Succeeded(serde_json::Map::new())).await?);
        tx.commit().await?;
    }
    // The month-old commit is covered by 7 days, not yet by 90.
    assert_eq!(queued().await?, [kept]);
    // Changed settings: the run from before them covers nothing.
    set(Some(on), Some(true), Some(3)).await?;
    assert_eq!(queued().await?, sorted(vec![kept, on]));

    // The other way round: the workspace turns expiry on, and a table's own `false` and days win over it.
    set(Some(on), Some(false), None).await?;
    set(Some(kept), None, Some(3)).await?;
    set(None, Some(true), Some(90)).await?;
    w.exec(
        "DELETE FROM maintenance_runs WHERE $1::uuid IS NOT NULL",
        on,
    )
    .await?;
    assert_eq!(queued().await?, sorted(vec![kept, off]));
    w.due().await?;
    while let Some(run) = w.claim().await? {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        assert!(runs::finish(&mut tx, &run, &Outcome::Succeeded(serde_json::Map::new())).await?);
        tx.commit().await?;
    }
    assert_eq!(
        queued().await?,
        [off],
        "covered by the table's 3 days, not by 90"
    );
    Ok(())
}

#[tokio::test]
async fn a_run_is_held_released_and_taken_back() -> TestResult {
    let w = world().await?;
    let table = w.table("t", 0).await?;
    w.plan().await?;
    assert_eq!(w.claim().await?, None, "not due before its slot");
    w.due().await?;
    let run = w.claim().await?.ok_or("a run")?;
    assert_eq!((run.table_id, run.released), (table, false));
    assert_eq!(w.claim().await?, None, "claimed once");

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    assert!(runs::renew(&mut tx, &run, LEASE).await?);
    assert!(runs::hold(&mut tx, &run).await?);
    assert!(!runs::renew(&mut tx, &run, LEASE).await?);
    assert!(!runs::finish(&mut tx, &run, &Outcome::Failed("X".to_owned())).await?);
    assert!(runs::release(&mut tx, run.id, w.person).await?);
    assert!(!runs::release(&mut tx, run.id, w.person).await?);
    tx.commit().await?;

    let run = w.claim().await?.ok_or("the released run")?;
    assert!(run.released);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query("UPDATE maintenance_runs SET lease_until = now() - interval '1 second'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    w.plan().await?;
    assert_eq!(w.runs().await?, [row(table, "queued")]);

    // The stale holder cannot touch the run another claim took.
    w.due().await?;
    let again = w.claim().await?.ok_or("the requeued run")?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    assert!(!runs::renew(&mut tx, &run, LEASE).await?);
    assert!(!runs::hold(&mut tx, &run).await?);
    assert!(!runs::finish(&mut tx, &run, &Outcome::Failed("X".to_owned())).await?);
    // A compaction of the same table waits for it.
    sqlx::query(
        "INSERT INTO maintenance_runs (org_id, workspace_id, id, table_id, kind, not_before) \
         VALUES ($1, $2, gen_random_uuid(), $3, 'compaction', now())",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(table)
    .execute(&mut *tx)
    .await?;
    assert_eq!(runs::claim(&mut tx, Kind::Compaction, LEASE).await?, None);
    assert!(runs::finish(&mut tx, &again, &Outcome::Skipped(serde_json::Map::new())).await?);
    assert!(
        runs::claim(&mut tx, Kind::Compaction, LEASE)
            .await?
            .is_some()
    );
    Ok(())
}

#[tokio::test]
async fn a_lapsed_run_with_a_successor_fails_and_a_deleting_workspace_gets_no_runs() -> TestResult {
    let w = world().await?;
    let table = w.table("t", 0).await?;
    w.plan().await?;
    w.due().await?;
    w.claim().await?.ok_or("a run")?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    sqlx::query(
        "INSERT INTO maintenance_runs (org_id, workspace_id, id, table_id, kind, not_before) \
         VALUES ($1, $2, gen_random_uuid(), $3, 'expiry', now())",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(table)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE maintenance_runs SET lease_until = now() - interval '1 second' WHERE state = 'running'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    w.plan().await?;
    assert_eq!(
        w.runs().await?.iter().filter(|r| r.2 == "failed").count(),
        1
    );

    let mut tx = w.db.store.organization(w.org).await?;
    sqlx::query("UPDATE workspaces SET state = 'deleting' WHERE org_id = $1")
        .bind(w.org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(w.claim().await?, None);
    w.table("late", 0).await?;
    w.plan().await?;
    assert_eq!(w.runs().await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_trashed_table_is_not_claimed_and_a_deleted_one_takes_its_runs_along() -> TestResult {
    let w = world().await?;
    let table = w.table("t", 0).await?;
    let stays = w.table("stays", 0).await?;
    w.plan().await?;
    w.exec(
        "DELETE FROM maintenance_runs WHERE table_id <> $1 AND state = 'queued'",
        table,
    )
    .await?;
    w.due().await?;
    w.exec(
        "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' \
         WHERE id = $1",
        table,
    )
    .await?;
    assert_eq!(w.claim().await?, None, "in the trash");
    w.plan().await?;
    let mut runs = w.runs().await?;
    runs.sort_unstable();
    let mut both = [row(table, "queued"), row(stays, "queued")];
    both.sort_unstable();
    assert_eq!(runs, both);

    w.exec("DELETE FROM tables WHERE object_id = $1", table)
        .await?;
    w.exec("DELETE FROM objects WHERE id = $1", table).await?;
    assert_eq!(w.runs().await?, [row(stays, "queued")]);
    Ok(())
}

#[tokio::test]
async fn ended_runs_go_after_90_days_but_not_the_one_that_covers_the_table() -> TestResult {
    let w = world().await?;
    let table = w.table("t", 300).await?;
    let failed = w.table("failed", 300).await?;
    // Three runs that did their work, a dry run after them, a failed one, and a failed one of last month.
    w.exec(
        "INSERT INTO maintenance_runs (org_id, workspace_id, id, table_id, kind, state, dry_run, not_before, finished_at) \
         SELECT org_id, workspace_id, gen_random_uuid(), id, 'expiry', v.state, v.dry, \
                now() - make_interval(days => v.days), now() - make_interval(days => v.days) \
         FROM objects, (VALUES ('succeeded', false, 200), ('skipped', false, 190), ('succeeded', false, 180), \
                               ('succeeded', true, 170), ('failed', false, 160), ('failed', false, 30)) \
              v (state, dry, days) \
         WHERE id = $1",
        table,
    )
    .await?;
    w.exec(
        "INSERT INTO maintenance_runs (org_id, workspace_id, id, table_id, kind, state, not_before, finished_at) \
         SELECT org_id, workspace_id, gen_random_uuid(), id, 'expiry', 'failed', now() - interval '91 days', \
                now() - interval '91 days' FROM objects WHERE id = $1",
        failed,
    )
    .await?;
    for _ in 0..2 {
        w.plan().await?;
        let mut runs = w.runs().await?;
        runs.sort_unstable();
        let mut left = [
            row(table, "failed"),
            row(table, "succeeded"),
            row(failed, "queued"),
        ];
        left.sort_unstable();
        assert_eq!(runs, left);
    }
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let newest: bool = sqlx::query_scalar(
        "SELECT not_before > now() - interval '185 days' AND NOT dry_run FROM maintenance_runs \
         WHERE state = 'succeeded'",
    )
    .fetch_one(&mut *tx)
    .await?;
    assert!(newest);
    Ok(())
}

#[tokio::test]
async fn a_step_takes_some_workspaces_and_the_next_one_goes_on_after_them() -> TestResult {
    let db = Arc::new(TestDb::new().await?);
    let mut worlds = Vec::new();
    for _ in 0..21 {
        let w = world_in(Arc::clone(&db)).await?;
        w.table("t", 0).await?;
        worlds.push(w);
    }
    worlds.sort_unstable_by_key(|w| w.org);
    let queued = async || -> Result<Vec<usize>, Box<dyn Error>> {
        let mut queued = Vec::new();
        for w in &worlds {
            queued.push(w.runs().await?.len());
        }
        Ok(queued)
    };
    let work = maintenance_work(&db.store);
    let work = work.first().ok_or("the work")?.as_ref();
    let w = worlds.first().ok_or("a world")?;
    assert_eq!(w.step(work).await?, Step::More);
    let mut expected = vec![1; 20];
    expected.push(0);
    assert_eq!(queued().await?, expected);
    assert_eq!(w.step(work).await?, Step::Done);
    assert_eq!(queued().await?, vec![1; 21]);
    // The next walk starts again at the first workspace.
    w.table("second", 0).await?;
    assert_eq!(w.step(work).await?, Step::Done);
    assert_eq!(w.runs().await?.len(), 2);
    Ok(())
}
