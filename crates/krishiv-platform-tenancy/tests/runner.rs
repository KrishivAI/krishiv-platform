// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `workspace.create` runner on a real Postgres (`tenancy.md` section 9, the workspace-create row: a module
//! that fails for ever ends in a `failed` operation and a free name; one that fails twice ends `active`; the first
//! workspace stays `creating`, keeps its admin and ends `active` after `:retry`).

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::operation::{self, ResourceRef, Scope};
use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Housekeeping, Step, Work};
use krishiv_platform_tenancy::runner::{
    FailureHook, NewWorkspace, SetupStep, StepFailure, WorkspaceCreate,
};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, PlatformId, WorkspaceId};
use serde_json::Value;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// A step that fails its first `fails` runs, then answers.
#[derive(Debug)]
struct Flaky {
    fails: AtomicU32,
    runs: AtomicU32,
}

impl Flaky {
    fn new(fails: u32) -> Arc<Self> {
        Arc::new(Self {
            fails: AtomicU32::new(fails),
            runs: AtomicU32::new(0),
        })
    }

    fn runs(&self) -> u32 {
        self.runs.load(Ordering::SeqCst)
    }

    fn fix(&self) {
        self.fails.store(0, Ordering::SeqCst);
    }
}

impl SetupStep for Flaky {
    fn name(&self) -> &'static str {
        "storage"
    }

    fn run<'a>(&'a self, _ws: &'a NewWorkspace) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(async move {
            self.runs.fetch_add(1, Ordering::SeqCst);
            let left = self.fails.load(Ordering::SeqCst);
            if left == 0 {
                return Ok(());
            }
            self.fails.store(left.saturating_sub(1), Ordering::SeqCst);
            Err(ApiError::new(
                ErrorCode::Internal,
                "The storage prefix could not be made.",
            ))
        })
    }
}

struct Fixture {
    db: TestDb,
    org: Uuid,
    admin: Uuid,
    clock: Arc<ManualClock>,
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let org = Uuid::new_v4();
    let admin = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'a', 'a', 'a@x', 'a@x')",
    )
    .bind(org)
    .bind(admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let clock = Arc::new(ManualClock::at(Timestamp::now()));
    Ok(Fixture {
        db,
        org,
        admin,
        clock,
    })
}

impl Fixture {
    /// A `creating` workspace and its `pending` operation, as the create handler leaves them; the clock is set
    /// to the operation's `created_at`, so the 10-minute edge is exact.
    async fn creating(&self, name: &str) -> Result<(Uuid, OperationId), Box<dyn Error>> {
        self.creating_by(name, self.admin).await
    }

