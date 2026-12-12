// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The compute manager's tables (CM-T1; `computes.md` section 2): the rules the migration states as constraints.
//! The wall of each table is the tenancy suite's (`tenancy.rs`, `pgtap/tenancy_rls.sql`).

use std::error::Error;

use sqlx::Executor;
use sqlx::postgres::PgConnection;
use uuid::Uuid;

use krishiv_platform_testkit::TestDb;

type TestResult = Result<(), Box<dyn Error>>;

/// `23505` unique, `23514` check.
fn sqlstate<T>(r: Result<T, sqlx::Error>) -> Option<String> {
    match r {
        Err(sqlx::Error::Database(e)) => e.code().map(|c| c.into_owned()),
        _ => None,
    }
}

const UNIQUE: Option<&str> = Some("23505");
const CHECK: Option<&str> = Some("23514");
const LABEL: &str = "abcdefghijklmnopqrstuvwxyz";

/// One organization with one workspace.
async fn workspace() -> Result<(TestDb, Uuid, Uuid), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'cm')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', 'cm', 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((db, org, ws))
}

/// Inserts a compute named `name` with endpoint label `label`; returns its id.
async fn compute(
    conn: &mut PgConnection,
    org: Uuid,
    ws: Uuid,
    name: &str,
    label: &str,
) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, owner_principal, created_by) \
         VALUES ($1, $2, gen_random_uuid(), $3, $3, $4, 'shared', 'small', 'sql', 'local', '4.1', $5, $5) RETURNING id",
    )
    .bind(org)
    .bind(ws)
    .bind(name)
    .bind(label)
    .bind(Uuid::new_v4())
    .fetch_one(conn)
    .await
}

#[tokio::test]
async fn a_live_name_is_unique_and_a_deleted_one_is_free_at_once() -> TestResult {
    let (db, org, ws) = workspace().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    let first = compute(&mut tx, org, ws, "etl", LABEL).await?;
    (&mut *tx).execute("SAVEPOINT s").await?;
    let again = compute(&mut tx, org, ws, "etl", "bbbbbbbbbbbbbbbbbbbbbbbbbb").await;
    assert_eq!(
        sqlstate(again).as_deref(),
        UNIQUE,
        "a second live compute named etl"
    );
    (&mut *tx).execute("ROLLBACK TO SAVEPOINT s").await?;
    // Uniqueness is by the key, not the written name: another spelling of the same key is refused.
    let folded = sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by) VALUES ($1, $2, gen_random_uuid(), 'ETL', 'etl', \
         'dddddddddddddddddddddddddd', 'shared', 'small', 'sql', 'local', '4.1', $3, $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await;
    assert_eq!(
        sqlstate(folded).as_deref(),
        UNIQUE,
        "a second live compute whose name folds to etl"
    );
    (&mut *tx).execute("ROLLBACK TO SAVEPOINT s").await?;
    sqlx::query(
        "UPDATE computes SET deleted_at = now(), desired_state = 'stopped', start_refusal = 'deleted', \
         stop_reason = 'Delete' WHERE id = $1",
    )
    .bind(first)
    .execute(&mut *tx)
    .await?;
    compute(&mut tx, org, ws, "etl", "cccccccccccccccccccccccccc").await?;
    // The endpoint label stays taken by the deleted row: a label is never reused in a workspace.
    let reused = compute(&mut tx, org, ws, "other", LABEL).await;
    assert_eq!(
        sqlstate(reused).as_deref(),
        UNIQUE,
        "a deleted compute's endpoint label reused"
    );
    Ok(())
}

