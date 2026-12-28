// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The job that fills `usage_hours` (`hours`), on the migrated schema: which hours it takes, what it writes, when it
//! writes nothing and when an hour is final. Hours are counted back from now, since the database's clock decides.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_collector::reader::{Line, Position};
use krishiv_platform_collector::run::IngestBatch;
use krishiv_platform_records::expire::UsageExpire;
use krishiv_platform_records::hours::{Due, MARGIN, Outcome, UsageSplit, due};
use krishiv_platform_records::ingest::Window;
use krishiv_platform_records::late::{Paid, UsageLate, waiting};
use krishiv_platform_records::write::{Member, ingest};
use krishiv_platform_store::cost_tag_values::{MAX_CLIENT_VALUES, Place, admit};
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_store::records::counters::RecordsCounters;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PersonId, PlatformId as _, RunId};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const SECOND: i64 = 1_000_000;
const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;

struct Fixture {
    db: TestDb,
    job: UsageSplit,
    org: Uuid,
    ws: Uuid,
    compute: Uuid,
    member: Uuid,
    /// The run of every query that ended, and the person it acts as.
    run: Uuid,
    run_as: Uuid,
    /// The start of the hour that runs now.
    hour: i64,
}

/// An hour's rows as `(attribution, query, billable, microseconds, by wall time)`, in that order.
type Rows = Vec<(String, Option<String>, bool, i64, i64)>;

impl Fixture {
    async fn new() -> Result<Self, Box<dyn Error>> {
        // A test that begins in the last seconds of an hour would see two.
        loop {
            let left = HOUR - Timestamp::now().as_microsecond().rem_euclid(HOUR);
            if left > 50 * SECOND {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let db = TestDb::new().await?;
        let now = Timestamp::now().as_microsecond();
        let fixture = Self {
            job: UsageSplit::new(db.store.clone(), BTreeMap::from([("S".to_owned(), 8)])),
            db,
            org: Uuid::new_v4(),
            ws: Uuid::new_v4(),
            compute: Uuid::new_v4(),
            member: Uuid::new_v4(),
            run: Uuid::now_v7(),
            run_as: Uuid::now_v7(),
            hour: now - now.rem_euclid(HOUR),
        };
        fixture
            .sql(
                "INSERT INTO organizations (id, name, name_key) VALUES ({org}, 'o', 'o'); \
                 INSERT INTO endpoint_labels (region, label) VALUES ('local', 'o'); \
                 INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
                 VALUES ({org}, {ws}, 'w', 'w', 'o', 'local'); \
                 INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
                 VALUES ({org}, {run_as}, 'person', 'p', 'p', 'p@example.com', 'p@example.com'); \
                 INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
                     run_as_principal) \
                 VALUES ({org}, {ws}, {run}, {run}, 'j', {run}, 'running', 'manual', {run_as})",
            )
            .await?;
        Ok(fixture)
    }

    /// Runs statements as the database's superuser, the fixture's ids in them. The workspace is set as in every
    /// transaction that writes `query_history`: its trigger runs as the owner, whom row security holds to it.
    async fn sql(&self, text: &str) -> TestResult {
        let text = text
            .replace("{org}", &format!("'{}'", self.org))
            .replace("{ws}", &format!("'{}'", self.ws))
            .replace("{compute}", &format!("'{}'", self.compute))
            .replace("{member}", &format!("'{}'", self.member))
            .replace("{run}", &format!("'{}'", self.run))
            .replace("{run_as}", &format!("'{}'", self.run_as));
        let mut admin = self.db.connect_admin().await?;
        sqlx::query(
            "SELECT set_config('krishiv.org_id', $1, false), set_config('krishiv.workspace_id', $2, false)",
        )
        .bind(self.org.to_string())
        .bind(self.ws.to_string())
        .execute(&mut admin)
        .await?;
        sqlx::raw_sql(AssertSqlSafe(text))
            .execute(&mut admin)
            .await?;
        Ok(())
    }

    /// The member ran from `from` to `to`, or still runs.
    async fn ran(&self, from: i64, to: Option<i64>, billable: bool) -> TestResult {
        let reason = if billable {
            "normal"
        } else {
            "replace_overlap"
        };
        self.sql(&format!(
            "INSERT INTO compute_intervals (org_id, workspace_id, id, compute_id, compute_name, member_id, size, \
                 started_at, stopped_at, billable, bill_reason) \
             VALUES ({{org}}, {{ws}}, gen_random_uuid(), {{compute}}, 'etl', {{member}}, 'S', {}, {}, {billable}, \
                 '{reason}')",
            at(Some(from)),
            at(to),
        ))
        .await
    }

    /// A query that ended, with its CPU and wall time in nanoseconds.
    async fn ended(&self, id: &str, from: i64, to: i64, cpu: i64, tags: Value) -> TestResult {
        let who = PersonId::from_uuid(self.run_as).to_string();
        self.ended_by(&who, id, (from, to), cpu, tags).await
    }

    /// [`Fixture::ended`], of a query that `who` ran in the job's session.
    async fn ended_by(
        &self,
        who: &str,
        id: &str,
        (from, to): (i64, i64),
        cpu: i64,
        tags: Value,
    ) -> TestResult {
        self.sql(&format!(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
                 state, seq, ended_by, started_at, cpu_ns, wall_ns, principal_id, principal_kind, job_id, \
                 job_run_id, tags) \
             VALUES ({{org}}, {{ws}}, {{compute}}, 's', '{id}', {}, {{member}}, 'finished', 3, 'engine', {}, {cpu}, \
                 {}, '{who}', 'person', 'job-1', '{}', '{tags}')",
            at(Some(to)),
            at(Some(from)),
            (to - from) * 1000,
            RunId::from_uuid(self.run),
        ))
        .await
    }

    async fn runs(&self, id: &str, from: i64) -> TestResult {
        self.sql(&format!(
            "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, seq, \
                 started_at) VALUES ({{org}}, {{ws}}, {{compute}}, 's', '{id}', {{member}}, 'running', 2, {})",
            at(Some(from)),
        ))
        .await
    }

    /// The newest samples of the running query `id`: `(worker, number, CPU time, wall time)`.
    async fn sampled(&self, id: &str, samples: &[(&str, i64, Option<i64>, i64)]) -> TestResult {
        let progress: serde_json::Map<String, Value> = samples
            .iter()
            .map(|(worker, seq, cpu, wall)| {
                // One time for all: only the number tells a newer sample.
                let sample = json!({"seq": seq, "at_ms": 1, "cpu_ns": cpu, "wall_ns": wall});
                ((*worker).to_owned(), sample)
            })
            .collect();
        self.sql(&format!(
            "UPDATE query_live SET progress = '{}' WHERE query_id = '{id}'",
            Value::Object(progress),
        ))
        .await
    }

