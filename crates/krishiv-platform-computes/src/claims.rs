// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The reconcile loop's store: the claim of one compute, the fence of every write, the read of the compute
//! and its members, and the fenced writes.
//!
//! A pass is three steps and no transaction stays open across a backend call: **read** ([`claim`], then a
//! [`fence`]d [`Fenced::snapshot`]), **act** (the backend, no transaction), **write** (a new [`fence`]: its
//! first statement locks the claim row and checks the holder and the epoch; zero rows means another replica
//! holds the compute and the pass writes nothing). [`claim`] raises the epoch, so a holder that stalled past its
//! lease and resumes is refused at its next fence.
//!
//! **Lock order: the claim row first.** Every writer of a compute's claim row and of its `computes` row or its
//! `compute_events` takes the claim row first (`SELECT ... FROM compute_claims ... FOR UPDATE`, or the fence),
//! then the others: the fence does, and so must the start, stop and delete paths and the API's event writer.
//! Two writers taking them the other way round deadlock and Postgres aborts one (a person's `:start`). After the
//! `computes` row come the admission row and then the entries of the start queue ([`crate::start_queue`]); whoever
//! holds the admission row takes no other claim row. Holding
//! the claim row also serialises [`Fenced::event`]'s `max(seq) + 1` with every other event writer of the compute.
//! The writes of the `computes` row a pass decided from its snapshot are checked against the snapshot's
//! `generation` ([`Fenced::stop_compute`]), so a person's newer change is never overwritten.
//!
//! The loop runs as the cross-organization role (rule 1.1.3). With no holder set the role reads every
//! organization's claims and writes nothing; each claim and every fenced write runs under the compute's own
//! settings, through the tables' `tenancy` policies. Times of decisions come from the caller's clock and
//! cross as microseconds; JSON crosses as text.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::CLOCK_SLACK;
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, session_grants};
use krishiv_platform_types::AdminTrust;
use serde_json::{Map, Value};
use uuid::Uuid;

mod waits;

pub use waits::{START_WAITING, USER_TAKEN};

use crate::ParseError;
use crate::auto::Auto;
use crate::backend::{BackendRef, ClientEndpoints};
use crate::compute_state::{DesiredState, StopReason};
use crate::customer_code::ActAsPath;
use crate::local::users::{UserRange, Waiter};
use crate::member::MemberState;
use crate::operations::{OperationKind, PendingOperation};
use crate::refusal::StartRefusal;
use crate::router_table;
use crate::settings::Profile;
use crate::start_queue::{self, EndedAs, Standing};

/// The install-wide advisory lock of the `local_uid` allocation ([`Fenced::take_local_uid`]): the bytes of
/// `krlouid`.
pub const LOCAL_UID_LOCK: i64 = 0x006b_726c_6f75_6964;

/// The notification channel that wakes the reconcile loops early (a start, a stop, a delete).
pub const CHANNEL: &str = "krishiv_computes";

/// The claim's lease (renewed every 10 s while a pass runs).
pub const LEASE: SignedDuration = SignedDuration::from_secs(30);

/// The loop's timer: a claim is due again at most this long after a pass.
pub const TIMER: SignedDuration = SignedDuration::from_secs(10);

/// The crash-loop window: ended members this recent are read with the live ones.
pub const RECENT: SignedDuration = SignedDuration::from_mins(10);

/// The `state_reason` of a draining member whose graceful stop was delivered ([`Fenced::note_drain`]): no pass
/// sends it again, and the member is killed at the grace's end.
pub const STOP_SENT: &str = "stop_sent";

/// The `state_reason` of a draining member whose kill at the grace's end the backend refused for good: the kill
/// is retried on the timer with no new event.
pub const KILL_REFUSED: &str = "kill_refused";

/// How many due claims one [`claim`] call tries before it answers `None`.
const CANDIDATES: i64 = 16;

/// The id of a compute with its two tenancy columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ComputeKey {
    /// `org_id`.
    pub org_id: Uuid,
    /// `workspace_id`.
    pub workspace_id: Uuid,
    /// `computes.id`.
    pub compute_id: Uuid,
}

/// A claim of one compute: the holder and the epoch every write of the pass checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputeClaim {
    /// The compute.
    pub key: ComputeKey,
    /// The claiming loop (one id per process run).
    pub holder: Uuid,
    /// The claim row's epoch after the claim; a take-over raises it.
    pub epoch: i64,
    /// The `due_at` the claim saw: a later one at [`Fenced::finish`] was written by a start path during the
    /// pass, and is kept.
    pub due_at: Timestamp,
}

/// Why a member was started (`compute_members.start_cause`), set when the row is inserted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartCause {
    /// A crash restart.
    CrashRestart,
    /// A restart asked by a person (stop then start in one call).
    Restart,
    /// The new member of a resize.
    Resize,
    /// The new member of an upgrade.
    Upgrade,
    /// A replacement the platform made: a member that lacks a catalog made since its start.
    PlatformReplace,
    /// A scheduled start.
    Scheduled,
    /// A person's `:start`.
    Start,
    /// The router's wake on connect.
    Wake,
    /// A statement for a stopped compute.
    Statement,
}

impl StartCause {
    /// Whether a caller waits on a start of this cause: a person's `:start`, the router's wake and a statement.
    /// Such a start that timed out waiting for a user of `compute.local_users` is not retried; every other
    /// cause is started again by the compute manager under its own bound.
    #[must_use]
    pub const fn caller_waits(self) -> bool {
        matches!(self, Self::Start | Self::Wake | Self::Statement)
    }

    /// Every cause.
    pub const ALL: [Self; 9] = [
        Self::CrashRestart,
        Self::Restart,
        Self::Resize,
        Self::Upgrade,
        Self::PlatformReplace,
        Self::Scheduled,
        Self::Start,
        Self::Wake,
        Self::Statement,
    ];

    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CrashRestart => "crash_restart",
            Self::Restart => "restart",
            Self::Resize => "resize",
            Self::Upgrade => "upgrade",
            Self::PlatformReplace => "platform_replace",
            Self::Scheduled => "scheduled",
            Self::Start => "start",
            Self::Wake => "wake",
            Self::Statement => "statement",
        }
    }
}

impl fmt::Display for StartCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StartCause {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|c| c.as_str() == s)
            .ok_or_else(|| ParseError::new("start cause", s))
    }
}

/// The compute row as the loop reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputeRow {
    /// `owner_principal`.
    pub owner_principal: Uuid,
    /// `name` (copied into history rows).
    pub name: String,
    /// `kind`.
    pub kind: String,
    /// `profile`.
    pub profile: Profile,
    /// `size`.
    pub size: String,
    /// `backend`.
    pub backend: String,
    /// `spark_version`.
    pub spark_version: String,
    /// `engine_setting`.
    pub engine_setting: String,
    /// The idle timeout in effect ([`Auto::idle_timeout`]); `None` is always on.
    pub idle_timeout: Option<SignedDuration>,
    /// `desired_state`.
    pub desired: DesiredState,
    /// `stop_reason`.
    pub stop_reason: Option<StopReason>,
    /// `deleted_at` is set.
    pub deleted: bool,
    /// `workload` is set.
    pub has_workload: bool,
    /// `generation`.
    pub generation: i64,
}

/// What an observation learned about a running member's activity (reading CS4), for
/// [`Fenced::seen`]'s `idle_since`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleMark {
    /// Not polled (no idle timeout, a member that takes no new sessions, a poll that failed): the window as it is.
    Keep,
    /// A running or queued query, or results still to fetch: no window.
    Busy,
    /// Nothing running: the window starts now if none is open, and starts again at a session opened later.
    Idle {
        /// When the member's newest session opened, if it reports one.
        newest_session: Option<Timestamp>,
    },
}

