// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a registered compute reports of its queries: the delivery's transaction, and the route in front of it, on the
//! migrated schema.
#![expect(clippy::expect_used, reason = "tests")]

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use jiff::Timestamp;
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, RouteTable};
use krishiv_platform_records::claim::MAX_CLAIMED_LIVE;
use krishiv_platform_records::ingest::Window;
use krishiv_platform_records::report::{
    MAX_NEW_RINGS_AN_HOUR, MAX_ROWS_A_DAY, Report, ReportError, Reporter, Span, deliver,
};
use krishiv_platform_records::report_expire::ReportExpire;
use krishiv_platform_records::report_route::{MAX_EVENTS, mount_report, report_entries};
use krishiv_platform_records::serve::{IngestCounters, IngestService};
use krishiv_platform_records::write::Written;
use krishiv_platform_store::queue::housekeeping::{Step, Work as _};
use krishiv_platform_store::report_token;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ComputeId, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

struct Fixture {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    /// A registered compute.
    compute: Uuid,
    now_ms: i64,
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
    let mut f = Fixture {
        db,
        org,
        ws,
        compute: Uuid::nil(),
        now_ms: Timestamp::now().as_second() * 1000,
    };
    f.compute = f.compute("edge", 'a', true).await?;
    Ok(f)
}

impl Fixture {
    async fn compute(
        &self,
        name: &str,
        label: char,
        registered: bool,
    ) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let (backend, url) = if registered {
            ("registered", Some("sc://spark.example:15002/;use_ssl=true"))
        } else {
            ("local", None)
        };
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
             backend, spark_version, owner_principal, created_by, url) \
             VALUES ($1, $2, $3, $4, $4, $5, 'shared', 'small', 'sql', $6, '4.1', $7, $7, $8)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(id)
        .bind(name)
        .bind(label.to_string().repeat(26))
        .bind(backend)
        .bind(Uuid::new_v4())
        .bind(url)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A new token of `compute`: its text and its id.
    async fn token(&self, compute: Uuid) -> Result<(String, Uuid), Box<dyn Error>> {
        let (secret, hash) = report_token::fresh(self.org)?;
        let id = Uuid::new_v4();
        let mut admin = self.db.connect_admin().await?;
        sqlx::query(
            "INSERT INTO compute_report_tokens (org_id, workspace_id, compute_id, id, token_hash, created_by, \
             created_at) VALUES ($1, $2, $3, $4, $5, $6, now() - interval '2 days')",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(compute)
        .bind(id)
        .bind(hash.as_slice())
        .bind(Uuid::new_v4())
        .execute(&mut admin)
        .await?;
        Ok((secret.expose().to_owned(), id))
    }

    async fn reporter(&self) -> Result<Reporter, Box<dyn Error>> {
        Ok(Reporter {
            org_id: self.org,
            workspace_id: self.ws,
            compute_id: self.compute,
            token_id: self.token(self.compute).await?.1,
        })
    }

    /// Runs `sql` as the admin, with the compute's id as `$1`.
    async fn exec(&self, sql: &'static str) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        sqlx::query(sql)
            .bind(self.compute)
            .execute(&mut admin)
            .await?;
        Ok(())
    }

    /// One JSON value of `sql`, read as the admin.
    async fn value(&self, sql: &'static str) -> Result<Value, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_scalar(sql).fetch_one(&mut admin).await?)
    }

    async fn count(&self, sql: &'static str) -> Result<i64, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_scalar(sql).fetch_one(&mut admin).await?)
    }

    fn window(&self) -> Window {
        Window {
            today: Timestamp::now().to_zoned(jiff::tz::TimeZone::UTC).date(),
            oldest_kept: None,
        }
    }

    /// Delivers `lines` as the bytes `from` to `to` of `ring`.
    async fn deliver(
        &self,
        reporter: &Reporter,
        (ring, from, to): (&str, &str, &str),
        lines: &[Value],
    ) -> Result<Written, ReportError> {
        let span = Span::new(ring, from, to).expect("the test's own span");
        let report = Report::parse(&body(lines), reporter.compute_id)?;
        deliver(&self.db.store, reporter, &span, report, self.window()).await
    }

    fn event(&self, query: &str, seq: i64, kind: Value) -> Value {
        event(self.compute, query, seq, self.now_ms, kind)
    }

    fn submitted(&self, query: &str) -> Value {
        self.event(query, 1, submitted())
    }

    fn started(&self, query: &str) -> Value {
        self.event(query, 2, started())
    }

    fn finished(&self, query: &str) -> Value {
        self.event(query, 3, finished(self.compute, query))
    }
}