#[tokio::test]
async fn the_tables_refuse_what_section_2_rules_out() -> TestResult {
    let (db, org, ws) = workspace().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    let id = compute(&mut tx, org, ws, "etl", LABEL).await?;
    let member: Uuid = sqlx::query_scalar(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, start_cause, accepts_new) \
         VALUES ($1, $2, gen_random_uuid(), $3, 'small', 'start', true) RETURNING id",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let interval = "INSERT INTO compute_intervals (org_id, workspace_id, id, compute_id, compute_name, member_id, \
                    size, started_at, billable, bill_reason) \
                    VALUES ($1, $2, gen_random_uuid(), $3, 'etl', $4, 'small', now(), true, 'normal')";
    sqlx::query(interval)
        .bind(org)
        .bind(ws)
        .bind(id)
        .bind(member)
        .execute(&mut *tx)
        .await?;
    let cases: [(&str, &str, Option<&str>); 13] = [
        (
            "an empty name key",
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
             backend, spark_version, owner_principal, created_by) VALUES ($1, $2, gen_random_uuid(), 'k', '', \
             'kkkkkkkkkkkkkkkkkkkkkkkkkk', 'shared', 'small', 'sql', 'local', '4.1', $3, $3)",
            CHECK,
        ),
        (
            "an endpoint label that is not 26 base32 characters",
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
             spark_version, owner_principal, created_by) VALUES ($1, $2, gen_random_uuid(), 'x', 'x', 'Not-A-Label', \
             'shared', 'small', 'sql', 'local', '4.1', $3, $3)",
            CHECK,
        ),
        (
            "a deleted compute that still wants to run",
            "UPDATE computes SET deleted_at = now(), desired_state = 'running', start_refusal = 'deleted' \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            CHECK,
        ),
        (
            "a deleted compute whose start refusal is not `deleted`",
            "UPDATE computes SET deleted_at = now(), start_refusal = 'quota' \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            CHECK,
        ),
        (
            "a deleted compute with no start refusal",
            "UPDATE computes SET deleted_at = now() WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            CHECK,
        ),
        (
            "a `deleted` refusal on a compute that is not deleted",
            "UPDATE computes SET start_refusal = 'deleted' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            CHECK,
        ),
        (
            "a health answer on a compute that is not registered",
            "UPDATE computes SET health_ok = true WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            CHECK,
        ),
        (
            "a registered URL that carries a parameter beyond use_ssl (a token)",
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
             spark_version, url, owner_principal, created_by) VALUES ($1, $2, gen_random_uuid(), 'r', 'r', \
             'rrrrrrrrrrrrrrrrrrrrrrrrrr', 'shared', 'small', 'sql', 'registered', '4.1', \
             'sc://h:15002/;use_ssl=true;token=secret', $3, $3)",
            CHECK,
        ),
        (
            "a registered Flight SQL URL with a path",
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
             spark_version, url, flight_sql_url, owner_principal, created_by) VALUES ($1, $2, gen_random_uuid(), \
             'r', 'r', 'rrrrrrrrrrrrrrrrrrrrrrrrrr', 'shared', 'small', 'sql', 'registered', '4.1', \
             'sc://h:15002/;use_ssl=true', 'grpc+tls://h:32010/x?token=secret', $3, $3)",
            CHECK,
        ),
        (
            "a URL on a compute that is not registered",
            "UPDATE computes SET url = 'sc://h:15002/;use_ssl=true' \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            CHECK,
        ),
        (
            "a start refusal word that is not on section 3.1's list",
            "UPDATE computes SET start_refusal = 'later' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            CHECK,
        ),
        (
            "a member start cause that is not on section 6.8's list",
            "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, start_cause, accepts_new) \
             VALUES ($1, $2, gen_random_uuid(), $3, 'small', 'because', true)",
            CHECK,
        ),
        (
            "a second open interval of one member",
            "INSERT INTO compute_intervals (org_id, workspace_id, id, compute_id, compute_name, member_id, size, \
             started_at, billable, bill_reason) SELECT org_id, workspace_id, gen_random_uuid(), compute_id, \
             compute_name, member_id, size, now(), true, 'normal' FROM compute_intervals \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
            UNIQUE,
        ),
    ];
    for (what, sql, want) in cases {
        (&mut *tx).execute("SAVEPOINT s").await?;
        let r = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(org)
            .bind(ws)
            .bind(id)
            .execute(&mut *tx)
            .await;
        assert_eq!(sqlstate(r).as_deref(), want, "{what}");
        (&mut *tx).execute("ROLLBACK TO SAVEPOINT s").await?;
    }
    Ok(())
}

#[tokio::test]
async fn removing_a_compute_removes_its_members_and_keeps_its_history() -> TestResult {
    let (db, org, ws) = workspace().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    let id = compute(&mut tx, org, ws, "etl", LABEL).await?;
    sqlx::query(
        "WITH m AS (INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, start_cause, \
                    accepts_new) VALUES ($1, $2, gen_random_uuid(), $3, 'small', 'start', true) RETURNING id) \
         INSERT INTO compute_intervals (org_id, workspace_id, id, compute_id, compute_name, member_id, size, \
                                        started_at, stopped_at, billable, bill_reason) \
         SELECT $1, $2, gen_random_uuid(), $3, 'etl', id, 'small', now() - interval '1 hour', now(), true, \
                'normal' FROM m",
    )
    .bind(org)
    .bind(ws)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM computes WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let members: i64 = sqlx::query_scalar("SELECT count(*) FROM compute_members")
        .fetch_one(&mut *tx)
        .await?;
    let intervals: i64 = sqlx::query_scalar("SELECT count(*) FROM compute_intervals")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(
        (members, intervals),
        (0, 1),
        "members go with the compute, intervals stay (TA4.13)"
    );
    Ok(())
}

#[tokio::test]
async fn a_registered_compute_stores_the_section_10_forms() -> TestResult {
    let (db, org, ws) = workspace().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, backend, \
         spark_version, url, flight_sql_url, owner_principal, created_by) VALUES ($1, $2, gen_random_uuid(), 'r', 'r', \
         $3, 'shared', 'small', 'sql', 'registered', '4.1', 'sc://engine.example:15002/;use_ssl=true', \
         'grpc+tls://[::1]:32010', $4, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(LABEL)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// The router table's version as the application role takes it (`router.md` section 4): one step at a time, never
/// back, and the row can be neither added nor removed.
#[tokio::test]
async fn the_router_table_version_moves_by_one_only() -> TestResult {
    let (db, org, ws) = workspace().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    let mut taken = Vec::new();
    for _ in 0..2 {
        let v: i64 = sqlx::query_scalar("UPDATE router_table_version SET v = v + 1 RETURNING v")
            .fetch_one(&mut *tx)
            .await?;
        taken.push(v);
    }
    assert_eq!(taken, [1, 2], "the counter answers the next number");
    let refused: [(&str, Option<&str>); 4] = [
        ("UPDATE router_table_version SET v = 0", CHECK),
        ("UPDATE router_table_version SET v = v + 2", CHECK),
        (
            "INSERT INTO router_table_version VALUES (true, 9)",
            Some("42501"),
        ),
        ("DELETE FROM router_table_version", Some("42501")),
    ];
    for (sql, want) in refused {
        (&mut *tx).execute("SAVEPOINT s").await?;
        let r = (&mut *tx).execute(sql).await;
        assert_eq!(sqlstate(r).as_deref(), want, "{sql}");
        (&mut *tx).execute("ROLLBACK TO SAVEPOINT s").await?;
    }
    Ok(())
}
