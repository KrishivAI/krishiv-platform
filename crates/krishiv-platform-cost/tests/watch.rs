// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The job `cost.budget_evaluate` on a real Postgres: what it records and what it sends.

use std::error::Error;
use std::sync::Arc;

use jiff::Timestamp;
use jiff::civil::Date;
use krishiv_platform_cost::watch::{BudgetWatch, Key, Sizes};
use krishiv_platform_store::StoreError;
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{BudgetId, PlatformId, TeamId};
use serde_json::Value;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// Microseconds of an hour.
const HOUR: i64 = 3_600_000_000;

struct Fixture {
    db: Arc<TestDb>,
    key: Key,
}

impl Fixture {
    /// A workspace with one budget of 100 core-hours for all of it, made in November.
    async fn new(dimension: &str, value: &str, unit: &str) -> Result<Self, Box<dyn Error>> {
        Self::in_db(
            Arc::new(TestDb::new().await?),
            "o",
            (dimension, value, unit),
        )
        .await
    }

    /// The same in a database that is there, for an organization of its own with the name `org`.
    async fn in_db(
        db: Arc<TestDb>,
        org: &str,
        (dimension, value, unit): (&str, &str, &str),
    ) -> Result<Self, Box<dyn Error>> {
        let key = Key {
            org: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
            id: Uuid::new_v4(),
        };
        let mut tx = db.store.workspace(key.org, key.workspace).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
            .bind(key.org)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', $3, 'local')",
        )
        .bind(key.org)
        .bind(key.workspace)
        .bind(org)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO budgets (org_id, workspace_id, id, name, dimension, value, unit, amount, thresholds, \
             forecast, anomaly, created_by, created_at) \
             VALUES ($1, $2, $3, 'all', $4, $5, $6, 100, '{50,80,100}', false, false, $3, '2026-11-10 00:00Z')",
        )
        .bind(key.org)
        .bind(key.workspace)
        .bind(key.id)
        .bind(dimension)
        .bind(value)
        .bind(unit)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Self { db, key })
    }

    /// Adds running time of a size on a day to the budget's scope.
    async fn ran(&self, day: &str, size: &str, cores: i32, hours: i64) -> TestResult {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org, self.key.workspace)
            .await?;
        sqlx::query(
            "INSERT INTO usage_day_sums (org_id, workspace_id, dimension, value, day, compute_size, size_cores, \
             quantity_us, final_us) \
             SELECT org_id, workspace_id, dimension, value, $3::text::date, $4, $5, $6, 0 FROM budgets \
             WHERE org_id = $1 AND workspace_id = $2",
        )
        .bind(self.key.org)
        .bind(self.key.workspace)
        .bind(day)
        .bind(size)
        .bind(cores)
        .bind(hours * HOUR)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Adds one hour of 4 cores on each day from `first` to `last`.
    async fn ran_daily(&self, first: &str, last: &str) -> TestResult {
        let (mut day, last): (Date, Date) = (first.parse()?, last.parse()?);
        while day <= last {
            self.ran(&day.to_string(), "S", 4, 1).await?;
            day = day.tomorrow()?;
        }
        Ok(())
    }

    /// Switches the alert `column` on.
    async fn alerts_on(&self, column: &str) -> TestResult {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org, self.key.workspace)
            .await?;
        sqlx::query(
            "UPDATE budgets SET forecast = $2 = 'forecast', anomaly = $2 = 'anomaly' WHERE id = $1",
        )
        .bind(self.key.id)
        .bind(column)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Runs `sql` with the budget's id as `$1`, in the workspace.
    async fn set(&self, sql: &'static str) -> TestResult {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org, self.key.workspace)
            .await?;
        sqlx::query(sql).bind(self.key.id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Lets the budget stop queries.
    async fn cancels(&self) -> TestResult {
        self.set("UPDATE budgets SET on_exceeded = 'cancel_queries' WHERE id = $1")
            .await
    }

    /// Moves the first evaluation that found the budget over five minutes back.
    async fn five_minutes_later(&self) -> TestResult {
        self.set(
            "UPDATE budget_stops SET over_since = over_since - interval '5 minutes' WHERE budget_id = $1",
        )
        .await
    }

    /// The month of the budget's stop and whether it is confirmed and valid now.
    async fn stop(&self) -> Result<Option<(String, bool)>, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org, self.key.workspace)
            .await?;
        Ok(sqlx::query_as(
            "SELECT month::text, confirmed_at IS NOT NULL AND coalesce(valid_until > now(), false) \
             FROM budget_stops WHERE budget_id = $1",
        )
        .bind(self.key.id)
        .fetch_optional(&mut *tx)
        .await?)
    }

    /// The types of the events in the outbox.
    async fn sent(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let events = self.events().await?;
        Ok(events.into_iter().map(|(kind, _, _)| kind).collect())
    }

    /// Evaluates twice, five minutes apart, a budget that is over and stops queries: a confirmed stop.
    async fn stopping(&self, today: &str) -> TestResult {
        self.cancels().await?;
        self.evaluate(today).await?;
        self.five_minutes_later().await?;
        self.evaluate(today).await?;
        let stop = self.stop().await?;
        if !matches!(stop, Some((_, true))) {
            return Err(format!("a confirmed stop: {stop:?}").into());
        }
        Ok(())
    }

    fn job(&self) -> BudgetWatch {
        let sizes = Sizes {
            cores: [("S".to_owned(), 4)].into(),
            rates: [("S".to_owned(), 10)].into(),
            steps: Vec::new(),
        };
        BudgetWatch::new(self.db.store.clone(), sizes)
    }

    async fn evaluate(&self, today: &str) -> Result<usize, Box<dyn Error>> {
        let today: Date = today.parse()?;
        Ok(self.job().evaluate_one(self.key, today).await?)
    }

    /// The recorded alerts as `month kind level`, with a `*` for one that sent an event.
    async fn alerts(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org, self.key.workspace)
            .await?;
        Ok(sqlx::query_scalar(
            "SELECT concat_ws(' ', month, kind, level) || CASE WHEN event_id IS NULL THEN '' ELSE '*' END \
             FROM budget_alerts WHERE budget_id = $1 ORDER BY month, kind, length(level), level",
        )
        .bind(self.key.id)
        .fetch_all(&mut *tx)
        .await?)
    }

    /// The events in the outbox: their type, number and data.
    async fn events(&self) -> Result<Vec<(String, i64, Value)>, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.key.org, self.key.workspace)
            .await?;
        let rows: Vec<(String, i64, String)> = sqlx::query_as(
            "SELECT type, seq, data::text FROM outbox WHERE subject_type = 'budget' AND subject_id = $1 ORDER BY seq",
        )
        .bind(self.key.id)
        .fetch_all(&mut *tx)
        .await?;
        rows.into_iter()
            .map(|(kind, seq, data)| Ok((kind, seq, serde_json::from_str(&data)?)))
            .collect()
    }
}

