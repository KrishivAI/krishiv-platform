// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `vended_keys` migration (`storage.md` section 4.4, ST6): its month partitions, the drop of a month a year after
//! it ended, who may call the two functions, and that the application role cannot edit or remove a key's record.

use std::error::Error;

use krishiv_platform_store::records::audit::{
    AuditRecord, Outcome, Party, PrincipalKind, RecordTable,
};
use krishiv_platform_store::records::partitions::{self, DropAnswer};
use krishiv_platform_store::records::settings::place_hold;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The SQLSTATE a statement failed with, or `None` when it passed or failed outside the database.
fn sqlstate<T>(result: Result<T, sqlx::Error>) -> Option<String> {
    match result {
        Err(sqlx::Error::Database(e)) => e.code().map(|c| c.into_owned()),
        _ => None,
    }
}

/// The partitions of `vended_keys`, by name, oldest first.
async fn months(conn: &mut PgConnection) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid \
         WHERE i.inhparent = 'vended_keys'::regclass ORDER BY 1",
    )
    .fetch_all(conn)
    .await
}

/// The name of the month `ago` months before this one, and a partition made for it with one key in it.
async fn old_month(conn: &mut PgConnection, ago: i32) -> Result<String, Box<dyn Error>> {
    let (name, from, to): (String, String, String) = sqlx::query_as(
        "SELECT 'vended_keys_p' || to_char(m, 'YYYYMM'), (m AT TIME ZONE 'UTC')::text, \
                ((m + interval '1 month') AT TIME ZONE 'UTC')::text \
         FROM (SELECT date_trunc('month', now() AT TIME ZONE 'UTC') - $1 * interval '1 month' AS m) x",
    )
    .bind(ago)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE TABLE {name} PARTITION OF vended_keys FOR VALUES FROM ('{from}') TO ('{to}'); \
         ALTER TABLE {name} ENABLE ROW LEVEL SECURITY; ALTER TABLE {name} FORCE ROW LEVEL SECURITY; \
         ALTER TABLE {name} OWNER TO krishiv_platform_owner; \
         INSERT INTO vended_keys (org_id, at, key_id, principal_id, object_id, mode, prefix, expires_at, support_id) \
         VALUES (gen_random_uuid(), '{from}', gen_random_uuid(), 'usr_1', 'vol_1', 'read', 'o/x/', \
                 '{from}'::timestamptz + interval '15 minutes', 's')"
    )))
    .execute(&mut *conn)
    .await?;
    Ok(name)
}

#[tokio::test]
async fn the_months_are_last_month_through_two_ahead_and_a_lost_one_is_made_again() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let expected: Vec<String> = sqlx::query_scalar(
        "SELECT 'vended_keys_p' || to_char(date_trunc('month', now() AT TIME ZONE 'UTC') \
                                           + n * interval '1 month', 'YYYYMM') \
         FROM generate_series(-1, 2) n ORDER BY 1",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(months(&mut admin).await?, expected);
    assert_eq!(partitions::ensure(&db.store).await?, 0);
    let lost = expected.last().ok_or("no month")?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP TABLE {lost}")))
        .execute(&mut admin)
        .await?;
    assert_eq!(partitions::ensure(&db.store).await?, 1);
    assert_eq!(months(&mut admin).await?, expected);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_month_is_dropped_with_its_record_a_year_after_it_ended() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let kept_from_the_start = months(&mut admin).await?;
    // Month -13 ended exactly a year before this month began; -12 ended a month less ago.
    let oldest = old_month(&mut admin, 20).await?;
    let due = old_month(&mut admin, 13).await?;
    let kept = old_month(&mut admin, 12).await?;
    let run = partitions::run(&db.store).await?;
    assert_eq!(
        run.key_months,
        [DropAnswer::Dropped, DropAnswer::Dropped, DropAnswer::Absent]
    );
    let left = months(&mut admin).await?;
    assert!(!left.contains(&oldest) && !left.contains(&due), "{left:?}");
    assert!(left.contains(&kept), "{left:?}");
    assert!(kept_from_the_start.iter().all(|m| left.contains(m)));
    let recorded: Vec<(String, i64)> = sqlx::query_as(
        "SELECT 'vended_keys_p' || replace(details->>'partition_month', '-', ''), (details->>'rows')::bigint \
         FROM install_audit_records \
         WHERE action = 'records.partition_drop' AND details->>'table' = 'vended_keys' ORDER BY 1",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(recorded, [(oldest, 1), (due, 1)]);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_held_organizations_month_stays_until_the_hold_is_lifted() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let held = old_month(&mut admin, 20).await?;
    let free = old_month(&mut admin, 13).await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT INTO organizations (id, name, name_key) SELECT org_id, 'Held', 'held' FROM {held}; \
         INSERT INTO legal_holds (org_id, id, reason, set_by) \
         SELECT org_id, gen_random_uuid(), 'a case', 'usr_1' FROM {held}"
    )))
    .execute(&mut admin)
    .await?;
    // The older month is held; the free one behind it still goes. A second run writes no second record.
    let run = partitions::run(&db.store).await?;
    assert_eq!(run.key_months, [DropAnswer::Dropped, DropAnswer::Absent]);
    let run = partitions::run(&db.store).await?;
    assert_eq!(run.key_months, [DropAnswer::Absent]);
    let left = months(&mut admin).await?;
    assert!(left.contains(&held) && !left.contains(&free), "{left:?}");
    let forced: bool = sqlx::query_scalar(
        "SELECT relrowsecurity AND relforcerowsecurity FROM pg_class WHERE relname = $1",
    )
    .bind(&held)
    .fetch_one(&mut admin)
    .await?;
    assert!(forced, "the held month lost its row security");
    sqlx::raw_sql("UPDATE legal_holds SET lifted_at = clock_timestamp()")
        .execute(&mut admin)
        .await?;
    let run = partitions::run(&db.store).await?;
    assert_eq!(run.key_months, [DropAnswer::Dropped, DropAnswer::Absent]);
    assert!(!months(&mut admin).await?.contains(&held));
    let outcomes: Vec<String> = sqlx::query_scalar(
        "SELECT outcome FROM install_audit_records WHERE action = 'records.partition_drop' \
         AND 'vended_keys_p' || replace(details->>'partition_month', '-', '') = $1 ORDER BY at",
    )
    .bind(&held)
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(outcomes, ["denied", "allowed"]);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_drop_waits_for_a_hold_that_is_being_placed() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let month = old_month(&mut admin, 13).await?;
    let org: Uuid = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT org_id FROM {month}")))
        .fetch_one(&mut admin)
        .await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'Held', 'held')")
        .bind(org)
        .execute(&mut admin)
        .await?;
    // A hold placed and not yet committed.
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
    let mut tx = db.store.organization(org).await?;
    place_hold(&mut tx, Uuid::new_v4(), "a case", &who)
        .await?
        .ok_or("no organization")?;
    assert_eq!(
        partitions::drop_key_month(&db.store).await?,
        DropAnswer::Busy
    );
    tx.commit().await?;
    assert_eq!(
        partitions::drop_key_month(&db.store).await?,
        DropAnswer::Absent
    );
    assert!(months(&mut admin).await?.contains(&month));
    admin.close().await?;
    Ok(())
}

