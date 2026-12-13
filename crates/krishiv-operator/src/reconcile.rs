// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! One reconcile pass of one object, pure (#190 delta review D1, D6, F5, F12): the object and what the API server
//! answered about its Pod in, the new `status` and the one call to make out. The loop around it reads the Pod **by
//! name from the API server** (never the watch cache, D1 a), writes the status, then makes the call.
//!
//! The rules it keeps:
//! - **At most one Pod per object, ever** (F5): [`next`] asks for [`Action::MarkPodCreated`]: the loop writes the
//!   status that sets `PodCreated` and, only when that write succeeded, creates the Pod in the same pass. Once
//!   `PodCreated` is set no pass asks for a create again, so a crash between the write and the create costs a start
//!   (`PodCreateLost`), never a second Pod.
//! - **"No Pod" ends the member**, and the same pass deletes the Pod by name, so a create that lands late is
//!   removed; on an `Exited` or `Refused` object any Pod of ours is deleted on sight (D1 a).
//! - **A create's outcome** maps by D1 b's table in [`after_create`]: a lost answer is never retried.
//! - **Kueue** is read from the Pod alone (D6): its admission gate means `Queued`; a queued Pod that came back
//!   without the gate was not taken by Kueue and is deleted (`QueueNotManaged`).
//! - **Stop** (F12, D2): once `spec.suspend` is set the Pod is deleted with `spec.drainGraceSeconds` as the grace.

use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use krishiv_platform_compute_kubernetes::crd::{
    KrishivCompute, KrishivComputeStatus, Phase, condition, reason,
};

use crate::admit::{self, Decision};
use crate::config::OperatorConfig;
use crate::pod::{self, BuildError};

/// Kueue's admission scheduling gate on a Pod it manages *(memory; checked by the SK8 Kueue case)*.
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
    /// The `DisruptionTarget` condition's reason, when true (a preemption or Kueue's eviction).
    pub disruption: Option<String>,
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
        Self {
            owner_uid,
            deleting: pod.metadata.deletion_timestamp.is_some(),
            gated,
            queued,
            ready: cond("Ready").is_some(),
            engine_ended,
            pod_reason: status.and_then(|s| s.reason.clone()),
            disruption: cond("DisruptionTarget").and_then(|c| c.reason.clone()),
        }
    }
}

/// The one call a pass makes after writing `status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Nothing.
    None,
    /// Write the status (it sets `PodCreated`); only when that write succeeded, create the Pod and Service built
    /// for the object, and feed the answer to [`after_create`].
    MarkPodCreated,
    /// Delete the Pod by name with this grace in seconds (a 404 counts as done).
    DeletePod {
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

/// The next step for `obj` whose Pod is `pod`, at `now`.
#[must_use]
pub fn next(obj: &KrishivCompute, pod: &PodView, config: &OperatorConfig, now: &Time) -> Step {
    let mut s = Status::of(obj);
    let ours = |f: &PodFacts| f.owner_uid.is_some() && f.owner_uid == obj.metadata.uid;
    let delete_ours = |f: &PodFacts| {
        if ours(f) && !f.deleting {
            Action::DeletePod {
                grace_seconds: obj.spec.drain_grace_seconds,
            }
        } else {
            Action::None
        }
    };

    match admit::decide(obj, config) {
        Decision::NotMine => return Step::none(),
        Decision::Refuse { reason, message } => {
            s.refuse(reason, &message, now);
            let action = match pod {
                PodView::Present(f) => delete_ours(f),
                PodView::Absent => Action::None,
            };
            return s.step(action);
        }
        Decision::Accept => {}
    }

    // An ended member stays ended; any Pod of ours is removed on sight (D1 a).
    if matches!(s.phase(), Phase::Exited | Phase::Refused) {
        let action = match pod {
            PodView::Present(f) => delete_ours(f),
            PodView::Absent => Action::None,
        };
        return s.step(action);
    }

    if !s.pod_created() {
        if obj.spec.suspend {
            s.exit(reason::SUSPENDED, None, now);
            return s.step(Action::None);
        }
        if let PodView::Present(f) = pod
            && !ours(f)
        {
            s.refuse(
                reason::POD_NAME_TAKEN,
                "a Pod of this object's name has another owner",
                now,
            );
            return s.step(Action::None);
        }
        return match pod::build(obj, config) {
            Ok(_) => {
                s.set(condition::POD_CREATED, true, ASKED, "", now);
                s.set_phase(Phase::Pending, None);
                s.step(Action::MarkPodCreated)
            }
            Err(BuildError::NotStored(_)) => Step::none(),
            Err(e) => {
                s.refuse(reason::POD_REJECTED, &e.to_string(), now);
                s.step(Action::None)
            }
        };
    }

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
            s.step(Action::DeletePod {
                grace_seconds: obj.spec.drain_grace_seconds,
            })
        }
        PodView::Present(f) if !ours(f) => {
            s.refuse(
                reason::POD_NAME_TAKEN,
                "a Pod of this object's name has another owner",
                now,
            );
            s.step(Action::None)
        }
        PodView::Present(f) => {
            s.mark_pod_seen(now);
            s.observe_pod(f, obj.spec.queue_name.is_some(), now);
            if s.phase() == Phase::Exited {
                return s.step(Action::None);
            }
            if obj.spec.suspend {
                return s.step(delete_ours(f));
            }
            s.step(Action::None)
        }
    }
}

