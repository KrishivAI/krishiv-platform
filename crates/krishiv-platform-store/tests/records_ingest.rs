// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `records_ingest` migration (AU-T2 slice 2): the cross-organization role writes the ingest loop's rows
//! under a holder and reads no content column; `query_history_rewrite()` fills and replaces a history row within
//! the holder only and answers nothing but the replaced row's state; part 2's `query_history_end()`, the outbox
//! insert grant, `outbox::append_holder` and `query.state`'s subject id.

use std::error::Error;

use sqlx::{Connection, PgConnection, Row};
use uuid::Uuid;

use krishiv_platform_store::StoreError;
use krishiv_platform_store::outbox::{self, NewEvent, query_subject_id};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;

type TestResult = Result<(), Box<dyn Error>>;

fn sqlstate<T>(r: Result<T, sqlx::Error>) -> Option<String> {
    match r {
        Err(sqlx::Error::Database(e)) => e.code().map(|c| c.into_owned()),
        _ => None,
    }
}

/// Two organizations with one workspace each, and the partition of 2026-12-04, the day of the fixed ends below: the
/// migrations make only the days around today.
async fn two_orgs() -> Result<(TestDb, (Uuid, Uuid), (Uuid, Uuid)), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS query_history_p20261204 PARTITION OF query_history \
         FOR VALUES FROM ('2026-12-04 00:00:00+00') TO ('2026-12-05 00:00:00+00')",
    )
    .execute(&mut admin)
    .await?;
    admin.close().await?;
    let a = (Uuid::new_v4(), Uuid::new_v4());
    let b = (Uuid::new_v4(), Uuid::new_v4());
    for ((org, ws), label) in [(a, "ia"), (b, "ib")] {
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
            .bind(org)
            .bind(label)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $3, 'local')",
        )
        .bind(org)
        .bind(ws)
        .bind(label)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }
    Ok((db, a, b))
}

/// Sets the holder's settings, local to the transaction; `None` leaves a setting empty.
async fn hold(conn: &mut PgConnection, org: Option<Uuid>, ws: Option<Uuid>) -> TestResult {
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
    )
    .bind(org.map(|o| o.to_string()).unwrap_or_default())
    .bind(ws.map(|w| w.to_string()).unwrap_or_default())
    .execute(conn)
    .await?;
    Ok(())
}

/// A platform-ended history row of query `q1` (no Submitted yet: "who", text and `submitted_at` null), written by
/// the admin connection, with `cancel_reason` as a marker of the row.
async fn platform_row(
    admin: &mut PgConnection,
    (org, ws): (Uuid, Uuid),
    marker: &str,
) -> TestResult {
    sqlx::query(
        "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
         state, error_class, cancel_reason, seq, ended_by) VALUES ($1, $2, 'c', 's', 'q1', \
         date_trunc('second', now()), 'm', 'failed', 'KRISHIV_COMPUTE_MEMBER_LOST', $3, NULL, 'platform')",
    )
    .bind(org)
    .bind(ws)
    .bind(marker)
    .execute(admin)
    .await?;
    Ok(())
}

/// The row's ended_at, as the live row would carry it (text, read back with a cast).
async fn ended_at(
    admin: &mut PgConnection,
    (org, ws): (Uuid, Uuid),
) -> Result<String, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT ended_at::text FROM query_history WHERE org_id = $1 AND workspace_id = $2",
    )
    .bind(org)
    .bind(ws)
    .fetch_one(admin)
    .await
}

/// Calls the rewrite of `q1` as the given connection's role.
async fn rewrite(
    conn: &mut PgConnection,
    (org, ws): (Uuid, Uuid),
    old: &str,
    new_row: &str,
    prefer_new: bool,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT query_history_rewrite($1, $2, 'c', 's', 'q1', $3::timestamptz, $4::jsonb, $5)",
    )
    .bind(org)
    .bind(ws)
    .bind(old)
    .bind(new_row)
    .bind(prefer_new)
    .fetch_one(conn)
    .await
}

/// The columns of `table` the cross-organization role may not select, read from the catalog.
async fn content_columns(
    admin: &mut PgConnection,
    table: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT attname::text FROM pg_attribute WHERE attrelid = $1::regclass AND attnum > 0 \
         AND NOT attisdropped AND NOT has_column_privilege('krishiv_platform_xorg', attrelid, attnum, 'SELECT') \
         ORDER BY attnum",
    )
    .bind(table)
    .fetch_all(admin)
    .await
}

