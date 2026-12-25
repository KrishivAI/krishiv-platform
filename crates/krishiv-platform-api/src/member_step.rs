// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a module does in the transaction that adds a principal to a workspace.
//!
//! The identity module owns the add, and another module may have rows to make with it (the catalog's personal
//! schema, `catalog.md` section 4.2). The modules are on one layer and never name each other, so they meet in this
//! trait and `platformd` hands the one to the other.

use std::fmt;
use std::pin::Pin;

use krishiv_platform_store::TenantTx;
use krishiv_platform_types::ApiError;
use uuid::Uuid;

/// What [`MemberStep::joined`] answers.
pub type Joined<'a> = Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>>;

/// Makes what a new member of a workspace gets.
pub trait MemberStep: Send + Sync + fmt::Debug + 'static {
    /// Runs in `tx`, the transaction of `workspace` of `org` that has just added `principal`, which may be of any
    /// kind. An error ends the add with it, and nothing is written.
    fn joined<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        org: Uuid,
        workspace: Uuid,
        principal: Uuid,
    ) -> Joined<'a>;
}
