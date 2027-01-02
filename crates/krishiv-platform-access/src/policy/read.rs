// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a workspace's policies ask of one principal's read of one object: the tags on the object, on what it is in
//! and on its columns, the policies of those tags, and the principal's teams, read in one transaction and given to
//! [`applying`] and [`combine`].

use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;

use crate::decision::Node;
use crate::grant_read::teams_of;
use crate::policy::blocks;
use crate::policy::expression::Kind;
use crate::policy::{Applied, Carried, On, Outcome, Policy, Refused, applying, combine};
use krishiv_platform_store::{StoreError, TenantTx};

/// `(id, tag, value, kind, expression, except_team_ids)`.
type PolicyRow = (Uuid, Uuid, Option<String>, String, String, Vec<Uuid>);

/// What the decision takes, as read for one principal and one object.
#[derive(Default)]
struct Facts {
    carried: Vec<Carried>,
    policies: Vec<Policy>,
    teams: BTreeSet<Uuid>,
    /// The names of `teams`.
    groups: Vec<String>,
}

/// `principal`'s [`Outcome`] for a read of the last object of `path`, which runs from the workspace down. A block on a
/// pipeline's view that holds for the principal ([`super::blocks`]) denies it.
///
/// # Errors
/// The reads'; [`StoreError::Schema`] for a kind of policy this version does not know, so that a policy is never
/// passed over.
pub async fn decide(
    tx: &mut TenantTx,
    workspace: Uuid,
    principal: Uuid,
    path: &[Node],
) -> Result<Outcome, StoreError> {
    if let Some(policy) = blocked(tx, workspace, principal, path).await?.first() {
        return Ok(Outcome::Deny(Refused::Blocked { policy: *policy }));
    }
    let f = facts(tx, workspace, principal, path).await?;
    Ok(combine(
        &applying(&f.carried, &f.policies, &f.teams),
        &f.groups,
    ))
}

/// The ids of the policies that apply to `principal`'s read of the last object of `path`, those that block it among
/// them, in order: none when the object is read as it is. For a reader that cannot apply a policy, and so refuses the read.
///
/// # Errors
/// As [`decide`].
pub async fn applied(
    tx: &mut TenantTx,
    workspace: Uuid,
    principal: Uuid,
    path: &[Node],
) -> Result<Vec<Uuid>, StoreError> {
    let mut all = blocked(tx, workspace, principal, path).await?;
    all.extend(unblocked(tx, workspace, principal, path).await?);
    Ok(all.into_iter().collect())
}

/// [`applied`] without the blocks.
async fn unblocked(
    tx: &mut TenantTx,
    workspace: Uuid,
    principal: Uuid,
    path: &[Node],
) -> Result<BTreeSet<Uuid>, StoreError> {
    let f = facts(tx, workspace, principal, path).await?;
    Ok(ids(&applying(&f.carried, &f.policies, &f.teams)))
}

/// The policies whose block on the table at the end of `path` holds for `principal`: each open one, but for a reader of
/// all rows and columns of its source ([`super::blocks`]).
async fn blocked(
    tx: &mut TenantTx,
    workspace: Uuid,
    principal: Uuid,
    path: &[Node],
) -> Result<BTreeSet<Uuid>, StoreError> {
    let own = blocks::open(tx, path).await?;
    if own.is_empty() {
        return Ok(BTreeSet::new());
    }
    // For each table from which the rows come: whether the principal reads all of it by itself, and the sources of its
    // open blocks. A source that is gone has no reader.
    let mut seen = BTreeMap::<Uuid, (bool, BTreeSet<Uuid>)>::new();
    let mut next: Vec<Uuid> = own.iter().map(|(source, _)| *source).collect();
    while let Some(table) = next.pop() {
        if seen.contains_key(&table) {
            continue;
        }
        let Some(at) = blocks::table_path(tx, workspace, table).await? else {
            seen.insert(table, (false, BTreeSet::new()));
            continue;
        };
        let whole = blocks::granted(tx, workspace, principal, &at).await?
            && unblocked(tx, workspace, principal, &at).await?.is_empty();
        let above = if whole {
            blocks::open(tx, &at)
                .await?
                .into_iter()
                .map(|b| b.0)
                .collect()
        } else {
            BTreeSet::new()
        };
        next.extend(&above);
        seen.insert(table, (whole, above));
    }
    // What reads from a table that is not read whole is not read whole either, until nothing changes: a cycle ends.
    let mut closed: BTreeSet<Uuid> = seen
        .iter()
        .filter(|(_, s)| !s.0)
        .map(|(id, _)| *id)
        .collect();
    loop {
        let more: Vec<Uuid> = seen
            .iter()
            .filter(|(id, (_, above))| !closed.contains(id) && !above.is_disjoint(&closed))
            .map(|(id, _)| *id)
            .collect();
        if more.is_empty() {
            break;
        }
        closed.extend(more);
    }
    Ok(own
        .into_iter()
        .filter(|(source, _)| closed.contains(source))
        .map(|(_, policy)| policy)
        .collect())
}