#[tokio::test]
async fn the_role_selects_no_content_column_of_either_table() -> TestResult {
    let db = TestDb::new().await?;
    let mut admin = db.connect_admin().await?;
    let live = content_columns(&mut admin, "query_live").await?;
    let history = content_columns(&mut admin, "query_history").await?;
    // The lists are the catalog's, so a grant that widened would shrink them: pin what must stay unread.
    for c in [
        "statement_text",
        "principal_id",
        "actor_name",
        "submitted_at",
        "job_id",
    ] {
        assert!(live.iter().any(|l| l == c), "query_live.{c} is selectable");
    }
    for c in [
        "statement_text",
        "principal_id",
        "cpu_ns",
        "tags",
        "error_class",
        "seq",
    ] {
        assert!(
            history.iter().any(|h| h == c),
            "query_history.{c} is selectable"
        );
    }
    let mut xorg = db.connect(Role::CrossOrg).await?;
    for (table, columns) in [("query_live", &live), ("query_history", &history)] {
        for c in columns {
            let read = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {c} FROM {table} LIMIT 0"
            )))
            .execute(&mut xorg)
            .await;
            assert_eq!(sqlstate(read).as_deref(), Some("42501"), "{table}.{c} read");
        }
    }
    for c in ["seq", "state", "ended_at", "ended_by", "submitted_seen"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {c} FROM query_live LIMIT 0"
        )))
        .execute(&mut xorg)
        .await?;
    }
    xorg.close().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn the_upsert_the_fill_and_the_position_run_on_the_role_grants() -> TestResult {
    let (db, a, _) = two_orgs().await?;
    let upsert = "INSERT INTO query_live AS l (org_id, workspace_id, compute_id, session_id, query_id, member_id, \
                  state, principal_id, statement_text, submitted_at, seq, submitted_seen, ended_at, ended_by) \
                  VALUES ($1, $2, 'c', 's', 'q1', 'm', $3, 'p', $4, $5::timestamptz, $6, $7, $8::timestamptz, $9) \
                  ON CONFLICT (org_id, workspace_id, compute_id, session_id, query_id) DO UPDATE \
                  SET state = excluded.state, seq = excluded.seq, ended_at = excluded.ended_at, \
                  ended_by = excluded.ended_by, updated_at = now() \
                  WHERE excluded.seq > l.seq AND (l.state <> 'ended' OR excluded.state = 'ended') \
                  RETURNING state, seq";
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    // A Finished read before its Submitted: the row is ended with the Submitted columns null.
    sqlx::query(
        "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, \
         ended_at, ended_by, seq) VALUES ($1, $2, 'c', 's', 'q1', 'm', 'ended', now(), 'engine', 5)",
    )
    .bind(a.0)
    .bind(a.1)
    .execute(&mut *tx)
    .await?;
    // The late Submitted (seq 1) is refused by the upsert's seq rule: no row returned.
    let refused = sqlx::query(upsert)
        .bind(a.0)
        .bind(a.1)
        .bind("queued")
        .bind("SELECT 1")
        .bind(Some("2026-12-04 12:00:00+00"))
        .bind(1_i64)
        .bind(true)
        .bind(Option::<String>::None)
        .bind(Option::<String>::None)
        .fetch_optional(&mut *tx)
        .await?;
    assert!(refused.is_none(), "a lower seq changed the ended row");
    // The fill: only while its Submitted is unseen; a replay fills nothing.
    let fill = "UPDATE query_live SET principal_id = 'p', statement_text = 'SELECT 1', submitted_at = now(), \
                submitted_seen = true, updated_at = now() WHERE org_id = $1 AND workspace_id = $2 \
                AND compute_id = 'c' AND session_id = 's' AND query_id = 'q1' AND NOT submitted_seen \
                RETURNING state, ended_at";
    for want in [1_usize, 0] {
        let rows = sqlx::query(fill)
            .bind(a.0)
            .bind(a.1)
            .fetch_all(&mut *tx)
            .await?;
        assert_eq!(rows.len(), want, "the fill");
    }
    // A later engine end (seq 9) is taken by the upsert.
    let taken = sqlx::query(upsert)
        .bind(a.0)
        .bind(a.1)
        .bind("ended")
        .bind(Option::<String>::None)
        .bind(Option::<String>::None)
        .bind(9_i64)
        .bind(false)
        .bind(Some("2026-12-04 12:00:05+00"))
        .bind(Some("engine"))
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(taken.try_get::<i64, _>("seq")?, 9);
    // The member's position: insert, then move it.
    for stored in [
        "{\"generation\": 1, \"line\": 3}",
        "{\"generation\": 1, \"line\": 9}",
    ] {
        sqlx::query(
            "INSERT INTO ingest_positions (org_id, compute_id, member_id, stream, position) \
             VALUES ($1, 'c', 'm', 'events', $2::jsonb) ON CONFLICT (org_id, compute_id, member_id, stream) \
             DO UPDATE SET position = excluded.position, updated_at = now(), final_at = now()",
        )
        .bind(a.0)
        .bind(stored)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    // The row's key never moves. Its member may be set (the ingest loop does, where it is null: CO-1).
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    let member = sqlx::query(
        "UPDATE query_live SET member_id = 'other' WHERE member_id IS NULL AND started_at IS NULL",
    )
    .execute(&mut *tx)
    .await?;
    assert_eq!(member.rows_affected(), 0, "the row has a member");
    let moved = sqlx::query("UPDATE query_live SET compute_id = 'other'")
        .execute(&mut *tx)
        .await;
    assert_eq!(
        sqlstate(moved).as_deref(),
        Some("42501"),
        "compute_id updated"
    );
    tx.rollback().await?;
    let mut admin = db.connect_admin().await?;
    let row =
        sqlx::query("SELECT statement_text, seq, submitted_seen FROM query_live WHERE org_id = $1")
            .bind(a.0)
            .fetch_one(&mut admin)
            .await?;
    assert_eq!(
        row.try_get::<Option<String>, _>("statement_text")?
            .as_deref(),
        Some("SELECT 1")
    );
    assert_eq!(row.try_get::<i64, _>("seq")?, 9);
    assert!(row.try_get::<bool, _>("submitted_seen")?);
    let line: i64 = sqlx::query_scalar(
        "SELECT (position->>'line')::bigint FROM ingest_positions WHERE org_id = $1",
    )
    .bind(a.0)
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(line, 9);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn the_fill_and_the_replace_reach_the_holder_row_only() -> TestResult {
    let (db, a, b) = two_orgs().await?;
    let mut admin = db.connect_admin().await?;
    platform_row(&mut admin, a, "a").await?;
    platform_row(&mut admin, b, "b").await?;
    let old = ended_at(&mut admin, a).await?;

    // The fill under holder A: the columns still null take the Submitted's; the set ones keep theirs.
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    let fill = r#"{"principal_id": "p", "statement_text": "SELECT 1", "error_class": "OTHER",
                   "estimate": {"rows": null}}"#;
    // It answers the replaced row's state (a state, not content).
    assert_eq!(
        rewrite(&mut tx, a, &old, fill, false).await?.as_deref(),
        Some("failed")
    );
    tx.commit().await?;
    let row = sqlx::query(
        "SELECT principal_id, statement_text, error_class, cancel_reason, estimate::text AS estimate, position, \
         ended_by \
         FROM query_history WHERE org_id = $1",
    )
    .bind(a.0)
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(
        row.try_get::<Option<String>, _>("principal_id")?.as_deref(),
        Some("p")
    );
    assert_eq!(
        row.try_get::<Option<String>, _>("statement_text")?
            .as_deref(),
        Some("SELECT 1")
    );
    assert_eq!(
        row.try_get::<Option<String>, _>("error_class")?.as_deref(),
        Some("KRISHIV_COMPUTE_MEMBER_LOST"),
        "the fill changed a set column"
    );
    assert_eq!(
        row.try_get::<Option<String>, _>("cancel_reason")?
            .as_deref(),
        Some("a")
    );
    // A nested null is content, not "no value".
    assert_eq!(
        row.try_get::<Option<String>, _>("estimate")?.as_deref(),
        Some(r#"{"rows": null}"#)
    );
    assert_eq!(
        row.try_get::<Option<i64>, _>("position")?,
        None,
        "the new row is unstamped"
    );
    assert_eq!(row.try_get::<String, _>("ended_by")?, "platform");

    // The engine's end replaces it: its columns win, ended_at moves, what it lacks is kept but the outcome.
    let engine_end: String =
        sqlx::query_scalar("SELECT ($1::timestamptz + interval '2 seconds')::text")
            .bind(&old)
            .fetch_one(&mut admin)
            .await?;
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    let end = format!(
        r#"{{"ended_at": "{engine_end}", "state": "finished", "error_class": null, "seq": 7,
            "ended_by": "engine", "cpu_ns": 42}}"#
    );
    assert_eq!(
        rewrite(&mut tx, a, &old, &end, true).await?.as_deref(),
        Some("failed")
    );
    // The old row is gone: the same call again finds nothing.
    assert_eq!(rewrite(&mut tx, a, &old, &end, true).await?, None);
    tx.commit().await?;
    let rows = sqlx::query(
        "SELECT ended_at::text AS ended_at, state, error_class, seq, cpu_ns, statement_text FROM query_history \
         WHERE org_id = $1",
    )
    .bind(a.0)
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r.try_get::<String, _>("ended_at")?, engine_end);
    assert_eq!(r.try_get::<String, _>("state")?, "finished");
    assert_eq!(
        r.try_get::<Option<String>, _>("error_class")?.as_deref(),
        None,
        "the outcome is the engine end's: a finished query has no error class"
    );
    assert_eq!(r.try_get::<Option<i64>, _>("seq")?, Some(7));
    assert_eq!(r.try_get::<Option<i64>, _>("cpu_ns")?, Some(42));
    assert_eq!(
        r.try_get::<Option<String>, _>("statement_text")?.as_deref(),
        Some("SELECT 1")
    );

    // B's row, the same compute, session and query ids, is untouched by both.
    let b_row = sqlx::query(
        "SELECT cancel_reason, principal_id, ended_by FROM query_history WHERE org_id = $1",
    )
    .bind(b.0)
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(
        b_row
            .try_get::<Option<String>, _>("cancel_reason")?
            .as_deref(),
        Some("b")
    );
    assert_eq!(b_row.try_get::<Option<String>, _>("principal_id")?, None);
    assert_eq!(b_row.try_get::<String, _>("ended_by")?, "platform");
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn under_another_holder_or_none_the_rewrite_deletes_nothing() -> TestResult {
    let (db, a, b) = two_orgs().await?;
    let mut admin = db.connect_admin().await?;
    platform_row(&mut admin, a, "a").await?;
    let old = ended_at(&mut admin, a).await?;
    let fill = r#"{"statement_text": "SELECT 1"}"#;
    for (org, ws) in [
        (None, None),
        (Some(a.0), None),
        (Some(b.0), Some(b.1)),
        // A's organization with B's workspace.
        (Some(a.0), Some(b.1)),
    ] {
        let mut tx = db.store.cross_organization().await?;
        hold(&mut tx, org, ws).await?;
        assert_eq!(
            rewrite(&mut tx, a, &old, fill, false).await?,
            None,
            "the rewrite found A's row under {org:?} {ws:?}"
        );
        tx.commit().await?;
    }
    let text: Option<String> =
        sqlx::query_scalar("SELECT statement_text FROM query_history WHERE org_id = $1")
            .bind(a.0)
            .fetch_one(&mut admin)
            .await?;
    assert_eq!(text, None);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn the_rewrite_refuses_a_key_or_relay_column_and_other_roles() -> TestResult {
    let (db, a, _) = two_orgs().await?;
    let mut admin = db.connect_admin().await?;
    platform_row(&mut admin, a, "a").await?;
    let old = ended_at(&mut admin, a).await?;
    for bad in [
        r#"{"org_id": "00000000-0000-0000-0000-000000000009"}"#,
        r#"{"query_id": "q2"}"#,
        r#"{"position": 1}"#,
        r#"{"insert_order": 1}"#,
        r#"{"no_such_column": 1}"#,
        "[1]",
    ] {
        let mut tx = db.store.cross_organization().await?;
        hold(&mut tx, Some(a.0), Some(a.1)).await?;
        let refused = rewrite(&mut tx, a, &old, bad, false).await;
        assert_eq!(
            sqlstate(refused).as_deref(),
            Some("22023"),
            "{bad} accepted"
        );
        tx.rollback().await?;
    }
    for role in [Role::App, Role::Position, Role::Housekeeping] {
        let mut conn = db.connect(role).await?;
        let mut tx = conn.begin().await?;
        hold(&mut tx, Some(a.0), Some(a.1)).await?;
        let refused = rewrite(&mut tx, a, &old, "{}", false).await;
        assert_eq!(
            sqlstate(refused).as_deref(),
            Some("42501"),
            "{} called the rewrite",
            role.name()
        );
        tx.rollback().await?;
        conn.close().await?;
    }
    admin.close().await?;
    Ok(())
}

/// The live row of `q1` as the end's upsert leaves it (`ended` at [`ENGINE_END`]'s seq 9), with its Submitted and
/// Started columns, written by the admin connection, with `statement_text` as a marker of the row.
async fn live_row(admin: &mut PgConnection, (org, ws): (Uuid, Uuid), marker: &str) -> TestResult {
    sqlx::query(
        "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, \
         principal_id, actor_id, statement_class, statement_text, submitted_at, started_at, ended_at, ended_by, \
         job_id, seq, submitted_seen) VALUES ($1, $2, 'c', 's', 'q1', 'm', 'ended', 'p', 'act', 'QUERY', $3, \
         '2026-12-04 12:00:00+00', '2026-12-04 12:00:01+00', '2026-12-04 12:00:05+00', 'engine', 'job', 9, true)",
    )
    .bind(org)
    .bind(ws)
    .bind(marker)
    .execute(admin)
    .await?;
    Ok(())
}

/// Calls the end insert of `q1` as the given connection's role.
async fn end(
    conn: &mut PgConnection,
    (org, ws): (Uuid, Uuid),
    new_row: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT query_history_end($1, $2, 'c', 's', 'q1', $3::jsonb)")
        .bind(org)
        .bind(ws)
        .bind(new_row)
        .fetch_one(conn)
        .await
}

const ENGINE_END: &str = r#"{"ended_at": "2026-12-04 12:00:05+00", "member_id": "m", "state": "finished",
    "seq": 9, "ended_by": "engine", "principal_id": "p2", "statement_class": null, "cpu_ns": 42}"#;

