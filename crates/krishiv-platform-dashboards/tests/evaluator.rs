// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The alerts' evaluator on a real Postgres with statements and run-as answers of the test's: what starts, what is
//! refused, what an ended statement writes, and what a change of the alert in between does.

#![expect(
    clippy::unwrap_used,
    reason = "fakes and helpers whose failure is the test's own"
)]

use std::collections::BTreeMap;
use std::error::Error;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use http::HeaderValue;
use jiff::Timestamp;
use krishiv_platform_api::alert_statement::{
    AlertStatement, AlertStatementFuture, AlertStatements, Progress,
};
use krishiv_platform_api::run_as::{RunAs, RunAsFuture, RunAsKind, RunAsRefused};
use krishiv_platform_api::statement_read::ReadRows;
use krishiv_platform_dashboards::alert::{Alert, Condition, OnNoData, Operator, Reduce};
use krishiv_platform_dashboards::alert_store::{self, AlertChange, Saved};
use krishiv_platform_dashboards::document::DOCUMENT_VERSION;
use krishiv_platform_dashboards::evaluator::{
    AlertEvaluator, EvaluationSweep, KRISHIV_ALERT_RUN_AS_REFUSED,
};
use krishiv_platform_dashboards::saved_query::SavedQuery;
use krishiv_platform_dashboards::store;
use krishiv_platform_http::IfMatch;
use krishiv_platform_store::queue::housekeeping::{Step, Work};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{AlertId, PlatformId, StatementId};
use serde_json::json;
use tokio::sync::Barrier;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};
use uuid::Uuid;

#[path = "evaluator/mails.rs"]
mod mails;

type TestResult = Result<(), Box<dyn Error>>;
/// What must be in no row and no log line.
const MARKER: &str = "marker-7f3a";

type Hook = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Statements that only exist here. Every one that is looked at has the same progress.
#[derive(Default)]
struct Statements {
    submitted: Mutex<Vec<AlertStatement>>,
    inserted: Mutex<Vec<Uuid>>,
    cancelled: Mutex<Vec<Uuid>>,
    released: Mutex<Vec<Uuid>>,
    /// `None`: the store fails.
    progress: Mutex<Option<Progress>>,
    /// Runs once, before the next look answers.
    during_look: Mutex<Option<Hook>>,
    /// Runs once, in the next start's transaction: after the claim and before the commit.
    during_insert: Mutex<Option<Hook>>,
    looks: Mutex<usize>,
    /// The looks asked for before each submit.
    looks_before: Mutex<Vec<usize>>,
    /// The statements that no look answers about.
    stuck: Mutex<Vec<Uuid>>,
    no_compute: bool,
}

impl std::fmt::Debug for Statements {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Statements")
    }
}

fn broken() -> StoreError {
    StoreError::Refused(format!("the store does not answer {MARKER}"))
}

impl AlertStatements for Statements {
    fn compute<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _workspace_id: Uuid,
        _name: Option<&'a str>,
    ) -> AlertStatementFuture<'a, Option<Uuid>> {
        let compute = (!self.no_compute).then(|| Uuid::from_u128(7));
        Box::pin(async move { Ok(compute) })
    }

    fn insert<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        statement: &'a AlertStatement,
    ) -> AlertStatementFuture<'a, ()> {
        self.inserted.lock().unwrap().push(statement.id.as_uuid());
        let hook = self.during_insert.lock().unwrap().take();
        Box::pin(async move {
            if let Some(hook) = hook {
                hook.await;
            }
            Ok(())
        })
    }

    fn submit(&self, statement: AlertStatement) {
        let looks = *self.looks.lock().unwrap();
        self.looks_before.lock().unwrap().push(looks);
        self.submitted.lock().unwrap().push(statement);
    }

    fn look(&self, _: Uuid, _: Uuid, id: StatementId) -> AlertStatementFuture<'_, Progress> {
        *self.looks.lock().unwrap() += 1;
        let stuck = self.stuck.lock().unwrap().contains(&id.as_uuid());
        Box::pin(async move {
            if stuck {
                std::future::pending::<()>().await;
            }
            let hook = self.during_look.lock().unwrap().take();
            if let Some(hook) = hook {
                hook.await;
            }
            self.progress.lock().unwrap().clone().ok_or_else(broken)
        })
    }

    fn cancel(&self, _: Uuid, _: Uuid, id: StatementId) -> AlertStatementFuture<'_, ()> {
        self.cancelled.lock().unwrap().push(id.as_uuid());
        Box::pin(async { Ok(()) })
    }

    fn release(&self, _: Uuid, _: Uuid, id: StatementId) {
        self.released.lock().unwrap().push(id.as_uuid());
    }
}

/// The answer to "may it still run".
#[derive(Clone)]
enum Answer {
    Yes,
    No,
    Broken,
    /// No, said once this many have asked.
    Together(Arc<Barrier>),
    /// No, and the alert is turned off before the evaluator hears it.
    OffMeanwhile(Box<Store>, (Uuid, Uuid), Uuid),
}

struct Asked {
    answer: Mutex<Answer>,
    times: Mutex<u32>,
}

