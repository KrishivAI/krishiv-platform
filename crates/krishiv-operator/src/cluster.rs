// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The API calls a reconcile makes, as a trait, and the answer classes it tells apart. [`crate::pass`] is written
//! against [`Cluster`], so its order of calls is tested without a cluster; [`crate::kube_cluster`] is the real one.

use std::future::Future;

use k8s_openapi::api::core::v1::{Pod, Service};
use krishiv_platform_compute_kubernetes::crd::{KrishivCompute, KrishivComputeStatus};
use kube::api::DynamicObject;

use crate::settings::Settings;

/// A call that did not succeed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    /// The API server answered with an error status.
    #[error("the API server answered {code}: {message}")]
    Status {
        /// The HTTP status.
        code: u16,
        /// The answer's message.
        message: String,
    },
    /// No answer: a timeout or a lost connection, so what the server did is not known.
    #[error("no answer from the API server: {0}")]
    Lost(String),
    /// The operator does not send the request.
    #[error("not sent to the API server: {0}")]
    Unsent(&'static str),
}

impl ApiError {
    /// The HTTP status, when there was an answer.
    #[must_use]
    pub fn code(&self) -> Option<u16> {
        match self {
            Self::Status { code, .. } => Some(*code),
            Self::Lost(_) | Self::Unsent(_) => None,
        }
    }
}

/// The calls on the operator's one namespace. Every call is bounded in time by its implementation.
pub trait Cluster {
    /// GET of the object by name; `None` for a 404.
    fn object(&self, name: &str) -> impl Future<Output = Result<Option<DynamicObject>, ApiError>>;
    /// GET of the Pod by name **from the API server**, never from a cache; `None` for a 404.
    fn pod(&self, name: &str) -> impl Future<Output = Result<Option<Pod>, ApiError>>;
    /// The member's settings ConfigMap. A 404 is [`Settings::Missing`] with `again: false`, a 403 or a ConfigMap
    /// with `binaryData` is [`Settings::Unreadable`], and anything else that is no answer about the ConfigMap is the
    /// error.
    fn settings(&self, name: &str) -> impl Future<Output = Result<Settings, ApiError>>;
    /// Replaces the object's status, only if the object is still at `object`'s `resourceVersion`, and returns the
    /// object as written.
    fn write_status(
        &self,
        object: &KrishivCompute,
        status: &KrishivComputeStatus,
    ) -> impl Future<Output = Result<KrishivCompute, ApiError>>;
    /// Creates the Service.
    fn create_service(&self, service: &Service) -> impl Future<Output = Result<(), ApiError>>;
    /// GET of the Service by name; `None` for a 404.
    fn service(&self, name: &str) -> impl Future<Output = Result<Option<Service>, ApiError>>;
    /// Creates the Pod and returns it as created.
    fn create_pod(&self, pod: &Pod) -> impl Future<Output = Result<Pod, ApiError>>;
    /// Deletes the Pod with this grace period, only if it still has this uid. A 404 and a uid that differs (a 409)
    /// are success. With no uid nothing is sent.
    fn delete_pod(
        &self,
        name: &str,
        uid: Option<&str>,
        grace_seconds: u32,
    ) -> impl Future<Output = Result<(), ApiError>>;
}
