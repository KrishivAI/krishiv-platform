// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Where a statement goes: its compute by name ([`compute_named`]), the member it is on ([`placement`]), the member
//! that takes it now or the start it asks for ([`start_for_statement`]), and where that start is
//! ([`waiting_for_start`]).

use krishiv_platform_store::{Store, StoreError, TenantTx};
use uuid::Uuid;

use super::{NotRun, Owner};
use crate::admission::Admission;
use crate::claims::ComputeKey;
use crate::start::{AskError, Asked, AskedStart, Gate, Outside, ask_start, gate_unlocked};
use crate::start_queue::{self, EndedAs};

/// The live compute named by `name_key` in the workspace: its id and its name as written. `None` for no such
/// compute, or a deleted one.
///
/// # Errors
/// The database.
pub async fn compute_named(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    name_key: &str,
) -> Result<Option<(Uuid, String)>, StoreError> {
    let mut tx = store.workspace(org_id, workspace_id).await?;
    let row = sqlx::query!(
        "SELECT id, name FROM computes \
         WHERE org_id = $1 AND workspace_id = $2 AND name_key = $3 AND deleted_at IS NULL",
        org_id,
        workspace_id,
        name_key,
    )
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row.map(|r| (r.id, r.name)))
}

/// The live compute named by `name_key` in the workspace, read in the caller's transaction (whose policies keep it
/// to the organization).
///
/// # Errors
/// The database.
pub(crate) async fn compute_named_in(
    tx: &mut TenantTx,
    workspace_id: Uuid,
    name_key: &str,
) -> Result<Option<Uuid>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM computes WHERE workspace_id = $1 AND name_key = $2 AND deleted_at IS NULL",
    )
    .bind(workspace_id)
    .bind(name_key)
    .fetch_optional(&mut **tx)
    .await?)
}

/// Where a statement's calls go: its compute's name (the answer's `compute`), and its member's in-cell address
/// while the member is not gone (no row, or `stopped`/`failed`: a draining member serves until its grace
/// ends).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    /// The compute's name (a deleted compute's too).
    pub compute_name: String,
    /// The member's address; `None` when the statement names no member or the member is gone.
    pub member_address: Option<String>,
    /// The member's catalog calls take a statement's signed assertion (`act_as_path = 'statement'`, C-6); `false`
    /// when the member is gone.
    pub member_act_as_statement: bool,
}

/// The [`Placement`] of a statement on `compute_id` with `member_id`. `None` when the compute row is gone.
///
/// # Errors
/// The database.
pub async fn placement(
    store: &Store,
    owner: &Owner,
    compute_id: Uuid,
    member_id: Option<Uuid>,
) -> Result<Option<Placement>, StoreError> {
    let mut tx = store.workspace(owner.org_id, owner.workspace_id).await?;
    let row = sqlx::query!(
        "SELECT c.name, m.address, coalesce(m.act_as_path = 'statement', false) AS \"act_as_statement!\" \
         FROM computes c \
         LEFT JOIN compute_members m ON m.org_id = c.org_id AND m.workspace_id = c.workspace_id \
              AND m.compute_id = c.id AND m.id = $4 AND m.state NOT IN ('stopped', 'failed') \
         WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.id = $3",
        owner.org_id,
        owner.workspace_id,
        compute_id,
        member_id,
    )
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row.map(|r| Placement {
        compute_name: r.name,
        member_address: r.address,
        member_act_as_statement: r.act_as_statement,
    }))
}

/// What a statement route does with a compute before it submits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForStatement {
    /// A member takes sessions: submit to it, at its in-cell `address`.
    Serving {
        /// The member.
        member_id: Uuid,
        /// Its in-cell address.
        address: String,
        /// Its catalog calls take a statement's signed assertion (`act_as_path = 'statement'`, C-6).
        act_as_statement: bool,
    },
    /// No member takes sessions: the start gate passed and the compute is starting (the row stays `pending`).
    Starting(Asked),
}

/// The start gate for a statement, on every call: the compute row is read without a lock and, when it is live and
/// should run, the gate is asked on it and the outside causes; then a member that takes sessions answers at once
/// and nothing is written (a busy compute never takes a write and a pass per statement). A compute a person
/// stopped or deleted is never served by a member the reconcile has not stopped yet. Otherwise [`ask_start`] with
/// [`AskedStart::Statement`], whose locked read answers.
///
/// # Errors
/// [`AskError::Refused`] (the caller answers with [`crate::refusal::GateRefusal::error_class`]),
/// [`AskError::NotFound`], or the database.
pub async fn start_for_statement(
    store: &Store,
    key: &ComputeKey,
    outside: &Outside,
    admission: &Admission,
) -> Result<ForStatement, AskError> {
    let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
    if gate_unlocked(&mut tx, key, AskedStart::Statement, outside).await? != Gate::Open {
        tx.commit().await?;
        return Ok(ForStatement::Starting(
            ask_start(store, key, AskedStart::Statement, outside, admission).await?,
        ));
    }
    let serving = serving_member(&mut tx, key).await?;
    tx.commit().await?;
    if let Some(ServingMember {
        member_id,
        address,
        act_as_statement,
    }) = serving
    {
        return Ok(ForStatement::Serving {
            member_id,
            address,
            act_as_statement,
        });
    }
    Ok(ForStatement::Starting(
        ask_start(store, key, AskedStart::Statement, outside, admission).await?,
    ))
}

