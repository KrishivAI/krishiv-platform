// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The access decision a module asks for inside its own transaction: may the caller manage this workspace?
//!
//! The frame's access gate decides before the handler runs, in a transaction of its own. A handler that then
//! changes who may do what (a workspace's members, for one) asks again here, under the locks of the transaction it
//! writes in, so a revoke of the caller's right cannot commit between the decision and the write. A handler that only
//! reads asks without the locks ([`WorkspaceAdmin::manages`]). The access module
//! decides; the modules are on one layer and never name each other, so they meet in this trait and `platformd`
//! hands the one to the other.

use std::fmt;
use std::pin::Pin;

use krishiv_platform_store::TenantTx;
use krishiv_platform_types::ApiError;
use uuid::Uuid;

use crate::Caller;

/// What [`WorkspaceAdmin::may_manage`] and [`WorkspaceAdmin::manages`] answer.
pub type MayManage<'a> = Pin<Box<dyn Future<Output = Result<bool, ApiError>> + Send + 'a>>;

/// Decides `MANAGE` on a workspace within a transaction.
pub trait WorkspaceAdmin: Send + Sync + fmt::Debug + 'static {
    /// Whether `caller` may manage `workspace`, which `tx` is a transaction of. The answer holds until `tx` ends:
    /// the decision takes the workspace's permission row and the caller's rows first, allowed or not.
    ///
    /// The error is the answer of a decision that could not be made (the database failed).
    fn may_manage<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: Caller,
        workspace: Uuid,
    ) -> MayManage<'a>;

    /// The same decision for a handler that writes nothing: it takes no lock, so a read neither waits for a change
    /// of the workspace's permissions nor holds one up. The answer is true of the moment it is given, no longer.
    fn manages<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: Caller,
        workspace: Uuid,
    ) -> MayManage<'a>;
}
