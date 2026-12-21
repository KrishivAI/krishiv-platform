// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The backend against an in-memory cluster that acts as the operator does: the conformance suite, then the
//! rules the suite does not see.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use k8s_openapi::jiff::Timestamp;
use krishiv_platform_compute_backend::{
    BackendError, BackendRef, ComputeBackend, EngineArtifact, InstallId, MemberId, MemberSize,
    MemberSpec, MemberToken, ObservedState, TrustMaterial,
};
use krishiv_platform_compute_conformance::{Crash, Inspect, Pause, lifecycle, survival};
use krishiv_platform_compute_kubernetes::backend::{
    Identity, KubernetesBackend, KubernetesConfig, ReadyProbe,
};
use krishiv_platform_compute_kubernetes::cluster::{ApiError, Cluster};
use krishiv_platform_compute_kubernetes::crd::{KrishivCompute, KrishivComputeStatus};
use uuid::Uuid;

type Data = BTreeMap<String, String>;

#[derive(Default)]
struct State {
    objects: BTreeMap<String, KrishivCompute>,
    configs: BTreeMap<String, Data>,
    secrets: BTreeMap<String, Data>,
    /// The operator does nothing.
    stalled: bool,
    /// The next object apply fails with this code.
    refuse: Option<u16>,
    /// The object is deleted by someone else right after the next read of it.
    vanish: bool,
    /// Secret deletes fail.
    keep_secrets: bool,
    /// Objects created, for their uids.
    created: u32,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<State>>);

impl Fake {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One operator pass over `object`.
    fn reconcile(object: &mut KrishivCompute) {
        let mut status = object.status.clone().unwrap_or_default();
        status.observed_generation = object.metadata.generation;
        let done = status.phase.as_deref() == Some("Exited");
        if !done && object.spec.suspend {
            status.phase = Some("Exited".to_owned());
            status.finished_at = Some(Time(Timestamp::now()));
        } else if !done {
            status.phase = Some("Running".to_owned());
            status
                .ready_at
                .get_or_insert_with(|| Time(Timestamp::now()));
        }
        object.status = Some(status);
    }

    fn crash(&self, name: &str) {
        if let Some(object) = self.state().objects.get_mut(name) {
            object.status = Some(KrishivComputeStatus {
                observed_generation: object.metadata.generation,
                phase: Some("Exited".to_owned()),
                exit_code: Some(137),
                finished_at: Some(Time(Timestamp::now())),
                ..KrishivComputeStatus::default()
            });
        }
    }
}

impl Cluster for Fake {
    async fn compute(&self, name: &str) -> Result<Option<KrishivCompute>, ApiError> {
        let mut state = self.state();
        let found = state.objects.get(name).cloned();
        if std::mem::take(&mut state.vanish) {
            state.objects.remove(name);
        }
        Ok(found)
    }

    async fn computes(&self, install: &str) -> Result<Vec<KrishivCompute>, ApiError> {
        Ok(self
            .state()
            .objects
            .values()
            .filter(|o| {
                o.metadata
                    .labels
                    .as_ref()
                    .and_then(|l| l.get("krishiv.ai/install"))
                    .is_some_and(|v| v == install)
            })
            .cloned()
            .collect())
    }

    async fn apply_compute(&self, object: &KrishivCompute) -> Result<(), ApiError> {
        let mut state = self.state();
        if let Some(code) = state.refuse.take() {
            return Err(ApiError::Status {
                code,
                message: "refused".to_owned(),
            });
        }
        let stalled = state.stalled;
        let name = object.metadata.name.clone().unwrap_or_default();
        state.created += 1;
        let fresh = state.created.to_string();
        let held = state.objects.get(&name);
        // As the API server: an apply that names a uid never creates.
        if object.metadata.uid.is_some()
            && held.and_then(|h| h.metadata.uid.as_ref()) != object.metadata.uid.as_ref()
        {
            return Err(ApiError::Status {
                code: 409,
                message: "uid".to_owned(),
            });
        }
        let uid = held.and_then(|h| h.metadata.uid.clone()).unwrap_or(fresh);
        let generation = held.and_then(|h| h.metadata.generation).unwrap_or(0);
        let changed = held.is_none_or(|h| h.spec != object.spec);
        let mut written = object.clone();
        written.status = held.and_then(|h| h.status.clone());
        written.metadata.generation = Some(generation + i64::from(changed));
        written.metadata.uid = Some(uid);
        if !stalled {
            Self::reconcile(&mut written);
        }
        state.objects.insert(name, written);
        Ok(())
    }

