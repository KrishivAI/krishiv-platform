// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `records_audit` migration (AU-T4, 5.1 and 5.4, `tenancy.md` section 5): the install's denial counter and
//! its sweep, who may call each, and who may write and read `install_audit_records`.

use std::error::Error;
use std::sync::Arc;

use jiff::Timestamp;
use krishiv_platform_store::queue::housekeeping::Housekeeping;
use krishiv_platform_store::records::counters::RecordsCounters;
use krishiv_platform_store::records::records_work;
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::{ManualClock, TestDb};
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

/// The three-key chain of one failed sign-in with no organization: the address and the name tried, hashed.
fn chain(address: &str, name: &str) -> String {
    let name_hash = format!("{:0>64}", hex(name.as_bytes()));
    format!(
        r#"[{{"level": "install"}}, {{"level": "source_address", "source_address": "{address}"}},
            {{"level": "identical", "source_address": "{address}", "name_hash": "{name_hash}"}}]"#
    )
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// One failed sign-in as `platformd`'s sign-in path makes it: the count, and the record when the count says so.
async fn sign_in_failed(conn: &mut PgConnection, keys: &str) -> Result<bool, sqlx::Error> {
    let mut tx = conn.begin().await?;
    let id = Uuid::new_v4();
    let write: bool = sqlx::query_scalar("SELECT install_denial_count($1::jsonb, $2)")
        .bind(keys)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if write {
        sqlx::query(
            "INSERT INTO install_audit_records (at, id, source, action, outcome, reason_class) \
             VALUES (now(), $1, 'platform', 'session.sign_in', 'denied', 'bad_credentials')",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(write)
}

/// `(key_level, rows, sum of count, sum of rows_written)` of `install_denial_counts`, by level.
async fn counters(admin: &mut PgConnection) -> Result<Vec<(String, i64, i64, i64)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT key_level, count(*), sum(count)::bigint, sum(rows_written)::bigint FROM install_denial_counts \
         GROUP BY 1 ORDER BY 1",
    )
    .fetch_all(admin)
    .await
}

/// Asserts the counter rows are of one minute: the test froze `records_denial_minute()` first
/// ([`TestDb::freeze_denial_minute`]), so a slow runner cannot split them; this names a missing freeze.
async fn one_minute(admin: &mut PgConnection) -> Result<(), Box<dyn Error>> {
    let minutes: i64 =
        sqlx::query_scalar("SELECT count(DISTINCT minute) FROM install_denial_counts")
            .fetch_one(admin)
            .await?;
    assert_eq!(
        minutes, 1,
        "the counter rows are of two minutes: the test did not freeze the minute"
    );
    Ok(())
}

/// Moves the counter rows to the clock's current minute, so a sweep's three-minute wait, read by the real clock,
/// has not passed whatever time the test took to write them under its frozen minute.
async fn counters_to_now(admin: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE install_denial_counts SET minute = date_trunc('minute', clock_timestamp())")
        .execute(admin)
        .await
        .map(|_| ())
}

/// Moves every counter row ten minutes back, so its minute is past the sweep's three-minute wait (`minute <=
/// clock_timestamp() - interval '3 minutes'`: a minute that ended at least two minutes ago).
async fn age_counters(admin: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE install_denial_counts SET minute = minute - interval '10 minutes'")
        .execute(admin)
        .await
        .map(|_| ())
}

