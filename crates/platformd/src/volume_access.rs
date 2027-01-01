// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The public listener's access check ([`PublicCheck`]) and the path of a volume in it ([`VolumeResolver`]).
//!
//! **The check.** A route of the kind `volume`, `connection`, `storage_credential` or `external_location` is
//! decided by the access module's [`DecisionCheck`] on the object's path ([`ConnectionResolver`] has a
//! connection's, [`CredentialResolver`] and [`LocationResolver`] the other two's): roles, grants, teams and
//! ownership count. So is the kind `object` of the grants routes ([`BODY_OBJECT`]): `USE` on the workspace here,
//! and the handler decides `MANAGE` on the object the body names, so an owner may share an object without being an
//! admin of the workspace. Making an object directly in the workspace (`create` on a kind of [`created_in_workspace`])
//! is decided there too, as `CREATE <kind>` on the workspace: by a role or by a grant, to the caller or to a team of it.
//! It takes `USE` on the workspace by [`RoleCheck`] first, so a grant alone admits nobody from outside the workspace.
//! Everything else keeps [`RoleCheck`]'s answer, the kind `workspace` too:
//! [`DecisionCheck`] would also decide that one, and there an organization admin outside the workspace holds `USE`,
//! which [`RoleCheck`] refuses (`403`).
//!
//! **A volume's path** is its workspace, catalog, schema and the volume itself, each below the workspace with its
//! owner, so a grant on any of them reaches the volume's files, for a caller who also holds `USE` on each node above
//! the volume (hidden otherwise). A volume that is hidden, in the trash or under a
//! dropped catalog or schema has no path: the route answers `404`, as it does for a volume the caller does not see.
//!
//! **A folder grant** (`volume_path`, object `<volume>/<prefix>/`) reaches the files under the prefix, on the
//! routes whose URL names the file, the listing of a prefix inside the folder and the uploads under it: the gate
//! admits a reader (a writer, for uploads) of any folder, and the handler asks about the path ([`HoldsCheck`]). Another route that names no file is
//! decided on the volume alone, and so is a move: its destination is in the body.
//!
//! **No decision is kept.** A kept decision must be dropped on the outbox event of a revoke or of a team member's
//! removal, and nothing here reads the outbox for it yet. With a time to live of zero every request reads the grants
//! as they are, and a removed team member loses a volume with the removal, not seconds later.

use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::check::{
    BODY_OBJECT, DecisionCheck, Resolve, ResolveFuture, created_in_workspace, workspace_node,
};
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_access::decision::{Kind, Node, folder_nodes};
use krishiv_platform_access::grant_routes::GrantRoutes;
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::{Caller, RouteEntry};
use krishiv_platform_catalog::volumes::files::{VolumeAt, granted_folders, volume_at};
use krishiv_platform_catalog::volumes::move_route::MOVE_FILE;
use krishiv_platform_catalog::volumes::route::LIST_FILES;
use krishiv_platform_catalog::volumes::upload_route::{
    ABORT_UPLOAD, COMPLETE_UPLOAD, GET_UPLOAD, START_UPLOAD,
};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId as _, VolumeId, WorkspaceId};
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

/// The routes' kind of a workspace.
const WORKSPACE: &str = "workspace";

/// The access check of the public router (see the module documentation).
#[derive(Debug)]
pub struct PublicCheck {
    store: Store,
    objects: DecisionCheck,
    roles: RoleCheck,
}

