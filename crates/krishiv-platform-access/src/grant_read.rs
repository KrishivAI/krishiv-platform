// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The answer of `GET /api/v1/w/{ws}/grants?object=&grantee=` (its row "`GET
//! /api/v1/w/{ws}/grants?object=<kind>/<id>&grantee=`"), which `POST …/grants` also answers after a change.
//!
//! **The rows**, for an object whose path the caller resolved ([`Named`], from the workspace down):
//! - `direct`: the object's own `grants` rows;
//! - `inherited_from`: the rows of a node above whose verb flows down to the object's kind ([`Kind::takes`]:
//!   `CREATE` and `RUN CODE` never flow), so a parent grant that does not reach the object is not shown;
//! - `role`: what a workspace role bound to a principal or team gives on the object's kind ([`Role::gives`]; the
//!   admin's is `MANAGE`).
//!
//! **Warnings**, about the grantees of direct rows: `already_inherited` when an inherited row of the same grantee
//! gives the verb (the same verb, or `MANAGE` but for `WRITE` under a foreign catalog, rule 3's first exception);
//! `parent_not_visible` when the grantee lacks `USE` on the node above the object (rule 5: the grant gives nothing).
//!
//! **Who sees what** ([`Viewer`]): a caller with `MANAGE` on the object sees every row and warning; any other
//! caller who sees the object only the rows and warnings whose grantee is the caller or one of its teams, and the
//! owner. `grantee=` keeps the rows and warnings of that principal and its teams, and the owner only when it is
//! the owner. The route's handler decides `404` for a caller who cannot see the object, before this read.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{
    PersonId, PlatformId, PrincipalKind, PrincipalRef, ServicePrincipalId, TeamId,
};
use uuid::Uuid;

use crate::decision::{Kind, Node, Outcome, Role, Verb, a_row_reaches};
use crate::grants::{Grant, GrantSource, GrantWarning, GrantWarningCode, ObjectGrants};
use crate::read::decide_many;

/// A node of an object's path with its wire id (`<kind>/<id>` names it as `kind.word()/wire`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    /// The node, as the decision and `grants.object_id` name it.
    pub node: Node,
    /// Its id on the wire (`ws_…` for the workspace).
    pub wire: String,
}

impl Named {
    /// `<kind>/<wire id>`.
    #[must_use]
    pub fn object(&self) -> String {
        format!("{}/{}", self.node.kind.word(), self.wire)
    }
}

/// Whose rows the answer shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewer {
    /// The caller holds `MANAGE` on the object: every row.
    pub manage: bool,
    /// The caller and its teams: the rows of these grantees when it does not manage the object.
    pub own: BTreeSet<Uuid>,
}

/// Every verb a role or a grant row can name, in the answer's order.
fn verbs() -> impl Iterator<Item = Verb> {
    [Verb::Use, Verb::Read, Verb::Write, Verb::Run, Verb::RunCode]
        .into_iter()
        .chain(Kind::ALL.into_iter().map(Verb::Create))
        .chain(std::iter::once(Verb::Manage))
}

/// The wire word and `CREATE` kind of a verb.
fn wire(verb: Verb) -> (String, String) {
    let (word, kind) = verb.columns();
    (word.to_owned(), kind.to_owned())
}

/// A grant row as read: the index of its node in the path, its verb and its grantee.
type Row = (usize, Verb, Uuid);

/// Reads the rows of every node of `path` (module doc), in `tx`.
async fn rows(tx: &mut TenantTx, workspace: Uuid, path: &[Named]) -> Result<Vec<Row>, StoreError> {
    let types: Vec<&str> = path.iter().map(|n| n.node.kind.word()).collect();
    let ids: Vec<&str> = path.iter().map(|n| n.node.id.as_str()).collect();
    let read: Vec<(String, String, String, String, Uuid)> = sqlx::query_as(
        "SELECT object_type, object_id, verb, kind, grantee_id FROM grants \
         WHERE workspace_id = $1 AND (object_type, object_id) IN (SELECT * FROM unnest($2::text[], $3::text[])) \
         ORDER BY grantee_id, verb, kind",
    )
    .bind(workspace)
    .bind(&types)
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    read.into_iter()
        .map(|(object_type, object_id, verb, kind, grantee)| {
            let at = path
                .iter()
                .position(|n| n.node.kind.word() == object_type && n.node.id == object_id)
                .ok_or_else(|| {
                    StoreError::Schema(format!("a grant row off the path: {object_type}"))
                })?;
            let verb = Verb::from_columns(&verb, &kind)
                .ok_or_else(|| StoreError::Schema(format!("a grant verb: {verb} {kind}")))?;
            Ok((at, verb, grantee))
        })
        .collect()
}

