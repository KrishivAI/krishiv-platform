// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The start and stop paths: the writes that change a compute's `desired_state` and wake the reconcile loop.
//!
//! Each path is one transaction of the compute's workspace (the application role) and follows the loop store's
//! lock order ([`crate::claims`]): **the claim row first** (`SELECT ... FROM compute_claims ... FOR UPDATE`), then
//! the `computes` row. A start runs [`start_gate`] on the causes read in that transaction and, only when it
//! passes, takes a place in the queue of starts ([`crate::start_queue`]), clears `stop_reason` where the gate says so,
//! recomputes `start_refusal`, bumps `generation` and leaves its cause on the claim row (`start_cause`) for the pass
//! that gets the start slot: that pass sets `desired_state = running` and inserts the member. **A refused start writes
//! nothing**, and neither does one a full queue does not take. On a compute that should run already the gate runs too and the cause is
//! left with a wake, `desired_state` and `generation` untouched: the plan inserts a member with it at once
//! (whatever crash backoff was pending, billed by the asked cause), or clears it when a member already serves
//! (`reconcile`'s `ClearAsked`). A person's stop sets `desired_state = stopped` with `stop_reason = Spec` and voids
//! a cause no pass took yet, except on a compute stopped for its organisation's certificate while the issue is in
//! backoff: that stop reason is the certificate cause, so the row is left as it is.
//!
//! A resize ([`ask_resize`]) writes the compute's `size` and bumps `generation`; on a compute that should run
//! it runs the gate first (a resize refused there writes nothing, so a cap never leaves the compute stopped
//! half way) and leaves the cause `resize`, which no later start's cause replaces until the pass takes it: the
//! pass drains the member of the old size and starts one of the new size once it ended.
//!
//! All of them make the compute due at once. With no holder, `due_at = least(due_at, now())` (a pass's timer had put it
//! ahead). While a pass holds the claim, `due_at = greatest(now(), due_at + 1 µs)`: the holder keeps a `due_at`
//! later than the one it claimed ([`crate::claims::Fenced::finish`]), so the due time must move past the claimed
//! one even when the database's clock reads the same microsecond, or lags the loop's clock that wrote it. Both
//! then notify [`CHANNEL`], which wakes a loop before its timer (the notification is sent at commit).

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::{Store, StoreError, TenantTx};

use crate::admission::Admission;
use crate::claims::{self, CHANNEL, ComputeKey, StartCause};
use crate::compute_state::{DesiredState, StopReason};
use crate::operations::{self, OperationKind};
use crate::quota;
use crate::refusal::{
    GateRefusal, RefusalCauses, StartPath, WorkloadCheck, start_gate, start_refusal,
};
use crate::router_table;
use crate::start_queue::{self, Class, Full};
use crate::statements::RESUBMIT_WINDOW;

/// A start path's cause (`compute_claims.start_cause`), which also names the path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AskedStart {
    /// A person's `:start` (the console's Start): the gate leaves out a person's stop and a crash loop.
    Start,
    /// The router's `:wake`.
    Wake,
    /// A statement (the console, the statement API, the CLI's platform path) or a job's session.
    Statement,
    /// A scheduled start.
    Scheduled,
}

impl AskedStart {
    /// The cause the pass copies onto the member it inserts.
    #[must_use]
    pub const fn cause(self) -> StartCause {
        match self {
            Self::Start => StartCause::Start,
            Self::Wake => StartCause::Wake,
            Self::Statement => StartCause::Statement,
            Self::Scheduled => StartCause::Scheduled,
        }
    }

    /// The class of its place in the queue of starts.
    #[must_use]
    pub const fn class(self) -> Class {
        match self {
            Self::Start | Self::Wake | Self::Statement => Class::Interactive,
            Self::Scheduled => Class::Job,
        }
    }

