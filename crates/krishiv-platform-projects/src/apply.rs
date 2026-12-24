// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The apply loop (design note "Deploy", step 2): a housekeeping piece that takes the rows of each `applying`
//! deployment in the order of [`crate::order`], one step a run.
//!
//! A step is three transactions, each going on only while the lease's number is still its own. The first takes the
//! deployment's lease under a new number and nothing else, so that no later error rolls it back. The second asks
//! [`order::next`] and, before a try, counts the attempt, so that a crash counts too. The third reads the
//! deployer's rights again, makes the change through its [`ProjectKind`], and writes the `managed_objects` row, the
//! state and the audit record together. A refusal marks the resource failed. Any other error of a step is counted on
//! the deployment, which then waits longer each time and after [`MAX_STEP_FAILURES`] ends with the error's class.
//! A pass ends after [`MAX_PASS_STEPS`] steps or [`MAX_PASS_TIME`], so that the other housekeeping and a shutdown get
//! their turn.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::access::HoldsCheck;
use krishiv_platform_api::project_kind::{KindChange, ManagedFields, ProjectKind};
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome, RecordTable, write_record,
};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, ProjectDeploymentId, WorkspaceId};
use serde_json::Value;
use uuid::Uuid;

use crate::by::By;
use crate::compare::{Action, Change};
use crate::deploy::missing_rights;
use crate::order;
use crate::plan::{self, Kinds};

/// The `by` of a record of what the loop decided.
const BY_LOOP: &str = "apply_loop";

/// The loop's row in `queue_tasks`.
pub const NAME: &str = "projects.apply";

/// The action of the record of a resource that was applied or failed.
pub const RESOURCE: &str = "project_deployment.apply_resource";

/// The action of the record of a deployment that ended.
pub const END: &str = "project_deployment.end";

/// The class of a resource whose deployer lost a right or was deactivated.
pub const NOT_ALLOWED: &str = "KRISHIV_PROJECT_DEPLOYER_NOT_ALLOWED";

/// The class of a resource whose kind refused the change without a class of its own.
pub const REFUSED: &str = "KRISHIV_PROJECT_CHANGE_REFUSED";

/// The class of a resource that the loop gave up on.
pub const STOPPED: &str = "KRISHIV_PROJECT_APPLY_STOPPED";

/// The class of a resource whose declaration is no longer stored or no longer passes its kind's check.
pub const UNREADABLE: &str = "KRISHIV_PROJECT_RESOURCE_UNREADABLE";

/// How long a holder has one step, and how long a step that failed once waits; each further failure doubles it.
const LEASE_SECONDS: i32 = 30;

/// The failed steps in a row after which a deployment ends.
pub const MAX_STEP_FAILURES: i16 = 5;

/// The most steps of one pass.
pub const MAX_PASS_STEPS: u32 = 100;

/// How long one pass may take new steps.
pub const MAX_PASS_TIME: SignedDuration = SignedDuration::from_secs(10);

/// The words of the resource at which a deployment whose steps kept failing stopped. They do not blame it: the loop
/// read no row to know.
pub const STOPPED_HERE: &str = "the deployment stopped here because its steps kept failing; the cause may not be this resource";

/// How often the loop looks for work: a deployment should not wait long.
const PERIOD: SignedDuration = SignedDuration::from_secs(5);

/// What `platformd` logs of a step that failed: the deployment and the error.
pub type OnError = Arc<dyn Fn(Uuid, &ApiError) + Send + Sync>;

/// The apply loop.
pub struct Apply {
    store: Store,
    holds: Arc<dyn HoldsCheck>,
    kinds: Kinds,
    holder: Uuid,
    on_error: OnError,
    pass_steps: u32,
    pass: Mutex<Pass>,
}

/// The pass that is running: when it began and the steps it took.
#[derive(Debug, Default)]
struct Pass {
    since: Option<Timestamp>,
    steps: u32,
}

