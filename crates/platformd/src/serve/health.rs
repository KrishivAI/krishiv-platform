// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The mount of the install's health.

use std::sync::Arc;

use krishiv_platform_api::ApiRouter;
use krishiv_platform_api::system_health::{SystemHealth, mount_system_health};
use krishiv_platform_store::Store;

use super::config::{AUTHORITY_DIR, ServeConfig};
use super::{RELEASE, ServeError};
use crate::install_authority::InstallAuthority;
use crate::managed::STORAGE_ROOT;
use crate::mounts;
use crate::system_health::{
    CollectorPart, DatabasePart, DiskPart, KeptRoot, SigningKeyPart, StoragePart,
};

/// Mounts the install's health.
pub(super) fn health_routes(
    router: ApiRouter<mounts::PublicState>,
    config: &ServeConfig,
    store: &Store,
    kept_root: Option<KeptRoot>,
    authority: Option<&Arc<InstallAuthority>>,
) -> Result<ApiRouter<mounts::PublicState>, ServeError> {
    // The install's health (OP-1 piece 4), for the organization's admins; mounted here only (self-hosted).
    let disk_folders = kept_root
        .as_ref()
        .map(|r: &KeptRoot| (r.folder().to_owned(), STORAGE_ROOT))
        .into_iter()
        .chain(config.authority_dir.clone().map(|d| (d, AUTHORITY_DIR)));
    let system_health = SystemHealth::new(env!("CARGO_PKG_VERSION"), &RELEASE.to_string())
        .part(Arc::new(DatabasePart::new(store.clone(), RELEASE)))
        .part(Arc::new(StoragePart::new(kept_root)))
        .part(Arc::new(SigningKeyPart::new(authority.cloned())))
        .part(Arc::new(CollectorPart))
        .part(Arc::new(DiskPart::new(disk_folders)));
    let router = mount_system_health(router, &system_health)?;
    Ok(router)
}
