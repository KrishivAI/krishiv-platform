// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The backend against an in-memory cluster that acts as the operator does: the conformance suite, then the
//! rules the suite does not see.

mod fake;
mod organizations;

use std::collections::BTreeMap;
use std::time::Duration;

use fake::{Data, Fake, Kill, Probe, Seen, Yield, key, label, object_key};
use krishiv_platform_compute_backend::{
    BackendError, ComputeBackend, EngineArtifact, InstallId, MemberId, MemberSize, MemberSpec,
    MemberToken, ObservedState, TrustMaterial,
};
use krishiv_platform_compute_conformance::{lifecycle, survival};
use krishiv_platform_compute_kubernetes::backend::{KubernetesBackend, KubernetesConfig};
use krishiv_platform_compute_kubernetes::placement::Placement;
use uuid::Uuid;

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
        let at = object_key(&r).unwrap_or_default();
        // No Pod, and a refusal of the current spec: a later operator setting could let the member start.
        let refused = fake
            .state()
            .objects
            .get_mut(&at)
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
        assert!(fake.state().objects[&at].spec.suspend, "{graceful}");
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

/// What the ConfigMaps hold.
fn config_data(fake: &Fake) -> Vec<Data> {
    let state = fake.state();
    state.configs.values().map(|c| c.data.clone()).collect()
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
    let configs = config_data(&fake);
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
    let configs = config_data(&plain);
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
    let Some(((home, name), object)) = state.objects.first_key_value() else {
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
    assert!(secrets.into_iter().all(|n| {
        n.as_ref()
            .is_some_and(|n| state.secrets.contains_key(&key(home, n)))
    }));
    assert_eq!(made.settings_config_map, Some(format!("{name}-cfg")));
    assert_eq!(
        label(object, "kueue.x-k8s.io/queue-name").as_deref(),
        Some("team")
    );
    // The stand-ins are paths in the container, and the host's own paths are not written.
    let conf = &state.configs[&key(home, &format!("{name}-cfg"))].data["engine.conf"];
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
    let at = object_key(&r).unwrap_or_default();
    fake.crash(&at);
    assert_eq!(
        b.observe(&r).await?.state,
        ObservedState::Exited { code: Some(137) }
    );
    assert!(b.start(&r).await.is_err());
    b.stop(&r, Duration::from_secs(5)).await?;
    let state = fake.state();
    let object = &state.objects[&at];
    assert!(object.spec.suspend);
    assert!(
        object
            .status
            .as_ref()
            .is_some_and(|s| s.coordinators.is_empty())
    );
    Ok(())
}
