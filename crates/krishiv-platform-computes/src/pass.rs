// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The reconcile pass: claim one due compute, read its snapshot, plan, run the plan's actions against the backend
//! and the store, and make the compute due again.
//!
//! Every write runs in a fenced transaction ([`claims::fence`]), and no transaction is open while the backend
//! works: a backend call runs between two fences, with the lease renewed every [`TIMER`] while it runs. A pass that
//! lost its claim (a fence refused) writes nothing more and stops; the holder that took the compute over plans
//! again from what is stored.

mod beside;

use std::future::Future;
use std::pin::pin;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::AdminTrust;
use uuid::Uuid;

use crate::backend::{
    BackendError, BackendRef, ComputeBackend, MemberId, MemberSpec, MemberToken, Observed,
    ObservedState, TrustMaterial, WriterLost,
};
use crate::billing::{self, BillReason, StartRoute};
use crate::claims::{
    self, ComputeClaim, ComputeKey, ComputeRow, Fenced, FirstInterval, IdleMark, KILL_REFUSED,
    LEASE, MemberRow, NewMember, OpenInterval, STOP_SENT, Snapshot, StartCause, TIMER, Turn,
    USER_TAKEN,
};
use crate::compute_state::{DesiredState, StopReason};
use crate::customer_code::ActAsPath;
use crate::local::users::UserRange;
use crate::member::{
    ComputeEffect, IntervalEffect, MemberEvent, MemberState, StateReason, Transition, transition,
};
use crate::operations::{self, OperationEnd, OperationKind};
use crate::reconcile::{self, Action, Plan, Policy};
use crate::refusal::{RefusalCauses, start_refusal};
use crate::resource_groups::MemberGroups;
use crate::start_queue::EndedAs;
use krishiv_platform_api::operation::Outcome as OpOutcome;

mod groups;
mod starting;

/// How long the pass waits for a member's activity answer before it reads the poll as failed: under a pass timer
/// ([`crate::claims::TIMER`]), so a loaded engine delays its compute's pass by at most this much. The same bound
/// holds a member's token ([`Specs::member_token`]).
pub const ACTIVITY_BOUND: Duration = Duration::from_secs(5);

/// How long a switch to a new member waits for [`Specs::before_switch`]. The old member serves meanwhile.
pub const BEFORE_SWITCH_BOUND: Duration = Duration::from_secs(120);

/// What the pass needs from outside the compute manager's tables.
pub trait Specs: Send + Sync {
    /// The member's spec for the backend: the size's resources, the engine version resolved from the compute's
    /// channel and pin, the artifact and the trust material. `Invalid` fails the member's start; `Unavailable`
    /// leaves it pending for the next pass.
    fn member_spec(
        &self,
        key: &ComputeKey,
        compute: &ComputeRow,
        member: &MemberRow,
    ) -> impl Future<Output = Result<MemberSpec, BackendError>> + Send;

    /// The act-as path ([`ActAsPath`]) of a member whose object the pass is about to create: written to its row with
    /// the object's reference and kept for the member's life, so a member whose object exists keeps the path its
    /// engine was started with. It comes from this `platformd`'s configuration alone (its engine and wiring), never
    /// from anything a member sends. The default, [`ActAsPath::MemberToken`], is the path of every engine without
    /// the signed act-as assertion.
    fn act_as_path(&self) -> ActAsPath {
        ActAsPath::MemberToken
    }

    /// The program certificates ([`AdminTrust`]) an engine started now takes, from the settings
    /// [`member_spec`](Self::member_spec) gives it: written with the member's row, before its object exists, and kept
    /// for its life. With the router on, a member with a lesser one is replaced like one of an older engine. The default
    /// records none.
    fn admin_trust(&self) -> Option<AdminTrust> {
        None
    }

    /// The start-refusal causes that live outside the compute row (the admin run state, the organisation's
    /// certificate). The pass sets `deleted` and `stop_reason` itself.
    ///
    /// Read outside the fenced transaction that writes the stop: the write is checked against the snapshot's
    /// `computes.generation`, so a cause lifted in between is caught only when the change that lifts it (an admin
    /// run-state change) bumps the compute's generation, which the implementation must do.
    fn refusal_causes(
        &self,
        key: &ComputeKey,
    ) -> impl Future<Output = Result<RefusalCauses, StoreError>> + Send;

    /// The running member's activity for the idle stop: asked on each observation of a member that takes
    /// new sessions on a compute with an idle timeout, so every loop timer ([`TIMER`]), finer than CS4's 30 s.
    /// Until the engine's idle signal (E-k) lands, `ListQueries` on the member: busy while a query runs or waits. The
    /// engine does not list a finished query whose result is still to be fetched, so such a result keeps the member
    /// only for the idle window after the query's end. An error leaves the idle window as it is, and the pass that
    /// made it takes no idle stop. The pass bounds the call by [`ACTIVITY_BOUND`] (a later answer is an error) and
    /// renews its lease while it waits.
    fn activity(
        &self,
        key: &ComputeKey,
        compute: &ComputeRow,
        member: &MemberRow,
    ) -> impl Future<Output = Result<Activity, BackendError>> + Send;

    /// A fresh compute-internal token of the member: the compute-internal listener's audience, `kind` `compute`, the
    /// member, workspace and organization, 10 minutes of life from the call. Asked for a live member whose token is
    /// [`reconcile::TOKEN_RENEW_AFTER`] old; an error, or no answer within [`ACTIVITY_BOUND`], leaves the member's
    /// file as it is and the next pass asks again.
    fn member_token(
        &self,
        key: &ComputeKey,
        compute: &ComputeRow,
        member: &MemberRow,
    ) -> impl Future<Output = Result<MemberToken, BackendError>> + Send;

    /// The [`trust_version`](crate::backend::trust_version) of the material a member of this compute must hold now:
    /// the platform's current verification keys and the member's current certificate, which the issuer replaces 14
    /// days before its end. Asked on every pass of a `running` or `draining` member, so it must be cheap (no
    /// signing); bounded by [`ACTIVITY_BOUND`]. An error leaves the member as it is until the next pass.
    fn trust_version(
        &self,
        key: &ComputeKey,
        compute: &ComputeRow,
        member: &MemberRow,
    ) -> impl Future<Output = Result<String, BackendError>> + Send;

    /// The member's current trust material with a fresh token, asked only when [`Specs::trust_version`] differs
    /// from the member's stored one. Bounded by [`ACTIVITY_BOUND`]; an error is tried again on the next pass.
    fn member_trust(
        &self,
        key: &ComputeKey,
        compute: &ComputeRow,
        member: &MemberRow,
    ) -> impl Future<Output = Result<TrustMaterial, BackendError>> + Send;

    /// The resource-group document a `running` member of this compute must hold now (T8 RT2-c,
    /// [`crate::resource_groups`]): the compute's limits in force and the agents' groups. `None` when the compute's
    /// backend takes no document ([`crate::resource_groups::writes_groups`]). Asked on every pass of a running member
    /// with an object, so it reads the store and nothing else; bounded by [`ACTIVITY_BOUND`]. An error leaves the
    /// member as it is until the next pass.
    fn resource_groups(
        &self,
        key: &ComputeKey,
        compute: &ComputeRow,
        member: &MemberRow,
    ) -> impl Future<Output = Result<Option<MemberGroups>, BackendError>> + Send {
        let _ = (key, compute, member);
        std::future::ready(Ok(None))
    }

    /// Writes `document` to the member: reads the document it holds with its etag and replaces it, unless the member
    /// already holds the same content ([`crate::resource_groups::in_force`]). Asked only when the document's version
    /// is not the member's stored one; bounded by [`ACTIVITY_BOUND`]; an error is tried again on the next pass.
    fn apply_groups(
        &self,
        key: &ComputeKey,
        compute: &ComputeRow,
        member: &MemberRow,
        document: &serde_json::Value,
    ) -> impl Future<Output = Result<(), BackendError>> + Send {
        let _ = (key, compute, member, document);
        std::future::ready(Err(BackendError::NotSupported {
            backend: "this platform's",
            operation: "resource groups",
        }))
    }

    /// The engine version a member started now would run: the compute's channel and pin, resolved. Asked only when
    /// the router is on ([`crate::reconcile::Policy::router_on`]), to find a serving member that runs another
    /// version; `None` (the default) leaves the version out of that decision, so only the size makes a member stale.
    fn wanted_engine_version(
        &self,
        key: &ComputeKey,
        compute: &ComputeRow,
    ) -> impl Future<Output = Option<String>> + Send {
        let _ = (key, compute);
        async { None }
    }

