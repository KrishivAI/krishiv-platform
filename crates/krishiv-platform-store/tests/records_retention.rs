// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `records_retention` migration (AU-T8, 10.2 steps 3 and 5, and section 15 test 4): the plan defaults,
//! `records_partition_candidates()` and every answer of `records_partition_drop()` (dropped, kept, unexported,
//! busy, absent, unknown), the legal hold, the clamp of a setting to its plan, and who may call the two
//! functions.

use std::error::Error;
use std::sync::Arc;

use jiff::Timestamp;
use krishiv_platform_store::queue::housekeeping::Housekeeping;
use krishiv_platform_store::records::counters::RecordsCounters;
use krishiv_platform_store::records::partitions::{self, Candidate, DropAnswer, PartitionRun};
use krishiv_platform_store::records::records_work;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::{ManualClock, TestDb};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const ORG: &str = "00000000-0000-0000-0000-000000000001";
const WS: &str = "00000000-0000-0000-0000-0000000000a1";

/// The SQLSTATE a statement failed with, or `None` when it passed or failed outside the database.
fn sqlstate<T>(result: Result<T, sqlx::Error>) -> Option<String> {
    match result {
        Err(sqlx::Error::Database(e)) => e.code().map(|c| c.into_owned()),
        _ => None,
    }
}

/// Runs `sql` as the superuser.
async fn admin_sql(admin: &mut PgConnection, sql: &str) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(admin)
        .await
        .map(|_| ())
}

/// Makes `tbl`'s partition of the UTC day `ago` days back as the migration owner (as `records_partition_ensure()`
/// would, so the drop may alter it), named `<tbl>_old<ago>`.
async fn old_partition(admin: &mut PgConnection, tbl: &str, ago: i32) -> Result<(), sqlx::Error> {
    admin_sql(
        admin,
        &format!(
            "SET ROLE krishiv_platform_owner; \
             CREATE TABLE {tbl}_old{ago} PARTITION OF {tbl} FOR VALUES \
             FROM (((now() AT TIME ZONE 'UTC')::date - {ago})::timestamp AT TIME ZONE 'UTC') \
             TO (((now() AT TIME ZONE 'UTC')::date - {ago} + 1)::timestamp AT TIME ZONE 'UTC'); \
             ALTER TABLE {tbl}_old{ago} ENABLE ROW LEVEL SECURITY; \
             ALTER TABLE {tbl}_old{ago} FORCE ROW LEVEL SECURITY; \
             RESET ROLE"
        ),
    )
    .await
}

/// One organization (plan `plan`) with one workspace.
async fn organization(admin: &mut PgConnection, plan: &str) -> Result<(), sqlx::Error> {
    admin_sql(
        admin,
        &format!(
            "INSERT INTO organizations (id, name, name_key, plan) VALUES ('{ORG}', 'o', 'o', '{plan}'); \
             INSERT INTO endpoint_labels (region, label) VALUES ('r', 'w'); \
             INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ('{ORG}', '{WS}', 'w', 'w', 'w', 'r')"
        ),
    )
    .await
}

/// One finished query of the workspace, ended `ago` days back (an hour into the UTC day), at relay `position`.
async fn query_row(admin: &mut PgConnection, ago: i32, position: i64) -> Result<(), sqlx::Error> {
    admin_sql(
        admin,
        &format!(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
                 member_id, state, ended_by, position, positioned_at) \
             VALUES ('{ORG}', '{WS}', 'c', 's', 'q{ago}', \
                 ((now() AT TIME ZONE 'UTC')::date - {ago})::timestamp AT TIME ZONE 'UTC' + interval '1 hour', \
                 'm', 'finished', 'platform', {position}, now())"
        ),
    )
    .await
}

/// `records_partition_drop(tbl, today - ago)` as the housekeeping role.
async fn drop_day(hk: &mut PgConnection, tbl: &str, ago: i32) -> Result<String, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT records_partition_drop($1, (now() AT TIME ZONE 'UTC')::date - $2::integer)",
    )
    .bind(tbl)
    .bind(ago)
    .fetch_one(hk)
    .await
}