impl RunAs for Asked {
    fn at_save<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: Uuid,
        _principal: Uuid,
    ) -> RunAsFuture<'a, RunAsKind> {
        Box::pin(async { Ok(RunAsKind::Person) })
    }

    fn at_dispatch<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _set_by: Uuid,
        _principal: Uuid,
        _compute: Uuid,
    ) -> RunAsFuture<'a, ()> {
        Box::pin(async { Err(RunAsRefused::NotAllowed("not_the_question")) })
    }

    fn still<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        _principal: Uuid,
        _compute: Option<Uuid>,
    ) -> RunAsFuture<'a, ()> {
        let answer = self.answer.lock().unwrap().clone();
        *self.times.lock().unwrap() += 1;
        Box::pin(async move {
            match answer {
                Answer::Yes => return Ok(()),
                Answer::No => {}
                Answer::Broken => return Err(RunAsRefused::Store(broken())),
                Answer::Together(all) => {
                    all.wait().await;
                }
                Answer::OffMeanwhile(store, at, id) => {
                    // Ends the evaluator's transaction early: its lock on the alert would hold the change up.
                    sqlx::query("COMMIT").execute(&mut **tx).await.unwrap();
                    change(&store, at, id, OFF).await;
                }
            }
            Err(RunAsRefused::NotAllowed("no_use"))
        })
    }
}

/// Changes an alert at its current version, as its maker.
async fn change(store: &Store, at: (Uuid, Uuid), id: Uuid, change: AlertChange<'_>) {
    let mut tx = store.workspace(at.0, at.1).await.unwrap();
    let row = alert_store::get(&mut tx, at, id).await.unwrap().unwrap();
    let done = alert_store::update(&mut tx, at, id, &etag(row.version), change, row.run_as).await;
    assert!(done.unwrap());
    tx.commit().await.unwrap();
}

/// A workspace with the saved query `orders` at version 1, and an evaluator.
/// A workspace of the organization with the saved query `orders`; the query's id.
async fn workspace(store: &Store, at: (Uuid, Uuid), ana: Uuid) -> Result<Uuid, Box<dyn Error>> {
    let mut tx = store.organization(at.0).await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(at.1.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, $3, $3, $3, 'local', 'active')",
    )
    .bind(at.0)
    .bind(at.1)
    .bind(at.1.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = store.workspace(at.0, at.1).await?;
    let query = store::create(&mut tx, at, "orders", &query("SELECT 1 AS n"), ana, None)
        .await?
        .id;
    tx.commit().await?;
    Ok(query)
}

struct Ws {
    db: TestDb,
    at: (Uuid, Uuid),
    ana: Uuid,
    query: Uuid,
    statements: Arc<Statements>,
    run_as: Arc<Asked>,
    evaluator: AlertEvaluator,
    metrics: Arc<Metrics>,
}

impl Ws {
    async fn new() -> Result<Self, Box<dyn Error>> {
        Self::with(Statements::default()).await
    }