/// A member row as the loop reads and writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRow {
    /// `id`.
    pub id: Uuid,
    /// `size` (the size it runs at).
    pub size: String,
    /// `state`.
    pub state: MemberState,
    /// `state_reason`.
    pub state_reason: Option<String>,
    /// `start_cause`.
    pub start_cause: StartCause,
    /// `accepts_new`.
    pub accepts_new: bool,
    /// `address`: the in-cell address the router and `platformd` use.
    pub address: Option<String>,
    /// `engine_version`.
    pub engine_version: Option<String>,
    /// `backend_ref`.
    pub backend_ref: Option<BackendRef>,
    /// `act_as_path`: how the member's catalog calls name the person they act for, chosen when the pass creates
    /// its object ([`crate::pass::Specs::act_as_path`]) and kept for the member's life.
    pub act_as_path: ActAsPath,
    /// `admin_trust`: the program certificates its engine takes, from the settings it was started with; `None` for a
    /// member from before the manager certificate. Written with the row and never changed.
    pub admin_trust: Option<AdminTrust>,
    /// `client_endpoints`.
    pub client_endpoints: ClientEndpoints,
    /// `started_at`: when the backend accepted the start.
    pub started_at: Option<Timestamp>,
    /// `ready_at`.
    pub ready_at: Option<Timestamp>,
    /// `last_seen_at`.
    pub last_seen_at: Option<Timestamp>,
    /// `idle_since`: when the running member's idle window began; `None` while busy, before the first
    /// activity poll, after any state change, and on a compute with no idle timeout.
    pub idle_since: Option<Timestamp>,
    /// `token_minted_at`: when the token in the member's file was minted; `None` before the first renewal.
    /// Written by [`Fenced::token_renewed`] alone.
    pub token_minted_at: Option<Timestamp>,
    /// `trust_version`: the [`trust_version`](krishiv_platform_compute_backend::trust_version) of the material in the
    /// member's files; `None` when not known, which the next pass renews. Written by [`Fenced::trust_renewed`] alone.
    pub trust_version: Option<String>,
    /// `groups_version`: the [`stamp`](crate::resource_groups::MemberGroups::stamp) of the group document the member holds;
    /// `None` when not known, which the next pass writes. Written by [`Fenced::groups_applied`] alone.
    pub groups_version: Option<String>,
    /// `local_uid`: the user of `compute.local_users` the member runs or ran as; `None` without a range and before
    /// [`Fenced::take_local_uid`] gave one. Kept once written: the user is free again once
    /// [`local_uid_freed_at`](Self::local_uid_freed_at) is set. Written by that call alone.
    pub local_uid: Option<u32>,
    /// `local_uid_freed_at`: when the member's user was freed (its object deleted, or it never had one). Written by
    /// [`Fenced::free_local_uid`], and by the orphan sweep for a user held back.
    pub local_uid_freed_at: Option<Timestamp>,
    /// `local_uid_held_back`: the member's object did not delete within the bound, so its user stays held until
    /// the orphan sweep ([`crate::orphans`]) finds nothing of the member left. Set by
    /// [`Fenced::hold_back_local_uid`], cleared by the sweep.
    pub local_uid_held_back: bool,
    /// `created_at`.
    pub created_at: Timestamp,
    /// `updated_at`: the pass's clock at the row's last state write (a failed member's end, for the backoff).
    pub updated_at: Timestamp,
}

impl MemberRow {
    /// Whether the member holds a user of `compute.local_users` the pass is to free: one was given and it is
    /// neither freed nor held back.
    #[must_use]
    pub fn frees_user(&self) -> bool {
        self.local_uid.is_some() && self.local_uid_freed_at.is_none() && !self.local_uid_held_back
    }
}

/// A compute and its members: the live ones, those that ended within [`RECENT`], final ones that still hold an
/// object or a user to free, and the newest member whatever its age (a start a caller waited on that timed out
/// waiting for a user is not retried at any age), oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The compute row.
    pub compute: ComputeRow,
    /// Its members.
    pub members: Vec<MemberRow>,
    /// The cause of the start a start path asked and no pass has taken yet (`compute_claims.start_cause`).
    pub asked: Option<StartCause>,
    /// A person's operation in flight (`compute_claims.operation_id`, [`crate::operations`]).
    pub operation: Option<PendingOperation>,
    /// The turn of the compute's entry in the start queue, while it may have one (`compute_claims.start_turn`,
    /// [`crate::start_queue`]). **Whoever queues an entry writes its turn here in the same transaction** (the pass in
    /// [`Fenced::take_slot`], a start path in [`crate::start::start_in`]): only a compute with a turn gives its entry up.
    pub start_turn: Option<i64>,
    /// The cause a pass queued the waiting start with ([`Fenced::take_slot`]), since what it was decided from may be
    /// older than [`RECENT`] when the slot comes.
    pub queued_cause: Option<StartCause>,
    /// The engine version the compute's channel and pin resolve to now. Set by the pass, only when the router is on
    /// ([`crate::reconcile::Policy::router_on`]); `None` leaves the engine out of the replace decision.
    pub wanted_engine: Option<String>,
    /// The program certificates a member started now would take ([`crate::pass::Specs::admin_trust`]). Set with
    /// [`wanted_engine`](Self::wanted_engine); `None` makes no member stale.
    pub wanted_trust: Option<AdminTrust>,
}

impl Snapshot {
    /// Whether a member is on its way to `running`: it holds the compute's start slot.
    #[must_use]
    pub fn starts(&self) -> bool {
        self.members.iter().any(|m| m.state.is_starting())
    }

    /// Whether the compute that should run got a start slot no member uses yet ([`Fenced::take_slot`] keeps a cause only
    /// while it waits): the one its next member starts with, once the member it replaces ended.
    #[must_use]
    pub fn holds_slot(&self) -> bool {
        self.compute.desired == DesiredState::Running
            && self.start_turn.is_some()
            && self.queued_cause.is_none()
            && !self.starts()
    }

    /// Whether the asked start of a stopped compute waits in the queue of starts: the pass that admits it makes
    /// `desired_state` `running`.
    #[must_use]
    pub fn waits(&self) -> bool {
        !self.compute.deleted
            && self.compute.desired == DesiredState::Stopped
            && self.asked.is_some()
            && self.start_turn.is_some()
    }
}

/// What [`Fenced::admit_asked`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// The compute has a slot and should run.
    Admitted,
    /// It waits on.
    Waits,
    /// Its turn is over with no slot: why, and which turn.
    Over(EndedAs, i64),
    /// No start waits any more.
    Moved,
}

/// A new member, inserted `pending` before the backend is asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMember {
    /// The member id (UUID v7 in production).
    pub id: Uuid,
    /// The size it runs at.
    pub size: String,
    /// Why it starts.
    pub start_cause: StartCause,
    /// `false` only for the new member of a replace until the switch.
    pub accepts_new: bool,
    /// `admin_trust`: the program certificates its engine will take, for the member's life.
    pub admin_trust: Option<AdminTrust>,
    /// `created_at`, and `updated_at` until the first state write: the pass's clock, not the database's `now()`, so the
    /// Pending start timeout ([`crate::reconcile`]) and every later rule compare readings of one clock.
    pub created_at: Timestamp,
}

/// How a member's first interval was started, for `start_kind` and `start_path`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FirstInterval {
    /// `start_kind`: `person`, `platform` or `crash`.
    pub start_kind: &'static str,
    /// `start_path`: `cold`, `warm` or `retained`.
    pub start_path: &'static str,
}

/// A running interval to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenInterval<'a> {
    /// The member.
    pub member: &'a MemberRow,
    /// The compute's name at the time.
    pub compute_name: &'a str,
    /// The observed start of the interval.
    pub started_at: Timestamp,
    /// `billable`.
    pub billable: bool,
    /// `bill_reason`: `normal`, `replace_overlap`, `crash_restart` or `unused_start`.
    pub bill_reason: &'static str,
    /// Set on the member's first interval only.
    pub first: Option<FirstInterval>,
}

/// The members of a replace's switch ([`Fenced::switch`]).
#[derive(Debug, Clone, Copy)]
pub struct Switch<'a> {
    /// The member that serves from now.
    pub new: &'a MemberRow,
    /// The member that drains.
    pub old: &'a MemberRow,
    /// The compute's name at the time.
    pub compute_name: &'a str,
    /// The instant of both cuts.
    pub at: Timestamp,
}

fn micros(duration: SignedDuration, what: &str) -> Result<i64, StoreError> {
    i64::try_from(duration.as_micros())
        .ok()
        .filter(|us| *us > 0)
        .ok_or_else(|| {
            StoreError::Refused(format!(
                "computes: {what} {duration} is not a positive length"
            ))
        })
}

pub(crate) fn time(us: i64, what: &str) -> Result<Timestamp, StoreError> {
    Timestamp::from_microsecond(us)
        .map_err(|e| StoreError::Refused(format!("computes: {what} is no valid time: {e}")))
}

pub(crate) fn opt_time(us: Option<i64>, what: &str) -> Result<Option<Timestamp>, StoreError> {
    us.map(|us| time(us, what)).transpose()
}

fn parsed<T: FromStr<Err = ParseError>>(word: &str) -> Result<T, StoreError> {
    word.parse()
        .map_err(|e: ParseError| StoreError::Refused(format!("computes: {e}")))
}

/// A stored `admin_trust`. A word this release does not know is an error, never a guess at a certificate: it fails each
/// pass of that compute, so a release that adds a word must not be gone back from while a member records it.
fn admin_trust(word: &str) -> Result<AdminTrust, StoreError> {
    AdminTrust::parse(word)
        .ok_or_else(|| StoreError::Refused(format!("computes: admin_trust {word:?} is not known")))
}

/// A stored `local_uid` (the column's check keeps it at or above 0).
fn uid(stored: i32) -> Result<u32, StoreError> {
    u32::try_from(stored)
        .map_err(|_| StoreError::Refused(format!("computes: local_uid {stored} is negative")))
}

fn object(text: Option<String>, what: &str) -> Result<Option<Map<String, Value>>, StoreError> {
    match text.map(|t| serde_json::from_str::<Value>(&t)) {
        None => Ok(None),
        Some(Ok(Value::Object(fields))) => Ok(Some(fields)),
        Some(Ok(_)) => Err(StoreError::Refused(format!(
            "computes: {what} is not an object"
        ))),
        Some(Err(e)) => Err(StoreError::Refused(format!("computes: {what}: {e}"))),
    }
}

