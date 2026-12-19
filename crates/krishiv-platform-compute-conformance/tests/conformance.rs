// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The conformance suite against in-memory backends: one that follows the spec passes, and each that breaks one
//! rule.1 fails at the step that checks it.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_compute_backend::{
    BackendCaps, BackendError, BackendRef, ClientEndpoints, ComputeBackend, EngineArtifact,
    InstallId, MemberId, MemberSize, MemberSpec, MemberToken, Observed, ObservedState,
    TrustMaterial,
};
use krishiv_platform_compute_conformance::{ConformanceFailure, Inspect, Pause, lifecycle};
use serde_json::{Map, Value};
use uuid::Uuid;

/// One rule the fake breaks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Flaw {
    None,
    CreateNotIdempotent,
    DeleteNotIdempotent,
    WrongIdentity,
    NoEndTime,
    ListsAfterDelete,
    NeverReady,
    /// `update_trust` answers `Ok` and keeps the old material.
    TrustIgnored,
    /// `renew_token` answers `Ok` and keeps the old token.
    TokenIgnored,
    /// A `start` of a running member starts a second process.
    StartsTwice,
    /// A `stop` of a stopped member records a new end time.
    StopRestamps,
    /// `signal_stop` waits past the grace.
    SignalWaits,
    /// `signal_stop` of an ended member is refused.
    SignalEndedRefused,
    /// `signal_stop` of a deleted member answers `Ok`.
    SignalDeletedOk,
    /// `delete_member` answers `Ok` and leaves the member's object.
    MemberDeleteIgnored,
    /// `delete` by the reference answers `Ok` and leaves the object; `delete_member` works.
    RefDeleteIgnored,
    /// No graceful stop at all: allowed, the member is killed at the grace's end.
    NoGracefulStop,
    /// `stop` answers before the member has ended.
    StopReturnsEarly,
    /// The first `start` is refused with a retryable error: allowed, and said.
    FirstStartRefused,
    /// `list` gives a reference to another process with the same identity, state and end time.
    ListsAnother,
}

#[derive(Clone)]
struct Obj {
    member: MemberId,
    state: ObservedState,
    ready_at: Option<Timestamp>,
    finished_at: Option<Timestamp>,
    trust: TrustMaterial,
    process: Option<u32>,
}

struct Fake {
    flaw: Flaw,
    start_stop: bool,
    objects: Mutex<BTreeMap<String, Obj>>,
    creates: Mutex<u32>,
    spawned: Mutex<u32>,
}

impl Fake {
    fn new(flaw: Flaw) -> Self {
        Self {
            flaw,
            start_stop: true,
            objects: Mutex::new(BTreeMap::new()),
            creates: Mutex::new(0),
            spawned: Mutex::new(0),
        }
    }

    fn without_start_stop() -> Self {
        Self {
            start_stop: false,
            ..Self::new(Flaw::None)
        }
    }

    fn key(r: &BackendRef) -> Result<String, BackendError> {
        r.get("name")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| BackendError::ForeignRef {
                reason: "no name".into(),
            })
    }

    fn with<T>(&self, f: impl FnOnce(&mut BTreeMap<String, Obj>) -> T) -> Result<T, BackendError> {
        let mut g = self.objects.lock().map_err(|_| BackendError::Unavailable {
            reason: "poisoned".into(),
        })?;
        Ok(f(&mut g))
    }
}

/// What [`Flaw::ListsAnother`] puts behind a listed name.
const OTHER: &str = " (another)";

fn reference(name: &str) -> BackendRef {
    let mut m = Map::new();
    m.insert("name".into(), Value::from(name));
    BackendRef::from_object(m)
}

