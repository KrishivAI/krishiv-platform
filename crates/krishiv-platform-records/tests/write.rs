// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Records ingest, the transaction (`write::ingest`) on the migrated schema as the cross-organization role: one
//! test per path of `query_live`, the history row, a replay and the final batch.

use std::error::Error;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_collector::reader::{Line, Position};
use krishiv_platform_collector::run::{IngestBatch, Loss};
use krishiv_platform_records::ingest::{Refusal, Window};
use krishiv_platform_records::write::{IngestError, MAX_WORKERS, Member, Written, ingest};
use krishiv_platform_store::outbox::{APPENDED, query_subject_id};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ComputeId, PersonId, PlatformId as _, WorkspaceId};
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
            lost_before: 0,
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
        read_through: None,
        lost: None,
        buffer_full: false,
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
    assert_eq!((w.applied, w.stale), (4, 0), "{w:?}");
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
async fn an_engine_cannot_say_that_a_budget_stopped_a_query() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let end = cancelled(3, t).replace(r#""reason":"user""#, r#""reason":"budget""#);
    assert!(end.contains("budget"), "{end}");
    post(&f, 1, &[submitted(1, t - 3000), started(2, t - 2000), end]).await?;
    let mut admin = f.db.connect_admin().await?;
    let rows = history(&mut admin).await?;
    let [h] = rows.as_slice() else {
        return Err(format!("one row, not {}", rows.len()).into());
    };
    assert_eq!(h.try_get::<String, _>("state")?, "cancelled");
    assert_eq!(h.try_get::<Option<String>, _>("cancel_reason")?, None);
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

/// A compute and a pending statement of `origin` on it, with these compute, session and operation ids; a console
/// statement is tagged `nightly`. Returns the statement's owner, a person called Asha.
async fn statement(
    f: &Fixture,
    admin: &mut PgConnection,
    origin: &str,
    [compute, session, operation]: [Uuid; 3],
) -> Result<Uuid, Box<dyn Error>> {
    let owner = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'Asha', 'asha', 'asha@example.com', 'asha@example.com')",
    )
    .bind(f.member.org_id)
    .bind(owner)
    .execute(&mut *admin)
    .await?;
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
         session_id, operation_id, idempotency_key, request_hash, state, created_at, expires_at, query_tag) \
         VALUES ($1, $2, $3, $4, $5, CASE WHEN $5 = 'mcp' THEN 'j' END, $6, $7, $8, 'k', \
         decode(repeat('00', 32), 'hex'), 'pending', now(), now() + interval '1 hour', \
         CASE WHEN $5 = 'console' THEN 'nightly' END)",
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
    Ok(owner)
}

/// `line` as the engine sends it for a query of the platform: its own session `engine-1`, the principal's bare id.
fn from_engine(line: &str, compute: Uuid, operation: Uuid, principal: Uuid) -> String {
    line.replace(
        r#""query_id":"q1""#,
        &format!(r#""query_id":"{operation}""#),
    )
    .replace(r#""session_id":"s1""#, r#""session_id":"engine-1""#)
    .replace(
        r#""principal":"p@x""#,
        &format!(r#""principal":"{principal}""#),
    )
    .replace(
        r#""compute_id":"c1""#,
        &format!(r#""compute_id":"{compute}""#),
    )
}

/// Who and what a stored query row names.
#[derive(Debug, PartialEq, sqlx::FromRow)]
struct Named {
    session_id: String,
    principal_id: Option<String>,
    principal_name: Option<String>,
    principal_kind: Option<String>,
    actor_id: Option<String>,
    statement_text: Option<String>,
    ended_by: Option<String>,
}

async fn named(
    admin: &mut PgConnection,
    table: &str,
    query: Uuid,
) -> Result<Vec<Named>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT session_id, principal_id, principal_name, principal_kind, actor_id, statement_text, ended_by \
         FROM {table} WHERE query_id = $1 ORDER BY session_id"
    )))
    .bind(query.to_string())
    .fetch_all(admin)
    .await
}

fn asha(session: Uuid, owner: Uuid) -> Named {
    Named {
        session_id: session.to_string(),
        principal_id: Some(PersonId::from_uuid(owner).to_string()),
        principal_name: Some("Asha".to_owned()),
        principal_kind: Some("person".to_owned()),
        actor_id: None,
        statement_text: Some("SELECT 1".to_owned()),
        ended_by: Some("engine".to_owned()),
    }
}

/// The engine's events name its own session. They are written under the statement's session and owner, so the query
/// has one row, whether the platform's end came before them or not.
#[tokio::test]
async fn the_engines_events_of_a_statement_make_one_row_under_its_session() -> TestResult {
    for platform_first in [true, false] {
        let mut f = fixture().await?;
        let t = f.now_ms;
        let ids @ [compute, session, operation] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        f.member.compute_id = compute.to_string();
        let mut admin = f.db.connect_admin().await?;
        let owner = statement(&f, &mut admin, "console", ids).await?;
        if platform_first {
            set_holder(&f, &mut admin).await?;
            // One end time in both rows, as the platform writes it: the engine's end finds the history row by it.
            for table in [
                "query_live (state, seq, state_seq, org_id, workspace_id, compute_id, session_id, query_id, \
                 principal_id, ended_by, ended_at) SELECT 'ended', 0, 1,",
                "query_history (state, org_id, workspace_id, compute_id, session_id, query_id, principal_id, \
                 ended_by, ended_at) SELECT 'finished',",
            ] {
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "INSERT INTO {table} $1, $2, $3, $4, $5, $6, 'platform', \
                     to_timestamp($7::bigint / 1000.0)"
                )))
                .bind(f.member.org_id)
                .bind(f.member.workspace_id)
                .bind(compute.to_string())
                .bind(session.to_string())
                .bind(operation.to_string())
                .bind(PersonId::from_uuid(owner).to_string())
                .bind(t - 1000)
                .execute(&mut admin)
                .await?;
            }
        }
        let of = |line: String| from_engine(&line, compute, operation, owner);
        let lines = [of(submitted(1, t - 1000)), of(finished(2, t, "succeeded"))];
        let w = post(&f, 1, &lines).await?;
        assert_eq!(w.applied, 2, "{w:?}");
        for table in ["query_live", "query_history"] {
            assert_eq!(
                named(&mut admin, table, operation).await?,
                [asha(session, owner)],
                "{table}, platform first: {platform_first}"
            );
        }
        let source: Option<String> =
            sqlx::query_scalar("SELECT tags->>'source' FROM query_history WHERE query_id = $1")
                .bind(operation.to_string())
                .fetch_one(&mut admin)
                .await?;
        assert_eq!(source.as_deref(), Some("sql_editor"));
        admin.close().await?;
    }
    Ok(())
}