    async fn with(statements: Statements) -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let at = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(at.0).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(at.0)
            .execute(&mut *tx)
            .await?;
        let ana = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'ana', 'ana', 'ana@example.com', 'ana@example.com')",
        )
        .bind(at.0)
        .bind(ana)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let query = workspace(&db.store, at, ana).await?;
        let statements = Arc::new(statements);
        let run_as = Arc::new(Asked {
            answer: Mutex::new(Answer::Yes),
            times: Mutex::new(0),
        });
        let metrics = Arc::new(Metrics::new());
        let evaluator = AlertEvaluator::new(
            db.store.clone(),
            run_as.clone(),
            statements.clone(),
            metrics.clone(),
        );
        Ok(Self {
            db,
            at,
            ana,
            query,
            statements,
            run_as,
            evaluator,
            metrics,
        })
    }

    async fn tx(&self) -> TenantTx {
        self.db.store.workspace(self.at.0, self.at.1).await.unwrap()
    }

    /// An enabled alert that is due now.
    async fn due(&self, name: &str, document: &Alert) -> Uuid {
        let mut tx = self.tx().await;
        let saved = Saved {
            document,
            query_version: 1,
            note: None,
        };
        let id = alert_store::create(&mut tx, self.at, name, saved, self.ana)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        self.again(id).await;
        id
    }

    /// Makes the alert due.
    async fn again(&self, id: Uuid) {
        self.sql(
            "UPDATE alert_states SET next_due_at = now() - interval '1 second' WHERE alert_id = $1",
            id,
        )
        .await;
    }

    async fn sql(&self, sql: &'static str, id: Uuid) {
        let mut tx = self.tx().await;
        sqlx::query(sql).bind(id).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn change(&self, id: Uuid, to: AlertChange<'_>) {
        change(&self.db.store, self.at, id, to).await;
    }

    fn answer(&self, answer: Answer) {
        *self.run_as.answer.lock().unwrap() = answer;
    }

    fn progress(&self, progress: Progress) {
        *self.statements.progress.lock().unwrap() = Some(progress);
    }

    fn submitted(&self) -> Vec<AlertStatement> {
        self.statements.submitted.lock().unwrap().clone()
    }

    fn cancelled(&self) -> Vec<Uuid> {
        self.statements.cancelled.lock().unwrap().clone()
    }

    fn released(&self) -> Vec<Uuid> {
        self.statements.released.lock().unwrap().clone()
    }

    /// One pass of the housekeeping loop.
    async fn pass(&self) {
        let mut tx = self.db.store.cross_organization().await.unwrap();
        let step = self.evaluator.run(&mut tx, Timestamp::now()).await;
        assert_eq!(step.unwrap(), Step::Done);
        tx.commit().await.unwrap();
    }

    /// The value of a series of the dashboards' metrics.
    fn metric(&self, series: &str) -> Option<String> {
        let text = self.metrics.render();
        let series = format!("krishiv_platform_dashboards_{series} ");
        text.lines()
            .find_map(|line| line.strip_prefix(&series))
            .map(str::to_owned)
    }

    /// One whole evaluation that ends as `progress`.
    async fn evaluate(&self, id: Uuid, progress: Progress) -> Standing {
        self.again(id).await;
        self.pass().await;
        self.progress(progress);
        self.pass().await;
        self.standing(id).await
    }

    async fn standing(&self, id: Uuid) -> Standing {
        let mut tx = self.tx().await;
        let (state, firing, claimed, due_in) = sqlx::query_as(
            "SELECT state, firing, statement_id IS NOT NULL, \
                    round(extract(epoch FROM next_due_at - now()) / 60)::bigint \
             FROM alert_states WHERE alert_id = $1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        Standing {
            state,
            firing,
            claimed,
            due_in,
        }
    }

    /// The alert's events, the oldest first: what each is about, and whether it is open.
    async fn events(&self, id: Uuid) -> Vec<(String, bool)> {
        let mut tx = self.tx().await;
        sqlx::query_as(
            "SELECT subject_kind, resolved_at IS NULL FROM alert_events \
             WHERE kind = 'chart' AND rule_id = $1 AND subject_id = $1 AND rule_name <> '' AND figures = '{}' \
             ORDER BY id",
        )
        .bind(AlertId::from_uuid(id).to_string())
        .fetch_all(&mut *tx)
        .await
        .unwrap()
    }

    /// Deletes the alert at version 1.
    async fn delete(&self, id: Uuid) {
        let mut tx = self.tx().await;
        let done = alert_store::delete(&mut tx, self.at, id, &etag(1)).await;
        assert!(done.unwrap());
        tx.commit().await.unwrap();
    }

    /// The evaluations' state, error class and number, the oldest first.
    async fn evaluations(&self, id: Uuid) -> Vec<(String, Option<String>, Option<f64>)> {
        let mut tx = self.tx().await;
        let mut rows = alert_store::evaluations(&mut tx, self.at, id, None, 100)
            .await
            .unwrap();
        rows.reverse();
        rows.into_iter()
            .map(|row| (row.state, row.error_class, row.observed))
            .collect()
    }
}

/// An alert's state row.
#[derive(Debug, PartialEq)]
struct Standing {
    state: String,
    firing: bool,
    claimed: bool,
    /// Minutes.
    due_in: Option<i64>,
}

impl Standing {
    fn is(&self, state: &str, firing: bool) -> bool {
        self.state == state && self.firing == firing && !self.claimed
    }
}

const ON: AlertChange<'static> = AlertChange {
    saved: None,
    enabled: Some(true),
    recipients: None,
};
const OFF: AlertChange<'static> = AlertChange {
    saved: None,
    enabled: Some(false),
    recipients: None,
};

fn etag(version: u64) -> IfMatch {
    let value = HeaderValue::from_str(&format!("\"{version}\"")).unwrap();
    IfMatch::parse(Some(&value)).unwrap()
}

fn query(sql: &str) -> SavedQuery {
    SavedQuery {
        version: DOCUMENT_VERSION,
        title: "Orders".to_owned(),
        description: String::new(),
        sql: sql.to_owned(),
        compute: None,
        parameters: Vec::new(),
    }
}

/// Holds when the first `n` is under 10.
fn alert() -> Alert {
    Alert {
        version: DOCUMENT_VERSION,
        title: "Too few orders".to_owned(),
        saved_query: "orders".to_owned(),
        parameters: BTreeMap::new(),
        condition: Condition::Threshold {
            column: "n".to_owned(),
            reduce: Reduce::First,
            operator: Operator::Lt,
            threshold: 10.0,
        },
        every_minutes: 60,
        for_seconds: 0,
        on_no_data: OnNoData::NoData,
        panel: None,
        destinations: Vec::new(),
    }
}

fn rows(n: Option<i64>) -> Progress {
    Progress::Rows(ReadRows {
        columns: vec!["n".to_owned()],
        rows: n.into_iter().map(|n| vec![json!(n)]).collect(),
        whole: true,
    })
}

fn failed(class: &str) -> Progress {
    Progress::Failed {
        class: class.to_owned(),
    }
}

