// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What one reconcile pass does: a pure function from the compute's [`Snapshot`] and the time to the pass's
//! actions and when the compute is due again.
//!
//! - A compute that should run and has no live member that takes new sessions gets **a new member** (one member
//!   is one process lifetime): with the cause the start path asked, or, after a crash, a crash restart under the
//!   crash policy (up to 3 in 10 minutes, backoff 1 s, 10 s, 60 s; past it the compute is stopped with
//!   `CrashLoop`). A person's `:start` asks a cause, so it starts a member at once whatever failed before.
//! - **A start that timed out waiting for a user of `compute.local_users`** (`failed`, `local_users_exhausted`)
//!   is not a crash: it is left out of the crash count. One a caller waited on (`start`, `wake`, `statement`)
//!   is not retried; any other is started again with its own cause on the crash backoff, under its own bound
//!   ([`Policy::user_waits`] in 10 minutes), past which the compute is stopped with `CrashLoop` naming the
//!   range ([`Action::UserWaitLoop`]).
//! - **A member ended by its log writer's loss** (`failed`, `log_writer_lost`) is outside the crash count too:
//!   it is started again at once as a `crash_restart` with a new writer, under its own bound
//!   ([`Policy::writer_losses`] in 10 minutes, every loss in the window since the newest start not made by this
//!   policy, so a person's `:start` begins the count again), past which the compute is stopped with `CrashLoop`
//!   naming the writer ([`Action::WriterLossLoop`]).
//! - **A resize is stop, then start** (the replace waits for the router): a live member whose `size` is not the
//!   compute's is stopped (drained when it runs) and takes no new sessions, and no member is inserted while one of
//!   another size is live or a resize is asked and any member is live (a `local` member's ports are free only once
//!   it ended). The new member then gets the asked cause, `resize`. The drain follows from the size, not from the
//!   asked cause: [`crate::start`] keeps a pending `resize` over a later start's cause.
//! - A `pending` member is launched (the backend's `create` is idempotent on the member id) until the start
//!   timeout from its row's creation (a `create` that keeps answering `Invalid` is not retried for ever), a
//!   `starting` member past the start timeout from its start is timed out, every other live member is observed.
//! - **An asked cause ends with the pass that finds it**: it becomes the cause of the member that pass inserts, or,
//!   when a live member already takes new sessions (a crash restart the pass before inserted while the person's
//!   `:start` was being written) or the compute should not run, it is cleared. A start asked during a pass is so
//!   counted on the member that pass inserted, billed by that member's own cause.
//! - A compute that should not run (stopped in intent or deleted) stops each live member: one that does not serve
//!   yet at once, a running one by a drain with the grace period.
//! - **A final member's object is removed** (its `backend_ref` is still set): the backend's `delete`, retried on
//!   every pass until it succeeds or [`DELETE_BOUND`] after the member ended (every second for
//!   [`REMOVE_PROMPTLY`], then on the loop's timer), when the pass gives up on it (`orphaned`, an event) and
//!   leaves the object to the orphan sweep ([`crate::orphans`]). A `local` tree deeper than its delete walks, or
//!   one a process outside the member's group keeps writing, never deletes: that one is the administrator's.

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::admission::Admission;
use crate::claims::{KILL_REFUSED, MemberRow, STOP_SENT, Snapshot, StartCause, TIMER};
use crate::compute_state::DesiredState;
use crate::member::MemberState;
use crate::operations::{OperationEnd, OperationKind, PendingOperation};
use crate::replace::Step;
use crate::upgrade;

mod failures;
use failures::{backoff, crash_chain, user_waits, writer_losses};

/// How soon a compute with a member in motion (pending, starting, draining) is due again.
pub const IN_MOTION: SignedDuration = SignedDuration::from_secs(1);

/// How long after a member ended the pass retries its object's delete before it gives up on it.
pub const DELETE_BOUND: SignedDuration = SignedDuration::from_hours(1);

/// How long after a member ended its object's removal keeps the compute in motion (due every [`IN_MOTION`]); a
/// delete still failing after that is retried on the loop's timer, not every second for the whole bound.
pub const REMOVE_PROMPTLY: SignedDuration = SignedDuration::from_mins(1);

/// How long after its drain grace a member whose kill the backend keeps refusing (`KILL_REFUSED`) still holds a
/// restart's or resize's start slot. Past it the compute gives the slot back to the start queue, so an old member
/// that never drains cannot hold one forever; its replacement queues again once the member has ended.
pub const REFUSED_SLOT_BOUND: SignedDuration = SignedDuration::from_mins(5);

/// How old a member's compute-internal token is when the pass renews it.
pub const TOKEN_RENEW_AFTER: SignedDuration = SignedDuration::from_mins(5);

/// The manager's timing rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// A member not ready this long after its start fails with `start_timeout`.
    pub start_timeout: SignedDuration,
    /// A start that took the backend longer than this is slow, which lowers the install's limit on starts at once
    /// when another compute's was slow too ([`crate::start_queue::sample`]).
    pub start_target: SignedDuration,
    /// Crash restarts allowed in the window before the compute is stopped with `CrashLoop`.
    pub crash_restarts: usize,
    /// The wait before each crash restart, by how many came before it (10 s, 60 s).
    pub crash_backoff: [SignedDuration; 3],
    /// The drain's grace period (default 5 minutes and 15 s; one value per loop until the compute's own grace is
    /// read).
    pub drain_grace: SignedDuration,
    /// Timed-out waits for a user of `compute.local_users` allowed in the window before the compute is stopped
    /// with `CrashLoop` (apart from the crash restarts).
    pub user_waits: usize,
    /// Members ended by their log writer's loss allowed in the window before the compute is stopped with
    /// `CrashLoop` (apart from the crash restarts).
    pub writer_losses: usize,
    /// The serving loop's wait when no notification wakes it; the guarantee behind the notifications, which
    /// are only hints. A test lengthens it so that only a notification can wake the loop. Due times and the
    /// lease renewal stay on [`TIMER`], so a longer `timer` only delays the waking; it must be positive (zero
    /// makes the loop spin on `Idle`; the wait takes its absolute value).
    pub timer: SignedDuration,
    /// Whether the install runs the router: a resize or an engine change then starts the new member beside the
    /// serving one and switches ([`crate::replace`]); off, the old member stops first (stop, then start).
    pub router_on: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            start_timeout: SignedDuration::from_secs(120),
            start_target: Admission::default().start_target(),
            crash_restarts: 3,
            crash_backoff: [
                SignedDuration::from_secs(1),
                SignedDuration::from_secs(10),
                SignedDuration::from_secs(60),
            ],
            drain_grace: SignedDuration::from_secs(
                crate::backend::DRAIN_GRACE.as_secs().cast_signed(),
            ),
            user_waits: 3,
            writer_losses: 3,
            timer: TIMER,
            router_on: false,
        }
    }
}

