// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The evaluator of the alert rules on a real Postgres (OP-1 piece 5; `KRISHIV_PLATFORM_TEST_DATABASE_URL`): each
//! kind fires, clears and does not fire twice; a window kind waits `for_seconds`; a disabled or deleted rule opens
//! nothing; the task finds the workspaces that have rules.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::HeaderValue;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::IfMatch;
use krishiv_platform_records::alert_eval::{AlertChecks, evaluate};
use krishiv_platform_records::alerts::{self, RuleChange, RuleInput};
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_testkit::TestDb;
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct Fixture {
    db: TestDb,
    admin: PgConnection,
    key: (Uuid, Uuid),
}

/// One event: its subject, when it fired, whether it is resolved.
#[derive(Debug, sqlx::FromRow)]
struct Event {
    subject_id: String,
    fired: i64,
    resolved: bool,
    figures: sqlx::types::Json<Value>,
}

impl Fixture {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'ev')")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', 'ev', 'local')",
        )
        .bind(org)
        .bind(ws)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let admin = db.connect_admin().await?;
        Ok(Self {
            db,
            admin,
            key: (org, ws),
        })
    }

    /// A rule, armed a day ago so that the rows written around now count.
    async fn rule(
        &mut self,
        kind: &str,
        params: Value,
        for_seconds: i64,
    ) -> Result<String, Box<dyn Error>> {
        let params: Map<String, Value> = params.as_object().cloned().unwrap_or_default();
        let input = RuleInput {
            name: kind.to_owned(),
            kind: kind.to_owned(),
            params,
            for_seconds,
            enabled: true,
            destinations: Vec::new(),
        };
        let mut tx = self.db.store.workspace(self.key.0, self.key.1).await?;
        let rule = alerts::create(&mut tx, self.key, &input, "who").await?;
        tx.commit().await?;
        sqlx::query("UPDATE alert_rule_state SET armed_at = now() - interval '1 day'")
            .execute(&mut self.admin)
            .await?;
        Ok(rule.id)
    }

    /// Runs `sql` with `$1` the organization and `$2` the workspace.
    async fn sql(&mut self, sql: &str) -> TestResult {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(self.key.0)
            .bind(self.key.1)
            .execute(&mut self.admin)
            .await?;
        Ok(())
    }

    /// A query that started `seconds` ago and still runs.
    async fn running(&mut self, query: &str, seconds: u32) -> TestResult {
        self.sql(&format!(
            "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, \
             seq, started_at) VALUES ($1, $2, 'c', 's', '{query}', 'm', 'running', 1, \
             now() - interval '{seconds} seconds')"
        ))
        .await
    }

    /// The history row of a query that ran for `seconds` and ended `ago` seconds ago.
    async fn ended(&mut self, query: &str, seconds: u32, ago: u32, state: &str) -> TestResult {
        self.sql(&format!(
            "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, started_at, \
             ended_at, member_id, state, statement_class, ended_by) VALUES ($1, $2, 'c', 's', '{query}', \
             now() - interval '{} seconds', now() - interval '{ago} seconds', 'm', '{state}', 'READ', 'platform')",
            seconds + ago
        ))
        .await
    }

    async fn pass(&self, later: i64) -> TestResult {
        let now = Timestamp::now().checked_add(SignedDuration::from_secs(later))?;
        evaluate(&self.db.store, self.key.0, self.key.1, now).await?;
        Ok(())
    }

    /// The events, oldest first.
    async fn events(&mut self) -> Result<Vec<Event>, Box<dyn Error>> {
        Ok(sqlx::query_as(
            "SELECT subject_id, (extract(epoch FROM fired_at) * 1000000)::bigint AS fired, \
             resolved_at IS NOT NULL AS resolved, figures FROM alert_events ORDER BY fired_at, id",
        )
        .fetch_all(&mut self.admin)
        .await?)
    }
}

#[tokio::test]
async fn a_long_query_fires_once_and_clears_when_it_ends() -> TestResult {
    let mut f = Fixture::new().await?;
    f.rule("query_long", json!({ "seconds": 10 }), 0).await?;
    f.running("q1", 60).await?;
    f.running("short", 1).await?;

    f.pass(0).await?;
    f.pass(0).await?;
    let events = f.events().await?;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].subject_id, "c/s/q1");
    assert!(!events[0].resolved);

    f.sql("DELETE FROM query_live WHERE org_id = $1 AND workspace_id = $2")
        .await?;
    f.ended("q1", 60, 0, "finished").await?;
    f.pass(0).await?;
    // The same query read again with another end.
    f.ended("q1", 90, 1, "finished").await?;
    f.pass(0).await?;
    let events = f.events().await?;
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].resolved);
    Ok(())
}