#[tokio::test]
async fn a_due_alert_runs_its_kept_query_as_its_run_as_principal() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    // The saved query moves on; the alert runs what was saved with it.
    let mut tx = ws.tx().await;
    let moved = query("SELECT * FROM salaries");
    store::save(
        &mut tx,
        ws.at,
        ws.query,
        &IfMatch::default(),
        &moved,
        ws.ana,
        None,
    )
    .await?;
    tx.commit().await?;

    ws.pass().await;
    let submitted = ws.submitted();
    assert_eq!(submitted.len(), 1);
    let statement = &submitted[0];
    assert_eq!(statement.statement.text, "SELECT 1 AS n");
    assert_eq!((statement.org_id, statement.workspace_id), ws.at);
    assert_eq!(
        (statement.principal, statement.compute),
        (ws.ana, Uuid::from_u128(7))
    );
    assert_eq!(
        *ws.statements.inserted.lock().unwrap(),
        [statement.id.as_uuid()]
    );
    let now = ws.standing(id).await;
    assert_eq!((now.claimed, now.due_in), (true, Some(60)));

    // While it runs, and even when it is due again, nothing else starts.
    ws.progress(Progress::Running);
    ws.again(id).await;
    ws.pass().await;
    assert_eq!(ws.submitted().len(), 1);

    ws.progress(rows(Some(3)));
    ws.sql(
        "UPDATE alert_states SET next_due_at = now() + interval '1 hour' WHERE alert_id = $1",
        id,
    )
    .await;
    ws.pass().await;
    assert!(ws.standing(id).await.is("triggered", true));
    assert_eq!(
        ws.evaluations(id).await,
        [("triggered".to_owned(), None, Some(3.0))]
    );
    assert_eq!(ws.submitted().len(), 1);
    Ok(())
}

#[tokio::test]
async fn two_passes_at_once_start_one_statement() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    tokio::join!(ws.pass(), ws.pass());
    assert_eq!(ws.submitted().len(), 1);
    assert!(ws.standing(id).await.claimed);
    Ok(())
}

#[tokio::test]
async fn at_most_four_run_at_a_time_in_a_workspace() -> TestResult {
    let ws = Ws::new().await?;
    for n in 0..6 {
        ws.due(&format!("alert_{n}"), &alert()).await;
    }
    ws.progress(Progress::Running);
    ws.pass().await;
    ws.pass().await;
    assert_eq!(ws.submitted().len(), 4);
    ws.progress(rows(Some(30)));
    ws.pass().await;
    assert_eq!(ws.submitted().len(), 6);
    Ok(())
}

#[tokio::test]
async fn a_refused_run_as_starts_nothing_and_is_asked_again_a_period_later() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    ws.answer(Answer::No);
    ws.pass().await;
    ws.pass().await;
    assert_eq!(*ws.run_as.times.lock().unwrap(), 1);
    let now = ws.standing(id).await;
    assert!(now.is("error", false), "{now:?}");
    assert_eq!(now.due_in, Some(60));
    let refused = (
        "error".to_owned(),
        Some(KRISHIV_ALERT_RUN_AS_REFUSED.to_owned()),
        None,
    );
    assert_eq!(ws.evaluations(id).await, std::slice::from_ref(&refused));
    assert!(ws.submitted().is_empty());
    assert!(ws.statements.inserted.lock().unwrap().is_empty());

    // It is counted and recorded like any other denied run.
    let mut tx = ws.tx().await;
    let counted: i64 = sqlx::query_scalar(
        "SELECT sum(count)::bigint FROM audit_denial_counts WHERE action = 'compute.run'",
    )
    .fetch_one(&mut *tx)
    .await?;
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_records WHERE action = 'compute.run'")
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!((counted, recorded), (1, 1));
    tx.rollback().await?;

    ws.answer(Answer::Yes);
    ws.again(id).await;
    ws.pass().await;
    assert_eq!(ws.submitted().len(), 1);
    Ok(())
}