impl fmt::Debug for Apply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Apply")
            .field("kinds", &self.kinds.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// A deployment with a step to take.
#[derive(Debug, Clone, Copy)]
struct Due {
    org: Uuid,
    workspace: Uuid,
    id: Uuid,
}

/// The deployment as the holder of its lease has it.
#[derive(Debug, sqlx::FromRow)]
struct Leased {
    target_id: Uuid,
    deployed_by: Uuid,
    run_as: Option<Uuid>,
    resolved_hash: Vec<u8>,
    cancel_asked: bool,
}

/// One row of `project_deployment_resources`.
#[derive(Debug, Clone, sqlx::FromRow)]
struct Resource {
    address: String,
    turn: i32,
    action: String,
    object_id: Option<Uuid>,
    seen_version: String,
    state: String,
    attempts: i16,
    /// The last refusal of a pending resource that is tried again.
    last_refusal: Option<String>,
}

impl Apply {
    /// A loop over `store` that changes objects through `kinds` and asks `holds` for the deployer's rights.
    #[must_use]
    pub fn new(
        store: Store,
        holds: Arc<dyn HoldsCheck>,
        kinds: impl IntoIterator<Item = Arc<dyn ProjectKind>>,
        on_error: OnError,
    ) -> Self {
        Self {
            store,
            holds,
            kinds: kinds.into_iter().map(|k| (k.kind(), k)).collect(),
            holder: Uuid::new_v4(),
            on_error,
            pass_steps: MAX_PASS_STEPS,
            pass: Mutex::default(),
        }
    }

    /// Sets the most steps of a pass, at least one; tests shorten it.
    #[must_use]
    pub fn with_pass_steps(mut self, steps: u32) -> Self {
        self.pass_steps = steps.max(1);
        self
    }

    /// Counts the step taken at `now`. A pass that is at a limit ends, and the next one counts from nothing.
    fn counted(&self, now: Timestamp) -> Step {
        let mut pass = self.pass.lock().unwrap_or_else(PoisonError::into_inner);
        let since = *pass.since.get_or_insert(now);
        pass.steps += 1;
        if pass.steps < self.pass_steps && now.duration_since(since) < MAX_PASS_TIME {
            return Step::More;
        }
        *pass = Pass::default();
        Step::Done
    }

    /// One step of `due`: nothing if another holder has it.
    async fn step(&self, due: Due) -> Result<(), ApiError> {
        let mut tx = self.workspace(due).await?;
        let taken = self.lease(&mut tx, due).await?;
        tx.commit().await.map_err(store_error)?;
        let Some(number) = taken else {
            return Ok(());
        };
        let mut tx = self.workspace(due).await?;
        let Some(leased) = held(&mut tx, due.id, number).await? else {
            return Ok(());
        };
        let rows = resources(&mut tx, due.id).await?;
        let ranked = rows.iter().map(row_of).collect::<Result<Vec<_>, _>>()?;
        let tried = match order::next(&ranked, leased.cancel_asked) {
            order::Step::Try(at) => {
                sqlx::query(
                    "UPDATE project_deployment_resources SET attempts = attempts + 1 \
                     WHERE deployment_id = $1 AND address = $2",
                )
                .bind(due.id)
                .bind(&rows[at].address)
                .execute(&mut *tx)
                .await
                .map_err(refused)?;
                Some(&rows[at])
            }
            order::Step::GiveUp(at) => {
                let words = match &rows[at].last_refusal {
                    Some(refusal) => format!("{}; the last refusal: {refusal}", order::GAVE_UP),
                    None => order::GAVE_UP.to_owned(),
                };
                fail(&mut tx, due, &leased, &rows[at], (STOPPED, &words)).await?;
                release(&mut tx, due.id).await?;
                None
            }
            order::Step::NotRun(all) => {
                for at in all {
                    set_state(&mut tx, due.id, &rows[at].address, order::State::NotRun).await?;
                }
                release(&mut tx, due.id).await?;
                None
            }
            order::Step::End(ended) => {
                end(&mut tx, due, &leased, ended, None).await?;
                None
            }
        };
        tx.commit().await.map_err(store_error)?;
        match tried {
            Some(row) => self.apply(due, number, row).await,
            None => Ok(()),
        }
    }

    /// Counts the step of `due` that ended in `error` and makes it wait, in a transaction of its own; after
    /// [`MAX_STEP_FAILURES`] it ends the deployment, in another, so that the wait stays if ending is refused too.
    async fn failed(&self, due: Due, error: &ApiError) -> Result<(), ApiError> {
        let mut tx = self.workspace(due).await?;
        // Only the lease of this loop, or a free one: the step may have failed before it took it.
        let counted: Option<(i64, i16)> = sqlx::query_as(
            "UPDATE project_deployments SET lease_number = lease_number + 1, lease_holder = $2, \
               lease_until = clock_timestamp() + make_interval(secs => $3 * power(2, least(step_failures, $4))), \
               step_failures = least(step_failures + 1, 32000) \
             WHERE id = $1 AND outcome = 'applying' \
               AND (lease_holder IS NULL OR lease_holder = $2 OR lease_until <= clock_timestamp()) \
             RETURNING lease_number, step_failures",
        )
        .bind(due.id)
        .bind(self.holder)
        .bind(f64::from(LEASE_SECONDS))
        .bind(i32::from(MAX_STEP_FAILURES - 1))
        .fetch_optional(&mut *tx)
        .await
        .map_err(refused)?;
        tx.commit().await.map_err(store_error)?;
        let Some((number, failures)) = counted else {
            return Ok(());
        };
        if failures < MAX_STEP_FAILURES {
            return Ok(());
        }
        let mut tx = self.workspace(due).await?;
        let Some(leased) = held(&mut tx, due.id, number).await? else {
            return Ok(());
        };
        abandon(&mut tx, due, &leased, error).await?;
        tx.commit().await.map_err(store_error)
    }

    /// The last transaction of a try.
    async fn apply(&self, due: Due, number: i64, row: &Resource) -> Result<(), ApiError> {
        let mut tx = self.workspace(due).await?;
        let Some(leased) = held(&mut tx, due.id, number).await? else {
            return Ok(());
        };
        match self.change(&mut tx, due, &leased, row).await {
            Ok(()) => {
                release(&mut tx, due.id).await?;
                tx.commit().await.map_err(store_error)
            }
            Err(error) if matches!(error.code(), ErrorCode::Internal | ErrorCode::Unavailable) => {
                Err(error)
            }
            // Tried again. The words stay on the resource, so that giving up on it can say why.
            Err(error) if matches!(error.code(), ErrorCode::NotReady | ErrorCode::RateLimited) => {
                tx.rollback().await.map_err(store_error)?;
                let mut tx = self.workspace(due).await?;
                if held(&mut tx, due.id, number).await?.is_some() {
                    sqlx::query(
                        "UPDATE project_deployment_resources SET last_refusal = $3 \
                         WHERE deployment_id = $1 AND address = $2",
                    )
                    .bind(due.id)
                    .bind(&row.address)
                    .bind(error.message())
                    .execute(&mut *tx)
                    .await
                    .map_err(refused)?;
                    tx.commit().await.map_err(store_error)?;
                }
                Err(error)
            }
            Err(error) => {
                // The kind may have written a part of the change before it refused.
                tx.rollback().await.map_err(store_error)?;
                let mut tx = self.workspace(due).await?;
                let Some(leased) = held(&mut tx, due.id, number).await? else {
                    return Ok(());
                };
                let class = error.class().unwrap_or(REFUSED).to_owned();
                fail(&mut tx, due, &leased, row, (&class, error.message())).await?;
                release(&mut tx, due.id).await?;
                tx.commit().await.map_err(store_error)
            }
        }
    }

    /// The change of `row`, with its `managed_objects` row, state and record, in `tx`.
    async fn change(
        &self,
        tx: &mut TenantTx,
        due: Due,
        leased: &Leased,
        row: &Resource,
    ) -> Result<(), ApiError> {
        let (kind_name, name) = row
            .address
            .split_once('/')
            .ok_or_else(|| store_error(plan::odd("an address without a kind")))?;
        let kind = self
            .kinds
            .get(kind_name)
            .ok_or_else(|| unreadable("This platform does not serve its kind now."))?;
        let action = action_of(&row.action)?;
        let object = row
            .object_id
            .ok_or_else(|| store_error(plan::odd("a resource without an object id")))?;
        self.allowed(tx, due, leased, (kind_name, &row.address, action))
            .await?;
        let fields = match action {
            Action::Delete => ManagedFields::new(),
            Action::Create | Action::Update => {
                let declared = declared(tx, &leased.resolved_hash).await?;
                let spec = declared
                    .get(&row.address)
                    .ok_or_else(|| unreadable("The deployment does not hold its declaration."))?;
                kind.check(name, spec).map_err(|_| {
                    unreadable("Its declaration no longer passes the check of its kind.")
                })?
            }
        };
        let after = kind
            .apply(
                tx,
                KindChange {
                    action: plan::kind_action(action),
                    id: object,
                    name,
                    fields: &fields,
                    seen: &row.seen_version,
                    deployer: leased.deployed_by,
                    run_as: leased.run_as,
                },
            )
            .await?;
        // The kind has locked the object's row, which a hand edit checks under.
        sqlx::query(
            "DELETE FROM managed_objects WHERE target_id = $1 AND (address = $2 OR object_id = $3)",
        )
        .bind(leased.target_id)
        .bind(&row.address)
        .bind(object)
        .execute(&mut **tx)
        .await
        .map_err(refused)?;
        if let Some(after) = after {
            let applied = Value::Object(after.fields.into_iter().collect());
            sqlx::query(
                "INSERT INTO managed_objects (org_id, workspace_id, object_kind, object_id, target_id, address, \
                 hold, applied) VALUES ($1, $2, $3, $4, $5, $6, 'declared', $7)",
            )
            .bind(due.org)
            .bind(due.workspace)
            .bind(kind_name)
            .bind(object)
            .bind(leased.target_id)
            .bind(&row.address)
            .bind(applied)
            .execute(&mut **tx)
            .await
            .map_err(taken)?;
        }
        set_state(tx, due.id, &row.address, order::State::Done).await?;
        let object = object.to_string();
        let details = [
            ("address", row.address.as_str()),
            ("action", row.action.as_str()),
            ("object_id", object.as_str()),
            ("state", "done"),
        ];
        record(
            tx,
            due,
            leased.deployed_by,
            (RESOURCE, Outcome::Allowed),
            &details,
        )
        .await
    }

    /// Refuses when the deployer is not active or does not hold a right of the change now.
    async fn allowed(
        &self,
        tx: &mut TenantTx,
        due: Due,
        leased: &Leased,
        (kind, address, action): (&str, &str, Action),
    ) -> Result<(), ApiError> {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM principals WHERE id = $1 AND state = 'active')",
        )
        .bind(leased.deployed_by)
        .fetch_one(&mut **tx)
        .await
        .map_err(refused)?;
        if !active {
            return Err(not_allowed("Who deployed this is not active."));
        }
        let caller = Caller {
            org_id: due.org,
            principal_id: leased.deployed_by,
        };
        let change = Change {
            address: address.to_owned(),
            kind: kind.to_owned(),
            action,
            object_id: None,
            seen: String::new(),
            fields: Vec::new(),
        };
        let ws = WorkspaceId::from_uuid(due.workspace).to_string();
        let missing = missing_rights(&*self.holds, &caller, &ws, &self.kinds, &[change]).await?;
        if missing.is_empty() {
            Ok(())
        } else {
            Err(not_allowed(
                "Who deployed this no longer holds a right that this change needs.",
            ))
        }
    }

    /// Takes the lease of `due` under a new number, unless it has ended or a holder's time still runs.
    async fn lease(&self, tx: &mut TenantTx, due: Due) -> Result<Option<i64>, ApiError> {
        sqlx::query_scalar(
            "UPDATE project_deployments SET lease_number = lease_number + 1, lease_holder = $2, \
               lease_until = clock_timestamp() + make_interval(secs => $3) \
             WHERE id = $1 AND outcome = 'applying' \
               AND (lease_until IS NULL OR lease_until <= clock_timestamp()) \
             RETURNING lease_number",
        )
        .bind(due.id)
        .bind(self.holder)
        .bind(f64::from(LEASE_SECONDS))
        .fetch_optional(&mut **tx)
        .await
        .map_err(refused)
    }

    async fn workspace(&self, due: Due) -> Result<TenantTx, ApiError> {
        self.store
            .workspace(due.org, due.workspace)
            .await
            .map_err(store_error)
    }
}

