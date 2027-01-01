// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Storage credentials and external locations in the access model. As for a connection
//! ([`crate::connection_access`]), the rows are the catalog module's and the decisions the access module's, and this
//! program joins them three times:
//!
//! - [`StorageGrants`] answers the storage routes' questions, over one read of the caller's grants in the route's own
//!   transaction;
//! - [`CredentialResolver`] and [`LocationResolver`] give the public access check the path of the object a route names;
//! - [`with_storage`] makes both objects of the grants routes, by their `scr_…` and `xlc_…` ids.
//!
//! Both lie directly in the workspace: a location is made with a right on its credential, and is not below it, so a
//! grant on a credential gives nothing on the locations that use it.

use std::sync::Arc;

use krishiv_platform_access::check::{Resolve, ResolveFuture, workspace_node};
use krishiv_platform_access::decision::{Kind, Node, Outcome, Verb};
use krishiv_platform_access::grant_read::Named;
use krishiv_platform_access::grant_routes::{
    GrantRoutes, Listed, ListedFuture, ObjectPath, PathFuture, workspace_named,
};
use krishiv_platform_access::purge::purge_grants;
use krishiv_platform_access::read::{Read, lock_permissions, lock_principal, read_workspace_in};
use krishiv_platform_api::Caller;
use krishiv_platform_catalog::connections::{Right, RightsFuture};
use krishiv_platform_catalog::context::store::Tenant;
use krishiv_platform_catalog::storage::store as rows;
use krishiv_platform_catalog::storage::{
    CredentialNeed, LocationNeed, StorageKind, StorageRights, StorageView,
};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{ExternalLocationId, PlatformId as _, StorageCredentialId, names};
use sqlx::PgConnection;
use uuid::Uuid;

const fn kind_of(kind: StorageKind) -> Kind {
    match kind {
        StorageKind::Credential => Kind::StorageCredential,
        StorageKind::Location => Kind::ExternalLocation,
    }
}

fn node(kind: Kind, id: Uuid, owner: Uuid) -> Node {
    Node {
        kind,
        id: id.to_string(),
        owner: Some(owner),
    }
}

/// The storage routes' rights over the caller's grants.
#[derive(Debug, Clone, Copy)]
pub struct StorageGrants;

impl StorageRights for StorageGrants {
    fn hold<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace_id: Uuid,
    ) -> RightsFuture<'a, ()> {
        Box::pin(async move {
            lock_permissions(tx, workspace_id).await?;
            lock_principal(tx, caller.principal_id).await?;
            Ok(())
        })
    }

    fn view<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace_id: Uuid,
    ) -> RightsFuture<'a, Box<dyn StorageView>> {
        Box::pin(async move {
            let full = read_workspace_in(tx, workspace_id, caller.principal_id).await?;
            let mut data = full.clone();
            data.subject.org_admin = false;
            Ok(Box::new(View {
                full,
                data,
                workspace_id,
            }) as Box<dyn StorageView>)
        })
    }

    fn purge<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        org_id: Uuid,
        workspace_id: Uuid,
        _kind: StorageKind,
        id: Uuid,
    ) -> RightsFuture<'a, ()> {
        Box::pin(async move {
            purge_grants(conn, org_id, workspace_id, id).await?;
            Ok(())
        })
    }
}

struct View {
    /// The caller's grants and roles.
    full: Read,
    /// The same without the organization admin role, which gives no right to a catalog's data.
    data: Read,
    workspace_id: Uuid,
}

impl View {
    fn right(&self, read: &Read, below: Option<Node>, verb: Verb) -> Right {
        let path: Vec<Node> = std::iter::once(workspace_node(self.workspace_id))
            .chain(below)
            .collect();
        match read.decide(self.workspace_id, &path, verb).outcome {
            Outcome::Allowed => Right::Allowed,
            Outcome::Denied => Right::Denied,
            Outcome::Hidden | Outcome::Inactive(_) => Right::Hidden,
        }
    }
}

impl StorageView for View {
    fn may_create_credential(&self) -> bool {
        self.right(&self.full, None, Verb::Create(Kind::StorageCredential)) == Right::Allowed
    }

    fn credential(&self, id: Uuid, owner: Uuid, need: CredentialNeed) -> Right {
        let verb = match need {
            CredentialNeed::Use => Verb::Use,
            CredentialNeed::CreateLocation => Verb::Create(Kind::ExternalLocation),
            CredentialNeed::Manage => Verb::Manage,
        };
        let credential = node(Kind::StorageCredential, id, owner);
        self.right(&self.full, Some(credential), verb)
    }

    fn location(&self, id: Uuid, owner: Uuid, need: LocationNeed) -> Right {
        let verb = match need {
            LocationNeed::Use => Verb::Use,
            LocationNeed::Manage => Verb::Manage,
        };
        let location = node(Kind::ExternalLocation, id, owner);
        self.right(&self.full, Some(location), verb)
    }

    fn sees_catalog(&self, id: Uuid, owner: Uuid) -> bool {
        let catalog = node(Kind::Catalog, id, owner);
        self.right(&self.data, Some(catalog), Verb::Use) != Right::Hidden
    }
}

/// What the access model asks about a stored object: its name and its owner.
struct Found {
    name: String,
    owner: Uuid,
}

async fn find(
    tx: &mut TenantTx,
    tenant: Tenant,
    kind: StorageKind,
    id: Uuid,
) -> Result<Option<Found>, StoreError> {
    Ok(match kind {
        StorageKind::Credential => rows::credential(tx, tenant, id).await?.map(|row| Found {
            name: row.name,
            owner: row.owner_id,
        }),
        StorageKind::Location => rows::location(tx, tenant, id).await?.map(|row| Found {
            name: row.name,
            owner: row.owner_id,
        }),
    })
}