/// The role bindings of the workspace: (principal or team, role).
async fn bindings(tx: &mut TenantTx, workspace: Uuid) -> Result<Vec<(Uuid, Role)>, StoreError> {
    let read: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT principal_id, role FROM role_bindings WHERE workspace_id = $1 ORDER BY principal_id, role",
    )
    .bind(workspace)
    .fetch_all(&mut **tx)
    .await?;
    read.into_iter()
        .map(|(id, role)| {
            let role = match role.as_str() {
                "viewer" => Role::Viewer,
                "operator" => Role::Operator,
                "admin" => Role::Admin,
                other => return Err(StoreError::Schema(format!("a role: {other}"))),
            };
            Ok((id, role))
        })
        .collect()
}

/// The teams `principal` is in.
///
/// # Errors
/// The read's.
pub async fn teams_of(tx: &mut TenantTx, principal: Uuid) -> Result<Vec<Uuid>, StoreError> {
    let read: Vec<(Uuid,)> =
        sqlx::query_as("SELECT team_id FROM team_members WHERE principal_id = $1")
            .bind(principal)
            .fetch_all(&mut **tx)
            .await?;
    Ok(read.into_iter().map(|(t,)| t).collect())
}

/// The principals of `ids` as answers name them; an id with no row is left out.
///
/// # Errors
/// The read's; [`StoreError::Schema`] for a kind this module does not know.
pub async fn principal_refs(
    tx: &mut TenantTx,
    ids: &BTreeSet<Uuid>,
) -> Result<BTreeMap<Uuid, PrincipalRef>, StoreError> {
    let ids: Vec<Uuid> = ids.iter().copied().collect();
    let read: Vec<(Uuid, String, String)> =
        sqlx::query_as("SELECT id, kind, name FROM principals WHERE id = ANY($1)")
            .bind(&ids)
            .fetch_all(&mut **tx)
            .await?;
    read.into_iter()
        .map(|(id, kind, name)| {
            let (kind, wire) = match kind.as_str() {
                "person" => (PrincipalKind::Person, PersonId::from_uuid(id).to_string()),
                "team" => (PrincipalKind::Team, TeamId::from_uuid(id).to_string()),
                // An agent's principal is a service principal on the wire (`sp_…`), its kind its own.
                "service" => (
                    PrincipalKind::ServicePrincipal,
                    ServicePrincipalId::from_uuid(id).to_string(),
                ),
                "agent" => (
                    PrincipalKind::Agent,
                    ServicePrincipalId::from_uuid(id).to_string(),
                ),
                other => return Err(StoreError::Schema(format!("a principal kind: {other}"))),
            };
            Ok((
                id,
                PrincipalRef {
                    kind,
                    id: wire,
                    name: Some(name),
                },
            ))
        })
        .collect()
}

/// Whether an inherited `verb` covers `asked` on `path`'s object (rule 3: `MANAGE` covers every verb but `WRITE`
/// under a foreign catalog; `RUN CODE` never flows, so never reaches here).
fn covers(path: &[Named], inherited: Verb, asked: Verb) -> bool {
    inherited == asked
        || (inherited == Verb::Manage
            && !(asked == Verb::Write && path.iter().any(|n| n.node.kind == Kind::ForeignCatalog)))
}