    async fn creating_by(
        &self,
        name: &str,
        creator: Uuid,
    ) -> Result<(Uuid, OperationId), Box<dyn Error>> {
        let id = Uuid::now_v7();
        let label = format!("l{}", id.simple());
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, created_by) \
             VALUES ($1, $2, $3, lower($3), $4, 'local', $5)",
        )
        .bind(self.org)
        .bind(id)
        .bind(name)
        .bind(&label)
        .bind(creator)
        .execute(&mut *tx)
        .await?;
        let op = operation::create(
            &mut tx,
            self.org,
            Scope::Organization,
            "workspace.create",
            ResourceRef::of(WorkspaceId::from_uuid(id)),
            creator,
        )
        .await?;
        tx.commit().await?;
        self.clock.set(op.created_at.parse::<Timestamp>()?);
        Ok((id, op.id))
    }

    async fn operation(
        &self,
        tx: &mut krishiv_platform_store::TenantTx,
        id: Uuid,
    ) -> Result<OperationId, Box<dyn Error>> {
        let op = operation::create(
            tx,
            self.org,
            Scope::Organization,
            "workspace.create",
            ResourceRef::of(WorkspaceId::from_uuid(id)),
            self.admin,
        )
        .await?;
        Ok(op.id)
    }

    /// Runs the runner's steps until it is done, as one claimed pass would.
    async fn drive(&self, runner: &WorkspaceCreate) -> TestResult {
        for _ in 0..16 {
            let mut tx = self.db.store.cross_organization().await?;
            let step = runner.run(&mut tx, self.clock.now()).await?;
            tx.commit().await?;
            if step == Step::Done {
                return Ok(());
            }
        }
        Err("the runner never finished".into())
    }

    async fn op(&self, id: OperationId) -> Result<operation::Operation, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let op = operation::get(&mut tx, Scope::Organization, id).await?;
        tx.rollback().await?;
        Ok(op)
    }

    async fn workspace_state(&self, id: Uuid) -> Result<(String, bool), Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let row: (String, bool) =
            sqlx::query_as("SELECT state, deleted_at IS NULL FROM workspaces WHERE id = $1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        tx.rollback().await?;
        Ok(row)
    }

    async fn is_admin(&self, id: Uuid) -> Result<bool, Box<dyn Error>> {
        Ok(self.rows_of(id, self.admin).await? == (true, true))
    }

    /// Whether `who` has the `admin` binding, and a membership row, in workspace `id`.
    async fn rows_of(&self, id: Uuid, who: Uuid) -> Result<(bool, bool), Box<dyn Error>> {
        let mut tx = self.db.store.workspace(self.org, id).await?;
        let found: (bool, bool) = sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM role_bindings WHERE principal_id = $1 AND role = 'admin'), \
             EXISTS (SELECT 1 FROM workspace_members WHERE principal_id = $1)",
        )
        .bind(who)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(found)
    }

    async fn principal(&self, kind: &str) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.organization(self.org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, $3, $4, $4)",
        )
        .bind(self.org)
        .bind(id)
        .bind(kind)
        .bind(id.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Every audit record of the organization: `[action, outcome, reason_class, object_name, details]`.
    async fn audit(&self) -> Result<Vec<Value>, Box<dyn Error>> {
        let mut conn = self.db.connect_admin().await?;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT jsonb_build_array(action, outcome, reason_class, object_name, details)::text \
             FROM org_audit_records ORDER BY at",
        )
        .fetch_all(&mut conn)
        .await?;
        rows.iter().map(|r| Ok(serde_json::from_str(r)?)).collect()
    }

    async fn count(&self, sql: &'static str) -> Result<i64, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let n = sqlx::query_scalar(sql).fetch_one(&mut *tx).await?;
        tx.rollback().await?;
        Ok(n)
    }
}

fn runner(store: &Store, step: &Arc<Flaky>) -> WorkspaceCreate {
    runner_with(store, step, Arc::new(|_: &StepFailure| {}))
}

fn runner_with(store: &Store, step: &Arc<Flaky>, hook: FailureHook) -> WorkspaceCreate {
    let step: Arc<dyn SetupStep> = step.clone();
    WorkspaceCreate::new(store.clone(), vec![step], hook)
}

#[tokio::test]
async fn steps_that_answer_make_the_workspace_active_and_its_creator_admin() -> TestResult {
    let f = fixture().await?;
    let step = Flaky::new(0);
    let runner = runner(&f.db.store, &step);
    let (ws, op) = f.creating("Sales").await?;
    f.drive(&runner).await?;
    assert_eq!(step.runs(), 1);
    assert_eq!(f.workspace_state(ws).await?, ("active".to_owned(), true));
    let op = f.op(op).await?;
    assert_eq!(op.state, operation::OperationState::Succeeded);
    assert_eq!(op.result, Some(ResourceRef::of(WorkspaceId::from_uuid(ws))));
    assert!(f.is_admin(ws).await?);
    let tie = serde_json::json!({ "operation": op.id.to_string(), "state": "succeeded" });
    assert_eq!(
        f.audit().await?,
        [serde_json::json!([
            "workspace.create",
            "allowed",
            null,
            "Sales",
            tie
        ])]
    );
    // Nothing is due any more.
    f.drive(&runner).await?;
    assert_eq!(step.runs(), 1);
    Ok(())
}

