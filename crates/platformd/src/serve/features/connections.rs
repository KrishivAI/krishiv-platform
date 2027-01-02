// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Connections, storage credentials and external locations.

use std::sync::Arc;

use krishiv_platform_api::{ApiRouter, RouteEntry};
use krishiv_platform_catalog::connections::Connections;
use krishiv_platform_catalog::connections::routes::mount_connections;
use krishiv_platform_catalog::location::Location;
use krishiv_platform_catalog::storage::Storage;
use krishiv_platform_catalog::storage::credentials::mount_storage_credentials;
use krishiv_platform_catalog::storage::locations::mount_external_locations;
use krishiv_platform_store::Store;

use crate::connection_access::ConnectionGrants;
use crate::connection_secrets::RootConnectionSecrets;
use crate::mounts::PublicState;
use crate::root_key::RootKeys;
use crate::serve::{ServeConfig, ServeError};
use crate::storage_access::StorageGrants;

/// The entries of the connections' routes and of the storage routes.
pub(in crate::serve) fn entries() -> Vec<&'static RouteEntry> {
    let mut entries = Vec::new();
    entries.extend(krishiv_platform_catalog::connections::routes::entries());
    entries.extend(krishiv_platform_catalog::storage::entries());
    entries
}

/// Mounts the connections', the storage credentials' and the external locations' routes. The new passwords of the
/// connections are stored under `root_keys`.
pub(in crate::serve) fn mount(
    router: ApiRouter<PublicState>,
    config: &ServeConfig,
    store: &Store,
    root_keys: Option<Arc<RootKeys>>,
) -> Result<ApiRouter<PublicState>, ServeError> {
    let connections = Connections::new(store.clone(), Arc::new(ConnectionGrants))
        .with_secrets(Arc::new(RootConnectionSecrets::new(root_keys)));
    let router = mount_connections(router, &connections)?;
    // An external location never lies in the platform's own bucket. The storage folder needs no such check: a location
    // is on S3, and the folder is not.
    let lake = config
        .object_store
        .as_ref()
        .map(|o| Location::parse(&format!("s3://{}", o.bucket)))
        .transpose()
        .map_err(|e| ServeError::Config(format!("{}: {e}", crate::object_store::BUCKET)))?;
    let storage = Storage::new(store.clone(), Arc::new(StorageGrants), lake);
    let router = mount_storage_credentials(router, &storage)?;
    Ok(mount_external_locations(router, &storage)?)
}
