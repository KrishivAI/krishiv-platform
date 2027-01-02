// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The notebooks' sessions, presence and tickets.

use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_notebooks::Notebooks;
use krishiv_platform_notebooks::routes::mount_notebooks;

use crate::mounts::PublicState;
use crate::serve::ServeError;

/// The notebooks' entries.
pub(in crate::serve) fn entries() -> Vec<&'static RouteEntry> {
    krishiv_platform_notebooks::routes::entries()
        .into_iter()
        .collect()
}

/// Mounts the notebooks' routes.
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
    notebooks: &Notebooks,
) -> Result<ApiRouter<PublicState>, ServeError> {
    Ok(mount_notebooks(router, notebooks)?)
}
