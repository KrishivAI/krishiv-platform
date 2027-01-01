// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sandbox routes' side in `platformd`: [`AdminSandboxes`], who manages a workspace's sandboxes, and [`api`],
//! the routes' state.
//!
//! **Fail closed.** The workspace's `admin` role is its `MANAGE` ([`RoleCheck::workspace_admin`]); anybody else sees
//! and stops only the sandboxes whose code runs with their own rights. A store failure refuses the call (`500`) and
//! never shows more.

use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_sandboxes::sandbox_api::{SandboxAccess, SandboxApi};
use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::{ApiError, PlatformId, WorkspaceId};

/// The sandbox routes' access: the workspace's admin role.
#[derive(Debug, Clone)]
struct AdminSandboxes {
    check: RoleCheck,
}

impl SandboxAccess for AdminSandboxes {
    fn manages<'a>(
        &'a self,
        caller: &'a Caller,
        workspace: WorkspaceId,
    ) -> BoxFuture<'a, Result<bool, ApiError>> {
        Box::pin(async move {
            self.check
                .workspace_admin(caller, workspace.as_uuid())
                .await
                .map_err(store_error)
        })
    }
}

/// The sandbox routes' state over `store`.
pub(crate) fn api(store: &Store, clock: Arc<dyn Clock>) -> SandboxApi {
    let access = AdminSandboxes {
        check: RoleCheck::new(store.clone()),
    };
    SandboxApi::new(store.clone(), Arc::new(access), clock)
}