    /// The platform's test of a member started beside the serving one, before the switch: the member answers a
    /// query. An error keeps the switch from happening and the member is stopped
    /// ([`crate::replace::Probe::Failed`]). Bounded by [`ACTIVITY_BOUND`]. The default passes.
    fn probe(
        &self,
        key: &ComputeKey,
        compute: &ComputeRow,
        member: &MemberRow,
    ) -> impl Future<Output = Result<(), BackendError>> + Send {
        let _ = (key, compute, member);
        async { Ok(()) }
    }

    /// Called once `member`, started beside the serving one, passed its test and before it takes sessions: what the
    /// platform wants to ask the new engine first, such as whether the compute's pipelines still fit. It cannot stop
    /// the switch, and it is dropped after [`BEFORE_SWITCH_BOUND`]. It may be called again for the same member. The
    /// default does nothing.
    fn before_switch(
        &self,
        key: &ComputeKey,
        member: &MemberRow,
    ) -> impl Future<Output = ()> + Send {
        let _ = (key, member);
        async {}
    }
}

/// A running member's activity (reading CS4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    /// A query runs or waits, or (once the engine reports it, E-k) a result is still to be fetched.
    Busy,
    /// Nothing runs. An open session that does nothing does not count, but one opened later than the window's
    /// start starts it again.
    Idle {
        /// When the member's newest session opened, if the engine reports it.
        newest_session: Option<Timestamp>,
    },
}

/// How one [`Executor::run`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// No compute was due, or every due one is held.
    Idle,
    /// The pass ran and the compute is due again at the plan's time.
    Done(ComputeKey),
    /// Another loop took the claim over during the pass: nothing after that was written.
    Lost(ComputeKey),
    /// The compute row is gone; its claim was released.
    Gone(ComputeKey),
}

/// What one action left for the pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Go on.
    Next,
    /// Go on, and run the compute again at once (a write the snapshot's generation no longer allowed).
    DueNow,
    /// Go on, and look again after this wait: a member's start moved on ([`starting`]).
    Soon(SignedDuration),
    /// Go on, but this pass's activity poll of a member that takes new sessions did not answer idle (busy, an
    /// error or no answer within [`ACTIVITY_BOUND`]): the pass takes no idle stop (Fable 7f9a3e3 finding 1).
    NotIdle,
    /// Go on: the start waits in the queue, so its member was not inserted. The pass that frees its slot makes the
    /// compute due.
    Queued,
    /// The claim is lost: stop.
    Lost,
}

/// A start that failed in a way that is tried again at the next pass ([`MemberFailure::reason`]).
pub const START_RETRIED: &str = "start_retried";

/// A member that failed, or whose start did ([`Executor::on_failure`]).
#[derive(Debug, Clone, Copy)]
pub struct MemberFailure<'a> {
    /// The compute.
    pub key: ComputeKey,
    /// Its name.
    pub compute_name: &'a str,
    /// The member.
    pub member_id: Uuid,
    /// The stable word: a [`StateReason`], or [`START_RETRIED`].
    pub reason: &'a str,
    /// What happened, as the compute's event says it.
    pub message: &'a str,
}

/// The pass's settings and collaborators.
#[derive(Debug)]
pub struct Executor<'a, B, S, C> {
    /// The store.
    pub store: &'a Store,
    /// This loop's holder id (one per process run).
    pub holder: Uuid,
    /// The backend of the computes this loop claims.
    pub backend: &'a B,
    /// The spec resolver.
    pub specs: &'a S,
    /// The clock; production passes `Timestamp::now`.
    pub clock: C,
    /// The crash policy, start timeout and drain grace.
    pub policy: Policy,
    /// `compute.local_users` of a `local` backend: each member is given its own user of the range before its
    /// object is made. `None` runs every member as `platformd`'s user.
    pub local_users: Option<&'a UserRange>,
    /// Told each member that failed, once its failure is written, and each start that will be tried again: `platformd`
    /// logs it.
    pub on_failure: fn(&MemberFailure<'_>),
    /// Counts how long starts waited for their slot.
    pub metrics: &'a Metrics,
}

/// The `bill_reason` of a member's first interval, from's rules in [`billing`]. A member that is ready and does not
/// take sessions is a replace's new member (every other start is inserted taking them): its time up to the switch is
/// an overlap. The compute's stop that the start ended is passed as `None` until the start path records it on the
/// claim row.
fn first_bill_reason(cause: StartCause, replacement: bool) -> BillReason {
    BillReason::first(billing::start_kind(cause, None), replacement)
}

/// The text of a `local_users_exhausted` end, naming the setting and its range.
fn users_message(range: &UserRange, why: &str) -> String {
    let (first, last) = range.names();
    format!("compute.local_users ({first} to {last}): {why}")
}

/// When the pass of `plan` runs again: at the time the plan has without its insert when that one is `queued`, and at
/// once when a step found the compute changed (`due_now`), whichever step came last.
fn next_pass(plan: &Plan, queued: bool, due_now: bool, now: Timestamp) -> Timestamp {
    let planned = if queued {
        plan.queued_due
    } else {
        plan.next_due
    };
    if due_now { planned.min(now) } else { planned }
}

fn after(at: Timestamp, by: SignedDuration) -> Timestamp {
    at.checked_add(by).unwrap_or(Timestamp::MAX)
}

fn std_duration(d: SignedDuration) -> Duration {
    if d.is_negative() {
        Duration::ZERO
    } else {
        d.unsigned_abs()
    }
}

/// The event word of a member's move into `to` by `event` (a writer's loss is `compute.log_writer_lost`).
const fn event_word(event: MemberEvent, to: MemberState) -> &'static str {
    match event {
        MemberEvent::Crashed => return "MemberCrashed",
        MemberEvent::WriterLost => return WRITER_LOST_EVENT,
        _ => {}
    }
    match to {
        MemberState::Pending => "MemberCreated",
        MemberState::Queued => "MemberQueued",
        MemberState::Starting => "MemberStarting",
        MemberState::Running => "MemberRunning",
        MemberState::Draining => "MemberDraining",
        MemberState::Stopped => "MemberStopped",
        MemberState::Failed => "MemberFailed",
    }
}

/// The event word of a member ended by its log writer's loss.
pub const WRITER_LOST_EVENT: &str = "compute.log_writer_lost";

/// A writer loss's event text: the writer, the member and, only when known, the writer's exit status.
fn writer_lost_text(m: &MemberRow, lost: WriterLost) -> String {
    let status = match lost.exit_status {
        Some(code) => format!("exited with status {code}"),
        None => "exit status unknown".to_owned(),
    };
    format!(
        "the log writer of member {} ended before its pipes closed ({status}); the member is started again with a \
         new writer",
        m.id
    )
}

/// The exit status an observation saw, for a crash's or a failed start's event.
fn exit_text(o: &Observed) -> String {
    let end = match o.state {
        ObservedState::Exited { code: Some(code) } => format!("exited with status {code}"),
        ObservedState::Exited { code: None } => "exited".to_owned(),
        ObservedState::Absent => "the backend holds no object".to_owned(),
        _ => String::new(),
    };
    with_output(end, o.last_output.as_deref())
}

/// `text` with the member's last output behind it, when there is one.
/// Why a member that answers ready was not taken as member `expected`; `None` when readiness is what it lacked.
fn identity_refusal(seen: &Observed, expected: Uuid) -> Option<&'static str> {
    if seen.state != ObservedState::Running {
        return None;
    }
    match seen.reported_member {
        Some(reported) if reported.0 == expected => None,
        Some(_) => Some(": it answers ready with another member's id"),
        None => Some(
            ": it answers ready but reports no member id (check that its engine takes krishiv.server.memberId)",
        ),
    }
}

fn with_output(text: String, output: Option<&str>) -> String {
    match output {
        Some(output) if text.is_empty() => output.to_owned(),
        Some(output) => format!("{text}: {output}"),
        None => text,
    }
}

/// What the backend saw of a member's object, with a missing or foreign object read as ended.
fn seen(r: Result<Observed, BackendError>) -> Result<Observed, BackendError> {
    match r {
        Err(BackendError::NotFound(_) | BackendError::ForeignRef { .. }) => Ok(Observed {
            state: ObservedState::Absent,
            address: None,
            client_endpoints: crate::backend::ClientEndpoints::default(),
            ready_at: None,
            finished_at: None,
            reported_member: None,
            writer_lost: None,
            last_output: None,
        }),
        other => other,
    }
}