/// The step after the Pod create answered `outcome` (D1 b).
#[must_use]
pub fn after_create(
    obj: &KrishivCompute,
    outcome: &CreateOutcome,
    config: &OperatorConfig,
    now: &Time,
) -> Step {
    let mut s = Status::of(obj);
    let grace = obj.spec.drain_grace_seconds;
    match outcome {
        CreateOutcome::Created(f) => {
            if obj.spec.queue_name.is_some() && !f.gated {
                s.refuse(
                    reason::QUEUE_NOT_MANAGED,
                    "the Pod has a Kueue queue label but no admission gate: Kueue's Pod integration does not manage \
                     this namespace",
                    now,
                );
                return s.step(Action::DeletePod { grace_seconds: 0 });
            }
            s.mark_pod_seen(now);
            s.observe_pod(f, obj.spec.queue_name.is_some(), now);
            s.step(Action::None)
        }
        CreateOutcome::AlreadyExists(view) => next(obj, view, config, now),
        CreateOutcome::QuotaExceeded(m) => {
            s.exit(reason::QUOTA, Some(m), now);
            s.step(Action::None)
        }
        CreateOutcome::Rejected(m) => {
            s.refuse(reason::POD_REJECTED, m, now);
            s.step(Action::None)
        }
        CreateOutcome::Unknown(PodView::Present(f)) => {
            after_create(obj, &CreateOutcome::Created(f.clone()), config, now)
        }
        CreateOutcome::Unknown(PodView::Absent) => {
            s.exit(reason::POD_CREATE_LOST, None, now);
            s.step(Action::DeletePod {
                grace_seconds: grace,
            })
        }
    }
}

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

    fn refuse(&mut self, why: &'static str, message: &str, now: &Time) {
        self.set(condition::SPEC_ACCEPTED, false, why, message, now);
        self.set_phase(Phase::Refused, Some(why));
    }

    fn exit(&mut self, why: &str, message: Option<&str>, now: &Time) {
        self.set_phase(Phase::Exited, Some(why));
        if self.new.finished_at.is_none() {
            self.new.finished_at = Some(now.clone());
        }
        self.set(condition::READY, false, why, message.unwrap_or(""), now);
    }

    /// Reads a Pod of ours into phase, reason, `Admitted`, `Ready` and the times.
    fn observe_pod(&mut self, f: &PodFacts, queued: bool, now: &Time) {
        if let Some((code, at)) = &f.engine_ended {
            let why = if f.disruption.as_deref().is_some_and(|d| d.contains("Kueue")) {
                reason::QUEUE_EVICTION
            } else if f.pod_reason.as_deref() == Some("Evicted") {
                reason::EVICTED
            } else {
                reason::ENGINE_EXITED
            };
            self.new.exit_code = Some(*code);
            self.new.finished_at = at.clone().or_else(|| Some(now.clone()));
            self.exit(why, None, now);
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
        Self {
            status: None,
            action: Action::None,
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
image_prefixes = ["ghcr.io/krishiv-ai/"]
fetch_image = "ghcr.io/krishiv-ai/fetch:1"
collector_image = "ghcr.io/krishiv-ai/collector:1"
"#;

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
                image: "ghcr.io/krishiv-ai/krishiv@sha256:00".to_owned(),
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
        obj.metadata.labels = Some(BTreeMap::from([(
            INSTALL_LABEL.to_owned(),
            "inst-1".to_owned(),
        )]));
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
        let s = next(&obj, &PodView::Absent, &config(), &at(1));
        assert_eq!(s.action, Action::MarkPodCreated);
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
        let s = next(&obj, &PodView::Absent, &config(), &at(2));
        assert_eq!(s.action, Action::DeletePod { grace_seconds: 300 });
        apply(&mut obj, &s);
        assert_eq!(
            phase(&obj),
            (Phase::Exited, Some(reason::POD_CREATE_LOST.into()))
        );
        // Ended stays ended: a Pod that lands later is deleted, nothing is created.
        let s = next(&obj, &PodView::Present(ours()), &config(), &at(3));
        assert_eq!(s.action, Action::DeletePod { grace_seconds: 300 });
        assert_eq!(
            next(&obj, &PodView::Absent, &config(), &at(4)).action,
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
                            &config(),
                            &at(10 + i64::try_from(i).unwrap_or_default()),
                        );
                        assert_ne!(s.action, Action::MarkPodCreated, "{a:?} {b:?} {c:?}");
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
        let s = next(&obj, &ready, &config(), &at(5));
        apply(&mut obj, &s);
        assert_eq!(phase(&obj).0, Phase::Running);
        assert_eq!(
            obj.status.as_ref().and_then(|s| s.ready_at.clone()),
            Some(at(5))
        );
        let again = next(&obj, &ready, &config(), &at(9));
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
        let s = next(&obj, &PodView::Absent, &config(), &at(3));
        assert_eq!(s.action, Action::DeletePod { grace_seconds: 300 });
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
            let s = next(&obj, &PodView::Present(facts.clone()), &config(), &at(8));
            apply(&mut obj, &s);
            assert_eq!(phase(&obj), (Phase::Exited, Some(want.into())));
            let st = obj.status.clone().unwrap_or_default();
            assert_eq!(st.exit_code, facts.engine_ended.as_ref().map(|e| e.0));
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
                Action::DeletePod { grace_seconds: 300 },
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
        assert_eq!(s.action, Action::DeletePod { grace_seconds: 0 });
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
        let st = next(&obj, &admitted, &config(), &at(6));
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
            &config(),
            &at(3),
        );
        assert_eq!(s.action, Action::DeletePod { grace_seconds: 900 });
        apply(&mut obj, &s);
        // While the delete runs, no second delete.
        let deleting = PodView::Present(PodFacts {
            deleting: true,
            ..ours()
        });
        assert_eq!(
            next(&obj, &deleting, &config(), &at(4)).action,
            Action::None
        );
        let s = next(&obj, &PodView::Absent, &config(), &at(5));
        apply(&mut obj, &s);
        assert_eq!(phase(&obj), (Phase::Exited, Some(reason::SUSPENDED.into())));
    }

    #[test]
    fn a_suspended_object_never_makes_a_pod() {
        let mut obj = object(None);
        obj.spec.suspend = true;
        let s = next(&obj, &PodView::Absent, &config(), &at(1));
        assert_eq!(s.action, Action::None);
        apply(&mut obj, &s);
        assert_eq!(phase(&obj), (Phase::Exited, Some(reason::SUSPENDED.into())));
    }

    #[test]
    fn a_refused_image_makes_no_pod_and_removes_one_of_ours() {
        let mut obj = object(None);
        obj.spec.image = "docker.io/evil:1".to_owned();
        let s = next(&obj, &PodView::Absent, &config(), &at(1));
        assert_eq!(s.action, Action::None);
        apply(&mut obj, &s);
        assert_eq!(
            phase(&obj),
            (Phase::Refused, Some(reason::IMAGE_NOT_ALLOWED.into()))
        );
        assert_eq!(
            next(&obj, &PodView::Present(ours()), &config(), &at(2)).action,
            Action::DeletePod { grace_seconds: 300 }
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
            next(&obj, &PodView::Present(ours()), &config(), &at(1)),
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
        let s = next(&obj, &other, &config(), &at(2));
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
}