fn body(lines: &[Value]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

fn event(compute: Uuid, query: &str, seq: i64, ms: i64, kind: Value) -> Value {
    let mut line = json!({
        "schema": "krishiv.event.v1", "minor": 1, "seq": seq, "emitted_at_ms": ms,
        "query": {
            "query_id": query, "session_id": "s1", "principal": "ceo@example.com", "delegated_by": "agent-1",
            "compute_id": compute.to_string(), "trace_id": "t1", "tags": {}, "stage_id": null, "task_id": null,
            "attempt": null, "worker_id": null,
        },
    });
    if let (Value::Object(line), Value::Object(kind)) = (&mut line, kind) {
        line.extend(kind);
    }
    line
}

fn submitted() -> Value {
    json!({"kind": "submitted", "statement_class": "query", "text": "SELECT 1"})
}

fn started() -> Value {
    json!({"kind": "started", "resource_group": "default", "queued_ns": 5})
}

fn usage(compute: Uuid, query: &str, kind: &str) -> Value {
    json!({
        "record_id": {"session_id": "s1", "query_id": query, "worker_id": null, "seq": 3}, "kind": kind,
        "principal": "ceo@example.com", "delegated_by": "agent-1", "session_id": "s1",
        "compute_id": compute.to_string(), "workload_class": "interactive", "resource_group": "default",
        "statement_class": "query", "window_start_ms": 0, "window_end_ms": 0, "wall_ns": 1000, "queued_ns": 5,
        "cpu_ns": 900, "bytes_scanned": 4096, "rows_read": 10, "files_read": 1, "bytes_written": null,
        "rows_written": null, "files_written": null, "spill_bytes": 0, "spill_files": 0,
        "peak_memory_bytes": 65536, "result_cache_hit": false,
    })
}

fn finished(compute: Uuid, query: &str) -> Value {
    json!({
        "kind": "finished", "state": "succeeded", "usage": usage(compute, query, "final"), "error_class": null,
        "statement_class": "query", "result_cache_hit": false,
    })
}

const LIVE: &str = "SELECT count(*) FROM query_live";
const HISTORY: &str = "SELECT count(*) FROM query_history";

#[tokio::test]
async fn a_claim_reaches_no_column_of_the_platforms() -> TestResult {
    let f = fixture().await?;
    let r = f.reporter().await?;
    let mut tags: serde_json::Map<String, Value> =
        (0..1_000).map(|i| (format!("k{i}"), json!("v"))).collect();
    for (key, value) in [
        ("job", Uuid::new_v4().to_string()),
        ("job_id", Uuid::new_v4().to_string()),
        ("space", Uuid::new_v4().to_string()),
        ("space_id", Uuid::new_v4().to_string()),
        ("source", "sql_editor".to_owned()),
    ] {
        tags.insert(key.to_owned(), json!(value));
    }
    let lines: Vec<Value> = [f.submitted("q1"), f.started("q1"), f.finished("q1")]
        .into_iter()
        .map(|mut line| {
            line["query"]["principal"] = json!(Uuid::new_v4().to_string());
            line["query"]["tags"] = json!(tags);
            line
        })
        .collect();
    let written = f.deliver(&r, ("r1", "0:0", "0:9"), &lines).await?;
    assert_eq!((written.applied, written.rows), (3, 2));

    let row = f
        .value("SELECT to_jsonb(h) FROM query_history h WHERE query_id = 'q1'")
        .await?;
    assert_eq!(row["reported_by"], "compute");
    assert_eq!(row["principal_id"], json!(f.compute.to_string()));
    assert_eq!(row["principal_name"], "edge");
    assert_eq!(row["principal_kind"], "service");
    assert_eq!(row["member_id"], "registered");
    assert_eq!(row["statement_text"], "SELECT 1");
    assert_eq!(row["cpu_ns"], 900);
    for absent in ["actor_id", "job_id", "job_run_id", "task_key", "space_id"] {
        assert_eq!(row[absent], Value::Null, "{absent}");
    }
    assert_eq!(row["tags"], json!({}));
    assert_eq!(row["claimed_tags"], json!(tags));

    // The live row the ended query leaves says the same.
    let row = f.value("SELECT to_jsonb(l) FROM query_live l").await?;
    assert_eq!(row["reported_by"], "compute");
    assert_eq!(row["principal_id"], json!(f.compute.to_string()));
    assert_eq!(row["actor_id"], Value::Null);
    assert_eq!(row["claimed_tags"], json!(tags));
    Ok(())
}

#[tokio::test]
async fn an_engines_budget_reason_is_not_kept() -> TestResult {
    let f = fixture().await?;
    let r = f.reporter().await?;
    let cancelled = |query: &str, reason: &str| {
        f.event(
            query,
            3,
            json!({"kind": "cancelled", "reason": reason, "usage": usage(f.compute, query, "final")}),
        )
    };
    f.deliver(
        &r,
        ("r1", "0:0", "0:9"),
        &[cancelled("q1", "budget"), cancelled("q2", "user")],
    )
    .await?;
    let reasons = f
        .value("SELECT jsonb_object_agg(query_id, cancel_reason) FROM query_history")
        .await?;
    assert_eq!(reasons, json!({"q1": null, "q2": "user"}));
    Ok(())
}

#[tokio::test]
async fn a_replay_writes_nothing_and_a_jump_is_a_gap() -> TestResult {
    let f = fixture().await?;
    let r = f.reporter().await?;
    let first = [f.submitted("q1"), f.finished("q1")];
    f.deliver(&r, ("r1", "0:0", "0:100"), &first).await?;
    // The same bytes again, and bytes that end before the position.
    for to in ["0:100", "0:40"] {
        let written = f.deliver(&r, ("r1", "0:0", to), &first).await?;
        assert_eq!(written, Written::default(), "{to}");
    }
    // An overlap is taken: the records it repeats are stale, the new ones are written.
    let written = f
        .deliver(
            &r,
            ("r1", "0:50", "0:200"),
            &[f.finished("q1"), f.finished("q2")],
        )
        .await?;
    assert_eq!(written.stale, 1);
    assert_eq!(f.count(HISTORY).await?, 2);
    // Bytes the ring dropped before they were sent.
    f.deliver(&r, ("r1", "0:230", "0:300"), &[f.finished("q3")])
        .await?;
    // The next segment from its start is no gap.
    f.deliver(&r, ("r1", "1:0", "1:10"), &[f.finished("q4")])
        .await?;
    let position = f
        .value(
            "SELECT jsonb_build_object('at', segment || ':' || byte_offset, 'gaps', gaps, 'lost', lost_bytes) \
             FROM compute_report_positions",
        )
        .await?;
    assert_eq!(position, json!({"at": "1:10", "gaps": 1, "lost": 30}));

    // Its ring forgotten, a replay is taken again and adds no query.
    f.exec("DELETE FROM compute_report_positions WHERE compute_id = $1")
        .await?;
    let written = f.deliver(&r, ("r1", "0:0", "0:100"), &first).await?;
    assert_eq!((written.stale, written.rows), (2, 0));
    assert_eq!(f.count(HISTORY).await?, 4);
    Ok(())
}

#[tokio::test]
async fn a_token_is_read_again_inside_the_delivery_transaction() -> TestResult {
    let f = fixture().await?;
    let line = [f.finished("q1")];
    let at = ("r1", "0:0", "0:9");

    for sql in [
        "UPDATE compute_report_tokens SET revoked_at = now() WHERE compute_id = $1",
        "UPDATE compute_report_tokens SET expires_at = now() - interval '1 day' WHERE compute_id = $1",
    ] {
        let r = f.reporter().await?;
        f.exec(sql).await?;
        let refused = f.deliver(&r, at, &line).await;
        assert!(matches!(refused, Err(ReportError::DeadToken)), "{sql}");
    }

    // Two live tokens deliver, and one of another compute does not.
    let (a, b) = (f.reporter().await?, f.reporter().await?);
    f.deliver(&a, at, &line).await?;
    f.deliver(&b, ("r1", "0:9", "0:20"), &[f.finished("q2")])
        .await?;
    let other = f.compute("other", 'b', true).await?;
    let stolen = Reporter {
        token_id: f.token(other).await?.1,
        ..a
    };
    let refused = f.deliver(&stolen, ("r2", "0:0", "0:9"), &line).await;
    assert!(matches!(refused, Err(ReportError::DeadToken)));

    f.exec("UPDATE computes SET deleted_at = now(), start_refusal = 'deleted' WHERE id = $1")
        .await?;
    let refused = f
        .deliver(&a, ("r1", "0:20", "0:30"), &[f.finished("q3")])
        .await;
    assert!(matches!(refused, Err(ReportError::DeadToken)));
    assert_eq!(f.count(HISTORY).await?, 2);
    Ok(())
}

#[tokio::test]
async fn a_line_that_cannot_be_read_leaves_the_rest() -> TestResult {
    let f = fixture().await?;
    let r = f.reporter().await?;
    let text = format!(
        "{}\nnot json\n{}\n{}\n{}\n",
        f.finished("q1"),
        json!({"schema": "krishiv.audit.v1"}),
        // More than a day ahead of the platform's clock.
        event(
            f.compute,
            "q2",
            3,
            f.now_ms + 30 * DAY_MS,
            finished(f.compute, "q2")
        ),
        f.finished("q3"),
    );
    let written = deliver(
        &f.db.store,
        &r,
        &Span::new("r1", "0:0", "0:9").expect("the test's own span"),
        Report::parse(&text, f.compute)?,
        f.window(),
    )
    .await?;
    assert_eq!(written.counts.invalid, 1);
    assert_eq!(written.counts.clock_ahead, 1);
    assert_eq!(written.not_taken, 1);
    assert_eq!(f.count(HISTORY).await?, 2);
    let state = f
        .value("SELECT jsonb_build_array(rows_today, not_taken) FROM compute_report_state")
        .await?;
    assert_eq!(state, json!([4, 3]));
    Ok(())
}

#[tokio::test]
async fn a_time_before_the_oldest_kept_day_is_counted() -> TestResult {
    let f = fixture().await?;
    let r = f.reporter().await?;
    let window = Window {
        oldest_kept: Some(f.window().today),
        ..f.window()
    };
    let old = event(
        f.compute,
        "q1",
        3,
        f.now_ms - 2 * DAY_MS,
        finished(f.compute, "q1"),
    );
    let written = deliver(
        &f.db.store,
        &r,
        &Span::new("r1", "0:0", "0:9").expect("the test's own span"),
        Report::parse(&body(&[old]), f.compute)?,
        window,
    )
    .await?;
    assert_eq!(written.counts.too_old, 1);
    assert_eq!(f.count(HISTORY).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_progress_makes_no_hour() -> TestResult {
    let f = fixture().await?;
    let r = f.reporter().await?;
    let progress = f.event(
        "q1",
        3,
        json!({"kind": "progress", "usage": usage(f.compute, "q1", "progress")}),
    );
    f.deliver(
        &r,
        ("r1", "0:0", "0:9"),
        &[f.submitted("q1"), f.started("q1"), progress],
    )
    .await?;
    assert_eq!(f.count(LIVE).await?, 1);
    assert_eq!(f.count("SELECT count(*) FROM usage_hours").await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_compute_has_so_many_live_queries_and_any_number_that_end() -> TestResult {
    let f = fixture().await?;
    let r = f.reporter().await?;
    let most = usize::try_from(MAX_CLAIMED_LIVE)?;

    // One more query than may be live, each of which ends in the batch: all are taken.
    let ended: Vec<Value> = (0..=most)
        .flat_map(|i| {
            let id = format!("e{i}");
            [f.started(&id), f.finished(&id)]
        })
        .collect();
    let written = f.deliver(&r, ("r1", "0:0", "0:9"), &ended).await?;
    assert_eq!((written.not_taken, written.open), (0, 0));
    assert_eq!(f.count(HISTORY).await?, MAX_CLAIMED_LIVE + 1);

    // Queries that never end, made by their start alone: the last one is not taken, in this batch or the next.
    let open: Vec<Value> = (0..=most).map(|i| f.started(&format!("o{i}"))).collect();
    let written = f.deliver(&r, ("r1", "0:9", "0:20"), &open).await?;
    assert_eq!((written.not_taken, written.open), (1, MAX_CLAIMED_LIVE));
    let written = f
        .deliver(&r, ("r1", "0:20", "0:30"), &[f.started("late")])
        .await?;
    assert_eq!(written.not_taken, 1);

    // One that ends makes room for one more.
    let written = f
        .deliver(
            &r,
            ("r1", "0:30", "0:40"),
            &[f.finished("o0"), f.started("late")],
        )
        .await?;
    assert_eq!((written.not_taken, written.open), (0, 0));
    Ok(())
}

#[tokio::test]
async fn two_batches_at_once_do_not_pass_the_days_rows() -> TestResult {
    let f = fixture().await?;
    let r = f.reporter().await?;
    f.deliver(&r, ("r1", "0:0", "0:9"), &[f.started("q0")])
        .await?;
    let mut admin = f.db.connect_admin().await?;
    sqlx::query("UPDATE compute_report_state SET rows_today = $1")
        .bind(MAX_ROWS_A_DAY - 1)
        .execute(&mut admin)
        .await?;

    let (one, two) = ([f.started("q1")], [f.started("q2")]);
    let (a, b) = tokio::join!(
        f.deliver(&r, ("ra", "0:0", "0:9"), &one),
        f.deliver(&r, ("rb", "0:0", "0:9"), &two),
    );
    let refused = [a, b]
        .into_iter()
        .filter_map(Result::err)
        .collect::<Vec<_>>();
    assert!(
        matches!(
            refused.as_slice(),
            [ReportError::RowsToday { retry_after: 1.. }]
        ),
        "{refused:?}"
    );
    // Nothing of the refused batch is left, its ring's position included, so it can be sent again tomorrow.
    assert_eq!(f.count(LIVE).await?, 2);
    assert_eq!(
        f.count("SELECT count(*) FROM compute_report_positions")
            .await?,
        2
    );

    f.exec("UPDATE compute_report_state SET day = day - 1 WHERE compute_id = $1")
        .await?;
    f.deliver(&r, ("rc", "0:0", "0:9"), &[f.started("q3")])
        .await?;
    assert_eq!(
        f.count("SELECT rows_today FROM compute_report_state")
            .await?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn a_removed_ring_makes_no_room_in_the_hour() -> TestResult {
    let f = fixture().await?;
    let r = f.reporter().await?;
    for i in 0..MAX_NEW_RINGS_AN_HOUR {
        let (ring, query) = (format!("r{i}"), format!("q{i}"));
        f.deliver(&r, (&ring, "0:0", "0:9"), &[f.started(&query)])
            .await?;
    }
    f.exec("DELETE FROM compute_report_positions WHERE compute_id = $1 AND ring = 'r0'")
        .await?;
    let refused = f
        .deliver(&r, ("r-new", "0:0", "0:9"), &[f.started("q-new")])
        .await;
    assert!(
        matches!(
            refused,
            Err(ReportError::NewRings {
                retry_after: 1..=3600
            })
        ),
        "{refused:?}"
    );
    // A ring that is known goes on.
    f.deliver(&r, ("r1", "0:9", "0:20"), &[f.started("q-more")])
        .await?;
    // The next hour counts from nothing.
    f.exec(
        "UPDATE compute_report_state SET hour_started_at = hour_started_at - interval '61 minutes' \
         WHERE compute_id = $1",
    )
    .await?;
    f.deliver(&r, ("r-new", "0:0", "0:9"), &[f.started("q-new")])
        .await?;
    Ok(())
}

#[tokio::test]
async fn another_workspace_sees_nothing_of_a_report() -> TestResult {
    let f = fixture().await?;
    let r = f.reporter().await?;
    f.deliver(&r, ("r1", "0:0", "0:9"), &[f.finished("q1")])
        .await?;
    for (ws, rows) in [(f.ws, 1_i64), (Uuid::new_v4(), 0)] {
        let mut tx = f.db.store.workspace(f.org, ws).await?;
        for sql in [
            "SELECT count(*) FROM query_history",
            "SELECT count(*) FROM compute_report_tokens",
            "SELECT count(*) FROM compute_report_positions",
            "SELECT count(*) FROM compute_report_state",
        ] {
            let seen: i64 = sqlx::query_scalar(sql).fetch_one(&mut *tx).await?;
            assert_eq!(seen, rows, "{sql}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_reported_query_that_never_ends_goes_after_a_day() -> TestResult {
    let f = fixture().await?;
    let mut admin = f.db.connect_admin().await?;
    for (query, by, state, hours) in [
        ("old_1", "compute", "running", 25),
        ("old_2", "compute", "queued", 30),
        ("old_3", "compute", "running", 48),
        ("fresh", "compute", "running", 23),
        ("ended", "compute", "ended", 48),
        ("ours", "platform", "running", 48),
    ] {
        sqlx::query(
            "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, \
             ended_at, ended_by, reported_by, seq, updated_at) \
             VALUES ($1, $2, $3, 's', $4, 'registered', $5, CASE WHEN $5 = 'ended' THEN now() END, \
                     CASE WHEN $5 = 'ended' THEN 'engine' END, $6, 1, now() - $7 * interval '1 hour')",
        )
        .bind(f.org)
        .bind(f.ws)
        .bind(f.compute.to_string())
        .bind(query)
        .bind(state)
        .bind(by)
        .bind(hours)
        .execute(&mut admin)
        .await?;
    }
    let job = ReportExpire::with_batch(2);
    let mut steps = 0;
    loop {
        let mut tx = f.db.store.cross_organization().await?;
        let step = job.run(&mut tx, Timestamp::now()).await?;
        tx.commit().await?;
        steps += 1;
        if step == Step::Done {
            break;
        }
    }
    assert_eq!(steps, 3, "three rows in batches of two, then none");
    let left: Vec<String> = sqlx::query_scalar("SELECT query_id FROM query_live ORDER BY 1")
        .fetch_all(&mut admin)
        .await?;
    assert_eq!(left, ["ended", "fresh", "ours"]);
    let history: i64 = sqlx::query_scalar("SELECT count(*) FROM query_history")
        .fetch_one(&mut admin)
        .await?;
    assert_eq!(history, 0, "nobody knows how they ended");
    Ok(())
}

// The route.

fn service(f: &Fixture) -> IngestService {
    IngestService::new(f.db.store.clone(), Arc::new(IngestCounters::default()))
}

fn router(service: &IngestService) -> Result<Router, Box<dyn Error>> {
    let table = RouteTable::new(report_entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::new(table, Listener::Public);
    Ok(mount_report(router, service)?.finish((), FrameConfig::default())?)
}

fn path(ws: Uuid, compute: Uuid) -> String {
    format!(
        "/api/v1/w/{}/computes/{}/events:report",
        WorkspaceId::from_uuid(ws),
        ComputeId::from_uuid(compute)
    )
}

/// Posts `body` as the bytes 0 to 9 of `ring`; the status, the error's code and the whole answer without its request id.
async fn post(
    router: &Router,
    path: &str,
    token: Option<&str>,
    ring: &str,
    body: String,
) -> Result<(StatusCode, Value, bool), Box<dyn Error>> {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/x-ndjson")
        .header("krishiv-ring", ring)
        .header("krishiv-from", "0:0")
        .header("krishiv-to", "0:9");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let answer = router
        .clone()
        .oneshot(request.body(Body::from(body))?)
        .await?;
    let status = answer.status();
    let retry = answer.headers().contains_key("retry-after");
    let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20).await?;
    let mut value: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    if let Some(error) = value.get_mut("error").and_then(Value::as_object_mut) {
        error.remove("request_id");
    }
    Ok((status, value, retry))
}

#[tokio::test]
async fn a_report_is_taken_and_every_dead_token_has_one_answer() -> TestResult {
    let f = fixture().await?;
    let service = service(&f);
    let router = router(&service)?;
    let here = path(f.ws, f.compute);
    let line = body(&[f.finished("q1")]);

    let (live, _) = f.token(f.compute).await?;
    let (status, answer, _) = post(&router, &here, Some(&live), "r1", line.clone()).await?;
    assert_eq!((status, answer), (StatusCode::NO_CONTENT, Value::Null));
    assert_eq!(f.count(HISTORY).await?, 1);

    let other = f.compute("other", 'b', true).await?;
    let (of_other, _) = f.token(other).await?;
    let managed = f.compute("managed", 'c', false).await?;
    let (of_managed, _) = f.token(managed).await?;
    let deleted = f.compute("deleted", 'd', true).await?;
    let (of_deleted, _) = f.token(deleted).await?;
    let (revoked, revoked_id) = f.token(f.compute).await?;
    let (expired, expired_id) = f.token(f.compute).await?;
    let unknown = report_token::fresh(f.org)?.0.expose().to_owned();
    let mut admin = f.db.connect_admin().await?;
    for (sql, id) in [
        (
            "UPDATE computes SET deleted_at = now(), start_refusal = 'deleted' WHERE id = $1",
            deleted,
        ),
        (
            "UPDATE compute_report_tokens SET revoked_at = now() WHERE id = $1",
            revoked_id,
        ),
        (
            "UPDATE compute_report_tokens SET expires_at = now() - interval '1 day' WHERE id = $1",
            expired_id,
        ),
    ] {
        sqlx::query(sql).bind(id).execute(&mut admin).await?;
    }

    let mut answers = Vec::new();
    for (what, at, token) in [
        ("none", &here, None),
        ("no token at all", &here, Some("abc")),
        ("unknown", &here, Some(unknown.as_str())),
        ("revoked", &here, Some(revoked.as_str())),
        ("expired", &here, Some(expired.as_str())),
        ("another compute's", &here, Some(of_other.as_str())),
        (
            "a managed compute's",
            &path(f.ws, managed),
            Some(of_managed.as_str()),
        ),
        (
            "a deleted compute's",
            &path(f.ws, deleted),
            Some(of_deleted.as_str()),
        ),
        (
            "another workspace's",
            &path(Uuid::new_v4(), f.compute),
            Some(live.as_str()),
        ),
    ] {
        let (status, mut answer, _) = post(&router, at, token, "r2", line.clone()).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{what}");
        // The request's own id, the only part that may differ.
        let support_id = answer["error"]
            .as_object_mut()
            .and_then(|e| e.remove("support_id"));
        assert!(support_id.is_some_and(|id| id.is_string()), "{what}");
        answers.push((what, answer));
    }
    for (what, answer) in &answers {
        assert_eq!(answer, &answers[0].1, "{what}");
    }
    let total = service.counters().snapshot();
    assert_eq!(total.refused_tokens, u64::try_from(answers.len())?);
    assert_eq!(f.count(HISTORY).await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_record_of_another_compute_refuses_the_whole_batch() -> TestResult {
    let f = fixture().await?;
    let router = router(&service(&f))?;
    let (token, _) = f.token(f.compute).await?;
    let other = Uuid::new_v4();
    let lines = body(&[
        f.finished("q1"),
        event(other, "q2", 3, f.now_ms, finished(other, "q2")),
    ]);
    let (status, answer, _) =
        post(&router, &path(f.ws, f.compute), Some(&token), "r1", lines).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(answer["error"]["code"], "permission_denied");
    assert!(!answer.to_string().contains(&other.to_string()), "{answer}");
    assert_eq!(f.count(HISTORY).await?, 0);
    assert_eq!(
        f.count("SELECT count(*) FROM compute_report_positions")
            .await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn the_route_refuses_a_batch_that_is_too_large_or_has_no_place() -> TestResult {
    let f = fixture().await?;
    let router = router(&service(&f))?;
    let (token, _) = f.token(f.compute).await?;
    let here = path(f.ws, f.compute);

    let (status, _, _) = post(
        &router,
        &here,
        Some(&token),
        "r1",
        "{}\n".repeat(MAX_EVENTS + 1),
    )
    .await?;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let (status, answer, _) = post(
        &router,
        &here,
        Some(&token),
        "a ring",
        body(&[f.finished("q1")]),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"]["code"], "invalid_request");
    assert_eq!(f.count(HISTORY).await?, 0);

    // The most events a batch may have are taken, each unreadable one counted.
    let (status, _, _) = post(
        &router,
        &here,
        Some(&token),
        "r1",
        "{}\n".repeat(MAX_EVENTS),
    )
    .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // A full day is a wait the sender is told of.
    let mut admin = f.db.connect_admin().await?;
    sqlx::query("UPDATE compute_report_state SET rows_today = $1")
        .bind(MAX_ROWS_A_DAY)
        .execute(&mut admin)
        .await?;
    let (status, answer, retry) = post(
        &router,
        &here,
        Some(&token),
        "r2",
        body(&[f.finished("q1")]),
    )
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(answer["error"]["code"], "rate_limited");
    assert!(retry);
    Ok(())
}
