// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A statement's operation as the housekeeping and a budget's stop hold it ([`HeldOperation`]), what reattaches to
//! it ([`Reattach`]), and the open operations in the scope of a budget's stop ([`open_in_scope`]).

use jiff::Timestamp;
use krishiv_platform_engine_client::SessionMode;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

use super::{End, KeptSession, mode};
// The names the documentation links to.
#[cfg(doc)]
use super::{
    MCP_LIFE, NOT_RUN, OUTCOME_UNKNOWN, PENDING_BATCH, REATTACH_BUDGET, REATTACH_CALL, TIME_LIMIT,
};

/// What a [`Reattach`] learned of a `pending` row past the resubmit window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reattached {
    /// The engine has the operation and runs it: the row becomes `running` on that member.
    Running {
        /// The member that runs it.
        member_id: Uuid,
        /// The engine's handle.
        engine_handle: Option<String>,
    },
    /// The engine has the operation and it ended.
    Ended(End),
    /// The engine does not have it, or released it (abandoned), or no member could be asked: the row ends
    /// `failed` [`OUTCOME_UNKNOWN`], or [`NOT_RUN`] when it names no member (never submitted).
    Unknown,
}

/// A statement's operation as the housekeeping reads it: the ids a [`Reattach`] looks it up by, whose session it
/// is in and where, and nothing of the request (the loop's role reads only these columns of the table).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldOperation {
    /// `org_id`.
    pub org_id: Uuid,
    /// `workspace_id`.
    pub workspace_id: Uuid,
    /// `id`.
    pub id: Uuid,
    /// The row is a call that one process runs from its submit to its rows (`origin` `mcp`, `lineage` or `check`): nothing
    /// reattaches it, and only such a row may end [`End::NotStarted`].
    pub one_call: bool,
    /// `compute_id`.
    pub compute_id: Uuid,
    /// `member_id`, if the route recorded one.
    pub member_id: Option<Uuid>,
    /// That member's in-cell address, while it is not stopped or failed.
    pub address: Option<String>,
    /// That member's catalog calls take a statement's signed assertion (`act_as_path = 'statement'`, C-6).
    pub act_as_statement: bool,
    /// `created_at`: the time the statement's assertion is signed at.
    pub created_at: Timestamp,
    /// `owner_principal`: the session's user.
    pub owner_principal: Uuid,
    /// `session_id`.
    pub session_id: Uuid,
    /// `operation_id`.
    pub operation_id: Uuid,
    /// `writes`: what its session may do.
    pub mode: SessionMode,
    /// `engine_handle`.
    pub engine_handle: Option<String>,
}

/// Reattaches to a `pending` statement's operation by its stored ids. It **never submits**: a statement is
/// executed at most once whichever call a restart cuts.
///
/// The housekeeping calls it inside its fenced transaction, before the step's first write, one row after
/// another: each call is cut at [`REATTACH_CALL`] (and answers [`Reattached::Unknown`] then), and a step makes
/// at most [`PENDING_BATCH`] calls within [`REATTACH_BUDGET`]. An [`End::NotStarted`] answer for a console row
/// (which the table refuses) is taken as [`Reattached::Unknown`].
pub trait Reattach: Send + Sync {
    /// Looks the statement's operation up on the row's one member (`member_id`; a row with none is never handed
    /// to it). A [`Reattached::Running`] on another member is taken as [`Reattached::Unknown`].
    fn reattach<'a>(&'a self, statement: &'a HeldOperation) -> BoxFuture<'a, Reattached>;

    /// How a `running` row's operation ended (of a `succeeded` row only the keeping counts, its answer is not read): `None` while it runs, and when its member gave no answer (the row
    /// stays; the next turn asks again). A running operation asked about is kept from then on by this process.
    /// [`End::NotStarted`] is taken as `None`: a running row was started.
    fn follow<'a>(&'a self, statement: &'a HeldOperation) -> BoxFuture<'a, Option<End>>;

    /// Frees what the members hold for removed rows. Returns at once and is best effort: an engine frees an idle
    /// session by itself later.
    fn release(&self, removed: Vec<HeldOperation>);

    /// Cancels the operations of rows the step ended [`TIME_LIMIT`] (those that name a reachable member; never a
    /// `run_query` row, which [`MCP_LIFE`] ends first). Their sessions stay until the rows expire. Returns
    /// at once and is best effort, after the rows' final write: the engine's own limit stops what this misses. By
    /// default nothing, for a process with no engine.
    fn cancel(&self, timed_out: Vec<HeldOperation>) {
        let _ = timed_out;
    }

    /// Cancels `run_query` statements the housekeeping ended ([`MCP_LIFE`]) and frees their sessions. Returns at
    /// once and is best effort, as [`Self::release`].
    fn stop(&self, _ended: Vec<HeldOperation>) {}

    /// Ends engine sessions that notebook sessions kept and that no statement uses any more. Returns at once and is
    /// best effort, as [`Self::release`]. By default nothing, for a process with no engine.
    fn close(&self, _sessions: Vec<KeptSession>) {}
}

