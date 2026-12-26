// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The hourly retention deletes (AU-T8): the period in effect as `records_holder_days()` reads it, what leaves
//! (past the uncapped period, or past the capped one and exported), what is held and counted, the per-holder
//! `retention.apply` record, legal holds, a workspace's own setting, batching, the organization tables, and a plan
//! with no default. On a real Postgres.

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::Arc;

use jiff::Timestamp;
use krishiv_platform_store::queue::housekeeping::{Housekeeping, PassReport, Step, Work};
use krishiv_platform_store::records::audit::{
    AuditRecord, Outcome, Party, PrincipalKind, RecordTable,
};
use krishiv_platform_store::records::counters::RecordsCounters;
use krishiv_platform_store::records::partitions;
use krishiv_platform_store::records::retention::{
    Holder, MAX_DAYS, RETENTION_TABLES, RetentionDeletes, period_in_effect,
};
use krishiv_platform_store::records::settings::place_hold;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::{ManualClock, TestDb};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const ORG: &str = "00000000-0000-0000-0000-000000000001";
const WS_A: &str = "00000000-0000-0000-0000-0000000000a1";
const WS_B: &str = "00000000-0000-0000-0000-0000000000b1";

/// Runs `sql` as the superuser.
async fn admin_sql(admin: &mut PgConnection, sql: &str) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(admin)
        .await
        .map(|_| ())
}

/// `tbl`'s partition of the UTC day `ago` days back, as the migration owner would make it.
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

/// One organization (plan `plan`) with workspaces A and B.
async fn organization(admin: &mut PgConnection, plan: &str) -> Result<(), sqlx::Error> {
    admin_sql(
        admin,
        &format!(
            "INSERT INTO organizations (id, name, name_key, plan) VALUES ('{ORG}', 'o', 'o', '{plan}'); \
             INSERT INTO endpoint_labels (region, label) VALUES ('r', 'wa'), ('r', 'wb'); \
             INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ('{ORG}', '{WS_A}', 'a', 'a', 'wa', 'r'), ('{ORG}', '{WS_B}', 'b', 'b', 'wb', 'r')"
        ),
    )
    .await
}

/// One finished query of workspace `ws`, ended `ago` days back (an hour into the UTC day), at `position`.
async fn query_row(
    admin: &mut PgConnection,
    ws: &str,
    id: &str,
    ago: i32,
    position: Option<i64>,
) -> Result<(), sqlx::Error> {
    let (position, at) = position.map_or(("NULL".to_owned(), "NULL"), |p| (p.to_string(), "now()"));
    admin_sql(
        admin,
        &format!(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
                 member_id, state, ended_by, position, positioned_at) \
             VALUES ('{ORG}', '{ws}', 'c', 's', '{id}', \
                 ((now() AT TIME ZONE 'UTC')::date - {ago})::timestamp AT TIME ZONE 'UTC' + interval '1 hour', \
                 'm', 'finished', 'platform', {position}, {at})"
        ),
    )
    .await
}

/// The query ids left in `query_history`, sorted.
async fn queries_left(admin: &mut PgConnection) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT query_id FROM query_history ORDER BY query_id")
        .fetch_all(admin)
        .await
}

/// The `details` (as `jsonb` prints them) of every `retention.apply` record of `table`, oldest first.
async fn apply_records(admin: &mut PgConnection, table: &str) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT details::text FROM {table} WHERE action = 'retention.apply' ORDER BY at"
    )))
    .fetch_all(admin)
    .await
}

/// One housekeeping pass of `work` alone; the pass's report.
async fn pass(db: &TestDb, work: &Arc<RetentionDeletes>) -> Result<PassReport, Box<dyn Error>> {
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let mut hk = Housekeeping::new(db.store.clone(), clock, Uuid::new_v4());
    hk.register(Arc::clone(work) as Arc<dyn Work>)?;
    hk.start().await?;
    Ok(hk.pass().await?)
}

/// One housekeeping run of a new retention work (batch `batch`), counting into `counters`; it must finish.
async fn run(db: &TestDb, counters: &Arc<RecordsCounters>, batch: i64) -> TestResult {
    let work = Arc::new(RetentionDeletes::with_batch(Arc::clone(counters), batch));
    let report = pass(db, &work).await?;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.finished, ["records.retention"]);
    Ok(())
}