impl Work for Apply {
    fn name(&self) -> &'static str {
        NAME
    }

    fn period(&self) -> SignedDuration {
        PERIOD
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            // The one with the fewest steps that nobody holds, so that a large deployment does not go before every
            // other; one whose step failed keeps a lease, so the others go on meanwhile.
            let due: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
                "SELECT org_id, workspace_id, id FROM project_deployments \
                 WHERE outcome = 'applying' AND (lease_until IS NULL OR lease_until <= clock_timestamp()) \
                 ORDER BY lease_number, created_at, id LIMIT 1",
            )
            .fetch_optional(&mut **tx)
            .await?;
            let Some((org, workspace, id)) = due else {
                *self.pass.lock().unwrap_or_else(PoisonError::into_inner) = Pass::default();
                return Ok(Step::Done);
            };
            let due = Due { org, workspace, id };
            if let Err(error) = self.step(due).await {
                (self.on_error)(id, &error);
                // With nothing written the same one is next again: housekeeping then waits its retry delay.
                if let Err(error) = self.failed(due, &error).await {
                    (self.on_error)(id, &error);
                    return Err(StoreError::from(sqlx::Error::Protocol(
                        "a deployment's failed step could not be recorded".into(),
                    )));
                }
            }
            Ok(self.counted(now))
        })
    }
}

