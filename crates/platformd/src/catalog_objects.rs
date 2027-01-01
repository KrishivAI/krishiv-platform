// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog's securables as objects of the grants routes:
//! `table/<id>` and its like, named from the workspace down with their owners. The rows are catalog's and the
//! routes are access's, two modules that do not depend on each other, so this program joins them.
//!
//! **The trash**: a securable in the trash is absent to every route (`404`), but for the removal
//! of a grant, which finds it through [`ObjectPath::removable`].
//!
//! **A foreign catalog's schemas and tables** have no row: a grant on one is on its *name* ([`ForeignObject`]), is
//! there when the catalog is, and is not checked against the database. A view of the database is a `table` here.

use std::collections::BTreeMap;
use std::sync::Arc;

use krishiv_platform_access::decision::{Kind, Node, folder_nodes};
use krishiv_platform_access::foreign::ForeignObject;
use krishiv_platform_access::grant_read::Named;
use krishiv_platform_access::grant_routes::{
    Dropped, GrantRoutes, Listed, ListedFuture, ObjectPath, PathFuture, Removable, RemovableFuture,
    workspace_named,
};
use krishiv_platform_catalog::api::securable::{Securable, securables};
use krishiv_platform_catalog::api::wire::SecurableKind;
use krishiv_platform_catalog::connections::foreign::{hidden_schema, is_name};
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
    /// The securables among `ids`, live and in the trash.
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
            .filter_map(|(id, one)| Some((id, (named(workspace, &one)?, one))))
            .filter(|(_, (path, _))| path.last().is_some_and(|n| n.node.kind == self.kind))
            .collect())
    }

    /// The schema or the table that `id` names in a foreign catalog, when this is the object of its kind.
    fn foreign(&self, id: &str) -> Option<ForeignObject> {
        let object = ForeignObject::parse(id)?;
        let kind = match object.table {
            None => Kind::Schema,
            Some(_) => Kind::Table,
        };
        (kind == self.kind).then_some(object)
    }

    /// The live foreign catalogs of `objects`, each with its path from the workspace down.
    async fn foreign_catalogs(
        &self,
        store: &Store,
        org: Uuid,
        workspace: Uuid,
        objects: impl Iterator<Item = &ForeignObject>,
    ) -> Result<BTreeMap<Uuid, Vec<Named>>, StoreError> {
        let mut ids: Vec<Uuid> = objects.map(|o| o.catalog).collect();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let catalogs = CatalogObject {
            kind: Kind::ForeignCatalog,
            of: SecurableKind::Catalog,
            clock: Arc::clone(&self.clock),
        };
        let found = catalogs.read(store, org, workspace, &ids).await?;
        Ok(found
            .into_iter()
            .filter(|(_, (_, one))| one.in_trash.is_none())
            .map(|(id, (path, _))| (id, path))
            .collect())
    }
}

/// `catalog`'s path with the schema of `object`, and its table, below it. Neither has an owner.
fn foreign_path(catalog: &[Named], object: &ForeignObject) -> Vec<Named> {
    let schema = ForeignObject {
        table: None,
        ..object.clone()
    };
    let named = |kind, object: &ForeignObject| {
        let id = object.object_id();
        Named {
            wire: id.clone(),
            node: Node {
                kind,
                id,
                owner: None,
            },
        }
    };
    let mut path = catalog.to_vec();
    path.push(named(Kind::Schema, &schema));
    if object.table.is_some() {
        path.push(named(Kind::Table, object));
    }
    path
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
    fn check_id(&self, id: &str) -> Result<(), ApiError> {
        let Some(object) = self.foreign(id) else {
            return Ok(());
        };
        // The kind of the catalog is not known here. Such a schema of a catalog service is refused too: a grant on the
        // catalog has it.
        let problem = if hidden_schema(&object.schema) {
            "is in a schema whose name a database keeps for itself; grant on the catalog instead"
        } else if !is_name(&object.schema) || object.table.is_some_and(|t| !is_name(&t)) {
            "has a name no schema or table can have"
        } else {
            return Ok(());
        };
        Err(ApiError::invalid_fields(
            "The object is not one of a database that can be granted on.",
            vec![FieldProblem {
                field: "object".to_owned(),
                problem: problem.to_owned(),
            }],
        ))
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
            if let Some(object) = self.foreign(id) {
                let found = self
                    .foreign_catalogs(store, org, workspace, std::iter::once(&object))
                    .await?;
                return Ok(found.get(&object.catalog).map(|catalog| Removable {
                    path: foreign_path(catalog, &object),
                    dropped: None,
                }));
            }
            let Ok(id) = Uuid::parse_str(id) else {
                return Ok(None);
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
            let foreign: Vec<_> = ids.iter().map(|id| self.foreign(id)).collect();
            let catalogs = self
                .foreign_catalogs(store, org, workspace, foreign.iter().flatten())
                .await?;
            let ids: Vec<Option<Uuid>> = ids.iter().map(|id| Uuid::parse_str(id).ok()).collect();
            let asked: Vec<Uuid> = ids.iter().copied().flatten().collect();
            let found = self.read(store, org, workspace, &asked).await?;
            Ok(ids
                .iter()
                .zip(foreign)
                .map(|(id, foreign)| {
                    if let Some(object) = foreign {
                        return Some(Listed {
                            path: foreign_path(catalogs.get(&object.catalog)?, &object),
                            name: object.table.unwrap_or(object.schema),
                        });
                    }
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

/// The folders of volumes, named `<volume id>/<prefix>`. A folder has no row: it is there when its volume is, whether
/// or not a file lies under it.
struct VolumePathObject {
    volumes: CatalogObject,
}

/// The volume and the normalised prefix (ending in `/`) of the folder `id`.
fn folder_of(id: &str) -> Result<(&str, String), ApiError> {
    let (volume, prefix) = id.split_once('/').unwrap_or((id, ""));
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
            let Ok(volume) = Uuid::parse_str(volume) else {
                return Ok(None);
            };
            let volume = volume.to_string();
            let found = self
                .volumes
                .removable(store, org, workspace, &volume)
                .await?;
            Ok(found.map(|mut found| {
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
