// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One reconcile pass of one object, pure: the object and what the API server
//! answered about its Pod in, the new `status` and the one call to make out. The loop around it reads the Pod **by
//! name from the API server** (never the watch cache), writes the status, then makes the call.
//!
//! The rules it keeps:
//! - **At most one Pod per object, ever**: [`next`] asks for [`Action::MarkPodCreated`]: the loop writes the
//!   status that sets `PodCreated` and, only when that write succeeded, creates the Pod in the same pass. Once
//!   `PodCreated` is set no pass asks for a create again, so a crash between the write and the create costs a start
//!   (`PodCreateLost`), never a second Pod.
//! - **"No Pod" ends the member**; on an `Exited` or `Refused` object any Pod of ours is deleted on sight, so a
//!   create that lands late is removed. A delete names the uid of the Pod that was read, never a name alone.
//! - **A create's outcome** maps by the table in [`after_create`]: a lost answer is never retried.
//! - **Kueue** is read from the Pod: its admission gate means `Queued`; a queued Pod with neither the gate nor
//!   Kueue's managed label, and never seen waiting, was not taken by Kueue and is deleted (`QueueNotManaged`).
//! - **Stop**: once `spec.suspend` is set the Pod is deleted with `spec.drainGraceSeconds` as the grace.

use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use krishiv_platform_compute_kubernetes::crd::{
    KrishivCompute, KrishivComputeStatus, Phase, condition, reason,
};

use krishiv_platform_compute_kubernetes::crd::KrishivComputeSpec;

use crate::admit::{self, Decision};
use crate::config::OperatorConfig;
use crate::pod::{self, BuildError};
use crate::settings::{self, Refusal, Settings};

/// Kueue's admission scheduling gate on a Pod it manages *(memory; checked by the Kueue cluster test)*.
pub const KUEUE_GATE: &str = "kueue.x-k8s.io/admission";
/// The engine container's name in the Pod [`pod::build`] makes.
pub const ENGINE_CONTAINER: &str = "engine";

/// What the API server answered to a GET of the object's Pod by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PodView {
    /// No Pod of that name.
    Absent,
    /// A Pod of that name.
    Present(PodFacts),
}

/// The parts of a Pod a pass reads.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PodFacts {
    /// The uid of its controller owner, when it has one.
    pub owner_uid: Option<String>,
    /// It has a deletion timestamp: its delete was asked already.
    pub deleting: bool,
    /// The grace that delete was asked with.
    pub deletion_grace_seconds: Option<i64>,
    /// Kueue's admission gate is on it.
    pub gated: bool,
    /// It carries the Kueue queue label.
    pub queued: bool,
    /// Its `Ready` condition is true.
    pub ready: bool,
    /// The engine container ended: its exit code and end time.
    pub engine_ended: Option<(i32, Option<Time>)>,
    /// `status.reason` (`Evicted` for a kubelet eviction).
    pub pod_reason: Option<String>,
    /// The `DisruptionTarget` condition's reason, when true (a preemption, a drain or Kueue's eviction).
    pub disruption: Option<String>,
    /// A node is assigned (`spec.nodeName`): the scheduler, and so Kueue, let it through.
    pub scheduled: bool,
    /// The Pod's uid, the precondition of a delete.
    pub uid: Option<String>,
    /// The Pod carries [`KUEUE_MANAGED`].
    pub kueue_managed: bool,
    /// `status.phase` is `Failed` or `Succeeded`: with restart `Never` the Pod is over, whatever its containers
    /// show.
    pub pod_over: bool,
    /// `status.message` (the kubelet's words for a refused or evicted Pod).
    pub pod_message: Option<String>,
    /// The fetch init container ended with this non-zero exit code.
    pub fetch_failed: Option<i32>,
    /// The stage init container ended with this non-zero exit code.
    pub stage_failed: Option<i32>,
}

impl PodFacts {
    /// Reads the facts from a Pod as the API server returned it.
    #[must_use]
    pub fn of(pod: &Pod) -> Self {
        let owner_uid = pod
            .metadata
            .owner_references
            .as_ref()
            .and_then(|o| o.iter().find(|r| r.controller == Some(true)))
            .map(|r| r.uid.clone());
        let gated = pod
            .spec
            .as_ref()
            .and_then(|s| s.scheduling_gates.as_ref())
            .is_some_and(|g| g.iter().any(|g| g.name == KUEUE_GATE));
        let queued = pod
            .metadata
            .labels
            .as_ref()
            .is_some_and(|l| l.contains_key(pod::QUEUE_LABEL));
        let status = pod.status.as_ref();
        let conditions = status.and_then(|s| s.conditions.as_ref());
        let cond = |t: &str| {
            conditions.and_then(|c| c.iter().find(|c| c.type_ == t && c.status == "True"))
        };
        let engine_ended = status
            .and_then(|s| s.container_statuses.as_ref())
            .and_then(|c| c.iter().find(|c| c.name == ENGINE_CONTAINER))
            .and_then(|c| c.state.as_ref())
            .and_then(|s| s.terminated.as_ref())
            .map(|t| (t.exit_code, t.finished_at.clone()));
        let init_failed = |name: &str| {
            status
                .and_then(|s| s.init_container_statuses.as_ref())
                .and_then(|c| c.iter().find(|c| c.name == name))
                .and_then(|c| c.state.as_ref())
                .and_then(|s| s.terminated.as_ref())
                .map(|t| t.exit_code)
                .filter(|code| *code != 0)
        };
        let fetch_failed = init_failed(pod::FETCH_CONTAINER);
        let stage_failed = init_failed(pod::STAGE_CONTAINER);
        Self {
            pod_over: matches!(
                status.and_then(|s| s.phase.as_deref()),
                Some("Failed" | "Succeeded")
            ),
            pod_message: status.and_then(|s| s.message.clone()),
            fetch_failed,
            stage_failed,
            owner_uid,
            deleting: pod.metadata.deletion_timestamp.is_some(),
            deletion_grace_seconds: pod.metadata.deletion_grace_period_seconds,
            gated,
            queued,
            ready: cond("Ready").is_some(),
            engine_ended,
            pod_reason: status.and_then(|s| s.reason.clone()),
            disruption: cond("DisruptionTarget").and_then(|c| c.reason.clone()),
            uid: pod.metadata.uid.clone(),
            kueue_managed: pod
                .metadata
                .labels
                .as_ref()
                .and_then(|l| l.get(KUEUE_MANAGED))
                .is_some_and(|v| v == "true"),
            scheduled: pod
                .spec
                .as_ref()
                .is_some_and(|s| s.node_name.as_deref().is_some_and(|n| !n.is_empty())),
        }
    }
}

/// The label Kueue puts on a Pod it manages; unlike the gate it stays after admission.
pub const KUEUE_MANAGED: &str = "kueue.x-k8s.io/managed";

/// The one call a pass makes after writing `status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Nothing.
    None,
    /// Write the status (it sets `PodCreated`); only when that write succeeded, create the Pod and Service
    /// [`pod::build`] makes with these `--conf` arguments, and feed the answer, with the object **as written**, to
    /// [`after_create`].
    MarkPodCreated {
        /// The member's settings as `--conf` arguments ([`settings::conf_args`]).
        conf: Vec<String>,
    },
    /// The settings ConfigMap was missing: read it again after a short wait and pass
    /// [`Settings::Missing`] with `again: true` if it still is (`platformd` may write it just after the object).
    LookAgain,
    /// Delete the Pod by name with this grace in seconds, only if it still has this uid (a 404 and a uid that
    /// differs count as done). Only ever asked for a Pod that was read and whose controller owner is the object.
    DeletePod {
        /// The read Pod's uid (`preconditions.uid`).
        uid: Option<String>,
        /// `gracePeriodSeconds` of the delete.
        grace_seconds: u32,
    },
}