impl PublicCheck {
    /// A check over `store`.
    #[must_use]
    pub fn new(store: &Store) -> Self {
        Self {
            store: store.clone(),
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

/// Whether `verb` on `resource_kind` makes an object directly in the workspace, which `CREATE <kind>` there gives. An
/// alert is not one of them: only an admin makes one, whatever the grants say.
fn makes(verb: &str, resource_kind: &str) -> bool {
    verb == "create" && created_in_workspace(resource_kind).is_some_and(|kind| kind != Kind::Alert)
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
        if resource_kind != VOLUME {
            if makes(verb, resource_kind) {
                return Box::pin(async move {
                    self.roles
                        .check(caller, "use", WORKSPACE, entry, params)
                        .await?;
                    self.objects
                        .check(caller, verb, resource_kind, entry, params)
                        .await
                });
            }
            return if [CONNECTION, CREDENTIAL, LOCATION, BODY_OBJECT].contains(&resource_kind) {
                self.objects
                    .check(caller, verb, resource_kind, entry, params)
            } else {
                self.roles.check(caller, verb, resource_kind, entry, params)
            };
        }
        if entry.path == LIST_FILES.path && verb == "read" {
            return Box::pin(async move {
                let params = self.folder_params(caller, verb, params).await?;
                self.objects
                    .check(caller, verb, resource_kind, entry, &params)
                    .await
            });
        }
        // An upload's path is in the body or behind its handle: the handler asks about it.
        let uploads = [&START_UPLOAD, &COMPLETE_UPLOAD, &ABORT_UPLOAD, &GET_UPLOAD];
        if uploads.iter().any(|upload| upload.path == entry.path) {
            return Box::pin(async move {
                let params = self.folder_params(caller, verb, params).await?;
                self.objects
                    .check(caller, verb, resource_kind, entry, &params)
                    .await
            });
        }
        // A move's destination is in the body, which no decision here sees, so no folder grant allows a move.
        if entry.path != MOVE_FILE.path {
            return self
                .objects
                .check(caller, verb, resource_kind, entry, params);
        }
        Box::pin(async move {
            let volume_only: Vec<_> = params
                .iter()
                .filter(|(name, _)| name != "path")
                .cloned()
                .collect();
            self.objects
                .check(caller, verb, resource_kind, entry, &volume_only)
                .await
        })
    }
}

impl HoldsCheck for PublicCheck {
    fn holds<'a>(
        &'a self,
        caller: &'a Caller,
        verb: &'static str,
        resource_kind: &'static str,
        params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        if makes(verb, resource_kind) {
            return Box::pin(async move {
                Ok(self.roles.holds(caller, "use", WORKSPACE, params).await?
                    && self
                        .objects
                        .holds(caller, verb, resource_kind, params)
                        .await?)
            });
        }
        if resource_kind == VOLUME {
            self.objects.holds(caller, verb, resource_kind, params)
        } else {
            self.roles.holds(caller, verb, resource_kind, params)
        }
    }
}

impl PublicCheck {
    /// The parameters a listing or an upload call is decided on. A caller who holds `verb` on the volume is decided
    /// on the volume. Another is decided on the first folder of the volume it holds it on, if there is one: the
    /// handler then asks about the path. With none, the volume's decision refuses.
    async fn folder_params(
        &self,
        caller: &Caller,
        verb: &'static str,
        params: &[(String, String)],
    ) -> Result<Vec<(String, String)>, ApiError> {
        let mut decided = params.to_vec();
        if self.objects.holds(caller, verb, VOLUME, params).await? {
            return Ok(decided);
        }
        for folder in folder_grants(&self.store, caller, verb, params).await? {
            decided.push(("path".to_owned(), folder));
            if self.objects.holds(caller, verb, VOLUME, &decided).await? {
                return Ok(decided);
            }
            decided.pop();
        }
        Ok(decided)
    }
}

/// The folders of the volume `{vol}` on which the caller or a team of the caller has a grant of `verb`
/// ([`granted_folders`]).
async fn folder_grants(
    store: &Store,
    caller: &Caller,
    verb: &str,
    params: &[(String, String)],
) -> Result<Vec<String>, ApiError> {
    let param = |wanted: &str| {
        let found = params.iter().find(|(name, _)| name == wanted);
        found.map(|(_, value)| value.as_str())
    };
    let workspace = param("ws").and_then(|v| v.parse::<WorkspaceId>().ok());
    let volume = param("vol").and_then(|v| v.parse::<VolumeId>().ok());
    let (Some(workspace), Some(volume)) = (workspace, volume) else {
        return Ok(Vec::new());
    };
    let mut tx = store
        .workspace(caller.org_id, workspace.as_uuid())
        .await
        .map_err(unanswered)?;
    let (ws, vol) = (workspace.as_uuid(), volume.as_uuid());
    let folders = granted_folders(&mut tx, ws, vol, caller.principal_id, verb)
        .await
        .map_err(|e| unanswered(StoreError::Database(e)))?;
    tx.commit().await.map_err(unanswered)?;
    Ok(folders)
}

/// The answer when the folder grants could not be read, without the store's text.
fn unanswered(_: StoreError) -> ApiError {
    ApiError::new(ErrorCode::Internal, "The server failed to answer.")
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
            // A file's route also names its folders, so a grant on one of them reaches the file.
            let file = params.iter().find(|(name, _)| name == "path");
            Ok(found.map(|at| {
                let mut nodes = path(workspace, &at);
                if let Some((_, file)) = file {
                    nodes.extend(folder_nodes(&at.volume_id.to_string(), file));
                }
                nodes
            }))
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
