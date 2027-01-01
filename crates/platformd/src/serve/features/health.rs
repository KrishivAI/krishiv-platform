// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The install's health, the organization's overview and the backups.

use std::sync::Arc;

use krishiv_platform_api::system_health::{
    SystemHealth, mount_system_health, system_health_entries,
};
use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_identity::org::Edition;
use krishiv_platform_identity::overview::Install;
use krishiv_platform_store::Store;

use crate::backup::{health::BackupPart, routes as backup_routes};
use crate::install_authority::InstallAuthority;
use crate::managed::{STORAGE_LOCAL_FOLDER, STORAGE_ROOT, StorageRoot};
use crate::mounts::PublicState;
use crate::serve::storage::StorageHealth;
use crate::serve::{AUTHORITY_DIR, RELEASE, ServeConfig, ServeError};
use crate::system_health::{CollectorPart, DatabasePart, DiskPart, KeptRoot, SigningKeyPart};

/// The entries of the install's health and of the backups. Self-hosted only: the open edition's binary is the one
/// that mounts them.
pub(in crate::serve) fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(system_health_entries());
    entries.extend(backup_routes::entries());
    entries
}

/// Mounts the install's health (OP-1 piece 4), for the organization's admins, and the backups.
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
    config: &ServeConfig,
    store: &Store,
    storage: StorageHealth,
    authority: Option<&Arc<InstallAuthority>>,
) -> Result<ApiRouter<PublicState>, ServeError> {
    // A root in the object store has no disk of its own, but the folder beside it has.
    let beside = config
        .storage_root
        .as_ref()
        .filter(|root| root.folder().is_none())
        .and_then(StorageRoot::local_folder);
    let disk_folders = storage
        .kept_root
        .as_ref()
        .map(|r: &KeptRoot| (r.folder().to_owned(), STORAGE_ROOT))
        .into_iter()
        .chain(beside.map(|folder| (folder.to_owned(), STORAGE_LOCAL_FOLDER)))
        .chain(config.authority_dir.clone().map(|d| (d, AUTHORITY_DIR)));
    // Mounted here only (self-hosted).
    let system_health = SystemHealth::new(env!("CARGO_PKG_VERSION"), &RELEASE.to_string())
        .part(Arc::new(DatabasePart::new(store.clone(), RELEASE)))
        .part(Arc::new(storage.part))
        .part(Arc::new(SigningKeyPart::new(authority.cloned())))
        .part(Arc::new(CollectorPart))
        .part(Arc::new(DiskPart::new(disk_folders)))
        .part(Arc::new(BackupPart::new(store.clone())));
    let router = mount_system_health(router, &system_health)?;
    let router = krishiv_platform_identity::overview::mount(
        router,
        Install {
            edition: Edition::Open,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            health: Some(system_health),
        },
    )?;
    let has_store = config.object_store.is_some();
    let backups = backup_routes::Backups::new(store.clone(), &config.backup, has_store);
    Ok(backup_routes::mount(router, &backups)?)
}