/// What a pass decided.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    /// The new `status`, when it changed.
    pub status: Option<KrishivComputeStatus>,
    /// The call to make after the status write.
    pub action: Action,
}

/// The answer to the Pod create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateOutcome {
    /// `201`, with the created Pod.
    Created(PodFacts),
    /// `409` AlreadyExists, with the Pod read by name after it.
    AlreadyExists(PodView),
    /// `403` from a ResourceQuota.
    QuotaExceeded(String),
    /// `403` / `422` from Pod Security, an admission policy or validation.
    Rejected(String),
    /// A timeout, a `5xx` or a lost connection, with the Pod read by name after it.
    Unknown(PodView),
}

/// The next step for `obj` whose Pod is `pod`, at `now`. `settings` is what the API server answered for the
/// object's `engineConfigRef`; it is read only on the pass that would create the Pod.
#[must_use]
pub fn next(
    obj: &KrishivCompute,
    pod: &PodView,
    settings: &Settings,
    config: &OperatorConfig,
    now: &Time,
) -> Step {
    let mut s = Status::of(obj);
    if let Some(action) = settled(obj, pod, &mut s, config, now) {
        return s.step(action);
    }
    if !s.pod_created() {
        return start(obj, pod, settings, s, config, now);
    }
    observed(obj, pod, s, now)
}

/// The step after the Pod create answered `outcome`. `obj` is the object **as written** by the
/// [`Action::MarkPodCreated`] pass, with `PodCreated` set: given an older one, this answers nothing rather than
/// ask for a create again.
#[must_use]
pub fn after_create(
    obj: &KrishivCompute,
    outcome: &CreateOutcome,
    config: &OperatorConfig,
    now: &Time,
) -> Step {
    let mut s = Status::of(obj);
    if !s.pod_created() {
        return Step::none();
    }
    match outcome {
        CreateOutcome::Created(f) => created(obj, f, s, now),
        CreateOutcome::Unknown(PodView::Present(f)) => created(obj, f, s, now),
        CreateOutcome::AlreadyExists(view) => {
            if let Some(action) = settled(obj, view, &mut s, config, now) {
                return s.step(action);
            }
            observed(obj, view, s, now)
        }
        CreateOutcome::QuotaExceeded(m) => {
            s.exit(reason::QUOTA, Some(m), now);
            s.step(Action::None)
        }
        CreateOutcome::Rejected(m) => {
            s.refuse(reason::POD_REJECTED, m, now);
            s.step(Action::None)
        }
        CreateOutcome::Unknown(PodView::Absent) => {
            // No Pod to name: one that lands late is deleted when it is seen.
            s.exit(reason::POD_CREATE_LOST, None, now);
            s.step(Action::None)
        }
    }
}

/// The step when the member's Service cannot be had and no retry would change that. `obj` is the object as read,
/// before `PodCreated`, so no Pod was or will be made. `None` for an answer that a later try may get past.
#[must_use]
pub fn without_service(obj: &KrishivCompute, outcome: &CreateOutcome, now: &Time) -> Option<Step> {
    let mut s = Status::of(obj);
    match outcome {
        CreateOutcome::AlreadyExists(_) => {
            s.refuse(
                reason::POD_NAME_TAKEN,
                "a Service of this object's name has another owner",
                now,
            );
        }
        CreateOutcome::QuotaExceeded(m) => s.exit(reason::QUOTA, Some(m), now),
        CreateOutcome::Rejected(m) => s.refuse(reason::POD_REJECTED, m, now),
        CreateOutcome::Created(_) | CreateOutcome::Unknown(_) => return None,
    }
    Some(s.step(Action::None))
}

/// Whether `f` is the object's own Pod: its controller owner is the object's uid.
fn ours(obj: &KrishivCompute, f: &PodFacts) -> bool {
    f.owner_uid.is_some() && f.owner_uid == obj.metadata.uid
}

/// A delete of `f` when it is ours and not already going, or going with more grace than the object now asks for
/// (Kubernetes takes a shorter grace on a second delete).
fn delete_ours(obj: &KrishivCompute, f: &PodFacts) -> Action {
    let longer = f
        .deletion_grace_seconds
        .is_some_and(|g| g > i64::from(obj.spec.drain_grace_seconds));
    if ours(obj, f) && (!f.deleting || longer) {
        Action::DeletePod {
            uid: f.uid.clone(),
            grace_seconds: obj.spec.drain_grace_seconds,
        }
    } else {
        Action::None
    }
}

/// The checks of every pass before any Pod is made or read: another install's object, a refused spec, an
/// ended member. `Some` is the pass's whole answer.
fn settled(
    obj: &KrishivCompute,
    pod: &PodView,
    s: &mut Status,
    config: &OperatorConfig,
    now: &Time,
) -> Option<Action> {
    let remove = |pod: &PodView| match pod {
        PodView::Present(f) => delete_ours(obj, f),
        PodView::Absent => Action::None,
    };
    match admit::decide(obj, config) {
        Decision::NotMine => {
            // No status write either: the object is not this operator's.
            *s = Status::unchanged(obj);
            return Some(Action::None);
        }
        Decision::Refuse { reason, message } => {
            s.refuse(reason, &message, now);
            return Some(remove(pod));
        }
        Decision::Accept => {}
    }
    // An ended member stays ended; any Pod of ours is removed on sight.
    if matches!(s.phase(), Phase::Exited | Phase::Refused) {
        return Some(remove(pod));
    }
    None
}

/// The pass before `PodCreated`: refuse, or ask for the status write and the create.
fn start(
    obj: &KrishivCompute,
    pod: &PodView,
    settings: &Settings,
    mut s: Status,
    config: &OperatorConfig,
    now: &Time,
) -> Step {
    if obj.spec.suspend {
        s.exit(reason::SUSPENDED, None, now);
        // A Pod of ours here means `PodCreated` was lost: delete it now, not on the next pass.
        let action = match pod {
            PodView::Present(f) if ours(obj, f) => delete_ours(obj, f),
            _ => Action::None,
        };
        return s.step(action);
    }
    if let PodView::Present(f) = pod
        && !ours(obj, f)
    {
        s.refuse(reason::POD_NAME_TAKEN, NAME_TAKEN, now);
        return s.step(Action::None);
    }
    let conf = match settings::conf_args(&obj.spec.image, settings, config) {
        Ok(conf) => conf,
        Err(Refusal::LookAgain) => return Step::none_with(Action::LookAgain),
        Err(Refusal::Refuse { reason, message }) => {
            s.refuse(reason, &message, now);
            return s.step(Action::None);
        }
    };
    match pod::build(obj, config, &conf) {
        Ok(_) => {
            s.set(condition::POD_CREATED, true, ASKED, "", now);
            s.set_phase(Phase::Pending, None);
            s.step(Action::MarkPodCreated { conf })
        }
        Err(BuildError::NotStored(_)) => Step::none(),
        Err(e @ BuildError::SizeTooSmall(_)) => {
            s.refuse(reason::SIZE_TOO_SMALL, &e.to_string(), now);
            s.step(Action::None)
        }
        Err(e @ BuildError::EnvironmentTooLarge { .. }) => {
            s.refuse(reason::ENVIRONMENT_TOO_LARGE, &e.to_string(), now);
            s.step(Action::None)
        }
    }
}

