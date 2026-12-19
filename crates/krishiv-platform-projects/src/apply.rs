// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The apply loop (design note "Deploy", step 2): a housekeeping piece that takes the rows of each `applying`
//! deployment in the order of [`crate::order`], one step a run.
//!
//! A step is two transactions. The first takes the deployment's lease under a new number, asks [`order::next`] and,
//! before a try, counts the attempt, so that a crash counts too. The second goes on only while the number is still
//! its own: it reads the deployer's rights again, makes the change through its [`ProjectKind`], and writes the
//! `managed_objects` row, the state and the audit record together. A refusal marks the resource failed; a store or
//! internal error leaves it pending with the lease, so that it is tried again when the lease ends.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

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

/// How long a holder has one step, and how long a step that failed waits for its next try.
const LEASE_SECONDS: i32 = 30;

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
    lease_number: i64,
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
        }
    }

    /// One step of `due`: nothing if another holder has it.
    async fn step(&self, due: Due) -> Result<(), ApiError> {
        let mut tx = self.workspace(due).await?;
        let Some(leased) = self.lease(&mut tx, due).await? else {
            return tx.commit().await.map_err(store_error);
        };
        let rows = resources(&mut tx, due.id).await?;
        let ranked = rows.iter().map(row_of).collect::<Result<Vec<_>, _>>()?;
        let next = order::next(&ranked, leased.cancel_asked);
        let tried = match next {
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
                let failure = (STOPPED, order::GAVE_UP);
                self.fail(&mut tx, due, &leased, &rows[at], failure).await?;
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
                end(&mut tx, due, &leased, ended).await?;
                None
            }
        };
        tx.commit().await.map_err(store_error)?;
        match tried {
            Some(row) => self.apply(due, leased.lease_number, row).await,
            None => Ok(()),
        }
    }

    /// The second transaction of a try.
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
            Err(error) => {
                // The kind may have written a part of the change before it refused.
                tx.rollback().await.map_err(store_error)?;
                let mut tx = self.workspace(due).await?;
                let Some(leased) = held(&mut tx, due.id, number).await? else {
                    return Ok(());
                };
                let class = error.class().unwrap_or(REFUSED).to_owned();
                self.fail(&mut tx, due, &leased, row, (&class, error.message()))
                    .await?;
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
            .map_err(refused)?;
        }
        set_state(tx, due.id, &row.address, order::State::Done).await?;
        let details = [("address", row.address.as_str()), ("state", "done")];
        record(tx, due, leased.deployed_by, RESOURCE, &details).await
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

    /// Marks `row` failed with `class` and `message`, and records it.
    async fn fail(
        &self,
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
        let details = [
            ("address", row.address.as_str()),
            ("state", "failed"),
            ("error_class", class),
        ];
        record(tx, due, leased.deployed_by, RESOURCE, &details).await
    }

    /// Takes the lease of `due` under a new number, unless it has ended or a holder's time still runs.
    async fn lease(&self, tx: &mut TenantTx, due: Due) -> Result<Option<Leased>, ApiError> {
        sqlx::query_as(
            "UPDATE project_deployments SET lease_number = lease_number + 1, lease_holder = $2, \
               lease_until = clock_timestamp() + make_interval(secs => $3) \
             WHERE id = $1 AND outcome = 'applying' \
               AND (lease_until IS NULL OR lease_until <= clock_timestamp()) \
             RETURNING lease_number, target_id, deployed_by, run_as, resolved_hash, \
               cancel_asked_at IS NOT NULL AS cancel_asked",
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
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            // The oldest that nobody holds: one whose step failed keeps its lease, so the others go on meanwhile.
            let due: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
                "SELECT org_id, workspace_id, id FROM project_deployments \
                 WHERE outcome = 'applying' AND (lease_until IS NULL OR lease_until <= clock_timestamp()) \
                 ORDER BY created_at, id LIMIT 1",
            )
            .fetch_optional(&mut **tx)
            .await?;
            let Some((org, workspace, id)) = due else {
                return Ok(Step::Done);
            };
            let due = Due { org, workspace, id };
            if let Err(error) = self.step(due).await {
                (self.on_error)(id, &error);
            }
            Ok(Step::More)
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

/// The lease of `id` while its number is `number`, locked until `tx` ends.
async fn held(tx: &mut TenantTx, id: Uuid, number: i64) -> Result<Option<Leased>, ApiError> {
    sqlx::query_as(
        "SELECT lease_number, target_id, deployed_by, run_as, resolved_hash, \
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
        "UPDATE project_deployments SET lease_holder = NULL, lease_until = NULL WHERE id = $1",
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
    let details = [("outcome", ended.as_str())];
    record(tx, due, leased.deployed_by, END, &details).await
}

async fn resources(tx: &mut TenantTx, id: Uuid) -> Result<Vec<Resource>, ApiError> {
    sqlx::query_as(
        "SELECT address, turn, action, object_id, seen_version, state, attempts \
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
        "UPDATE project_deployment_resources SET state = $3 WHERE deployment_id = $1 AND address = $2",
    )
    .bind(id)
    .bind(address)
    .bind(state.as_str())
    .execute(&mut **tx)
    .await
    .map(|_| ())
    .map_err(refused)
}

/// The record of what the loop did for `deployer`: it has no token and no request.
async fn record(
    tx: &mut TenantTx,
    due: Due,
    deployer: Uuid,
    action: &'static str,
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
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        action,
        Outcome::Allowed,
    );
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

fn not_allowed(message: &str) -> ApiError {
    ApiError::new(ErrorCode::PermissionDenied, message).with_class(NOT_ALLOWED, None)
}

fn unreadable(message: &str) -> ApiError {
    ApiError::new(ErrorCode::Conflict, message).with_class(UNREADABLE, None)
}

fn refused(e: sqlx::Error) -> ApiError {
    store_error(StoreError::from(e))
}