#[tokio::test]
async fn a_step_that_fails_twice_is_retried_with_backoff_and_ends_active() -> TestResult {
    let f = fixture().await?;
    let step = Flaky::new(2);
    let runner = runner(&f.db.store, &step);
    let (ws, op) = f.creating("Sales").await?;
    f.drive(&runner).await?;
    assert_eq!(step.runs(), 1);
    let running = f.op(op).await?;
    assert_eq!(running.state, operation::OperationState::Running);
    let progress = running.progress.ok_or("no progress")?;
    assert_eq!(progress["attempts"], 1);
    assert_eq!(progress["step"], "storage");
    assert_eq!(
        progress["error"]["message"],
        "The storage prefix could not be made."
    );
    assert!(
        f.is_admin(ws).await?,
        "the creator is admin from the first attempt"
    );
    // Not due before the backoff.
    f.clock.advance(SignedDuration::from_secs(4));
    f.drive(&runner).await?;
    assert_eq!(step.runs(), 1);
    f.clock.advance(SignedDuration::from_secs(1));
    f.drive(&runner).await?;
    assert_eq!(step.runs(), 2);
    assert_eq!(
        f.op(op).await?.progress.ok_or("no progress")?["attempts"],
        2
    );
    // The second wait is 10 s.
    f.clock.advance(SignedDuration::from_secs(9));
    f.drive(&runner).await?;
    assert_eq!(step.runs(), 2);
    f.clock.advance(SignedDuration::from_secs(1));
    f.drive(&runner).await?;
    assert_eq!(step.runs(), 3);
    assert_eq!(f.workspace_state(ws).await?, ("active".to_owned(), true));
    assert_eq!(f.op(op).await?.state, operation::OperationState::Succeeded);
    Ok(())
}

/// The next attempt's time is written from the runner's clock: at most the longest backoff ahead of a right one.
#[tokio::test]
async fn a_next_attempt_written_by_a_clock_that_was_ahead_is_due() -> TestResult {
    let f = fixture().await?;
    let step = Flaky::new(2);
    let runner = runner(&f.db.store, &step);
    let (ws, _) = f.creating("Sales").await?;
    f.drive(&runner).await?;
    assert_eq!(step.runs(), 1);
    // The next attempt is 5 s ahead. A minute (the longest backoff) and 5 minutes before it is within the slack.
    f.clock.advance(SignedDuration::from_secs(5 - 60 - 300));
    f.drive(&runner).await?;
    assert_eq!(step.runs(), 1);
    f.clock.advance(SignedDuration::from_micros(-1));
    f.drive(&runner).await?;
    assert_eq!(step.runs(), 2, "further ahead than a right clock writes");
    // A clock a year ahead fares the same.
    f.clock.advance(SignedDuration::from_hours(-24 * 365));
    f.drive(&runner).await?;
    assert_eq!(step.runs(), 3);
    assert_eq!(f.workspace_state(ws).await?, ("active".to_owned(), true));
    Ok(())
}

#[tokio::test]
async fn a_step_that_fails_for_ever_fails_the_operation_and_frees_the_name() -> TestResult {
    let f = fixture().await?;
    let step = Flaky::new(u32::MAX);
    let runner = runner(&f.db.store, &step);
    let (ws, op) = f.creating("Sales").await?;
    f.drive(&runner).await?;
    assert_eq!(f.workspace_state(ws).await?, ("creating".to_owned(), true));
    // The clock reads the operation's `created_at`: a second short of 10 minutes is not yet 10.
    f.clock.advance(SignedDuration::from_secs(9 * 60 + 59));
    f.drive(&runner).await?;
    assert_eq!(f.op(op).await?.state, operation::OperationState::Running);
    // That attempt was the second: the third is due 10 s later, past the 10 minutes.
    f.clock.advance(SignedDuration::from_secs(9));
    f.drive(&runner).await?;
    assert_eq!(f.op(op).await?.state, operation::OperationState::Running);
    f.clock.advance(SignedDuration::from_secs(1));
    f.drive(&runner).await?;
    let failed = f.op(op).await?;
    assert_eq!(failed.state, operation::OperationState::Failed);
    let error: Value = failed.error.ok_or("no error")?;
    assert_eq!(error["message"], "The storage prefix could not be made.");
    assert_eq!(error["code"], "internal");
    // The error has no class, so its code is the reason; the attempts before left no record.
    let tie = serde_json::json!({ "operation": op.to_string(), "state": "failed" });
    assert_eq!(
        f.audit().await?,
        [serde_json::json!([
            "workspace.create",
            "failed",
            "internal",
            "Sales",
            tie
        ])]
    );
    assert_eq!(f.workspace_state(ws).await?, ("deleting".to_owned(), false));
    assert_eq!(
        f.count("SELECT count(*) FROM workspaces WHERE name_key = 'sales' AND deleted_at IS NULL")
            .await?,
        0
    );
    assert_eq!(
        f.count("SELECT count(*) FROM workspaces WHERE purge_after <= now()")
            .await?,
        1,
        "the purge path takes it next"
    );
    assert_eq!(
        f.count("SELECT count(*) FROM outbox WHERE type = 'workspace.create_failed'")
            .await?,
        1
    );
    // The name is free: a new workspace takes it.
    let (again, _) = f.creating("sales").await?;
    assert_ne!(again, ws);
    // A failed operation is not run again.
    let runs = step.runs();
    step.fix();
    f.clock.advance(SignedDuration::from_mins(1));
    f.drive(&runner).await?;
    assert_eq!(f.workspace_state(ws).await?.0, "deleting");
    assert_eq!(step.runs(), runs + 1, "only the new workspace ran");
    Ok(())
}