    async fn delete_compute(&self, name: &str) -> Result<(), ApiError> {
        self.state().objects.remove(name);
        Ok(())
    }

    async fn apply_config(&self, name: &str, _: &Data, data: Data) -> Result<(), ApiError> {
        self.state().configs.insert(name.to_owned(), data);
        Ok(())
    }

    async fn apply_secret(&self, name: &str, _: &Data, data: Data) -> Result<(), ApiError> {
        self.state().secrets.insert(name.to_owned(), data);
        Ok(())
    }

    async fn delete_config(&self, name: &str) -> Result<(), ApiError> {
        self.state().configs.remove(name);
        Ok(())
    }

    async fn delete_secret(&self, name: &str) -> Result<(), ApiError> {
        if self.state().keep_secrets {
            return Err(ApiError::Status {
                code: 503,
                message: "secret delete".to_owned(),
            });
        }
        self.state().secrets.remove(name);
        Ok(())
    }
}

/// Every member answers with the identity its object's name stands for.
struct Probe(Fake);

impl ReadyProbe for Probe {
    async fn probe(&self, admin: &str, _: MemberId) -> Option<Identity> {
        let name = admin.split('.').next()?;
        let state = self.0.state();
        let member = Uuid::parse_str(&state.objects.get(name)?.spec.member_id).ok()?;
        Some(Identity {
            member: Some(MemberId(member)),
        })
    }
}

fn object_name(r: &BackendRef) -> Option<String> {
    let id = Uuid::parse_str(r.get("member")?.as_str()?).ok()?;
    Some(krishiv_platform_compute_kubernetes::names::object(
        &MemberId(id),
    ))
}

struct Seen(Fake);

impl Inspect for Seen {
    async fn trust(&self, r: &BackendRef) -> Option<TrustMaterial> {
        let name = object_name(r)?;
        let state = self.0.state();
        let material = state.secrets.get(&format!("{name}-trust"))?;
        let token = state.secrets.get(&format!("{name}-tok"))?;
        Some(TrustMaterial {
            verification_keys: material.get("verification-keys.json")?.clone(),
            certificate_pem: material.get("cert.pem")?.clone(),
            private_key_pem: material.get("key.pem")?.clone(),
            client_ca_pem: material.get("client-ca.pem")?.clone(),
            member_token: MemberToken::new(token.get("token")?.clone()),
        })
    }

    async fn process(&self, r: &BackendRef) -> Option<String> {
        let name = object_name(r)?;
        let state = self.0.state();
        let status = state.objects.get(&name)?.status.as_ref()?;
        (status.phase.as_deref() == Some("Running")).then_some(name)
    }
}

struct Kill(Fake);

impl Crash for Kill {
    async fn crash(&self, r: &BackendRef) {
        if let Some(name) = object_name(r) {
            self.0.crash(&name);
        }
    }
}

struct Yield;

impl Pause for Yield {
    async fn pause(&self) {
        tokio::task::yield_now().await;
    }

    fn start_refused(&self, step: &'static str, error: &BackendError) {
        eprintln!("{step}: refused, tried again: {error}");
    }
}

const INSTALL: InstallId = InstallId(Uuid::from_u128(7));

fn config() -> KubernetesConfig {
    KubernetesConfig {
        namespace: "krishiv-computes".to_owned(),
        ephemeral_storage_bytes: BTreeMap::from([("small".to_owned(), 20 << 30)]),
        default_ephemeral_storage_bytes: 10 << 30,
        drain_grace_seconds: 300,
        queue_name: None,
    }
}

fn backend(fake: &Fake) -> KubernetesBackend<Fake, Probe> {
    KubernetesBackend::new(config(), INSTALL, fake.clone(), Probe(fake.clone()))
}

