// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The relay on the record tables (AU-T4c): every positioned table is stamped, each from its own sequence and
//! whatever day a row is of; two overlapping transactions committed in the opposite order of their inserts lose
//! nothing for a reader in between; a backlog is stamped in bounded turns, and the turns are `RECORDS_EVERY` apart; a
//! stamp opens the partitions of its days only, and a row of an older day is stamped by the sweep; a batch cut short
//! between its select and its update does not end the pass, and a failed chunk of the sweep is tried once more, then
//! waits for the next sweep.

use std::collections::BTreeSet;
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::clock::Clock;
use krishiv_platform_store::outbox::STAMPED;
use krishiv_platform_store::outbox::relay::{
    self, Days, Lock, OLDER_EVERY, OLDER_PARTITIONS, Pass, RECORD_BATCHES, RECORDS_EVERY, Relay,
    STAMP_IDLE_LIMIT, Table,
};
use krishiv_platform_store::roles::Role;
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_testkit::catalog::POSITIONED;
use krishiv_platform_testkit::{ManualClock, TestDb};
use sqlx::postgres::PgListener;
use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Setup {
    db: TestDb,
    clock: Arc<ManualClock>,
    org: Uuid,
    ws: Uuid,
}

async fn setup() -> Result<Setup, Box<dyn Error>> {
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
    let clock = Arc::new(ManualClock::at(noon_of_the_databases_day(&db).await?));
    Ok(Setup { db, clock, org, ws })
}

/// Noon UTC of the database's current UTC date: the partitions and rows are laid out from the database's `now()`
/// and the relay's days from the clock, so the clock is on the database's day and an advance of a few hours never
/// takes it to the next one (from the real time, a test started after 23:00 UTC would cross midnight).
async fn noon_of_the_databases_day(db: &TestDb) -> Result<Timestamp, Box<dyn Error>> {
    let mut admin = db.connect_admin().await?;
    let second: i64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM date_trunc('day', now() AT TIME ZONE 'UTC') + interval '12 hours')::bigint",
    )
    .fetch_one(&mut admin)
    .await?;
    Ok(Timestamp::from_second(second)?)
}

fn relay_of(s: &Setup, batch: i64) -> Relay {
    Relay::new(s.db.store.clone(), s.clock.clone(), Uuid::new_v4()).with_timing(
        SignedDuration::from_secs(60),
        batch,
        Duration::from_secs(3600),
    )
}

/// One workspace audit record in `tx`, as the application role writes it.
async fn record(tx: &mut TenantTx, s: &Setup) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO audit_records (org_id, workspace_id, at, id, source, action, outcome) \
         VALUES ($1, $2, now(), $3, 'platform', 'x.made', 'allowed')",
    )
    .bind(s.org)
    .bind(s.ws)
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

/// A row of each record table but `audit_records`, as the superuser; `query_history`'s ended eight days ago.
async fn others(admin: &mut PgConnection, s: &Setup) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(AssertSqlSafe(format!(
        "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
             state, ended_by) \
         VALUES ('{0}', '{1}', 'c', 's', 'q', \
             ((now() AT TIME ZONE 'UTC')::date - 8)::timestamp AT TIME ZONE 'UTC' + interval '1 hour', \
             'm', 'finished', 'platform'); \
         INSERT INTO agent_activity (org_id, workspace_id, event_time, call_id, principal_id, principal_kind, \
             surface, tool, tool_class, vocabulary_version, inputs_redacted, outcome, latency_ms, support_id) \
         VALUES ('{0}', '{1}', now(), 'c-1', 'p-1', 'agent', 'platform_mcp', 'server_status', 'read', 'v1', '{{}}', \
             'ok', 1, 's-1'); \
         INSERT INTO org_audit_records (org_id, at, id, source, action, outcome) \
         VALUES ('{0}', now(), gen_random_uuid(), 'platform', 'x.made', 'allowed'); \
         INSERT INTO install_audit_records (at, id, source, action, outcome) \
         VALUES (now(), gen_random_uuid(), 'platform', 'x.made', 'allowed'); \
         INSERT INTO lineage_events (org_id, workspace_id, id, at, day, kind, event_source, event_key, source_node, \
             source_kind, source_text, target_node, target_kind, target_text, principal_id, principal_kind, is_copy) \
         VALUES ('{0}', '{1}', gen_random_uuid(), now(), date_trunc('day', now(), 'UTC'), 'ingest', 'ingest', 'k', \
             'path:a', 'path', 'a', 'path:b', 'path', 'b', 'p-1', 'service', false)",
        s.org, s.ws
    )))
    .execute(admin)
    .await
    .map(|_| ())
}

