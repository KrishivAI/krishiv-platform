// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Table maintenance runs on a real Postgres: which tables the planner queues, and a run's life.

use std::error::Error;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_catalog::maintenance::planner::maintenance_work;
use krishiv_platform_catalog::maintenance::runs::{self, Kind, Outcome};
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const LEASE: SignedDuration = SignedDuration::from_mins(5);

struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    person: Uuid,
}

/// An organization with one workspace, one catalog `c` and one schema `s`.
async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws, person) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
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
        let work = work.first().ok_or("the work")?;
        let mut tx = self.db.store.cross_organization().await?;
        work.run(&mut tx, Timestamp::now()).await?;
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
async fn the_planner_goes_by_the_settings_of_the_table_then_of_the_workspace() -> TestResult {
    let w = world().await?;
    let [kept, off, on] = [
        w.table("kept", 30).await?,
        w.table("off", 30).await?,
        w.table("on", 30).await?,
    ];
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
