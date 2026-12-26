// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The runner of `workspace.create` (`tenancy.md` section 6, F 30 and D 9): the setup steps of a `creating`
//! workspace, retried with backoff, then `active`; or, after 10 minutes of failures, a `failed` operation.
//!
//! **Where it runs.** [`WorkspaceCreate`] is a piece of the store's housekeeping loop (`tenancy.workspace_create`,
//! every [`PERIOD`]), so one worker of the install runs it at a time. Its fenced cross-organization transaction
//! only **reads** the due operations: that role has `SELECT` and no write on `org_operations`. Every write is made
//! in the organization's own transaction (`Store::organization` or `Store::workspace`, the application role),
//! guarded by the row's state (`workspaces.state = 'creating'`, the operation `pending` or `running`), so a worker
//! that lost its fence while running a step writes nothing a second worker has not already written: the steps are
//! run twice at most, and each must be safe to run twice.
//!
//! **One operation a step.** A loop step takes the oldest due operation, runs the steps outside any transaction
//! and answers [`Step::More`], so each operation gets a fresh fence (and lease). The fenced transaction waits idle
//! meanwhile and the server ends it at the lease's length (30 s), so the steps of one attempt share a budget well
//! inside it ([`STEP_BUDGET`]); a step still running when it is spent is that step's failure.
//!
//! **One open operation a workspace.** `:retry` is refused while a create of the workspace is open; should two be
//! open anyway (two retries that raced), only the oldest is run, its age decides the 10 minutes, and its end
//! ends the others with it.
//!
//! **What an attempt does.** The operation goes `running` (first attempt), and the creator becomes the
//! workspace's `admin`, and its member when it is a person (every attempt, `ON CONFLICT DO NOTHING`: the rows are
//! kept whatever the steps answer, so the first workspace's admin keeps the role, D 9). When every step answered,
//! the workspace is `active` and every open `workspace.create` operation of it `succeeded`. Any failure of an
//! attempt, a step's or the runner's own writes, is that operation's: it writes
//! `progress = {attempts, next_at, step, error}` (the operation's `GET` shows the module's error), is handed to the
//! [`FailureHook`] with the cause the stored error leaves out, and the next attempt waits [`backoff`]; the next
//! operation is run meanwhile. When the operation is 10 minutes old ([`GIVE_UP`], the decision clock against its
//! `created_at`), every open operation of the workspace is `failed` with that error, and:
//! - any workspace but `default` goes `deleting` with its purge due now: `deleted_at` frees the name at once, and
//!   the purge path (TN1-1's purge row, `tenancy.md` section 6) removes what the steps made, then the row;
//!   `workspace.create_failed` is written;
//! - `default` stays `creating` (D 9): `:retry` makes a new operation once the setting is corrected.
//!
//! The 10 minutes count from the operation's `created_at`, not from its first attempt: after an outage of the
//! workers (or of a module) longer than that, the first attempt that fails ends the operation, with no retry.
//! The caller's `:retry` makes a new operation with a fresh clock.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::audited::record_operation_end;
use krishiv_platform_api::operation::{self, Outcome, ResourceRef, Scope};
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::queue::CLOCK_SLACK;
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use krishiv_platform_types::{
    ApiError, ErrorCode, OperationId, PlatformId, SupportId, WorkspaceId,
};
use serde_json::{Value, json};
use uuid::Uuid;

/// The runner's work name in `queue_tasks`.
pub const NAME: &str = "tenancy.workspace_create";

/// How often the loop looks for due operations (the longest a new workspace waits for its first attempt).
pub const PERIOD: SignedDuration = SignedDuration::from_secs(5);

/// The age of an operation after which a failing attempt ends it (section 6, 10 minutes, *mine* in the spec).
pub const GIVE_UP: SignedDuration = SignedDuration::from_mins(10);

/// The time all steps of one attempt share: well inside the housekeeping lease (30 s), which the fenced
/// transaction waits through.
pub const STEP_BUDGET: Duration = Duration::from_secs(20);

/// The name key of the first workspace, which the 10-minute rule never removes (D 9).
pub const FIRST_WORKSPACE: &str = "default";

