// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Iceberg REST gate over ID1-6's grants (J6-E3): the caller sees a catalog, schema or table, and holds a
//! verb on it, as `krishiv_platform_access::decision::decide` answers for the object's path, over one read of the
//! caller's and its teams' grants in the workspace made for the request ([`read_workspace`]). It replaced the
//! admin-only stand-in: a workspace `admin` still sees and may everything (its `MANAGE` on the workspace flows),
//! a person with no grant on a table no longer sees it, and the `ETag` of a load covers the workspace's stored
//! permission version, so a grant or a revoke ends every `304`.
//!
//! **Paths.** Each object's path is built from the rows the routes already read: the workspace (its uuid), the
//! catalog (kind `foreign_catalog` for a catalog of kind `foreign`, else `catalog`), the schema, the table, each
//! with its id as `grants.object_id` and its `owner_id` (ownership is `MANAGE`, rule 4). The verbs map one to one
//! (`CREATE SCHEMA`/`CREATE TABLE` are the access model's `CREATE` of those kinds).
//!
//! **The organization admin role gives nothing here**: the decision's rule 6 (`USE` and `MANAGE` on every node of
//! the organization's workspaces) serves workspace management, and the role "gives no data right", so the view
//! decides as if the caller did not hold it.
//!
//! **Policies.** The row filters and column masks that apply to a read come from
//! [`krishiv_platform_access::policy::read`], for the same path. Nobody is above them: an admin or an owner is
//! excepted only through a team the policy names. What copies an object asks for every policy on it instead
//! ([`Gate::protected`]), whoever is excepted.
//!
//! **No view** when the caller does not see the workspace itself: not `active` (rule 1), no membership, role or
//! grant there, or the workspace is deleted or another organization's. The routes answer it as an absent
//! warehouse. A token's scope and workspace limit are the routes' own (`krishiv_platform_catalog::iceberg::cap`).

use krishiv_platform_access::decision::{Kind as NodeKind, Node, Outcome, Verb as AccessVerb};
use krishiv_platform_access::policy::dependents::{leaving, placed};
use krishiv_platform_access::policy::read::{applied, reaching};
use krishiv_platform_access::read::{Children as Held, Read, read_workspace};
use krishiv_platform_api::Caller;
use krishiv_platform_catalog::iceberg::error::IcebergError;
use krishiv_platform_catalog::iceberg::gate::{
    Children, Gate, Kind, MovedFuture, Object, PolicedFuture, Verb, View, ViewFuture,
};
use krishiv_platform_catalog::iceberg::store::CatalogRow;
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

/// The gate: reads the caller's grants in the workspace once per request.
#[derive(Debug, Clone)]
pub(crate) struct GrantGate {
    store: Store,
}

impl GrantGate {
    pub(crate) fn new(store: Store) -> Self {
        Self { store }
    }
}

impl Gate for GrantGate {
    fn view<'a>(&'a self, caller: &'a Caller, workspace_id: Uuid) -> ViewFuture<'a> {
        Box::pin(async move {
            let mut read = read_workspace(
                &self.store,
                caller.org_id,
                workspace_id,
                caller.principal_id,
            )
            .await?;
            // The organization admin has no data right: rule 6's `USE` and `MANAGE` on every node are for managing
            // the workspace (members, roles, grants), never for reading or dropping its tables. On this surface the
            // role counts for nothing; an organization admin sees what its own membership, roles, grants and
            // ownership give, as anyone else.
            read.subject.org_admin = false;
            let view = GrantView {
                read,
                workspace: workspace_id,
            };
            let root = [workspace_node(workspace_id)];
            Ok(view.visible(&root).then(|| Box::new(view) as Box<dyn View>))
        })
    }

