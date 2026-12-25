// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The public listener's access check ([`PublicCheck`]) and the path of a volume in it ([`VolumeResolver`]).
//!
//! **The check.** A route of the kind `volume`, `connection`, `storage_credential` or `external_location` is
//! decided by the access module's [`DecisionCheck`] on the object's path ([`ConnectionResolver`] has a
//! connection's, [`CredentialResolver`] and [`LocationResolver`] the other two's): roles, grants, teams and
//! ownership count. So is the kind `object` of the grants routes ([`BODY_OBJECT`]): `USE` on the workspace here,
//! and the handler decides `MANAGE` on the object the body names, so an owner may share an object without being an
//! admin of the workspace. Every other kind keeps [`RoleCheck`]'s answer, the kind `workspace` too:
//! [`DecisionCheck`] would also decide that one, and there an organization admin outside the workspace holds `USE`,
//! which [`RoleCheck`] refuses (`403`).
//!
//! **A volume's path** is its workspace, catalog, schema and the volume itself, each below the workspace with its
//! owner, so a grant on any of them reaches the volume's files, for a caller who also holds `USE` on each node above
//! the volume (hidden otherwise). A volume that is hidden, in the trash or under a
//! dropped catalog or schema has no path: the route answers `404`, as it does for a volume the caller does not see.
//!
//! **No decision is kept.** A kept decision must be dropped on the outbox event of a revoke or of a team member's
//! removal, and nothing here reads the outbox for it yet. With a time to live of zero every request reads the grants
//! as they are, and a removed team member loses a volume with the removal, not seconds later.

use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::check::{
    BODY_OBJECT, DecisionCheck, Resolve, ResolveFuture, workspace_node,
};
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_access::decision::{Kind, Node};
use krishiv_platform_access::grant_routes::GrantRoutes;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::{Caller, RouteEntry};
use krishiv_platform_catalog::volumes::files::{VolumeAt, volume_at};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::{PlatformId as _, VolumeId};
use uuid::Uuid;

use crate::catalog_objects::with_catalog_objects;
use crate::connection_access::ConnectionResolver;
use crate::storage_access::{CredentialResolver, LocationResolver};

/// The routes' kind of a volume.
const VOLUME: &str = "volume";

/// The routes' kind of a connection.
const CONNECTION: &str = "connection";

/// The routes' kind of a storage credential.
const CREDENTIAL: &str = "storage_credential";

/// The routes' kind of an external location.
const LOCATION: &str = "external_location";

/// The access check of the public router (see the module documentation).
#[derive(Debug)]
pub struct PublicCheck {
    objects: DecisionCheck,
    roles: RoleCheck,
}

impl PublicCheck {
    /// A check over `store`.
    #[must_use]
    pub fn new(store: &Store) -> Self {
        Self {
            objects: volume_check(store)
                .with(CONNECTION, Arc::new(ConnectionResolver))
                .with(CREDENTIAL, Arc::new(CredentialResolver))
                .with(LOCATION, Arc::new(LocationResolver))
                .with_requests(with_catalog_objects(GrantRoutes::new(store.clone()))),
            roles: RoleCheck::new(store.clone()),
        }
    }
}

/// The access module's check of the kind `volume` over `store`, keeping no decision.
#[must_use]
pub fn volume_check(store: &Store) -> DecisionCheck {
    let cache = Arc::new(Cache::new(Duration::ZERO));
    DecisionCheck::new(store.clone(), cache).with(VOLUME, Arc::new(VolumeResolver))
}

impl AccessCheck for PublicCheck {
    fn check<'a>(
        &'a self,
        caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        entry: &'static RouteEntry,
        params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        if [VOLUME, CONNECTION, CREDENTIAL, LOCATION, BODY_OBJECT].contains(&resource_kind) {
            self.objects
                .check(caller, verb, resource_kind, entry, params)
        } else {
            self.roles.check(caller, verb, resource_kind, entry, params)
        }
    }
}

/// The path of the volume a route names by `{vol}`.
#[derive(Debug, Clone, Copy, Default)]
pub struct VolumeResolver;

impl Resolve for VolumeResolver {
    fn resolve<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        params: &'a [(String, String)],
    ) -> ResolveFuture<'a> {
        Box::pin(async move {
            let named = params
                .iter()
                .find(|(name, _)| name == "vol")
                .and_then(|(_, value)| value.parse::<VolumeId>().ok());
            let Some(volume) = named else {
                return Ok(None);
            };
            let mut tx = store.workspace(org, workspace).await?;
            let found = volume_at(&mut tx, volume.as_uuid())
                .await
                .map_err(StoreError::Database)?;
            tx.commit().await?;
            Ok(found.map(|at| path(workspace, &at)))
        })
    }
}

/// The nodes from the workspace down to the volume.
fn path(workspace: Uuid, at: &VolumeAt) -> Vec<Node> {
    let node = |kind, id: Uuid, owner| Node {
        kind,
        id: id.to_string(),
        owner: Some(owner),
    };
    let catalog = if at.catalog_kind == "foreign" {
        Kind::ForeignCatalog
    } else {
        Kind::Catalog
    };
    vec![
        workspace_node(workspace),
        node(catalog, at.catalog_id, at.catalog_owner),
        node(Kind::Schema, at.schema_id, at.schema_owner),
        node(Kind::Volume, at.volume_id, at.volume_owner),
    ]
}
