// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The work that stops the queries of a used-up budget (CO-1) against a migrated Postgres and a scripted engine:
//! what it cancels and what it leaves alone, each change of the budget on the way, two workers, and that the audit
//! record and the history's reason come once and only for a cancel that was the budget's.

use std::error::Error;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::statement_api::{
    BudgetStops, CancelAnswer, NoAnswer, PageLimits, PageRead, Progress, ResultTypes,
    StatementEngine, Submission, Submitted, Target,
};
use krishiv_platform_computes::statements::{self, End, Owner};
use krishiv_platform_engine_client::load::LoadPlan;
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work as _};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{BudgetId, PlatformId as _, StatementId};
use sqlx::Connection as _;
use tokio::sync::Semaphore;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Default)]
struct Script {
    /// The answer to a cancel; `None` is no answer.
    cancel: Option<CancelAnswer>,
    progress: Option<Progress>,
    /// The sessions of the statements a cancel was asked for.
    asked: Vec<Uuid>,
}

struct Engine {
    script: Mutex<Script>,
    /// One permit for each cancel that has arrived.
    arrived: Semaphore,
    /// A cancel takes a permit before it answers.
    gate: Semaphore,
}

impl Engine {
    fn new(cancel: Option<CancelAnswer>) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(Script {
                cancel,
                ..Script::default()
            }),
            arrived: Semaphore::new(0),
            gate: Semaphore::new(10_000),
        })
    }

    /// Holds every cancel until [`Self::open`].
    fn held(cancel: Option<CancelAnswer>) -> Arc<Self> {
        let engine = Self::new(cancel);
        engine.gate.forget_permits(10_000);
        engine
    }

    fn open(&self) {
        self.gate.add_permits(10_000);
    }

    fn script(&self) -> MutexGuard<'_, Script> {
        self.script.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn asked(&self) -> usize {
        self.script().asked.len()
    }
}

impl StatementEngine for Engine {
    fn takes_writes<'a>(&'a self, _: &'a Target) -> BoxFuture<'a, Result<bool, NoAnswer>> {
        Box::pin(async { Ok(true) })
    }

    fn submit<'a>(&'a self, _: &'a Submission) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        Box::pin(async { Err(NoAnswer("no submit here".into())) })
    }

    fn submit_load<'a>(
        &'a self,
        _: &'a Target,
        _: LoadPlan,
    ) -> BoxFuture<'a, Result<Submitted, NoAnswer>> {
        Box::pin(async { Err(NoAnswer("no load is sent here".into())) })
    }

    fn progress<'a>(
        &'a self,
        _: &'a Target,
        _: Duration,
    ) -> BoxFuture<'a, Result<Progress, NoAnswer>> {
        Box::pin(async move {
            self.script()
                .progress
                .clone()
                .ok_or_else(|| NoAnswer("down".into()))
        })
    }

    fn page<'a>(
        &'a self,
        _: &'a Target,
        _: Option<&'a str>,
        _: Option<&'a ResultTypes>,
        _: PageLimits,
    ) -> BoxFuture<'a, Result<PageRead, NoAnswer>> {
        Box::pin(async { Err(NoAnswer("no pages here".into())) })
    }

    fn release<'a>(&'a self, _: &'a Target) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn cancel<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<CancelAnswer, NoAnswer>> {
        Box::pin(async move {
            self.script().asked.push(target.session_id);
            self.arrived.add_permits(1);
            if let Ok(permit) = self.gate.acquire().await {
                permit.forget();
            }
            self.script().cancel.ok_or_else(|| NoAnswer("down".into()))
        })
    }
}

/// A clock reading in whole microseconds (the store's unit), `by` seconds from now.
fn at(by: i64) -> Result<Timestamp, Box<dyn Error>> {
    let now = Timestamp::from_microsecond(Timestamp::now().as_microsecond())?;
    Ok(now.checked_add(SignedDuration::from_secs(by))?)
}

