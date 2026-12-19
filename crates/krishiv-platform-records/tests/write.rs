// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Records ingest, the transaction (`write::ingest`) on the migrated schema as the cross-organization role: one
//! test per path of `query_live`, the history row, a replay and the final batch.

use std::error::Error;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_collector::reader::{Line, Position};
use krishiv_platform_collector::run::IngestBatch;
use krishiv_platform_records::ingest::{Refusal, Window};
use krishiv_platform_records::write::{IngestError, Member, Written, ingest};
use krishiv_platform_store::outbox::{APPENDED, query_subject_id};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use sqlx::postgres::PgListener;
use sqlx::{Connection, PgConnection, Row};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Fixture {
    db: TestDb,
    member: Member,
    now_ms: i64,
    window: Window,
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'o')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', 'o', 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let now = Timestamp::now();
    Ok(Fixture {
        db,
        member: Member {
            org_id: org,
            workspace_id: ws,
            compute_id: "c1".to_owned(),
            member_id: "m1".to_owned(),
        },
        // Whole seconds, so the times read back as text compare simply.
        now_ms: now.as_second() * 1000,
        window: Window {
            today: now.to_zoned(jiff::tz::TimeZone::UTC).date(),
            oldest_kept: None,
        },
    })
}

fn query() -> &'static str {
    r#""query":{"query_id":"q1","session_id":"s1","principal":"p@x","delegated_by":"agent-1","compute_id":"c1","trace_id":"t1","tags":{"job":"j1"},"stage_id":null,"task_id":null,"attempt":null,"worker_id":null}"#
}

fn event(seq: u64, ms: i64, kind: &str) -> String {
    format!(
        r#"{{"schema":"krishiv.event.v1","minor":1,"seq":{seq},"emitted_at_ms":{ms},{},{kind}}}"#,
        query()
    )
}

fn submitted(seq: u64, ms: i64) -> String {
    event(
        seq,
        ms,
        r#""kind":"submitted","statement_class":"query","text":"SELECT 1""#,
    )
}

fn started(seq: u64, ms: i64) -> String {
    event(
        seq,
        ms,
        r#""kind":"started","resource_group":"default","queued_ns":5"#,
    )
}

fn usage(kind: &str) -> String {
    format!(
        r#""usage":{{"record_id":{{"session_id":"s1","query_id":"q1","worker_id":null,"seq":3}},"kind":"{kind}","principal":"p@x","delegated_by":"agent-1","session_id":"s1","compute_id":"c1","workload_class":"interactive","resource_group":"default","statement_class":"query","window_start_ms":0,"window_end_ms":0,"wall_ns":1000,"queued_ns":5,"cpu_ns":900,"bytes_scanned":4096,"rows_read":10,"files_read":1,"bytes_written":null,"rows_written":null,"files_written":null,"spill_bytes":0,"spill_files":0,"peak_memory_bytes":65536,"result_cache_hit":false}}"#
    )
}

fn finished(seq: u64, ms: i64, state: &str) -> String {
    event(
        seq,
        ms,
        &format!(
            r#""kind":"finished","state":"{state}",{},"error_class":null,"statement_class":"query","result_cache_hit":false"#,
            usage("final")
        ),
    )
}

