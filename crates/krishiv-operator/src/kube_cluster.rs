// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`Cluster`] over kube-rs, in the operator's one namespace. Each call is bounded by [`CALL_TIMEOUT`]; a call with
//! no answer in that time is [`ApiError::Lost`].

use std::future::Future;
use std::time::Duration;

use k8s_openapi::api::core::v1::{ConfigMap, Pod, Service};
use krishiv_platform_compute_kubernetes::crd::{KrishivCompute, KrishivComputeStatus};
use kube::api::{ApiResource, DeleteParams, DynamicObject, PostParams};
use kube::{Api, Client};

use crate::cluster::{ApiError, Cluster};
use crate::settings::Settings;

/// The bound of one API call.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// The cluster's APIs in the compute namespace.
#[derive(Clone)]
pub struct KubeCluster {
    /// The objects, undecoded, so that one bad object is reported alone.
    pub objects: Api<DynamicObject>,
    /// The Pods.
    pub pods: Api<Pod>,
    services: Api<Service>,
    config_maps: Api<ConfigMap>,
    computes: Api<KrishivCompute>,
}

impl std::fmt::Debug for KubeCluster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KubeCluster").finish_non_exhaustive()
    }
}

impl KubeCluster {
    /// The APIs of `namespace` through `client`.
    #[must_use]
    pub fn new(client: Client, namespace: &str) -> Self {
        Self {
            objects: Api::namespaced_with(client.clone(), namespace, &resource()),
            pods: Api::namespaced(client.clone(), namespace),
            services: Api::namespaced(client.clone(), namespace),
            config_maps: Api::namespaced(client.clone(), namespace),
            computes: Api::namespaced(client, namespace),
        }
    }
}

/// The `KrishivCompute` kind, for the undecoded API.
#[must_use]
pub fn resource() -> ApiResource {
    ApiResource::erase::<KrishivCompute>(&())
}

async fn call<T>(answer: impl Future<Output = Result<T, kube::Error>>) -> Result<T, ApiError> {
    match tokio::time::timeout(CALL_TIMEOUT, answer).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(kube::Error::Api(status))) => Err(ApiError::Status {
            code: status.code,
            message: status.message.clone(),
        }),
        Ok(Err(e)) => Err(ApiError::Lost(e.to_string())),
        Err(_) => Err(ApiError::Lost(format!("no answer in {CALL_TIMEOUT:?}"))),
    }
}

fn found<T>(answer: Result<T, ApiError>) -> Result<Option<T>, ApiError> {
    match answer {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.code() == Some(404) => Ok(None),
        Err(e) => Err(e),
    }
}

impl Cluster for KubeCluster {
    async fn object(&self, name: &str) -> Result<Option<DynamicObject>, ApiError> {
        found(call(self.objects.get(name)).await)
    }

    async fn pod(&self, name: &str) -> Result<Option<Pod>, ApiError> {
        found(call(self.pods.get(name)).await)
    }

    async fn settings(&self, name: &str) -> Settings {
        match found(call(self.config_maps.get(name)).await) {
            Ok(Some(map)) if map.binary_data.as_ref().is_some_and(|b| !b.is_empty()) => {
                Settings::Unreadable("the ConfigMap has binaryData".to_owned())
            }
            Ok(Some(map)) => Settings::Found(map.data.unwrap_or_default()),
            Ok(None) => Settings::Missing { again: false },
            Err(e) => Settings::Unreadable(e.to_string()),
        }
    }

    async fn write_status(
        &self,
        object: &KrishivCompute,
        status: &KrishivComputeStatus,
    ) -> Result<KrishivCompute, ApiError> {
        let name = object.metadata.name.as_deref().unwrap_or_default();
        // A replace with the object's resourceVersion: a 409 if anything was written since it was read.
        let mut new = object.clone();
        new.status = Some(status.clone());
        call(
            self.computes
                .replace_status(name, &PostParams::default(), &new),
        )
        .await
    }

    async fn create_service(&self, service: &Service) -> Result<(), ApiError> {
        call(self.services.create(&PostParams::default(), service))
            .await
            .map(drop)
    }

    async fn service(&self, name: &str) -> Result<Option<Service>, ApiError> {
        found(call(self.services.get(name)).await)
    }

    async fn create_pod(&self, pod: &Pod) -> Result<Pod, ApiError> {
        call(self.pods.create(&PostParams::default(), pod)).await
    }

    async fn delete_pod(&self, name: &str, grace_seconds: u32) -> Result<(), ApiError> {
        let params = DeleteParams::default().grace_period(grace_seconds);
        found(call(self.pods.delete(name, &params)).await).map(drop)
    }
}
