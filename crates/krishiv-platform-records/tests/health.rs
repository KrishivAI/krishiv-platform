// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `records::figures` and the health part `queries` on a real Postgres (OP-1 piece 4;
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`): ends count by state inside the 24-hour window and only in the
//! transaction's workspace; a failure counts as not the query's own only by the diagnosis of exactly its row, and
//! `unknown` counts; undiagnosed failures count only past 5 minutes, without a young due row, inside the window;
//! the queue wait's 95th percentile and the top error classes; SQL mistakes leave the part `ok`, 5 % of other
//! causes from 20 ends turn it `attention`; and no statement text reaches the answer.

use std::error::Error;

use jiff::SignedDuration;
use krishiv_platform_api::health::{HealthPart, HealthState, PartReason};
use krishiv_platform_records::figures::{self, QueryFigures};
use krishiv_platform_records::health::{PART, QueriesHealth};
use krishiv_platform_testkit::TestDb;
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const DAY: SignedDuration = SignedDuration::from_hours(24);

struct Fixture {
    db: TestDb,
    admin: PgConnection,
    a: (Uuid, Uuid),
    b: (Uuid, Uuid),
}

/// One history row to write.
struct End<'a> {
    query: &'a str,
    ago: &'a str,
    state: &'a str,
    error_class: Option<&'a str>,
    queued_ms: Option<i64>,
    text: Option<&'a str>,
}

impl<'a> End<'a> {
    const fn new(query: &'a str, ago: &'a str, state: &'a str) -> Self {
        Self {
            query,
            ago,
            state,
            error_class: None,
            queued_ms: None,
            text: None,
        }
    }

    const fn class(mut self, class: &'a str) -> Self {
        self.error_class = Some(class);
        self
    }

    const fn queued(mut self, ms: i64) -> Self {
        self.queued_ms = Some(ms);
        self
    }

    const fn text(mut self, text: &'a str) -> Self {
        self.text = Some(text);
        self
    }
}

impl Fixture {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let a = (Uuid::new_v4(), Uuid::new_v4());
        let b = (Uuid::new_v4(), Uuid::new_v4());
        for ((org, ws), label) in [(a, "ha"), (b, "hb")] {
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
        Ok(Self { db, admin, a, b })
    }

    /// Writes `end` in `holder`; answers the row's `insert_order`.
    async fn end(&mut self, (org, ws): (Uuid, Uuid), end: End<'_>) -> Result<i64, Box<dyn Error>> {
        Ok(sqlx::query_scalar(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, member_id, \
             state, error_class, statement_class, statement_text, queued_ns, ended_by) \
             VALUES ($1, $2, 'c', 's', $3, date_trunc('second', now()) - $4::interval, 'm', $5, $6, 'READ', $7, \
             $8 * 1000000, 'platform') RETURNING insert_order",
        )
        .bind(org)
        .bind(ws)
        .bind(end.query)
        .bind(end.ago)
        .bind(end.state)
        .bind(end.error_class)
        .bind(end.text)
        .bind(end.queued_ms)
        .fetch_one(&mut self.admin)
        .await?)
    }

    /// A diagnosis with `cause` of query `query`'s row, of the history order `order`.
    async fn diagnosis(
        &mut self,
        (org, ws): (Uuid, Uuid),
        query: &str,
        order: i64,
        cause: &str,
    ) -> TestResult {
        sqlx::query(
            "INSERT INTO query_diagnoses (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
             history_order, cause, rule, rules_version, facts) \
             SELECT org_id, workspace_id, compute_id, session_id, query_id, ended_at, $4, $5, 'r', 1, '{}' \
             FROM query_history WHERE org_id = $1 AND workspace_id = $2 AND query_id = $3",
        )
        .bind(org)
        .bind(ws)
        .bind(query)
        .bind(order)
        .bind(cause)
        .execute(&mut self.admin)
        .await?;
        Ok(())
    }

    /// A due row of query `query`, due `due_in` (an interval, negative for past).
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

    /// A finished end in `holder` for each name of `prefix` 0 to `n`, ended an hour ago.
    async fn finished(&mut self, holder: (Uuid, Uuid), prefix: &str, n: usize) -> TestResult {
        for i in 0..n {
            self.end(
                holder,
                End::new(&format!("{prefix}{i}"), "1 hour", "finished"),
            )
            .await?;
        }
        Ok(())
    }

    async fn figures(&self, (org, ws): (Uuid, Uuid)) -> Result<QueryFigures, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(org, ws).await?;
        let f = figures::query_figures(&mut tx, org, DAY).await?;
        tx.rollback().await?;
        Ok(f)
    }

    async fn part(
        &self,
        (org, ws): (Uuid, Uuid),
    ) -> Result<krishiv_platform_api::health::PartReport, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(org, ws).await?;
        let r = QueriesHealth.read(&mut tx, org).await?;
        tx.rollback().await?;
        Ok(r)
    }
}

#[tokio::test]
async fn ends_count_by_state_in_the_window_and_the_workspace() -> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    let b = f.b;
    f.finished(a, "f", 3).await?;
    let o = f
        .end(a, End::new("x", "1 hour", "failed").class("DIVIDE_BY_ZERO"))
        .await?;
    f.diagnosis(a, "x", o, "data_error").await?;
    let o = f.end(a, End::new("y", "1 hour", "cancelled")).await?;
    f.diagnosis(a, "y", o, "cancelled_by_person").await?;
    // Outside the window, and in another workspace: neither counts.
    f.end(a, End::new("old", "30 hours", "finished")).await?;
    f.finished(b, "f", 5).await?;
    let got = f.figures(a).await?;
    assert_eq!(
        (
            got.finished,
            got.failed,
            got.cancelled,
            got.not_own,
            got.undiagnosed
        ),
        (3, 1, 1, 0, 0)
    );
    assert_eq!(got.top_failures, vec![("DIVIDE_BY_ZERO".to_owned(), 1)]);
    Ok(())
}

#[tokio::test]
async fn not_own_counts_by_the_diagnosis_of_exactly_the_row() -> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    let o = f.end(a, End::new("lost", "1 hour", "failed")).await?;
    f.diagnosis(a, "lost", o, "compute_lost").await?;
    let o = f.end(a, End::new("unk", "1 hour", "failed")).await?;
    f.diagnosis(a, "unk", o, "unknown").await?;
    let o = f.end(a, End::new("own", "1 hour", "failed")).await?;
    f.diagnosis(a, "own", o, "query_error").await?;
    // A diagnosis of a replaced row (another history order) is no diagnosis of this one: undiagnosed.
    let o = f.end(a, End::new("replaced", "1 hour", "failed")).await?;
    f.diagnosis(a, "replaced", o + 1000, "compute_lost").await?;
    let got = f.figures(a).await?;
    assert_eq!((got.failed, got.not_own, got.undiagnosed), (4, 2, 1));
    Ok(())
}

#[tokio::test]
async fn undiagnosed_counts_past_five_minutes_without_a_young_due_row() -> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    // Counts: ended 10 minutes ago, no diagnosis; and one whose due row is 4 minutes overdue.
    f.end(a, End::new("behind", "10 minutes", "failed")).await?;
    f.end(a, End::new("stuck", "10 minutes", "cancelled"))
        .await?;
    f.due(a, "stuck", "-4 minutes").await?;
    // Does not count: ended 2 minutes ago; a due row only 1 minute overdue (a late end); outside the window.
    f.end(a, End::new("fresh", "2 minutes", "failed")).await?;
    f.end(a, End::new("late", "10 minutes", "failed")).await?;
    f.due(a, "late", "-1 minute").await?;
    f.end(a, End::new("ancient", "30 hours", "failed")).await?;
    // A finished end needs no diagnosis.
    f.end(a, End::new("ok", "10 minutes", "finished")).await?;
    let got = f.figures(a).await?;
    assert_eq!(got.undiagnosed, 2);
    let r = f.part(a).await?;
    assert_eq!(
        (r.state, r.reason),
        (HealthState::Attention, Some(PartReason::DiagnosisBehind))
    );
    assert_eq!(r.counts.get("undiagnosed"), Some(&2));
    Ok(())
}

#[tokio::test]
async fn queue_wait_p95_and_top_failures() -> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    for i in 1..=20 {
        f.end(
            a,
            End::new(&format!("q{i}"), "1 hour", "finished").queued(i * 10),
        )
        .await?;
    }
    // Text that is no error class, however frequent or however long, is not shown.
    let long = "L".repeat(129);
    let not_classes = [
        "not a class",
        "not a class",
        "not a class",
        "not a class",
        "x.y",
    ];
    for (i, class) in ["B", "A", "B", "C", "A", "B", "D", "E", "F"]
        .iter()
        .copied()
        .chain(not_classes)
        .chain([long.as_str(); 4])
        .enumerate()
    {
        let q = format!("e{i}");
        let o = f
            .end(a, End::new(&q, "1 hour", "failed").class(class))
            .await?;
        f.diagnosis(a, &q, o, "query_error").await?;
    }
    let got = f.figures(a).await?;
    // percentile_disc of 10..=200 ms at 0.95 is the 19th value.
    assert_eq!(got.queue_wait_p95_ms, Some(190));
    assert_eq!(
        got.top_failures,
        [("B", 3), ("A", 2), ("C", 1), ("D", 1), ("E", 1)]
            .map(|(c, n)| (c.to_owned(), n))
            .to_vec()
    );
    Ok(())
}

#[tokio::test]
async fn sql_mistakes_stay_ok_other_causes_turn_attention() -> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    f.finished(a, "f", 10).await?;
    for i in 0..10 {
        let q = format!("bad{i}");
        let o = f.end(a, End::new(&q, "1 hour", "failed")).await?;
        f.diagnosis(a, &q, o, "query_error").await?;
    }
    let r = f.part(a).await?;
    assert_eq!(
        (r.part.as_str(), r.state, r.reason),
        (PART, HealthState::Ok, None)
    );
    // One end of 21 for another cause is under 5 %; a second (2 of 22) is not.
    let o = f.end(a, End::new("lost1", "1 hour", "failed")).await?;
    f.diagnosis(a, "lost1", o, "compute_lost").await?;
    assert_eq!(f.part(a).await?.state, HealthState::Ok);
    let o = f.end(a, End::new("lost2", "1 hour", "failed")).await?;
    f.diagnosis(a, "lost2", o, "storage").await?;
    let r = f.part(a).await?;
    assert_eq!(
        (r.state, r.reason),
        (HealthState::Attention, Some(PartReason::Failures))
    );
    Ok(())
}

#[tokio::test]
async fn no_statement_text_reaches_the_answer() -> TestResult {
    let mut f = Fixture::new().await?;
    let a = f.a;
    let marker = "marker-7c1f-secret";
    let o = f
        .end(
            a,
            End::new("m", "1 hour", "failed")
                .class("DIVIDE_BY_ZERO")
                .text(&format!("SELECT '{marker}' / 0")),
        )
        .await?;
    f.diagnosis(a, "m", o, "data_error").await?;
    let r = f.part(a).await?;
    let text = serde_json::to_string(&r)?;
    assert!(!text.contains(marker), "{text}");
    assert!(text.contains("DIVIDE_BY_ZERO"));
    Ok(())
}
