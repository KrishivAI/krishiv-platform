// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog's securables as objects of the grants routes:
//! `table/<id>` and its like, named from the workspace down with their owners. The rows are catalog's and the
//! routes are access's, two modules that do not depend on each other, so this program joins them.
//!
//! **The trash**: a securable in the trash is absent to every route (`404`), but for the removal
//! of a grant, which finds it through [`ObjectPath::removable`].

use std::collections::BTreeMap;
use std::sync::Arc;

use krishiv_platform_access::decision::{Kind, Node, folder_nodes};
use krishiv_platform_access::grant_read::Named;
use krishiv_platform_access::grant_routes::{
    Dropped, GrantRoutes, Listed, ListedFuture, ObjectPath, PathFuture, Removable, RemovableFuture,
    workspace_named,
};
use krishiv_platform_catalog::api::securable::{Securable, securable_named, securables};
use krishiv_platform_catalog::api::wire::SecurableKind;
use krishiv_platform_catalog::names::RESERVED_PREFIX;
use krishiv_platform_catalog::volumes::path::{FilePath, VolumePathError};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::clock::{Clock, SystemClock};
use krishiv_platform_types::{ApiError, FieldProblem};
use uuid::Uuid;

use crate::trash_gate::node_kind;

/// Every kind of the access model that is a row of the catalog, with the catalog's word for it.
const KINDS: [(Kind, SecurableKind); 11] = [
    (Kind::Catalog, SecurableKind::Catalog),
    (Kind::ForeignCatalog, SecurableKind::Catalog),
    (Kind::Schema, SecurableKind::Schema),
    (Kind::Table, SecurableKind::Table),
    (Kind::View, SecurableKind::View),
    (Kind::MetricView, SecurableKind::MetricView),
    (Kind::MaterializedView, SecurableKind::MaterializedView),
    (Kind::StreamingTable, SecurableKind::StreamingTable),
    (Kind::Function, SecurableKind::Function),
    (Kind::Volume, SecurableKind::Volume),
    (Kind::Secret, SecurableKind::Secret),
];

/// `routes` with the catalog's securables among their objects.
#[must_use]
pub fn with_catalog_objects(routes: GrantRoutes) -> GrantRoutes {
    let folders = VolumePathObject {
        volumes: CatalogObject {
            kind: Kind::Volume,
            of: SecurableKind::Volume,
            clock: Arc::new(SystemClock),
        },
    };
    let routes = routes.with(Kind::VolumePath, Arc::new(folders));
    KINDS.into_iter().fold(routes, |routes, (kind, of)| {
        routes.with(
            kind,
            Arc::new(CatalogObject {
                kind,
                of,
                clock: Arc::new(SystemClock),
            }),
        )
    })
}

/// The securables of one kind.
struct CatalogObject {
    kind: Kind,
    of: SecurableKind,
    clock: Arc<dyn Clock>,
}

impl CatalogObject {
    /// The id of the live securable `name` names (`main.ops.readings`), or the nil id, which is no securable's: a name
    /// that names nothing is read as one that does, so the two cost the same.
    async fn id_named(
        &self,
        store: &Store,
        org: Uuid,
        workspace: Uuid,
        name: &str,
    ) -> Result<Uuid, StoreError> {
        let mut tx = store.workspace(org, workspace).await?;
        let id = securable_named(&mut tx, self.of, name).await?;
        tx.commit().await?;
        Ok(id.unwrap_or_default())
    }

    /// The securables among `ids`, live and in the trash. Krishiv's own ones (the names under [`RESERVED_PREFIX`])
    /// are left out, by id as by name: each belongs to one service, and no grant or answer is about them.
    async fn read(
        &self,
        store: &Store,
        org: Uuid,
        workspace: Uuid,
        ids: &[Uuid],
    ) -> Result<BTreeMap<Uuid, (Vec<Named>, Securable)>, StoreError> {
        let mut tx = store.workspace(org, workspace).await?;
        let found = securables(&mut tx, self.of, ids, self.clock.now()).await?;
        tx.commit().await?;
        Ok(found
            .into_iter()
            .filter(|(_, one)| !one.name.starts_with(RESERVED_PREFIX))
            .filter_map(|(id, one)| Some((id, (named(workspace, &one)?, one))))
            .filter(|(_, (path, _))| path.last().is_some_and(|n| n.node.kind == self.kind))
            .collect())
    }
}

/// The path of `one` from its workspace down; `None` when the access model has no word for a kind on it.
pub(crate) fn named(workspace: Uuid, one: &Securable) -> Option<Vec<Named>> {
    let mut path = vec![workspace_named(workspace)];
    for step in &one.path {
        let kind = match node_kind(step.kind)? {
            Kind::Catalog if one.foreign => Kind::ForeignCatalog,
            kind => kind,
        };
        path.push(Named {
            node: Node {
                kind,
                id: step.id.to_string(),
                owner: Some(step.owner),
            },
            wire: step.id.to_string(),
        });
    }
    Some(path)
}

impl ObjectPath for CatalogObject {
    fn is_id(&self, id: &str) -> bool {
        Uuid::parse_str(id).is_ok()
    }

