// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The members of a workspace: people, teams and service principals.
//!
//! Every function works in a transaction of the workspace. A change first locks the principal's row
//! (`lock_principal`), then takes the caller's decision, then writes, so two changes of one member and a delete
//! of the principal wait for each other in one order. Ending a membership deletes the row; its grants, role
//! bindings and preferences in the workspace go in the same transaction, and shared results are settled
//! (`krishiv_platform_store::result_shares::end_left`).

use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::{StoreError, TenantTx, result_shares};
use krishiv_platform_types::{
    PersonId, PlatformId as _, PrincipalKind, PrincipalRef, ServicePrincipalId, TeamId, names,
};
use uuid::Uuid;

use crate::org::Member;
use crate::principal_state::GRANTS_DELETE;

/// The outbox event of a membership that ended.
pub const MEMBERSHIP_ENDED: &str = "membership.ended";

/// Why a change of the members was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// The organization has no such principal.
    #[error("no such principal in the organization")]
    UnknownPrincipal,
    /// The principal is a member already.
    #[error("the principal is a member of the workspace already")]
    AlreadyMember,
    /// The principal is not a member.
    #[error("the principal is not a member of the workspace")]
    NotMember,
}

type MemberRow = (Uuid, String, String, String, Option<String>, String);

macro_rules! member_columns {
    () => {
        "p.id, p.kind, p.name, p.name_key, CASE WHEN p.kind = 'person' THEN p.email END, \
         to_char(m.added_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')"
    };
}

/// The sort key of a listed member (its name key and id) and the member.
fn member(row: MemberRow) -> Result<((String, Uuid), Member), StoreError> {
    let (id, kind, name, name_key, email, added_at) = row;
    let (text, kind) = match kind.as_str() {
        "person" => (PersonId::from_uuid(id).to_string(), PrincipalKind::Person),
        "team" => (TeamId::from_uuid(id).to_string(), PrincipalKind::Team),
        "service" | "agent" => (
            ServicePrincipalId::from_uuid(id).to_string(),
            PrincipalKind::ServicePrincipal,
        ),
        other => {
            return Err(StoreError::Schema(format!(
                "workspace member {id} is a principal of kind {other}"
            )));
        }
    };
    let member = Member {
        id: text.clone(),
        principal: PrincipalRef {
            kind,
            id: text,
            name: None,
        },
        name,
        email,
        added_at,
        through: Vec::new(),
    };
    Ok(((name_key, id), member))
}

/// A row of the list: the member's columns, then the ids and the names of the teams it is a member through (null for
/// a membership of its own), both in the order of the teams' names.
type ListedRow = (
    Uuid,
    String,
    String,
    String,
    Option<String>,
    String,
    Option<Vec<Uuid>>,
    Option<Vec<String>>,
);

/// [`member`] with its teams.
fn listed(row: ListedRow) -> Result<((String, Uuid), Member), StoreError> {
    let (id, kind, name, name_key, email, added_at, teams, team_names) = row;
    let (key, mut found) = member((id, kind, name, name_key, email, added_at))?;
    found.through = teams
        .unwrap_or_default()
        .into_iter()
        .zip(team_names.unwrap_or_default())
        .map(|(team, name)| PrincipalRef {
            kind: PrincipalKind::Team,
            id: TeamId::from_uuid(team).to_string(),
            name: Some(name),
        })
        .collect();
    Ok((key, found))
}

/// The database kinds of a `kind` of the list.
fn kinds_of(kind: &str) -> &'static [&'static str] {
    match kind {
        "person" => &["person"],
        "team" => &["team"],
        "service_principal" => &["service", "agent"],
        _ => &[],
    }
}

/// The row id and the database kinds of a principal's public id; `None` for text that is no such id.
pub(crate) fn principal_of(text: &str) -> Option<(Uuid, &'static [&'static str])> {
    if let Ok(id) = text.parse::<PersonId>() {
        return Some((id.as_uuid(), kinds_of("person")));
    }
    if let Ok(id) = text.parse::<TeamId>() {
        return Some((id.as_uuid(), kinds_of("team")));
    }
    let id = text.parse::<ServicePrincipalId>().ok()?;
    Some((id.as_uuid(), kinds_of("service_principal")))
}