    /// The gate's path.
    #[must_use]
    pub const fn path(self) -> StartPath {
        match self {
            Self::Start => StartPath::ManualStart,
            Self::Wake | Self::Statement | Self::Scheduled => StartPath::OnDemand,
        }
    }
}

/// The causes that live outside the compute manager's tables, read by the caller for this call. `deleted`,
/// `stop_reason` and the workload are read from the locked row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per outside cause of the spec's list"
)]
pub struct Outside {
    /// The admin run state refuses by plan.
    pub plan: bool,
    /// The admin run state refuses by spending cap.
    pub spending_cap: bool,
    /// The admin run state refuses by quota.
    pub quota: bool,
    /// The organisation's `org_certificates` row is `issued` (true where there is no such row).
    pub org_certificate_issued: bool,
    /// The organization's `kind` is `operations`, read again at each start.
    pub in_operations_workspace: bool,
}

/// What a path did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Asked {
    /// A start of a stopped compute waits for a start slot ([`crate::start_queue`]): the pass that gets it makes
    /// `desired_state` `running`. `displaced`: it took the place of another compute's start, so once its transaction
    /// is committed the caller calls [`wake_next`].
    Queued {
        /// Another compute lost its place.
        displaced: bool,
    },
    /// The compute row changed: its `desired_state` (start, stop), or its `size` ([`ask_resize`], `desired_state`
    /// untouched). The loop was woken when the compute should run; a resize of a stopped compute only takes effect
    /// at its next start, so nothing is woken.
    Changed,
    /// A start on a compute that should run already: its cause was left on the claim row and the loop woken.
    CauseLeft,
    /// Nothing was written: a stop of a compute stopped by a person already, or of one stopped for its
    /// certificate while the issue is in backoff, or a restart whose cause no pass took yet.
    Unchanged,
}

/// The text of [`AskError::NotRunning`], also its cause in the log.
pub(crate) const STOPPED: &str = "the compute is stopped";

/// Why a path changed nothing.
#[derive(Debug, thiserror::Error)]
pub enum AskError {
    /// The start gate refused: the caller answers with [`GateRefusal::error_class`].
    #[error(transparent)]
    Refused(GateRefusal),
    /// No such compute in this workspace (or it has no claim row), or, for a stop, it is deleted.
    #[error("no such compute")]
    NotFound,
    /// A `:restart` of a compute that should not run, or a statement that is not to start one.
    #[error("{STOPPED}")]
    NotRunning,
    /// The queue of starts is full (K2.2): the system's refusal, not a cause of the compute's.
    #[error("the queue of compute starts is full ({})", .0.as_str())]
    Full(Full),
    /// The organization's vCPU limit is reached ([`crate::quota`]).
    #[error("the organization's vCPU quota is full")]
    Quota(crate::quota::Over),
    /// The database.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<sqlx::Error> for AskError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(StoreError::Database(e))
    }
}

/// The compute row as the paths read it, locked.
struct Locked {
    desired: DesiredState,
    stop_reason: Option<StopReason>,
    deleted: bool,
    has_workload: bool,
}

/// Makes the computes due whose turn in the queue of starts has come, or whose entry is dead, all but `own`. After the
/// commit that gave a slot back or displaced an entry: no claim row is locked under the admission row. One transaction
/// each, so two callers that pick the same computes hold one claim row at a time; one lost on the way is found by the
/// timer.
///
/// # Errors
/// The database.
pub async fn wake_next(
    store: &Store,
    at: Timestamp,
    own: Option<&ComputeKey>,
) -> Result<(), StoreError> {
    for key in &claims::next_starts(store, at).await? {
        if Some(key) == own {
            continue;
        }
        let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
        wake(&mut tx, key).await?;
        tx.commit().await?;
    }
    Ok(())
}