/// The rows of `table`: how many have a position, and the positions in insert order.
async fn positions(
    admin: &mut PgConnection,
    table: Table,
) -> Result<Vec<Option<i64>>, sqlx::Error> {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT position FROM {} ORDER BY insert_order",
        table.name()
    )))
    .fetch_all(admin)
    .await
}

fn rows(turn: Vec<(Table, Result<Pass, StoreError>)>) -> Result<Vec<(Table, u64)>, Box<dyn Error>> {
    turn.into_iter()
        .map(|(table, pass)| match pass? {
            Pass::Stamped { rows, .. } => Ok((table, rows)),
            other => Err(format!("{}: {other:?}", table.name()).into()),
        })
        .collect()
}

#[tokio::test]
async fn the_relay_knows_every_positioned_table_and_each_has_its_sequence_index_and_vacuum_settings()
-> TestResult {
    let s = setup().await?;
    let known: BTreeSet<&str> = Table::RECORDS
        .into_iter()
        .chain([Table::Outbox])
        .map(Table::name)
        .collect();
    assert_eq!(known, POSITIONED.iter().copied().collect());
    let mut admin = s.db.connect_admin().await?;
    for table in Table::RECORDS {
        let name = table.name();
        let index: Option<String> = sqlx::query_scalar(
            "SELECT pg_get_expr(i.indpred, i.indrelid) FROM pg_index i \
             WHERE i.indexrelid = to_regclass($1)",
        )
        .bind(format!("{name}_unstamped"))
        .fetch_one(&mut admin)
        .await?;
        assert_eq!(index.as_deref(), Some("(\"position\" IS NULL)"), "{name}");
        // Every partition, made before the migration or by the function: sooner than the default 20%.
        let (parts, set): (i64, i64) = sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE c.reloptions @> ARRAY['autovacuum_vacuum_scale_factor=0.02', \
                 'autovacuum_vacuum_insert_scale_factor=0.02']) \
             FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid WHERE i.inhparent = to_regclass($1)",
        )
        .bind(name)
        .fetch_one(&mut admin)
        .await?;
        assert!(
            parts > 0 && parts == set,
            "{name}: {set} of {parts} partitions"
        );
    }
    // A partition the function makes now has them too.
    sqlx::raw_sql(
        "DO $$ BEGIN EXECUTE format('DROP TABLE audit_records_p%s', \
             to_char((now() AT TIME ZONE 'UTC')::date + 8, 'YYYYMMDD')); END $$; \
         SET ROLE krishiv_platform_owner; SELECT records_partition_ensure(); RESET ROLE",
    )
    .execute(&mut admin)
    .await?;
    let made: bool = sqlx::query_scalar(
        "SELECT reloptions @> ARRAY['autovacuum_vacuum_scale_factor=0.02'] FROM pg_class \
         WHERE relname = 'audit_records_p' || to_char((now() AT TIME ZONE 'UTC')::date + 8, 'YYYYMMDD')",
    )
    .fetch_one(&mut admin)
    .await?;
    assert!(made);
    Ok(())
}