    /// The member sends the `Progress` of worker `w1` of each query, `(query, number, CPU time)`, from line `first`.
    async fn sends(&self, first: u64, samples: &[(&str, u64, Option<i64>)]) -> TestResult {
        let now = Timestamp::now();
        let compute = self.compute.to_string();
        let records: Vec<Line> = samples
            .iter()
            .zip(first..)
            .map(|((query, seq, cpu), line)| {
                let text = json!({
                    "schema": "krishiv.event.v1", "minor": 1, "seq": line, "emitted_at_ms": now.as_millisecond(),
                    "query": {
                        "query_id": query, "session_id": "s", "principal": "p", "delegated_by": null,
                        "compute_id": compute, "trace_id": null, "tags": {}, "stage_id": null, "task_id": null,
                        "attempt": null, "worker_id": null,
                    },
                    "kind": "progress",
                    "usage": {
                        "record_id": {"session_id": "s", "query_id": query, "worker_id": "w1", "seq": seq},
                        "kind": "progress", "principal": "p", "delegated_by": null, "session_id": "s",
                        "compute_id": compute, "workload_class": "interactive", "resource_group": "default",
                        "statement_class": "query", "window_start_ms": 0, "window_end_ms": 0,
                        "wall_ns": 1_800_000_000_000_i64, "queued_ns": 0, "cpu_ns": cpu, "bytes_scanned": 0,
                        "rows_read": 0, "files_read": 0, "bytes_written": null, "rows_written": null,
                        "files_written": null, "spill_bytes": 0, "spill_files": 0, "peak_memory_bytes": 0,
                        "result_cache_hit": false,
                    },
                })
                .to_string();
                Line {
                    generation: 1,
                    line,
                    text,
                    lost_before: 0,
                }
            })
            .collect();
        let sent = u64::try_from(records.len())?;
        let batch = IngestBatch {
            through: Position {
                generation: 1,
                line: records.last().ok_or("no samples")?.line,
            },
            records,
            final_batch: false,
            read_through: None,
            lost: None,
            buffer_full: false,
        };
        let member = Member {
            org_id: self.org,
            workspace_id: self.ws,
            compute_id: compute,
            member_id: self.member.to_string(),
        };
        let window = Window {
            today: now.to_zoned(jiff::tz::TimeZone::UTC).date(),
            oldest_kept: None,
        };
        let written = ingest(&self.db.store, &member, batch, window).await?;
        assert_eq!(written.applied, sent, "{written:?}");
        Ok(())
    }

    /// The member's events are known through `through`, with the margin off.
    async fn read(&self, through: i64) -> TestResult {
        self.sql(&format!(
            "INSERT INTO ingest_positions (org_id, compute_id, member_id, stream, position, read_through) \
             VALUES ({{org}}, {{compute}}, {{member}}, 'events', '{{}}', {0}) \
             ON CONFLICT (org_id, compute_id, member_id, stream) DO UPDATE SET read_through = {0}",
            at(Some(through + MARGIN)),
        ))
        .await
    }

    async fn split(&self, hour: i64) -> Result<Outcome, Box<dyn Error>> {
        Ok(self.job.split_hour(&self.due(hour)).await?)
    }

    fn due(&self, hour: i64) -> Due {
        Due {
            org: self.org,
            workspace: self.ws,
            compute: self.compute,
            member: self.member,
            hour,
        }
    }

    async fn rows(&self, hour: i64) -> Result<Rows, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_as(
            "SELECT attribution, query_id, billable, quantity_us, wall_us FROM usage_hours \
             WHERE hour_start = timestamptz 'epoch' + $1 * interval '1 microsecond' \
             ORDER BY 1, 2, 3",
        )
        .bind(hour)
        .fetch_all(&mut *tx)
        .await?)
    }

    /// The state of the hour, and that of its rows.
    async fn state(&self, hour: i64) -> Result<(String, Vec<String>), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        Ok(sqlx::query_as(
            "SELECT s.state, (SELECT coalesce(array_agg(DISTINCT u.state), '{}') FROM usage_hours u \
                              WHERE u.hour_start = s.hour_start) \
             FROM usage_hour_state s WHERE s.hour_start = timestamptz 'epoch' + $1 * interval '1 microsecond'",
        )
        .bind(hour)
        .fetch_one(&mut *tx)
        .await?)
    }

    /// Runs the job as the loop does, until it is done.
    async fn run_job(&self) -> TestResult {
        loop {
            let mut tx = self.db.store.cross_organization().await?;
            let step = self.job.run(&mut tx, Timestamp::now()).await?;
            tx.commit().await?;
            if step == Step::Done {
                return Ok(());
            }
        }
    }

    async fn all_due(&self) -> Result<Vec<i64>, Box<dyn Error>> {
        let mut tx = self.db.store.cross_organization().await?;
        Ok(due(&mut tx, None, 1_000)
            .await?
            .into_iter()
            .map(|d| d.hour)
            .collect())
    }
}

fn at(time: Option<i64>) -> String {
    time.map_or_else(
        || "NULL".to_owned(),
        |us| format!("timestamptz 'epoch' + {us} * interval '1 microsecond'"),
    )
}

fn row(
    attribution: &str,
    query: Option<&str>,
    billable: bool,
    micros: i64,
    wall: i64,
) -> (String, Option<String>, bool, i64, i64) {
    (
        attribution.to_owned(),
        query.map(str::to_owned),
        billable,
        micros,
        wall,
    )
}

#[tokio::test]
async fn an_hour_goes_to_its_queries_by_cpu_then_idle_then_what_is_not_known() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - HOUR;
    f.ran(h - HOUR, None, true).await?;
    // Side by side for 10 minutes: `a` used three times the CPU of `b`.
    f.ended("a", h, h + 10 * MINUTE, 1_800_000_000_000, json!({}))
        .await?;
    f.ended("b", h, h + 10 * MINUTE, 600_000_000_000, json!({}))
        .await?;
    f.read(h + 40 * MINUTE).await?;

    assert_eq!(f.split(h).await?, Outcome::Written);
    let first = vec![
        row("idle", None, true, 30 * MINUTE, 0),
        row("not_attributed", None, true, 20 * MINUTE, 0),
        row("query", Some("a"), true, 450 * SECOND, 0),
        row("query", Some("b"), true, 150 * SECOND, 0),
    ];
    assert_eq!(f.rows(h).await?, first);

    // The same input writes nothing; the reader's advance turns what was not known into idle time.
    assert_eq!(f.split(h).await?, Outcome::Same);
    assert_eq!(f.rows(h).await?, first);
    f.read(h + 2 * HOUR).await?;
    assert_eq!(f.split(h).await?, Outcome::Written);
    assert_eq!(
        f.rows(h).await?.first(),
        Some(&row("idle", None, true, 50 * MINUTE, 0))
    );
    // It was read, but ended less than two hours ago.
    assert_eq!(
        f.state(h).await?,
        ("provisional".to_owned(), vec!["provisional".to_owned()])
    );

    // A record that comes now is in the next split.
    f.ended("c", h + 30 * MINUTE, h + 35 * MINUTE, 1, json!({}))
        .await?;
    assert_eq!(f.split(h).await?, Outcome::Written);
    assert_eq!(
        f.rows(h).await?.first(),
        Some(&row("idle", None, true, 45 * MINUTE, 0))
    );
    Ok(())
}

#[tokio::test]
async fn a_query_row_says_whose_it_is() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - HOUR;
    f.ran(h, Some(h + HOUR), true).await?;
    f.ended("a", h, h + HOUR, 1, json!({})).await?;
    f.split(h).await?;
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let found: Vec<(String, String, String, String, String, i32)> = sqlx::query_as(
        "SELECT session_id, principal_id, principal_kind, job_id, compute_name || '/' || compute_size, size_cores \
         FROM usage_hours",
    )
    .fetch_all(&mut *tx)
    .await?;
    let text = str::to_owned;
    assert_eq!(
        found,
        [(
            text("s"),
            PersonId::from_uuid(f.run_as).to_string(),
            text("person"),
            text("job-1"),
            text("etl/S"),
            8
        )]
    );
    Ok(())
}