/// Writes the compute event of a stop that a request asks for, before the row says so: only a compute that was to
/// run gets one. The caller holds the claim row, which serializes the event numbers. The alert rules read these
/// events (`compute_stopped`).
pub(crate) async fn stop_event(
    tx: &mut sqlx::PgConnection,
    k: &ComputeKey,
    reason: StopReason,
    message: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, seq, reason, message, \
             actor, at) \
         SELECT c.org_id, c.workspace_id, $4, c.id, c.name, \
             (SELECT coalesce(max(seq), 0) + 1 FROM compute_events e \
              WHERE e.org_id = $1 AND e.workspace_id = $2 AND e.compute_id = $3), \
             $5, $6, 'platform', statement_timestamp() \
         FROM computes c WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.id = $3 AND c.desired_state = 'running'",
    )
    .bind(k.org_id)
    .bind(k.workspace_id)
    .bind(k.compute_id)
    .bind(uuid::Uuid::now_v7())
    .bind(reason.as_str())
    .bind(message)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// Locks the claim row, then the compute row (the lock order of [`crate::claims`]).
async fn lock(tx: &mut sqlx::PgConnection, k: &ComputeKey) -> Result<Option<Locked>, AskError> {
    let claimed = sqlx::query_scalar!(
        "SELECT 1 AS \"one!\" FROM compute_claims WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
         FOR UPDATE",
        k.org_id,
        k.workspace_id,
        k.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await?;
    if claimed.is_none() {
        return Ok(None);
    }
    let Some(row) = sqlx::query!(
        "SELECT desired_state, stop_reason, deleted_at IS NOT NULL AS \"deleted!\", \
             workload IS NOT NULL AS \"has_workload!\" \
         FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3 FOR UPDATE",
        k.org_id,
        k.workspace_id,
        k.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    Locked::read(
        &row.desired_state,
        row.stop_reason.as_deref(),
        row.deleted,
        row.has_workload,
    )
    .map(Some)
}

impl Locked {
    fn read(
        desired: &str,
        stop_reason: Option<&str>,
        deleted: bool,
        has_workload: bool,
    ) -> Result<Self, AskError> {
        let word = |e: crate::ParseError| StoreError::Refused(format!("computes: {e}"));
        Ok(Self {
            desired: desired.parse().map_err(word)?,
            stop_reason: stop_reason.map(str::parse).transpose().map_err(word)?,
            deleted,
            has_workload,
        })
    }
}

/// The start gate on the compute row read **without a lock**, for a path that may answer from a member that
/// takes sessions without writing. [`Gate::Open`]: the compute is
/// live, should run and the gate passes, so a serving member may answer. [`Gate::Queued`]: its start waits for a
/// start slot and the gate passes. [`Gate::Closed`]: deleted, absent or not asked to run: the caller goes through
/// [`ask_start`], whose locked read answers. A refusal is the gate's.
///
/// # Errors
/// [`AskError::Refused`] while a cause holds, or the database.
pub(crate) async fn gate_unlocked(
    tx: &mut sqlx::PgConnection,
    k: &ComputeKey,
    asked: AskedStart,
    outside: &Outside,
) -> Result<Gate, AskError> {
    let Some(row) = sqlx::query!(
        "SELECT desired_state, stop_reason, deleted_at IS NOT NULL AS \"deleted!\", \
             workload IS NOT NULL AS \"has_workload!\", \
             EXISTS (SELECT 1 FROM compute_claims c \
                     WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.compute_id = $3 \
                       AND c.start_cause IS NOT NULL AND c.start_turn IS NOT NULL) AS \"queued!\" \
         FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        k.org_id,
        k.workspace_id,
        k.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(Gate::Closed);
    };
    let queued = row.queued;
    let row = Locked::read(
        &row.desired_state,
        row.stop_reason.as_deref(),
        row.deleted,
        row.has_workload,
    )?;
    let gate = match row.desired {
        _ if row.deleted => return Ok(Gate::Closed),
        DesiredState::Running => Gate::Open,
        DesiredState::Stopped if queued => Gate::Queued,
        DesiredState::Stopped => return Ok(Gate::Closed),
    };
    let workload = WorkloadCheck {
        has_workload: row.has_workload,
        in_operations_workspace: outside.in_operations_workspace,
    };
    start_gate(&causes_of(outside, &row), asked.path(), workload).map_err(AskError::Refused)?;
    user_wait_hold(tx, k, asked).await?;
    Ok(gate)
}

/// What [`gate_unlocked`] read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gate {
    /// The compute should run.
    Open,
    /// Its start waits for a start slot.
    Queued,
    /// It should not run.
    Closed,
}

/// How long after a start of the compute timed out waiting for a user of `compute.local_users` a `wake` or
/// `statement` start fails at once with the same error and starts no member.
pub const USER_WAIT_HOLD: SignedDuration = SignedDuration::from_secs(60);

/// [`GateRefusal::LocalUsersExhausted`] for a `wake` or `statement` start while the compute's newest member is one
/// that failed waiting for a user (`local_users_exhausted`) less than [`USER_WAIT_HOLD`] ago (the database's
/// clock). A person's `:start` and a scheduled start are never held back.
async fn user_wait_hold(
    tx: &mut sqlx::PgConnection,
    k: &ComputeKey,
    asked: AskedStart,
) -> Result<(), AskError> {
    if !matches!(asked, AskedStart::Wake | AskedStart::Statement) {
        return Ok(());
    }
    let held = sqlx::query_scalar!(
        "SELECT coalesce(( \
             SELECT state = 'failed' AND state_reason = 'local_users_exhausted' \
                 AND updated_at > now() - make_interval(secs => $4::bigint) \
             FROM compute_members \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
             ORDER BY created_at DESC, id DESC LIMIT 1), false) AS \"held!\"",
        k.org_id,
        k.workspace_id,
        k.compute_id,
        USER_WAIT_HOLD.as_secs(),
    )
    .fetch_one(&mut *tx)
    .await?;
    if held {
        return Err(AskError::Refused(GateRefusal::LocalUsersExhausted));
    }
    Ok(())
}