/// The step name of a failure of the runner's own writes (not a module's).
pub const RUNNER_STEP: &str = "runner";

/// What a setup step is given: the workspace being made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorkspace {
    /// Its organization.
    pub org_id: Uuid,
    /// Its id.
    pub workspace_id: WorkspaceId,
    /// Its name when the attempt started.
    pub name: String,
    /// The principal that asked for it (none for a workspace no principal asked for).
    pub created_by: Option<Uuid>,
}

/// One module's part of making a workspace (the catalog's default catalog, the storage prefix). `platformd`
/// builds the list, so a module never depends on this crate or the reverse.
///
/// A step opens its own transactions and **must be safe to run twice**: it is run again after an error, after
/// its budget ran out, and a second time if a worker lost its fence mid-attempt.
pub trait SetupStep: Send + Sync {
    /// The module's name, for the operation's progress and the logs (`catalog`, `storage`).
    fn name(&self) -> &'static str;
    /// Makes the module's part of `ws`; an error is shown on the operation as TA4.6's error object (its
    /// `cause` goes to the [`FailureHook`] only).
    fn run<'a>(&'a self, ws: &'a NewWorkspace) -> BoxFuture<'a, Result<(), ApiError>>;
}

/// A failed attempt, for the log line its stored error's support id finds.
#[derive(Debug, Clone)]
pub struct StepFailure {
    /// The operation.
    pub operation: OperationId,
    /// The workspace being made.
    pub workspace_id: WorkspaceId,
    /// The step that failed ([`RUNNER_STEP`] for the runner's own writes).
    pub step: &'static str,
    /// The support id in the stored error object.
    pub support_id: SupportId,
    /// The error, with its `cause`.
    pub error: ApiError,
}

/// Called with every failed attempt; `platformd` logs it.
pub type FailureHook = Arc<dyn Fn(&StepFailure) + Send + Sync>;

/// The longest [`backoff`].
const LONGEST_BACKOFF: SignedDuration = SignedDuration::from_mins(1);

/// The delay before attempt `attempts + 1`: 5 s doubled per failed attempt, at most a minute.
#[must_use]
pub fn backoff(attempts: u32) -> SignedDuration {
    let shift = attempts.saturating_sub(1).min(4);
    SignedDuration::from_secs(5_i64 << shift).min(LONGEST_BACKOFF)
}

/// The housekeeping work that runs `workspace.create` operations.
pub struct WorkspaceCreate {
    store: Store,
    steps: Vec<Arc<dyn SetupStep>>,
    budget: Duration,
    on_failure: FailureHook,
}

impl fmt::Debug for WorkspaceCreate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkspaceCreate")
            .field(
                "steps",
                &self.steps.iter().map(|s| s.name()).collect::<Vec<_>>(),
            )
            .field("budget", &self.budget)
            .finish_non_exhaustive()
    }
}

impl WorkspaceCreate {
    /// A runner over `store` that runs `steps` in order for each new workspace, within [`STEP_BUDGET`], and
    /// hands every failed attempt to `on_failure` (`platformd` logs it; the stored error leaves the cause out).
    #[must_use]
    pub fn new(store: Store, steps: Vec<Arc<dyn SetupStep>>, on_failure: FailureHook) -> Self {
        Self {
            store,
            steps,
            budget: STEP_BUDGET,
            on_failure,
        }
    }

    /// Sets the steps' shared budget of one attempt (tests shorten it; keep it well inside the lease).
    #[must_use]
    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }
}

impl Work for WorkspaceCreate {
    fn name(&self) -> &'static str {
        NAME
    }

    fn period(&self) -> SignedDuration {
        PERIOD
    }

    fn runs_while_held(&self) -> bool {
        true
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            match due(tx, now).await? {
                Some(op) => {
                    self.attempt(&op, now).await?;
                    Ok(Step::More)
                }
                None => Ok(Step::Done),
            }
        })
    }
}

/// A due operation and its workspace, as the cross-organization read gives them.
#[derive(Debug, Clone)]
struct Due {
    org_id: Uuid,
    op_id: Uuid,
    op_state: String,
    op_created_at: i64,
    attempts: i64,
    workspace_id: Uuid,
    name: String,
    name_key: String,
    created_by: Option<Uuid>,
}