fn endpoints(fields: Option<Map<String, Value>>) -> ClientEndpoints {
    let field = |fields: &Map<String, Value>, key: &str| {
        fields.get(key).and_then(Value::as_str).map(str::to_owned)
    };
    fields.map_or_else(ClientEndpoints::default, |f| ClientEndpoints {
        spark_connect: field(&f, "spark_connect"),
        flight_sql: field(&f, "flight_sql"),
    })
}

fn endpoints_text(e: &ClientEndpoints) -> Option<String> {
    if e.spark_connect.is_none() && e.flight_sql.is_none() {
        return None;
    }
    let mut fields = Map::new();
    fields.insert(
        "spark_connect".to_owned(),
        e.spark_connect.clone().map_or(Value::Null, Value::String),
    );
    fields.insert(
        "flight_sql".to_owned(),
        e.flight_sql.clone().map_or(Value::Null, Value::String),
    );
    Some(Value::Object(fields).to_string())
}

/// Sets (or, with `None`, clears) the holder's settings of the cross-organization transaction.
/// A member as [`UserRange::pick`] knows it: organisation, workspace and id.
type MemberKey = (Uuid, Uuid, Uuid);

/// A compute as [`UserRange::pick`] knows it: organisation, workspace and id.
type ComputeOf = (Uuid, Uuid, Uuid);

/// The users of the range read for [`Fenced::take_local_uid`], with no holder set: the held users, each freed
/// user's last holder's compute, and the waiting members oldest first.
type UsersRead = (
    BTreeSet<u32>,
    BTreeMap<u32, ComputeOf>,
    Vec<Waiter<MemberKey, ComputeOf>>,
);

async fn read_users(tx: &mut CrossOrgTx) -> Result<UsersRead, StoreError> {
    let held = sqlx::query_scalar!(
        "SELECT local_uid AS \"uid!\" FROM compute_members \
         WHERE local_uid IS NOT NULL AND local_uid_freed_at IS NULL"
    )
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(uid)
    .collect::<Result<BTreeSet<u32>, StoreError>>()?;
    let waiters: Vec<Waiter<MemberKey, ComputeOf>> = sqlx::query!(
        "SELECT org_id, workspace_id, id, compute_id FROM compute_members \
         WHERE state = 'pending' AND state_reason = 'local_user_freeing' AND local_uid IS NULL \
         ORDER BY created_at, id"
    )
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(|r| Waiter {
        member: (r.org_id, r.workspace_id, r.id),
        compute: (r.org_id, r.workspace_id, r.compute_id),
    })
    .collect();
    // The last holders matter only to hand a free user to a waiter (`UserRange::pick`), and only for the free
    // users: with no waiter nothing is read; else the partial index on the freed rows answers one per free user.
    let last_holder = if waiters.is_empty() {
        BTreeMap::new()
    } else {
        let held_ids = held
            .iter()
            .map(|&u| i32::try_from(u))
            .collect::<Result<Vec<i32>, _>>()
            .map_err(|_| {
                StoreError::Refused("computes: a held local_uid is out of range".to_owned())
            })?;
        sqlx::query!(
            "SELECT DISTINCT ON (local_uid) local_uid AS \"uid!\", org_id, workspace_id, compute_id \
             FROM compute_members WHERE local_uid_freed_at IS NOT NULL AND NOT (local_uid = ANY($1)) \
             ORDER BY local_uid, local_uid_freed_at DESC",
            &held_ids,
        )
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|r| Ok((uid(r.uid)?, (r.org_id, r.workspace_id, r.compute_id))))
        .collect::<Result<BTreeMap<u32, ComputeOf>, StoreError>>()?
    };
    Ok((held, last_holder, waiters))
}

pub(crate) async fn hold(tx: &mut CrossOrgTx, key: Option<&ComputeKey>) -> Result<(), StoreError> {
    let org = key.map(|k| k.org_id.to_string()).unwrap_or_default();
    let ws = key.map(|k| k.workspace_id.to_string()).unwrap_or_default();
    sqlx::query!(
        "SELECT set_config('krishiv.org_id', $1, true) AS org, \
         set_config('krishiv.workspace_id', $2, true) AS workspace",
        org,
        ws,
    )
    .fetch_one(&mut **tx)
    .await?;
    Ok(())
}

/// The organization and workspace of the compute `compute_id`, across organizations: the router's `:wake` call
/// names only the compute (RT-T2). `None` for an id with no claim row. A read only (the `cross_org` policy
/// reads every organization's claims).
///
/// # Errors
/// The database.
pub async fn locate(store: &Store, compute_id: Uuid) -> Result<Option<ComputeKey>, StoreError> {
    let mut tx = store.cross_organization().await?;
    let row = sqlx::query!(
        "SELECT org_id, workspace_id FROM compute_claims WHERE compute_id = $1",
        compute_id,
    )
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row.map(|r| ComputeKey {
        org_id: r.org_id,
        workspace_id: r.workspace_id,
        compute_id,
    }))
}

/// The computes whose next pass has something to do in the start queue ([`start_queue::next`]), across organizations.
/// A read only.
///
/// # Errors
/// The database.
pub async fn next_starts(store: &Store, at: Timestamp) -> Result<Vec<ComputeKey>, StoreError> {
    let mut tx = store.cross_organization().await?;
    let next = start_queue::next(&mut tx, at).await?;
    tx.commit().await?;
    Ok(next)
}

/// Whether a start waits for a slot, of any organization ([`start_queue::counts`]). A read only.
///
/// # Errors
/// The database.
pub async fn starts_wait(store: &Store, at: Timestamp) -> Result<bool, StoreError> {
    let mut tx = store.cross_organization().await?;
    let counts = start_queue::counts(&mut tx, at).await?;
    tx.commit().await?;
    Ok(counts.queued > 0)
}

/// Claims one due compute whose lease is free or lapsed at `now`, for `lease`; the oldest due first. `None` when
/// nothing is due or every due claim is held. The claim raises the row's epoch.
///
/// # Errors
/// A lease that is not positive, or the database.
pub async fn claim(
    store: &Store,
    holder: Uuid,
    now: Timestamp,
    lease: SignedDuration,
) -> Result<Option<ComputeClaim>, StoreError> {
    let lease_us = micros(lease, "lease")?;
    let now_us = now.as_microsecond();
    // A right clock writes a lease at most `lease` ahead: one further than that plus the slack was written by a
    // clock that was wrong, and counts as lapsed, as in the queue's claim.
    let ahead_us = now_us + lease_us + micros(CLOCK_SLACK, "slack")?;
    let mut tx = store.cross_organization().await?;
    // With no holder set: every organization's due claims (the `cross_org` policy reads only).
    let due = sqlx::query!(
        "SELECT org_id, workspace_id, compute_id, \
             coalesce(lease_until > to_timestamp($3::bigint / 1000000.0), false) AS \"ahead!\" \
         FROM compute_claims \
         WHERE due_at <= to_timestamp($1::bigint / 1000000.0) \
           AND (lease_until IS NULL OR lease_until <= to_timestamp($1::bigint / 1000000.0) \
             OR lease_until > to_timestamp($3::bigint / 1000000.0)) \
         ORDER BY due_at, compute_id LIMIT $2",
        now_us,
        CANDIDATES,
        ahead_us,
    )
    .fetch_all(&mut *tx)
    .await?;
    for row in due {
        let key = ComputeKey {
            org_id: row.org_id,
            workspace_id: row.workspace_id,
            compute_id: row.compute_id,
        };
        hold(&mut tx, Some(&key)).await?;
        // Another loop may have claimed it since the scan: the lock is skipped, and the lease is checked again
        // inside it.
        let epoch = sqlx::query!(
            "UPDATE compute_claims SET lease_owner = $4, lease_epoch = lease_epoch + 1, \
                 lease_until = to_timestamp(($5::bigint + $6::bigint) / 1000000.0) \
             WHERE (org_id, workspace_id, compute_id) IN ( \
                 SELECT org_id, workspace_id, compute_id FROM compute_claims \
                 WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
                   AND due_at <= to_timestamp($5::bigint / 1000000.0) \
                   AND (lease_until IS NULL OR lease_until <= to_timestamp($5::bigint / 1000000.0) \
                     OR lease_until > to_timestamp($7::bigint / 1000000.0)) \
                 FOR UPDATE SKIP LOCKED) \
             RETURNING lease_epoch, (extract(epoch FROM due_at) * 1000000)::bigint AS \"due_us!\"",
            key.org_id,
            key.workspace_id,
            key.compute_id,
            holder,
            now_us,
            lease_us,
            ahead_us,
        )
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(claimed) = epoch {
            if row.ahead {
                tracing::warn!(
                    compute_id = %key.compute_id,
                    "claimed a compute whose lease was too far ahead: a worker's clock is or was wrong"
                );
            }
            hold(&mut tx, None).await?;
            tx.commit().await?;
            return Ok(Some(ComputeClaim {
                key,
                holder,
                epoch: claimed.lease_epoch,
                due_at: time(claimed.due_us, "due_at")?,
            }));
        }
    }
    hold(&mut tx, None).await?;
    tx.commit().await?;
    Ok(None)
}