fn progress(seq: u64, ms: i64) -> String {
    event(
        seq,
        ms,
        &format!(r#""kind":"progress",{}"#, usage("progress")),
    )
}

fn cancelled(seq: u64, ms: i64) -> String {
    event(
        seq,
        ms,
        &format!(r#""kind":"cancelled","reason":"user",{}"#, usage("final")),
    )
}

/// A batch of `lines`, numbered from `first` in generation 1, through its last line.
fn batch(first: u64, lines: &[String], final_batch: bool) -> IngestBatch {
    let records: Vec<Line> = lines
        .iter()
        .zip(first..)
        .map(|(text, line)| Line {
            generation: 1,
            line,
            text: text.clone(),
        })
        .collect();
    let through = Position {
        generation: 1,
        line: records.last().map_or(first, |l| l.line),
    };
    IngestBatch {
        records,
        through,
        final_batch,
    }
}

async fn post(f: &Fixture, first: u64, lines: &[String]) -> Result<Written, IngestError> {
    ingest(&f.db.store, &f.member, batch(first, lines, false), f.window).await
}

/// The live row of `q1`, as the admin reads it.
async fn live(admin: &mut PgConnection) -> Result<Option<sqlx::postgres::PgRow>, sqlx::Error> {
    sqlx::query(
        "SELECT state, seq, principal_id, actor_id, statement_text, submitted_at IS NOT NULL AS submitted, \
         started_at IS NOT NULL AS started, ended_at::text AS ended_at, ended_by, submitted_seen, state_seq \
         FROM query_live WHERE query_id = 'q1'",
    )
    .fetch_optional(admin)
    .await
}

async fn history(admin: &mut PgConnection) -> Result<Vec<sqlx::postgres::PgRow>, sqlx::Error> {
    sqlx::query(
        "SELECT state, seq, ended_by, ended_at::text AS ended_at, statement_text, principal_id, actor_id, \
         statement_class, submitted_at IS NOT NULL AS submitted, started_at IS NOT NULL AS started, cpu_ns, \
         error_class, cancel_reason, trace_id, tags->>'job' AS job, member_id \
         FROM query_history WHERE query_id = 'q1' ORDER BY insert_order",
    )
    .fetch_all(admin)
    .await
}

async fn ended_at_text(admin: &mut PgConnection, ms: i64) -> Result<String, sqlx::Error> {
    sqlx::query_scalar("SELECT ('epoch'::timestamptz + $1 * interval '1 millisecond')::text")
        .bind(ms)
        .fetch_one(admin)
        .await
}

#[tokio::test]
async fn a_query_in_order_ends_in_one_history_row_with_its_statement() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let w = post(
        &f,
        1,
        &[
            submitted(1, t - 3000),
            event(2, t - 2500, r#""kind":"queued""#),
            started(3, t - 2000),
            progress(4, t - 1000),
        ],
    )
    .await?;
    assert_eq!((w.applied, w.stale), (3, 1), "{w:?}");
    let mut admin = f.db.connect_admin().await?;
    let row = live(&mut admin).await?.ok_or("no live row")?;
    assert_eq!(row.try_get::<String, _>("state")?, "running");
    assert_eq!(row.try_get::<i64, _>("seq")?, 3);
    assert!(row.try_get::<bool, _>("submitted")? && row.try_get::<bool, _>("started")?);
    assert!(row.try_get::<bool, _>("submitted_seen")?);

    // The end comes in a later batch: the history row takes the statement from the live row.
    let w = post(&f, 5, &[finished(5, t, "succeeded")]).await?;
    assert_eq!(w.applied, 1);
    let row = live(&mut admin).await?.ok_or("no live row")?;
    assert_eq!(row.try_get::<String, _>("state")?, "ended");
    assert_eq!(
        row.try_get::<Option<String>, _>("ended_by")?.as_deref(),
        Some("engine")
    );
    let rows = history(&mut admin).await?;
    assert_eq!(rows.len(), 1);
    let h = &rows[0];
    assert_eq!(h.try_get::<String, _>("state")?, "finished");
    assert_eq!(h.try_get::<Option<i64>, _>("seq")?, Some(5));
    assert_eq!(
        h.try_get::<Option<String>, _>("statement_text")?.as_deref(),
        Some("SELECT 1")
    );
    assert_eq!(
        h.try_get::<Option<String>, _>("principal_id")?.as_deref(),
        Some("p@x")
    );
    assert_eq!(
        h.try_get::<Option<String>, _>("actor_id")?.as_deref(),
        Some("agent-1")
    );
    assert_eq!(
        h.try_get::<Option<String>, _>("statement_class")?
            .as_deref(),
        Some("query")
    );
    assert!(h.try_get::<bool, _>("submitted")? && h.try_get::<bool, _>("started")?);
    assert_eq!(h.try_get::<Option<i64>, _>("cpu_ns")?, Some(900));
    assert_eq!(
        h.try_get::<Option<String>, _>("trace_id")?.as_deref(),
        Some("t1")
    );
    assert_eq!(
        h.try_get::<Option<String>, _>("job")?.as_deref(),
        Some("j1")
    );
    assert_eq!(h.try_get::<String, _>("member_id")?, "m1");
    assert_eq!(
        h.try_get::<String, _>("ended_at")?,
        ended_at_text(&mut admin, t).await?
    );
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_replayed_batch_changes_nothing_and_the_position_holds() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let lines = [submitted(1, t - 1000), finished(2, t, "failed")];
    post(&f, 1, &lines).await?;
    let again = post(&f, 1, &lines).await?;
    assert_eq!(again.counts.duplicates, 2);
    assert_eq!(again.applied, 0);
    let mut admin = f.db.connect_admin().await?;
    assert_eq!(history(&mut admin).await?.len(), 1);
    let (generation, line): (i64, i64) = sqlx::query_as(
        "SELECT (position->>'generation')::bigint, (position->>'line')::bigint FROM ingest_positions \
         WHERE member_id = 'm1' AND stream = 'events'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!((generation, line), (1, 2));
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn an_ended_row_takes_only_a_later_end() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    post(
        &f,
        1,
        &[submitted(1, t - 3000), finished(4, t - 2000, "succeeded")],
    )
    .await?;
    // A buffered Started flushed after the end, and a lower end: nothing.
    let w = post(
        &f,
        3,
        &[started(2, t - 2500), finished(3, t - 2400, "failed")],
    )
    .await?;
    assert_eq!((w.applied, w.stale, w.events), (0, 2, 0), "{w:?}");
    // A higher-seq end (a write whose commit failed) replaces the history row and moves ended_at.
    let w = post(&f, 5, &[finished(6, t, "failed")]).await?;
    assert_eq!((w.applied, w.late), (1, 0), "{w:?}");
    let mut admin = f.db.connect_admin().await?;
    // Another engine end state over a lower engine end sends its own event, numbered after the first end's; the
    // two refused records sent nothing.
    assert_eq!(w.events, 1, "{w:?}");
    assert_eq!(
        events(&f, &mut admin).await?,
        [
            (1, "queued".to_owned()),
            (2, "finished".to_owned()),
            (3, "failed".to_owned())
        ]
    );
    let rows = history(&mut admin).await?;
    assert_eq!(rows.len(), 1, "the replace is a delete and an insert");
    let h = &rows[0];
    assert_eq!(h.try_get::<String, _>("state")?, "failed");
    assert_eq!(h.try_get::<Option<i64>, _>("seq")?, Some(6));
    assert_eq!(
        h.try_get::<Option<String>, _>("statement_text")?.as_deref(),
        Some("SELECT 1")
    );
    let want = ended_at_text(&mut admin, t).await?;
    assert_eq!(h.try_get::<String, _>("ended_at")?, want);
    let row = live(&mut admin).await?.ok_or("no live row")?;
    assert_eq!(row.try_get::<Option<String>, _>("ended_at")?, Some(want));
    assert_eq!(row.try_get::<i64, _>("seq")?, 6);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn an_engine_end_replaces_the_platforms_end() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    post(&f, 1, &[submitted(1, t - 3000), started(2, t - 2000)]).await?;
    let mut admin = f.db.connect_admin().await?;
    // The member was lost: the interval close ends the row as the platform's (seq kept) with its history row.
    sqlx::query(
        "UPDATE query_live SET state = 'ended', ended_at = date_trunc('second', now()) - interval '1 second', \
         ended_by = 'platform' WHERE query_id = 'q1'",
    )
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
         state, error_class, seq, ended_by, statement_text) SELECT org_id, workspace_id, compute_id, session_id, \
         query_id, ended_at, member_id, 'failed', 'KRISHIV_COMPUTE_MEMBER_LOST', NULL, 'platform', statement_text \
         FROM query_live WHERE query_id = 'q1'",
    )
    .execute(&mut admin)
    .await?;
    let w = post(&f, 3, &[cancelled(3, t)]).await?;
    assert_eq!((w.applied, w.late), (1, 0), "{w:?}");
    let rows = history(&mut admin).await?;
    assert_eq!(rows.len(), 1);
    let h = &rows[0];
    assert_eq!(h.try_get::<String, _>("state")?, "cancelled");
    assert_eq!(h.try_get::<String, _>("ended_by")?, "engine");
    assert_eq!(
        h.try_get::<Option<String>, _>("cancel_reason")?.as_deref(),
        Some("user")
    );
    assert_eq!(
        h.try_get::<Option<String>, _>("error_class")?.as_deref(),
        None,
        "the platform's error class is not the engine end's outcome"
    );
    admin.close().await?;
    Ok(())
}

/// The `tags` of the query's one history row.
async fn tags(admin: &mut PgConnection) -> Result<serde_json::Value, Box<dyn Error>> {
    let text: String =
        sqlx::query_scalar("SELECT tags::text FROM query_history WHERE query_id = 'q1'")
            .fetch_one(admin)
            .await?;
    Ok(serde_json::from_str(&text)?)
}

/// The platform's end came first: the engine's end keeps the `source` the platform wrote, over one a client sent,
/// and adds its own tags.
#[tokio::test]
async fn an_engine_end_keeps_the_source_of_the_platforms_row() -> TestResult {
    for (sent, want) in [
        ("{}", serde_json::json!({"source": "sql_editor"})),
        (
            r#"{"job":"j1","source":"bi_tool"}"#,
            serde_json::json!({"job": "j1", "source": "sql_editor"}),
        ),
    ] {
        let f = fixture().await?;
        let t = f.now_ms;
        post(&f, 1, &[submitted(1, t - 3000)]).await?;
        let mut admin = f.db.connect_admin().await?;
        sqlx::query(
            "UPDATE query_live SET state = 'ended', ended_at = date_trunc('second', now()) - interval '1 second', \
             ended_by = 'platform' WHERE query_id = 'q1'",
        )
        .execute(&mut admin)
        .await?;
        sqlx::query(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
             member_id, state, ended_by, tags) SELECT org_id, workspace_id, compute_id, session_id, query_id, \
             ended_at, member_id, 'finished', 'platform', '{\"source\": \"sql_editor\"}' \
             FROM query_live WHERE query_id = 'q1'",
        )
        .execute(&mut admin)
        .await?;
        let end = finished(2, t, "succeeded")
            .replace(r#""tags":{"job":"j1"}"#, &format!(r#""tags":{sent}"#));
        let w = post(&f, 2, &[end]).await?;
        assert_eq!((w.applied, w.late), (1, 0), "{w:?}");
        assert_eq!(tags(&mut admin).await?, want);
        admin.close().await?;
    }
    Ok(())
}

/// A compute and a pending statement of `origin` on it, with these compute, session and operation ids.
async fn statement(
    f: &Fixture,
    admin: &mut PgConnection,
    origin: &str,
    [compute, session, operation]: [Uuid; 3],
) -> TestResult {
    let owner = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4)",
    )
    .bind(f.member.org_id)
    .bind(f.member.workspace_id)
    .bind(compute)
    .bind(owner)
    .execute(&mut *admin)
    .await?;
    sqlx::query(
        "INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, jti, compute_id, \
         session_id, operation_id, idempotency_key, request_hash, state, created_at, expires_at) \
         VALUES ($1, $2, $3, $4, $5, CASE WHEN $5 = 'mcp' THEN 'j' END, $6, $7, $8, 'k', \
         decode(repeat('00', 32), 'hex'), 'pending', now(), now() + interval '1 hour')",
    )
    .bind(f.member.org_id)
    .bind(f.member.workspace_id)
    .bind(Uuid::new_v4())
    .bind(owner)
    .bind(origin)
    .bind(compute)
    .bind(session)
    .bind(operation)
    .execute(&mut *admin)
    .await?;
    Ok(())
}