#[tokio::test]
async fn two_thousand_addresses_give_a_thousand_records_and_one_summary_written_once() -> TestResult
{
    let db = TestDb::new().await?;
    let mut app = db.connect(Role::App).await?;
    db.freeze_denial_minute().await?;
    let name_hash = format!("{:0>64}", hex(b"alice"));
    let mut written: i64 = 0;
    // The first 20 sign-ins one transaction each, as `platformd` makes them: a function call per transaction.
    for i in 0..20 {
        let mut tx = app.begin().await?;
        let id = Uuid::new_v4();
        let address = format!("10.0.0.{i}");
        let write: bool = sqlx::query_scalar(
            "SELECT install_denial_count(jsonb_build_array( \
                 jsonb_build_object('level', 'install'), \
                 jsonb_build_object('level', 'source_address', 'source_address', $1::text), \
                 jsonb_build_object('level', 'identical', 'source_address', $1::text, 'name_hash', $2::text)), \
                 $3)",
        )
        .bind(&address)
        .bind(&name_hash)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if write {
            sqlx::query(
                "INSERT INTO install_audit_records (at, id, source, action, outcome, reason_class) \
                 VALUES (now(), $1, 'platform', 'session.sign_in', 'denied', 'bad_credentials')",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            written += 1;
        }
        tx.commit().await?;
    }
    // The other 1,980 sign-ins as one statement of the application role (one round trip, so a loaded runner stays
    // inside the minute): each counted through the function in order, its record inserted when it says so.
    let rest: i64 = sqlx::query_scalar(
        "WITH tries AS MATERIALIZED ( \
             SELECT i, gen_random_uuid() AS id, \
                    format('10.%s.%s.%s', i / 65536, (i / 256) % 256, i % 256) AS address \
             FROM generate_series(20, 1999) i), \
         counted AS MATERIALIZED ( \
             SELECT id, install_denial_count(jsonb_build_array( \
                 jsonb_build_object('level', 'install'), \
                 jsonb_build_object('level', 'source_address', 'source_address', address), \
                 jsonb_build_object('level', 'identical', 'source_address', address, 'name_hash', $1::text)), \
                 id) AS write \
             FROM tries ORDER BY i), \
         records AS ( \
             INSERT INTO install_audit_records (at, id, source, action, outcome, reason_class) \
             SELECT now(), id, 'platform', 'session.sign_in', 'denied', 'bad_credentials' FROM counted WHERE write) \
         SELECT count(*) FILTER (WHERE write) FROM counted",
    )
    .bind(&name_hash)
    .fetch_one(&mut app)
    .await?;
    written += rest;
    let mut admin = db.connect_admin().await?;
    one_minute(&mut admin).await?;
    assert_eq!(written, 1_000);
    assert_eq!(
        counters(&mut admin).await?,
        [
            ("identical".to_owned(), 1_000, 1_000, 1_000),
            ("install".to_owned(), 1, 2_000, 1_000),
            ("source_address".to_owned(), 1_000, 1_000, 1_000),
        ]
    );
    // A minute not yet past its wait is not swept: the rows are of the clock's minute, however long the
    // sign-ins above took.
    counters_to_now(&mut admin).await?;
    let mut xorg = db.connect(Role::CrossOrg).await?;
    let swept: i32 = sqlx::query_scalar("SELECT install_denial_sweep(10000)")
        .fetch_one(&mut xorg)
        .await?;
    assert_eq!(swept, 0);
    age_counters(&mut admin).await?;
    // A sweep killed before its commit writes nothing and leaves the rows.
    let mut tx = xorg.begin().await?;
    let swept: i32 = sqlx::query_scalar("SELECT install_denial_sweep(10000)")
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(swept, 2_001);
    tx.rollback().await?;
    // Run as the housekeeping loop runs it: its Work, in batches of a thousand, until nothing is left.
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    let mut hk = Housekeeping::new(db.store.clone(), clock, Uuid::new_v4());
    for work in records_work(&db.store, &Arc::new(RecordsCounters::default())) {
        hk.register(work)?;
    }
    hk.start().await?;
    let report = hk.pass().await?;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let mut finished = report.finished.clone();
    finished.sort_unstable();
    assert_eq!(
        finished,
        [
            "records.denial_sweep",
            "records.install_denial_sweep",
            "records.partitions",
            "records.retention"
        ]
    );
    assert!(counters(&mut admin).await?.is_empty());
    let swept: i32 = sqlx::query_scalar("SELECT install_denial_sweep(10000)")
        .fetch_one(&mut xorg)
        .await?;
    assert_eq!(swept, 0, "a second sweep found rows");
    // The cross-organization role reads them: a thousand single records and the one summary of the install key.
    let summaries: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT repeat_count, details->>'key_level', action FROM install_audit_records \
         WHERE repeat_count IS NOT NULL",
    )
    .fetch_all(&mut xorg)
    .await?;
    assert_eq!(
        summaries,
        [(1_000, "install".to_owned(), "session.sign_in".to_owned())]
    );
    let all: i64 = sqlx::query_scalar("SELECT count(*) FROM install_audit_records")
        .fetch_one(&mut xorg)
        .await?;
    assert_eq!(all, 1_001);
    xorg.close().await?;
    admin.close().await?;
    app.close().await?;
    Ok(())
}

