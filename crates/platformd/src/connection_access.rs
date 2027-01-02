// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Connections in the access model. The rows are the catalog module's and the decisions are the access module's, two
//! modules that do not depend on each other, so this program joins them three times:
//!
//! - [`ConnectionGrants`] answers the connection routes' questions, over one read of the caller's grants in the
//!   route's own transaction;
//! - [`ConnectionResolver`] gives the public access check a connection's path;
//! - [`with_connections`] makes a connection an object of the grants routes, by its `con_…` id.
//!
//! **An organization admin** may see and manage every connection, and gets no right to a secret by it: the right to
//! read the secret that a connection holds, and to see the catalogs that use it, is asked without that role.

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
use krishiv_platform_catalog::api::trash_gate::Step;
use krishiv_platform_catalog::connections::store::{self as rows, ConnectionRow};
use krishiv_platform_catalog::connections::{
    ConnectionRights, Need, Right, RightsFuture, RightsView,
};
use krishiv_platform_catalog::context::store::Tenant;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{ConnectionId, PlatformId as _, names};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::trash_gate::node_kind;

fn node(id: Uuid, owner: Uuid) -> Node {
    Node {
        kind: Kind::Connection,
        id: id.to_string(),
        owner: Some(owner),
    }
}

/// The connection routes' rights over the caller's grants.
#[derive(Debug, Clone, Copy)]
pub struct ConnectionGrants;

impl ConnectionRights for ConnectionGrants {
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
    ) -> RightsFuture<'a, Box<dyn RightsView>> {
        Box::pin(async move {
            let full = read_workspace_in(tx, workspace_id, caller.principal_id).await?;
            let mut data = full.clone();
            data.subject.org_admin = false;
            let mut roles = data.clone();
            roles.rows.clear();
            Ok(Box::new(View {
                full,
                data,
                roles,
                workspace_id,
            }) as Box<dyn RightsView>)
        })
    }

    fn purge<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        org_id: Uuid,
        workspace_id: Uuid,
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
    /// The same without the organization admin role.
    data: Read,
    /// The same without the grants either: what the public access check decides the operations route on.
    roles: Read,
    workspace_id: Uuid,
}

impl View {
    fn right(&self, read: &Read, below: impl IntoIterator<Item = Node>, verb: Verb) -> Right {
        let path: Vec<Node> = std::iter::once(workspace_node(self.workspace_id))
            .chain(below)
            .collect();
        match read.decide(self.workspace_id, &path, verb).outcome {
            Outcome::Allowed => Right::Allowed,
            Outcome::Denied => Right::Denied,
            Outcome::Hidden | Outcome::Inactive(_) => Right::Hidden,
        }
    }

    /// A right to the secret at the end of the path, which the organization admin role does not give.
    fn on_secret(&self, path: &[Step], verb: Verb) -> Right {
        let below: Option<Vec<Node>> = path
            .iter()
            .map(|step| {
                node_kind(step.kind).map(|kind| Node {
                    kind,
                    id: step.id.to_string(),
                    owner: Some(step.owner),
                })
            })
            .collect();
        // A path that the access model cannot name, or an empty one, must not be decided on a node above the secret.
        match below {
            Some(below) if !below.is_empty() => self.right(&self.data, below, verb),
            _ => Right::Hidden,
        }
    }
}

impl RightsView for View {
    fn may_create(&self) -> bool {
        self.right(&self.full, [], Verb::Create(Kind::Connection)) == Right::Allowed
    }

    fn uses_workspace(&self) -> bool {
        self.right(&self.roles, [], Verb::Use) == Right::Allowed
    }

    fn connection(&self, id: Uuid, owner: Uuid, need: Need) -> Right {
        let verb = match need {
            Need::Use => Verb::Use,
            Need::Manage => Verb::Manage,
        };
        self.right(&self.full, [node(id, owner)], verb)
    }

    fn secret(&self, path: &[Step]) -> Right {
        self.on_secret(path, Verb::Read)
    }

    fn may_rotate(&self, path: &[Step]) -> Right {
        self.on_secret(path, Verb::Manage)
    }

    fn sees_catalog(&self, id: Uuid, owner: Uuid) -> bool {
        let catalog = Node {
            kind: Kind::ForeignCatalog,
            id: id.to_string(),
            owner: Some(owner),
        };
        self.right(&self.data, [catalog], Verb::Use) != Right::Hidden
    }
}

async fn read_row(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
    id: Uuid,
) -> Result<Option<ConnectionRow>, StoreError> {
    let mut tx = store.workspace(org, workspace).await?;
    let row = rows::get(
        &mut tx,
        Tenant {
            org_id: org,
            workspace_id: workspace,
        },
        id,
    )
    .await?;
    tx.commit().await?;
    Ok(row)
}

/// The id of the connection `name` names, or the nil id, which is no connection's: a name that names nothing is read
/// as one that does, so the two cost the same.
async fn id_named(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
    name: &str,
) -> Result<Uuid, StoreError> {
    if name.contains('\0') {
        return Ok(Uuid::nil());
    }
    let mut tx = store.workspace(org, workspace).await?;
    let tenant = Tenant {
        org_id: org,
        workspace_id: workspace,
    };
    let id = rows::id_of_name(&mut tx, tenant, &names::name_key(name)).await?;
    tx.commit().await?;
    Ok(id.unwrap_or_default())
}

/// The path of the connection a route names by `{con}`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ConnectionResolver;

impl Resolve for ConnectionResolver {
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
                .find(|(name, _)| name == "con")
                .and_then(|(_, value)| value.parse::<ConnectionId>().ok());
            let Some(id) = named else {
                return Ok(None);
            };
            let row = read_row(store, org, workspace, id.as_uuid()).await?;
            Ok(row.map(|row| vec![workspace_node(workspace), node(row.id, row.owner_id)]))
        })
    }
}

/// `routes` with the connections among their objects.
#[must_use]
pub fn with_connections(routes: GrantRoutes) -> GrantRoutes {
    routes.with(Kind::Connection, Arc::new(ConnectionObject))
}

/// The connections as objects of the grants routes.
struct ConnectionObject;

fn named(workspace: Uuid, row: &ConnectionRow) -> Vec<Named> {
    vec![
        workspace_named(workspace),
        Named {
            node: node(row.id, row.owner_id),
            wire: ConnectionId::from_uuid(row.id).to_string(),
        },
    ]
}

impl ObjectPath for ConnectionObject {
    fn is_id(&self, id: &str) -> bool {
        id.parse::<ConnectionId>().is_ok()
    }

    fn path<'a>(
        &'a self,
        store: &'a Store,
        org: Uuid,
        workspace: Uuid,
        id: &'a str,
    ) -> PathFuture<'a> {
        Box::pin(async move {
            let id = match id.parse::<ConnectionId>() {
                Ok(id) => id.as_uuid(),
                Err(_) => id_named(store, org, workspace, id).await?,
            };
            let row = read_row(store, org, workspace, id).await?;
            Ok(row.map(|row| named(workspace, &row)))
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
            for id in ids {
                let row = match Uuid::parse_str(id) {
                    Ok(id) => {
                        rows::get(
                            &mut tx,
                            Tenant {
                                org_id: org,
                                workspace_id: workspace,
                            },
                            id,
                        )
                        .await?
                    }
                    Err(_) => None,
                };
                listed.push(row.map(|row| Listed {
                    path: named(workspace, &row),
                    name: row.name,
                }));
            }
            tx.commit().await?;
            Ok(listed)
        })
    }
}