impl ComputeBackend for Fake {
    fn kind(&self) -> &'static str {
        if self.start_stop { "fake" } else { "fixed" }
    }

    fn capabilities(&self) -> BackendCaps {
        BackendCaps {
            start_stop: self.start_stop,
            limits_enforced: true,
            ..BackendCaps::default()
        }
    }

    async fn validate(&self, spec: &MemberSpec) -> Result<(), BackendError> {
        if spec.size.memory_bytes == 0 {
            return Err(BackendError::Invalid {
                reason: "no memory".into(),
            });
        }
        Ok(())
    }

    async fn create(&self, spec: &MemberSpec) -> Result<BackendRef, BackendError> {
        let n = {
            let mut c = self.creates.lock().map_err(|_| BackendError::Unavailable {
                reason: "poisoned".into(),
            })?;
            *c += 1;
            *c
        };
        let name = if self.flaw == Flaw::CreateNotIdempotent {
            format!("{}-{n}", spec.member_id)
        } else {
            spec.member_id.to_string()
        };
        let start_stop = self.start_stop;
        self.with(|o| {
            o.entry(name.clone()).or_insert(Obj {
                member: spec.member_id,
                state: if start_stop {
                    ObservedState::Created
                } else {
                    ObservedState::Running
                },
                ready_at: if start_stop {
                    None
                } else {
                    Some(Timestamp::UNIX_EPOCH)
                },
                finished_at: None,
                trust: spec.trust.clone(),
                process: (!start_stop).then_some(0),
            });
        })?;
        Ok(reference(&name))
    }

    async fn start(&self, r: &BackendRef) -> Result<(), BackendError> {
        if !self.start_stop {
            return Err(BackendError::NotSupported {
                backend: "fixed",
                operation: "start",
            });
        }
        let k = Self::key(r)?;
        let flaw = self.flaw;
        let pid = {
            let mut n = self.spawned.lock().map_err(|_| BackendError::Unavailable {
                reason: "poisoned".into(),
            })?;
            *n += 1;
            *n
        };
        if flaw == Flaw::FirstStartRefused && pid == 1 {
            return Err(BackendError::Unavailable {
                reason: "port taken".into(),
            });
        }
        self.with(|o| match o.get_mut(&k) {
            Some(obj) => {
                if obj.process.is_none() || flaw == Flaw::StartsTwice {
                    obj.process = Some(pid);
                }
                if flaw != Flaw::NeverReady {
                    obj.state = ObservedState::Running;
                    obj.ready_at = Some(Timestamp::UNIX_EPOCH);
                } else {
                    obj.state = ObservedState::Starting;
                }
                Ok(())
            }
            None => Err(BackendError::ForeignRef { reason: k.clone() }),
        })?
    }

    async fn signal_stop(&self, r: &BackendRef) -> Result<(), BackendError> {
        let k = Self::key(r)?;
        if self.flaw == Flaw::SignalWaits {
            tokio::time::sleep(Duration::from_millis(1100)).await;
        }
        if self.flaw == Flaw::NoGracefulStop {
            return Err(BackendError::NotSupported {
                backend: "fake",
                operation: "signal_stop",
            });
        }
        let flaw = self.flaw;
        self.with(|o| match o.get(&k) {
            None if flaw == Flaw::SignalDeletedOk => Ok(()),
            None => Err(BackendError::NotFound(MemberId(Uuid::nil()))),
            Some(obj) if !obj.state.is_alive() && flaw == Flaw::SignalEndedRefused => {
                Err(BackendError::Invalid {
                    reason: "not running".into(),
                })
            }
            // The graceful stop is only delivered: the member drains until `stop` ends it.
            Some(_) => Ok(()),
        })?
    }

    async fn stop(&self, r: &BackendRef, _grace: Duration) -> Result<(), BackendError> {
        let k = Self::key(r)?;
        let flaw = self.flaw;
        if flaw == Flaw::StopReturnsEarly {
            return Ok(());
        }
        self.with(|o| {
            if let Some(obj) = o.get_mut(&k) {
                obj.state = ObservedState::Exited { code: Some(0) };
                obj.process = None;
                if flaw == Flaw::StopRestamps {
                    obj.finished_at = obj.finished_at.map_or(Some(Timestamp::UNIX_EPOCH), |t| {
                        t.checked_add(jiff::SignedDuration::from_secs(1)).ok()
                    });
                } else if flaw != Flaw::NoEndTime && obj.finished_at.is_none() {
                    obj.finished_at = Some(Timestamp::UNIX_EPOCH);
                }
            }
        })
    }

    async fn delete_member(&self, m: &MemberId) -> Result<(), BackendError> {
        let m = *m;
        let flaw = self.flaw;
        self.with(|o| {
            if !matches!(flaw, Flaw::ListsAfterDelete | Flaw::MemberDeleteIgnored) {
                o.retain(|_, obj| obj.member != m);
            }
            Ok(())
        })?
    }

    async fn delete(&self, r: &BackendRef) -> Result<(), BackendError> {
        let k = Self::key(r)?;
        let flaw = self.flaw;
        self.with(|o| match o.get(&k).map(|obj| obj.member) {
            Some(_) if matches!(flaw, Flaw::ListsAfterDelete | Flaw::RefDeleteIgnored) => Ok(()),
            Some(_) => {
                o.remove(&k);
                Ok(())
            }
            None if flaw == Flaw::DeleteNotIdempotent => Err(BackendError::Unavailable {
                reason: "no such object".into(),
            }),
            None => Ok(()),
        })?
    }

    async fn observe(&self, r: &BackendRef) -> Result<Observed, BackendError> {
        let k = Self::key(r)?;
        let flaw = self.flaw;
        let other = k.strip_suffix(OTHER);
        let obj = self.with(|o| o.get(other.unwrap_or(&k)).cloned())?;
        Ok(match obj {
            None => Observed {
                state: ObservedState::Absent,
                address: None,
                client_endpoints: ClientEndpoints::default(),
                ready_at: None,
                finished_at: None,
                reported_member: None,
                writer_lost: None,
                last_output: None,
            },
            Some(obj) => Observed {
                state: if flaw == Flaw::ListsAfterDelete && obj.finished_at.is_some() {
                    ObservedState::Absent
                } else {
                    obj.state
                },
                address: Some(if other.is_some() {
                    "127.0.0.1:15003".into()
                } else {
                    "127.0.0.1:15002".into()
                }),
                client_endpoints: ClientEndpoints::default(),
                ready_at: obj.ready_at,
                finished_at: obj.finished_at,
                reported_member: if flaw == Flaw::WrongIdentity {
                    Some(MemberId(Uuid::from_u128(99)))
                } else {
                    Some(obj.member)
                },
                writer_lost: None,
                last_output: None,
            },
        })
    }

    async fn list(&self, _owner: &InstallId) -> Result<Vec<(MemberId, BackendRef)>, BackendError> {
        self.with(|o| {
            o.iter()
                .map(|(k, obj)| {
                    let other = if self.flaw == Flaw::ListsAnother {
                        OTHER
                    } else {
                        ""
                    };
                    (obj.member, reference(&format!("{k}{other}")))
                })
                .collect()
        })
    }

    async fn update_trust(&self, r: &BackendRef, t: &TrustMaterial) -> Result<(), BackendError> {
        let k = Self::key(r)?;
        let flaw = self.flaw;
        self.with(|o| match o.get_mut(&k) {
            Some(obj) => {
                if flaw != Flaw::TrustIgnored {
                    obj.trust = t.clone();
                }
                true
            }
            None => false,
        })?
        .then_some(())
        .ok_or(BackendError::NotFound(MemberId(Uuid::nil())))
    }

    async fn renew_token(&self, r: &BackendRef, token: &MemberToken) -> Result<(), BackendError> {
        let k = Self::key(r)?;
        let flaw = self.flaw;
        self.with(|o| match o.get_mut(&k) {
            Some(obj) => {
                if flaw != Flaw::TokenIgnored {
                    obj.trust.member_token = token.clone();
                }
                true
            }
            None => false,
        })?
        .then_some(())
        .ok_or(BackendError::NotFound(MemberId(Uuid::nil())))
    }
}