#[tokio::test]
async fn the_end_takes_the_holder_live_content_and_the_events_columns() -> TestResult {
    let (db, a, b) = two_orgs().await?;
    let mut admin = db.connect_admin().await?;
    live_row(&mut admin, a, "SELECT a").await?;
    live_row(&mut admin, b, "SELECT b").await?;
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    assert!(end(&mut tx, a, ENGINE_END).await?);
    tx.commit().await?;
    let rows = sqlx::query(
        "SELECT statement_text, principal_id, actor_id, statement_class, submitted_at::text AS submitted_at, \
         started_at::text AS started_at, job_id, cpu_ns, seq, ended_by, tags::text AS tags, result_cache_hit, \
         position FROM query_history WHERE org_id = $1",
    )
    .bind(a.0)
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(
        r.try_get::<Option<String>, _>("statement_text")?.as_deref(),
        Some("SELECT a")
    );
    assert_eq!(
        r.try_get::<Option<String>, _>("principal_id")?.as_deref(),
        Some("p2"),
        "the event's column wins"
    );
    assert_eq!(
        r.try_get::<Option<String>, _>("actor_id")?.as_deref(),
        Some("act")
    );
    assert_eq!(
        r.try_get::<Option<String>, _>("statement_class")?
            .as_deref(),
        Some("QUERY"),
        "a JSON null is no value"
    );
    assert_eq!(
        r.try_get::<Option<String>, _>("submitted_at")?.as_deref(),
        Some("2026-12-04 12:00:00+00")
    );
    assert_eq!(
        r.try_get::<Option<String>, _>("started_at")?.as_deref(),
        Some("2026-12-04 12:00:01+00")
    );
    assert_eq!(
        r.try_get::<Option<String>, _>("job_id")?.as_deref(),
        Some("job")
    );
    assert_eq!(r.try_get::<Option<i64>, _>("cpu_ns")?, Some(42));
    assert_eq!(r.try_get::<Option<i64>, _>("seq")?, Some(9));
    assert_eq!(r.try_get::<String, _>("ended_by")?, "engine");
    assert_eq!(
        r.try_get::<String, _>("tags")?,
        "{}",
        "a column neither gives takes its default"
    );
    assert!(!r.try_get::<bool, _>("result_cache_hit")?);
    assert_eq!(r.try_get::<Option<i64>, _>("position")?, None);
    // B has no history row; its live row is read by nobody.
    let b_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM query_history WHERE org_id = $1")
        .bind(b.0)
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(b_rows, 0);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn under_another_holder_or_none_the_end_inserts_nothing() -> TestResult {
    let (db, a, b) = two_orgs().await?;
    let mut admin = db.connect_admin().await?;
    live_row(&mut admin, a, "SELECT a").await?;
    for (org, ws) in [
        (None, None),
        (Some(a.0), None),
        (Some(b.0), Some(b.1)),
        (Some(a.0), Some(b.1)),
    ] {
        let mut tx = db.store.cross_organization().await?;
        hold(&mut tx, org, ws).await?;
        assert!(
            !end(&mut tx, a, ENGINE_END).await?,
            "the end found A's live row under {org:?} {ws:?}"
        );
        tx.commit().await?;
    }
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM query_history")
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(rows, 0);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn the_end_refuses_a_key_or_relay_column_and_other_roles() -> TestResult {
    let (db, a, _) = two_orgs().await?;
    let mut admin = db.connect_admin().await?;
    live_row(&mut admin, a, "SELECT a").await?;
    for bad in [
        r#"{"workspace_id": "00000000-0000-0000-0000-000000000009"}"#,
        r#"{"session_id": "s2"}"#,
        r#"{"positioned_at": "2026-12-04 12:00:00+00"}"#,
        r#"{"submitted_seen": true}"#,
        "null",
    ] {
        let mut tx = db.store.cross_organization().await?;
        hold(&mut tx, Some(a.0), Some(a.1)).await?;
        let refused = end(&mut tx, a, bad).await;
        assert_eq!(
            sqlstate(refused).as_deref(),
            Some("22023"),
            "{bad} accepted"
        );
        tx.rollback().await?;
    }
    for role in [Role::App, Role::Position, Role::Housekeeping] {
        let mut conn = db.connect(role).await?;
        let mut tx = conn.begin().await?;
        hold(&mut tx, Some(a.0), Some(a.1)).await?;
        let refused = end(&mut tx, a, ENGINE_END).await;
        assert_eq!(
            sqlstate(refused).as_deref(),
            Some("42501"),
            "{} called the end",
            role.name()
        );
        tx.rollback().await?;
        conn.close().await?;
    }
    admin.close().await?;
    Ok(())
}

/// The order rule: the end reads the live row only where the caller's upsert ended it at the new row's `seq`, and a
/// second call for one key and `ended_at` is a unique violation, never a second row.
#[tokio::test]
async fn the_end_needs_the_live_row_ended_at_its_seq_and_runs_once() -> TestResult {
    let (db, a, _) = two_orgs().await?;
    let mut admin = db.connect_admin().await?;
    live_row(&mut admin, a, "SELECT a").await?;
    for (state, seq) in [("running", 9), ("queued", 9), ("ended", 8), ("ended", 10)] {
        sqlx::query(
            "UPDATE query_live SET state = $1, seq = $2, \
             ended_at = CASE WHEN $1 = 'ended' THEN timestamptz '2026-12-04 12:00:05+00' END, \
             ended_by = CASE WHEN $1 = 'ended' THEN 'engine' END WHERE org_id = $3",
        )
        .bind(state)
        .bind(seq)
        .bind(a.0)
        .execute(&mut admin)
        .await?;
        let mut tx = db.store.cross_organization().await?;
        hold(&mut tx, Some(a.0), Some(a.1)).await?;
        assert!(
            !end(&mut tx, a, ENGINE_END).await?,
            "the end read a live row {state} at seq {seq}"
        );
        tx.commit().await?;
    }
    sqlx::query(
        "UPDATE query_live SET state = 'ended', seq = 9, ended_at = '2026-12-04 12:00:05+00' \
                 WHERE org_id = $1",
    )
    .bind(a.0)
    .execute(&mut admin)
    .await?;
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    assert!(end(&mut tx, a, ENGINE_END).await?);
    // Without its seq the new row matches no live row.
    assert!(!end(&mut tx, a, r#"{"ended_at": "2026-12-04 12:00:06+00"}"#).await?);
    tx.commit().await?;
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    let again = end(&mut tx, a, ENGINE_END).await;
    assert_eq!(sqlstate(again).as_deref(), Some("23505"));
    tx.rollback().await?;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM query_history")
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(rows, 1);
    admin.close().await?;
    Ok(())
}

/// An outbox row as the cross-organization role would insert it raw, under `(org, ws)`, plus `extra` columns.
async fn raw_outbox(
    conn: &mut PgConnection,
    (org, ws): (Uuid, Uuid),
    extra_cols: &str,
    extra_vals: &str,
    overriding: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO outbox (org_id, id, workspace_id, type, subject_type, subject_id, seq, actor, data, schema\
         {extra_cols}) {} VALUES ($1, $2, $3, 'query.state', 'query', $2, 1, '{{}}', '{{}}', 1{extra_vals})",
        if overriding { "OVERRIDING SYSTEM VALUE" } else { "" }
    )))
    .bind(org)
    .bind(Uuid::new_v4())
    .bind(ws)
    .execute(conn)
    .await?;
    Ok(())
}

/// The outbox grant (design note item 2): the content columns only, and the organization's policy.
#[tokio::test]
async fn the_role_inserts_outbox_content_only_and_for_its_holder() -> TestResult {
    let (db, a, b) = two_orgs().await?;
    for (cols, vals, overriding) in [
        (", position", ", 1", false),
        (", positioned_at", ", now()", false),
        (", insert_order", ", 1", true),
    ] {
        let mut tx = db.store.cross_organization().await?;
        hold(&mut tx, Some(a.0), Some(a.1)).await?;
        let refused = raw_outbox(&mut tx, a, cols, vals, overriding).await;
        assert_eq!(
            sqlstate(refused).as_deref(),
            Some("42501"),
            "{cols} accepted"
        );
        tx.rollback().await?;
    }
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    let refused = raw_outbox(&mut tx, b, "", "", false).await;
    assert_eq!(
        sqlstate(refused).as_deref(),
        Some("42501"),
        "B's row under A"
    );
    tx.rollback().await?;
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, None, None).await?;
    let refused = raw_outbox(&mut tx, a, "", "", false).await;
    assert_eq!(
        sqlstate(refused).as_deref(),
        Some("42501"),
        "a row with no holder"
    );
    tx.rollback().await?;
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    raw_outbox(&mut tx, a, "", "", false).await?;
    tx.rollback().await?;
    Ok(())
}