#[tokio::test]
async fn one_address_and_name_from_two_callers_at_once_writes_ten() -> TestResult {
    let db = TestDb::new().await?;
    let keys = chain("192.0.2.7", "bob");
    let caller = |db: &TestDb| {
        let options = db.options(Role::App);
        let keys = keys.clone();
        async move {
            let mut conn = PgConnection::connect_with(&options).await?;
            let mut written = 0_u32;
            for _ in 0..50 {
                if sign_in_failed(&mut conn, &keys).await? {
                    written += 1;
                }
            }
            conn.close().await?;
            Ok::<_, sqlx::Error>(written)
        }
    };
    let mut admin = db.connect_admin().await?;
    db.freeze_denial_minute().await?;
    let (a, b) = tokio::join!(caller(&db), caller(&db));
    one_minute(&mut admin).await?;
    assert_eq!(a? + b?, 10);
    // The identical key's cap stopped the other ninety: counted on that row alone, no wider row raised.
    assert_eq!(
        counters(&mut admin).await?,
        [
            ("identical".to_owned(), 1, 100, 10),
            ("install".to_owned(), 1, 10, 10),
            ("source_address".to_owned(), 1, 10, 10),
        ]
    );
    // Its summary carries the ninety and ties to the last record written under the key.
    age_counters(&mut admin).await?;
    let mut xorg = db.connect(Role::CrossOrg).await?;
    let swept: i32 = sqlx::query_scalar("SELECT install_denial_sweep(10000)")
        .fetch_one(&mut xorg)
        .await?;
    assert_eq!(swept, 3);
    let summary: (i64, String, Option<String>, bool) = sqlx::query_as(
        "SELECT s.repeat_count, host(s.client_ip), s.details->>'name_hash', \
                EXISTS (SELECT 1 FROM install_audit_records r WHERE r.id::text = s.details->>'last_record_id') \
         FROM install_audit_records s WHERE s.repeat_count IS NOT NULL",
    )
    .fetch_one(&mut xorg)
    .await?;
    assert_eq!(summary.0, 90);
    assert_eq!(summary.1, "192.0.2.7");
    assert_eq!(
        summary.2.as_deref(),
        Some(format!("{:0>64}", hex(b"bob")).as_str())
    );
    assert!(summary.3, "the summary names no record of its key");
    xorg.close().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_chain_out_of_order_or_without_its_fields_is_refused() -> TestResult {
    let db = TestDb::new().await?;
    let mut app = db.connect(Role::App).await?;
    let good = chain("192.0.2.1", "carol");
    let bad = [
        // Narrowest first.
        r#"[{"level": "identical", "source_address": "192.0.2.1", "name_hash": "00"},
            {"level": "source_address", "source_address": "192.0.2.1"}, {"level": "install"}]"#
            .to_owned(),
        // Two keys.
        r#"[{"level": "install"}, {"level": "source_address", "source_address": "192.0.2.1"}]"#
            .to_owned(),
        // The identical key names another address than the source key.
        good.replacen(
            "\"source_address\": \"192.0.2.1\", \"name_hash\"",
            "\"source_address\": \"192.0.2.2\", \"name_hash\"",
            1,
        ),
        // No address.
        good.replace("\"source_address\": \"192.0.2.1\"", "\"other\": 1"),
        // A name hash that is not 32 bytes.
        good.replace(&format!("{:0>64}", hex(b"carol")), "abcd"),
        // Not an address.
        good.replace("192.0.2.1", "not-an-address"),
        // A network, not one address.
        good.replace("192.0.2.1", "192.0.2.0/24"),
        // Not an array.
        r#"{"level": "install"}"#.to_owned(),
    ];
    for keys in bad {
        let called = sqlx::query("SELECT install_denial_count($1::jsonb, $2)")
            .bind(&keys)
            .bind(Uuid::new_v4())
            .execute(&mut app)
            .await;
        assert_eq!(sqlstate(called).as_deref(), Some("22023"), "{keys}");
    }
    let called = sqlx::query("SELECT install_denial_count($1::jsonb, NULL)")
        .bind(&good)
        .execute(&mut app)
        .await;
    assert_eq!(sqlstate(called).as_deref(), Some("22023"), "no record id");
    let mut xorg = db.connect(Role::CrossOrg).await?;
    for batch in [0, 10_001] {
        let called = sqlx::query("SELECT install_denial_sweep($1)")
            .bind(batch)
            .execute(&mut xorg)
            .await;
        assert_eq!(sqlstate(called).as_deref(), Some("22023"), "batch {batch}");
    }
    xorg.close().await?;
    app.close().await?;
    Ok(())
}