/// Who else runs a query in the session of a job's task pays for it, in an hour's split and in a late correction.
#[tokio::test]
async fn a_job_pays_only_for_what_ran_as_its_run() -> TestResult {
    let f = Fixture::new().await?;
    // Nothing was read of the old hour, so a late record can still take its time.
    let (old, new) = (f.hour - 50 * HOUR, f.hour - HOUR);
    let other = PersonId::from_uuid(Uuid::now_v7()).to_string();
    for hour in [old, new] {
        f.ran(hour, Some(hour + HOUR), true).await?;
    }
    f.split(old).await?;
    // As an engine's event names it: the bare UUID.
    let engine = f.run_as.to_string();
    f.ended_by(&engine, "a", (new, new + 10 * MINUTE), 1, json!({}))
        .await?;
    for (id, hour) in [("b", new + 10 * MINUTE), ("late", old)] {
        f.ended_by(&other, id, (hour, hour + 10 * MINUTE), 1, json!({}))
            .await?;
    }
    f.split(new).await?;
    assert_eq!(pay(&f).await?, [paid(10)]);
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let found: Vec<(String, bool, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT query_id, principal_id = $1, job_id, job_run_id FROM usage_hours WHERE query_id IS NOT NULL \
         ORDER BY query_id",
    )
    .bind(&other)
    .fetch_all(&mut *tx)
    .await?;
    let run = RunId::from_uuid(f.run).to_string();
    assert_eq!(
        found,
        [
            ("a".to_owned(), false, Some("job-1".to_owned()), Some(run)),
            ("b".to_owned(), true, None, None),
            ("late".to_owned(), true, None, None),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn an_hour_is_final_two_hours_after_its_end_when_it_was_read() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - 4 * HOUR;
    f.ran(h, None, true).await?;
    assert_eq!(f.split(h).await?, Outcome::Written);
    // No reader: nothing is idle, and the hour waits for one.
    assert_eq!(
        f.rows(h).await?,
        [row("not_attributed", None, true, HOUR, 0)]
    );
    assert_eq!(f.state(h).await?.0, "provisional");

    f.read(h + HOUR - 1).await?;
    f.split(h).await?;
    assert_eq!(f.state(h).await?.0, "provisional");
    f.read(h + HOUR).await?;
    f.split(h).await?;
    assert_eq!(
        f.state(h).await?,
        ("final".to_owned(), vec!["final".to_owned()])
    );

    // Final for good: a record that comes now changes no row.
    f.ended("late", h, h + MINUTE, 1, json!({})).await?;
    assert_eq!(f.split(h).await?, Outcome::WasFinal);
    assert_eq!(f.rows(h).await?, [row("idle", None, true, HOUR, 0)]);
    Ok(())
}

#[tokio::test]
async fn the_members_final_batch_counts_as_read_through_its_end() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - 4 * HOUR;
    f.ran(h, Some(h + 20 * MINUTE), true).await?;
    f.read(h + MINUTE).await?;
    f.sql("UPDATE ingest_positions SET final_at = now()")
        .await?;
    f.split(h).await?;
    assert_eq!(f.rows(h).await?, [row("idle", None, true, 20 * MINUTE, 0)]);
    assert_eq!(f.state(h).await?.0, "final");
    Ok(())
}

#[tokio::test]
async fn an_hour_is_final_after_48_hours_whatever_is_missing() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - 50 * HOUR;
    f.ran(h, Some(h + HOUR), true).await?;
    f.split(h).await?;
    assert_eq!(
        f.rows(h).await?,
        [row("not_attributed", None, true, HOUR, 0)]
    );
    assert_eq!(
        f.state(h).await?,
        ("final".to_owned(), vec!["final".to_owned()])
    );
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let kept: (i64, i64) =
        sqlx::query_as("SELECT not_attributed_us, not_attributed_free_us FROM usage_hour_state")
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(kept, (HOUR, 0));
    Ok(())
}

#[tokio::test]
async fn an_hour_with_the_same_input_still_becomes_final() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - 4 * HOUR;
    f.ran(h, None, true).await?;
    f.read(h + 2 * HOUR).await?;
    f.split(h).await?;
    let [first, _] = sums(&f).await?;
    // As if the hour had been split before it was old enough, and a correction had landed in it since.
    f.sql(&format!(
        "UPDATE usage_hour_state SET state = 'provisional'; UPDATE usage_hours SET state = 'provisional'; \
         UPDATE usage_day_sums SET final_us = 0; \
         INSERT INTO usage_hours (org_id, workspace_id, hour_start, compute_id, compute_name, member_id, \
             compute_size, size_cores, billable, attribution, quantity_us, corrects_hour_start) \
         VALUES ({{org}}, {{ws}}, {0}, {{compute}}, 'etl', {{member}}, 'S', 8, true, 'not_attributed', -7, {0}); \
         UPDATE usage_day_sums SET quantity_us = quantity_us - 7",
        at(Some(h))
    ))
    .await?;
    assert_eq!(f.split(h).await?, Outcome::Same);
    let [kept, full] = sums(&f).await?;
    assert_eq!(kept, full);
    assert!(
        first
            .iter()
            .zip(&kept)
            .all(|(a, b)| a.3 - 7 == b.3 && a.4 - 7 == b.4),
        "{kept:?}"
    );
    assert_eq!(
        f.state(h).await?,
        ("final".to_owned(), vec!["final".to_owned()])
    );
    Ok(())
}

#[tokio::test]
async fn time_that_does_not_cost_has_its_own_rows() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - HOUR;
    f.ran(h, Some(h + 10 * MINUTE), false).await?;
    f.ran(h + 10 * MINUTE, Some(h + 30 * MINUTE), true).await?;
    f.ended(
        "a",
        h + 5 * MINUTE,
        h + 15 * MINUTE,
        600_000_000_000,
        json!({}),
    )
    .await?;
    f.split(h).await?;
    assert_eq!(
        f.rows(h).await?,
        [
            row("not_attributed", None, false, 5 * MINUTE, 0),
            row("not_attributed", None, true, 15 * MINUTE, 0),
            row("query", Some("a"), false, 5 * MINUTE, 0),
            row("query", Some("a"), true, 5 * MINUTE, 0),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_running_query_is_charged_through_what_was_read_and_not_past_a_loss() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - HOUR;
    f.ran(h, None, true).await?;
    f.runs("a", h + 10 * MINUTE).await?;
    f.read(h + 30 * MINUTE).await?;
    f.split(h).await?;
    assert_eq!(
        f.rows(h).await?,
        [
            row("idle", None, true, 10 * MINUTE, 0),
            row("not_attributed", None, true, 30 * MINUTE, 0),
            row("query", Some("a"), true, 20 * MINUTE, 20 * MINUTE),
        ]
    );

    // Segments from minute 22 to 38 are lost, the margin on both sides: `a` may have ended in them.
    f.read(h + 50 * MINUTE).await?;
    f.sql(&format!(
        "INSERT INTO ingest_gaps (org_id, compute_id, member_id, stream, generation, lost_from, lost_to) \
         VALUES ({{org}}, {{compute}}, {{member}}, 'events', 3, {}, {})",
        at(Some(h + 22 * MINUTE)),
        at(Some(h + 38 * MINUTE)),
    ))
    .await?;
    f.split(h).await?;
    assert_eq!(
        f.rows(h).await?,
        [
            row("idle", None, true, 20 * MINUTE, 0),
            row("not_attributed", None, true, 30 * MINUTE, 0),
            row("query", Some("a"), true, 10 * MINUTE, 10 * MINUTE),
        ]
    );

    // A loss without a start and an end: nothing of the member is known but its ended queries.
    f.sql("UPDATE ingest_gaps SET lost_from = NULL, lost_to = NULL")
        .await?;
    f.split(h).await?;
    assert_eq!(
        f.rows(h).await?,
        [row("not_attributed", None, true, HOUR, 0)]
    );
    Ok(())
}

#[tokio::test]
async fn running_queries_share_by_cpu_once_each_has_a_sample() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - HOUR;
    let wall = 1_800_000_000_000;
    f.ran(h, None, true).await?;
    f.runs("a", h).await?;
    f.runs("b", h).await?;
    f.read(h + 2 * HOUR).await?;
    let by_wall = [
        row("query", Some("a"), true, 30 * MINUTE, 30 * MINUTE),
        row("query", Some("b"), true, 30 * MINUTE, 30 * MINUTE),
    ];
    assert_eq!(f.split(h).await?, Outcome::Written);
    assert_eq!(f.rows(h).await?, by_wall);

    // One of them has no sample, or one worker's has no CPU time: the hour stays split by wall time.
    f.sampled(
        "a",
        &[("w1", 1, Some(wall), wall), ("w2", 1, Some(wall / 2), wall)],
    )
    .await?;
    f.split(h).await?;
    assert_eq!(f.rows(h).await?, by_wall);
    f.sampled("b", &[("w1", 1, Some(wall), wall), ("w2", 1, None, wall)])
        .await?;
    f.split(h).await?;
    assert_eq!(f.rows(h).await?, by_wall);

    // Both are known: `a` used 1.5 cores over its two workers, `b` half a core.
    f.sampled(
        "b",
        &[("w1", 1, Some(wall / 2), wall), ("w2", 2, Some(0), wall)],
    )
    .await?;
    assert_eq!(f.split(h).await?, Outcome::Written);
    assert_eq!(
        f.rows(h).await?,
        [
            row("query", Some("a"), true, 45 * MINUTE, 0),
            row("query", Some("b"), true, 15 * MINUTE, 0),
        ]
    );
    assert_eq!(f.split(h).await?, Outcome::Same);

    // A newer sample splits the open hour again; the hour's total never changes.
    f.sampled(
        "b",
        &[
            ("w1", 2, Some(wall / 2 * 3), wall),
            ("w2", 2, Some(0), wall),
        ],
    )
    .await?;
    assert_eq!(f.split(h).await?, Outcome::Written);
    assert_eq!(
        f.rows(h).await?,
        [
            row("query", Some("a"), true, 30 * MINUTE, 0),
            row("query", Some("b"), true, 30 * MINUTE, 0),
        ]
    );

    // A worker of `b` was not kept: its sum is too low to share by, so the hour goes back to wall time.
    f.sql("UPDATE query_live SET progress_partial = true WHERE query_id = 'b'")
        .await?;
    assert_eq!(f.split(h).await?, Outcome::Written);
    assert_eq!(f.rows(h).await?, by_wall);
    Ok(())
}

