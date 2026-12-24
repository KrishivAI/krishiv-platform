// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The caller's rights on the trash, as `krishiv_platform_access::decision::decide` answers over
//! one read of the caller's grants in the route's own transaction, after the locks that hold off a change of them
//! ([`lock_permissions`], [`lock_principal`]: decide and write in one transaction).
//!
//! **The organization admin role gives nothing here**, as at [`crate::grant_gate`]: it gives no data right, and an
//! undrop or a purge is about data.
//!
//! **Kinds the access model has no word for** (a registered model, an index): no grant can name one, so the right to
//! create or drop one is `MANAGE` on the schema or catalog it lies in.

use std::collections::BTreeMap;

use krishiv_platform_access::decision::{Kind as NodeKind, Node, Outcome, Role, Verb};
use krishiv_platform_access::grant_read::principal_refs;
use krishiv_platform_access::grant_routes::principal_party;
use krishiv_platform_access::policy::read::applied;
use krishiv_platform_access::purge::direct_grants;
use krishiv_platform_access::read::{Read, lock_permissions, lock_principal, read_workspace_in};
use krishiv_platform_api::Caller;
use krishiv_platform_catalog::api::trash_gate::{Need, Step, TrashGate, TrashRights};
use krishiv_platform_catalog::api::wire::SecurableKind;
use krishiv_platform_catalog::trash::BoxFuture;
use krishiv_platform_store::records::audit::PrincipalKind;
use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

/// The trash's gate over the caller's grants.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TrashGrants;

impl TrashGate for TrashGrants {
    fn rights<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
    ) -> BoxFuture<'a, Result<Option<Box<dyn TrashRights>>, StoreError>> {
        Box::pin(async move {
            lock_permissions(tx, workspace).await?;
            lock_principal(tx, caller.principal_id).await?;
            read_rights(tx, caller, workspace).await
        })
    }

    fn rights_unlocked<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
    ) -> BoxFuture<'a, Result<Option<Box<dyn TrashRights>>, StoreError>> {
        Box::pin(read_rights(tx, caller, workspace))
    }

    fn direct_grants<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
        ids: &'a [Uuid],
    ) -> BoxFuture<'a, Result<BTreeMap<Uuid, i64>, StoreError>> {
        Box::pin(direct_grants(tx, caller.org_id, workspace, ids))
    }

    fn policed<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
        path: &'a [Step],
        foreign: bool,
    ) -> BoxFuture<'a, Result<Vec<Uuid>, StoreError>> {
        Box::pin(async move {
            let nodes = nodes(workspace, path, foreign);
            applied(tx, workspace, caller.principal_id, &nodes).await
        })
    }

    fn names<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        ids: &'a [Uuid],
    ) -> BoxFuture<'a, Result<BTreeMap<Uuid, String>, StoreError>> {
        Box::pin(async move {
            let refs = principal_refs(tx, &ids.iter().copied().collect()).await?;
            Ok(refs
                .into_iter()
                .filter_map(|(id, principal)| Some((id, principal.name?)))
                .collect())
        })
    }
}

/// The caller's rights in `workspace`, read in `tx`; `None` when the caller does not see it.
async fn read_rights(
    tx: &mut TenantTx,
    caller: &Caller,
    workspace: Uuid,
) -> Result<Option<Box<dyn TrashRights>>, StoreError> {
    let mut read = read_workspace_in(tx, workspace, caller.principal_id).await?;
    read.subject.org_admin = false;
    let party = principal_party(tx, caller.principal_id)
        .await
        .map_err(|_| StoreError::Refused("the caller's principal was not read".to_owned()))?;
    let rights = Rights {
        read,
        workspace,
        party,
    };
    let sees = matches!(
        rights.decide(&[rights.root()], Verb::Use),
        Outcome::Allowed | Outcome::Denied
    );
    Ok(sees.then(|| Box::new(rights) as Box<dyn TrashRights>))
}