#[tokio::test]
async fn every_record_table_is_stamped_from_its_own_sequence_and_the_streams_are_not_woken()
-> TestResult {
    let s = setup().await?;
    let mut admin = s.db.connect_admin().await?;
    let mut stamped =
        PgListener::connect_with(&sqlx::PgPool::connect_lazy_with(s.db.options(Role::App))).await?;
    stamped.listen(STAMPED).await?;
    let mut tx = s.db.store.workspace(s.org, s.ws).await?;
    for _ in 0..2 {
        record(&mut tx, &s).await?;
    }
    tx.commit().await?;
    others(&mut admin, &s).await?;
    let mut relay = relay_of(&s, 1000);
    assert_eq!(
        rows(relay.records_turn().await)?,
        Table::RECORDS.map(|t| (t, if t == Table::AuditRecords { 2 } else { 1 }))
    );
    for table in Table::RECORDS {
        let want: &[Option<i64>] = if table == Table::AuditRecords {
            &[Some(1), Some(2)]
        } else {
            &[Some(1)]
        };
        assert_eq!(
            positions(&mut admin, table).await?,
            want,
            "{}",
            table.name()
        );
    }
    // `positioned_at` is set with the position, and a stamped row is never stamped again.
    s.clock.advance(RECORDS_EVERY);
    assert_eq!(
        rows(relay.records_turn().await)?,
        Table::RECORDS.map(|t| (t, 0))
    );
    let note = tokio::time::timeout(Duration::from_millis(300), stamped.recv()).await;
    assert!(
        note.is_err(),
        "a record stamp notified the streams: {note:?}"
    );
    Ok(())
}

#[tokio::test]
async fn two_records_committed_in_the_opposite_order_of_their_inserts_are_read_once_each()
-> TestResult {
    let s = setup().await?;
    let mut admin = s.db.connect_admin().await?;
    let mut relay = relay_of(&s, 1000);
    let mut t1 = s.db.store.workspace(s.org, s.ws).await?;
    record(&mut t1, &s).await?;
    let mut t2 = s.db.store.workspace(s.org, s.ws).await?;
    record(&mut t2, &s).await?;
    t2.commit().await?;

    relay.records_turn().await;
    assert_eq!(positions(&mut admin, Table::AuditRecords).await?, [Some(1)]);
    t1.commit().await?;
    s.clock.advance(RECORDS_EVERY);
    relay.records_turn().await;
    // The first inserted committed last and is stamped last: a reader after 1 gets it.
    assert_eq!(
        positions(&mut admin, Table::AuditRecords).await?,
        [Some(2), Some(1)]
    );
    Ok(())
}

#[tokio::test]
async fn a_backlog_takes_bounded_turns_and_the_turns_are_five_seconds_apart() -> TestResult {
    let s = setup().await?;
    let mut admin = s.db.connect_admin().await?;
    let mut tx = s.db.store.workspace(s.org, s.ws).await?;
    for _ in 0..=RECORD_BATCHES {
        record(&mut tx, &s).await?;
    }
    tx.commit().await?;
    let mut relay = relay_of(&s, 1);
    let audit = |turn: Vec<(Table, u64)>| turn.into_iter().find(|t| t.0 == Table::AuditRecords);
    // A full turn leaves the rest, due at once.
    assert_eq!(
        audit(rows(relay.records_turn().await)?),
        Some((Table::AuditRecords, RECORD_BATCHES))
    );
    assert_eq!(
        audit(rows(relay.records_turn().await)?),
        Some((Table::AuditRecords, 1))
    );
    // Then not before `RECORDS_EVERY` has passed.
    assert!(relay.records_turn().await.is_empty());
    s.clock
        .advance(RECORDS_EVERY - SignedDuration::from_millis(1));
    assert!(relay.records_turn().await.is_empty());
    s.clock.advance(SignedDuration::from_millis(1));
    assert_eq!(relay.records_turn().await.len(), Table::RECORDS.len());

    // Another relay without the lease stops at the first table and stamps nothing.
    let mut tx = s.db.store.workspace(s.org, s.ws).await?;
    record(&mut tx, &s).await?;
    tx.commit().await?;
    let turn = relay_of(&s, 1000).records_turn().await;
    assert!(
        matches!(turn[..], [(Table::QueryHistory, Ok(Pass::Standby))]),
        "{turn:?}"
    );
    assert_eq!(
        positions(&mut admin, Table::AuditRecords).await?.last(),
        Some(&None)
    );
    Ok(())
}