impl Inspect for Fake {
    async fn trust(&self, r: &BackendRef) -> Option<TrustMaterial> {
        let k = Self::key(r).ok()?;
        self.with(|o| o.get(&k).map(|obj| obj.trust.clone()))
            .ok()
            .flatten()
    }

    async fn process(&self, r: &BackendRef) -> Option<String> {
        let k = Self::key(r).ok()?;
        self.with(|o| o.get(&k).and_then(|obj| obj.process))
            .ok()
            .flatten()
            .map(|p| p.to_string())
    }
}

/// Waits for nothing and keeps the steps whose start was refused.
#[derive(Default)]
struct NoPause(Mutex<Vec<&'static str>>);

impl Pause for NoPause {
    async fn pause(&self) {}

    fn start_refused(&self, step: &'static str, _error: &BackendError) {
        if let Ok(mut steps) = self.0.lock() {
            steps.push(step);
        }
    }
}

fn spec() -> MemberSpec {
    MemberSpec {
        member_id: MemberId(Uuid::from_u128(7)),
        org_id: Uuid::from_u128(1),
        workspace_id: Uuid::from_u128(2),
        compute_id: Uuid::from_u128(3),
        owner_id: Uuid::from_u128(9),
        size: MemberSize {
            name: "small".into(),
            cpu_millis: 2000,
            memory_bytes: 8 << 30,
        },
        engine_version: "0.3.1".into(),
        engine: EngineArtifact::Binary("/usr/bin/krishiv".into()),
        spark_version: "4.1".into(),
        engine_config: vec![],
        resource_groups: None,
        environment_ref: None,
        run_as: None,
        trust: TrustMaterial {
            verification_keys: "{}".into(),
            certificate_pem: "CERT".into(),
            private_key_pem: "KEY".into(),
            client_ca_pem: "CA".into(),
            member_token: MemberToken::new("TOKEN".into()),
        },
    }
}

fn rotated() -> TrustMaterial {
    TrustMaterial {
        verification_keys: "{\"keys\":[]}".into(),
        certificate_pem: "CERT 2".into(),
        private_key_pem: "KEY 2".into(),
        client_ca_pem: "CA 2".into(),
        member_token: MemberToken::new("TOKEN 2".into()),
    }
}

async fn run(b: &Fake) -> Result<BackendCaps, ConformanceFailure> {
    run_with(b, &NoPause::default()).await
}

async fn run_with(b: &Fake, pause: &NoPause) -> Result<BackendCaps, ConformanceFailure> {
    lifecycle(
        b,
        &InstallId(Uuid::from_u128(5)),
        &spec(),
        &rotated(),
        Duration::from_secs(1),
        pause,
        3,
        b,
    )
    .await
}

fn failed_step(r: Result<BackendCaps, ConformanceFailure>) -> &'static str {
    match r {
        Ok(_) => "passed",
        Err(ConformanceFailure::Call { step, .. } | ConformanceFailure::Wrong { step, .. }) => step,
    }
}