/// Whether `part` is still a partition of its table.
async fn attached(admin: &mut PgConnection, part: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid WHERE c.relname = $1)",
    )
    .bind(part)
    .fetch_one(admin)
    .await
}

#[tokio::test]
async fn every_plan_has_one_default_per_class() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let plans: Vec<(String, i64)> = sqlx::query_as(
        "SELECT plan, count(*) FROM records_retention_defaults WHERE plan <> 'install' GROUP BY plan ORDER BY 1",
    )
    .fetch_all(&mut admin)
    .await?;
    let want: Vec<(String, i64)> = ["enterprise", "open", "pro", "trial", "ultra"]
        .into_iter()
        .map(|p| (p.to_owned(), 4))
        .collect();
    assert_eq!(plans, want);
    // The constraint names exactly the plans that have defaults.
    let check: String = sqlx::query_scalar(
        "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'organizations_plan_check'",
    )
    .fetch_one(&mut admin)
    .await?;
    for (plan, _) in &plans {
        assert!(
            check.contains(&format!("'{plan}'")),
            "{plan} not in {check}"
        );
    }
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn each_answer_of_the_drop() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    // The open plan keeps history 90 days uncapped, 30 capped (an export cursor): 40 days back is a candidate,
    // and its row is inside the uncapped period.
    organization(&mut admin, "open").await?;
    old_partition(&mut admin, "install_audit_records", 400).await?;
    old_partition(&mut admin, "query_history", 40).await?;
    query_row(&mut admin, 40, 5).await?;
    let mut hk = db.connect(Role::Housekeeping).await?;
    let candidates: Vec<(String, i32)> = sqlx::query_as(
        "SELECT tbl, ((now() AT TIME ZONE 'UTC')::date - day)::integer FROM records_partition_candidates()",
    )
    .fetch_all(&mut hk)
    .await?;
    assert_eq!(
        candidates,
        vec![
            ("install_audit_records".to_owned(), 400),
            ("query_history".to_owned(), 40)
        ]
    );
    assert_eq!(drop_day(&mut hk, "no_such_table", 0).await?, "unknown");
    assert_eq!(drop_day(&mut hk, "query_history", 41).await?, "absent");
    assert_eq!(drop_day(&mut hk, "query_history", 5).await?, "kept");
    assert_eq!(
        drop_day(&mut hk, "install_audit_records", 400).await?,
        "dropped"
    );
    assert!(!attached(&mut admin, "install_audit_records_old400").await?);
    // Not exported: the detach is rolled back, the row is still there.
    assert_eq!(drop_day(&mut hk, "query_history", 40).await?, "unexported");
    assert!(attached(&mut admin, "query_history_old40").await?);
    let (enabled, forced): (bool, bool) = sqlx::query_as(
        "SELECT relrowsecurity, relforcerowsecurity FROM pg_class WHERE relname = 'query_history_old40'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert!(
        enabled && forced,
        "the rolled-back day is not under forced row security"
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM query_history_old40")
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(rows, 1);
    // A cursor behind the row holds it too; one at its position lets the day go.
    admin_sql(
        &mut admin,
        &format!(
            "INSERT INTO system_exports (org_id, workspace_id, table_name, position) \
             VALUES ('{ORG}', '{WS}', 'query_history', 4)"
        ),
    )
    .await?;
    assert_eq!(drop_day(&mut hk, "query_history", 40).await?, "unexported");
    admin_sql(&mut admin, "UPDATE system_exports SET position = 5").await?;
    assert_eq!(drop_day(&mut hk, "query_history", 40).await?, "dropped");
    assert!(!attached(&mut admin, "query_history_old40").await?);
    // One record per dropped day, with its row count, written with the drop.
    let records: Vec<String> = sqlx::query_scalar(
        "SELECT (details->>'table') || ' ' || (details->>'rows') FROM install_audit_records \
         WHERE action = 'records.partition_drop' ORDER BY 1",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(records, ["install_audit_records 0", "query_history 1"]);
    hk.close().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_legal_hold_keeps_and_a_setting_is_clamped_to_its_plan() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    organization(&mut admin, "pro").await?;
    old_partition(&mut admin, "org_audit_records", 500).await?;
    admin_sql(
        &mut admin,
        &format!(
            "INSERT INTO org_retention_settings (org_id, class, days, set_by) VALUES ('{ORG}', 'audit', 3000, 't'); \
             INSERT INTO legal_holds (org_id, id, reason, set_by) VALUES ('{ORG}', gen_random_uuid(), 'r', 't')"
        ),
    )
    .await?;
    let mut hk = db.connect(Role::Housekeeping).await?;
    assert_eq!(drop_day(&mut hk, "org_audit_records", 500).await?, "kept");
    let none: i64 = sqlx::query_scalar("SELECT count(*) FROM records_partition_candidates()")
        .fetch_one(&mut hk)
        .await?;
    assert_eq!(none, 0, "a held organization's table had candidates");
    // Lifted: pro keeps audit 365 days, so the 3000-day setting is read as 365 and 500 days back goes.
    admin_sql(&mut admin, "UPDATE legal_holds SET lifted_at = now()").await?;
    assert_eq!(
        drop_day(&mut hk, "org_audit_records", 500).await?,
        "dropped"
    );
    // The open edition has no bound: the same setting keeps the day.
    old_partition(&mut admin, "org_audit_records", 501).await?;
    admin_sql(&mut admin, "UPDATE organizations SET plan = 'open'").await?;
    assert_eq!(drop_day(&mut hk, "org_audit_records", 501).await?, "kept");
    hk.close().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_hold_being_placed_is_waited_for() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    organization(&mut admin, "pro").await?;
    old_partition(&mut admin, "org_audit_records", 500).await?;
    let mut placing = db.connect_admin().await?;
    let mut tx = placing.begin().await?;
    admin_sql(
        &mut tx,
        &format!(
            "INSERT INTO legal_holds (org_id, id, reason, set_by) VALUES ('{ORG}', gen_random_uuid(), 'r', 't')"
        ),
    )
    .await?;
    let mut hk = db.connect(Role::Housekeeping).await?;
    assert_eq!(drop_day(&mut hk, "org_audit_records", 500).await?, "busy");
    assert!(attached(&mut admin, "org_audit_records_old500").await?);
    tx.commit().await?;
    assert_eq!(drop_day(&mut hk, "org_audit_records", 500).await?, "kept");
    hk.close().await?;
    placing.close().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_hold_waits_for_a_drop_that_has_not_committed() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    organization(&mut admin, "pro").await?;
    old_partition(&mut admin, "org_audit_records", 500).await?;
    let hold = format!(
        "INSERT INTO legal_holds (org_id, id, reason, set_by) VALUES ('{ORG}', gen_random_uuid(), 'r', 't')"
    );
    let mut hk = db.connect(Role::Housekeeping).await?;
    let mut tx = hk.begin().await?;
    assert_eq!(
        drop_day(&mut tx, "org_audit_records", 500).await?,
        "dropped"
    );
    admin_sql(&mut admin, "SET lock_timeout = '1s'").await?;
    assert_eq!(
        sqlstate(admin_sql(&mut admin, &hold).await).as_deref(),
        Some("55P03")
    );
    tx.commit().await?;
    admin_sql(&mut admin, &hold).await?;
    hk.close().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_partition_another_session_reads_is_busy_and_stays() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    old_partition(&mut admin, "install_audit_records", 400).await?;
    let mut reader = db.connect_admin().await?;
    let mut tx = reader.begin().await?;
    admin_sql(
        &mut tx,
        "LOCK TABLE install_audit_records_old400 IN ACCESS SHARE MODE",
    )
    .await?;
    let mut hk = db.connect(Role::Housekeeping).await?;
    assert_eq!(
        drop_day(&mut hk, "install_audit_records", 400).await?,
        "busy"
    );
    tx.rollback().await?;
    assert!(attached(&mut admin, "install_audit_records_old400").await?);
    let records: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM install_audit_records WHERE action = 'records.partition_drop'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(records, 0, "a busy drop left a record");
    assert_eq!(
        drop_day(&mut hk, "install_audit_records", 400).await?,
        "dropped"
    );
    hk.close().await?;
    reader.close().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn only_the_housekeeping_role_may_call_the_two_functions() -> TestResult {
    let db = TestDb::new().await?;
    for role in [Role::App, Role::CrossOrg, Role::Position] {
        let mut conn = db.connect(role).await?;
        for sql in [
            "SELECT count(*) FROM records_partition_candidates()",
            "SELECT records_partition_drop('query_history', '2020-01-01')",
        ] {
            let called = sqlx::query(sql).execute(&mut conn).await;
            assert_eq!(
                sqlstate(called).as_deref(),
                Some("42501"),
                "{}: {sql}",
                role.name()
            );
        }
        conn.close().await?;
    }
    Ok(())
}

/// The UTC day `ago` days back, as `records_partition_candidates()` prints it.
async fn day(admin: &mut PgConnection, ago: i32) -> Result<String, sqlx::Error> {
    sqlx::query_scalar("SELECT ((now() AT TIME ZONE 'UTC')::date - $1::integer)::text")
        .bind(ago)
        .fetch_one(admin)
        .await
}

#[tokio::test]
async fn a_run_drops_oldest_first_and_a_busy_table_waits_for_the_next_run() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    old_partition(&mut admin, "install_audit_records", 401).await?;
    old_partition(&mut admin, "install_audit_records", 400).await?;
    let oldest = Candidate {
        table: "install_audit_records".to_owned(),
        day: day(&mut admin, 401).await?,
    };
    let next = Candidate {
        table: "install_audit_records".to_owned(),
        day: day(&mut admin, 400).await?,
    };
    let mut reader = db.connect_admin().await?;
    let mut tx = reader.begin().await?;
    admin_sql(
        &mut tx,
        "LOCK TABLE install_audit_records_old401 IN ACCESS SHARE MODE",
    )
    .await?;
    let first = partitions::run(&db.store).await?;
    tx.rollback().await?;
    assert_eq!(
        first,
        PartitionRun {
            made: 0,
            tried: vec![(oldest.clone(), DropAnswer::Busy)],
            key_months: vec![DropAnswer::Absent],
            skipped: vec![next.clone()],
        }
    );
    let second = partitions::run(&db.store).await?;
    assert_eq!(
        second.tried,
        vec![(oldest, DropAnswer::Dropped), (next, DropAnswer::Dropped)]
    );
    assert!(second.skipped.is_empty());
    reader.close().await?;
    admin.close().await?;
    Ok(())
}

/// The partition of the last day that is made ahead.
async fn last_day_ahead(admin: &mut PgConnection) -> Result<String, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT 'audit_records_p' || to_char((now() AT TIME ZONE 'UTC')::date + 3, 'YYYYMMDD')",
    )
    .fetch_one(admin)
    .await
}