#[tokio::test]
async fn a_query_between_two_passes_opens_and_closes_at_once() -> TestResult {
    let mut f = Fixture::new().await?;
    f.rule("query_long", json!({ "seconds": 10 }), 0).await?;
    f.ended("q1", 30, 5, "finished").await?;
    f.ended("quick", 2, 5, "finished").await?;

    f.pass(0).await?;
    f.pass(0).await?;
    let events = f.events().await?;
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].resolved);
    Ok(())
}

#[tokio::test]
async fn failures_fire_after_for_seconds_once_and_clear() -> TestResult {
    let mut f = Fixture::new().await?;
    let params = json!({ "percent": 50, "minutes": 60, "min_count": 2 });
    f.rule("query_failures", params, 120).await?;
    for query in ["q1", "q2", "q3"] {
        f.ended(query, 1, 5, "failed").await?;
    }

    f.pass(0).await?;
    assert!(f.events().await?.is_empty());
    f.pass(130).await?;
    f.pass(190).await?;
    let events = f.events().await?;
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(!events[0].resolved);
    assert_eq!(events[0].figures.0["failed"], 3);
    assert_eq!(events[0].figures.0["queries"], 3);

    // The window no longer holds them.
    f.pass(7200).await?;
    let events = f.events().await?;
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].resolved);
    Ok(())
}

#[tokio::test]
async fn a_long_wait_in_the_queue_fires_and_clears() -> TestResult {
    let mut f = Fixture::new().await?;
    let params = json!({ "seconds": 5, "minutes": 60 });
    f.rule("queue_wait", params, 0).await?;
    f.ended("q1", 1, 5, "finished").await?;
    f.sql(
        "UPDATE query_history SET queued_ns = 9000000000 WHERE org_id = $1 AND workspace_id = $2",
    )
    .await?;

    f.pass(0).await?;
    f.pass(60).await?;
    let events = f.events().await?;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].figures.0["p95_queued_ms"], 9000);

    f.pass(7200).await?;
    assert!(f.events().await?.iter().all(|e| e.resolved));
    Ok(())
}

#[tokio::test]
async fn one_stop_leaves_one_event() -> TestResult {
    let mut f = Fixture::new().await?;
    f.rule("compute_stopped", json!({ "reasons": ["CrashLoop"] }), 0)
        .await?;
    for (seq, reason) in [(1, "CrashLoop"), (2, "IdleStop")] {
        f.sql(&format!(
            "INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, seq, reason, message, \
             actor, at) VALUES ($1, $2, gen_random_uuid(), gen_random_uuid(), 'etl', {seq}, '{reason}', 'm', \
             'platform', now())"
        ))
        .await?;
    }

    f.pass(0).await?;
    f.pass(0).await?;
    let events = f.events().await?;
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].resolved);
    assert_eq!(events[0].figures.0["compute_name"], "etl");
    Ok(())
}

#[tokio::test]
async fn each_refused_principal_has_an_event_of_its_own() -> TestResult {
    let mut f = Fixture::new().await?;
    let params = json!({ "count": 2, "minutes": 60 });
    f.rule("access_refused", params, 0).await?;
    let refused = |principal: &str, count: u32, ago: u32| {
        format!(
            "INSERT INTO audit_records (org_id, workspace_id, at, id, source, principal_id, action, outcome, \
             repeat_count) VALUES ($1, $2, now() - interval '{ago} seconds', gen_random_uuid(), 'platform', \
             '{principal}', 'sql.query', 'denied', {count})"
        )
    };
    f.sql(&refused("p1", 2, 3000)).await?;
    f.sql(&refused("once", 1, 5)).await?;
    f.pass(0).await?;
    f.sql(&refused("p2", 2, 5)).await?;
    f.pass(1).await?;
    f.pass(2).await?;
    let events = f.events().await?;
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(events[0].fired < events[1].fired);
    assert!(events.iter().all(|e| !e.resolved));

    // p1's refusals leave the window, p2's do not.
    f.pass(900).await?;
    let events = f.events().await?;
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(events[0].resolved, "{events:?}");
    assert!(!events[1].resolved, "{events:?}");
    Ok(())
}