/// What a list asks for.
#[derive(Debug, Clone, Copy)]
pub struct Filter<'a> {
    /// A prefix of the member's name or of a person's address, in any case.
    pub q: Option<&'a str>,
    /// `person`, `team` or `service_principal`; another text matches no member.
    pub kind: Option<&'a str>,
    /// Also the people and service principals that are members only through an active team, as
    /// `workspace_memberships_of` counts them.
    pub through_teams: bool,
}

/// The members after `after`, by name then id, at most `size`, and the key of the last when more follow.
///
/// # Errors
///
/// [`StoreError`] when the database fails or holds a member of an unknown kind.
pub async fn page(
    tx: &mut TenantTx,
    (org, workspace): (Uuid, Uuid),
    filter: Filter<'_>,
    after: Option<(&str, Uuid)>,
    size: u32,
) -> Result<(Vec<Member>, Option<(String, Uuid)>), StoreError> {
    let prefix = filter.q.map(names::name_key).filter(|q| !q.is_empty());
    let rows: Vec<ListedRow> = sqlx::query_as(concat!(
        "SELECT ",
        member_columns!(),
        ", m.team_ids, m.team_names FROM ( \
           SELECT own.principal_id, own.added_at, NULL::uuid[] AS team_ids, NULL::text[] AS team_names \
           FROM workspace_members own WHERE own.org_id = $1 AND own.workspace_id = $2 \
           UNION ALL \
           SELECT t.principal_id, min(greatest(t.added_at, w.added_at)), \
                  array_agg(team.id ORDER BY team.name_key, team.id), \
                  array_agg(team.name ORDER BY team.name_key, team.id) \
           FROM workspace_members w \
           JOIN principals team ON team.org_id = w.org_id AND team.id = w.principal_id \
             AND team.kind = 'team' AND team.state = 'active' \
           JOIN team_members t ON t.org_id = team.org_id AND t.team_id = team.id \
           WHERE $8 AND w.org_id = $1 AND w.workspace_id = $2 \
             AND NOT EXISTS (SELECT 1 FROM workspace_members own WHERE own.org_id = $1 \
               AND own.workspace_id = $2 AND own.principal_id = t.principal_id) \
           GROUP BY t.principal_id \
         ) m JOIN principals p ON p.org_id = $1 AND p.id = m.principal_id \
         WHERE (m.team_ids IS NULL OR p.kind <> 'agent') \
         AND ($3::text IS NULL OR starts_with(p.name_key, $3) \
              OR (p.kind = 'person' AND starts_with(p.email_key, $3))) \
         AND ($4::text[] IS NULL OR p.kind = ANY($4)) \
         AND ($5::text IS NULL OR (p.name_key, p.id) > ($5, $6)) \
         ORDER BY p.name_key, p.id LIMIT $7"
    ))
    .bind(org)
    .bind(workspace)
    .bind(prefix)
    .bind(filter.kind.map(kinds_of))
    .bind(after.map(|(key, _)| key))
    .bind(after.map(|(_, id)| id))
    .bind(i64::from(size) + 1)
    .bind(filter.through_teams)
    .fetch_all(&mut **tx)
    .await?;
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let more = rows.len() > size;
    let mut last = None;
    let mut members = Vec::with_capacity(rows.len().min(size));
    for row in rows.into_iter().take(size) {
        let (key, found) = listed(row)?;
        last = Some(key);
        members.push(found);
    }
    Ok((members, last.filter(|_| more)))
}