#[tokio::test]
async fn ensure_makes_a_lost_day_again_on_the_housekeeping_connection() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let last = last_day_ahead(&mut admin).await?;
    admin_sql(&mut admin, &format!("DROP TABLE {last}")).await?;
    let made = partitions::ensure(&db.store).await?;
    assert!(attached(&mut admin, &last).await?);
    let again = partitions::ensure(&db.store).await?;
    // Midnight in between makes one day more.
    if last_day_ahead(&mut admin).await? == last {
        assert_eq!((made, again), (1, 0));
    }
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn the_housekeeping_loop_runs_the_partition_work() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    old_partition(&mut admin, "install_audit_records", 400).await?;
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let mut hk = Housekeeping::new(db.store.clone(), clock, Uuid::new_v4());
    for work in records_work(&db.store, &Arc::new(RecordsCounters::default())) {
        hk.register(work)?;
    }
    hk.start().await?;
    let report = hk.pass().await?;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert!(
        report.finished.contains(&"records.partitions"),
        "{report:?}"
    );
    assert!(!attached(&mut admin, "install_audit_records_old400").await?);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn while_the_install_is_held_days_are_made_and_none_is_dropped() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    old_partition(&mut admin, "install_audit_records", 400).await?;
    let ahead = last_day_ahead(&mut admin).await?;
    admin_sql(&mut admin, &format!("DROP TABLE {ahead}")).await?;
    db.hold(Timestamp::now()).await?;
    let held = partitions::run(&db.store).await?;
    assert!(held.made >= 1 && held.tried.is_empty(), "{held:?}");
    assert!(attached(&mut admin, &ahead).await?);
    assert!(attached(&mut admin, "install_audit_records_old400").await?);
    db.release(Timestamp::now()).await?;
    partitions::run(&db.store).await?;
    assert!(!attached(&mut admin, "install_audit_records_old400").await?);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn two_drops_of_one_day_at_once_answer_dropped_and_absent() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    old_partition(&mut admin, "install_audit_records", 400).await?;
    let mut first = db.connect(Role::Housekeeping).await?;
    let mut tx = first.begin().await?;
    assert_eq!(
        drop_day(&mut tx, "install_audit_records", 400).await?,
        "dropped"
    );
    // The second finds the partition (the first has not committed) and waits for the parent's lock.
    let mut second = db.connect(Role::Housekeeping).await?;
    let waiting = tokio::spawn(async move {
        let answer = drop_day(&mut second, "install_audit_records", 400).await;
        (second, answer)
    });
    // Each poll yields, so the spawned call is sent; it is waiting once a backend waits on a lock.
    let mut waits = 0_i64;
    for _ in 0..2_000 {
        waits = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND datname = current_database()",
        )
        .fetch_one(&mut admin)
        .await?;
        if waits > 0 {
            break;
        }
    }
    assert_eq!(waits, 1, "the second drop never waited for the lock");
    tx.commit().await?;
    let (second, answer) = waiting.await?;
    assert_eq!(answer?, "absent");
    let records: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM install_audit_records WHERE action = 'records.partition_drop'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(records, 1);
    second.close().await?;
    first.close().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_workspace_period_keeps_its_own_days_only() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    // The organization keeps audit 30 days, its workspace 365.
    organization(&mut admin, "open").await?;
    admin_sql(
        &mut admin,
        &format!(
            "INSERT INTO org_retention_settings (org_id, class, days, set_by) VALUES ('{ORG}', 'audit', 30, 't'); \
             INSERT INTO retention_settings (org_id, workspace_id, class, days, set_by) \
             VALUES ('{ORG}', '{WS}', 'audit', 365, 't')"
        ),
    )
    .await?;
    for tbl in [
        "audit_records",
        "org_audit_records",
        "install_audit_records",
    ] {
        old_partition(&mut admin, tbl, 40).await?;
    }
    let mut hk = db.connect(Role::Housekeeping).await?;
    // Workspace settings are not read for an organization table.
    assert_eq!(drop_day(&mut hk, "org_audit_records", 40).await?, "dropped");
    // The workspace's own table keeps the day.
    assert_eq!(drop_day(&mut hk, "audit_records", 40).await?, "kept");
    // The installation's table follows the installation's period (365), never an organization's.
    assert_eq!(
        drop_day(&mut hk, "install_audit_records", 40).await?,
        "kept"
    );
    hk.close().await?;
    admin.close().await?;
    Ok(())
}