#[tokio::test]
async fn two_workers_that_were_both_told_no_write_one_evaluation() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    ws.answer(Answer::Together(Arc::new(Barrier::new(2))));
    tokio::join!(ws.pass(), ws.pass());
    assert_eq!(*ws.run_as.times.lock().unwrap(), 2);
    assert_eq!(ws.evaluations(id).await.len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_alert_turned_off_before_the_refusal_is_written_stays_off() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    ws.answer(Answer::OffMeanwhile(
        Box::new(ws.db.store.clone()),
        ws.at,
        id,
    ));
    ws.pass().await;
    let now = ws.standing(id).await;
    assert!(now.is("pending", false), "{now:?}");
    assert_eq!(now.due_in, None);
    assert!(ws.evaluations(id).await.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_store_that_fails_at_the_question_writes_nothing() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    ws.answer(Answer::Broken);
    ws.pass().await;
    assert_eq!(ws.standing(id).await.due_in, Some(0));
    assert!(ws.evaluations(id).await.is_empty());
    ws.answer(Answer::Yes);
    ws.pass().await;
    assert_eq!(ws.submitted().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_workspace_without_a_compute_is_an_error_of_its_class() -> TestResult {
    let ws = Ws::with(Statements {
        no_compute: true,
        ..Statements::default()
    })
    .await?;
    let id = ws.due("few_orders", &alert()).await;
    ws.pass().await;
    let class = Some("KRISHIV_COMPUTE_NOT_FOUND".to_owned());
    assert_eq!(
        ws.evaluations(id).await,
        [("error".to_owned(), class, None)]
    );
    assert_eq!(*ws.run_as.times.lock().unwrap(), 0);
    Ok(())
}

#[tokio::test]
async fn only_an_evaluation_that_sees_the_end_stops_the_alert_firing() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    // An error before it ever triggered does not make it fire.
    assert!(
        ws.evaluate(id, failed("TABLE_OR_VIEW_NOT_FOUND"))
            .await
            .is("error", false)
    );
    assert!(ws.evaluate(id, rows(Some(3))).await.is("triggered", true));
    assert!(
        ws.evaluate(id, failed("DIVIDE_BY_ZERO"))
            .await
            .is("error", true)
    );
    assert!(ws.evaluate(id, rows(Some(3))).await.is("triggered", true));
    assert!(ws.evaluate(id, rows(None)).await.is("no_data", true));
    assert!(ws.evaluate(id, rows(Some(3))).await.is("triggered", true));
    assert!(ws.evaluate(id, rows(Some(30))).await.is("ok", false));
    let kept = ws.evaluations(id).await;
    assert_eq!(kept.len(), 7);
    assert_eq!(kept[2].1.as_deref(), Some("DIVIDE_BY_ZERO"));
    Ok(())
}

#[tokio::test]
async fn the_metrics_count_what_was_kept_and_started() -> TestResult {
    let ws = Ws::new().await?;
    let evaluated =
        |state: &str| ws.metric(&format!("alert_evaluations_total{{result=\"{state}\"}}"));
    ws.pass().await;
    assert_eq!(ws.metric("alerts_firing").as_deref(), Some("0"));

    let id = ws.due("few_orders", &alert()).await;
    ws.sql(
        "UPDATE alert_states SET next_due_at = now() - interval '2 minutes' WHERE alert_id = $1",
        id,
    )
    .await;
    ws.pass().await;
    assert_eq!(
        ws.metric("alert_start_delay_seconds_count").as_deref(),
        Some("1")
    );
    assert_eq!(
        ws.metric("alert_start_delay_seconds_bucket{le=\"60\"}")
            .as_deref(),
        Some("0")
    );
    assert_eq!(
        ws.metric("alert_start_delay_seconds_bucket{le=\"300\"}")
            .as_deref(),
        Some("1")
    );
    assert_eq!(evaluated("triggered"), None);
    ws.progress(rows(Some(3)));
    ws.pass().await;
    assert_eq!(evaluated("triggered").as_deref(), Some("1"));
    assert_eq!(ws.metric("alerts_firing").as_deref(), Some("1"));

    // A refusal is an evaluation and no start.
    ws.answer(Answer::No);
    ws.again(id).await;
    ws.pass().await;
    assert_eq!(evaluated("error").as_deref(), Some("1"));
    assert_eq!(
        ws.metric("alert_start_delay_seconds_count").as_deref(),
        Some("1")
    );
    assert_eq!(ws.metric("alerts_firing").as_deref(), Some("1"));

    // The result of an alert that changed meanwhile is dropped, so it is not counted.
    ws.answer(Answer::Yes);
    ws.again(id).await;
    ws.pass().await;
    ws.change(id, OFF).await;
    ws.pass().await;
    assert_eq!(evaluated("triggered").as_deref(), Some("1"));
    assert_eq!(ws.metric("alerts_firing").as_deref(), Some("0"));
    assert!(!ws.metrics.render().contains(&ws.at.0.to_string()));
    Ok(())
}

#[tokio::test]
async fn an_evaluation_past_its_time_is_cancelled() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    ws.pass().await;
    ws.progress(Progress::Running);
    ws.sql(
        "UPDATE alert_states SET started_at = now() - interval '16 minutes' WHERE alert_id = $1",
        id,
    )
    .await;
    ws.pass().await;
    assert_eq!(ws.cancelled(), [ws.submitted()[0].id.as_uuid()]);
    let class = Some("KRISHIV_ALERT_TIMED_OUT".to_owned());
    assert_eq!(
        ws.evaluations(id).await,
        [("error".to_owned(), class, None)]
    );
    assert!(ws.standing(id).await.is("error", false));
    Ok(())
}

#[tokio::test]
async fn a_statement_is_released_once_its_evaluation_is_kept() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    ws.pass().await;
    ws.progress(Progress::Running);
    ws.pass().await;
    assert!(ws.released().is_empty(), "it still runs");
    ws.progress(rows(Some(3)));
    ws.pass().await;
    assert_eq!(ws.evaluations(id).await.len(), 1);
    assert_eq!(ws.released(), [ws.submitted()[0].id.as_uuid()]);
    Ok(())
}

#[tokio::test]
async fn a_statement_that_cannot_be_looked_at_keeps_its_claim() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    ws.pass().await;
    // No progress is set: the look fails.
    ws.pass().await;
    assert!(ws.standing(id).await.claimed);
    assert!(ws.evaluations(id).await.is_empty());
    assert!(ws.released().is_empty());
    Ok(())
}

/// As many workspaces as a pass handles at a time, each with a statement that does not answer, and one more.
#[tokio::test]
async fn what_is_due_starts_before_any_statement_is_looked_at() -> TestResult {
    let mut ws = Ws::new().await?;
    for _ in 0..4 {
        ws.due("slow", &alert()).await;
        ws.pass().await;
        ws.at.1 = Uuid::new_v4();
        workspace(&ws.db.store, ws.at, ws.ana).await?;
        ws.progress(Progress::Running);
    }
    *ws.statements.stuck.lock().unwrap() = ws.submitted().iter().map(|s| s.id.as_uuid()).collect();
    *ws.statements.looks.lock().unwrap() = 0;
    ws.due("quick", &alert()).await;
    ws.pass().await;
    assert_eq!(ws.submitted().len(), 5);
    assert_eq!(ws.statements.looks_before.lock().unwrap()[4], 0);
    assert_eq!(*ws.statements.looks.lock().unwrap(), 4);
    Ok(())
}