/// A pass after `PodCreated`: read the Pod into the status.
fn observed(obj: &KrishivCompute, pod: &PodView, mut s: Status, now: &Time) -> Step {
    match pod {
        PodView::Absent => {
            let why = if obj.spec.suspend {
                reason::SUSPENDED
            } else if s.pod_seen() {
                reason::POD_DELETED
            } else {
                // `PodCreated` is set and no Pod was ever seen: the create was lost or never made.
                reason::POD_CREATE_LOST
            };
            s.exit(why, None, now);
            s.step(Action::None)
        }
        PodView::Present(f) if !ours(obj, f) => {
            s.refuse(reason::POD_NAME_TAKEN, NAME_TAKEN, now);
            s.step(Action::None)
        }
        PodView::Present(f) => {
            if let Some(action) = not_managed(obj, f, &mut s, now) {
                return s.step(action);
            }
            s.mark_pod_seen(now);
            s.observe_pod(f, &obj.spec, now);
            if s.phase() == Phase::Exited {
                return s.step(Action::None);
            }
            if obj.spec.suspend {
                return s.step(delete_ours(obj, f));
            }
            s.step(Action::None)
        }
    }
}

/// The create's answer named a Pod. A Pod that is not ours is never read into the status nor deleted.
fn created(obj: &KrishivCompute, f: &PodFacts, mut s: Status, now: &Time) -> Step {
    if !ours(obj, f) {
        s.refuse(reason::POD_NAME_TAKEN, NAME_TAKEN, now);
        return s.step(Action::None);
    }
    if let Some(action) = not_managed(obj, f, &mut s, now) {
        return s.step(action);
    }
    s.mark_pod_seen(now);
    s.observe_pod(f, &obj.spec, now);
    s.step(Action::None)
}

/// Refuses a queued Pod Kueue does not manage: no gate, no [`KUEUE_MANAGED`] label, and never seen waiting or
/// admitted. It would run without admission.
fn not_managed(obj: &KrishivCompute, f: &PodFacts, s: &mut Status, now: &Time) -> Option<Action> {
    if obj.spec.queue_name.is_none()
        || f.gated
        || f.kueue_managed
        || s.cond(condition::ADMITTED).is_some()
    {
        return None;
    }
    s.refuse(
        reason::QUEUE_NOT_MANAGED,
        "the Pod has a Kueue queue label but no admission gate: Kueue's Pod integration does not manage this \
         namespace",
        now,
    );
    Some(Action::DeletePod {
        uid: f.uid.clone(),
        grace_seconds: 0,
    })
}

/// The message of `PodNameTaken`.
const NAME_TAKEN: &str = "a Pod of this object's name has another owner";

/// `PodCreated`'s reason once the Pod was seen; before that it is [`ASKED`]. A Pod that is then gone was deleted
/// (`PodDeleted`); one never seen was lost (`PodCreateLost`).
const SEEN: &str = "PodSeen";
/// `PodCreated`'s reason from the status write before the create.
const ASKED: &str = "CreateAsked";

/// The status being written, with the helpers that keep its rules.
struct Status {
    old: KrishivComputeStatus,
    new: KrishivComputeStatus,
    generation: Option<i64>,
}

impl Status {
    fn of(obj: &KrishivCompute) -> Self {
        let old = obj.status.clone().unwrap_or_default();
        let mut new = old.clone();
        new.observed_generation = obj.metadata.generation;
        if new.phase.is_none() {
            new.phase = Phase::Pending.as_str().map(str::to_owned);
        }
        Self {
            old,
            new,
            generation: obj.metadata.generation,
        }
    }

    /// A status that writes nothing.
    fn unchanged(obj: &KrishivCompute) -> Self {
        let old = obj.status.clone().unwrap_or_default();
        Self {
            new: old.clone(),
            old,
            generation: obj.metadata.generation,
        }
    }

    fn phase(&self) -> Phase {
        self.new
            .phase
            .as_deref()
            .map_or(Phase::Pending, Phase::parse)
    }

    fn cond(&self, t: &str) -> Option<&Condition> {
        self.new.conditions.iter().find(|c| c.type_ == t)
    }

    fn pod_created(&self) -> bool {
        self.cond(condition::POD_CREATED)
            .is_some_and(|c| c.status == "True")
    }

    fn pod_seen(&self) -> bool {
        self.cond(condition::POD_CREATED)
            .is_some_and(|c| c.reason == SEEN)
    }

    fn mark_pod_seen(&mut self, now: &Time) {
        if !self.pod_seen() {
            self.set(condition::POD_CREATED, true, SEEN, "", now);
        }
    }

    fn set(&mut self, t: &str, on: bool, reason: &str, message: &str, now: &Time) {
        upsert(
            &mut self.new.conditions,
            t,
            on,
            reason,
            message,
            now,
            self.generation,
        );
    }

    fn set_phase(&mut self, phase: Phase, why: Option<&str>) {
        self.new.phase = phase.as_str().map(str::to_owned);
        if let Some(w) = why {
            self.new.reason = Some(w.to_owned());
        }
    }

    /// A refusal can come after the member ran (a narrower allow-list, a changed label): `Ready` is never left
    /// true and a member that had a Pod gets its `finishedAt`.
    fn refuse(&mut self, why: &'static str, message: &str, now: &Time) {
        self.set(condition::SPEC_ACCEPTED, false, why, message, now);
        self.set_phase(Phase::Refused, Some(why));
        if self.cond(condition::READY).is_some() {
            self.set(condition::READY, false, why, message, now);
        }
        if self.pod_created() && self.new.finished_at.is_none() {
            self.new.finished_at = Some(now.clone());
        }
    }

    fn exit(&mut self, why: &str, message: Option<&str>, now: &Time) {
        self.set_phase(Phase::Exited, Some(why));
        if self.new.finished_at.is_none() {
            self.new.finished_at = Some(now.clone());
        }
        self.set(condition::READY, false, why, message.unwrap_or(""), now);
    }