#[tokio::test]
async fn each_function_has_its_one_caller_and_the_counters_no_writer() -> TestResult {
    let db = TestDb::new().await?;
    let keys = chain("192.0.2.9", "dave");
    for role in [Role::CrossOrg, Role::Housekeeping, Role::Position] {
        let mut conn = db.connect(role).await?;
        let called = sqlx::query("SELECT install_denial_count($1::jsonb, $2)")
            .bind(&keys)
            .bind(Uuid::new_v4())
            .execute(&mut conn)
            .await;
        assert_eq!(
            sqlstate(called).as_deref(),
            Some("42501"),
            "{}: counted",
            role.name()
        );
        conn.close().await?;
    }
    for role in [Role::App, Role::Housekeeping, Role::Position] {
        let mut conn = db.connect(role).await?;
        let called = sqlx::query("SELECT install_denial_sweep(10)")
            .execute(&mut conn)
            .await;
        assert_eq!(
            sqlstate(called).as_deref(),
            Some("42501"),
            "{}: swept",
            role.name()
        );
        conn.close().await?;
    }
    // Only the two functions write a counter row: the application and cross-organization roles have no write.
    for role in [Role::App, Role::CrossOrg] {
        let mut conn = db.connect(role).await?;
        for statement in [
            "INSERT INTO install_denial_counts (key_hash, minute, key_level) \
             VALUES (sha256('x'::bytea), date_trunc('minute', now()), 'install')",
            "UPDATE install_denial_counts SET count = 0",
            "DELETE FROM install_denial_counts",
        ] {
            let done = sqlx::query(statement).execute(&mut conn).await;
            assert_eq!(
                sqlstate(done).as_deref(),
                Some("42501"),
                "{}: {statement}",
                role.name()
            );
        }
        conn.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn install_audit_records_is_written_by_the_application_role_and_read_by_the_cross_organization_role()
-> TestResult {
    let db = TestDb::new().await?;
    let mut app = db.connect(Role::App).await?;
    let insert = "INSERT INTO install_audit_records (at, id, source, action, outcome, reason_class) \
                  VALUES (now(), gen_random_uuid(), 'platform', 'session.sign_in', 'denied', 'bad_credentials')";
    sqlx::query(insert).execute(&mut app).await?;
    for statement in [
        "SELECT count(*) FROM install_audit_records",
        "UPDATE install_audit_records SET object_name = 'x'",
        "DELETE FROM install_audit_records",
        // The relay's columns are not the application role's.
        "INSERT INTO install_audit_records (at, id, source, action, outcome, position, positioned_at) \
         VALUES (now(), gen_random_uuid(), 'platform', 'session.sign_in', 'allowed', 1, now())",
    ] {
        let done = sqlx::query(statement).execute(&mut app).await;
        assert_eq!(sqlstate(done).as_deref(), Some("42501"), "{statement}");
    }
    // A SELECT granted by mistake still reads nothing: the table has no select policy for this role.
    let mut admin = db.connect_admin().await?;
    sqlx::query("GRANT SELECT ON install_audit_records TO krishiv_platform_app")
        .execute(&mut admin)
        .await?;
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM install_audit_records")
        .fetch_one(&mut app)
        .await?;
    assert_eq!(seen, 0);
    let mut xorg = db.connect(Role::CrossOrg).await?;
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM install_audit_records")
        .fetch_one(&mut xorg)
        .await?;
    assert_eq!(seen, 1);
    let inserted = sqlx::query(insert).execute(&mut xorg).await;
    assert_eq!(
        sqlstate(inserted).as_deref(),
        Some("42501"),
        "the cross-organization role inserted"
    );
    // A failed action names its reason (section 5.1 rule 1).
    let failed = sqlx::query(
        "INSERT INTO install_audit_records (at, id, source, action, outcome) \
         VALUES (now(), gen_random_uuid(), 'platform', 'session.sign_in', 'failed')",
    )
    .execute(&mut app)
    .await;
    assert_eq!(sqlstate(failed).as_deref(), Some("23514"));
    xorg.close().await?;
    admin.close().await?;
    app.close().await?;
    Ok(())
}

#[tokio::test]
async fn the_audit_tables_are_declared_and_partitioned_by_day() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let declared: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT tbl, holder, partition_column::text, export_cursor FROM records_partitioned_tables \
         WHERE class = 'audit' ORDER BY 1",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(
        declared,
        [
            ("agent_activity", "workspace", "event_time", "none"),
            ("audit_records", "workspace", "at", "workspace"),
            ("install_audit_records", "install", "at", "none"),
            ("org_audit_records", "organization", "at", "organization"),
        ]
        .map(|(a, b, c, d)| (a.to_owned(), b.to_owned(), c.to_owned(), d.to_owned()))
    );
    let parts: Vec<(String, i64)> = sqlx::query_as(
        "SELECT p.relname::text, count(*) FROM pg_inherits i JOIN pg_class p ON p.oid = i.inhparent \
         WHERE p.relname IN ('agent_activity', 'audit_records', 'org_audit_records', 'install_audit_records') GROUP BY 1 ORDER BY 1",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(
        parts,
        [
            ("agent_activity".to_owned(), 17),
            ("audit_records".to_owned(), 17),
            ("install_audit_records".to_owned(), 17),
            ("org_audit_records".to_owned(), 17),
        ]
    );
    admin.close().await?;
    Ok(())
}

/// Sets the holder of a cross-organization transaction, local to it: the role writes only under one.
async fn hold(tx: &mut sqlx::PgConnection, org: Uuid, ws: Uuid) -> TestResult {
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
    )
    .bind(org.to_string())
    .bind(ws.to_string())
    .execute(&mut *tx)
    .await?;
    Ok(())
}

