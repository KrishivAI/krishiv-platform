// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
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

    async fn settings(&self, _: &str) -> Settings {
        self.saw("get settings");
        if self.settings_missing {
            return Settings::Missing { again: false };
        }
        Settings::Found(BTreeMap::from([(
            crate::settings::ENGINE_CONF_KEY.to_owned(),
            format!(
                "krishiv.auth.clientCertificates=optional\nkrishiv.auth.clientCa=file:{}\n",
                krishiv_platform_compute_backend::CLIENT_CA_PATH
            ),
        )]))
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
        if self.service_of_another {
            return Err(ApiError::Status {
                code: 409,
                message: "exists".to_owned(),
            });
        }
        Ok(())
    }

    async fn service(&self, _: &str) -> Result<Option<Service>, ApiError> {
        self.saw("get service");
        Ok(Some(Service::default()))
    }

    async fn create_pod(&self, pod: &Pod) -> Result<Pod, ApiError> {
        self.saw("create pod");
        match &self.create_pod {
            Some(e) => Err(e.clone()),
            None => Ok(pod.clone()),
        }
    }

    async fn delete_pod(&self, _: &str, _: u32) -> Result<(), ApiError> {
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
    assert_eq!(fake.calls()[5..], ["get pod", "write status", "delete pod"]);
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
async fn a_service_of_another_owner_stops_the_pass_before_any_write() {
    let fake = Fake {
        service_of_another: true,
        ..Fake::default()
    };
    assert!(pass_of(&fake, &mut HashSet::new()).await.is_err());
    assert_eq!(
        fake.calls(),
        ["get pod", "get settings", "create service", "get service"]
    );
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