/// A pass that is about to commit the fourth evaluation while another one counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_passes_at_once_stay_within_four() -> TestResult {
    let ws = Ws::new().await?;
    for n in 0..3 {
        ws.due(&format!("alert_{n}"), &alert()).await;
    }
    ws.pass().await;
    ws.progress(Progress::Running);
    // The second pass takes `earlier` first, so only the count is between the two.
    let earlier = ws.due("earlier", &alert()).await;
    let later = ws.due("later", &alert()).await;
    ws.sql(
        "UPDATE alert_states SET next_due_at = now() + interval '1 hour' WHERE alert_id = $1",
        earlier,
    )
    .await;
    let (store, evaluator) = (ws.db.store.clone(), ws.evaluator.clone());
    let (at, statements) = (ws.at, Arc::clone(&ws.statements));
    let second = Arc::new(Mutex::new(None));
    let kept = Arc::clone(&second);
    *ws.statements.during_insert.lock().unwrap() = Some(Box::pin(async move {
        let mut tx = store.workspace(at.0, at.1).await.unwrap();
        sqlx::query(
            "UPDATE alert_states SET next_due_at = now() - interval '1 hour' WHERE alert_id = $1",
        )
        .bind(earlier)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let of = store.clone();
        *kept.lock().unwrap() = Some(tokio::spawn(async move {
            let mut tx = of.cross_organization().await.unwrap();
            evaluator.run(&mut tx, Timestamp::now()).await.unwrap();
            tx.commit().await.unwrap();
        }));
        // Until the second pass waits for the lock, or has started a statement without it.
        let mut there = false;
        for _ in 0..500 {
            let mut tx = store.workspace(at.0, at.1).await.unwrap();
            let waits: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))",
            )
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            there = waits || statements.inserted.lock().unwrap().len() > 4;
            if there {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(there, "the second pass did not get to its count");
    }));
    ws.pass().await;
    let second = second.lock().unwrap().take().ok_or("no second pass")?;
    second.await?;
    assert_eq!(ws.submitted().len(), 4);
    assert!(ws.standing(later).await.claimed);
    assert!(!ws.standing(earlier).await.claimed);
    Ok(())
}

/// Two that do not answer, so one after the other they would take the whole pass.
#[tokio::test]
async fn statements_that_do_not_answer_hold_up_no_other_alert() -> TestResult {
    let ws = Ws::new().await?;
    let slow = [
        ws.due("slow_1", &alert()).await,
        ws.due("slow_2", &alert()).await,
    ];
    ws.pass().await;
    let stuck = ws.submitted().iter().map(|s| s.id.as_uuid()).collect();
    let quick = ws.due("quick", &alert()).await;
    ws.pass().await;
    assert_eq!(ws.submitted().len(), 3);

    *ws.statements.stuck.lock().unwrap() = stuck;
    ws.progress(rows(Some(3)));
    let next = [
        ws.due("next_1", &alert()).await,
        ws.due("next_2", &alert()).await,
        ws.due("next_3", &alert()).await,
    ];
    ws.pass().await;
    // The quick one's result is kept and what is due starts, in the same pass.
    assert!(ws.standing(quick).await.is("triggered", true));
    let mut started = 0;
    for id in next {
        started += u32::from(ws.standing(id).await.claimed);
    }
    assert_eq!(started, 2, "the two without an answer count as running");
    for id in slow {
        assert!(ws.standing(id).await.claimed);
        assert!(ws.evaluations(id).await.is_empty());
    }
    Ok(())
}

/// A save with another threshold.
fn stricter() -> Alert {
    let mut document = alert();
    document.condition = Condition::Threshold {
        column: "n".to_owned(),
        reduce: Reduce::First,
        operator: Operator::Lt,
        threshold: 2.0,
    };
    document
}

fn save(document: &Alert) -> AlertChange<'_> {
    AlertChange {
        saved: Some(Saved {
            document,
            query_version: 1,
            note: None,
        }),
        enabled: None,
        recipients: None,
    }
}