/// The declared resources of the resolved set `hash`, by address. Empty if it is no longer stored.
///
/// # Errors
/// The store refused, or the bytes are not a resolved set.
pub(crate) async fn declared(
    tx: &mut TenantTx,
    hash: &[u8],
) -> Result<BTreeMap<String, Value>, ApiError> {
    let bytes: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT bytes FROM project_blobs WHERE hash = $1")
            .bind(hash)
            .fetch_optional(&mut **tx)
            .await
            .map_err(refused)?;
    let Some(bytes) = bytes else {
        return Ok(BTreeMap::new());
    };
    let odd = || store_error(plan::odd("a resolved set that is not JSON it wrote"));
    let mut set: Value = serde_json::from_slice(&bytes).map_err(|_| odd())?;
    let Some(Value::Array(resources)) = set.get_mut("resources").map(Value::take) else {
        return Err(odd());
    };
    resources
        .into_iter()
        .map(|mut one| {
            let address = one.get("address").and_then(Value::as_str).ok_or_else(odd)?;
            let address = address.to_owned();
            let spec = one.get_mut("spec").map(Value::take).ok_or_else(odd)?;
            Ok((address, spec))
        })
        .collect()
}

/// Marks `row` failed with `class` and `message`, and records it.
async fn fail(
    tx: &mut TenantTx,
    due: Due,
    leased: &Leased,
    row: &Resource,
    (class, message): (&str, &str),
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE project_deployment_resources SET state = 'failed', error_class = $3, error_message = $4 \
         WHERE deployment_id = $1 AND address = $2",
    )
    .bind(due.id)
    .bind(&row.address)
    .bind(class)
    .bind(message)
    .execute(&mut **tx)
    .await
    .map_err(refused)?;
    let outcome = if class == NOT_ALLOWED {
        Outcome::Denied {
            chain: None,
            reason_class: Some(class),
        }
    } else {
        Outcome::Failed {
            reason_class: class,
        }
    };
    let object = row.object_id.map(|id| id.to_string()).unwrap_or_default();
    let details = [
        ("address", row.address.as_str()),
        ("action", row.action.as_str()),
        ("object_id", object.as_str()),
        ("state", "failed"),
        ("error_class", class),
        ("by", BY_LOOP),
    ];
    record(tx, due, leased.deployed_by, (RESOURCE, outcome), &details).await
}