/// Makes the day partitions of `install_audit_records` from `back` days ago to ten days ago, as the migration owner's
/// function does.
async fn older_partitions(admin: &mut PgConnection, back: i32) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(AssertSqlSafe(format!(
        "SET ROLE krishiv_platform_owner; DO $$ DECLARE d date; part text; BEGIN \
           FOR d IN SELECT (now() AT TIME ZONE 'UTC')::date - n FROM generate_series(10, {back}) n LOOP \
             part := 'install_audit_records_p' || to_char(d, 'YYYYMMDD'); \
             EXECUTE format('CREATE TABLE %I PARTITION OF install_audit_records FOR VALUES FROM (%L) TO (%L) \
                 WITH (autovacuum_vacuum_scale_factor = 0.02, autovacuum_vacuum_insert_scale_factor = 0.02)', \
                 part, d::timestamp AT TIME ZONE 'UTC', (d + 1)::timestamp AT TIME ZONE 'UTC'); \
             EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', part); \
             EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', part); \
           END LOOP; END $$; RESET ROLE"
    )))
    .execute(admin)
    .await
    .map(|_| ())
}

/// `n` install records of `days` days ago, as the superuser.
async fn install_records(admin: &mut PgConnection, days: i32, n: i32) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO install_audit_records (at, id, source, action, outcome) \
         SELECT now() - make_interval(days => $1), gen_random_uuid(), 'platform', 'x.made', 'allowed' \
         FROM generate_series(1, $2)",
    )
    .bind(days)
    .bind(n)
    .execute(admin)
    .await
    .map(|_| ())
}

#[tokio::test]
async fn a_stamp_locks_the_partitions_of_its_days_only() -> TestResult {
    let s = setup().await?;
    let mut admin = s.db.connect_admin().await?;
    older_partitions(&mut admin, 120).await?;
    install_records(&mut admin, 0, 8).await?;
    let holder = Uuid::new_v4();
    let now = s.clock.now();
    let mut tx = s.db.store.cross_organization().await?;
    let lease = SignedDuration::from_secs(60);
    let epoch = relay::take(&mut tx, holder, None, now, lease)
        .await?
        .ok_or("no lease")?;
    tx.commit().await?;

    let mut tx = s.db.store.position().await?;
    // The planner's own choice would be a custom plan here; forced the other way, only `lock`'s setting gives one (a
    // generic plan locks every partition).
    sqlx::query("SET LOCAL plan_cache_mode = force_generic_plan")
        .execute(&mut *tx)
        .await?;
    let Lock::Held(mut locked) = relay::lock(&mut tx, holder, epoch, now, STAMP_IDLE_LIMIT).await?
    else {
        return Err("the fresh lease was not held".into());
    };
    for _ in 0..8 {
        let days = Days::recent(now)?;
        let done = relay::stamp(&mut locked, Table::InstallAuditRecords, days, 1).await?;
        assert_eq!(done.rows, 1);
    }
    let locked: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT l.relation) FROM pg_locks l JOIN pg_inherits i ON i.inhrelid = l.relation \
         WHERE l.pid = pg_backend_pid() AND i.inhparent = 'install_audit_records'::regclass",
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    let all: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_inherits WHERE inhparent = 'install_audit_records'::regclass",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!((locked, all), (17, 17 + 111));
    Ok(())
}