/// From the member's `Progress` events to the hour's rows.
#[tokio::test]
async fn the_samples_a_member_sends_split_its_open_hour() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - HOUR;
    let wall = 1_800_000_000_000;
    f.ran(h, None, true).await?;
    f.runs("a", h).await?;
    f.runs("b", h).await?;

    // The CPU time of `b` was not counted: by wall time.
    f.sends(1, &[("a", 1, Some(wall / 2 * 3)), ("b", 1, None)])
        .await?;
    f.read(h + 2 * HOUR).await?;
    assert_eq!(f.split(h).await?, Outcome::Written);
    assert_eq!(
        f.rows(h).await?,
        [
            row("query", Some("a"), true, 30 * MINUTE, 30 * MINUTE),
            row("query", Some("b"), true, 30 * MINUTE, 30 * MINUTE),
        ]
    );

    // Its next sample has it: three to one.
    f.sends(3, &[("b", 2, Some(wall / 2))]).await?;
    f.read(h + 2 * HOUR).await?;
    assert_eq!(f.split(h).await?, Outcome::Written);
    assert_eq!(
        f.rows(h).await?,
        [
            row("query", Some("a"), true, 45 * MINUTE, 0),
            row("query", Some("b"), true, 15 * MINUTE, 0),
        ]
    );

    // A sum past the largest number is that number, not an error: the hour is still split in full.
    let max = Some(i64::MAX);
    f.sampled("a", &[("w1", 2, max, wall), ("w2", 1, max, wall)])
        .await?;
    assert_eq!(f.split(h).await?, Outcome::Written);
    let total: i64 = f.rows(h).await?.iter().map(|r| r.3).sum();
    assert_eq!(total, HOUR);
    Ok(())
}

#[tokio::test]
async fn start_up_is_not_idle_also_after_the_member_is_gone() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - HOUR;
    f.ran(h, None, true).await?;
    f.read(h + HOUR).await?;
    f.sql(&format!(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
             backend, spark_version, owner_principal, created_by) \
         VALUES ({{org}}, {{ws}}, {{compute}}, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'S', 'sql', \
             'local', '4.1', gen_random_uuid(), gen_random_uuid()); \
         INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, accepts_new, \
             ready_at) \
         VALUES ({{org}}, {{ws}}, {{member}}, {{compute}}, 'S', 'running', 'start', true, {})",
        at(Some(h + MINUTE)),
    ))
    .await?;
    let expected = [
        row("idle", None, true, 59 * MINUTE, 0),
        row("not_attributed", None, true, MINUTE, 0),
    ];
    f.split(h).await?;
    assert_eq!(f.rows(h).await?, expected);
    f.sql("DELETE FROM computes").await?;
    f.split(h).await?;
    assert_eq!(f.rows(h).await?, expected);
    Ok(())
}