fn state_event(workspace: Option<Uuid>) -> NewEvent {
    NewEvent {
        id: Uuid::new_v4(),
        kind: "query.state".to_owned(),
        workspace_id: workspace,
        subject_type: "query".to_owned(),
        subject_id: Uuid::new_v4(),
        seq: 1,
        actor: r#"{"kind":"engine"}"#.to_owned(),
        data: r#"{"state":"queued"}"#.to_owned(),
        schema: 1,
    }
}

/// `append_holder` takes the organization and the workspace from the settings, never the event.
#[tokio::test]
async fn append_holder_writes_under_the_holder_only() -> TestResult {
    let (db, a, b) = two_orgs().await?;
    for (org, ws) in [(None, None), (Some(a.0), None), (None, Some(a.1))] {
        let mut tx = db.store.cross_organization().await?;
        hold(&mut tx, org, ws).await?;
        let refused = outbox::append_holder(&mut tx, &state_event(Some(a.1))).await;
        assert!(
            matches!(refused, Err(StoreError::Refused(_))),
            "appended under {org:?} {ws:?}: {refused:?}"
        );
        tx.rollback().await?;
    }
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    // The event names B's workspace; the row gets the holder's.
    let event = state_event(Some(b.1));
    outbox::append_holder(&mut tx, &event).await?;
    outbox::wake_relay(&mut tx).await?;
    tx.commit().await?;
    let mut admin = db.connect_admin().await?;
    let (org, ws): (Uuid, Option<Uuid>) =
        sqlx::query_as("SELECT org_id, workspace_id FROM outbox WHERE id = $1")
            .bind(event.id)
            .fetch_one(&mut admin)
            .await?;
    assert_eq!((org, ws), (a.0, Some(a.1)));
    admin.close().await?;
    Ok(())
}