#[tokio::test]
async fn a_row_of_an_older_day_is_stamped_by_the_sweep() -> TestResult {
    let s = setup().await?;
    let mut admin = s.db.connect_admin().await?;
    // Five chunks of the sweep (a turn visits four), a row in the newest and in the oldest.
    let back = 10 + i32::try_from(OLDER_PARTITIONS)? * 5 - 1;
    older_partitions(&mut admin, back).await?;
    install_records(&mut admin, back, 2).await?;
    install_records(&mut admin, 10, 1).await?;
    install_records(&mut admin, 0, 1).await?;
    let mut relay = relay_of(&s, 1000);
    let install = |turn: Vec<(Table, u64)>| -> Vec<u64> {
        turn.into_iter()
            .filter(|t| t.0 == Table::InstallAuditRecords)
            .map(|t| t.1)
            .collect()
    };
    assert_eq!(install(rows(relay.records_turn().await)?), [1, 1, 0, 0, 0]);
    s.clock.advance(RECORDS_EVERY);
    assert_eq!(install(rows(relay.records_turn().await)?), [0, 2]);
    assert_eq!(
        positions(&mut admin, Table::InstallAuditRecords).await?,
        [Some(3), Some(4), Some(2), Some(1)]
    );
    // The next sweep starts an hour after the last one did, and not before.
    install_records(&mut admin, back, 1).await?;
    s.clock.advance(RECORDS_EVERY);
    assert_eq!(install(rows(relay.records_turn().await)?), [0]);
    s.clock.advance(OLDER_EVERY);
    assert_eq!(install(rows(relay.records_turn().await)?), [0, 0, 0, 0, 0]);
    s.clock.advance(RECORDS_EVERY);
    assert_eq!(install(rows(relay.records_turn().await)?), [0, 1]);
    Ok(())
}

#[tokio::test]
async fn a_batch_cut_short_between_its_select_and_its_update_is_full_and_the_pass_goes_on()
-> TestResult {
    let s = setup().await?;
    let mut admin = s.db.connect_admin().await?;
    install_records(&mut admin, 0, 3).await?;
    // The first row's first update is skipped, as if another transaction had taken it between the stamp's select
    // and its update: the batch finds two rows and updates one.
    sqlx::raw_sql(
        "CREATE TABLE skip_once (ord bigint); \
         INSERT INTO skip_once SELECT min(insert_order) FROM install_audit_records; \
         CREATE FUNCTION skip_once() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN \
           DELETE FROM skip_once WHERE ord = OLD.insert_order; \
           IF FOUND THEN RETURN NULL; END IF; RETURN NEW; END $$; \
         CREATE TRIGGER skip_once BEFORE UPDATE ON install_audit_records \
           FOR EACH ROW EXECUTE FUNCTION skip_once()",
    )
    .execute(&mut admin)
    .await?;
    let mut relay = relay_of(&s, 2);
    let turn = rows(relay.records_turn().await)?;
    assert!(turn.contains(&(Table::InstallAuditRecords, 3)), "{turn:?}");
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM skip_once")
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(left, 0);
    let at = positions(&mut admin, Table::InstallAuditRecords).await?;
    assert!(at.iter().all(Option::is_some), "{at:?}");
    Ok(())
}

#[tokio::test]
async fn a_failed_chunk_of_the_sweep_is_tried_once_more_then_waits_for_the_next_sweep() -> TestResult
{
    let s = setup().await?;
    let mut admin = s.db.connect_admin().await?;
    // Two chunks of the sweep, a row in the oldest day, whose partition refuses every update.
    let back = 10 + i32::try_from(OLDER_PARTITIONS)? * 2 - 1;
    older_partitions(&mut admin, back).await?;
    install_records(&mut admin, back, 1).await?;
    sqlx::raw_sql(AssertSqlSafe(format!(
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
           RAISE EXCEPTION 'refused'; END $$; \
         CREATE TRIGGER refuse BEFORE UPDATE ON install_audit_records_p{} \
           FOR EACH ROW EXECUTE FUNCTION refuse()",
        sqlx::query_scalar::<_, String>(
            "SELECT to_char((now() AT TIME ZONE 'UTC')::date - $1, 'YYYYMMDD')"
        )
        .bind(back)
        .fetch_one(&mut admin)
        .await?
    )))
    .execute(&mut admin)
    .await?;
    let mut relay = relay_of(&s, 1000);
    // Each install pass: `Some(rows)`, or `None` for an error.
    let install =
        |turn: Vec<(Table, Result<Pass, StoreError>)>| -> Result<Vec<Option<u64>>, String> {
            turn.into_iter()
                .filter(|t| t.0 == Table::InstallAuditRecords)
                .map(|(_, pass)| match pass {
                    Ok(Pass::Stamped { rows, .. }) => Ok(Some(rows)),
                    Ok(other) => Err(format!("{other:?}")),
                    // Only the trigger's refusal: `RAISE EXCEPTION` is P0001 with its message.
                    Err(StoreError::Database(sqlx::Error::Database(e)))
                        if e.code().as_deref() == Some("P0001") && e.message() == "refused" =>
                    {
                        Ok(None)
                    }
                    Err(e) => Err(format!("not the trigger's refusal: {e}")),
                })
                .collect()
        };
    // The recent days, the newer chunk, the older one, which fails, and the older one again at the sweep's end.
    assert_eq!(
        install(relay.records_turn().await)?,
        [Some(0), Some(0), None, None]
    );
    sqlx::raw_sql("DROP FUNCTION refuse() CASCADE")
        .execute(&mut admin)
        .await?;
    // Dropped after its second failure: the next turn has the recent days only.
    s.clock.advance(RECORDS_EVERY);
    assert_eq!(install(relay.records_turn().await)?, [Some(0)]);
    // The next sweep stamps it.
    s.clock.advance(OLDER_EVERY);
    assert_eq!(
        install(relay.records_turn().await)?,
        [Some(0), Some(0), Some(1)]
    );
    let at = positions(&mut admin, Table::InstallAuditRecords).await?;
    assert!(at.len() == 1 && at.iter().all(Option::is_some), "{at:?}");
    Ok(())
}

