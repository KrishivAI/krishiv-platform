// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Kubernetes API calls of the backend, each in the namespace it is given: [`Cluster`], and [`KubeApi`] over kube-rs.
//!
//! `platformd` writes `KrishivCluster` specs, the member's ConfigMap and Secrets, and nothing else: never a Pod or a
//! Service (TA2.9). Every write is a server-side apply under the field manager [`FIELD_MANAGER`].

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::time::Duration;

use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Secret};
use kube::api::{DeleteParams, ListParams, ObjectMeta, Patch, PatchParams, Preconditions};
use kube::core::NamespaceResourceScope;
use kube::{Api, Client};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::engine_cluster::{FIELD_MANAGER, INSTALL_LABEL, KrishivCluster};

/// The bound of one API call.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// The labels of an object.
pub type Labels = BTreeMap<String, String>;

/// A failed API call.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    /// The API server answered with a status.
    #[error("the API server answered {code}: {message}")]
    Status {
        /// The HTTP code.
        code: u16,
        /// Its message.
        message: String,
    },
    /// No answer: the call may or may not have been done.
    #[error("no answer from the API server: {0}")]
    Lost(String),
}

/// The calls on the compute namespaces. Every call is bounded in time by its implementation.
pub trait Cluster: Send + Sync {
    /// The labels of a namespace; `None` for a 404.
    fn namespace_labels(
        &self,
        namespace: &str,
    ) -> impl Future<Output = Result<Option<Labels>, ApiError>> + Send;
    /// The namespaces with the install label `install`: each name with its labels.
    fn namespaces(
        &self,
        install: &str,
    ) -> impl Future<Output = Result<Vec<(String, Labels)>, ApiError>> + Send;
    /// The object by name; `None` for a 404.
    fn compute(
        &self,
        namespace: &str,
        name: &str,
    ) -> impl Future<Output = Result<Option<KrishivCluster>, ApiError>> + Send;
    /// The objects with the install label `install`.
    fn computes(
        &self,
        namespace: &str,
        install: &str,
    ) -> impl Future<Output = Result<Vec<KrishivCluster>, ApiError>> + Send;
    /// Server-side apply of the object's metadata and spec, in the namespace it names.
    fn apply_compute(
        &self,
        object: &KrishivCluster,
    ) -> impl Future<Output = Result<(), ApiError>> + Send;
    /// Delete the object with foreground propagation, so it is gone only once its Pod is. A 404 is success.
    fn delete_compute(
        &self,
        namespace: &str,
        name: &str,
    ) -> impl Future<Output = Result<(), ApiError>> + Send;
    /// Server-side apply of a ConfigMap.
    fn apply_config(
        &self,
        namespace: &str,
        name: &str,
        labels: &Labels,
        data: BTreeMap<String, String>,
    ) -> impl Future<Output = Result<(), ApiError>> + Send;
    /// Server-side apply of an `Opaque` Secret.
    fn apply_secret(
        &self,
        namespace: &str,
        name: &str,
        labels: &Labels,
        data: BTreeMap<String, String>,
    ) -> impl Future<Output = Result<(), ApiError>> + Send;
    /// Delete the ConfigMap when it has every one of the labels `owner`. A 404 is success, and so is one that does not
    /// have them: it is another's and stays.
    fn delete_config(
        &self,
        namespace: &str,
        name: &str,
        owner: &Labels,
    ) -> impl Future<Output = Result<(), ApiError>> + Send;
    /// Delete the Secret, as [`delete_config`](Self::delete_config) does.
    fn delete_secret(
        &self,
        namespace: &str,
        name: &str,
        owner: &Labels,
    ) -> impl Future<Output = Result<(), ApiError>> + Send;
}

/// [`Cluster`] over kube-rs.
#[derive(Clone)]
pub struct KubeApi {
    client: Client,
}

impl fmt::Debug for KubeApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KubeApi").finish_non_exhaustive()
    }
}

impl KubeApi {
    /// Through the client of the environment: the pod's service account, or the kubeconfig. `platformd` takes `kube`
    /// through this crate only (TA3.8).
    ///
    /// # Errors
    /// No cluster configuration was found, or the client could not be made from it.
    pub async fn from_environment() -> Result<Self, kube::Error> {
        Ok(Self::new(Client::try_default().await?))
    }

    /// Through `client`.
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self { client }
    }

    /// The API of one kind in `namespace`.
    fn of<K>(&self, namespace: &str) -> Api<K>
    where
        K: kube::Resource<Scope = NamespaceResourceScope>,
        K::DynamicType: Default,
    {
        Api::namespaced(self.client.clone(), namespace)
    }
}

