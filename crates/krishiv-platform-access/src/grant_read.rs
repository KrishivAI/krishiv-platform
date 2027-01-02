// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The answer of `GET /api/v1/w/{ws}/grants?object=&grantee=` (its row "`GET
//! /api/v1/w/{ws}/grants?object=<kind>/<id>&grantee=`"), which `POST …/grants` also answers after a change.
//!
//! **The rows**, for an object whose path the caller resolved ([`Named`], from the workspace down):
//! - `direct`: the object's own `grants` rows;
//! - `inherited_from`: the rows of a node above whose verb flows down to the object's kind ([`Kind::takes`]:
//!   `CREATE` and `RUN CODE` never flow), so a parent grant that does not reach the object is not shown;
//!   A `READ` on a governed tag that the object or a node above carries is shown so too, as `tag/<tag_…>` or
//!   `tag/<tag_…>=<value>`: it gives `READ` as a row on the carrier would, and nothing for a tag on a column. The
//!   `READ` on a tag is shown on each of its values;
//! - `role`: what a workspace role bound to a principal or team gives on the object's kind ([`Role::gives`]; the
//!   admin's is `MANAGE`).
//!
//! **Warnings**, about the grantees of direct rows: `already_inherited` when an inherited row of the same grantee
//! gives the verb (the same verb, or `MANAGE` but for `WRITE` under a foreign catalog, rule 3's first exception);
//! `parent_not_visible` when the grantee lacks `USE` on the node above the object (rule 5: the grant gives nothing);
//! for a tag and its values that node is the workspace.
//!
//! **Who sees what** ([`Viewer`]): a caller with `MANAGE` on the object sees every row and warning; any other
//! caller who sees the object only the rows and warnings whose grantee is the caller or one of its teams, and the
//! owner. `grantee=` keeps the rows and warnings of that principal and its teams, and the owner only when it is
//! the owner; for a caller without `MANAGE` who asks about somebody else it keeps those of that principal alone, so
//! the answer says nothing about that principal's teams. The route's handler decides `404` for a caller who cannot
//! see the object, before this read.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::{
    PersonId, PlatformId, PrincipalKind, PrincipalRef, ServicePrincipalId, TagId, TeamId,
};
use uuid::Uuid;

use crate::decision::{Kind, Node, Outcome, Role, Verb, a_row_reaches};
use crate::grants::{Grant, GrantSource, GrantWarning, GrantWarningCode, ObjectGrants};
use crate::read::decide_many;
use crate::write::time_text;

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

/// A grant row as read.
struct Row {
    /// The index of its node in the path.
    at: usize,
    verb: Verb,
    grantee: Uuid,
    /// Its end, in microseconds since the epoch; `None` for a grant without one.
    ends: Option<i64>,
}

/// Whether a grant that ends at `this` is there at least as long as one that ends at `other` (`None`: no end).
fn ends_no_earlier(this: Option<i64>, other: Option<i64>) -> bool {
    match (this, other) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(this), Some(other)) => this >= other,
    }
}

/// Reads the rows of every node of `path` (module doc), in `tx`.
async fn rows(tx: &mut TenantTx, workspace: Uuid, path: &[Named]) -> Result<Vec<Row>, StoreError> {
    let types: Vec<&str> = path.iter().map(|n| n.node.kind.word()).collect();
    let ids: Vec<&str> = path.iter().map(|n| n.node.id.as_str()).collect();
    let read: Vec<(String, String, String, String, Uuid, Option<i64>)> = sqlx::query_as(
        "SELECT object_type, object_id, verb, kind, grantee_id, \
         (extract(epoch FROM expires_at) * 1000000)::bigint FROM grants \
         WHERE workspace_id = $1 AND (object_type, object_id) IN (SELECT * FROM unnest($2::text[], $3::text[])) \
         ORDER BY grantee_id, verb, kind",
    )
    .bind(workspace)
    .bind(&types)
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    read.into_iter()
        .map(|(object_type, object_id, verb, kind, grantee, ends)| {
            let at = path
                .iter()
                .position(|n| n.node.kind.word() == object_type && n.node.id == object_id)
                .ok_or_else(|| {
                    StoreError::Schema(format!("a grant row off the path: {object_type}"))
                })?;
            let verb = Verb::from_columns(&verb, &kind)
                .ok_or_else(|| StoreError::Schema(format!("a grant verb: {verb} {kind}")))?;
            Ok(Row {
                at,
                verb,
                grantee,
                ends,
            })
        })
        .collect()
}