/// One thing a pass does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Insert a new `pending` member (its own fenced transaction, before any backend call).
    Insert {
        /// Its `start_cause`.
        cause: StartCause,
    },
    /// Take the start slot of the member that will replace a running one (a resize, a `:restart`), before the old
    /// one's drain: a compute that serves is never stopped to wait in the queue of starts. The old member's
    /// `Stop` comes with the pass after the one that got the slot ([`Snapshot::holds_slot`]); until then it serves.
    TakeSlot {
        /// The cause the waiting entry is kept with.
        cause: StartCause,
    },
    /// Start a member beside the serving one of another size or engine version, which takes no new sessions until the
    /// switch ([`crate::replace::Step::StartBeside`]): its slot, then its row; the old member serves throughout.
    StartBeside,
    /// The platform's test of the running member started beside, and on a pass the switch to it
    /// ([`crate::replace::Step::Test`]); on a failure the member stops and the old one serves on.
    Test {
        /// The member started beside.
        new: Uuid,
        /// The member that serves until the switch.
        old: Uuid,
    },
    /// The member started beside ended while the old one drains: the old one serves again
    /// ([`crate::replace::Step::ResumeOld`]).
    ResumeOld(Uuid),
    /// Create and start the pending member's object.
    Launch(Uuid),
    /// Observe a live member: ready, crashed, ended.
    Observe(Uuid),
    /// Replace the member's token file with a fresh token: beside the `Observe` of a member whose token is
    /// [`TOKEN_RENEW_AFTER`] old, or has no mint time yet (its first pass after the start).
    RenewToken(Uuid),
    /// Compare the member's [`MemberRow::trust_version`] with the current material's and, on a difference, write the
    /// current material and send the engine its reload: beside the `Observe` of every `running` or `draining` member
    /// with an object. A `starting` one holds what its `create` wrote and is checked once it runs (on `local` the
    /// reload is a `SIGHUP`, which ends a process with no handler yet). Planned after [`Action::RenewToken`]: a
    /// renewal of both writes the token file twice, once in months.
    RenewTrust(Uuid),
    /// Write the compute's resource-group document to the member when it does not hold it (T8 RT2-c): beside the
    /// `Observe` of every `running` member with an object, after [`Action::RenewTrust`]. The pass compares the
    /// document's version with [`MemberRow::groups_version`] first, so a member that holds it costs no call.
    ApplyGroups(Uuid),
    /// Ask a successor for the member when it lacks a catalog of its workspace and runs nothing: beside the `Observe`
    /// of the compute's one live member while it is `running` with an object and takes new sessions, and while no start,
    /// operation or replace is under way. The pass compares the names with those the member was started with, so a member
    /// that has them all costs two reads and no call. The next pass finds the cause `platform_replace` and treats it as a
    /// `:restart`.
    TakeCatalogs(Uuid),
    /// The member did not become ready within the start timeout: `StartTimedOut`, and its object is stopped.
    TimeOut(Uuid),
    /// Stop a member. `drain` for a running one (`draining`, then the backend's graceful stop with the grace period,
    /// which is the engine's drain: `SIGTERM` on `local`);
    /// one that serves nothing yet stops at once.
    Stop {
        /// The member.
        member: Uuid,
        /// Drain first.
        drain: bool,
    },
    /// The crash policy's limit: stop the compute with `CrashLoop` (no new member).
    CrashLoop,
    /// The bound of timed-out waits for a user of `compute.local_users` ([`Policy::user_waits`]): stop the
    /// compute with `CrashLoop`, the event naming the range and the user still being freed.
    UserWaitLoop,
    /// The bound of members ended by their log writer's loss ([`Policy::writer_losses`]): stop the compute with
    /// `CrashLoop`, the event naming the writer as the cause.
    WriterLossLoop,
    /// Every member that takes new sessions has been idle for the compute's `idle_timeout`: stop the compute with
    /// `IdleStop` (wakeable); the next pass drains its members. A member idle while another one that takes new
    /// sessions is not gets its own drain instead (`Stop`; idle stop is per member, AC7).
    IdleStop,
    /// Delete a final member's object (the backend's `stop` with no grace, then `delete`) and forget its
    /// reference.
    Remove(Uuid),
    /// The member's object did not delete within [`DELETE_BOUND`]: forget its reference with an event, and leave
    /// the object to the orphan sweep. Its user of `compute.local_users` is held back.
    Orphan(Uuid),
    /// Free the user of `compute.local_users` of a final member that holds one and has no object reference (a
    /// start that failed after the user was given, or a free a crash interrupted), once the backend removed what
    /// the member id left (`ComputeBackend::delete_member`); held back past [`DELETE_BOUND`]. [`Action::Remove`]
    /// frees it with the object's delete otherwise.
    FreeUser(Uuid),
    /// Clear the asked cause the snapshot read ([`crate::claims::Fenced::clear_asked`]): a live member already
    /// takes new sessions, or the compute should not run. A cause no pass clears would start a later member (a
    /// crash restart days after) as a person's start, with no backoff and billed as one.
    ///
    /// **The executor runs it in the fenced transaction that read the snapshot**: the claim row is held there, so
    /// no start path writes between the read and the clear. Its guard compares the cause's word only, so in a later
    /// transaction it would also clear a second `:start` asked with the same word since the read.
    ///
    /// The cause ends with a member that takes new sessions, not one already serving: when that member dies in the
    /// same pass (a `TimeOut` beside the clear, or its `Observe`), the start is counted on it and what follows is
    /// a crash restart under the backoff, or `CrashLoop` at the limit (pinned by
    /// `a_start_asked_beside_a_timed_out_member_is_counted_on_it`).
    ClearAsked(StartCause),
    /// End the person's operation the claim row names ([`crate::operations::end`], the workspace's own
    /// transaction, after the snapshot's): planned last, from the snapshot, and only while no start is asked.
    EndOperation {
        /// The operation.
        operation: Uuid,
        /// How it ends.
        end: OperationEnd,
    },
}

/// A pass's actions, in order, and when the compute is due again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// What to do.
    pub actions: Vec<Action>,
    /// When the next pass runs (the loop's timer at most).
    pub next_due: Timestamp,
    /// When it runs instead if the plan's [`Action::Insert`] or [`Action::TakeSlot`] waits for a start slot: what the
    /// other actions ask for.
    /// The pass that frees the slot makes the compute due.
    pub queued_due: Timestamp,
    /// Whether a start is planned or comes after the drain of the member it replaces: the compute keeps its entry in
    /// the queue of starts, its slot with it.
    pub keeps_slot: bool,
}

fn after(at: Timestamp, by: SignedDuration) -> Timestamp {
    at.checked_add(by).unwrap_or(Timestamp::MAX)
}