pub(crate) async fn call<T>(
    answer: impl Future<Output = Result<T, kube::Error>>,
) -> Result<T, ApiError> {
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

fn gone(answer: Result<(), ApiError>) -> Result<(), ApiError> {
    match answer {
        Err(ApiError::Status { code: 404, .. }) => Ok(()),
        other => other,
    }
}

async fn apply<K>(api: &Api<K>, name: &str, object: &K) -> Result<(), ApiError>
where
    K: Clone + DeserializeOwned + Serialize + fmt::Debug,
{
    let params = PatchParams::apply(FIELD_MANAGER).force();
    call(api.patch(name, &params, &Patch::Apply(object)))
        .await
        .map(drop)
}

async fn delete<K>(api: &Api<K>, name: &str, params: DeleteParams) -> Result<(), ApiError>
where
    K: Clone + DeserializeOwned + fmt::Debug,
{
    gone(call(api.delete(name, &params)).await.map(drop))
}

/// [`Cluster::delete_config`] of either kind. It reads the metadata only, and deletes only the object it read.
async fn delete_owned<K>(api: &Api<K>, name: &str, owner: &Labels) -> Result<(), ApiError>
where
    K: Clone + DeserializeOwned + fmt::Debug,
{
    let metadata = match call(api.get_metadata(name)).await {
        Ok(found) => found.metadata,
        Err(ApiError::Status { code: 404, .. }) => return Ok(()),
        Err(e) => return Err(e),
    };
    let labels = metadata.labels.unwrap_or_default();
    if owner.iter().any(|(k, v)| labels.get(k) != Some(v)) {
        return Ok(());
    }
    let params = DeleteParams::default().preconditions(Preconditions {
        uid: metadata.uid,
        resource_version: None,
    });
    delete(api, name, params).await
}

fn meta(name: &str, labels: &Labels) -> ObjectMeta {
    ObjectMeta {
        name: Some(name.to_owned()),
        labels: Some(labels.clone()),
        ..ObjectMeta::default()
    }
}

/// The objects with the install label `install`.
fn of_install(install: &str) -> ListParams {
    ListParams::default().labels(&format!("{INSTALL_LABEL}={install}"))
}

impl Cluster for KubeApi {
    async fn namespace_labels(&self, namespace: &str) -> Result<Option<Labels>, ApiError> {
        let namespaces: Api<Namespace> = Api::all(self.client.clone());
        match call(namespaces.get_metadata(namespace)).await {
            Ok(found) => Ok(Some(found.metadata.labels.unwrap_or_default())),
            Err(ApiError::Status { code: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn namespaces(&self, install: &str) -> Result<Vec<(String, Labels)>, ApiError> {
        let namespaces: Api<Namespace> = Api::all(self.client.clone());
        let found = call(namespaces.list_metadata(&of_install(install))).await?;
        Ok(found
            .items
            .into_iter()
            .filter_map(|n| Some((n.metadata.name?, n.metadata.labels.unwrap_or_default())))
            .collect())
    }

    async fn compute(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<Option<KrishivCluster>, ApiError> {
        match call(self.of::<KrishivCluster>(namespace).get(name)).await {
            Ok(object) => Ok(Some(object)),
            Err(ApiError::Status { code: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn computes(
        &self,
        namespace: &str,
        install: &str,
    ) -> Result<Vec<KrishivCluster>, ApiError> {
        call(
            self.of::<KrishivCluster>(namespace)
                .list(&of_install(install)),
        )
        .await
        .map(|l| l.items)
    }

    async fn apply_compute(&self, object: &KrishivCluster) -> Result<(), ApiError> {
        let name = object.metadata.name.as_deref().unwrap_or_default();
        let namespace = object.metadata.namespace.as_deref().unwrap_or_default();
        apply(&self.of(namespace), name, object).await
    }

    async fn delete_compute(&self, namespace: &str, name: &str) -> Result<(), ApiError> {
        delete::<KrishivCluster>(&self.of(namespace), name, DeleteParams::foreground()).await
    }

    async fn apply_config(
        &self,
        namespace: &str,
        name: &str,
        labels: &Labels,
        data: BTreeMap<String, String>,
    ) -> Result<(), ApiError> {
        let object = ConfigMap {
            metadata: meta(name, labels),
            data: Some(data),
            ..ConfigMap::default()
        };
        apply(&self.of(namespace), name, &object).await
    }

    async fn apply_secret(
        &self,
        namespace: &str,
        name: &str,
        labels: &Labels,
        data: BTreeMap<String, String>,
    ) -> Result<(), ApiError> {
        let object = Secret {
            metadata: meta(name, labels),
            type_: Some("Opaque".to_owned()),
            string_data: Some(data),
            ..Secret::default()
        };
        apply(&self.of(namespace), name, &object).await
    }

    async fn delete_config(
        &self,
        namespace: &str,
        name: &str,
        owner: &Labels,
    ) -> Result<(), ApiError> {
        delete_owned::<ConfigMap>(&self.of(namespace), name, owner).await
    }

    async fn delete_secret(
        &self,
        namespace: &str,
        name: &str,
        owner: &Labels,
    ) -> Result<(), ApiError> {
        delete_owned::<Secret>(&self.of(namespace), name, owner).await
    }
}
