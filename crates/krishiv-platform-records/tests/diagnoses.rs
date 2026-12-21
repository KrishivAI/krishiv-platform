// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The housekeeping task `records.diagnoses` on a real Postgres (OP-1 piece 6, slice 2;
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`): a due failed end gets one stored diagnosis with its facts (the member's
//! memory at the time, the compute's events around the end) and counts once; a row not yet due waits; the engine's
//! `Finished` over the platform's failure leaves no diagnosis; a history row that is gone leaves neither a
//! diagnosis nor a due row; two workers on one due row leave one diagnosis; a database error on one query rolls
//! back that query only, which gets one more `tries`; workspaces whose rows keep failing go behind a fresh one.

use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};

use jiff::Timestamp;
use krishiv_platform_records::diagnoses::{Diagnoses, DiagnosesFailure, NAME};
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_store::records::counters::RecordsCounters;
use krishiv_platform_testkit::TestDb;
use serde_json::Value;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// 16 GiB, the memory the test's size `S` answers.
const MEMORY_S: i64 = 16 << 30;

struct Fixture {
    db: TestDb,
    admin: PgConnection,
    /// `(org, workspace)` of the two workspaces.
    a: (Uuid, Uuid),
    b: (Uuid, Uuid),
    compute: Uuid,
    member: Uuid,
    counters: Arc<RecordsCounters>,
    failures: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let a = (Uuid::new_v4(), Uuid::new_v4());
        let b = (Uuid::new_v4(), Uuid::new_v4());
        for ((org, ws), label) in [(a, "da"), (b, "db")] {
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
        let admin = db.connect_admin().await?;
        Ok(Self {
            db,
            admin,
            a,
            b,
            compute: Uuid::new_v4(),
            member: Uuid::new_v4(),
            counters: Arc::new(RecordsCounters::default()),
            failures: Arc::new(Mutex::new(Vec::new())),
        })
    }

    fn task(&self) -> Diagnoses {
        let failures = Arc::clone(&self.failures);
        Diagnoses::new(
            self.db.store.clone(),
            Arc::new(|size: &str| (size == "S").then_some(MEMORY_S)),
            Arc::clone(&self.counters),
            Arc::new(move |f: &DiagnosesFailure<'_>| {
                let line = match f {
                    DiagnosesFailure::RuleFailed { rule } => format!("rule {rule}"),
                    DiagnosesFailure::Query { error, .. } => format!("query {error}"),
                    DiagnosesFailure::Workspace { error, .. } => format!("workspace {error}"),
                };
                failures
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(line);
            }),
        )
    }

    /// One step of the task in a cross-organization transaction, as the loop runs it.
    async fn step(&self) -> Result<Step, Box<dyn Error>> {
        let task = self.task();
        assert_eq!(task.name(), NAME);
        let mut tx = self.db.store.cross_organization().await?;
        let step = task.run(&mut tx, Timestamp::now()).await?;
        tx.commit().await?;
        Ok(step)
    }

    fn failures(&self) -> Vec<String> {
        self.failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// A history row of query `query` in `holder`, ended `ago` (an interval) before now, with the given state,
    /// error class and peak memory, run on the fixture's compute and member.
    async fn history(
        &mut self,
        (org, ws): (Uuid, Uuid),
        query: &str,
        ago: &str,
        state: &str,
        error_class: Option<&str>,
        ended_by: &str,
    ) -> TestResult {
        sqlx::query(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
             state, error_class, statement_class, peak_memory_bytes, spill_bytes, seq, ended_by) \
             VALUES ($1, $2, $3, 's', $4, date_trunc('second', now()) - $5::interval, $6, $7, $8, 'READ', $9, 0, \
             CASE WHEN $10 = 'engine' THEN 1 END, $10)",
        )
        .bind(org)
        .bind(ws)
        .bind(self.compute.to_string())
        .bind(query)
        .bind(ago)
        .bind(self.member.to_string())
        .bind(state)
        .bind(error_class)
        .bind(MEMORY_S - 1)
        .bind(ended_by)
        .execute(&mut self.admin)
        .await?;
        Ok(())
    }

    /// A due row of query `query` at its history row's `ended_at`, due `due_in` (an interval, negative for past).
    async fn due(&mut self, (org, ws): (Uuid, Uuid), query: &str, due_in: &str) -> TestResult {
        sqlx::query(
            "INSERT INTO query_diagnoses_due (org_id, workspace_id, compute_id, session_id, query_id, ended_at, due_at) \
             SELECT org_id, workspace_id, compute_id, session_id, query_id, ended_at, now() + $4::interval \
             FROM query_history WHERE org_id = $1 AND workspace_id = $2 AND query_id = $3",
        )
        .bind(org)
        .bind(ws)
        .bind(query)
        .bind(due_in)
        .execute(&mut self.admin)
        .await?;
        Ok(())
    }

    /// The member's interval at size `S` from an hour ago, and a `CrashLoop` event a minute before now and an
    /// `IdleStop` event an hour ago (outside every end's window).
    async fn compute_rows(&mut self, (org, ws): (Uuid, Uuid)) -> TestResult {
        sqlx::query(
            "INSERT INTO compute_intervals (org_id, workspace_id, id, compute_id, compute_name, member_id, size, \
             started_at, billable, bill_reason) VALUES ($1, $2, $3, $4, 'c', $5, 'S', now() - interval '1 hour', \
             true, 'normal')",
        )
        .bind(org)
        .bind(ws)
        .bind(Uuid::new_v4())
        .bind(self.compute)
        .bind(self.member)
        .execute(&mut self.admin)
        .await?;
        for (seq, reason, ago) in [(1_i64, "IdleStop", "1 hour"), (2, "CrashLoop", "5 minutes")] {
            sqlx::query(
                "INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, member_id, seq, \
                 reason, message, actor, at) VALUES ($1, $2, $3, $4, 'c', $5, $6, $7, 'm', 'platform', \
                 date_trunc('second', now()) - $8::interval)",
            )
            .bind(org)
            .bind(ws)
            .bind(Uuid::new_v4())
            .bind(self.compute)
            .bind(self.member)
            .bind(seq)
            .bind(reason)
            .bind(ago)
            .execute(&mut self.admin)
            .await?;
        }
        Ok(())
    }

    /// The stored diagnoses of `query` in `holder`: cause, rule, facts.
    async fn diagnoses(
        &mut self,
        (org, ws): (Uuid, Uuid),
        query: &str,
    ) -> Result<Vec<(String, String, Value)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT cause, rule, facts FROM query_diagnoses \
             WHERE org_id = $1 AND workspace_id = $2 AND query_id = $3 ORDER BY ended_at",
        )
        .bind(org)
        .bind(ws)
        .bind(query)
        .fetch_all(&mut self.admin)
        .await
    }

    /// The due rows of `query` in `holder`: their `tries`.
    async fn due_tries(
        &mut self,
        (org, ws): (Uuid, Uuid),
        query: &str,
    ) -> Result<Vec<i32>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT tries FROM query_diagnoses_due WHERE org_id = $1 AND workspace_id = $2 AND query_id = $3 \
             ORDER BY id",
        )
        .bind(org)
        .bind(ws)
        .bind(query)
        .fetch_all(&mut self.admin)
        .await
    }

    fn stored(&self, cause: &str) -> u64 {
        self.counters
            .snapshot()
            .diagnoses_stored
            .get(cause)
            .copied()
            .unwrap_or(0)
    }
    /// Makes `holder` active, so the first pass visits it (the fixture's workspaces are `creating`).
    async fn activate(&mut self, (org, ws): (Uuid, Uuid)) -> TestResult {
        sqlx::query("UPDATE workspaces SET state = 'active' WHERE org_id = $1 AND id = $2")
            .bind(org)
            .bind(ws)
            .execute(&mut self.admin)
            .await?;
        Ok(())
    }

    /// A partition of `query_history` for the day `days` ago, and the `query_diagnoses` partitions of every history
    /// day, as the migration owner.
    async fn old_day(&mut self, days: i32) -> TestResult {
        sqlx::raw_sql(AssertSqlSafe(format!(
            "SET ROLE krishiv_platform_owner; DO $$ DECLARE d date := (now() AT TIME ZONE 'UTC')::date - {days}; \
             BEGIN EXECUTE format('CREATE TABLE IF NOT EXISTS %I PARTITION OF query_history FOR VALUES FROM (%L) TO (%L)', \
               'query_history_p' || to_char(d, 'YYYYMMDD'), d::timestamp AT TIME ZONE 'UTC', \
               (d + 1)::timestamp AT TIME ZONE 'UTC'); END $$; \
             SELECT query_diagnoses_partitions_backfill(); RESET ROLE"
        )))
        .execute(&mut self.admin)
        .await?;
        Ok(())
    }

    /// `n` history rows of queries `<prefix><i>` (i from 1), ended `i` seconds before `ago`, with `state`.
    async fn many(
        &mut self,
        (org, ws): (Uuid, Uuid),
        prefix: &str,
        n: i32,
        ago: &str,
        state: &str,
    ) -> TestResult {
        sqlx::query(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
             state, error_class, seq, ended_by) \
             SELECT $1, $2, 'c', 's', $3 || i, date_trunc('second', now()) - $4::interval - i * interval '1 second', \
             'm', $5, CASE WHEN $5 = 'failed' THEN 'DIVIDE_BY_ZERO' END, 1, 'engine' FROM generate_series(1, $6) i",
        )
        .bind(org)
        .bind(ws)
        .bind(prefix)
        .bind(ago)
        .bind(state)
        .bind(n)
        .execute(&mut self.admin)
        .await?;
        Ok(())
    }

    /// The pass row of `holder`: whether the first walk, the second walk and the pass are done; `None` without one.
    async fn pass(
        &mut self,
        (org, ws): (Uuid, Uuid),
    ) -> Result<Option<(bool, bool, bool)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT first_done_at IS NOT NULL, second_done_at IS NOT NULL, done_at IS NOT NULL \
             FROM query_diagnoses_first_pass WHERE org_id = $1 AND workspace_id = $2",
        )
        .bind(org)
        .bind(ws)
        .fetch_optional(&mut self.admin)
        .await
    }

    /// Moves `holder`'s `began_at` back past the hour, so the second walk may start.
    async fn hour_passed(&mut self, (org, ws): (Uuid, Uuid)) -> TestResult {
        sqlx::query(
            "UPDATE query_diagnoses_first_pass SET began_at = began_at - interval '61 minutes' \
             WHERE org_id = $1 AND workspace_id = $2",
        )
        .bind(org)
        .bind(ws)
        .execute(&mut self.admin)
        .await?;
        Ok(())
    }

    /// Rows of `table` in `holder`.
    async fn count(&mut self, table: &str, (org, ws): (Uuid, Uuid)) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT count(*) FROM {table} WHERE org_id = $1 AND workspace_id = $2"
        )))
        .bind(org)
        .bind(ws)
        .fetch_one(&mut self.admin)
        .await
    }

    /// Steps until a step answers `Done` with no due row left, at most `max` steps; answers the steps taken.
    async fn settle(&mut self, holder: (Uuid, Uuid), max: usize) -> Result<usize, Box<dyn Error>> {
        for taken in 1..=max {
            if self.step().await? == Step::Done
                && self.count("query_diagnoses_due", holder).await? == 0
            {
                return Ok(taken);
            }
        }
        Err(format!("not settled after {max} steps").into())
    }
}

/// A due failed end gets one diagnosis with the facts of its row, its member's memory at the time and the compute's
/// events within 2 minutes of the end; its due row goes and the cause counts once. A cancelled end in another
/// workspace is stored in the same step; a due row whose time has not come waits; a finished end stores nothing.
#[tokio::test]
async fn a_due_failure_is_stored_once_with_its_facts_and_a_later_one_waits() -> TestResult {
    let mut f = Fixture::new().await?;
    let (a, b) = (f.a, f.b);
    f.compute_rows(a).await?;
    f.history(
        a,
        "oom",
        "4 minutes",
        "failed",
        Some("KRISHIV_QUERY_ABORTED_OUT_OF_MEMORY"),
        "engine",
    )
    .await?;
    f.due(a, "oom", "-1 second").await?;
    f.history(
        a,
        "later",
        "10 seconds",
        "failed",
        Some("DIVIDE_BY_ZERO"),
        "engine",
    )
    .await?;
    f.due(a, "later", "2 minutes").await?;
    f.history(a, "ok", "3 minutes", "finished", None, "engine")
        .await?;
    f.due(a, "ok", "-1 second").await?;
    f.history(b, "stop", "3 minutes", "cancelled", None, "engine")
        .await?;
    f.due(b, "stop", "-1 second").await?;

    assert_eq!(f.step().await?, Step::Done);
    assert_eq!(f.failures(), Vec::<String>::new());

    let oom = f.diagnoses(a, "oom").await?;
    assert_eq!(oom.len(), 1, "{oom:?}");
    let (_, rule, facts) = &oom[0];
    assert_ne!(rule, "rule_failed");
    assert_eq!(facts["state"], "failed");
    assert_eq!(facts["error_class"], "KRISHIV_QUERY_ABORTED_OUT_OF_MEMORY");
    assert_eq!(facts["ended_by"], "engine");
    assert_eq!(facts["statement_class"], "READ");
    assert_eq!(facts["member_memory_bytes"], MEMORY_S);
    assert_eq!(
        facts["events"],
        serde_json::json!(["CrashLoop"]),
        "within 2 minutes only"
    );
    assert_eq!(f.due_tries(a, "oom").await?, Vec::<i32>::new());

    assert_eq!(f.diagnoses(b, "stop").await?.len(), 1);
    assert_eq!(
        f.diagnoses(a, "ok").await?,
        Vec::new(),
        "a finished end has none"
    );
    assert_eq!(f.due_tries(a, "ok").await?, Vec::<i32>::new());
    assert_eq!(f.diagnoses(a, "later").await?, Vec::new(), "not due yet");
    assert_eq!(f.due_tries(a, "later").await?, [0]);

    let total: u64 = f.counters.snapshot().diagnoses_stored.values().sum();
    assert_eq!(total, 2);
    let cause = oom[0].0.clone();
    assert_eq!(f.stored(&cause), 1);

    // The same row queued again (a second worker, or a replace that kept the row) stores and counts nothing more.
    f.due(a, "oom", "-1 second").await?;
    assert_eq!(f.step().await?, Step::Done);
    assert_eq!(f.diagnoses(a, "oom").await?.len(), 1);
    assert_eq!(f.stored(&cause), 1);
    f.admin.close().await?;
    Ok(())
}

/// The platform's end, its diagnosis, then the engine's `Finished` that replaces the row: the task deletes the old
/// diagnosis and stores none; the counter keeps its one. A failed replace (a late fill) gets the new row's
/// diagnosis in place of the old one, and is not counted again.
#[tokio::test]
async fn a_replace_by_the_engines_finished_leaves_no_diagnosis() -> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    f.history(
        a,
        "q",
        "4 minutes",
        "failed",
        Some("KRISHIV_COMPUTE_MEMBER_LOST"),
        "platform",
    )
    .await?;
    f.due(a, "q", "-1 second").await?;
    f.step().await?;
    let first = f.diagnoses(a, "q").await?;
    assert_eq!(first.len(), 1);
    let cause = first[0].0.clone();
    assert_eq!(f.stored(&cause), 1);

    // A failed replace at the same ended_at, as the fill of a late Submitted makes: a new insert_order.
    sqlx::query(
        "DELETE FROM query_history WHERE org_id = $1 AND workspace_id = $2 AND query_id = 'q'",
    )
    .bind(a.0)
    .bind(a.1)
    .execute(&mut f.admin)
    .await?;
    f.history(
        a,
        "q",
        "4 minutes",
        "failed",
        Some("KRISHIV_COMPUTE_MEMBER_LOST"),
        "platform",
    )
    .await?;
    f.due(a, "q", "-1 second").await?;
    f.step().await?;
    assert_eq!(f.diagnoses(a, "q").await?.len(), 1, "the new row's only");
    assert_eq!(f.stored(&cause), 1, "a replace is not counted again");

    // The engine's Finished replaces the row, two seconds later.
    sqlx::query(
        "DELETE FROM query_history WHERE org_id = $1 AND workspace_id = $2 AND query_id = 'q'",
    )
    .bind(a.0)
    .bind(a.1)
    .execute(&mut f.admin)
    .await?;
    f.history(a, "q", "3 minutes 58 seconds", "finished", None, "engine")
        .await?;
    f.due(a, "q", "-1 second").await?;
    f.step().await?;
    assert_eq!(f.diagnoses(a, "q").await?, Vec::new());
    assert_eq!(f.due_tries(a, "q").await?, Vec::<i32>::new());
    assert_eq!(f.stored(&cause), 1, "a counter does not go back");
    f.admin.close().await?;
    Ok(())
}

/// A history row that is gone (retention, a purge under way) leaves neither a diagnosis nor a due row.
#[tokio::test]
async fn a_history_row_that_is_gone_leaves_neither_a_diagnosis_nor_a_due_row() -> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    f.history(
        a,
        "q",
        "4 minutes",
        "failed",
        Some("DIVIDE_BY_ZERO"),
        "engine",
    )
    .await?;
    f.due(a, "q", "-1 second").await?;
    f.step().await?;
    assert_eq!(f.diagnoses(a, "q").await?.len(), 1);
    f.due(a, "q", "-1 second").await?;
    sqlx::query(
        "DELETE FROM query_history WHERE org_id = $1 AND workspace_id = $2 AND query_id = 'q'",
    )
    .bind(a.0)
    .bind(a.1)
    .execute(&mut f.admin)
    .await?;
    f.step().await?;
    assert_eq!(f.diagnoses(a, "q").await?, Vec::new());
    assert_eq!(f.due_tries(a, "q").await?, Vec::<i32>::new());
    f.admin.close().await?;
    Ok(())
}

/// A failure the platform ended before any member was known (a job's statement the engine never ran, CO1-6a) has
/// no member: it is diagnosed like any other, without the member's memory, and no error reaches the hook.
#[tokio::test]
async fn a_failure_without_a_member_is_diagnosed() -> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    f.history(
        a,
        "q",
        "4 minutes",
        "failed",
        Some("DIVIDE_BY_ZERO"),
        "platform",
    )
    .await?;
    sqlx::query("UPDATE query_history SET member_id = NULL WHERE org_id = $1 AND workspace_id = $2 AND query_id = 'q'")
        .bind(a.0)
        .bind(a.1)
        .execute(&mut f.admin)
        .await?;
    f.due(a, "q", "-1 second").await?;
    f.step().await?;
    assert_eq!(f.failures(), Vec::<String>::new());
    assert_eq!(f.due_tries(a, "q").await?, Vec::<i32>::new());
    assert_eq!(f.diagnoses(a, "q").await?.len(), 1);
    f.admin.close().await?;
    Ok(())
}

/// Two workers on one due row at once leave one diagnosis, counted once.
#[tokio::test]
async fn two_workers_on_one_due_row_leave_one_diagnosis() -> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    f.history(
        a,
        "q",
        "4 minutes",
        "failed",
        Some("DIVIDE_BY_ZERO"),
        "engine",
    )
    .await?;
    f.due(a, "q", "-1 second").await?;
    let (one, two) = tokio::join!(f.step(), f.step());
    one?;
    two?;
    let stored = f.diagnoses(a, "q").await?;
    assert_eq!(stored.len(), 1);
    assert_eq!(f.stored(&stored[0].0), 1);
    assert_eq!(f.due_tries(a, "q").await?, Vec::<i32>::new());
    f.admin.close().await?;
    Ok(())
}

/// A database error on one due query rolls back that query's savepoint only: the others of the workspace are
/// stored, its due row stays with one more `tries` and goes after the others; the error reaches the hook.
#[tokio::test]
async fn a_database_error_on_one_query_leaves_the_others_stored() -> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    sqlx::raw_sql(
        "CREATE FUNCTION test_refuse_bad() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
           IF NEW.query_id = 'bad' THEN RAISE EXCEPTION 'refused by the test'; END IF; RETURN NEW; END $$; \
         CREATE TRIGGER test_refuse_bad BEFORE INSERT ON query_diagnoses \
           FOR EACH ROW EXECUTE FUNCTION test_refuse_bad();",
    )
    .execute(&mut f.admin)
    .await?;
    for q in ["bad", "good1", "good2"] {
        f.history(
            a,
            q,
            "4 minutes",
            "failed",
            Some("DIVIDE_BY_ZERO"),
            "engine",
        )
        .await?;
        f.due(a, q, "-1 second").await?;
    }
    assert_eq!(f.step().await?, Step::Done);
    assert_eq!(f.diagnoses(a, "good1").await?.len(), 1);
    assert_eq!(f.diagnoses(a, "good2").await?.len(), 1);
    assert_eq!(f.diagnoses(a, "bad").await?, Vec::new());
    assert_eq!(f.due_tries(a, "bad").await?, [1]);
    let failures = f.failures();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(failures[0].starts_with("query "), "{failures:?}");

    // Once the error is gone, the next pass stores it.
    sqlx::raw_sql("DROP TRIGGER test_refuse_bad ON query_diagnoses")
        .execute(&mut f.admin)
        .await?;
    f.step().await?;
    assert_eq!(f.diagnoses(a, "bad").await?.len(), 1);
    assert_eq!(f.due_tries(a, "bad").await?, Vec::<i32>::new());
    f.admin.close().await?;
    Ok(())
}

/// A hundred workspaces whose due rows keep meeting a database error, all waiting longer, do not hold back a workspace
/// with a fresh row: it is listed first, and the full list with progress asks for another step. Without progress
/// (every listed row fails again) the task is done for this period.
#[tokio::test]
async fn workspaces_whose_rows_keep_failing_go_behind_a_fresh_one() -> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    sqlx::raw_sql(
        "CREATE FUNCTION test_refuse_stuck() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
           IF NEW.query_id = 'stuck' THEN RAISE EXCEPTION 'refused by the test'; END IF; RETURN NEW; END $$; \
         CREATE TRIGGER test_refuse_stuck BEFORE INSERT ON query_diagnoses \
           FOR EACH ROW EXECUTE FUNCTION test_refuse_stuck(); \
         CREATE TEMP TABLE stuck AS SELECT gen_random_uuid() AS org, gen_random_uuid() AS ws, 'st' || i AS label \
           FROM generate_series(1, 100) i; \
         INSERT INTO organizations (id, name, name_key) SELECT org, label, label FROM stuck; \
         INSERT INTO endpoint_labels (region, label) SELECT 'local', label FROM stuck; \
         INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
           SELECT org, ws, label, label, label, 'local' FROM stuck; \
         INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
           state, error_class, seq, ended_by) \
           SELECT org, ws, 'c', 's', 'stuck', date_trunc('second', now()) - interval '20 minutes', 'm', 'failed', \
           'DIVIDE_BY_ZERO', 1, 'engine' FROM stuck; \
         INSERT INTO query_diagnoses_due (org_id, workspace_id, compute_id, session_id, query_id, ended_at, due_at, \
           tries) SELECT org_id, workspace_id, compute_id, session_id, query_id, ended_at, now() - interval '10 minutes', \
           1 FROM query_history WHERE query_id = 'stuck';",
    )
    .execute(&mut f.admin)
    .await?;
    f.history(
        a,
        "fresh",
        "4 minutes",
        "failed",
        Some("DIVIDE_BY_ZERO"),
        "engine",
    )
    .await?;
    f.due(a, "fresh", "-1 second").await?;

    assert_eq!(
        f.step().await?,
        Step::More,
        "a full list that made progress"
    );
    assert_eq!(f.diagnoses(a, "fresh").await?.len(), 1);
    assert_eq!(
        f.failures().len(),
        99,
        "the fresh workspace and 99 of the others"
    );
    // Every listed row failed again: done for this period, no loop.
    assert_eq!(f.step().await?, Step::Done);
    assert_eq!(f.failures().len(), 199);
    let tries: Vec<i32> = sqlx::query_scalar(
        "SELECT tries FROM query_diagnoses_due WHERE query_id = 'stuck' ORDER BY tries",
    )
    .fetch_all(&mut f.admin)
    .await?;
    assert_eq!(tries.len(), 100);
    // The one not listed in the first step is at 2, the 99 listed twice at 3.
    assert_eq!(tries.iter().map(|&t| i64::from(t)).sum::<i64>(), 2 + 99 * 3);
    f.admin.close().await?;
    Ok(())
}

/// Failures written before the queue (no due row), one of them 20 days old, all get a stored diagnosis; a finished
/// row gets none. The first walk ends at the oldest partition, the second (after the hour) at one hour before
/// `began_at`, and `done_at` is set.
#[tokio::test]
async fn the_first_pass_diagnoses_the_failures_from_before_the_queue() -> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    f.activate(a).await?;
    f.old_day(20).await?;
    f.history(
        a,
        "old",
        "20 days",
        "failed",
        Some("DIVIDE_BY_ZERO"),
        "engine",
    )
    .await?;
    f.history(a, "recent", "2 hours", "cancelled", None, "engine")
        .await?;
    f.history(a, "fine", "1 hour", "finished", None, "engine")
        .await?;
    f.settle(a, 5).await?;
    assert_eq!(f.diagnoses(a, "old").await?.len(), 1);
    assert_eq!(f.diagnoses(a, "recent").await?.len(), 1);
    assert_eq!(f.diagnoses(a, "fine").await?, Vec::new());
    assert_eq!(
        f.pass(a).await?,
        Some((true, false, false)),
        "the second walk waits for its hour"
    );
    // The other workspace is not active: no pass.
    assert_eq!(f.pass(f.b).await?, None);

    f.hour_passed(a).await?;
    f.settle(a, 5).await?;
    assert_eq!(f.pass(a).await?, Some((true, true, true)));
    assert_eq!(f.count("query_diagnoses", a).await?, 2);
    f.admin.close().await?;
    Ok(())
}

/// A step queues at most 500 rows and moves its mark; the next step goes on from the mark, so a pass stopped halfway
/// goes on where it stopped. A step over 10,000 finished rows queues nothing and moves the mark.
#[tokio::test]
async fn a_first_pass_step_stops_at_500_queued_or_10000_looked_and_goes_on_from_its_mark()
-> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    f.activate(a).await?;
    f.many(a, "f", 600, "1 minute", "failed").await?;
    assert_eq!(f.step().await?, Step::Done);
    assert_eq!(f.count("query_diagnoses_due", a).await?, 500);
    assert_eq!(f.pass(a).await?, Some((false, false, false)));
    f.settle(a, 10).await?;
    assert_eq!(f.count("query_diagnoses", a).await?, 600);
    assert_eq!(f.pass(a).await?.map(|p| p.0), Some(true));

    let b = f.b;
    f.activate(b).await?;
    f.many(b, "ok", 10_001, "1 minute", "finished").await?;
    f.history(
        b,
        "older",
        "4 hours",
        "failed",
        Some("DIVIDE_BY_ZERO"),
        "engine",
    )
    .await?;
    f.step().await?;
    assert_eq!(
        f.count("query_diagnoses_due", b).await?,
        0,
        "10,000 finished rows looked at"
    );
    assert_eq!(f.pass(b).await?, Some((false, false, false)));
    f.settle(b, 5).await?;
    assert_eq!(f.diagnoses(b, "older").await?.len(), 1);
    f.admin.close().await?;
    Ok(())
}

/// A failed row put in without a due row after the pass's first step (an old copy's end) is diagnosed by the second
/// walk, in a workspace whose history was empty; an older one below the second walk's bound is left alone. Deleting
/// the pass row runs the pass again, which queues only what has neither a diagnosis nor a due row.
#[tokio::test]
async fn the_second_walk_finds_an_old_copy_failure_and_deleting_the_row_runs_the_pass_again()
-> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    f.activate(a).await?;
    f.settle(a, 3).await?;
    assert_eq!(
        f.pass(a).await?,
        Some((true, false, false)),
        "an empty history ends the first walk"
    );
    f.history(
        a,
        "late",
        "10 seconds",
        "failed",
        Some("DIVIDE_BY_ZERO"),
        "engine",
    )
    .await?;
    f.history(
        a,
        "below",
        "3 hours",
        "failed",
        Some("DIVIDE_BY_ZERO"),
        "engine",
    )
    .await?;
    f.settle(a, 3).await?;
    assert_eq!(f.diagnoses(a, "late").await?, Vec::new(), "before the hour");

    f.hour_passed(a).await?;
    f.settle(a, 5).await?;
    assert_eq!(f.diagnoses(a, "late").await?.len(), 1);
    assert_eq!(
        f.diagnoses(a, "below").await?,
        Vec::new(),
        "below the second walk's bound"
    );
    assert_eq!(f.pass(a).await?, Some((true, true, true)));

    sqlx::query("DELETE FROM query_diagnoses_first_pass WHERE org_id = $1 AND workspace_id = $2")
        .bind(a.0)
        .bind(a.1)
        .execute(&mut f.admin)
        .await?;
    f.settle(a, 5).await?;
    assert_eq!(f.diagnoses(a, "below").await?.len(), 1);
    assert_eq!(f.count("query_diagnoses", a).await?, 2, "nothing twice");
    let total: u64 = f.counters.snapshot().diagnoses_stored.values().sum();
    assert_eq!(total, 2);
    f.admin.close().await?;
    Ok(())
}

/// A workspace whose only rows are 40 days old: the first walk crosses the empty 31-day window, queues them on the
/// next step and ends at the oldest partition.
#[tokio::test]
async fn the_first_walk_crosses_an_empty_window_to_rows_40_days_old() -> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    f.activate(a).await?;
    f.old_day(40).await?;
    f.history(
        a,
        "ancient",
        "40 days",
        "failed",
        Some("DIVIDE_BY_ZERO"),
        "engine",
    )
    .await?;
    f.step().await?;
    assert_eq!(
        f.count("query_diagnoses_due", a).await?,
        0,
        "the first window is empty"
    );
    assert_eq!(f.pass(a).await?, Some((false, false, false)));
    f.settle(a, 5).await?;
    assert_eq!(f.diagnoses(a, "ancient").await?.len(), 1);
    assert_eq!(f.pass(a).await?.map(|p| p.0), Some(true));
    f.hour_passed(a).await?;
    f.settle(a, 5).await?;
    assert_eq!(f.pass(a).await?, Some((true, true, true)));
    f.admin.close().await?;
    Ok(())
}