/// One more organization `org` (plan `plan`) with one workspace `ws` on endpoint label `label`.
async fn another_organization(
    admin: &mut PgConnection,
    org: &str,
    ws: &str,
    plan: &str,
    label: &str,
) -> Result<(), sqlx::Error> {
    admin_sql(
        admin,
        &format!(
            "INSERT INTO organizations (id, name, name_key, plan) VALUES ('{org}', '{label}', '{label}', '{plan}'); \
             INSERT INTO endpoint_labels (region, label) VALUES ('r', '{label}'); \
             INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ('{org}', '{ws}', '{label}', '{label}', '{label}', 'r')"
        ),
    )
    .await
}

/// A finished query of `org`'s workspace `ws`, ended `ago` days back, never exported.
async fn org_query_row(
    admin: &mut PgConnection,
    org: &str,
    ws: &str,
    id: &str,
    ago: i32,
) -> Result<(), sqlx::Error> {
    admin_sql(
        admin,
        &format!(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
                 member_id, state, ended_by) \
             VALUES ('{org}', '{ws}', 'c', 's', '{id}', \
                 ((now() AT TIME ZONE 'UTC')::date - {ago})::timestamp AT TIME ZONE 'UTC' + interval '1 hour', \
                 'm', 'finished', 'platform')"
        ),
    )
    .await
}

/// Marks the run's queue row due again, so another housekeeping loop runs it.
async fn due_again(admin: &mut PgConnection) -> Result<(), sqlx::Error> {
    admin_sql(
        admin,
        "UPDATE queue_tasks SET due_at = now() - interval '1 minute' WHERE name = 'records.retention'",
    )
    .await
}

