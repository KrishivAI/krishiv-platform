// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The `records_history` migration (AU-T1): the day partitions `records_partition_ensure()` makes for
//! `query_history`, who may call it, and the declaration row.

use std::error::Error;

use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use sqlx::Connection;

type TestResult = Result<(), Box<dyn Error>>;

/// The SQLSTATE a statement failed with, or `None` when it passed or failed outside the database.
fn sqlstate<T>(result: Result<T, sqlx::Error>) -> Option<String> {
    match result {
        Err(sqlx::Error::Database(e)) => e.code().map(|c| c.into_owned()),
        _ => None,
    }
}

/// The partitions of `query_history`, by name, oldest first.
async fn partitions(conn: &mut sqlx::PgConnection) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid \
         WHERE i.inhparent = 'query_history'::regclass ORDER BY 1",
    )
    .fetch_all(conn)
    .await
}

#[tokio::test]
async fn the_migration_makes_today_minus_8_through_today_plus_8_and_ensure_is_idempotent()
-> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let expected: Vec<String> = sqlx::query_scalar(
        "SELECT 'query_history_p' || to_char(d, 'YYYYMMDD') FROM generate_series( \
             (now() AT TIME ZONE 'UTC')::date - 8, (now() AT TIME ZONE 'UTC')::date + 8, interval '1 day') d \
         ORDER BY 1",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(expected.len(), 17);
    assert_eq!(partitions(&mut admin).await?, expected);
    let mut hk = db.connect(Role::Housekeeping).await?;
    let made: i32 = sqlx::query_scalar("SELECT records_partition_ensure()")
        .fetch_one(&mut hk)
        .await?;
    assert_eq!(made, 0, "a second ensure made partitions again");
    // A day partition lost (a restore of an older dump, a manual drop) is made again by the next call.
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP TABLE {}", expected[8])))
        .execute(&mut admin)
        .await?;
    let made: i32 = sqlx::query_scalar("SELECT records_partition_ensure()")
        .fetch_one(&mut hk)
        .await?;
    assert_eq!(made, 1);
    assert_eq!(partitions(&mut admin).await?, expected);
    hk.close().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn only_the_housekeeping_role_may_call_ensure() -> TestResult {
    let db = TestDb::new().await?;
    for role in [Role::App, Role::CrossOrg, Role::Position] {
        let mut conn = db.connect(role).await?;
        let called = sqlx::query("SELECT records_partition_ensure()")
            .execute(&mut conn)
            .await;
        assert_eq!(
            sqlstate(called).as_deref(),
            Some("42501"),
            "{}: called records_partition_ensure()",
            role.name()
        );
        conn.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_row_outside_the_window_finds_no_partition_and_the_declaration_is_history() -> TestResult
{
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    sqlx::raw_sql(
        "INSERT INTO organizations (id, name, name_key) VALUES ('00000000-0000-0000-0000-000000000001', 'a', 'a'); \
         INSERT INTO endpoint_labels (region, label) VALUES ('local', 'ws-a'); \
         INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) VALUES \
             ('00000000-0000-0000-0000-000000000001', '00000000-0000-0000-0000-000000000002', 'ws-a', 'ws-a', \
              'ws-a', 'local');",
    )
    .execute(&mut admin)
    .await?;
    let insert = |days: i32| {
        format!(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
             member_id, state, seq, ended_by) VALUES ('00000000-0000-0000-0000-000000000001', \
             '00000000-0000-0000-0000-000000000002', 'c', 's', 'q{days}', now() + interval '{days} days', 'm', \
             'finished', 1, 'engine')"
        )
    };
    sqlx::raw_sql(sqlx::AssertSqlSafe(insert(-8)))
        .execute(&mut admin)
        .await?;
    for days in [-10, 10] {
        let landed = sqlx::raw_sql(sqlx::AssertSqlSafe(insert(days)))
            .execute(&mut admin)
            .await;
        // check_violation: "no partition of relation found for row", the error section 10.2's ingest classes.
        assert_eq!(
            sqlstate(landed).as_deref(),
            Some("23514"),
            "a row {days} days off landed"
        );
    }
    let mut tx = admin.begin().await?;
    let row: (String, String, String, String) = sqlx::query_as(
        "SELECT class, holder, partition_column::text, export_cursor FROM records_partitioned_tables \
         WHERE tbl = 'query_history'",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(
        row,
        (
            "history".to_owned(),
            "workspace".to_owned(),
            "ended_at".to_owned(),
            "workspace".to_owned()
        )
    );
    // The platform's own row has no seq, the engine's has one: never both, never neither.
    let mixed = sqlx::raw_sql(sqlx::AssertSqlSafe(
        insert(0).replace("1, 'engine')", "NULL, 'engine')"),
    ))
    .execute(&mut admin)
    .await;
    assert_eq!(sqlstate(mixed).as_deref(), Some("23514"));
    admin.close().await?;
    Ok(())
}