    /// Reads a Pod of ours into phase, reason, `Admitted`, `Ready` and the times.
    ///
    /// Once the engine has ended, the reason is decided in this order, so that only an
    /// engine's own exit is `EngineExited`, the one reason that counts toward 6.5's crash loop:
    /// 1. `spec.suspend`: `Suspended` (`platformd`'s own stop; the engine drained on `SIGTERM`);
    /// 2. a true `DisruptionTarget`: Kueue's reason is `QueueEviction`, any other (`EvictionByEvictionAPI`,
    ///    `PreemptionByScheduler`, `DeletionByTaintManager`, ...) is `Evicted`; so is a kubelet eviction;
    /// 3. a deletion the operator did not ask for (it asks only once `suspend` is set): `PodDeleted`;
    /// 4. otherwise `EngineExited`.
    ///
    /// A Pod that is over (`Failed` or `Succeeded`) while the engine never ended is `Exited` too, after 1 and 2: a
    /// failed fetch gives its environment word ([`pod::fetch_exit`]), a kubelet eviction `Evicted`, a failed secret
    /// stage `PodRejected` with its exit code, anything else
    /// (`OutOfcpu`, `NodeAffinity`, ...) `PodRejected` with the kubelet's words. None of these is `EngineExited`, so
    /// none counts toward the crash loop.
    fn observe_pod(&mut self, f: &PodFacts, spec: &KrishivComputeSpec, now: &Time) {
        let queued = spec.queue_name.is_some();
        let before = || {
            if spec.suspend {
                Some(reason::SUSPENDED)
            } else if let Some(d) = &f.disruption {
                Some(if d.contains("Kueue") {
                    reason::QUEUE_EVICTION
                } else {
                    reason::EVICTED
                })
            } else if f.pod_reason.as_deref() == Some("Evicted") {
                Some(reason::EVICTED)
            } else {
                None
            }
        };
        if let Some((code, at)) = &f.engine_ended {
            let why = before().unwrap_or(if f.deleting {
                reason::POD_DELETED
            } else {
                reason::ENGINE_EXITED
            });
            // The CRD's exit code is of an engine that ended by itself.
            self.new.exit_code = (why == reason::ENGINE_EXITED).then_some(*code);
            self.new.finished_at = at.clone().or_else(|| Some(now.clone()));
            self.exit(why, None, now);
            return;
        }
        if f.pod_over {
            let (why, message) = match (before(), f.fetch_failed) {
                (Some(why), _) => (why, String::new()),
                (None, Some(code)) => (
                    match code {
                        pod::fetch_exit::MISMATCH => reason::ENVIRONMENT_MISMATCH,
                        pod::fetch_exit::OVER_SIZE => reason::ENVIRONMENT_OVER_SIZE,
                        pod::fetch_exit::INVALID => reason::ENVIRONMENT_INVALID,
                        _ => reason::ENVIRONMENT_FETCH_FAILED,
                    },
                    format!("the environment fetch exited with {code}"),
                ),
                (None, None) if f.stage_failed.is_some() => (
                    reason::POD_REJECTED,
                    format!(
                        "the secret stage exited with {}",
                        f.stage_failed.unwrap_or_default()
                    ),
                ),
                (None, None) => (
                    reason::POD_REJECTED,
                    format!(
                        "the kubelet ended the Pod before the engine ran: {} {}",
                        f.pod_reason.as_deref().unwrap_or("(no reason)"),
                        f.pod_message.as_deref().unwrap_or("")
                    )
                    .trim_end()
                    .to_owned(),
                ),
            };
            self.exit(why, Some(&message), now);
            return;
        }
        if queued && f.gated {
            self.set(condition::ADMITTED, false, reason::QUEUED, "", now);
            self.set_phase(Phase::Queued, Some(reason::QUEUED));
            return;
        }
        if queued && self.new.admitted_at.is_none() {
            self.new.admitted_at = Some(now.clone());
            self.set(condition::ADMITTED, true, reason::ADMITTED, "", now);
        }
        if f.ready {
            if self.new.ready_at.is_none() {
                self.new.ready_at = Some(now.clone());
            }
            self.set(condition::READY, true, "EngineReady", "", now);
            self.set_phase(Phase::Running, Some("EngineReady"));
        } else {
            self.set(condition::READY, false, "EngineStarting", "", now);
            self.set_phase(Phase::Starting, Some("EngineStarting"));
        }
    }

    fn step(self, action: Action) -> Step {
        Step {
            status: (self.new != self.old).then_some(self.new),
            action,
        }
    }
}

impl Step {
    fn none() -> Self {
        Self::none_with(Action::None)
    }

    fn none_with(action: Action) -> Self {
        Self {
            status: None,
            action,
        }
    }
}

