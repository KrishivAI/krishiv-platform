// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Who sees which node of the lineage graph: the lineage is records', the objects are catalog's and the grants are
//! access's, modules that do not depend on each other, so this program joins them.
//!
//! A table or view is seen by a caller to whom the grants make it visible (allowed or denied, never absent), a volume by one who may read
//! its files, and the definition of a view by one who may read the view. An object that is gone, in the trash or
//! out of the catalog, is seen by workspace admins only.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_access::decision::{Node, Outcome, Verb};
use krishiv_platform_access::grant_read::Named;
use krishiv_platform_access::read::decide_many_in;
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_catalog::api::securable::{Securable, securables};
use krishiv_platform_catalog::api::wire::SecurableKind;
use krishiv_platform_records::lineage_graph::{
    Lineage, LineageSight, NodeRef, ObjectKind, Seen, SightFuture,
};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::{Clock, SystemClock};
use uuid::Uuid;

use crate::catalog_objects::named;

/// The kinds a `table:` node of lineage may be.
const TABLE_KINDS: [SecurableKind; 5] = [
    SecurableKind::Table,
    SecurableKind::View,
    SecurableKind::MetricView,
    SecurableKind::MaterializedView,
    SecurableKind::StreamingTable,
];

/// The routes of the lineage graph, decided by the caller's grants.
#[must_use]
pub fn lineage_routes(store: Store) -> Lineage {
    Lineage::new(store.clone(), Arc::new(CatalogSight::new(store)))
}

/// The catalog and the grants, as the lineage routes ask them.
pub(crate) struct CatalogSight {
    store: Store,
    clock: Arc<dyn Clock>,
}

/// A securable of the catalog with its path for a decision.
struct Found {
    path: Vec<Named>,
    one: Securable,
    kind: SecurableKind,
}

impl CatalogSight {
    /// Reads from `store`.
    #[must_use]
    pub(crate) fn new(store: Store) -> Self {
        Self {
            store,
            clock: Arc::new(SystemClock),
        }
    }

    /// The securables of `kinds` among `ids`, live and in the trash. The kinds after the one that names the last
    /// id are not asked.
    async fn found(
        &self,
        tx: &mut TenantTx,
        workspace: Uuid,
        kinds: &[SecurableKind],
        ids: &[Uuid],
    ) -> Result<BTreeMap<Uuid, Found>, StoreError> {
        let mut found = BTreeMap::new();
        let mut missing = ids.to_vec();
        for &kind in kinds {
            if missing.is_empty() {
                break;
            }
            let read = securables(tx, kind, &missing, self.clock.now()).await?;
            missing.retain(|id| !read.contains_key(id));
            for (id, one) in read {
                if let Some(path) = named(workspace, &one) {
                    found.insert(id, Found { path, one, kind });
                }
            }
        }
        Ok(found)
    }

    /// The ids of `found` that are live and on which the decision of `verb` passes `holds`.
    async fn decided(
        tx: &mut TenantTx,
        caller: Caller,
        workspace: Uuid,
        found: &BTreeMap<Uuid, Found>,
        verb: Verb,
        holds: fn(Outcome) -> bool,
    ) -> Result<BTreeSet<Uuid>, StoreError> {
        let (ids, paths): (Vec<Uuid>, Vec<Vec<Node>>) = found
            .iter()
            .filter(|(_, found)| found.one.in_trash.is_none())
            .map(|(id, found)| {
                (
                    *id,
                    found.path.iter().map(|named| named.node.clone()).collect(),
                )
            })
            .unzip();
        if ids.is_empty() {
            return Ok(BTreeSet::new());
        }
        let paths: Vec<&[Node]> = paths.iter().map(Vec::as_slice).collect();
        let decisions = decide_many_in(tx, workspace, caller.principal_id, verb, &paths).await?;
        Ok(ids
            .into_iter()
            .zip(decisions)
            .filter(|(_, decision)| holds(decision.outcome))
            .map(|(id, _)| id)
            .collect())
    }

    /// The names of the catalogs and schemas above the objects of `found`.
    async fn parents(
        &self,
        tx: &mut TenantTx,
        found: &BTreeMap<Uuid, Found>,
    ) -> Result<BTreeMap<Uuid, String>, StoreError> {
        let mut names = BTreeMap::new();
        for kind in [SecurableKind::Catalog, SecurableKind::Schema] {
            let ids: BTreeSet<Uuid> = found
                .values()
                .flat_map(|found| &found.one.path)
                .filter(|step| step.kind == kind)
                .map(|step| step.id)
                .collect();
            if ids.is_empty() {
                continue;
            }
            let ids: Vec<Uuid> = ids.into_iter().collect();
            for (id, one) in securables(tx, kind, &ids, self.clock.now()).await? {
                names.insert(id, one.name);
            }
        }
        Ok(names)
    }

