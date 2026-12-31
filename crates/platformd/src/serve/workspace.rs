// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The mounts of a workspace's own pages, in order.

use std::sync::Arc;

use krishiv_platform_api::ApiRouter;
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_computes::statement_api::StatementApi;
use krishiv_platform_git::routes::mount_git;
use krishiv_platform_identity::compute_token::SignerSlot as TokenSignerSlot;
use krishiv_platform_records::queries::Queries;
use krishiv_platform_store::Store;

use super::ServeError;
use super::features::{cost, dashboards, home, notebooks, records};
use crate::ext::Extensions;
use crate::{git_mount, mounts};

/// Mounts a workspace's own pages: home, setup, health, queries, alert rules, audit, usage, budgets, dashboards,
/// alerts, notebooks and Git copies.
pub(super) fn workspace_routes(
    router: ApiRouter<mounts::PublicState>,
    store: &Store,
    queries: &Queries,
    signer: &TokenSignerSlot,
    statements: Arc<StatementApi>,
    sizes: &SizeList,
    ext: &Extensions,
) -> Result<ApiRouter<mounts::PublicState>, ServeError> {
    let router = home::mount(router, store)?;
    let router = records::mount(router, store, queries, ext)?;
    let router = cost::mount(router, store, sizes)?;
    let router = dashboards::mount(router, store, statements)?;
    let router = notebooks::mount(router, store, signer)?;
    // The Git copies, their operations and conflicts.
    with_git(router, store)
}

/// Mounts the Git routes in a frame of its own: `workspace_routes` is on the start path, whose stack is bounded.
#[inline(never)]
fn with_git(
    router: ApiRouter<mounts::PublicState>,
    store: &Store,
) -> Result<ApiRouter<mounts::PublicState>, ServeError> {
    Ok(mount_git(router, &git_mount::git(store))?)
}
