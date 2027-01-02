// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The operation of a person's `:start`, `:stop` or `:restart` ("Answers of the actions"), from its `202` to
//! its end.
//!
//! The request makes it in the transaction that asks the change and leaves its id on the claim row
//! (`compute_claims.operation_id`), unless it ended at once (a `:start` of a compute a member serves, a `:stop`
//! of one with no live member). One operation is in flight per compute *(mine)*: a second ask of the same kind
//! answers with it, an ask of another kind ends it `cancelled` and takes its place.
//!
//! The reconcile pass reads it with its snapshot and ends it once the compute is where it was asked to be
//! ([`crate::reconcile`]'s [`Action::EndOperation`](crate::reconcile::Action::EndOperation)): a start or restart
//! `succeeded` when the asked cause was taken and a running member takes new sessions, `failed` with
//! [`KRISHIV_COMPUTE_START_FAILED`] when the member it started failed (its `state_reason` in `details`); a stop
//! `succeeded` when no member is live; either `cancelled` when the compute's intent moved the other way. The end is
//! [`end`], the workspace's own transaction (the application role), so the loop's cross-organization role has no
//! write on `operations`; it locks the claim row first and ends the operation only while the row still names it,
//! the pass still holds the claim, no start is asked and the compute's generation (read after the lock) is the
//! snapshot's ([`EndFence`]), so a pass that lost the race to a new ask (of either kind) ends nothing.

use jiff::Timestamp;
use krishiv_platform_api::audited::record_operation_end;
use krishiv_platform_api::operation::{self, Operation, Outcome, Scope};
use krishiv_platform_api::{new_support_id, store_error};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, PlatformId};
use uuid::Uuid;

use crate::claims::ComputeKey;
use crate::refusal::KRISHIV_COMPUTE_START_FAILED;
use crate::start_queue::Class;

/// The kinds of a compute's operations that the pass ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperationKind {
    /// `compute.start`.
    Start,
    /// `compute.stop`.
    Stop,
    /// `compute.restart`.
    Restart,
    /// `compute.resize`.
    Resize,
}

/// The kind of the cancel of a query on a compute, which its request ends and not the pass.
pub(crate) const QUERY_CANCEL: &str = "compute.query_cancel";

impl OperationKind {
    /// The operation's `kind`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "compute.start",
            Self::Stop => "compute.stop",
            Self::Restart => "compute.restart",
            Self::Resize => "compute.resize",
        }
    }

    /// The kind of `text`; `None` for any other operation's.
    #[must_use]
    pub fn of(text: &str) -> Option<Self> {
        [Self::Start, Self::Stop, Self::Restart, Self::Resize]
            .into_iter()
            .find(|k| k.as_str() == text)
    }
}

/// The operation the claim row names (the pass's snapshot).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PendingOperation {
    /// Its id.
    pub id: Uuid,
    /// Its kind; `None` when the row is gone (removed 7 days after it ended) or names another kind: the pass
    /// clears the column.
    pub kind: Option<OperationKind>,
    /// Until when a `:start` waits for a start slot (`compute_claims.operation_deadline`).
    pub deadline: Option<Timestamp>,
    /// Its progress says that it waits for a start slot (the `queued` progress).
    pub queued: bool,
}

/// How the pass ends an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperationEnd {
    /// The compute is where it was asked to be.
    Succeeded,
    /// The member this start made failed.
    Failed {
        /// That member.
        member: Uuid,
    },
    /// The `:start` got no start slot before its own deadline ([`crate::start_queue`]).
    QueueTimeout,
    /// The compute's intent moved the other way (or the column names no operation of these kinds).
    Cancelled,
}

/// What the pass read when it planned an end: the claim it holds and the compute's generation in its snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndFence {
    /// The pass's claim (`lease_owner`, `lease_epoch`): a pass that lost it ends nothing.
    pub holder: Uuid,
    /// The claim's epoch.
    pub epoch: i64,
    /// `computes.generation` in the snapshot the end was planned from.
    pub generation: i64,
    /// The asked start waits in the queue of starts, so the end is its own: else an asked start ends nothing.
    pub queued: bool,
}

