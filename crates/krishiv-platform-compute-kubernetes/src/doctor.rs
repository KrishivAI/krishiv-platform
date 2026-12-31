// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd doctor`'s check of the cluster: `KrishivCluster` is served and its definition is not older than this
//! release. It only reads.
//!
//! `platformd` may not read the definition object itself (a cluster-scoped one): there the check says so and leaves the
//! revision to the chart's preflight. It gets no ClusterRole for this: installing the platform chart in its shared form
//! would then need cluster-admin rights.
//!
//! With a namespace per organization it asks in the first of this install's: whether each has its rights shows when a compute
//! starts there.

use std::fmt;

use k8s_openapi::api::core::v1::Namespace;
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use krishiv_platform_compute_backend::InstallId;
use krishiv_platform_types::doctor::{Check, CheckFuture, Finding};
use kube::api::ListParams;
use kube::{Api, Client, CustomResourceExt};

use crate::cluster::{ApiError, call};
use crate::engine_cluster::{CRD_REVISION, CRD_REVISION_ANNOTATION, INSTALL_LABEL, KrishivCluster};
use crate::placement::Placement;

/// The `KrishivCluster` definition in the cluster, as `platformd` sees it from where members run.
pub struct Definition {
    client: Option<Client>,
    placement: Placement,
    install: Option<InstallId>,
}

impl fmt::Debug for Definition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Definition").finish_non_exhaustive()
    }
}

impl Definition {
    /// Through the client of the environment, as [`crate::cluster::KubeApi::from_environment`] makes it. With no
    /// cluster configuration the check is a failure. `install` is `None` when it could not be read: only a namespace per
    /// organization needs it.
    pub async fn from_environment(placement: Placement, install: Option<InstallId>) -> Self {
        Self {
            client: Client::try_default().await.ok(),
            placement,
            install,
        }
    }

    /// Through `client`.
    #[must_use]
    pub fn new(client: Client, placement: Placement, install: Option<InstallId>) -> Self {
        Self {
            client: Some(client),
            placement,
            install,
        }
    }

    /// The namespace to ask in, or the finding that there is none.
    async fn namespace(&self, client: &Client) -> Result<String, Finding> {
        if let Placement::Shared { namespace } = &self.placement {
            return Ok(namespace.clone());
        }
        let Some(install) = self.install else {
            return Err(Finding::warning(
                "this install's id could not be read, so its organizations' namespaces are not known",
                "look at the database checks, then run it again",
            ));
        };
        let namespaces: Api<Namespace> = Api::all(client.clone());
        let labelled = ListParams::default().labels(&format!("{INSTALL_LABEL}={}", install.0));
        match call(namespaces.list_metadata(&labelled)).await {
            Ok(found) => found
                .items
                .into_iter()
                .find_map(|n| {
                    let name = n.metadata.name?;
                    let labels = n.metadata.labels.unwrap_or_default();
                    self.placement.is_home(&name, &labels).then_some(name)
                })
                .ok_or_else(|| {
                    Finding::warning(
                        "no organization has a namespace yet, so none of its computes can start",
                        "make each organization's namespace, with its two labels, before it starts a compute",
                    )
                }),
            Err(ApiError::Status {
                code: 401 | 403, ..
            }) => Err(Finding::failure(
                "the API server refuses platformd the list of namespaces",
                "let platformd's service account get and list namespaces, as the platform chart does",
            )),
            Err(_) => Err(Finding::failure(
                "the Kubernetes API server did not answer the list of namespaces",
                "look at the API server and at platformd's way to it",
            )),
        }
    }

    async fn find(&self) -> Finding {
        let Some(client) = &self.client else {
            return Finding::failure(
                "no Kubernetes configuration was found",
                "run it where `platformd serve` runs: in its pod, or with its kubeconfig",
            );
        };
        let namespace = match self.namespace(client).await {
            Ok(namespace) => namespace,
            Err(finding) => return finding,
        };
        let computes: Api<KrishivCluster> = Api::namespaced(client.clone(), &namespace);
        match call(computes.list(&ListParams::default().limit(1))).await {
            Ok(_) => {}
            Err(ApiError::Status { code: 404, .. }) => {
                return Finding::failure(
                    "the cluster does not serve KrishivCluster v1alpha1",
                    "install the engine's chart of definitions",
                );
            }
            Err(ApiError::Status {
                code: 401 | 403, ..
            }) => {
                return Finding::failure(
                    "the API server refuses platformd its computes",
                    "run it with the service account and Role the platform chart installs",
                );
            }
            Err(_) => {
                return Finding::failure(
                    "the Kubernetes API server did not answer the list of computes",
                    "look at the API server and at platformd's way to it",
                );
            }
        }
        let definitions: Api<CustomResourceDefinition> = Api::all(client.clone());
        match call(definitions.get(KrishivCluster::crd_name())).await {
            Ok(definition) => {
                let revision = definition
                    .metadata
                    .annotations
                    .as_ref()
                    .and_then(|a| a.get(CRD_REVISION_ANNOTATION))
                    .and_then(|r| r.parse::<u32>().ok());
                // A higher revision is additive inside v1alpha1 (TA2.6).
                if revision.is_some_and(|r| r >= CRD_REVISION) {
                    Finding::ok("the KrishivCluster definition is served and current")
                } else {
                    Finding::failure(
                        "the KrishivCluster definition is older than this release",
                        "upgrade the engine's chart of definitions first",
                    )
                }
            }
            Err(ApiError::Status { code: 403, .. }) => Finding::ok(
                "KrishivCluster is served; platformd may not read its revision, which the chart's preflight checks",
            ),
            Err(_) => Finding::warning(
                "KrishivCluster is served; the revision of its definition could not be read",
                "run it again; look at the API server",
            ),
        }
    }
}

impl Check for Definition {
    fn name(&self) -> &'static str {
        "compute-definition"
    }

    fn run(&self) -> CheckFuture<'_> {
        Box::pin(self.find())
    }
}