/// The pass's plan for `s` at `now`.
#[must_use]
pub fn plan(s: &Snapshot, now: Timestamp, policy: &Policy) -> Plan {
    let live: Vec<&MemberRow> = s.members.iter().filter(|m| m.state.is_live()).collect();
    let mut actions = Vec::new();
    let mut next_due = after(now, TIMER);
    let in_motion = after(now, IN_MOTION);
    let run = !s.compute.deleted && s.compute.desired == DesiredState::Running;
    // : a member of another size than the compute's is the old member of a resize. While a `:restart` (or the
    // platform's own replacement) is asked every live member is an old one (its new member takes the cause when it is inserted).
    let restarting = matches!(
        s.asked,
        Some(StartCause::Restart | StartCause::PlatformReplace)
    );
    // Router on: a serving member of another size or engine is replaced beside, so it is not "resized out" (it serves
    // until the switch, and drains after it).
    let replace = upgrade::verdict(s, policy.router_on, run && !restarting);
    let replacing = replace.replacing();
    let resized_out = |m: &MemberRow| (m.size != s.compute.size && !replacing) || restarting;
    let takes_new = |m: &MemberRow| m.accepts_new && !resized_out(m);

    // : a member that takes new sessions whose idle window is older than the compute's timeout. None while a
    // start is asked: the pass that clears it comes first.
    let idle_due = |m: &MemberRow| -> Option<Timestamp> {
        let timeout = s.compute.idle_timeout?;
        if !run || s.asked.is_some() || m.state != MemberState::Running || !takes_new(m) {
            return None;
        }
        m.idle_since.map(|since| after(since, timeout))
    };
    let serving_count = live.iter().filter(|m| takes_new(m)).count();
    let idle_count = live
        .iter()
        .filter(|m| idle_due(m).is_some_and(|at| at <= now))
        .count();
    let all_idle = serving_count > 0 && idle_count == serving_count;
    // A running member whose replacement has no start slot yet serves on. Beside a member that takes new sessions it
    // needs no other, so it drains at once.
    let no_slot = run && serving_count == 0 && !s.holds_slot();
    let keeps_serving =
        |m: &MemberRow| no_slot && m.state == MemberState::Running && resized_out(m);

    for m in &live {
        let due = idle_due(m);
        if let Some(at) = due
            && at > now
        {
            next_due = next_due.min(at);
        }
        let idle_now = due.is_some_and(|at| at <= now);
        // An idle member beside a busy one drains alone (reachable only with two members that take new sessions,
        // so after P5): its `Stop` replaces its `Observe`, so it drains on the last pass's poll (up to one timer
        // old), and its interval closes as `stopped` with no event naming idleness. P5 decides both before using it
        // (Fable 7f9a3e3 nit).
        let action = match (run, m.state) {
            (true, MemberState::Running) if keeps_serving(m) => Action::Observe(m.id),
            (true, MemberState::Running) if resized_out(m) => Action::Stop {
                member: m.id,
                drain: true,
            },
            (true, MemberState::Pending | MemberState::Queued | MemberState::Starting)
                if resized_out(m) =>
            {
                Action::Stop {
                    member: m.id,
                    drain: false,
                }
            }
            (true, MemberState::Running) if idle_now && !all_idle => Action::Stop {
                member: m.id,
                drain: true,
            },
            (false, MemberState::Pending | MemberState::Queued | MemberState::Starting) => {
                Action::Stop {
                    member: m.id,
                    drain: false,
                }
            }
            (false, MemberState::Running) => Action::Stop {
                member: m.id,
                drain: true,
            },
            (true, MemberState::Pending) if after(m.created_at, policy.start_timeout) <= now => {
                Action::TimeOut(m.id)
            }
            (true, MemberState::Pending) => Action::Launch(m.id),
            (true, MemberState::Starting)
                if m.started_at
                    .is_some_and(|at| after(at, policy.start_timeout) <= now) =>
            {
                Action::TimeOut(m.id)
            }
            _ => Action::Observe(m.id),
        };
        let signalled = matches!(m.state_reason.as_deref(), Some(STOP_SENT | KILL_REFUSED));
        if m.state == MemberState::Draining && signalled {
            // The graceful stop is delivered: nothing to do until the grace's end, and the end of the drain is
            // seen on the timer (the interval closes at the backend's `finished_at`).
            let end = after(m.updated_at, policy.drain_grace);
            if end > now {
                next_due = next_due.min(end);
            }
        } else if m.state != MemberState::Running {
            next_due = next_due.min(in_motion);
        }
        actions.push(action);
        if matches!(action, Action::Observe(_))
            && m.backend_ref.is_some()
            && m.token_minted_at
                .is_none_or(|at| after(at, TOKEN_RENEW_AFTER) <= now)
        {
            actions.push(Action::RenewToken(m.id));
        }
        if matches!(action, Action::Observe(_))
            && m.backend_ref.is_some()
            && matches!(m.state, MemberState::Running | MemberState::Draining)
        {
            actions.push(Action::RenewTrust(m.id));
            if m.state == MemberState::Running {
                actions.push(Action::ApplyGroups(m.id));
                let settled = !all_idle
                    && s.asked.is_none()
                    && s.operation.is_none()
                    && s.start_turn.is_none()
                    && !replacing;
                if run && settled && live.len() == 1 && takes_new(m) {
                    actions.push(Action::TakeCatalogs(m.id));
                }
            }
        }
    }

    for m in s
        .members
        .iter()
        .filter(|m| m.state.is_final() && m.backend_ref.is_some())
    {
        actions.push(if after(m.updated_at, DELETE_BOUND) <= now {
            Action::Orphan(m.id)
        } else {
            if after(m.updated_at, REMOVE_PROMPTLY) > now {
                next_due = next_due.min(in_motion);
            }
            Action::Remove(m.id)
        });
    }
    for m in s
        .members
        .iter()
        .filter(|m| m.state.is_final() && m.backend_ref.is_none() && m.frees_user())
    {
        actions.push(Action::FreeUser(m.id));
    }

    match (replace.step, replace.old) {
        (Step::StartBeside, _) => actions.push(Action::StartBeside),
        (Step::Test { member }, Some(old)) => {
            actions.push(Action::Test { new: member, old });
            next_due = next_due.min(in_motion);
        }
        (Step::ResumeOld { old }, _) => {
            // A member whose graceful stop is delivered cannot serve again (the claim refuses it): its drain goes on.
            let signalled = s.members.iter().any(|m| {
                m.id == old && matches!(m.state_reason.as_deref(), Some(STOP_SENT | KILL_REFUSED))
            });
            if !signalled {
                // It serves again in this pass: no observation of its pre-resume drain may stop it after that.
                actions.retain(|a| {
                    !matches!(a, Action::Observe(id) | Action::RenewToken(id) | Action::RenewTrust(id) if *id == old)
                });
                actions.push(Action::ResumeOld(old));
                next_due = next_due.min(in_motion);
            }
        }
        (Step::Abandon { member }, _) => {
            actions.retain(|a| {
                !matches!(a, Action::Launch(id) | Action::Observe(id) | Action::RenewToken(id) | Action::RenewTrust(id) | Action::ApplyGroups(id) | Action::TakeCatalogs(id) | Action::TimeOut(id) if *id == member)
            });
            actions.push(Action::Stop {
                member,
                drain: false,
            });
            next_due = next_due.min(in_motion);
        }
        (Step::AwaitStart | Step::AwaitDrain, _) => next_due = next_due.min(in_motion),
        _ => {}
    }

    let serving = serving_count > 0;
    let mut ended = None;
    // A resize (and a restart) starts its member only once the old one ended (stop, then start).
    let resizing = !live.is_empty()
        && ((s.asked == Some(StartCause::Resize) && !replacing)
            || live.iter().any(|m| resized_out(m)));
    let mut queued_due = next_due;
    if let Some(op) = s.operation {
        if s.waits()
            && let Some(at) = op.deadline
        {
            queued_due = queued_due.min(at.max(now));
        }
        // The person's operation ends on the pass that sees its end, so a pass soon after.
        next_due = next_due.min(in_motion);
        // A replace of this size was tried and failed: the old member serves on at its own size.
        let held = matches!(replace.step, Step::Hold(_))
            .then(|| {
                s.members
                    .iter()
                    .rev()
                    .find(|m| m.start_cause == StartCause::Upgrade && m.size == s.compute.size)
            })
            .flatten()
            .map(|m| m.id);
        if let Some(end) = operation_end(s, op, now, run, &live, takes_new, held) {
            ended = Some(Action::EndOperation {
                operation: op.id,
                end,
            });
        }
    }
    // The end goes ahead of the pass's own stops (`IdleStop` and the three loops raise the compute's generation,
    // which the end's fence compares with the snapshot's) and needs no member step before it: `Insert` and
    // `ClearAsked` leave the generation as it is (Fable b3a6c1fb3, finding 1).
    actions.extend(ended);
    if all_idle {
        actions.push(Action::IdleStop);
    }
    let waits = s.waits();
    if let Some(cause) = s.asked
        && (if run { serving } else { !waits })
    {
        actions.push(Action::ClearAsked(cause));
    }
    // The start of a stopped compute: the pass inserts its member once the queue of starts admits it.
    if let Some(cause) = s.asked
        && waits
        && !resizing
    {
        actions.push(Action::Insert { cause });
    }
    if live.iter().any(|m| keeps_serving(m)) {
        actions.push(Action::TakeSlot {
            cause: s.asked.unwrap_or(StartCause::Start),
        });
    }
    let queued = s.start_turn.and(s.queued_cause);
    if run
        && !serving
        && !resizing
        && s.asked.is_none()
        && let Some(cause) = queued
    {
        // Decided by the pass that queued it, from members that may be too old to be read now.
        actions.push(Action::Insert { cause });
    } else if run && !serving && !resizing {
        match (
            s.asked,
            user_waits(&s.members, now),
            writer_losses(&s.members, now),
            crash_chain(&s.members, now),
        ) {
            (Some(cause), _, _, _) => actions.push(Action::Insert { cause }),
            // row 8: the caller got the error; its next start asks again.
            (None, Some((cause, _, _)), _, _) if cause.caller_waits() => {}
            (None, Some((_, waits, _)), _, _) if waits >= policy.user_waits => {
                actions.push(Action::UserWaitLoop);
            }
            (None, Some((cause, waits, ended)), _, _) => {
                let due = after(ended, backoff(policy, waits.saturating_sub(1)));
                if due <= now {
                    actions.push(Action::Insert { cause });
                } else {
                    next_due = next_due.min(due);
                }
            }
            // : a writer's loss is started again at once with a new writer (no backoff), a `crash_restart`,
            // under its own bound.
            (None, None, Some(losses), _) if losses >= policy.writer_losses => {
                actions.push(Action::WriterLossLoop);
            }
            (None, None, Some(_), _) => actions.push(Action::Insert {
                cause: StartCause::CrashRestart,
            }),
            (None, None, None, None) => actions.push(Action::Insert {
                cause: StartCause::Start,
            }),
            (None, None, None, Some((restarts, _))) if restarts >= policy.crash_restarts => {
                actions.push(Action::CrashLoop);
            }
            (None, None, None, Some((restarts, ended))) => {
                let due = after(ended, backoff(policy, restarts));
                if due <= now {
                    actions.push(Action::Insert {
                        cause: StartCause::CrashRestart,
                    });
                } else {
                    next_due = next_due.min(due);
                }
            }
        }
    }
    if actions.iter().any(|a| {
        matches!(
            a,
            Action::Insert { .. } | Action::Launch(_) | Action::Stop { .. } | Action::IdleStop
        )
    }) {
        next_due = next_due.min(in_motion);
    }
    if actions
        .iter()
        .any(|a| matches!(a, Action::Launch(_) | Action::Stop { .. }))
    {
        queued_due = queued_due.min(in_motion);
    }
    // A member whose kill is refused for good holds the start slot only for a bound past its grace.
    let refused_until = |m: &MemberRow| {
        (m.state == MemberState::Draining && m.state_reason.as_deref() == Some(KILL_REFUSED))
            .then(|| after(after(m.updated_at, policy.drain_grace), REFUSED_SLOT_BOUND))
    };
    let stuck = live
        .iter()
        .all(|m| refused_until(m).is_some_and(|until| until <= now));
    if run && resizing && !serving && !stuck {
        for until in live.iter().filter_map(|m| refused_until(m)) {
            if until > now {
                next_due = next_due.min(until);
            }
        }
    }
    let keeps_slot = (run && resizing && !serving && !stuck)
        || actions
            .iter()
            .any(|a| matches!(a, Action::Insert { .. } | Action::StartBeside));
    Plan {
        actions,
        next_due,
        queued_due,
        keeps_slot,
    }
}