/// What [`end`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EndAnswer {
    /// The operation ended and the claim row's column is clear.
    Ended,
    /// Nothing: the compute moved since the snapshot (a new ask took its place, an ask of the same kind answered
    /// with the same id, a start is asked, or the generation is not the snapshot's). The next pass plans the end
    /// again.
    Moved,
    /// Nothing: the pass no longer holds the claim (its row is gone, or another holder or epoch has it).
    Lost,
}

/// Ends `id` with `outcome` and clears the claim row's column, while the locked claim row is still held by
/// `fence`'s claim, still names `id`, asks no start, and the compute's generation is still the snapshot's
/// (Fable a0f785a75, finding 2).
///
/// The claim row is locked by one statement and the generation read by the next: under read committed a
/// statement's snapshot is taken when it starts, so the second one sees every ask that committed while the first
/// waited for the lock (an ask locks the claim row before it raises the generation). A join in the locking
/// statement would compare the generation of the statement's snapshot, from before that wait (Fable b3a6c1fb3,
/// nit 2).
///
/// # Errors
/// The database.
pub async fn end(
    store: &Store,
    key: &ComputeKey,
    fence: EndFence,
    id: Uuid,
    outcome: &Outcome,
) -> Result<EndAnswer, StoreError> {
    let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
    let row = sqlx::query!(
        "SELECT operation_id, start_cause, lease_owner, lease_epoch FROM compute_claims \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 FOR UPDATE",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await?;
    let answer = match row {
        Some(r) if r.lease_owner == Some(fence.holder) && r.lease_epoch == fence.epoch => {
            if r.operation_id == Some(id) && (fence.queued || r.start_cause.is_none()) {
                let generation = sqlx::query_scalar!(
                    "SELECT generation FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
                    key.org_id,
                    key.workspace_id,
                    key.compute_id,
                )
                .fetch_optional(&mut *tx)
                .await?;
                if generation == Some(fence.generation) {
                    EndAnswer::Ended
                } else {
                    EndAnswer::Moved
                }
            } else {
                EndAnswer::Moved
            }
        }
        _ => EndAnswer::Lost,
    };
    if answer != EndAnswer::Ended {
        tx.rollback().await?;
        return Ok(answer);
    }
    finish_open(&mut tx, key, id, outcome).await?;
    clear(&mut tx, key).await?;
    tx.commit().await?;
    Ok(EndAnswer::Ended)
}

/// The progress of a `:start` while it waits for a start slot: since when this operation waits, and the class it waits
/// in. [`admitted`] and [`finish_open`] clear it.
pub(crate) fn queued(since: Timestamp, class: Class) -> serde_json::Value {
    serde_json::json!({
        "state": "queued",
        "queued_since": since.to_string(),
        "class": class.as_str(),
    })
}

/// Clears the [`queued`] progress of `id` after the pass gave the compute its slot. In a transaction of its own, since
/// the loop's role has no write on `operations`; the next pass repeats one that was lost. The claim row is locked
/// first, so no ask comes between the check and the write.
///
/// # Errors
/// The database.
pub(crate) async fn admitted(store: &Store, key: &ComputeKey, id: Uuid) -> Result<(), StoreError> {
    let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
    let held = sqlx::query_scalar!(
        "SELECT operation_id FROM compute_claims \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 FOR UPDATE",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
    let running = sqlx::query_scalar!(
        "SELECT desired_state = 'running' AS \"running!\" FROM computes \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await?;
    if held != Some(id) || running != Some(true) {
        return tx.rollback().await;
    }
    unqueue(&mut tx, key.workspace_id, id).await?;
    tx.commit().await
}

/// Clears `id`'s progress when it is [`queued`]'s; any other progress stays.
async fn unqueue(tx: &mut TenantTx, workspace_id: Uuid, id: Uuid) -> Result<(), StoreError> {
    let (scope, id) = (Scope::Workspace(workspace_id), OperationId::from_uuid(id));
    let progress = match operation::get(tx, scope, id).await {
        Ok(op) => op.progress,
        Err(e) if e.code() == ErrorCode::NotFound => None,
        Err(e) => return Err(unwritten(&e)),
    };
    if progress.is_some_and(|p| p.get("state").is_some_and(|s| s == "queued")) {
        operation::report(tx, scope, id, None)
            .await
            .map_err(|e| unwritten(&e))?;
    }
    Ok(())
}

fn unwritten(e: &ApiError) -> StoreError {
    StoreError::Refused(format!("a compute operation's progress: {}", e.message()))
}

/// Ends the open operation `id` of the compute and writes the audit record of its end, for the principal who started
/// it, after clearing its [`queued`] progress. Every end of a compute's operation comes through here.
///
/// # Errors
/// As [`operation::finish`] and [`record_operation_end`].
pub(crate) async fn finish(
    tx: &mut TenantTx,
    key: &ComputeKey,
    id: OperationId,
    outcome: &Outcome,
) -> Result<Operation, ApiError> {
    unqueue(tx, key.workspace_id, id.as_uuid())
        .await
        .map_err(store_error)?;
    let operation = operation::finish(tx, Scope::Workspace(key.workspace_id), id, outcome).await?;
    // The column may name an operation that is none of a compute's (see [`PendingOperation::kind`]).
    if OperationKind::of(&operation.kind).is_none() && operation.kind != QUERY_CANCEL {
        return Ok(operation);
    }
    let name = sqlx::query_scalar!(
        "SELECT name FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| store_error(StoreError::from(e)))?;
    record_operation_end(
        tx,
        Scope::Workspace(key.workspace_id),
        &operation,
        outcome,
        name.as_deref(),
    )
    .await?;
    Ok(operation)
}

/// Ends `id` when it has not ended (one removed or ended already is left as it is).
///
/// # Errors
/// The database.
pub(crate) async fn finish_open(
    tx: &mut TenantTx,
    key: &ComputeKey,
    id: Uuid,
    outcome: &Outcome,
) -> Result<(), StoreError> {
    match finish(tx, key, OperationId::from_uuid(id), outcome).await {
        Ok(_) => Ok(()),
        Err(e) if matches!(e.code(), ErrorCode::NotReady | ErrorCode::NotFound) => Ok(()),
        Err(e) => Err(StoreError::Refused(format!(
            "a compute operation's end: {}",
            e.message()
        ))),
    }
}

/// Clears the claim row's operation.
///
/// # Errors
/// The database.
pub(crate) async fn clear(tx: &mut sqlx::PgConnection, key: &ComputeKey) -> Result<(), StoreError> {
    sqlx::query!(
        "UPDATE compute_claims SET operation_id = NULL, operation_deadline = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// The error object of a start that got no start slot: `class`, and `reason` in `details`.
pub(crate) fn not_started(
    class: &str,
    message: &str,
    hint: &str,
    reason: &str,
) -> serde_json::Value {
    serde_json::json!({
        "code": ErrorCode::Unavailable,
        "class": class,
        "message": message,
        "hint": hint,
        "details": { "reason": reason },
        "support_id": new_support_id().to_string(),
    })
}

/// The failed start's error object: [`KRISHIV_COMPUTE_START_FAILED`], the member's `state_reason` in
/// `details` (`workspace_deleting`, `local_users_exhausted`...).
#[must_use]
pub fn start_failed(state_reason: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "code": ErrorCode::Unavailable,
        "class": KRISHIV_COMPUTE_START_FAILED,
        "message": "The compute did not start.",
        "hint": "See the compute's events for why; start it again once the cause is gone.",
        "details": { "state_reason": state_reason },
        "support_id": new_support_id().to_string(),
    })
}
