// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Statements, computes and sandboxes.

use krishiv_platform_api::{ApiRouter, RouteEntry};

use crate::mounts::PublicState;
use crate::serve::ServeError;

/// The statement routes' entries, a table load's statements among them.
pub(in crate::serve) fn statement_entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(krishiv_platform_computes::statement_api::entries());
    entries.extend(krishiv_platform_computes::statement_api::load_entries());
    entries
}

/// The compute and sandbox routes' entries.
pub(in crate::serve) fn compute_entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(krishiv_platform_computes::compute_api::entries());
    entries.extend(krishiv_platform_sandboxes::sandbox_api::entries());
    entries
}

/// Mounts the statement routes, and the compute routes (CM-T11) over the role decision and the install's rules (see
/// `computes_mount`).
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
) -> Result<ApiRouter<PublicState>, ServeError> {
    let router = krishiv_platform_computes::statement_api::mount(router)?;
    Ok(krishiv_platform_computes::compute_api::mount(router)?)
}

/// The sandbox routes: one's own sandboxes, and every one of a workspace for its admin (see `sandboxes_mount`).
pub(in crate::serve) fn mount_sandboxes(
    router: ApiRouter<PublicState>,
) -> Result<ApiRouter<PublicState>, ServeError> {
    Ok(krishiv_platform_sandboxes::sandbox_api::mount(router)?)
}