/// A drop waits for a transaction that has written a key, and then each new key waits for the drop. A held month asks
/// for no such lock: neither on the run that records the hold nor on the next.
#[tokio::test]
async fn a_held_month_makes_no_key_wait() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let held = old_month(&mut admin, 13).await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT INTO organizations (id, name, name_key) SELECT org_id, 'Held', 'held' FROM {held}; \
         INSERT INTO legal_holds (org_id, id, reason, set_by) \
         SELECT org_id, gen_random_uuid(), 'a case', 'usr_1' FROM {held}"
    )))
    .execute(&mut admin)
    .await?;
    let mut writer = db.connect_admin().await?;
    let mut tx = writer.begin().await?;
    sqlx::query("LOCK TABLE vended_keys IN ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    for _ in 0..2 {
        assert_eq!(
            partitions::drop_key_month(&db.store).await?,
            DropAnswer::Absent
        );
    }
    tx.rollback().await?;
    let denied: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM install_audit_records \
         WHERE action = 'records.partition_drop' AND outcome = 'denied' AND details->>'rows' = '1'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(denied, 1);
    writer.close().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_drop_that_cannot_lock_the_table_answers_busy_and_changes_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let due = old_month(&mut admin, 13).await?;
    let mut reader = db.connect_admin().await?;
    let mut tx = reader.begin().await?;
    sqlx::query("SELECT count(*) FROM vended_keys")
        .execute(&mut *tx)
        .await?;
    assert_eq!(
        partitions::drop_key_month(&db.store).await?,
        DropAnswer::Busy
    );
    assert!(months(&mut admin).await?.contains(&due));
    tx.rollback().await?;
    assert_eq!(
        partitions::drop_key_month(&db.store).await?,
        DropAnswer::Dropped
    );
    reader.close().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn only_the_housekeeping_role_may_call_the_partition_functions() -> TestResult {
    let db = TestDb::new().await?;
    for role in [Role::App, Role::CrossOrg, Role::Position] {
        let mut conn = db.connect(role).await?;
        for call in [
            "SELECT vended_keys_partition_ensure()",
            "SELECT vended_keys_partition_drop()",
        ] {
            let called = sqlx::query(call).execute(&mut conn).await;
            assert_eq!(
                sqlstate(called).as_deref(),
                Some("42501"),
                "{}: {call}",
                role.name()
            );
        }
        conn.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn the_application_role_counts_hand_outs_and_edits_or_deletes_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let org = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO vended_keys (org_id, at, key_id, principal_id, object_id, mode, prefix, expires_at, support_id) \
         VALUES ($1, now(), gen_random_uuid(), 'usr_1', 'vol_1', 'read', 'o/x/', now() + interval '15 minutes', 's')",
    )
    .bind(org)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    for refused in [
        "UPDATE vended_keys SET prefix = 'o/y/'",
        "UPDATE vended_keys SET principal_id = 'usr_2'",
        "UPDATE vended_keys SET expires_at = now() + interval '1 day'",
        "UPDATE vended_keys SET at = now() + interval '1 minute'",
        "DELETE FROM vended_keys",
    ] {
        let mut tx = db.store.organization(org).await?;
        let done = sqlx::query(refused).execute(&mut *tx).await;
        assert_eq!(sqlstate(done).as_deref(), Some("42501"), "{refused}");
        tx.rollback().await?;
    }
    let mut tx = db.store.organization(org).await?;
    let counted =
        sqlx::query("UPDATE vended_keys SET handouts = handouts + 1, last_handed_at = now()")
            .execute(&mut *tx)
            .await?;
    assert_eq!(counted.rows_affected(), 1);
    tx.commit().await?;
    Ok(())
}