#[tokio::test]
async fn the_deletes_know_every_table_of_the_partitioned_list() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let listed: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT tbl, class, holder, partition_column, export_cursor FROM records_partitioned_tables \
         WHERE holder <> 'install' ORDER BY tbl",
    )
    .fetch_all(&mut admin)
    .await?;
    let mut known: Vec<(String, String, String, String, String)> = RETENTION_TABLES
        .iter()
        .map(|t| {
            let holder = match t.holder {
                Holder::Workspace => "workspace",
                Holder::Organization => "organization",
            };
            (
                t.name.to_owned(),
                t.class.to_owned(),
                holder.to_owned(),
                t.partition_column.to_owned(),
                if t.exported { holder } else { "none" }.to_owned(),
            )
        })
        .collect();
    known.sort();
    assert_eq!(listed, known);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn the_period_in_effect_is_records_holder_days_uncapped() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    organization(&mut admin, "open").await?;
    admin_sql(
        &mut admin,
        &format!(
            "INSERT INTO org_retention_settings (org_id, class, days, set_by) VALUES \
                 ('{ORG}', 'history', 400, 'p'), ('{ORG}', 'audit', 100, 'p'); \
             INSERT INTO retention_settings (org_id, workspace_id, class, days, set_by) VALUES \
                 ('{ORG}', '{WS_A}', 'history', 10, 'p'), ('{ORG}', '{WS_A}', 'samples', 900, 'p')"
        ),
    )
    .await?;
    let org = Uuid::parse_str(ORG)?;
    for plan in ["open", "trial", "pro", "ultra", "enterprise", "hold"] {
        if plan == "hold" {
            admin_sql(
                &mut admin,
                &format!("INSERT INTO legal_holds (org_id, id, reason, set_by) VALUES ('{ORG}', gen_random_uuid(), 'r', 'p')"),
            )
            .await?;
        } else {
            admin_sql(
                &mut admin,
                &format!("UPDATE organizations SET plan = '{plan}'"),
            )
            .await?;
        }
        for ws in [None, Some(WS_A), Some(WS_B)] {
            let mut expected = BTreeMap::new();
            for class in ["audit", "history", "usage", "samples"] {
                let days: Option<i32> = sqlx::query_scalar(
                    "SELECT coalesce(max(w.days) FILTER (WHERE w.workspace_id = $2::uuid), \
                                     max(w.days) FILTER (WHERE w.workspace_id IS NULL)) \
                     FROM records_holder_days($1, 'workspace', false) w",
                )
                .bind(class)
                .bind(ws)
                .fetch_one(&mut admin)
                .await?;
                expected.insert(class.to_owned(), days);
            }
            let mut tx = db.store.cross_organization().await?;
            let found =
                period_in_effect(&mut tx, org, ws.map(Uuid::parse_str).transpose()?).await?;
            tx.rollback().await?;
            assert_eq!(found, Some(expected), "plan {plan}, workspace {ws:?}");
        }
    }
    let mut tx = db.store.cross_organization().await?;
    assert_eq!(period_in_effect(&mut tx, Uuid::new_v4(), None).await?, None);
    tx.rollback().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn rows_past_the_period_or_exported_leave_and_the_rest_are_held_and_counted() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    // The open edition: history 90 days, 30 of them in Postgres.
    organization(&mut admin, "open").await?;
    old_partition(&mut admin, "query_history", 100).await?;
    old_partition(&mut admin, "query_history", 40).await?;
    query_row(&mut admin, WS_A, "a-past", 100, Some(50)).await?;
    query_row(&mut admin, WS_A, "a-exported", 40, Some(5)).await?;
    query_row(&mut admin, WS_A, "a-past-cursor", 40, Some(20)).await?;
    query_row(&mut admin, WS_A, "a-unstamped", 40, None).await?;
    query_row(&mut admin, WS_A, "a-recent", 5, Some(1)).await?;
    // Workspace B has no cursor row: it has exported nothing.
    query_row(&mut admin, WS_B, "b-old", 40, Some(1)).await?;
    admin_sql(
        &mut admin,
        &format!(
            "INSERT INTO system_exports (org_id, workspace_id, table_name, position) \
             VALUES ('{ORG}', '{WS_A}', 'query_history', 10)"
        ),
    )
    .await?;
    let counters = Arc::new(RecordsCounters::default());
    run(&db, &counters, 1_000).await?;
    assert_eq!(
        queries_left(&mut admin).await?,
        ["a-past-cursor", "a-recent", "a-unstamped", "b-old"]
    );
    let records = apply_records(&mut admin, "audit_records").await?;
    assert_eq!(records, [r#"{"rows": {"query_history": 2}}"#]);
    let workspace: Uuid = sqlx::query_scalar(
        "SELECT workspace_id FROM audit_records WHERE action = 'retention.apply'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(workspace, Uuid::parse_str(WS_A)?);
    let counts = counters.snapshot();
    assert_eq!(counts.rows_deleted, BTreeMap::from([("history", 2)]));
    assert_eq!(
        counts.held_unexported,
        BTreeMap::from([
            ("audit_records", 0),
            ("org_audit_records", 0),
            ("lineage_events", 0),
            ("query_history", 3)
        ])
    );
    assert!(counts.default_missing.is_empty());
    // Once the cursor passes them, the held rows leave on the next run and the gauge drops.
    admin_sql(
        &mut admin,
        &format!(
            "UPDATE system_exports SET position = 100; \
             INSERT INTO system_exports (org_id, workspace_id, table_name, position) \
             VALUES ('{ORG}', '{WS_B}', 'query_history', 100)"
        ),
    )
    .await?;
    due_again(&mut admin).await?;
    run(&db, &counters, 1_000).await?;
    assert_eq!(queries_left(&mut admin).await?, ["a-recent", "a-unstamped"]);
    let counts = counters.snapshot();
    assert_eq!(counts.rows_deleted, BTreeMap::from([("history", 4)]));
    assert_eq!(counts.held_unexported.get("query_history"), Some(&1));
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn agent_activity_leaves_after_the_audit_period_without_an_export() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    // The open edition keeps audit rows 365 days; this table has no export to wait for.
    organization(&mut admin, "open").await?;
    old_partition(&mut admin, "agent_activity", 400).await?;
    old_partition(&mut admin, "agent_activity", 40).await?;
    for (call, ago) in [("past", 400), ("kept", 40), ("recent", 2)] {
        admin_sql(
            &mut admin,
            &format!(
                "INSERT INTO agent_activity (org_id, workspace_id, event_time, call_id, principal_id, \
                     principal_name, principal_kind, surface, tool, tool_class, vocabulary_version, \
                     inputs_redacted, outcome, latency_ms, support_id) \
                 VALUES ('{ORG}', '{WS_A}', now() - interval '{ago} days', '{call}', 'p', 'p', 'person', \
                     'platform_mcp', 'run_query', 'read', '1', '{{}}', 'ok', 1, 's')"
            ),
        )
        .await?;
    }
    let counters = Arc::new(RecordsCounters::default());
    run(&db, &counters, 1_000).await?;
    let left: Vec<String> =
        sqlx::query_scalar("SELECT call_id FROM agent_activity ORDER BY call_id")
            .fetch_all(&mut admin)
            .await?;
    assert_eq!(left, ["kept", "recent"]);
    assert_eq!(
        counters.snapshot().rows_deleted,
        BTreeMap::from([("audit", 1)])
    );
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_workspace_setting_and_a_legal_hold_keep_rows() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    organization(&mut admin, "open").await?;
    old_partition(&mut admin, "query_history", 10).await?;
    admin_sql(
        &mut admin,
        &format!(
            "INSERT INTO org_retention_settings (org_id, class, days, set_by) VALUES ('{ORG}', 'history', 5, 'p'); \
             INSERT INTO retention_settings (org_id, workspace_id, class, days, set_by) \
             VALUES ('{ORG}', '{WS_B}', 'history', 60, 'p'); \
             INSERT INTO legal_holds (org_id, id, reason, set_by) VALUES ('{ORG}', gen_random_uuid(), 'r', 'p')"
        ),
    )
    .await?;
    query_row(&mut admin, WS_A, "a", 10, Some(1)).await?;
    query_row(&mut admin, WS_B, "b", 10, Some(1)).await?;
    let counters = Arc::new(RecordsCounters::default());
    run(&db, &counters, 1_000).await?;
    assert_eq!(queries_left(&mut admin).await?, ["a", "b"]);
    assert!(apply_records(&mut admin, "audit_records").await?.is_empty());
    admin_sql(&mut admin, "UPDATE legal_holds SET lifted_at = now()").await?;
    due_again(&mut admin).await?;
    run(&db, &counters, 1_000).await?;
    // A keeps 5 days (past its uncapped period: no export needed); B keeps 60.
    assert_eq!(queries_left(&mut admin).await?, ["b"]);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_delete_step_waits_for_a_hold_being_placed_and_then_deletes_nothing_it_holds()
-> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    organization(&mut admin, "open").await?;
    old_partition(&mut admin, "query_history", 100).await?;
    query_row(&mut admin, WS_A, "a-past", 100, Some(1)).await?;
    query_row(&mut admin, WS_B, "b-past", 100, Some(2)).await?;
    // The hold is placed and not yet committed: no other transaction sees its row.
    let mut who = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        "caller.set",
        Outcome::Allowed,
    );
    who.principal = Some(Party {
        id: "p_1",
        name: None,
        kind: PrincipalKind::Person,
    });
    let mut placing = db.store.organization(Uuid::parse_str(ORG)?).await?;
    place_hold(&mut placing, Uuid::new_v4(), "case 7", &who)
        .await?
        .ok_or("no organization")?;
    let placing_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *placing)
        .await?;
    let watched = async {
        // A step is blocked by the placement in Postgres itself, within a bound; then the hold commits.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let blocked: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid))",
            )
            .bind(placing_pid)
            .fetch_one(&mut admin)
            .await?;
            if blocked > 0 {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("the delete step never waited for the hold".into());
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        placing.commit().await?;
        Ok::<(), Box<dyn Error>>(())
    };
    let counters = Arc::new(RecordsCounters::default());
    let (ran, watched) = tokio::join!(run(&db, &counters, 1_000), watched);
    watched?;
    ran?;
    assert_eq!(queries_left(&mut admin).await?, ["a-past", "b-past"]);
    assert!(apply_records(&mut admin, "audit_records").await?.is_empty());
    let counts = counters.snapshot();
    assert!(counts.rows_deleted.is_empty(), "{:?}", counts.rows_deleted);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_full_batch_takes_another_step_with_its_own_record() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    organization(&mut admin, "trial").await?;
    for (i, ago) in [3, 4, 5].into_iter().enumerate() {
        query_row(&mut admin, WS_A, &format!("q{i}"), ago, None).await?;
    }
    let counters = Arc::new(RecordsCounters::default());
    run(&db, &counters, 2).await?;
    assert!(queries_left(&mut admin).await?.is_empty());
    let records = apply_records(&mut admin, "audit_records").await?;
    assert_eq!(
        records,
        [
            r#"{"rows": {"query_history": 2}}"#,
            r#"{"rows": {"query_history": 1}}"#
        ]
    );
    assert_eq!(
        counters.snapshot().rows_deleted,
        BTreeMap::from([("history", 3)])
    );
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn organization_rows_follow_the_organization_period() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    organization(&mut admin, "open").await?;
    admin_sql(
        &mut admin,
        &format!(
            "INSERT INTO org_retention_settings (org_id, class, days, set_by) VALUES ('{ORG}', 'audit', 2, 'p'); \
             INSERT INTO retention_settings (org_id, workspace_id, class, days, set_by) \
             VALUES ('{ORG}', '{WS_A}', 'audit', 300, 'p'); \
             INSERT INTO org_audit_records (org_id, at, id, source, action, outcome) VALUES \
                 ('{ORG}', now() - interval '5 days', gen_random_uuid(), 'platform', 'organization.update', 'allowed'), \
                 ('{ORG}', now() - interval '1 hour', gen_random_uuid(), 'platform', 'organization.update', 'allowed')"
        ),
    )
    .await?;
    let counters = Arc::new(RecordsCounters::default());
    run(&db, &counters, 1_000).await?;
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM org_audit_records WHERE action = 'organization.update'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(left, 1);
    assert_eq!(
        apply_records(&mut admin, "org_audit_records").await?,
        [r#"{"rows": {"org_audit_records": 1}}"#]
    );
    assert_eq!(
        counters.snapshot().rows_deleted,
        BTreeMap::from([("audit", 1)])
    );
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_plan_with_no_default_keeps_its_rows_and_is_counted_once_a_run() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    organization(&mut admin, "trial").await?;
    admin_sql(
        &mut admin,
        "DELETE FROM records_retention_defaults WHERE plan = 'trial' AND class = 'history'",
    )
    .await?;
    query_row(&mut admin, WS_A, "a", 3, None).await?;
    let counters = Arc::new(RecordsCounters::default());
    run(&db, &counters, 1_000).await?;
    assert_eq!(queries_left(&mut admin).await?, ["a"]);
    due_again(&mut admin).await?;
    run(&db, &counters, 1_000).await?;
    assert_eq!(
        counters.snapshot().default_missing,
        BTreeMap::from([("trial", 2)])
    );
    admin.close().await?;
    Ok(())
}

const ORG_T: &str = "00000000-0000-0000-0000-000000000002";
const WS_T: &str = "00000000-0000-0000-0000-0000000000c1";
const ORG_P: &str = "00000000-0000-0000-0000-000000000003";
const WS_P: &str = "00000000-0000-0000-0000-0000000000d1";

#[tokio::test]
async fn one_run_serves_every_organization_of_the_cell_by_its_own_plan() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    another_organization(&mut admin, ORG_T, WS_T, "trial", "t").await?;
    another_organization(&mut admin, ORG_P, WS_P, "pro", "p").await?;
    org_query_row(&mut admin, ORG_T, WS_T, "trial", 3).await?;
    org_query_row(&mut admin, ORG_P, WS_P, "pro", 3).await?;
    let counters = Arc::new(RecordsCounters::default());
    run(&db, &counters, 1_000).await?;
    // The trial keeps a day; Pro keeps history 30 days.
    assert_eq!(queries_left(&mut admin).await?, ["pro"]);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_failing_holder_is_skipped_counted_and_the_run_still_finishes() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    another_organization(&mut admin, ORG_T, WS_T, "trial", "t").await?;
    another_organization(&mut admin, ORG_P, WS_P, "trial", "p").await?;
    org_query_row(&mut admin, ORG_T, WS_T, "t1", 3).await?;
    org_query_row(&mut admin, ORG_P, WS_P, "p1", 3).await?;
    // The first organization's workspace fails every delete (it comes first in the run's order).
    admin_sql(
        &mut admin,
        &format!(
            "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
                 IF OLD.workspace_id = '{WS_T}' THEN RAISE EXCEPTION 'refused'; END IF; RETURN OLD; END $$; \
             CREATE TRIGGER refuse BEFORE DELETE ON query_history FOR EACH ROW EXECUTE FUNCTION refuse()"
        ),
    )
    .await?;
    let counters = Arc::new(RecordsCounters::default());
    let work = Arc::new(RetentionDeletes::new(Arc::clone(&counters)));
    let report = pass(&db, &work).await?;
    // The run finishes: the failure is counted, not a failed run, so the work is due in one period, not after
    // the loop's one-minute retry.
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.finished, ["records.retention"]);
    let counts = counters.snapshot();
    assert_eq!(counts.holder_failures, 1);
    assert!(
        counts
            .last_holder_failure
            .as_deref()
            .is_some_and(|e| e.contains(WS_T)),
        "{counts:?}"
    );
    let due_in_minutes: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM due_at - now())::float8 / 60 FROM queue_tasks WHERE name = 'records.retention'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert!(
        due_in_minutes > 50.0,
        "due again in {due_in_minutes} minutes"
    );
    // The other organization was served, and its count applied; the failed holder's rows are there.
    assert_eq!(queries_left(&mut admin).await?, ["t1"]);
    assert_eq!(
        counters.snapshot().rows_deleted,
        BTreeMap::from([("history", 1)])
    );
    // Fixed: the next run serves the holder.
    admin_sql(
        &mut admin,
        "DROP TRIGGER refuse ON query_history; DROP FUNCTION refuse()",
    )
    .await?;
    org_query_row(&mut admin, ORG_P, WS_P, "p2", 3).await?;
    due_again(&mut admin).await?;
    let report = pass(&db, &work).await?;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert!(queries_left(&mut admin).await?.is_empty());
    let counts = counters.snapshot();
    assert_eq!(counts.rows_deleted, BTreeMap::from([("history", 3)]));
    assert_eq!(counts.holder_failures, 1);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_very_long_setting_keeps_rows_and_stops_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    organization(&mut admin, "open").await?;
    another_organization(&mut admin, ORG_T, WS_T, "trial", "t").await?;
    old_partition(&mut admin, "query_history", 40).await?;
    old_partition(&mut admin, "audit_records", 40).await?;
    admin_sql(
        &mut admin,
        &format!(
            "INSERT INTO org_retention_settings (org_id, class, days, set_by) \
             VALUES ('{ORG}', 'history', 3000000, 'p'), ('{ORG}', 'audit', 3000000, 'p')"
        ),
    )
    .await?;
    query_row(&mut admin, WS_A, "a", 40, None).await?;
    org_query_row(&mut admin, ORG_T, WS_T, "t", 3).await?;
    let counters = Arc::new(RecordsCounters::default());
    run(&db, &counters, 1_000).await?;
    // The long setting keeps its row; the other organization's run went on.
    assert_eq!(queries_left(&mut admin).await?, ["a"]);
    // The SQL reader clamps to the same bound as the deletes' reader.
    let read: Option<i32> = sqlx::query_scalar(
        "SELECT days FROM records_holder_days('history', 'organization', false) WHERE org_id = $1::uuid",
    )
    .bind(ORG)
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(read, Some(MAX_DAYS));
    // The partition functions answer instead of failing: audit is never capped, so its day 40 is no candidate
    // and its drop is kept.
    let report = partitions::run(&db.store).await?;
    assert!(
        report.tried.iter().all(|(c, _)| c.table != "audit_records"),
        "{report:?}"
    );
    let mut hk = db.connect(Role::Housekeeping).await?;
    let answer: String = sqlx::query_scalar(
        "SELECT records_partition_drop('audit_records', (now() AT TIME ZONE 'UTC')::date - 40)",
    )
    .fetch_one(&mut hk)
    .await?;
    assert_eq!(answer, "kept");
    hk.close().await?;
    admin.close().await?;
    Ok(())
}