/// The engine's events came first, so the statement's end writes no row: the engine end's row takes its `source`
/// from the statement whose run the query is, over one a client sent. A query no statement ran keeps the client's.
#[tokio::test]
async fn an_engine_end_takes_the_source_of_its_statement() -> TestResult {
    for (origin, want) in [
        (Some("console"), "sql_editor"),
        (Some("mcp"), "agent"),
        (Some("load"), "other"),
        (None, "bi_tool"),
    ] {
        let mut f = fixture().await?;
        let t = f.now_ms;
        let (compute, session, operation) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        f.member.compute_id = compute.to_string();
        let mut admin = f.db.connect_admin().await?;
        if let Some(origin) = origin {
            statement(&f, &mut admin, origin, [compute, session, operation]).await?;
        }
        let of = |line: String| {
            line.replace(
                r#""query_id":"q1""#,
                &format!(r#""query_id":"{operation}""#),
            )
            .replace(
                r#""session_id":"s1""#,
                &format!(r#""session_id":"{session}""#),
            )
            .replace(
                r#""compute_id":"c1""#,
                &format!(r#""compute_id":"{compute}""#),
            )
            .replace(
                r#""tags":{"job":"j1"}"#,
                r#""tags":{"job":"j1","source":"bi_tool"}"#,
            )
        };
        let w = post(
            &f,
            1,
            &[of(submitted(1, t - 1000)), of(finished(2, t, "succeeded"))],
        )
        .await?;
        assert_eq!(w.applied, 2, "{w:?}");
        let text: String =
            sqlx::query_scalar("SELECT tags::text FROM query_history WHERE query_id = $1")
                .bind(operation.to_string())
                .fetch_one(&mut admin)
                .await?;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&text)?,
            serde_json::json!({"job": "j1", "source": want}),
            "{origin:?}"
        );
        admin.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_late_submitted_fills_the_ended_rows_once() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    // Two readers: the end is ingested before its Submitted.
    post(&f, 1, &[finished(3, t, "succeeded")]).await?;
    let mut admin = f.db.connect_admin().await?;
    let rows = history(&mut admin).await?;
    assert_eq!(
        rows[0].try_get::<Option<String>, _>("statement_text")?,
        None
    );
    assert_eq!(
        rows[0]
            .try_get::<Option<String>, _>("principal_id")?
            .as_deref(),
        Some("p@x"),
        "the end carries the principal"
    );
    let w = post(&f, 2, &[submitted(1, t - 2000)]).await?;
    assert_eq!((w.applied, w.late, w.events), (1, 0, 0), "{w:?}");
    // The end was the query's first event: one query.state at seq 1; the fill sends none.
    assert_eq!(events(&f, &mut admin).await?, [(1, "finished".to_owned())]);
    let rows = history(&mut admin).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]
            .try_get::<Option<String>, _>("statement_text")?
            .as_deref(),
        Some("SELECT 1")
    );
    assert_eq!(
        rows[0].try_get::<String, _>("state")?,
        "finished",
        "no state change"
    );
    assert_eq!(
        rows[0].try_get::<Option<i64>, _>("seq")?,
        Some(3),
        "seq kept"
    );
    let row = live(&mut admin).await?.ok_or("no live row")?;
    assert_eq!(row.try_get::<i64, _>("seq")?, 3);
    assert!(row.try_get::<bool, _>("submitted_seen")?);
    // A second Submitted (another line, same query) finds it seen: nothing.
    let w = post(&f, 3, &[submitted(2, t - 1500)]).await?;
    assert_eq!((w.applied, w.stale), (0, 1), "{w:?}");
    assert_eq!(history(&mut admin).await?.len(), 1);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn the_final_batch_sets_final_at_once_and_a_refusal_writes_nothing() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    ingest(
        &f.db.store,
        &f.member,
        batch(1, &[submitted(1, t)], true),
        f.window,
    )
    .await?;
    let mut admin = f.db.connect_admin().await?;
    let first: String =
        sqlx::query_scalar("SELECT final_at::text FROM ingest_positions WHERE member_id = 'm1'")
            .fetch_one(&mut admin)
            .await?;
    ingest(&f.db.store, &f.member, batch(2, &[], true), f.window).await?;
    let again: String =
        sqlx::query_scalar("SELECT final_at::text FROM ingest_positions WHERE member_id = 'm1'")
            .fetch_one(&mut admin)
            .await?;
    assert_eq!(
        first, again,
        "a replayed final batch keeps the first final_at"
    );

    // A batch naming another compute is refused whole.
    let other = submitted(5, t).replace(r#""compute_id":"c1""#, r#""compute_id":"c2""#);
    let refused = ingest(
        &f.db.store,
        &f.member,
        batch(3, &[started(4, t), other], false),
        f.window,
    )
    .await;
    assert!(
        matches!(
            refused,
            Err(IngestError::Refused(Refusal::OtherMember { .. }))
        ),
        "{refused:?}"
    );
    let row = live(&mut admin).await?.ok_or("no live row")?;
    assert_eq!(
        row.try_get::<String, _>("state")?,
        "queued",
        "nothing of the batch was written"
    );
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_nul_in_text_is_replaced_and_the_batch_is_written() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    // A Connect client may send U+0000; neither `text` nor `jsonb` holds it.
    let nul = |line: String| line.replace(r#""tags":{"job":"j1"}"#, r#""tags":{"job":"j\u0000"}"#);
    let lines = [
        nul(submitted(1, t - 2000).replace("SELECT 1", r"SELECT 1 -- \u0000")),
        nul(started(2, t - 1000)),
        nul(finished(3, t, "succeeded")),
    ];
    let w = post(&f, 1, &lines).await?;
    assert_eq!((w.applied, w.rejected), (3, 0), "{w:?}");
    let mut admin = f.db.connect_admin().await?;
    let rows = history(&mut admin).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]
            .try_get::<Option<String>, _>("statement_text")?
            .as_deref(),
        Some("SELECT 1 -- \u{FFFD}")
    );
    assert_eq!(
        rows[0].try_get::<Option<String>, _>("job")?.as_deref(),
        Some("j\u{FFFD}")
    );
    let line: i64 = sqlx::query_scalar(
        "SELECT (position->>'line')::bigint FROM ingest_positions WHERE member_id = 'm1'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(line, 3);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_record_the_database_refuses_is_rolled_back_alone() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    // An end 20 days old over a live row: its day has no `query_history` partition, so the insert fails with
    // 23514, which no retry can change.
    let stale_end = finished(2, t - 20 * 24 * 60 * 60 * 1000, "succeeded");
    let w = post(&f, 1, &[submitted(1, t - 1000), stale_end]).await?;
    assert_eq!((w.applied, w.rejected), (1, 1), "{w:?}");
    let mut admin = f.db.connect_admin().await?;
    assert!(history(&mut admin).await?.is_empty());
    let row = live(&mut admin).await?.ok_or("no live row")?;
    assert_eq!(
        row.try_get::<String, _>("state")?,
        "queued",
        "the refused end's live update is rolled back with it"
    );
    // Its counter change and its event went with it (the savepoint keeps a value from being sent twice).
    assert_eq!(row.try_get::<i64, _>("state_seq")?, 1);
    assert_eq!(events(&f, &mut admin).await?, [(1, "queued".to_owned())]);
    assert_eq!(w.events, 1, "{w:?}");
    let line: i64 = sqlx::query_scalar(
        "SELECT (position->>'line')::bigint FROM ingest_positions WHERE member_id = 'm1'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(line, 2, "the position moves past the refused record");
    // The member's next batch is written.
    let next = post(&f, 3, &[started(3, t)]).await?;
    assert_eq!(next.applied, 1, "{next:?}");
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_record_for_a_deleted_live_row_is_dropped_as_late() -> TestResult {
    let f = fixture().await?;
    let old = f.now_ms - 9 * 24 * 60 * 60 * 1000;
    let mut admin = f.db.connect_admin().await?;
    // The day's partition (ensure keeps today - 8 onwards) and the query's engine row, its live row deleted.
    sqlx::query(
        "DO $$ DECLARE d date := (now() AT TIME ZONE 'UTC')::date - 9; BEGIN \
         EXECUTE format('CREATE TABLE IF NOT EXISTS query_history_p%s PARTITION OF query_history \
         FOR VALUES FROM (%L) TO (%L)', to_char(d, 'YYYYMMDD'), d::timestamp AT TIME ZONE 'UTC', \
         (d + 1)::timestamp AT TIME ZONE 'UTC'); END $$",
    )
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
         state, seq, ended_by) VALUES ($1, $2, 'c1', 's1', 'q1', 'epoch'::timestamptz + $3 * interval '1 millisecond', \
         'm1', 'finished', 2, 'engine')",
    )
    .bind(f.member.org_id)
    .bind(f.member.workspace_id)
    .bind(old)
    .execute(&mut admin)
    .await?;
    let w = post(&f, 1, &[finished(2, old, "succeeded")]).await?;
    assert_eq!((w.applied, w.late, w.late_ends), (0, 1, 1), "{w:?}");
    let w = post(&f, 2, &[started(1, old - 1000)]).await?;
    assert_eq!((w.applied, w.late, w.late_ends), (0, 1, 0), "{w:?}");
    assert!(live(&mut admin).await?.is_none(), "no ghost live row");
    assert_eq!(history(&mut admin).await?.len(), 1);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_later_engine_end_replaces_the_platforms_row_whose_live_row_was_deleted() -> TestResult {
    let f = fixture().await?;
    let day = 24 * 60 * 60 * 1000;
    let gave_up = f.now_ms - 9 * day;
    let end = f.now_ms - day;
    let mut admin = f.db.connect_admin().await?;
    // The sweep gave up 9 days ago and housekeeping deleted the live row; the compute was down and keeps its buffer
    // (P3). The platform's history row is in the day's partition.
    sqlx::query(
        "DO $$ DECLARE d date := (now() AT TIME ZONE 'UTC')::date - 9; BEGIN \
         EXECUTE format('CREATE TABLE IF NOT EXISTS query_history_p%s PARTITION OF query_history \
         FOR VALUES FROM (%L) TO (%L)', to_char(d, 'YYYYMMDD'), d::timestamp AT TIME ZONE 'UTC', \
         (d + 1)::timestamp AT TIME ZONE 'UTC'); END $$",
    )
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
         state, error_class, statement_text, ended_by) VALUES ($1, $2, 'c1', 's1', 'q1', \
         'epoch'::timestamptz + $3 * interval '1 millisecond', 'm1', 'failed', 'KRISHIV_COMPUTE_MEMBER_LOST', \
         'SELECT 1', 'platform')",
    )
    .bind(f.member.org_id)
    .bind(f.member.workspace_id)
    .bind(gave_up)
    .execute(&mut admin)
    .await?;
    let w = post(&f, 1, &[finished(4, end, "succeeded")]).await?;
    assert_eq!((w.applied, w.late, w.late_ends), (1, 1, 0), "{w:?}");
    assert_eq!(w.events, 1, "failed -> finished is a change: {w:?}");
    assert_eq!(events(&f, &mut admin).await?, [(1, "finished".to_owned())]);
    let rows = history(&mut admin).await?;
    assert_eq!(rows.len(), 1, "the query is listed once");
    let h = &rows[0];
    assert_eq!(h.try_get::<String, _>("state")?, "finished");
    assert_eq!(h.try_get::<String, _>("ended_by")?, "engine");
    assert_eq!(h.try_get::<Option<i64>, _>("seq")?, Some(4));
    assert_eq!(
        h.try_get::<String, _>("ended_at")?,
        ended_at_text(&mut admin, end).await?
    );
    assert_eq!(
        h.try_get::<Option<String>, _>("statement_text")?.as_deref(),
        Some("SELECT 1"),
        "the platform row's content is kept where the end gives none"
    );
    assert_eq!(
        h.try_get::<Option<String>, _>("error_class")?,
        None,
        "a finished query does not keep the platform's failure class"
    );
    // A replay of the end is stale against the new live row: still one row.
    let w = post(&f, 2, &[finished(4, end, "succeeded")]).await?;
    assert_eq!(w.applied, 0, "{w:?}");
    assert_eq!(history(&mut admin).await?.len(), 1);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn an_end_with_the_same_state_as_the_platforms_row_sends_nothing() -> TestResult {
    let f = fixture().await?;
    let day = 24 * 60 * 60 * 1000;
    let mut admin = f.db.connect_admin().await?;
    sqlx::query(
        "DO $$ DECLARE d date := (now() AT TIME ZONE 'UTC')::date - 9; BEGIN \
         EXECUTE format('CREATE TABLE IF NOT EXISTS query_history_p%s PARTITION OF query_history \
         FOR VALUES FROM (%L) TO (%L)', to_char(d, 'YYYYMMDD'), d::timestamp AT TIME ZONE 'UTC', \
         (d + 1)::timestamp AT TIME ZONE 'UTC'); END $$",
    )
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
         state, ended_by) VALUES ($1, $2, 'c1', 's1', 'q1', \
         'epoch'::timestamptz + $3 * interval '1 millisecond', 'm1', 'cancelled', 'platform')",
    )
    .bind(f.member.org_id)
    .bind(f.member.workspace_id)
    .bind(f.now_ms - 9 * day)
    .execute(&mut admin)
    .await?;
    let w = post(&f, 1, &[cancelled(3, f.now_ms - day)]).await?;
    assert_eq!((w.applied, w.late, w.events), (1, 1, 0), "{w:?}");
    assert!(events(&f, &mut admin).await?.is_empty());
    let rows = history(&mut admin).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].try_get::<String, _>("ended_by")?, "engine");
    // Nothing was sent, so a later end with another state is the query's first event (no hole).
    let w = post(&f, 2, &[finished(4, f.now_ms - day + 1000, "succeeded")]).await?;
    assert_eq!((w.applied, w.events), (1, 1), "{w:?}");
    assert_eq!(events(&f, &mut admin).await?, [(1, "finished".to_owned())]);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn an_engine_end_over_a_lost_platform_row_inserts_its_own() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    post(&f, 1, &[submitted(1, t - 3000), started(2, t - 2000)]).await?;
    let mut admin = f.db.connect_admin().await?;
    // The platform ended the row, and its history row is gone (its day dropped, or none was written).
    sqlx::query(
        "UPDATE query_live SET state = 'ended', ended_at = date_trunc('second', now()) - interval '1 second', \
         ended_by = 'platform' WHERE query_id = 'q1'",
    )
    .execute(&mut admin)
    .await?;
    let w = post(&f, 3, &[cancelled(3, t)]).await?;
    assert_eq!((w.applied, w.late), (1, 1), "{w:?}");
    // No old history row was left, so the rewrite sends always: the counter rises by one and the event
    // carries the engine's state at that value.
    assert_eq!(w.events, 1, "{w:?}");
    let state_seq: i64 = sqlx::query_scalar("SELECT state_seq FROM query_live")
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(state_seq, 3);
    assert_eq!(
        events(&f, &mut admin).await?,
        [
            (1, "queued".to_owned()),
            (2, "running".to_owned()),
            (3, "cancelled".to_owned())
        ]
    );
    let rows = history(&mut admin).await?;
    assert_eq!(rows.len(), 1, "the query is not lost from both tables");
    let h = &rows[0];
    assert_eq!(h.try_get::<String, _>("state")?, "cancelled");
    assert_eq!(h.try_get::<String, _>("ended_by")?, "engine");
    assert_eq!(
        h.try_get::<Option<String>, _>("statement_text")?.as_deref(),
        Some("SELECT 1")
    );
    admin.close().await?;
    Ok(())
}

