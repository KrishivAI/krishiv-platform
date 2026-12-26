// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The mounts of a workspace's own pages, in order.

use std::sync::Arc;

use krishiv_platform_api::ApiRouter;
use krishiv_platform_computes::statement_api::StatementApi;
use krishiv_platform_identity::compute_token::SignerSlot as TokenSignerSlot;
use krishiv_platform_records::queries::Queries;
use krishiv_platform_store::Store;

use super::ServeError;
use super::features::{cost, dashboards, home, notebooks, records};
use crate::mounts;

/// Mounts a workspace's own pages: home, setup, health, queries, alert rules, audit, usage, budgets, dashboards,
/// alerts and notebooks.
pub(super) fn workspace_routes(
    router: ApiRouter<mounts::PublicState>,
    store: &Store,
    queries: &Queries,
    signer: &TokenSignerSlot,
    statements: Arc<StatementApi>,
) -> Result<ApiRouter<mounts::PublicState>, ServeError> {
    let router = home::mount(router, store)?;
    let router = records::mount(router, store, queries)?;
    let router = cost::mount(router, store)?;
    let router = dashboards::mount(router, store, statements)?;
    notebooks::mount(router, store, signer)
}