/// A sample of a statement's run names the engine's session too: it is kept on the one live row, under the
/// statement's session.
#[tokio::test]
async fn a_sample_of_a_statement_is_kept_on_the_row_under_its_session() -> TestResult {
    let mut f = fixture().await?;
    let t = f.now_ms;
    let ids @ [compute, session, operation] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    f.member.compute_id = compute.to_string();
    let mut admin = f.db.connect_admin().await?;
    let owner = statement(&f, &mut admin, "console", ids).await?;
    let of = |line: String| from_engine(&line, compute, operation, owner);
    post(
        &f,
        1,
        &[of(submitted(1, t - 3000)), of(started(2, t - 2000))],
    )
    .await?;
    let w = post(&f, 3, &[of(sample(3, t - 1000, "w1", 1, 100))]).await?;
    assert_eq!((w.applied, w.stale), (1, 0), "{w:?}");
    let kept: Vec<(String, Option<i64>)> = sqlx::query_as(
        "SELECT session_id, (progress -> 'w1' ->> 'cpu_ns')::bigint FROM query_live WHERE query_id = $1",
    )
    .bind(operation.to_string())
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(kept, [(session.to_string(), Some(100))]);
    admin.close().await?;
    Ok(())
}

/// Another user of the compute sends a query under a statement's operation id: it keeps its own row and names, and
/// the statement's row is not touched.
#[tokio::test]
async fn another_users_query_with_a_statements_id_is_not_written_onto_it() -> TestResult {
    let mut f = fixture().await?;
    let t = f.now_ms;
    let ids @ [compute, _, operation] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    f.member.compute_id = compute.to_string();
    let mut admin = f.db.connect_admin().await?;
    statement(&f, &mut admin, "console", ids).await?;
    let other = Uuid::new_v4();
    let of = |line: String| from_engine(&line, compute, operation, other);
    let lines = [of(submitted(1, t - 1000)), of(finished(2, t, "succeeded"))];
    post(&f, 1, &lines).await?;
    let rows = named(&mut admin, "query_history", operation).await?;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].session_id, "engine-1");
    assert_eq!(rows[0].principal_id, Some(other.to_string()));
    admin.close().await?;
    Ok(())
}

/// The statement is deleted an hour after its end. An event read later is not joined to a row whose owner the ingest
/// cannot check: it makes a row of its own, with the engine's names.
#[tokio::test]
async fn an_event_after_its_statement_is_deleted_makes_its_own_row() -> TestResult {
    let mut f = fixture().await?;
    let t = f.now_ms;
    let ids @ [compute, _, operation] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    f.member.compute_id = compute.to_string();
    let mut admin = f.db.connect_admin().await?;
    let owner = statement(&f, &mut admin, "console", ids).await?;
    sqlx::query("DELETE FROM console_statements WHERE operation_id = $1")
        .bind(operation)
        .execute(&mut admin)
        .await?;
    let of = |line: String| from_engine(&line, compute, operation, owner);
    let lines = [of(submitted(1, t - 1000)), of(finished(2, t, "succeeded"))];
    post(&f, 1, &lines).await?;
    let rows = named(&mut admin, "query_history", operation).await?;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].session_id, "engine-1");
    assert_eq!(rows[0].principal_id, Some(owner.to_string()));
    admin.close().await?;
    Ok(())
}

/// A job's statement: the attempt names the engine's session and the query, and the events fill the row the runner
/// wrote before the submit, which keeps its job.
#[tokio::test]
async fn the_engines_events_of_a_jobs_statement_fill_the_runners_row() -> TestResult {
    let mut f = fixture().await?;
    let t = f.now_ms;
    let ids @ [compute, session, _] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let (query, run) = (Uuid::new_v4(), Uuid::new_v4());
    f.member.compute_id = compute.to_string();
    let mut admin = f.db.connect_admin().await?;
    let owner = statement(&f, &mut admin, "console", ids).await?;
    // The job, its version and its task are not under test: their references are not checked here.
    let mut tx = admin.begin().await?;
    sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
         run_as_principal) VALUES ($1, $2, $3, $3, 'j', $3, 'running', 'manual', $4)",
    )
    .bind(f.member.org_id)
    .bind(f.member.workspace_id)
    .bind(run)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, task_kind, \
         job_version_id, compute_id, engine_session_id, engine_server_session_id, engine_member_id, query_ids) \
         VALUES ($1, $2, $3, 't', 0, 1, 'running', 'sql', $3, $4, $5, 'engine-1', $6, ARRAY[$7])",
    )
    .bind(f.member.org_id)
    .bind(f.member.workspace_id)
    .bind(run)
    .bind(compute)
    .bind(session)
    .bind(Uuid::new_v4())
    .bind(query.to_string())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, state, seq, state_seq, \
         job_id, job_run_id, task_key) VALUES ($1, $2, $3, $4, $5, 'queued', -1, 1, 'job', 'run', 'task')",
    )
    .bind(f.member.org_id)
    .bind(f.member.workspace_id)
    .bind(compute.to_string())
    .bind(session.to_string())
    .bind(query.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let of = |line: String| from_engine(&line, compute, query, owner);
    let lines = [of(submitted(1, t - 1000)), of(finished(2, t, "succeeded"))];
    post(&f, 1, &lines).await?;
    for table in ["query_live", "query_history"] {
        assert_eq!(
            named(&mut admin, table, query).await?,
            [asha(session, owner)],
            "{table}"
        );
    }
    let job: Option<String> =
        sqlx::query_scalar("SELECT job_id FROM query_history WHERE query_id = $1")
            .bind(query.to_string())
            .fetch_one(&mut admin)
            .await?;
    assert_eq!(job.as_deref(), Some("job"));

    // The same query id from another engine session is not the attempt's: it gets a row of its own.
    let of = |line: String| of(line).replace("engine-1", "engine-2");
    let lines = [of(submitted(3, t - 1000)), of(finished(4, t, "succeeded"))];
    post(&f, 3, &lines).await?;
    let mut sessions: Vec<String> = named(&mut admin, "query_history", query)
        .await?
        .into_iter()
        .map(|row| row.session_id)
        .collect();
    sessions.sort();
    let mut want = [session.to_string(), "engine-2".to_owned()];
    want.sort();
    assert_eq!(sessions, want);
    admin.close().await?;
    Ok(())
}

