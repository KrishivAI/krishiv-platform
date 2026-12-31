// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The backend against an in-memory cluster that acts as the operator does: the conformance suite, then the
//! rules the suite does not see.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use k8s_openapi::jiff::Timestamp;
use krishiv_platform_compute_backend::{
    AnyBackend, BackendError, BackendRef, ComputeBackend, EngineArtifact, InstallId, MemberId,
    MemberSize, MemberSpec, MemberToken, ObservedState, TrustMaterial,
};
use krishiv_platform_compute_conformance::{Crash, Inspect, Pause, lifecycle, survival};
use krishiv_platform_compute_kubernetes::backend::{
    Identity, KubernetesBackend, KubernetesConfig, ReadyProbe,
};
use krishiv_platform_compute_kubernetes::cluster::{ApiError, Cluster};
use krishiv_platform_compute_kubernetes::engine_cluster::{Coordinator, KrishivCluster, ServerEnd};
use krishiv_platform_compute_kubernetes::placement::{NamespacePrefix, Placement};
use uuid::Uuid;

type Data = BTreeMap<String, String>;

#[derive(Default)]
struct State {
    objects: BTreeMap<String, KrishivCluster>,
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
    /// The namespaces and their labels.
    namespaces: BTreeMap<String, Data>,
    /// Where each ConfigMap and Secret was written.
    written: BTreeMap<String, String>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<State>>);

impl Fake {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One operator pass over `object`.
    fn reconcile(object: &mut KrishivCluster) {
        let now = || Time(Timestamp::now());
        let mut status = object.status.clone().unwrap_or_default();
        status.observed_generation = object.metadata.generation;
        if object.spec.suspend {
            if let Some(server) = status.coordinators.pop() {
                status.last_end = Some(end(server, 0));
            }
        } else if status.coordinators.is_empty() {
            status.coordinators.push(server(0));
        }
        let suspended = object.spec.suspend;
        status.conditions = vec![Condition {
            type_: "Ready".to_owned(),
            status: if suspended { "False" } else { "True" }.to_owned(),
            reason: if suspended { "Suspended" } else { "Serving" }.to_owned(),
            message: String::new(),
            last_transition_time: now(),
            observed_generation: object.metadata.generation,
        }];
        object.status = Some(status);
    }

    /// The server is killed, and the operator starts it again.
    fn crash(&self, name: &str) {
        if let Some(status) = self
            .state()
            .objects
            .get_mut(name)
            .and_then(|o| o.status.as_mut())
            && let Some(killed) = status.coordinators.pop()
        {
            status.last_end = Some(end(killed, 137));
            status.coordinators.push(server(1));
        }
    }
}

/// Run `n` of a server, answering.
fn server(n: u8) -> Coordinator {
    Coordinator {
        process: Some(format!("u/{n}")),
        ready: true,
        ready_at: Some(Time(Timestamp::now())),
    }
}

fn end(server: Coordinator, code: i32) -> ServerEnd {
    ServerEnd {
        process: server.process.unwrap_or_default(),
        ready_at: server.ready_at,
        finished_at: Some(Time(Timestamp::now())),
        exit_code: Some(code),
        reason: None,
    }
}

fn label(object: &KrishivCluster, key: &str) -> Option<String> {
    object.metadata.labels.as_ref()?.get(key).cloned()
}

fn is_in(object: &KrishivCluster, namespace: &str) -> bool {
    object.metadata.namespace.as_deref() == Some(namespace)
}

impl Cluster for Fake {
    async fn namespace_labels(&self, namespace: &str) -> Result<Option<Data>, ApiError> {
        Ok(self.state().namespaces.get(namespace).cloned())
    }

    async fn namespaces(&self, install: &str) -> Result<Vec<String>, ApiError> {
        let state = self.state();
        let ours = |l: &Data| l.get("krishiv.ai/install").is_some_and(|v| v == install);
        let found = state.namespaces.iter().filter(|(_, labels)| ours(labels));
        Ok(found.map(|(name, _)| name.clone()).collect())
    }