#[tokio::test]
async fn tags_count_by_the_keys_declared_at_the_first_split() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - HOUR;
    f.ran(h, None, true).await?;
    f.ended(
        "a",
        h,
        h + MINUTE,
        1,
        json!({"project=apollo": "", "color=red": "", "n": 1}),
    )
    .await?;
    f.sql(
        "INSERT INTO org_settings (org_id, key, value) \
         VALUES ({org}, 'cost_tags', '[{\"key\": \"project\", \"description\": \"\"}]')",
    )
    .await?;
    f.split(h).await?;
    // The list changes, and so does the compute's hour: the keys of the first split still decide.
    f.sql("UPDATE org_settings SET value = '[{\"key\": \"color\", \"description\": \"\"}]'")
        .await?;
    f.sql("UPDATE usage_hour_state SET cost_tags = '{\"project\": \"etl\"}'")
        .await?;
    f.read(h + HOUR).await?;
    assert_eq!(f.split(h).await?, Outcome::Written);
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let tags: Vec<(String, Value)> =
        sqlx::query_as("SELECT attribution, cost_tags FROM usage_hours ORDER BY 1")
            .fetch_all(&mut *tx)
            .await?;
    assert_eq!(
        tags,
        [
            ("idle".to_owned(), json!({"project": "etl"})),
            ("query".to_owned(), json!({"project": "apollo"})),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_job_takes_every_hour_that_is_not_final_and_adds_up() -> TestResult {
    let f = Fixture::new().await?;
    // From the middle of an hour 11 days ago, and still running, without a reader.
    f.ran(f.hour - 11 * 24 * HOUR + 30 * MINUTE, None, true)
        .await?;
    let hours = f.all_due().await?;
    // 9 days back, the hour that is cut by that edge and the present one.
    assert_eq!(hours.len(), 9 * 24 + 1);
    assert_eq!(hours.last(), Some(&f.hour));
    assert!(
        hours
            .windows(2)
            .all(|w| matches!(w, [a, b] if b - a == HOUR))
    );

    f.run_job().await?;
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let whole: (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE quantity_us = 3600000000) FROM usage_hours \
         WHERE hour_start < timestamptz 'epoch' + $1 * interval '1 microsecond'",
    )
    .bind(f.hour)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(whole, (9 * 24, 9 * 24));
    tx.rollback().await?;

    // The hours that are final are left out; the present one goes on growing.
    assert_eq!(f.all_due().await?.first(), Some(&(f.hour - 48 * HOUR)));
    let before = f.rows(f.hour).await?;
    f.run_job().await?;
    let after = f.rows(f.hour).await?;
    let micros = |rows: &Rows| rows.iter().map(|r| r.3).sum::<i64>();
    assert!(micros(&before) < micros(&after), "{before:?} {after:?}");
    Ok(())
}

#[tokio::test]
async fn one_hour_that_fails_holds_no_other_up() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - 3 * HOUR;
    f.ran(h, Some(h + 3 * HOUR), true).await?;
    f.sql(&format!(
        "ALTER TABLE usage_hours ADD CHECK (hour_start <> {})",
        at(Some(h))
    ))
    .await?;
    let failed = f.run_job().await;
    assert!(failed.is_err(), "the run says that an hour failed");
    assert_eq!(f.rows(h).await?, []);
    assert_eq!(f.rows(h + HOUR).await?.len(), 1);
    assert_eq!(f.rows(h + 2 * HOUR).await?.len(), 1);
    // The next run starts from the front again.
    f.sql("ALTER TABLE usage_hours DROP CONSTRAINT usage_hours_hour_start_check")
        .await?;
    f.run_job().await?;
    assert_eq!(f.rows(h).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_hour_whose_interval_moved_away_has_no_rows() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - HOUR;
    f.ran(h - HOUR, None, true).await?;
    f.split(h).await?;
    assert_eq!(f.rows(h).await?.len(), 1);
    // The member is found to have stopped before the hour.
    f.sql(&format!(
        "UPDATE compute_intervals SET stopped_at = {}",
        at(Some(h - MINUTE))
    ))
    .await?;
    f.split(h).await?;
    assert_eq!(f.rows(h).await?, []);
    Ok(())
}

/// The day sums of the fixture's workspace, and the same worked out from all its hours.
async fn sums(f: &Fixture) -> Result<[Vec<(String, String, i32, i64, i64)>; 2], Box<dyn Error>> {
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let kept = sqlx::query_as(
        "SELECT dimension, value, size_cores, quantity_us, final_us FROM usage_day_sums \
         WHERE quantity_us <> 0 OR final_us <> 0 ORDER BY day, 1, 2, 3",
    )
    .fetch_all(&mut *tx)
    .await?;
    let full = sqlx::query_as(
        "SELECT d.dimension, d.value, coalesce(u.size_cores, 0), sum(u.quantity_us)::bigint, \
                coalesce(sum(u.quantity_us) FILTER (WHERE u.state = 'final'), 0)::bigint \
         FROM usage_hours u CROSS JOIN LATERAL ( \
             SELECT 'workspace' AS dimension, '' AS value UNION ALL SELECT 'compute', u.compute_id \
             UNION ALL SELECT 'team', u.owner_team_id::text UNION ALL SELECT 'job', u.job_id \
             UNION ALL SELECT 'tag:' || key, value FROM jsonb_each_text(u.cost_tags)) d \
         WHERE u.billable AND d.value IS NOT NULL \
         GROUP BY (u.hour_start AT TIME ZONE 'UTC')::date, 1, 2, 3 HAVING sum(u.quantity_us) <> 0 \
         ORDER BY (u.hour_start AT TIME ZONE 'UTC')::date, 1, 2, 3",
    )
    .fetch_all(&mut *tx)
    .await?;
    Ok([kept, full])
}

#[tokio::test]
async fn the_day_sums_are_the_sum_of_the_hours_after_every_change() -> TestResult {
    let f = Fixture::new().await?;
    let (old, new) = (f.hour - 4 * HOUR, f.hour - HOUR);
    f.sql(
        "INSERT INTO org_settings (org_id, key, value) \
         VALUES ({org}, 'cost_tags', '[{\"key\": \"project\", \"description\": \"\"}]')",
    )
    .await?;
    f.ran(old, Some(old + 10 * MINUTE), false).await?;
    f.ran(old + 10 * MINUTE, None, true).await?;
    f.ended(
        "a",
        old,
        old + 20 * MINUTE,
        600_000_000_000,
        json!({"project=apollo": ""}),
    )
    .await?;
    f.runs("b", new).await?;
    f.read(new + 20 * MINUTE).await?;
    for hour in [old, new] {
        f.split(hour).await?;
    }
    // `a` in the time that costs, of an hour that is final; `b` is provisional and names no job.
    let [kept, full] = sums(&f).await?;
    assert_eq!(kept, full);
    let job = (
        "job".to_owned(),
        "job-1".to_owned(),
        8,
        10 * MINUTE,
        10 * MINUTE,
    );
    assert!(kept.contains(&job), "{kept:?}");
    let tag = (
        "tag:project".to_owned(),
        "apollo".to_owned(),
        8,
        10 * MINUTE,
        10 * MINUTE,
    );
    assert!(kept.contains(&tag), "{kept:?}");
    let workspace = |rows: &[(String, String, i32, i64, i64)]| {
        let rows = rows.iter().filter(|r| r.0 == "workspace");
        rows.fold((0, 0), |sum, r| (sum.0 + r.3, sum.1 + r.4))
    };
    assert_eq!(workspace(&kept), (110 * MINUTE, 50 * MINUTE));

    // A correction lands in the provisional hour; its writer adds it to the day. The split leaves the row alone.
    f.sql(&format!(
        "INSERT INTO usage_hours (org_id, workspace_id, hour_start, compute_id, compute_name, member_id, \
             compute_size, size_cores, billable, attribution, session_id, query_id, job_id, quantity_us, \
             corrects_hour_start) \
         VALUES ({{org}}, {{ws}}, {0}, {{compute}}, 'etl', {{member}}, 'S', 8, true, 'late_correction', 's', 'z', \
                 'job-2', 7, {1}), \
                ({{org}}, {{ws}}, {0}, {{compute}}, 'etl', {{member}}, 'S', 8, true, 'not_attributed', NULL, NULL, \
                 NULL, -7, {1}); \
         INSERT INTO usage_day_sums (org_id, workspace_id, dimension, value, day, compute_size, size_cores, \
             quantity_us, final_us) \
         VALUES ({{org}}, {{ws}}, 'job', 'job-2', (({0}) AT TIME ZONE 'UTC')::date, 'S', 8, 7, 0)",
        at(Some(new)),
        at(Some(old)),
    ))
    .await?;
    // `b` ends, so its job and tag are known, and the rest of the hour is read: the hour's parts move.
    f.ended(
        "b",
        new,
        new + 30 * MINUTE,
        1_800_000_000_000,
        json!({"project=gemini": ""}),
    )
    .await?;
    f.sql("DELETE FROM query_live").await?;
    f.read(new + HOUR).await?;
    assert_eq!(f.split(new).await?, Outcome::Written);
    let [kept, full] = sums(&f).await?;
    assert_eq!(kept, full);
    assert_eq!(workspace(&kept), (110 * MINUTE, 50 * MINUTE));

    Ok(())
}

#[tokio::test]
async fn a_size_that_is_in_no_list_counts_with_no_cores() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - HOUR;
    f.ran(h, Some(h + HOUR), true).await?;
    f.sql("UPDATE compute_intervals SET size = 'old'").await?;
    f.split(h).await?;
    let [kept, _] = sums(&f).await?;
    let compute = f.compute.to_string();
    assert_eq!(
        kept,
        [
            ("compute".to_owned(), compute, 0, HOUR, 0),
            ("workspace".to_owned(), String::new(), 0, HOUR, 0),
        ]
    );
    Ok(())
}

/// The place of the hour at `hour` in `cost_tag_values`.
fn place(f: &Fixture, hour: i64) -> Place {
    Place {
        org: f.org,
        workspace: f.ws,
        at: hour,
    }
}

/// Declares `project`, and lets clients have brought `count` of its values in the month of `hour`.
async fn brought(f: &Fixture, hour: i64, count: i64) -> TestResult {
    f.sql(&format!(
        "INSERT INTO org_settings (org_id, key, value) \
         VALUES ({{org}}, 'cost_tags', '[{{\"key\": \"project\", \"description\": \"\"}}]'); \
         INSERT INTO cost_tag_values (org_id, workspace_id, month, key, value, source, counted) \
         SELECT {{org}}, {{ws}}, date_trunc('month', ({}) AT TIME ZONE 'UTC')::date, 'project', 'v' || n, \
                'client', true FROM generate_series(1, {count}) n",
        at(Some(hour)),
    ))
    .await
}

/// The `project` of each row, by query; of what is no query's it is the compute's.
async fn projects(f: &Fixture) -> Result<Vec<(Option<String>, Option<String>)>, Box<dyn Error>> {
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    Ok(
        sqlx::query_as("SELECT query_id, cost_tags ->> 'project' FROM usage_hours ORDER BY 1")
            .fetch_all(&mut *tx)
            .await?,
    )
}

fn project(query: Option<&str>, value: Option<&str>) -> (Option<String>, Option<String>) {
    (query.map(str::to_owned), value.map(str::to_owned))
}