/// The oldest open `workspace.create` operation whose workspace is `creating`, that is its workspace's oldest
/// open one, and whose next attempt is due. The next attempt's time was written from a runner's own clock; one
/// further ahead than [`LONGEST_BACKOFF`] and [`CLOCK_SLACK`] was written by a clock that was wrong, and is due.
async fn due(tx: &mut CrossOrgTx, now: Timestamp) -> Result<Option<Due>, StoreError> {
    let now_us = now.as_microsecond();
    let furthest = LONGEST_BACKOFF.saturating_add(CLOCK_SLACK).as_micros();
    let furthest_us = now_us.saturating_add(i64::try_from(furthest).unwrap_or(i64::MAX));
    let row = sqlx::query_as!(
        Due,
        "SELECT o.org_id, o.id AS op_id, o.state AS op_state, \
         (extract(epoch FROM o.created_at) * 1000000)::bigint AS \"op_created_at!\", \
         coalesce((o.progress->>'attempts')::bigint, 0) AS \"attempts!\", \
         w.id AS workspace_id, w.name, w.name_key, \
         coalesce(w.created_by, o.created_by) AS created_by \
         FROM org_operations o JOIN workspaces w ON w.org_id = o.org_id AND w.id = o.target_id \
         WHERE o.kind = 'workspace.create' AND o.state IN ('pending', 'running') \
         AND w.state = 'creating' AND w.deleted_at IS NULL \
         AND (coalesce((o.progress->>'next_at')::bigint, 0) <= $1 \
           OR (o.progress->>'next_at')::bigint > $2) \
         AND NOT EXISTS (SELECT 1 FROM org_operations older \
           WHERE older.org_id = o.org_id AND older.target_id = o.target_id \
           AND older.kind = 'workspace.create' AND older.state IN ('pending', 'running') \
           AND (older.created_at, older.id) < (o.created_at, o.id)) \
         ORDER BY o.created_at, o.id LIMIT 1",
        now_us,
        furthest_us,
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row)
}

fn api(error: ApiError) -> StoreError {
    StoreError::Refused(format!("tenancy: {error}"))
}

/// A budget as the timeout message writes it: whole seconds, or milliseconds under a second.
fn budget_text(budget: Duration) -> String {
    if budget < Duration::from_secs(1) {
        format!("{} ms", budget.as_millis())
    } else {
        format!("{} s", budget.as_secs())
    }
}

/// A failure of the runner's own writes, as the operation shows it.
fn runner_error(error: impl Into<StoreError>) -> (&'static str, ApiError) {
    (
        RUNNER_STEP,
        ApiError::new(ErrorCode::Internal, "The workspace could not be made.")
            .with_cause(krishiv_platform_api::store_cause(&error.into())),
    )
}

/// A new support id for a failed attempt (a v7 UUID's bytes, never all zero, so the loop runs once).
fn fresh_support_id() -> SupportId {
    loop {
        if let Ok(id) = SupportId::from_bytes(Uuid::now_v7().into_bytes()) {
            return id;
        }
    }
}

/// TA4.6's error object of `error` (the `error` member) under `support`.
fn error_object(error: &ApiError, support: SupportId) -> Value {
    serde_json::to_value(error.clone().into_envelope(support).error).unwrap_or_else(|_| {
        json!({ "code": error.code(), "message": error.message(), "support_id": support.to_string() })
    })
}

impl WorkspaceCreate {
    /// One attempt of `op`; an `Err` only when the database refuses the failure's own record.
    async fn attempt(&self, op: &Due, now: Timestamp) -> Result<(), StoreError> {
        let Err((step, error)) = self.run_once(op).await else {
            return Ok(());
        };
        let op_id = OperationId::from_uuid(op.op_id);
        let support_id = fresh_support_id();
        let object = error_object(&error, support_id);
        (self.on_failure)(&StepFailure {
            operation: op_id,
            workspace_id: WorkspaceId::from_uuid(op.workspace_id),
            step,
            support_id,
            error,
        });
        let mut tx = self.store.organization(op.org_id).await?;
        let age = now.as_microsecond().saturating_sub(op.op_created_at);
        let give_up = i64::try_from(GIVE_UP.as_micros()).unwrap_or(i64::MAX);
        if age >= give_up {
            give_up_on(&mut tx, op, op_id, step, object).await?;
        } else {
            retry_later(&mut tx, op, step, object, now).await?;
        }
        tx.commit().await
    }

