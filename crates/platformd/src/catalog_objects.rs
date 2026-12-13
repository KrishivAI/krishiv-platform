// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The catalog's securables as objects of the grants routes:
//! `table/<id>` and its like, named from the workspace down with their owners. The rows are catalog's and the
//! routes are access's, two modules that do not depend on each other, so this program joins them.
//!
//! **The trash** (`catalog.md` §10): a securable in the trash is absent to every route (`404`), but for the removal
//! of a grant, which finds it through [`ObjectPath::removable`].

use std::collections::BTreeMap;
use std::sync::Arc;

use krishiv_platform_access::decision::{Kind, Node};
use krishiv_platform_access::grant_read::Named;
use krishiv_platform_access::grant_routes::{
    Dropped, GrantRoutes, Listed, ListedFuture, ObjectPath, PathFuture, Removable, RemovableFuture,
    workspace_named,
};
use krishiv_platform_catalog::api::securable::{Securable, securables};
use krishiv_platform_catalog::api::wire::SecurableKind;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::clock::{Clock, SystemClock};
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
}

/// The path of `one` from its workspace down; `None` when the access model has no word for a kind on it.
fn named(workspace: Uuid, one: &Securable) -> Option<Vec<Named>> {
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