#[tokio::test]
async fn a_clients_value_without_a_place_is_other_until_an_object_has_it() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - HOUR;
    brought(&f, h, MAX_CLIENT_VALUES - 1).await?;
    f.ran(h, Some(h + HOUR), true).await?;
    f.read(h + HOUR).await?;
    for (n, value) in ["zeus", "apollo", "v7"].into_iter().enumerate() {
        let from = h + i64::try_from(n)? * 10 * MINUTE;
        let mut tags = serde_json::Map::new();
        tags.insert(format!("project={value}"), json!(""));
        f.ended(value, from, from + 10 * MINUTE, 1, tags.into())
            .await?;
    }
    // One place is left: the first in byte order has it. A value that was brought before needs none.
    let other = [
        project(Some("apollo"), Some("apollo")),
        project(Some("v7"), Some("v7")),
        project(Some("zeus"), Some("")),
        project(None, None),
    ];
    assert_eq!(f.split(h).await?, Outcome::Written);
    assert_eq!(projects(&f).await?, other);
    assert_eq!(f.split(h).await?, Outcome::Same);
    // Split again, the same have their names.
    f.ended("late", h + 50 * MINUTE, h + 51 * MINUTE, 1, json!({}))
        .await?;
    assert_eq!(f.split(h).await?, Outcome::Written);
    f.sql("DELETE FROM query_history WHERE query_id = 'late'")
        .await?;
    assert_eq!(f.split(h).await?, Outcome::Written);
    assert_eq!(projects(&f).await?, other);
    let [kept, full] = sums(&f).await?;
    assert_eq!(kept, full);
    assert!(
        kept.iter().any(|r| r.0 == "tag:project" && r.1.is_empty()),
        "{kept:?}"
    );

    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let object = BTreeMap::from([("project".to_owned(), "zeus".to_owned())]);
    admit(&mut tx, place(&f, h), &object, &BTreeSet::new()).await?;
    tx.commit().await?;
    assert_eq!(f.split(h).await?, Outcome::Written);
    assert_eq!(
        projects(&f).await?,
        [
            project(Some("apollo"), Some("apollo")),
            project(Some("v7"), Some("v7")),
            project(Some("zeus"), Some("zeus")),
            project(None, None),
        ]
    );
    let [kept, full] = sums(&f).await?;
    assert_eq!(kept, full);
    assert_eq!(f.split(h).await?, Outcome::Same);
    Ok(())
}

#[tokio::test]
async fn a_computes_value_needs_no_place_and_a_clients_keeps_its_own() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour - HOUR;
    brought(&f, h, MAX_CLIENT_VALUES).await?;
    f.ran(h, Some(h + HOUR), true).await?;
    f.read(h + HOUR).await?;
    f.split(h).await?;
    for (id, value) in [("a", "etl"), ("b", "v1")] {
        // The compute's value is new, then one that a client brought.
        f.sql(&format!(
            "UPDATE usage_hour_state SET cost_tags = '{{\"project\": \"{value}\"}}'"
        ))
        .await?;
        f.sql("DELETE FROM query_history").await?;
        f.ended(id, h, h + MINUTE, 1, json!({"project=new": ""}))
            .await?;
        assert_eq!(f.split(h).await?, Outcome::Written);
        assert_eq!(
            projects(&f).await?,
            [project(Some(id), Some("")), project(None, Some(value))]
        );
    }
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let objects: Vec<(String, bool)> = sqlx::query_as(
        "SELECT value, counted FROM cost_tag_values WHERE source = 'object' ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(
        objects,
        [("etl".to_owned(), false), ("v1".to_owned(), true)]
    );
    Ok(())
}