    /// Starts the operation, writes the creator's rows, runs the steps within the budget and, when all answered,
    /// makes the workspace `active`. Any failure is the step's (or [`RUNNER_STEP`]'s) with its error.
    async fn run_once(&self, op: &Due) -> Result<(), (&'static str, ApiError)> {
        if op.op_state == "pending" {
            self.start(op).await.map_err(runner_error)?;
        }
        self.creator_rows(op).await.map_err(runner_error)?;
        let ws = NewWorkspace {
            org_id: op.org_id,
            workspace_id: WorkspaceId::from_uuid(op.workspace_id),
            name: op.name.clone(),
            created_by: op.created_by,
        };
        let deadline = tokio::time::Instant::now() + self.budget;
        for step in &self.steps {
            match tokio::time::timeout_at(deadline, step.run(&ws)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => return Err((step.name(), error)),
                Err(_) => {
                    return Err((
                        step.name(),
                        ApiError::new(
                            ErrorCode::Unavailable,
                            format!(
                                "The steps' shared {} ran out in the `{}` step.",
                                budget_text(self.budget),
                                step.name()
                            ),
                        ),
                    ));
                }
            }
        }
        let mut tx = self
            .store
            .organization(op.org_id)
            .await
            .map_err(runner_error)?;
        succeed(&mut tx, op).await.map_err(runner_error)?;
        tx.commit().await.map_err(runner_error)
    }

    /// `pending` -> `running`; another worker's start (a lost fence) is not an error.
    async fn start(&self, op: &Due) -> Result<(), StoreError> {
        let mut tx = self.store.organization(op.org_id).await?;
        match operation::start(
            &mut tx,
            Scope::Organization,
            OperationId::from_uuid(op.op_id),
        )
        .await
        {
            Ok(_) => tx.commit().await,
            Err(e) if e.code() == ErrorCode::NotReady => tx.rollback().await,
            Err(e) => Err(api(e)),
        }
    }