/// The engine's events came first, so the statement's end writes no row: the engine end's row takes its `source`
/// and its `query_tag` from the statement whose run the query is, over those a client sent. A statement without a tag,
/// and a query no statement ran, keep the client's.
#[tokio::test]
async fn an_engine_end_takes_the_source_of_its_statement() -> TestResult {
    for (origin, want, tag) in [
        (Some("console"), "sql_editor", "nightly"),
        (Some("mcp"), "agent", "theirs"),
        (Some("load"), "other", "theirs"),
        (None, "bi_tool", "theirs"),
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
                r#""tags":{"job":"j1","source":"bi_tool","query_tag":"theirs"}"#,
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
            serde_json::json!({"job": "j1", "source": want, "query_tag": tag}),
            "{origin:?}"
        );
        admin.close().await?;
    }
    Ok(())
}

/// An engine names its compute `<workspace id>/<compute id>`. Its events fill the row the platform already ended,
/// and every row keeps the bare compute id.
#[tokio::test]
async fn events_under_the_engines_name_fill_the_platforms_ended_row() -> TestResult {
    let mut f = fixture().await?;
    let t = f.now_ms;
    let compute = Uuid::new_v4();
    f.member.compute_id = compute.to_string();
    let name = |workspace: Uuid| {
        format!(
            "{}/{}",
            WorkspaceId::from_uuid(workspace),
            ComputeId::from_uuid(compute)
        )
    };
    let named = |line: String, name: &str| {
        line.replace(r#""compute_id":"c1""#, &format!(r#""compute_id":"{name}""#))
    };
    let own = name(f.member.workspace_id);
    post(&f, 1, &[named(started(2, t - 2000), &own)]).await?;
    let mut admin = f.db.connect_admin().await?;
    platform_end_of_live(&f, &mut admin).await?;
    let rows = history(&mut admin).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].try_get::<Option<String>, _>("statement_text")?,
        None
    );

    // The same compute id under another workspace is not this member's.
    let other = named(submitted(1, t - 3000), &name(Uuid::new_v4()));
    assert!(matches!(
        post(&f, 2, &[other]).await,
        Err(IngestError::Refused(Refusal::OtherMember { .. }))
    ));

    post(
        &f,
        2,
        &[
            named(submitted(1, t - 3000), &own),
            named(finished(3, t, "succeeded"), &own),
        ],
    )
    .await?;
    let rows = history(&mut admin).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]
            .try_get::<Option<String>, _>("statement_text")?
            .as_deref(),
        Some("SELECT 1")
    );
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT compute_id::text FROM query_live UNION ALL SELECT compute_id::text FROM query_history",
    )
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(stored, [compute.to_string(), compute.to_string()]);
    admin.close().await?;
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
async fn the_final_batch_sets_final_at_once_and_a_refusal_writes_no_record() -> TestResult {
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

/// Microseconds since the epoch of a time `ms` in milliseconds.
fn us(ms: i64) -> i64 {
    ms * 1000
}

/// The member's `read_through`, in microseconds.
async fn read_through(admin: &mut PgConnection) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT (extract(epoch FROM read_through) * 1000000)::bigint FROM ingest_positions WHERE member_id = 'm1'",
    )
    .fetch_one(admin)
    .await
}

/// The member's unread stretches: generation, from and to, in microseconds.
async fn gaps(
    admin: &mut PgConnection,
) -> Result<Vec<(i64, Option<i64>, Option<i64>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT generation, (extract(epoch FROM lost_from) * 1000000)::bigint, \
         (extract(epoch FROM lost_to) * 1000000)::bigint FROM ingest_gaps WHERE member_id = 'm1' ORDER BY generation",
    )
    .fetch_all(admin)
    .await
}

/// An empty batch through `(generation, line)`.
fn empty(generation: u64, line: u64, read_through: Option<i64>, lost: Option<u64>) -> IngestBatch {
    IngestBatch {
        records: Vec::new(),
        through: Position { generation, line },
        final_batch: false,
        read_through,
        lost: lost.map(|generation| Loss {
            generation,
            segments: 1,
        }),
        buffer_full: false,
    }
}

/// `lines` as the first ones of segment `generation`, after a loss.
fn after_loss(generation: u64, lines: &[String], read_through: Option<i64>) -> IngestBatch {
    let mut b = batch(1, lines, false);
    for line in &mut b.records {
        line.generation = generation;
    }
    b.through.generation = generation;
    b.read_through = read_through;
    b.lost = Some(Loss {
        generation,
        segments: 1,
    });
    b
}

async fn send(f: &Fixture, batch: IngestBatch) -> Result<Written, IngestError> {
    ingest(&f.db.store, &f.member, batch, f.window).await
}