/// How the person's operation of `kind` ends on this snapshot, if it ends now (see [`crate::operations`]). A start,
/// resize or restart waits while its cause is asked: the pass that takes it inserts the member (or clears it when one
/// already serves); then a running member that takes new sessions ends it `succeeded`, and no live member with
/// the newest one `failed` ends it `failed` (the first failure: a crash restart after it is the loop's, not the
/// person's). A stop ends `succeeded` once no member is live.
fn operation_end(
    s: &Snapshot,
    op: PendingOperation,
    now: Timestamp,
    run: bool,
    live: &[&MemberRow],
    takes_new: impl Fn(&MemberRow) -> bool,
    held: Option<Uuid>,
) -> Option<OperationEnd> {
    let Some(kind) = op.kind else {
        return Some(OperationEnd::Cancelled);
    };
    match kind {
        OperationKind::Stop if run => Some(OperationEnd::Cancelled),
        OperationKind::Stop => live.is_empty().then_some(OperationEnd::Succeeded),
        // It waits for a start slot, until its own deadline: the entry may stay longer for a wake.
        OperationKind::Start if s.waits() => op
            .deadline
            .is_some_and(|at| at <= now)
            .then_some(OperationEnd::QueueTimeout),
        OperationKind::Start | OperationKind::Restart if !run => Some(OperationEnd::Cancelled),
        // A stopped compute has its new size already: its next start takes it.
        OperationKind::Resize if !run => Some(OperationEnd::Succeeded),
        OperationKind::Resize if held.is_some() => {
            held.map(|member| OperationEnd::Failed { member })
        }
        _ if s.asked.is_some() => None,
        // Under a replace the old member still takes new sessions, so a resize waits for one of its size.
        _ if live.iter().any(|m| {
            m.state == MemberState::Running
                && takes_new(m)
                && (kind != OperationKind::Resize || m.size == s.compute.size)
        }) =>
        {
            Some(OperationEnd::Succeeded)
        }
        _ if live.is_empty() => s
            .members
            .last()
            .filter(|m| m.state == MemberState::Failed)
            .map(|m| OperationEnd::Failed { member: m.id }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::ClientEndpoints;
    use crate::claims::{ComputeRow, RECENT};
    use crate::member::StateReason;
    use crate::settings::Profile;

    mod catalogs;

    fn at(s: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + s).unwrap_or(Timestamp::UNIX_EPOCH)
    }

    fn compute(desired: DesiredState) -> ComputeRow {
        ComputeRow {
            owner_principal: Uuid::from_u128(9),
            name: "etl".to_owned(),
            kind: "shared".to_owned(),
            profile: Profile::Sql,
            size: "small".to_owned(),
            backend: "local".to_owned(),
            spark_version: "4.1".to_owned(),
            engine_setting: "stable".to_owned(),
            idle_timeout: None,
            desired,
            stop_reason: None,
            deleted: false,
            has_workload: false,
            generation: 1,
        }
    }

    fn member(n: u128, state: MemberState, cause: StartCause, ended: i64) -> MemberRow {
        MemberRow {
            id: Uuid::from_u128(n),
            size: "small".to_owned(),
            state,
            state_reason: None,
            start_cause: cause,
            accepts_new: true,
            address: None,
            engine_version: None,
            backend_ref: None,
            act_as_path: crate::customer_code::ActAsPath::MemberToken,
            client_endpoints: ClientEndpoints::default(),
            started_at: Some(at(0)),
            ready_at: None,
            last_seen_at: None,
            idle_since: None,
            token_minted_at: None,
            trust_version: None,
            groups_version: None,
            local_uid: None,
            local_uid_freed_at: None,
            local_uid_held_back: false,
            admin_trust: None,
            created_at: at(0),
            updated_at: at(ended),
        }
    }

    fn snap(desired: DesiredState, members: Vec<MemberRow>, asked: Option<StartCause>) -> Snapshot {
        Snapshot {
            compute: compute(desired),
            members,
            asked,
            wanted_engine: None,
            wanted_trust: None,
            operation: None,
            start_turn: None,
            queued_cause: None,
        }
    }

    const RUN: DesiredState = DesiredState::Running;
    const STOP: DesiredState = DesiredState::Stopped;

    #[test]
    fn a_start_inserts_a_member_with_the_asked_cause() {
        let p = plan(
            &snap(RUN, vec![], Some(StartCause::Statement)),
            at(0),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [Action::Insert {
                cause: StartCause::Statement
            }]
        );
        assert_eq!(p.next_due, at(1));
    }

    #[test]
    fn an_observed_member_with_an_object_renews_a_token_five_minutes_old() {
        let id = Uuid::from_u128(1);
        let mut m = member(1, MemberState::Running, StartCause::Start, 0);
        m.backend_ref = Some(crate::backend::BackendRef::from_object(
            serde_json::Map::new(),
        ));
        let planned = |m: &MemberRow, now: i64| {
            let p = plan(
                &snap(RUN, vec![m.clone()], None),
                at(now),
                &Policy::default(),
            );
            assert_eq!(p.next_due, at(now + 10));
            p.actions
        };
        let both = [
            Action::Observe(id),
            Action::RenewToken(id),
            Action::RenewTrust(id),
            Action::ApplyGroups(id),
            Action::TakeCatalogs(id),
        ];
        // No mint time yet: the first pass after the start.
        assert_eq!(planned(&m, 1), both);
        m.token_minted_at = Some(at(1));
        assert_eq!(
            planned(&m, 300),
            [
                Action::Observe(id),
                Action::RenewTrust(id),
                Action::ApplyGroups(id),
                Action::TakeCatalogs(id)
            ]
        );
        assert_eq!(planned(&m, 301), both);
        // A draining member's queries still use the token; one about to be stopped, or with no object, does not.
        let draining = MemberRow {
            state: MemberState::Draining,
            state_reason: Some(STOP_SENT.to_owned()),
            updated_at: at(290),
            ..m.clone()
        };
        let p = plan(
            &snap(STOP, vec![draining], None),
            at(301),
            &Policy::default(),
        );
        // A draining member keeps its groups: no query of it waits for a new one.
        assert_eq!(
            p.actions,
            [
                Action::Observe(id),
                Action::RenewToken(id),
                Action::RenewTrust(id)
            ]
        );
        // A starting member renews its token but keeps the material its create wrote until it runs.
        let starting = MemberRow {
            state: MemberState::Starting,
            started_at: Some(at(290)),
            ..m.clone()
        };
        let p = plan(
            &snap(RUN, vec![starting.clone()], None),
            at(301),
            &Policy::default(),
        );
        assert_eq!(p.actions, [Action::Observe(id), Action::RenewToken(id)]);
        let p = plan(
            &snap(STOP, vec![starting], None),
            at(301),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [Action::Stop {
                member: id,
                drain: false
            }]
        );
        m.backend_ref = None;
        assert_eq!(planned(&m, 301), [Action::Observe(id)]);
    }

    #[test]
    fn a_stopped_compute_with_nothing_live_does_nothing_until_the_timer() {
        let ended = member(1, MemberState::Stopped, StartCause::Start, 0);
        let p = plan(&snap(STOP, vec![ended], None), at(5), &Policy::default());
        assert!(p.actions.is_empty());
        assert_eq!(p.next_due, at(15));
    }

    #[test]
    fn an_asked_cause_a_live_member_already_serves_is_cleared_not_inserted() {
        let restart = member(1, MemberState::Starting, StartCause::CrashRestart, 0);
        let p = plan(
            &snap(RUN, vec![restart], Some(StartCause::Start)),
            at(1),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [
                Action::Observe(Uuid::from_u128(1)),
                Action::ClearAsked(StartCause::Start)
            ]
        );
        // A compute stopped since the cause was asked: cleared too.
        let p = plan(
            &snap(STOP, vec![], Some(StartCause::Start)),
            at(1),
            &Policy::default(),
        );
        assert_eq!(p.actions, [Action::ClearAsked(StartCause::Start)]);
    }

    #[test]
    fn live_members_are_launched_observed_and_timed_out() {
        let pending = member(1, MemberState::Pending, StartCause::Start, 0);
        let p = plan(
            &snap(RUN, vec![pending.clone()], None),
            at(119),
            &Policy::default(),
        );
        assert_eq!(p.actions, [Action::Launch(Uuid::from_u128(1))]);
        // A `create` that never succeeds is not launched for ever: timed out from the row's creation.
        let p = plan(&snap(RUN, vec![pending], None), at(120), &Policy::default());
        assert_eq!(p.actions, [Action::TimeOut(Uuid::from_u128(1))]);

        let starting = member(2, MemberState::Starting, StartCause::Start, 0);
        let p = plan(
            &snap(RUN, vec![starting.clone()], None),
            at(119),
            &Policy::default(),
        );
        assert_eq!(
            (p.actions.as_slice(), p.next_due),
            ([Action::Observe(Uuid::from_u128(2))].as_slice(), at(120))
        );
        let p = plan(
            &snap(RUN, vec![starting], None),
            at(120),
            &Policy::default(),
        );
        assert_eq!(p.actions, [Action::TimeOut(Uuid::from_u128(2))]);

        let running = member(3, MemberState::Running, StartCause::Start, 0);
        let p = plan(&snap(RUN, vec![running], None), at(0), &Policy::default());
        assert_eq!(
            (p.actions.as_slice(), p.next_due),
            ([Action::Observe(Uuid::from_u128(3))].as_slice(), at(10))
        );
    }

    #[test]
    fn a_stop_drains_a_running_member_and_ends_the_rest_at_once() {
        let members = vec![
            member(1, MemberState::Running, StartCause::Start, 0),
            member(2, MemberState::Starting, StartCause::Resize, 0),
            member(3, MemberState::Draining, StartCause::Start, 0),
        ];
        let mut s = snap(RUN, members, None);
        s.compute.deleted = true;
        let p = plan(&s, at(0), &Policy::default());
        assert_eq!(
            p.actions,
            [
                Action::Stop {
                    member: Uuid::from_u128(1),
                    drain: true
                },
                Action::Stop {
                    member: Uuid::from_u128(2),
                    drain: false
                },
                Action::Observe(Uuid::from_u128(3)),
            ],
            "a deleted compute stops whatever its desired state says"
        );
    }

    #[test]
    fn a_replacement_alone_does_not_count_as_serving() {
        let mut replacement = member(1, MemberState::Starting, StartCause::Resize, 0);
        replacement.accepts_new = false;
        let p = plan(
            &snap(RUN, vec![replacement], None),
            at(1),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [
                Action::Observe(Uuid::from_u128(1)),
                Action::Insert {
                    cause: StartCause::Start
                }
            ]
        );
    }

    #[test]
    fn crashes_restart_with_backoff_up_to_three_times_then_stop_the_compute() {
        let policy = Policy::default();
        let first = member(1, MemberState::Failed, StartCause::Start, 100);
        // The first crash: restart after 1 s.
        let p = plan(&snap(RUN, vec![first.clone()], None), at(100), &policy);
        assert!(p.actions.is_empty());
        assert_eq!(p.next_due, at(101));
        let p = plan(&snap(RUN, vec![first.clone()], None), at(101), &policy);
        assert_eq!(
            p.actions,
            [Action::Insert {
                cause: StartCause::CrashRestart
            }]
        );
        // One restart failed: the next after 10 s; two: after 60 s.
        let r1 = member(2, MemberState::Failed, StartCause::CrashRestart, 200);
        let p = plan(
            &snap(RUN, vec![first.clone(), r1.clone()], None),
            at(205),
            &policy,
        );
        assert_eq!((p.actions.len(), p.next_due), (0, at(210)));
        let r2 = member(3, MemberState::Failed, StartCause::CrashRestart, 300);
        let p = plan(
            &snap(RUN, vec![first.clone(), r1.clone(), r2.clone()], None),
            at(360),
            &policy,
        );
        assert_eq!(
            p.actions,
            [Action::Insert {
                cause: StartCause::CrashRestart
            }]
        );
        // The third restart failed too: the compute is stopped with CrashLoop.
        let r3 = member(4, MemberState::Failed, StartCause::CrashRestart, 400);
        let all = vec![first, r1, r2, r3];
        let p = plan(&snap(RUN, all.clone(), None), at(400), &policy);
        assert_eq!(p.actions, [Action::CrashLoop]);
        // A person's `:start` asks a cause: a member at once, whatever failed before.
        let p = plan(&snap(RUN, all, Some(StartCause::Start)), at(400), &policy);
        assert_eq!(
            p.actions,
            [Action::Insert {
                cause: StartCause::Start
            }]
        );
    }

    fn waited(n: u128, cause: StartCause, ended: i64) -> MemberRow {
        let mut m = member(n, MemberState::Failed, cause, ended);
        m.state_reason = Some(StateReason::LocalUsersExhausted.as_str().to_owned());
        m
    }

    #[test]
    fn a_timed_out_wait_for_a_user_is_retried_on_the_backoff_with_its_cause_then_crash_loops() {
        let policy = Policy::default();
        for cause in [
            StartCause::CrashRestart,
            StartCause::Restart,
            StartCause::Resize,
            StartCause::Upgrade,
            StartCause::PlatformReplace,
            StartCause::Scheduled,
        ] {
            let w1 = waited(1, cause, 100);
            // After the first: 1 s, with the cause of the start it repeats.
            let p = plan(&snap(RUN, vec![w1.clone()], None), at(100), &policy);
            assert_eq!((p.actions.len(), p.next_due), (0, at(101)), "{cause:?}");
            let p = plan(&snap(RUN, vec![w1.clone()], None), at(101), &policy);
            assert_eq!(p.actions, [Action::Insert { cause }], "{cause:?}");
            // After the second: 10 s.
            let w2 = waited(2, cause, 300);
            let both = vec![w1.clone(), w2];
            let p = plan(&snap(RUN, both.clone(), None), at(305), &policy);
            assert_eq!((p.actions.len(), p.next_due), (0, at(310)), "{cause:?}");
            let p = plan(&snap(RUN, both.clone(), None), at(310), &policy);
            assert_eq!(p.actions, [Action::Insert { cause }], "{cause:?}");
            // The third within 10 minutes stops the compute, naming the range (not 6.5's crash bound).
            let mut three = both;
            three.push(waited(3, cause, 500));
            let p = plan(&snap(RUN, three, None), at(500), &policy);
            assert_eq!(p.actions, [Action::UserWaitLoop], "{cause:?}");
            // A wait older than 10 minutes is not counted.
            let late = vec![w1, waited(2, cause, 300), waited(3, cause, 800)];
            let p = plan(&snap(RUN, late, None), at(810), &policy);
            assert_eq!(p.actions, [Action::Insert { cause }], "{cause:?}");
        }
    }

    fn lost(n: u128, cause: StartCause, ended: i64) -> MemberRow {
        let mut m = member(n, MemberState::Failed, cause, ended);
        m.state_reason = Some(StateReason::LogWriterLost.as_str().to_owned());
        m
    }

    #[test]
    fn a_writer_loss_is_started_again_at_once_then_stops_the_compute_at_its_own_bound() {
        let policy = Policy::default();
        let restart = [Action::Insert {
            cause: StartCause::CrashRestart,
        }];
        // : started again at once, no backoff, as a `crash_restart`.
        let one = vec![lost(1, StartCause::Start, 100)];
        let p = plan(&snap(RUN, one.clone(), None), at(100), &policy);
        assert_eq!(p.actions, restart);
        assert_eq!(p.next_due, at(101));
        let mut two = one;
        two.push(lost(2, StartCause::CrashRestart, 101));
        let p = plan(&snap(RUN, two.clone(), None), at(101), &policy);
        assert_eq!(p.actions, restart);
        // The third within 10 minutes stops the compute naming the writer.
        let mut three = two.clone();
        three.push(lost(3, StartCause::CrashRestart, 102));
        let p = plan(&snap(RUN, three, None), at(102), &policy);
        assert_eq!(p.actions, [Action::WriterLossLoop]);
        // Every loss in the window counts, not only trailing ones: a member that ran and stopped between them
        // does not reset the count.
        let mut between = two.clone();
        between.push(member(
            3,
            MemberState::Stopped,
            StartCause::CrashRestart,
            150,
        ));
        between.push(lost(4, StartCause::CrashRestart, 200));
        let p = plan(&snap(RUN, between, None), at(200), &policy);
        assert_eq!(p.actions, [Action::WriterLossLoop]);
        // A person's `:start` after the `CrashLoop` begins the count again: one more loss within the 10 minutes is
        // started again, not a second `CrashLoop` (Fable 11fded480 nit).
        let mut after_start = two.clone();
        after_start.push(lost(3, StartCause::CrashRestart, 102));
        after_start.push(lost(4, StartCause::Start, 200));
        let p = plan(&snap(RUN, after_start.clone(), None), at(200), &policy);
        assert_eq!(p.actions, restart);
        after_start.push(lost(5, StartCause::CrashRestart, 201));
        after_start.push(lost(6, StartCause::CrashRestart, 202));
        let p = plan(&snap(RUN, after_start, None), at(202), &policy);
        assert_eq!(p.actions, [Action::WriterLossLoop]);
        // A loss older than 10 minutes is not counted.
        let mut late = two;
        late.push(lost(3, StartCause::CrashRestart, 800));
        let p = plan(&snap(RUN, late, None), at(800), &policy);
        assert_eq!(p.actions, restart);
        // A person's `:start` asks a cause: a member at once, whatever the losses.
        let three = vec![
            lost(1, StartCause::Start, 100),
            lost(2, StartCause::CrashRestart, 101),
            lost(3, StartCause::CrashRestart, 102),
        ];
        let p = plan(&snap(RUN, three, Some(StartCause::Start)), at(103), &policy);
        assert_eq!(
            p.actions,
            [Action::Insert {
                cause: StartCause::Start
            }]
        );
    }

    /// Fable 11fded480, finding 3: the old member of a replace that ends by its writer's loss while draining is
    /// not started again: its replacement is already there, so the plan inserts nothing.
    #[test]
    fn the_old_member_of_a_replace_lost_by_its_writer_is_not_started_again() {
        let policy = Policy::default();
        let old = lost(1, StartCause::Start, 100);
        let new = member(2, MemberState::Starting, StartCause::Resize, 90);
        let p = plan(&snap(RUN, vec![old, new], None), at(100), &policy);
        assert!(
            !p.actions.iter().any(|a| matches!(a, Action::Insert { .. })),
            "{:?}",
            p.actions
        );
    }

    #[test]
    fn a_writer_loss_is_not_a_crash() {
        let policy = Policy::default();
        // Two crash restarts failed, then the third crash restart ended by its writer's loss and its own restart
        // crashed: the crash count is still two restarts plus the newest, below the bound of 3.
        let first = member(1, MemberState::Failed, StartCause::Start, 0);
        let r1 = member(2, MemberState::Failed, StartCause::CrashRestart, 10);
        let w = lost(3, StartCause::CrashRestart, 20);
        let r2 = member(4, MemberState::Failed, StartCause::CrashRestart, 30);
        let p = plan(&snap(RUN, vec![first, r1, w, r2], None), at(100), &policy);
        assert_eq!(
            p.actions,
            [Action::Insert {
                cause: StartCause::CrashRestart
            }]
        );
        // Three crash restarts with a loss among them still crash-loop: the loss neither counts nor breaks the chain.
        let chain = vec![
            member(1, MemberState::Failed, StartCause::Start, 0),
            member(2, MemberState::Failed, StartCause::CrashRestart, 10),
            lost(3, StartCause::CrashRestart, 20),
            member(4, MemberState::Failed, StartCause::CrashRestart, 30),
            member(5, MemberState::Failed, StartCause::CrashRestart, 100),
        ];
        let p = plan(&snap(RUN, chain, None), at(200), &policy);
        assert_eq!(p.actions, [Action::CrashLoop]);
    }

    #[test]
    fn a_timed_out_wait_a_caller_waited_on_is_not_retried() {
        let policy = Policy::default();
        for cause in [StartCause::Start, StartCause::Wake, StartCause::Statement] {
            let w = waited(1, cause, 100);
            let p = plan(&snap(RUN, vec![w.clone()], None), at(5_000), &policy);
            assert!(p.actions.is_empty(), "{cause:?}: {:?}", p.actions);
            // The caller's next start asks again: a member at once.
            let p = plan(
                &snap(RUN, vec![w], Some(StartCause::Wake)),
                at(130),
                &policy,
            );
            assert_eq!(
                p.actions,
                [Action::Insert {
                    cause: StartCause::Wake
                }],
                "{cause:?}"
            );
        }
    }

    #[test]
    fn a_timed_out_wait_is_not_a_crash() {
        let policy = Policy::default();
        // Two crash restarts failed, then two retried restarts timed out waiting: the third crash restart is still
        // allowed (the waits are not in 6.5's count), and a crash after the waits restarts on the third backoff.
        let first = member(1, MemberState::Failed, StartCause::Start, 0);
        let r1 = member(2, MemberState::Failed, StartCause::CrashRestart, 10);
        let r2 = member(3, MemberState::Failed, StartCause::CrashRestart, 30);
        let w1 = waited(4, StartCause::CrashRestart, 160);
        let w2 = waited(5, StartCause::CrashRestart, 290);
        let r3 = member(6, MemberState::Failed, StartCause::CrashRestart, 400);
        let p = plan(
            &snap(
                RUN,
                vec![first.clone(), r1.clone(), r2.clone(), w1, w2],
                None,
            ),
            at(300),
            &policy,
        );
        assert_eq!(
            p.actions,
            [Action::Insert {
                cause: StartCause::CrashRestart
            }]
        );
        let w1 = waited(4, StartCause::CrashRestart, 160);
        let w2 = waited(5, StartCause::CrashRestart, 290);
        let p = plan(
            &snap(RUN, vec![first, r1, r2, w1, w2, r3], None),
            at(400),
            &policy,
        );
        assert_eq!(p.actions, [Action::CrashLoop]);
    }

    #[test]
    fn a_stop_before_a_crash_ends_the_chain() {
        let stopped = member(1, MemberState::Stopped, StartCause::Start, 0);
        let p = plan(&snap(RUN, vec![stopped], None), at(1), &Policy::default());
        assert_eq!(
            p.actions,
            [Action::Insert {
                cause: StartCause::Start
            }]
        );
    }

    fn with_object(mut m: MemberRow) -> MemberRow {
        let mut fields = serde_json::Map::new();
        fields.insert("pid".to_owned(), serde_json::Value::from(7));
        m.backend_ref = Some(crate::backend::BackendRef::from_object(fields));
        m
    }

    #[test]
    fn a_drain_whose_stop_was_delivered_waits_for_the_timer_or_the_grace() {
        let mut d = member(1, MemberState::Draining, StartCause::Start, 0);
        d.accepts_new = false;
        let p = plan(
            &snap(STOP, vec![d.clone()], None),
            at(5),
            &Policy::default(),
        );
        assert_eq!(p.actions, [Action::Observe(Uuid::from_u128(1))]);
        assert_eq!(p.next_due, at(6), "the graceful stop is still to be sent");
        d.state_reason = Some(STOP_SENT.to_owned());
        let p = plan(
            &snap(STOP, vec![d.clone()], None),
            at(5),
            &Policy::default(),
        );
        assert_eq!(p.next_due, at(15), "delivered: the timer");
        let p = plan(
            &snap(STOP, vec![d.clone()], None),
            at(310),
            &Policy::default(),
        );
        assert_eq!(p.next_due, at(315), "the grace's end, when it comes first");
        d.state_reason = Some(KILL_REFUSED.to_owned());
        let p = plan(&snap(STOP, vec![d], None), at(400), &Policy::default());
        assert_eq!(p.next_due, at(410), "past the grace: the timer");
    }

    #[test]
    fn a_final_member_object_is_removed_until_the_bound_then_orphaned() {
        let stopped = with_object(member(1, MemberState::Stopped, StartCause::Start, 0));
        let p = plan(
            &snap(STOP, vec![stopped.clone()], None),
            at(5),
            &Policy::default(),
        );
        assert_eq!(p.actions, [Action::Remove(Uuid::from_u128(1))]);
        assert_eq!(p.next_due, at(6), "a removal is in motion");

        let bound = DELETE_BOUND.as_secs();
        let p = plan(
            &snap(STOP, vec![stopped.clone()], None),
            at(bound - 1),
            &Policy::default(),
        );
        assert_eq!(p.actions, [Action::Remove(Uuid::from_u128(1))]);
        assert_eq!(
            p.next_due,
            at(bound + 9),
            "a late removal waits for the timer"
        );
        let late = REMOVE_PROMPTLY.as_secs();
        let p = plan(
            &snap(STOP, vec![stopped.clone()], None),
            at(late - 1),
            &Policy::default(),
        );
        assert_eq!(p.next_due, at(late), "in motion for its first minute");
        let p = plan(
            &snap(STOP, vec![stopped.clone()], None),
            at(late),
            &Policy::default(),
        );
        assert_eq!(p.next_due, at(late + 10));
        let p = plan(
            &snap(STOP, vec![stopped], None),
            at(bound),
            &Policy::default(),
        );
        assert_eq!(p.actions, [Action::Orphan(Uuid::from_u128(1))]);
        assert_eq!(p.next_due, at(bound + 10), "giving up is not in motion");

        let gone = member(2, MemberState::Failed, StartCause::Start, 0);
        let p = plan(&snap(STOP, vec![gone], None), at(5), &Policy::default());
        assert!(p.actions.is_empty(), "no object, nothing to remove");
    }

    #[test]
    fn an_old_failed_member_still_holding_its_object_is_not_in_the_crash_chain() {
        let old = with_object(member(1, MemberState::Failed, StartCause::CrashRestart, 0));
        let late = RECENT.as_secs() + 1;
        let p = plan(&snap(RUN, vec![old], None), at(late), &Policy::default());
        assert_eq!(
            p.actions,
            [
                Action::Remove(Uuid::from_u128(1)),
                Action::Insert {
                    cause: StartCause::Start
                }
            ],
            "a crash more than the window ago starts a member as a plain start"
        );
    }

    #[test]
    fn a_start_asked_beside_a_timed_out_member_is_counted_on_it() {
        let mut starting = member(1, MemberState::Starting, StartCause::CrashRestart, 0);
        starting.started_at = Some(at(0));
        let p = plan(
            &snap(RUN, vec![starting], Some(StartCause::Start)),
            at(120),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [
                Action::TimeOut(Uuid::from_u128(1)),
                Action::ClearAsked(StartCause::Start)
            ],
            "the start ends with the member that takes new sessions, even one timed out in the same pass"
        );
    }

    /// A running member that takes new sessions, idle since `since` (`None`: busy), on a compute with a 600 s idle
    /// timeout.
    fn idle_snap(members: &[(u128, Option<i64>)], asked: Option<StartCause>) -> Snapshot {
        let mut s = snap(
            RUN,
            members
                .iter()
                .map(|&(n, since)| {
                    let mut m = member(n, MemberState::Running, StartCause::Start, 0);
                    m.idle_since = since.map(at);
                    m
                })
                .collect(),
            asked,
        );
        s.compute.idle_timeout = Some(SignedDuration::from_secs(600));
        s
    }

    #[test]
    fn a_member_idle_past_the_timeout_stops_the_compute() {
        let p = plan(
            &idle_snap(&[(1, Some(0))], None),
            at(600),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [Action::Observe(Uuid::from_u128(1)), Action::IdleStop]
        );
        assert_eq!(p.next_due, at(601));
    }

    #[test]
    fn a_member_idle_under_the_timeout_is_due_when_it_ends() {
        let p = plan(
            &idle_snap(&[(1, Some(0))], None),
            at(595),
            &Policy::default(),
        );
        assert_eq!(p.actions, [Action::Observe(Uuid::from_u128(1))]);
        assert_eq!(p.next_due, at(600));
        // The loop's timer bounds a later end.
        let p = plan(
            &idle_snap(&[(1, Some(0))], None),
            at(10),
            &Policy::default(),
        );
        assert_eq!(
            p.next_due,
            at(10).checked_add(TIMER).unwrap_or(Timestamp::MAX)
        );
    }

    #[test]
    fn a_busy_member_or_no_timeout_never_idle_stops() {
        let p = plan(
            &idle_snap(&[(1, None)], None),
            at(100_000),
            &Policy::default(),
        );
        assert_eq!(p.actions, [Action::Observe(Uuid::from_u128(1))]);
        let mut s = idle_snap(&[(1, Some(0))], None);
        s.compute.idle_timeout = None;
        let p = plan(&s, at(100_000), &Policy::default());
        assert_eq!(p.actions, [Action::Observe(Uuid::from_u128(1))]);
    }

    #[test]
    fn an_asked_start_or_a_stopped_compute_takes_no_idle_stop() {
        // A start asked while a member serves is cleared first; the idle stop waits for the next pass.
        let p = plan(
            &idle_snap(&[(1, Some(0))], Some(StartCause::Start)),
            at(600),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [
                Action::Observe(Uuid::from_u128(1)),
                Action::ClearAsked(StartCause::Start)
            ]
        );
        // A person's stop already written: the drain, never an `IdleStop` over the `Spec` reason.
        let mut s = idle_snap(&[(1, Some(0))], None);
        s.compute.desired = STOP;
        let p = plan(&s, at(600), &Policy::default());
        assert_eq!(
            p.actions,
            [Action::Stop {
                member: Uuid::from_u128(1),
                drain: true
            }]
        );
    }

    #[test]
    fn an_idle_member_beside_a_busy_one_drains_alone() {
        let p = plan(
            &idle_snap(&[(1, Some(0)), (2, None)], None),
            at(600),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [
                Action::Stop {
                    member: Uuid::from_u128(1),
                    drain: true
                },
                Action::Observe(Uuid::from_u128(2)),
            ]
        );
        // Both idle: the compute stops, once.
        let p = plan(
            &idle_snap(&[(1, Some(0)), (2, Some(10))], None),
            at(610),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [
                Action::Observe(Uuid::from_u128(1)),
                Action::Observe(Uuid::from_u128(2)),
                Action::IdleStop
            ]
        );
    }

    #[test]
    fn an_old_member_whose_kill_is_refused_gives_up_the_start_slot_after_a_bound() {
        let policy = Policy::default();
        let mut old = member(1, MemberState::Draining, StartCause::Start, 0);
        old.accepts_new = false;
        old.state_reason = Some(KILL_REFUSED.to_owned());
        for s in [
            with_slot(resized(vec![old.clone()], Some(StartCause::Resize))),
            with_slot(snap(RUN, vec![old.clone()], Some(StartCause::Restart))),
        ] {
            let grace_end = after(at(0), policy.drain_grace);
            let bound = after(grace_end, REFUSED_SLOT_BOUND);
            // Within the grace, and past it until the bound, the drain holds the slot; a pass is due at the bound.
            for now in [
                at(1),
                grace_end,
                after(bound, SignedDuration::from_secs(-1)),
            ] {
                let p = plan(&s, now, &policy);
                assert!(p.keeps_slot, "{now}");
                assert!(p.next_due <= bound, "{now}");
            }
            // At the bound the slot goes back to the queue; the member is still observed.
            let p = plan(&s, bound, &policy);
            assert!(!p.keeps_slot);
            assert!(p.actions.contains(&Action::Observe(old.id)));
            // A stopping member that is not refused keeps it: only a refused kill is bounded.
            let mut stopping = s.clone();
            stopping.members[0].state_reason = Some(STOP_SENT.to_owned());
            assert!(plan(&stopping, bound, &policy).keeps_slot);
        }
    }

    /// A compute resized to `large` whose members are `members`, `asked` pending.
    fn resized(members: Vec<MemberRow>, asked: Option<StartCause>) -> Snapshot {
        let mut s = snap(RUN, members, asked);
        s.compute.size = "large".to_owned();
        s
    }

    /// `s` with the start slot its next member uses.
    fn with_slot(mut s: Snapshot) -> Snapshot {
        s.start_turn = Some(1);
        s
    }

    #[test]
    fn a_replace_keeps_its_slot_and_a_resumed_member_is_not_observed_in_the_same_pass() {
        let router = Policy {
            router_on: true,
            ..Policy::default()
        };
        // Router on: the resize starts beside, and the slot it queued for stays held.
        let serving = member(1, MemberState::Running, StartCause::Start, 0);
        let p = plan(&resized(vec![serving], None), at(1), &router);
        assert!(p.actions.contains(&Action::StartBeside), "{:?}", p.actions);
        assert!(p.keeps_slot);
        // The new member is gone while the old one drains with no stop delivered: it resumes, and nothing else
        // of this pass touches it.
        let mut old = member(1, MemberState::Draining, StartCause::Start, 0);
        old.accepts_new = false;
        old.state_reason = Some("replaced".to_owned());
        let p = plan(&resized(vec![old.clone()], None), at(1), &router);
        let id = old.id;
        assert!(
            p.actions.contains(&Action::ResumeOld(id)),
            "{:?}",
            p.actions
        );
        assert!(!p.actions.contains(&Action::Observe(id)), "{:?}", p.actions);
        // With the stop delivered the claim would refuse it: the drain goes on.
        old.state_reason = Some(STOP_SENT.to_owned());
        let p = plan(&resized(vec![old], None), at(1), &router);
        assert!(
            !p.actions.contains(&Action::ResumeOld(id)),
            "{:?}",
            p.actions
        );
        assert!(p.actions.contains(&Action::Observe(id)), "{:?}", p.actions);
    }

    #[test]
    fn a_superseded_member_is_stopped_and_nothing_else_of_the_pass_touches_it() {
        let router = Policy {
            router_on: true,
            ..Policy::default()
        };
        // Started beside for a size the compute no longer wants, and already running.
        let mut beside = member(1, MemberState::Running, StartCause::Upgrade, 0);
        beside.accepts_new = false;
        beside.backend_ref = Some(crate::backend::BackendRef::from_object(
            serde_json::Map::new(),
        ));
        let id = beside.id;
        let p = plan(&resized(vec![beside], None), at(1), &router);
        // Nothing serves, so the ordinary start follows with a new member; the old one gets its stop alone.
        assert_eq!(
            p.actions,
            [
                Action::Stop {
                    member: id,
                    drain: false
                },
                Action::Insert {
                    cause: StartCause::Start
                }
            ]
        );
    }

    #[test]
    fn a_replaced_member_serves_until_its_replacement_has_a_slot() {
        let running = member(1, MemberState::Running, StartCause::Start, 0);
        let id = running.id;
        for s in [
            resized(vec![running.clone()], Some(StartCause::Resize)),
            snap(RUN, vec![running.clone()], Some(StartCause::Restart)),
        ] {
            let cause = s.asked.unwrap_or(StartCause::Start);
            let serves = [Action::Observe(id), Action::TakeSlot { cause }];
            let p = plan(&s, at(1), &Policy::default());
            assert_eq!(p.actions, serves);
            assert!(p.keeps_slot);
            assert_eq!(p.queued_due, at(11), "a wait is the timer's");
            // It waits in the queue: the entry keeps its cause.
            let mut waits = with_slot(s.clone());
            waits.queued_cause = Some(cause);
            assert_eq!(plan(&waits, at(1), &Policy::default()).actions, serves);
            // It has the slot, and keeps it while the old member drains.
            let mut held = with_slot(s);
            let p = plan(&held, at(1), &Policy::default());
            let stop = Action::Stop {
                member: id,
                drain: true,
            };
            assert_eq!((p.actions, p.keeps_slot), (vec![stop], true));
            held.members[0].state = MemberState::Draining;
            held.members[0].accepts_new = false;
            let p = plan(&held, at(1), &Policy::default());
            assert_eq!((p.actions, p.keeps_slot), (vec![Action::Observe(id)], true));
            // Stopped by a person meanwhile: nothing starts, so the slot goes back.
            held.compute.desired = STOP;
            held.asked = None;
            assert!(!plan(&held, at(1), &Policy::default()).keeps_slot);
        }
        // Resized back while it waited: the member stays, and the next pass gives the entry back.
        let mut back = with_slot(snap(RUN, vec![running], Some(StartCause::Resize)));
        back.queued_cause = Some(StartCause::Resize);
        let p = plan(&back, at(1), &Policy::default());
        assert_eq!(
            p.actions,
            [Action::Observe(id), Action::ClearAsked(StartCause::Resize)]
        );
        assert!(!p.keeps_slot);
    }

    #[test]
    fn a_resize_drains_the_running_member_then_starts_one_of_the_new_size() {
        let id = Uuid::from_u128(1);
        let old = member(1, MemberState::Running, StartCause::Start, 0);
        let p = plan(
            &with_slot(resized(vec![old.clone()], Some(StartCause::Resize))),
            at(1),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [Action::Stop {
                member: id,
                drain: true
            }],
            "no insert and no clear while the old member is live"
        );
        assert_eq!(p.next_due, at(2));
        // Draining: still no new member (its ports are still held).
        let draining = MemberRow {
            state: MemberState::Draining,
            accepts_new: false,
            state_reason: Some(STOP_SENT.to_owned()),
            ..old.clone()
        };
        let p = plan(
            &resized(vec![draining], Some(StartCause::Resize)),
            at(1),
            &Policy::default(),
        );
        assert_eq!(p.actions, [Action::Observe(id)]);
        // It ended: the new member, with the resize's cause.
        let ended = MemberRow {
            state: MemberState::Stopped,
            ..old
        };
        let p = plan(
            &resized(vec![ended], Some(StartCause::Resize)),
            at(2),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [Action::Insert {
                cause: StartCause::Resize
            }]
        );
    }

    #[test]
    fn a_resize_stops_a_member_that_does_not_serve_yet_at_once() {
        for state in [
            MemberState::Pending,
            MemberState::Queued,
            MemberState::Starting,
        ] {
            let p = plan(
                &resized(
                    vec![member(1, state, StartCause::Start, 0)],
                    Some(StartCause::Resize),
                ),
                at(1),
                &Policy::default(),
            );
            assert_eq!(
                p.actions,
                [Action::Stop {
                    member: Uuid::from_u128(1),
                    drain: false
                }],
                "{state:?}"
            );
        }
    }

    #[test]
    fn the_drain_follows_the_size_not_the_asked_cause() {
        // The cause was cleared (or never written): the old member is still drained, and the member after it is a
        // plain start.
        let old = member(1, MemberState::Running, StartCause::Start, 0);
        let p = plan(
            &with_slot(resized(vec![old.clone()], None)),
            at(1),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [Action::Stop {
                member: Uuid::from_u128(1),
                drain: true
            }]
        );
        // A statement asked during the drain neither starts a member beside it nor is cleared.
        let draining = MemberRow {
            state: MemberState::Draining,
            accepts_new: false,
            ..old
        };
        let p = plan(
            &resized(vec![draining], Some(StartCause::Statement)),
            at(1),
            &Policy::default(),
        );
        assert_eq!(p.actions, [Action::Observe(Uuid::from_u128(1))]);
    }

    #[test]
    fn a_resize_back_waits_for_the_draining_member_of_the_same_size() {
        // Resized to large and back to small while the small member drains: it is of the compute's size again,
        // but takes no new sessions, and its ports are held until it ends.
        let mut draining = member(1, MemberState::Draining, StartCause::Start, 0);
        draining.accepts_new = false;
        let p = plan(
            &snap(RUN, vec![draining], Some(StartCause::Resize)),
            at(1),
            &Policy::default(),
        );
        assert_eq!(p.actions, [Action::Observe(Uuid::from_u128(1))]);
        // Resized back before the drain began: the member serves at the asked size, the cause is cleared.
        let running = member(1, MemberState::Running, StartCause::Start, 0);
        let p = plan(
            &snap(RUN, vec![running], Some(StartCause::Resize)),
            at(1),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [
                Action::Observe(Uuid::from_u128(1)),
                Action::ClearAsked(StartCause::Resize)
            ]
        );
    }

    #[test]
    fn a_member_of_another_size_never_idle_stops_the_compute() {
        let mut s = with_slot(idle_snap(&[(1, Some(0))], None));
        s.compute.size = "large".to_owned();
        let p = plan(&s, at(600), &Policy::default());
        assert_eq!(
            p.actions,
            [Action::Stop {
                member: Uuid::from_u128(1),
                drain: true
            }]
        );
    }

    #[test]
    fn a_stopped_resized_compute_only_stops_its_members() {
        let old = member(1, MemberState::Running, StartCause::Start, 0);
        let mut s = resized(vec![old], None);
        s.compute.desired = STOP;
        let p = plan(&s, at(1), &Policy::default());
        assert_eq!(
            p.actions,
            [Action::Stop {
                member: Uuid::from_u128(1),
                drain: true
            }]
        );
    }

    #[test]
    fn a_member_that_takes_no_new_sessions_is_not_counted() {
        // The old member of an upgrade (draining is not running; a running one with `accepts_new` false) never
        // idle-stops the compute while the new one is busy.
        let mut s = idle_snap(&[(1, Some(0)), (2, None)], None);
        s.members[0].accepts_new = false;
        let p = plan(&s, at(600), &Policy::default());
        assert!(!p.actions.contains(&Action::IdleStop));
        assert!(p.actions.iter().all(|a| !matches!(a, Action::Stop { .. })));
    }

    #[test]
    fn a_restart_drains_every_live_member_then_starts_one_with_its_cause() {
        let running = member(1, MemberState::Running, StartCause::Start, 0);
        let p = plan(
            &with_slot(snap(RUN, vec![running], Some(StartCause::Restart))),
            at(1),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [Action::Stop {
                member: Uuid::from_u128(1),
                drain: true
            }]
        );
        let starting = member(2, MemberState::Starting, StartCause::Start, 0);
        let p = plan(
            &snap(RUN, vec![starting], Some(StartCause::Restart)),
            at(1),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [Action::Stop {
                member: Uuid::from_u128(2),
                drain: false
            }]
        );
        // The old member ended: the new one, with the restart's cause.
        let ended = member(1, MemberState::Stopped, StartCause::Start, 0);
        let p = plan(
            &snap(RUN, vec![ended], Some(StartCause::Restart)),
            at(1),
            &Policy::default(),
        );
        assert_eq!(
            p.actions,
            [Action::Insert {
                cause: StartCause::Restart
            }]
        );
    }

    fn with_op(mut s: Snapshot, kind: OperationKind) -> Snapshot {
        s.operation = Some(crate::operations::PendingOperation {
            id: Uuid::from_u128(99),
            kind: Some(kind),
            deadline: None,
            queued: false,
        });
        s
    }

    fn op_end(s: &Snapshot) -> Option<OperationEnd> {
        let p = plan(s, at(1), &Policy::default());
        assert!(
            p.next_due <= at(2),
            "a compute with an operation is due soon"
        );
        p.actions.iter().find_map(|a| match a {
            Action::EndOperation { operation, end } => {
                assert_eq!(*operation, Uuid::from_u128(99));
                Some(*end)
            }
            _ => None,
        })
    }

    #[test]
    fn a_start_operation_ends_when_a_running_member_serves_or_its_member_failed() {
        use OperationKind::{Restart, Start};
        let running = member(1, MemberState::Running, StartCause::Start, 0);
        let starting = member(1, MemberState::Starting, StartCause::Start, 0);
        let failed = member(1, MemberState::Failed, StartCause::Start, 0);
        for kind in [Start, Restart] {
            // While the cause is asked nothing ends, even beside a serving member.
            let asked = with_op(
                snap(RUN, vec![running.clone()], Some(StartCause::Start)),
                kind,
            );
            assert_eq!(op_end(&asked), None, "{kind:?}");
            let up = with_op(snap(RUN, vec![running.clone()], None), kind);
            assert_eq!(op_end(&up), Some(OperationEnd::Succeeded), "{kind:?}");
            let coming = with_op(snap(RUN, vec![starting.clone()], None), kind);
            assert_eq!(op_end(&coming), None, "{kind:?}");
            let down = with_op(snap(RUN, vec![failed.clone()], None), kind);
            assert_eq!(
                op_end(&down),
                Some(OperationEnd::Failed {
                    member: Uuid::from_u128(1)
                }),
                "{kind:?}"
            );
            let stopped = with_op(snap(DesiredState::Stopped, vec![], None), kind);
            assert_eq!(op_end(&stopped), Some(OperationEnd::Cancelled), "{kind:?}");
        }
    }

    #[test]
    fn a_resize_operation_ends_when_a_member_of_the_new_size_serves() {
        let resized = |mut s: Snapshot| {
            s.compute.size = "medium".to_owned();
            with_op(s, OperationKind::Resize)
        };
        let old = member(1, MemberState::Running, StartCause::Start, 0);
        let mut new = member(2, MemberState::Running, StartCause::Upgrade, 0);
        new.size = "medium".to_owned();
        new.created_at = at(1);
        // Under a replace the old member still takes new sessions: it does not end the resize.
        let router = Policy {
            router_on: true,
            ..Policy::default()
        };
        let ends = |s: &Snapshot| {
            plan(s, at(1), &router)
                .actions
                .iter()
                .find_map(|a| match a {
                    Action::EndOperation { end, .. } => Some(*end),
                    _ => None,
                })
        };
        assert_eq!(ends(&resized(snap(RUN, vec![old.clone()], None))), None);
        assert_eq!(
            ends(&resized(snap(RUN, vec![old.clone(), new.clone()], None))),
            Some(OperationEnd::Succeeded)
        );
        // The replacement failed to start: the old member serves on, and the resize failed with that member.
        let mut failed = new.clone();
        failed.state = MemberState::Failed;
        assert_eq!(
            ends(&resized(snap(RUN, vec![old, failed], None))),
            Some(OperationEnd::Failed {
                member: Uuid::from_u128(2)
            })
        );
        // Stopped meanwhile: the size is stored, so it is done.
        let stopped = resized(snap(DesiredState::Stopped, vec![], None));
        assert_eq!(op_end(&stopped), Some(OperationEnd::Succeeded));
    }

    #[test]
    fn a_stop_operation_ends_once_no_member_is_live() {
        let draining = member(1, MemberState::Draining, StartCause::Start, 0);
        let ended = member(1, MemberState::Stopped, StartCause::Start, 0);
        let stop = DesiredState::Stopped;
        let s = with_op(snap(stop, vec![draining], None), OperationKind::Stop);
        assert_eq!(op_end(&s), None);
        let s = with_op(snap(stop, vec![ended], None), OperationKind::Stop);
        assert_eq!(op_end(&s), Some(OperationEnd::Succeeded));
        let s = with_op(
            snap(RUN, vec![], Some(StartCause::Start)),
            OperationKind::Stop,
        );
        assert_eq!(op_end(&s), Some(OperationEnd::Cancelled));
        // A row that is gone (or of another kind) is cleared.
        let mut s = snap(RUN, vec![], None);
        s.operation = Some(crate::operations::PendingOperation {
            id: Uuid::from_u128(99),
            kind: None,
            deadline: None,
            queued: false,
        });
        assert_eq!(op_end(&s), Some(OperationEnd::Cancelled));
    }

    #[test]
    fn a_queued_start_leaves_the_other_actions_their_time_and_keeps_its_cause() {
        // Nothing else to do: the timer, not the insert's second.
        let mut s = snap(RUN, vec![], None);
        let p = plan(&s, at(100), &Policy::default());
        assert_eq!((p.next_due, p.queued_due), (at(101), at(110)));

        // An ended member's object is still to be removed: soon, the queued start or not.
        let ended = with_object(member(1, MemberState::Stopped, StartCause::Start, 95));
        let p = plan(&snap(RUN, vec![ended], None), at(100), &Policy::default());
        assert_eq!((p.next_due, p.queued_due), (at(101), at(101)));

        // No member is left in the window the causes are read from: the cause it was queued with.
        s.start_turn = Some(1);
        s.queued_cause = Some(StartCause::CrashRestart);
        let p = plan(&s, at(100), &Policy::default());
        assert_eq!(
            p.actions,
            [Action::Insert {
                cause: StartCause::CrashRestart
            }]
        );
        // A start asked since is the one that counts.
        s.asked = Some(StartCause::Start);
        let p = plan(&s, at(100), &Policy::default());
        assert_eq!(
            p.actions,
            [Action::Insert {
                cause: StartCause::Start
            }]
        );
    }
}