/// The `query.state` events of `q1`, in `seq` order: (`seq`, `data.state`), as the admin reads them; each checked
/// for its kind, subject and ids.
async fn events(
    f: &Fixture,
    admin: &mut PgConnection,
) -> Result<Vec<(i64, String)>, Box<dyn Error>> {
    let subject = query_subject_id(f.member.workspace_id, "c1", "s1", "q1");
    let rows = sqlx::query(
        "SELECT seq, type, subject_type, subject_id, workspace_id, actor::text AS actor, data::text AS data \
         FROM outbox WHERE org_id = $1 ORDER BY seq",
    )
    .bind(f.member.org_id)
    .fetch_all(admin)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        assert_eq!(r.try_get::<String, _>("type")?, "query.state");
        assert_eq!(r.try_get::<String, _>("subject_type")?, "query");
        assert_eq!(r.try_get::<Uuid, _>("subject_id")?, subject);
        assert_eq!(
            r.try_get::<Option<Uuid>, _>("workspace_id")?,
            Some(f.member.workspace_id)
        );
        let actor: serde_json::Value = serde_json::from_str(&r.try_get::<String, _>("actor")?)?;
        assert_eq!(actor, serde_json::json!({"kind": "engine"}));
        let data: serde_json::Value = serde_json::from_str(&r.try_get::<String, _>("data")?)?;
        let state = data["state"].as_str().unwrap_or_default().to_owned();
        assert_eq!(
            data,
            serde_json::json!({"compute_id": "c1", "session_id": "s1", "query_id": "q1", "state": state}),
            "ids and the state only"
        );
        out.push((r.try_get("seq")?, state));
    }
    Ok(out)
}