#[tokio::test]
async fn read_through_moves_forward_only_and_never_past_now() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let mut admin = f.db.connect_admin().await?;
    send(&f, batch(1, &[submitted(1, t - 9000)], false)).await?;
    assert_eq!(read_through(&mut admin).await?, None, "no read to the end");
    // An empty batch at the stored position has no new line, and counts.
    send(&f, empty(1, 1, Some(us(t - 5000) + 7), None)).await?;
    assert_eq!(read_through(&mut admin).await?, Some(us(t - 5000) + 7));
    // An older time, none, and one before the epoch change nothing.
    for earlier in [Some(us(t - 8000)), None, Some(i64::MIN)] {
        send(&f, empty(1, 1, earlier, None)).await?;
        assert_eq!(read_through(&mut admin).await?, Some(us(t - 5000) + 7));
    }
    // A collector whose clock is ahead: the database's time, not the collector's.
    for ahead in [us(t + 3_600_000), i64::MAX] {
        send(&f, empty(1, 1, Some(ahead), None)).await?;
        let stored = read_through(&mut admin).await?.ok_or("no read_through")?;
        assert!(
            stored >= us(t) && stored <= Timestamp::now().as_microsecond() + 1_000_000,
            "{stored}"
        );
    }
    assert!(gaps(&mut admin).await?.is_empty());
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_loss_is_kept_from_the_read_before_it_to_the_first_record_after_it() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let mut admin = f.db.connect_admin().await?;
    let mut first = batch(1, &[submitted(1, t - 9000)], false);
    first.read_through = Some(us(t - 8000));
    send(&f, first).await?;
    let lossy = after_loss(
        3,
        &[started(2, t - 3000), progress(3, t - 2000)],
        Some(us(t - 1000)),
    );
    send(&f, lossy.clone()).await?;
    let one = vec![(3, Some(us(t - 8000)), Some(us(t - 3000)))];
    assert_eq!(gaps(&mut admin).await?, one);
    assert_eq!(read_through(&mut admin).await?, Some(us(t - 1000)));
    // The same batch again, and a later record: the stretch stays as it is.
    let again = send(&f, lossy).await?;
    assert_eq!(again.counts.duplicates, 2, "{again:?}");
    let mut later = batch(3, &[progress(4, t - 500)], false);
    later.records[0].generation = 3;
    later.through.generation = 3;
    send(&f, later).await?;
    assert_eq!(gaps(&mut admin).await?, one);
    // The rows go with the member's position.
    sqlx::query("DELETE FROM ingest_positions WHERE member_id = 'm1'")
        .execute(&mut admin)
        .await?;
    assert!(gaps(&mut admin).await?.is_empty());
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_loss_without_a_record_stays_open_until_the_next_one() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let mut admin = f.db.connect_admin().await?;
    // The member's first segments are gone before anything was read: no start, and nothing after it yet.
    send(&f, empty(0, 0, Some(us(t - 7000)), Some(2))).await?;
    send(&f, empty(0, 0, Some(us(t - 6000)), Some(2))).await?;
    assert_eq!(gaps(&mut admin).await?, [(2, None, None)]);
    // Its next line is in a later segment still: the loss has a second name, and a line of another kind has no time.
    send(&f, after_loss(4, &["not an event".to_owned()], None)).await?;
    assert_eq!(
        gaps(&mut admin).await?,
        [(2, None, None), (4, Some(us(t - 6000)), None)]
    );
    // The first record ends both.
    let mut next = batch(2, &[submitted(1, t - 4000)], false);
    next.records[0].generation = 4;
    next.through.generation = 4;
    send(&f, next).await?;
    assert_eq!(
        gaps(&mut admin).await?,
        [
            (2, None, Some(us(t - 4000))),
            (4, Some(us(t - 6000)), Some(us(t - 4000)))
        ]
    );
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_refusal_after_a_closed_loss_of_the_same_segment_is_still_marked() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let mut admin = f.db.connect_admin().await?;
    send(&f, empty(1, 1, Some(us(t - 8000)), None)).await?;
    let first = submitted(1, t - 3000);
    send(
        &f,
        after_loss(3, std::slice::from_ref(&first), Some(us(t - 2000))),
    )
    .await?;
    let closed = gaps(&mut admin).await?;
    assert!(matches!(closed.as_slice(), [(3, _, Some(_))]), "{closed:?}");
    let other = first.replace(r#""compute_id":"c1""#, r#""compute_id":"c2""#);
    let refused = send(&f, after_loss(3, &[other], Some(us(t - 1000)))).await;
    assert!(
        matches!(
            refused,
            Err(IngestError::Refused(Refusal::OtherMember { .. }))
        ),
        "{refused:?}"
    );
    let mut want = closed;
    want.push((4, Some(us(t - 2000)), None));
    assert_eq!(gaps(&mut admin).await?, want);
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_refused_batch_leaves_the_rest_of_the_member_unread() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let mut admin = f.db.connect_admin().await?;
    send(&f, empty(1, 1, Some(us(t - 8000)), None)).await?;
    let other = submitted(1, t - 3000).replace(r#""compute_id":"c1""#, r#""compute_id":"c2""#);
    let refused = send(
        &f,
        after_loss(3, std::slice::from_ref(&other), Some(us(t - 1000))),
    )
    .await;
    assert!(
        matches!(
            refused,
            Err(IngestError::Refused(Refusal::OtherMember { .. }))
        ),
        "{refused:?}"
    );
    // Neither the batch's read nor its loss is stored; what follows the earlier read is marked unread.
    assert_eq!(read_through(&mut admin).await?, Some(us(t - 8000)));
    assert_eq!(gaps(&mut admin).await?, [(3, Some(us(t - 8000)), None)]);
    // Before the member's first batch: the position row is made, and no line counts as read.
    sqlx::query("DELETE FROM ingest_positions WHERE member_id = 'm1'")
        .execute(&mut admin)
        .await?;
    send(&f, after_loss(3, &[other], None))
        .await
        .err()
        .ok_or("taken")?;
    assert_eq!(gaps(&mut admin).await?, [(3, None, None)]);
    let taken = send(&f, batch(1, &[submitted(1, t)], false)).await?;
    assert_eq!(taken.counts.duplicates, 0, "{taken:?}");
    admin.close().await?;
    Ok(())
}

/// The end of a query that began hours ago is left for `records.usage_late` in the batch's transaction, by the role that
/// ingests; an end that replaces it leaves the new one too.
#[tokio::test]
async fn an_end_of_a_query_that_began_hours_ago_is_left_for_the_late_records() -> TestResult {
    const HOUR: i64 = 3_600_000;
    let f = fixture().await?;
    let t = f.now_ms;
    let mut admin = f.db.connect_admin().await?;
    for (line, lines, waiting) in [
        (1, vec![started(1, t - 5 * HOUR)], 0),
        (2, vec![finished(2, t - 4 * HOUR, "succeeded")], 1),
        (3, vec![finished(3, t - 3 * HOUR, "succeeded")], 2),
    ] {
        let w = post(&f, line, &lines).await?;
        assert_eq!((w.applied, w.rejected), (1, 0), "{w:?}");
        let found: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM usage_late_records WHERE org_id = $1 AND workspace_id = $2 AND query_id = 'q1'",
        )
        .bind(f.member.org_id)
        .bind(f.member.workspace_id)
        .fetch_one(&mut admin)
        .await?;
        assert_eq!(found, waiting);
    }
    // Only the newest names a row that is there.
    let known: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM usage_late_records JOIN query_history \
         USING (org_id, workspace_id, compute_id, session_id, query_id, ended_at)",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(known, 1);
    Ok(())
}