#[tokio::test]
async fn the_cross_organization_role_inserts_record_content_and_replaces_a_history_row()
-> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', 'w', 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    // The retention.apply record (tenancy.md section 5 "Who deletes rows" (d)), into both audit tables, under the
    // holder's settings: with none set the same insert is refused.
    let mut tx = db.store.cross_organization().await?;
    let refused = sqlx::query(
        "INSERT INTO org_audit_records (org_id, at, id, source, action, outcome) \
         VALUES ($1, now(), gen_random_uuid(), 'platform', 'retention.apply', 'allowed')",
    )
    .bind(org)
    .execute(&mut *tx)
    .await;
    assert_eq!(
        sqlstate(refused).as_deref(),
        Some("42501"),
        "an insert with no holder"
    );
    tx.rollback().await?;
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, org, ws).await?;
    sqlx::query(
        "INSERT INTO audit_records (org_id, workspace_id, at, id, source, action, outcome) \
         VALUES ($1, $2, now(), gen_random_uuid(), 'platform', 'retention.apply', 'allowed')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO org_audit_records (org_id, at, id, source, action, outcome) \
         VALUES ($1, now(), gen_random_uuid(), 'platform', 'retention.apply', 'allowed')",
    )
    .bind(org)
    .execute(&mut *tx)
    .await?;
    // The ingest's row, then a late Submitted's fill as a replace: one DELETE and one INSERT, the new row
    // unstamped (so the relay gives it a new position).
    let insert = "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
                  member_id, state, seq, ended_by, principal_id) \
                  VALUES ($1, $2, 'c', 's', 'q', now(), 'm', 'finished', 3, 'engine', $3)";
    sqlx::query(insert)
        .bind(org)
        .bind(ws)
        .bind(None::<String>)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, org, ws).await?;
    let gone = sqlx::query(
        "DELETE FROM query_history WHERE org_id = $1 AND workspace_id = $2 AND query_id = 'q'",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    assert_eq!(gone, 1);
    sqlx::query(insert)
        .bind(org)
        .bind(ws)
        .bind(Some("p-1"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut admin = db.connect_admin().await?;
    let row: (Option<String>, Option<i64>) =
        sqlx::query_as("SELECT principal_id, position FROM query_history WHERE query_id = 'q'")
            .fetch_one(&mut admin)
            .await?;
    assert_eq!(row, (Some("p-1".to_owned()), None));
    // No update of a record, and never the relay's columns.
    for statement in [
        "UPDATE query_history SET principal_id = 'x'",
        "UPDATE audit_records SET object_name = 'x'",
        "INSERT INTO audit_records (org_id, workspace_id, at, id, source, action, outcome, position, positioned_at) \
         SELECT org_id, id, now(), gen_random_uuid(), 'platform', 'retention.apply', 'allowed', 1, now() \
         FROM workspaces",
        "INSERT INTO org_audit_records (org_id, at, id, source, action, outcome, insert_order) OVERRIDING SYSTEM VALUE \
         SELECT id, now(), gen_random_uuid(), 'platform', 'retention.apply', 'allowed', 1 FROM organizations",
    ] {
        let mut tx = db.store.cross_organization().await?;
        let done = sqlx::query(statement).execute(&mut *tx).await;
        assert_eq!(sqlstate(done).as_deref(), Some("42501"), "{statement}");
        tx.rollback().await?;
    }
    admin.close().await?;
    Ok(())
}
