// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The backup role (what it may read, that it writes nothing, how it is made and refused) and the backup tables.

use std::error::Error;

use krishiv_platform_store::StoreError;
use krishiv_platform_store::migrate::migrate;
use krishiv_platform_store::roles::{BOOTSTRAP_SQL, Role, role_faults};
use krishiv_platform_testkit::{TEST_RELEASE, TestDb};
use sqlx::{Connection, Executor, PgConnection};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const DENIED: Option<&str> = Some("42501");
const CHECK_VIOLATION: Option<&str> = Some("23514");
const UNIQUE_VIOLATION: Option<&str> = Some("23505");

fn sqlstate<T>(result: Result<T, sqlx::Error>) -> Option<String> {
    match result {
        Err(sqlx::Error::Database(e)) => e.code().map(|c| c.into_owned()),
        _ => None,
    }
}

async fn backup_role_exists(conn: &mut PgConnection) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)")
        .bind(Role::Backup.name())
        .fetch_one(conn)
        .await
}

#[tokio::test]
async fn the_backup_role_reads_rows_of_every_organization_and_writes_nothing() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    for name in ["one", "two"] {
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
            .bind(Uuid::new_v4())
            .bind(name)
            .execute(&mut admin)
            .await?;
    }
    admin.close().await?;

    let mut backup = db.connect(Role::Backup).await?;
    // No organization is set on this session, so a role under the policies would see no row.
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM organizations")
        .fetch_one(&mut backup)
        .await?;
    assert_eq!(seen, 2, "a policy hid rows from the backup role");
    let unreadable: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_class c WHERE c.relnamespace = 'public'::regnamespace \
         AND c.relkind IN ('r', 'p', 'v', 'm', 'S') AND NOT CASE WHEN c.relkind = 'S' \
             THEN has_sequence_privilege(c.oid, 'SELECT') ELSE has_table_privilege(c.oid, 'SELECT') END",
    )
    .fetch_all(&mut backup)
    .await?;
    assert!(unreadable.is_empty(), "not readable: {unreadable:?}");
    // Not wanted, but it comes with pg_read_all_data: the reason the bootstrap gives the role no login, and the
    // warning in docs/reference/install.md. If this changes, both can.
    let hashes: bool =
        sqlx::query_scalar("SELECT has_table_privilege('pg_catalog.pg_authid', 'SELECT')")
            .fetch_one(&mut backup)
            .await?;
    assert!(hashes, "pg_read_all_data no longer reads pg_authid");
    let writable: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_class c WHERE c.relnamespace = 'public'::regnamespace \
         AND c.relkind IN ('r', 'p', 'v', 'm') \
         AND (has_table_privilege(c.oid, 'INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER') \
              OR has_any_column_privilege(c.oid, 'INSERT, UPDATE, REFERENCES'))",
    )
    .fetch_all(&mut backup)
    .await?;
    assert!(writable.is_empty(), "writable: {writable:?}");
    // A definer function runs with its owner's rights, so one the role may call would be a way to write.
    let callable: Vec<String> = sqlx::query_scalar(
        "SELECT p.oid::regprocedure::text FROM pg_proc p WHERE p.pronamespace = 'public'::regnamespace \
         AND p.prosecdef AND has_function_privilege(p.oid, 'EXECUTE')",
    )
    .fetch_all(&mut backup)
    .await?;
    assert!(callable.is_empty(), "definer functions: {callable:?}");
    for statement in [
        "DELETE FROM organizations",
        "UPDATE backup_schedule SET keep = 1",
        "INSERT INTO backups (id, target, requested_by) VALUES (gen_random_uuid(), 't', gen_random_uuid())",
        "CREATE TABLE public.made_by_backup (a int)",
        "CREATE ROLE made_by_backup",
        "SET ROLE krishiv_platform_owner",
    ] {
        assert_eq!(
            sqlstate(backup.execute(statement).await).as_deref(),
            DENIED,
            "{statement}"
        );
    }
    backup.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_backup_role_with_other_rights_is_a_fault() -> TestResult {
    // Each in a transaction that is rolled back; the lock on the role's row would fail another test's bootstrap.
    let db = TestDb::altering_roles().await?;
    let mut admin = db.connect_admin().await?;
    assert_eq!(role_faults(&mut admin).await?, Vec::<String>::new());
    for (change, fault) in [
        (
            "ALTER ROLE krishiv_platform_backup SUPERUSER",
            "a superuser",
        ),
        (
            "ALTER ROLE krishiv_platform_backup NOBYPASSRLS",
            "does not bypass row security",
        ),
        (
            "ALTER ROLE krishiv_platform_backup CREATEROLE",
            "may create roles",
        ),
        (
            "ALTER ROLE krishiv_platform_backup CREATEDB",
            "may create databases",
        ),
        (
            "ALTER ROLE krishiv_platform_backup REPLICATION",
            "a replication role",
        ),
        (
            "REVOKE pg_read_all_data FROM krishiv_platform_backup",
            "does not inherit pg_read_all_data",
        ),
        (
            "GRANT pg_read_all_data TO krishiv_platform_backup WITH INHERIT FALSE",
            "does not inherit pg_read_all_data",
        ),
        (
            "GRANT pg_read_all_data TO krishiv_platform_backup WITH ADMIN TRUE",
            "may grant pg_read_all_data",
        ),
        (
            "GRANT pg_monitor TO krishiv_platform_backup",
            "a member of a role other than pg_read_all_data",
        ),
        (
            "CREATE TABLE owned (id int); ALTER TABLE owned OWNER TO krishiv_platform_backup; \
             REVOKE ALL ON owned FROM krishiv_platform_backup",
            "owns objects",
        ),
        (
            "GRANT INSERT ON backup_schedule TO krishiv_platform_backup",
            "may write to a table or a sequence",
        ),
        (
            "GRANT UPDATE (keep) ON backup_schedule TO krishiv_platform_backup",
            "may write to a table or a sequence",
        ),
        (
            "GRANT DELETE ON backup_schedule TO PUBLIC",
            "may write to a table or a sequence",
        ),
        (
            "GRANT USAGE ON SEQUENCE outbox_position TO krishiv_platform_backup",
            "may write to a table or a sequence",
        ),
    ] {
        let mut tx = admin.begin().await?;
        tx.execute(change).await?;
        let found = role_faults(&mut tx).await?;
        tx.rollback().await?;
        assert_eq!(
            found,
            [format!("krishiv_platform_backup: {fault}")],
            "{change}"
        );
    }
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn migrate_accepts_no_backup_role_and_refuses_an_altered_one() -> TestResult {
    // The role is altered and dropped for real, since migrate uses its own session. The bootstrap of the next
    // `TestDb` makes a dropped role again.
    let db = TestDb::altering_roles().await?;
    let mut admin = db.connect_admin().await?;
    admin
        .execute("ALTER ROLE krishiv_platform_backup CREATEROLE")
        .await?;
    let altered = migrate(&db.options(Role::Owner), TEST_RELEASE, TEST_RELEASE).await;
    admin.execute("DROP ROLE krishiv_platform_backup").await?;
    let absent = migrate(&db.options(Role::Owner), TEST_RELEASE, TEST_RELEASE).await;
    admin.execute(BOOTSTRAP_SQL).await?;
    let made = backup_role_exists(&mut admin).await?;
    let faults = role_faults(&mut admin).await?;
    admin.close().await?;
    assert!(
        matches!(&altered, Err(StoreError::Schema(text))
            if text.contains("krishiv_platform_backup: may create roles")),
        "{altered:?}"
    );
    absent?;
    assert!(
        made,
        "the bootstrap did not add the role to a cluster with the five"
    );
    assert_eq!(faults, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn the_bootstrap_makes_a_backup_role_that_cannot_log_in() -> TestResult {
    let db = TestDb::altering_roles().await?;
    let mut admin = db.connect_admin().await?;
    let mut tx = admin.begin().await?;
    tx.execute("DROP ROLE krishiv_platform_backup").await?;
    tx.execute(BOOTSTRAP_SQL).await?;
    let (login, password): (bool, bool) = sqlx::query_as(
        "SELECT rolcanlogin, rolpassword IS NOT NULL FROM pg_authid WHERE rolname = $1",
    )
    .bind(Role::Backup.name())
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    admin.close().await?;
    assert_eq!((login, password), (false, false));
    Ok(())
}

#[tokio::test]
async fn an_admin_without_the_rights_makes_no_backup_role_and_no_error() -> TestResult {
    let db = TestDb::altering_roles().await?;
    let mut admin = db.connect_admin().await?;
    for (rights, expected) in [
        ("", false),
        // May make the role but not grant it its membership: nothing half made stays.
        ("ALTER ROLE krishiv_test_admin BYPASSRLS", false),
        (
            "ALTER ROLE krishiv_test_admin BYPASSRLS; \
             GRANT pg_read_all_data TO krishiv_test_admin WITH ADMIN TRUE",
            true,
        ),
    ] {
        let mut tx = admin.begin().await?;
        tx.execute("DROP ROLE krishiv_platform_backup").await?;
        tx.execute("CREATE ROLE krishiv_test_admin CREATEROLE")
            .await?;
        tx.execute(rights).await?;
        tx.execute("SET LOCAL ROLE krishiv_test_admin").await?;
        tx.execute(BOOTSTRAP_SQL).await?;
        let made = backup_role_exists(&mut tx).await?;
        let faults = role_faults(&mut tx).await?;
        tx.rollback().await?;
        assert_eq!(made, expected, "with {rights:?}");
        assert_eq!(faults, Vec::<String>::new(), "with {rights:?}");
    }
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn the_schedule_is_one_row_made_off() -> TestResult {
    let db = TestDb::new().await?;
    let mut app = db.connect(Role::App).await?;
    let (enabled, keep, due): (bool, i32, bool) =
        sqlx::query_as("SELECT enabled, keep, next_at IS NOT NULL FROM backup_schedule")
            .fetch_one(&mut app)
            .await?;
    assert_eq!((enabled, keep, due), (false, 7, false));
    for (statement, state) in [
        ("UPDATE backup_schedule SET enabled = true", CHECK_VIOLATION),
        (
            "UPDATE backup_schedule SET next_at = now()",
            CHECK_VIOLATION,
        ),
        ("UPDATE backup_schedule SET keep = 0", CHECK_VIOLATION),
        ("UPDATE backup_schedule SET keep = 91", CHECK_VIOLATION),
        ("DELETE FROM backup_schedule", DENIED),
        ("INSERT INTO backup_schedule DEFAULT VALUES", DENIED),
        (
            "UPDATE backup_schedule SET enabled = true, next_at = now()",
            None,
        ),
    ] {
        assert_eq!(
            sqlstate(app.execute(statement).await).as_deref(),
            state,
            "{statement}"
        );
    }
    app.close().await?;
    // The worker moves the next time and changes nothing a person set.
    let mut xorg = db.connect(Role::CrossOrg).await?;
    xorg.execute("UPDATE backup_schedule SET next_at = now() + interval '1 day'")
        .await?;
    assert_eq!(
        sqlstate(xorg.execute("UPDATE backup_schedule SET keep = 3").await).as_deref(),
        DENIED
    );
    xorg.close().await?;
    // Not even the owner can add a second row.
    let mut owner = db.connect(Role::Owner).await?;
    assert_eq!(
        sqlstate(
            owner
                .execute("INSERT INTO backup_schedule DEFAULT VALUES")
                .await
        )
        .as_deref(),
        UNIQUE_VIOLATION
    );
    assert_eq!(
        sqlstate(
            owner
                .execute("INSERT INTO backup_schedule (only_row) VALUES (false)")
                .await
        )
        .as_deref(),
        CHECK_VIOLATION
    );
    owner.close().await?;
    Ok(())
}

#[tokio::test]
async fn the_application_role_only_asks_for_a_manual_backup() -> TestResult {
    let db = TestDb::new().await?;
    let mut app = db.connect(Role::App).await?;
    for refused in [
        "INSERT INTO backups (id, target, trigger) VALUES (gen_random_uuid(), 'install', 'schedule')",
        "INSERT INTO backups (id, target, requested_by, state) \
         VALUES (gen_random_uuid(), 'install', gen_random_uuid(), 'complete')",
        "UPDATE backups SET state = 'failed'",
        "DELETE FROM backups",
    ] {
        assert_eq!(
            sqlstate(app.execute(refused).await).as_deref(),
            DENIED,
            "{refused}"
        );
    }
    assert_eq!(
        sqlstate(
            app.execute("INSERT INTO backups (id, target) VALUES (gen_random_uuid(), 'install')")
                .await
        )
        .as_deref(),
        CHECK_VIOLATION,
        "a manual backup that names nobody"
    );
    let ask = "INSERT INTO backups (id, target, requested_by) VALUES (gen_random_uuid(), 'install', gen_random_uuid())";
    app.execute(ask).await?;
    let (state, trigger): (String, String) = sqlx::query_as("SELECT state, trigger FROM backups")
        .fetch_one(&mut app)
        .await?;
    assert_eq!((state.as_str(), trigger.as_str()), ("queued", "manual"));
    assert_eq!(
        sqlstate(app.execute(ask).await).as_deref(),
        UNIQUE_VIOLATION,
        "two open backups"
    );
    app.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_backup_row_holds_what_its_state_says() -> TestResult {
    let db = TestDb::new().await?;
    let mut xorg = db.connect(Role::CrossOrg).await?;
    xorg.execute(
        "INSERT INTO backups (id, target, trigger) VALUES (gen_random_uuid(), 'install', 'schedule')",
    )
    .await?;
    for (statement, state) in [
        ("UPDATE backups SET state = 'running'", CHECK_VIOLATION),
        ("UPDATE backups SET started_at = now()", CHECK_VIOLATION),
        (
            "UPDATE backups SET state = 'running', started_at = now()",
            None,
        ),
        (
            "UPDATE backups SET state = 'complete', finished_at = now(), platform_version = '0.3.0'",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE backups SET state = 'complete', finished_at = now(), size_bytes = 1",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE backups SET state = 'failed', finished_at = now()",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE backups SET state = 'failed', finished_at = now(), reason = 'other'",
            CHECK_VIOLATION,
        ),
        ("UPDATE backups SET verified_at = now()", CHECK_VIOLATION),
        (
            "UPDATE backups SET state = 'complete', finished_at = now(), size_bytes = 1, \
             platform_version = '0.3.0'",
            None,
        ),
        ("UPDATE backups SET verified_at = now()", None),
        // A finished one does not stand in the way of the next, and a queued one can fail before it starts.
        (
            "INSERT INTO backups (id, target, trigger) VALUES (gen_random_uuid(), 'install', 'upgrade')",
            None,
        ),
        (
            "UPDATE backups SET state = 'failed', finished_at = now(), reason = 'interrupted' \
             WHERE state = 'queued'",
            None,
        ),
        ("DELETE FROM backups", None),
    ] {
        let done = xorg.execute(statement).await;
        assert_eq!(state.is_none(), done.is_ok(), "{statement}: {done:?}");
        assert_eq!(sqlstate(done).as_deref(), state, "{statement}");
    }
    xorg.close().await?;
    Ok(())
}