/// Opens a fenced transaction for `claim`: sets the compute's holder settings and the transaction's idle limit
/// to `lease`, locks the claim row, checks the holder and the epoch inside the lock and renews the lease to `now
/// + lease`. `None` when another loop holds the compute now (nothing is written).
///
/// # Errors
/// A lease that is not positive, or the database.
pub async fn fence(
    store: &Store,
    claim: &ComputeClaim,
    now: Timestamp,
    lease: SignedDuration,
) -> Result<Option<Fenced>, StoreError> {
    let lease_us = micros(lease, "lease")?;
    let mut tx = store.cross_organization().await?;
    hold(&mut tx, Some(&claim.key)).await?;
    let idle_ms = (lease_us / 1000).max(1).to_string();
    sqlx::query!(
        "SELECT set_config('idle_in_transaction_session_timeout', $1, true) AS idle",
        idle_ms,
    )
    .fetch_one(&mut *tx)
    .await?;
    let held = sqlx::query_scalar!(
        "UPDATE compute_claims SET lease_until = to_timestamp(($6::bigint + $7::bigint) / 1000000.0) \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND lease_owner = $4 AND lease_epoch = $5 \
         RETURNING lease_epoch",
        claim.key.org_id,
        claim.key.workspace_id,
        claim.key.compute_id,
        claim.holder,
        claim.epoch,
        now.as_microsecond(),
        lease_us,
    )
    .fetch_optional(&mut *tx)
    .await?;
    if held.is_none() {
        tx.rollback().await?;
        return Ok(None);
    }
    Ok(Some(Fenced {
        tx,
        claim: *claim,
        moved: false,
    }))
}

/// A transaction that holds the compute's claim row: every write of a pass goes through one.
#[derive(Debug)]
pub struct Fenced {
    tx: CrossOrgTx,
    claim: ComputeClaim,
    /// A write the router's rows may follow was made (a member's or the compute's state).
    moved: bool,
}

impl Fenced {
    /// The claim this transaction holds.
    #[must_use]
    pub const fn claim(&self) -> &ComputeClaim {
        &self.claim
    }