async fn read_one(
    store: &Store,
    (org, workspace): (Uuid, Uuid),
    kind: StorageKind,
    id: Uuid,
) -> Result<Option<Found>, StoreError> {
    let mut tx = store.workspace(org, workspace).await?;
    let found = find(
        &mut tx,
        Tenant {
            org_id: org,
            workspace_id: workspace,
        },
        kind,
        id,
    )
    .await?;
    tx.commit().await?;
    Ok(found)
}

fn parsed(kind: StorageKind, id: &str) -> Option<Uuid> {
    match kind {
        StorageKind::Credential => id.parse::<StorageCredentialId>().ok().map(|i| i.as_uuid()),
        StorageKind::Location => id.parse::<ExternalLocationId>().ok().map(|i| i.as_uuid()),
    }
}

/// The id of the storage object of `kind` that `name` names, or the nil id, which is no object's: a name that names
/// nothing is read as one that does, so the two cost the same.
async fn id_named(
    store: &Store,
    (org, workspace): (Uuid, Uuid),
    kind: StorageKind,
    name: &str,
) -> Result<Uuid, StoreError> {
    if name.contains('\0') {
        return Ok(Uuid::nil());
    }
    let key = names::name_key(name);
    let mut tx = store.workspace(org, workspace).await?;
    let tenant = Tenant {
        org_id: org,
        workspace_id: workspace,
    };
    let id = match kind {
        StorageKind::Credential => rows::credential_id_of_name(&mut tx, tenant, &key).await?,
        StorageKind::Location => rows::location_id_of_name(&mut tx, tenant, &key).await?,
    };
    tx.commit().await?;
    Ok(id.unwrap_or_default())
}

fn resolve_param<'a>(
    store: &'a Store,
    within: (Uuid, Uuid),
    params: &'a [(String, String)],
    (param, kind): (&'static str, StorageKind),
) -> ResolveFuture<'a> {
    Box::pin(async move {
        let named = params
            .iter()
            .find(|(name, _)| name == param)
            .and_then(|(_, value)| parsed(kind, value));
        let Some(id) = named else {
            return Ok(None);
        };
        let found = read_one(store, within, kind, id).await?;
        Ok(found.map(|f| vec![workspace_node(within.1), node(kind_of(kind), id, f.owner)]))
    })
}

/// The path of the storage credential a route names by `{scr}`.
#[derive(Debug, Clone, Copy, Default)]
pub struct CredentialResolver;

impl Resolve for CredentialResolver {
    fn resolve<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        params: &'a [(String, String)],
    ) -> ResolveFuture<'a> {
        let named = ("scr", StorageKind::Credential);
        resolve_param(store, (org, workspace), params, named)
    }
}

/// The path of the external location a route names by `{xlc}`.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocationResolver;

impl Resolve for LocationResolver {
    fn resolve<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        params: &'a [(String, String)],
    ) -> ResolveFuture<'a> {
        let named = ("xlc", StorageKind::Location);
        resolve_param(store, (org, workspace), params, named)
    }
}

/// `routes` with the storage credentials and the external locations among their objects.
#[must_use]
pub fn with_storage(routes: GrantRoutes) -> GrantRoutes {
    [StorageKind::Credential, StorageKind::Location]
        .into_iter()
        .fold(routes, |routes, kind| {
            routes.with(kind_of(kind), Arc::new(StorageObject(kind)))
        })
}

/// The objects of one kind, for the grants routes.
struct StorageObject(StorageKind);

impl StorageObject {
    fn named(&self, workspace: Uuid, id: Uuid, owner: Uuid) -> Vec<Named> {
        let wire = match self.0 {
            StorageKind::Credential => StorageCredentialId::from_uuid(id).to_string(),
            StorageKind::Location => ExternalLocationId::from_uuid(id).to_string(),
        };
        vec![
            workspace_named(workspace),
            Named {
                node: node(kind_of(self.0), id, owner),
                wire,
            },
        ]
    }
}

impl ObjectPath for StorageObject {
    fn is_id(&self, id: &str) -> bool {
        parsed(self.0, id).is_some()
    }

    fn path<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> PathFuture<'a> {
        Box::pin(async move {
            let id = match parsed(self.0, id) {
                Some(id) => id,
                None => id_named(store, (org, workspace), self.0, id).await?,
            };
            let found = read_one(store, (org, workspace), self.0, id).await?;
            Ok(found.map(|f| self.named(workspace, id, f.owner)))
        })
    }

    // The ids are the grants' own, which are not in the wire form.
    fn listed<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        ids: &'a [String],
    ) -> ListedFuture<'a> {
        Box::pin(async move {
            let mut tx = store.workspace(org, workspace).await?;
            let mut listed = Vec::with_capacity(ids.len());
            for text in ids {
                let found = match Uuid::parse_str(text) {
                    Ok(id) => find(
                        &mut tx,
                        Tenant {
                            org_id: org,
                            workspace_id: workspace,
                        },
                        self.0,
                        id,
                    )
                    .await?
                    .map(|f| (id, f)),
                    Err(_) => None,
                };
                listed.push(found.map(|(id, f)| Listed {
                    path: self.named(workspace, id, f.owner),
                    name: f.name,
                }));
            }
            tx.commit().await?;
            Ok(listed)
        })
    }
}