/// Ends a deployment whose steps keep failing: it stops at its first pending resource, which is recorded with the
/// class of `error` and words that do not blame it, and the rest are not run. It parses no row, so that one the loop
/// cannot read does not stop it.
async fn abandon(
    tx: &mut TenantTx,
    due: Due,
    leased: &Leased,
    error: &ApiError,
) -> Result<(), ApiError> {
    let class = error.class().unwrap_or(STOPPED);
    if !leased.cancel_asked {
        let stopped: Option<(String, String, Option<Uuid>)> = sqlx::query_as(
            "UPDATE project_deployment_resources SET state = 'failed', error_class = $2, error_message = $3 \
             WHERE deployment_id = $1 AND turn = (SELECT min(turn) FROM project_deployment_resources \
               WHERE deployment_id = $1 AND state = 'pending') \
             RETURNING address, action, object_id",
        )
        .bind(due.id)
        .bind(class)
        .bind(STOPPED_HERE)
        .fetch_optional(&mut **tx)
        .await
        .map_err(refused)?;
        if let Some((address, action, object)) = stopped {
            let object = object.map(|id| id.to_string()).unwrap_or_default();
            let details = [
                ("address", address.as_str()),
                ("action", action.as_str()),
                ("object_id", object.as_str()),
                ("state", "failed"),
                ("error_class", class),
                ("by", BY_LOOP),
            ];
            let outcome = Outcome::Failed {
                reason_class: class,
            };
            record(tx, due, leased.deployed_by, (RESOURCE, outcome), &details).await?;
        }
    }
    sqlx::query(
        "UPDATE project_deployment_resources SET state = 'not_run' \
         WHERE deployment_id = $1 AND state = 'pending'",
    )
    .bind(due.id)
    .execute(&mut **tx)
    .await
    .map_err(refused)?;
    let ended = if leased.cancel_asked {
        order::Ended::Cancelled
    } else {
        order::Ended::Partial
    };
    end(tx, due, leased, ended, Some(class)).await
}