#[tokio::test]
async fn a_pass_that_waits_on_a_held_row_fails_within_the_idle_limit_and_the_next_turn_stamps_it()
-> TestResult {
    let s = setup().await?;
    let mut admin = s.db.connect_admin().await?;
    let mut tx = s.db.store.workspace(s.org, s.ws).await?;
    record(&mut tx, &s).await?;
    tx.commit().await?;
    let mut holding = s.db.connect_admin().await?;
    sqlx::raw_sql("BEGIN; SELECT 1 FROM audit_records FOR UPDATE")
        .execute(&mut holding)
        .await?;
    let mut relay = relay_of(&s, 1000);
    // Without the lock limit the turn waits for as long as the row is held: the outer bound ends the test then.
    let limit = STAMP_IDLE_LIMIT.unsigned_abs();
    let turn = tokio::time::timeout(limit * 6, relay.records_turn())
        .await
        .map_err(|_| "the pass waited past the idle limit")?;
    let audit: Vec<_> = turn
        .into_iter()
        .filter(|t| t.0 == Table::AuditRecords)
        .collect();
    let [(_, Err(StoreError::Database(sqlx::Error::Database(refused))))] = &audit[..] else {
        return Err(format!("not one failed pass: {audit:?}").into());
    };
    assert_eq!(refused.code().as_deref(), Some("55P03"), "{refused}");
    assert_eq!(positions(&mut admin, Table::AuditRecords).await?, [None]);
    // The holder lets go: the next turn stamps the row.
    sqlx::raw_sql("ROLLBACK").execute(&mut holding).await?;
    s.clock.advance(RECORDS_EVERY);
    let turn = rows(relay.records_turn().await)?;
    assert!(turn.contains(&(Table::AuditRecords, 1)), "{turn:?}");
    // Which position it gets is open: the refused pass may have used one (a sequence does not roll back).
    let at = positions(&mut admin, Table::AuditRecords).await?;
    assert!(matches!(at[..], [Some(_)]), "{at:?}");
    Ok(())
}

#[tokio::test]
async fn the_clock_starts_at_noon_of_the_databases_day() -> TestResult {
    let s = setup().await?;
    let mut admin = s.db.connect_admin().await?;
    let day: String = sqlx::query_scalar("SELECT ((now() AT TIME ZONE 'UTC')::date)::text")
        .fetch_one(&mut admin)
        .await?;
    let start = s.clock.now();
    assert_eq!(start.to_string(), format!("{day}T12:00:00Z"));
    // The longest advance a test here makes before a turn stays on the same day.
    let later = start.checked_add(RECORDS_EVERY * 3 + OLDER_EVERY)?;
    assert_eq!(later.to_string()[..10], day);
    Ok(())
}