    /// The creator's `admin` binding, and its membership when it is a person (membership is a person's only).
    /// Every attempt writes them, so none is lost to a failed attempt; a worker that lost its fence writes
    /// neither once the workspace left `creating`.
    async fn creator_rows(&self, op: &Due) -> Result<(), StoreError> {
        let Some(creator) = op.created_by else {
            return Ok(());
        };
        let mut tx = self.store.workspace(op.org_id, op.workspace_id).await?;
        sqlx::query!(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
             SELECT $1, $2, id, id FROM principals WHERE id = $3 AND kind = 'person' \
             AND EXISTS (SELECT 1 FROM workspaces WHERE org_id = $1 AND id = $2 AND state = 'creating') \
             ON CONFLICT DO NOTHING",
            op.org_id,
            op.workspace_id,
            creator,
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
             SELECT $1, $2, $3, 'admin', $3 \
             WHERE EXISTS (SELECT 1 FROM workspaces WHERE org_id = $1 AND id = $2 AND state = 'creating') \
             ON CONFLICT DO NOTHING",
            op.org_id,
            op.workspace_id,
            creator,
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }
}

/// The open `workspace.create` operations of the workspace: one, since `:retry` takes the workspace row's lock
/// before it opens one; a list so an end never leaves one open.
async fn open_operations(tx: &mut TenantTx, workspace: Uuid) -> Result<Vec<Uuid>, StoreError> {
    let ids = sqlx::query_scalar!(
        "SELECT id FROM org_operations WHERE kind = 'workspace.create' AND target_id = $1 \
         AND state IN ('pending', 'running') ORDER BY created_at, id",
        workspace,
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(ids)
}

/// Ends every open operation of `op`'s workspace with `outcome`, each with the audit record of its end; one already
/// ended meanwhile is skipped.
async fn finish_all(tx: &mut TenantTx, op: &Due, outcome: &Outcome) -> Result<(), StoreError> {
    let scope = Scope::Organization;
    for id in open_operations(tx, op.workspace_id).await? {
        match operation::finish(tx, scope, OperationId::from_uuid(id), outcome).await {
            Ok(ended) => record_operation_end(tx, scope, &ended, outcome, Some(&op.name))
                .await
                .map_err(api)?,
            Err(e) if e.code() == ErrorCode::NotReady => {}
            Err(e) => return Err(api(e)),
        }
    }
    Ok(())
}

/// Every step answered: the workspace `active` and its open operations `succeeded`.
async fn succeed(tx: &mut TenantTx, op: &Due) -> Result<(), StoreError> {
    let moved = sqlx::query!(
        "UPDATE workspaces SET state = 'active', version = version + 1 \
         WHERE id = $1 AND state = 'creating' AND deleted_at IS NULL",
        op.workspace_id,
    )
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if moved == 0 {
        return Ok(());
    }
    let made = ResourceRef::of(WorkspaceId::from_uuid(op.workspace_id));
    finish_all(tx, op, &Outcome::Succeeded(Some(made))).await
}

/// A failed attempt before the 10 minutes: its error on the operation and the next attempt after [`backoff`].
async fn retry_later(
    tx: &mut TenantTx,
    op: &Due,
    step: &str,
    error: Value,
    now: Timestamp,
) -> Result<(), StoreError> {
    let attempts = op.attempts.saturating_add(1);
    let delay = backoff(u32::try_from(attempts).unwrap_or(u32::MAX));
    let next_at = now
        .as_microsecond()
        .saturating_add(i64::try_from(delay.as_micros()).unwrap_or(i64::MAX));
    let progress =
        json!({ "attempts": attempts, "next_at": next_at, "step": step, "error": error });
    sqlx::query!(
        "UPDATE org_operations SET progress = $2::text::jsonb, version = version + 1 \
         WHERE id = $1 AND state IN ('pending', 'running')",
        op.op_id,
        progress.to_string(),
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The 10 minutes are up: every open operation of the workspace `failed`; any workspace but `default` deleted,
/// its purge due now.
///
/// Locks the workspace row before the operations, the order of [`succeed`], so two workers on one workspace never
/// wait on each other (`40P01`).
async fn give_up_on(
    tx: &mut TenantTx,
    op: &Due,
    op_id: OperationId,
    step: &str,
    error: Value,
) -> Result<(), StoreError> {
    let removed = if op.name_key == FIRST_WORKSPACE {
        None
    } else {
        sqlx::query!(
            "UPDATE workspaces SET state = 'deleting', deleted_at = now(), purge_after = now(), \
             version = version + 1 WHERE id = $1 AND state = 'creating' AND deleted_at IS NULL \
             RETURNING version",
            op.workspace_id,
        )
        .fetch_optional(&mut **tx)
        .await?
    };
    finish_all(tx, op, &Outcome::Failed(error.clone())).await?;
    let Some(row) = removed else {
        return Ok(());
    };
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::now_v7(),
            kind: "workspace.create_failed".to_owned(),
            workspace_id: None,
            subject_type: "workspace".to_owned(),
            subject_id: op.workspace_id,
            seq: row.version,
            actor: json!({ "system": NAME }).to_string(),
            data: json!({ "operation": op_id.to_string(), "step": step, "error": error })
                .to_string(),
            schema: 1,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_to_a_minute() {
        let secs: Vec<i64> = (1..=7).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(secs, vec![5, 10, 20, 40, 60, 60, 60]);
        assert_eq!(backoff(0).as_secs(), 5);
    }

    #[test]
    fn the_stored_error_carries_the_support_id_and_not_the_cause() {
        let error = ApiError::new(ErrorCode::Internal, "x").with_cause("secret inside");
        let id = fresh_support_id();
        let object = error_object(&error, id);
        assert_eq!(object["support_id"], id.to_string());
        assert!(!object.to_string().contains("secret inside"));
    }
}