#[tokio::test]
async fn two_at_once_never_both_take_the_last_place_and_each_month_has_its_own() -> TestResult {
    let f = Fixture::new().await?;
    let h = f.hour;
    brought(&f, h, MAX_CLIENT_VALUES - 1).await?;
    let pair = |value: &str| BTreeSet::from([("project".to_owned(), value.to_owned())]);
    let none = BTreeMap::new();
    let mut first = f.db.store.workspace(f.org, f.ws).await?;
    let a = pair("a");
    assert_eq!(admit(&mut first, place(&f, h), &none, &a).await?, a);
    // The second waits for the first, then finds no place.
    let store = f.db.store.clone();
    let (org, ws, there) = (f.org, f.ws, place(&f, h));
    let second = tokio::spawn(async move {
        let mut tx = store.workspace(org, ws).await?;
        let b = BTreeSet::from([("project".to_owned(), "b".to_owned())]);
        let named = admit(&mut tx, there, &BTreeMap::new(), &b).await?;
        tx.commit().await?;
        Ok::<_, krishiv_platform_store::StoreError>(named)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!second.is_finished());
    first.commit().await?;
    assert_eq!(second.await??, BTreeSet::new());

    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let b = pair("b");
    let later = place(&f, h + 32 * 24 * HOUR);
    assert_eq!(admit(&mut tx, later, &none, &b).await?, b);
    Ok(())
}

/// Whole minutes of an hour's corrections as `(attribution, query, billable, minutes, cores, hour they correct)`.
type Corrections = Vec<(String, Option<String>, bool, i64, i32, i64)>;

async fn corrections(f: &Fixture) -> Result<Corrections, Box<dyn Error>> {
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    Ok(sqlx::query_as(
        "SELECT attribution, query_id, billable, quantity_us / 60000000, size_cores, \
                (extract(epoch FROM corrects_hour_start) * 1000000)::bigint \
         FROM usage_hours WHERE corrects_hour_start IS NOT NULL ORDER BY corrects_hour_start, 3 DESC, 1, 2",
    )
    .fetch_all(&mut *tx)
    .await?)
}

/// The two rows of one pair, as [`corrections`] answers them.
fn pair(query: &str, billable: bool, minutes: i64, corrects: i64) -> Corrections {
    vec![
        (
            "late_correction".to_owned(),
            Some(query.to_owned()),
            billable,
            minutes,
            8,
            corrects,
        ),
        (
            "not_attributed".to_owned(),
            None,
            billable,
            -minutes,
            8,
            corrects,
        ),
    ]
}

/// Works off every waiting record once and answers what became of each.
async fn pay(f: &Fixture) -> Result<Vec<Paid>, Box<dyn Error>> {
    let job = UsageLate::new(f.db.store.clone(), Arc::default());
    let mut tx = f.db.store.cross_organization().await?;
    let records = waiting(&mut tx, 0, 100).await?;
    tx.commit().await?;
    let mut paid = Vec::new();
    for record in records {
        paid.push(job.pay(record).await?);
    }
    Ok(paid)
}

fn paid(minutes: i64) -> Paid {
    Paid {
        micros: minutes * MINUTE,
        ..Paid::default()
    }
}

/// An hour that was final with nothing read of it, 50 hours ago, and the hour that runs now.
async fn lost_hour(f: &Fixture) -> Result<i64, Box<dyn Error>> {
    let old = f.hour - 50 * HOUR;
    f.ran(old, Some(old + HOUR), true).await?;
    f.ran(f.hour - HOUR, None, true).await?;
    f.split(old).await?;
    f.split(f.hour - HOUR).await?;
    assert_eq!(f.state(old).await?.0, "final");
    assert_eq!(f.state(f.hour - HOUR).await?.0, "provisional");
    Ok(old)
}

#[tokio::test]
async fn late_records_take_the_time_that_was_there_once() -> TestResult {
    let f = Fixture::new().await?;
    let old = lost_hour(&f).await?;
    let before = f.rows(old).await?;
    // Side by side from minute 10 to 30: the second gets only what the first did not have.
    f.ended("a", old + 10 * MINUTE, old + 30 * MINUTE, 1, json!({}))
        .await?;
    f.ended("b", old + 20 * MINUTE, old + 45 * MINUTE, 1, json!({}))
        .await?;
    f.ended("c", old + 12 * MINUTE, old + 40 * MINUTE, 1, json!({}))
        .await?;
    assert_eq!(pay(&f).await?, [paid(20), paid(15), paid(0)]);
    let mut expected = [pair("a", true, 20, old), pair("b", true, 15, old)].concat();
    expected.sort_by(|x, y| (&x.0, &x.1, x.3).cmp(&(&y.0, &y.1, y.3)));
    let mut found = corrections(&f).await?;
    found.sort_by(|x, y| (&x.0, &x.1, x.3).cmp(&(&y.0, &y.1, y.3)));
    assert_eq!(found, expected);
    // The final hour did not move, the records are gone, and the day sums follow.
    assert_eq!(f.rows(old).await?, before);
    assert_eq!(pay(&f).await?, []);
    let [kept, full] = sums(&f).await?;
    assert_eq!(kept, full);
    let job = ("job".to_owned(), "job-1".to_owned(), 8, 35 * MINUTE, 0);
    assert!(kept.contains(&job), "{kept:?}");
    // A split of the hour they landed in keeps them.
    f.read(f.hour).await?;
    assert_eq!(f.split(f.hour - HOUR).await?, Outcome::Written);
    assert_eq!(corrections(&f).await?.len(), 4);
    let [kept, full] = sums(&f).await?;
    assert_eq!(kept, full);
    Ok(())
}

#[tokio::test]
async fn a_record_that_is_worked_off_twice_is_paid_once() -> TestResult {
    let f = Fixture::new().await?;
    let old = lost_hour(&f).await?;
    for _ in 0..2 {
        // The second time as if the job had stopped before it deleted the record.
        f.sql("DELETE FROM query_history").await?;
        f.ended("a", old - MINUTE, old + 30 * MINUTE, 1, json!({}))
            .await?;
        pay(&f).await?;
    }
    assert_eq!(corrections(&f).await?, pair("a", true, 30, old));
    Ok(())
}

/// A record of no member has no hour that could be charged; it holds up no other record.
#[tokio::test]
async fn a_late_record_without_a_member_is_paid_nothing() -> TestResult {
    let f = Fixture::new().await?;
    let old = lost_hour(&f).await?;
    f.ended("a", old, old + 30 * MINUTE, 1, json!({})).await?;
    f.sql("UPDATE query_history SET member_id = NULL").await?;
    f.ended("b", old, old + 20 * MINUTE, 1, json!({})).await?;
    pay(&f).await?;
    assert_eq!(corrections(&f).await?, pair("b", true, 20, old));
    Ok(())
}

#[tokio::test]
async fn a_record_that_an_hours_split_had_is_not_late() -> TestResult {
    let f = Fixture::new().await?;
    let old = f.hour - 50 * HOUR;
    // Read through minute 40: `a` ended in time, `b` was charged as a running query, the rest is not attributed.
    f.ran(old, Some(old + 2 * HOUR), true).await?;
    f.ran(f.hour - HOUR, None, true).await?;
    f.read(old + 40 * MINUTE).await?;
    f.ended("a", old, old + 10 * MINUTE, 1, json!({})).await?;
    f.runs("b", old + 5 * MINUTE).await?;
    f.split(old).await?;
    f.split(f.hour - HOUR).await?;
    assert_eq!(f.state(old).await?.0, "final");
    assert_eq!(pay(&f).await?, [paid(0)]);
    // Its end record brings the part after what was read. The next hour had no split yet and takes it by itself.
    f.ended("b", old + 5 * MINUTE, old + 70 * MINUTE, 1, json!({}))
        .await?;
    assert_eq!(pay(&f).await?, [paid(20)]);
    assert_eq!(corrections(&f).await?, pair("b", true, 20, old));
    f.split(old + HOUR).await?;
    let next = f.rows(old + HOUR).await?;
    assert!(
        next.contains(&row("query", Some("b"), true, 10 * MINUTE, 10 * MINUTE)),
        "{next:?}"
    );
    Ok(())
}

#[tokio::test]
async fn an_hour_that_did_not_change_still_knows_what_it_charged() -> TestResult {
    let f = Fixture::new().await?;
    let old = f.hour - 50 * HOUR;
    f.ran(old, Some(old + HOUR), true).await?;
    f.ran(f.hour - HOUR, None, true).await?;
    f.ended("a", old, old + 10 * MINUTE, 1, json!({})).await?;
    f.split(old).await?;
    // As the split before the hour's end of grace left it: provisional, with the same input.
    f.sql("UPDATE usage_hour_state SET state = 'provisional', covered = NULL")
        .await?;
    f.sql("UPDATE usage_hours SET state = 'provisional'; DELETE FROM usage_day_sums")
        .await?;
    f.split(old).await?;
    f.split(f.hour - HOUR).await?;
    assert_eq!(
        f.state(old).await?,
        ("final".to_owned(), vec!["final".to_owned()])
    );
    f.ended("late", old + 5 * MINUTE, old + 25 * MINUTE, 1, json!({}))
        .await?;
    assert_eq!(pay(&f).await?, [paid(0), paid(15)]);
    Ok(())
}

#[tokio::test]
async fn a_late_record_is_paid_per_flag_and_in_each_final_hour() -> TestResult {
    let f = Fixture::new().await?;
    let old = f.hour - 50 * HOUR;
    f.ran(old, Some(old + 50 * MINUTE), true).await?;
    f.ran(old + 50 * MINUTE, Some(old + 2 * HOUR), false)
        .await?;
    f.ran(f.hour - HOUR, None, true).await?;
    for hour in [old, old + HOUR, f.hour - HOUR] {
        f.split(hour).await?;
    }
    f.ended("a", old + 40 * MINUTE, old + 90 * MINUTE, 1, json!({}))
        .await?;
    assert_eq!(pay(&f).await?, [paid(50)]);
    let expected = [
        pair("a", true, 10, old),
        pair("a", false, 10, old),
        pair("a", false, 30, old + HOUR),
    ];
    assert_eq!(corrections(&f).await?, expected.concat());
    let [kept, full] = sums(&f).await?;
    assert_eq!(kept, full);
    Ok(())
}

#[tokio::test]
async fn without_an_open_hour_a_record_waits_for_one() -> TestResult {
    let f = Fixture::new().await?;
    let old = f.hour - 50 * HOUR;
    f.ran(old, Some(old + HOUR), true).await?;
    f.split(old).await?;
    f.ended("a", old, old + 30 * MINUTE, 1, json!({})).await?;
    let waits = Paid {
        waits: true,
        ..Paid::default()
    };
    assert_eq!(pay(&f).await?, [waits]);
    assert_eq!(corrections(&f).await?, []);
    // Another compute of the workspace starts: the pair lands there, with the size of the hour it corrects.
    let other = Uuid::new_v4();
    f.sql(&format!(
        "INSERT INTO compute_intervals (org_id, workspace_id, id, compute_id, compute_name, member_id, size, \
             started_at, billable, bill_reason) \
         VALUES ({{org}}, {{ws}}, gen_random_uuid(), '{other}', 'ad hoc', {{member}}, 'XL', {}, true, 'normal')",
        at(Some(f.hour - HOUR)),
    ))
    .await?;
    let landing = Due {
        compute: other,
        ..f.due(f.hour - HOUR)
    };
    f.job.split_hour(&landing).await?;
    assert_eq!(pay(&f).await?, [paid(30)]);
    assert_eq!(corrections(&f).await?, pair("a", true, 30, old));
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let place: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT DISTINCT compute_id, compute_name, compute_size FROM usage_hours WHERE corrects_hour_start IS NOT NULL",
    )
    .fetch_all(&mut *tx)
    .await?;
    let expected = (other.to_string(), "ad hoc".to_owned(), "S".to_owned());
    assert_eq!(place, [expected]);
    // The pair also names the compute of the hour it corrects.
    let corrected: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT corrects_compute_id FROM usage_hours WHERE corrects_hour_start IS NOT NULL",
    )
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(corrected, [f.due(old).compute.to_string()]);
    Ok(())
}