    /// The compute and its live and recent members. `None` when the compute row is gone.
    ///
    /// # Errors
    /// A stored word or time that does not parse, or the database.
    pub async fn snapshot(&mut self, now: Timestamp) -> Result<Option<Snapshot>, StoreError> {
        let k = self.claim.key;
        let Some(c) = sqlx::query!(
            "SELECT owner_principal, name, kind, profile, size, backend, spark_version, engine_setting, idle_timeout, mode, \
                    auto_bounds, pinned, auto_values, desired_state, \
                    stop_reason, deleted_at IS NOT NULL AS \"deleted!\", workload IS NOT NULL AS \"has_workload!\", \
                    generation \
             FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            k.org_id,
            k.workspace_id,
            k.compute_id,
        )
        .fetch_optional(&mut *self.tx)
        .await?
        else {
            return Ok(None);
        };
        let auto = Auto::from_columns(&c.mode, &c.auto_bounds, &c.pinned, &c.auto_values)
            .map_err(|e| StoreError::Refused(format!("computes: {e}")))?;
        let compute = ComputeRow {
            owner_principal: c.owner_principal,
            name: c.name,
            kind: c.kind,
            profile: Profile::parse(&c.profile)
                .map_err(|e| StoreError::Refused(format!("computes: {e}")))?,
            size: c.size,
            backend: c.backend,
            spark_version: c.spark_version,
            engine_setting: c.engine_setting,
            idle_timeout: auto
                .idle_timeout(c.idle_timeout.and_then(|s| u32::try_from(s).ok()))
                .map(|s| SignedDuration::from_secs(i64::from(s))),
            desired: parsed(&c.desired_state)?,
            stop_reason: c.stop_reason.as_deref().map(parsed).transpose()?,
            deleted: c.deleted,
            has_workload: c.has_workload,
            generation: c.generation,
        };
        let since_us = now
            .checked_sub(RECENT)
            .map_err(|e| StoreError::Refused(format!("computes: {e}")))?
            .as_microsecond();
        let rows = sqlx::query!(
            "SELECT id, size, state, state_reason, start_cause, accepts_new, address, engine_version, \
                    backend_ref::text AS backend_ref, act_as_path, admin_trust, client_endpoints::text AS client_endpoints, \
                    (extract(epoch FROM started_at) * 1000000)::bigint AS started_us, \
                    (extract(epoch FROM ready_at) * 1000000)::bigint AS ready_us, \
                    (extract(epoch FROM last_seen_at) * 1000000)::bigint AS seen_us, \
                    (extract(epoch FROM idle_since) * 1000000)::bigint AS idle_us, \
                    (extract(epoch FROM token_minted_at) * 1000000)::bigint AS token_us, trust_version, groups_version, local_uid, \
                    (extract(epoch FROM local_uid_freed_at) * 1000000)::bigint AS freed_us, local_uid_held_back, \
                    (extract(epoch FROM created_at) * 1000000)::bigint AS \"created_us!\", \
                    (extract(epoch FROM updated_at) * 1000000)::bigint AS \"updated_us!\" \
             FROM compute_members \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
               AND (state NOT IN ('stopped', 'failed') OR updated_at >= to_timestamp($4::bigint / 1000000.0) \
                    OR backend_ref IS NOT NULL \
                    OR (local_uid IS NOT NULL AND local_uid_freed_at IS NULL AND NOT local_uid_held_back) \
                    OR id = (SELECT n.id FROM compute_members n \
                             WHERE n.org_id = $1 AND n.workspace_id = $2 AND n.compute_id = $3 \
                             ORDER BY n.created_at DESC, n.id DESC LIMIT 1)) \
             ORDER BY created_at, id",
            k.org_id,
            k.workspace_id,
            k.compute_id,
            since_us,
        )
        .fetch_all(&mut *self.tx)
        .await?;
        let members = rows
            .into_iter()
            .map(|r| {
                Ok(MemberRow {
                    id: r.id,
                    size: r.size,
                    state: parsed(&r.state)?,
                    state_reason: r.state_reason,
                    start_cause: parsed(&r.start_cause)?,
                    accepts_new: r.accepts_new,
                    address: r.address,
                    engine_version: r.engine_version,
                    backend_ref: object(r.backend_ref, "backend_ref")?.map(BackendRef::from_object),
                    act_as_path: parsed(&r.act_as_path)?,
                    admin_trust: r.admin_trust.as_deref().map(admin_trust).transpose()?,
                    client_endpoints: endpoints(object(r.client_endpoints, "client_endpoints")?),
                    started_at: opt_time(r.started_us, "started_at")?,
                    ready_at: opt_time(r.ready_us, "ready_at")?,
                    last_seen_at: opt_time(r.seen_us, "last_seen_at")?,
                    idle_since: opt_time(r.idle_us, "idle_since")?,
                    token_minted_at: opt_time(r.token_us, "token_minted_at")?,
                    trust_version: r.trust_version,
                    groups_version: r.groups_version,
                    local_uid: r.local_uid.map(uid).transpose()?,
                    local_uid_freed_at: opt_time(r.freed_us, "local_uid_freed_at")?,
                    local_uid_held_back: r.local_uid_held_back,
                    created_at: time(r.created_us, "created_at")?,
                    updated_at: time(r.updated_us, "updated_at")?,
                })
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        let claim = sqlx::query!(
            "SELECT c.start_cause, c.operation_id, c.start_turn, c.queued_cause, o.kind AS \"kind?\", \
                 coalesce(o.progress->>'state' = 'queued', false) AS \"queued!\", \
                 (extract(epoch FROM c.operation_deadline) * 1000000)::bigint AS deadline_us \
             FROM compute_claims c \
             LEFT JOIN operations o \
                 ON o.org_id = c.org_id AND o.workspace_id = c.workspace_id AND o.id = c.operation_id \
             WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.compute_id = $3",
            k.org_id,
            k.workspace_id,
            k.compute_id,
        )
        .fetch_optional(&mut *self.tx)
        .await?;
        let (asked, operation, start_turn, queued_cause) = match claim {
            Some(c) => (
                c.start_cause.as_deref().map(parsed).transpose()?,
                match c.operation_id {
                    Some(id) => Some(PendingOperation {
                        id,
                        kind: c.kind.as_deref().and_then(OperationKind::of),
                        deadline: opt_time(c.deadline_us, "operation_deadline")?,
                        queued: c.queued,
                    }),
                    None => None,
                },
                c.start_turn,
                c.queued_cause.as_deref().map(parsed).transpose()?,
            ),
            None => (None, None, None, None),
        };
        Ok(Some(Snapshot {
            compute,
            members,
            asked,
            operation,
            start_turn,
            queued_cause,
            wanted_engine: None,
            wanted_trust: None,
        }))
    }

    /// Inserts a member in `pending` (in its own fenced transaction) and clears the asked cause the start path
    /// left on the claim only when it is still `taken`, the one the snapshot read: a cause a start path asked
    /// during the pass stays, and the next pass ends it (it inserts a member with it, or clears it with
    /// [`Fenced::clear_asked`] when a live member, this one, already takes new sessions: the start is then
    /// counted on this member, billed by its own cause).
    ///
    /// # Errors
    /// The database (a member id used twice is refused by the key).
    pub async fn insert_member(
        &mut self,
        m: &NewMember,
        taken: Option<StartCause>,
    ) -> Result<(), StoreError> {
        self.moved = true;
        let k = self.claim.key;
        sqlx::query!(
            "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, accepts_new, \
                                         created_at, updated_at, admin_trust) \
             VALUES ($1, $2, $3, $4, $5, 'pending', $6, $7, to_timestamp($8::bigint / 1000000.0), \
                     to_timestamp($8::bigint / 1000000.0), $9)",
            k.org_id,
            k.workspace_id,
            m.id,
            k.compute_id,
            m.size,
            m.start_cause.as_str(),
            m.accepts_new,
            m.created_at.as_microsecond(),
            m.admin_trust.map(AdminTrust::as_str),
        )
        .execute(&mut *self.tx)
        .await?;
        sqlx::query!(
            "UPDATE compute_claims SET queued_cause = NULL, \
                 start_cause = CASE WHEN start_cause IS DISTINCT FROM $4 THEN start_cause END \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
            k.org_id,
            k.workspace_id,
            k.compute_id,
            taken.map(StartCause::as_str),
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Gives the pending member `member_id` a free user of `range` by [`UserRange::pick`] and writes it on the
    /// row: `None` when no user is free for it. A user is held while a row of any organisation names it in
    /// `local_uid` with `local_uid_freed_at` unset (held back included), so the reads run with no holder set: the
    /// held users, every waiting member (`pending`, `local_user_freeing`, no user yet) oldest first, and each
    /// freed user's last holder's compute. They run under the install-wide advisory lock [`LOCAL_UID_LOCK`] that
    /// serialises every allocation; the claim row is already locked (the lock order: claim row first). The lock is
    /// the only guard: a unique index on `local_uid` alone would be a cross-organization index, which `tenancy.md`
    /// does not list. The reads after the lock see the last allocation's commit only because the store's
    /// transactions are `READ COMMITTED`: under `REPEATABLE READ` their snapshot would predate the lock. The lock
    /// is install-wide and lasts to the transaction's end, so the caller commits or drops the fence right after
    /// this call.
    ///
    /// # Errors
    /// The member is not a pending row of this compute without a user, or the database.
    pub async fn take_local_uid(
        &mut self,
        member_id: Uuid,
        range: &UserRange,
    ) -> Result<Option<u32>, StoreError> {
        let k = self.claim.key;
        sqlx::query!(
            "SELECT 1 AS \"locked!\" FROM pg_advisory_xact_lock($1)",
            LOCAL_UID_LOCK
        )
        .fetch_one(&mut *self.tx)
        .await?;
        hold(&mut self.tx, None).await?;
        let read = read_users(&mut self.tx).await;
        hold(&mut self.tx, Some(&k)).await?;
        let (held, last_holder, waiters) = read?;
        let asking = (k.org_id, k.workspace_id, member_id);
        let Some(free) = range.pick(&held, &last_holder, &waiters, &asking) else {
            return Ok(None);
        };
        let stored = i32::try_from(free).map_err(|_| {
            StoreError::Refused(format!("computes: local_uid {free} is out of range"))
        })?;
        let done = sqlx::query!(
            "UPDATE compute_members SET local_uid = $4 \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state = 'pending' AND local_uid IS NULL",
            k.org_id,
            k.workspace_id,
            member_id,
            stored,
        )
        .execute(&mut *self.tx)
        .await?;
        if done.rows_affected() != 1 {
            return Err(StoreError::Refused(format!(
                "computes: member {member_id} is not pending without a local user"
            )));
        }
        Ok(Some(free))
    }

    /// Frees the final member's user: `local_uid_freed_at = at`, once its object is deleted (the delete on
    /// `local` ends the user's processes and removes its directory) or when it never had one. `false` when the
    /// member holds no user to free (none given, already freed, or held back).
    ///
    /// # Errors
    /// The database.
    pub async fn free_local_uid(
        &mut self,
        member_id: Uuid,
        at: Timestamp,
    ) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let done = sqlx::query!(
            "UPDATE compute_members SET local_uid_freed_at = to_timestamp($4::bigint / 1000000.0), \
                 generation = generation + 1 \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state IN ('stopped', 'failed') \
               AND backend_ref IS NULL AND local_uid IS NOT NULL AND local_uid_freed_at IS NULL \
               AND NOT local_uid_held_back",
            k.org_id,
            k.workspace_id,
            member_id,
            at.as_microsecond(),
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Holds back the final member's user: its object did not delete within the bound, so its processes may still
    /// run as it; the user stays held until the orphan sweep ([`crate::orphans`]) frees it. `false` when the
    /// member holds no user to hold back.
    ///
    /// # Errors
    /// The database.
    pub async fn hold_back_local_uid(&mut self, member_id: Uuid) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let done = sqlx::query!(
            "UPDATE compute_members SET local_uid_held_back = true, generation = generation + 1 \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state IN ('stopped', 'failed') \
               AND local_uid IS NOT NULL AND local_uid_freed_at IS NULL AND NOT local_uid_held_back",
            k.org_id,
            k.workspace_id,
            member_id,
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Whether a final member of this compute still holds its user and is to free it (so a start that finds none
    /// free waits for it, `local_user_freeing`, instead of failing at once). A held-back user is not being
    /// freed.
    ///
    /// # Errors
    /// The database.
    pub async fn local_user_freeing(&mut self) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let freeing = sqlx::query_scalar!(
            "SELECT EXISTS (SELECT 1 FROM compute_members \
                            WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
                              AND state IN ('stopped', 'failed') AND local_uid IS NOT NULL \
                              AND local_uid_freed_at IS NULL AND NOT local_uid_held_back) AS \"freeing!\"",
            k.org_id,
            k.workspace_id,
            k.compute_id,
        )
        .fetch_one(&mut *self.tx)
        .await?;
        Ok(freeing)
    }

    /// Clears the asked cause when it is still `taken` (the reconcile plan's `ClearAsked`): `false` when a start
    /// path asked another since, which then stays for the next pass.
    ///
    /// # Errors
    /// The database.
    pub async fn clear_asked(&mut self, taken: StartCause) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let done = sqlx::query!(
            "UPDATE compute_claims SET start_cause = NULL \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
               AND start_cause IS NOT DISTINCT FROM $4",
            k.org_id,
            k.workspace_id,
            k.compute_id,
            Some(taken.as_str()),
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Asks a start slot for the member with `cause` that this transaction is about to insert, or that a later one
    /// inserts once the member it replaces ended, and keeps the entry's turn on the claim row, with the cause while it
    /// waits: `false` when the compute waits in the queue, and the member is then not inserted (the one it replaces
    /// not stopped). The slot is held until [`Fenced::release_slot`].
    ///
    /// Takes the admission row, which is one for the whole install: the caller commits soon after.
    ///
    /// # Errors
    /// The database.
    pub async fn take_slot(
        &mut self,
        cause: StartCause,
        at: Timestamp,
    ) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let queued = start_queue::restore(&mut self.tx, k.compute_id, at).await?;
        let admitted = queued.admitted
            || matches!(
                start_queue::admit(&mut self.tx, k.compute_id, at).await?,
                Some((Standing::Admitted, _))
            );
        sqlx::query!(
            "UPDATE compute_claims SET start_turn = $4, queued_cause = $5 \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
            k.org_id,
            k.workspace_id,
            k.compute_id,
            queued.turn,
            (!admitted).then_some(cause.as_str()),
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(admitted)
    }

    /// Asks the slot of a start that waits in the queue ([`Snapshot::waits`]) and, when the compute gets it, makes
    /// `desired_state` `running` in the same transaction. [`Turn::Moved`]: a stop or a delete came since the snapshot.
    ///
    /// Takes the admission row, as [`Fenced::take_slot`] does.
    ///
    /// # Errors
    /// The database.
    pub async fn admit_asked(&mut self, at: Timestamp) -> Result<Turn, StoreError> {
        let k = self.claim.key;
        // The claim row is locked, so no start path writes meanwhile; the compute's row is locked before the
        // admission row.
        let waits = sqlx::query_scalar!(
            "SELECT p.desired_state = 'stopped' AND p.deleted_at IS NULL AND EXISTS ( \
                 SELECT 1 FROM compute_claims c \
                 WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.compute_id = $3 \
                   AND c.start_cause IS NOT NULL AND c.start_turn IS NOT NULL) AS \"waits!\" \
             FROM computes p WHERE p.org_id = $1 AND p.workspace_id = $2 AND p.id = $3 FOR NO KEY UPDATE OF p",
            k.org_id,
            k.workspace_id,
            k.compute_id,
        )
        .fetch_optional(&mut *self.tx)
        .await?
        .unwrap_or(false);
        if !waits {
            return Ok(Turn::Moved);
        }
        match start_queue::admit(&mut self.tx, k.compute_id, at).await? {
            Some((Standing::Admitted, _)) => {}
            Some((Standing::Waiting | Standing::Parked, _)) => return Ok(Turn::Waits),
            Some((Standing::Dead(why), turn)) => return Ok(Turn::Over(why, turn)),
            None => {
                self.end_asked(None).await?;
                return Ok(Turn::Moved);
            }
        }
        sqlx::query!(
            "UPDATE computes SET desired_state = 'running', generation = generation + 1, updated_at = now() \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            k.org_id,
            k.workspace_id,
            k.compute_id,
        )
        .execute(&mut *self.tx)
        .await?;
        self.moved = true;
        Ok(Turn::Admitted)
    }

    /// `Fenced::end_asked` for a turn an earlier transaction found dead, decided again here: a request may have
    /// attached to it since. `false` when the entry lives again (it may have got its slot here) or began another turn;
    /// the next pass plans it.
    ///
    /// Takes the admission row, as [`Fenced::take_slot`] does.
    ///
    /// # Errors
    /// The database.
    pub async fn end_turn(
        &mut self,
        why: EndedAs,
        turn: i64,
        at: Timestamp,
    ) -> Result<bool, StoreError> {
        let compute = self.claim.key.compute_id;
        let dead = matches!(
            start_queue::admit(&mut self.tx, compute, at).await?,
            Some((Standing::Dead(_), now)) if now == turn
        );
        if dead {
            self.end_asked(Some((why, turn))).await?;
        }
        Ok(dead)
    }

    /// Voids the asked start whose turn of the queue is `over`, keeps why for the statements that waited on it, and
    /// removes its entry (`None`: there is no entry).
    /// Nothing when a new request began another turn since.
    ///
    /// # Errors
    /// The database.
    async fn end_asked(&mut self, over: Option<(EndedAs, i64)>) -> Result<(), StoreError> {
        let k = self.claim.key;
        let turn = over.map(|(_, turn)| turn);
        let done = sqlx::query!(
            "UPDATE compute_claims SET start_cause = NULL, start_turn = NULL, queued_cause = NULL, \
                 start_ended_as = $5 \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND ($4::bigint IS NULL OR start_turn = $4)",
            k.org_id,
            k.workspace_id,
            k.compute_id,
            turn,
            over.map(|(why, _)| why.as_str()),
        )
        .execute(&mut *self.tx)
        .await?;
        if let Some(turn) = turn
            && done.rows_affected() == 1
        {
            start_queue::release(&mut self.tx, k.compute_id, turn).await?;
        }
        Ok(())
    }

    /// Tells the limit on starts at once how this compute's start went ([`start_queue::sample`]); before
    /// [`Fenced::release_slot`]. Takes the admission row, as [`Fenced::take_slot`] does.
    ///
    /// # Errors
    /// The database.
    pub async fn sample_start(
        &mut self,
        slow: bool,
        started: Timestamp,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        start_queue::sample(&mut self.tx, self.claim.key.compute_id, slow, started, at).await
    }

    /// The class and the wait of this compute's start, when this transaction gave it its slot at `at`
    /// ([`start_queue::waited`]).
    ///
    /// # Errors
    /// The database.
    pub async fn waited(
        &mut self,
        at: Timestamp,
    ) -> Result<Option<(&'static str, Duration)>, StoreError> {
        start_queue::waited(&mut self.tx, self.claim.key.compute_id, at).await
    }

    /// Gives up the compute's entry in the start queue, its slot with it, in the write that records how the start
    /// ended or that none is wanted any more. `true` when there was one: after the commit the caller makes the next
    /// computes due. Takes the admission row, as [`Fenced::take_slot`] does.
    ///
    /// # Errors
    /// The database.
    pub async fn release_slot(&mut self) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let turn = sqlx::query_scalar!(
            "SELECT start_turn FROM compute_claims \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
            k.org_id,
            k.workspace_id,
            k.compute_id,
        )
        .fetch_optional(&mut *self.tx)
        .await?
        .flatten();
        // A start of before the queue has no entry.
        let Some(turn) = turn else {
            return Ok(false);
        };
        sqlx::query!(
            "UPDATE compute_claims SET start_turn = NULL, queued_cause = NULL \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
            k.org_id,
            k.workspace_id,
            k.compute_id,
        )
        .execute(&mut *self.tx)
        .await?;
        start_queue::release(&mut self.tx, k.compute_id, turn).await
    }

    /// Writes the loop's columns of a member as `m` holds them and bumps its generation; `updated_at` is `at`, the
    /// pass's clock (the drain grace, the delete bound and the crash backoff compare it with that clock, never with
    /// the database's `now()`). A final state ends the member's open sessions. `false` when the row is not there.
    ///
    /// # Errors
    /// The database.
    pub async fn update_member(
        &mut self,
        m: &MemberRow,
        at: Timestamp,
    ) -> Result<bool, StoreError> {
        self.moved = true;
        let k = self.claim.key;
        let backend_ref = m
            .backend_ref
            .as_ref()
            .map(|r| Value::Object(r.as_object().clone()).to_string());
        let done = sqlx::query!(
            "UPDATE compute_members SET state = $4, state_reason = $5, accepts_new = $6, address = $7, \
                 engine_version = $8, backend_ref = $9::text::jsonb, client_endpoints = $10::text::jsonb, \
                 started_at = to_timestamp($11::bigint / 1000000.0), ready_at = to_timestamp($12::bigint / 1000000.0), \
                 last_seen_at = to_timestamp($13::bigint / 1000000.0), idle_since = to_timestamp($14::bigint / 1000000.0), \
                 generation = generation + 1, updated_at = to_timestamp($15::bigint / 1000000.0), \
                 act_as_path = $16 \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            k.org_id,
            k.workspace_id,
            m.id,
            m.state.as_str(),
            m.state_reason,
            m.accepts_new,
            m.address,
            m.engine_version,
            backend_ref,
            endpoints_text(&m.client_endpoints),
            m.started_at.map(Timestamp::as_microsecond),
            m.ready_at.map(Timestamp::as_microsecond),
            m.last_seen_at.map(Timestamp::as_microsecond),
            m.idle_since.map(Timestamp::as_microsecond),
            at.as_microsecond(),
            m.act_as_path.as_str(),
        )
        .execute(&mut *self.tx)
        .await?;
        if m.state.is_final() {
            session_grants::close_member(&mut self.tx, (k.org_id, k.workspace_id, m.id)).await?;
        }
        Ok(done.rows_affected() == 1)
    }

    /// Forgets a final member's object reference once the backend removed it, or once [`crate::reconcile::DELETE_BOUND`]
    /// passed (the object is then the orphan sweep's): `backend_ref = NULL` and the generation bumped. `updated_at` is
    /// kept: it is the member's end, which the crash backoff and the delete bound read. `false` when the row is not
    /// there, is not final, or has no reference.
    ///
    /// # Errors
    /// The database.
    pub async fn forget_object(&mut self, member_id: Uuid) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let done = sqlx::query!(
            "UPDATE compute_members SET backend_ref = NULL, generation = generation + 1 \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state IN ('stopped', 'failed') \
               AND backend_ref IS NOT NULL",
            k.org_id,
            k.workspace_id,
            member_id,
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Whether the compute may be idle-stopped now, read in this transaction after the pass's polls wrote their
    /// windows: at least one live member takes new sessions, and every such member is `running` with an idle
    /// window opened at least `timeout` before `now`.
    ///
    /// # Errors
    /// The database.
    pub async fn all_idle(
        &mut self,
        timeout: SignedDuration,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let timeout = i64::try_from(timeout.as_micros()).unwrap_or(i64::MAX);
        let cutoff = now.as_microsecond().saturating_sub(timeout);
        let idle = sqlx::query_scalar!(
            "SELECT count(*) > 0 AND bool_and(state = 'running' AND idle_since IS NOT NULL \
                 AND idle_since <= to_timestamp($4::bigint / 1000000.0)) AS \"idle!\" \
             FROM compute_members \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND accepts_new \
               AND state IN ('pending', 'queued', 'starting', 'running', 'draining')",
            k.org_id,
            k.workspace_id,
            k.compute_id,
            cutoff,
        )
        .fetch_one(&mut *self.tx)
        .await?;
        Ok(idle)
    }

    /// The idle timeout in effect now (the compute's own, or Auto's value within its bounds), read in this
    /// transaction. Auto writes its value under the claim row's lock, which this transaction holds, so no write of
    /// Auto's can land between this read and the commit. `None` when the compute has no idle timeout or its row is
    /// gone.
    ///
    /// # Errors
    /// Stored Auto columns that do not parse, or the database.
    pub async fn idle_timeout(&mut self) -> Result<Option<SignedDuration>, StoreError> {
        let k = self.claim.key;
        let Some(c) = sqlx::query!(
            "SELECT idle_timeout, mode, auto_bounds, pinned, auto_values \
             FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
            k.org_id,
            k.workspace_id,
            k.compute_id,
        )
        .fetch_optional(&mut *self.tx)
        .await?
        else {
            return Ok(None);
        };
        let auto = Auto::from_columns(&c.mode, &c.auto_bounds, &c.pinned, &c.auto_values)
            .map_err(|e| StoreError::Refused(format!("computes: {e}")))?;
        Ok(auto
            .idle_timeout(c.idle_timeout.and_then(|s| u32::try_from(s).ok()))
            .map(|s| SignedDuration::from_secs(i64::from(s))))
    }

    /// Records that an observation saw the live member alive and, by `idle`, its idle window (`idle_since`):
    /// only those columns. The generation and `updated_at` are kept (a draining member's `updated_at` is its
    /// drain's start), and the router reads nothing here. `false` when the row is not there or not live.
    ///
    /// # Errors
    /// The database.
    pub async fn seen(
        &mut self,
        member_id: Uuid,
        at: Timestamp,
        idle: IdleMark,
    ) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let (write, busy, session) = match idle {
            IdleMark::Keep => (false, false, None),
            IdleMark::Busy => (true, true, None),
            IdleMark::Idle { newest_session } => (true, false, newest_session),
        };
        // Idle: the window starts at the first idle poll (`at`) and moves to a session opened later than its start
        // (GREATEST ignores a null session).
        let done = sqlx::query!(
            "UPDATE compute_members SET last_seen_at = to_timestamp($4::bigint / 1000000.0), \
                 idle_since = CASE WHEN NOT $5 THEN idle_since WHEN $6 THEN NULL \
                     ELSE GREATEST(COALESCE(idle_since, to_timestamp($4::bigint / 1000000.0)), \
                                   to_timestamp($7::bigint / 1000000.0)) END \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
               AND state IN ('pending', 'queued', 'starting', 'running', 'draining')",
            k.org_id,
            k.workspace_id,
            member_id,
            at.as_microsecond(),
            write,
            busy,
            session.map(Timestamp::as_microsecond),
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Records that the live member's files hold the trust material of version `version`, and, when `token_at` is
    /// set, a token minted then (a trust renewal writes the token file too). Only these two columns, so the
    /// generation and `updated_at` are kept, as in [`Fenced::token_renewed`]. `false` when the row is not there or
    /// not live.
    ///
    /// # Errors
    /// The database.
    pub async fn trust_renewed(
        &mut self,
        member_id: Uuid,
        version: &str,
        token_at: Option<Timestamp>,
    ) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let done = sqlx::query!(
            "UPDATE compute_members SET trust_version = $4, \
                    token_minted_at = COALESCE(to_timestamp($5::bigint / 1000000.0), token_minted_at) \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
               AND state IN ('pending', 'queued', 'starting', 'running', 'draining')",
            k.org_id,
            k.workspace_id,
            member_id,
            version,
            token_at.map(Timestamp::as_microsecond),
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Records that the live member holds the group document of version `version`. Only this column, so the
    /// generation and `updated_at` are kept, as in [`Fenced::trust_renewed`]. `false` when the row is not there or not
    /// live.
    ///
    /// # Errors
    /// The database.
    pub async fn groups_applied(
        &mut self,
        member_id: Uuid,
        version: &str,
    ) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let done = sqlx::query(
            "UPDATE compute_members SET groups_version = $4 \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
               AND state IN ('pending', 'queued', 'starting', 'running', 'draining')",
        )
        .bind(k.org_id)
        .bind(k.workspace_id)
        .bind(member_id)
        .bind(version)
        .execute(&mut *self.tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Records the engine names of the catalogs the member's settings declare: written once, before its object is made,
    /// and kept for its life. A launch that is tried again may find the object of the first try, with the names of then;
    /// names kept from a try that made none only replace the member once more. Only this column, as in
    /// [`Fenced::groups_applied`].
    ///
    /// # Errors
    /// The database.
    pub async fn declares(
        &mut self,
        member_id: Uuid,
        catalogs: &[String],
    ) -> Result<(), StoreError> {
        let k = self.claim.key;
        sqlx::query(
            "UPDATE compute_members SET declared_catalogs = coalesce(declared_catalogs, $4) \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        )
        .bind(k.org_id)
        .bind(k.workspace_id)
        .bind(member_id)
        .bind(catalogs)
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// The catalogs the member was started with ([`Fenced::declares`]); `None` when they are not known or the row is
    /// not there.
    ///
    /// # Errors
    /// The database.
    pub async fn declared_catalogs(
        &mut self,
        member_id: Uuid,
    ) -> Result<Option<Vec<String>>, StoreError> {
        let k = self.claim.key;
        let row: Option<Option<Vec<String>>> = sqlx::query_scalar(
            "SELECT declared_catalogs FROM compute_members \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        )
        .bind(k.org_id)
        .bind(k.workspace_id)
        .bind(member_id)
        .fetch_optional(&mut *self.tx)
        .await?;
        Ok(row.flatten())
    }

    /// Asks the replacement of the compute's member (the cause `platform_replace`), when no start is asked or queued,
    /// no person's operation is in flight, and the compute still should run at `generation`, the snapshot's. `false`
    /// when one of these no longer holds: nothing is written.
    ///
    /// # Errors
    /// The database.
    pub async fn ask_replace(&mut self, generation: i64) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let done = sqlx::query(
            "UPDATE compute_claims SET start_cause = $5 \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 \
               AND start_cause IS NULL AND start_turn IS NULL AND operation_id IS NULL \
               AND EXISTS (SELECT 1 FROM computes c WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.id = $3 \
                           AND c.generation = $4 AND c.desired_state = 'running' AND c.deleted_at IS NULL)",
        )
        .bind(k.org_id)
        .bind(k.workspace_id)
        .bind(k.compute_id)
        .bind(generation)
        .bind(StartCause::PlatformReplace.as_str())
        .execute(&mut *self.tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Records that the live member's token file holds a token minted at `at`: only `token_minted_at`, so the
    /// generation and `updated_at` are kept, as in [`Fenced::seen`]. `false` when the row is not there or not live.
    ///
    /// # Errors
    /// The database.
    pub async fn token_renewed(
        &mut self,
        member_id: Uuid,
        at: Timestamp,
    ) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let done = sqlx::query!(
            "UPDATE compute_members SET token_minted_at = to_timestamp($4::bigint / 1000000.0) \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 \
               AND state IN ('pending', 'queued', 'starting', 'running', 'draining')",
            k.org_id,
            k.workspace_id,
            member_id,
            at.as_microsecond(),
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Records how far a draining member's stop went (`word`: [`STOP_SENT`] or [`KILL_REFUSED`] in
    /// `state_reason`), so a later pass does not send the graceful stop again (on `local` a second `SIGTERM` may
    /// read as "end now"). The generation is bumped and `updated_at`, the drain's start, kept. `false` when the row
    /// is not there or not draining.
    ///
    /// # Errors
    /// The database.
    pub async fn note_drain(&mut self, member_id: Uuid, word: &str) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let done = sqlx::query!(
            "UPDATE compute_members SET state_reason = $4, generation = generation + 1 \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND state = 'draining'",
            k.org_id,
            k.workspace_id,
            member_id,
            word,
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Opens the member's running interval. A member has at most one open interval (the database's index).
    ///
    /// # Errors
    /// The database.
    pub async fn open_interval(&mut self, i: &OpenInterval<'_>) -> Result<(), StoreError> {
        let k = self.claim.key;
        sqlx::query!(
            "INSERT INTO compute_intervals (org_id, workspace_id, id, compute_id, compute_name, member_id, size, \
                 started_at, billable, bill_reason, start_kind, start_path) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, to_timestamp($8::bigint / 1000000.0), $9, $10, $11, $12)",
            k.org_id,
            k.workspace_id,
            Uuid::now_v7(),
            k.compute_id,
            i.compute_name,
            i.member.id,
            i.member.size,
            i.started_at.as_microsecond(),
            i.billable,
            i.bill_reason,
            i.first.map(|f| f.start_kind),
            i.first.map(|f| f.start_path),
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Closes the member's open interval at the observed `stopped_at`. `false` when it had none open.
    ///
    /// # Errors
    /// The database (a stop before the interval's start is refused by its check).
    pub async fn close_interval(
        &mut self,
        member_id: Uuid,
        stopped_at: Timestamp,
        stop_reason: &str,
    ) -> Result<bool, StoreError> {
        let k = self.claim.key;
        // Never before the interval's own start: a member that ends right after a switch was last seen before the
        // interval the switch opened, and the row's check refuses an end before its start.
        let done = sqlx::query(
            "UPDATE compute_intervals SET stopped_at = greatest(started_at, to_timestamp($4::bigint / 1000000.0)), \
                 stop_reason = $5, updated_at = now() \
             WHERE org_id = $1 AND workspace_id = $2 AND member_id = $3 AND stopped_at IS NULL",
        )
        .bind(k.org_id)
        .bind(k.workspace_id)
        .bind(member_id)
        .bind(stopped_at.as_microsecond())
        .bind(stop_reason)
        .execute(&mut *self.tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Writes the engine version a member started beside the serving one is for, so an attempt that ends before it
    /// launches is still the attempt for that target and no other (the launch writes the version it runs).
    ///
    /// # Errors
    /// The database.
    pub async fn record_engine(
        &mut self,
        member_id: Uuid,
        version: &str,
    ) -> Result<(), StoreError> {
        let k = self.claim.key;
        sqlx::query(
            "UPDATE compute_members SET engine_version = $4 \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND engine_version IS NULL",
        )
        .bind(k.org_id)
        .bind(k.workspace_id)
        .bind(member_id)
        .bind(version)
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// The switch of a replace (spec 7.2 step 2), in this one transaction: `new` takes sessions and `old` stops
    /// taking them and drains, and the billing rows are cut at `at`. The new member's overlap row (`replace_overlap`,
    /// not billable) ends and a `normal` one opens; the old member's `normal` row ends and an overlap row opens for
    /// its drain, which the drain's end closes as any interval. The router's rows follow in the commit, so the swap
    /// is one table version per row. Nothing is written when either member is not as the decision saw it (`new` running
    /// and not taking sessions, `old` running and taking them): `false`.
    ///
    /// # Errors
    /// The database.
    pub async fn switch(&mut self, s: &Switch<'_>) -> Result<bool, StoreError> {
        let k = self.claim.key;
        let at = s.at.as_microsecond();
        let took = sqlx::query(
            "UPDATE compute_members SET accepts_new = true, generation = generation + 1, \
                 updated_at = to_timestamp($5::bigint / 1000000.0) \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND id = $4 \
               AND state = 'running' AND NOT accepts_new",
        )
        .bind(k.org_id)
        .bind(k.workspace_id)
        .bind(k.compute_id)
        .bind(s.new.id)
        .bind(at)
        .execute(&mut *self.tx)
        .await?;
        if took.rows_affected() != 1 {
            return Ok(false);
        }
        self.moved = true;
        let drained = sqlx::query(
            "UPDATE compute_members SET accepts_new = false, state = 'draining', state_reason = 'replaced', \
                 generation = generation + 1, updated_at = to_timestamp($5::bigint / 1000000.0) \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND id = $4 \
               AND state = 'running' AND accepts_new",
        )
        .bind(k.org_id)
        .bind(k.workspace_id)
        .bind(k.compute_id)
        .bind(s.old.id)
        .bind(at)
        .execute(&mut *self.tx)
        .await?;
        if drained.rows_affected() != 1 {
            // Not as the decision saw it: the caller rolls this transaction back by dropping the fence.
            return Err(StoreError::Refused(
                "computes: the member to replace is no longer serving".to_owned(),
            ));
        }
        self.close_interval(s.new.id, s.at, "Switched").await?;
        self.close_interval(s.old.id, s.at, "Replaced").await?;
        for (member, reason) in [(s.new, "normal"), (s.old, "replace_overlap")] {
            self.open_interval(&OpenInterval {
                member,
                compute_name: s.compute_name,
                started_at: s.at,
                billable: reason == "normal",
                bill_reason: reason,
                first: None,
            })
            .await?;
        }
        Ok(true)
    }

    /// Appends an event of the compute with the next `seq`; the actor is `platform`.
    ///
    /// # Errors
    /// The database.
    pub async fn event(
        &mut self,
        compute_name: &str,
        member_id: Option<Uuid>,
        reason: &str,
        message: &str,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let k = self.claim.key;
        sqlx::query!(
            "INSERT INTO compute_events (org_id, workspace_id, id, compute_id, compute_name, member_id, seq, reason, \
                 message, actor, at) \
             SELECT $1, $2, $3, $4, $5, $6, coalesce(max(seq), 0) + 1, $7, $8, 'platform', \
                    to_timestamp($9::bigint / 1000000.0) \
             FROM compute_events WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $4",
            k.org_id,
            k.workspace_id,
            Uuid::now_v7(),
            k.compute_id,
            compute_name,
            member_id,
            reason,
            message,
            at.as_microsecond(),
        )
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Stops the compute in intent (a missing certificate): `desired_state = stopped` with `reason`, and
    /// `start_refusal` as the caller's projection computed it. Bumps the generation. A replacement the platform asked
    /// itself goes with it: kept with its slot, it would be a stopped compute's asked start ([`Snapshot::waits`]).
    ///
    /// Written only while the row is still at `generation`, the one the snapshot read: `false` when a person (a
    /// `:start`, a lifted cause) changed it since, and then nothing is written and the pass is due again at once.
    ///
    /// # Errors
    /// The database (a refusal that is not the projection's word for the row is refused by its checks).
    pub async fn stop_compute(
        &mut self,
        generation: i64,
        reason: StopReason,
        refusal: Option<StartRefusal>,
    ) -> Result<bool, StoreError> {
        self.moved = true;
        let k = self.claim.key;
        let done = sqlx::query!(
            "UPDATE computes SET desired_state = 'stopped', stop_reason = $4, start_refusal = $5, \
                 generation = generation + 1, updated_at = now() \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND generation = $6",
            k.org_id,
            k.workspace_id,
            k.compute_id,
            reason.as_str(),
            refusal.map(StartRefusal::as_str),
            generation,
        )
        .execute(&mut *self.tx)
        .await?;
        let stopped = done.rows_affected() == 1;
        if stopped {
            self.clear_asked(StartCause::PlatformReplace).await?;
        }
        Ok(stopped)
    }

    /// Commits the writes and keeps the claim (the pass goes on: a backend call follows). The router's rows follow
    /// the writes in the same transaction ([`crate::router_table::publish`]).
    ///
    /// # Errors
    /// The database refused the commit.
    pub async fn commit(mut self) -> Result<(), StoreError> {
        if self.moved {
            router_table::publish(&mut self.tx, &self.claim.key).await?;
        }
        self.tx.commit().await
    }

    /// Ends the pass: frees the lease, makes the compute due again at `next_due`, and commits with the writes.
    /// A `due_at` a start path wrote during the pass (later than the one the claim saw) is kept when it is
    /// sooner, so its wake is not lost to the timer. The start path must so write `greatest(now(), due_at + 1
    /// microsecond)`: a plain `now()` from a database clock behind the claiming replica's could be no later than
    /// the claimed `due_at`, and its wake would wait for the timer (its cause is kept either way).
    ///
    /// The router's rows are compared on every finish, written or not: a pass so publishes a compute whose rows
    /// are not there yet (a new one, or one older than the table).
    ///
    /// # Errors
    /// The database.
    pub async fn finish(mut self, next_due: Timestamp) -> Result<(), StoreError> {
        let k = self.claim.key;
        sqlx::query!(
            "UPDATE compute_claims SET lease_owner = NULL, lease_until = NULL, \
                 due_at = CASE WHEN extract(epoch FROM due_at) * 1000000 > $5::bigint \
                     THEN least(due_at, to_timestamp($4::bigint / 1000000.0)) \
                     ELSE to_timestamp($4::bigint / 1000000.0) END \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
            k.org_id,
            k.workspace_id,
            k.compute_id,
            next_due.as_microsecond(),
            self.claim.due_at.as_microsecond(),
        )
        .execute(&mut *self.tx)
        .await?;
        // Last: the counter's row lock is one for the whole install.
        router_table::publish(&mut self.tx, &k).await?;
        self.tx.commit().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_causes_round_trip() {
        for c in StartCause::ALL {
            assert_eq!(c.as_str().parse::<StartCause>(), Ok(c));
        }
        assert!("Start".parse::<StartCause>().is_err());
    }

    #[test]
    fn endpoints_cross_as_an_object_or_null() {
        assert_eq!(endpoints_text(&ClientEndpoints::default()), None);
        let e = ClientEndpoints {
            spark_connect: Some("127.0.0.1:15002".to_owned()),
            flight_sql: None,
        };
        let text = endpoints_text(&e);
        assert_eq!(
            text.as_deref(),
            Some(r#"{"flight_sql":null,"spark_connect":"127.0.0.1:15002"}"#)
        );
        assert_eq!(endpoints(object(text, "x").ok().flatten()), e);
    }

    #[test]
    fn a_stored_object_must_be_an_object() {
        assert!(object(Some("[1]".to_owned()), "backend_ref").is_err());
        assert!(object(Some("not json".to_owned()), "backend_ref").is_err());
        assert_eq!(object(None, "backend_ref").ok(), Some(None));
    }

    #[test]
    fn lengths_are_positive() {
        assert!(micros(SignedDuration::ZERO, "lease").is_err());
        assert_eq!(micros(LEASE, "lease").ok(), Some(30_000_000));
    }
}
