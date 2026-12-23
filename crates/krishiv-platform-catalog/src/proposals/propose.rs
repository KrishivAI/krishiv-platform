// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `propose_change`: an agent files a change for a person to accept.
//!
//! Only an agent's principal files. A person, a team or a service principal changes things through the API itself,
//! so a proposal from one is refused before anything is read or written. The principal is the token's; the caller
//! of this function passes what the token names and never what the request body says.

use krishiv_platform_agent::api::FileProposal;
use krishiv_platform_agent::prepare::{Prepared, Refused, prepare};
use krishiv_platform_api::operation_routes::workspace_of;
use krishiv_platform_types::PrincipalKind;
use sqlx::PgConnection;
use uuid::Uuid;

use super::operations::Registry;
use super::store::{self, Filed, Proposer};

/// How long an open proposal waits in a workspace that sets no time of its own.
pub const DEFAULT_OPEN_TTL_SECONDS: i64 = 24 * 60 * 60;

/// The token's principal.
#[derive(Debug, Clone)]
pub struct Agent<'a> {
    /// What kind of principal the token names.
    pub kind: PrincipalKind,
    /// The organization.
    pub org_id: Uuid,
    /// The workspace the token is for.
    pub workspace_id: Uuid,
    /// The principal's id.
    pub principal_id: Uuid,
    /// Its name.
    pub name: &'a str,
}

/// Why a proposal was not filed.
#[derive(Debug, thiserror::Error)]
pub enum ProposeError {
    /// The principal is not an agent's.
    #[error("only an agent files proposals; a person makes the change itself")]
    NotAnAgent,
    /// The agent is suspended or no longer admitted to the workspace.
    #[error("the agent has no access to this workspace")]
    NotAdmitted,
    /// The filing broke a rule.
    #[error(transparent)]
    Refused(#[from] Refused),
    /// The store failed.
    #[error("the store failed: {0}")]
    Store(#[from] sqlx::Error),
}

/// Whether the agent may act in the workspace now: it is active and holds its role binding there, which is what
/// admits it. A token may outlive both, so the filing asks in its own transaction. The binding is locked, so a
/// removal does not commit between this answer and the write.
async fn admitted(conn: &mut PgConnection, agent: &Agent<'_>) -> Result<bool, sqlx::Error> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM role_bindings b JOIN principals p ON p.org_id = b.org_id AND p.id = b.principal_id \
         WHERE b.org_id = $1 AND b.workspace_id = $2 AND b.principal_id = $3 AND p.kind = 'agent' \
           AND p.state = 'active' AND b.role = 'viewer' \
         FOR SHARE OF b",
    )
    .bind(agent.org_id)
    .bind(agent.workspace_id)
    .bind(agent.principal_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(found.is_some())
}

/// How long a proposal of the workspace `id` waits for a decision: its agent settings', or a day.
async fn open_ttl(conn: &mut PgConnection, id: Uuid) -> Result<i64, sqlx::Error> {
    let set: Option<i64> = sqlx::query_scalar(
        "SELECT approval_expiry_seconds FROM workspace_agent_settings WHERE workspace_id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(set.unwrap_or(DEFAULT_OPEN_TTL_SECONDS))
}

/// Files `filed` as `agent`, or answers with the open proposal it repeats.
///
/// The caller holds the workspace transaction and writes the audit row in it.
///
/// # Errors
/// [`ProposeError`] says which rule it broke or that the store failed.
pub async fn propose(
    conn: &mut PgConnection,
    agent: &Agent<'_>,
    filed: FileProposal,
) -> Result<Filed, ProposeError> {
    check_agent(agent)?;
    if !admitted(conn, agent).await? {
        return Err(ProposeError::NotAdmitted);
    }
    let prepared = prepare(filed, &Registry)?;
    check_object(agent, &prepared)?;
    let who = Proposer {
        org_id: agent.org_id,
        workspace_id: agent.workspace_id,
        principal_id: agent.principal_id,
        name: agent.name,
    };
    let ttl = open_ttl(conn, agent.workspace_id).await?;
    Ok(store::file(conn, &who, &prepared, ttl).await?)
}

fn check_agent(agent: &Agent<'_>) -> Result<(), ProposeError> {
    if agent.kind == PrincipalKind::Agent {
        Ok(())
    } else {
        Err(ProposeError::NotAnAgent)
    }
}

/// A workspace object is the token's workspace: the approver's verb is checked on that one.
fn check_object(agent: &Agent<'_>, prepared: &Prepared) -> Result<(), Refused> {
    if prepared.object_type == "workspace"
        && workspace_of(&prepared.object_id).ok() != Some(agent.workspace_id)
    {
        return Err(Refused::OtherWorkspace);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_types::{PlatformId as _, WorkspaceId};

    fn principal(kind: PrincipalKind) -> Agent<'static> {
        Agent {
            kind,
            org_id: Uuid::nil(),
            workspace_id: Uuid::nil(),
            principal_id: Uuid::nil(),
            name: "a",
        }
    }

    #[test]
    fn a_workspace_object_is_the_tokens_workspace() {
        let agent = principal(PrincipalKind::Agent);
        for (ws, refused) in [(Uuid::nil(), false), (Uuid::max(), true)] {
            let prepared = prepare(
                FileProposal::Api {
                    summary: "x".into(),
                    operation: "delete_context_item".into(),
                    arguments: serde_json::json!({"path": {"ws": WorkspaceId::from_uuid(ws)}}),
                },
                &Registry,
            );
            let got = prepared.and_then(|p| check_object(&agent, &p));
            assert_eq!(got == Err(Refused::OtherWorkspace), refused, "{got:?}");
        }
    }

    #[test]
    fn only_an_agent_files() {
        assert!(check_agent(&principal(PrincipalKind::Agent)).is_ok());
        for kind in [
            PrincipalKind::Person,
            PrincipalKind::Team,
            PrincipalKind::ServicePrincipal,
        ] {
            assert!(matches!(
                check_agent(&principal(kind)),
                Err(ProposeError::NotAnAgent)
            ));
        }
    }
}