/// Runs one pass, step by step as the housekeeping loop does.
async fn pass(store: &Store, work: &BudgetStops, now: Timestamp) -> Result<(), StoreError> {
    work.begin();
    loop {
        let mut tx = store.cross_organization().await?;
        let step = work.run(&mut tx, now).await?;
        tx.commit().await?;
        if step == Step::Done {
            return Ok(());
        }
    }
}

/// One workspace with a running compute.
struct World<'a> {
    db: &'a TestDb,
    k: ComputeKey,
    member: Uuid,
}

/// What a test reads of a statement: state, reason, whether it is marked, recorded and copied.
type Seen = (String, Option<String>, bool, bool, bool);

fn seen(state: &str, reason: Option<&str>, [marked, recorded, copied]: [bool; 3]) -> Seen {
    (
        state.to_owned(),
        reason.map(str::to_owned),
        marked,
        recorded,
        copied,
    )
}

impl<'a> World<'a> {
    async fn new(db: &'a TestDb, label: &str) -> Result<Self, Box<dyn Error>> {
        let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', $3, 'local')",
        )
        .bind(org)
        .bind(ws)
        .bind(label)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut world = Self {
            db,
            k: ComputeKey {
                org_id: org,
                workspace_id: ws,
                compute_id: Uuid::new_v4(),
            },
            member: Uuid::now_v7(),
        };
        world.add_compute("etl", 'a').await?;
        Ok(world)
    }

    /// Adds a running compute with one member; later statements run there.
    async fn add_compute(&mut self, name: &str, label: char) -> TestResult {
        self.k.compute_id = Uuid::new_v4();
        self.member = Uuid::now_v7();
        let mut tx = self
            .db
            .store
            .workspace(self.k.org_id, self.k.workspace_id)
            .await?;
        sqlx::query(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
             backend, spark_version, owner_principal, created_by, desired_state) \
             VALUES ($1, $2, $3, $4, $4, $5, 'shared', 'small', 'sql', 'local', '4.1', $6, $6, 'running')",
        )
        .bind(self.k.org_id)
        .bind(self.k.workspace_id)
        .bind(self.k.compute_id)
        .bind(name)
        .bind(label.to_string().repeat(26))
        .bind(Uuid::new_v4())
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
             accepts_new, address) VALUES ($1, $2, $3, $4, 'small', 'running', 'start', true, '127.0.0.1:15003')",
        )
        .bind(self.k.org_id)
        .bind(self.k.workspace_id)
        .bind(self.member)
        .bind(self.k.compute_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Runs one statement on a row by its id.
    async fn exec(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self
            .db
            .store
            .workspace(self.k.org_id, self.k.workspace_id)
            .await?;
        sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// A budget that is over its amount, with its confirmed stop.
    async fn budget(&self, dimension: &str, value: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::now_v7();
        let mut tx = self
            .db
            .store
            .workspace(self.k.org_id, self.k.workspace_id)
            .await?;
        sqlx::query(
            "INSERT INTO budgets (org_id, workspace_id, id, name, dimension, value, unit, amount, thresholds, \
             forecast, anomaly, created_by, on_exceeded) \
             VALUES ($1, $2, $3, 'December', $4, $5, 'cost', 100, '{100}', false, false, $6, 'cancel_queries')",
        )
        .bind(self.k.org_id)
        .bind(self.k.workspace_id)
        .bind(id)
        .bind(dimension)
        .bind(value)
        .bind(Uuid::new_v4())
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO budget_stops (org_id, workspace_id, budget_id, month, confirmed_at, valid_until, spent, \
             amount, include_jobs, dimension, value) \
             VALUES ($1, $2, $3, date_trunc('month', now() AT TIME ZONE 'UTC')::date, now(), \
             now() + interval '11 minutes', 200, 100, false, $4, $5)",
        )
        .bind(self.k.org_id)
        .bind(self.k.workspace_id)
        .bind(id)
        .bind(dimension)
        .bind(value)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A statement of `origin`; one that is not `submitted` still waits for its compute.
    async fn statement(
        &self,
        origin: &str,
        writes: bool,
        submitted: bool,
    ) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::now_v7();
        let mut tx = self
            .db
            .store
            .workspace(self.k.org_id, self.k.workspace_id)
            .await?;
        sqlx::query(
            "INSERT INTO console_statements (org_id, workspace_id, id, owner_principal, origin, jti, writes, \
             compute_id, member_id, session_id, operation_id, idempotency_key, request_hash, state, submitted_at, \
             expires_at) \
             VALUES ($1, $2, $3, gen_random_uuid(), $4, CASE WHEN $4 = 'mcp' THEN 'j' END, $5, $6, \
             CASE WHEN $7 THEN $8::uuid END, gen_random_uuid(), gen_random_uuid(), $3::text, \
             decode(repeat('00', 32), 'hex'), CASE WHEN $7 THEN 'running' ELSE 'pending' END, \
             CASE WHEN $7 THEN now() END, now() + interval '2 hours')",
        )
        .bind(self.k.org_id)
        .bind(self.k.workspace_id)
        .bind(id)
        .bind(origin)
        .bind(writes)
        .bind(self.k.compute_id)
        .bind(submitted)
        .bind(self.member)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// A running query of the console.
    async fn query(&self) -> Result<Uuid, Box<dyn Error>> {
        self.statement("console", false, true).await
    }

    async fn queries(&self, count: usize) -> Result<Vec<Uuid>, Box<dyn Error>> {
        let mut ids = Vec::with_capacity(count);
        for _ in 0..count {
            ids.push(self.query().await?);
        }
        Ok(ids)
    }

    async fn see(&self, id: Uuid) -> Result<Seen, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.k.org_id, self.k.workspace_id)
            .await?;
        Ok(sqlx::query_as(
            "SELECT state, cancel_reason, cancel_marked_at IS NOT NULL, cancel_recorded_at IS NOT NULL, \
             cancel_copied_at IS NOT NULL FROM console_statements WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?)
    }

    async fn in_state(&self, state: &str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.k.org_id, self.k.workspace_id)
            .await?;
        Ok(
            sqlx::query_scalar("SELECT count(*) FROM console_statements WHERE state = $1")
                .bind(state)
                .fetch_one(&mut *tx)
                .await?,
        )
    }

    /// The stop's counts: cancelled, failed, not cancellable; and whether a worker holds it.
    async fn stop(&self, budget: Uuid) -> Result<(i64, i64, i64, bool), Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.k.org_id, self.k.workspace_id)
            .await?;
        Ok(sqlx::query_as(
            "SELECT cancelled, failed, not_cancellable, leased_by IS NOT NULL FROM budget_stops WHERE budget_id = $1",
        )
        .bind(budget)
        .fetch_one(&mut *tx)
        .await?)
    }

    /// The budgets that the audit records of the statement's cancel name.
    async fn records(&self, id: Uuid) -> Result<Vec<String>, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.k.org_id, self.k.workspace_id)
            .await?;
        Ok(sqlx::query_scalar(
            "SELECT details->>'budget_id' FROM audit_records WHERE action = 'query.cancel' \
             AND principal_id = 'krishiv-budget' AND object_id = $1",
        )
        .bind(StatementId::from_uuid(id).to_string())
        .fetch_all(&mut *tx)
        .await?)
    }

    /// The engine's record of the statement's end arrives, as the ingest writes it: it replaces the platform's own end,
    /// or is the first.
    async fn engine_ends(&self, id: Uuid, state: &str) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        let mut tx = admin.begin().await?;
        let platform: Option<String> = sqlx::query_scalar(
            "SELECT q.ended_at::text FROM query_live q JOIN console_statements s \
             ON q.query_id = s.operation_id::text AND q.session_id = s.session_id::text WHERE s.id = $1 FOR UPDATE OF q",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(old_ended_at) = platform {
            // The rewrite reaches only the rows of the workspace that is set, as in the ingest.
            sqlx::query(
                "SELECT set_config('krishiv.org_id', $1, true), set_config('krishiv.workspace_id', $2, true)",
            )
            .bind(self.k.org_id.to_string())
            .bind(self.k.workspace_id.to_string())
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE query_live q SET ended_at = now(), ended_by = 'engine', seq = 3 FROM console_statements s \
                 WHERE s.id = $1 AND q.query_id = s.operation_id::text AND q.session_id = s.session_id::text",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            let replaced: Option<String> = sqlx::query_scalar(
                "SELECT query_history_rewrite(org_id, workspace_id, compute_id::text, session_id::text, \
                 operation_id::text, $2::timestamptz, jsonb_build_object('ended_at', now(), 'member_id', 'm', \
                 'state', $3::text, 'seq', 3, 'ended_by', 'engine'), true) FROM console_statements WHERE id = $1",
            )
            .bind(id)
            .bind(old_ended_at)
            .bind(state)
            .fetch_one(&mut *tx)
            .await?;
            assert!(replaced.is_some(), "the platform's end has its history row");
        } else {
            sqlx::query(
                "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, \
                 seq, ended_at, ended_by) \
                 SELECT org_id, workspace_id, compute_id::text, session_id::text, operation_id::text, 'm', 'ended', 3, \
                 now(), 'engine' FROM console_statements WHERE id = $1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(HISTORY)
                .bind(id)
                .bind(state)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Takes the statement's history row away.
    async fn lose_history(&self, id: Uuid) -> TestResult {
        let mut admin = self.db.connect_admin().await?;
        let lost = sqlx::query(
            "DELETE FROM query_history h USING console_statements s WHERE s.id = $1 \
             AND h.query_id = s.operation_id::text AND h.session_id = s.session_id::text",
        )
        .bind(id)
        .execute(&mut admin)
        .await?;
        assert_eq!(lost.rows_affected(), 1);
        Ok(())
    }

    async fn history_reason(&self, id: Uuid) -> Result<Option<String>, Box<dyn Error>> {
        let mut tx = self
            .db
            .store
            .workspace(self.k.org_id, self.k.workspace_id)
            .await?;
        Ok(sqlx::query_scalar(
            "SELECT h.cancel_reason FROM query_history h JOIN console_statements s \
             ON h.query_id = s.operation_id::text AND h.session_id = s.session_id::text WHERE s.id = $1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?)
    }
}

/// The history row of the statement `$1`, whose live row has ended, in the state `$2`.
const HISTORY: &str = "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, ended_at, \
     member_id, state, seq, ended_by) \
     SELECT q.org_id, q.workspace_id, q.compute_id, q.session_id, q.query_id, q.ended_at, 'm', $2, 3, 'engine' \
     FROM query_live q JOIN console_statements s \
     ON q.query_id = s.operation_id::text AND q.session_id = s.session_id::text WHERE s.id = $1";

const BUDGET: Option<&str> = Some("budget");

#[tokio::test]
async fn a_used_up_budget_cancels_its_queries_and_leaves_appends_and_other_workspaces() -> TestResult
{
    let db = TestDb::new().await?;
    let (w, other) = (World::new(&db, "b1").await?, World::new(&db, "b2").await?);
    let budget = w.budget("workspace", "").await?;
    let query = w.query().await?;
    let insert = w.statement("console", true, true).await?;
    let agent = w.statement("mcp", false, true).await?;
    let append = w.statement("load", true, true).await?;
    let lineage = w.statement("lineage", false, true).await?;
    let waiting = w.statement("console", false, false).await?;
    let theirs = other.query().await?;
    let engine = Engine::new(Some(CancelAnswer::Cancelled));
    let work = BudgetStops::new(db.store.clone(), engine.clone());

    pass(&db.store, &work, at(0)?).await?;
    let cancelled = seen("cancelled", BUDGET, [true, false, false]);
    for id in [query, insert, agent, waiting] {
        assert_eq!(w.see(id).await?, cancelled);
    }
    // The waiting one never reached an engine.
    assert_eq!(engine.asked(), 3);
    let open = seen("running", None, [false; 3]);
    assert_eq!(w.see(append).await?, open);
    assert_eq!(w.see(lineage).await?, open);
    assert_eq!(other.see(theirs).await?, open);
    assert_eq!(w.stop(budget).await?, (4, 0, 1, false));

    // The next pass writes the records, and a later one writes no second.
    for _ in 0..2 {
        pass(&db.store, &work, at(0)?).await?;
        for id in [query, insert, agent, waiting] {
            assert_eq!(
                w.records(id).await?,
                [BudgetId::from_uuid(budget).to_string()]
            );
        }
    }
    assert_eq!(w.stop(budget).await?, (4, 0, 1, false));
    assert!(w.records(append).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_computes_budget_cancels_on_that_compute_only() -> TestResult {
    let db = TestDb::new().await?;
    let mut w = World::new(&db, "b3").await?;
    let compute = w.k.compute_id;
    let there = w.query().await?;
    w.add_compute("bi", 'b').await?;
    let elsewhere = w.query().await?;
    w.budget("compute", &compute.to_string()).await?;
    let work = BudgetStops::new(db.store.clone(), Engine::new(Some(CancelAnswer::Cancelled)));
    pass(&db.store, &work, at(0)?).await?;
    assert_eq!(w.see(there).await?.0, "cancelled");
    assert_eq!(w.see(elsewhere).await?.0, "running");
    Ok(())
}

#[tokio::test]
async fn a_change_on_the_way_stops_the_cancels_after_the_batch() -> TestResult {
    let db = TestDb::new().await?;
    let changes = [
        "DELETE FROM budgets WHERE id = $1",
        "UPDATE budgets SET amount = 300 WHERE id = $1",
        "UPDATE budgets SET on_exceeded = 'alert' WHERE id = $1",
        "UPDATE budgets SET include_jobs = true WHERE id = $1",
        "DELETE FROM budget_stops WHERE budget_id = $1",
        "UPDATE budget_stops SET confirmed_at = NULL, valid_until = NULL WHERE budget_id = $1",
        "UPDATE budget_stops SET valid_until = now() - interval '1 second' WHERE budget_id = $1",
        "UPDATE budget_stops SET month = (month - interval '1 month')::date WHERE budget_id = $1",
        // Another worker took the stop over.
        "UPDATE budget_stops SET leased_by = gen_random_uuid() WHERE budget_id = $1",
    ];
    for (n, change) in changes.into_iter().enumerate() {
        let w = World::new(&db, &format!("c{n}")).await?;
        let budget = w.budget("workspace", "").await?;
        // One more than a batch.
        let ids = w.queries(9).await?;
        let engine = Engine::held(Some(CancelAnswer::Cancelled));
        let work = BudgetStops::new(db.store.clone(), engine.clone());
        let (store, now) = (db.store.clone(), at(0)?);
        let running = tokio::spawn(async move { pass(&store, &work, now).await });
        engine.arrived.acquire_many(8).await?.forget();
        w.exec(change, budget).await?;
        engine.open();
        running.await??;
        assert_eq!(w.in_state("cancelled").await?, 8, "{change}");
        let last = *ids.last().ok_or("a ninth")?;
        assert_eq!(
            w.see(last).await?,
            seen("running", None, [false; 3]),
            "{change}"
        );
        // The later cases have no open stop of this one to work on.
        w.exec("DELETE FROM budget_stops WHERE budget_id = $1", budget)
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn two_workers_cancel_and_record_each_statement_once() -> TestResult {
    let db = TestDb::new().await?;
    let w = World::new(&db, "b4").await?;
    let budget = w.budget("workspace", "").await?;
    let ids = w.queries(10).await?;
    let engine = Engine::new(Some(CancelAnswer::Cancelled));
    let one = BudgetStops::new(db.store.clone(), engine.clone());
    let two = BudgetStops::new(db.store.clone(), engine.clone());
    for _ in 0..3 {
        let now = at(0)?;
        let (a, b) = tokio::join!(pass(&db.store, &one, now), pass(&db.store, &two, now));
        a?;
        b?;
    }
    assert_eq!(engine.asked(), 10);
    assert_eq!(w.stop(budget).await?, (10, 0, 0, false));
    for id in ids {
        assert_eq!(w.records(id).await?.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn a_worker_that_ends_in_the_middle_leaves_its_stop_to_the_next() -> TestResult {
    let db = TestDb::new().await?;
    let w = World::new(&db, "b5").await?;
    let budget = w.budget("workspace", "").await?;
    let id = w.query().await?;
    let engine = Engine::held(Some(CancelAnswer::Cancelled));
    let first = BudgetStops::new(db.store.clone(), engine.clone());
    let (store, now) = (db.store.clone(), at(0)?);
    let running = tokio::spawn(async move { pass(&store, &first, now).await });
    engine.arrived.acquire().await?.forget();
    running.abort();
    assert!(running.await.is_err_and(|e| e.is_cancelled()));
    engine.open();

    let second = BudgetStops::new(db.store.clone(), engine.clone());
    pass(&db.store, &second, at(0)?).await?;
    assert_eq!(engine.asked(), 1, "the first worker still holds the stop");
    w.exec(
        "UPDATE budget_stops SET leased_until = now() - interval '1 second' WHERE budget_id = $1",
        budget,
    )
    .await?;
    pass(&db.store, &second, at(0)?).await?;
    pass(&db.store, &second, at(0)?).await?;
    assert_eq!(engine.asked(), 2);
    assert_eq!(
        w.see(id).await?,
        seen("cancelled", BUDGET, [true, true, true])
    );
    assert_eq!(w.records(id).await?.len(), 1);
    assert_eq!(w.stop(budget).await?, (1, 0, 0, false));
    Ok(())
}

#[tokio::test]
async fn a_cancel_without_an_answer_is_asked_again_and_keeps_its_reason() -> TestResult {
    let db = TestDb::new().await?;
    let w = World::new(&db, "b6").await?;
    let budget = w.budget("workspace", "").await?;
    let id = w.query().await?;
    let engine = Engine::new(None);
    let work = BudgetStops::new(db.store.clone(), engine.clone());
    pass(&db.store, &work, at(0)?).await?;
    assert_eq!(
        w.see(id).await?,
        seen("running", BUDGET, [true, false, false])
    );
    assert_eq!(w.stop(budget).await?, (0, 1, 0, false));

    // The first cancel did reach the engine; only its answer was lost.
    {
        let mut script = engine.script();
        script.cancel = Some(CancelAnswer::AlreadyEnded);
        script.progress = Some(Progress::Cancelled);
    }
    pass(&db.store, &work, at(0)?).await?;
    pass(&db.store, &work, at(0)?).await?;
    assert_eq!(
        w.see(id).await?,
        seen("cancelled", BUDGET, [true, true, true])
    );
    assert_eq!(w.records(id).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_marked_statement_that_ends_otherwise_has_no_reason_and_no_record() -> TestResult {
    let db = TestDb::new().await?;
    let w = World::new(&db, "b7").await?;
    w.budget("workspace", "").await?;
    let engine = Engine::new(Some(CancelAnswer::AlreadyEnded));
    let work = BudgetStops::new(db.store.clone(), engine.clone());
    for (progress, state) in [
        (Progress::Succeeded { row_count: None }, "succeeded"),
        (Progress::Unknown, "failed"),
    ] {
        let id = w.query().await?;
        engine.script().progress = Some(progress);
        pass(&db.store, &work, at(0)?).await?;
        pass(&db.store, &work, at(0)?).await?;
        assert_eq!(w.see(id).await?, seen(state, None, [false; 3]));
        assert!(w.records(id).await?.is_empty());
    }

    // A person's cancel after the mark, and the engine's own long after it.
    engine.script().cancel = None;
    for (end, old) in [(End::Cancelled, false), (End::EngineCancelled, true)] {
        let id = w.query().await?;
        pass(&db.store, &work, at(0)?).await?;
        assert!(w.see(id).await?.2);
        if old {
            w.exec(
                "UPDATE console_statements SET cancel_marked_at = now() - interval '11 minutes' WHERE id = $1",
                id,
            )
            .await?;
        }
        let mut tx = db.store.workspace(w.k.org_id, w.k.workspace_id).await?;
        let principal =
            sqlx::query_scalar("SELECT owner_principal FROM console_statements WHERE id = $1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        drop(tx);
        let owner = Owner {
            org_id: w.k.org_id,
            workspace_id: w.k.workspace_id,
            principal,
        };
        assert!(statements::finish(&db.store, &owner, id, &end, at(0)?).await?);
        pass(&db.store, &work, at(0)?).await?;
        assert_eq!(w.see(id).await?, seen("cancelled", None, [false; 3]));
        assert!(w.records(id).await?.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn the_reason_reaches_the_history_whenever_the_engines_record_comes() -> TestResult {
    let db = TestDb::new().await?;
    let w = World::new(&db, "b8").await?;
    let budget = w.budget("workspace", "").await?;
    let [first, late, finished, never] = w.queries(4).await?[..] else {
        return Err("four queries".into());
    };
    let work = BudgetStops::new(db.store.clone(), Engine::new(Some(CancelAnswer::Cancelled)));
    // The engine's record of the end can be there before the platform's own.
    w.engine_ends(first, "cancelled").await?;
    w.engine_ends(finished, "finished").await?;
    pass(&db.store, &work, at(0)?).await?;
    w.lose_history(never).await?;
    // The records and the reasons do not need the stop any more.
    w.exec("DELETE FROM budgets WHERE id = $1", budget).await?;
    pass(&db.store, &work, at(0)?).await?;
    let copied = seen("cancelled", BUDGET, [true, true, true]);
    assert_eq!(w.see(first).await?, copied);
    assert_eq!(w.history_reason(first).await?.as_deref(), BUDGET);
    assert_eq!(w.see(finished).await?, copied);
    assert_eq!(w.history_reason(finished).await?, None);
    // The platform's own end is there at once, and its reason outlives the engine's record.
    assert_eq!(w.see(late).await?, copied);
    assert_eq!(w.history_reason(late).await?.as_deref(), BUDGET);
    w.engine_ends(late, "cancelled").await?;
    assert_eq!(w.history_reason(late).await?.as_deref(), BUDGET);

    // Without a history row it is left after an hour, and its audit record stays.
    pass(&db.store, &work, at(3000)?).await?;
    assert!(!w.see(never).await?.4);
    pass(&db.store, &work, at(3700)?).await?;
    assert_eq!(w.see(never).await?, copied);
    for id in [first, late, finished, never] {
        assert_eq!(w.records(id).await?.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn a_copy_waits_for_the_engines_end_that_is_being_written() -> TestResult {
    let db = TestDb::new().await?;
    let w = World::new(&db, "b9").await?;
    w.budget("workspace", "").await?;
    let id = w.query().await?;
    w.exec(
        "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, seq) \
         SELECT org_id, workspace_id, compute_id::text, session_id::text, operation_id::text, 'm', 'running', 2 \
         FROM console_statements WHERE id = $1",
        id,
    )
    .await?;
    let work = BudgetStops::new(db.store.clone(), Engine::new(Some(CancelAnswer::Cancelled)));
    pass(&db.store, &work, at(0)?).await?;

    let mut tx = db.store.workspace(w.k.org_id, w.k.workspace_id).await?;
    sqlx::query(
        "UPDATE query_live q SET state = 'ended', ended_at = now(), ended_by = 'engine', seq = 3 \
         FROM console_statements s WHERE s.id = $1 AND q.query_id = s.operation_id::text",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await?;
    let (store, now) = (db.store.clone(), at(0)?);
    let copying = tokio::spawn(async move { pass(&store, &work, now).await });
    let waits = async {
        // Read in the holder's own transaction; `pg_blocking_pids` is not a snapshot.
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE NOT granted AND $1 = ANY (pg_blocking_pids(pid)))",
        )
        .bind(holder)
        .fetch_one(&mut *tx)
        .await?
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<_, sqlx::Error>(())
    };
    tokio::time::timeout(Duration::from_secs(20), waits).await??;
    assert!(!copying.is_finished(), "it waits for the live row");
    sqlx::query(HISTORY)
        .bind(id)
        .bind("cancelled")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    copying.await??;
    assert!(w.see(id).await?.4);
    assert_eq!(w.history_reason(id).await?.as_deref(), BUDGET);
    Ok(())
}

#[tokio::test]
async fn a_statement_whose_record_fails_is_not_copied_before_it_has_one() -> TestResult {
    let db = TestDb::new().await?;
    let w = World::new(&db, "b10").await?;
    w.budget("workspace", "").await?;
    let (broken, sound) = (w.query().await?, w.query().await?);
    let work = BudgetStops::new(db.store.clone(), Engine::new(Some(CancelAnswer::Cancelled)));
    pass(&db.store, &work, at(0)?).await?;
    w.engine_ends(broken, "cancelled").await?;
    w.engine_ends(sound, "cancelled").await?;
    // A detail without its budget: the record cannot be written.
    w.exec(
        "UPDATE console_statements SET cancel_detail = '{}' WHERE id = $1",
        broken,
    )
    .await?;
    assert!(pass(&db.store, &work, at(0)?).await.is_err());
    assert_eq!(
        w.see(broken).await?,
        seen("cancelled", BUDGET, [true, false, false])
    );
    // The other one is not held up.
    assert_eq!(
        w.see(sound).await?,
        seen("cancelled", BUDGET, [true, true, true])
    );
    w.exec(
        "UPDATE console_statements SET cancel_detail = '{\"id\": \"bud_x\", \"month\": \"2026-12\"}' WHERE id = $1",
        broken,
    )
    .await?;
    pass(&db.store, &work, at(0)?).await?;
    assert_eq!(
        w.see(broken).await?,
        seen("cancelled", BUDGET, [true, true, true])
    );
    assert_eq!(w.records(broken).await?, ["bud_x"]);
    Ok(())
}

#[tokio::test]
async fn a_pass_asks_for_two_hundred_and_the_next_takes_the_rest() -> TestResult {
    let db = TestDb::new().await?;
    let w = World::new(&db, "b11").await?;
    let budget = w.budget("workspace", "").await?;
    w.queries(203).await?;
    let work = BudgetStops::new(db.store.clone(), Engine::new(Some(CancelAnswer::Cancelled)));
    pass(&db.store, &work, at(0)?).await?;
    assert_eq!(w.in_state("cancelled").await?, 200);
    assert_eq!(w.stop(budget).await?, (200, 0, 0, false));
    pass(&db.store, &work, at(0)?).await?;
    assert_eq!(w.in_state("running").await?, 0);
    assert_eq!(w.stop(budget).await?, (203, 0, 0, false));
    Ok(())
}

#[tokio::test]
async fn appends_do_not_use_up_a_pass() -> TestResult {
    let db = TestDb::new().await?;
    let w = World::new(&db, "b12").await?;
    let budget = w.budget("workspace", "").await?;
    // More than a pass takes, and all of them older than the query.
    for _ in 0..201 {
        w.statement("load", true, true).await?;
    }
    let query = w.query().await?;
    let engine = Engine::new(Some(CancelAnswer::Cancelled));
    let work = BudgetStops::new(db.store.clone(), engine.clone());
    pass(&db.store, &work, at(0)?).await?;
    assert_eq!(
        w.see(query).await?,
        seen("cancelled", BUDGET, [true, false, false])
    );
    assert_eq!(engine.asked(), 1);
    assert_eq!(w.in_state("running").await?, 201);
    assert_eq!(w.stop(budget).await?, (1, 0, 201, false));
    Ok(())
}

#[tokio::test]
async fn an_engine_that_does_not_answer_does_not_keep_a_pass_from_the_newer_ones() -> TestResult {
    let db = TestDb::new().await?;
    let w = World::new(&db, "b13").await?;
    w.budget("workspace", "").await?;
    w.queries(200).await?;
    let newer = w.queries(3).await?;
    let engine = Engine::new(None);
    let work = BudgetStops::new(db.store.clone(), engine.clone());
    pass(&db.store, &work, at(0)?).await?;
    for id in &newer {
        assert_eq!(w.see(*id).await?, seen("running", None, [false; 3]));
    }
    pass(&db.store, &work, at(0)?).await?;
    for id in newer {
        assert_eq!(
            w.see(id).await?,
            seen("running", BUDGET, [true, false, false])
        );
    }
    Ok(())
}