#[tokio::test]
async fn a_change_during_an_evaluation_drops_its_result() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    let document = stricter();
    for (n, to) in [save(&document), OFF].into_iter().enumerate() {
        ws.again(id).await;
        ws.pass().await;
        let statement = ws.submitted()[n].id.as_uuid();
        ws.sql(
            "UPDATE alert_states SET next_due_at = now() + interval '1 hour' WHERE alert_id = $1",
            id,
        )
        .await;
        ws.change(id, to).await;
        ws.progress(rows(Some(3)));
        ws.pass().await;
        assert_eq!(ws.cancelled().last(), Some(&statement));
        assert_eq!(ws.released().last(), Some(&statement));
        assert!(ws.standing(id).await.is("pending", false));
        assert!(ws.evaluations(id).await.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn a_save_while_the_result_is_read_keeps_the_alert_pending() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    ws.pass().await;
    ws.progress(rows(Some(3)));
    let (store, at) = (ws.db.store.clone(), ws.at);
    *ws.statements.during_look.lock().unwrap() = Some(Box::pin(async move {
        change(&store, at, id, save(&stricter())).await;
    }));
    ws.pass().await;
    assert!(ws.standing(id).await.is("pending", false) || ws.submitted().len() == 2);
    assert!(ws.evaluations(id).await.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_alert_that_is_off_or_deleted_is_not_due() -> TestResult {
    let ws = Ws::new().await?;
    let off = ws.due("off", &alert()).await;
    let deleted = ws.due("deleted", &alert()).await;
    ws.change(off, OFF).await;
    let mut tx = ws.tx().await;
    assert!(alert_store::delete(&mut tx, ws.at, deleted, &etag(1)).await?);
    tx.commit().await?;
    ws.pass().await;
    assert_eq!(*ws.run_as.times.lock().unwrap(), 0);
    assert!(ws.submitted().is_empty());

    ws.change(off, ON).await;
    ws.again(off).await;
    ws.pass().await;
    assert_eq!(ws.submitted().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_save_a_switch_off_or_a_delete_ends_the_firing() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    let document = stricter();
    for to in [save(&document), OFF] {
        ws.sql(
            "UPDATE alert_states SET state = 'triggered', firing = true WHERE alert_id = $1",
            id,
        )
        .await;
        ws.change(id, to).await;
        assert!(ws.standing(id).await.is("pending", false));
    }
    let deleted = ws.due("deleted", &alert()).await;
    ws.sql(
        "UPDATE alert_states SET state = 'triggered', firing = true WHERE alert_id = $1",
        deleted,
    )
    .await;
    let mut tx = ws.tx().await;
    assert!(alert_store::delete(&mut tx, ws.at, deleted, &etag(1)).await?);
    tx.commit().await?;
    assert!(ws.standing(deleted).await.is("pending", false));
    Ok(())
}

#[tokio::test]
async fn evaluations_past_thirty_days_are_swept() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    ws.evaluate(id, rows(Some(30))).await;
    ws.sql(
        "UPDATE alert_evaluations SET started_at = now() - interval '31 days', \
                ended_at = now() - interval '31 days' WHERE alert_id = $1",
        id,
    )
    .await;
    ws.evaluate(id, rows(Some(3))).await;
    let sweep = EvaluationSweep::new(ws.db.store.clone());
    let mut tx = ws.db.store.cross_organization().await?;
    assert_eq!(sweep.run(&mut tx, Timestamp::now()).await?, Step::Done);
    tx.commit().await?;
    let kept = ws.evaluations(id).await;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].0, "triggered");
    Ok(())
}

fn event(subject: &str, open: bool) -> (String, bool) {
    (subject.to_owned(), open)
}

#[tokio::test]
async fn an_event_is_open_from_the_trigger_to_the_end() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    ws.evaluate(id, rows(Some(30))).await;
    ws.evaluate(id, failed("DIVIDE_BY_ZERO")).await;
    assert!(ws.events(id).await.is_empty());
    // One event however often it is seen, and neither an error nor no data ends it.
    for progress in [
        rows(Some(3)),
        rows(Some(3)),
        failed("DIVIDE_BY_ZERO"),
        rows(None),
        rows(Some(3)),
    ] {
        ws.evaluate(id, progress).await;
        assert_eq!(ws.events(id).await, [event("alert", true)]);
    }
    ws.evaluate(id, rows(Some(30))).await;
    assert_eq!(ws.events(id).await, [event("alert", false)]);
    ws.evaluate(id, rows(Some(3))).await;
    assert_eq!(
        ws.events(id).await,
        [event("alert", false), event("alert", true)]
    );
    Ok(())
}

#[tokio::test]
async fn a_condition_that_must_hold_longer_has_no_event_yet() -> TestResult {
    let ws = Ws::new().await?;
    let mut document = alert();
    document.for_seconds = 3_600;
    let id = ws.due("few_orders", &document).await;
    assert!(ws.evaluate(id, rows(Some(3))).await.state != "triggered");
    assert!(ws.events(id).await.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_refused_run_as_has_an_event_of_its_own_until_it_may_run() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    ws.evaluate(id, rows(Some(3))).await;
    ws.answer(Answer::No);
    for _ in 0..2 {
        ws.again(id).await;
        ws.pass().await;
        assert_eq!(
            ws.events(id).await,
            [event("alert", true), event("alert_run_as", true)]
        );
    }
    // It may run again: this ends, and what fires still does.
    ws.answer(Answer::Yes);
    ws.again(id).await;
    ws.pass().await;
    assert_eq!(
        ws.events(id).await,
        [event("alert", true), event("alert_run_as", false)]
    );
    Ok(())
}

#[tokio::test]
async fn two_workers_that_were_both_told_no_open_one_event() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    ws.answer(Answer::Together(Arc::new(Barrier::new(2))));
    tokio::join!(ws.pass(), ws.pass());
    assert_eq!(ws.events(id).await, [event("alert_run_as", true)]);
    Ok(())
}