/// The `q1` row that the platform writes before a job's statement is submitted: no member, no statement, its job, and
/// a `seq` below any the engine sends.
async fn runner_row(f: &Fixture, admin: &mut PgConnection) -> TestResult {
    sqlx::query(
        "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, state, seq, state_seq, \
         job_id, job_run_id, task_key) VALUES ($1, $2, 'c1', 's1', 'q1', 'queued', -1, 1, 'job', 'run', 'task')",
    )
    .bind(f.member.org_id)
    .bind(f.member.workspace_id)
    .execute(admin)
    .await?;
    Ok(())
}

/// Ends the `q1` row as housekeeping does, at `ms`, with its history row: no start, no member.
async fn housekeeping_ends(f: &Fixture, admin: &mut PgConnection, ms: i64) -> TestResult {
    set_holder(f, admin).await?;
    sqlx::query(
        "UPDATE query_live SET state = 'ended', seq = 0, ended_by = 'platform', \
         ended_at = 'epoch'::timestamptz + $1 * interval '1 millisecond' WHERE query_id = 'q1'",
    )
    .bind(ms)
    .execute(&mut *admin)
    .await?;
    sqlx::query(
        "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
         state, ended_by, job_id, job_run_id, task_key) SELECT org_id, workspace_id, compute_id, session_id, \
         query_id, ended_at, member_id, 'finished', 'platform', job_id, job_run_id, task_key \
         FROM query_live WHERE query_id = 'q1'",
    )
    .execute(admin)
    .await?;
    Ok(())
}

/// The workspace of the transaction, which the trigger on `query_history` is held to.
async fn set_holder(f: &Fixture, admin: &mut PgConnection) -> TestResult {
    sqlx::query(
        "SELECT set_config('krishiv.org_id', $1, false), set_config('krishiv.workspace_id', $2, false)",
    )
    .bind(f.member.org_id.to_string())
    .bind(f.member.workspace_id.to_string())
    .execute(admin)
    .await?;
    Ok(())
}

/// A row's member, its start in milliseconds and its job columns.
type Run = (Option<String>, Option<i64>, Option<String>);

/// [`Run`] of the `q1` rows of `table`.
async fn runs(admin: &mut PgConnection, table: &str) -> Result<Vec<Run>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT member_id, (extract(epoch FROM started_at) * 1000)::bigint, \
         concat_ws('/', job_id, job_run_id, task_key) FROM {table} WHERE query_id = 'q1'"
    )))
    .fetch_all(admin)
    .await
}

fn run(member: Option<&str>, start: Option<i64>) -> Run {
    (
        member.map(str::to_owned),
        start,
        Some("job/run/task".to_owned()),
    )
}