#[tokio::test]
async fn a_late_records_tags_are_those_of_its_hour_and_count_in_the_month_it_lands_in() -> TestResult
{
    let f = Fixture::new().await?;
    f.sql(
        "INSERT INTO org_settings (org_id, key, value) \
         VALUES ({org}, 'cost_tags', '[{\"key\": \"project\", \"description\": \"\"}]')",
    )
    .await?;
    let old = lost_hour(&f).await?;
    f.sql("DELETE FROM org_settings").await?;
    brought(&f, f.hour - HOUR, MAX_CLIENT_VALUES - 1).await?;
    // The key is declared no more; the hour keeps the ones of its first split.
    f.sql("DELETE FROM org_settings").await?;
    f.ended("a", old, old + MINUTE, 1, json!({"project=apollo": ""}))
        .await?;
    f.ended(
        "b",
        old + MINUTE,
        old + 2 * MINUTE,
        1,
        json!({"project=gemini": ""}),
    )
    .await?;
    assert_eq!(pay(&f).await?, [paid(1), paid(1)]);
    let mut tx = f.db.store.workspace(f.org, f.ws).await?;
    let tags: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT query_id, cost_tags ->> 'project' FROM usage_hours WHERE attribution = 'late_correction' ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await?;
    let expected = [("a", "apollo"), ("b", "")];
    assert_eq!(
        tags,
        expected.map(|(q, v)| (q.to_owned(), Some(v.to_owned())))
    );
    Ok(())
}

#[tokio::test]
async fn only_queries_that_began_hours_ago_are_looked_at_and_the_job_takes_them_all() -> TestResult
{
    let f = Fixture::new().await?;
    let old = lost_hour(&f).await?;
    let now = Timestamp::now().as_microsecond();
    f.ended("new", now - 90 * MINUTE, now, 1, json!({})).await?;
    f.ended("a", old, old + MINUTE, 1, json!({})).await?;
    // Older than any hour that is kept: nothing is paid for that part.
    f.ended("ancient", old - 300 * HOUR, old + 2 * MINUTE, 1, json!({}))
        .await?;
    // All of it is: no hour of it is kept. A new database has no partition for that day.
    f.sql(&format!(
        "DO $$ DECLARE d date := (({}) AT TIME ZONE 'UTC')::date; BEGIN \
         EXECUTE format('CREATE TABLE IF NOT EXISTS query_history_p%s PARTITION OF query_history \
             FOR VALUES FROM (%L) TO (%L)', to_char(d, 'YYYYMMDD'), \
             d::timestamp AT TIME ZONE 'UTC', (d + 1)::timestamp AT TIME ZONE 'UTC'); END $$",
        at(Some(old - 170 * HOUR)),
    ))
    .await?;
    f.ended("expired", old - 171 * HOUR, old - 170 * HOUR, 1, json!({}))
        .await?;
    // Replaced since: its new row has a record of its own.
    f.ended("gone", old, old + 5 * MINUTE, 1, json!({})).await?;
    f.sql("DELETE FROM query_history WHERE query_id = 'gone'")
        .await?;
    // An earlier run paid it in one hour and it had to wait for another, which owes it nothing by now.
    f.ended("again", old, old + MINUTE, 1, json!({})).await?;
    f.sql("UPDATE usage_late_records SET corrected = true WHERE query_id = 'again'")
        .await?;
    let mut tx = f.db.store.cross_organization().await?;
    let records = waiting(&mut tx, 0, 100).await?;
    tx.commit().await?;
    assert_eq!(records.len(), 5);
    let counters = Arc::new(RecordsCounters::default());
    let job = UsageLate::new(f.db.store.clone(), counters.clone());
    let ancient = job.pay(records[1]).await?;
    assert!(
        !ancient.too_late && ancient.micros == 2 * MINUTE,
        "{ancient:?}"
    );
    loop {
        let mut tx = f.db.store.cross_organization().await?;
        let step = job.run(&mut tx, Timestamp::now()).await?;
        tx.commit().await?;
        if step == Step::Done {
            break;
        }
    }
    assert_eq!(corrections(&f).await?, pair("ancient", true, 2, old));
    assert_eq!(pay(&f).await?, []);
    // "a" came second to time that was paid already, "gone" has no row: neither is counted. "again" is, with "ancient".
    let counts = counters.snapshot();
    assert_eq!((counts.late_corrected, counts.late_expired), (2, 1));
    Ok(())
}

#[tokio::test]
async fn old_usage_goes_in_batches_and_the_rest_stays() -> TestResult {
    let f = Fixture::new().await?;
    // Two workspaces, so that the job goes on after the first.
    let other = Uuid::new_v4();
    f.sql(&format!(
        "INSERT INTO endpoint_labels (region, label) VALUES ('local', 'p'); \
         INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ({{org}}, '{other}', 'x', 'x', 'p', 'local')",
    ))
    .await?;
    // Hours are whole; the state's limit is 48 hours, 7 days and the grace of an hour after the hour's end.
    let state_hours = [1, 216, 217, 219, 220, 221, 222];
    for ws in [f.ws, other] {
        for ago in state_hours {
            f.sql(&format!(
                "INSERT INTO usage_hour_state (org_id, workspace_id, compute_id, member_id, hour_start, declared_keys) \
                 VALUES ({{org}}, '{ws}', 'c', 'm', {}, '{{}}')",
                at(Some(f.hour - ago * HOUR)),
            ))
            .await?;
        }
        f.sql(&format!(
            "INSERT INTO usage_hours (org_id, workspace_id, hour_start, compute_id, compute_name, member_id, \
                 compute_size, billable, attribution, quantity_us) \
             SELECT {{org}}, '{ws}', now() - d * interval '1 day', 'c', 'c', 'm', 'S', true, 'idle', d \
             FROM unnest(ARRAY[1, 34, 36, 37, 38, 39, 40]) d; \
             INSERT INTO usage_day_sums (org_id, workspace_id, dimension, value, day, compute_size, size_cores, \
                 quantity_us, final_us) \
             SELECT {{org}}, '{ws}', 'workspace', '', \
                 ((now() AT TIME ZONE 'UTC')::date - interval '13 months')::date + d, 'S', 8, d, d \
             FROM unnest(ARRAY[-2, -1, 0, 1]) d; \
             INSERT INTO cost_tag_values (org_id, workspace_id, month, key, value, source, counted) \
             SELECT {{org}}, '{ws}', (date_trunc('month', now() AT TIME ZONE 'UTC') - m * interval '1 month')::date, \
                 'project', 'v' || m, 'client', true FROM unnest(ARRAY[0, 1, 3, 4]) m",
        ))
        .await?;
    }
    let job = UsageExpire::with_batch(2);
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
    assert!(
        steps > 3,
        "{steps} steps for 5 rows of two workspaces in batches of 2"
    );
    for ws in [f.ws, other] {
        let mut tx = f.db.store.workspace(f.org, ws).await?;
        let states: Vec<i64> = sqlx::query_scalar(
            "SELECT ($1 - (extract(epoch FROM hour_start) * 1000000)::bigint) / 3600000000 FROM usage_hour_state \
             ORDER BY 1",
        )
        .bind(f.hour)
        .fetch_all(&mut *tx)
        .await?;
        assert_eq!(states, [1, 216, 217]);
        let hours: Vec<i64> = sqlx::query_scalar("SELECT quantity_us FROM usage_hours ORDER BY 1")
            .fetch_all(&mut *tx)
            .await?;
        assert_eq!(hours, [1, 34]);
        let days: Vec<i64> =
            sqlx::query_scalar("SELECT quantity_us FROM usage_day_sums ORDER BY 1")
                .fetch_all(&mut *tx)
                .await?;
        assert_eq!(days, [0, 1]);
        let values: Vec<String> =
            sqlx::query_scalar("SELECT value FROM cost_tag_values ORDER BY 1")
                .fetch_all(&mut *tx)
                .await?;
        assert_eq!(values, ["v0", "v1"]);
    }
    Ok(())
}