fn trust(n: u8) -> TrustMaterial {
    TrustMaterial {
        verification_keys: format!(r#"{{"keys":[{n}]}}"#),
        certificate_pem: format!("CERT{n}"),
        private_key_pem: format!("KEY{n}"),
        client_ca_pem: format!("CA{n}"),
        member_token: MemberToken::new(format!("token{n}")),
    }
}

fn spec(n: u128) -> MemberSpec {
    MemberSpec {
        member_id: MemberId(Uuid::from_u128(n)),
        org_id: Uuid::from_u128(1),
        workspace_id: Uuid::from_u128(2),
        compute_id: Uuid::from_u128(3),
        owner_id: Uuid::from_u128(9),
        size: MemberSize {
            name: "small".to_owned(),
            cpu_millis: 2000,
            memory_bytes: 8 << 30,
        },
        engine_version: "0.3.0".to_owned(),
        engine: EngineArtifact::Image("registry.example/krishiv:0.3.0@sha256:00".to_owned()),
        spark_version: "4.2".to_owned(),
        engine_config: vec![(
            "krishiv.auth.clientCa".to_owned(),
            "file:<client-ca>".to_owned(),
        )],
        environment_ref: None,
        resource_groups: None,
        trust: trust(1),
        run_as: None,
    }
}

#[tokio::test(start_paused = true)]
async fn the_backend_passes_the_lifecycle_conformance_suite() {
    let fake = Fake::default();
    let done = lifecycle(
        &backend(&fake),
        &INSTALL,
        &spec(10),
        &trust(2),
        Duration::from_secs(5),
        &Yield,
        10,
        &Seen(fake.clone()),
    )
    .await;
    assert_eq!(done.map(drop), Ok(()));
    let state = fake.state();
    assert!(state.objects.is_empty() && state.configs.is_empty() && state.secrets.is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_backend_passes_the_survival_conformance_suite() {
    let fake = Fake::default();
    let done = survival(
        backend(&fake),
        || backend(&fake),
        &INSTALL,
        &spec(10),
        &spec(11),
        Duration::from_secs(5),
        &Yield,
        10,
        &Kill(fake.clone()),
    )
    .await;
    assert_eq!(done, Ok(()));
}

#[tokio::test(start_paused = true)]
async fn a_stop_writes_its_grace_and_is_unavailable_until_the_member_ended()
-> Result<(), BackendError> {
    let fake = Fake::default();
    let b = backend(&fake);
    let r = b.create(&spec(10)).await?;
    b.signal_stop(&r).await?;
    let kept = fake.state().objects.values().next().cloned();
    // A graceful stop keeps the grace the object was made with.
    assert_eq!(kept.map(|o| o.spec.drain_grace_seconds), Some(300));
    let r = b.create(&spec(11)).await?;
    fake.state()
        .objects
        .retain(|_, o| o.spec.member_id == spec(11).member_id.0.to_string());
    fake.state().stalled = true;
    let answer = b.stop(&r, Duration::from_secs(45)).await;
    assert!(
        matches!(answer, Err(BackendError::Unavailable { .. })),
        "{answer:?}"
    );
    let written = fake.state().objects.values().next().cloned();
    let written = written.map(|o| (o.spec.suspend, o.spec.drain_grace_seconds));
    assert_eq!(written, Some((true, 45)));
    // The status is of the spec before the stop: the member is still starting, not yet ended.
    let seen = b.observe(&r).await.map(|o| o.state);
    assert_eq!(seen, Ok(ObservedState::Starting));
    let started = b.start(&r).await;
    assert!(
        matches!(started, Err(BackendError::Invalid { .. })),
        "{started:?}"
    );
    Ok(())
}

#[tokio::test]
async fn an_object_the_api_refuses_leaves_no_secret_behind() {
    let fake = Fake::default();
    let b = backend(&fake);
    fake.state().refuse = Some(422);
    let made = b.create(&spec(10)).await;
    assert!(
        matches!(made, Err(BackendError::Invalid { .. })),
        "{made:?}"
    );
    assert!(fake.state().secrets.is_empty() && fake.state().configs.is_empty());
    // A passing error keeps what was written, for the retry.
    fake.state().refuse = Some(503);
    let made = b.create(&spec(10)).await;
    assert!(made.is_err_and(|e| e.is_retryable()));
    assert_eq!(fake.state().secrets.len(), 3);
}

#[tokio::test]
async fn a_refusal_is_reported_even_when_the_cleanup_fails() {
    let fake = Fake::default();
    let b = backend(&fake);
    fake.state().refuse = Some(422);
    fake.state().keep_secrets = true;
    let made = b.create(&spec(10)).await;
    assert!(
        matches!(made, Err(BackendError::Invalid { .. })),
        "{made:?}"
    );
}

/// Every spec of the platform carries a resource-group document; this backend does not give it to the member yet,
/// so it still makes the member (and logs that the limits are not in force) instead of refusing every start.
#[tokio::test]
async fn a_spec_with_resource_groups_still_makes_the_member() -> Result<(), BackendError> {
    let fake = Fake::default();
    let b = backend(&fake);
    let grouped = MemberSpec {
        resource_groups: Some("{}".to_owned()),
        ..spec(10)
    };
    b.validate(&grouped).await?;
    b.create(&grouped).await?;
    assert_eq!(fake.state().objects.len(), 1);
    // The document rides in the settings ConfigMap beside `engine.conf`; a spec without one has no such key.
    let configs = fake.state().configs.values().cloned().collect::<Vec<_>>();
    assert_eq!(configs.len(), 1);
    assert_eq!(
        configs[0].get("resource-groups.json").map(String::as_str),
        Some("{}")
    );
    assert!(configs[0].contains_key("engine.conf"));
    let plain = Fake::default();
    backend(&plain).create(&spec(10)).await?;
    let configs = plain.state().configs.values().cloned().collect::<Vec<_>>();
    assert!(!configs[0].contains_key("resource-groups.json"));
    Ok(())
}

#[tokio::test]
async fn a_stop_does_not_bring_back_an_object_deleted_under_it() -> Result<(), BackendError> {
    let fake = Fake::default();
    let b = backend(&fake);
    let r = b.create(&spec(10)).await?;
    fake.state().vanish = true;
    assert!(b.signal_stop(&r).await.is_err());
    assert!(fake.state().objects.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_setting_key_the_operator_would_skip_as_a_comment_is_invalid() {
    let fake = Fake::default();
    let mut bad = spec(10);
    bad.engine_config
        .push(("#krishiv.memory.limit".to_owned(), "1g".to_owned()));
    let answer = backend(&fake).validate(&bad).await;
    assert!(
        matches!(answer, Err(BackendError::Invalid { .. })),
        "{answer:?}"
    );
}

#[tokio::test]
async fn another_installs_object_of_the_same_name_is_not_touched() -> Result<(), BackendError> {
    let fake = Fake::default();
    let theirs = KubernetesBackend::new(
        config(),
        InstallId(Uuid::from_u128(8)),
        fake.clone(),
        Probe(fake.clone()),
    );
    let r = theirs.create(&spec(10)).await?;
    let ours = backend(&fake);
    for answer in [
        ours.create(&spec(10)).await.map(drop),
        ours.delete(&r).await,
        ours.observe(&r).await.map(drop),
    ] {
        assert!(
            matches!(answer, Err(BackendError::ForeignRef { .. })),
            "{answer:?}"
        );
    }
    assert_eq!(ours.delete_member(&spec(10).member_id).await, Ok(()));
    assert_eq!(ours.list(&INSTALL).await.map(|l| l.len()), Ok(0));
    assert_eq!(fake.state().objects.len(), 1);
    assert_eq!(fake.state().secrets.len(), 3);
    Ok(())
}

#[tokio::test]
async fn a_spec_this_backend_cannot_run_is_invalid() {
    let b = backend(&Fake::default());
    let base = spec(10);
    for bad in [
        MemberSpec {
            run_as: Some(1000),
            ..base.clone()
        },
        MemberSpec {
            environment_ref: Some("env".to_owned()),
            ..base.clone()
        },
        MemberSpec {
            engine: EngineArtifact::Binary("/bin/krishiv".into()),
            ..base.clone()
        },
        MemberSpec {
            engine: EngineArtifact::Image("registry.example/krishiv:latest".to_owned()),
            ..base.clone()
        },
        MemberSpec {
            engine_config: vec![("krishiv.auth.tokens.a.hash".to_owned(), "x".to_owned())],
            ..base.clone()
        },
        MemberSpec {
            engine_config: vec![("krishiv.a".to_owned(), "x\nkrishiv.b=y".to_owned())],
            ..base.clone()
        },
    ] {
        let answer = b.validate(&bad).await;
        assert!(
            matches!(answer, Err(BackendError::Invalid { .. })),
            "{answer:?}"
        );
    }
    assert_eq!(b.validate(&base).await, Ok(()));
}

#[tokio::test(start_paused = true)]
async fn an_object_is_labelled_with_org_workspace_and_owner() -> Result<(), BackendError> {
    let fake = Fake::default();
    backend(&fake).create(&spec(10)).await?;
    let labels = fake
        .state()
        .objects
        .values()
        .next()
        .and_then(|o| o.metadata.labels.clone())
        .unwrap_or_default();
    for (key, id) in [("org", 1), ("workspace", 2), ("owner", 9)] {
        assert_eq!(
            labels.get(&format!("krishiv.ai/{key}")),
            Some(&Uuid::from_u128(id).to_string())
        );
    }
    Ok(())
}