/// For a statement that is not to start its compute: that a member takes sessions now, read without writing.
///
/// # Errors
/// [`AskError::NotRunning`] when none does, [`AskError::Refused`] as the gate, or the database.
pub(crate) async fn serves_statements(
    store: &Store,
    key: &ComputeKey,
    outside: &Outside,
) -> Result<(), AskError> {
    let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
    let gate = gate_unlocked(&mut tx, key, AskedStart::Statement, outside).await?;
    let serving = gate == Gate::Open && serving_member(&mut tx, key).await?.is_some();
    tx.commit().await?;
    if serving {
        Ok(())
    } else {
        Err(AskError::NotRunning)
    }
}

/// A member that takes sessions, as [`serving_member`] reads it.
pub(crate) struct ServingMember {
    pub(crate) member_id: Uuid,
    pub(crate) address: String,
    pub(crate) act_as_statement: bool,
}

/// The newest member of the compute that takes sessions, with its in-cell address and act-as path.
pub(crate) async fn serving_member(
    tx: &mut sqlx::PgConnection,
    key: &ComputeKey,
) -> Result<Option<ServingMember>, StoreError> {
    let serving = sqlx::query!(
        "SELECT id, address AS \"address!\", act_as_path = 'statement' AS \"act_as_statement!\" \
         FROM compute_members \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
           AND state = 'running' AND accepts_new AND address IS NOT NULL \
         ORDER BY created_at DESC, id LIMIT 1",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(StoreError::Database)?;
    Ok(serving.map(|m| ServingMember {
        member_id: m.id,
        address: m.address,
        act_as_statement: m.act_as_statement,
    }))
}

/// Where a start a statement waits on is, read **without writing**: the route that waits polls this, so a wait
/// never takes a write a poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Waiting {
    /// A member takes sessions: submit to it.
    Serving {
        /// The member.
        member_id: Uuid,
        /// Its in-cell address.
        address: String,
        /// Its catalog calls take a statement's signed assertion (`act_as_path = 'statement'`, C-6).
        act_as_statement: bool,
    },
    /// The compute should run and the gate passes, but no member takes sessions yet.
    Starting,
    /// The gate passes and the compute's start waits for a start slot.
    Queued,
    /// The compute is no longer asked to run (a person stopped or deleted it, it is gone, or its start got no start
    /// slot), or the gate refuses now: the statement will not run on this start.
    Off(NotRun),
}

/// The [`Waiting`] of a compute a statement waits on: the start gate on the unlocked compute row and the
/// outside causes, then the serving member.
///
/// # Errors
/// The database.
pub async fn waiting_for_start(
    store: &Store,
    key: &ComputeKey,
    outside: &Outside,
) -> Result<Waiting, StoreError> {
    let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
    let gate = match gate_unlocked(&mut tx, key, AskedStart::Statement, outside).await {
        Ok(gate) => gate,
        Err(
            AskError::Refused(_)
            | AskError::NotFound
            | AskError::NotRunning
            | AskError::Full(_)
            | AskError::Quota(_),
        ) => Gate::Closed,
        Err(AskError::Store(e)) => return Err(e),
    };
    let serving = if gate == Gate::Open {
        serving_member(&mut tx, key).await?
    } else {
        None
    };
    let ended = if gate == Gate::Closed {
        ended_turn(&mut tx, key).await?
    } else {
        None
    };
    tx.commit().await?;
    Ok(match (gate, serving) {
        (Gate::Closed, _) => Waiting::Off(ended.map_or(NotRun::NoMember, NotRun::from)),
        (Gate::Queued, _) => Waiting::Queued,
        (Gate::Open, None) => Waiting::Starting,
        (Gate::Open, Some(m)) => Waiting::Serving {
            member_id: m.member_id,
            address: m.address,
            act_as_statement: m.act_as_statement,
        },
    })
}

/// Why the compute's last asked start got no start slot, until the next start is asked.
async fn ended_turn(
    tx: &mut sqlx::PgConnection,
    key: &ComputeKey,
) -> Result<Option<EndedAs>, StoreError> {
    let stored = sqlx::query_scalar!(
        "SELECT start_ended_as FROM compute_claims \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
    start_queue::ended_as(stored.as_deref())
}