#[tokio::test]
async fn a_backend_that_follows_the_spec_passes() {
    let b = Fake::new(Flaw::None);
    assert_eq!(run(&b).await, Ok(b.capabilities()));
}

#[tokio::test]
async fn a_backend_without_a_graceful_stop_passes() {
    let b = Fake::new(Flaw::NoGracefulStop);
    assert_eq!(run(&b).await, Ok(b.capabilities()));
}

#[tokio::test]
async fn a_start_that_is_refused_first_passes_and_is_said() {
    for (flaw, said) in [
        (Flaw::None, vec![]),
        (Flaw::FirstStartRefused, vec!["start"]),
    ] {
        let (b, pause) = (Fake::new(flaw), NoPause::default());
        assert_eq!(run_with(&b, &pause).await, Ok(b.capabilities()));
        assert_eq!(pause.0.into_inner().ok(), Some(said));
    }
}

#[tokio::test]
async fn a_backend_without_start_and_stop_is_checked_for_observe_and_list() {
    let b = Fake::without_start_stop();
    assert_eq!(run(&b).await, Ok(b.capabilities()));
}

#[tokio::test]
async fn each_broken_rule_fails_at_its_step() {
    for (flaw, step) in [
        (Flaw::CreateNotIdempotent, "create again"),
        (Flaw::DeleteNotIdempotent, "delete again"),
        (Flaw::WrongIdentity, "ready"),
        (Flaw::NoEndTime, "stopped"),
        (Flaw::StopReturnsEarly, "stopped"),
        (Flaw::ListsAfterDelete, "list deleted"),
        (Flaw::NeverReady, "ready"),
        (Flaw::TokenIgnored, "token renewal"),
        (Flaw::TrustIgnored, "trust rotation"),
        (Flaw::StartsTwice, "start again"),
        (Flaw::StopRestamps, "stop again"),
        (Flaw::SignalWaits, "signal stop"),
        (Flaw::SignalEndedRefused, "signal stopped"),
        (Flaw::SignalDeletedOk, "signal deleted"),
        (Flaw::MemberDeleteIgnored, "deleted by member"),
        (Flaw::RefDeleteIgnored, "deleted"),
        (Flaw::ListsAnother, "list running"),
    ] {
        assert_eq!(failed_step(run(&Fake::new(flaw)).await), step);
    }
}

#[tokio::test]
async fn a_spec_that_cannot_run_fails_validate() {
    let mut s = spec();
    s.size.memory_bytes = 0;
    let b = Fake::new(Flaw::None);
    let r = lifecycle(
        &b,
        &InstallId(Uuid::nil()),
        &s,
        &rotated(),
        Duration::ZERO,
        &NoPause::default(),
        1,
        &b,
    )
    .await;
    assert_eq!(failed_step(r), "validate");
    let same = lifecycle(
        &b,
        &InstallId(Uuid::nil()),
        &spec(),
        &spec().trust,
        Duration::ZERO,
        &NoPause::default(),
        1,
        &b,
    )
    .await;
    assert_eq!(failed_step(same), "rotation input");
}