impl<B, S, C> Executor<'_, B, S, C>
where
    B: ComputeBackend,
    S: Specs,
    C: Fn() -> Timestamp + Send + Sync,
{
    /// Runs one pass over one due compute.
    ///
    /// # Errors
    /// The database. The claim then lapses after its lease and another pass plans again.
    pub async fn run(&self) -> Result<Outcome, StoreError> {
        Ok(self.run_timed().await?.0)
    }

    /// [`run`](Self::run), and when the compute is due again if that is worth waking the loop for before its timer:
    /// a start is on its way ([`starting`]).
    pub(crate) async fn run_timed(&self) -> Result<(Outcome, Option<Timestamp>), StoreError> {
        let now = (self.clock)();
        let Some(claim) = claims::claim(self.store, self.holder, now, LEASE).await? else {
            return Ok((Outcome::Idle, None));
        };
        let key = claim.key;
        let Some(mut f) = self.fence(&claim).await? else {
            return Ok((Outcome::Lost(key), None));
        };
        let Some(mut snap) = f.snapshot(now).await? else {
            f.finish(after(now, TIMER)).await?;
            return Ok((Outcome::Gone(key), None));
        };
        if self.policy.router_on {
            let ask = self.specs.wanted_engine_version(&key, &snap.compute);
            snap.wanted_engine = tokio::time::timeout(ACTIVITY_BOUND, ask)
                .await
                .ok()
                .flatten();
            snap.wanted_trust = self.specs.admin_trust();
        }
        let plan = reconcile::plan(&snap, now, &self.policy);
        // In the transaction that read the snapshot: the claim row is held, so no start path wrote since.
        for a in &plan.actions {
            if let Action::ClearAsked(cause) = a {
                f.clear_asked(*cause).await?;
            }
        }
        // An entry with no start behind it any more (the compute was stopped or deleted while it waited): a restore
        // has no deadline, so nothing else would end it.
        let freed = snap.start_turn.is_some()
            && !snap.starts()
            && !snap.waits()
            && !plan.keeps_slot
            && f.release_slot().await?;
        f.commit().await?;
        if freed {
            self.wake_next(&key).await?;
        }
        // A pass that died between the admission and this write left it.
        if snap.compute.desired == DesiredState::Running {
            self.admitted(&key, &snap).await;
        }
        let (mut queued, mut due_now) = (false, false);
        let mut soon: Option<SignedDuration> = None;
        // A draining member's step goes last, so a start asked during the drain is inserted first.
        let draining = |a: &&Action| match a {
            Action::Stop { drain, .. } => *drain,
            Action::Observe(id) => snap
                .members
                .iter()
                .any(|m| m.id == *id && m.state == MemberState::Draining),
            _ => false,
        };
        let first = plan.actions.iter().filter(|a| !draining(a));
        // The plan puts every `Observe` before `IdleStop`, so the polls of this pass are known when it comes.
        let mut idle_confirmed = true;
        for a in first.chain(plan.actions.iter().filter(draining)) {
            if *a == Action::IdleStop && !idle_confirmed {
                continue;
            }
            match self.act(&claim, &snap, *a).await? {
                Step::Next => {}
                Step::NotIdle => idle_confirmed = false,
                Step::Queued => queued = true,
                Step::DueNow => due_now = true,
                Step::Soon(by) => soon = Some(soon.map_or(by, |s| s.min(by))),
                Step::Lost => return Ok((Outcome::Lost(key), None)),
            }
        }
        let Some(f) = self.fence(&claim).await? else {
            return Ok((Outcome::Lost(key), None));
        };
        let due = next_pass(&plan, queued, due_now, now);
        // From now, not from the pass's begin: a backend may take its time to start a member.
        let soon = soon.map(|by| after((self.clock)(), by));
        f.finish(soon.map_or(due, |at| at.min(due))).await?;
        Ok((Outcome::Done(key), soon))
    }

    /// Makes the computes due whose turn in the start queue has come, after the commit that gave a slot back (a claim
    /// row may not be locked under the admission row). One transaction each, so two passes that free slots at once
    /// and pick the same computes hold one claim row at a time. One lost on the way is found by the timer.
    async fn wake_next(&self, own: &ComputeKey) -> Result<(), StoreError> {
        crate::start::wake_next(self.store, (self.clock)(), Some(own)).await
    }

    async fn fence(&self, claim: &ComputeClaim) -> Result<Option<Fenced>, StoreError> {
        claims::fence(self.store, claim, (self.clock)(), LEASE).await
    }

    /// Runs `call` while renewing the lease every [`TIMER`]. `None` when a renewal was refused: the claim is lost,
    /// and `call` is dropped unfinished (every backend call is idempotent, so the new holder repeats it).
    async fn guarded<T>(
        &self,
        claim: &ComputeClaim,
        call: impl Future<Output = T>,
    ) -> Result<Option<T>, StoreError> {
        let mut call = pin!(call);
        loop {
            let tick = tokio::time::sleep(std_duration(TIMER));
            tokio::select! {
                out = &mut call => return Ok(Some(out)),
                () = tick => {
                    let Some(f) = self.fence(claim).await? else {
                        return Ok(None);
                    };
                    f.commit().await?;
                }
            }
        }
    }

    async fn act(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        action: Action,
    ) -> Result<Step, StoreError> {
        let member = |id: Uuid| snap.members.iter().find(|m| m.id == id);
        match action {
            // Run in the snapshot's transaction.
            Action::ClearAsked(_) => Ok(Step::Next),
            Action::Insert { cause } => self.insert(claim, snap, cause).await,
            Action::TakeSlot { cause } => self.take_slot(claim, cause).await,
            Action::CrashLoop => {
                let message = format!(
                    "stopped after {} crash restarts within {} minutes",
                    self.policy.crash_restarts,
                    claims::RECENT.as_mins()
                );
                self.crash_loop(claim, snap, &message).await
            }
            Action::UserWaitLoop => {
                let message = self.user_wait_loop_message(snap);
                self.crash_loop(claim, snap, &message).await
            }
            Action::WriterLossLoop => {
                let message = format!(
                    "stopped after {} members ended by their log writer's loss within {} minutes: the log writer \
                     is the cause",
                    self.policy.writer_losses,
                    claims::RECENT.as_mins()
                );
                self.crash_loop(claim, snap, &message).await
            }
            Action::IdleStop => self.idle_stop(claim, snap).await,
            Action::StartBeside => self.start_beside(claim, snap).await,
            Action::Test { new, old } => match (member(new), member(old)) {
                (Some(new), Some(old)) => self.test_and_switch(claim, snap, new, old).await,
                _ => Ok(Step::Next),
            },
            Action::ResumeOld(id) => match member(id) {
                Some(m) => self.resume_old(claim, snap, m).await,
                None => Ok(Step::Next),
            },
            Action::Launch(id) => match member(id) {
                Some(m) => self.launch(claim, snap, m).await,
                None => Ok(Step::Next),
            },
            Action::Observe(id) => match member(id) {
                Some(m) => Ok(self.observed(m, self.observe(claim, snap, m).await?)),
                None => Ok(Step::Next),
            },
            Action::RenewToken(id) => match member(id) {
                Some(m) => self.renew_token(claim, snap, m).await,
                None => Ok(Step::Next),
            },
            Action::RenewTrust(id) => match member(id) {
                Some(m) => self.renew_trust(claim, snap, m).await,
                None => Ok(Step::Next),
            },
            Action::ApplyGroups(id) => match member(id) {
                Some(m) => self.apply_groups(claim, snap, m).await,
                None => Ok(Step::Next),
            },
            Action::TimeOut(id) => match member(id) {
                Some(m) => self.time_out(claim, snap, m).await,
                None => Ok(Step::Next),
            },
            Action::Stop { member: id, drain } => match member(id) {
                Some(m) if drain => self.drain(claim, snap, m).await,
                Some(m) => self.stop_now(claim, snap, m).await,
                None => Ok(Step::Next),
            },
            Action::Remove(id) => match member(id) {
                Some(m) => self.remove(claim, m).await,
                None => Ok(Step::Next),
            },
            Action::FreeUser(id) => match member(id) {
                Some(m) => self.free_user(claim, snap, m).await,
                None => Ok(Step::Next),
            },
            Action::Orphan(id) => match member(id) {
                Some(m) => self.orphan(claim, snap, m).await,
                None => Ok(Step::Next),
            },
            Action::EndOperation { operation, end } => {
                let outcome = match end {
                    OperationEnd::Succeeded => OpOutcome::Succeeded(None),
                    OperationEnd::QueueTimeout => EndedAs::Timeout.outcome(),
                    OperationEnd::Cancelled => OpOutcome::Cancelled,
                    OperationEnd::Failed { member: id } => {
                        OpOutcome::Failed(operations::start_failed(
                            member(id).and_then(|m| m.state_reason.as_deref()),
                        ))
                    }
                };
                self.end_operation(claim, snap, operation, &outcome).await
            }
        }
    }

    async fn end_operation(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        operation: Uuid,
        outcome: &OpOutcome,
    ) -> Result<Step, StoreError> {
        let fence = operations::EndFence {
            holder: claim.holder,
            epoch: claim.epoch,
            generation: snap.compute.generation,
            queued: snap.waits(),
        };
        Ok(
            match operations::end(self.store, &claim.key, fence, operation, outcome).await? {
                operations::EndAnswer::Ended => Step::Next,
                operations::EndAnswer::Moved => Step::DueNow,
                operations::EndAnswer::Lost => Step::Lost,
            },
        )
    }

    /// The asked start's `turn` of the queue is over with no slot (K2.2): its `:start` ends, then the start is void.
    /// In this order, so a pass that dies in between is repeated; a request that revived the entry meanwhile ended the
    /// operation itself and keeps its own turn ([`crate::start::start_in`]), and one that attached keeps the entry
    /// ([`Fenced::end_turn`]).
    async fn turn_over(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        why: EndedAs,
        turn: i64,
    ) -> Result<Step, StoreError> {
        if let Some(op) = snap.operation
            && op.kind == Some(OperationKind::Start)
        {
            match self
                .end_operation(claim, snap, op.id, &why.outcome())
                .await?
            {
                Step::Lost => return Ok(Step::Lost),
                // A new ask, or this pass ended it at its own deadline: the next pass plans again.
                Step::DueNow => return Ok(Step::DueNow),
                _ => {}
            }
        }
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        let now = (self.clock)();
        let ended = f.end_turn(why, turn, now).await?;
        // Revived meanwhile, it may have got its slot in this transaction.
        let waited = if ended { None } else { f.waited(now).await? };
        f.commit().await?;
        self.count_wait(waited);
        Ok(if ended { Step::Next } else { Step::DueNow })
    }

    /// Asks the slot of the member that replaces a running one. With it the next pass, due at once, stops the old one.
    async fn take_slot(&self, claim: &ComputeClaim, cause: StartCause) -> Result<Step, StoreError> {
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        let now = (self.clock)();
        let admitted = f.take_slot(cause, now).await?;
        let waited = if admitted { f.waited(now).await? } else { None };
        f.commit().await?;
        self.count_wait(waited);
        Ok(if admitted { Step::DueNow } else { Step::Queued })
    }

    async fn insert(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        cause: StartCause,
    ) -> Result<Step, StoreError> {
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        let id = Uuid::now_v7();
        let now = (self.clock)();
        let turn = if snap.waits() {
            f.admit_asked(now).await?
        } else if f.take_slot(cause, now).await? {
            Turn::Admitted
        } else {
            Turn::Waits
        };
        if turn != Turn::Admitted {
            f.commit().await?;
            return match turn {
                Turn::Over(why, turn) => self.turn_over(claim, snap, why, turn).await,
                Turn::Moved => Ok(Step::DueNow),
                Turn::Admitted | Turn::Waits => Ok(Step::Queued),
            };
        }
        f.insert_member(
            &NewMember {
                id,
                size: snap.compute.size.clone(),
                start_cause: cause,
                accepts_new: true,
                admin_trust: self.specs.admin_trust(),
                created_at: now,
            },
            snap.asked,
        )
        .await?;
        f.event(
            &snap.compute.name,
            Some(id),
            "MemberCreated",
            &format!("member created ({cause})"),
            now,
        )
        .await?;
        let waited = f.waited(now).await?;
        f.commit().await?;
        self.count_wait(waited);
        self.admitted(&claim.key, snap).await;
        Ok(Step::Soon(SignedDuration::ZERO))
    }

    /// Counts the wait of a start that got its slot, once the transaction that gave it is committed.
    fn count_wait(&self, waited: Option<(&'static str, Duration)>) {
        if let Some((class, waited)) = waited {
            self.metrics.start_admitted(class, waited);
        }
    }

    /// The operation of a start that waited says so no longer ([`operations::admitted`]). It is a text only, so a failure
    /// is logged and does not hold up the start; the next pass writes it again.
    async fn admitted(&self, key: &ComputeKey, snap: &Snapshot) {
        if let Some(op) = snap.operation
            && op.queued
            && let Err(e) = operations::admitted(self.store, key, op.id).await
        {
            tracing::warn!(cause = %krishiv_platform_api::store_cause(&e), "the progress of an admitted start");
        }
    }

    /// The `CrashLoop` event's text after [`Policy::user_waits`] timed-out waits: the range and the users of the
    /// compute's final members still being freed.
    fn user_wait_loop_message(&self, snap: &Snapshot) -> String {
        let freeing: Vec<String> = snap
            .members
            .iter()
            .filter(|m| m.state.is_final() && m.frees_user())
            .filter_map(|m| m.local_uid.map(|uid| uid.to_string()))
            .collect();
        let why = format!(
            "stopped after {} timed-out waits for a user within {} minutes; {}",
            self.policy.user_waits,
            claims::RECENT.as_mins(),
            if freeing.is_empty() {
                "no user is being freed now".to_owned()
            } else {
                format!("still being freed: {}", freeing.join(", "))
            }
        );
        match self.local_users {
            Some(range) => users_message(range, &why),
            None => format!("compute.local_users: {why}"),
        }
    }

    async fn crash_loop(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        message: &str,
    ) -> Result<Step, StoreError> {
        let causes = self.specs.refusal_causes(&claim.key).await?;
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        let step = self
            .stop_compute(&mut f, snap, StopReason::CrashLoop, causes)
            .await?;
        if step == Step::Next {
            f.event(
                &snap.compute.name,
                None,
                "CrashLoop",
                message,
                (self.clock)(),
            )
            .await?;
        }
        f.commit().await?;
        Ok(step)
    }

    /// The idle stop: the compute is stopped with `IdleStop` (wakeable), written against the snapshot's
    /// generation, so any change to the compute since the read (a person's stop, an edit of its idle timeout) wins
    /// and the stop is not written; the next pass drains its members. Auto's value leaves the generation alone, so
    /// the timeout in effect is read again in the fence and the members are checked against that one: a raise by
    /// Auto since the snapshot keeps a compute running that the snapshot's shorter timeout would have stopped. No start can be asked in between that this
    /// would override: a start is asked only when no member takes new sessions (`crate::start`), and an idle stop
    /// is planned only while one does.
    ///
    /// The plan was made from the snapshot, before this pass's polls: in the fence the members are read again, and
    /// the stop is written only when every live member that takes new sessions is still `running` with a window
    /// older than the timeout (a poll of this pass that answered busy, a later session or a crash wins; Fable
    /// 7f9a3e3 finding 1). The pass's loop also leaves the stop out when a poll of this pass did not answer idle.
    async fn idle_stop(&self, claim: &ComputeClaim, snap: &Snapshot) -> Result<Step, StoreError> {
        if snap.compute.idle_timeout.is_none() {
            return Ok(Step::Next);
        }
        let causes = self.specs.refusal_causes(&claim.key).await?;
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        let Some(timeout) = f.idle_timeout().await? else {
            f.commit().await?;
            return Ok(Step::Next);
        };
        if !f.all_idle(timeout, (self.clock)()).await? {
            f.commit().await?;
            return Ok(Step::Next);
        }
        let step = self
            .stop_compute(&mut f, snap, StopReason::IdleStop, causes)
            .await?;
        if step == Step::Next {
            let after = timeout.as_secs();
            f.event(
                &snap.compute.name,
                None,
                "IdleStop",
                &format!("stopped after {after} s with no query"),
                (self.clock)(),
            )
            .await?;
        }
        f.commit().await?;
        Ok(step)
    }

    async fn stop_compute(
        &self,
        f: &mut Fenced,
        snap: &Snapshot,
        reason: StopReason,
        mut causes: RefusalCauses,
    ) -> Result<Step, StoreError> {
        causes.deleted = snap.compute.deleted;
        causes.stop_reason = Some(reason);
        if f.stop_compute(snap.compute.generation, reason, start_refusal(&causes))
            .await?
        {
            Ok(Step::Next)
        } else {
            Ok(Step::DueNow)
        }
    }

    /// Creates the pending member's object (unless the reference is already written), writes the reference, then
    /// starts it. A retryable error leaves the member pending; any other fails its start.
    async fn launch(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Step, StoreError> {
        // The path is chosen when the object is made; one already made keeps the stored path it was made with.
        let chosen = m.backend_ref.is_none().then(|| MemberRow {
            act_as_path: self.specs.act_as_path(),
            ..m.clone()
        });
        let m = chosen.as_ref().unwrap_or(m);
        let spec = self.specs.member_spec(&claim.key, &snap.compute, m);
        let Some(spec) = self.guarded(claim, spec).await? else {
            return Ok(Step::Lost);
        };
        let mut spec = match spec {
            Ok(s) => s,
            Err(e) => {
                // A member that waited for a user and now has no spec waits for the spec, not a user: it is no
                // longer a waiter a freed user is kept for, and its timeout is its start's.
                let waiting = StateReason::LocalUserFreeing.as_str();
                if e.is_retryable()
                    && m.local_uid.is_none()
                    && m.state_reason.as_deref() == Some(waiting)
                {
                    let Some(mut f) = self.fence(claim).await? else {
                        return Ok(Step::Lost);
                    };
                    let mut row = m.clone();
                    row.state_reason = None;
                    f.update_member(&row, (self.clock)()).await?;
                    f.commit().await?;
                }
                return self.start_error(claim, snap, m, &e).await;
            }
        };
        let mut row = m.clone();
        if self.local_users.is_some() && row.local_uid.is_none() && row.backend_ref.is_some() {
            // The object was created before `compute.local_users` was set: it runs as `platformd`'s user, so a
            // user given now would be recorded for a member that does not run as it. The start fails with the
            // reason; a new member gets its user before its object.
            return self
                .start_error(
                    claim,
                    snap,
                    m,
                    &BackendError::Invalid {
                        reason: "the member's object was created before compute.local_users was set, so it \
                                 has no user of the range: a new start is a new member"
                            .into(),
                    },
                )
                .await;
        }
        if let Some(range) = self.local_users
            && row.local_uid.is_none()
        {
            match self.take_user(claim, snap, &row, range).await? {
                Ok(uid) => {
                    row.local_uid = Some(uid);
                    row.state_reason = None;
                }
                Err(step) => return Ok(step),
            }
        }
        // The member's user, from its row alone (never from `Specs`).
        spec.run_as = row.local_uid;
        if row.backend_ref.is_none() {
            let Some(made) = self.guarded(claim, self.backend.create(&spec)).await? else {
                return Ok(Step::Lost);
            };
            let r = match made {
                Ok(r) => r,
                Err(e) => return self.start_error(claim, snap, &row, &e).await,
            };
            let Some(mut f) = self.fence(claim).await? else {
                return Ok(Step::Lost);
            };
            row.backend_ref = Some(r);
            row.engine_version = Some(spec.engine_version.clone());
            f.update_member(&row, (self.clock)()).await?;
            // What `create` wrote, so the first pass that sees the member running sends no reload.
            f.trust_renewed(row.id, &spec.trust.version(), None).await?;
            starting::engine_told(&mut f, snap, &row, (self.clock)()).await?;
            f.commit().await?;
        }
        let Some(r) = row.backend_ref.clone() else {
            return Ok(Step::Next);
        };
        if self.backend.capabilities().start_stop {
            let Some(started) = self.guarded(claim, self.backend.start(&r)).await? else {
                return Ok(Step::Lost);
            };
            if let Err(e) = started {
                return self.start_error(claim, snap, &row, &e).await;
            }
        }
        row.started_at = Some((self.clock)());
        let (event, text) = (MemberEvent::BackendAccepted, "start accepted");
        let step = self
            .commit_event(claim, snap, &row, event, None, text)
            .await?;
        Ok(starting::soon(step, starting::FIRST_CHECK))
    }

    /// Gives a pending member its user of `compute.local_users` in its own fence: the user, or the step the pass
    /// ends on. With none free, the member waits (`pending`, `local_user_freeing`) while a final member of its
    /// own compute still holds one, and otherwise fails at once with `local_users_exhausted`; the wait is
    /// bounded by the start timeout ([`Self::time_out`]). A member that waited and gets its user ends the wait in
    /// the same fence: no reason on its row, and an event that is newer than the one of the wait.
    async fn take_user(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
        range: &UserRange,
    ) -> Result<Result<u32, Step>, StoreError> {
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Err(Step::Lost));
        };
        if let Some(uid) = f.take_local_uid(m.id, range).await? {
            if m.state_reason.as_deref() == Some(StateReason::LocalUserFreeing.as_str()) {
                let mut row = m.clone();
                row.state_reason = None;
                f.update_member(&row, (self.clock)()).await?;
                let text = "a user of compute.local_users is free; the start goes on";
                f.event(
                    &snap.compute.name,
                    Some(m.id),
                    USER_TAKEN,
                    text,
                    (self.clock)(),
                )
                .await?;
            }
            f.commit().await?;
            return Ok(Ok(uid));
        }
        if f.local_user_freeing().await? {
            let waiting = StateReason::LocalUserFreeing.as_str();
            if m.state_reason.as_deref() != Some(waiting) {
                let mut row = m.clone();
                row.state_reason = Some(waiting.to_owned());
                f.update_member(&row, (self.clock)()).await?;
                let why = "every user of compute.local_users is taken; one of this compute's is being freed";
                f.start_waits(&snap.compute.name, m.id, why, (self.clock)())
                    .await?;
                f.commit().await?;
            }
            return Ok(Err(Step::Next));
        }
        drop(f);
        let message = users_message(range, "no user of the range is free");
        self.commit_event(
            claim,
            snap,
            m,
            MemberEvent::LocalUsersExhausted,
            None,
            &message,
        )
        .await
        .map(Err)
    }

    async fn observe(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Step, StoreError> {
        let Some(r) = m.backend_ref.clone() else {
            return self.no_object(claim, snap, m).await;
        };
        let Some(seen_now) = self.guarded(claim, self.backend.observe(&r)).await? else {
            return Ok(Step::Lost);
        };
        let Ok(o) = seen(seen_now) else {
            // Unavailable (or a backend that cannot tell): the next pass looks again.
            return Ok(Step::Next);
        };
        let alive = o.state.is_alive();
        let event = match (m.state, o.state) {
            (MemberState::Draining, _) => return self.drain_step(claim, snap, m, &r, &o).await,
            (MemberState::Starting, ObservedState::Running) => MemberEvent::Ready {
                member_id_matches: o.reported_member.is_some_and(|r| r.0 == m.id),
            },
            // Not started yet (a backend whose status lags its `start`): the start timeout bounds it.
            (MemberState::Starting, ObservedState::Created) => return Ok(Step::Next),
            (MemberState::Starting | MemberState::Running, _)
                if !alive && o.writer_lost.is_some() =>
            {
                MemberEvent::WriterLost
            }
            (MemberState::Starting, _) if !alive => MemberEvent::StartFailed,
            (MemberState::Running, _) if alive => return self.mark_seen(claim, snap, m).await,
            (MemberState::Running, _) => MemberEvent::Crashed,
            _ => return Ok(Step::Next),
        };
        let message = match o.writer_lost {
            Some(lost) if event == MemberEvent::WriterLost => writer_lost_text(m, lost),
            _ => exit_text(&o),
        };
        self.commit_event(claim, snap, m, event, Some(&o), &message)
            .await
    }

    /// `last_seen_at` of a member an observation saw alive and its idle window, in its own fence. The activity is
    /// asked before the fence: no transaction is open while the engine answers.
    async fn mark_seen(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Step, StoreError> {
        let idle = if m.state != MemberState::Running || !m.accepts_new {
            IdleMark::Keep
        } else if snap.compute.idle_timeout.is_none() {
            IdleMark::Busy
        } else {
            // Under `guarded`, as every other call out of the pass, and bounded: a loaded engine that answers late
            // must not let the lease lapse nor hold the loop (Fable 7f9a3e3 finding 2). Late reads as an error.
            let poll = tokio::time::timeout(
                ACTIVITY_BOUND,
                self.specs.activity(&claim.key, &snap.compute, m),
            );
            let Some(answer) = self.guarded(claim, poll).await? else {
                return Ok(Step::Lost);
            };
            match answer {
                Ok(Ok(Activity::Busy)) => IdleMark::Busy,
                Ok(Ok(Activity::Idle { newest_session })) => IdleMark::Idle { newest_session },
                Ok(Err(_)) | Err(_) => IdleMark::Keep,
            }
        };
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        f.seen(m.id, (self.clock)(), idle).await?;
        f.commit().await?;
        // Only an idle answer lets this pass idle-stop the compute; a member that does not take new sessions
        // (draining) has no say.
        let polled = m.state == MemberState::Running && m.accepts_new;
        Ok(match idle {
            IdleMark::Idle { .. } => Step::Next,
            _ if polled => Step::NotIdle,
            _ => Step::Next,
        })
    }

    /// Writes a fresh token to the member's file, then its mint time. The time is read before the token is minted,
    /// so it is never later than the token's own. A failure, or a crash before the time is written, only renews
    /// again on the next pass. The claim is checked again between the mint and the write: a pass that stood still
    /// meanwhile must not put an old token over the new holder's.
    async fn renew_token(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Step, StoreError> {
        let Some(r) = &m.backend_ref else {
            return Ok(Step::Next);
        };
        let at = (self.clock)();
        let mint = tokio::time::timeout(
            ACTIVITY_BOUND,
            self.specs.member_token(&claim.key, &snap.compute, m),
        );
        let Some(minted) = self.guarded(claim, mint).await? else {
            return Ok(Step::Lost);
        };
        let Ok(Ok(token)) = minted else {
            return Ok(Step::Next);
        };
        let Some(f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        f.commit().await?;
        let write = self.backend.renew_token(r, &token);
        let Some(written) = self.guarded(claim, write).await? else {
            return Ok(Step::Lost);
        };
        if written.is_err() {
            // Unavailable, or the object is gone: the observation of this pass or the next decides that.
            return Ok(Step::Next);
        }
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        f.token_renewed(m.id, at).await?;
        f.commit().await?;
        Ok(Step::Next)
    }

    /// Writes the current trust material to the member's files and has the engine reload it when its version is not
    /// the stored one, then stamps the version and the token's mint time (the material carries a fresh token). The
    /// cheap version is asked first; the material, which signs a token, only on a difference. The stamp is the
    /// written material's own version, so a change between the two calls is renewed again next pass. Same guards as
    /// [`Self::renew_token`]: each call bounded, the claim checked between the read and the write, a failure tried
    /// again on the next pass.
    async fn renew_trust(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Step, StoreError> {
        let Some(r) = &m.backend_ref else {
            return Ok(Step::Next);
        };
        let ask = tokio::time::timeout(
            ACTIVITY_BOUND,
            self.specs.trust_version(&claim.key, &snap.compute, m),
        );
        let Some(asked) = self.guarded(claim, ask).await? else {
            return Ok(Step::Lost);
        };
        let Ok(Ok(current)) = asked else {
            return Ok(Step::Next);
        };
        if m.trust_version.as_deref() == Some(current.as_str()) {
            return Ok(Step::Next);
        }
        let at = (self.clock)();
        let make = tokio::time::timeout(
            ACTIVITY_BOUND,
            self.specs.member_trust(&claim.key, &snap.compute, m),
        );
        let Some(made) = self.guarded(claim, make).await? else {
            return Ok(Step::Lost);
        };
        let Ok(Ok(material)) = made else {
            return Ok(Step::Next);
        };
        let Some(f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        f.commit().await?;
        let write = self.backend.update_trust(r, &material);
        let Some(written) = self.guarded(claim, write).await? else {
            return Ok(Step::Lost);
        };
        if written.is_err() {
            // Unavailable, or the object is gone: the observation of this pass or the next decides that.
            return Ok(Step::Next);
        }
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        f.trust_renewed(m.id, &material.version(), Some(at)).await?;
        f.commit().await?;
        Ok(Step::Next)
    }

    /// A live member past `pending` with no object reference: nothing runs it.
    async fn no_object(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Step, StoreError> {
        let event = match m.state {
            MemberState::Starting | MemberState::Queued => MemberEvent::StartFailed,
            MemberState::Running | MemberState::Draining => MemberEvent::Crashed,
            _ => return Ok(Step::Next),
        };
        self.commit_event(claim, snap, m, event, None, "no backend object")
            .await
    }

    async fn time_out(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Step, StoreError> {
        let mut output = None;
        let mut identity = None;
        if let Some(r) = &m.backend_ref {
            // Before the stop: a member that was ready all along and was refused on its report says why.
            let Some(before) = self.guarded(claim, self.backend.observe(r)).await? else {
                return Ok(Step::Lost);
            };
            identity = before.ok().and_then(|o| identity_refusal(&o, m.id));
            let ended = async {
                let _ = self.backend.stop(r, Duration::ZERO).await;
                // What it wrote while it was not ready; a backend that cannot tell leaves the reason without it.
                self.backend.observe(r).await.ok()
            };
            let Some(seen) = self.guarded(claim, ended).await? else {
                return Ok(Step::Lost);
            };
            output = seen.and_then(|o| o.last_output);
        }
        // Only a member that waited for a user (`take_user` wrote the reason before its first wait): a `starting`
        // member launched before the range was set, or a `pending` one whose spec never resolved, timed out on
        // its start, not on the range.
        if let Some(range) = self.local_users
            && m.state == MemberState::Pending
            && m.local_uid.is_none()
            && m.state_reason.as_deref() == Some(StateReason::LocalUserFreeing.as_str())
        {
            let message = users_message(
                range,
                &format!(
                    "no user of the range was freed within {} s",
                    self.policy.start_timeout.as_secs()
                ),
            );
            return self
                .commit_event(
                    claim,
                    snap,
                    m,
                    MemberEvent::LocalUsersExhausted,
                    None,
                    &message,
                )
                .await;
        }
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        let waited = f.start_wait(m.id).await?;
        drop(f);
        let message = with_output(
            format!(
                "not ready within {} s{}{}",
                self.policy.start_timeout.as_secs(),
                identity.unwrap_or_default(),
                waited.map_or_else(String::new, |why| format!(": {why}"))
            ),
            output.as_deref(),
        );
        self.commit_event(claim, snap, m, MemberEvent::StartTimedOut, None, &message)
            .await
    }

    /// Stops a member that serves nothing yet: the backend's stop with no grace, then `Stop`. The object is
    /// deleted by the next pass's `Remove`.
    async fn stop_now(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Step, StoreError> {
        if let Some(r) = &m.backend_ref
            && self
                .guarded(claim, self.backend.stop(r, Duration::ZERO))
                .await?
                .is_none()
        {
            return Ok(Step::Lost);
        }
        self.commit_event(claim, snap, m, MemberEvent::Stop, None, "stopped")
            .await
    }

    /// Stops a running member with a drain: `draining` first (it refuses new sessions, and the router reads it),
    /// then the backend's graceful stop ([`ComputeBackend::signal_stop`]), which is the engine's drain (E20: on
    /// `local` the `SIGTERM` the engine drains on).
    async fn drain(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Step, StoreError> {
        let step = self
            .commit_event(claim, snap, m, MemberEvent::Stop, None, "draining")
            .await?;
        if step != Step::Next {
            return Ok(step);
        }
        let Some(r) = m.backend_ref.clone() else {
            return Ok(Step::Next);
        };
        let mut row = m.clone();
        row.state = MemberState::Draining;
        row.accepts_new = false;
        row.state_reason = None;
        row.updated_at = (self.clock)();
        self.send_stop(claim, snap, &row, &r).await
    }

    /// What is left of the drain's grace, counted from the member's move into `draining` (its `updated_at`, which
    /// no write during the drain moves).
    fn grace_left(&self, m: &MemberRow) -> SignedDuration {
        after(m.updated_at, self.policy.drain_grace).duration_since((self.clock)())
    }

    /// Delivers the graceful stop ([`ComputeBackend::signal_stop`], which answers once it is delivered and waits
    /// for no grace), so a pass never waits out a drain. Delivered: recorded ([`STOP_SENT`]) and never sent again.
    /// Retryable: the next pass sends it. Refused for good (a backend with no graceful stop): an event, and it is
    /// recorded as sent, so the member is killed at the grace's end. No object: the next observation ends it.
    async fn send_stop(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
        r: &BackendRef,
    ) -> Result<Step, StoreError> {
        let Some(answer) = self.guarded(claim, self.backend.signal_stop(r)).await? else {
            return Ok(Step::Lost);
        };
        match answer {
            Ok(()) => self.note_drain(claim, snap, m, STOP_SENT, None).await,
            Err(e) if e.is_retryable() => Ok(Step::Next),
            Err(BackendError::NotFound(_) | BackendError::ForeignRef { .. }) => Ok(Step::DueNow),
            Err(e) => {
                let message = format!("no graceful stop ({e}): killed at the grace's end");
                self.note_drain(claim, snap, m, STOP_SENT, Some(&message))
                    .await
            }
        }
    }

    /// Writes how far the member's stop went, with an event when `message` is given.
    async fn note_drain(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
        word: &str,
        message: Option<&str>,
    ) -> Result<Step, StoreError> {
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        f.note_drain(m.id, word).await?;
        if let Some(message) = message {
            f.event(
                &snap.compute.name,
                Some(m.id),
                "MemberStopRefused",
                message,
                (self.clock)(),
            )
            .await?;
        }
        f.commit().await?;
        Ok(Step::Next)
    }

    /// A draining member's pass: an ended process is `Drained`; a live one is seen, and gets the graceful stop
    /// when none was delivered yet, or the stop with no grace once the grace is over (the backend kills it). A kill
    /// refused for good is recorded once ([`KILL_REFUSED`], an event) and retried on the timer; a kill that ended it (or
    /// found it gone) makes the member due now, so the next observation writes `Drained`.
    async fn drain_step(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
        r: &BackendRef,
        o: &Observed,
    ) -> Result<Step, StoreError> {
        if !o.state.is_alive() {
            // A member `observe` ended because its log writer was gone is a writer loss, not a clean drain
            // (`sandboxes.md` 6.4; Fable 11fded480, finding 3).
            let (event, message) = match o.writer_lost {
                Some(lost) => (MemberEvent::WriterLost, writer_lost_text(m, lost)),
                None => (MemberEvent::Drained, "drained".to_owned()),
            };
            return self
                .commit_event(claim, snap, m, event, Some(o), &message)
                .await;
        }
        if self.mark_seen(claim, snap, m).await? == Step::Lost {
            return Ok(Step::Lost);
        }
        let word = m.state_reason.as_deref();
        if !matches!(word, Some(STOP_SENT | KILL_REFUSED)) {
            return self.send_stop(claim, snap, m, r).await;
        }
        if self.grace_left(m).is_positive() {
            return Ok(Step::Next);
        }
        let Some(killed) = self
            .guarded(claim, self.backend.stop(r, Duration::ZERO))
            .await?
        else {
            return Ok(Step::Lost);
        };
        match killed {
            // Ended (or gone since this pass's observation): the next pass's observation writes `Drained`.
            Ok(()) | Err(BackendError::NotFound(_) | BackendError::ForeignRef { .. }) => {
                Ok(Step::DueNow)
            }
            Err(e) if !e.is_retryable() && word != Some(KILL_REFUSED) => {
                let message = format!("the kill at the grace's end was refused: {e}");
                self.note_drain(claim, snap, m, KILL_REFUSED, Some(&message))
                    .await
            }
            _ => Ok(Step::Next),
        }
    }

    /// Deletes a final member's object (stop with no grace, then delete; an absent object is deleted) and forgets
    /// the reference. A failed call is retried by the next pass until [`reconcile::DELETE_BOUND`].
    ///
    /// On `local` the delete removes the member's directory, its `logs/` included: until the log collector ships
    /// them, a crashed member's own stderr goes with it, and its `MemberCrashed` event (exit status) is the record
    /// of why it ended.
    async fn remove(&self, claim: &ComputeClaim, m: &MemberRow) -> Result<Step, StoreError> {
        let Some(r) = &m.backend_ref else {
            return Ok(Step::Next);
        };
        let Some(stopped) = self
            .guarded(claim, self.backend.stop(r, Duration::ZERO))
            .await?
        else {
            return Ok(Step::Lost);
        };
        if stopped.as_ref().is_err_and(BackendError::is_retryable) {
            return Ok(Step::Next);
        }
        let Some(deleted) = self.guarded(claim, self.backend.delete(r)).await? else {
            return Ok(Step::Lost);
        };
        if !matches!(deleted, Ok(()) | Err(BackendError::NotFound(_))) {
            return Ok(Step::Next);
        }
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        // The delete ended the user's processes and removed its directory: its user is free in the same fence.
        f.forget_object(m.id).await?;
        f.free_local_uid(m.id, (self.clock)()).await?;
        f.commit().await?;
        Ok(Step::Next)
    }

    /// Frees the user of a final member with no object reference once the backend removed whatever its id left
    /// ([`ComputeBackend::delete_member`]: a `create` that failed after it made the user's directories, or whose
    /// answer was lost), so nothing on disk names the user when it is given out again. A failed removal is
    /// retried by the next pass until [`reconcile::DELETE_BOUND`], then the user is held back with the event an
    /// orphan gets.
    async fn free_user(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Step, StoreError> {
        let Some(deleted) = self
            .guarded(claim, self.backend.delete_member(&MemberId(m.id)))
            .await?
        else {
            return Ok(Step::Lost);
        };
        let failed = match deleted {
            Ok(()) | Err(BackendError::NotFound(_)) => None,
            Err(e) => Some(e),
        };
        let now = (self.clock)();
        let past_bound = m
            .updated_at
            .checked_add(reconcile::DELETE_BOUND)
            .is_ok_and(|bound| bound <= now);
        if failed.is_some() && !past_bound {
            return Ok(Step::Next);
        }
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        match failed {
            None => {
                f.free_local_uid(m.id, now).await?;
            }
            Some(e) => {
                if f.hold_back_local_uid(m.id).await? {
                    let uid = m.local_uid.map_or_else(String::new, |u| format!(" {u}"));
                    f.event(
                        &snap.compute.name,
                        Some(m.id),
                        "MemberObjectOrphaned",
                        &format!(
                            "what the {} backend holds for the member did not delete within {} minutes ({e}); \
                             its compute.local_users user{uid} is held back",
                            snap.compute.backend,
                            reconcile::DELETE_BOUND.as_mins()
                        ),
                        now,
                    )
                    .await?;
                }
            }
        }
        f.commit().await?;
        Ok(Step::Next)
    }

    /// Forgets the reference of an object that did not delete within the bound, with an event naming it:
    /// removing the object is then the orphan sweep's ([`crate::orphans`]).
    async fn orphan(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
    ) -> Result<Step, StoreError> {
        let Some(r) = &m.backend_ref else {
            return Ok(Step::Next);
        };
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        if f.forget_object(m.id).await? {
            let named = serde_json::Value::Object(r.as_object().clone());
            // Its processes may still run as its user: the user stays held until the orphan sweep.
            let held_back = match m.local_uid {
                Some(uid) if f.hold_back_local_uid(m.id).await? => {
                    format!("; its compute.local_users user {uid} is held back")
                }
                _ => String::new(),
            };
            f.event(
                &snap.compute.name,
                Some(m.id),
                "MemberObjectOrphaned",
                &format!(
                    "the {} object {named} did not delete within {} minutes{held_back}",
                    snap.compute.backend,
                    reconcile::DELETE_BOUND.as_mins()
                ),
                (self.clock)(),
            )
            .await?;
        }
        f.commit().await?;
        Ok(Step::Next)
    }

    /// Applies `event` to `m` in its own fence and commits. The refusal causes a compute stop needs are read
    /// before the fence, so no transaction waits on them.
    async fn commit_event(
        &self,
        claim: &ComputeClaim,
        snap: &Snapshot,
        m: &MemberRow,
        event: MemberEvent,
        observed: Option<&Observed>,
        message: &str,
    ) -> Result<Step, StoreError> {
        let stops = transition(m.state, event).is_ok_and(|t| t.changed && t.compute.is_some());
        let causes = if stops {
            Some(self.specs.refusal_causes(&claim.key).await?)
        } else {
            None
        };
        let Some(mut f) = self.fence(claim).await? else {
            return Ok(Step::Lost);
        };
        let step = self
            .apply(&mut f, snap, m, event, observed, message, causes)
            .await?;
        // The start is over, whichever way: last, since the admission row is one for the whole install.
        let over = m.state.is_starting()
            && transition(m.state, event).is_ok_and(|t| t.changed && !t.to.is_starting());
        if over
            && let Some(started) = m.started_at
            && let Ok(t) = transition(m.state, event)
        {
            let now = (self.clock)();
            let ready = observed.and_then(|o| o.ready_at).unwrap_or(now);
            // A start the backend accepted and did not finish in time is as slow as they come.
            let timed_out = t.reason == Some(StateReason::StartTimeout);
            if timed_out || t.to == MemberState::Running {
                let slow = timed_out || ready.duration_since(started) > self.policy.start_target;
                f.sample_start(slow, started, now).await?;
            }
        }
        let freed = over && f.release_slot().await?;
        f.commit().await?;
        if let Ok(t) = transition(m.state, event)
            && t.changed
            && t.to == MemberState::Failed
        {
            (self.on_failure)(&MemberFailure {
                key: claim.key,
                compute_name: &snap.compute.name,
                member_id: m.id,
                reason: t.reason.map_or("", StateReason::as_str),
                message,
            });
        }
        if freed {
            self.wake_next(&claim.key).await?;
        }
        Ok(step)
    }

    /// Applies `event` to `m` in `f`: the member's row, its interval, the compute row, an event, and the router's
    /// version when what the router reads changed. A transition the state does not allow writes nothing.
    #[expect(
        clippy::too_many_arguments,
        reason = "one call site, the fenced write of commit_event"
    )]
    async fn apply(
        &self,
        f: &mut Fenced,
        snap: &Snapshot,
        m: &MemberRow,
        event: MemberEvent,
        observed: Option<&Observed>,
        message: &str,
        causes: Option<RefusalCauses>,
    ) -> Result<Step, StoreError> {
        let Ok(t) = transition(m.state, event) else {
            return Ok(Step::Next);
        };
        if !t.changed {
            return Ok(Step::Next);
        }
        let now = (self.clock)();
        let Some(row) = moved_row(m, event, &t, observed, now) else {
            return Ok(Step::Next);
        };
        // A member that ended leaves work for the next pass at once: its object's removal, and the restart or
        // the crash policy's backoff, which the timer would otherwise delay.
        let mut step = if t.to.is_final() {
            Step::DueNow
        } else {
            Step::Next
        };
        match t.interval {
            IntervalEffect::None => {}
            IntervalEffect::Open => {
                let reason = first_bill_reason(row.start_cause, !row.accepts_new);
                f.open_interval(&OpenInterval {
                    member: &row,
                    compute_name: &snap.compute.name,
                    started_at: row.ready_at.unwrap_or(now),
                    billable: reason.billable(),
                    bill_reason: reason.as_str(),
                    first: Some(FirstInterval {
                        start_kind: billing::start_kind(row.start_cause, None).as_str(),
                        start_path: StartRoute::Cold.as_str(),
                    }),
                })
                .await?;
            }
            IntervalEffect::Close => {
                let start = row.ready_at.unwrap_or(Timestamp::MIN);
                // : a crash (a member found dead) closes at `last_seen_at`, never later; a drain at the
                // process's end as the backend saw it.
                let ended = if matches!(event, MemberEvent::Crashed | MemberEvent::WriterLost) {
                    m.last_seen_at.unwrap_or(start)
                } else {
                    observed.and_then(|o| o.finished_at).unwrap_or(now)
                };
                let word = match (t.reason, snap.compute.stop_reason) {
                    (Some(StateReason::Stopped), Some(stop)) => stop.as_str(),
                    (Some(reason), _) => reason.as_str(),
                    (None, _) => "stopped",
                };
                f.close_interval(m.id, ended.max(start), word).await?;
            }
        }
        if event == MemberEvent::ResumeServing {
            // The switch left the old member's drain on a `replace_overlap` row, which is not billed. It serves
            // again: that row ends now and a billable one opens, as the member's first did.
            if f.close_interval(m.id, now, "Resumed").await? {
                f.open_interval(&OpenInterval {
                    member: &row,
                    compute_name: &snap.compute.name,
                    started_at: now,
                    billable: true,
                    bill_reason: "normal",
                    first: None,
                })
                .await?;
            }
        }
        if let Some(ComputeEffect::StopCompute(reason)) = t.compute {
            let stopped = self
                .stop_compute(f, snap, reason, causes.unwrap_or_default())
                .await?;
            if stopped != Step::Next {
                step = Step::DueNow;
            } else {
                f.event(
                    &snap.compute.name,
                    None,
                    reason.as_str(),
                    "",
                    (self.clock)(),
                )
                .await?;
            }
        }
        f.update_member(&row, (self.clock)()).await?;
        let message = if message.is_empty() {
            t.reason.map_or("", StateReason::as_str)
        } else {
            message
        };
        f.event(
            &snap.compute.name,
            Some(m.id),
            event_word(event, t.to),
            message,
            now,
        )
        .await?;
        Ok(step)
    }
}

/// The member row after transition `t`, or `None` when the move is not made: `ResumeServing` on a member that
/// already has its graceful stop (the engine drains whatever is asked now). A draining member back to `running`
/// loses its drain word.
fn moved_row(
    m: &MemberRow,
    event: MemberEvent,
    t: &Transition,
    observed: Option<&Observed>,
    now: Timestamp,
) -> Option<MemberRow> {
    let signalled = matches!(m.state_reason.as_deref(), Some(STOP_SENT | KILL_REFUSED));
    if event == MemberEvent::ResumeServing && signalled {
        return None;
    }
    let mut row = m.clone();
    row.state = t.to;
    if t.to != m.state {
        // A new state opens no idle window of the old one's (a drain resumed to serving starts afresh).
        row.idle_since = None;
    }
    if m.state == MemberState::Draining && t.to == MemberState::Running {
        row.state_reason = None;
    }
    if let Some(reason) = t.reason {
        row.state_reason = Some(reason.as_str().to_owned());
    }
    if let Some(accepts) = t.accepts_new {
        row.accepts_new = accepts;
    }
    if let Some(o) = observed
        && o.state.is_alive()
    {
        row.address.clone_from(&o.address);
        row.client_endpoints = o.client_endpoints.clone();
        row.last_seen_at = Some(now);
    }
    if t.to == MemberState::Running {
        row.ready_at = Some(observed.and_then(|o| o.ready_at).unwrap_or(now));
    }
    Some(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_interval_is_billed_by_the_billing_rules() {
        assert_eq!(
            first_bill_reason(StartCause::CrashRestart, false).as_str(),
            "crash_restart"
        );
        for cause in StartCause::ALL {
            if cause != StartCause::CrashRestart {
                assert_eq!(
                    first_bill_reason(cause, false).as_str(),
                    "normal",
                    "{cause}"
                );
                // Beside a serving member: the time up to the switch is an overlap, not billed.
                let beside = first_bill_reason(cause, true);
                assert_eq!(beside.as_str(), "replace_overlap", "{cause}");
                assert!(!beside.billable());
            }
        }
    }

    #[test]
    fn a_negative_wait_is_no_wait() {
        assert_eq!(std_duration(SignedDuration::from_secs(-3)), Duration::ZERO);
        assert_eq!(
            std_duration(SignedDuration::from_secs(3)),
            Duration::from_secs(3)
        );
    }

    #[test]
    fn a_missing_or_foreign_object_reads_as_ended() {
        let id = crate::backend::MemberId(Uuid::from_u128(1));
        for e in [
            BackendError::NotFound(id),
            BackendError::ForeignRef { reason: "x".into() },
        ] {
            assert_eq!(seen(Err(e)).map(|o| o.state), Ok(ObservedState::Absent));
        }
        let down = BackendError::Unavailable { reason: "x".into() };
        assert_eq!(seen(Err(down.clone())), Err(down));
    }

    fn draining(word: Option<&str>) -> MemberRow {
        MemberRow {
            id: Uuid::from_u128(1),
            size: "small".to_owned(),
            state: MemberState::Draining,
            state_reason: word.map(str::to_owned),
            start_cause: StartCause::Start,
            accepts_new: false,
            address: None,
            engine_version: None,
            backend_ref: None,
            act_as_path: ActAsPath::MemberToken,
            client_endpoints: crate::backend::ClientEndpoints::default(),
            started_at: Some(Timestamp::UNIX_EPOCH),
            ready_at: Some(Timestamp::UNIX_EPOCH),
            last_seen_at: None,
            idle_since: None,
            token_minted_at: None,
            trust_version: None,
            groups_version: None,
            local_uid: None,
            local_uid_freed_at: None,
            local_uid_held_back: false,
            admin_trust: None,
            created_at: Timestamp::UNIX_EPOCH,
            updated_at: Timestamp::UNIX_EPOCH,
        }
    }

    #[test]
    fn resume_serving_is_refused_after_the_graceful_stop_and_clears_the_word_otherwise() {
        let now = Timestamp::UNIX_EPOCH;
        let resume = |m: &MemberRow| {
            let t = transition(m.state, MemberEvent::ResumeServing).ok()?;
            moved_row(m, MemberEvent::ResumeServing, &t, None, now)
        };
        for word in [STOP_SENT, KILL_REFUSED] {
            assert!(resume(&draining(Some(word))).is_none(), "{word}");
        }
        let row = resume(&draining(None)).map(|r| (r.state, r.state_reason, r.accepts_new));
        assert_eq!(row, Some((MemberState::Running, None, true)));
        // A word other than the two signal words does not hold the move, and is cleared.
        let row = resume(&draining(Some("other"))).map(|r| (r.state, r.state_reason));
        assert_eq!(row, Some((MemberState::Running, None)));
        // Any other event on a signalled member still moves.
        let m = draining(Some(STOP_SENT));
        let t = transition(m.state, MemberEvent::Drained);
        let moved = t
            .ok()
            .and_then(|t| moved_row(&m, MemberEvent::Drained, &t, None, now));
        assert_eq!(moved.map(|r| r.state), Some(MemberState::Stopped));
    }

    #[test]
    fn every_state_has_an_event_word() {
        for s in MemberState::ALL {
            assert!(
                event_word(MemberEvent::Stop, s).starts_with("Member"),
                "{s}"
            );
        }
        assert_eq!(
            event_word(MemberEvent::Crashed, MemberState::Failed),
            "MemberCrashed"
        );
        assert_eq!(
            event_word(MemberEvent::WriterLost, MemberState::Failed),
            "compute.log_writer_lost"
        );
        assert_eq!(
            event_word(MemberEvent::StartFailed, MemberState::Failed),
            "MemberFailed"
        );
    }

    #[test]
    fn a_queued_insert_lifts_only_its_own_second_and_a_changed_compute_is_due_at_once() {
        let at =
            |s: i64| Timestamp::from_second(1_800_000_000 + s).unwrap_or(Timestamp::UNIX_EPOCH);
        let plan = Plan {
            actions: Vec::new(),
            next_due: at(1),
            queued_due: at(10),
            keeps_slot: false,
        };
        assert_eq!(next_pass(&plan, false, false, at(0)), at(1));
        assert_eq!(next_pass(&plan, true, false, at(0)), at(10));
        assert_eq!(next_pass(&plan, true, true, at(0)), at(0));
    }
}