/// The ids of the policies that reach the last object of `path` or block it, in order, whatever teams they except: none when
/// everyone reads the object as it is. For a copy of the object, which carries no policy and which others read.
///
/// # Errors
/// As [`decide`].
pub async fn reaching(
    tx: &mut TenantTx,
    workspace: Uuid,
    path: &[Node],
) -> Result<Vec<Uuid>, StoreError> {
    let (carried, policies) = policies(tx, workspace, path).await?;
    let mut all = ids(&applying(&carried, &policies, &BTreeSet::new()));
    all.extend(blocks::open(tx, path).await?.into_iter().map(|(_, p)| p));
    Ok(all.into_iter().collect())
}

/// The policies' ids, each once, in order.
fn ids(applied: &[Applied<'_>]) -> BTreeSet<Uuid> {
    applied.iter().map(|a| a.policy.id).collect()
}

async fn facts(
    tx: &mut TenantTx,
    workspace: Uuid,
    principal: Uuid,
    path: &[Node],
) -> Result<Facts, StoreError> {
    let (carried, policies) = policies(tx, workspace, path).await?;
    if policies.is_empty() {
        return Ok(Facts::default());
    }
    let teams = teams_of(tx, principal).await?;
    let groups: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM principals WHERE id = ANY($1) AND kind = 'team' ORDER BY name, id",
    )
    .bind(&teams)
    .fetch_all(&mut **tx)
    .await?;
    Ok(Facts {
        carried,
        policies,
        teams: teams.into_iter().collect(),
        groups,
    })
}

/// The tags on `path`, and the policies of those tags.
async fn policies(
    tx: &mut TenantTx,
    workspace: Uuid,
    path: &[Node],
) -> Result<(Vec<Carried>, Vec<Policy>), StoreError> {
    let carried = carried(tx, workspace, path).await?;
    if carried.is_empty() {
        return Ok((carried, Vec::new()));
    }
    let tags: Vec<Uuid> = carried.iter().map(|c| c.tag).collect();
    let rows: Vec<PolicyRow> = sqlx::query_as(
        "SELECT id, tag_id, value, kind, expression, except_team_ids FROM tag_policies \
         WHERE workspace_id = $1 AND tag_id = ANY($2) ORDER BY created_at, id",
    )
    .bind(workspace)
    .bind(&tags)
    .fetch_all(&mut **tx)
    .await?;
    let policies = rows
        .into_iter()
        .map(|(id, tag, value, kind, expression, except_teams)| {
            Ok(Policy {
                id,
                tag,
                value,
                kind: kind_of(&kind)?,
                expression,
                except_teams,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    Ok((carried, policies))
}

/// The kind a row of `tag_policies` names.
pub(crate) fn kind_of(word: &str) -> Result<Kind, StoreError> {
    match word {
        "mask" => Ok(Kind::Mask),
        "row_filter" => Ok(Kind::RowFilter),
        other => Err(StoreError::Schema(format!("a policy kind: {other}"))),
    }
}

/// The tags on the objects of `path` and on the columns of its last.
async fn carried(
    tx: &mut TenantTx,
    workspace: Uuid,
    path: &[Node],
) -> Result<Vec<Carried>, StoreError> {
    let kinds: Vec<&str> = path.iter().map(|n| n.kind.word()).collect();
    let ids: Vec<&str> = path.iter().map(|n| n.id.as_str()).collect();
    let rows: Vec<(Uuid, String, String, i64)> = sqlx::query_as(
        "SELECT a.tag_id, a.value, a.column_name, p.at FROM tag_assignments a \
         JOIN unnest($2::text[], $3::text[]) WITH ORDINALITY AS p(kind, id, at) \
           ON a.object_type = p.kind AND a.object_id = p.id \
         WHERE a.workspace_id = $1 AND (a.column_name = '' OR p.at = cardinality($2::text[])) \
         ORDER BY p.at, a.column_name, a.tag_id",
    )
    .bind(workspace)
    .bind(&kinds)
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(tag, value, column, at)| Carried {
            tag,
            value,
            on: if column.is_empty() {
                On::Node(usize::try_from(at).unwrap_or(0))
            } else {
                On::Column(column)
            },
        })
        .collect())
}