    async fn compute(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<Option<KrishivCluster>, ApiError> {
        let mut state = self.state();
        // `platformd` has rights only in the organizations' namespaces: elsewhere the answer is 403, not 404.
        if !state.namespaces.is_empty() && !state.namespaces.contains_key(namespace) {
            return Err(ApiError::Status {
                code: 403,
                message: format!("{name} is forbidden in the namespace {namespace}"),
            });
        }
        let found = state.objects.get(name).filter(|o| is_in(o, namespace));
        let found = found.cloned();
        if std::mem::take(&mut state.vanish) {
            state.objects.remove(name);
        }
        Ok(found)
    }

    async fn computes(
        &self,
        namespace: &str,
        install: &str,
    ) -> Result<Vec<KrishivCluster>, ApiError> {
        Ok(self
            .state()
            .objects
            .values()
            .filter(|o| is_in(o, namespace))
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

    async fn apply_compute(&self, object: &KrishivCluster) -> Result<(), ApiError> {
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

    async fn delete_compute(&self, namespace: &str, name: &str) -> Result<(), ApiError> {
        let mut state = self.state();
        state
            .objects
            .retain(|n, o| n != name || !is_in(o, namespace));
        Ok(())
    }

    async fn apply_config(
        &self,
        namespace: &str,
        name: &str,
        _: &Data,
        data: Data,
    ) -> Result<(), ApiError> {
        let mut state = self.state();
        state.written.insert(name.to_owned(), namespace.to_owned());
        state.configs.insert(name.to_owned(), data);
        Ok(())
    }

    async fn apply_secret(
        &self,
        namespace: &str,
        name: &str,
        _: &Data,
        data: Data,
    ) -> Result<(), ApiError> {
        let mut state = self.state();
        state.written.insert(name.to_owned(), namespace.to_owned());
        state.secrets.insert(name.to_owned(), data);
        Ok(())
    }

    async fn delete_config(&self, namespace: &str, name: &str) -> Result<(), ApiError> {
        let mut state = self.state();
        if state.written.get(name).is_some_and(|n| n == namespace) {
            state.configs.remove(name);
        }
        Ok(())
    }

    async fn delete_secret(&self, namespace: &str, name: &str) -> Result<(), ApiError> {
        if self.state().keep_secrets {
            return Err(ApiError::Status {
                code: 503,
                message: "secret delete".to_owned(),
            });
        }
        let mut state = self.state();
        if state.written.get(name).is_some_and(|n| n == namespace) {
            state.secrets.remove(name);
        }
        Ok(())
    }
}

/// Every member answers with the identity its object's name stands for.
struct Probe(Fake);

impl ReadyProbe for Probe {
    async fn probe(&self, admin: &str, _: MemberId) -> Option<Identity> {
        let name = admin.split('.').next()?;
        let state = self.0.state();
        let member =
            Uuid::parse_str(&label(state.objects.get(name)?, "krishiv.ai/member")?).ok()?;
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
        let server = status.coordinators.first().filter(|c| c.ready)?;
        Some(format!("{name}/{}", server.process.as_ref()?))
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
        placement: Placement::Shared {
            namespace: "krishiv-computes".to_owned(),
        },
        runtime_class: None,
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
        .retain(|_, o| label(o, "krishiv.ai/member") == Some(spec(11).member_id.0.to_string()));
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

#[tokio::test(start_paused = true)]
async fn a_member_the_operator_refused_is_suspended_by_a_stop() -> Result<(), BackendError> {
    for graceful in [true, false] {
        let fake = Fake::default();
        let b = backend(&fake);
        let r = b.create(&spec(10)).await?;
        let name = object_name(&r).unwrap_or_default();
        // No Pod, and a refusal of the current spec: a later operator setting could let the member start.
        let refused = fake
            .state()
            .objects
            .get_mut(&name)
            .and_then(|o| o.status.as_mut())
            .map(|status| {
                status.coordinators.clear();
                for ready in &mut status.conditions {
                    ready.status = "False".to_owned();
                    ready.reason = "ImageNotAllowed".to_owned();
                }
                status.conditions.len()
            });
        assert!(refused > Some(0), "no condition to refuse: {refused:?}");
        if graceful {
            b.signal_stop(&r).await?;
        } else {
            b.stop(&r, Duration::from_secs(5)).await?;
        }
        assert!(fake.state().objects[&name].spec.suspend, "{graceful}");
    }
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
    assert_eq!(fake.state().secrets.len(), 2);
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

#[tokio::test]
async fn a_resource_group_document_is_given_to_the_member() -> Result<(), BackendError> {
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
    let groups_file =
        "krishiv.workload.resourceGroups.file=/etc/krishiv/settings/resource-groups.json";
    let names_it = |data: &Data| {
        data.get("engine.conf")
            .is_some_and(|c| c.lines().any(|l| l == groups_file))
    };
    assert!(names_it(&configs[0]));
    let plain = Fake::default();
    backend(&plain).create(&spec(10)).await?;
    let configs = plain.state().configs.values().cloned().collect::<Vec<_>>();
    assert!(!configs[0].contains_key("resource-groups.json") && !names_it(&configs[0]));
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
    assert_eq!(fake.state().secrets.len(), 2);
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
            engine: EngineArtifact::Image("registry.example/krishiv@sha256:00".to_owned()),
            ..base.clone()
        },
        MemberSpec {
            engine_config: vec![("krishiv.server.tls.minVersion".to_owned(), "1.3".to_owned())],
            ..base.clone()
        },
        MemberSpec {
            engine_config: vec![("krishiv.server.shutdownTimeout".to_owned(), "1s".to_owned())],
            ..base.clone()
        },
        MemberSpec {
            engine_config: vec![("krishiv.a".to_owned(), "x\nkrishiv.b=y".to_owned())],
            ..base.clone()
        },
        MemberSpec {
            engine_config: vec![
                ("krishiv.a".to_owned(), "x".to_owned()),
                ("krishiv.b".to_owned(), "y".to_owned()),
                ("krishiv.a".to_owned(), "z".to_owned()),
            ],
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

#[tokio::test]
async fn an_object_names_the_members_files_image_and_queue() -> Result<(), BackendError> {
    let fake = Fake::default();
    let queued = KubernetesConfig {
        queue_name: Some("team".to_owned()),
        ..config()
    };
    let b = KubernetesBackend::new(queued, INSTALL, fake.clone(), Probe(fake.clone()));
    let mut asked = spec(10);
    asked.engine_config.extend([
        (
            "krishiv.platform.accessCheck.tokenFile".to_owned(),
            "<member-token>".to_owned(),
        ),
        (
            "krishiv.server.tls.certFile".to_owned(),
            "/host/cert.pem".to_owned(),
        ),
    ]);
    b.create(&asked).await?;
    let state = fake.state();
    let Some((name, object)) = state.objects.first_key_value() else {
        return Err(BackendError::NotFound(asked.member_id));
    };
    let made = &object.spec;
    assert_eq!(made.version, "0.3.0");
    assert_eq!(
        made.image.as_deref(),
        Some("registry.example/krishiv:0.3.0@sha256:00")
    );
    // Every name the object gives is one that was written.
    let secrets = [&made.trust_secret, &made.member_token_secret];
    assert!(
        secrets
            .into_iter()
            .all(|n| n.as_ref().is_some_and(|n| state.secrets.contains_key(n)))
    );
    assert_eq!(made.settings_config_map, Some(format!("{name}-cfg")));
    assert_eq!(
        label(object, "kueue.x-k8s.io/queue-name").as_deref(),
        Some("team")
    );
    // The stand-ins are paths in the container, and the host's own paths are not written.
    let conf = &state.configs[&format!("{name}-cfg")]["engine.conf"];
    for line in [
        "krishiv.auth.clientCa=file:/run/krishiv/trust/client-ca.pem",
        "krishiv.platform.accessCheck.tokenFile=/run/krishiv/member-token/token",
    ] {
        assert!(conf.lines().any(|l| l == line), "{conf}");
    }
    assert!(!conf.contains("/host/"), "{conf}");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_member_whose_server_runs_again_has_ended_and_is_still_stopped()
-> Result<(), BackendError> {
    let fake = Fake::default();
    let b = backend(&fake);
    let r = b.create(&spec(10)).await?;
    let name = object_name(&r).unwrap_or_default();
    fake.crash(&name);
    assert_eq!(
        b.observe(&r).await?.state,
        ObservedState::Exited { code: Some(137) }
    );
    assert!(b.start(&r).await.is_err());
    b.stop(&r, Duration::from_secs(5)).await?;
    let state = fake.state();
    let object = &state.objects[&name];
    assert!(object.spec.suspend);
    assert!(
        object
            .status
            .as_ref()
            .is_some_and(|s| s.coordinators.is_empty())
    );
    Ok(())
}

const ORG_A: Uuid = Uuid::from_u128(1);
const ORG_B: Uuid = Uuid::from_u128(1 << 127 | 1);

/// A placement by organization.
fn apart() -> Result<Placement, String> {
    let prefix = NamespacePrefix::parse("krishiv-org-").map_err(|e| e.to_string())?;
    Ok(Placement::PerOrganization { prefix })
}

/// A backend by organization over `fake`, where each of `orgs` has its namespace.
fn apart_backend(fake: &Fake, orgs: &[Uuid]) -> Result<KubernetesBackend<Fake, Probe>, String> {
    let placement = apart()?;
    for org in orgs {
        let labels = [("install", INSTALL.0), ("org", *org)]
            .map(|(k, id)| (format!("krishiv.ai/{k}"), id.to_string()));
        let name = placement.namespace(*org);
        fake.state().namespaces.insert(name, labels.into());
    }
    let config = KubernetesConfig {
        placement,
        runtime_class: Some("sandboxed".to_owned()),
        ..config()
    };
    Ok(KubernetesBackend::new(
        config,
        INSTALL,
        fake.clone(),
        Probe(fake.clone()),
    ))
}

fn of(org: Uuid, n: u128) -> MemberSpec {
    MemberSpec {
        org_id: org,
        ..spec(n)
    }
}

#[tokio::test(start_paused = true)]
async fn the_backend_passes_the_conformance_suites_with_a_namespace_per_organization()
-> Result<(), String> {
    let fake = Fake::default();
    let done = lifecycle(
        &AnyBackend::new(apart_backend(&fake, &[ORG_A, ORG_B])?),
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
    assert!(fake.state().objects.is_empty() && fake.state().secrets.is_empty());
    let (first, second) = (apart_backend(&fake, &[])?, apart_backend(&fake, &[])?);
    let done = survival(
        first,
        || second,
        &INSTALL,
        &spec(10),
        &of(ORG_B, 11),
        Duration::from_secs(5),
        &Yield,
        10,
        &Kill(fake.clone()),
    )
    .await;
    assert_eq!(done, Ok(()));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn two_organizations_share_no_namespace_no_node_and_no_secret() -> Result<(), String> {
    let fake = Fake::default();
    let b = apart_backend(&fake, &[ORG_A, ORG_B])?;
    let mut refs = Vec::new();
    for n in 0..20 {
        let org = if n % 3 == 0 { ORG_A } else { ORG_B };
        let r = b.create(&of(org, 100 + n)).await;
        refs.push((org, r.map_err(|e| e.to_string())?));
    }
    let placement = apart()?;
    {
        let state = fake.state();
        assert_eq!(state.objects.len(), 20);
        for (name, object) in &state.objects {
            let org = label(object, "krishiv.ai/org").ok_or("no organization")?;
            let home = placement.namespace(Uuid::parse_str(&org).map_err(|e| e.to_string())?);
            assert_eq!(object.metadata.namespace.as_ref(), Some(&home));
            for file in ["cfg", "trust", "tok"] {
                assert_eq!(state.written.get(&format!("{name}-{file}")), Some(&home));
            }
            let pod = &object.spec.pod;
            assert_eq!(
                pod.node_selector,
                Data::from([(
                    "krishiv.node-restriction.kubernetes.io/org".to_owned(),
                    org.clone()
                )])
            );
            assert_eq!(pod.tolerations.len(), 1);
            assert_eq!(pod.tolerations[0].value.as_ref(), Some(&org));
            assert_eq!(pod.runtime_class_name.as_deref(), Some("sandboxed"));
        }
    }
    // A reference alone finds the member again, at an address in its organization's namespace.
    let restarted = apart_backend(&fake, &[])?;
    for (org, r) in &refs {
        let seen = restarted.observe(r).await.map_err(|e| e.to_string())?;
        assert_eq!(seen.state, ObservedState::Running);
        let service = format!(".{}.svc:15002", placement.namespace(*org));
        assert!(seen.address.is_some_and(|a| a.ends_with(&service)));
    }
    let listed = restarted.list(&INSTALL).await.map_err(|e| e.to_string())?;
    assert_eq!(listed.len(), 20);
    assert!(listed.iter().all(|(_, r)| refs.iter().any(|(_, k)| k == r)));
    // Without a reference too.
    let member = of(ORG_B, 101).member_id;
    let gone = restarted.delete_member(&member).await;
    assert_eq!(gone, Ok(()));
    assert_eq!(fake.state().objects.len(), 19);
    assert_eq!(fake.state().secrets.len(), 38);
    Ok(())
}

#[tokio::test]
async fn a_namespace_that_is_not_the_organizations_own_gets_no_member() -> Result<(), String> {
    let fake = Fake::default();
    let b = apart_backend(&fake, &[ORG_A])?;
    // Not made yet; made for another organization; made for another install.
    let labels = |install: Uuid, org: Uuid| {
        Data::from([
            ("krishiv.ai/install".to_owned(), install.to_string()),
            ("krishiv.ai/org".to_owned(), org.to_string()),
        ])
    };
    let home = apart()?.namespace(ORG_B);
    for wrong in [
        None,
        Some(Data::new()),
        Some(labels(INSTALL.0, ORG_A)),
        Some(labels(Uuid::from_u128(8), ORG_B)),
    ] {
        if let Some(labels) = wrong {
            fake.state().namespaces.insert(home.clone(), labels);
        }
        let made = b.create(&of(ORG_B, 10)).await;
        let says = format!("namespace {home} does not ");
        assert!(
            matches!(&made, Err(BackendError::Unavailable { reason }) if reason.contains(&says)),
            "{made:?}"
        );
        assert!(fake.state().objects.is_empty() && fake.state().secrets.is_empty());
    }
    fake.state()
        .namespaces
        .insert(home, labels(INSTALL.0, ORG_B));
    assert!(b.create(&of(ORG_B, 10)).await.is_ok());
    Ok(())
}

#[tokio::test]
async fn a_reference_without_a_namespace_is_one_of_the_shared_namespace() -> Result<(), String> {
    let fake = Fake::default();
    let b = backend(&fake);
    b.create(&spec(10)).await.map_err(|e| e.to_string())?;
    let mut old = serde_json::Map::new();
    old.insert("backend".into(), "kubernetes".into());
    old.insert("member".into(), spec(10).member_id.0.to_string().into());
    let old = BackendRef::from_object(old);
    let seen = b.observe(&old).await.map_err(|e| e.to_string())?;
    assert_eq!(seen.state, ObservedState::Running);
    let apart = apart_backend(&fake, &[ORG_A])?;
    let seen = apart.observe(&old).await;
    assert!(
        matches!(seen, Err(BackendError::ForeignRef { .. })),
        "{seen:?}"
    );
    Ok(())
}
