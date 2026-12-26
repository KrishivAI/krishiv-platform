// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The removal of old table statistics (OP2-2): after 7 days a row stays for each table and hour, after 90 days
//! none but a table's last 30, in steps of a bounded size.

use std::error::Error;

use jiff::Timestamp;
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_store::table_stats::{ScanStatsRetention, StatsRetention};
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

async fn workspace() -> Result<(TestDb, Uuid, Uuid), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'a', 'a')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'a')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'a', 'a', 'a', 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((db, org, ws))
}

/// One table with an hour of four commits and an hour of two compactions, 10 days old, and 30 newer rows.
async fn two_old_hours(db: &TestDb, org: Uuid, ws: Uuid) -> Result<Uuid, Box<dyn Error>> {
    let table = Uuid::new_v4();
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO table_commit_stats (org_id, workspace_id, table_id, seq, at, snapshot_id, format_version, operation) \
         SELECT $1, $2, $3, seq, date_trunc('hour', now() - interval '10 days', 'UTC') + make_interval(hours => hour, mins => seq::int), seq, 2, operation \
         FROM (VALUES (1, 0, 'append'), (2, 0, 'delete'), (3, 0, 'replace'), (4, 0, NULL), \
                      (5, 1, 'replace'), (6, 1, 'replace')) AS commits (seq, hour, operation)",
    )
    .bind(org)
    .bind(ws)
    .bind(table)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO table_commit_stats (org_id, workspace_id, table_id, seq, snapshot_id, format_version) \
         SELECT $1, $2, $3, g, g, 2 FROM generate_series(7, 36) AS g",
    )
    .bind(org)
    .bind(ws)
    .bind(table)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(table)
}

#[tokio::test]
async fn an_hour_keeps_its_last_data_commit() -> TestResult {
    let (db, org, ws) = workspace().await?;
    let table = two_old_hours(&db, org, ws).await?;

    let work = StatsRetention::default();
    let mut tx = db.store.cross_organization().await?;
    assert_eq!(work.run(&mut tx, Timestamp::now()).await?, Step::Done);
    tx.commit().await?;

    let mut tx = db.store.workspace(org, ws).await?;
    let old: Vec<i64> = sqlx::query_scalar(
        "SELECT seq FROM table_commit_stats WHERE table_id = $1 AND seq < 7 ORDER BY seq",
    )
    .bind(table)
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(old, [2, 6]);
    Ok(())
}

#[tokio::test]
async fn a_delete_that_removes_nothing_fails_the_step() -> TestResult {
    let (db, org, ws) = workspace().await?;
    two_old_hours(&db, org, ws).await?;
    let mut admin = db.connect_admin().await?;
    sqlx::raw_sql(
        "CREATE FUNCTION keep_stats() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NULL; END'; \
         CREATE TRIGGER keep_stats BEFORE DELETE ON table_commit_stats FOR EACH ROW EXECUTE FUNCTION keep_stats()",
    )
    .execute(&mut admin)
    .await?;

    // A batch the old rows fill, which would otherwise ask for the next step for ever.
    let work = StatsRetention::with_batch(2);
    let mut tx = db.store.cross_organization().await?;
    let Err(error) = work.run(&mut tx, Timestamp::now()).await else {
        return Err("the step passed".into());
    };
    assert!(error.to_string().contains("0 of 2 old rows"), "{error}");
    Ok(())
}

#[tokio::test]
async fn old_rows_are_thinned_then_removed_in_batches() -> TestResult {
    let (db, org, ws) = workspace().await?;
    let (stream, quiet) = (Uuid::new_v4(), Uuid::new_v4());

    // `rows` commits a minute apart, from the start of the hour `days` ago.
    let mut tx = db.store.workspace(org, ws).await?;
    for (table, days, first_seq, rows) in [
        (stream, 10, 1, 180),
        (stream, 1, 181, 40),
        (quiet, 100, 1, 40),
    ] {
        sqlx::query(
            "INSERT INTO table_commit_stats (org_id, workspace_id, table_id, seq, at, snapshot_id, format_version) \
             SELECT $1, $2, $3, $5 + g, \
                    date_trunc('hour', now() - make_interval(days => $4), 'UTC') + make_interval(mins => g), g, 2 \
             FROM generate_series(0, $6 - 1) AS g",
        )
        .bind(org)
        .bind(ws)
        .bind(table)
        .bind(days)
        .bind(i64::from(first_seq))
        .bind(rows)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    let work = StatsRetention::with_batch(50);
    let mut steps = 0;
    loop {
        let mut tx = db.store.cross_organization().await?;
        let step = work.run(&mut tx, Timestamp::now()).await?;
        tx.commit().await?;
        steps += 1;
        assert!(steps < 20, "the removal does not end");
        if step == Step::Done {
            break;
        }
    }
    // 177 rows of the stream and 10 of the quiet table, 50 a step.
    assert_eq!(steps, 4);

    let mut tx = db.store.workspace(org, ws).await?;
    let left: Vec<(Uuid, i64)> = sqlx::query_as("SELECT table_id, seq FROM table_commit_stats")
        .fetch_all(&mut *tx)
        .await?;
    let of = |table| {
        let mut seqs: Vec<i64> = left
            .iter()
            .filter(|(t, _)| *t == table)
            .map(|(_, s)| *s)
            .collect();
        seqs.sort_unstable();
        seqs
    };
    let hourly: Vec<i64> = [60, 120, 180].into_iter().chain(181..=220).collect();
    assert_eq!(of(stream), hourly);
    assert_eq!(of(quiet), (11..=40).collect::<Vec<i64>>());
    Ok(())
}

#[tokio::test]
async fn scan_days_past_90_are_removed_in_batches() -> TestResult {
    let (db, org, ws) = workspace().await?;
    // One reading of the clock for the rows, the removal and the check: midnight UTC may pass during the test.
    let now = Timestamp::now();
    let mut tx = db.store.workspace(org, ws).await?;
    // Two tables with a row for each of the last 100 days; one day more than 90 is kept, as days are whole.
    sqlx::query(
        "INSERT INTO table_scan_stats (org_id, workspace_id, table_id, day, scans) \
         SELECT $1, $2, t.id, (to_timestamp($3::bigint / 1000000.0) AT TIME ZONE 'UTC')::date - g, 1 \
         FROM (SELECT gen_random_uuid() AS id FROM generate_series(1, 2)) AS t, generate_series(0, 99) AS g",
    )
    .bind(org)
    .bind(ws)
    .bind(now.as_microsecond())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let work = ScanStatsRetention::with_batch(8);
    for expected in [Step::More, Step::More, Step::Done] {
        let mut tx = db.store.cross_organization().await?;
        assert_eq!(work.run(&mut tx, now).await?, expected);
        tx.commit().await?;
    }
    let mut tx = db.store.workspace(org, ws).await?;
    let (rows, oldest): (i64, i32) = sqlx::query_as(
        "SELECT count(*), max((to_timestamp($1::bigint / 1000000.0) AT TIME ZONE 'UTC')::date - day) \
         FROM table_scan_stats",
    )
    .bind(now.as_microsecond())
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!((rows, oldest), (182, 90));
    Ok(())
}
