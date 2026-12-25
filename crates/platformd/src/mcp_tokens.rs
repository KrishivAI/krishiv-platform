// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`McpTokens`]: the verifier of MCP access tokens ([`TokenVerifier`]), asked at every request of an MCP address.
//!
//! A token is good when the `platform` key signed it and it is in its time ([`PlatformKeys::verify_at`]), and its live
//! row is there for the same organization, workspace, principal and client, its principal active and its workspace not
//! deleted. So the end of a sign-in, which deletes the rows, ends the token at once. Whether the principal may still
//! use the workspace is asked at each mint, at most fifteen minutes back, and again by what a tool call reads.
//!
//! A good token of a workspace that has MCP switched off (`workspace_agent_settings.mcp_enabled`) is
//! [`TokenRefused::Off`], a `404`: signing in again would not help. A workspace without a settings row has it on.
//!
//! The workspace's `mcp_data_tools` is read in the same query and goes with the verified token, so a change applies
//! from the next request.
//!
//! A store that cannot answer is [`TokenRefused::Unavailable`], a `503`: a `401` would send every connected person to
//! the sign-in page for a short outage.

use std::sync::Arc;

use krishiv_platform_identity::signer::McpClaims;
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_mcp::token::{DataTools, TokenRefused, TokenVerifier, VerifiedToken};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::{
    OrgId, PersonId, PlatformId as _, PrincipalKind, PrincipalRef, ServicePrincipalId, WorkspaceId,
};

use crate::serve::log;

/// What [`McpTokens::live`] reads.
type Live = (String, bool, String, String);

/// The verifier over the install's published keys and `mcp_token_ids`.
#[derive(Debug, Clone)]
pub struct McpTokens {
    keys: PlatformKeys,
    store: Store,
    clock: Arc<dyn Clock>,
}

impl McpTokens {
    /// The verifier of tokens signed by one of `keys` and live in `store`, at `clock`'s time.
    #[must_use]
    pub const fn new(keys: PlatformKeys, store: Store, clock: Arc<dyn Clock>) -> Self {
        Self { keys, store, clock }
    }

    /// The workspace's name, whether it has MCP on, the principal's kind and the workspace's data tools, when
    /// the token is live.
    async fn live(&self, claims: &McpClaims) -> Result<Option<Live>, StoreError> {
        let mut tx = self
            .store
            .workspace(claims.org_id, claims.workspace_id)
            .await?;
        let found = sqlx::query_as(
            "SELECT w.name, coalesce(s.mcp_enabled, true), p.kind, coalesce(s.mcp_data_tools, 'on') \
             FROM mcp_token_ids t \
             JOIN principals p ON p.org_id = t.org_id AND p.id = t.principal_id \
             JOIN workspaces w ON w.org_id = t.org_id AND w.id = t.workspace_id \
             LEFT JOIN workspace_agent_settings s \
               ON s.org_id = t.org_id AND s.workspace_id = t.workspace_id \
             WHERE t.org_id = $1 AND t.workspace_id = $2 AND t.jti = $3 AND t.principal_id = $4 \
               AND t.client_id = $5 AND t.expires_at > now() AND p.kind IN ('person', 'agent') \
               AND p.state = 'active' AND w.deleted_at IS NULL",
        )
        .bind(claims.org_id)
        .bind(claims.workspace_id)
        .bind(&claims.jti)
        .bind(claims.sub)
        .bind(claims.client_id.to_string())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(found)
    }
}

impl TokenVerifier for McpTokens {
    async fn verify(&self, bearer: &str) -> Result<VerifiedToken, TokenRefused> {
        let claims = self
            .keys
            .verify_at(bearer, self.clock.now().into())
            .map_err(|_| TokenRefused::Invalid)?;
        // Another token of the same key (a compute's member's) has other claims.
        let claims: McpClaims =
            serde_json::from_value(claims).map_err(|_| TokenRefused::Invalid)?;
        let (workspace_name, enabled, kind, data_tools) = self
            .live(&claims)
            .await
            .map_err(|e| {
                log("mcp_token", &format!("the live row could not be read: {e}"));
                TokenRefused::Unavailable
            })?
            .ok_or(TokenRefused::Invalid)?;
        if !enabled {
            return Err(TokenRefused::Off);
        }
        let (kind, id) = if kind == "agent" {
            let id = ServicePrincipalId::from_uuid(claims.sub);
            (PrincipalKind::Agent, id.to_string())
        } else {
            let id = PersonId::from_uuid(claims.sub);
            (PrincipalKind::Person, id.to_string())
        };
        let principal = PrincipalRef {
            kind,
            id,
            name: None,
        };
        Ok(VerifiedToken {
            org_id: OrgId::from_uuid(claims.org_id).to_string(),
            workspace_id: WorkspaceId::from_uuid(claims.workspace_id).to_string(),
            workspace_name,
            principal,
            client_id: claims.client_id.to_string(),
            jti: claims.jti,
            audience: claims.aud,
            data_tools: DataTools::from_setting(&data_tools),
        })
    }
}
