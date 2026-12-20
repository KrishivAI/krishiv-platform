// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `records_diagnoses` migration (OP-1 piece 6): `query_diagnoses_partitions_backfill()` gives `query_diagnoses`
//! a partition for every day `query_history` has one, older days too, each with the vacuum settings
//! `records_partition_ensure()` gives its own, and it takes a fixed number of locks per day it makes (the number the
//! changelog's `max_locks_per_transaction` note rests on).

use std::error::Error;

use krishiv_platform_testkit::TestDb;
use sqlx::{AssertSqlSafe, Connection, PgConnection};

type TestResult = Result<(), Box<dyn Error>>;

/// Relation locks one day's partition takes: the partition, its primary key index, its TOAST table and that table's
/// index (the `jsonb` column), each made and then altered within the transaction.
const LOCKS_PER_DAY: i64 = 4;

/// Relation locks whatever the number of days: `query_diagnoses`, `query_history`, their indexes, the tables of the
/// foreign key and the catalogs the reads go through.
const LOCKS_FIXED: i64 = 12;

/// Partitions of `query_history` for the days `from` to `to` days ago, as the migration owner.
async fn older_history_days(
    admin: &mut PgConnection,
    from: i32,
    to: i32,
) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(AssertSqlSafe(format!(
        "SET ROLE krishiv_platform_owner; DO $$ DECLARE d date; part text; BEGIN \
           FOR d IN SELECT (now() AT TIME ZONE 'UTC')::date - n FROM generate_series({from}, {to}) n LOOP \
             part := 'query_history_p' || to_char(d, 'YYYYMMDD'); \
             EXECUTE format('CREATE TABLE %I PARTITION OF query_history FOR VALUES FROM (%L) TO (%L)', \
                 part, d::timestamp AT TIME ZONE 'UTC', (d + 1)::timestamp AT TIME ZONE 'UTC'); \
           END LOOP; END $$; RESET ROLE"
    )))
    .execute(admin)
    .await
    .map(|_| ())
}

/// Runs the backfill as the migration owner in a transaction that is rolled back; answers the partitions it made
/// and the relation locks the transaction held at its end.
async fn backfill_locks(admin: &mut PgConnection) -> Result<(i32, i64), sqlx::Error> {
    let mut tx = admin.begin().await?;
    sqlx::query("SET LOCAL ROLE krishiv_platform_owner")
        .execute(&mut *tx)
        .await?;
    let made: i32 = sqlx::query_scalar("SELECT query_diagnoses_partitions_backfill()")
        .fetch_one(&mut *tx)
        .await?;
    let locks: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT relation) FROM pg_locks \
         WHERE pid = pg_backend_pid() AND locktype = 'relation' AND relation IS NOT NULL",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok((made, locks))
}

/// Partitions of `query_diagnoses`, and how many of them have both vacuum settings.
async fn diagnosis_partitions(admin: &mut PgConnection) -> Result<(i64, i64), sqlx::Error> {
    sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE c.reloptions @> ARRAY['autovacuum_vacuum_scale_factor=0.02', \
             'autovacuum_vacuum_insert_scale_factor=0.02']) \
         FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid \
         WHERE i.inhparent = 'public.query_diagnoses'::regclass",
    )
    .fetch_one(admin)
    .await
}

/// A fresh install: one partition per `query_history` day, every one with the vacuum settings, also those the
/// migration's backfill made before `records_partition_ensure()` ran.
#[tokio::test]
async fn every_partition_of_a_fresh_install_has_the_vacuum_settings() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let (parts, set) = diagnosis_partitions(&mut admin).await?;
    let history: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_inherits WHERE inhparent = 'public.query_history'::regclass",
    )
    .fetch_one(&mut admin)
    .await?;
    assert!(parts > 0);
    assert_eq!((parts, set), (history, history));
    admin.close().await?;
    Ok(())
}

/// An older `query_history` day gets its `query_diagnoses` partition, with the day's bounds, the vacuum settings
/// and forced row security; a second call makes none.
#[tokio::test]
async fn an_older_history_day_gets_its_partition_and_a_second_call_none() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    older_history_days(&mut admin, 40, 45).await?;
    sqlx::raw_sql(
        "SET ROLE krishiv_platform_owner; SELECT query_diagnoses_partitions_backfill(); RESET ROLE",
    )
    .execute(&mut admin)
    .await?;
    let (parts, set) = diagnosis_partitions(&mut admin).await?;
    assert_eq!(parts, set, "every partition has the vacuum settings");
    let (bound, forced): (String, bool) = sqlx::query_as(
        "SELECT pg_get_expr(c.relpartbound, c.oid), c.relforcerowsecurity AND c.relrowsecurity FROM pg_class c \
         WHERE c.relname = 'query_diagnoses_p' || to_char((now() AT TIME ZONE 'UTC')::date - 42, 'YYYYMMDD')",
    )
    .fetch_one(&mut admin)
    .await?;
    let day: String =
        sqlx::query_scalar("SELECT to_char((now() AT TIME ZONE 'UTC')::date - 42, 'YYYY-MM-DD')")
            .fetch_one(&mut admin)
            .await?;
    assert!(
        bound.starts_with(&format!("FOR VALUES FROM ('{day} ")),
        "{bound}"
    );
    assert!(forced);
    let (made, _) = backfill_locks(&mut admin).await?;
    assert_eq!(made, 0);
    admin.close().await?;
    Ok(())
}

/// The backfill's locks are `LOCKS_FIXED` and `LOCKS_PER_DAY` for each day it makes: twice the days, twice the growth.
#[tokio::test]
async fn the_backfill_takes_a_fixed_number_of_locks_per_day() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    older_history_days(&mut admin, 20, 39).await?;
    let (made_20, locks_20) = backfill_locks(&mut admin).await?;
    older_history_days(&mut admin, 40, 59).await?;
    let (made_40, locks_40) = backfill_locks(&mut admin).await?;
    assert_eq!((made_20, made_40), (20, 40));
    assert_eq!(
        locks_40 - locks_20,
        20 * LOCKS_PER_DAY,
        "{locks_20}, {locks_40}"
    );
    assert_eq!(locks_20, LOCKS_FIXED + 20 * LOCKS_PER_DAY);
    admin.close().await?;
    Ok(())
}