/// `query.state`'s subject id: the note's vectors, and ids holding `/` do not collide.
#[test]
fn the_query_subject_id_matches_the_vectors() -> TestResult {
    let ws = Uuid::parse_str("0b6f3c2e-7a41-4d6e-9b1a-2f5c8d9e0a13")?;
    for (compute, session, query, want) in [
        (
            "cmp_1",
            "s1",
            "q-42",
            "fb49899b-3525-5ed5-b0b3-edd35617e715",
        ),
        ("a/b", "c", "q", "2a7d98dc-a3eb-5960-aa06-6bb09adcbdd3"),
        ("a", "b/c", "q", "1012b111-ada4-545d-8eb0-4493e9420b85"),
    ] {
        assert_eq!(
            query_subject_id(ws, compute, session, query).to_string(),
            want,
            "{compute} {session} {query}"
        );
    }
    assert_ne!(
        query_subject_id(ws, "a/b", "c", "q"),
        query_subject_id(ws, "a", "b/c", "q")
    );
    Ok(())
}

/// The platform's end: the close's statement, as the role under the holder, ends one member's rows by `member_id`;
/// `query_history_end` with a null `seq` copies the live row's principal and statement text into the platform's
/// history row only from a row the platform ended at that `ended_at`.
#[tokio::test]
async fn the_platform_end_finds_its_member_and_keeps_the_live_content() -> TestResult {
    let (db, a, b) = two_orgs().await?;
    let mut admin = db.connect_admin().await?;
    live_row(&mut admin, a, "SELECT a").await?;
    live_row(&mut admin, b, "SELECT b").await?;
    // Each organization: q1 running on member m, q2 running on member m2.
    for org in [a, b] {
        sqlx::query("UPDATE query_live SET state = 'running', ended_at = NULL, ended_by = NULL WHERE org_id = $1")
            .bind(org.0)
            .execute(&mut admin)
            .await?;
        sqlx::query(
            "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, seq) \
             VALUES ($1, $2, 'c', 's', 'q2', 'm2', 'running', 1)",
        )
        .bind(org.0)
        .bind(org.1)
        .execute(&mut admin)
        .await?;
    }
    let close = "2026-12-04 12:00:07+00";
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    let ended: Vec<(String, i64)> = sqlx::query_as(
        "UPDATE query_live SET state = 'ended', ended_by = 'platform', ended_at = $1::timestamptz, \
         state_seq = state_seq + 1 WHERE compute_id = 'c' AND member_id = 'm' AND state IN ('queued', 'running') \
         RETURNING query_id, state_seq",
    )
    .bind(close)
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(ended, [("q1".to_owned(), 1)], "member m's rows of A only");
    let platform = format!(
        r#"{{"ended_at": "{close}", "member_id": "m", "state": "failed", "ended_by": "platform",
            "error_class": "KRISHIV_COMPUTE_MEMBER_LOST"}}"#
    );
    // At another `ended_at` it finds nothing.
    assert!(
        !end(
            &mut tx,
            a,
            r#"{"ended_at": "2026-12-04 12:00:08+00", "ended_by": "platform"}"#
        )
        .await?
    );
    assert!(end(&mut tx, a, &platform).await?);
    tx.commit().await?;
    let (text, principal, by): (Option<String>, Option<String>, String) = sqlx::query_as(
        "SELECT statement_text, principal_id, ended_by FROM query_history WHERE org_id = $1",
    )
    .bind(a.0)
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(
        (text.as_deref(), principal.as_deref(), by.as_str()),
        (Some("SELECT a"), Some("p"), "platform")
    );
    // B's rows and A's other member are untouched.
    let running: i64 =
        sqlx::query_scalar("SELECT count(*) FROM query_live WHERE state = 'running'")
            .fetch_one(&mut admin)
            .await?;
    assert_eq!(running, 3);
    // An engine-ended row at that `ended_at` is not the platform's: no copy.
    sqlx::query(
        "UPDATE query_live SET state = 'ended', ended_by = 'engine', ended_at = $2::timestamptz \
                 WHERE org_id = $1 AND query_id = 'q1'",
    )
    .bind(b.0)
    .bind(close)
    .execute(&mut admin)
    .await?;
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(b.0), Some(b.1)).await?;
    assert!(!end(&mut tx, b, &platform).await?);
    tx.rollback().await?;
    // Under another holder nothing is copied.
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(b.0), Some(b.1)).await?;
    assert!(!end(&mut tx, a, &platform).await?);
    tx.rollback().await?;
    admin.close().await?;
    Ok(())
}