/// The `READ` rows on the tags that the nodes of `path` carry, each at its carrier, with the tag's name as a source.
async fn tag_rows(
    tx: &mut TenantTx,
    workspace: Uuid,
    path: &[Named],
) -> Result<Vec<(Row, String)>, StoreError> {
    let types: Vec<&str> = path.iter().map(|n| n.node.kind.word()).collect();
    let ids: Vec<&str> = path.iter().map(|n| n.node.id.as_str()).collect();
    let read: Vec<(String, String, Uuid, String, Uuid, Option<i64>)> = sqlx::query_as(
        "SELECT a.object_type, a.object_id, a.tag_id, g.object_id, g.grantee_id, \
         (extract(epoch FROM g.expires_at) * 1000000)::bigint \
         FROM tag_assignments a JOIN grants g ON g.workspace_id = a.workspace_id AND g.object_type = 'tag' \
           AND g.verb = 'READ' AND g.object_id IN (a.tag_id::text, a.tag_id::text || '=' || a.value) \
         WHERE a.workspace_id = $1 AND a.column_name = '' \
           AND (a.object_type, a.object_id) IN (SELECT * FROM unnest($2::text[], $3::text[])) \
         ORDER BY g.grantee_id, g.object_id",
    )
    .bind(workspace)
    .bind(&types)
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    read.into_iter()
        .map(|(object_type, object_id, tag, on, grantee, ends)| {
            let at = path
                .iter()
                .position(|n| n.node.kind.word() == object_type && n.node.id == object_id)
                .ok_or_else(|| {
                    StoreError::Schema(format!("a tag assignment off the path: {object_type}"))
                })?;
            let value = on.split_once('=').map_or("", |(_, value)| value);
            let sep = if value.is_empty() { "" } else { "=" };
            let row = Row {
                at,
                verb: Verb::Read,
                grantee,
                ends,
            };
            let source = format!("{}/{}{sep}{value}", Kind::Tag.word(), TagId::from_uuid(tag));
            Ok((row, source))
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

/// The active teams `principal` is in, none for an agent: those whose rows count for it.
///
/// # Errors
/// The read's.
pub async fn teams_of(tx: &mut TenantTx, principal: Uuid) -> Result<Vec<Uuid>, StoreError> {
    let read: Vec<(Uuid,)> = sqlx::query_as("SELECT team_id FROM active_teams_of($1)")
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

/// The grants of `path`'s last node as `viewer` may see them, `grantee` (with its teams, when `viewer` may know
/// them) only when given.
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
    let tagged = tag_rows(tx, workspace, path).await?;
    let bindings = bindings(tx, workspace).await?;

    let filter = match grantee {
        Some(g) => {
            let mut set = BTreeSet::from([g]);
            if viewer.manage || viewer.own.contains(&g) {
                set.extend(teams_of(tx, g).await?);
            }
            Some(set)
        }
        None => None,
    };
    let shown = |g: Uuid| {
        (viewer.manage || viewer.own.contains(&g)) && filter.as_ref().is_none_or(|f| f.contains(&g))
    };

    // (grantee, verb, source, end) in the answer's order: direct, inherited from the nearest node, roles.
    let mut items: Vec<(Uuid, Verb, GrantSource, Option<i64>)> = Vec::new();
    for row in rows.iter().filter(|r| r.at == last) {
        items.push((row.grantee, row.verb, GrantSource::Direct, row.ends));
    }
    let mut inherited: Vec<&Row> = Vec::new();
    let nodes: Vec<Node> = path.iter().map(|n| n.node.clone()).collect();
    for at in (0..=last).rev() {
        for row in rows.iter().filter(|r| r.at == at && at < last) {
            // `READ` does not flow to the kind tag, but one on a tag covers each of its values.
            let of_value = path[at].node.kind == Kind::Tag && row.verb == Verb::Read;
            if of_value || a_row_reaches(&nodes, at, last, row.verb) {
                inherited.push(row);
                let source = GrantSource::InheritedFrom(path[at].object());
                items.push((row.grantee, row.verb, source, row.ends));
            }
        }
        for (row, tag) in tagged.iter().filter(|(r, _)| r.at == at) {
            if a_row_reaches(&nodes, at, last, row.verb) {
                inherited.push(row);
                let source = GrantSource::InheritedFrom(tag.clone());
                items.push((row.grantee, row.verb, source, row.ends));
            }
        }
    }
    for &(g, role) in &bindings {
        for verb in verbs().filter(|v| role.gives(*v, kind)) {
            items.push((g, verb, GrantSource::Role(role.word().to_owned()), None));
        }
    }

    let mut warnings: Vec<(GrantWarningCode, Uuid)> = Vec::new();
    let direct: Vec<&Row> = rows.iter().filter(|r| r.at == last).collect();
    let mut already = BTreeSet::new();
    for row in &direct {
        // A parent's grant that ends before this one does not make it useless.
        if inherited.iter().any(|parent| {
            parent.grantee == row.grantee
                && covers(path, parent.verb, row.verb)
                && ends_no_earlier(parent.ends, row.ends)
        }) && already.insert(row.grantee)
        {
            warnings.push((GrantWarningCode::AlreadyInherited, row.grantee));
        }
    }
    if last > 0 {
        // The grant on a value gives the same without a right on the tag above it.
        let mut above = if kind == Kind::Tag { 1 } else { last };
        // Nor are volumes and folders entered with `USE`: what has to be seen is the object above them.
        while above > 0 && matches!(path[above - 1].node.kind, Kind::Volume | Kind::VolumePath) {
            above -= 1;
        }
        let parent: Vec<Node> = path[..above].iter().map(|n| n.node.clone()).collect();
        let grantees: BTreeSet<Uuid> = direct
            .iter()
            .map(|row| row.grantee)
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
        .map(|(g, ..)| *g)
        .filter(|g| shown(*g))
        .collect();
    named.extend(owner);
    let refs = principal_refs(tx, &named).await?;

    let items = items
        .into_iter()
        .filter(|(g, ..)| shown(*g))
        .filter_map(|(g, verb, source, ends)| {
            let (verb, kind) = wire(verb);
            refs.get(&g).map(|grantee| {
                Ok(Grant {
                    grantee: grantee.clone(),
                    verb,
                    kind,
                    source,
                    expires_at: ends.map(time_text).transpose()?,
                })
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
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