/// The grants of `path`'s last node as `viewer` may see them, `grantee` (with its teams) only when given.
///
/// # Errors
/// The store's reads; [`StoreError::Schema`] for a stored verb, role or kind this module does not know.
pub async fn object_grants(
    store: &Store,
    tx: &mut TenantTx,
    org: Uuid,
    workspace: Uuid,
    path: &[Named],
    viewer: &Viewer,
    grantee: Option<Uuid>,
) -> Result<ObjectGrants, StoreError> {
    let Some(object) = path.last() else {
        return Ok(ObjectGrants {
            owner: None,
            items: Vec::new(),
            warnings: Vec::new(),
        });
    };
    let last = path.len() - 1;
    let kind = object.node.kind;
    let rows = rows(tx, workspace, path).await?;
    let bindings = bindings(tx, workspace).await?;

    let filter = match grantee {
        Some(g) => {
            let mut set: BTreeSet<Uuid> = teams_of(tx, g).await?.into_iter().collect();
            set.insert(g);
            Some(set)
        }
        None => None,
    };
    let shown = |g: Uuid| {
        (viewer.manage || viewer.own.contains(&g)) && filter.as_ref().is_none_or(|f| f.contains(&g))
    };

    // (grantee, verb, source) in the answer's order: direct, inherited from the nearest node, roles.
    let mut items: Vec<(Uuid, Verb, GrantSource)> = Vec::new();
    for &(_, verb, g) in rows.iter().filter(|(at, _, _)| *at == last) {
        items.push((g, verb, GrantSource::Direct));
    }
    let mut inherited: Vec<(Uuid, Verb)> = Vec::new();
    let nodes: Vec<Node> = path.iter().map(|n| n.node.clone()).collect();
    for at in (0..last).rev() {
        for &(_, verb, g) in rows.iter().filter(|(row_at, _, _)| *row_at == at) {
            if a_row_reaches(&nodes, at, last, verb) {
                inherited.push((g, verb));
                items.push((g, verb, GrantSource::InheritedFrom(path[at].object())));
            }
        }
    }
    for &(g, role) in &bindings {
        for verb in verbs().filter(|v| role.gives(*v, kind)) {
            items.push((g, verb, GrantSource::Role(role.word().to_owned())));
        }
    }

    let mut warnings: Vec<(GrantWarningCode, Uuid)> = Vec::new();
    let direct: Vec<(Uuid, Verb)> = rows
        .iter()
        .filter(|(at, _, _)| *at == last)
        .map(|&(_, verb, g)| (g, verb))
        .collect();
    let mut already = BTreeSet::new();
    for &(g, verb) in &direct {
        if inherited
            .iter()
            .any(|&(ig, iv)| ig == g && covers(path, iv, verb))
            && already.insert(g)
        {
            warnings.push((GrantWarningCode::AlreadyInherited, g));
        }
    }
    if last > 0 {
        let parent: Vec<Node> = path[..last].iter().map(|n| n.node.clone()).collect();
        let grantees: BTreeSet<Uuid> = direct
            .iter()
            .map(|&(g, _)| g)
            .filter(|g| shown(*g))
            .collect();
        for g in grantees {
            let decided =
                decide_many(store, org, workspace, g, Verb::Use, &[parent.as_slice()]).await?;
            if decided
                .first()
                .is_none_or(|d| d.outcome != Outcome::Allowed)
            {
                warnings.push((GrantWarningCode::ParentNotVisible, g));
            }
        }
    }

    let owner = object.node.owner.filter(|o| match &filter {
        Some(f) => f.contains(o),
        None => true,
    });
    let mut named: BTreeSet<Uuid> = items
        .iter()
        .map(|(g, _, _)| *g)
        .filter(|g| shown(*g))
        .collect();
    named.extend(owner);
    let refs = principal_refs(tx, &named).await?;

    let items = items
        .into_iter()
        .filter(|(g, _, _)| shown(*g))
        .filter_map(|(g, verb, source)| {
            let (verb, kind) = wire(verb);
            refs.get(&g).map(|grantee| Grant {
                grantee: grantee.clone(),
                verb,
                kind,
                source,
            })
        })
        .collect();
    let warnings = warnings
        .into_iter()
        .filter(|(_, g)| shown(*g))
        .filter_map(|(code, g)| {
            refs.get(&g).map(|grantee| GrantWarning {
                code,
                grantee: grantee.clone(),
            })
        })
        .collect();
    Ok(ObjectGrants {
        owner: owner.and_then(|o| refs.get(&o).cloned()),
        items,
        warnings,
    })
}