/// The lease of `id` while its number is `number`, locked until `tx` ends.
async fn held(tx: &mut TenantTx, id: Uuid, number: i64) -> Result<Option<Leased>, ApiError> {
    sqlx::query_as(
        "SELECT target_id, deployed_by, run_as, resolved_hash, \
           cancel_asked_at IS NOT NULL AS cancel_asked \
         FROM project_deployments WHERE id = $1 AND lease_number = $2 AND outcome = 'applying' FOR UPDATE",
    )
    .bind(id)
    .bind(number)
    .fetch_optional(&mut **tx)
    .await
    .map_err(refused)
}

async fn release(tx: &mut TenantTx, id: Uuid) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE project_deployments SET lease_holder = NULL, lease_until = NULL, step_failures = 0 \
         WHERE id = $1",
    )
    .bind(id)
    .execute(&mut **tx)
    .await
    .map(|_| ())
    .map_err(refused)
}

async fn end(
    tx: &mut TenantTx,
    due: Due,
    leased: &Leased,
    ended: order::Ended,
    error_class: Option<&str>,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE project_deployments SET outcome = $2, ended_at = clock_timestamp(), lease_holder = NULL, \
           lease_until = NULL WHERE id = $1",
    )
    .bind(due.id)
    .bind(ended.as_str())
    .execute(&mut **tx)
    .await
    .map_err(refused)?;
    let mut details = vec![("outcome", ended.as_str()), ("by", BY_LOOP)];
    details.extend(error_class.map(|class| ("error_class", class)));
    record(
        tx,
        due,
        leased.deployed_by,
        (END, Outcome::Allowed),
        &details,
    )
    .await
}