    fn policed<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace_id: Uuid,
        object: Object<'a>,
    ) -> PolicedFuture<'a> {
        Box::pin(async move {
            let path = path(workspace_id, object);
            Ok(applied(tx, workspace_id, caller.principal_id, &path).await?)
        })
    }

    fn protected<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        workspace_id: Uuid,
        object: Object<'a>,
    ) -> PolicedFuture<'a> {
        Box::pin(async move {
            let path = path(workspace_id, object);
            Ok(reaching(tx, workspace_id, &path).await?)
        })
    }

    fn moving<'a>(&'a self, tx: &'a mut TenantTx, table: Uuid) -> PolicedFuture<'a> {
        Box::pin(async move { leaving(tx, table).await.map_err(|e| unmoved(&e)) })
    }

    fn moved<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        by: Uuid,
        table: Uuid,
        before: &'a [Uuid],
    ) -> MovedFuture<'a> {
        Box::pin(async move { placed(tx, by, table, before).await.map_err(|e| unmoved(&e)) })
    }
}

/// A move that is refused, or whose consequences the store did not take.
fn unmoved(error: &ApiError) -> IcebergError {
    if error.code() == ErrorCode::Conflict {
        IcebergError::Forbidden(error.message().to_owned())
    } else {
        IcebergError::Store(sqlx::Error::Protocol(
            "the policies on a moved table were not applied".to_owned(),
        ))
    }
}

/// The caller's grants in one workspace, as read for one request.
#[derive(Debug)]
struct GrantView {
    read: Read,
    workspace: Uuid,
}

impl GrantView {
    /// Whether the last node of `path` is visible: a decision on it is `Allowed` or `Denied`, never `Hidden` or
    /// `Inactive` (rule 7; the verb asked does not change visibility).
    fn visible(&self, path: &[Node]) -> bool {
        matches!(
            self.read
                .decide(self.workspace, path, AccessVerb::Use)
                .outcome,
            Outcome::Allowed | Outcome::Denied
        )
    }
}

/// The node every path starts at.
fn workspace_node(workspace: Uuid) -> Node {
    Node {
        kind: NodeKind::Workspace,
        id: workspace.to_string(),
        owner: None,
    }
}

/// The object's path from the workspace down.
pub(crate) fn path(workspace: Uuid, object: Object<'_>) -> Vec<Node> {
    let catalog = |row: &CatalogRow| Node {
        kind: if row.kind == "foreign" {
            NodeKind::ForeignCatalog
        } else {
            NodeKind::Catalog
        },
        id: row.id.to_string(),
        owner: Some(row.owner_id),
    };
    let node = |kind, id: Uuid, owner: Uuid| Node {
        kind,
        id: id.to_string(),
        owner: Some(owner),
    };
    let mut path = vec![workspace_node(workspace)];
    match object {
        Object::Catalog(row) => path.push(catalog(row)),
        Object::Schema { catalog: c, schema } => {
            path.push(catalog(c));
            path.push(node(NodeKind::Schema, schema.id, schema.owner_id));
        }
        Object::Table {
            catalog: c,
            schema,
            table,
        } => {
            path.push(catalog(c));
            path.push(node(NodeKind::Schema, schema.id, schema.owner_id));
            path.push(node(NodeKind::Table, table.id, table.owner_id));
        }
        Object::View {
            catalog: c,
            schema,
            view,
        } => {
            path.push(catalog(c));
            path.push(node(NodeKind::Schema, schema.id, schema.owner_id));
            path.push(node(NodeKind::View, view.id, view.owner_id));
        }
        Object::MetricView {
            catalog: c,
            schema,
            id,
            owner_id,
        } => {
            path.push(catalog(c));
            path.push(node(NodeKind::Schema, schema.id, schema.owner_id));
            path.push(node(NodeKind::MetricView, id, owner_id));
        }
    }
    path
}