#[tokio::test]
async fn default_stays_creating_with_its_admin_and_retry_ends_active() -> TestResult {
    let f = fixture().await?;
    let step = Flaky::new(u32::MAX);
    let runner = runner(&f.db.store, &step);
    let (ws, op) = f.creating("default").await?;
    f.drive(&runner).await?;
    f.clock.advance(SignedDuration::from_mins(11));
    f.drive(&runner).await?;
    assert_eq!(f.op(op).await?.state, operation::OperationState::Failed);
    assert_eq!(f.workspace_state(ws).await?, ("creating".to_owned(), true));
    assert!(f.is_admin(ws).await?);
    assert_eq!(
        f.count("SELECT count(*) FROM outbox WHERE type = 'workspace.create_failed'")
            .await?,
        0
    );
    // `:retry` after the fix: a new operation, which ends the workspace `active`.
    step.fix();
    let mut tx = f.db.store.organization(f.org).await?;
    let retried = f.operation(&mut tx, ws).await?;
    tx.commit().await?;
    f.drive(&runner).await?;
    assert_eq!(f.workspace_state(ws).await?, ("active".to_owned(), true));
    assert_eq!(
        f.op(retried).await?.state,
        operation::OperationState::Succeeded
    );
    Ok(())
}

#[tokio::test]
async fn two_open_operations_of_one_workspace_both_succeed() -> TestResult {
    let f = fixture().await?;
    let step = Flaky::new(1);
    let runner = runner(&f.db.store, &step);
    let (ws, first) = f.creating("Sales").await?;
    f.drive(&runner).await?;
    let mut tx = f.db.store.organization(f.org).await?;
    let second = f.operation(&mut tx, ws).await?;
    tx.commit().await?;
    f.clock.advance(SignedDuration::from_secs(5));
    f.drive(&runner).await?;
    assert_eq!(f.workspace_state(ws).await?.0, "active");
    assert_eq!(
        f.op(first).await?.state,
        operation::OperationState::Succeeded
    );
    assert_eq!(
        f.op(second).await?.state,
        operation::OperationState::Succeeded
    );
    Ok(())
}

#[tokio::test]
async fn the_housekeeping_loop_runs_it() -> TestResult {
    let f = fixture().await?;
    let step = Flaky::new(0);
    let clock: Arc<dyn Clock> = f.clock.clone();
    let mut loop_ = Housekeeping::new(f.db.store.clone(), clock, Uuid::new_v4()).with_timing(
        SignedDuration::from_secs(30),
        SignedDuration::from_secs(60),
        Duration::from_millis(50),
    );
    loop_.register(Arc::new(runner(&f.db.store, &step)))?;
    loop_.start().await?;
    let (ws, _) = f.creating("Sales").await?;
    let report = loop_.pass().await?;
    assert_eq!(report.finished, vec!["tenancy.workspace_create"]);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(f.workspace_state(ws).await?.0, "active");
    Ok(())
}

/// A step that never answers.
#[derive(Debug)]
struct Hangs;

impl SetupStep for Hangs {
    fn name(&self) -> &'static str {
        "storage"
    }

    fn run<'a>(&'a self, _ws: &'a NewWorkspace) -> BoxFuture<'a, Result<(), ApiError>> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn a_started_operation_without_the_creator_rows_still_writes_them() -> TestResult {
    let f = fixture().await?;
    let step = Flaky::new(0);
    let runner = runner(&f.db.store, &step);
    let (ws, op) = f.creating("Sales").await?;
    // An earlier attempt started the operation and died before the creator's rows.
    let mut tx = f.db.store.organization(f.org).await?;
    operation::start(&mut tx, Scope::Organization, op).await?;
    tx.commit().await?;
    f.drive(&runner).await?;
    assert_eq!(f.workspace_state(ws).await?.0, "active");
    assert!(f.is_admin(ws).await?);
    Ok(())
}

