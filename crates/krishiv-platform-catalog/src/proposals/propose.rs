// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `propose_change`: an agent files a change for a person to accept.
//!
//! Only an agent's principal files. A person, a team or a service principal changes things through the API itself,
//! so a proposal from one is refused before anything is read or written. The principal is the token's; the caller
//! of this function passes what the token names and never what the request body says.

use krishiv_platform_agent::api::FileProposal;
use krishiv_platform_agent::prepare::{Refused, prepare};
use krishiv_platform_types::PrincipalKind;
use sqlx::PgConnection;
use uuid::Uuid;

use super::operations::Registry;
use super::store::{self, Filed, Proposer};

/// How long a proposal waits for a decision, in seconds (seven days).
pub const OPEN_TTL_SECONDS: i64 = 7 * 24 * 60 * 60;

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
    /// The filing broke a rule.
    #[error(transparent)]
    Refused(#[from] Refused),
    /// The store failed.
    #[error("the store failed: {0}")]
    Store(#[from] sqlx::Error),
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
    let prepared = prepare(filed, &Registry)?;
    let who = Proposer {
        org_id: agent.org_id,
        workspace_id: agent.workspace_id,
        principal_id: agent.principal_id,
        name: agent.name,
    };
    Ok(store::file(conn, &who, &prepared, OPEN_TTL_SECONDS).await?)
}

fn check_agent(agent: &Agent<'_>) -> Result<(), ProposeError> {
    if agent.kind == PrincipalKind::Agent {
        Ok(())
    } else {
        Err(ProposeError::NotAnAgent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