/// The access model's verb of a route's verb.
fn access_verb(verb: Verb) -> AccessVerb {
    match verb {
        Verb::Use => AccessVerb::Use,
        Verb::Read => AccessVerb::Read,
        Verb::Write => AccessVerb::Write,
        Verb::Create(Kind::Schema) => AccessVerb::Create(NodeKind::Schema),
        Verb::Create(Kind::Table) => AccessVerb::Create(NodeKind::Table),
        Verb::Create(Kind::View) => AccessVerb::Create(NodeKind::View),
        Verb::Manage => AccessVerb::Manage,
    }
}

impl View for GrantView {
    fn sees(&self, object: Object<'_>) -> bool {
        self.visible(&path(self.workspace, object))
    }

    fn may(&self, verb: Verb, object: Object<'_>) -> bool {
        self.read
            .decide(
                self.workspace,
                &path(self.workspace, object),
                access_verb(verb),
            )
            .outcome
            == Outcome::Allowed
    }

    fn children(&self, parent: Object<'_>) -> Children {
        let kind = match parent {
            Object::Catalog(_) => NodeKind::Schema,
            Object::Schema { .. } => NodeKind::Table,
            Object::Table { .. } | Object::View { .. } | Object::MetricView { .. } => {
                return Children::None;
            }
        };
        self.below(parent, kind)
    }

    fn views(&self, schema: Object<'_>) -> Children {
        self.below(schema, NodeKind::View)
    }

    fn permission_version(&self) -> i64 {
        self.read.stamp.permissions
    }
}