/// `query_history_platform_end` as the given connection's role: the newest platform-ended `ended_at` of `q1` at or
/// before `before`.
async fn platform_end(
    conn: &mut PgConnection,
    (org, ws): (Uuid, Uuid),
    before: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT query_history_platform_end($1, $2, 'c', 's', 'q1', $3::timestamptz)::text",
    )
    .bind(org)
    .bind(ws)
    .bind(before)
    .fetch_one(conn)
    .await
}

/// A history row of `q1` ended by `by` at `at` (admin connection); an engine end carries a `seq`, the platform's none.
async fn ended_row(
    admin: &mut PgConnection,
    (org, ws): (Uuid, Uuid),
    at: &str,
    by: &str,
) -> TestResult {
    sqlx::query(
        "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
         state, seq, ended_by) VALUES ($1, $2, 'c', 's', 'q1', $3::timestamptz, 'm', 'failed', \
         CASE WHEN $4 = 'engine' THEN 1 END, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(at)
    .bind(by)
    .execute(admin)
    .await?;
    Ok(())
}

/// The platform-end lookup (review of 873ea094c, finding 2): the holder's platform rows only, the newest at or before
/// `before`; an engine-ended row or a later one is not answered, and no other role may call it.
#[tokio::test]
async fn the_platform_end_answers_the_holder_newest_platform_row_before_the_bound() -> TestResult {
    let (db, a, b) = two_orgs().await?;
    let mut admin = db.connect_admin().await?;
    // Four instants of today's partition, 10 seconds apart: t[0] < t[1] < t[2] < t[3].
    let t: Vec<String> = sqlx::query_scalar(
        "SELECT (date_trunc('second', now()) - s * interval '10 seconds')::text \
         FROM unnest(ARRAY[3, 2, 1, 0]) s",
    )
    .fetch_all(&mut admin)
    .await?;
    ended_row(&mut admin, a, &t[0], "platform").await?;
    ended_row(&mut admin, a, &t[1], "platform").await?;
    ended_row(&mut admin, a, &t[2], "engine").await?;
    ended_row(&mut admin, b, &t[1], "engine").await?;
    let between: String =
        sqlx::query_scalar("SELECT ($1::timestamptz + interval '5 seconds')::text")
            .bind(&t[0])
            .fetch_one(&mut admin)
            .await?;
    let earlier: String =
        sqlx::query_scalar("SELECT ($1::timestamptz - interval '1 second')::text")
            .bind(&t[0])
            .fetch_one(&mut admin)
            .await?;

    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    for (before, want, why) in [
        (
            &t[3],
            Some(&t[1]),
            "the newer platform row, not the later engine-ended one",
        ),
        (&t[1], Some(&t[1]), "a row at the bound is answered"),
        (
            &between,
            Some(&t[0]),
            "a platform row after the bound is not",
        ),
        (&earlier, None, "no platform row at or before the bound"),
    ] {
        assert_eq!(
            platform_end(&mut tx, a, before).await?.as_ref(),
            want,
            "{why}"
        );
    }
    tx.rollback().await?;

    // B has an engine-ended row only.
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(b.0), Some(b.1)).await?;
    assert_eq!(
        platform_end(&mut tx, b, &t[3]).await?,
        None,
        "an engine-ended row"
    );
    tx.rollback().await?;

    for (org, ws) in [
        (None, None),
        (Some(a.0), None),
        (Some(b.0), Some(b.1)),
        // A's organization with B's workspace.
        (Some(a.0), Some(b.1)),
    ] {
        let mut tx = db.store.cross_organization().await?;
        hold(&mut tx, org, ws).await?;
        assert_eq!(
            platform_end(&mut tx, a, &t[3]).await?,
            None,
            "A's row answered under {org:?} {ws:?}"
        );
        tx.rollback().await?;
    }

    for role in [Role::App, Role::Position, Role::Housekeeping] {
        let mut conn = db.connect(role).await?;
        let mut tx = conn.begin().await?;
        hold(&mut tx, Some(a.0), Some(a.1)).await?;
        let refused = platform_end(&mut tx, a, &t[3]).await;
        assert_eq!(
            sqlstate(refused).as_deref(),
            Some("42501"),
            "{} called the platform-end lookup",
            role.name()
        );
        tx.rollback().await?;
        conn.close().await?;
    }
    admin.close().await?;
    Ok(())
}