/// Runs one step of `work` in its own cross-organization transaction and commits it, as the loop does after a
/// fence (the fence itself does not matter here: the work reads the claim's epoch from its row).
async fn step(db: &TestDb, work: &RetentionDeletes) -> Result<Step, Box<dyn Error>> {
    let mut tx = db.store.cross_organization().await?;
    let step = work.run(&mut tx, Timestamp::now()).await?;
    tx.commit().await?;
    Ok(step)
}

#[tokio::test]
async fn a_new_claim_in_the_middle_of_a_run_starts_at_the_first_holder() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    // Two trial organizations (1 day), T before P in the run's order; P on the open plan holds a 40-day row.
    another_organization(&mut admin, ORG_T, WS_T, "trial", "t").await?;
    another_organization(&mut admin, ORG_P, WS_P, "open", "p").await?;
    old_partition(&mut admin, "query_history", 40).await?;
    org_query_row(&mut admin, ORG_T, WS_T, "t1", 3).await?;
    org_query_row(&mut admin, ORG_T, WS_T, "t2", 4).await?;
    org_query_row(&mut admin, ORG_P, WS_P, "p-held", 40).await?;
    let counters = Arc::new(RecordsCounters::default());
    let work = Arc::new(RetentionDeletes::with_batch(Arc::clone(&counters), 1));
    // The work's queue row, as the loop's start makes it.
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let mut hk = Housekeeping::new(db.store.clone(), clock, Uuid::new_v4());
    hk.register(Arc::clone(&work) as Arc<dyn Work>)?;
    hk.start().await?;
    // The first claim: T's organization tables (nothing), then one row of T's workspace (a full batch of 1).
    assert_eq!(step(&db, &work).await?, Step::More);
    assert_eq!(step(&db, &work).await?, Step::More);
    assert_eq!(queries_left(&mut admin).await?, ["p-held", "t1"]);
    // A record of T's organization lands, then another copy takes the work over: the epoch rises.
    admin_sql(
        &mut admin,
        &format!(
            "INSERT INTO org_audit_records (org_id, at, id, source, action, outcome) \
             VALUES ('{ORG_T}', now() - interval '3 days', gen_random_uuid(), 'platform', 'organization.update', 'allowed'); \
             UPDATE queue_tasks SET epoch = epoch + 1 WHERE name = 'records.retention'"
        ),
    )
    .await?;
    let mut steps = 0;
    while step(&db, &work).await? == Step::More {
        steps += 1;
        assert!(steps < 50, "the run never ended");
    }
    // The new claim began at the first holder: T's organization record is gone, as is every trial row.
    let org_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM org_audit_records WHERE action = 'organization.update'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(
        org_rows, 0,
        "the new claim did not start at the first holder"
    );
    assert_eq!(queries_left(&mut admin).await?, ["p-held"]);
    let counts = counters.snapshot();
    // The step committed before the take-over is not counted (a documented undercount); every later one once.
    assert_eq!(
        counts.rows_deleted,
        BTreeMap::from([("audit", 1), ("history", 1)])
    );
    // P's held row is counted once, not once per claim.
    assert_eq!(counts.held_unexported.get("query_history"), Some(&1));
    admin.close().await?;
    Ok(())
}