/// `query.state` (design note part 2 item 2): one event per state change, numbered 1, 2, 3 by the live row's
/// `state_seq` whatever the engine's `seq`; a `Queued` after `Submitted` and a replayed end send nothing.
#[tokio::test]
async fn each_state_change_sends_one_query_state_numbered_from_one() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let mut admin = f.db.connect_admin().await?;
    // The engine's bus-wide seq starts at 0.
    let w = post(&f, 1, &[submitted(0, t - 3000)]).await?;
    assert_eq!(w.events, 1, "{w:?}");
    assert_eq!(events(&f, &mut admin).await?, [(1, "queued".to_owned())]);
    let queued = event(1, t - 2500, r#""kind":"queued""#);
    let w = post(
        &f,
        2,
        &[queued, started(4, t - 2000), finished(9, t, "denied")],
    )
    .await?;
    assert_eq!((w.applied, w.events), (3, 2), "{w:?}");
    let replay = post(&f, 5, &[finished(9, t, "denied")]).await?;
    assert_eq!((replay.stale, replay.events), (1, 0), "{replay:?}");
    assert_eq!(
        events(&f, &mut admin).await?,
        [
            (1, "queued".to_owned()),
            (2, "running".to_owned()),
            (3, "denied".to_owned())
        ]
    );
    let state_seq: i64 = sqlx::query_scalar("SELECT state_seq FROM query_live")
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(state_seq, 3);
    assert_eq!(history(&mut admin).await?.len(), 1);
    admin.close().await?;
    Ok(())
}