/// The diagnosis queue of a holder (OP-1 piece 6): each due row's `ended_at`, and whether its `due_at` is 2 minutes
/// after it (`true`) or the insert's time because that had passed (`false`), oldest end first.
async fn due_rows(
    admin: &mut PgConnection,
    (org, ws): (Uuid, Uuid),
) -> Result<Vec<(String, bool)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT ended_at::text, due_at = ended_at + interval '2 minutes' FROM query_diagnoses_due \
         WHERE org_id = $1 AND workspace_id = $2 AND query_id = 'q1' AND tries = 0 ORDER BY ended_at",
    )
    .bind(org)
    .bind(ws)
    .fetch_all(admin)
    .await
}

/// OP-1 piece 6: `query_history_end()` queues the diagnosis of a failed or cancelled end, in its own transaction and
/// under the holder, due 2 minutes after the end or now when that has passed; a finished end queues nothing.
#[tokio::test]
async fn a_failed_or_cancelled_end_queues_its_diagnosis_and_a_finished_one_none() -> TestResult {
    let (db, a, b) = two_orgs().await?;
    let mut admin = db.connect_admin().await?;
    live_row(&mut admin, a, "SELECT a").await?;
    live_row(&mut admin, b, "SELECT b").await?;
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    let failed = r#"{"ended_at": "2026-12-04 12:00:05+00", "member_id": "m", "state": "failed", "seq": 9,
                     "ended_by": "engine", "error_class": "DIVIDE_BY_ZERO"}"#;
    assert!(end(&mut tx, a, failed).await?);
    tx.commit().await?;
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(b.0), Some(b.1)).await?;
    assert!(end(&mut tx, b, ENGINE_END).await?);
    tx.commit().await?;
    assert_eq!(
        due_rows(&mut admin, a).await?,
        [("2026-12-04 12:00:05+00".to_owned(), false)],
        "a late end is due at once"
    );
    assert_eq!(due_rows(&mut admin, b).await?, []);

    // A recent cancelled end is due 2 minutes after it; a rolled-back end leaves no due row.
    let recent: String = sqlx::query_scalar("SELECT date_trunc('second', now())::text")
        .fetch_one(&mut admin)
        .await?;
    let cancelled = format!(
        r#"{{"ended_at": "{recent}", "member_id": "m", "state": "cancelled", "seq": 9, "ended_by": "engine"}}"#
    );
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(b.0), Some(b.1)).await?;
    assert!(end(&mut tx, b, &cancelled).await?);
    tx.rollback().await?;
    assert_eq!(due_rows(&mut admin, b).await?, []);
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(b.0), Some(b.1)).await?;
    assert!(end(&mut tx, b, &cancelled).await?);
    tx.commit().await?;
    let queued: Vec<String> = due_rows(&mut admin, b)
        .await?
        .into_iter()
        .filter_map(|(at, two_minutes)| two_minutes.then_some(at))
        .collect();
    assert_eq!(queued.len(), 1);
    admin.close().await?;
    Ok(())
}