/// Makes the compute due at once and wakes the loops (at commit).
pub(crate) async fn wake(tx: &mut sqlx::PgConnection, k: &ComputeKey) -> Result<(), StoreError> {
    sqlx::query!(
        "UPDATE compute_claims SET due_at = CASE WHEN lease_owner IS NULL THEN least(due_at, now()) \
             ELSE greatest(now(), due_at + interval '1 microsecond') END \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        k.org_id,
        k.workspace_id,
        k.compute_id,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "SELECT pg_notify($1, $2)",
        CHANNEL,
        k.compute_id.to_string()
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

const fn causes_of(outside: &Outside, row: &Locked) -> RefusalCauses {
    RefusalCauses {
        deleted: row.deleted,
        plan: outside.plan,
        spending_cap: outside.spending_cap,
        quota: outside.quota,
        stop_reason: row.stop_reason,
        org_certificate_issued: outside.org_certificate_issued,
    }
}

/// A start path: the gate on the causes as they are now, then the start's place in the queue of starts with
/// `asked`'s cause left for the pass, which makes `desired_state` `running` when it admits the compute. A compute
/// whose stop has not reached its member yet needs no slot: `desired_state` is `running` at once. On a compute that should run already, only the cause is left (see the module doc).
///
/// Every call takes two row locks, a write and a notification, and under a holder makes one more pass run, so
/// the statement and session paths call it only when no member takes sessions (or the compute is stopped): a busy
/// compute never takes a write and a pass per statement.
///
/// # Errors
/// [`AskError::Refused`] while a cause holds (nothing written), [`AskError::NotFound`], or the database.
pub async fn ask_start(
    store: &Store,
    key: &ComputeKey,
    asked: AskedStart,
    outside: &Outside,
    admission: &Admission,
) -> Result<Asked, AskError> {
    let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
    let done = start_in(&mut tx, key, asked, outside, admission).await?;
    tx.commit().await?;
    wake_displaced(store, key, done).await;
    Ok(done)
}

/// After the commit of a start that displaced another: that compute is told now. The start stands whatever comes of it,
/// so a failure is logged and left to the timer.
pub(crate) async fn wake_displaced(store: &Store, key: &ComputeKey, asked: Asked) {
    if asked == (Asked::Queued { displaced: true })
        && let Err(e) = wake_next(store, Timestamp::now(), Some(key)).await
    {
        tracing::warn!(cause = %krishiv_platform_api::store_cause(&e), "waking a displaced start");
    }
}

/// [`ask_start`] inside the caller's transaction of the compute's workspace, so the caller can write more in it
/// (the router's `:wake` writes its audit record there; the compute routes their idempotency answer and the
/// start's operation). The caller commits, then calls `wake_displaced`, which acts when the answer says it displaced a start; after an error it drops the transaction, which rolls it back: a
/// refusal has written nothing.
///
/// # Errors
/// As [`ask_start`].
pub async fn start_in(
    tx: &mut TenantTx,
    key: &ComputeKey,
    asked: AskedStart,
    outside: &Outside,
    admission: &Admission,
) -> Result<Asked, AskError> {
    let Some(row) = lock(&mut *tx, key).await? else {
        return Err(AskError::NotFound);
    };
    let mut causes = causes_of(outside, &row);
    let workload = WorkloadCheck {
        has_workload: row.has_workload,
        in_operations_workspace: outside.in_operations_workspace,
    };
    let pass = start_gate(&causes, asked.path(), workload).map_err(AskError::Refused)?;
    user_wait_hold(&mut *tx, key, asked).await?;
    if pass.clear_stop_reason {
        causes.stop_reason = None;
    }
    if row.desired != DesiredState::Running {
        quota::admit_vcpus(&mut *tx, key, None).await?;
    }
    let done = if row.desired == DesiredState::Running {
        Asked::CauseLeft
    } else if keeps_member(&mut *tx, key).await? {
        set_running(&mut *tx, key, &causes).await?;
        Asked::Changed
    } else {
        queue_start(tx, key, asked, &causes, admission).await?
    };
    forget_ended_turn(&mut *tx, key).await?;
    leave_cause(&mut *tx, key, asked.cause()).await?;
    wake(&mut *tx, key).await?;
    router_table::publish(&mut *tx, key).await?;
    Ok(done)
}

/// Whether a live member of the stopped compute takes new sessions, so a start only lifts its stop.
async fn keeps_member(tx: &mut sqlx::PgConnection, k: &ComputeKey) -> Result<bool, AskError> {
    Ok(sqlx::query_scalar!(
        "SELECT EXISTS (SELECT 1 FROM compute_members \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND accepts_new \
               AND state IN ('pending', 'queued', 'starting', 'running')) AS \"keeps!\"",
        k.org_id,
        k.workspace_id,
        k.compute_id,
    )
    .fetch_one(&mut *tx)
    .await?)
}

/// Queues the start of a stopped compute and lifts the stop reason the gate let pass, so the wakes and statements
/// that come while it waits join it. An earlier turn that ended before its pass came ends its `:start` here, with that
/// turn's reason.
async fn queue_start(
    tx: &mut TenantTx,
    k: &ComputeKey,
    asked: AskedStart,
    causes: &RefusalCauses,
    admission: &Admission,
) -> Result<Asked, AskError> {
    let held = sqlx::query!(
        "SELECT c.start_turn, c.operation_id, o.kind AS \"kind?\", \
             (extract(epoch FROM now()) * 1000000)::bigint AS \"now_us!\" \
         FROM compute_claims c \
         LEFT JOIN operations o \
             ON o.org_id = c.org_id AND o.workspace_id = c.workspace_id AND o.id = c.operation_id \
         WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.compute_id = $3",
        k.org_id,
        k.workspace_id,
        k.compute_id,
    )
    .fetch_one(&mut **tx)
    .await?;
    let now = claims::time(held.now_us, "now()")?;
    let after = |by| now.checked_add(by).unwrap_or(Timestamp::MAX);
    let times = match asked {
        AskedStart::Start | AskedStart::Scheduled => (after(admission.queue_wait()), None),
        AskedStart::Wake => (
            after(admission.wake_wait()),
            Some(after(admission.wake_park())),
        ),
        // Past it the statement is not submitted any more.
        AskedStart::Statement => (after(RESUBMIT_WINDOW), None),
    };
    let queued = start_queue::enqueue(
        &mut *tx,
        k.compute_id,
        asked.class(),
        times,
        now,
        &admission.bounds(),
    )
    .await?
    .map_err(AskError::Full)?;
    if let Some(why) = queued.ended
        && let Some(id) = held.operation_id
        && held.kind.as_deref() == Some(OperationKind::Start.as_str())
    {
        operations::finish_open(tx, k, id, &why.outcome()).await?;
        operations::clear(&mut *tx, k).await?;
    }
    if held.start_turn != Some(queued.turn) {
        sqlx::query!(
            "UPDATE compute_claims SET start_turn = $4 \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
            k.org_id,
            k.workspace_id,
            k.compute_id,
            queued.turn,
        )
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query!(
        "UPDATE computes SET stop_reason = $4, start_refusal = $5, generation = generation + 1, \
             updated_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        k.org_id,
        k.workspace_id,
        k.compute_id,
        causes.stop_reason.map(StopReason::as_str),
        start_refusal(causes).map(|r| r.as_str()),
    )
    .execute(&mut **tx)
    .await?;
    Ok(Asked::Queued {
        displaced: queued.displaced,
    })
}

async fn set_running(
    tx: &mut sqlx::PgConnection,
    k: &ComputeKey,
    causes: &RefusalCauses,
) -> Result<(), AskError> {
    sqlx::query!(
        "UPDATE computes SET desired_state = 'running', stop_reason = $4, start_refusal = $5, \
             generation = generation + 1, updated_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        k.org_id,
        k.workspace_id,
        k.compute_id,
        causes.stop_reason.map(StopReason::as_str),
        start_refusal(causes).map(|r| r.as_str()),
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// A new start was asked: why the last one got no start slot says nothing about it.
async fn forget_ended_turn(tx: &mut sqlx::PgConnection, k: &ComputeKey) -> Result<(), StoreError> {
    sqlx::query!(
        "UPDATE compute_claims SET start_ended_as = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND start_ended_as IS NOT NULL",
        k.org_id,
        k.workspace_id,
        k.compute_id,
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// Leaves `asked`'s cause on the claim row, except over a pending `resize` or `restart`: the new member of a
/// resize is the resize's (billed and shown as one) whatever start was asked while the old member drained, and a
/// restart's new member also serves any start asked meanwhile, so a `:start` (a `RUN` holder's) never turns a
/// manager's pending restart into a plain start (Fable b3a6c1fb3, nit 7). A `restart` over a pending `restart`
/// leaves it as it is. A `restart` replaces a pending `resize`: a resize undone before the pass (small to large
/// and back) leaves a member at the asked size, which the pass keeps under `resize`, while a restart replaces
/// every member whatever its size (start.rs). With a real pending resize the new member of the new size then
/// carries the cause `restart` and is shown as a restart's; both are a person's start (`start_kind` `person`),
/// so its billing is the same.
///
/// A pending `platform_replace` stays too, under any start but a person's restart or resize: the member it brings
/// serves the start asked meanwhile, and a replacement nobody asked for is billed as the platform's.
async fn leave_cause(
    tx: &mut sqlx::PgConnection,
    k: &ComputeKey,
    cause: StartCause,
) -> Result<(), AskError> {
    sqlx::query!(
        "UPDATE compute_claims SET start_cause = $4 \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
             AND (start_cause IS NULL OR start_cause NOT IN ('resize', 'restart', 'platform_replace') \
                  OR ($4 = 'restart' AND start_cause IN ('resize', 'platform_replace')))",
        k.org_id,
        k.workspace_id,
        k.compute_id,
        cause.as_str(),
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// A person's stop: `desired_state = stopped`, `stop_reason = Spec` (only `:start` lifts it), and a start cause
/// no pass took yet is void. A compute stopped by a person already is left as it is; one stopped for another
/// reason (the idle timer) becomes a person's stop, so no on-demand start wakes it. The exception: a compute
/// stopped with `CertificateUnavailable` while the certificate is not issued is left as it is, since that reason
/// is the certificate cause and a person's `:start` leaves a person's stop out of its gate.
///
/// # Errors
/// [`AskError::NotFound`] (a deleted compute too: its delete stops it), or the database.
pub async fn ask_stop(
    store: &Store,
    key: &ComputeKey,
    outside: &Outside,
) -> Result<Asked, AskError> {
    let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
    let done = ask_stop_in(&mut tx, key, outside).await?;
    tx.commit().await?;
    Ok(done)
}

/// [`ask_stop`] in the caller's transaction of the compute's workspace, which commits it.
///
/// # Errors
/// As [`ask_stop`].
pub async fn ask_stop_in(
    tx: &mut sqlx::PgConnection,
    key: &ComputeKey,
    outside: &Outside,
) -> Result<Asked, AskError> {
    let Some(row) = lock(&mut *tx, key).await? else {
        return Err(AskError::NotFound);
    };
    if row.deleted {
        return Err(AskError::NotFound);
    }
    let kept = match row.stop_reason {
        Some(StopReason::Spec) => true,
        Some(StopReason::CertificateUnavailable) => !outside.org_certificate_issued,
        _ => false,
    };
    if row.desired == DesiredState::Stopped && kept {
        return Ok(Asked::Unchanged);
    }
    let causes = RefusalCauses {
        stop_reason: Some(StopReason::Spec),
        ..causes_of(outside, &row)
    };
    stop_event(&mut *tx, key, StopReason::Spec, "a stop was asked for").await?;
    sqlx::query!(
        "UPDATE computes SET desired_state = 'stopped', stop_reason = 'Spec', start_refusal = $4, \
             generation = generation + 1, updated_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
        start_refusal(&causes).map(|r| r.as_str()),
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "UPDATE compute_claims SET start_cause = NULL \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .execute(&mut *tx)
    .await?;
    wake(&mut *tx, key).await?;
    router_table::publish(&mut *tx, key).await?;
    Ok(Asked::Changed)
}

/// A person's `:restart`: stop, then start, on a compute that should run. The gate runs first, as for a person's
/// `:start` (refused: nothing written); then `generation` moves and the cause `restart` is left on the claim row,
/// replacing a pending `resize` (`leave_cause`). While the cause `restart` is still on the claim row no pass
/// inserted its new member yet, and that member starts with the settings as they are then, so a second ask writes
/// nothing ([`Asked::Unchanged`]); once the pass inserted it (which clears the cause) a second ask is a new
/// restart, so an edit made since is applied (Fable d71230061, finding 1). While the cause is asked the pass
/// drains every live member and inserts the new one, with the cause, once they all ended ([`crate::reconcile`]).
///
/// # Errors
/// [`AskError::NotRunning`] on a compute that should not run (a stopped compute is started with `:start`),
/// [`AskError::Refused`] while a cause holds, [`AskError::NotFound`] (a deleted compute too), or the database.
pub async fn ask_restart_in(
    tx: &mut sqlx::PgConnection,
    key: &ComputeKey,
    outside: &Outside,
) -> Result<Asked, AskError> {
    let Some(row) = lock(&mut *tx, key).await? else {
        return Err(AskError::NotFound);
    };
    if row.deleted {
        return Err(AskError::NotFound);
    }
    if row.desired != DesiredState::Running {
        return Err(AskError::NotRunning);
    }
    let workload = WorkloadCheck {
        has_workload: row.has_workload,
        in_operations_workspace: outside.in_operations_workspace,
    };
    start_gate(&causes_of(outside, &row), StartPath::ManualStart, workload)
        .map_err(AskError::Refused)?;
    let pending = sqlx::query_scalar!(
        "SELECT start_cause FROM compute_claims WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_one(&mut *tx)
    .await?;
    if pending.as_deref() == Some(StartCause::Restart.as_str()) {
        return Ok(Asked::Unchanged);
    }
    sqlx::query!(
        "UPDATE computes SET generation = generation + 1, updated_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .execute(&mut *tx)
    .await?;
    leave_cause(&mut *tx, key, StartCause::Restart).await?;
    wake(&mut *tx, key).await?;
    router_table::publish(&mut *tx, key).await?;
    Ok(Asked::Changed)
}

/// A person's resize, as stop then start (`mode: stop_start`; the replace needs the router): `size` becomes
/// `size` and `generation` moves. On a stopped compute that is all (its next start has the new size). On one that
/// should run the gate runs first, as for a person's `:start` (refused: nothing written), then the cause `resize`
/// is left for the pass, which drains the old member and starts one of the new size once it ended.
///
/// The caller checks `size` against the size list and the policies, and refuses a `registered` compute
/// ([`crate::registered::Operation::Resize`]) before calling.
///
/// # Errors
/// [`AskError::Refused`] while a cause holds (nothing written), [`AskError::NotFound`] (a deleted compute too),
/// or the database.
pub async fn ask_resize(
    store: &Store,
    key: &ComputeKey,
    size: &str,
    outside: &Outside,
) -> Result<Asked, AskError> {
    let mut tx = store.workspace(key.org_id, key.workspace_id).await?;
    let asked = ask_resize_in(&mut tx, key, size, outside).await?;
    tx.commit().await?;
    Ok(asked)
}

/// [`ask_resize`] in the caller's transaction, which commits it.
///
/// # Errors
/// As [`ask_resize`].
pub async fn ask_resize_in(
    tx: &mut TenantTx,
    key: &ComputeKey,
    size: &str,
    outside: &Outside,
) -> Result<Asked, AskError> {
    let Some(row) = lock(tx, key).await? else {
        return Err(AskError::NotFound);
    };
    if row.deleted {
        return Err(AskError::NotFound);
    }
    let current = sqlx::query_scalar!(
        "SELECT size FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
    )
    .fetch_one(&mut **tx)
    .await?;
    if current == size {
        return Ok(Asked::Unchanged);
    }
    let run = row.desired == DesiredState::Running;
    if run {
        let workload = WorkloadCheck {
            has_workload: row.has_workload,
            in_operations_workspace: outside.in_operations_workspace,
        };
        start_gate(&causes_of(outside, &row), StartPath::ManualStart, workload)
            .map_err(AskError::Refused)?;
    }
    // Also a stopped compute whose start is queued; one that does not count is let through.
    quota::admit_vcpus(tx, key, Some(size)).await?;
    sqlx::query!(
        "UPDATE computes SET size = $4, generation = generation + 1, updated_at = now() \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        key.org_id,
        key.workspace_id,
        key.compute_id,
        size,
    )
    .execute(&mut **tx)
    .await?;
    if run {
        // A pending `restart` keeps its cause: it replaces every member, so its new one has the new size.
        sqlx::query!(
            "UPDATE compute_claims SET start_cause = 'resize' \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
               AND start_cause IS DISTINCT FROM 'restart'",
            key.org_id,
            key.workspace_id,
            key.compute_id,
        )
        .execute(&mut **tx)
        .await?;
        wake(tx, key).await?;
        router_table::publish(tx, key).await?;
    }
    Ok(Asked::Changed)
}
