// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The read behind `GET /api/v1/w/{ws}/principals?q=&kind=&scope=` (the `principals` row): the Share
//! picker and the admin's member picker.
//!
//! **Two scopes.** `workspace` (the default, any member of the workspace): active people who are members of the
//! workspace, directly or through a team that is a member; service principals that are members; teams that are
//! members with an active person in them (a `deactivated` team is neither offered nor a path for its people).
//! `organization` (only an admin of the workspace; the route's handler asks
//! `manage` on the workspace before it calls with [`Scope::Organization`], else `403 KRISHIV_ADMIN_ONLY`): every active
//! person, service principal and team of the organization, so an admin finds someone who is not a member yet.
//! A `pending` or `deactivated` person is never offered, in either scope.
//!
//! **Match.** `q` is folded like the stored keys ([`name_key`]) and matched as a prefix of `name_key` and, for a
//! person, of `email_key`. Exact names first, then by the name's fold and the id; at most [`LIMIT`], no page token.
//! Agents are service principals (their DB kind `agent`), offered as `service_principal`.
//!
//! One [`Store::workspace`] transaction: the organization tables (`principals`, `team_members`) are visible under
//! the workspace's settings, and `workspace_members` is a workspace table.

use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::names::name_key;
use krishiv_platform_types::{PersonId, PlatformId as _, ServicePrincipalId, TeamId};
use uuid::Uuid;

use crate::common::PrincipalKind;
use crate::workspace::PrincipalChoice;

/// The most matches one answer carries.
pub const LIMIT: u32 = 20;

/// Whom the picker searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    /// The workspace's members (any member may ask).
    #[default]
    Workspace,
    /// The whole organization (only an admin of the workspace may ask; the handler checks).
    Organization,
}

impl Scope {
    /// The query value: `workspace` or `organization`; `None` for anything else.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "workspace" => Some(Self::Workspace),
            "organization" => Some(Self::Organization),
            _ => None,
        }
    }
}

/// `$1` org, `$2` workspace, `$3` the folded `q`, `$4` organization scope, `$5` the DB kinds asked (`NULL`: all),
/// `$6` the limit.
const FIND: &str = "\
SELECT p.id, p.kind, p.name, CASE WHEN p.kind = 'person' THEN p.email END \
FROM principals p \
WHERE p.org_id = $1 \
  AND ($5::text[] IS NULL OR p.kind = ANY($5)) \
  AND (starts_with(p.name_key, $3) OR (p.kind = 'person' AND starts_with(p.email_key, $3))) \
  AND CASE p.kind \
      WHEN 'person' THEN p.state = 'active' AND ($4 OR EXISTS ( \
          SELECT 1 FROM workspace_members m \
          WHERE m.org_id = p.org_id AND m.workspace_id = $2 \
            AND (m.principal_id = p.id OR EXISTS ( \
                SELECT 1 FROM team_members t JOIN principals tm ON tm.org_id = t.org_id AND tm.id = t.team_id \
                WHERE t.org_id = p.org_id AND t.team_id = m.principal_id AND t.principal_id = p.id \
                  AND tm.state = 'active')))) \
      WHEN 'team' THEN p.state = 'active' AND ($4 OR EXISTS ( \
          SELECT 1 FROM workspace_members m \
          WHERE m.org_id = p.org_id AND m.workspace_id = $2 AND m.principal_id = p.id)) \
        AND EXISTS ( \
          SELECT 1 FROM team_members t JOIN principals a ON a.org_id = t.org_id AND a.id = t.principal_id \
          WHERE t.org_id = p.org_id AND t.team_id = p.id AND a.kind = 'person' AND a.state = 'active') \
      ELSE p.state = 'active' AND ($4 OR EXISTS ( \
          SELECT 1 FROM workspace_members m \
          WHERE m.org_id = p.org_id AND m.workspace_id = $2 AND m.principal_id = p.id)) \
  END \
ORDER BY p.name_key = $3 DESC, p.name_key, p.id \
LIMIT $6";

/// The matches for `q` (at least one character after folding; an empty `q` matches nothing) of `kind` (`None`:
/// every kind) in `scope`, at most [`LIMIT`].
///
/// # Errors
/// A database refusal; [`StoreError::Schema`] for a stored kind the picker does not know.
pub async fn find(
    store: &Store,
    org_id: Uuid,
    workspace_id: Uuid,
    q: &str,
    kind: Option<PrincipalKind>,
    scope: Scope,
) -> Result<Vec<PrincipalChoice>, StoreError> {
    let q = name_key(q);
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let kinds: Option<Vec<&str>> = kind.map(|k| match k {
        PrincipalKind::Person => vec!["person"],
        PrincipalKind::Team => vec!["team"],
        PrincipalKind::ServicePrincipal | PrincipalKind::Agent => vec!["service", "agent"],
    });
    let mut tx = store.workspace(org_id, workspace_id).await?;
    let rows: Vec<(Uuid, String, String, Option<String>)> = sqlx::query_as(FIND)
        .bind(org_id)
        .bind(workspace_id)
        .bind(&q)
        .bind(scope == Scope::Organization)
        .bind(kinds)
        .bind(i64::from(LIMIT))
        .fetch_all(&mut *tx)
        .await?;
    tx.rollback().await?;
    rows.into_iter()
        .map(|(id, kind, name, email)| {
            let (kind, id) = match kind.as_str() {
                "person" => (PrincipalKind::Person, PersonId::from_uuid(id).to_string()),
                "team" => (PrincipalKind::Team, TeamId::from_uuid(id).to_string()),
                "service" | "agent" => (
                    PrincipalKind::ServicePrincipal,
                    ServicePrincipalId::from_uuid(id).to_string(),
                ),
                other => return Err(StoreError::Schema(format!("principals.kind `{other}`"))),
            };
            Ok(PrincipalChoice {
                id,
                kind,
                name,
                email,
            })
        })
        .collect()
}
