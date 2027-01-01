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
use krishiv_platform_access::foreign::{ForeignObject, check_catalog_setting};
use krishiv_platform_access::grant_read::principal_refs;
use krishiv_platform_access::grant_routes::principal_party;
use krishiv_platform_access::policy::read::applied;
use krishiv_platform_access::purge::direct_grants;
use krishiv_platform_access::read::{
    self, Read, lock_permissions, lock_principal, read_workspace_in,
};
use krishiv_platform_api::Caller;
use krishiv_platform_catalog::api::trash_gate::{Children, Need, Step, TrashGate, TrashRights};
use krishiv_platform_catalog::api::wire::SecurableKind;
use krishiv_platform_catalog::connections::Right;
use krishiv_platform_catalog::trash::BoxFuture;
use krishiv_platform_store::records::audit::PrincipalKind;
use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

/// The trash's gate over the caller's grants.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TrashGrants;

impl TrashGate for TrashGrants {
    fn check_setting(
        &self,
        name: &str,
        value: &str,
        connection: Option<&str>,
    ) -> Result<(), String> {
        check_catalog_setting(name, value, connection).map_err(|refused| refused.to_string())
    }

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

    /// Whether the caller has `need` on the last of `nodes`, which the access model has a word for.
    fn has(&self, need: Need, nodes: &[Node]) -> bool {
        let verb = match need {
            Need::See => {
                return matches!(
                    self.decide(nodes, Verb::Use),
                    Outcome::Allowed | Outcome::Denied
                );
            }
            Need::Use => Verb::Use,
            Need::Read => Verb::Read,
            Need::Run => Verb::Run,
            Need::Manage => Verb::Manage,
        };
        self.decide(nodes, verb) == Outcome::Allowed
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

    fn may_drop(&self, path: &[Step], foreign: bool) -> bool {
        self.decide(&nodes(self.workspace, path, foreign), Verb::Manage) == Outcome::Allowed
    }

    fn may_register(&self, id: Uuid, owner: Uuid) -> Right {
        let path = [
            self.root(),
            Node {
                kind: NodeKind::Connection,
                id: id.to_string(),
                owner: Some(owner),
            },
        ];
        match self.decide(&path, Verb::Create(NodeKind::ForeignCatalog)) {
            Outcome::Allowed => Right::Allowed,
            Outcome::Denied => Right::Denied,
            Outcome::Hidden | Outcome::Inactive(_) => Right::Hidden,
        }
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
        // The last step's kind has no word in the access model: `nodes` ends at what it lies in.
        let need = if nodes.len() <= path.len() {
            Need::Manage
        } else {
            need
        };
        self.has(need, &nodes)
    }

    fn may_foreign(&self, need: Need, catalog: &Step, schema: &str, table: Option<&str>) -> bool {
        let mut nodes = nodes(self.workspace, std::slice::from_ref(catalog), true);
        let mut object = ForeignObject {
            catalog: catalog.id,
            schema: schema.to_owned(),
            table: None,
        };
        nodes.push(Node {
            kind: NodeKind::Schema,
            id: object.object_id(),
            owner: None,
        });
        if let Some(table) = table {
            object.table = Some(table.to_owned());
            nodes.push(Node {
                kind: NodeKind::Table,
                id: object.object_id(),
                owner: None,
            });
        }
        self.has(need, &nodes)
    }

    fn children(&self, parent: &[Step], foreign: bool, kinds: &[SecurableKind]) -> Children {
        let parent = nodes(self.workspace, parent, foreign);
        let mut asked: Vec<(&'static str, Option<NodeKind>)> =
            kinds.iter().map(|k| (k.word(), node_kind(*k))).collect();
        if kinds.contains(&SecurableKind::Catalog) {
            asked.push(("foreign", Some(NodeKind::ForeignCatalog)));
        }
        let manages = self.decide(&parent, Verb::Manage) == Outcome::Allowed;
        let (mut whole, mut ids, mut some) = (Vec::new(), Vec::new(), false);
        for (word, kind) in &asked {
            let Some(kind) = kind else {
                // No grant can name one: `MANAGE` on the parent shows them all, as in `may`.
                if manages {
                    whole.push(*word);
                }
                continue;
            };
            match self.read.children(self.workspace, &parent, *kind) {
                read::Children::All => whole.push(*word),
                read::Children::Only { ids: held, .. } => {
                    some = true;
                    // A row whose id is no uuid is on nothing of the catalog.
                    ids.extend(held.iter().filter_map(|id| id.parse::<Uuid>().ok()));
                }
                read::Children::None => {}
            }
        }
        if whole.len() == asked.len() {
            Children::All
        } else if some || !whole.is_empty() {
            Children::Only {
                kinds: whole,
                ids,
                // What an agent owns gives it nothing (rule 8 of the decision), so those rows are not read.
                owner: (!self.read.subject.agent).then_some(self.read.subject.id),
            }
        } else {
            Children::None
        }
    }

    fn party(&self) -> (&str, PrincipalKind) {
        (&self.party.0, self.party.1)
    }
}

#[cfg(test)]
mod tests {
    use krishiv_platform_access::decision::{State, Subject};
    use krishiv_platform_access::read::{HeldGrant, Stamp};

    use super::*;

    const VIEWS: [SecurableKind; 2] = [SecurableKind::View, SecurableKind::Index];

    /// The rights of an active member who holds `held`, and the steps down to a schema of another owner.
    fn rights(held: impl Fn(Uuid, Uuid) -> Vec<(NodeKind, Uuid, Verb)>) -> (Rights, [Step; 2]) {
        let me = Uuid::from_u128(1);
        let [catalog, schema] = [2, 3].map(Uuid::from_u128);
        let owner = Uuid::from_u128(4);
        let rights = Rights {
            read: Read {
                subject: Subject {
                    id: me,
                    state: State::Active,
                    teams: Vec::new(),
                    org_admin: false,
                    member: true,
                    own_member: true,
                    roles: vec![(Role::Viewer, me)],
                    agent: false,
                    person: true,
                },
                live: true,
                rows: held(catalog, schema)
                    .into_iter()
                    .map(|(kind, id, verb)| HeldGrant {
                        kind,
                        id: id.to_string(),
                        verb,
                        grantee: me,
                        expires_at: None,
                        tag: None,
                    })
                    .collect(),
                holds_for: None,
                stamp: Stamp {
                    permissions: 1,
                    principal: 0,
                    principal_version: 0,
                },
            },
            workspace: Uuid::from_u128(5),
            party: (String::new(), PrincipalKind::Person),
        };
        let step = |kind, id| Step { kind, id, owner };
        let path = [
            step(SecurableKind::Catalog, catalog),
            step(SecurableKind::Schema, schema),
        ];
        (rights, path)
    }

    fn only(kinds: Vec<&'static str>, ids: Vec<Uuid>) -> Children {
        Children::Only {
            kinds,
            ids,
            owner: Some(Uuid::from_u128(1)),
        }
    }

    #[test]
    fn a_list_reads_the_kinds_and_rows_the_caller_can_see() {
        let view = Uuid::from_u128(6);
        let (some, path) = rights(|_, schema| {
            vec![
                (NodeKind::Schema, schema, Verb::Use),
                (NodeKind::View, view, Verb::Read),
            ]
        });
        assert_eq!(
            some.children(&path, false, &VIEWS),
            only(vec![], vec![view])
        );

        // `READ` on the schema shows every view, and no index: no grant names one.
        let (reads, path) = rights(|_, schema| {
            vec![
                (NodeKind::Schema, schema, Verb::Use),
                (NodeKind::Schema, schema, Verb::Read),
            ]
        });
        assert_eq!(
            reads.children(&path, false, &VIEWS),
            only(vec!["view"], vec![])
        );
        assert_eq!(reads.children(&path, false, &VIEWS[..1]), Children::All);
        assert_eq!(reads.children(&path, false, &VIEWS[1..]), Children::None);

        let (manages, path) = rights(|_, schema| {
            vec![
                (NodeKind::Schema, schema, Verb::Use),
                (NodeKind::Schema, schema, Verb::Manage),
            ]
        });
        assert_eq!(manages.children(&path, false, &VIEWS), Children::All);
    }

    #[test]
    fn a_list_for_an_agent_does_not_read_what_it_owns() {
        let view = Uuid::from_u128(6);
        let (mut agent, path) = rights(|_, schema| {
            vec![
                (NodeKind::Schema, schema, Verb::Use),
                (NodeKind::View, view, Verb::Read),
            ]
        });
        agent.read.subject.agent = true;
        agent.read.subject.person = false;
        assert_eq!(
            agent.children(&path, false, &VIEWS),
            Children::Only {
                kinds: vec![],
                ids: vec![view],
                owner: None,
            }
        );
    }

    #[test]
    fn a_foreign_catalog_is_dropped_by_a_grant_of_its_own_kind() {
        let (rights, path) = rights(|catalog, _| {
            vec![
                (NodeKind::ForeignCatalog, catalog, Verb::Use),
                (NodeKind::ForeignCatalog, catalog, Verb::Manage),
            ]
        });
        assert!(rights.may_drop(&path[..1], true));
        assert!(!rights.may_drop(&path[..1], false));
    }

    #[test]
    fn a_foreign_table_is_seen_by_grants_on_exact_names_with_use_above() {
        // `READ` on the object, and `USE` on its catalog unless `closed`.
        let see = |closed: bool, held: (&str, Option<&str>), asked: (&str, Option<&str>)| {
            let (mut rights, path) = rights(|catalog, _| {
                let open = (NodeKind::ForeignCatalog, catalog, Verb::Use);
                if closed { vec![] } else { vec![open] }
            });
            let (schema, table) = held;
            rights.read.rows.push(HeldGrant {
                kind: table.map_or(NodeKind::Schema, |_| NodeKind::Table),
                id: ForeignObject {
                    catalog: path[0].id,
                    schema: schema.to_owned(),
                    table: table.map(str::to_owned),
                }
                .object_id(),
                verb: Verb::Read,
                grantee: Uuid::from_u128(1),
                expires_at: None,
                tag: None,
            });
            rights.may_foreign(Need::See, &path[0], asked.0, asked.1)
        };
        // `READ` on a schema counts for its tables, and for no other schema's.
        assert!(see(false, ("a_b", None), ("a_b", Some("t"))));
        for other in ["axb", "A_b", "a_b/", "a"] {
            assert!(!see(false, ("a_b", None), (other, Some("t"))), "{other}");
        }
        assert!(!see(false, ("a/b", None), ("a%2Fb", Some("t"))));
        let table = ("s", Some("t"));
        assert!(see(false, table, table));
        assert!(!see(false, table, ("s", Some("t2"))));
        assert!(!see(false, table, ("s2", Some("t"))));
        // `USE` on the catalog flows to its schemas, as in every catalog. Without it nothing in it is there.
        assert!(see(false, table, ("s2", None)));
        assert!(!see(true, table, table));
        assert!(!see(true, ("s", None), ("s", None)));
    }

    #[test]
    fn a_catalog_is_registered_over_a_connection_by_its_own_right() {
        let connection = Uuid::from_u128(8);
        let owner = Uuid::from_u128(4);
        let of = |verbs: &[Verb]| {
            let verbs = verbs.to_vec();
            let (rights, _) = rights(move |_, _| {
                verbs
                    .iter()
                    .map(|verb| (NodeKind::Connection, connection, *verb))
                    .collect()
            });
            rights.may_register(connection, owner)
        };
        let create = Verb::Create(NodeKind::ForeignCatalog);
        assert_eq!(of(&[]), Right::Hidden);
        assert_eq!(of(&[Verb::Use]), Right::Denied);
        assert_eq!(of(&[Verb::Use, create]), Right::Allowed);
    }

    #[test]
    fn a_list_of_catalogs_asks_for_the_foreign_ones_by_their_own_kind() {
        let foreign = Uuid::from_u128(7);
        let (rights, _) = rights(|_, _| vec![(NodeKind::ForeignCatalog, foreign, Verb::Use)]);
        // The viewer role shows every catalog but a foreign one, which takes a grant of its own.
        assert_eq!(
            rights.children(&[], false, &[SecurableKind::Catalog]),
            only(vec!["catalog"], vec![foreign])
        );
    }
}