/// Sets condition `t`, keeping `lastTransitionTime` when its status does not change.
fn upsert(
    conds: &mut Vec<Condition>,
    t: &str,
    on: bool,
    reason: &str,
    message: &str,
    now: &Time,
    generation: Option<i64>,
) {
    let status = if on { "True" } else { "False" }.to_owned();
    match conds.iter_mut().find(|c| c.type_ == t) {
        Some(c) => {
            if c.status != status {
                c.last_transition_time = now.clone();
                c.status = status;
            }
            reason.clone_into(&mut c.reason);
            message.clone_into(&mut c.message);
            c.observed_generation = generation;
        }
        None => conds.push(Condition {
            type_: t.to_owned(),
            status,
            reason: reason.to_owned(),
            message: message.to_owned(),
            last_transition_time: now.clone(),
            observed_generation: generation,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use krishiv_platform_compute_kubernetes::crd::{
        INSTALL_LABEL, KrishivComputeSpec, Size, TrustRefs,
    };

    const CONFIG: &str = r#"
[operator]
install_id = "inst-1"
namespace = "krishiv-computes"
image_prefixes = ["ghcr.io/krishiv-ai/"]
operator_image = "ghcr.io/krishiv-ai/operator:1"
collector_image = "ghcr.io/krishiv-ai/collector:1"
engine_min_version = "0.4.0"
"#;

    /// The trust settings `platformd` writes for every member.
    fn good() -> Settings {
        Settings::Found(BTreeMap::from([(
            settings::ENGINE_CONF_KEY.to_owned(),
            format!(
                "krishiv.auth.clientCertificates=optional\nkrishiv.auth.clientCa=file:{}\n",
                krishiv_platform_compute_backend::CLIENT_CA_PATH
            ),
        )]))
    }

    #[expect(
        clippy::panic,
        reason = "test fixture: a constant configuration that parses"
    )]
    fn config() -> OperatorConfig {
        OperatorConfig::parse(CONFIG).unwrap_or_else(|e| panic!("{e}"))
    }

    #[expect(
        clippy::panic,
        reason = "test fixture: a literal Pod that deserializes"
    )]
    fn pod_from(v: serde_json::Value) -> Pod {
        serde_json::from_value(v).unwrap_or_else(|e| panic!("{e}"))
    }

    fn at(s: i64) -> Time {
        Time(k8s_openapi::jiff::Timestamp::from_second(s).unwrap_or_default())
    }

    fn object(queue: Option<&str>) -> KrishivCompute {
        let mut obj = KrishivCompute::new(
            "m-abc",
            KrishivComputeSpec {
                member_id: "mem_1".to_owned(),
                image: "ghcr.io/krishiv-ai/krishiv:0.4.0@sha256:00".to_owned(),
                spark_version: "4.2".to_owned(),
                workers: 0,
                managed_by: None,
                size: Size {
                    cpu_millis: 4000,
                    memory_bytes: 16 << 30,
                    ephemeral_storage_bytes: 100 << 30,
                },
                engine_config_ref: "m-abc-cfg".to_owned(),
                trust: TrustRefs {
                    material_ref: "m-abc-trust".to_owned(),
                    member_token_ref: "m-abc-tok".to_owned(),
                    collector_token_ref: "m-abc-coltok".to_owned(),
                },
                environment_ref: None,
                drain_grace_seconds: 300,
                suspend: false,
                suspend_reason: None,
                queue_name: queue.map(str::to_owned),
            },
        );
        obj.metadata.namespace = Some("krishiv-computes".to_owned());
        obj.metadata.uid = Some("uid-1".to_owned());
        obj.metadata.generation = Some(1);
        obj.metadata.labels = Some(BTreeMap::from([
            (INSTALL_LABEL.to_owned(), "inst-1".to_owned()),
            (pod::MEMBER_LABEL.to_owned(), "mem_1".to_owned()),
        ]));
        obj
    }

    fn ours() -> PodFacts {
        PodFacts {
            owner_uid: Some("uid-1".to_owned()),
            ..PodFacts::default()
        }
    }

    /// Applies a step's status to the object, as the status write would.
    fn apply(obj: &mut KrishivCompute, step: &Step) {
        if let Some(st) = &step.status {
            obj.status = Some(st.clone());
        }
    }

    fn phase(obj: &KrishivCompute) -> (Phase, Option<String>) {
        let st = obj.status.clone().unwrap_or_default();
        (
            st.phase.as_deref().map_or(Phase::Unknown, Phase::parse),
            st.reason,
        )
    }

    fn cond(obj: &KrishivCompute, t: &str) -> Option<(String, String)> {
        obj.status
            .as_ref()
            .and_then(|s| s.conditions.iter().find(|c| c.type_ == t))
            .map(|c| (c.status.clone(), c.reason.clone()))
    }

    /// The first pass asks for the status write, and the create follows it in the same pass.
    fn started(queue: Option<&str>) -> KrishivCompute {
        let mut obj = object(queue);
        let s = next(&obj, &PodView::Absent, &good(), &config(), &at(1));
        assert!(
            matches!(&s.action, Action::MarkPodCreated { conf } if conf.len() == 4),
            "{s:?}"
        );
        apply(&mut obj, &s);
        obj
    }

    #[test]
    fn the_first_pass_writes_pod_created_before_any_create() {
        let obj = started(None);
        assert_eq!(
            cond(&obj, condition::POD_CREATED),
            Some(("True".into(), ASKED.into()))
        );
        assert_eq!(phase(&obj).0, Phase::Pending);
        assert_eq!(
            obj.status.as_ref().and_then(|s| s.observed_generation),
            Some(1)
        );
    }

    #[test]
    fn a_crash_between_the_write_and_the_create_costs_a_start_never_a_second_pod() {
        let mut obj = started(None);
        let s = next(&obj, &PodView::Absent, &good(), &config(), &at(2));
        assert_eq!(s.action, Action::None);
        apply(&mut obj, &s);
        assert_eq!(
            phase(&obj),
            (Phase::Exited, Some(reason::POD_CREATE_LOST.into()))
        );
        // Ended stays ended: a Pod that lands later is deleted, nothing is created.
        let s = next(&obj, &PodView::Present(ours()), &good(), &config(), &at(3));
        assert_eq!(
            s.action,
            Action::DeletePod {
                uid: None,
                grace_seconds: 300
            }
        );
        assert_eq!(
            next(&obj, &PodView::Absent, &good(), &config(), &at(4)).action,
            Action::None
        );
    }

    #[test]
    fn no_sequence_of_answers_asks_for_a_second_create() {
        let views = [
            PodView::Absent,
            PodView::Present(ours()),
            PodView::Present(PodFacts {
                ready: true,
                ..ours()
            }),
            PodView::Present(PodFacts {
                gated: true,
                ..ours()
            }),
            PodView::Present(PodFacts {
                engine_ended: Some((1, None)),
                ..ours()
            }),
            PodView::Present(PodFacts {
                owner_uid: Some("other".into()),
                ..PodFacts::default()
            }),
        ];
        // Every sequence of three views after the first write.
        for a in &views {
            for b in &views {
                for c in &views {
                    let mut obj = started(None);
                    for (i, v) in [a, b, c].into_iter().enumerate() {
                        let s = next(
                            &obj,
                            v,
                            &good(),
                            &config(),
                            &at(10 + i64::try_from(i).unwrap_or_default()),
                        );
                        assert!(
                            !matches!(s.action, Action::MarkPodCreated { .. }),
                            "{a:?} {b:?} {c:?}"
                        );
                        apply(&mut obj, &s);
                    }
                }
            }
        }
    }

    #[test]
    fn a_created_pod_starts_runs_and_a_repeat_pass_writes_nothing() {
        let mut obj = started(None);
        let s = after_create(&obj, &CreateOutcome::Created(ours()), &config(), &at(2));
        apply(&mut obj, &s);
        assert_eq!(phase(&obj).0, Phase::Starting);
        assert_eq!(
            cond(&obj, condition::POD_CREATED),
            Some(("True".into(), SEEN.into()))
        );
        let ready = PodView::Present(PodFacts {
            ready: true,
            ..ours()
        });
        let s = next(&obj, &ready, &good(), &config(), &at(5));
        apply(&mut obj, &s);
        assert_eq!(phase(&obj).0, Phase::Running);
        assert_eq!(
            obj.status.as_ref().and_then(|s| s.ready_at.clone()),
            Some(at(5))
        );
        let again = next(&obj, &ready, &good(), &config(), &at(9));
        assert_eq!(
            again,
            Step {
                status: None,
                action: Action::None
            }
        );
    }

    #[test]
    fn a_pod_seen_then_gone_is_deleted_and_deleted_by_name() {
        let mut obj = started(None);
        let st = after_create(&obj, &CreateOutcome::Created(ours()), &config(), &at(2));
        apply(&mut obj, &st);
        let s = next(&obj, &PodView::Absent, &good(), &config(), &at(3));
        assert_eq!(s.action, Action::None);
        apply(&mut obj, &s);
        assert_eq!(
            phase(&obj),
            (Phase::Exited, Some(reason::POD_DELETED.into()))
        );
        assert_eq!(
            obj.status.as_ref().and_then(|s| s.finished_at.clone()),
            Some(at(3))
        );
    }

    #[test]
    fn the_engine_ending_is_exited_with_its_code_time_and_cause() {
        for (facts, want) in [
            (
                PodFacts {
                    engine_ended: Some((137, Some(at(7)))),
                    ..ours()
                },
                reason::ENGINE_EXITED,
            ),
            (
                PodFacts {
                    engine_ended: Some((137, None)),
                    pod_reason: Some("Evicted".into()),
                    ..ours()
                },
                reason::EVICTED,
            ),
            (
                PodFacts {
                    engine_ended: Some((143, None)),
                    disruption: Some("EvictedByKueue".into()),
                    ..ours()
                },
                reason::QUEUE_EVICTION,
            ),
        ] {
            let mut obj = started(None);
            let st = after_create(&obj, &CreateOutcome::Created(ours()), &config(), &at(2));
            apply(&mut obj, &st);
            let s = next(
                &obj,
                &PodView::Present(facts.clone()),
                &good(),
                &config(),
                &at(8),
            );
            apply(&mut obj, &s);
            assert_eq!(phase(&obj), (Phase::Exited, Some(want.into())));
            let st = obj.status.clone().unwrap_or_default();
            let own =
                (want == reason::ENGINE_EXITED).then(|| facts.engine_ended.as_ref().map(|e| e.0));
            assert_eq!(st.exit_code, own.flatten());
            assert_eq!(
                st.finished_at,
                Some(facts.engine_ended.and_then(|e| e.1).unwrap_or(at(8)))
            );
            assert_eq!(
                cond(&obj, condition::READY).map(|c| c.0),
                Some("False".into())
            );
        }
    }

    #[test]
    fn create_outcomes_follow_the_d1_table() {
        let cases: [(CreateOutcome, Phase, &str, Action); 5] = [
            (
                CreateOutcome::QuotaExceeded("quota".into()),
                Phase::Exited,
                reason::QUOTA,
                Action::None,
            ),
            (
                CreateOutcome::Rejected("restricted".into()),
                Phase::Refused,
                reason::POD_REJECTED,
                Action::None,
            ),
            (
                CreateOutcome::Unknown(PodView::Absent),
                Phase::Exited,
                reason::POD_CREATE_LOST,
                Action::None,
            ),
            (
                CreateOutcome::AlreadyExists(PodView::Present(PodFacts {
                    owner_uid: Some("other".into()),
                    ..PodFacts::default()
                })),
                Phase::Refused,
                reason::POD_NAME_TAKEN,
                Action::None,
            ),
            (
                CreateOutcome::Unknown(PodView::Present(ours())),
                Phase::Starting,
                "EngineStarting",
                Action::None,
            ),
        ];
        for (outcome, want_phase, want_reason, want_action) in cases {
            let mut obj = started(None);
            let s = after_create(&obj, &outcome, &config(), &at(2));
            assert_eq!(s.action, want_action, "{outcome:?}");
            apply(&mut obj, &s);
            assert_eq!(
                phase(&obj),
                (want_phase, Some(want_reason.into())),
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn an_adopted_pod_after_409_counts_as_seen() {
        let mut obj = started(None);
        let s = after_create(
            &obj,
            &CreateOutcome::AlreadyExists(PodView::Present(ours())),
            &config(),
            &at(2),
        );
        apply(&mut obj, &s);
        assert_eq!(
            cond(&obj, condition::POD_CREATED),
            Some(("True".into(), SEEN.into()))
        );
    }

    #[test]
    fn kueue_queues_admits_and_a_pod_it_did_not_take_is_removed() {
        let mut obj = started(Some("team-a"));
        let s = after_create(&obj, &CreateOutcome::Created(ours()), &config(), &at(2));
        assert_eq!(
            s.action,
            Action::DeletePod {
                uid: None,
                grace_seconds: 0
            }
        );
        apply(&mut obj, &s);
        assert_eq!(
            phase(&obj),
            (Phase::Refused, Some(reason::QUEUE_NOT_MANAGED.into()))
        );

        let mut obj = started(Some("team-a"));
        let gated = PodFacts {
            gated: true,
            queued: true,
            ..ours()
        };
        let st = after_create(&obj, &CreateOutcome::Created(gated), &config(), &at(2));
        apply(&mut obj, &st);
        assert_eq!(phase(&obj), (Phase::Queued, Some(reason::QUEUED.into())));
        assert_eq!(
            cond(&obj, condition::ADMITTED).map(|c| c.0),
            Some("False".into())
        );
        let admitted = PodView::Present(PodFacts {
            queued: true,
            ..ours()
        });
        let st = next(&obj, &admitted, &good(), &config(), &at(6));
        apply(&mut obj, &st);
        assert_eq!(phase(&obj).0, Phase::Starting);
        assert_eq!(
            obj.status.as_ref().and_then(|s| s.admitted_at.clone()),
            Some(at(6))
        );
        assert_eq!(
            cond(&obj, condition::ADMITTED).map(|c| c.0),
            Some("True".into())
        );
    }

    #[test]
    fn a_queued_pod_without_kueues_mark_is_refused_however_it_is_read() {
        let unmanaged = PodFacts {
            queued: true,
            scheduled: true,
            ready: true,
            uid: Some("pod-1".into()),
            ..ours()
        };
        for outcome in [
            CreateOutcome::AlreadyExists(PodView::Present(unmanaged.clone())),
            CreateOutcome::Unknown(PodView::Present(unmanaged.clone())),
        ] {
            let mut obj = started(Some("team-a"));
            let s = after_create(&obj, &outcome, &config(), &at(2));
            assert_eq!(
                s.action,
                Action::DeletePod {
                    uid: Some("pod-1".into()),
                    grace_seconds: 0
                }
            );
            apply(&mut obj, &s);
            assert_eq!(
                phase(&obj),
                (Phase::Refused, Some(reason::QUEUE_NOT_MANAGED.into()))
            );
        }
    }

    #[test]
    fn suspend_deletes_the_pod_with_the_drain_grace_then_exits() {
        let mut obj = started(None);
        let st = after_create(&obj, &CreateOutcome::Created(ours()), &config(), &at(2));
        apply(&mut obj, &st);
        obj.spec.suspend = true;
        obj.spec.drain_grace_seconds = 900;
        let s = next(
            &obj,
            &PodView::Present(PodFacts {
                ready: true,
                ..ours()
            }),
            &good(),
            &config(),
            &at(3),
        );
        assert_eq!(
            s.action,
            Action::DeletePod {
                uid: None,
                grace_seconds: 900
            }
        );
        apply(&mut obj, &s);
        // While the delete runs, no second delete.
        let deleting = PodView::Present(PodFacts {
            deleting: true,
            ..ours()
        });
        assert_eq!(
            next(&obj, &deleting, &good(), &config(), &at(4)).action,
            Action::None
        );
        // A shorter grace asked for later (the kill after a graceful stop) is a second delete.
        obj.spec.drain_grace_seconds = 1;
        let long = PodView::Present(PodFacts {
            deleting: true,
            deletion_grace_seconds: Some(900),
            ..ours()
        });
        assert_eq!(
            next(&obj, &long, &good(), &config(), &at(4)).action,
            Action::DeletePod {
                uid: None,
                grace_seconds: 1
            }
        );
        let short = PodView::Present(PodFacts {
            deleting: true,
            deletion_grace_seconds: Some(1),
            ..ours()
        });
        assert_eq!(
            next(&obj, &short, &good(), &config(), &at(4)).action,
            Action::None
        );
        let s = next(&obj, &PodView::Absent, &good(), &config(), &at(5));
        apply(&mut obj, &s);
        assert_eq!(phase(&obj), (Phase::Exited, Some(reason::SUSPENDED.into())));
    }

    #[test]
    fn a_suspended_object_never_makes_a_pod() {
        let mut obj = object(None);
        obj.spec.suspend = true;
        let s = next(&obj, &PodView::Absent, &good(), &config(), &at(1));
        assert_eq!(s.action, Action::None);
        apply(&mut obj, &s);
        assert_eq!(phase(&obj), (Phase::Exited, Some(reason::SUSPENDED.into())));
    }

    #[test]
    fn a_refused_image_makes_no_pod_and_removes_one_of_ours() {
        let mut obj = object(None);
        obj.spec.image = "docker.io/evil:1".to_owned();
        let s = next(&obj, &PodView::Absent, &good(), &config(), &at(1));
        assert_eq!(s.action, Action::None);
        apply(&mut obj, &s);
        assert_eq!(
            phase(&obj),
            (Phase::Refused, Some(reason::IMAGE_NOT_ALLOWED.into()))
        );
        assert_eq!(
            next(&obj, &PodView::Present(ours()), &good(), &config(), &at(2)).action,
            Action::DeletePod {
                uid: None,
                grace_seconds: 300
            }
        );
    }

    #[test]
    fn another_installs_object_is_left_alone() {
        let mut obj = object(None);
        obj.metadata.labels = Some(BTreeMap::from([(
            INSTALL_LABEL.to_owned(),
            "inst-2".to_owned(),
        )]));
        assert_eq!(
            next(&obj, &PodView::Present(ours()), &good(), &config(), &at(1)),
            Step {
                status: None,
                action: Action::None
            }
        );
    }

    #[test]
    fn a_pod_of_another_owner_is_never_touched() {
        let obj = started(None);
        let other = PodView::Present(PodFacts {
            owner_uid: Some("other".into()),
            ..PodFacts::default()
        });
        let s = next(&obj, &other, &good(), &config(), &at(2));
        assert_eq!(s.action, Action::None);
    }

    #[test]
    fn pod_facts_read_the_pod_the_api_server_returns() {
        let pod = pod_from(serde_json::json!({
            "metadata": {
                "name": "m-abc",
                "labels": {"kueue.x-k8s.io/queue-name": "team-a"},
                "ownerReferences": [{"apiVersion": "compute.krishiv.ai/v1alpha1", "kind": "KrishivCompute",
                    "name": "m-abc", "uid": "uid-1", "controller": true}]
            },
            "spec": {"containers": [{"name": "engine"}], "schedulingGates": [{"name": KUEUE_GATE}]},
            "status": {
                "reason": "Evicted",
                "conditions": [
                    {"type": "Ready", "status": "False"},
                    {"type": "DisruptionTarget", "status": "True", "reason": "EvictedByKueue"}
                ],
                "containerStatuses": [{"name": "engine", "image": "i", "imageID": "", "ready": false,
                    "restartCount": 0,
                    "state": {"terminated": {"exitCode": 143, "finishedAt": "2026-12-12T10:00:00Z"}}}]
            }
        }));
        let f = PodFacts::of(&pod);
        assert_eq!(f.owner_uid.as_deref(), Some("uid-1"));
        assert!(f.gated && f.queued && !f.ready && !f.deleting);
        assert_eq!(f.engine_ended.as_ref().map(|e| e.0), Some(143));
        assert!(f.engine_ended.and_then(|e| e.1).is_some());
        assert_eq!(f.pod_reason.as_deref(), Some("Evicted"));
        assert_eq!(f.disruption.as_deref(), Some("EvictedByKueue"));
    }

    fn exited_with(facts: PodFacts, suspend: bool) -> KrishivCompute {
        let mut obj = started(None);
        let st = after_create(&obj, &CreateOutcome::Created(ours()), &config(), &at(2));
        apply(&mut obj, &st);
        obj.spec.suspend = suspend;
        let s = next(&obj, &PodView::Present(facts), &good(), &config(), &at(8));
        apply(&mut obj, &s);
        obj
    }

    #[test]
    fn only_the_engines_own_exit_is_engine_exited() {
        let ended = |f: PodFacts| PodFacts {
            engine_ended: Some((0, None)),
            ..f
        };
        // platformd's stop: the engine drained on SIGTERM while the collector is still stopping.
        let obj = exited_with(
            ended(PodFacts {
                deleting: true,
                ..ours()
            }),
            true,
        );
        assert_eq!(phase(&obj), (Phase::Exited, Some(reason::SUSPENDED.into())));
        let obj = exited_with(ended(ours()), true);
        assert_eq!(phase(&obj), (Phase::Exited, Some(reason::SUSPENDED.into())));
        // A drain and a preemption are evictions, never crashes.
        for d in [
            "EvictionByEvictionAPI",
            "PreemptionByScheduler",
            "DeletionByTaintManager",
        ] {
            let obj = exited_with(
                ended(PodFacts {
                    disruption: Some(d.into()),
                    deleting: true,
                    ..ours()
                }),
                false,
            );
            assert_eq!(
                phase(&obj),
                (Phase::Exited, Some(reason::EVICTED.into())),
                "{d}"
            );
        }
        // A delete the operator did not ask for.
        let obj = exited_with(
            ended(PodFacts {
                deleting: true,
                ..ours()
            }),
            false,
        );
        assert_eq!(
            phase(&obj),
            (Phase::Exited, Some(reason::POD_DELETED.into()))
        );
        let obj = exited_with(ended(ours()), false);
        assert_eq!(
            phase(&obj),
            (Phase::Exited, Some(reason::ENGINE_EXITED.into()))
        );
    }

    #[test]
    fn a_create_answer_naming_another_owners_pod_never_reads_or_deletes_it() {
        let other = PodFacts {
            owner_uid: Some("other".into()),
            queued: true,
            ..PodFacts::default()
        };
        for outcome in [
            CreateOutcome::Unknown(PodView::Present(other.clone())),
            CreateOutcome::Created(other.clone()),
            CreateOutcome::AlreadyExists(PodView::Present(other.clone())),
        ] {
            let mut obj = started(Some("team-a"));
            let s = after_create(&obj, &outcome, &config(), &at(2));
            assert_eq!(s.action, Action::None, "{outcome:?}");
            apply(&mut obj, &s);
            assert_eq!(
                phase(&obj),
                (Phase::Refused, Some(reason::POD_NAME_TAKEN.into())),
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn a_pod_kueue_admitted_before_the_get_after_a_lost_answer_is_kept() {
        let mut obj = started(Some("team-a"));
        let admitted = PodFacts {
            queued: true,
            scheduled: true,
            kueue_managed: true,
            ..ours()
        };
        let s = after_create(
            &obj,
            &CreateOutcome::Unknown(PodView::Present(admitted)),
            &config(),
            &at(2),
        );
        assert_eq!(s.action, Action::None);
        apply(&mut obj, &s);
        assert_eq!(phase(&obj).0, Phase::Starting);
    }

    #[test]
    fn a_409_given_the_object_from_before_the_write_asks_for_nothing() {
        let obj = object(None);
        let s = after_create(
            &obj,
            &CreateOutcome::AlreadyExists(PodView::Absent),
            &config(),
            &at(2),
        );
        assert_eq!(
            s,
            Step {
                status: None,
                action: Action::None
            }
        );
    }

    #[test]
    fn sizes_and_environments_platformd_refuses_get_their_own_reason() {
        let mut small = object(None);
        small.spec.size.cpu_millis = 199;
        let mut big = object(None);
        big.spec.environment_ref = Some(krishiv_platform_compute_kubernetes::crd::EnvironmentRef {
            lock_hash: "lh".into(),
            archive_sha256: "ah".into(),
            unpacked_bytes: 60 << 30,
        });
        for (mut obj, want) in [
            (small, reason::SIZE_TOO_SMALL),
            (big, reason::ENVIRONMENT_TOO_LARGE),
        ] {
            let s = next(&obj, &PodView::Absent, &good(), &config(), &at(1));
            assert_eq!(s.action, Action::None);
            apply(&mut obj, &s);
            assert_eq!(phase(&obj), (Phase::Refused, Some(want.into())));
        }
    }

    #[test]
    fn an_image_or_settings_the_engine_cannot_take_get_no_pod() {
        let mut digest_only = object(None);
        digest_only.spec.image = "ghcr.io/krishiv-ai/krishiv@sha256:00".into();
        let mut old = object(None);
        old.spec.image = "ghcr.io/krishiv-ai/krishiv:0.3.1@sha256:00".into();
        let no_trust = Settings::Found(BTreeMap::new());
        let cases = [
            (digest_only, good(), reason::ENGINE_TOO_OLD),
            (old, good(), reason::ENGINE_TOO_OLD),
            (object(None), no_trust, reason::ENGINE_CONFIG_INVALID),
            (
                object(None),
                Settings::Missing { again: true },
                reason::ENGINE_CONFIG_MISSING,
            ),
        ];
        for (mut obj, settings, want) in cases {
            let s = next(&obj, &PodView::Absent, &settings, &config(), &at(1));
            assert_eq!(s.action, Action::None, "{want}");
            apply(&mut obj, &s);
            assert_eq!(phase(&obj), (Phase::Refused, Some(want.into())));
            assert_eq!(cond(&obj, condition::POD_CREATED), None, "{want}");
        }
        // A ConfigMap not there yet is looked for once more, with nothing written.
        let s = next(
            &object(None),
            &PodView::Absent,
            &Settings::Missing { again: false },
            &config(),
            &at(1),
        );
        assert_eq!(
            s,
            Step {
                status: None,
                action: Action::LookAgain
            }
        );
    }

    #[test]
    fn an_object_in_another_namespace_is_left_alone() {
        let mut obj = object(None);
        obj.metadata.namespace = Some("default".into());
        let s = next(&obj, &PodView::Present(ours()), &good(), &config(), &at(1));
        assert_eq!(
            s,
            Step {
                status: None,
                action: Action::None
            }
        );
    }

    /// A Pod that is over while the engine never ran is `Exited` with its cause, and
    /// none of those causes is `EngineExited`.
    #[test]
    fn a_failed_pod_whose_engine_never_ran_is_exited_with_its_cause() {
        let over = |pod_reason: Option<&str>, fetch: Option<i32>| PodFacts {
            pod_over: true,
            pod_reason: pod_reason.map(str::to_owned),
            pod_message: Some("Node didn't have enough resource: cpu".to_owned()),
            fetch_failed: fetch,
            stage_failed: None,
            ..ours()
        };
        for (facts, want) in [
            (
                over(None, Some(pod::fetch_exit::MISMATCH)),
                reason::ENVIRONMENT_MISMATCH,
            ),
            (
                over(None, Some(pod::fetch_exit::OVER_SIZE)),
                reason::ENVIRONMENT_OVER_SIZE,
            ),
            (
                over(None, Some(pod::fetch_exit::INVALID)),
                reason::ENVIRONMENT_INVALID,
            ),
            (over(None, Some(1)), reason::ENVIRONMENT_FETCH_FAILED),
            (over(Some("Evicted"), None), reason::EVICTED),
            (over(Some("OutOfcpu"), None), reason::POD_REJECTED),
        ] {
            let obj = exited_with(facts.clone(), false);
            assert_eq!(phase(&obj), (Phase::Exited, Some(want.into())), "{facts:?}");
            let st = obj.status.clone().unwrap_or_default();
            assert!(st.finished_at.is_some());
            assert_eq!(st.exit_code, None);
            assert_eq!(
                cond(&obj, condition::READY).map(|c| c.0),
                Some("False".into())
            );
        }
        let stage = PodFacts {
            stage_failed: Some(1),
            ..over(None, None)
        };
        let obj = exited_with(stage, false);
        assert_eq!(
            phase(&obj),
            (Phase::Exited, Some(reason::POD_REJECTED.into()))
        );
        let status = obj.status.clone().unwrap_or_default();
        let ready = status
            .conditions
            .iter()
            .find(|c| c.type_ == condition::READY);
        assert_eq!(
            ready.map(|c| c.message.as_str()),
            Some("the secret stage exited with 1")
        );
        let obj = exited_with(over(Some("OutOfcpu"), None), false);
        let message = obj
            .status
            .and_then(|s| {
                s.conditions
                    .into_iter()
                    .find(|c| c.type_ == condition::READY)
            })
            .map(|c| c.message)
            .unwrap_or_default();
        assert!(message.contains("OutOfcpu"), "{message}");
        // Without `pod_over` a waiting engine is still starting.
        let obj = exited_with(
            PodFacts {
                fetch_failed: Some(pod::fetch_exit::MISMATCH),
                stage_failed: None,
                ..ours()
            },
            false,
        );
        assert_eq!(phase(&obj).0, Phase::Starting);
    }

    #[test]
    fn pod_facts_read_a_failed_stage() -> Result<(), serde_json::Error> {
        let pod: Pod = serde_json::from_value(serde_json::json!({
            "status": {"phase": "Failed", "initContainerStatuses": [{"name": "stage", "image": "i", "imageID": "",
                "ready": false, "restartCount": 0, "state": {"terminated": {"exitCode": 1}}}]}
        }))?;
        let f = PodFacts::of(&pod);
        assert_eq!((f.stage_failed, f.fetch_failed), (Some(1), None));
        Ok(())
    }

    #[test]
    fn pod_facts_read_a_failed_pod_and_its_fetch() {
        let pod = pod_from(serde_json::json!({
            "metadata": {"name": "m-abc"},
            "spec": {"containers": [{"name": "engine"}]},
            "status": {
                "phase": "Failed",
                "reason": "OutOfcpu",
                "message": "no cpu",
                "initContainerStatuses": [{"name": "fetch", "image": "i", "imageID": "", "ready": false,
                    "restartCount": 0, "state": {"terminated": {"exitCode": 3}}}],
                "containerStatuses": [{"name": "engine", "image": "i", "imageID": "", "ready": false,
                    "restartCount": 0, "state": {"waiting": {"reason": "PodInitializing"}}}]
            }
        }));
        let f = PodFacts::of(&pod);
        assert!(f.pod_over);
        assert_eq!(f.fetch_failed, Some(pod::fetch_exit::MISMATCH));
        assert_eq!(f.engine_ended, None);
        assert_eq!(f.pod_message.as_deref(), Some("no cpu"));
        let running = pod_from(serde_json::json!({
            "metadata": {"name": "m-abc"},
            "status": {"phase": "Running", "initContainerStatuses": [{"name": "fetch", "image": "i",
                "imageID": "", "ready": false, "restartCount": 0, "state": {"terminated": {"exitCode": 0}}}]}
        }));
        let f = PodFacts::of(&running);
        assert!(!f.pod_over);
        assert_eq!(f.fetch_failed, None);
    }

    /// A member refused after it ran is not left `Ready`, and it gets its end time.
    #[test]
    fn a_running_member_refused_later_is_not_ready_and_has_ended() {
        let mut obj = started(None);
        let st = after_create(&obj, &CreateOutcome::Created(ours()), &config(), &at(2));
        apply(&mut obj, &st);
        let ready = PodFacts {
            ready: true,
            ..ours()
        };
        let s = next(
            &obj,
            &PodView::Present(ready.clone()),
            &good(),
            &config(),
            &at(3),
        );
        apply(&mut obj, &s);
        assert_eq!(phase(&obj).0, Phase::Running);
        obj.spec.image = "docker.io/evil:1".to_owned();
        let s = next(&obj, &PodView::Present(ready), &good(), &config(), &at(4));
        apply(&mut obj, &s);
        assert_eq!(
            phase(&obj),
            (Phase::Refused, Some(reason::IMAGE_NOT_ALLOWED.into()))
        );
        assert_eq!(
            cond(&obj, condition::READY),
            Some(("False".into(), reason::IMAGE_NOT_ALLOWED.into()))
        );
        assert_eq!(obj.status.and_then(|s| s.finished_at), Some(at(4)));
    }

    /// A refusal before any Pod writes no `Ready` and no end time.
    #[test]
    fn a_refusal_before_any_pod_writes_no_ready_and_no_end() {
        let mut obj = object(None);
        obj.spec.image = "docker.io/evil:1".to_owned();
        let s = next(&obj, &PodView::Absent, &good(), &config(), &at(1));
        apply(&mut obj, &s);
        assert_eq!(cond(&obj, condition::READY), None);
        assert_eq!(obj.status.and_then(|s| s.finished_at), None);
    }

    /// A suspended object without `PodCreated` that finds a Pod of ours deletes it now.
    #[test]
    fn a_suspended_object_deletes_a_pod_of_ours_found_before_pod_created() {
        let mut obj = object(None);
        obj.spec.suspend = true;
        let s = next(&obj, &PodView::Present(ours()), &good(), &config(), &at(1));
        assert_eq!(
            s.action,
            Action::DeletePod {
                uid: None,
                grace_seconds: 300
            }
        );
        let theirs = PodFacts {
            owner_uid: Some("other".to_owned()),
            ..PodFacts::default()
        };
        let s = next(&obj, &PodView::Present(theirs), &good(), &config(), &at(1));
        assert_eq!(s.action, Action::None);
    }
}