/// Lineage events carry the start of their day, so a whole day ties: a full batch still ends at `batch` rows, and
/// the rule for exported rows is the one of every other table (LI-1a).
#[tokio::test]
async fn lineage_events_of_one_day_leave_in_batches() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    organization(&mut admin, "open").await?;
    old_partition(&mut admin, "lineage_events", 100).await?;
    old_partition(&mut admin, "lineage_events", 40).await?;
    // Five rows past every period; of the three past the plan's only, one is exported.
    for (ago, position) in [
        (100, 1),
        (100, 2),
        (100, 3),
        (100, 4),
        (100, 5),
        (40, 10),
        (40, 11),
        (40, 12),
    ] {
        admin_sql(
            &mut admin,
            &format!(
                "INSERT INTO lineage_events (org_id, workspace_id, id, at, day, kind, event_source, event_key, \
                     source_node, source_kind, source_text, target_node, target_kind, target_text, principal_id, \
                     principal_kind, is_copy, position, positioned_at) \
                 SELECT '{ORG}', '{WS_A}', gen_random_uuid(), d + interval '1 hour', d, 'ingest', 'ingest', \
                     'k{position}', 'path:a', 'path', 'a', 'path:b', 'path', 'b', 'p', 'service', false, \
                     {position}, now() \
                 FROM (SELECT ((now() AT TIME ZONE 'UTC')::date - {ago})::timestamp AT TIME ZONE 'UTC') AS f (d)"
            ),
        )
        .await?;
    }
    admin_sql(
        &mut admin,
        &format!(
            "INSERT INTO system_exports (org_id, workspace_id, table_name, position) \
             VALUES ('{ORG}', '{WS_A}', 'lineage_events', 10)"
        ),
    )
    .await?;
    let counters = Arc::new(RecordsCounters::default());
    run(&db, &counters, 2).await?;
    let left: Vec<i64> =
        sqlx::query_scalar("SELECT position FROM lineage_events ORDER BY position")
            .fetch_all(&mut admin)
            .await?;
    assert_eq!(left, [11, 12]);
    assert_eq!(
        counters.snapshot().held_unexported.get("lineage_events"),
        Some(&2)
    );
    let records = apply_records(&mut admin, "audit_records").await?;
    assert_eq!(
        records,
        [
            r#"{"rows": {"lineage_events": 2}}"#,
            r#"{"rows": {"lineage_events": 2}}"#,
            r#"{"rows": {"lineage_events": 2}}"#
        ]
    );
    Ok(())
}
