// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the runner of `container` tasks needs: the sandbox manager, which starts after the job loops are made
//! ([`SandboxSlot`]; [`LeftSandboxes`] on an install without one), and what runs in an attempt's sandbox
//! ([`ContainerLaunch`]).
//!
//! A container task names any image by digest. Only the images the install's admin listed in
//! `[jobs] container_images` are run, because an image could otherwise be any image of this host.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use jiff::Timestamp;
use krishiv_platform_api::sandboxes::{
    CreateSandbox, SandboxFuture, SandboxKey, SandboxService, SandboxState, SandboxView, StopReason,
};
use krishiv_platform_jobs::sandbox_task::{Launch, LaunchRequest, TaskLaunch, TaskWork};
use krishiv_platform_sandbox_backend::{Image, SandboxSize};
use krishiv_platform_sandboxes::manager::Manager;
use krishiv_platform_store::Store;
use krishiv_platform_types::{ApiError, ComputeId, ErrorCode};

use crate::log_text::log_error;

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

/// What starts in the sandboxes of an install without any: nothing, with the reason.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NoSandboxes;

impl NoSandboxes {
    fn refusal() -> ApiError {
        ApiError::new(
            ErrorCode::InvalidRequest,
            "This install has no sandboxes, which python and container tasks run in.",
        )
        .with_hint("Ask the person who runs the install to configure sandboxes.")
    }
}

impl TaskLaunch for NoSandboxes {
    fn launch<'a>(&'a self, _: &'a LaunchRequest) -> SandboxFuture<'a, Launch> {
        Box::pin(std::future::ready(Err(Self::refusal())))
    }
}

/// The sandboxes of an install that has none now. It may have had some: what it left is in the store, and it counts as
/// there until its row says it ended or its hard limit, which its own agent holds it to, has passed.
#[derive(Debug, Clone)]
pub(crate) struct LeftSandboxes {
    store: Store,
}

impl LeftSandboxes {
    pub(crate) const fn new(store: Store) -> Self {
        Self { store }
    }

    /// The last that is known of a sandbox that is no more; `not_found` when there never was one, `unavailable` for one
    /// that may still run.
    async fn last(&self, key: SandboxKey) -> Result<SandboxView, ApiError> {
        match krishiv_platform_sandboxes::store::get(&self.store, &key).await {
            Ok(None) => return Err(ApiError::not_found()),
            Ok(Some(row)) if row.state.is_final() => return Ok(row.view()),
            // Nobody writes its end any more. What was written of it counts, and without that it is not known.
            Ok(Some(row)) if row.hard_limit_at <= Timestamp::now() => {
                return Ok(SandboxView {
                    state: SandboxState::Destroyed,
                    endpoint: None,
                    ..row.view()
                });
            }
            Ok(Some(_)) => {}
            Err(error) => {
                let id = key.id.to_string();
                log_error("sandbox_not_looked_up", Some(&id), &error);
            }
        }
        Err(ApiError::new(
            ErrorCode::Unavailable,
            "This install has no sandboxes now, and one it had may still run.",
        ))
    }

    /// `not_found` for a sandbox that is no more, `unavailable` for one that may still run.
    async fn look(&self, key: SandboxKey) -> ApiError {
        self.last(key)
            .await
            .map_or_else(|error| error, |_| ApiError::not_found())
    }
}

impl SandboxService for LeftSandboxes {
    fn create(&self, _: CreateSandbox) -> SandboxFuture<'_, SandboxView> {
        Box::pin(std::future::ready(Err(NoSandboxes::refusal())))
    }

    fn keep(&self, key: SandboxKey) -> SandboxFuture<'_, ()> {
        Box::pin(async move { Err(self.look(key).await) })
    }

    fn get(&self, key: SandboxKey) -> SandboxFuture<'_, SandboxView> {
        Box::pin(self.last(key))
    }

    fn set_compute(&self, key: SandboxKey, _: ComputeId) -> SandboxFuture<'_, ()> {
        Box::pin(async move { Err(self.look(key).await) })
    }

    fn stop(&self, key: SandboxKey, _: StopReason) -> SandboxFuture<'_, ()> {
        Box::pin(async move {
            let found = self.look(key).await;
            if found.code() == ErrorCode::NotFound {
                Ok(())
            } else {
                Err(found)
            }
        })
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
    #![expect(clippy::unwrap_used, reason = "tests")]

    use krishiv_platform_types::{OrgId, PlatformId as _, SandboxId, WorkspaceId};
    use krishiv_sandbox_protocol::End;

    use super::*;

    const INSERT: &str = "INSERT INTO sandboxes (org_id, workspace_id, id, profile, owner_principal_id, requested_by, \
                          cpu_millis, memory_bytes, disk_bytes, network_policy, lease_until, hard_limit_at) \
                          SELECT org_id, workspace_id, $1, 'session', principal_id, '{}', 1, 1, 1, '{}', now(), \
                          now() + interval '1 hour' FROM workspace_members LIMIT 1";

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
    async fn without_sandboxes_one_that_was_left_counts_until_it_ended_or_its_limit_passed() {
        let v = crate::tests::volume::volume().await.unwrap();
        let sandboxes = LeftSandboxes::new(v.db.store.clone());
        let id = uuid::Uuid::now_v7();
        let key = SandboxKey {
            org: OrgId::from_uuid(v.org),
            workspace: WorkspaceId::from_uuid(v.ws),
            id: SandboxId::from_uuid(id),
        };
        let found = async || {
            let found = sandboxes.get(key).await;
            let found = found.map(|v| (v.state, v.end)).map_err(|e| e.code());
            let stopped = sandboxes.stop(key, StopReason::Owner).await.is_ok();
            (found, stopped)
        };
        assert_eq!(found().await, (Err(ErrorCode::NotFound), true), "none");

        let change = async |sql: &'static str| {
            let mut tx = v.db.store.workspace(v.org, v.ws).await.unwrap();
            sqlx::query(sql).bind(id).execute(&mut *tx).await.unwrap();
            tx.commit().await.unwrap();
        };
        change(INSERT).await;
        let runs = (Err(ErrorCode::Unavailable), false);
        assert_eq!(found().await, runs, "it runs");
        change("UPDATE sandboxes SET hard_limit_at = now() - interval '1 second' WHERE id = $1")
            .await;
        let gone = |end| (Ok((SandboxState::Destroyed, end)), true);
        assert_eq!(found().await, gone(None), "past its limit");
        change("UPDATE sandboxes SET end_kind = 'exited', end_value = 0 WHERE id = $1").await;
        let succeeded = gone(Some(End::Exited(0)));
        assert_eq!(found().await, succeeded, "its end was written");
        change(
            "UPDATE sandboxes SET state = 'destroyed', hard_limit_at = now() + interval '1 hour' WHERE id = $1",
        )
        .await;
        assert_eq!(found().await, succeeded, "it has ended");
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
