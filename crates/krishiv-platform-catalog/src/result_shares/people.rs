// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Who can share and be shared with: active people who are members of the workspace.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_types::{PersonId, PlatformId, PrincipalKind, PrincipalRef};
use sqlx::PgConnection;
use uuid::Uuid;

/// Those of `ids` that are active people and members of the workspace, directly or through a team.
pub(super) async fn active_members(
    conn: &mut PgConnection,
    workspace_id: Uuid,
    ids: &[Uuid],
) -> Result<BTreeSet<Uuid>, sqlx::Error> {
    let found: Vec<Uuid> = sqlx::query_scalar(
        "SELECT p.id FROM principals p WHERE p.id = ANY($1) AND p.kind = 'person' AND p.state = 'active' \
           AND EXISTS (SELECT 1 FROM workspace_memberships_of($2, p.id))",
    )
    .bind(ids)
    .bind(workspace_id)
    .fetch_all(conn)
    .await?;
    Ok(found.into_iter().collect())
}

/// The people of `ids` as the API names them, in the order of `ids`. One removed since keeps its id.
pub(super) async fn named(
    conn: &mut PgConnection,
    ids: &[Uuid],
) -> Result<Vec<PrincipalRef>, sqlx::Error> {
    let rows: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, name FROM principals WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(conn)
            .await?;
    let mut names: BTreeMap<Uuid, String> = rows.into_iter().collect();
    Ok(ids
        .iter()
        .map(|id| PrincipalRef {
            kind: PrincipalKind::Person,
            id: PersonId::from_uuid(*id).to_string(),
            name: names.remove(id),
        })
        .collect())
}

/// Whether `principal` administers the workspace: an admin of the organization, or of this workspace itself or
/// through a team.
pub(super) async fn is_admin(
    conn: &mut PgConnection,
    workspace_id: Uuid,
    principal: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM principals p WHERE p.id = $1 AND p.state = 'active' AND p.kind <> 'agent' \
           AND (EXISTS (SELECT 1 FROM org_role_bindings o WHERE o.principal_id = $1 AND o.role = 'org_admin') \
             OR EXISTS (SELECT 1 FROM role_bindings b WHERE b.workspace_id = $2 AND b.role = 'admin' \
               AND ((b.principal_id = $1 AND (p.kind <> 'person' \
                   OR EXISTS (SELECT 1 FROM workspace_memberships_of($2, $1)))) \
                 OR b.principal_id IN (SELECT team_id FROM active_teams_of($1))))))",
    )
    .bind(principal)
    .bind(workspace_id)
    .fetch_one(conn)
    .await
}