    /// The views among `views` that the caller may read.
    async fn readable(
        &self,
        caller: Caller,
        workspace: Uuid,
        views: &[Uuid],
    ) -> Result<BTreeSet<Uuid>, StoreError> {
        let mut tx = self.store.workspace(caller.org_id, workspace).await?;
        let found = self.found(&mut tx, workspace, &TABLE_KINDS, views).await?;
        let read = Self::decided(&mut tx, caller, workspace, &found, Verb::Read, |outcome| {
            outcome == Outcome::Allowed
        })
        .await?;
        tx.commit().await?;
        Ok(read)
    }

    async fn see(
        &self,
        caller: Caller,
        workspace: Uuid,
        nodes: &[NodeRef],
    ) -> Result<BTreeMap<String, Seen>, StoreError> {
        let of = |kind: ObjectKind| -> Vec<Uuid> {
            let ids: BTreeSet<Uuid> = nodes
                .iter()
                .filter(|node| node.kind == kind)
                .map(|node| node.id)
                .collect();
            ids.into_iter().collect()
        };
        // One transaction for all of it: a walk asks here once a step, and each transaction is round trips.
        let mut tx = self.store.workspace(caller.org_id, workspace).await?;
        let tables = self
            .found(&mut tx, workspace, &TABLE_KINDS, &of(ObjectKind::Table))
            .await?;
        let volumes = self
            .found(
                &mut tx,
                workspace,
                &[SecurableKind::Volume],
                &of(ObjectKind::Volume),
            )
            .await?;
        let mut visible =
            Self::decided(&mut tx, caller, workspace, &tables, Verb::Use, |outcome| {
                matches!(outcome, Outcome::Allowed | Outcome::Denied)
            })
            .await?;
        visible.extend(
            Self::decided(
                &mut tx,
                caller,
                workspace,
                &volumes,
                Verb::Read,
                |outcome| outcome == Outcome::Allowed,
            )
            .await?,
        );
        let mut found = tables;
        found.extend(volumes);
        let parents = self.parents(&mut tx, &found).await?;
        tx.commit().await?;
        let dropped = |id: &Uuid| {
            found
                .get(id)
                .is_none_or(|found| found.one.in_trash.is_some())
        };
        // Only a dropped node is shown to an admin for being one.
        let admin = nodes.iter().any(|node| dropped(&node.id))
            && RoleCheck::new(self.store.clone())
                .workspace_admin(&caller, workspace)
                .await?;
        Ok(nodes
            .iter()
            .filter_map(|node| {
                let found = found.get(&node.id);
                let dropped = dropped(&node.id);
                if !(visible.contains(&node.id) || dropped && admin) {
                    return None;
                }
                let kind = found.map_or(
                    match node.kind {
                        ObjectKind::Table => SecurableKind::Table,
                        ObjectKind::Volume => SecurableKind::Volume,
                    },
                    |found| found.kind,
                );
                let name = found.filter(|_| !dropped).map(|found| {
                    found
                        .one
                        .path
                        .iter()
                        .filter_map(|step| parents.get(&step.id))
                        .chain([&found.one.name])
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(".")
                });
                let seen = Seen {
                    kind: kind.word().to_owned(),
                    name,
                    dropped,
                };
                Some((node.key.clone(), seen))
            })
            .collect())
    }
}

impl LineageSight for CatalogSight {
    fn nodes<'a>(
        &'a self,
        caller: Caller,
        workspace: Uuid,
        nodes: &'a [NodeRef],
    ) -> SightFuture<'a, BTreeMap<String, Seen>> {
        Box::pin(async move {
            self.see(caller, workspace, nodes)
                .await
                .map_err(store_error)
        })
    }

    fn definitions<'a>(
        &'a self,
        caller: Caller,
        workspace: Uuid,
        views: &'a [Uuid],
    ) -> SightFuture<'a, BTreeSet<Uuid>> {
        Box::pin(async move {
            self.readable(caller, workspace, views)
                .await
                .map_err(store_error)
        })
    }
}
