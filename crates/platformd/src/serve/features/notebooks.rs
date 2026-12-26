// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The notebooks' sessions, presence and tickets.

use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_identity::compute_token::SignerSlot as TokenSignerSlot;
use krishiv_platform_notebooks::routes::mount_notebooks;
use krishiv_platform_store::Store;

use crate::mounts::PublicState;
use crate::notebooks_mount;
use crate::serve::ServeError;

/// The notebooks' entries.
pub(in crate::serve) fn entries() -> Vec<&'static RouteEntry> {
    krishiv_platform_notebooks::routes::entries()
        .into_iter()
        .collect()
}

/// Mounts the notebooks' routes; the tickets are signed with the slot's current key, which a rotation replaces.
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
    store: &Store,
    signer: &TokenSignerSlot,
) -> Result<ApiRouter<PublicState>, ServeError> {
    Ok(mount_notebooks(
        router,
        &notebooks_mount::notebooks(store, signer.clone()),
    )?)
}
