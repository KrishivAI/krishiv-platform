// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's limit on vCPUs running at once (`org_quotas`), against a migrated Postgres: no row is no
//! limit, every workspace's computes count, a refusal writes nothing, and two starts cannot both take the last
//! place.

use std::error::Error;
use std::time::{Duration, Instant};

use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::quota::{Over, Uncounted};
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_computes::start::{
    AskError, Asked, AskedStart, Outside, ask_resize, ask_start, ask_stop,
};
use krishiv_platform_testkit::TestDb;
use sqlx::{Connection, Executor};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The hang guard of a wait on the database.
const HANG: Duration = Duration::from_secs(60);

const CLEAR: Outside = Outside {
    plan: false,
    spending_cap: false,
    quota: false,
    org_certificate_issued: true,
    in_operations_workspace: false,
};

async fn organization(db: &TestDb) -> Result<Uuid, Box<dyn Error>> {
    let org = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(org)
}

async fn limit(db: &TestDb, org: Uuid, vcpus: i64) -> TestResult {
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO org_quotas (org_id, id, quota, limit_value, unit) \
         VALUES ($1, $2, 'compute_vcpus', $3, 'vcpus') \
         ON CONFLICT (org_id, quota, holder_kind, holder_id) DO UPDATE SET limit_value = $3",
    )
    .bind(org)
    .bind(Uuid::new_v4())
    .bind(vcpus)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// A stopped compute of `size` in a workspace of its own.
async fn compute(db: &TestDb, org: Uuid, size: &str) -> Result<ComputeKey, Box<dyn Error>> {
    let (ws, id) = (Uuid::new_v4(), Uuid::new_v4());
    let label = ws.simple().to_string();
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, $3, $3, $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', $4, 'sql', 'local', '4.1', $5, $5)",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .bind(size)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO compute_claims (org_id, workspace_id, compute_id, due_at) \
         VALUES ($1, $2, $3, now() + interval '1 hour')",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(ComputeKey {
        org_id: org,
        workspace_id: ws,
        compute_id: id,
    })
}

async fn start(db: &TestDb, key: ComputeKey) -> Result<Asked, AskError> {
    ask_start(
        &db.store,
        &key,
        AskedStart::Start,
        &CLEAR,
        &Admission::default(),
    )
    .await
}

/// The refusal at the limit, `None` for a start that was taken; any other error fails the test.
fn over(result: Result<Asked, AskError>) -> Result<Option<Over>, AskError> {
    match result {
        Err(AskError::Quota(over)) => Ok(Some(over)),
        Err(other) => Err(other),
        Ok(_) => Ok(None),
    }
}

async fn desired(db: &TestDb, key: ComputeKey) -> Result<(String, i64), Box<dyn Error>> {
    let mut tx = db.store.workspace(key.org_id, key.workspace_id).await?;
    let row = sqlx::query_as("SELECT desired_state, generation FROM computes WHERE id = $1")
        .bind(key.compute_id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(row)
}

#[tokio::test]
async fn no_row_is_no_limit() -> TestResult {
    let db = TestDb::new().await?;
    let org = organization(&db).await?;
    for _ in 0..3 {
        let key = compute(&db, org, "XL").await?;
        start(&db, key).await?;
    }
    Ok(())
}

#[tokio::test]
async fn every_workspace_counts_and_a_refusal_writes_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let org = organization(&db).await?;
    let other = organization(&db).await?;
    limit(&db, org, 8).await?;
    // Another organization's running compute does not count.
    start(&db, compute(&db, other, "XL").await?).await?;
    let first = compute(&db, org, "S").await?;
    let second = compute(&db, org, "XS").await?;
    start(&db, first).await?;
    let before = desired(&db, second).await?;
    assert_eq!(
        over(start(&db, second).await)?,
        Some(Over {
            limit: 8,
            used: 8,
            asked: 4,
            uncounted: None
        })
    );
    assert_eq!(desired(&db, second).await?, before);
    // A start on a compute that should run already asks for nothing new.
    start(&db, first).await?;
    ask_stop(&db.store, &first, &CLEAR).await?;
    start(&db, second).await?;
    Ok(())
}