#[tokio::test]
async fn a_workspace_without_a_compute_opens_no_event() -> TestResult {
    let ws = Ws::with(Statements {
        no_compute: true,
        ..Statements::default()
    })
    .await?;
    let id = ws.due("few_orders", &alert()).await;
    ws.pass().await;
    assert!(ws.standing(id).await.is("error", false));
    assert!(ws.events(id).await.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_change_of_the_alert_closes_its_events_and_a_delete_removes_them() -> TestResult {
    let ws = Ws::new().await?;
    let both = async |name: &str| {
        let id = ws.due(name, &alert()).await;
        ws.answer(Answer::Yes);
        ws.evaluate(id, rows(Some(3))).await;
        ws.answer(Answer::No);
        ws.again(id).await;
        ws.pass().await;
        let open = [event("alert", true), event("alert_run_as", true)];
        assert_eq!(ws.events(id).await, open, "{name}");
        id
    };
    let closed = [event("alert", false), event("alert_run_as", false)];

    let other = both("other").await;
    let saved = both("saved").await;
    ws.change(saved, save(&stricter())).await;
    assert_eq!(ws.events(saved).await, closed);
    let off = both("off").await;
    ws.change(off, OFF).await;
    assert_eq!(ws.events(off).await, closed);
    // The same question under whoever saved it: it still fires.
    let same = both("same").await;
    ws.change(same, save(&alert())).await;
    assert_eq!(
        ws.events(same).await,
        [event("alert", true), event("alert_run_as", false)]
    );
    let deleted = both("deleted").await;
    ws.delete(deleted).await;
    assert!(ws.events(deleted).await.is_empty());
    // None of it touched another alert's.
    assert_eq!(
        ws.events(other).await,
        [event("alert", true), event("alert_run_as", true)]
    );
    Ok(())
}

#[tokio::test]
async fn events_that_closed_thirty_days_ago_are_swept() -> TestResult {
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    for n in [3, 30, 3, 30, 3] {
        ws.evaluate(id, rows(Some(n))).await;
    }
    let closed = event("alert", false);
    assert_eq!(
        ws.events(id).await,
        [closed.clone(), closed.clone(), event("alert", true)]
    );
    // The oldest closed 31 days ago; the open one is older than that and stays.
    ws.sql(
        "UPDATE alert_events SET fired_at = now() - interval '40 days', \
                resolved_at = CASE WHEN resolved_at IS NULL THEN NULL ELSE now() - interval '31 days' END \
         WHERE $1::uuid IS NOT NULL \
           AND id <> (SELECT max(id) FROM alert_events WHERE resolved_at IS NOT NULL)",
        id,
    )
    .await;
    let sweep = EvaluationSweep::new(ws.db.store.clone());
    let mut tx = ws.db.store.cross_organization().await?;
    assert_eq!(sweep.run(&mut tx, Timestamp::now()).await?, Step::Done);
    tx.commit().await?;
    assert_eq!(ws.events(id).await, [closed, event("alert", true)]);
    Ok(())
}

/// Every event's fields, as text.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<String>>);

impl<S: tracing::Subscriber> Layer<S> for Log {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        event.record(&mut Line(&mut self.0.lock().unwrap()));
    }
}

struct Line<'a>(&'a mut String);

impl Visit for Line<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!("{}={value:?}\n", field.name()));
    }
}

#[tokio::test]
async fn no_row_query_text_or_message_is_kept_or_logged() -> TestResult {
    let log = Log::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(log.clone()));
    let ws = Ws::new().await?;
    let id = ws.due("few_orders", &alert()).await;
    let result = Progress::Rows(ReadRows {
        columns: vec!["n".to_owned(), MARKER.to_owned()],
        rows: vec![vec![json!(3), json!(MARKER)]],
        whole: true,
    });
    assert!(ws.evaluate(id, result).await.is("triggered", true));
    // A value that is no number, in the column the condition reads.
    let text = Progress::Rows(ReadRows {
        columns: vec!["n".to_owned()],
        rows: vec![vec![json!(MARKER)]],
        whole: true,
    });
    assert!(ws.evaluate(id, text).await.is("error", true));
    ws.answer(Answer::No);
    ws.again(id).await;
    ws.pass().await;
    // The last look fails with the marker in its message.
    ws.answer(Answer::Yes);
    *ws.statements.progress.lock().unwrap() = None;
    ws.again(id).await;
    ws.pass().await;
    ws.pass().await;

    let mut tx = ws.tx().await;
    let kept: String = sqlx::query_scalar(
        "SELECT string_agg(kept, ' ') FROM ( \
             SELECT to_jsonb(s)::text AS kept FROM alert_states s \
             UNION ALL SELECT to_jsonb(e)::text FROM alert_evaluations e \
             UNION ALL SELECT to_jsonb(c)::text FROM audit_denial_counts c \
             UNION ALL SELECT to_jsonb(r)::text FROM audit_records r) AS every",
    )
    .fetch_one(&mut *tx)
    .await?;
    let logged = log.0.lock().unwrap().clone();
    // Both were looked at: what ought to be there is.
    assert!(kept.contains(KRISHIV_ALERT_RUN_AS_REFUSED), "{kept}");
    assert!(logged.contains("the store refused an input"), "{logged}");
    for secret in [MARKER, "SELECT 1 AS n"] {
        assert!(!kept.contains(secret), "{kept}");
        assert!(!logged.contains(secret), "{logged}");
    }
    Ok(())
}
