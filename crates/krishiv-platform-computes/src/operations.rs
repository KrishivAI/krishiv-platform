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

use krishiv_platform_api::audited::record_operation_end;
use krishiv_platform_api::operation::{self, Operation, Outcome, Scope};
use krishiv_platform_api::{new_support_id, store_error};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode, OperationId, PlatformId};
use uuid::Uuid;

use crate::claims::ComputeKey;
use crate::refusal::KRISHIV_COMPUTE_START_FAILED;

/// The kinds of a compute's operations that the pass ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperationKind {
    /// `compute.start`.
    Start,
    /// `compute.stop`.
    Stop,
    /// `compute.restart`.
    Restart,
}

impl OperationKind {
    /// The operation's `kind`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "compute.start",
            Self::Stop => "compute.stop",
            Self::Restart => "compute.restart",
        }
    }

    /// The kind of `text`; `None` for any other operation's.
    #[must_use]
    pub fn of(text: &str) -> Option<Self> {
        [Self::Start, Self::Stop, Self::Restart]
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
            if r.operation_id == Some(id) && r.start_cause.is_none() {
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

/// Ends the open operation `id` of the compute and writes the audit record of its end, for the principal who started
/// it. Every end of a compute's operation comes through here.
///
/// # Errors
/// As [`operation::finish`] and [`record_operation_end`].
pub(crate) async fn finish(
    tx: &mut TenantTx,
    key: &ComputeKey,
    id: OperationId,
    outcome: &Outcome,
) -> Result<Operation, ApiError> {
    let operation = operation::finish(tx, Scope::Workspace(key.workspace_id), id, outcome).await?;
    // The column may name an operation that is none of a compute's (see [`PendingOperation::kind`]).
    if OperationKind::of(&operation.kind).is_none() {
        return Ok(operation);
    }
    let name = sqlx::query_scalar!(
        "SELECT name FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| store_error(StoreError::from(e)))?;
    record_operation_end(
        tx,
        Scope::Workspace(key.workspace_id),
        &operation,
        outcome,
        Some(&name),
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
        "UPDATE compute_claims SET operation_id = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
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