#[tokio::test]
async fn two_thresholds_at_once_send_one_event_and_never_again() -> TestResult {
    let f = Fixture::new("workspace", "", "core_hours").await?;
    // 4 cores for 21 hours: 84 of 100.
    f.ran("2026-12-09", "S", 4, 21).await?;
    assert_eq!(f.evaluate("2026-12-10").await?, 1);
    assert_eq!(f.evaluate("2026-12-10").await?, 0, "the month has had both");
    assert_eq!(
        f.alerts().await?,
        ["2026-12-01 threshold 50", "2026-12-01 threshold 80*"]
    );
    let events = f.events().await?;
    let [(kind, 1, data)] = events.as_slice() else {
        return Err(format!("one event, numbered 1: {events:?}").into());
    };
    assert_eq!(kind, "budget.threshold_crossed");
    assert_eq!(
        (&data["threshold"], &data["spent"]),
        (&80.into(), &84.into())
    );
    assert_eq!(data["spent_final"], 0);
    assert_eq!(data["title"], "Budget all reached 80%");
    Ok(())
}

#[tokio::test]
async fn two_replicas_send_one_event() -> TestResult {
    let f = Fixture::new("workspace", "", "core_hours").await?;
    f.ran("2026-12-09", "S", 4, 30).await?;
    let (one, two) = (f.job(), f.job());
    let today: Date = "2026-12-10".parse()?;
    let (a, b) = tokio::join!(
        one.evaluate_one(f.key, today),
        two.evaluate_one(f.key, today)
    );
    assert_eq!(a? + b?, 1);
    assert_eq!(f.events().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn the_month_before_is_evaluated_while_its_last_hours_come_in() -> TestResult {
    let f = Fixture::new("workspace", "", "core_hours").await?;
    f.ran("2026-11-30", "S", 4, 14).await?;
    assert_eq!(f.evaluate("2026-12-05").await?, 0, "too late");
    assert_eq!(f.evaluate("2026-12-04").await?, 1);
    assert_eq!(f.alerts().await?, ["2026-11-01 threshold 50*"]);
    // Made on 10 November: nobody asked in October.
    f.ran("2026-10-31", "S", 4, 30).await?;
    assert_eq!(f.evaluate("2026-11-02").await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_size_without_a_rate_says_so_once_and_hides_the_known_part() -> TestResult {
    let f = Fixture::new("workspace", "", "cost").await?;
    f.ran("2026-12-08", "S", 4, 50).await?;
    f.ran("2026-12-09", "L", 64, 1).await?;
    assert_eq!(f.evaluate("2026-12-10").await?, 1);
    assert_eq!(f.evaluate("2026-12-11").await?, 0);
    assert_eq!(f.alerts().await?, ["2026-12-01 incomplete *"]);
    let events = f.events().await?;
    let (kind, _, data) = events.first().ok_or("an event")?;
    assert_eq!(kind, "budget.incomplete");
    assert_eq!(data["spent"], Value::Null);
    assert_eq!(data["missing_sizes"], serde_json::json!(["L"]));
    Ok(())
}

#[tokio::test]
async fn a_tags_value_is_admitted_and_a_budget_that_is_gone_sends_nothing() -> TestResult {
    let f = Fixture::new("tag:project", "apollo", "core_hours").await?;
    assert_eq!(f.evaluate("2026-12-10").await?, 0);
    let mut tx = f.db.store.workspace(f.key.org, f.key.workspace).await?;
    let admitted: Vec<(String, String)> =
        sqlx::query_as("SELECT key, value FROM cost_tag_values WHERE source <> 'client'")
            .fetch_all(&mut *tx)
            .await?;
    tx.rollback().await?;
    assert_eq!(admitted, [("project".to_owned(), "apollo".to_owned())]);
    let gone = Key {
        id: Uuid::new_v4(),
        ..f.key
    };
    assert_eq!(f.job().evaluate_one(gone, "2026-12-10".parse()?).await?, 0);
    Ok(())
}

/// One step of the job at noon on 10 December, committed.
async fn step(db: &TestDb, job: &BudgetWatch) -> Result<Step, StoreError> {
    let now =
        Timestamp::from_second(1_796_904_000).map_err(|e| StoreError::Refused(e.to_string()))?;
    let mut tx = db.store.cross_organization().await?;
    let step = job.run(&mut tx, now).await?;
    tx.commit().await?;
    Ok(step)
}

/// A run as the housekeeping loop does it; answers its steps.
async fn whole_run(db: &TestDb, job: &BudgetWatch) -> Result<usize, StoreError> {
    job.begin();
    for steps in 1..10 {
        if matches!(step(db, job).await?, Step::Done) {
            return Ok(steps);
        }
    }
    Err(StoreError::Refused(
        "the job does not come to an end".to_owned(),
    ))
}

/// Two budgets of one database, in the order in which the job takes them.
async fn two_in_order() -> Result<(Fixture, Fixture), Box<dyn Error>> {
    let all = ("workspace", "", "core_hours");
    let a = Fixture::new(all.0, all.1, all.2).await?;
    let b = Fixture::in_db(a.db.clone(), "p", all).await?;
    Ok(if a.key.org < b.key.org {
        (a, b)
    } else {
        (b, a)
    })
}

#[tokio::test]
async fn a_run_that_was_cut_off_leaves_no_place_to_the_next() -> TestResult {
    let (first, _second) = two_in_order().await?;
    let job = first.job();
    // The claim is lost after this step: nobody calls the job again for this run.
    job.begin();
    assert!(matches!(step(&first.db, &job).await?, Step::More));
    first.ran("2026-12-09", "S", 4, 14).await?;
    whole_run(&first.db, &job).await?;
    assert_eq!(first.alerts().await?, ["2026-12-01 threshold 50*"]);
    Ok(())
}

#[tokio::test]
async fn a_budget_that_fails_does_not_stop_the_others() -> TestResult {
    let (bad, good) = two_in_order().await?;
    good.ran("2026-12-09", "S", 4, 14).await?;
    let mut tx = bad
        .db
        .store
        .workspace(bad.key.org, bad.key.workspace)
        .await?;
    sqlx::query(
        "INSERT INTO budget_alerts (org_id, workspace_id, budget_id, month, kind, level) \
         VALUES ($1, $2, $3, '2026-12-01', 'anomaly', 'no day')",
    )
    .bind(bad.key.org)
    .bind(bad.key.workspace)
    .bind(bad.key.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let job = good.job();
    assert!(whole_run(&good.db, &job).await.is_err(), "the run says so");
    assert_eq!(good.alerts().await?, ["2026-12-01 threshold 50*"]);
    assert_eq!(good.events().await?.len(), 1);

    let mut tx = bad
        .db
        .store
        .workspace(bad.key.org, bad.key.workspace)
        .await?;
    sqlx::query("DELETE FROM budget_alerts WHERE budget_id = $1")
        .bind(bad.key.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    bad.ran("2026-12-09", "S", 4, 14).await?;
    whole_run(&good.db, &job).await?;
    assert_eq!(
        bad.alerts().await?,
        ["2026-12-01 threshold 50*"],
        "from the front"
    );
    Ok(())
}

#[tokio::test]
async fn an_event_names_the_budget_and_its_scope_as_the_api_does() -> TestResult {
    let team = Uuid::new_v4();
    let team_scope =
        serde_json::json!({ "kind": "team", "id": TeamId::from_uuid(team).to_string() });
    let tag_scope = serde_json::json!({ "kind": "tag", "key": "project", "value": "apollo" });
    for (dimension, value, scope) in [
        ("team", team.to_string(), team_scope),
        ("tag:project", "apollo".to_owned(), tag_scope),
    ] {
        let f = Fixture::new(dimension, &value, "core_hours").await?;
        f.ran("2026-12-09", "S", 4, 14).await?;
        assert_eq!(f.evaluate("2026-12-10").await?, 1);
        let events = f.events().await?;
        let data = &events.first().ok_or("an event")?.2;
        assert_eq!(data["scope"], scope);
        assert_eq!(data["budget_id"], BudgetId::from_uuid(f.key.id).to_string());
    }
    Ok(())
}

#[tokio::test]
async fn the_job_evaluates_the_budgets_of_every_organization() -> TestResult {
    let all = ("workspace", "", "core_hours");
    let a = Fixture::new(all.0, all.1, all.2).await?;
    let b = Fixture::in_db(a.db.clone(), "p", all).await?;
    a.ran("2026-12-09", "S", 4, 14).await?;
    b.ran("2026-12-09", "S", 4, 21).await?;
    let job = a.job();
    // The second round starts from the front again and finds nothing new.
    for _ in 0..2 {
        assert!(whole_run(&a.db, &job).await? > 1, "the budgets took a step");
        assert_eq!(a.alerts().await?, ["2026-12-01 threshold 50*"]);
        assert_eq!(
            b.alerts().await?,
            ["2026-12-01 threshold 50", "2026-12-01 threshold 80*"]
        );
        assert_eq!((a.events().await?.len(), b.events().await?.len()), (1, 1));
    }
    Ok(())
}

#[tokio::test]
async fn a_month_on_its_way_past_the_amount_says_so_once() -> TestResult {
    let f = Fixture::new("workspace", "", "core_hours").await?;
    // 36 of 100 in 9 days.
    f.ran_daily("2026-12-01", "2026-12-09").await?;
    assert_eq!(f.evaluate("2026-12-10").await?, 0, "the forecast is off");
    f.alerts_on("forecast").await?;
    assert_eq!(f.evaluate("2026-12-10").await?, 1);
    assert_eq!(f.evaluate("2026-12-10").await?, 0);
    let events = f.events().await?;
    let [(_, 1, data)] = events.as_slice() else {
        return Err(format!("one event: {events:?}").into());
    };
    assert_eq!(data["title"], "Budget all is on its way past its amount");
    Ok(())
}

#[tokio::test]
async fn an_unusual_day_says_so_once() -> TestResult {
    let f = Fixture::new("workspace", "", "core_hours").await?;
    f.alerts_on("anomaly").await?;
    f.ran_daily("2026-11-10", "2026-12-08").await?;
    assert_eq!(f.evaluate("2026-12-09").await?, 0, "a day like the others");
    f.ran("2026-12-09", "S", 4, 4).await?;
    assert_eq!(f.evaluate("2026-12-10").await?, 1);
    assert_eq!(f.evaluate("2026-12-10").await?, 0);
    assert_eq!(f.alerts().await?, ["2026-12-01 anomaly 2026-12-09*"]);
    let events = f.events().await?;
    let [(_, 1, data)] = events.as_slice() else {
        return Err(format!("one event: {events:?}").into());
    };
    assert_eq!(data["title"], "Budget all: 2026-12-09 was unusual");
    Ok(())
}

#[tokio::test]
async fn a_budget_stops_queries_only_from_its_whole_amount() -> TestResult {
    let f = Fixture::new("workspace", "", "core_hours").await?;
    f.cancels().await?;
    // 11 cores for 9 hours: 99 of 100.
    f.ran("2026-12-08", "S", 11, 9).await?;
    f.evaluate("2026-12-10").await?;
    assert_eq!(f.stop().await?, None);
    f.ran("2026-12-09", "S", 1, 1).await?;
    f.evaluate("2026-12-10").await?;
    assert_eq!(f.stop().await?, Some(("2026-12-01".to_owned(), false)));
    Ok(())
}

#[tokio::test]
async fn a_budget_that_only_alerts_never_stops_anything() -> TestResult {
    let f = Fixture::new("workspace", "", "core_hours").await?;
    f.ran("2026-12-09", "S", 4, 30).await?;
    f.evaluate("2026-12-10").await?;
    assert_eq!(f.stop().await?, None);
    let events = f.events().await?;
    let text = events.first().ok_or("an event")?.2["text"].to_string();
    assert!(text.contains("Nothing was stopped."), "{text}");
    Ok(())
}

#[tokio::test]
async fn an_alert_says_that_queries_are_stopped_only_once_the_whole_amount_is_used() -> TestResult {
    let f = Fixture::new("workspace", "", "core_hours").await?;
    f.cancels().await?;
    f.set("UPDATE budgets SET thresholds = '{50,100}', forecast = false, anomaly = false WHERE id = $1")
        .await?;
    // 60 of 100: the alert of 50% stops nothing.
    f.ran("2026-12-08", "S", 10, 6).await?;
    f.evaluate("2026-12-10").await?;
    // 120 of 100.
    f.ran("2026-12-09", "S", 10, 6).await?;
    f.evaluate("2026-12-10").await?;
    let texts: Vec<String> = f
        .events()
        .await?
        .iter()
        .map(|(_, _, data)| data["text"].to_string())
        .collect();
    let [half, whole] = texts.as_slice() else {
        return Err(format!("two events: {texts:?}").into());
    };
    assert!(half.contains("Nothing is stopped yet."), "{half}");
    assert!(whole.contains("are stopped soon."), "{whole}");
    Ok(())
}

#[tokio::test]
async fn a_stop_is_confirmed_by_a_second_evaluation_minutes_later() -> TestResult {
    let f = Fixture::new("workspace", "", "core_hours").await?;
    f.cancels().await?;
    f.ran("2026-12-09", "S", 4, 30).await?;
    assert_eq!(f.evaluate("2026-12-10").await?, 1, "the threshold");
    assert_eq!(f.evaluate("2026-12-10").await?, 0, "seconds later");
    assert_eq!(f.stop().await?, Some(("2026-12-01".to_owned(), false)));

    f.five_minutes_later().await?;
    assert_eq!(f.evaluate("2026-12-10").await?, 1, "confirmed");
    assert_eq!(f.stop().await?, Some(("2026-12-01".to_owned(), true)));
    assert_eq!(f.evaluate("2026-12-10").await?, 0, "it says so once");
    let events = f.events().await?;
    let [_, (kind, 2, data)] = events.as_slice() else {
        return Err(format!("two events: {events:?}").into());
    };
    assert_eq!(kind, "budget.stop_started");
    assert_eq!(
        (&data["spent"], &data["amount"], &data["month"]),
        (&120.into(), &100.into(), &"2026-12".into())
    );

    // An evaluation makes it hold again after a pause.
    f.set("UPDATE budget_stops SET valid_until = now() - interval '1 minute' WHERE budget_id = $1")
        .await?;
    assert_eq!(f.stop().await?, Some(("2026-12-01".to_owned(), false)));
    assert_eq!(f.evaluate("2026-12-10").await?, 0);
    assert_eq!(f.stop().await?, Some(("2026-12-01".to_owned(), true)));
    Ok(())
}

#[tokio::test]
async fn two_replicas_confirm_a_stop_once() -> TestResult {
    let f = Fixture::new("workspace", "", "core_hours").await?;
    f.cancels().await?;
    f.ran("2026-12-09", "S", 4, 30).await?;
    f.evaluate("2026-12-10").await?;
    f.five_minutes_later().await?;
    let (one, two) = (f.job(), f.job());
    let today: Date = "2026-12-10".parse()?;
    let (a, b) = tokio::join!(
        one.evaluate_one(f.key, today),
        two.evaluate_one(f.key, today)
    );
    assert_eq!(a? + b?, 1);
    assert_eq!(
        f.sent().await?,
        ["budget.threshold_crossed", "budget.stop_started"]
    );
    Ok(())
}

#[tokio::test]
async fn an_hour_that_is_put_right_stops_nothing() -> TestResult {
    let f = Fixture::new("workspace", "", "core_hours").await?;
    f.cancels().await?;
    f.ran("2026-12-09", "S", 4, 30).await?;
    f.evaluate("2026-12-10").await?;
    f.set("UPDATE usage_day_sums SET quantity_us = quantity_us / 2 WHERE $1::uuid IS NOT NULL")
        .await?;
    assert_eq!(f.evaluate("2026-12-10").await?, 0);
    assert_eq!(f.stop().await?, None);
    assert_eq!(f.sent().await?, ["budget.threshold_crossed"]);
    Ok(())
}

#[tokio::test]
async fn a_stop_ends_with_its_counts_when_the_budget_is_no_longer_over() -> TestResult {
    let f = Fixture::new("workspace", "", "core_hours").await?;
    f.ran("2026-12-09", "S", 4, 30).await?;
    f.stopping("2026-12-10").await?;
    f.set(
        "UPDATE budget_stops SET cancelled = 3, failed = 1, not_cancellable = 2, last_cancel_at = now() \
         WHERE budget_id = $1",
    )
    .await?;
    f.set("UPDATE usage_day_sums SET quantity_us = quantity_us / 2 WHERE $1::uuid IS NOT NULL")
        .await?;
    assert_eq!(f.evaluate("2026-12-10").await?, 1);
    assert_eq!(f.stop().await?, None);
    let events = f.events().await?;
    let (kind, seq, data) = events.last().ok_or("an event")?;
    assert_eq!((kind.as_str(), *seq), ("budget.stop_ended", 3));
    assert_eq!(data["reason"], "not_over");
    assert_eq!(
        (
            &data["cancelled"],
            &data["failed"],
            &data["not_cancellable"]
        ),
        (&3.into(), &1.into(), &2.into())
    );
    assert!(data["stopping_since"].is_string() && data["last_cancel_at"].is_string());
    Ok(())
}

#[tokio::test]
async fn a_stop_ends_with_its_month() -> TestResult {
    let f = Fixture::new("workspace", "", "core_hours").await?;
    f.ran("2026-11-29", "S", 4, 30).await?;
    f.stopping("2026-11-30").await?;
    assert_eq!(f.evaluate("2026-12-01").await?, 1);
    assert_eq!(f.stop().await?, None);
    let events = f.events().await?;
    let (kind, _, data) = events.last().ok_or("an event")?;
    assert_eq!(kind, "budget.stop_ended");
    assert_eq!(
        (&data["reason"], &data["month"]),
        (&"month_ended".into(), &"2026-11".into())
    );
    Ok(())
}

#[tokio::test]
async fn the_month_before_alerts_but_stops_nothing() -> TestResult {
    let f = Fixture::new("workspace", "", "core_hours").await?;
    f.cancels().await?;
    f.ran("2026-11-30", "S", 4, 30).await?;
    assert_eq!(f.evaluate("2026-12-02").await?, 1);
    assert_eq!(f.sent().await?, ["budget.threshold_crossed"]);
    let events = f.events().await?;
    let [(_, _, data)] = events.as_slice() else {
        return Err(format!("one event: {events:?}").into());
    };
    let text = data["text"].to_string();
    assert!(text.contains("nothing is stopped for it now"), "{text}");
    assert_eq!(f.stop().await?, None);
    Ok(())
}

#[tokio::test]
async fn a_cost_that_cannot_be_worked_out_ends_the_stop() -> TestResult {
    let f = Fixture::new("workspace", "", "cost").await?;
    f.ran("2026-12-08", "S", 4, 50).await?;
    f.stopping("2026-12-10").await?;
    f.ran("2026-12-09", "L", 64, 1).await?;
    f.evaluate("2026-12-10").await?;
    assert_eq!(f.stop().await?, None);
    assert!(f.sent().await?.contains(&"budget.stop_ended".to_owned()));
    Ok(())
}

#[tokio::test]
async fn a_scope_that_is_gone_stops_nothing_and_its_alert_says_so() -> TestResult {
    let compute = Uuid::new_v4().to_string();
    let f = Fixture::new("compute", &compute, "core_hours").await?;
    f.cancels().await?;
    f.ran("2026-12-09", "S", 4, 30).await?;
    f.evaluate("2026-12-10").await?;
    assert_eq!(f.stop().await?, None);
    let events = f.events().await?;
    let text = events.first().ok_or("an event")?.2["text"].to_string();
    assert!(text.contains("Nothing is stopped: "), "{text}");
    assert!(!text.contains("stopped soon"), "{text}");
    Ok(())
}