struct Rights {
    read: Read,
    workspace: Uuid,
    party: (String, PrincipalKind),
}

/// The access model's kind of a catalog's, or `None` for one it has no word for.
pub(crate) fn node_kind(kind: SecurableKind) -> Option<NodeKind> {
    Some(match kind {
        SecurableKind::Catalog => NodeKind::Catalog,
        SecurableKind::Schema => NodeKind::Schema,
        SecurableKind::Table => NodeKind::Table,
        SecurableKind::View => NodeKind::View,
        SecurableKind::MetricView => NodeKind::MetricView,
        SecurableKind::MaterializedView => NodeKind::MaterializedView,
        SecurableKind::StreamingTable => NodeKind::StreamingTable,
        SecurableKind::Function => NodeKind::Function,
        SecurableKind::Volume => NodeKind::Volume,
        SecurableKind::Secret => NodeKind::Secret,
        SecurableKind::RegisteredModel
        | SecurableKind::Index
        | SecurableKind::Model
        | SecurableKind::McpService
        | SecurableKind::Space => return None,
    })
}

fn root(workspace: Uuid) -> Node {
    Node {
        kind: NodeKind::Workspace,
        id: workspace.to_string(),
        owner: None,
    }
}

/// The nodes from the workspace down `steps`, without a last step whose kind the access model does not know;
/// `foreign` says the catalog is a foreign one.
fn nodes(workspace: Uuid, steps: &[Step], foreign: bool) -> Vec<Node> {
    let mut nodes: Vec<Node> = std::iter::once(root(workspace))
        .chain(steps.iter().map_while(|step| {
            node_kind(step.kind).map(|kind| Node {
                kind,
                id: step.id.to_string(),
                owner: Some(step.owner),
            })
        }))
        .collect();
    if foreign && let Some(catalog) = nodes.get_mut(1) {
        catalog.kind = NodeKind::ForeignCatalog;
    }
    nodes
}

impl Rights {
    fn root(&self) -> Node {
        root(self.workspace)
    }

    fn decide(&self, path: &[Node], verb: Verb) -> Outcome {
        self.read.decide(self.workspace, path, verb).outcome
    }

    /// The nodes from the workspace down `steps`, without a last step whose kind the access model does not know.
    fn path(&self, steps: &[Step]) -> Vec<Node> {
        nodes(self.workspace, steps, false)
    }
}

impl TrashRights for Rights {
    fn admin(&self) -> bool {
        self.read
            .subject
            .roles
            .iter()
            .any(|(role, _)| *role == Role::Admin)
            && self.decide(&[self.root()], Verb::Manage) == Outcome::Allowed
    }

    fn may_drop(&self, path: &[Step]) -> bool {
        self.decide(&self.path(path), Verb::Manage) == Outcome::Allowed
    }

    fn may_create(&self, parent: &[Step], kind: SecurableKind) -> bool {
        let verb = node_kind(kind).map_or(Verb::Manage, Verb::Create);
        self.decide(&self.path(parent), verb) == Outcome::Allowed
    }

    fn may_branch(&self) -> bool {
        self.decide(&[self.root()], Verb::Create(NodeKind::Branch)) == Outcome::Allowed
    }

    fn may(&self, need: Need, path: &[Step], foreign: bool) -> bool {
        let nodes = nodes(self.workspace, path, foreign);
        let verb = match need {
            // The last step's kind has no word in the access model: `nodes` ends at what it lies in.
            _ if nodes.len() <= path.len() => Verb::Manage,
            Need::See => {
                return matches!(
                    self.decide(&nodes, Verb::Use),
                    Outcome::Allowed | Outcome::Denied
                );
            }
            Need::Read => Verb::Read,
            Need::Run => Verb::Run,
            Need::Manage => Verb::Manage,
        };
        self.decide(&nodes, verb) == Outcome::Allowed
    }

    fn party(&self) -> (&str, PrincipalKind) {
        (&self.party.0, self.party.1)
    }
}
