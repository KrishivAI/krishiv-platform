// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`WorkspaceAdmin`] over the access decision: what the identity module's member routes ask before they write.

use krishiv_platform_api::Caller;
use krishiv_platform_api::workspace_admin::{MayManage, WorkspaceAdmin};
use krishiv_platform_store::TenantTx;
use uuid::Uuid;

use crate::decision::{Kind, Node, Outcome};
use crate::grant_routes::GrantRoutes;

/// The decision of the workspace's grant and role-binding writes (`MANAGE` on the workspace, after the permission
/// lock and the caller's row locks), for a module that writes in a transaction of its own.
#[derive(Debug, Clone, Copy, Default)]
pub struct LockedManage;

impl WorkspaceAdmin for LockedManage {
    fn may_manage<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: Caller,
        workspace: Uuid,
    ) -> MayManage<'a> {
        Box::pin(async move {
            let nodes = [Node {
                kind: Kind::Workspace,
                id: workspace.to_string(),
                owner: None,
            }];
            let decided = GrantRoutes::manage_in(tx, caller, workspace, &nodes).await?;
            Ok(decided == Outcome::Allowed)
        })
    }
}