impl GrantView {
    /// The objects of `kind` below `parent` that the caller may see.
    fn below(&self, parent: Object<'_>, kind: NodeKind) -> Children {
        let path = path(self.workspace, parent);
        match self.read.children(self.workspace, &path, kind) {
            Held::All => Children::All,
            Held::None => Children::None,
            // An id that is not a uuid names no row of these lists.
            Held::Only { ids, owner } => Children::Only {
                ids: ids.iter().filter_map(|id| id.parse().ok()).collect(),
                owner,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use krishiv_platform_access::decision::{Role, State, Subject};
    use krishiv_platform_access::read::{HeldGrant, Stamp};
    use krishiv_platform_catalog::iceberg::store::{SchemaRow, TableRow};

    use super::*;

    struct Rows {
        catalog: CatalogRow,
        schema: SchemaRow,
        table: TableRow,
    }

    fn rows(kind: &str) -> Rows {
        let owner = Uuid::new_v4();
        let catalog = CatalogRow {
            id: Uuid::new_v4(),
            name: "main".to_owned(),
            kind: kind.to_owned(),
            role: None,
            owner_id: owner,
        };
        let schema = SchemaRow {
            id: Uuid::new_v4(),
            catalog_id: catalog.id,
            name: "s".to_owned(),
            name_key: "s".to_owned(),
            owner_id: owner,
            personal_of: None,
            properties: std::collections::BTreeMap::new(),
        };
        let table = TableRow {
            id: Uuid::new_v4(),
            schema_id: schema.id,
            name: "t".to_owned(),
            name_key: "t".to_owned(),
            owner_id: owner,
            location: "s3://b/t".to_owned(),
            metadata_location: None,
            policy_version: 0,
            managed: true,
        };
        Rows {
            catalog,
            schema,
            table,
        }
    }

    fn view(
        me: Uuid,
        roles: Vec<(Role, Uuid)>,
        rows: Vec<(NodeKind, String, AccessVerb, Uuid)>,
    ) -> GrantView {
        GrantView {
            read: Read {
                subject: Subject {
                    id: me,
                    state: State::Active,
                    teams: Vec::new(),
                    org_admin: false,
                    member: true,
                    own_member: true,
                    roles,
                    agent: false,
                    person: true,
                },
                live: true,
                rows: rows
                    .into_iter()
                    .map(|(kind, id, verb, grantee)| HeldGrant {
                        kind,
                        id,
                        verb,
                        grantee,
                        expires_at: None,
                        tag: None,
                    })
                    .collect(),
                holds_for: None,
                stamp: Stamp {
                    permissions: 7,
                    principal: 0,
                    principal_version: 0,
                },
            },
            workspace: Uuid::new_v4(),
        }
    }

    #[test]
    fn a_member_with_use_above_and_read_on_the_table_sees_and_reads_it_only() {
        let me = Uuid::new_v4();
        let r = rows("managed");
        let v = view(
            me,
            vec![(Role::Viewer, me)],
            vec![
                (
                    NodeKind::Schema,
                    r.schema.id.to_string(),
                    AccessVerb::Use,
                    me,
                ),
                (
                    NodeKind::Table,
                    r.table.id.to_string(),
                    AccessVerb::Read,
                    me,
                ),
            ],
        );
        let table = Object::Table {
            catalog: &r.catalog,
            schema: &r.schema,
            table: &r.table,
        };
        assert!(v.sees(Object::Catalog(&r.catalog)));
        assert!(v.sees(table));
        assert!(v.may(Verb::Read, table));
        assert!(!v.may(Verb::Write, table));
        assert!(!v.may(
            Verb::Create(Kind::Table),
            Object::Schema {
                catalog: &r.catalog,
                schema: &r.schema,
            }
        ));
        assert_eq!(v.permission_version(), 7);

        // The same rows on another table give nothing on this one.
        let other = rows("managed");
        let hidden = Object::Table {
            catalog: &r.catalog,
            schema: &r.schema,
            table: &other.table,
        };
        assert!(!v.sees(hidden));
        assert!(!v.may(Verb::Read, hidden));
    }

    #[test]
    fn a_list_reads_the_granted_rows_or_all_or_none() {
        let me = Uuid::new_v4();
        let r = rows("managed");
        let catalog = || Object::Catalog(&r.catalog);
        let schema = || Object::Schema {
            catalog: &r.catalog,
            schema: &r.schema,
        };
        let used = (
            NodeKind::Schema,
            r.schema.id.to_string(),
            AccessVerb::Use,
            me,
        );
        let read = |id: String| (NodeKind::Table, id, AccessVerb::Read, me);

        // A row on the table, and one whose id names no row of the list.
        let v = view(
            me,
            vec![(Role::Viewer, me)],
            vec![
                used.clone(),
                read(r.table.id.to_string()),
                read("not a uuid".to_owned()),
            ],
        );
        assert_eq!(
            v.children(schema()),
            Children::Only {
                ids: vec![r.table.id],
                owner: Some(me),
            }
        );
        assert!(
            matches!(v.children(catalog()), Children::Only { ids, .. } if ids == [r.schema.id])
        );
        assert_eq!(
            v.children(Object::Table {
                catalog: &r.catalog,
                schema: &r.schema,
                table: &r.table,
            }),
            Children::None
        );

        // A right that flows down reads every row; no access to the workspace reads none.
        let flows = (
            NodeKind::Schema,
            r.schema.id.to_string(),
            AccessVerb::Read,
            me,
        );
        let v = view(me, vec![(Role::Viewer, me)], vec![used, flows]);
        assert_eq!(v.children(schema()), Children::All);
        let v = view(me, Vec::new(), Vec::new());
        assert_eq!(v.children(schema()), Children::None);
    }

    #[test]
    fn a_catalog_of_kind_foreign_is_a_foreign_catalog_node() {
        let me = Uuid::new_v4();
        let r = rows("foreign");
        // A `catalog` row on the id does not reach a node of kind `foreign_catalog`.
        let v = view(
            me,
            Vec::new(),
            vec![(
                NodeKind::Catalog,
                r.catalog.id.to_string(),
                AccessVerb::Use,
                me,
            )],
        );
        assert!(!v.sees(Object::Catalog(&r.catalog)));
        let v = view(
            me,
            Vec::new(),
            vec![(
                NodeKind::ForeignCatalog,
                r.catalog.id.to_string(),
                AccessVerb::Use,
                me,
            )],
        );
        assert!(v.sees(Object::Catalog(&r.catalog)));
    }
}