/// The platform's end, then the engine's: consecutive values; an engine end that keeps the final state (`failed`
/// over the platform's `failed`) sends nothing and keeps `state_seq`, another state sends its own.
#[tokio::test]
async fn an_engine_end_over_the_platforms_sends_only_a_changed_state() -> TestResult {
    for (end_state, sent) in [("failed", None), ("finished", Some("finished"))] {
        let f = fixture().await?;
        let t = f.now_ms;
        post(&f, 1, &[submitted(1, t - 3000), started(2, t - 2000)]).await?;
        let mut admin = f.db.connect_admin().await?;
        // The interval close, as computes writes it: the state, its history row and the counter raised by one.
        sqlx::query(
            "UPDATE query_live SET state = 'ended', ended_at = date_trunc('second', now()) - interval '1 second', \
             ended_by = 'platform', state_seq = state_seq + 1 WHERE query_id = 'q1'",
        )
        .execute(&mut admin)
        .await?;
        sqlx::query(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
             member_id, state, error_class, seq, ended_by) SELECT org_id, workspace_id, compute_id, session_id, \
             query_id, ended_at, member_id, 'failed', 'KRISHIV_COMPUTE_MEMBER_LOST', NULL, 'platform' \
             FROM query_live WHERE query_id = 'q1'",
        )
        .execute(&mut admin)
        .await?;
        let w = post(&f, 3, &[finished(3, t, end_state)]).await?;
        assert_eq!(w.applied, 1, "{w:?}");
        let state_seq: i64 = sqlx::query_scalar("SELECT state_seq FROM query_live")
            .fetch_one(&mut admin)
            .await?;
        let mut want = vec![(1, "queued".to_owned()), (2, "running".to_owned())];
        if let Some(s) = sent {
            want.push((4, s.to_owned()));
            assert_eq!((state_seq, w.events), (4, 1), "{end_state}: {w:?}");
        } else {
            assert_eq!((state_seq, w.events), (3, 0), "{end_state}: {w:?}");
        }
        // The platform's own event (seq 3) is the close's to send; the test wrote none.
        assert_eq!(events(&f, &mut admin).await?, want, "{end_state}");
        admin.close().await?;
    }
    Ok(())
}

/// A batch that appends `query.state` events wakes the relay once it commits (`outbox::wake_relay`); a batch
/// that appends none (a replay) sends no wake-up.
#[tokio::test]
async fn a_batch_with_events_wakes_the_relay_and_one_without_does_not() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let mut relay = PgListener::connect_with(&sqlx::PgPool::connect_lazy_with(
        f.db.options(Role::CrossOrg),
    ))
    .await?;
    relay.listen(APPENDED).await?;
    let w = post(&f, 1, &[submitted(1, t - 3000)]).await?;
    assert_eq!(w.events, 1, "{w:?}");
    let note = tokio::time::timeout(Duration::from_secs(10), relay.recv()).await??;
    assert_eq!(note.channel(), APPENDED);
    let replay = post(&f, 1, &[submitted(1, t - 3000)]).await?;
    assert_eq!(
        (replay.counts.duplicates, replay.events),
        (1, 0),
        "{replay:?}"
    );
    // Nothing more is sent: the wait times out (a notification would arrive within milliseconds of the commit).
    assert!(
        tokio::time::timeout(Duration::from_millis(500), relay.recv())
            .await
            .is_err(),
        "a batch without events woke the relay"
    );
    Ok(())
}