#[tokio::test]
async fn two_starts_cannot_both_take_the_last_place() -> TestResult {
    let db = TestDb::new().await?;
    let org = organization(&db).await?;
    limit(&db, org, 8).await?;
    let (a, b) = (compute(&db, org, "S").await?, compute(&db, org, "S").await?);
    // Hold the organization's lock until both starts wait for it, so that they overlap for certain.
    let mut holder = db.connect_admin().await?;
    let mut held = holder.begin().await?;
    (&mut *held)
        .execute(sqlx::AssertSqlSafe(format!(
            "SELECT pg_advisory_xact_lock(hashtextextended('org_vcpus:{org}', 0))"
        )))
        .await?;
    let mut watcher = db.connect_admin().await?;
    let release = async {
        let until = Instant::now() + HANG;
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks l JOIN pg_database d ON d.oid = l.database \
                 WHERE d.datname = current_database() AND l.locktype = 'advisory' AND NOT l.granted",
            )
            .fetch_one(&mut watcher)
            .await?;
            if waiting == 2 {
                break;
            }
            assert!(Instant::now() < until, "both starts wait for the lock");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        held.commit().await?;
        Ok::<_, sqlx::Error>(())
    };
    let (first, second, released) = tokio::join!(start(&db, a), start(&db, b), release);
    released?;
    let refusals = [over(first)?, over(second)?];
    assert_eq!(refusals.iter().flatten().count(), 1, "{refusals:?}");
    Ok(())
}

#[tokio::test]
async fn a_resize_of_a_running_compute_is_held_to_the_limit_only_when_it_grows() -> TestResult {
    let db = TestDb::new().await?;
    let org = organization(&db).await?;
    let key = compute(&db, org, "S").await?;
    limit(&db, org, 8).await?;
    start(&db, key).await?;
    let larger = ask_resize(&db.store, &key, "M", &CLEAR).await;
    assert_eq!(
        over(larger)?,
        Some(Over {
            limit: 8,
            used: 0,
            asked: 16,
            uncounted: None
        })
    );
    // Over a lowered limit a smaller size is still taken.
    limit(&db, org, 2).await?;
    ask_resize(&db.store, &key, "XS", &CLEAR).await?;
    // A stopped compute takes any size: its next start is checked.
    ask_stop(&db.store, &key, &CLEAR).await?;
    ask_resize(&db.store, &key, "XL", &CLEAR).await?;
    assert!(over(start(&db, key).await)?.is_some());
    Ok(())
}

#[tokio::test]
async fn the_seeded_sizes_are_the_shipped_list() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let mut seeded: Vec<(String, i32)> =
        sqlx::query_as("SELECT name, vcpus FROM compute_size_vcpus")
            .fetch_all(&mut admin)
            .await?;
    let mut shipped = Vec::new();
    for size in SizeList::open_default().all() {
        shipped.push((size.name.clone(), i32::try_from(size.cpu)?));
    }
    seeded.sort();
    shipped.sort();
    assert_eq!(seeded, shipped);
    Ok(())
}

#[tokio::test]
async fn a_queued_start_that_ended_no_longer_counts() -> TestResult {
    let db = TestDb::new().await?;
    let org = organization(&db).await?;
    limit(&db, org, 8).await?;
    let (a, b) = (compute(&db, org, "S").await?, compute(&db, org, "S").await?);
    let mut admin = db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO compute_start_queue (org_id, workspace_id, compute_id, class, deadline, org_served, \
         workspace_served, queued_at) VALUES ($1, $2, $3, 2, now() + interval '1 hour', 0, 0, now())",
    )
    .bind(a.org_id)
    .bind(a.workspace_id)
    .bind(a.compute_id)
    .execute(&mut admin)
    .await?;
    assert!(
        over(start(&db, b).await)?.is_some(),
        "a waiting start counts"
    );
    sqlx::query("UPDATE compute_start_queue SET deadline = now() - interval '1 second'")
        .execute(&mut admin)
        .await?;
    assert_eq!(over(start(&db, b).await)?, None);
    Ok(())
}

#[tokio::test]
async fn a_size_with_no_known_vcpus_is_named_and_fails_closed() -> TestResult {
    let db = TestDb::new().await?;
    let org = organization(&db).await?;
    let (odd, known) = (
        compute(&db, org, "huge").await?,
        compute(&db, org, "S").await?,
    );
    limit(&db, org, 1000).await?;
    let refused = over(start(&db, odd).await)?.ok_or("refused")?;
    assert_eq!(refused.uncounted, Some(Uncounted::Asked("huge".to_owned())));
    assert!(refused.message().contains("huge"), "{}", refused.message());

    // One that runs already is not left out of the sum.
    let mut tx = db.store.workspace(odd.org_id, odd.workspace_id).await?;
    sqlx::query("UPDATE computes SET desired_state = 'running', stop_reason = NULL")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let refused = over(start(&db, known).await)?.ok_or("refused")?;
    assert_eq!(refused.uncounted, Some(Uncounted::Running));
    Ok(())
}