#[tokio::test]
async fn a_disabled_or_deleted_rule_opens_nothing() -> TestResult {
    let mut f = Fixture::new().await?;
    let disabled = f.rule("query_long", json!({ "seconds": 10 }), 0).await?;
    let deleted = f.rule("query_long", json!({ "seconds": 20 }), 0).await?;
    let header = HeaderValue::from_static("\"1\"");
    let first = IfMatch::parse(Some(&header)).map_err(|e| format!("{e:?}"))?;
    let change = RuleChange {
        enabled: Some(false),
        ..RuleChange::default()
    };
    let mut tx = f.db.store.workspace(f.key.0, f.key.1).await?;
    alerts::update(&mut tx, f.key, &disabled, &first, &change).await?;
    alerts::delete(&mut tx, f.key, &deleted, &first).await?;
    tx.commit().await?;
    f.running("q1", 60).await?;

    f.pass(0).await?;
    assert!(f.events().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_task_finds_the_workspaces_with_rules() -> TestResult {
    let mut f = Fixture::new().await?;
    f.rule("query_long", json!({ "seconds": 10 }), 0).await?;
    f.running("q1", 60).await?;

    let failures = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&failures);
    let task = AlertChecks::new(
        f.db.store.clone(),
        Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let mut tx = f.db.store.cross_organization().await?;
    task.run(&mut tx, Timestamp::now()).await?;
    tx.commit().await?;
    assert_eq!(failures.load(Ordering::SeqCst), 0);
    assert_eq!(f.events().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_pass_takes_the_workspaces_a_batch_at_a_time() -> TestResult {
    let mut f = Fixture::new().await?;
    let first = f.key;
    let second = (first.0, Uuid::now_v7());
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'ev2')")
        .execute(&mut f.admin)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1,$2,'x','x','ev2','local')",
    )
    .bind(second.0)
    .bind(second.1)
    .execute(&mut f.admin)
    .await?;
    for key in [first, second] {
        f.key = key;
        f.rule("query_long", json!({ "seconds": 10 }), 0).await?;
        f.running("q1", 60).await?;
    }

    let task = AlertChecks::new(f.db.store.clone(), Arc::new(|_| {})).batch(1);
    task.begin();
    let mut steps = Vec::new();
    for _ in 0..3 {
        let mut tx = f.db.store.cross_organization().await?;
        steps.push(task.run(&mut tx, Timestamp::now()).await?);
        tx.commit().await?;
    }
    assert!(
        matches!(steps[..], [Step::More, Step::More, Step::Done]),
        "{steps:?}"
    );
    let fired: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT workspace_id, count(*) FROM alert_events GROUP BY workspace_id ORDER BY workspace_id",
    )
    .fetch_all(&mut f.admin)
    .await?;
    let mut expected = vec![(first.1, 1), (second.1, 1)];
    expected.sort();
    assert_eq!(fired, expected);
    Ok(())
}

#[tokio::test]
async fn a_rule_of_one_compute_sees_only_it_and_fires_again_after_clearing() -> TestResult {
    let mut f = Fixture::new().await?;
    let compute = Uuid::new_v4();
    let params = json!({ "seconds": 5, "minutes": 60, "compute": compute.to_string() });
    f.rule("queue_wait", params, 0).await?;
    f.ended("q1", 1, 5, "finished").await?;
    let wait =
        "UPDATE query_history SET queued_ns = 9000000000 WHERE org_id = $1 AND workspace_id = $2";
    f.sql(wait).await?;

    // The wait is another compute's.
    f.pass(0).await?;
    assert!(f.events().await?.is_empty());

    let ours = format!(
        "UPDATE query_history SET compute_id = '{compute}' WHERE org_id = $1 AND workspace_id = $2"
    );
    f.sql(&ours).await?;
    f.pass(0).await?;
    f.pass(7200).await?;
    let events = f.events().await?;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].subject_id, compute.to_string());
    assert!(events[0].resolved);

    f.ended("q2", 1, 5, "finished").await?;
    f.sql(wait).await?;
    f.sql(&ours).await?;
    f.pass(0).await?;
    let events = f.events().await?;
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events.iter().filter(|e| !e.resolved).count(), 1);
    Ok(())
}

#[tokio::test]
async fn a_compute_that_does_not_parse_is_refused_and_matches_nothing() -> TestResult {
    let mut f = Fixture::new().await?;
    let bad = f
        .rule("query_long", json!({ "seconds": 10, "compute": "c" }), 0)
        .await;
    assert!(bad.is_err());

    f.rule("query_long", json!({ "seconds": 10 }), 0).await?;
    f.sql(
        "UPDATE alert_rules SET params = params || '{\"compute\": \"c\"}' \
         WHERE org_id = $1 AND workspace_id = $2",
    )
    .await?;
    f.running("q1", 60).await?;
    f.ended("q2", 30, 5, "finished").await?;
    f.pass(0).await?;
    assert!(f.events().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_rule_that_fails_leaves_the_others_events() -> TestResult {
    let mut f = Fixture::new().await?;
    f.rule("query_long", json!({ "seconds": 10 }), 0).await?;
    f.rule("compute_stopped", json!({ "reasons": ["CrashLoop"] }), 0)
        .await?;
    f.rule("query_long", json!({ "seconds": 20 }), 0).await?;
    sqlx::raw_sql(
        "CREATE FUNCTION refuse_long() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             IF NEW.figures->>'seconds' IS NOT NULL AND EXISTS (SELECT 1 FROM alert_events) THEN \
                 RAISE EXCEPTION 'refused'; \
             END IF; RETURN NEW; END $$; \
         CREATE TRIGGER refuse_long BEFORE INSERT ON alert_events FOR EACH ROW EXECUTE FUNCTION refuse_long()",
    )
    .execute(&mut f.admin)
    .await?;
    f.running("q1", 60).await?;

    assert!(f.pass(0).await.is_err());
    assert_eq!(f.events().await?.len(), 1);
    Ok(())
}