async fn resources(tx: &mut TenantTx, id: Uuid) -> Result<Vec<Resource>, ApiError> {
    sqlx::query_as(
        "SELECT address, turn, action, object_id, seen_version, state, attempts, last_refusal \
         FROM project_deployment_resources WHERE deployment_id = $1 ORDER BY turn",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(refused)
}

async fn set_state(
    tx: &mut TenantTx,
    id: Uuid,
    address: &str,
    state: order::State,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE project_deployment_resources SET state = $3 \
         WHERE deployment_id = $1 AND address = $2",
    )
    .bind(id)
    .bind(address)
    .bind(state.as_str())
    .execute(&mut **tx)
    .await
    .map(|_| ())
    .map_err(refused)
}

/// The record of what the loop did for `deployer`: it has no token and no request. What the loop decided itself
/// says so in `by`.
async fn record(
    tx: &mut TenantTx,
    due: Due,
    deployer: Uuid,
    (action, outcome): (&'static str, Outcome<'_>),
    details: &[(&str, &str)],
) -> Result<(), ApiError> {
    let by = By {
        caller: Caller {
            org_id: due.org,
            principal_id: deployer,
        },
        token: None,
        support: None,
    };
    let signature = by.signature(tx).await?;
    let id = ProjectDeploymentId::from_uuid(due.id).to_string();
    let mut record = AuditRecord::new(Uuid::new_v4(), RecordTable::Workspace, action, outcome);
    signature.sign(&mut record);
    record.object = Some(Object {
        kind: "project_deployment",
        id: Some(&id),
        name: None,
    });
    record.details = details;
    write_record(tx, &record)
        .await
        .map(|_| ())
        .map_err(store_error)
}

fn row_of(row: &Resource) -> Result<order::Row, ApiError> {
    let odd = || store_error(plan::odd("a resource row it did not write"));
    Ok(order::Row {
        turn: u32::try_from(row.turn).map_err(|_| odd())?,
        action: action_of(&row.action)?,
        state: match row.state.as_str() {
            "pending" => order::State::Pending,
            "done" => order::State::Done,
            "failed" => order::State::Failed,
            "not_run" => order::State::NotRun,
            _ => return Err(odd()),
        },
        attempts: u16::try_from(row.attempts).map_err(|_| odd())?,
    })
}

fn action_of(text: &str) -> Result<Action, ApiError> {
    match text {
        "create" => Ok(Action::Create),
        "update" => Ok(Action::Update),
        "delete" => Ok(Action::Delete),
        _ => Err(store_error(plan::odd("an action it did not write"))),
    }
}

/// A refused `managed_objects` row: another target holds the object by now, which no retry changes.
fn taken(e: sqlx::Error) -> ApiError {
    if e.as_database_error()
        .is_some_and(sqlx::error::DatabaseError::is_unique_violation)
    {
        return ApiError::new(
            ErrorCode::Conflict,
            "Another target manages this object now.",
        );
    }
    refused(e)
}

fn not_allowed(message: &str) -> ApiError {
    ApiError::new(ErrorCode::PermissionDenied, message).with_class(NOT_ALLOWED, None)
}

fn unreadable(message: &str) -> ApiError {
    ApiError::new(ErrorCode::Conflict, message).with_class(UNREADABLE, None)
}

fn refused(e: sqlx::Error) -> ApiError {
    store_error(StoreError::from(e))
}
