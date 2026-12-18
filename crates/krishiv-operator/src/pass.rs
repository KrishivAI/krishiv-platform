// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One pass of one object over a [`Cluster`]: the reads [`crate::reconcile`] needs, then its writes in the order
//! its rules require. The Pod is created only after the status that sets `PodCreated` was written, and only in
//! the pass that wrote it; a status write that fails ends the pass before any create.

use std::collections::HashSet;
use std::time::Duration;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use krishiv_platform_compute_kubernetes::crd::{KrishivCompute, Phase, condition};
use kube::api::DynamicObject;

use crate::admit::{self, Decision};
use crate::cluster::{ApiError, Cluster};
use crate::config::OperatorConfig;
use crate::pod;
use crate::reconcile::{self, Action, CreateOutcome, PodFacts, PodView, Step};
use crate::settings::Settings;

/// How often the answer of a create is written again after another write moved the object.
const OUTCOME_WRITES: u32 = 3;
/// The waits before a Pod create answered `429` is sent again. A 429 says the API server did not take the request,
/// so no Pod was made and sending it again cannot make a second one.
const BUSY_WAITS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// When the object wants its next pass, with no event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// At the next event or resync.
    Later,
    /// After a short wait.
    Soon,
}

/// Why a pass ended early. The loop logs it and passes the object again.
#[derive(Debug, thiserror::Error)]
pub enum PassError {
    /// The object does not decode as a `KrishivCompute`. It is reported alone: the other objects go on.
    #[error("not a KrishivCompute: {0}")]
    Decode(#[from] serde_json::Error),
    /// An API call failed.
    #[error(transparent)]
    Api(#[from] ApiError),
}

/// Runs one pass of `object` at `now`. `looked` holds the uids whose settings ConfigMap was already missing once.
///
/// # Errors
/// [`PassError`]; the object's state is left for the next pass to read.
pub async fn run<C: Cluster>(
    cluster: &C,
    object: &DynamicObject,
    config: &OperatorConfig,
    looked: &mut HashSet<String>,
    now: &Time,
) -> Result<Next, PassError> {
    let obj = decode(object)?;
    if admit::decide(&obj, config) == Decision::NotMine {
        return Ok(Next::Later);
    }
    let Some(name) = obj.metadata.name.clone() else {
        return Ok(Next::Later);
    };
    let uid = obj.metadata.uid.clone().unwrap_or_default();
    let view = view(cluster, &name).await?;
    let settings = if starts(&obj) {
        match cluster.settings(&obj.spec.engine_config_ref).await? {
            Settings::Missing { .. } => Settings::Missing {
                again: looked.contains(&uid),
            },
            other => other,
        }
    } else {
        // Not read: `next` looks at the settings only on a pass that may create the Pod.
        Settings::Unreadable("not read".to_owned())
    };
    let Step { status, action } = reconcile::next(&obj, &view, &settings, config, now);
    if action != Action::LookAgain {
        looked.remove(&uid);
    }
    if let Action::MarkPodCreated { conf } = &action {
        // `next` built the same Pod from the same input, so this build succeeds.
        let Ok(member) = pod::build(&obj, config, conf) else {
            return Ok(Next::Soon);
        };
        // The Service first: it is harmless without a Pod, and a failure here costs nothing.
        if let Some(outcome) = service(cluster, &obj, &member.service).await?
            && let Some(Step {
                status: Some(status),
                ..
            }) = reconcile::without_service(&obj, &outcome, now)
        {
            cluster.write_status(&obj, &status).await?;
            return Ok(Next::Later);
        }
        let Some(status) = status else {
            return Ok(Next::Soon);
        };
        let written = cluster.write_status(&obj, &status).await?;
        let outcome = create(cluster, &name, &member.pod).await?;
        return finish(cluster, written, &name, &outcome, config, now).await;
    }
    if let Some(status) = &status {
        cluster.write_status(&obj, status).await?;
    }
    match action {
        Action::LookAgain => {
            looked.insert(uid);
            Ok(Next::Soon)
        }
        Action::DeletePod { uid, grace_seconds } => {
            cluster
                .delete_pod(&name, uid.as_deref(), grace_seconds)
                .await?;
            Ok(Next::Later)
        }
        Action::None | Action::MarkPodCreated { .. } => Ok(Next::Later),
    }
}

/// Decodes one listed object.
///
/// # Errors
/// The object does not have the CRD's shape.
pub fn decode(object: &DynamicObject) -> Result<KrishivCompute, serde_json::Error> {
    serde_json::from_value(serde_json::to_value(object)?)
}

/// Whether a pass of `obj` may create its Pod.
fn starts(obj: &KrishivCompute) -> bool {
    let Some(status) = &obj.status else {
        return true;
    };
    let ended = matches!(
        status.phase.as_deref().map(Phase::parse),
        Some(Phase::Exited | Phase::Refused)
    );
    let created = status
        .conditions
        .iter()
        .any(|c| c.type_ == condition::POD_CREATED && c.status == "True");
    !ended && !created
}

async fn view<C: Cluster>(cluster: &C, name: &str) -> Result<PodView, ApiError> {
    Ok(cluster
        .pod(name)
        .await?
        .map_or(PodView::Absent, |p| PodView::Present(PodFacts::of(&p))))
}

/// Makes the member's Service. `Some` is why it cannot be had, for good; an error is worth another pass.
async fn service<C: Cluster>(
    cluster: &C,
    obj: &KrishivCompute,
    service: &k8s_openapi::api::core::v1::Service,
) -> Result<Option<CreateOutcome>, ApiError> {
    let Err(error) = cluster.create_service(service).await else {
        return Ok(None);
    };
    if error.code() == Some(409) {
        let name = service.metadata.name.as_deref().unwrap_or_default();
        // Gone between the two calls: the next pass creates it.
        let Some(found) = cluster.service(name).await? else {
            return Err(error);
        };
        let ours = found
            .metadata
            .owner_references
            .iter()
            .flatten()
            .any(|o| o.controller == Some(true) && Some(&o.uid) == obj.metadata.uid.as_ref());
        return Ok((!ours).then_some(CreateOutcome::AlreadyExists(PodView::Absent)));
    }
    match refused(&error) {
        Some(outcome) => Ok(Some(outcome)),
        None => Err(error),
    }
}

/// An answer that says the create was refused and would be again.
fn refused(error: &ApiError) -> Option<CreateOutcome> {
    match error {
        // A ResourceQuota's refusal says so.
        ApiError::Status { code: 403, message } if message.contains("exceeded quota") => {
            Some(CreateOutcome::QuotaExceeded(message.clone()))
        }
        ApiError::Status {
            code: 400 | 403 | 422,
            message,
        } => Some(CreateOutcome::Rejected(message.clone())),
        ApiError::Status { .. } | ApiError::Lost(_) | ApiError::Unsent(_) => None,
    }
}

/// Creates the Pod and classes the answer. It is sent again only after a `429` ([`BUSY_WAITS`]).
async fn create<C: Cluster>(
    cluster: &C,
    name: &str,
    pod: &k8s_openapi::api::core::v1::Pod,
) -> Result<CreateOutcome, ApiError> {
    let mut waits = BUSY_WAITS.iter();
    let error = loop {
        let error = match cluster.create_pod(pod).await {
            Ok(created) => return Ok(CreateOutcome::Created(PodFacts::of(&created))),
            Err(e) => e,
        };
        match waits.next() {
            Some(wait) if error.code() == Some(429) => tokio::time::sleep(*wait).await,
            _ => break error,
        }
    };
    if error.code() == Some(409) {
        return Ok(CreateOutcome::AlreadyExists(view(cluster, name).await?));
    }
    Ok(match refused(&error) {
        Some(outcome) => outcome,
        None => CreateOutcome::Unknown(view(cluster, name).await?),
    })
}

/// Writes what the create answered. A conflict (another write moved the object) reads it again.
async fn finish<C: Cluster>(
    cluster: &C,
    mut written: KrishivCompute,
    name: &str,
    outcome: &CreateOutcome,
    config: &OperatorConfig,
    now: &Time,
) -> Result<Next, PassError> {
    for attempt in 1..=OUTCOME_WRITES {
        let Step { status, action } = reconcile::after_create(&written, outcome, config, now);
        if let Some(status) = &status
            && let Err(e) = cluster.write_status(&written, status).await
        {
            if e.code() != Some(409) || attempt == OUTCOME_WRITES {
                return Err(e.into());
            }
            let Some(fresh) = cluster.object(name).await? else {
                return Ok(Next::Later);
            };
            let fresh = decode(&fresh)?;
            if fresh.metadata.uid != written.metadata.uid {
                return Ok(Next::Soon);
            }
            written = fresh;
            continue;
        }
        if let Action::DeletePod { uid, grace_seconds } = action {
            cluster
                .delete_pod(name, uid.as_deref(), grace_seconds)
                .await?;
        }
        break;
    }
    Ok(Next::Later)
}

#[cfg(test)]
mod tests {
    //! The order of calls of a pass, over a cluster that records them.

    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use k8s_openapi::api::core::v1::{Pod, Service};
    use krishiv_platform_compute_kubernetes::crd::{
        INSTALL_LABEL, KrishivComputeSpec, KrishivComputeStatus, Size, TrustRefs, reason,
    };

    use super::*;

    /// What the fake answers, and the calls it saw.
    #[derive(Default)]
    struct Fake {
        calls: RefCell<Vec<&'static str>>,
        status: RefCell<Option<KrishivComputeStatus>>,
        settings_missing: bool,
        /// The number (from 1) of the status writes that answer 409.
        conflict_on: Vec<u32>,
        writes: Cell<u32>,
        create_pod: Option<ApiError>,
        service_of_another: bool,
        /// The Service's create answers 409 and its read finds none.
        service_gone: bool,
        /// What a create of the Service answers.
        create_service: Option<ApiError>,
        /// What the next read of the ConfigMap fails with.
        settings_fail: RefCell<Option<ApiError>>,
        /// How many creates of the Pod answer 429 first.
        busy_creates: Cell<u32>,
    }

    impl Fake {
        fn saw(&self, call: &'static str) {
            self.calls.borrow_mut().push(call);
        }

        fn calls(&self) -> Vec<&'static str> {
            self.calls.borrow().clone()
        }

        /// The written object's phase and reason.
        fn ended(&self) -> (Option<String>, Option<String>) {
            let status = self.status.borrow().clone().unwrap_or_default();
            (status.phase, status.reason)
        }
    }

    impl Cluster for Fake {
        async fn object(&self, _: &str) -> Result<Option<DynamicObject>, ApiError> {
            self.saw("get object");
            let mut obj = object_value();
            obj.status = self.status.borrow().clone();
            Ok(Some(dynamic(&obj)))
        }

        async fn pod(&self, _: &str) -> Result<Option<Pod>, ApiError> {
            self.saw("get pod");
            Ok(None)
        }

        async fn settings(&self, _: &str) -> Result<Settings, ApiError> {
            self.saw("get settings");
            if let Some(e) = self.settings_fail.borrow_mut().take() {
                return Err(e);
            }
            if self.settings_missing {
                return Ok(Settings::Missing { again: false });
            }
            Ok(Settings::Found(BTreeMap::from([(
                crate::settings::ENGINE_CONF_KEY.to_owned(),
                format!(
                    "krishiv.auth.clientCertificates=optional\nkrishiv.auth.clientCa=file:{}\n",
                    krishiv_platform_compute_backend::CLIENT_CA_PATH
                ),
            )])))
        }

        async fn write_status(
            &self,
            object: &KrishivCompute,
            status: &KrishivComputeStatus,
        ) -> Result<KrishivCompute, ApiError> {
            self.saw("write status");
            self.writes.set(self.writes.get() + 1);
            if self.conflict_on.contains(&self.writes.get()) {
                return Err(ApiError::Status {
                    code: 409,
                    message: "conflict".to_owned(),
                });
            }
            *self.status.borrow_mut() = Some(status.clone());
            let mut written = object.clone();
            written.status = Some(status.clone());
            Ok(written)
        }

        async fn create_service(&self, _: &Service) -> Result<(), ApiError> {
            self.saw("create service");
            if let Some(e) = &self.create_service {
                return Err(e.clone());
            }
            if self.service_of_another || self.service_gone {
                return Err(ApiError::Status {
                    code: 409,
                    message: "exists".to_owned(),
                });
            }
            Ok(())
        }

        async fn service(&self, _: &str) -> Result<Option<Service>, ApiError> {
            self.saw("get service");
            Ok((!self.service_gone).then(Service::default))
        }

        async fn create_pod(&self, pod: &Pod) -> Result<Pod, ApiError> {
            self.saw("create pod");
            if self.busy_creates.get() > 0 {
                self.busy_creates.set(self.busy_creates.get() - 1);
                return Err(ApiError::Status {
                    code: 429,
                    message: "too many requests".to_owned(),
                });
            }
            match &self.create_pod {
                Some(e) => Err(e.clone()),
                None => Ok(pod.clone()),
            }
        }

        async fn delete_pod(&self, _: &str, _: Option<&str>, _: u32) -> Result<(), ApiError> {
            self.saw("delete pod");
            Ok(())
        }
    }

    fn config() -> Result<OperatorConfig, String> {
        OperatorConfig::parse(
        "[operator]\ninstall_id = \"inst-1\"\nnamespace = \"krishiv-computes\"\n\
         image_prefixes = [\"registry.example/\"]\noperator_image = \"registry.example/operator:1\"\n\
         collector_image = \"registry.example/collector:1\"\nengine_min_version = \"0.4.0\"\n",
    )
    .map_err(|e| e.to_string())
    }

    fn object_value() -> KrishivCompute {
        let mut obj = KrishivCompute::new(
            "m-abc",
            KrishivComputeSpec {
                member_id: "mem_1".to_owned(),
                image: "registry.example/krishiv:0.4.0@sha256:00".to_owned(),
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
                queue_name: None,
            },
        );
        obj.metadata.namespace = Some("krishiv-computes".to_owned());
        obj.metadata.uid = Some("uid-1".to_owned());
        obj.metadata.labels = Some(BTreeMap::from([
            (INSTALL_LABEL.to_owned(), "inst-1".to_owned()),
            (pod::MEMBER_LABEL.to_owned(), "mem_1".to_owned()),
        ]));
        obj
    }

    #[expect(clippy::panic, reason = "test fixture: the object serializes")]
    fn dynamic(obj: &KrishivCompute) -> DynamicObject {
        serde_json::to_value(obj)
            .and_then(serde_json::from_value)
            .unwrap_or_else(|e| panic!("{e}"))
    }

    async fn pass_of(fake: &Fake, looked: &mut HashSet<String>) -> Result<Next, String> {
        let mut obj = object_value();
        obj.status = fake.status.borrow().clone();
        let now = Time(k8s_openapi::jiff::Timestamp::from_second(1).unwrap_or_default());
        run(fake, &dynamic(&obj), &config()?, looked, &now)
            .await
            .map_err(|e| e.to_string())
    }

    const START: [&str; 5] = [
        "get pod",
        "get settings",
        "create service",
        "write status",
        "create pod",
    ];

    #[tokio::test]
    async fn the_pod_is_created_after_the_status_that_records_it() -> Result<(), String> {
        let fake = Fake::default();
        pass_of(&fake, &mut HashSet::new()).await?;
        let mut expected = START.to_vec();
        expected.push("write status");
        assert_eq!(fake.calls(), expected);
        Ok(())
    }

    #[tokio::test]
    async fn a_status_write_that_fails_makes_no_pod() {
        let fake = Fake {
            conflict_on: vec![1],
            ..Fake::default()
        };
        assert!(pass_of(&fake, &mut HashSet::new()).await.is_err());
        assert_eq!(fake.calls(), START[..4]);
    }

    #[tokio::test]
    async fn a_lost_create_is_never_made_again() -> Result<(), String> {
        let fake = Fake {
            create_pod: Some(ApiError::Lost("timeout".to_owned())),
            ..Fake::default()
        };
        let mut looked = HashSet::new();
        pass_of(&fake, &mut looked).await?;
        assert_eq!(fake.ended().1.as_deref(), Some(reason::POD_CREATE_LOST));
        // No Pod of the name exists, so none is deleted; a later pass deletes one that arrives.
        assert_eq!(fake.calls()[5..], ["get pod", "write status"]);
        pass_of(&fake, &mut looked).await?;
        assert_eq!(
            fake.calls().iter().filter(|c| **c == "create pod").count(),
            1
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_quota_refusal_and_another_refusal_differ() -> Result<(), String> {
        for (message, expected) in [
            (
                "pods \"m-abc\" is forbidden: exceeded quota: q",
                reason::QUOTA,
            ),
            ("violates PodSecurity", reason::POD_REJECTED),
        ] {
            let fake = Fake {
                create_pod: Some(ApiError::Status {
                    code: 403,
                    message: message.to_owned(),
                }),
                ..Fake::default()
            };
            pass_of(&fake, &mut HashSet::new()).await?;
            assert_eq!(fake.ended().1.as_deref(), Some(expected));
        }
        Ok(())
    }

    #[tokio::test]
    async fn an_outcome_write_that_conflicts_reads_the_object_again() -> Result<(), String> {
        let fake = Fake {
            conflict_on: vec![2],
            ..Fake::default()
        };
        pass_of(&fake, &mut HashSet::new()).await?;
        assert_eq!(
            fake.calls()[5..],
            ["write status", "get object", "write status"]
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_missing_config_map_is_looked_for_twice() -> Result<(), String> {
        let fake = Fake {
            settings_missing: true,
            ..Fake::default()
        };
        let mut looked = HashSet::new();
        assert_eq!(pass_of(&fake, &mut looked).await?, Next::Soon);
        assert_eq!(fake.calls(), ["get pod", "get settings"]);
        pass_of(&fake, &mut looked).await?;
        assert_eq!(
            fake.ended().1.as_deref(),
            Some(reason::ENGINE_CONFIG_MISSING)
        );
        assert!(looked.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn a_service_gone_after_its_conflict_is_another_pass() {
        let fake = Fake {
            service_gone: true,
            ..Fake::default()
        };
        assert!(pass_of(&fake, &mut HashSet::new()).await.is_err());
        assert!(!fake.calls().contains(&"create pod"));
        assert_eq!(fake.ended().1, None);
    }

    #[tokio::test]
    async fn a_service_of_another_owner_refuses_the_member_without_a_pod() -> Result<(), String> {
        let fake = Fake {
            service_of_another: true,
            ..Fake::default()
        };
        pass_of(&fake, &mut HashSet::new()).await?;
        assert_eq!(fake.ended().1.as_deref(), Some(reason::POD_NAME_TAKEN));
        assert_eq!(
            fake.calls(),
            [
                "get pod",
                "get settings",
                "create service",
                "get service",
                "write status"
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn another_installs_object_is_left_alone() -> Result<(), String> {
        let fake = Fake::default();
        let mut obj = object_value();
        obj.metadata.labels = None;
        let now = Time(k8s_openapi::jiff::Timestamp::from_second(1).unwrap_or_default());
        run(&fake, &dynamic(&obj), &config()?, &mut HashSet::new(), &now)
            .await
            .map_err(|e| e.to_string())?;
        assert!(fake.calls().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn a_lost_settings_read_writes_nothing_and_the_next_pass_creates_the_pod()
    -> Result<(), String> {
        let fake = Fake {
            settings_fail: RefCell::new(Some(ApiError::Lost("reset".to_owned()))),
            ..Fake::default()
        };
        let mut looked = HashSet::new();
        assert!(pass_of(&fake, &mut looked).await.is_err());
        assert_eq!(fake.calls(), ["get pod", "get settings"]);
        fake.calls.borrow_mut().clear();
        pass_of(&fake, &mut looked).await?;
        assert!(fake.calls().starts_with(&START));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_create_answered_429_is_sent_again_a_few_times() -> Result<(), String> {
        for (busy, creates, lost) in [(2, 3, false), (9, 4, true)] {
            let fake = Fake {
                busy_creates: Cell::new(busy),
                ..Fake::default()
            };
            pass_of(&fake, &mut HashSet::new()).await?;
            let sent = fake.calls().iter().filter(|c| **c == "create pod").count();
            assert_eq!(sent, creates);
            assert_eq!(
                fake.ended().1.as_deref() == Some(reason::POD_CREATE_LOST),
                lost
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_service_refused_for_good_ends_the_member_without_a_pod() -> Result<(), String> {
        for (message, why) in [
            ("exceeded quota: q", reason::QUOTA),
            ("denied by policy", reason::POD_REJECTED),
        ] {
            let fake = Fake {
                create_service: Some(ApiError::Status {
                    code: 403,
                    message: message.to_owned(),
                }),
                ..Fake::default()
            };
            pass_of(&fake, &mut HashSet::new()).await?;
            assert_eq!(fake.ended().1.as_deref(), Some(why));
            assert!(!fake.calls().contains(&"create pod"));
        }
        Ok(())
    }
}
