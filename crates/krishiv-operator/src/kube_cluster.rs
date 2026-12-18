// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`Cluster`] over kube-rs, in the operator's one namespace. Each call is bounded by [`CALL_TIMEOUT`]; a call with
//! no answer in that time is [`ApiError::Lost`]. The client
//! of [`client`] sends each request once.

use std::future::Future;
use std::time::Duration;

use k8s_openapi::api::core::v1::{ConfigMap, Pod, Service};
use krishiv_platform_compute_kubernetes::crd::{KrishivCompute, KrishivComputeStatus};
use kube::api::{ApiResource, DeleteParams, DynamicObject, PostParams, Preconditions};
use kube::api::{ListParams, ObjectList};
use kube::{Api, Client, Config};

use crate::cluster::{ApiError, Cluster};
use crate::settings::Settings;

/// The bound of one API call.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// A client that never sends a request again by itself. kube's default retries 429, 503 and 504, a `POST` too, and
/// after a 503 or 504 the first one may have made the Pod.
///
/// # Errors
/// The config does not build a client.
pub fn client(mut config: Config) -> Result<Client, kube::Error> {
    config.default_retry = false;
    Client::try_from(config)
}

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

    /// The objects `params` selects.
    ///
    /// # Errors
    /// The call failed or had no answer in [`CALL_TIMEOUT`].
    pub async fn list(&self, params: &ListParams) -> Result<ObjectList<DynamicObject>, ApiError> {
        call(self.objects.list(params)).await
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

    async fn settings(&self, name: &str) -> Result<Settings, ApiError> {
        Ok(match found(call(self.config_maps.get(name)).await) {
            Ok(Some(map)) if map.binary_data.as_ref().is_some_and(|b| !b.is_empty()) => {
                Settings::Unreadable("the ConfigMap has binaryData".to_owned())
            }
            Ok(Some(map)) => Settings::Found(map.data.unwrap_or_default()),
            Ok(None) => Settings::Missing { again: false },
            Err(e) if e.code() == Some(403) => Settings::Unreadable(e.to_string()),
            Err(e) => return Err(e),
        })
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

    async fn delete_pod(
        &self,
        name: &str,
        uid: Option<&str>,
        grace_seconds: u32,
    ) -> Result<(), ApiError> {
        // By name alone the delete could take another Pod of this name.
        let Some(uid) = uid else {
            return Err(ApiError::Unsent(
                "a delete of a Pod that was read with no uid",
            ));
        };
        let mut params = DeleteParams::default().grace_period(grace_seconds);
        params.preconditions = Some(Preconditions {
            uid: Some(uid.to_owned()),
            resource_version: None,
        });
        match found(call(self.pods.delete(name, &params)).await) {
            // Another Pod has the name now: the one that was read is gone.
            Err(e) if e.code() == Some(409) => Ok(()),
            answer => answer.map(drop),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A server that answers every request with `status`, and counts the `POST`s.
    fn server(
        status: &'static str,
    ) -> Result<(Config, Arc<AtomicUsize>), Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", listener.local_addr()?);
        let posts = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&posts);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_ok() && line.starts_with("POST ")
                {
                    seen.fetch_add(1, Ordering::SeqCst);
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                );
            }
        });
        Ok((Config::new(url.parse()?), posts))
    }

    #[tokio::test]
    async fn a_create_answered_503_is_sent_once() -> Result<(), Box<dyn std::error::Error>> {
        let (config, posts) = server("503 Service Unavailable")?;
        let cluster = KubeCluster::new(client(config)?, "krishiv-computes");
        let mut pod = Pod::default();
        pod.metadata.name = Some("m-abc".to_owned());
        let answer = cluster.create_pod(&pod).await;
        assert_eq!(answer.err().and_then(|e| e.code()), Some(503));
        assert_eq!(posts.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[tokio::test]
    async fn a_delete_whose_uid_differs_counts_as_done() -> Result<(), Box<dyn std::error::Error>> {
        let (config, _) = server("409 Conflict")?;
        let cluster = KubeCluster::new(client(config)?, "krishiv-computes");
        cluster.delete_pod("m-abc", Some("uid-1"), 30).await?;
        Ok(())
    }

    #[tokio::test]
    async fn a_delete_with_no_uid_is_not_sent() -> Result<(), Box<dyn std::error::Error>> {
        // A server that would answer the delete with success.
        let (config, _) = server("200 OK")?;
        let cluster = KubeCluster::new(client(config)?, "krishiv-computes");
        let answer = cluster.delete_pod("m-abc", None, 30).await;
        assert!(matches!(answer, Err(ApiError::Unsent(_))));
        Ok(())
    }
}