/// Locks the row of `principal` against a delete until `tx` ends; `false` when the organization has no principal
/// of that id and one of `kinds`. It is taken before any version raise. A person's row is also held against a change
/// of state, which the member step reads: a deactivation locks the person before it raises permission versions, so a
/// lock strengthened after the raise would deadlock with it. Other kinds take the weaker lock: a deactivation
/// suspends agents after it has raised those versions, and must not wait for an add that waits for them.
pub(crate) async fn lock_principal(
    tx: &mut TenantTx,
    org: Uuid,
    principal: Uuid,
    kinds: &[&str],
) -> Result<bool, StoreError> {
    let query = if kinds == kinds_of("person") {
        "SELECT kind FROM principals WHERE org_id = $1 AND id = $2 FOR SHARE"
    } else {
        "SELECT kind FROM principals WHERE org_id = $1 AND id = $2 FOR KEY SHARE"
    };
    let found: Option<(String,)> = sqlx::query_as(query)
        .bind(org)
        .bind(principal)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(found.is_some_and(|(kind,)| kinds.contains(&kind.as_str())))
}

/// Raises the permission version of the workspace, so no decision made before the change is used after it.
async fn raise_version(tx: &mut TenantTx, org: Uuid, workspace: Uuid) -> Result<i64, StoreError> {
    let (version,): (i64,) = sqlx::query_as(
        "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) VALUES ($1, $2, 1) \
         ON CONFLICT (org_id, workspace_id) \
         DO UPDATE SET version = workspace_permission_versions.version + 1 RETURNING version",
    )
    .bind(org)
    .bind(workspace)
    .fetch_one(&mut **tx)
    .await?;
    Ok(version)
}

/// Makes `principal`, whose row `tx` has locked, a member.
pub(crate) async fn add(
    tx: &mut TenantTx,
    (org, workspace): (Uuid, Uuid),
    principal: Uuid,
    added_by: Uuid,
) -> Result<Result<Member, Refused>, StoreError> {
    let row: Option<MemberRow> = sqlx::query_as(concat!(
        "WITH m AS (INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
         VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING RETURNING *) SELECT ",
        member_columns!(),
        " FROM m JOIN principals p ON p.org_id = m.org_id AND p.id = m.principal_id"
    ))
    .bind(org)
    .bind(workspace)
    .bind(principal)
    .bind(added_by)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(Err(Refused::AlreadyMember));
    };
    raise_version(tx, org, workspace).await?;
    Ok(Ok(member(row)?.1))
}

/// Ends the membership of `principal`: its row and preferences, its grants and its role bindings in the workspace
/// go, the results it shared or was the last to read end, the permission version rises and [`MEMBERSHIP_ENDED`] is
/// announced, all in `tx`.
pub(crate) async fn remove(
    tx: &mut TenantTx,
    (org, workspace): (Uuid, Uuid),
    principal: Uuid,
    actor: Uuid,
) -> Result<Result<(), Refused>, StoreError> {
    let ended = sqlx::query(
        "DELETE FROM workspace_members WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3",
    )
    .bind(org)
    .bind(workspace)
    .bind(principal)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if ended == 0 {
        return Ok(Err(Refused::NotMember));
    }
    let _: (i64,) = sqlx::query_as(GRANTS_DELETE)
        .bind(org)
        .bind(principal)
        .fetch_one(&mut **tx)
        .await?;
    sqlx::query(
        "DELETE FROM role_bindings WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3",
    )
    .bind(org)
    .bind(workspace)
    .bind(principal)
    .execute(&mut **tx)
    .await?;
    // Not sooner: the removal of a team too takes the grants' version rows first, then the workspace's row.
    result_shares::hold_workspace(tx, org, workspace).await?;
    let version = raise_version(tx, org, workspace).await?;
    result_shares::end_left(tx, (org, workspace), None).await?;
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: MEMBERSHIP_ENDED.to_owned(),
            workspace_id: Some(workspace),
            subject_type: "workspace_permissions".to_owned(),
            subject_id: workspace,
            seq: version,
            actor: serde_json::json!({ "principal_id": actor }).to_string(),
            data: serde_json::json!({ "principal_id": principal }).to_string(),
            schema: 1,
        },
    )
    .await?;
    Ok(Ok(()))
}