/// An end whose record says that the query began at `start`; one that never ran has no `queued_ns`.
fn end_from(line: &str, start: i64, ran: bool) -> String {
    let line = line.replace(
        r#""window_start_ms":0"#,
        &format!(r#""window_start_ms":{start}"#),
    );
    if ran {
        line
    } else {
        line.replace(r#""queued_ns":5"#, r#""queued_ns":null"#)
    }
}

#[tokio::test]
async fn the_first_engine_event_gives_a_row_its_member_and_never_its_job() -> TestResult {
    let t = Timestamp::now().as_second() * 1000;
    for (line, start, ended) in [
        (submitted(1, t - 3000), None, false),
        (event(2, t - 2500, r#""kind":"queued""#), None, false),
        (started(3, t - 2000), Some(t - 2000), false),
        (
            end_from(&finished(4, t, "succeeded"), t - 1500, true),
            Some(t - 1500),
            true,
        ),
        (end_from(&cancelled(4, t), t - 1500, false), None, true),
    ] {
        let mut f = fixture().await?;
        let mut admin = f.db.connect_admin().await?;
        runner_row(&f, &mut admin).await?;
        let w = post(&f, 1, std::slice::from_ref(&line)).await?;
        assert_eq!((w.applied, w.late), (1, 0), "{line}: {w:?}");
        let expected = run(Some("m1"), start);
        assert_eq!(
            runs(&mut admin, "query_live").await?,
            std::slice::from_ref(&expected),
            "{line}"
        );
        let history: &[Run] = if ended {
            std::slice::from_ref(&expected)
        } else {
            &[]
        };
        assert_eq!(runs(&mut admin, "query_history").await?, history, "{line}");
        // Another member's event does not take the query over.
        f.member.member_id = "m2".to_owned();
        post(&f, 1, &[event(9, t, r#""kind":"queued""#)]).await?;
        assert_eq!(runs(&mut admin, "query_live").await?, [expected], "{line}");
        admin.close().await?;
    }
    Ok(())
}

/// A record that changes nothing else still says where the query ran.
#[tokio::test]
async fn a_stale_event_gives_the_member_too() -> TestResult {
    let f = fixture().await?;
    let mut admin = f.db.connect_admin().await?;
    runner_row(&f, &mut admin).await?;
    sqlx::query("UPDATE query_live SET seq = 7 WHERE query_id = 'q1'")
        .execute(&mut admin)
        .await?;
    let w = post(&f, 1, &[event(2, f.now_ms, r#""kind":"queued""#)]).await?;
    assert_eq!((w.applied, w.stale), (0, 1), "{w:?}");
    assert_eq!(
        runs(&mut admin, "query_live").await?,
        [run(Some("m1"), None)]
    );
    admin.close().await?;
    Ok(())
}

/// A sample, and an end whose state this version does not know, change no state but still say where the query ran.
#[tokio::test]
async fn a_sample_and_an_unknown_end_give_the_member_too() -> TestResult {
    let t = Timestamp::now().as_second() * 1000;
    for (line, applied, unknown) in [
        (sample(1, t, "w1", 1, 5), 1, 0),
        (finished(1, t, "a state of a later version"), 0, 1),
    ] {
        let f = fixture().await?;
        let mut admin = f.db.connect_admin().await?;
        runner_row(&f, &mut admin).await?;
        let w = post(&f, 1, std::slice::from_ref(&line)).await?;
        assert_eq!(
            (w.applied, w.unknown_state),
            (applied, unknown),
            "{line}: {w:?}"
        );
        assert_eq!(
            runs(&mut admin, "query_live").await?,
            [run(Some("m1"), None)],
            "{line}"
        );
        assert!(runs(&mut admin, "query_history").await?.is_empty());
        admin.close().await?;
    }
    Ok(())
}

/// Housekeeping ended the row, then the engine's records come: the query gets its member and the time it ran.
#[tokio::test]
async fn a_late_started_fills_the_start_that_the_platforms_end_did_not_have() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let mut admin = f.db.connect_admin().await?;
    runner_row(&f, &mut admin).await?;
    housekeeping_ends(&f, &mut admin, t - 1000).await?;
    assert_eq!(runs(&mut admin, "query_history").await?, [run(None, None)]);

    let w = post(&f, 1, &[submitted(1, t - 9000)]).await?;
    assert_eq!((w.applied, w.late, w.events), (1, 0, 0), "{w:?}");
    let known = [run(Some("m1"), None)];
    assert_eq!(runs(&mut admin, "query_live").await?, known);
    assert_eq!(runs(&mut admin, "query_history").await?, known);

    let w = post(&f, 2, &[started(2, t - 8000)]).await?;
    assert_eq!(
        (w.applied, w.stale, w.late, w.events),
        (1, 0, 0, 0),
        "{w:?}"
    );
    let known = [run(Some("m1"), Some(t - 8000))];
    assert_eq!(runs(&mut admin, "query_live").await?, known);
    assert_eq!(runs(&mut admin, "query_history").await?, known);
    let row = live(&mut admin).await?.ok_or("no live row")?;
    let platforms_end = ended_at_text(&mut admin, t - 1000).await?;
    assert_eq!(
        (
            row.try_get::<String, _>("state")?.as_str(),
            row.try_get::<i64, _>("seq")?,
            row.try_get::<i64, _>("state_seq")?,
            row.try_get::<Option<String>, _>("ended_at")?.as_deref(),
            row.try_get::<Option<String>, _>("ended_by")?.as_deref(),
        ),
        (
            "ended",
            0,
            1,
            Some(platforms_end.as_str()),
            Some("platform")
        )
    );

    // A repeated `Started` writes nothing: the history row is the same one, also with another time.
    let order = "SELECT max(insert_order) FROM query_history";
    let before: i64 = sqlx::query_scalar(order).fetch_one(&mut admin).await?;
    let w = post(&f, 3, &[started(3, t - 7000)]).await?;
    assert_eq!((w.applied, w.stale), (0, 1), "{w:?}");
    let after: i64 = sqlx::query_scalar(order).fetch_one(&mut admin).await?;
    assert_eq!(after, before);

    // The end record gives the end; the start that was read stays.
    let end = end_from(&finished(4, t - 2000, "succeeded"), t - 6000, true);
    let w = post(&f, 4, &[end]).await?;
    assert_eq!((w.applied, w.late), (1, 0), "{w:?}");
    assert_eq!(runs(&mut admin, "query_live").await?, known);
    assert_eq!(runs(&mut admin, "query_history").await?, known);
    let rows = history(&mut admin).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].try_get::<String, _>("ended_at")?,
        ended_at_text(&mut admin, t - 2000).await?
    );
    admin.close().await?;
    Ok(())
}

/// The history row's day can be dropped before its `Started` comes: the live row has the start, and the record counts
/// as late.
#[tokio::test]
async fn a_late_started_without_its_history_row_counts_as_late() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let mut admin = f.db.connect_admin().await?;
    runner_row(&f, &mut admin).await?;
    housekeeping_ends(&f, &mut admin, t - 1000).await?;
    sqlx::query("DELETE FROM query_history")
        .execute(&mut admin)
        .await?;
    let w = post(&f, 1, &[started(2, t - 8000)]).await?;
    assert_eq!((w.applied, w.late), (1, 1), "{w:?}");
    assert_eq!(
        runs(&mut admin, "query_live").await?,
        [run(Some("m1"), Some(t - 8000))]
    );
    assert_eq!(runs(&mut admin, "query_history").await?, []);
    admin.close().await?;
    Ok(())
}

/// A `Started` that was lost: the end record says when the run began, unless the query never ran. A `Started` that
/// was read is never replaced by it.
#[tokio::test]
async fn the_end_record_gives_the_start_only_where_none_was_read() -> TestResult {
    let t = Timestamp::now().as_second() * 1000;
    let done = finished(5, t, "succeeded");
    let stopped = cancelled(5, t);
    for (before, platform_ends, end, want) in [
        // No live row, a live row, and one that the platform ended.
        (
            vec![],
            false,
            end_from(&done, t - 4000, true),
            Some(t - 4000),
        ),
        (
            vec![submitted(1, t - 9000)],
            false,
            end_from(&done, t - 4000, true),
            Some(t - 4000),
        ),
        (
            vec![submitted(1, t - 9000)],
            true,
            end_from(&done, t - 4000, true),
            Some(t - 4000),
        ),
        // Cancelled while it ran, and in the queue, where the record's window begins at the submission.
        (
            vec![submitted(1, t - 9000)],
            false,
            end_from(&stopped, t - 4000, true),
            Some(t - 4000),
        ),
        (
            vec![submitted(1, t - 9000)],
            false,
            end_from(&stopped, t - 9000, false),
            None,
        ),
        (
            vec![submitted(1, t - 9000)],
            true,
            end_from(&stopped, t - 9000, false),
            None,
        ),
        // The `Started` was read.
        (
            vec![submitted(1, t - 9000), started(2, t - 5000)],
            false,
            end_from(&done, t - 4000, true),
            Some(t - 5000),
        ),
        (
            vec![submitted(1, t - 9000), started(2, t - 5000)],
            true,
            end_from(&done, t - 4000, true),
            Some(t - 5000),
        ),
    ] {
        let f = fixture().await?;
        let mut admin = f.db.connect_admin().await?;
        let case = format!("{before:?}, platform {platform_ends}: {end}");
        let mut line = 1;
        if !before.is_empty() {
            post(&f, 1, &before).await?;
            line += u64::try_from(before.len())?;
        }
        if platform_ends {
            platform_end_of_live(&f, &mut admin).await?;
        }
        let w = post(&f, line, &[end]).await?;
        assert_eq!((w.applied, w.late), (1, 0), "{case}: {w:?}");
        for table in ["query_live", "query_history"] {
            let starts: Vec<Option<i64>> = runs(&mut admin, table)
                .await?
                .into_iter()
                .map(|r| r.1)
                .collect();
            assert_eq!(starts, [want], "{table}, {case}");
        }
        admin.close().await?;
    }
    Ok(())
}

/// The platform ends the `q1` row as it is, a second ago, with its history row.
async fn platform_end_of_live(f: &Fixture, admin: &mut PgConnection) -> TestResult {
    set_holder(f, admin).await?;
    sqlx::query(
        "UPDATE query_live SET state = 'ended', ended_by = 'platform', \
         ended_at = date_trunc('second', now()) - interval '1 second' WHERE query_id = 'q1'",
    )
    .execute(&mut *admin)
    .await?;
    sqlx::query(
        "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
         state, ended_by, started_at) SELECT org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
         member_id, 'failed', 'platform', started_at FROM query_live WHERE query_id = 'q1'",
    )
    .execute(admin)
    .await?;
    Ok(())
}

/// A `Progress` of `worker` with the record seq `record` and `cpu` nanoseconds.
fn sample(seq: u64, ms: i64, worker: &str, record: u64, cpu: i64) -> String {
    progress(seq, ms)
        .replace(
            r#""worker_id":null,"seq":3"#,
            &format!(r#""worker_id":"{worker}","seq":{record}"#),
        )
        .replace(r#""cpu_ns":900"#, &format!(r#""cpu_ns":{cpu}"#))
}

/// Each worker's `(id, record seq, CPU time)` in the live row of `q1`.
async fn samples(admin: &mut PgConnection) -> Result<Vec<(String, i64, i64)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT w.key, (w.value ->> 'seq')::bigint, (w.value ->> 'cpu_ns')::bigint \
         FROM query_live, jsonb_each(progress) w WHERE query_id = 'q1' ORDER BY 1",
    )
    .fetch_all(admin)
    .await
}

/// Whether a worker's sample of `q1` was not kept.
async fn partial(admin: &mut PgConnection) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT progress_partial FROM query_live WHERE query_id = 'q1'")
        .fetch_one(admin)
        .await
}

#[tokio::test]
async fn a_running_query_keeps_the_newest_sample_of_each_worker() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let mut admin = f.db.connect_admin().await?;
    post(&f, 1, &[submitted(1, t - 9000), started(2, t - 8000)]).await?;
    let state = |row: &sqlx::postgres::PgRow| -> Result<_, sqlx::Error> {
        Ok((
            row.try_get::<String, _>("state")?,
            row.try_get::<i64, _>("seq")?,
            row.try_get::<i64, _>("state_seq")?,
        ))
    };
    let before = state(&live(&mut admin).await?.ok_or("no live row")?)?;

    // Two workers, the second record of `w1` before its first one.
    let w = post(
        &f,
        3,
        &[
            sample(3, t - 7000, "w1", 2, 200),
            sample(4, t - 7000, "w1", 1, 100),
            sample(5, t - 7000, "w2", 1, 50),
        ],
    )
    .await?;
    assert_eq!((w.applied, w.stale), (2, 1), "{w:?}");
    let first = [("w1".to_owned(), 2, 200), ("w2".to_owned(), 1, 50)];
    assert_eq!(samples(&mut admin).await?, first);

    // A repeated record changes nothing, a newer one replaces its worker's alone.
    let w = post(&f, 6, &[sample(6, t - 6000, "w1", 2, 999)]).await?;
    assert_eq!((w.applied, w.stale), (0, 1), "{w:?}");
    assert_eq!(samples(&mut admin).await?, first);
    let w = post(&f, 7, &[sample(7, t - 5000, "w1", 3, 300)]).await?;
    assert_eq!((w.applied, w.stale), (1, 0), "{w:?}");
    let last = [("w1".to_owned(), 3, 300), ("w2".to_owned(), 1, 50)];
    assert_eq!(samples(&mut admin).await?, last);
    assert!(!partial(&mut admin).await?);

    // No sample changed the state, the row's seq or the number of its state changes.
    let after = state(&live(&mut admin).await?.ok_or("no live row")?)?;
    assert_eq!(after, before);

    // The end empties the samples, and nothing is taken after it.
    post(&f, 8, &[finished(8, t - 4000, "succeeded")]).await?;
    let w = post(&f, 9, &[sample(9, t - 3000, "w1", 4, 400)]).await?;
    assert_eq!((w.applied, w.stale), (0, 1), "{w:?}");
    assert!(samples(&mut admin).await?.is_empty());
    assert_eq!(history(&mut admin).await?.len(), 1);
    Ok(())
}

/// The member itself has no worker id: an empty one is the same worker, and a CPU time that was not counted stays null.
#[tokio::test]
async fn a_sample_of_the_member_itself_keeps_a_cpu_time_that_was_not_counted() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let first = progress(2, t - 1000).replace(r#""cpu_ns":900"#, r#""cpu_ns":null"#);
    post(&f, 1, &[started(1, t - 2000), first]).await?;
    let mut admin = f.db.connect_admin().await?;
    let sql = "SELECT w.key, (w.value ->> 'seq')::bigint, (w.value ->> 'cpu_ns')::bigint \
               FROM query_live, jsonb_each(progress) w";
    let kept: Vec<(String, i64, Option<i64>)> = sqlx::query_as(sql).fetch_all(&mut admin).await?;
    assert_eq!(kept, [(String::new(), 3, None)]);

    let w = post(&f, 3, &[sample(3, t, "", 4, 70)]).await?;
    assert_eq!((w.applied, w.stale), (1, 0), "{w:?}");
    assert_eq!(samples(&mut admin).await?, [(String::new(), 4, 70)]);
    Ok(())
}

#[tokio::test]
async fn a_sample_without_a_live_row_makes_none() -> TestResult {
    let f = fixture().await?;
    let w = post(&f, 1, &[progress(1, f.now_ms)]).await?;
    assert_eq!((w.applied, w.stale), (0, 1), "{w:?}");
    let mut admin = f.db.connect_admin().await?;
    assert!(live(&mut admin).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn a_query_keeps_the_samples_of_its_first_workers_only() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let max = u64::try_from(MAX_WORKERS)?;
    let mut lines = vec![started(1, t - 2000)];
    lines.extend((0..max).map(|i| sample(i + 2, t - 1000, &format!("w{i:03}"), 1, 1)));
    let w = post(&f, 1, &lines).await?;
    assert_eq!((w.applied, w.stale), (max + 1, 0), "{w:?}");
    let mut admin = f.db.connect_admin().await?;
    assert!(!partial(&mut admin).await?);

    // One worker too many: its sample is not kept, and the row says so.
    let one_more = sample(max + 2, t - 1000, &format!("w{max:03}"), 1, 1);
    let w = post(&f, max + 2, &[one_more]).await?;
    assert_eq!((w.applied, w.stale), (0, 1), "{w:?}");
    assert!(partial(&mut admin).await?);
    let kept = samples(&mut admin).await?;
    assert_eq!(kept.len(), usize::try_from(max)?);
    assert!(kept.iter().all(|(id, ..)| *id != format!("w{max:03}")));

    // A worker that is kept still gets its newer samples.
    let w = post(&f, max + 3, &[sample(max + 3, t, "w000", 2, 7)]).await?;
    assert_eq!((w.applied, w.stale), (1, 0), "{w:?}");
    assert_eq!(
        samples(&mut admin).await?.first(),
        Some(&("w000".to_owned(), 2, 7))
    );
    Ok(())
}

#[tokio::test]
async fn a_worker_id_that_is_too_long_is_not_kept() -> TestResult {
    let f = fixture().await?;
    let t = f.now_ms;
    let w = post(
        &f,
        1,
        &[
            started(1, t - 2000),
            sample(2, t, &"w".repeat(257), 1, 1),
            sample(3, t, &"w".repeat(256), 1, 1),
        ],
    )
    .await?;
    assert_eq!((w.applied, w.stale), (2, 1), "{w:?}");
    let mut admin = f.db.connect_admin().await?;
    assert_eq!(samples(&mut admin).await?.len(), 1);
    assert!(partial(&mut admin).await?);
    Ok(())
}

#[tokio::test]
async fn a_full_collector_buffer_is_kept_on_the_member_until_it_drains() -> TestResult {
    let mut f = fixture().await?;
    let (compute, member) = (Uuid::new_v4(), Uuid::new_v4());
    let mut admin = f.db.connect_admin().await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by) \
         VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4)",
    )
    .bind(f.member.org_id)
    .bind(f.member.workspace_id)
    .bind(compute)
    .bind(Uuid::new_v4())
    .execute(&mut admin)
    .await?;
    sqlx::query(
        "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, accepts_new) \
         VALUES ($1, $2, $3, $4, 'small', 'running', 'start', true)",
    )
    .bind(f.member.org_id)
    .bind(f.member.workspace_id)
    .bind(member)
    .bind(compute)
    .execute(&mut admin)
    .await?;
    f.member.compute_id = compute.to_string();
    f.member.member_id = member.to_string();

    for (first, full) in [(1, true), (2, false)] {
        let line = submitted(first, f.now_ms).replace(
            r#""compute_id":"c1""#,
            &format!(r#""compute_id":"{compute}""#),
        );
        let mut b = batch(first, &[line], false);
        b.buffer_full = full;
        ingest(&f.db.store, &f.member, b, f.window).await?;
        let kept: bool =
            sqlx::query_scalar("SELECT records_buffer_full FROM compute_members WHERE id = $1")
                .bind(member)
                .fetch_one(&mut admin)
                .await?;
        assert_eq!(kept, full);
    }
    Ok(())
}