#[tokio::test]
async fn two_open_operations_and_a_step_that_fails_for_ever_end_both_failed() -> TestResult {
    let f = fixture().await?;
    let step = Flaky::new(u32::MAX);
    let runner = runner(&f.db.store, &step);
    let (ws, first) = f.creating("Sales").await?;
    let mut tx = f.db.store.organization(f.org).await?;
    let second = f.operation(&mut tx, ws).await?;
    tx.commit().await?;
    f.drive(&runner).await?;
    assert_eq!(step.runs(), 1, "only the oldest open operation runs");
    f.clock.advance(SignedDuration::from_mins(10));
    f.drive(&runner).await?;
    assert_eq!(f.op(first).await?.state, operation::OperationState::Failed);
    assert_eq!(f.op(second).await?.state, operation::OperationState::Failed);
    assert_eq!(f.workspace_state(ws).await?.0, "deleting");
    Ok(())
}

#[tokio::test]
async fn a_step_that_never_answers_fails_within_the_budget() -> TestResult {
    let f = fixture().await?;
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    let hook: FailureHook = Arc::new(move |failure: &StepFailure| {
        if let Ok(mut seen) = log.lock() {
            seen.push((failure.step, failure.support_id));
        }
    });
    let runner = WorkspaceCreate::new(f.db.store.clone(), vec![Arc::new(Hangs)], hook)
        .with_budget(Duration::from_millis(200));
    let (ws, op) = f.creating("Sales").await?;
    f.drive(&runner).await?;
    let progress = f.op(op).await?.progress.ok_or("no progress")?;
    assert_eq!(progress["step"], "storage");
    assert_eq!(progress["error"]["code"], "unavailable");
    let seen = seen.lock().map_err(|e| e.to_string())?.clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "storage");
    assert_eq!(progress["error"]["support_id"], seen[0].1.to_string());
    assert_eq!(
        progress["error"]["message"],
        "The steps' shared 200 ms ran out in the `storage` step."
    );
    assert_eq!(f.workspace_state(ws).await?.0, "creating");
    Ok(())
}

#[tokio::test]
async fn a_failing_operation_does_not_stop_the_next_one() -> TestResult {
    let f = fixture().await?;
    let step = Flaky::new(0);
    let causes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = causes.clone();
    let runner = runner_with(
        &f.db.store,
        &step,
        Arc::new(move |failure: &StepFailure| {
            if let Ok(mut causes) = log.lock() {
                causes.push((
                    failure.step,
                    failure.error.cause().map(|c| c.as_str().to_owned()),
                ));
            }
        }),
    );
    // A creator with no principal row: the membership insert selects nothing, and the admin binding is refused
    // (23503, its principal reference) on every attempt.
    let (broken, broken_op) = f.creating_by("Broken", Uuid::new_v4()).await?;
    let (ws, _) = f.creating("Sales").await?;
    f.drive(&runner).await?;
    assert_eq!(f.workspace_state(ws).await?.0, "active");
    assert_eq!(f.workspace_state(broken).await?.0, "creating");
    let progress = f.op(broken_op).await?.progress.ok_or("no progress")?;
    assert_eq!(progress["step"], "runner");
    assert_eq!(progress["attempts"], 1);
    let causes = causes.lock().map_err(|e| e.to_string())?.clone();
    assert_eq!(causes.len(), 1);
    assert_eq!(causes[0].0, "runner");
    assert!(causes[0].1.is_some(), "the cause reaches the hook");
    Ok(())
}

#[tokio::test]
async fn a_service_principal_creator_is_admin_without_a_membership() -> TestResult {
    let f = fixture().await?;
    let step = Flaky::new(0);
    let runner = runner(&f.db.store, &step);
    let service = f.principal("service").await?;
    let (ws, _) = f.creating_by("Sales", service).await?;
    f.drive(&runner).await?;
    assert_eq!(f.workspace_state(ws).await?.0, "active");
    assert_eq!(f.rows_of(ws, service).await?, (true, false));
    Ok(())
}
