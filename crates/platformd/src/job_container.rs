// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the runner of `container` tasks needs: the sandbox manager, which starts after the job loops are made
//! ([`SandboxSlot`]; [`NoSandboxes`] on an install without one), and what runs in an attempt's sandbox
//! ([`ContainerLaunch`]).
//!
//! A container task names any image by digest. Only the images the install's admin listed in
//! `[jobs] container_images` are run, because an image could otherwise be any image of this host.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use krishiv_platform_api::sandboxes::{
    CreateSandbox, SandboxFuture, SandboxKey, SandboxService, SandboxView, StopReason,
};
use krishiv_platform_jobs::sandbox_task::{Launch, LaunchRequest, TaskLaunch, TaskWork};
use krishiv_platform_sandbox_backend::{Image, SandboxSize};
use krishiv_platform_sandboxes::manager::Manager;
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode};

/// The resources of a task's sandbox; tasks do not name their own yet.
pub(crate) const SIZE: SandboxSize = SandboxSize {
    cpu_millis: 1_000,
    memory_bytes: 2 << 30,
    disk_bytes: 10 << 30,
};

/// The sandbox manager once it has started. Until then every call is `unavailable`, which the runner asks again.
#[derive(Debug, Clone, Default)]
pub(crate) struct SandboxSlot(Arc<OnceLock<Arc<Manager>>>);

impl SandboxSlot {
    /// Puts the started manager in; a second one is ignored.
    pub(crate) fn set(&self, manager: Arc<Manager>) {
        let _ = self.0.set(manager);
    }

    fn manager(&self) -> Result<&Manager, ApiError> {
        self.0.get().map(Arc::as_ref).ok_or_else(|| {
            ApiError::new(ErrorCode::Unavailable, "The sandboxes are not ready yet.")
        })
    }
}

impl SandboxService for SandboxSlot {
    fn create(&self, request: CreateSandbox) -> SandboxFuture<'_, SandboxView> {
        Box::pin(async move { self.manager()?.create(request).await })
    }

    fn keep(&self, key: SandboxKey) -> SandboxFuture<'_, ()> {
        Box::pin(async move { self.manager()?.keep(key).await })
    }

    fn get(&self, key: SandboxKey) -> SandboxFuture<'_, SandboxView> {
        Box::pin(async move { self.manager()?.get(key).await })
    }

    fn set_compute(&self, key: SandboxKey, compute: ComputeId) -> SandboxFuture<'_, ()> {
        Box::pin(async move { self.manager()?.set_compute(key, compute).await })
    }

    fn stop(&self, key: SandboxKey, reason: StopReason) -> SandboxFuture<'_, ()> {
        Box::pin(async move { self.manager()?.stop(key, reason).await })
    }
}

/// The sandboxes of an install without any: no attempt has one, and a new one is refused with the reason.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NoSandboxes;

impl NoSandboxes {
    fn refusal() -> ApiError {
        ApiError::new(
            ErrorCode::InvalidRequest,
            "This install has no sandboxes, which python, container and dbt tasks run in.",
        )
        .with_hint("Ask the person who runs the install to configure sandboxes.")
    }
}

impl SandboxService for NoSandboxes {
    fn create(&self, _: CreateSandbox) -> SandboxFuture<'_, SandboxView> {
        Box::pin(std::future::ready(Err(Self::refusal())))
    }

    fn keep(&self, _: SandboxKey) -> SandboxFuture<'_, ()> {
        Box::pin(std::future::ready(Err(ApiError::not_found())))
    }

    fn get(&self, _: SandboxKey) -> SandboxFuture<'_, SandboxView> {
        Box::pin(std::future::ready(Err(ApiError::not_found())))
    }

    fn set_compute(&self, _: SandboxKey, _: ComputeId) -> SandboxFuture<'_, ()> {
        Box::pin(std::future::ready(Err(ApiError::not_found())))
    }

    fn stop(&self, _: SandboxKey, _: StopReason) -> SandboxFuture<'_, ()> {
        Box::pin(std::future::ready(Ok(())))
    }
}

impl TaskLaunch for NoSandboxes {
    fn launch<'a>(&'a self, _: &'a LaunchRequest) -> SandboxFuture<'a, Launch> {
        Box::pin(std::future::ready(Err(Self::refusal())))
    }
}

/// Says what runs in a `container` task's sandbox.
#[derive(Debug, Clone)]
pub(crate) struct ContainerLaunch {
    /// The images the admin allows, each `name@sha256:digest`.
    allowed: BTreeSet<String>,
}

impl ContainerLaunch {
    pub(crate) fn new(allowed: &[String]) -> Self {
        Self {
            allowed: allowed.iter().cloned().collect(),
        }
    }

    fn of(&self, work: &TaskWork) -> Result<Launch, ApiError> {
        let TaskWork::Container {
            image: Image::Pinned { reference, digest },
            ..
        } = work
        else {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "Only a container task with an image by digest runs.",
            ));
        };
        if !self.allowed.contains(&format!("{reference}@{digest}")) {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "The image is not in the allowed list of this install ([jobs] container_images).",
            ));
        }
        Ok(Launch {
            size: SIZE,
            // The runner takes a container's image and command from the task.
            image: None,
            command: None,
            env: BTreeMap::new(),
            mounts: Vec::new(),
            secret_files: BTreeMap::new(),
            files: BTreeMap::new(),
            results: Vec::new(),
        })
    }
}

impl TaskLaunch for ContainerLaunch {
    fn launch<'a>(&'a self, request: &'a LaunchRequest) -> SandboxFuture<'a, Launch> {
        Box::pin(std::future::ready(self.of(&request.work)))
    }
}

#[cfg(test)]
mod tests {
    use krishiv_platform_types::{OrgId, PlatformId as _, SandboxId, WorkspaceId};

    use super::*;

    fn image(digest: &str) -> TaskWork {
        TaskWork::Container {
            image: Image::Pinned {
                reference: "registry.example/job".to_owned(),
                digest: digest.to_owned(),
            },
            command: vec!["run".to_owned()],
        }
    }

    #[test]
    fn only_a_listed_image_is_run() {
        let launch = ContainerLaunch::new(&["registry.example/job@sha256:aa".to_owned()]);
        assert!(launch.of(&image("sha256:aa")).is_ok());
        let refused = launch.of(&image("sha256:bb")).map(|_| ());
        assert_eq!(
            refused.map_err(|e| e.code()),
            Err(ErrorCode::InvalidRequest)
        );
    }

    #[tokio::test]
    async fn without_sandboxes_an_attempt_has_none_and_its_stop_is_done() {
        let id = uuid::Uuid::new_v4();
        let key = SandboxKey {
            org: OrgId::from_uuid(id),
            workspace: WorkspaceId::from_uuid(id),
            id: SandboxId::from_uuid(id),
        };
        let found = NoSandboxes.get(key).await.map(|_| ());
        assert_eq!(found.map_err(|e| e.code()), Err(ErrorCode::NotFound));
        assert!(NoSandboxes.stop(key, StopReason::Owner).await.is_ok());
    }

    #[test]
    fn an_empty_list_runs_nothing() {
        let refused = ContainerLaunch::new(&[])
            .of(&image("sha256:aa"))
            .map(|_| ());
        assert_eq!(
            refused.map_err(|e| e.code()),
            Err(ErrorCode::InvalidRequest)
        );
    }
}