/// A [`Reattach`] that finds nothing: every `pending` row past the window ends [`OUTCOME_UNKNOWN`]. For a process
/// with no engine client yet.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoReattach;

impl Reattach for NoReattach {
    fn reattach<'a>(&'a self, _statement: &'a HeldOperation) -> BoxFuture<'a, Reattached> {
        Box::pin(async { Reattached::Unknown })
    }

    fn follow<'a>(&'a self, _statement: &'a HeldOperation) -> BoxFuture<'a, Option<End>> {
        Box::pin(async { None })
    }

    fn release(&self, _removed: Vec<HeldOperation>) {}
}

/// A [`HeldOperation`] as its queries read it.
#[derive(sqlx::FromRow)]
pub(super) struct HeldRow {
    pub(super) org_id: Uuid,
    pub(super) workspace_id: Uuid,
    pub(super) id: Uuid,
    pub(super) one_call: bool,
    pub(super) load: bool,
    pub(super) compute_id: Uuid,
    pub(super) member_id: Option<Uuid>,
    pub(super) address: Option<String>,
    pub(super) act_as_statement: bool,
    pub(super) created_us: i64,
    pub(super) owner_principal: Uuid,
    pub(super) session_id: Uuid,
    pub(super) operation_id: Uuid,
    pub(super) writes: bool,
    pub(super) engine_handle: Option<String>,
}

impl From<HeldRow> for HeldOperation {
    fn from(r: HeldRow) -> Self {
        Self {
            org_id: r.org_id,
            workspace_id: r.workspace_id,
            id: r.id,
            one_call: r.one_call,
            compute_id: r.compute_id,
            member_id: r.member_id,
            address: r.address,
            act_as_statement: r.act_as_statement,
            // A time out of jiff's range (none Postgres writes for `now()`) signs an assertion already expired.
            created_at: Timestamp::from_microsecond(r.created_us).unwrap_or(Timestamp::UNIX_EPOCH),
            owner_principal: r.owner_principal,
            session_id: r.session_id,
            operation_id: r.operation_id,
            mode: mode(r.load, r.writes),
            engine_handle: r.engine_handle,
        }
    }
}

/// The open statements of a budget's stop, without the ones in `tried`: first the ones that no stop has marked,
/// oldest first, then the ones whose mark is oldest, so that a statement whose cancel gets no answer never keeps
/// the others waiting. A load's append, which a budget leaves alone, is not among them ([`appends_in_scope`]
/// counts those), and neither are the platform's own reads of a view's lineage.
/// `dimension` and `value` are the budget's: the whole workspace, or one compute by its id.
///
/// # Errors
/// [`StoreError::Database`].
pub(crate) async fn open_in_scope(
    tx: &mut TenantTx,
    (org, workspace): (Uuid, Uuid),
    (dimension, value): (&str, &str),
    tried: &[Uuid],
    limit: i64,
) -> Result<Vec<HeldOperation>, StoreError> {
    let rows = sqlx::query_as::<_, HeldRow>(
        "SELECT s.org_id, s.workspace_id, s.id, s.origin IN ('mcp', 'lineage', 'check') AS one_call, \
             s.origin = 'load' AS load, s.compute_id, \
             s.member_id, m.address, coalesce(m.act_as_path = 'statement', false) AS act_as_statement, \
             (extract(epoch FROM s.created_at) * 1000000)::bigint AS created_us, s.owner_principal, s.session_id, \
             s.operation_id, s.writes, s.engine_handle \
         FROM console_statements s \
         LEFT JOIN compute_members m ON m.org_id = s.org_id AND m.workspace_id = s.workspace_id \
             AND m.compute_id = s.compute_id AND m.id = s.member_id AND m.state NOT IN ('stopped', 'failed') \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.state IN ('pending', 'running') \
           AND s.origin <> 'lineage' AND NOT (s.origin = 'load' AND s.writes) \
           AND ($3 = 'workspace' OR ($3 = 'compute' AND s.compute_id::text = $4)) \
           AND s.id <> ALL($5) \
         ORDER BY s.cancel_marked_at NULLS FIRST, s.created_at, s.id LIMIT $6",
    )
    .bind(org)
    .bind(workspace)
    .bind(dimension)
    .bind(value)
    .bind(tried)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await
    .map_err(StoreError::Database)?;
    Ok(rows.into_iter().map(HeldOperation::from).collect())
}

/// How many of a load's appends are open in the scope of a budget's stop, as [`open_in_scope`] reads the scope.
///
/// # Errors
/// [`StoreError::Database`].
pub(crate) async fn appends_in_scope(
    tx: &mut TenantTx,
    (org, workspace): (Uuid, Uuid),
    (dimension, value): (&str, &str),
) -> Result<i64, StoreError> {
    sqlx::query_scalar(
        "SELECT count(*) FROM console_statements s \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.state IN ('pending', 'running') \
           AND s.origin = 'load' AND s.writes \
           AND ($3 = 'workspace' OR ($3 = 'compute' AND s.compute_id::text = $4))",
    )
    .bind(org)
    .bind(workspace)
    .bind(dimension)
    .bind(value)
    .fetch_one(&mut **tx)
    .await
    .map_err(StoreError::Database)
}