    fn path<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> PathFuture<'a> {
        Box::pin(async move {
            let found = self.removable(store, org, workspace, id).await?;
            Ok(found.filter(|r| r.dropped.is_none()).map(|r| r.path))
        })
    }

    fn removable<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> RemovableFuture<'a> {
        Box::pin(async move {
            let id = match Uuid::parse_str(id) {
                Ok(id) => id,
                Err(_) => self.id_named(store, org, workspace, id).await?,
            };
            let mut found = self.read(store, org, workspace, &[id]).await?;
            Ok(found.remove(&id).map(|(path, one)| Removable {
                path,
                dropped: one.in_trash.map(|t| Dropped { by: t.by }),
            }))
        })
    }

    fn listed<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        ids: &'a [String],
    ) -> ListedFuture<'a> {
        Box::pin(async move {
            let ids: Vec<Option<Uuid>> = ids.iter().map(|id| Uuid::parse_str(id).ok()).collect();
            let asked: Vec<Uuid> = ids.iter().copied().flatten().collect();
            let found = self.read(store, org, workspace, &asked).await?;
            Ok(ids
                .iter()
                .map(|id| {
                    let (path, one) = found.get(id.as_ref()?)?;
                    one.in_trash.is_none().then(|| Listed {
                        path: path.clone(),
                        name: one.name.clone(),
                    })
                })
                .collect())
        })
    }
}

/// The folders of volumes, named `<volume id>/<prefix>` or `<volume name>/<prefix>`. A folder has no row: it is there when its volume is, whether
/// or not a file lies under it.
struct VolumePathObject {
    volumes: CatalogObject,
}

/// `id` at its first `/` outside backquotes: a quoted part of a volume's name may hold one.
fn split_folder(id: &str) -> (&str, &str) {
    let mut quoted = false;
    for (at, c) in id.char_indices() {
        match c {
            '`' => quoted = !quoted,
            '/' if !quoted => return (&id[..at], &id[at + 1..]),
            _ => {}
        }
    }
    (id, "")
}

/// The volume and the normalised prefix (ending in `/`) of the folder `id`.
fn folder_of(id: &str) -> Result<(&str, String), ApiError> {
    let (volume, prefix) = split_folder(id);
    let prefix = prefix.strip_suffix('/').unwrap_or(prefix);
    let path = FilePath::new(prefix).map_err(|e| prefix_refusal(&e))?;
    if !path.visible() {
        return Err(prefix_refusal(&VolumePathError::Reserved(
            prefix.to_owned(),
        )));
    }
    Ok((volume, format!("{prefix}/")))
}

/// The `400` of a prefix no volume holds.
fn prefix_refusal(error: &VolumePathError) -> ApiError {
    let refusal = ApiError::invalid_fields(
        "The folder's path is not one a volume holds.",
        vec![FieldProblem {
            field: "object".to_owned(),
            problem: error.to_string(),
        }],
    );
    match error.class() {
        Some(class) => refusal.with_class(class, None),
        None => refusal,
    }
}

impl ObjectPath for VolumePathObject {
    fn check_id(&self, id: &str) -> Result<(), ApiError> {
        folder_of(id).map(|_| ())
    }

    fn is_id(&self, id: &str) -> bool {
        self.volumes.is_id(split_folder(id).0)
    }

    fn path<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> PathFuture<'a> {
        Box::pin(async move {
            let found = self.removable(store, org, workspace, id).await?;
            Ok(found.filter(|r| r.dropped.is_none()).map(|r| r.path))
        })
    }

    fn removable<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> RemovableFuture<'a> {
        Box::pin(async move {
            let Ok((volume, prefix)) = folder_of(id) else {
                return Ok(None);
            };
            let found = self
                .volumes
                .removable(store, org, workspace, volume)
                .await?;
            Ok(found.map(|mut found| {
                // The stored id, whether `id` gives it or the volume's name.
                let volume = found
                    .path
                    .last()
                    .map_or("", |n| n.node.id.as_str())
                    .to_owned();
                found
                    .path
                    .extend(folder_nodes(&volume, &prefix).map(|node| Named {
                        wire: node.id.clone(),
                        node,
                    }));
                found
            }))
        })
    }

    fn listed<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        ids: &'a [String],
    ) -> ListedFuture<'a> {
        Box::pin(async move {
            let folders: Vec<_> = ids.iter().map(|id| folder_of(id).ok()).collect();
            // In the stored (lower-case) form, as `removable` renders it: a grant matches no other.
            let volumes: Vec<String> = folders
                .iter()
                .map(|f| {
                    let id = f.as_ref().and_then(|f| Uuid::parse_str(f.0).ok());
                    id.map_or_else(String::new, |id| id.to_string())
                })
                .collect();
            let found = self.volumes.listed(store, org, workspace, &volumes).await?;
            Ok(folders
                .into_iter()
                .zip(volumes)
                .zip(found)
                .map(|((folder, id), volume)| {
                    let ((_, prefix), mut volume) = folder.zip(volume)?;
                    volume
                        .path
                        .extend(folder_nodes(&id, &prefix).map(|node| Named {
                            wire: node.id.clone(),
                            node,
                        }));
                    volume.name = format!("{}/{prefix}", volume.name);
                    Some(volume)
                })
                .collect())
        })
    }
}