/// OP-1 piece 6: every replace of a history row queues a diagnosis of the new row, whatever its state: the engine's
/// `Finished` over the platform's failure (the task then deletes the old diagnosis and stores none) and the fill of
/// a late Submitted (which may bring `statement_class`). A rewrite that finds no row queues nothing.
#[tokio::test]
async fn every_replace_queues_the_new_rows_diagnosis_whatever_its_state() -> TestResult {
    let (db, a, b) = two_orgs().await?;
    let mut admin = db.connect_admin().await?;
    platform_row(&mut admin, a, "a").await?;
    let old = ended_at(&mut admin, a).await?;
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    let fill = r#"{"principal_id": "p", "statement_class": "QUERY"}"#;
    assert_eq!(
        rewrite(&mut tx, a, &old, fill, false).await?.as_deref(),
        Some("failed")
    );
    tx.commit().await?;
    assert_eq!(due_rows(&mut admin, a).await?.len(), 1, "the fill");

    let engine_end: String =
        sqlx::query_scalar("SELECT ($1::timestamptz + interval '2 seconds')::text")
            .bind(&old)
            .fetch_one(&mut admin)
            .await?;
    let finished = format!(
        r#"{{"ended_at": "{engine_end}", "member_id": "m", "state": "finished", "seq": 4, "ended_by": "engine"}}"#
    );
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(a.0), Some(a.1)).await?;
    assert_eq!(
        rewrite(&mut tx, a, &old, &finished, true).await?.as_deref(),
        Some("failed")
    );
    tx.commit().await?;
    let due: Vec<String> = due_rows(&mut admin, a)
        .await?
        .into_iter()
        .map(|(at, _)| at)
        .collect();
    assert_eq!(
        due,
        [old.clone(), engine_end],
        "the engine's end, at its own ended_at"
    );

    // Nothing to replace (B has no row): no due row.
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(b.0), Some(b.1)).await?;
    assert_eq!(rewrite(&mut tx, b, &old, fill, false).await?, None);
    tx.commit().await?;
    assert_eq!(due_rows(&mut admin, b).await?, []);
    admin.close().await?;
    Ok(())
}

/// OP-1 piece 6: the two functions queue as the owner under the holder only: the owner's insert policy has
/// tenancy's expression, so the role under another holder cannot place a due row in A, and neither can a direct
/// insert of the cross-organization role.
#[tokio::test]
async fn the_queue_takes_the_holders_rows_only() -> TestResult {
    let (db, a, b) = two_orgs().await?;
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(b.0), Some(b.1)).await?;
    let r = sqlx::query(
        "INSERT INTO query_diagnoses_due (org_id, workspace_id, compute_id, session_id, query_id, ended_at, due_at) \
         VALUES ($1, $2, 'c', 's', 'q1', now(), now())",
    )
    .bind(a.0)
    .bind(a.1)
    .execute(&mut *tx)
    .await;
    assert_eq!(sqlstate(r).as_deref(), Some("42501"));
    tx.rollback().await?;
    // Its own holder's row it inserts (`record_ends` from housekeeping), and reads back no content.
    let mut tx = db.store.cross_organization().await?;
    hold(&mut tx, Some(b.0), Some(b.1)).await?;
    sqlx::query(
        "INSERT INTO query_diagnoses_due (org_id, workspace_id, compute_id, session_id, query_id, ended_at, due_at) \
         VALUES ($1, $2, 'c', 's', 'q1', now(), now())",
    )
    .bind(b.0)
    .bind(b.1)
    .execute(&mut *tx)
    .await?;
    let r = sqlx::query_scalar::<_, String>("SELECT query_id FROM query_diagnoses_due")
        .fetch_all(&mut *tx)
        .await;
    assert_eq!(
        sqlstate(r).as_deref(),
        Some("42501"),
        "the key is not the role's to read"
    );
    tx.rollback().await?;
    Ok(())
}
